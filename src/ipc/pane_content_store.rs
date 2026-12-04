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
//! One file per pane under `<dir of daemon-panes.json>/pane-content/` (mode
//! `0700`), named by the lowercase hex SHA-256 of `tag + "\n" + pane_id` (never
//! the raw strings; [`pane_key_hex`]), mode `0600`, written to a temp file and
//! renamed. A record holds the value and the author's stamp, never the
//! interface: that is rebuilt from the value on load, so a stored file never
//! carries an old builder's structure.
//!
//! ## What is deleted, and when
//!
//! The directory holds content, so nothing in it that this daemon cannot
//! manage is left there. At load, every file that is not a well-formed
//! `<64 hex>.json` name (a crashed write's `.tmp` included), and every record
//! that cannot be used (unreadable, unparseable, of a format this daemon does
//! not know, or under the wrong name), is deleted, as is a record whose pane
//! is not a current leaf. A record in a NEWER format than this daemon reads is
//! deleted too: that loses its content on a downgrade, and keeping it would
//! leave content on disk that nothing here can ever replay or remove. Privacy
//! over convenience. A record this daemon understands but cannot rebuild into
//! an interface (over a limit) is kept for its live pane and goes with it.
//!
//! A pane's file is always deleted when its content is dropped, whether or not
//! the content is in memory: the path is computed from `(tag, pane_id)`. A
//! delete that fails for any reason but "not found" is remembered and retried
//! at the next drop and when the store is dropped (shutdown). Logs name a path
//! and a reason, never content.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, warn};

use crate::a2ui::{build_json_snapshot_interface, pane_key_hex, Refusal};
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
    /// Files whose delete failed for a reason other than "not found": retried
    /// at the next drop and when the store is dropped.
    undeleted: HashSet<PathBuf>,
}

impl PaneContentStore {
    pub fn in_memory() -> Self {
        Self {
            dir: None,
            panes: HashMap::new(),
            next_version: 1,
            undeleted: HashSet::new(),
        }
    }

    /// Load every usable record under `dir` and delete what cannot be used
    /// (see the module docs): files with other names, damaged or unknown-format
    /// records, and records whose pane is not `is_leaf` any more.
    pub fn load(dir: PathBuf, is_leaf: impl Fn(&str, &str) -> bool) -> Self {
        let mut store = Self {
            dir: Some(dir.clone()),
            panes: HashMap::new(),
            next_version: 1,
            undeleted: HashSet::new(),
        };
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return store;
        };
        restrict_to_owner(&dir);
        let mut paths: Vec<PathBuf> = Vec::new();
        for entry in entries.filter_map(|e| e.ok()) {
            let path = entry.path();
            if is_record_name(&path) {
                paths.push(path);
            } else if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                warn!(path = %path.display(), reason = "not a record file name", "pane content: deleting");
                store.delete_path(&path);
            }
        }
        paths.sort();
        for path in paths {
            let record = match read_record(&path) {
                Ok(record) => record,
                Err(reason) => {
                    warn!(path = %path.display(), reason, "pane content: deleting");
                    store.delete_path(&path);
                    continue;
                }
            };
            store.next_version = store.next_version.max(record.version.saturating_add(1));
            if !is_leaf(&record.tag, &record.pane_id) {
                debug!(path = %path.display(), "pane content: pane is gone, deleting its record");
                store.delete_path(&path);
                continue;
            }
            let ContentRecordBody::JsonSnapshot { value } = record.content;
            let interface = match build_json_snapshot_interface(
                &record.tag,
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
        let mut interface = build_json_snapshot_interface(tag, pane_id, &value, 0)?;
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

    /// Forget `(tag, pane_id)`'s content: memory, and its file whether or not
    /// the content was in memory (a record skipped at load has a file too).
    pub fn drop_pane(&mut self, tag: &str, pane_id: &str) {
        self.retry_undeleted();
        if let Some(panes) = self.panes.get_mut(tag) {
            panes.remove(pane_id);
            if panes.is_empty() {
                self.panes.remove(tag);
            }
        }
        self.delete(tag, pane_id);
    }

    /// Forget all of `tag`'s content: memory, and every file of one of its
    /// panes, in memory or not.
    pub fn drop_tag(&mut self, tag: &str) {
        self.retry_undeleted();
        let kept = self.panes.remove(tag).unwrap_or_default();
        for pane_id in kept.keys() {
            self.delete(tag, pane_id);
        }
        for path in self.files_recording_tag(tag) {
            self.delete_path(&path);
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

    fn write(&mut self, tag: &str, pane_id: &str, kept: &StoredContent) {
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
        match result {
            // The file is current again: a retry must not delete it.
            Ok(()) => {
                self.undeleted.remove(&path);
            }
            Err(e) => warn!(path = %path.display(), error = %e, "pane content: could not persist"),
        }
    }

    fn delete(&mut self, tag: &str, pane_id: &str) {
        if let Some(path) = self.file_for(tag, pane_id) {
            self.delete_path(&path);
        }
    }

    /// Delete `path`; "not found" is success, any other failure is remembered
    /// for a retry.
    fn delete_path(&mut self, path: &Path) {
        match std::fs::remove_file(path) {
            Ok(()) => {
                self.undeleted.remove(path);
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                self.undeleted.remove(path);
            }
            Err(e) => {
                warn!(path = %path.display(), error = %e, "pane content: could not delete, will retry");
                self.undeleted.insert(path.to_path_buf());
            }
        }
    }

    fn retry_undeleted(&mut self) {
        let paths: Vec<PathBuf> = self.undeleted.iter().cloned().collect();
        for path in paths {
            self.delete_path(&path);
        }
    }

    /// The record files whose record says it is for `tag`, whatever is in memory.
    fn files_recording_tag(&self, tag: &str) -> Vec<PathBuf> {
        #[derive(Deserialize)]
        struct Tagged {
            tag: String,
        }
        let Some(entries) = self.dir.as_ref().and_then(|d| std::fs::read_dir(d).ok()) else {
            return Vec::new();
        };
        entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|path| is_record_name(path))
            .filter(|path| {
                std::fs::read(path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice::<Tagged>(&bytes).ok())
                    .is_some_and(|t| t.tag == tag)
            })
            .collect()
    }
}

/// At shutdown, one last try at the deletes that failed.
impl Drop for PaneContentStore {
    fn drop(&mut self) {
        self.retry_undeleted();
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

/// Parse one record file; `Err` with a fixed reason (never the parser's own
/// message, which can quote content) when it cannot be used.
fn read_record(path: &Path) -> Result<ContentRecord, &'static str> {
    let bytes = std::fs::read(path).map_err(|_| "unreadable")?;
    let record: ContentRecord = serde_json::from_slice(&bytes).map_err(|_| "unparseable")?;
    if record.format != FORMAT {
        return Err("format this daemon does not read");
    }
    if path.file_name().and_then(|n| n.to_str())
        != Some(file_name(&record.tag, &record.pane_id).as_str())
    {
        return Err("file name does not match its record");
    }
    Ok(record)
}

/// `<lowercase hex SHA-256 of tag + "\n" + pane_id>.json`.
fn file_name(tag: &str, pane_id: &str) -> String {
    format!("{}.json", pane_key_hex(tag, pane_id))
}

/// Whether `path`'s file name is `<64 lowercase hex>.json`.
fn is_record_name(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_suffix(".json"))
        .is_some_and(|stem| {
            stem.len() == 64 && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// Write `bytes` to a mode-0600 temp file beside `path`, then rename it over
/// `path`, so a crash mid-write leaves the old file whole.
fn write_private_atomically(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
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

/// Create `dir` (its missing parents by the default rules) with the directory
/// itself mode 0700, and narrow it if it already exists wider.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    restrict_to_owner(dir);
    Ok(())
}

/// Take group and other access off `dir` if it has any (mode 0700).
fn restrict_to_owner(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let Ok(meta) = std::fs::metadata(dir) else {
            return;
        };
        if meta.permissions().mode() & 0o077 != 0 {
            if let Err(e) = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)) {
                warn!(path = %dir.display(), error = %e, "pane content: could not restrict the directory");
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}
