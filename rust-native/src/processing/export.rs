use anyhow::{Context, Result};
use image::{ImageBuffer, RgbaImage};
use std::path::Path;
use std::process::Command;
use std::collections::HashSet;
use std::sync::OnceLock;

use crate::config::GifQualityMode;
use crate::processing::spool::SpooledVideo;

/// Windows: CREATE_NO_WINDOW (0x08000000) を付与してコンソールウィンドウを非表示にする
#[cfg(target_os = "windows")]
fn hide_console_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(target_os = "windows"))]
fn hide_console_window(_cmd: &mut Command) {}

/// ffmpeg で利用可能な H.264 エンコーダのキャッシュ
static H264_ENCODERS: OnceLock<HashSet<String>> = OnceLock::new();

/// ffmpeg に問い合わせて利用可能なビデオエンコーダ一覧を取得する
fn enumerate_h264_encoders(ffmpeg_path: &Path) -> &'static HashSet<String> {
    H264_ENCODERS.get_or_init(|| {
        let mut cmd = Command::new(ffmpeg_path);
        cmd.args(["-hide_banner", "-encoders"]);
        hide_console_window(&mut cmd);
        let output = cmd.output();
        let mut encoders = HashSet::new();
        if let Ok(output) = output {
            let text = String::from_utf8_lossy(&output.stdout);
            // ffmpeg -encoders の出力形式: " V..... h264_nvenc ..."
            let re = regex::Regex::new(r"([VAS\.])[F\.][S\.][X\.][B\.][D\.]\s+(\w+)").unwrap();
            for cap in re.captures_iter(&text) {
                if &cap[1] == "V" {
                    encoders.insert(cap[2].to_string());
                }
            }
        }
        log::info!("Available H.264 encoders: {:?}", encoders);
        encoders
    })
}

/// CPU 使用量を抑制するための共通引数を追加するヘルパー。
/// ffmpeg の -threads オプションと、Windows の BELOW_NORMAL プロセス優先度を設定する。
fn cpu_throttled_command(ffmpeg_path: &Path) -> Command {
    let mut cmd = Command::new(ffmpeg_path);
    // 論理コア数の半分に制限（最低 1）
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        / 2;
    let threads = threads.max(1);
    cmd.args(["-threads", &threads.to_string()]);
    // Windows: BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x00004000;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW);
    }
    cmd
}

/// Save RGBA pixel data as a PNG file.
pub fn save_as_png(
    data: &[u8],
    width: u32,
    height: u32,
    path: &Path,
) -> Result<()> {
    let img: RgbaImage = ImageBuffer::from_raw(width, height, data.to_vec())
        .context("Failed to create image buffer from raw data")?;
    img.save(path)
        .with_context(|| format!("Failed to save PNG to {}", path.display()))?;
    log::info!("Saved PNG: {} ({}x{})", path.display(), width, height);
    Ok(())
}

/// Save RGBA pixel data as a WebP file.
pub fn save_as_webp(
    data: &[u8],
    width: u32,
    height: u32,
    path: &Path,
    quality: u8,
) -> Result<()> {
    let img: RgbaImage = ImageBuffer::from_raw(width, height, data.to_vec())
        .context("Failed to create image buffer from raw data")?;
    // image crate supports WebP encoding
    img.save(path)
        .with_context(|| format!("Failed to save WebP to {}", path.display()))?;
    log::info!("Saved WebP: {} ({}x{}, q={})", path.display(), width, height, quality);
    Ok(())
}

/// Save RGBA pixel data as a JPEG file.
pub fn save_as_jpeg(
    data: &[u8],
    width: u32,
    height: u32,
    path: &Path,
    quality: u8,
) -> Result<()> {
    let img: RgbaImage = ImageBuffer::from_raw(width, height, data.to_vec())
        .context("Failed to create image buffer from raw data")?;
    let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
    let mut file = std::fs::File::create(path)
        .with_context(|| format!("Failed to create {}", path.display()))?;
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut file, quality);
    image::ImageEncoder::write_image(
        encoder,
        &rgb,
        width,
        height,
        image::ColorType::Rgb8.into(),
    )
    .with_context(|| format!("Failed to encode JPEG to {}", path.display()))?;
    log::info!("Saved JPEG: {} ({}x{}, q={})", path.display(), width, height, quality);
    Ok(())
}

/// Save RGBA pixel data as a BMP file.
pub fn save_as_bmp(
    data: &[u8],
    width: u32,
    height: u32,
    path: &Path,
) -> Result<()> {
    let img: RgbaImage = ImageBuffer::from_raw(width, height, data.to_vec())
        .context("Failed to create image buffer from raw data")?;
    img.save(path)
        .with_context(|| format!("Failed to save BMP to {}", path.display()))?;
    log::info!("Saved BMP: {} ({}x{})", path.display(), width, height);
    Ok(())
}

/// Save RGBA pixel data in the given format (by extension).
pub fn save_still(
    data: &[u8],
    width: u32,
    height: u32,
    path: &Path,
    format: &str,
) -> Result<()> {
    match format.to_uppercase().as_str() {
        "PNG" => save_as_png(data, width, height, path),
        "WEBP" => save_as_webp(data, width, height, path, 85),
        "JPEG" | "JPG" => save_as_jpeg(data, width, height, path, 90),
        "BMP" => save_as_bmp(data, width, height, path),
        _ => anyhow::bail!("Unsupported still format: {}", format),
    }
}

/// Get file extension for a format name.
pub fn format_extension(format: &str) -> &str {
    match format.to_uppercase().as_str() {
        "PNG" => "png",
        "WEBP" => "webp",
        "JPEG" | "JPG" => "jpg",
        "BMP" => "bmp",
        "GIF" => "gif",
        "MP4" => "mp4",
        "WEBM" => "webm",
        "MP3" => "mp3",
        "WAV" => "wav",
        "FLAC" => "flac",
        _ => "bin",
    }
}

/// 録音済み WAV (ループバックのミックス形式) を音声ファイルに変換する。
/// WAV も互換性のため 16bit PCM に変換して出力する。
pub fn encode_audio(ffmpeg_path: &Path, wav_path: &Path, output_path: &Path, format: &str) -> Result<()> {
    let codec_args: &[&str] = match format.to_uppercase().as_str() {
        "MP3" => &["-c:a", "libmp3lame", "-b:a", "192k"],
        "WAV" => &["-c:a", "pcm_s16le"],
        "FLAC" => &["-c:a", "flac", "-sample_fmt", "s16"],
        _ => anyhow::bail!("Unsupported audio format: {}", format),
    };
    let _ = std::fs::remove_file(output_path);
    let mut cmd = cpu_throttled_command(ffmpeg_path);
    cmd.args(["-y", "-hide_banner", "-loglevel", "error", "-i"])
        .arg(wav_path)
        .args(["-vn"])
        .args(codec_args)
        .arg(output_path);
    let out = cmd.output().context("Failed to run ffmpeg for audio")?;
    if !out.status.success() {
        anyhow::bail!(
            "FFmpeg audio encoding failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    log::info!("Audio encoded: {}", output_path.display());
    Ok(())
}

/// H.264 エンコーダの設定候補。
/// Python 側 (video_encoder.py) と同じ方針:
///   - HW エンコーダを優先 (NVENC > AMF > QSV)
///   - リッチ設定 → 最小設定 の順にフォールバック
///   - 低速エンコード・高画質・可変ビットレート
struct H264EncoderArgs {
    label: &'static str,
    args: Vec<&'static str>,
}

/// 試行するエンコーダ設定リストを構築する
fn build_h264_encoder_candidates(encoders: &HashSet<String>) -> Vec<H264EncoderArgs> {
    let mut detailed: Vec<H264EncoderArgs> = Vec::new();
    let mut compat: Vec<H264EncoderArgs> = Vec::new();

    if encoders.contains("h264_nvenc") {
        detailed.push(H264EncoderArgs {
            label: "h264_nvenc (rich)",
            args: vec![
                "-c:v", "h264_nvenc",
                "-preset", "p7",
                "-profile", "main",
                "-multipass", "fullres",
                "-rc", "vbr_hq",
                "-cq", "19",
                "-b:v", "0",
                "-rc-lookahead", "20",
                "-spatial-aq", "1",
                "-aq-strength", "10",
                "-temporal-aq", "1",
                "-bf", "4",
            ],
        });
        compat.push(H264EncoderArgs {
            label: "h264_nvenc (compat)",
            args: vec!["-c:v", "h264_nvenc"],
        });
    }
    if encoders.contains("h264_amf") {
        detailed.push(H264EncoderArgs {
            label: "h264_amf (rich)",
            args: vec![
                "-c:v", "h264_amf",
                "-usage", "high_quality",
                "-profile", "main",
                "-quality", "quality",
                "-preset", "quality",
            ],
        });
        compat.push(H264EncoderArgs {
            label: "h264_amf (compat)",
            args: vec!["-c:v", "h264_amf"],
        });
    }
    if encoders.contains("h264_qsv") {
        detailed.push(H264EncoderArgs {
            label: "h264_qsv (rich)",
            args: vec![
                "-c:v", "h264_qsv",
                "-preset", "veryslow",
                "-global_quality", "19",
            ],
        });
        compat.push(H264EncoderArgs {
            label: "h264_qsv (compat)",
            args: vec!["-c:v", "h264_qsv"],
        });
    }

    // リッチ設定を全部試してから、最小設定を試す (Python 側と同じ順序)
    detailed.extend(compat);
    detailed
}

/// ffmpeg を起動し、スプールのフレームを stdin に流し込みながら完了を待つ。
/// 複製コマはここで展開されるので、ディスク上には実際に変化したフレームしか置かない。
fn run_with_frames(mut cmd: Command, video: &SpooledVideo) -> Result<std::process::Output> {
    use std::process::Stdio;
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("Failed to start ffmpeg")?;
    let stdin = child.stdin.take().context("ffmpeg stdin unavailable")?;
    let (output, fed) = std::thread::scope(|s| {
        let feeder = s.spawn(move || {
            let mut w = std::io::BufWriter::with_capacity(4 * 1024 * 1024, stdin);
            video.write_to(&mut w)
            // w (stdin) を drop して EOF を通知
        });
        let output = child.wait_with_output();
        (output, feeder.join())
    });
    let output = output.context("Failed to wait for ffmpeg")?;
    // ffmpeg 自体が失敗した場合は stdin の broken pipe より ffmpeg 側のエラーを優先して返す
    if output.status.success() {
        fed.map_err(|_| anyhow::anyhow!("Frame feeder panicked"))??;
    }
    Ok(output)
}

/// 入力スプールの共通チェック
fn check_video(video: &SpooledVideo) -> Result<()> {
    if video.frame_count == 0 {
        anyhow::bail!("No frames to encode");
    }
    if video.width < 2 || video.height < 2 {
        anyhow::bail!(
            "Frame dimensions too small for encoding: {}x{} (minimum 2x2)",
            video.width,
            video.height
        );
    }
    Ok(())
}

/// Encode spooled RGBA frames into an MP4 using FFmpeg.
/// Python 側 (video_encoder.py) と同じ方針で HW エンコーダを使用する。
/// スプールファイルをそのまま rawvideo 入力として渡す (追加のコピーなし)。
/// `max_size_bytes` - HW エンコーダではサイズ制御が難しいため未使用 (best-effort)
pub fn encode_mp4(
    ffmpeg_path: &Path,
    video: &SpooledVideo,
    fps: u32,
    output_path: &Path,
    _max_size_bytes: Option<u64>,
    audio: Option<&Path>,
) -> Result<()> {
    check_video(video)?;
    let (width, height) = (video.width, video.height);
    log::info!(
        "Encoding MP4: {}x{}, {} frames @ {} fps",
        width, height, video.frame_count, fps
    );

    // HW エンコーダ候補を構築
    let encoders = enumerate_h264_encoders(ffmpeg_path);
    let candidates = build_h264_encoder_candidates(encoders);
    if candidates.is_empty() {
        anyhow::bail!("No H.264 HW encoder available (h264_nvenc / h264_amf / h264_qsv)");
    }

    // 候補を順に試行
    let mut last_error = None;
    for candidate in &candidates {
        let _ = std::fs::remove_file(output_path);
        let mut cmd = Command::new(ffmpeg_path);
        hide_console_window(&mut cmd);
        cmd.args([
            "-y",
            "-hide_banner",
            "-loglevel", "error",
            "-f", "rawvideo",
            "-pix_fmt", "rgba",
            "-s", &format!("{}x{}", width, height),
            "-r", &fps.to_string(),
            "-i", "-", // フレームは stdin から流し込む
        ]);
        if let Some(audio) = audio {
            cmd.arg("-i").arg(audio);
            cmd.args(["-map", "0:v:0", "-map", "1:a:0", "-c:a", "aac", "-b:a", "160k", "-shortest"]);
        } else {
            cmd.arg("-an");
        }
        cmd.args([
            "-sn", "-dn",
            "-pix_fmt", "yuv420p",
            "-movflags", "+faststart",
        ]);
        for arg in &candidate.args {
            cmd.arg(arg);
        }
        cmd.arg(output_path);

        match run_with_frames(cmd, video) {
            Ok(output) if output.status.success() => {
                log::info!("MP4 encode succeeded with {}", candidate.label);
                return Ok(());
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr);
                log::warn!("MP4 encode failed with {}: {}", candidate.label, stderr);
                last_error = Some(format!("{}: {}", candidate.label, stderr));
            }
            Err(e) => {
                log::warn!("Failed to run ffmpeg with {}: {}", candidate.label, e);
                last_error = Some(format!("{}: {}", candidate.label, e));
            }
        }
    }

    anyhow::bail!(
        "MP4 encode failed with all HW encoder candidates. Last error: {}",
        last_error.unwrap_or_default()
    );
}

/// GIF のサイズ制限リトライで使う縮小率 (100% → 75% → 50% → 37% → 25%)
const GIF_SCALE_STEPS: &[f64] = &[1.0, 0.75, 0.5, 0.375, 0.25];

/// 縮小率から偶数に丸めた出力サイズを求める
fn scaled_size(video: &SpooledVideo, scale: f64) -> (u32, u32) {
    let w = ((video.width as f64 * scale) as u32).max(2) & !1;
    let h = ((video.height as f64 * scale) as u32).max(2) & !1;
    (w, h)
}

/// 出力がサイズ上限を超えていて、まだ縮小の余地があるか
fn exceeds_limit(output_path: &Path, max_size_bytes: Option<u64>, scale: f64) -> bool {
    let Some(max_size) = max_size_bytes else {
        return false;
    };
    let file_size = std::fs::metadata(output_path).map(|m| m.len()).unwrap_or(0);
    if file_size > max_size && scale > 0.25 {
        log::info!(
            "GIF size {} bytes exceeds limit {} bytes, scaling down...",
            file_size, max_size
        );
        return true;
    }
    false
}

/// Encode spooled frames as GIF using gifski.
///   - プロセス起動ゼロ
///   - Collector (フレーム投入) と Writer (エンコード) がマルチスレッドで並列動作
///   - フレームはスプールから 1 枚ずつ読むので RAM に全フレームを載せない
pub fn encode_gif(
    video: &SpooledVideo,
    fps: u32,
    output_path: &Path,
    max_size_bytes: Option<u64>,
) -> Result<()> {
    check_video(video)?;
    for &scale in GIF_SCALE_STEPS {
        let (w, h) = scaled_size(video, scale);
        log::info!(
            "Encoding GIF (gifski): {}x{} (scale {:.0}%), {} frames @ {} fps",
            w, h, scale * 100.0, video.frame_count, fps,
        );
        encode_gif_once(video, fps, output_path, w, h)?;
        if exceeds_limit(output_path, max_size_bytes, scale) {
            continue;
        }
        break;
    }
    log::info!("GIF encoding complete: {}", output_path.display());
    Ok(())
}

/// gifski による 1 回分の GIF エンコード。
/// gifski の width/height 指定でリサイズされるため、元フレームをそのまま渡せる。
fn encode_gif_once(
    video: &SpooledVideo,
    fps: u32,
    output_path: &Path,
    target_width: u32,
    target_height: u32,
) -> Result<()> {
    let settings = gifski::Settings {
        width: Some(target_width),
        height: Some(target_height),
        quality: 90,
        fast: true,
        repeat: gifski::Repeat::Infinite,
    };

    let (collector, writer) = gifski::new(settings)
        .map_err(|e| anyhow::anyhow!("Failed to create gifski encoder: {}", e))?;

    // フレームをスプールから読み出して Collector に投入するスレッド
    let frames = video.frames()?;
    let (w, h) = (video.width as usize, video.height as usize);
    let collector_thread = std::thread::spawn(move || -> Result<()> {
        for (i, data) in frames.enumerate() {
            let data = data?;
            let pixels: Vec<rgb::RGBA8> = data
                .chunks_exact(4)
                .map(|c| rgb::RGBA8::new(c[0], c[1], c[2], c[3]))
                .collect();
            drop(data);
            let frame = imgref::ImgVec::new(pixels, w, h);
            let timestamp = i as f64 / fps as f64;
            collector
                .add_frame_rgba(i, frame, timestamp)
                .map_err(|e| anyhow::anyhow!("Failed to add frame {}: {}", i, e))?;
        }
        // Collector をドロップして Writer に完了を通知
        drop(collector);
        Ok(())
    });

    // gifski 内部の LZW スレッドが大きなフレームでスタックオーバーフローするため、
    // Writer を十分なスタックサイズのスレッドで実行する (8 MB)
    let output_path_owned = output_path.to_path_buf();
    let writer_thread = std::thread::Builder::new()
        .name("gifski-writer".to_string())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || -> Result<()> {
            let file = std::fs::File::create(&output_path_owned)
                .with_context(|| format!("Failed to create {}", output_path_owned.display()))?;
            writer
                .write(file, &mut gifski::progress::NoProgress {})
                .map_err(|e| anyhow::anyhow!("gifski write failed: {}", e))?;
            Ok(())
        })
        .context("Failed to spawn gifski writer thread")?;

    // 両スレッドの完了を待つ
    let collected = collector_thread
        .join()
        .map_err(|_| anyhow::anyhow!("Collector thread panicked"))?;
    writer_thread
        .join()
        .map_err(|_| anyhow::anyhow!("Writer thread panicked"))??;
    collected
}

/// Encode spooled frames as WebM (VP9) using FFmpeg.
pub fn encode_webm(
    ffmpeg_path: &Path,
    video: &SpooledVideo,
    fps: u32,
    output_path: &Path,
    max_size_bytes: Option<u64>,
    audio: Option<&Path>,
) -> Result<()> {
    check_video(video)?;
    let (width, height) = (video.width, video.height);
    log::info!(
        "Encoding WebM: {}x{}, {} frames @ {} fps",
        width, height, video.frame_count, fps
    );

    let vf = "scale=trunc(iw/2)*2:trunc(ih/2)*2";

    // First pass at CRF 30
    let mut crf = 30u32;
    loop {
        let _ = std::fs::remove_file(output_path);
        let mut webm_cmd = cpu_throttled_command(ffmpeg_path);
        webm_cmd.args([
            "-y",
            "-f", "rawvideo",
            "-pix_fmt", "rgba",
            "-s", &format!("{}x{}", width, height),
            "-r", &fps.to_string(),
            "-i", "-", // フレームは stdin から流し込む
        ]);
        if let Some(audio) = audio {
            webm_cmd.arg("-i").arg(audio);
            webm_cmd.args(["-map", "0:v:0", "-map", "1:a:0", "-c:a", "libopus", "-b:a", "128k", "-shortest"]);
        } else {
            webm_cmd.arg("-an");
        }
        webm_cmd
            .args([
                "-vf", vf,
                "-c:v", "libvpx-vp9",
                "-pix_fmt", "yuv420p",
                "-crf", &crf.to_string(),
                "-b:v", "0",
                &output_path.to_string_lossy(),
            ]);
        let result = run_with_frames(webm_cmd, video)
            .context("Failed to run ffmpeg for WebM")?;

        if !result.status.success() {
            let stderr = String::from_utf8_lossy(&result.stderr);
            anyhow::bail!("FFmpeg WebM encoding failed: {}", stderr);
        }

        if let Some(max_size) = max_size_bytes {
            let file_size = std::fs::metadata(output_path)
                .map(|m| m.len())
                .unwrap_or(0);
            if file_size > max_size && crf < 55 {
                crf += 5;
                log::info!(
                    "WebM size {} exceeds limit {}, retrying at CRF {}",
                    file_size, max_size, crf
                );
                continue;
            }
        }
        break;
    }
    Ok(())
}

/// image クレート (NeuQuant) による高速 GIF エンコード。
/// プロセス起動ゼロ、シンプルな量子化で爆速。フレームはスプールから 1 枚ずつ読む。
pub fn encode_gif_fast(
    video: &SpooledVideo,
    fps: u32,
    output_path: &Path,
    max_size_bytes: Option<u64>,
) -> Result<()> {
    use image::codecs::gif::{GifEncoder, Repeat};
    use image::imageops::FilterType;
    use image::{Delay, Frame};

    check_video(video)?;
    let (fw, fh) = (video.width, video.height);

    // GIF のフレーム遅延は 1/100 秒単位
    let delay_cs = (100.0 / fps as f64).round() as u32;
    let delay = Delay::from_numer_denom_ms(delay_cs * 10, 1);

    for &scale in GIF_SCALE_STEPS {
        let (w, h) = scaled_size(video, scale);
        log::info!(
            "Encoding GIF (fast/NeuQuant): {}x{} (scale {:.0}%), {} frames @ {} fps",
            w, h, scale * 100.0, video.frame_count, fps,
        );

        let file = std::fs::File::create(output_path)
            .with_context(|| format!("Failed to create {}", output_path.display()))?;
        let mut encoder = GifEncoder::new_with_speed(file, 10);
        encoder
            .set_repeat(Repeat::Infinite)
            .context("Failed to set GIF repeat")?;

        for data in video.frames()? {
            let data = data?;
            let img = if w == fw && h == fh {
                RgbaImage::from_raw(fw, fh, data).context("Failed to create image buffer")?
            } else {
                let view = ImageBuffer::<image::Rgba<u8>, &[u8]>::from_raw(fw, fh, &data[..])
                    .context("Failed to create image buffer")?;
                image::imageops::resize(&view, w, h, FilterType::Triangle)
            };
            encoder
                .encode_frame(Frame::from_parts(img, 0, 0, delay))
                .context("Failed to encode GIF frame")?;
        }
        drop(encoder);

        if exceeds_limit(output_path, max_size_bytes, scale) {
            continue;
        }
        break;
    }

    log::info!("GIF encoding (fast) complete: {}", output_path.display());
    Ok(())
}

/// Encode video in the given format.
pub fn encode_video(
    ffmpeg_path: &Path,
    video: &SpooledVideo,
    fps: u32,
    output_path: &Path,
    max_size_bytes: Option<u64>,
    format: &str,
    gif_mode: GifQualityMode,
    audio: Option<&Path>,
) -> Result<()> {
    match format.to_uppercase().as_str() {
        "MP4" => encode_mp4(ffmpeg_path, video, fps, output_path, max_size_bytes, audio),
        "GIF" => match gif_mode {
            GifQualityMode::Quality => encode_gif(video, fps, output_path, max_size_bytes),
            GifQualityMode::Fast => encode_gif_fast(video, fps, output_path, max_size_bytes),
        },
        "WEBM" => encode_webm(ffmpeg_path, video, fps, output_path, max_size_bytes, audio),
        _ => anyhow::bail!("Unsupported video format: {}", format),
    }
}
