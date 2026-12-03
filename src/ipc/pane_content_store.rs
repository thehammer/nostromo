//! Agent-authored pane content the daemon keeps (A2UI slice 1): a
//! `json_snapshot` an agent pushed, with the described interface built from it,
//! its author's stamp and a version.
//!
//! Only agent content is kept here. Content from a live source is regenerated
//! from its binding; this is the content with no source to regenerate from, so
//! it is replayed to a late attach and survives an app relaunch and a daemon
//! restart (PRD "State and replay").
//!
//! ## On disk
//!
//! One file per pane under `<dir of daemon-panes.json>/pane-content/`, named by
//! the lowercase hex SHA-256 of `tag + "\n" + pane_id` (never the raw strings),
//! mode `0600`, written to a temp file and renamed. A record holds the value
//! and the author's stamp, never the interface: that is rebuilt from the value
//! on load, so a stored file never carries an old builder's structure. An
//! unreadable or unknown-format file is skipped with a `warn!` and left alone.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use ring::digest;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, warn};

use crate::a2ui::{build_json_snapshot_interface, Refusal};
use crate::ipc::protocol::{DescribedInterfaceWire, PaneAuthor, PaneContentWire, ServerMsg};

/// The record format this code writes and reads.
const FORMAT: u32 = 1;

/// One kept pane content.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredContent {
    /// The author's audience as it was when the content was sent (T7).
    pub author: PaneAuthor,
    pub version: u64,
    /// What the agent pushed.
    pub value: Value,
    /// Built from `value` by the daemon; never stored.
    pub interface: DescribedInterfaceWire,
}

/// Kept agent content, by tag then pane id, plus where it is persisted.
pub struct PaneContentStore {
    /// `None`: kept in memory only.
    dir: Option<PathBuf>,
    panes: HashMap<String, HashMap<String, StoredContent>>,
    /// The version the next changed interface takes: 1 + the highest version
    /// ever loaded or issued, so versions only go up across a restart too.
    next_version: u64,
}

impl PaneContentStore {
    pub fn in_memory() -> Self {
        Self {
            dir: None,
            panes: HashMap::new(),
            next_version: 1,
        }
    }

    /// Load every readable record under `dir`. A record whose pane is not
    /// `is_leaf` any more is dropped and its file deleted; one that cannot be
    /// used is skipped and left on disk.
    pub fn load(dir: PathBuf, is_leaf: impl Fn(&str, &str) -> bool) -> Self {
        let mut store = Self {
            dir: Some(dir.clone()),
            panes: HashMap::new(),
            next_version: 1,
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return store;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|ext| ext == "json"))
            .collect();
        paths.sort();
        for path in paths {
            let Some(record) = read_record(&path) else {
                continue;
            };
            store.next_version = store.next_version.max(record.version.saturating_add(1));
            if !is_leaf(&record.tag, &record.pane_id) {
                debug!(path = %path.display(), "pane content: pane is gone, deleting its record");
                remove_file(&path);
                continue;
            }
            let ContentRecordBody::JsonSnapshot { value } = record.content;
            let interface = match build_json_snapshot_interface(
                &record.pane_id,
                &value,
                record.version,
            ) {
                Ok(interface) => interface,
                Err(refusal) => {
                    warn!(path = %path.display(), %refusal, "pane content: cannot rebuild, skipping");
                    continue;
                }
            };
            store.panes.entry(record.tag).or_default().insert(
                record.pane_id,
                StoredContent {
                    author: record.author,
                    version: record.version,
                    value,
                    interface,
                },
            );
        }
        store
    }

    /// Build the described interface for `value` and, when `keep`, keep it as
    /// `(tag, pane_id)`'s content. `Err` (nothing changed) when it is too
    /// large. The version stays when the rebuilt interface equals the kept
    /// one, else it is a new one. Returns the content to broadcast.
    pub fn put(
        &mut self,
        tag: &str,
        pane_id: &str,
        value: Value,
        author: &PaneAuthor,
        keep: bool,
    ) -> Result<PaneContentWire, Refusal> {
        let mut interface = build_json_snapshot_interface(pane_id, &value, 0)?;
        let unchanged = self
            .panes
            .get(tag)
            .and_then(|panes| panes.get(pane_id))
            .filter(|kept| kept.interface.messages == interface.messages)
            .map(|kept| kept.version);
        interface.version = unchanged.unwrap_or_else(|| self.take_version());
        let wire = PaneContentWire::JsonSnapshot {
            value: value.clone(),
            interface: Some(interface.clone()),
        };
        if keep {
            let kept = StoredContent {
                author: author.clone(),
                version: interface.version,
                value,
                interface,
            };
            self.write(tag, pane_id, &kept);
            self.panes
                .entry(tag.to_string())
                .or_default()
                .insert(pane_id.to_string(), kept);
        }
        Ok(wire)
    }

    /// Forget `(tag, pane_id)`'s content, memory and file.
    pub fn drop_pane(&mut self, tag: &str, pane_id: &str) {
        let Some(panes) = self.panes.get_mut(tag) else {
            return;
        };
        if panes.remove(pane_id).is_some() {
            self.delete(tag, pane_id);
        }
        if self.panes.get(tag).is_some_and(|p| p.is_empty()) {
            self.panes.remove(tag);
        }
    }

    /// Forget all of `tag`'s content, memory and files.
    pub fn drop_tag(&mut self, tag: &str) {
        if let Some(panes) = self.panes.remove(tag) {
            for pane_id in panes.keys() {
                self.delete(tag, pane_id);
            }
        }
    }

    /// Forget the content of every pane of `tag` that is not in `live`.
    pub fn retain_panes(&mut self, tag: &str, live: &HashSet<String>) {
        let gone: Vec<String> = self
            .panes
            .get(tag)
            .map(|panes| {
                panes
                    .keys()
                    .filter(|p| !live.contains(*p))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for pane_id in gone {
            self.drop_pane(tag, &pane_id);
        }
    }

    /// One `PaneContent` frame per kept pane, stamped with its stored author,
    /// in tag then pane order.
    pub fn frames(&self) -> Vec<ServerMsg> {
        let mut frames: Vec<ServerMsg> = self
            .panes
            .iter()
            .flat_map(|(tag, panes)| {
                panes
                    .iter()
                    .map(move |(pane_id, kept)| ServerMsg::PaneContent {
                        tag: tag.clone(),
                        pane_id: pane_id.clone(),
                        content: PaneContentWire::JsonSnapshot {
                            value: kept.value.clone(),
                            interface: Some(kept.interface.clone()),
                        },
                        freshness: None,
                        address: None,
                        author: Some(kept.author.clone()),
                    })
            })
            .collect();
        frames.sort_by(|a, b| match (a, b) {
            (
                ServerMsg::PaneContent {
                    tag: ta,
                    pane_id: pa,
                    ..
                },
                ServerMsg::PaneContent {
                    tag: tb,
                    pane_id: pb,
                    ..
                },
            ) => (ta, pa).cmp(&(tb, pb)),
            _ => std::cmp::Ordering::Equal,
        });
        frames
    }

    /// What is kept for `(tag, pane_id)`, if anything.
    pub fn get(&self, tag: &str, pane_id: &str) -> Option<&StoredContent> {
        self.panes.get(tag)?.get(pane_id)
    }

    /// The file `(tag, pane_id)` is (or would be) kept in, if this store is on disk.
    pub fn file_for(&self, tag: &str, pane_id: &str) -> Option<PathBuf> {
        self.dir
            .as_ref()
            .map(|dir| dir.join(file_name(tag, pane_id)))
    }

    fn take_version(&mut self) -> u64 {
        let version = self.next_version;
        self.next_version += 1;
        version
    }

    fn write(&self, tag: &str, pane_id: &str, kept: &StoredContent) {
        let Some(path) = self.file_for(tag, pane_id) else {
            return;
        };
        let record = ContentRecord {
            format: FORMAT,
            tag: tag.to_string(),
            pane_id: pane_id.to_string(),
            author: kept.author.clone(),
            version: kept.version,
            content: ContentRecordBody::JsonSnapshot {
                value: kept.value.clone(),
            },
        };
        let result = serde_json::to_vec(&record)
            .map_err(std::io::Error::other)
            .and_then(|bytes| write_private_atomically(&path, &bytes));
        if let Err(e) = result {
            warn!(path = %path.display(), error = %e, "pane content: could not persist");
        }
    }

    fn delete(&self, tag: &str, pane_id: &str) {
        if let Some(path) = self.file_for(tag, pane_id) {
            remove_file(&path);
        }
    }
}

// ── the record ──────────────────────────────────────────────────────────────

#[derive(Serialize, Deserialize)]
struct ContentRecord {
    format: u32,
    tag: String,
    pane_id: String,
    author: PaneAuthor,
    version: u64,
    content: ContentRecordBody,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ContentRecordBody {
    JsonSnapshot { value: Value },
}

/// Parse one record file; `None` (after a `warn!`) when it cannot be used.
fn read_record(path: &Path) -> Option<ContentRecord> {
    let bytes = std::fs::read(path)
        .inspect_err(
            |e| warn!(path = %path.display(), error = %e, "pane content: unreadable, skipping"),
        )
        .ok()?;
    let record: ContentRecord = serde_json::from_slice(&bytes)
        .inspect_err(
            |e| warn!(path = %path.display(), error = %e, "pane content: unparseable, skipping"),
        )
        .ok()?;
    if record.format != FORMAT {
        warn!(path = %path.display(), format = record.format, "pane content: unknown format, skipping");
        return None;
    }
    if path.file_name().and_then(|n| n.to_str())
        != Some(file_name(&record.tag, &record.pane_id).as_str())
    {
        warn!(path = %path.display(), "pane content: file name does not match its record, skipping");
        return None;
    }
    Some(record)
}

/// `<lowercase hex SHA-256 of tag + "\n" + pane_id>.json`.
fn file_name(tag: &str, pane_id: &str) -> String {
    let digest = digest::digest(&digest::SHA256, format!("{tag}\n{pane_id}").as_bytes());
    let mut name = String::with_capacity(70);
    for byte in digest.as_ref() {
        name.push_str(&format!("{byte:02x}"));
    }
    name.push_str(".json");
    name
}

/// Write `bytes` to a mode-0600 temp file beside `path`, then rename it over
/// `path`, so a crash mid-write leaves the old file whole.
fn write_private_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp_name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    tmp_name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(tmp_name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = options
        .open(&tmp)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn remove_file(path: &Path) {
    if let Err(e) = std::fs::remove_file(path) {
        if e.kind() != std::io::ErrorKind::NotFound {
            warn!(path = %path.display(), error = %e, "pane content: could not delete");
        }
    }
}
