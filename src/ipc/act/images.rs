//! Pictures in a device's signed send (`device_act_send.images`): the limits,
//! the one check both the primary and the satellite make, the pure header
//! parser, and the signed body.
//!
//! A picture is inbound content from the operator's own paired device. The
//! primary decodes it only to verify (its size, its header, the signature over
//! the digest of its bytes) and forwards the frame once; the satellite decodes
//! and verifies again, and stages the bytes for the session. Nothing here
//! logs, stores or returns a picture's bytes beyond [`CheckedImage`].

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::ActRefusal;

/// Most pictures in one message.
pub const MAX_IMAGES: usize = 3;
/// Most decoded bytes of one picture (1 MiB).
pub const MAX_IMAGE_BYTES: usize = 1_048_576;
/// Most decoded bytes of all the pictures of one message (1.5 MiB).
pub const MAX_TOTAL_IMAGE_BYTES: usize = 1_572_864;
/// Longest edge of a picture, in pixels.
pub const MAX_EDGE_PX: u32 = 2048;
/// Per device, on the primary and again on each satellite: decoded bytes in
/// any rolling minute (6 MiB) and hour (48 MiB).
pub const IMAGE_BYTES_PER_MINUTE: u64 = 6 * 1_048_576;
pub const IMAGE_BYTES_PER_HOUR: u64 = 48 * 1_048_576;

/// The `images` of a `session_device_gate`: what this satellite takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageLimitsWire {
    pub max_images: u32,
    pub max_image_bytes: u64,
    pub max_total_bytes: u64,
    pub max_edge_px: u32,
}

impl ImageLimitsWire {
    /// The limits this daemon enforces.
    pub const fn current() -> Self {
        Self {
            max_images: MAX_IMAGES as u32,
            max_image_bytes: MAX_IMAGE_BYTES as u64,
            max_total_bytes: MAX_TOTAL_IMAGE_BYTES as u64,
            max_edge_px: MAX_EDGE_PX,
        }
    }
}

/// What a picture's bytes are. Anything else a newer phone sends is `Unknown`
/// and refused `malformed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ImageMediaType {
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/png")]
    Png,
    #[serde(other)]
    Unknown,
}

impl ImageMediaType {
    pub fn as_str(self) -> &'static str {
        match self {
            ImageMediaType::Jpeg => "image/jpeg",
            ImageMediaType::Png => "image/png",
            ImageMediaType::Unknown => "unknown",
        }
    }

    /// The file extension a staged picture gets.
    pub fn extension(self) -> &'static str {
        match self {
            ImageMediaType::Jpeg => "jpg",
            _ => "png",
        }
    }
}

/// Where the phone says a picture came from (a closed list: the daemon's note
/// to the agent is built from it, never from free text).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageSource {
    AppScreen,
    Photo,
    Pasted,
    #[serde(other)]
    Unknown,
}

impl ImageSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ImageSource::AppScreen => "app_screen",
            ImageSource::Photo => "photo",
            ImageSource::Pasted => "pasted",
            ImageSource::Unknown => "unknown",
        }
    }
}

/// One picture on the wire.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceActImage {
    pub media_type: ImageMediaType,
    pub source: ImageSource,
    /// Standard base64, padded.
    pub data: String,
}

impl std::fmt::Debug for DeviceActImage {
    /// Never the data.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeviceActImage")
            .field("media_type", &self.media_type)
            .field("source", &self.source)
            .field("data_len", &self.data.len())
            .finish()
    }
}

/// A picture that passed [`check`]: its decoded bytes and what was computed
/// from them.
#[derive(Clone, PartialEq, Eq)]
pub struct CheckedImage {
    pub media_type: ImageMediaType,
    pub source: ImageSource,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub sha256: [u8; 32],
}

impl std::fmt::Debug for CheckedImage {
    /// Never the bytes.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CheckedImage")
            .field("media_type", &self.media_type)
            .field("source", &self.source)
            .field("len", &self.bytes.len())
            .field("width", &self.width)
            .field("height", &self.height)
            .finish()
    }
}

/// The longest standard-base64 string that can hold `n` bytes.
const fn base64_len(n: usize) -> usize {
    n.div_ceil(3) * 4
}

/// Check the pictures of one send, in the order the refusals are specified:
/// count (`too_many_images`); media type and source known (`malformed`); the
/// base64 length against the bounds, before anything is decoded
/// (`image_too_large`); the decode (`image_unreadable`); the decoded sizes
/// (`image_too_large`); then each picture's signature bytes (`image_unreadable`)
/// and header dimensions (`image_unreadable`, or `image_too_large` over
/// [`MAX_EDGE_PX`]). An empty list is `Ok(vec![])`.
pub fn check(images: &[DeviceActImage]) -> Result<Vec<CheckedImage>, ActRefusal> {
    if images.len() > MAX_IMAGES {
        return Err(ActRefusal::TooManyImages);
    }
    if images
        .iter()
        .any(|i| i.media_type == ImageMediaType::Unknown || i.source == ImageSource::Unknown)
    {
        return Err(ActRefusal::Malformed);
    }
    let mut total_b64 = 0usize;
    for i in images {
        if i.data.len() > base64_len(MAX_IMAGE_BYTES) {
            return Err(ActRefusal::ImageTooLarge);
        }
        total_b64 = total_b64.saturating_add(i.data.len());
    }
    // Each picture is padded on its own, so k of them may come to up to 4 x
    // (k - 1) characters more than the same bytes joined; the decoded total
    // below is the real limit.
    let padding_slack = 4 * images.len().saturating_sub(1);
    if total_b64 > base64_len(MAX_TOTAL_IMAGE_BYTES) + padding_slack {
        return Err(ActRefusal::ImageTooLarge);
    }
    let mut decoded = Vec::with_capacity(images.len());
    let mut total = 0usize;
    for i in images {
        let bytes = STANDARD
            .decode(i.data.as_bytes())
            .map_err(|_| ActRefusal::ImageUnreadable)?;
        if bytes.is_empty() {
            return Err(ActRefusal::ImageUnreadable);
        }
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(ActRefusal::ImageTooLarge);
        }
        total += bytes.len();
        decoded.push(bytes);
    }
    if total > MAX_TOTAL_IMAGE_BYTES {
        return Err(ActRefusal::ImageTooLarge);
    }
    let mut out = Vec::with_capacity(images.len());
    for (i, bytes) in images.iter().zip(decoded) {
        let (width, height) =
            dimensions(i.media_type, &bytes).ok_or(ActRefusal::ImageUnreadable)?;
        if width == 0 || height == 0 {
            return Err(ActRefusal::ImageUnreadable);
        }
        if width > MAX_EDGE_PX || height > MAX_EDGE_PX {
            return Err(ActRefusal::ImageTooLarge);
        }
        let sha256: [u8; 32] = Sha256::digest(&bytes).into();
        out.push(CheckedImage {
            media_type: i.media_type,
            source: i.source,
            bytes,
            width,
            height,
            sha256,
        });
    }
    Ok(out)
}

/// The signed body of a send with pictures:
/// `nostromo-act-send-images/1\n{count}\n` then one
/// `{media_type}\t{source}\t{byte_len}\t{sha256_b64url}\n` per picture, in wire
/// order, then the text. The lengths and digests are of the decoded bytes.
pub fn images_body(text: &str, images: &[CheckedImage]) -> Vec<u8> {
    let mut body = format!("nostromo-act-send-images/1\n{}\n", images.len());
    for i in images {
        body.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            i.media_type.as_str(),
            i.source.as_str(),
            i.bytes.len(),
            URL_SAFE_NO_PAD.encode(i.sha256)
        ));
    }
    body.push_str(text);
    body.into_bytes()
}

/// A picture's width and height from its header, or `None` when the bytes do
/// not start with the media type's signature or the header gives none.
pub fn dimensions(media_type: ImageMediaType, bytes: &[u8]) -> Option<(u32, u32)> {
    match media_type {
        ImageMediaType::Png => png_dimensions(bytes),
        ImageMediaType::Jpeg => jpeg_dimensions(bytes),
        ImageMediaType::Unknown => None,
    }
}

/// May a device of this kind send pictures? An iPhone or an iPad; every other
/// kind (a watch, a satellite) fails closed.
pub fn kind_may_send_pictures(kind: crate::ipc::devices::DeviceKind) -> bool {
    matches!(
        kind,
        crate::ipc::devices::DeviceKind::Iphone | crate::ipc::devices::DeviceKind::Ipad
    )
}

const PNG_SIGNATURE: [u8; 8] = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];

fn png_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    // The signature, then an IHDR chunk whole: its length (13) and its CRC
    // over the type and data. A header followed by junk is not a picture.
    if b.len() < 33
        || b[..8] != PNG_SIGNATURE
        || b[8..12] != 13u32.to_be_bytes()
        || &b[12..16] != b"IHDR"
        || b[29..33] != crc32(&b[12..29]).to_be_bytes()
    {
        return None;
    }
    let w = u32::from_be_bytes(b[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(b[20..24].try_into().ok()?);
    Some((w, h))
}

/// The CRC-32 a PNG chunk carries (over its type and data).
pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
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

/// Walk the segments to the first start-of-frame marker (SOF0 to SOF15 except
/// DHT, JPG and DAC). Bounded: each step moves forward, and at most 4,096
/// segments are read.
fn jpeg_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 4 || b[..3] != [0xFF, 0xD8, 0xFF] {
        return None;
    }
    let mut pos = 2usize;
    for _ in 0..4096 {
        // A marker: 0xFF, then any fill 0xFF, then its code.
        if *b.get(pos)? != 0xFF {
            return None;
        }
        while *b.get(pos)? == 0xFF {
            pos += 1;
        }
        let code = *b.get(pos)?;
        pos += 1;
        match code {
            // No length: stuffed zero, TEM, RSTn, SOI.
            0x00 | 0x01 | 0xD0..=0xD8 => continue,
            // End of image or start of scan: no frame header came first.
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let len = u16::from_be_bytes([*b.get(pos)?, *b.get(pos + 1)?]) as usize;
        if len < 2 {
            return None;
        }
        if matches!(code, 0xC0..=0xCF) && !matches!(code, 0xC4 | 0xC8 | 0xCC) {
            // length(2) precision(1) height(2) width(2)
            if len < 8 {
                return None;
            }
            let h = u16::from_be_bytes([*b.get(pos + 3)?, *b.get(pos + 4)?]);
            let w = u16::from_be_bytes([*b.get(pos + 5)?, *b.get(pos + 6)?]);
            return Some((u32::from(w), u32::from(h)));
        }
        pos = pos.checked_add(len)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG header of `w` x `h` (signature, IHDR, an IEND); the parser reads
    /// only the header.
    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut v = PNG_SIGNATURE.to_vec();
        v.extend_from_slice(&13u32.to_be_bytes());
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&[8, 2, 0, 0, 0]); // depth, type, compression, filter, interlace
        let crc = crc32(&v[12..]);
        v.extend_from_slice(&crc.to_be_bytes());
        v.extend_from_slice(&[0, 0, 0, 0]); // the IEND chunk's length
        v.extend_from_slice(b"IEND");
        v.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);
        v
    }

    /// A JPEG with `segments` before the frame header: SOI, those, then SOF
    /// `sof` of `w` x `h`, then SOS.
    fn jpeg(sof: u8, w: u16, h: u16, segments: &[(u8, usize)]) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8];
        for (code, len) in segments {
            v.extend_from_slice(&[0xFF, *code]);
            v.extend_from_slice(&((*len as u16 + 2).to_be_bytes()));
            v.extend(std::iter::repeat_n(0u8, *len));
        }
        v.extend_from_slice(&[0xFF, sof, 0x00, 0x0B, 8]);
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&[1, 1, 0x11, 0]);
        v.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xD9]);
        v
    }

    fn wire(media_type: ImageMediaType, source: ImageSource, bytes: &[u8]) -> DeviceActImage {
        DeviceActImage {
            media_type,
            source,
            data: STANDARD.encode(bytes),
        }
    }

    #[test]
    fn png_dimensions_are_read_from_the_header() {
        assert_eq!(png_dimensions(&png(1170, 2532)), Some((1170, 2532)));
        assert_eq!(png_dimensions(&png(1, 1)), Some((1, 1)));
    }

    #[test]
    fn jpeg_dimensions_are_read_from_baseline_progressive_and_exif_first_files() {
        assert_eq!(
            jpeg_dimensions(&jpeg(0xC0, 1568, 724, &[])),
            Some((1568, 724))
        );
        assert_eq!(
            jpeg_dimensions(&jpeg(0xC2, 640, 480, &[])),
            Some((640, 480))
        );
        // EXIF (APP1) and a quantisation table first, a DHT before the frame.
        assert_eq!(
            jpeg_dimensions(&jpeg(
                0xC1,
                100,
                200,
                &[(0xE1, 300), (0xDB, 67), (0xC4, 20)]
            )),
            Some((100, 200))
        );
    }

    #[test]
    fn a_dht_a_jpg_and_a_dac_marker_are_not_a_frame_header() {
        for code in [0xC4u8, 0xC8, 0xCC] {
            assert_eq!(jpeg_dimensions(&jpeg(code, 9, 9, &[])), None, "{code:#x}");
        }
    }

    #[test]
    fn a_gif_and_other_signatures_have_no_dimensions() {
        let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec();
        assert_eq!(dimensions(ImageMediaType::Png, &gif), None);
        assert_eq!(dimensions(ImageMediaType::Jpeg, &gif), None);
        assert_eq!(dimensions(ImageMediaType::Jpeg, &png(5, 5)), None);
        assert_eq!(
            dimensions(ImageMediaType::Png, &jpeg(0xC0, 5, 5, &[])),
            None
        );
        assert_eq!(dimensions(ImageMediaType::Unknown, &png(5, 5)), None);
    }

    #[test]
    fn a_header_truncated_at_every_offset_never_panics() {
        let mut files = vec![
            png(300, 300),
            jpeg(0xC0, 300, 300, &[(0xE1, 120), (0xDB, 67)]),
        ];
        // Pad to 300 bytes, as a small real file would be.
        for f in &mut files {
            f.resize(300, 0);
        }
        for (n, f) in files.iter().enumerate() {
            for end in 0..=f.len() {
                let t = &f[..end];
                let _ = dimensions(ImageMediaType::Png, t);
                let _ = dimensions(ImageMediaType::Jpeg, t);
                if end < 24 && n == 0 {
                    assert_eq!(dimensions(ImageMediaType::Png, t), None, "{end}");
                }
            }
        }
        // A JPEG with no SOF at all.
        assert_eq!(
            jpeg_dimensions(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x04, 0, 0]),
            None
        );
        // A segment length that runs off the end, and one that overflows.
        assert_eq!(jpeg_dimensions(&[0xFF, 0xD8, 0xFF, 0xE1, 0xFF, 0xFF]), None);
        assert_eq!(jpeg_dimensions(&[0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x00]), None);
    }

    #[test]
    fn a_valid_list_is_checked_in_wire_order_with_digests_of_the_bytes() {
        let a = png(100, 50);
        let b = jpeg(0xC0, 200, 100, &[]);
        let checked = check(&[
            wire(ImageMediaType::Png, ImageSource::Photo, &a),
            wire(ImageMediaType::Jpeg, ImageSource::AppScreen, &b),
        ])
        .unwrap();
        assert_eq!(checked.len(), 2);
        assert_eq!((checked[0].width, checked[0].height), (100, 50));
        assert_eq!(checked[0].bytes, a);
        assert_eq!(checked[1].source, ImageSource::AppScreen);
        let expect: [u8; 32] = Sha256::digest(&b).into();
        assert_eq!(checked[1].sha256, expect);
        assert_eq!(check(&[]), Ok(vec![]));
    }

    #[test]
    fn the_refusals_come_in_the_specified_order() {
        let ok = wire(ImageMediaType::Png, ImageSource::Photo, &png(10, 10));
        assert_eq!(check(&vec![ok.clone(); 4]), Err(ActRefusal::TooManyImages));
        let mut webp = ok.clone();
        webp.media_type = ImageMediaType::Unknown;
        assert_eq!(check(&[webp]), Err(ActRefusal::Malformed));
        let mut camera = ok.clone();
        camera.source = ImageSource::Unknown;
        assert_eq!(check(&[camera]), Err(ActRefusal::Malformed));
        // Far over the base64 bound with invalid characters: too large, not unreadable.
        let mut huge = ok.clone();
        huge.data = "!".repeat(base64_len(MAX_IMAGE_BYTES) + 1);
        assert_eq!(check(&[huge]), Err(ActRefusal::ImageTooLarge));
        let mut bad = ok.clone();
        bad.data = "not base64!".into();
        assert_eq!(check(&[bad]), Err(ActRefusal::ImageUnreadable));
    }

    #[test]
    fn sizes_are_limited_one_and_total() {
        let mut one = png(10, 10);
        one.resize(MAX_IMAGE_BYTES, 0);
        assert!(check(&[wire(ImageMediaType::Png, ImageSource::Photo, &one)]).is_ok());
        one.push(0);
        assert_eq!(
            check(&[wire(ImageMediaType::Png, ImageSource::Photo, &one)]),
            Err(ActRefusal::ImageTooLarge)
        );
        let mut each = png(10, 10);
        each.resize(MAX_TOTAL_IMAGE_BYTES / 2 + 1, 0);
        let w = wire(ImageMediaType::Png, ImageSource::Photo, &each);
        assert!(check(std::slice::from_ref(&w)).is_ok());
        assert_eq!(check(&[w.clone(), w]), Err(ActRefusal::ImageTooLarge));
    }

    /// Three pictures one byte each over a third of the total: every base64
    /// check passes (each is padded on its own), so only the decoded total
    /// refuses them.
    #[test]
    fn three_pictures_at_the_total_plus_three_are_refused_by_the_decoded_total() {
        let third = MAX_TOTAL_IMAGE_BYTES / 3;
        let pic = |extra: usize| {
            let mut p = png(10, 10);
            p.resize(third + extra, 0);
            wire(ImageMediaType::Png, ImageSource::Photo, &p)
        };
        let at_limit = [pic(0), pic(0), pic(0)];
        assert!(check(&at_limit).is_ok());
        let over = [pic(1), pic(1), pic(1)];
        let b64: usize = over.iter().map(|i| i.data.len()).sum();
        assert!(b64 <= base64_len(MAX_TOTAL_IMAGE_BYTES) + 4 * 2, "{b64}");
        assert_eq!(check(&over), Err(ActRefusal::ImageTooLarge));
    }

    /// A header that is not a whole IHDR chunk (wrong length, or a CRC that
    /// does not match) followed by junk is not a picture.
    #[test]
    fn a_png_header_with_a_bad_chunk_length_or_crc_is_unreadable() {
        let good = png(10, 10);
        assert!(check(&[wire(ImageMediaType::Png, ImageSource::Photo, &good)]).is_ok());
        let mut bad_crc = good.clone();
        bad_crc[29] ^= 0xFF;
        let mut bad_len = good.clone();
        bad_len[11] = 14;
        let mut junk_after = good[..16].to_vec();
        junk_after.extend_from_slice(&[0x5A; 64]);
        for bytes in [bad_crc, bad_len, junk_after] {
            assert_eq!(
                check(&[wire(ImageMediaType::Png, ImageSource::Photo, &bytes)]),
                Err(ActRefusal::ImageUnreadable)
            );
        }
    }

    #[test]
    fn only_an_iphone_or_an_ipad_may_send_pictures() {
        use crate::ipc::devices::DeviceKind;
        assert!(kind_may_send_pictures(DeviceKind::Iphone));
        assert!(kind_may_send_pictures(DeviceKind::Ipad));
        assert!(!kind_may_send_pictures(DeviceKind::Satellite));
    }

    #[test]
    fn an_edge_over_2048_is_too_large_and_a_wrong_signature_is_unreadable() {
        let png_w = |w, h| wire(ImageMediaType::Png, ImageSource::Photo, &png(w, h));
        assert!(check(&[png_w(2048, 2048)]).is_ok());
        assert_eq!(check(&[png_w(2049, 10)]), Err(ActRefusal::ImageTooLarge));
        assert_eq!(check(&[png_w(10, 2049)]), Err(ActRefusal::ImageTooLarge));
        assert_eq!(check(&[png_w(0, 10)]), Err(ActRefusal::ImageUnreadable));
        let png_as_jpeg = wire(ImageMediaType::Jpeg, ImageSource::Photo, &png(10, 10));
        assert_eq!(check(&[png_as_jpeg]), Err(ActRefusal::ImageUnreadable));
        let no_sof = wire(
            ImageMediaType::Jpeg,
            ImageSource::Photo,
            &[0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x02, 0xFF, 0xD9],
        );
        assert_eq!(check(&[no_sof]), Err(ActRefusal::ImageUnreadable));
        let gif = wire(
            ImageMediaType::Png,
            ImageSource::Photo,
            b"GIF89a....................",
        );
        assert_eq!(check(&[gif]), Err(ActRefusal::ImageUnreadable));
    }

    #[test]
    fn the_body_lists_each_picture_then_the_text() {
        let a = png(10, 10);
        let checked = check(&[wire(ImageMediaType::Png, ImageSource::AppScreen, &a)]).unwrap();
        let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(&a));
        let expect = format!(
            "nostromo-act-send-images/1\n1\nimage/png\tapp_screen\t{}\t{digest}\n(image attached)",
            a.len()
        );
        assert_eq!(images_body("(image attached)", &checked), expect.as_bytes());
    }

    /// The body, written out by hand for two fixed files (the digests computed
    /// outside the daemon, with Python's hashlib): what the phone signs.
    #[test]
    fn the_body_matches_a_hand_computed_golden() {
        let a = png(1, 1);
        let b = jpeg(0xC0, 2, 3, &[]);
        assert_eq!((a.len(), b.len()), (45, 21));
        let checked = check(&[
            wire(ImageMediaType::Png, ImageSource::AppScreen, &a),
            wire(ImageMediaType::Jpeg, ImageSource::Pasted, &b),
        ])
        .unwrap();
        let body = images_body("look", &checked);
        assert_eq!(
            String::from_utf8(body.clone()).unwrap(),
            "nostromo-act-send-images/1\n2\n\
             image/png\tapp_screen\t45\ty57oSlXf48t8cxid_ON7wMyy3VSfjYMJPv8TXRJhQZE\n\
             image/jpeg\tpasted\t21\t25qnfDO9uDyK12W45Ln6yr91QaDtJg-KrKYVRw3-yE0\n\
             look"
        );
        assert_eq!(
            URL_SAFE_NO_PAD.encode(Sha256::digest(&body)),
            "PsFBHuymPZvHyCQC732bfA912scUWmT7r86J-82qnN0"
        );
        // The text is the body's last field, as it is: nothing after it.
        let multi = images_body("line one\nline two\t", &checked);
        assert!(multi.ends_with(b"\nline one\nline two\t"));
    }

    #[test]
    fn a_frame_header_is_found_past_fill_bytes_and_by_every_sof_kind() {
        // Fill bytes (0xFF runs) before a marker are allowed by the format.
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xFF, 0xFF, 0xE0, 0x00, 0x04, 0, 0];
        v.extend_from_slice(&[0xFF, 0xFF, 0xC0, 0x00, 0x0B, 8, 0x01, 0x00, 0x02, 0x00]);
        v.extend_from_slice(&[1, 1, 0x11, 0, 0xFF, 0xD9]);
        assert_eq!(jpeg_dimensions(&v), Some((512, 256)));
        // Lossless, arithmetic and the last SOF code are frame headers too.
        for sof in [0xC1u8, 0xC3, 0xC5, 0xC9, 0xCB, 0xCD, 0xCF] {
            assert_eq!(
                jpeg_dimensions(&jpeg(sof, 30, 20, &[])),
                Some((30, 20)),
                "{sof:#x}"
            );
        }
        // A DQT, DRI and COM before the frame (a camera's usual order).
        assert_eq!(
            jpeg_dimensions(&jpeg(
                0xC2,
                4032,
                3024,
                &[(0xDB, 130), (0xDD, 2), (0xFE, 9)]
            )),
            Some((4032, 3024))
        );
        // A PNG whose first chunk is not IHDR has no header to read.
        let mut not_first = png(5, 5);
        not_first[12..16].copy_from_slice(b"tEXt");
        assert_eq!(png_dimensions(&not_first), None);
    }

    #[test]
    fn an_edge_over_the_limit_is_too_large_for_a_jpeg_as_for_a_png() {
        let j = |w, h| {
            wire(
                ImageMediaType::Jpeg,
                ImageSource::Photo,
                &jpeg(0xC0, w, h, &[]),
            )
        };
        assert!(check(&[j(2048, 2048)]).is_ok());
        assert_eq!(check(&[j(2049, 1)]), Err(ActRefusal::ImageTooLarge));
        assert_eq!(check(&[j(1, 2049)]), Err(ActRefusal::ImageTooLarge));
        assert_eq!(check(&[j(0, 5)]), Err(ActRefusal::ImageUnreadable));
    }

    #[test]
    fn empty_bytes_are_unreadable() {
        assert_eq!(
            check(&[wire(ImageMediaType::Png, ImageSource::Photo, &[])]),
            Err(ActRefusal::ImageUnreadable)
        );
    }

    /// A send with the most pictures and the longest text stays under the frame
    /// and the WebSocket limits.
    #[test]
    fn a_full_send_fits_inside_the_frame_budget() {
        const ENVELOPE: usize = 2 * 1024;
        // Three pictures, each padded on its own, and the longest text with
        // every byte a control character JSON writes as six (`\u00XX`).
        let b64 = 3 * base64_len(MAX_TOTAL_IMAGE_BYTES / 3 + 1);
        let escaped_text = 6 * super::super::ACT_MAX_TEXT_BYTES;
        let send = b64 + escaped_text + ENVELOPE;
        // With 50 % to spare against the 4 MiB frame limit, and well under the
        // WebSocket's.
        assert!(send / 2 * 3 < crate::ipc::protocol::MAX_FRAME_LEN);
        assert!(send < 8 * 1024 * 1024);
        const { assert!(MAX_TOTAL_IMAGE_BYTES <= MAX_IMAGES * MAX_IMAGE_BYTES) };
    }
}
