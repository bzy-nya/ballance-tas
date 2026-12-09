//! Offline media packer: converts `Textures/`, `Sounds/`, `Text/`, and `Bin/`
//! into `runtime/resource.pack` (lossless PNG + Ogg Vorbis + Deflate).
use ballance_core::{
    Error, Result,
    resources::media_pack::{MediaCodec, MediaPack, RESOURCE_PACK_FILENAME, deflate_bytes},
};
use ballance_host::scene::media::Sound;
use image::{
    ImageEncoder,
    codecs::{
        jpeg::JpegEncoder,
        png::{CompressionType, FilterType, PngEncoder},
    },
};
use rayon::prelude::*;
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

const MEDIA_DIRS: &[&str] = &["Textures", "Sounds", "Text", "Bin"];

pub(crate) fn pack_resources(root: &Path, destination: &Path) -> Result<()> {
    let mut sources = Vec::new();
    for dir in MEDIA_DIRS {
        let path = root.join(dir);
        if path.is_dir() {
            collect_files(root, &path, &mut sources)?;
        }
    }
    sources.sort_by(|a, b| a.0.to_ascii_lowercase().cmp(&b.0.to_ascii_lowercase()));

    let has_libvorbis = ffmpeg_supports_libvorbis()?;
    let temp_counter = AtomicUsize::new(0);
    let raw_total = AtomicUsize::new(0);
    let packed_total = AtomicUsize::new(0);

    let items: Result<Vec<(String, MediaCodec, Vec<u8>)>> = sources
        .par_iter()
        .map(|(relative, abs_path)| {
            let ext = abs_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let raw_len = fs::metadata(abs_path)
                .map_err(|e| Error(format!("{}: {e}", abs_path.display())))?
                .len() as usize;
            raw_total.fetch_add(raw_len, Ordering::Relaxed);

            let (codec, payload) = match ext.as_str() {
                "bmp" | "tga" => {
                    if relative.to_ascii_lowercase().starts_with("textures/sky/") {
                        (MediaCodec::Jpeg, encode_sky_jpeg(abs_path)?)
                    } else {
                        (MediaCodec::Png, encode_png(abs_path)?)
                    }
                }
                "wav" => {
                    let id = temp_counter.fetch_add(1, Ordering::Relaxed);
                    (
                        MediaCodec::OggVorbis,
                        encode_ogg_vorbis(abs_path, has_libvorbis, id)?,
                    )
                }
                "avi" | "txt" => {
                    let raw = fs::read(abs_path)
                        .map_err(|e| Error(format!("{}: {e}", abs_path.display())))?;
                    let deflated = deflate_bytes(&raw)?;
                    if deflated.len() < raw.len() {
                        (MediaCodec::Deflate, deflated)
                    } else {
                        (MediaCodec::Raw, raw)
                    }
                }
                _ => {
                    let raw = fs::read(abs_path)
                        .map_err(|e| Error(format!("{}: {e}", abs_path.display())))?;
                    (MediaCodec::Raw, raw)
                }
            };
            packed_total.fetch_add(payload.len(), Ordering::Relaxed);
            Ok((relative.clone(), codec, payload))
        })
        .collect();

    let items = items?;
    let out_path = destination.join(RESOURCE_PACK_FILENAME);
    MediaPack::write(&out_path, &items)?;
    let raw_mb = raw_total.load(Ordering::Relaxed) as f64 / 1_048_576.0;
    let out_mb = fs::metadata(&out_path)
        .map(|m| m.len() as f64 / 1_048_576.0)
        .unwrap_or(0.0);
    eprintln!(
        "transfer: packed {} media files ({raw_mb:.2} MiB -> {out_mb:.2} MiB) to {}",
        items.len(),
        out_path.display()
    );
    Ok(())
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    let mut entries = fs::read_dir(dir)
        .map_err(|e| Error(format!("{}: {e}", dir.display())))?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| Error(format!("{}: {e}", dir.display())))?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let kind = entry
            .file_type()
            .map_err(|e| Error(format!("{}: {e}", entry.path().display())))?;
        let path = entry.path();
        if kind.is_dir() {
            collect_files(root, &path, out)?;
        } else if kind.is_file()
            && path.extension().is_some_and(|ext| {
                ["bmp", "tga", "wav", "avi", "txt"]
                    .iter()
                    .any(|wanted| ext.eq_ignore_ascii_case(wanted))
            })
        {
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_str()
                .ok_or_else(|| Error(format!("non-UTF8 path: {}", path.display())))?
                .replace('\\', "/");
            out.push((relative, path));
        }
    }
    Ok(())
}

fn encode_png(path: &Path) -> Result<Vec<u8>> {
    let img = image::open(path).map_err(|e| Error(format!("{}: {e}", path.display())))?;
    let mut out = Vec::new();
    let encoder =
        PngEncoder::new_with_quality(&mut out, CompressionType::Best, FilterType::Adaptive);
    let has_alpha = img.color().has_alpha();
    if has_alpha {
        let rgba = img.to_rgba8();
        encoder
            .write_image(
                rgba.as_raw(),
                rgba.width(),
                rgba.height(),
                image::ExtendedColorType::Rgba8,
            )
            .map_err(|e| Error(format!("{}: {e}", path.display())))?;
    } else {
        let rgb = img.to_rgb8();
        encoder
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )
            .map_err(|e| Error(format!("{}: {e}", path.display())))?;
    }
    // Verify lossless pixel roundtrip against original RGBA8 view.
    let decoded = image::load_from_memory(&out)
        .map_err(|e| Error(format!("verify PNG {}: {e}", path.display())))?;
    if decoded.into_rgba8().into_raw() != img.into_rgba8().into_raw() {
        return Err(Error(format!(
            "PNG roundtrip pixel mismatch for {}",
            path.display()
        )));
    }
    Ok(out)
}

fn encode_sky_jpeg(path: &Path) -> Result<Vec<u8>> {
    let img = image::open(path).map_err(|e| Error(format!("{}: {e}", path.display())))?;
    let rgb = img.to_rgb8();
    let mut out = Vec::new();
    let mut encoder = JpegEncoder::new_with_quality(&mut out, 90);
    encoder
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| Error(format!("{}: {e}", path.display())))?;
    let decoded = image::load_from_memory(&out)
        .map_err(|e| Error(format!("verify JPEG {}: {e}", path.display())))?;
    if (decoded.width(), decoded.height()) != (rgb.width(), rgb.height()) {
        return Err(Error(format!(
            "JPEG dimension mismatch for {}",
            path.display()
        )));
    }
    Ok(out)
}

fn ffmpeg_supports_libvorbis() -> Result<bool> {
    let output = Command::new("ffmpeg")
        .args(["-hide_banner", "-encoders"])
        .output()
        .map_err(|e| Error(format!("ffmpeg is required to encode Ogg Vorbis: {e}")))?;
    if !output.status.success() {
        return Err(Error("ffmpeg -encoders failed".into()));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.contains("libvorbis"))
}

fn encode_ogg_vorbis(path: &Path, has_libvorbis: bool, id: usize) -> Result<Vec<u8>> {
    let raw = fs::read(path).map_err(|e| Error(format!("{}: {e}", path.display())))?;
    let mut original = Sound::default();
    if !original.load_wave(b"orig.wav".to_vec(), &raw) {
        return Err(Error(format!("invalid WAV header in {}", path.display())));
    }
    let expected_ms = original.duration_ms as u32;

    let temp = std::env::temp_dir().join(format!(
        "ballance-transfer-{}-{id}.ogg",
        std::process::id()
    ));
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-v", "error", "-i"]).arg(path);
    if has_libvorbis {
        cmd.args(["-c:a", "libvorbis", "-q:a", "6"]);
    } else {
        // FFmpeg's built-in Vorbis encoder requires 2 channels.
        cmd.args(["-ac", "2", "-c:a", "vorbis", "-strict", "-2", "-q:a", "6"]);
    }
    cmd.args(["-metadata", &format!("BALLANCE_DURATION_MS={expected_ms}")]);
    cmd.arg(&temp);
    let output = cmd
        .output()
        .map_err(|e| Error(format!("failed to invoke ffmpeg for {}: {e}", path.display())))?;
    if !output.status.success() {
        let _ = fs::remove_file(&temp);
        return Err(Error(format!(
            "ffmpeg failed on {}: {}",
            path.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let bytes = fs::read(&temp).map_err(|e| Error(format!("{}: {e}", temp.display())))?;
    let _ = fs::remove_file(&temp);

    // Verify `Sound::load_wave` parses the exact original WAV duration.
    let mut probe = Sound::default();
    if !probe.load_wave(b"probe.wav".to_vec(), &bytes) || probe.duration_ms != original.duration_ms {
        return Err(Error(format!(
            "encoded Ogg Vorbis for {} duration {}ms != original {}ms",
            path.display(),
            probe.duration_ms,
            original.duration_ms
        )));
    }
    Ok(bytes)
}
