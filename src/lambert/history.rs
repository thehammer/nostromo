//! The history log: one JSON line per tool write, in `<dir>/history.jsonl`.
//!
//! It is an aid for the operator ("what did the tools change on this node?"),
//! not a store of record; the node files are. Malformed lines are skipped.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DEFAULT_MAX_BYTES: u64 = 4 * 1024 * 1024;
const KEEP_PER_NODE: usize = 20;

/// One tool write.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// RFC 3339 with the Chicago offset.
    pub at: String,
    pub node_id: String,
    /// Who wrote: the tool or agent name.
    pub by: String,
    pub change: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced: Option<bool>,
}

/// Append-only log with size-triggered compaction.
#[derive(Debug)]
pub struct HistoryLog {
    path: PathBuf,
    max_bytes: u64,
    lock: Mutex<()>,
}

impl HistoryLog {
    /// Open (creating `dir` if needed) with the default 4 MB compaction limit.
    pub fn open(dir: &Path) -> io::Result<Self> {
        Self::open_with_limit(dir, DEFAULT_MAX_BYTES)
    }

    /// Open with an explicit compaction limit in bytes.
    pub fn open_with_limit(dir: &Path, max_bytes: u64) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        Ok(Self {
            path: dir.join("history.jsonl"),
            max_bytes,
            lock: Mutex::new(()),
        })
    }

    /// Append an entry; if the file is now past the limit, compact it.
    pub fn append(&self, entry: &HistoryEntry) -> io::Result<()> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut line = serde_json::to_string(entry).map_err(io::Error::other)?;
        line.push('\n');
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        file.write_all(line.as_bytes())?;
        let size = file.metadata()?.len();
        drop(file);
        if size > self.max_bytes {
            self.compact()?;
        }
        Ok(())
    }

    /// The newest `n` entries for `node_id`, newest first.
    pub fn recent(&self, node_id: &str, n: usize) -> Vec<HistoryEntry> {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.read_all()
            .into_iter()
            .rev()
            .filter(|e| e.node_id == node_id)
            .take(n)
            .collect()
    }

    fn read_all(&self) -> Vec<HistoryEntry> {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    /// Keep the newest [`KEEP_PER_NODE`] entries of each node.
    fn compact(&self) -> io::Result<()> {
        let entries = self.read_all();
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut keep = vec![false; entries.len()];
        for (i, e) in entries.iter().enumerate().rev() {
            let count = seen.entry(e.node_id.as_str()).or_insert(0);
            if *count < KEEP_PER_NODE {
                keep[i] = true;
                *count += 1;
            }
        }
        let mut out = String::new();
        for (e, _) in entries.iter().zip(&keep).filter(|(_, k)| **k) {
            out.push_str(&serde_json::to_string(e).map_err(io::Error::other)?);
            out.push('\n');
        }
        let tmp = self.path.with_extension("jsonl.tmp");
        fs::write(&tmp, out)?;
        fs::rename(&tmp, &self.path)
    }
}
