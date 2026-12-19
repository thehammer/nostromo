//! What a picture file is, by its bytes only (never by its name).

use super::{Refusal, ANIMATED, UNSUPPORTED_TYPE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Png,
    Jpeg,
    Heic,
}

const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

/// Classify `bytes`. GIF, WebP, TIFF, PDF, SVG/XML and anything unknown are
/// `unsupported_type`; an APNG and a HEIC image sequence are `animated`.
pub fn sniff(bytes: &[u8]) -> Result<SourceKind, Refusal> {
    if bytes.starts_with(&PNG_SIGNATURE) {
        return if png_is_animated(bytes) {
            Err(ANIMATED)
        } else {
            Ok(SourceKind::Png)
        };
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Ok(SourceKind::Jpeg);
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        return sniff_heif(bytes);
    }
    // GIF, WebP (`RIFF....WEBP`), TIFF, PDF, SVG/XML and the rest: named in
    // the doc, one refusal.
    Err(UNSUPPORTED_TYPE)
}

/// An `acTL` chunk before the first `IDAT` marks an APNG.
fn png_is_animated(bytes: &[u8]) -> bool {
    let mut at = PNG_SIGNATURE.len();
    while at + 8 <= bytes.len() {
        let len =
            u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
        match &bytes[at + 4..at + 8] {
            b"acTL" => return true,
            b"IDAT" | b"IEND" => return false,
            _ => {}
        }
        at = match at.checked_add(12).and_then(|n| n.checked_add(len)) {
            Some(n) => n,
            None => return false,
        };
    }
    false
}

fn sniff_heif(bytes: &[u8]) -> Result<SourceKind, Refusal> {
    let size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let end = size.clamp(12, 256).min(bytes.len());
    let major = &bytes[8..12];
    // Brands after the minor version (bytes 12..16) are compatible brands.
    let compat: Vec<&[u8; 4]> = bytes
        .get(16..end)
        .unwrap_or(&[])
        .as_chunks::<4>()
        .0
        .iter()
        .collect();
    let any = |brands: &[&[u8; 4]]| {
        brands
            .iter()
            .any(|b| major == &b[..] || compat.iter().any(|c| c == b))
    };
    if any(&[b"hevc", b"hevx", b"msf1"]) {
        return Err(ANIMATED);
    }
    let still = [b"heic", b"heix", b"heim", b"heis"];
    let major_still = still.iter().any(|b| major == &b[..]);
    let compat_still = compat.iter().any(|c| still.iter().any(|b| c == b));
    if major_still || (major == b"mif1" && compat_still) {
        Ok(SourceKind::Heic)
    } else {
        Err(UNSUPPORTED_TYPE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ftyp(major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
        let size = 16 + 4 * compat.len();
        let mut v = (size as u32).to_be_bytes().to_vec();
        v.extend_from_slice(b"ftyp");
        v.extend_from_slice(major);
        v.extend_from_slice(&[0, 0, 0, 0]);
        for c in compat {
            v.extend_from_slice(*c);
        }
        v
    }

    #[test]
    fn signatures_decide_not_names() {
        assert_eq!(sniff(&PNG_SIGNATURE), Ok(SourceKind::Png));
        assert_eq!(sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), Ok(SourceKind::Jpeg));
        for junk in [
            &b"GIF89a......"[..],
            b"RIFF\x00\x00\x00\x00WEBPVP8 ",
            b"II*\x00....",
            b"MM\x00*....",
            b"%PDF-1.7",
            b"<?xml version",
            b"  <svg xmlns",
            b"",
        ] {
            assert_eq!(sniff(junk), Err(UNSUPPORTED_TYPE), "{junk:?}");
        }
    }

    #[test]
    fn heic_stills_and_sequences() {
        assert_eq!(
            sniff(&ftyp(b"heic", &[b"mif1", b"heic"])),
            Ok(SourceKind::Heic)
        );
        assert_eq!(sniff(&ftyp(b"mif1", &[b"heic"])), Ok(SourceKind::Heic));
        assert_eq!(sniff(&ftyp(b"mif1", &[b"avif"])), Err(UNSUPPORTED_TYPE));
        assert_eq!(sniff(&ftyp(b"hevc", &[b"iso8"])), Err(ANIMATED));
        assert_eq!(sniff(&ftyp(b"heic", &[b"msf1", b"heic"])), Err(ANIMATED));
    }

    #[test]
    fn an_apng_is_animated_a_plain_png_is_not() {
        let mut png = PNG_SIGNATURE.to_vec();
        let chunk = |name: &[u8; 4], body: &[u8]| {
            let mut c = (body.len() as u32).to_be_bytes().to_vec();
            c.extend_from_slice(name);
            c.extend_from_slice(body);
            c.extend_from_slice(&[0; 4]);
            c
        };
        png.extend(chunk(b"IHDR", &[0; 13]));
        let mut plain = png.clone();
        plain.extend(chunk(b"IDAT", &[0]));
        assert_eq!(sniff(&plain), Ok(SourceKind::Png));
        png.extend(chunk(b"acTL", &[0; 8]));
        png.extend(chunk(b"IDAT", &[0]));
        assert_eq!(sniff(&png), Err(ANIMATED));
    }
}
