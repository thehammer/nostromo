//! Policy: a frame from a peer, device or satellite that fails to decode is
//! never logged with serde's error text. serde's "invalid type" error QUOTES
//! the offending value, and a frame can carry a picture's base64 or a
//! message's text. Under `src/ipc/` a `ClientMsg` / `ServerMsg` / uplink frame
//! is decoded with `codec::decode_frame` / `decode_text_frame` (whose error
//! holds only the class, position and length), or its error is dropped.

use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The file's production code: up to its first `#[cfg(test)]`, and nothing at
/// all for a test-only file.
fn production_lines(path: &Path) -> Vec<(usize, String)> {
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    if name.contains("tests") || name.ends_with("_test.rs") {
        return Vec::new();
    }
    let text = std::fs::read_to_string(path).unwrap();
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("#[cfg(test)]") {
            break;
        }
        out.push((i + 1, line.to_string()));
    }
    out
}

fn decodes_a_frame(line: &str) -> bool {
    (line.contains("serde_json::from_slice") || line.contains("serde_json::from_str"))
        && ["ClientMsg", "ServerMsg", "UplinkFrame"]
            .iter()
            .any(|t| line.contains(t))
}

fn formats_an_error(line: &str) -> bool {
    [
        "{e}",
        "{err}",
        "{e:?}",
        "{err:?}",
        "{e:#}",
        "{err:#}",
        "{:?}",
        "e.to_string()",
    ]
    .iter()
    .any(|p| line.contains(p))
}

#[test]
fn no_frame_decode_error_is_logged_or_propagated_with_its_text_under_src_ipc() {
    let mut files = Vec::new();
    rust_files(Path::new("src/ipc"), &mut files);
    let mut offences = Vec::new();
    for file in files {
        let lines = production_lines(&file);
        for (at, (n, line)) in lines.iter().enumerate() {
            if !decodes_a_frame(line) {
                continue;
            }
            // `?` carries serde's error up to whatever logs it.
            if line.trim_end().ends_with(")?;") || line.trim_end().ends_with("?;") {
                offences.push(format!(
                    "{}:{n}: a frame decoded with `?`: {line}",
                    file.display()
                ));
            }
            // An error formatted in the handler that follows.
            for (m, next) in lines.iter().skip(at).take(8) {
                let logs = ["warn!", "info!", "debug!", "error!", "trace!"]
                    .iter()
                    .any(|l| next.contains(l));
                if logs && formats_an_error(next) {
                    offences.push(format!("{}:{m}: {next}", file.display()));
                }
            }
        }
    }
    assert!(
        offences.is_empty(),
        "serde's error text quotes the frame; use `codec::decode_frame`:\n{}",
        offences.join("\n")
    );
}
