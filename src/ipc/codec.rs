//! Length-prefixed JSON frame codec.
//!
//! Wire format: `[4 bytes big-endian u32 length][JSON body]`
//!
//! Maximum frame body is [`crate::ipc::protocol::MAX_FRAME_LEN`] (4 MiB).

use anyhow::{bail, Result};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::protocol::MAX_FRAME_LEN;

/// Read one length-prefixed frame from `r`.
///
/// Returns the raw JSON bytes or an error if the frame is oversized or the
/// stream ended prematurely.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;

    if len > MAX_FRAME_LEN {
        bail!("frame too large: {len} bytes (max {MAX_FRAME_LEN})");
    }

    let mut body = vec![0u8; len];
    r.read_exact(&mut body).await?;
    Ok(body)
}

/// A frame that did not decode. serde's error text quotes the offending value,
/// and a frame can carry a picture or message text, so this keeps only the
/// error's class, position and the frame's length: never log the serde error.
#[derive(Debug)]
pub struct FrameDecodeError {
    class: serde_json::error::Category,
    line: usize,
    column: usize,
    len: usize,
}

impl std::fmt::Display for FrameDecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "undecodable frame ({:?} error at line {} column {}, {} bytes)",
            self.class, self.line, self.column, self.len
        )
    }
}

impl std::error::Error for FrameDecodeError {}

/// Decode a frame body, reporting a failure without any of its content.
pub fn decode_frame<T: serde::de::DeserializeOwned>(
    bytes: &[u8],
) -> std::result::Result<T, FrameDecodeError> {
    serde_json::from_slice(bytes).map_err(|e| redact_decode_error(&e, bytes.len()))
}

/// The same for a text frame (WebSocket).
pub fn decode_text_frame<T: serde::de::DeserializeOwned>(
    text: &str,
) -> std::result::Result<T, FrameDecodeError> {
    serde_json::from_str(text).map_err(|e| redact_decode_error(&e, text.len()))
}

fn redact_decode_error(e: &serde_json::Error, len: usize) -> FrameDecodeError {
    FrameDecodeError {
        class: e.classify(),
        line: e.line(),
        column: e.column(),
        len,
    }
}

/// Write one length-prefixed frame to `w`.
pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, body: &[u8]) -> Result<()> {
    if body.len() > MAX_FRAME_LEN {
        bail!(
            "frame too large: {} bytes (max {MAX_FRAME_LEN})",
            body.len()
        );
    }
    let len = (body.len() as u32).to_be_bytes();
    w.write_all(&len).await?;
    w.write_all(body).await?;
    w.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn round_trip_single_frame() {
        let payload = b"hello world";
        let (mut reader, mut writer) = tokio::io::duplex(64);
        write_frame(&mut writer, payload).await.unwrap();
        drop(writer);
        let received = read_frame(&mut reader).await.unwrap();
        assert_eq!(received, payload);
    }

    #[tokio::test]
    async fn round_trip_multiple_frames() {
        let frames: &[&[u8]] = &[b"frame1", b"frame2", b"{\"key\":\"value\"}"];
        let (mut reader, mut writer) = tokio::io::duplex(256);
        for f in frames {
            write_frame(&mut writer, f).await.unwrap();
        }
        drop(writer);
        for expected in frames {
            let got = read_frame(&mut reader).await.unwrap();
            assert_eq!(&got, expected);
        }
    }

    #[tokio::test]
    async fn rejects_oversized_frame() {
        // Manually write a header claiming MAX_FRAME_LEN + 1 bytes.
        let (mut reader, mut writer) = tokio::io::duplex(64);
        let bad_len = ((MAX_FRAME_LEN + 1) as u32).to_be_bytes();
        writer.write_all(&bad_len).await.unwrap();
        drop(writer);
        let result = read_frame(&mut reader).await;
        assert!(result.is_err(), "should reject oversized frame");
    }

    #[tokio::test]
    async fn write_rejects_oversized_payload() {
        let big = vec![0u8; MAX_FRAME_LEN + 1];
        let (_, mut writer) = tokio::io::duplex(64);
        let result = write_frame(&mut writer, &big).await;
        assert!(result.is_err(), "should reject oversized write");
    }
}
