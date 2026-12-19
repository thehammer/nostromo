//! Source pictures for the agent-visuals tests, generated in-process (no binary
//! fixture is committed): PNGs and JPEGs from the `image` crate, with the
//! metadata a camera or an editor leaves behind inserted by hand, an APNG, a
//! decompression-bomb header, and HEIF `ftyp` boxes.

#![allow(dead_code)]

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage};

pub const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

pub fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + u32::from(x)) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

/// A valid zlib stream of stored (uncompressed) blocks; `data` under 64 KiB.
pub fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let len = data.len() as u16;
    let mut v = vec![0x78, 0x01, 0x01];
    v.extend_from_slice(&len.to_le_bytes());
    v.extend_from_slice(&(!len).to_le_bytes());
    v.extend_from_slice(data);
    v.extend_from_slice(&adler32(data).to_be_bytes());
    v
}

/// A PNG chunk with its correct CRC.
pub fn png_chunk(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut c = (body.len() as u32).to_be_bytes().to_vec();
    c.extend_from_slice(name);
    c.extend_from_slice(body);
    let mut crc_input = name.to_vec();
    crc_input.extend_from_slice(body);
    c.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    c
}

/// `png` with `chunks` inserted right after IHDR (so before any IDAT).
pub fn png_with_chunks(png: &[u8], chunks: &[Vec<u8>]) -> Vec<u8> {
    let after_ihdr = 8 + 12 + 13;
    let mut out = png[..after_ihdr].to_vec();
    for c in chunks {
        out.extend_from_slice(c);
    }
    out.extend_from_slice(&png[after_ihdr..]);
    out
}

pub fn smooth(w: u32, h: u32) -> RgbImage {
    RgbImage::from_fn(w, h, |x, y| {
        Rgb([(x * 7) as u8, (y * 11) as u8, ((x + y) * 3) as u8])
    })
}

/// Deterministic xorshift noise: incompressible.
pub fn noise(w: u32, h: u32) -> RgbImage {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let raw: Vec<u8> = (0..(w as usize * h as usize * 3))
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect();
    RgbImage::from_raw(w, h, raw).unwrap()
}

pub fn png(img: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

pub fn jpeg(img: &RgbImage) -> Vec<u8> {
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 90)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            ExtendedColorType::Rgb8,
        )
        .unwrap();
    out
}

/// The ten ancillary chunks the contract names, each carrying a canary.
pub fn png_metadata_chunks() -> Vec<Vec<u8>> {
    vec![
        png_chunk(b"tEXt", b"Comment\0canary-text"),
        png_chunk(b"iTXt", b"Comment\0\0\0\0\0canary-itxt"),
        png_chunk(
            b"zTXt",
            &[b"Comment\0\0".to_vec(), zlib_stored(b"canary-ztxt")].concat(),
        ),
        png_chunk(b"eXIf", b"MM\0*\0\0\0\x08\0\0\0\0\0\0"),
        png_chunk(
            b"iCCP",
            &[b"canary-profile\0\0".to_vec(), zlib_stored(&[7u8; 32])].concat(),
        ),
        png_chunk(b"gAMA", &45455u32.to_be_bytes()),
        png_chunk(b"cHRM", &[0u8; 32]),
        png_chunk(b"sRGB", &[0]),
        png_chunk(b"tIME", &[0x07, 0xE8, 1, 2, 3, 4, 5]),
        png_chunk(b"pHYs", &[0, 0, 0x0B, 0x13, 0, 0, 0x0B, 0x13, 1]),
    ]
}

/// A JPEG marker segment: `FF marker`, a big-endian length, the payload.
pub fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFF, marker];
    v.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
    v.extend_from_slice(payload);
    v
}

/// A TIFF block (big endian) with Make, Model, Orientation, DateTime and a
/// GPS sub-IFD, as an APP1 `Exif` segment carries it.
pub fn exif_tiff(orientation: u16) -> Vec<u8> {
    const ENTRIES: u32 = 5;
    let make = b"CanaryCam\0";
    let model = b"CanaryModel\0";
    let date = b"2020:01:02 03:04:05\0";
    let data_base = 8 + 2 + ENTRIES * 12 + 4;
    let make_at = data_base;
    let model_at = make_at + make.len() as u32;
    let date_at = model_at + model.len() as u32;
    let gps_at = date_at + date.len() as u32;
    let gps_data = gps_at + 2 + 4 * 12 + 4;

    let entry = |tag: u16, ty: u16, count: u32, value: [u8; 4]| {
        let mut e = tag.to_be_bytes().to_vec();
        e.extend_from_slice(&ty.to_be_bytes());
        e.extend_from_slice(&count.to_be_bytes());
        e.extend_from_slice(&value);
        e
    };

    let mut t = b"MM\0*".to_vec();
    t.extend_from_slice(&8u32.to_be_bytes());
    t.extend_from_slice(&(ENTRIES as u16).to_be_bytes());
    t.extend(entry(0x010F, 2, make.len() as u32, make_at.to_be_bytes()));
    t.extend(entry(0x0110, 2, model.len() as u32, model_at.to_be_bytes()));
    let o = orientation.to_be_bytes();
    t.extend(entry(0x0112, 3, 1, [o[0], o[1], 0, 0]));
    t.extend(entry(0x0132, 2, date.len() as u32, date_at.to_be_bytes()));
    t.extend(entry(0x8825, 4, 1, gps_at.to_be_bytes()));
    t.extend_from_slice(&0u32.to_be_bytes());
    assert_eq!(t.len() as u32, data_base);
    t.extend_from_slice(make);
    t.extend_from_slice(model);
    t.extend_from_slice(date);
    assert_eq!(t.len() as u32, gps_at);
    t.extend_from_slice(&4u16.to_be_bytes());
    t.extend(entry(0x0001, 2, 2, [b'N', 0, 0, 0]));
    t.extend(entry(0x0002, 5, 3, gps_data.to_be_bytes()));
    t.extend(entry(0x0003, 2, 2, [b'W', 0, 0, 0]));
    t.extend(entry(0x0004, 5, 3, (gps_data + 24).to_be_bytes()));
    t.extend_from_slice(&0u32.to_be_bytes());
    assert_eq!(t.len() as u32, gps_data);
    t.extend_from_slice(&[0u8; 48]);
    t
}

/// The JPEG segments a camera or an editor leaves behind.
pub fn jpeg_metadata_segments(orientation: u16) -> Vec<Vec<u8>> {
    let mut exif = b"Exif\0\0".to_vec();
    exif.extend(exif_tiff(orientation));
    let mut icc = b"ICC_PROFILE\0".to_vec();
    icc.extend_from_slice(&[1, 1]);
    icc.extend_from_slice(&[0u8; 128]);
    icc.extend_from_slice(b"canary-icc");
    vec![
        jpeg_segment(0xE1, &exif),
        jpeg_segment(
            0xE1,
            b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta>canary-xmp</x:xmpmeta>",
        ),
        jpeg_segment(0xED, b"Photoshop 3.0\08BIM canary-iptc"),
        jpeg_segment(0xFE, b"GPS 41.88N 87.63W canary-comment"),
        jpeg_segment(0xE2, &icc),
    ]
}

/// `jpeg` with `segments` inserted straight after SOI.
pub fn jpeg_with_segments(jpeg: &[u8], segments: &[Vec<u8>]) -> Vec<u8> {
    assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
    let mut out = jpeg[..2].to_vec();
    for s in segments {
        out.extend_from_slice(s);
    }
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// A PNG whose header claims `w` x `h` pixels (valid CRC), with a token IDAT.
pub fn png_claiming(w: u32, h: u32) -> Vec<u8> {
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = PNG_SIGNATURE.to_vec();
    out.extend(png_chunk(b"IHDR", &ihdr));
    out.extend(png_chunk(b"IDAT", &zlib_stored(&[0])));
    out.extend(png_chunk(b"IEND", &[]));
    out
}

/// An ISO-BMFF `ftyp` box: major brand, minor version 0, compatible brands.
pub fn ftyp(major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
    let mut v = ((16 + 4 * compat.len()) as u32).to_be_bytes().to_vec();
    v.extend_from_slice(b"ftyp");
    v.extend_from_slice(major);
    v.extend_from_slice(&[0, 0, 0, 0]);
    for c in compat {
        v.extend_from_slice(*c);
    }
    v
}
