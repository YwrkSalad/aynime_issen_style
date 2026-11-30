//! WASAPI ループバックによるシステム音声キャプチャ。
//!
//! 既定の再生デバイス (スピーカー/ヘッドホン) に流れている音をそのまま録音する。
//! 録音は専用スレッドで行い、停止時に WAV として書き出せる形で返す。

use anyhow::{Context, Result};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};

/// 録音済み音声データ (WAVEFORMATEX そのままの PCM / float)
pub struct AudioClip {
    /// fmt チャンクの中身 (WAVEFORMATEX + 拡張部)
    fmt: Vec<u8>,
    sample_rate: u32,
    block_align: u32,
    data: Vec<u8>,
}

impl AudioClip {
    pub fn duration_secs(&self) -> f64 {
        if self.block_align == 0 || self.sample_rate == 0 {
            return 0.0;
        }
        (self.data.len() as f64 / self.block_align as f64) / self.sample_rate as f64
    }

    /// WAV ファイルとして書き出す
    pub fn write_wav(&self, path: &Path) -> Result<()> {
        let mut out = Vec::with_capacity(self.data.len() + 64 + self.fmt.len());
        let fmt_len = self.fmt.len() as u32;
        let pad = fmt_len % 2;
        let riff_len = 4 + (8 + fmt_len + pad) + (8 + self.data.len() as u32);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_len.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&fmt_len.to_le_bytes());
        out.extend_from_slice(&self.fmt);
        if pad == 1 {
            out.push(0);
        }
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(self.data.len() as u32).to_le_bytes());
        out.extend_from_slice(&self.data);
        std::fs::write(path, out)
            .with_context(|| format!("Failed to write WAV to {}", path.display()))?;
        Ok(())
    }
}

/// 録音中のハンドル。`finish()` で停止して音声を受け取る。
pub struct AudioRecorder {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<AudioClip>>>,
}

impl AudioRecorder {
    /// ループバック録音を開始する
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let handle = std::thread::Builder::new()
            .name("audio-loopback".into())
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                let r = capture_loop(&stop_t);
                CoUninitialize();
                r
            })
            .ok();
        Self { stop, handle }
    }

    /// 録音を停止し、録音結果を返す
    pub fn finish(mut self) -> Result<AudioClip> {
        self.stop.store(true, Ordering::SeqCst);
        let handle = self.handle.take().context("Audio thread failed to start")?;
        handle
            .join()
            .map_err(|_| anyhow::anyhow!("Audio thread panicked"))?
    }
}

impl Drop for AudioRecorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

unsafe fn capture_loop(stop: &AtomicBool) -> Result<AudioClip> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .context("Failed to create IMMDeviceEnumerator")?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .context("No default audio render device")?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .context("Failed to activate IAudioClient")?;

        let fmt_ptr = client.GetMixFormat().context("GetMixFormat failed")?;
        let fmt_ref: &WAVEFORMATEX = &*fmt_ptr;
        let fmt_size = std::mem::size_of::<WAVEFORMATEX>() + fmt_ref.cbSize as usize;
        let fmt = std::slice::from_raw_parts(fmt_ptr as *const u8, fmt_size).to_vec();
        let sample_rate = fmt_ref.nSamplesPerSec;
        let block_align = fmt_ref.nBlockAlign as u32;
        log::info!(
            "Audio loopback format: {} Hz, {} ch, {} bit, tag=0x{:X}",
            sample_rate,
            { fmt_ref.nChannels },
            { fmt_ref.wBitsPerSample },
            { fmt_ref.wFormatTag }
        );

        let init = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            10_000_000, // 1 秒バッファ (100ns 単位)
            0,
            fmt_ptr,
            None,
        );
        CoTaskMemFree(Some(fmt_ptr as *const _));
        init.context("IAudioClient::Initialize (loopback) failed")?;

        let capture: IAudioCaptureClient =
            client.GetService().context("Failed to get IAudioCaptureClient")?;
        client.Start().context("IAudioClient::Start failed")?;
        let start = Instant::now();

        let mut data: Vec<u8> = Vec::new();
        let mut written_frames: u64 = 0;
        let rate = sample_rate as u64;

        // 何も再生されていない間はループバックにパケットが来ないので、
        // 壁時計との差分を無音で埋めて映像とのズレを防ぐ。
        let pad_to =|data: &mut Vec<u8>, written: &mut u64, target: u64| {
            if target > *written {
                let n = target - *written;
                data.resize(data.len() + (n * block_align as u64) as usize, 0);
                *written = target;
            }
        };

        let result: Result<()> = (|| {
            loop {
                let stopping = stop.load(Ordering::SeqCst);
                loop {
                    let packet = capture.GetNextPacketSize()?;
                    if packet == 0 {
                        break;
                    }
                    let mut buf: *mut u8 = std::ptr::null_mut();
                    let mut frames: u32 = 0;
                    let mut flags: u32 = 0;
                    capture.GetBuffer(&mut buf, &mut frames, &mut flags, None, None)?;
                    let bytes = (frames * block_align) as usize;
                    if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || buf.is_null() {
                        data.resize(data.len() + bytes, 0);
                    } else {
                        data.extend_from_slice(std::slice::from_raw_parts(buf, bytes));
                    }
                    written_frames += frames as u64;
                    capture.ReleaseBuffer(frames)?;
                }

                let expected = (start.elapsed().as_secs_f64() * rate as f64) as u64;
                if stopping {
                    pad_to(&mut data, &mut written_frames, expected);
                    break;
                }
                // 100ms 以上パケットが途切れていたら無音扱い (20ms の余裕を残す)
                if expected > written_frames + rate / 10 {
                    pad_to(&mut data, &mut written_frames, expected - rate / 50);
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Ok(())
        })();
        let _ = client.Stop();
        result.context("Audio capture loop failed")?;

        log::info!(
            "Audio captured: {:.2}s ({} bytes)",
            written_frames as f64 / rate as f64,
            data.len()
        );
        Ok(AudioClip {
            fmt,
            sample_rate,
            block_align,
            data,
        })
    }
}
