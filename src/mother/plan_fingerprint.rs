//! What identifies a plan file: its bytes (SHA-256), its first `# ` heading and
//! the `Node: <id>` lines near its top, and whether it asks for the list of what
//! was left for another task. Lambert matches a Mother job's plan copy
//! to a plan file in a node's `plan_docs` by content, since Mother keeps a copy
//! of the plan and not its path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use lambert_core::loose_ends::ASKED_MARKER;
use sha2::{Digest, Sha256};

/// `Node:` lines count only within this many lines of the top.
const NODE_LINE_WINDOW: usize = 40;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    pub sha256: [u8; 32],
    /// The first line starting with `# `, marker removed and trimmed.
    pub first_heading: Option<String>,
    /// Values of `Node: <id>` lines in the first 40 lines, in order, deduplicated.
    pub node_ids: Vec<String>,
    /// Whether a line is Lambert's marker asking for what was left.
    pub asks_for_loose_ends: bool,
}

impl Fingerprint {
    pub fn of_bytes(bytes: &[u8]) -> Self {
        let text = String::from_utf8_lossy(bytes);
        let first_heading = text
            .lines()
            .find_map(|l| l.strip_prefix("# "))
            .map(|h| h.trim().to_owned());
        let mut node_ids: Vec<String> = Vec::new();
        for id in text.lines().take(NODE_LINE_WINDOW).filter_map(node_id) {
            if !node_ids.contains(&id) {
                node_ids.push(id);
            }
        }
        Self {
            sha256: Sha256::digest(bytes).into(),
            first_heading,
            node_ids,
            asks_for_loose_ends: text.lines().any(|l| l.trim() == ASKED_MARKER),
        }
    }
}

/// `Node:\s*([a-z0-9][a-z0-9.-]*)\s*` over a whole line.
fn node_id(line: &str) -> Option<String> {
    let id = line.strip_prefix("Node:")?.trim();
    let mut chars = id.chars();
    let first = chars.next()?;
    let ok = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    (ok(first) && chars.all(|c| ok(c) || c == '.' || c == '-')).then(|| id.to_owned())
}

type Key = (SystemTime, u64);

/// Fingerprints cached by `(path, mtime, len)`: a file is re-read only when it
/// changed.
#[derive(Default)]
pub struct FingerprintCache {
    entries: Mutex<HashMap<PathBuf, (Key, Fingerprint)>>,
}

impl FingerprintCache {
    /// `None` when the file cannot be read.
    pub fn of(&self, path: &Path) -> Option<Fingerprint> {
        let meta = std::fs::metadata(path).ok()?;
        let key = (meta.modified().ok()?, meta.len());
        if let Some((k, fp)) = self.entries.lock().unwrap().get(path) {
            if *k == key {
                return Some(fp.clone());
            }
        }
        let fp = Fingerprint::of_bytes(&std::fs::read(path).ok()?);
        self.entries
            .lock()
            .unwrap()
            .insert(path.to_path_buf(), (key, fp.clone()));
        Some(fp)
    }
}
