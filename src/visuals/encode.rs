//! The bounded step: decode a picture and re-encode it from its pixels only.
//!
//! [`encode_source`] is a pure function of the source bytes. It runs inside
//! the separate, short-lived `nostromo-visual-encode` process, which the
//! daemon starts with [`run_encoder`] (the source file is the child's stdin,
//! its environment is empty, its working directory a fresh private folder,
//! its CPU, memory, file size and descriptor counts are limited, and it is
//! killed after 15 seconds).
//!
//! Re-encoding from a fresh pixel buffer is what drops every EXIF, XMP, ICC,
//! comment and PNG ancillary block: the encoders are given pixels and a
//! quality, nothing else. A source colour profile is dropped, not converted:
//! pixels are treated as sRGB.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::imageops::FilterType;
use image::metadata::Orientation;
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat, ImageReader, Limits,
    Rgb, RgbImage,
};
use tokio::io::AsyncReadExt;

use super::sniff::{sniff, SourceKind};
use super::{
    Refusal, CANNOT_FIT, DECODE_FAILED, ENCODER_MISSING, MAX_DELIVERED_BYTES, MAX_EDGE_PX,
    MAX_SOURCE_BYTES, MAX_SOURCE_PIXELS, SOURCE_TOO_LARGE, TOO_MANY_PIXELS,
};

/// The encoder program, next to the daemon executable.
pub const ENCODER_BIN: &str = "nostromo-visual-encode";
/// Wall time the daemon gives the child.
pub const CHILD_WALL_TIME: Duration = Duration::from_secs(15);
const MIN_EDGE_PX: u32 = 512;
const JPEG_QUALITIES: [u8; 3] = [85, 72, 60];
const HEADER_LEN: usize = 9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Media {
    Png,
    Jpeg,
}

impl Media {
    pub fn as_str(self) -> &'static str {
        match self {
            Media::Png => "image/png",
            Media::Jpeg => "image/jpeg",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Media::Png => "png",
            Media::Jpeg => "jpg",
        }
    }

    fn byte(self) -> u8 {
        match self {
            Media::Png => 1,
            Media::Jpeg => 2,
        }
    }

    fn from_byte(b: u8) -> Option<Self> {
        match b {
            1 => Some(Media::Png),
            2 => Some(Media::Jpeg),
            _ => None,
        }
    }

    fn images_type(self) -> crate::ipc::act::images::ImageMediaType {
        match self {
            Media::Png => crate::ipc::act::images::ImageMediaType::Png,
            Media::Jpeg => crate::ipc::act::images::ImageMediaType::Jpeg,
        }
    }
}

/// The picture to deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Encoded {
    pub width: u32,
    pub height: u32,
    pub media: Media,
    pub bytes: Vec<u8>,
}

/// The delivered-size cap. A test seam lowers it through an environment
/// variable, compiled only for tests.
pub fn delivered_cap() -> usize {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(n) = std::env::var("NOSTROMO_VISUAL_ENCODE_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        return n;
    }
    MAX_DELIVERED_BYTES
}

// ── the pipeline (runs in the child) ─────────────────────────────────────────

/// Sniff, bound, decode, orient, scale and re-encode `data` (at most
/// `max_bytes` out). `work_dir` is a private folder for a HEIC conversion.
pub fn encode_source(data: &[u8], max_bytes: usize, work_dir: &Path) -> Result<Encoded, Refusal> {
    if data.len() as u64 > MAX_SOURCE_BYTES {
        return Err(SOURCE_TOO_LARGE);
    }
    let kind = sniff(data)?;
    let heic_png;
    let (bytes, format, prefer_png) = match kind {
        SourceKind::Png => (data, ImageFormat::Png, true),
        SourceKind::Jpeg => (data, ImageFormat::Jpeg, false),
        SourceKind::Heic => {
            heic_png = heic_to_png(data, work_dir)?;
            (&heic_png[..], ImageFormat::Png, false)
        }
    };

    // The header says how big it is before anything is decoded.
    let (w, h) = ImageReader::with_format(Cursor::new(bytes), format)
        .into_dimensions()
        .map_err(|_| DECODE_FAILED)?;
    if u64::from(w) * u64::from(h) > MAX_SOURCE_PIXELS {
        return Err(TOO_MANY_PIXELS);
    }

    let mut limits = Limits::default();
    limits.max_image_width = Some(20_000);
    limits.max_image_height = Some(20_000);
    limits.max_alloc = Some(512 * 1024 * 1024);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|_| DECODE_FAILED)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|_| DECODE_FAILED)?;
    img.apply_orientation(orientation);

    fit(&img, prefer_png, max_bytes)
}

fn fit(img: &DynamicImage, prefer_png: bool, max_bytes: usize) -> Result<Encoded, Refusal> {
    let longest = img.width().max(img.height());
    let mut edge = longest.min(MAX_EDGE_PX);
    let mut try_png = prefer_png;
    loop {
        let scaled = scale_to(img, edge);
        let (width, height) = (scaled.width(), scaled.height());
        if try_png {
            try_png = false;
            let bytes = encode_png(&scaled)?;
            if bytes.len() <= max_bytes {
                return Ok(Encoded {
                    width,
                    height,
                    media: Media::Png,
                    bytes,
                });
            }
        }
        for quality in JPEG_QUALITIES {
            let bytes = encode_jpeg(&scaled, quality)?;
            if bytes.len() <= max_bytes {
                return Ok(Encoded {
                    width,
                    height,
                    media: Media::Jpeg,
                    bytes,
                });
            }
        }
        let next = (f64::from(edge) * 0.75) as u32;
        if next < MIN_EDGE_PX {
            return Err(CANNOT_FIT);
        }
        edge = next;
    }
}

/// Scale so the longest edge is `edge` (never up).
fn scale_to(img: &DynamicImage, edge: u32) -> DynamicImage {
    let (w, h) = (img.width(), img.height());
    let longest = w.max(h);
    if edge >= longest {
        return img.clone();
    }
    let scale =
        |n: u32| ((f64::from(n) * f64::from(edge) / f64::from(longest)).round() as u32).max(1);
    img.resize_exact(scale(w), scale(h), FilterType::Lanczos3)
}

fn encode_png(img: &DynamicImage) -> Result<Vec<u8>, Refusal> {
    let (w, h) = (img.width(), img.height());
    let mut out = Vec::new();
    let encoder =
        PngEncoder::new_with_quality(&mut out, CompressionType::Best, PngFilter::Adaptive);
    if img.color().has_alpha() {
        encoder.write_image(img.to_rgba8().as_raw(), w, h, ExtendedColorType::Rgba8)
    } else {
        encoder.write_image(img.to_rgb8().as_raw(), w, h, ExtendedColorType::Rgb8)
    }
    .map_err(|_| DECODE_FAILED)?;
    Ok(out)
}

fn encode_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>, Refusal> {
    let rgb = flatten_on_white(img);
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|_| DECODE_FAILED)?;
    Ok(out)
}

fn flatten_on_white(img: &DynamicImage) -> RgbImage {
    let rgba = img.to_rgba8();
    let mut out = RgbImage::new(rgba.width(), rgba.height());
    for (x, y, p) in rgba.enumerate_pixels() {
        let a = u32::from(p[3]);
        let blend = |c: u8| ((u32::from(c) * a + 255 * (255 - a) + 127) / 255) as u8;
        out.put_pixel(x, y, Rgb([blend(p[0]), blend(p[1]), blend(p[2])]));
    }
    out
}

// ── HEIC (macOS only: `sips`, inside the child's private folder) ─────────────

#[cfg(not(target_os = "macos"))]
fn heic_to_png(_data: &[u8], _work_dir: &Path) -> Result<Vec<u8>, Refusal> {
    Err(super::HEIC_NEEDS_MAC)
}

/// The largest picture a HEIC claims, from its `ispe` boxes (20 bytes each:
/// size 0x14, `ispe`, version and flags, width, height). `None`: none found.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn heic_largest_claim(data: &[u8]) -> Option<u64> {
    const NEEDLE: [u8; 8] = [0, 0, 0, 0x14, b'i', b's', b'p', b'e'];
    let mut largest: Option<u64> = None;
    let mut at = 0;
    while let Some(pos) = data[at..].windows(8).position(|w| w == NEEDLE) {
        let start = at + pos + 12;
        if let Some(b) = data.get(start..start + 8) {
            let w = u64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
            let h = u64::from(u32::from_be_bytes([b[4], b[5], b[6], b[7]]));
            largest = Some(largest.map_or(w * h, |l| l.max(w * h)));
        }
        at += pos + 8;
    }
    largest
}

#[cfg(target_os = "macos")]
fn heic_to_png(data: &[u8], work_dir: &Path) -> Result<Vec<u8>, Refusal> {
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;

    // Size (already capped) and pixels, before `sips` sees a byte.
    match heic_largest_claim(data) {
        Some(px) if px > MAX_SOURCE_PIXELS => return Err(TOO_MANY_PIXELS),
        Some(_) => {}
        None => return Err(DECODE_FAILED),
    }
    let source = work_dir.join("source.heic");
    let out_png = work_dir.join("out.png");
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&source)
            .map_err(|_| DECODE_FAILED)?;
        f.write_all(data).map_err(|_| DECODE_FAILED)?;
        drop(f);
        let mut child = std::process::Command::new("/usr/bin/sips")
            .args(["-s", "format", "png", "--out", "out.png", "source.heic"])
            .current_dir(work_dir)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| DECODE_FAILED)?;
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(DECODE_FAILED);
                }
            }
        };
        if !status.success() {
            return Err(DECODE_FAILED);
        }
        let mut png = Vec::new();
        std::fs::File::open(&out_png)
            .map_err(|_| DECODE_FAILED)?
            .take(MAX_SOURCE_BYTES + 1)
            .read_to_end(&mut png)
            .map_err(|_| DECODE_FAILED)?;
        if png.len() as u64 > MAX_SOURCE_BYTES {
            return Err(SOURCE_TOO_LARGE);
        }
        Ok(png)
    })();
    let _ = std::fs::remove_file(&source);
    let _ = std::fs::remove_file(&out_png);
    result
}

// ── the child's side of the pipe ─────────────────────────────────────────────

/// The encoder process: stdin in, stdout out, a refusal as the exit code.
pub fn child_main() -> i32 {
    use std::io::{Read, Write};
    apply_child_limits();
    let mut data = Vec::new();
    if std::io::stdin()
        .lock()
        .take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut data)
        .is_err()
    {
        return i32::from(DECODE_FAILED.exit_code());
    }
    let work_dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match encode_source(&data, delivered_cap(), &work_dir) {
        Ok(e) => {
            let mut out = Vec::with_capacity(HEADER_LEN + e.bytes.len());
            out.extend_from_slice(&e.width.to_le_bytes());
            out.extend_from_slice(&e.height.to_le_bytes());
            out.push(e.media.byte());
            out.extend_from_slice(&e.bytes);
            let mut stdout = std::io::stdout().lock();
            if stdout
                .write_all(&out)
                .and_then(|()| stdout.flush())
                .is_err()
            {
                return i32::from(DECODE_FAILED.exit_code());
            }
            0
        }
        Err(r) => i32::from(r.exit_code()),
    }
}

fn apply_child_limits() {
    fn set(resource: impl FnOnce(&libc::rlimit) -> libc::c_int, value: u64) {
        let lim = libc::rlimit {
            rlim_cur: value as libc::rlim_t,
            rlim_max: value as libc::rlim_t,
        };
        let _ = resource(&lim);
    }
    // SAFETY: setrlimit reads a fully initialised struct and touches no memory.
    unsafe {
        set(|l| libc::setrlimit(libc::RLIMIT_CPU, l), 10);
        set(|l| libc::setrlimit(libc::RLIMIT_FSIZE, l), 64 * 1024 * 1024);
        set(|l| libc::setrlimit(libc::RLIMIT_NOFILE, l), 16);
        set(|l| libc::setrlimit(libc::RLIMIT_CORE, l), 0);
        // macOS does not enforce RLIMIT_AS: the pixel cap and the decoder's
        // limits bound memory there.
        #[cfg(target_os = "linux")]
        set(|l| libc::setrlimit(libc::RLIMIT_AS, l), 1024 * 1024 * 1024);
    }
}

// ── the daemon's side ────────────────────────────────────────────────────────

/// Where the encoder program is: next to this executable, symlinks resolved
/// first (`~/.local/bin/nostromd` may link into `~/.cargo/bin`), then as
/// invoked. Under tests cargo puts the test executable deeper than the
/// binaries, so a few folders up are searched too.
pub fn encoder_path() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.canonicalize()
        .ok()
        .and_then(|real| encoder_beside(&real))
        .or_else(|| encoder_beside(&exe))
}

fn encoder_beside(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    #[cfg(any(test, feature = "test-support"))]
    return dir
        .ancestors()
        .take(6)
        .map(|d| d.join(ENCODER_BIN))
        .find(|p| p.is_file());
    #[cfg(not(any(test, feature = "test-support")))]
    Some(dir.join(ENCODER_BIN)).filter(|p| p.is_file())
}

/// Run the encoder on an already opened source file. A missing encoder is
/// `encoder_missing`; any trouble with the child itself (not startable, killed,
/// late, garbled output) is `decode_failed`.
pub async fn run_encoder(source: std::fs::File) -> Result<Encoded, Refusal> {
    run_encoder_at(encoder_path(), source).await
}

async fn run_encoder_at(bin: Option<PathBuf>, source: std::fs::File) -> Result<Encoded, Refusal> {
    let bin = bin.ok_or(ENCODER_MISSING)?;
    run_child(&bin, source).await
}

async fn run_child(bin: &Path, source: std::fs::File) -> Result<Encoded, Refusal> {
    let cap = delivered_cap();
    // A fresh private folder (mode 0700), removed when `work` drops: on every
    // exit path, including the kill below.
    let work = tempfile::Builder::new()
        .prefix("nostromo-visual-")
        .tempdir()
        .map_err(|_| DECODE_FAILED)?;
    let mut command = tokio::process::Command::new(bin);
    command.env_clear();
    // The test seam for the delivered-size cap reaches the child too.
    #[cfg(any(test, feature = "test-support"))]
    if let Some(v) = std::env::var_os("NOSTROMO_VISUAL_ENCODE_MAX_BYTES") {
        command.env("NOSTROMO_VISUAL_ENCODE_MAX_BYTES", v);
    }
    // Its own process group, so the kill below takes anything it started (`sips`) with it.
    let mut child = command
        .process_group(0)
        .current_dir(work.path())
        .stdin(Stdio::from(source))
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| DECODE_FAILED)?;
    let group = child.id();
    // Declared after `child`, so on any drop (the 15 s timeout, the caller's own bound, a
    // cancelled task) it kills the group while the encoder is still unreaped and its pid
    // cannot have been reused.
    let guard = GroupGuard(AtomicU32::new(group.unwrap_or(0)));
    let mut stdout = child.stdout.take().ok_or(DECODE_FAILED)?;
    let limit = (cap + HEADER_LEN + 1) as u64;

    let run = async {
        let mut out = Vec::new();
        (&mut stdout)
            .take(limit)
            .read_to_end(&mut out)
            .await
            .map_err(|_| DECODE_FAILED)?;
        if out.len() > cap + HEADER_LEN {
            return Err(DECODE_FAILED);
        }
        let status = child.wait().await.map_err(|_| DECODE_FAILED)?;
        // Reaped: the pid may be reused from here on, so the guard must not signal it.
        guard.0.store(0, Ordering::SeqCst);
        Ok((out, status))
    };
    let outcome = tokio::time::timeout(CHILD_WALL_TIME, run).await;
    // Unless the child exited and was reaped, kill its whole group, before `work` is removed.
    guard.fire();
    let result = match outcome {
        Ok(Ok((out, status))) => match status.code() {
            Some(0) => parse_child_output(&out, cap),
            Some(code) => Err(Refusal::from_exit_code(code)),
            None => {
                // Killed by a signal: its group may still hold what it started.
                if let Some(pid) = group {
                    kill_group(pid);
                }
                Err(DECODE_FAILED)
            }
        },
        Ok(Err(refusal)) => Err(refusal),
        Err(_) => Err(DECODE_FAILED),
    };
    // Whatever happened, the child does not outlive the call.
    let _ = child.kill().await;
    result
}

/// Kills the encoder's process group on drop unless disarmed (the encoder was reaped).
struct GroupGuard(AtomicU32);

impl GroupGuard {
    fn fire(&self) {
        // 0 is disarmed (and `kill_group` never signals group 0 or 1 anyway).
        let pid = self.0.swap(0, Ordering::SeqCst);
        if pid != 0 {
            kill_group(pid);
        }
    }
}

impl Drop for GroupGuard {
    fn drop(&mut self) {
        self.fire();
    }
}

/// SIGKILL every process in the group led by `pid` (the encoder and whatever it started).
pub fn kill_group(pid: u32) {
    if let Ok(pgid) = i32::try_from(pid) {
        if pgid > 1 {
            // SAFETY: killpg only sends a signal; a gone group is ESRCH, ignored.
            unsafe { libc::killpg(pgid, libc::SIGKILL) };
        }
    }
}

/// Check what the child wrote: header, media byte, the signature and header
/// dimensions of the picture, every bound.
pub fn parse_child_output(buf: &[u8], cap: usize) -> Result<Encoded, Refusal> {
    if buf.len() <= HEADER_LEN || buf.len() > HEADER_LEN + cap {
        return Err(DECODE_FAILED);
    }
    let width = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let height = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let media = Media::from_byte(buf[8]).ok_or(DECODE_FAILED)?;
    let bytes = &buf[HEADER_LEN..];
    let in_range = |n: u32| (1..=MAX_EDGE_PX).contains(&n);
    if !in_range(width) || !in_range(height) {
        return Err(DECODE_FAILED);
    }
    match crate::ipc::act::images::dimensions(media.images_type(), bytes) {
        Some((w, h)) if w == width && h == height => Ok(Encoded {
            width,
            height,
            media,
            bytes: bytes.to_vec(),
        }),
        _ => Err(DECODE_FAILED),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png_bytes(w: u32, h: u32, alpha: bool) -> Vec<u8> {
        let img = if alpha {
            DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
                w,
                h,
                image::Rgba([10, 20, 30, 128]),
            ))
        } else {
            DynamicImage::ImageRgb8(RgbImage::from_pixel(w, h, Rgb([10, 20, 30])))
        };
        encode_png(&img).unwrap()
    }

    #[test]
    fn a_small_png_stays_a_png_with_its_size() {
        let src = png_bytes(40, 20, true);
        let e = encode_source(&src, MAX_DELIVERED_BYTES, Path::new(".")).unwrap();
        assert_eq!((e.media, e.width, e.height), (Media::Png, 40, 20));
        assert!(parse_child_output(&wire(&e), MAX_DELIVERED_BYTES).is_ok());
    }

    #[test]
    fn a_wide_picture_is_scaled_to_2048() {
        let src = png_bytes(4096, 8, false);
        let e = encode_source(&src, MAX_DELIVERED_BYTES, Path::new(".")).unwrap();
        assert_eq!(e.width, 2048);
        assert_eq!(e.height, 4);
    }

    #[test]
    fn a_png_over_the_cap_becomes_a_jpeg_and_hopeless_is_cannot_fit() {
        let noisy = {
            let mut x = 0x2545_F491_4F6C_DD1Du64;
            let raw: Vec<u8> = (0..300 * 300 * 3)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    (x >> 24) as u8
                })
                .collect();
            DynamicImage::ImageRgb8(RgbImage::from_raw(300, 300, raw).unwrap())
        };
        let src = encode_png(&noisy).unwrap();
        // a cap the PNG cannot meet but a JPEG can
        let png_len = encode_source(&src, usize::MAX, Path::new("."))
            .unwrap()
            .bytes
            .len();
        let e = encode_source(&src, png_len - 1, Path::new(".")).unwrap();
        assert_eq!(e.media, Media::Jpeg);
        assert_eq!(encode_source(&src, 10, Path::new(".")), Err(CANNOT_FIT));
    }

    #[test]
    fn a_header_claiming_too_many_pixels_is_refused_before_decoding() {
        let mut src = png_bytes(8, 8, false);
        src[16..20].copy_from_slice(&30_000u32.to_be_bytes());
        src[20..24].copy_from_slice(&30_000u32.to_be_bytes());
        // a real bomb header is well formed: fix the chunk's CRC
        let crc = crate::ipc::act::images::crc32(&src[12..29]);
        src[29..33].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            encode_source(&src, MAX_DELIVERED_BYTES, Path::new(".")),
            Err(TOO_MANY_PIXELS)
        );
    }

    #[test]
    fn child_output_is_checked() {
        let e =
            encode_source(&png_bytes(4, 4, false), MAX_DELIVERED_BYTES, Path::new(".")).unwrap();
        let good = wire(&e);
        assert!(parse_child_output(&good, MAX_DELIVERED_BYTES).is_ok());
        assert_eq!(parse_child_output(&good, 10), Err(DECODE_FAILED));
        assert_eq!(
            parse_child_output(b"garbage-garbage", 1000),
            Err(DECODE_FAILED)
        );
        let mut wrong_dims = good.clone();
        wrong_dims[0] = 9;
        assert_eq!(
            parse_child_output(&wrong_dims, MAX_DELIVERED_BYTES),
            Err(DECODE_FAILED)
        );
        let mut wrong_media = good;
        wrong_media[8] = 2;
        assert_eq!(
            parse_child_output(&wrong_media, MAX_DELIVERED_BYTES),
            Err(DECODE_FAILED)
        );
    }

    #[test]
    fn heic_claims_come_from_ispe_boxes() {
        let mut v = vec![0u8; 5];
        v.extend_from_slice(&[0, 0, 0, 0x14, b'i', b's', b'p', b'e', 0, 0, 0, 0]);
        v.extend_from_slice(&40_000u32.to_be_bytes());
        v.extend_from_slice(&40_000u32.to_be_bytes());
        assert_eq!(heic_largest_claim(&v), Some(1_600_000_000));
        assert_eq!(heic_largest_claim(b"nothing here"), None);
    }

    #[tokio::test]
    async fn a_missing_encoder_is_reported_as_missing_not_as_a_bad_picture() {
        let source = std::fs::File::open("/dev/null").unwrap();
        let refusal = run_encoder_at(None, source).await.unwrap_err();
        assert_eq!(refusal, crate::visuals::ENCODER_MISSING);
        assert_eq!(refusal.code, "encoder_missing");
        assert!(refusal.detail.contains(ENCODER_BIN), "{}", refusal.detail);
    }

    fn wire(e: &Encoded) -> Vec<u8> {
        let mut out = e.width.to_le_bytes().to_vec();
        out.extend_from_slice(&e.height.to_le_bytes());
        out.push(e.media.byte());
        out.extend_from_slice(&e.bytes);
        out
    }

    #[test]
    fn kill_group_takes_the_grandchild_too() {
        use std::os::unix::process::CommandExt;
        // A shell in its own group that starts a long sleeper and prints its pid.
        let mut sh = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 60 & echo $!; wait"])
            .process_group(0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(sh.stdout.take().unwrap()),
            &mut line,
        )
        .unwrap();
        let sleeper: i32 = line.trim().parse().unwrap();
        // SAFETY: signal 0 only probes.
        assert_eq!(unsafe { libc::kill(sleeper, 0) }, 0, "sleeper is running");
        kill_group(sh.id());
        let _ = sh.wait();
        let mut gone = false;
        for _ in 0..100 {
            // SAFETY: signal 0 only probes. A killed, orphaned sleeper is reaped by init.
            if unsafe { libc::kill(sleeper, 0) } != 0 {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(gone, "the sleeper outlived the group kill");
    }

    #[tokio::test]
    async fn dropping_run_child_mid_run_kills_the_group_before_the_folder_goes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("record");
        let stub = dir.path().join("stub.sh");
        // Records its working folder and a grandchild sleeper's pid, then waits.
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\nsleep 60 &\necho \"$!\" > {r}.tmp\npwd >> {r}.tmp\nmv {r}.tmp {r}\nwait\n",
                r = record.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let source = std::fs::File::open("/dev/null").unwrap();
        // The caller's own bound, shorter than the child.
        let outcome =
            tokio::time::timeout(Duration::from_millis(1500), run_child(&stub, source)).await;
        assert!(outcome.is_err(), "the bound fired while the child ran");
        let text = std::fs::read_to_string(&record).expect("the stub ran");
        let mut lines = text.lines();
        let sleeper: i32 = lines.next().unwrap().parse().unwrap();
        let work = PathBuf::from(lines.next().unwrap());
        assert!(!work.exists(), "the folder is removed on cancellation");
        let mut gone = false;
        for _ in 0..100 {
            // SAFETY: signal 0 only probes. A killed, orphaned sleeper is reaped by init.
            if unsafe { libc::kill(sleeper, 0) } != 0 {
                gone = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(gone, "the grandchild outlived the cancelled call");
    }
}
