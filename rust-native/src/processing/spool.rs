//! 録画フレームのディスクスプール。
//!
//! 録画中のフレームを RAM に溜めず、バックグラウンドスレッドで raw ファイル
//! (RGBA を連結したもの) に追記する。RAM に残るのは書き込み待ちのフレームだけ。
//!
//! 画面が静止していたコマ (直前フレームの複製) はディスクに書かず、
//! 「何番目のユニークフレームを表示するか」の列 (`sequence`) だけを持つ。
//! これでディスク書き込み量は実際に変化したフレーム分だけになる。

use anyhow::{Context, Result};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;

/// 書き込み中のスプール
pub struct FrameSpool {
    path: PathBuf,
    width: u32,
    height: u32,
    /// 出力フレームごとのユニークフレーム番号 (単調非減少)
    sequence: Vec<u32>,
    unique_count: u32,
    tx: Option<Sender<Vec<u8>>>,
    writer: Option<JoinHandle<Result<()>>>,
}

/// 書き込み完了したスプール (エンコーダへの入力)
pub struct SpooledVideo {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub frame_count: usize,
    sequence: Vec<u32>,
}

impl FrameSpool {
    /// `path` に raw ファイルを作り、書き込みスレッドを起動する。
    /// フレームサイズは最初のフレームで確定する。
    pub fn create(path: &Path) -> Result<Self> {
        let file = std::fs::File::create(path)
            .with_context(|| format!("Failed to create spool {}", path.display()))?;
        let (tx, rx) = channel::<Vec<u8>>();
        let writer = std::thread::Builder::new()
            .name("frame-spool".into())
            .spawn(move || -> Result<()> {
                let mut w = BufWriter::with_capacity(4 * 1024 * 1024, file);
                for frame in rx {
                    w.write_all(&frame).context("Failed to write spool")?;
                }
                w.flush().context("Failed to flush spool")?;
                Ok(())
            })
            .context("Failed to spawn spool writer")?;
        Ok(Self {
            path: path.to_path_buf(),
            width: 0,
            height: 0,
            sequence: Vec::new(),
            unique_count: 0,
            tx: Some(tx),
            writer: Some(writer),
        })
    }

    /// 出力フレーム数 (複製コマを含む)
    pub fn len(&self) -> usize {
        self.sequence.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sequence.is_empty()
    }

    /// 新しいフレームを追加する。サイズが最初のフレームと違うものは捨てる。
    pub fn push(&mut self, rgba: Vec<u8>, width: u32, height: u32) {
        if self.unique_count == 0 {
            self.width = width;
            self.height = height;
        } else if width != self.width || height != self.height {
            log::warn!(
                "Dropping frame with mismatched size {}x{} (expected {}x{})",
                width, height, self.width, self.height
            );
            return;
        }
        if let Some(tx) = &self.tx {
            // 書き込みスレッド側のエラーは finish() で回収する
            let _ = tx.send(rgba);
        }
        self.sequence.push(self.unique_count);
        self.unique_count += 1;
    }

    /// 直前のフレームを繰り返して、出力フレーム数を `target` まで増やす
    /// (画面が静止していて新しいフレームが来なかったコマの穴埋め)。ディスク書き込みは発生しない。
    pub fn pad_to(&mut self, target: usize) {
        if let Some(&last) = self.sequence.last() {
            if self.sequence.len() < target {
                self.sequence.resize(target, last);
            }
        }
    }

    /// 書き込みを完了してエンコーダ入力を返す
    pub fn finish(mut self) -> Result<SpooledVideo> {
        drop(self.tx.take());
        if let Some(writer) = self.writer.take() {
            writer
                .join()
                .map_err(|_| anyhow::anyhow!("Spool writer panicked"))??;
        }
        log::info!(
            "Spool finished: {} frames ({} unique) {}x{}",
            self.sequence.len(), self.unique_count, self.width, self.height
        );
        Ok(SpooledVideo {
            path: std::mem::take(&mut self.path),
            width: self.width,
            height: self.height,
            frame_count: self.sequence.len(),
            sequence: std::mem::take(&mut self.sequence),
        })
    }
}

impl Drop for FrameSpool {
    /// finish() されずに破棄された場合 (録画破棄など) はファイルを消す
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        if !self.path.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

impl SpooledVideo {
    /// 1 フレームのバイト数
    pub fn frame_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    /// 出力フレームを先頭から 1 枚ずつ読み出す (複製コマは同じ内容を返す)。
    /// メモリには 1 枚分しか載らない。
    pub fn frames(&self) -> Result<impl Iterator<Item = Result<Vec<u8>>> + use<>> {
        let file = std::fs::File::open(&self.path)
            .with_context(|| format!("Failed to open spool {}", self.path.display()))?;
        let mut reader = BufReader::with_capacity(4 * 1024 * 1024, file);
        let frame_bytes = self.frame_bytes();
        let sequence = self.sequence.clone();
        let mut pos = 0usize;
        // 現在読み込み済みのユニークフレーム番号と内容
        let mut current: Option<(u32, Vec<u8>)> = None;
        Ok(std::iter::from_fn(move || {
            let want = *sequence.get(pos)?;
            pos += 1;
            if current.as_ref().map(|(i, _)| *i) != Some(want) {
                let mut buf = vec![0u8; frame_bytes];
                if let Err(e) = reader.read_exact(&mut buf) {
                    return Some(Err(e).context("Failed to read spool frame"));
                }
                current = Some((want, buf));
            }
            Some(Ok(current.as_ref().unwrap().1.clone()))
        }))
    }

    /// 出力フレームを順に `w` へ書き出す (ffmpeg の stdin へ流す用)
    pub fn write_to(&self, w: &mut impl Write) -> Result<()> {
        for frame in self.frames()? {
            w.write_all(&frame?).context("Failed to write frame to encoder")?;
        }
        w.flush().context("Failed to flush encoder input")?;
        Ok(())
    }
}

impl Drop for SpooledVideo {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}
