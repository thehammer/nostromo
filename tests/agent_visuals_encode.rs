//! Agent visuals, Mac side (V-S1 D1): the encoder child and its parent-side
//! check, tested from the outside.
//!
//! The child (`nostromo-visual-encode`) takes a picture on stdin and writes
//! `width u32 LE, height u32 LE, media byte, bytes` on stdout; a refusal is its
//! exit code (10 source_too_large, 11 unsupported_type, 12 animated,
//! 13 too_many_pixels, 14 cannot_fit, 15 decode_failed, 16 HEIC needs a Mac).
//! The contract is `docs/agent-visuals.md` ("The encoder").
//!
//! Every source picture here is generated in-process by `tests/support/visual_sources.rs` (mod `make`):
//! no binary fixture is committed, and what each source carries (EXIF, XMP, ICC,
//! comments, PNG ancillary chunks) is visible in the test code.
//!
//! The pictures are small on purpose: the child runs in a debug build under a
//! 10 second CPU limit, so a 12 megapixel noisy source would test the limit
//! rather than the behaviour.

use std::fs::File;
use std::io::Write;
use std::process::{Command, Stdio};

use nostromo::visuals::encode::{parse_child_output, run_encoder, Media};
use nostromo::visuals::DECODE_FAILED;

const CHILD: &str = env!("CARGO_BIN_EXE_nostromo-visual-encode");
const ONE_MIB: usize = 1_048_576;

const EXIT_UNSUPPORTED_TYPE: i32 = 11;
const EXIT_ANIMATED: i32 = 12;
const EXIT_TOO_MANY_PIXELS: i32 = 13;
const EXIT_CANNOT_FIT: i32 = 14;

// ── generated sources ────────────────────────────────────────────────────────

#[path = "support/visual_sources.rs"]
mod make;

// ── running the child ────────────────────────────────────────────────────────

struct Run {
    code: Option<i32>,
    stdout: Vec<u8>,
}

/// The child as the daemon starts it: the source file as stdin, an empty
/// environment (plus `env`), a fresh working folder.
fn run_child_with(file_name: &str, source: &[u8], env: &[(&str, &str)]) -> Run {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(file_name);
    File::create(&path).unwrap().write_all(source).unwrap();
    let work = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(CHILD);
    cmd.env_clear()
        .current_dir(work.path())
        .stdin(Stdio::from(File::open(&path).unwrap()))
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.spawn().unwrap().wait_with_output().unwrap();
    Run {
        code: out.status.code(),
        stdout: out.stdout,
    }
}

fn run_child(source: &[u8]) -> Run {
    run_child_with("source.bin", source, &[])
}

/// What a success carries: dimensions, media byte and the picture's bytes.
struct Delivered {
    width: u32,
    height: u32,
    media: u8,
    bytes: Vec<u8>,
}

fn delivered(run: &Run) -> Delivered {
    assert_eq!(
        run.code,
        Some(0),
        "expected success, got exit {:?}",
        run.code
    );
    let out = &run.stdout;
    assert!(out.len() > 9, "header plus picture");
    Delivered {
        width: u32::from_le_bytes(out[0..4].try_into().unwrap()),
        height: u32::from_le_bytes(out[4..8].try_into().unwrap()),
        media: out[8],
        bytes: out[9..].to_vec(),
    }
}

/// The delivered picture decodes, in the format its media byte says, at the
/// dimensions its header says.
fn assert_decodes_as_announced(d: &Delivered) {
    let format = match d.media {
        1 => image::ImageFormat::Png,
        2 => image::ImageFormat::Jpeg,
        other => panic!("unknown media byte {other}"),
    };
    let img = image::load_from_memory_with_format(&d.bytes, format).expect("the output decodes");
    assert_eq!((img.width(), img.height()), (d.width, d.height));
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn png_chunk_names(png: &[u8]) -> Vec<String> {
    assert_eq!(&png[..8], &make::PNG_SIGNATURE, "a PNG signature");
    let mut at = 8;
    let mut names = Vec::new();
    while at + 8 <= png.len() {
        let len = u32::from_be_bytes(png[at..at + 4].try_into().unwrap()) as usize;
        names.push(String::from_utf8_lossy(&png[at + 4..at + 8]).to_string());
        at += 12 + len;
    }
    assert_eq!(at, png.len(), "the chunks tile the file exactly");
    names
}

/// The marker bytes of a JPEG's header segments, up to and including SOS.
fn jpeg_markers(jpeg: &[u8]) -> Vec<u8> {
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8], "a JPEG signature");
    let (mut at, mut markers) = (2, Vec::new());
    while at + 4 <= jpeg.len() {
        assert_eq!(jpeg[at], 0xFF, "a marker at {at}");
        let marker = jpeg[at + 1];
        markers.push(marker);
        if marker == 0xDA {
            break;
        }
        at += 2 + u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]) as usize;
    }
    markers
}

// ── metadata is dropped ──────────────────────────────────────────────────────

#[test]
fn a_jpeg_loses_its_exif_xmp_icc_iptc_and_comment_and_still_decodes() {
    let source = make::jpeg_with_segments(
        &make::jpeg(&make::smooth(8, 4)),
        &make::jpeg_metadata_segments(1),
    );
    // The fixture really carries what the contract names.
    for needle in [
        &b"Exif"[..],
        b"http://ns.adobe.com/xap",
        b"ICC_PROFILE",
        b"GPS",
        b"CanaryCam",
        b"canary-comment",
    ] {
        assert!(contains(&source, needle), "the source carries {needle:?}");
    }
    assert!(
        jpeg_markers(&source).contains(&0xFE),
        "the source has a COM segment"
    );

    let d = delivered(&run_child(&source));
    assert_eq!(d.media, 2, "a JPEG source stays a JPEG");
    assert_decodes_as_announced(&d);
    assert_eq!((d.width, d.height), (8, 4));

    for needle in [
        &b"Exif"[..],
        b"http://ns.adobe.com/xap",
        b"ICC_PROFILE",
        b"GPS",
        b"Photoshop",
        b"8BIM",
        b"CanaryCam",
        b"CanaryModel",
        b"canary",
    ] {
        assert!(
            !contains(&d.bytes, needle),
            "the output still carries {:?}",
            String::from_utf8_lossy(needle)
        );
    }
    let markers = jpeg_markers(&d.bytes);
    assert!(!markers.contains(&0xFE), "no COM segment: {markers:02X?}");
    assert!(
        !markers.iter().any(|m| (0xE1..=0xEF).contains(m)),
        "no APP1..APP15 segment: {markers:02X?}"
    );
}

#[test]
fn exif_orientation_is_applied_to_the_pixels() {
    // 2 x 1 source: orientations that turn it on its side come out 1 x 2.
    for (orientation, want) in [(1u16, (2, 1)), (3, (2, 1)), (6, (1, 2)), (8, (1, 2))] {
        let source = make::jpeg_with_segments(
            &make::jpeg(&make::smooth(2, 1)),
            &make::jpeg_metadata_segments(orientation),
        );
        let d = delivered(&run_child(&source));
        assert_decodes_as_announced(&d);
        assert_eq!(
            (d.width, d.height),
            want,
            "EXIF orientation {orientation} on a 2x1 source"
        );
    }
}

#[test]
fn a_png_loses_every_ancillary_chunk_and_stays_a_png() {
    let plain = make::png(&make::smooth(24, 12));
    let source = make::png_with_chunks(&plain, &make::png_metadata_chunks());
    let names = png_chunk_names(&source);
    for chunk in [
        "tEXt", "iTXt", "zTXt", "eXIf", "iCCP", "gAMA", "cHRM", "sRGB", "tIME", "pHYs",
    ] {
        assert!(
            names.iter().any(|n| n == chunk),
            "the source carries {chunk}"
        );
    }

    let d = delivered(&run_child(&source));
    assert_eq!(d.media, 1, "a PNG that fits stays a PNG");
    assert_decodes_as_announced(&d);
    assert_eq!((d.width, d.height), (24, 12));
    for name in png_chunk_names(&d.bytes) {
        assert!(
            matches!(name.as_str(), "IHDR" | "PLTE" | "tRNS" | "IDAT" | "IEND"),
            "the output carries a {name} chunk"
        );
    }
    assert!(!contains(&d.bytes, b"canary"));
}

#[test]
fn a_transparent_png_keeps_its_alpha() {
    let img = image::RgbaImage::from_pixel(10, 10, image::Rgba([10, 20, 30, 128]));
    let mut source = Vec::new();
    {
        use image::ImageEncoder;
        image::codecs::png::PngEncoder::new(&mut source)
            .write_image(img.as_raw(), 10, 10, image::ExtendedColorType::Rgba8)
            .unwrap();
    }
    let d = delivered(&run_child(&source));
    assert_eq!(d.media, 1);
    let out = image::load_from_memory_with_format(&d.bytes, image::ImageFormat::Png)
        .unwrap()
        .to_rgba8();
    assert_eq!(out.get_pixel(0, 0)[3], 128, "alpha survives");
}

// ── refusals by exit code ────────────────────────────────────────────────────

#[test]
fn a_decompression_bomb_header_is_refused_too_many_pixels_at_once() {
    let bomb = make::png_claiming(30_000, 30_000);
    assert!(bomb.len() < 200, "the bomb is a tiny file");
    let run = run_child(&bomb);
    assert_eq!(run.code, Some(EXIT_TOO_MANY_PIXELS));
    assert!(run.stdout.is_empty(), "a refusal writes nothing");
    // Refused from the header alone; no wall-clock bound (a loaded machine is slow, not wrong).
}

#[test]
fn an_apng_is_refused_animated() {
    let source = make::png_with_chunks(
        &make::png(&make::smooth(8, 8)),
        &[make::png_chunk(b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0])],
    );
    assert_eq!(run_child(&source).code, Some(EXIT_ANIMATED));
}

#[test]
fn gif_webp_tiff_pdf_svg_and_empty_files_are_unsupported() {
    let sources: [(&str, &[u8]); 8] = [
        (
            "gif",
            b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xff\xff\xff,\x00",
        ),
        ("webp", b"RIFF\x1a\x00\x00\x00WEBPVP8 \x0e\x00\x00\x00"),
        ("tiff little endian", b"II*\x00\x08\x00\x00\x00\x00\x00"),
        ("tiff big endian", b"MM\x00*\x00\x00\x00\x08\x00\x00"),
        ("pdf", b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n"),
        (
            "svg",
            b"<svg xmlns=\"http://www.w3.org/2000/svg\"><rect/></svg>",
        ),
        ("xml", b"<?xml version=\"1.0\"?><svg/>"),
        ("empty", b""),
    ];
    for (what, bytes) in sources {
        assert_eq!(
            run_child(bytes).code,
            Some(EXIT_UNSUPPORTED_TYPE),
            "{what} is unsupported_type"
        );
    }
}

#[test]
fn the_type_is_decided_by_bytes_not_by_the_file_name() {
    let png = make::png(&make::smooth(12, 6));
    let run = run_child_with("picture.jpg", &png, &[]);
    let d = delivered(&run);
    assert_eq!(d.media, 1, "PNG bytes named .jpg are a PNG");
    assert_decodes_as_announced(&d);

    let jpeg = make::jpeg(&make::smooth(12, 6));
    let d = delivered(&run_child_with("picture.png", &jpeg, &[]));
    assert_eq!(d.media, 2, "JPEG bytes named .png are a JPEG");
    assert_decodes_as_announced(&d);

    // And a GIF named .png is still a GIF.
    let run = run_child_with("picture.png", b"GIF89a\x01\x00\x01\x00\x80\x00", &[]);
    assert_eq!(run.code, Some(EXIT_UNSUPPORTED_TYPE));
}

#[test]
fn a_heic_image_sequence_is_refused_animated() {
    for source in [
        make::ftyp(b"hevc", &[b"iso8"]),
        make::ftyp(b"msf1", &[b"heic"]),
        make::ftyp(b"heic", &[b"mif1", b"msf1"]),
    ] {
        assert_eq!(run_child(&source).code, Some(EXIT_ANIMATED));
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn a_heic_still_needs_a_mac_elsewhere() {
    let run = run_child(&make::ftyp(b"heic", &[b"mif1", b"heic"]));
    assert_eq!(run.code, Some(16));
    assert!(run.stdout.is_empty());
}

/// Hand-built `ftyp heic` bytes are not a HEIC picture: on a Mac they are
/// refused (never a crash), before `sips` is asked anything when the header
/// claims too much.
#[cfg(target_os = "macos")]
#[test]
fn hand_built_heic_bytes_are_refused_cleanly_on_a_mac() {
    // No `ispe` box at all: not decodable.
    let run = run_child(&make::ftyp(b"heic", &[b"mif1", b"heic"]));
    assert_eq!(run.code, Some(15));
    assert!(run.stdout.is_empty());

    // An `ispe` claiming 40,000 x 40,000: too many pixels, before sips sees a byte.
    let mut big = make::ftyp(b"heic", &[b"mif1", b"heic"]);
    big.extend_from_slice(&[0, 0, 0, 0x14, b'i', b's', b'p', b'e', 0, 0, 0, 0]);
    big.extend_from_slice(&40_000u32.to_be_bytes());
    big.extend_from_slice(&40_000u32.to_be_bytes());
    assert_eq!(run_child(&big).code, Some(EXIT_TOO_MANY_PIXELS));
}

/// A real HEIC, made by the Mac's own `sips`, really goes through the `sips` conversion.
#[cfg(target_os = "macos")]
#[test]
fn a_real_heic_is_converted_through_sips() {
    let dir = tempfile::tempdir().unwrap();
    let png = dir.path().join("in.png");
    let heic = dir.path().join("in.heic");
    std::fs::write(&png, make::png(&make::noise(64, 48))).unwrap();
    let made = std::process::Command::new("/usr/bin/sips")
        .args(["-s", "format", "heic"])
        .arg(&png)
        .arg("--out")
        .arg(&heic)
        .output()
        .unwrap();
    if !made.status.success() || !heic.is_file() {
        eprintln!("this Mac's sips cannot write HEIC; skipped");
        return;
    }
    let d = delivered(&run_child(&std::fs::read(&heic).unwrap()));
    assert_decodes_as_announced(&d);
    assert_eq!((d.width, d.height), (64, 48));
}

// ── size ─────────────────────────────────────────────────────────────────────

#[test]
fn a_wide_picture_is_delivered_within_2048_pixels_and_1_mib() {
    for source in [
        make::png(&make::noise(4096, 256)),
        make::png(&make::noise(256, 4096)),
    ] {
        let d = delivered(&run_child(&source));
        assert_decodes_as_announced(&d);
        assert!(d.width.max(d.height) <= 2048, "{}x{}", d.width, d.height);
        assert!(d.bytes.len() <= ONE_MIB, "{} bytes", d.bytes.len());
        // Aspect is kept: the long edge is exactly the cap, never upscaled.
        assert_eq!(d.width.max(d.height), 2048);
        assert_eq!(d.width.min(d.height), 128);
    }
}

#[test]
fn a_small_picture_is_never_upscaled() {
    let d = delivered(&run_child(&make::png(&make::smooth(40, 30))));
    assert_eq!((d.width, d.height), (40, 30));
}

#[test]
fn a_noisy_png_too_big_for_1_mib_comes_back_a_jpeg_within_the_caps() {
    // 1200 x 800 of noise is about 2.9 MB as a PNG: it cannot stay one.
    let source = make::png(&make::noise(1200, 800));
    assert!(source.len() > ONE_MIB);
    let d = delivered(&run_child(&source));
    assert_eq!(d.media, 2, "it fell back to a JPEG");
    assert_decodes_as_announced(&d);
    assert!(d.width.max(d.height) <= 2048);
    assert!(d.bytes.len() <= ONE_MIB, "{} bytes", d.bytes.len());
}

#[test]
fn a_picture_that_cannot_fit_is_refused_cannot_fit() {
    // The test seam lowers the delivered-byte cap so no encoding of noise fits.
    let source = make::png(&make::noise(600, 600));
    let run = run_child_with(
        "noise.png",
        &source,
        &[("NOSTROMO_VISUAL_ENCODE_MAX_BYTES", "100")],
    );
    assert_eq!(run.code, Some(EXIT_CANNOT_FIT));
    assert!(run.stdout.is_empty());
}

#[test]
fn undecodable_bytes_behind_a_png_signature_are_refused_decode_failed() {
    let mut source = make::PNG_SIGNATURE.to_vec();
    source.extend_from_slice(b"this is not a png, only text after a signature");
    assert_eq!(run_child(&source).code, Some(15));

    let mut jpeg = vec![0xFF, 0xD8, 0xFF];
    jpeg.extend_from_slice(b"not a jpeg either");
    assert_eq!(run_child(&jpeg).code, Some(15));
}

// ── the parent's side ────────────────────────────────────────────────────────

/// The child's stdout for a good 4 x 4 PNG, to be tampered with.
fn good_wire() -> Vec<u8> {
    let png = make::png(&make::smooth(4, 4));
    let mut wire = 4u32.to_le_bytes().to_vec();
    wire.extend_from_slice(&4u32.to_le_bytes());
    wire.push(1);
    wire.extend_from_slice(&png);
    wire
}

#[test]
fn the_parent_accepts_a_well_formed_child_output() {
    let e = parse_child_output(&good_wire(), ONE_MIB).expect("accepted");
    assert_eq!((e.width, e.height, e.media), (4, 4, Media::Png));
    assert_eq!(e.bytes, good_wire()[9..]);
}

#[test]
fn the_parent_rejects_what_the_child_should_never_write() {
    let good = good_wire();
    let with = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut w = good.clone();
        edit(&mut w);
        parse_child_output(&w, ONE_MIB)
    };
    assert_eq!(
        parse_child_output(b"", ONE_MIB),
        Err(DECODE_FAILED),
        "nothing"
    );
    assert_eq!(
        parse_child_output(&good[..9], ONE_MIB),
        Err(DECODE_FAILED),
        "a header alone"
    );
    assert_eq!(
        parse_child_output(&good, good.len() - 10),
        Err(DECODE_FAILED),
        "more bytes than the cap allows"
    );
    assert_eq!(with(&|w| w[8] = 0), Err(DECODE_FAILED), "media byte 0");
    assert_eq!(with(&|w| w[8] = 3), Err(DECODE_FAILED), "media byte 3");
    assert_eq!(
        with(&|w| w[8] = 2),
        Err(DECODE_FAILED),
        "a PNG announced as a JPEG"
    );
    assert_eq!(
        with(&|w| w[4] = 5),
        Err(DECODE_FAILED),
        "height differs from the PNG's"
    );
    assert_eq!(
        with(&|w| w[0..4].copy_from_slice(&0u32.to_le_bytes())),
        Err(DECODE_FAILED),
        "zero width"
    );
    assert_eq!(
        with(&|w| w[0..4].copy_from_slice(&2049u32.to_le_bytes())),
        Err(DECODE_FAILED),
        "an edge over 2048"
    );
    assert_eq!(
        with(&|w| w.truncate(20)),
        Err(DECODE_FAILED),
        "a truncated picture"
    );
}

#[tokio::test]
async fn run_encoder_returns_the_encoded_picture_for_a_good_png() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("in.png");
    std::fs::write(&path, make::png(&make::smooth(30, 20))).unwrap();
    let e = run_encoder(File::open(&path).unwrap())
        .await
        .expect("encoded");
    assert_eq!((e.width, e.height, e.media), (30, 20, Media::Png));
    assert!(image::load_from_memory_with_format(&e.bytes, image::ImageFormat::Png).is_ok());
}

#[tokio::test]
async fn run_encoder_passes_a_childs_refusal_through() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("in.gif");
    std::fs::write(&path, b"GIF89a\x01\x00\x01\x00\x80\x00").unwrap();
    assert_eq!(
        run_encoder(File::open(&path).unwrap()).await,
        Err(nostromo::visuals::UNSUPPORTED_TYPE)
    );
}

#[tokio::test]
async fn run_encoder_refuses_decode_failed_for_garbage_that_sniffs_as_a_png() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("in.png");
    let mut garbage = make::PNG_SIGNATURE.to_vec();
    garbage.extend_from_slice(b"definitely not image data, only words");
    std::fs::write(&path, garbage).unwrap();
    assert_eq!(
        run_encoder(File::open(&path).unwrap()).await,
        Err(DECODE_FAILED)
    );
}
