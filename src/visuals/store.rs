//! The snapshot a later Show reads: re-encoded bytes and a line of metadata,
//! for 24 hours.
//!
//! `~/.nostromo/agent-visuals/` (mode 0700; override `NOSTROMO_AGENT_VISUALS_DIR`),
//! one `<visual_id>.png|.jpg` per picture (0600, written under a temporary
//! name and renamed) and one line each in `index.jsonl` (0600). Nothing else
//! is stored: no title, no description, no path, no file name; the
//! conversation holds the text. The store survives a daemon restart until
//! expiry. Every method is blocking: call it from `spawn_blocking`.
//!
//! `turn_key` is the session's prompt count when the tool is called (the
//! counted turn). A wake turn shares its prompt's key.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine;
use chrono::{DateTime, Duration, SubsecRound, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};

use super::encode::{Encoded, Media};
use super::{
    Refusal, HOUR_LIMIT, MAX_PER_HOUR, MAX_PER_TURN, MAX_STORE_BYTES, OFFER_TTL_SECS, STORE_FULL,
    TURN_LIMIT,
};

const INDEX_FILE: &str = "index.jsonl";

/// What the index holds of one picture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualMeta {
    pub visual_id: String,
    pub tag: String,
    pub turn_key: u64,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    pub media_type: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

impl VisualMeta {
    fn file_name(&self) -> String {
        let ext = if self.media_type == Media::Png.as_str() {
            "png"
        } else {
            "jpg"
        };
        format!("{}.{ext}", self.visual_id)
    }
}

type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct VisualStore {
    dir: PathBuf,
    clock: Clock,
    entries: Mutex<Vec<VisualMeta>>,
}

impl VisualStore {
    /// `NOSTROMO_AGENT_VISUALS_DIR`, else `~/.nostromo/agent-visuals`.
    pub fn default_dir() -> PathBuf {
        std::env::var_os("NOSTROMO_AGENT_VISUALS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                dirs_next::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(".nostromo")
                    .join("agent-visuals")
            })
    }

    /// Open (and create) the store in `dir`, reloading its index and sweeping.
    pub fn open(dir: PathBuf) -> Self {
        Self::open_with_clock(dir, Arc::new(Utc::now))
    }

    pub fn open_with_clock(dir: PathBuf, clock: Clock) -> Self {
        let store = Self {
            dir,
            clock,
            entries: Mutex::new(Vec::new()),
        };
        store.load();
        store.sweep();
        store
    }

    /// A store in a fresh private temporary folder (the `Default` policy and tests).
    pub fn in_temp_dir() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("nostromo-visuals-")
            .tempdir()
            .map(tempfile::TempDir::keep)
            .unwrap_or_else(|_| std::env::temp_dir().join("nostromo-visuals"));
        Self::open(dir)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Drop expired pictures, index lines for missing files, and stray files.
    pub fn sweep(&self) {
        let mut entries = self.lock();
        self.sweep_locked(&mut entries);
    }

    /// Store `encoded` for `(tag, turn_key)`, if the counts and the size allow.
    pub fn offer(
        &self,
        tag: &str,
        turn_key: u64,
        encoded: &Encoded,
    ) -> Result<VisualMeta, Refusal> {
        let mut entries = self.lock();
        self.sweep_locked(&mut entries);
        let now = self.now();

        let in_turn = entries
            .iter()
            .filter(|m| m.tag == tag && m.turn_key == turn_key)
            .count();
        if in_turn >= MAX_PER_TURN {
            return Err(TURN_LIMIT);
        }
        let hour_ago = now - Duration::hours(1);
        let in_hour = entries
            .iter()
            .filter(|m| m.tag == tag && m.created_at > hour_ago)
            .count();
        if in_hour >= MAX_PER_HOUR {
            return Err(HOUR_LIMIT);
        }
        let held: u64 = entries.iter().map(|m| m.bytes).sum();
        if held + encoded.bytes.len() as u64 > MAX_STORE_BYTES {
            return Err(STORE_FULL);
        }

        let meta = VisualMeta {
            visual_id: new_visual_id(),
            tag: tag.to_string(),
            turn_key,
            created_at: now,
            expires_at: now + Duration::seconds(OFFER_TTL_SECS),
            media_type: encoded.media.as_str().to_string(),
            width: encoded.width,
            height: encoded.height,
            bytes: encoded.bytes.len() as u64,
        };
        self.write_picture(&meta, &encoded.bytes)
            .map_err(|_| STORE_FULL)?;
        if self.append_index(&meta).is_err() {
            let _ = std::fs::remove_file(self.dir.join(meta.file_name()));
            return Err(STORE_FULL);
        }
        entries.push(meta.clone());
        Ok(meta)
    }

    /// The picture, only while unexpired and intact.
    pub fn get(&self, visual_id: &str) -> Option<(VisualMeta, Vec<u8>)> {
        let meta = {
            let entries = self.lock();
            entries.iter().find(|m| m.visual_id == visual_id)?.clone()
        };
        if meta.expires_at <= self.now() {
            return None;
        }
        let bytes = std::fs::read(self.dir.join(meta.file_name())).ok()?;
        (bytes.len() as u64 == meta.bytes).then_some((meta, bytes))
    }

    /// [`Self::get`] for a picture of focus `tag` only: a Show of `visual_id`
    /// under another tag finds nothing.
    pub fn get_for(&self, tag: &str, visual_id: &str) -> Option<(VisualMeta, Vec<u8>)> {
        self.get(visual_id).filter(|(meta, _)| meta.tag == tag)
    }

    // ── internals ────────────────────────────────────────────────────────────

    fn now(&self) -> DateTime<Utc> {
        (self.clock)().trunc_subsecs(0)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<VisualMeta>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ensure_dir(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))
    }

    fn load(&self) {
        let _ = self.ensure_dir();
        let text = std::fs::read_to_string(self.dir.join(INDEX_FILE)).unwrap_or_default();
        let loaded: Vec<VisualMeta> = text
            .lines()
            .filter_map(|l| serde_json::from_str::<VisualMeta>(l).ok())
            .filter(|m| is_well_formed_id(&m.visual_id))
            .collect();
        *self.lock() = loaded;
    }

    fn sweep_locked(&self, entries: &mut Vec<VisualMeta>) {
        let now = self.now();
        let before = entries.len();
        entries.retain(|m| {
            let path = self.dir.join(m.file_name());
            if m.expires_at <= now {
                let _ = std::fs::remove_file(&path);
                return false;
            }
            // A file that is gone, or whose size differs from the index, is gone.
            std::fs::metadata(&path).is_ok_and(|f| f.len() == m.bytes)
        });
        // Stray picture and temporary files nothing in the index names. Anything else in the
        // folder (it can be moved by an environment variable) is not ours to delete.
        if let Ok(read) = std::fs::read_dir(&self.dir) {
            for item in read.flatten() {
                let name = item.file_name().to_string_lossy().to_string();
                if name == INDEX_FILE || name == format!("{INDEX_FILE}.tmp") {
                    continue;
                }
                if is_ours(&name) && !entries.iter().any(|m| m.file_name() == name) {
                    let _ = std::fs::remove_file(item.path());
                }
            }
        }
        if entries.len() != before || !self.dir.join(INDEX_FILE).exists() {
            let _ = self.rewrite_index(entries);
        }
    }

    fn write_picture(&self, meta: &VisualMeta, bytes: &[u8]) -> std::io::Result<()> {
        self.ensure_dir()?;
        let tmp = self.dir.join(format!("{}.tmp", meta.visual_id));
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        let written = f.write_all(bytes).and_then(|()| f.sync_all());
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        std::fs::rename(&tmp, self.dir.join(meta.file_name())).inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
    }

    fn append_index(&self, meta: &VisualMeta) -> std::io::Result<()> {
        let mut line = serde_json::to_string(meta).map_err(std::io::Error::other)?;
        line.push('\n');
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(self.dir.join(INDEX_FILE))?
            .write_all(line.as_bytes())
    }

    fn rewrite_index(&self, entries: &[VisualMeta]) -> std::io::Result<()> {
        self.ensure_dir()?;
        let tmp = self.dir.join(format!("{INDEX_FILE}.tmp"));
        let mut body = String::new();
        for m in entries {
            body.push_str(&serde_json::to_string(m).map_err(std::io::Error::other)?);
            body.push('\n');
        }
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(body.as_bytes())?;
        std::fs::rename(&tmp, self.dir.join(INDEX_FILE))
    }
}

/// `v_` and 22 base64url characters (128 random bits). Opaque.
fn new_visual_id() -> String {
    let mut raw = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut raw);
    format!(
        "v_{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw)
    )
}

/// A `visual_id` as `new_visual_id` makes it: it is also a file name, so
/// anything else in the index is ignored.
pub fn is_well_formed_id(id: &str) -> bool {
    id.strip_prefix("v_").is_some_and(|rest| {
        rest.len() == 22
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// A name this store writes: `<id>.png`, `<id>.jpg` or `<id>.tmp`.
fn is_ours(name: &str) -> bool {
    ["png", "jpg", "tmp"].iter().any(|ext| {
        name.strip_suffix(ext)
            .and_then(|s| s.strip_suffix('.'))
            .is_some_and(is_well_formed_id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, Ordering};

    fn pic(n: usize) -> Encoded {
        let mut bytes = vec![0x89, b'P', b'N', b'G'];
        bytes.resize(n, 7);
        Encoded {
            width: 2,
            height: 2,
            media: Media::Png,
            bytes,
        }
    }

    fn store(clock_secs: &Arc<AtomicI64>) -> (tempfile::TempDir, VisualStore) {
        let dir = tempfile::tempdir().unwrap();
        let secs = Arc::clone(clock_secs);
        let s = VisualStore::open_with_clock(
            dir.path().join("v"),
            Arc::new(move || DateTime::from_timestamp(secs.load(Ordering::SeqCst), 0).unwrap()),
        );
        (dir, s)
    }

    #[test]
    fn offer_get_modes_and_restart() {
        let clock = Arc::new(AtomicI64::new(1_800_000_000));
        let (_d, s) = store(&clock);
        let m = s.offer("t", 1, &pic(50)).unwrap();
        assert!(is_well_formed_id(&m.visual_id));
        assert_eq!(m.expires_at - m.created_at, Duration::hours(24));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(s.dir()), 0o700);
        assert_eq!(mode(&s.dir().join(m.file_name())), 0o600);
        assert_eq!(mode(&s.dir().join(INDEX_FILE)), 0o600);
        assert_eq!(s.get(&m.visual_id).unwrap().1.len(), 50);
        // a restart on the same directory
        let secs = Arc::clone(&clock);
        let again = VisualStore::open_with_clock(
            s.dir().to_path_buf(),
            Arc::new(move || DateTime::from_timestamp(secs.load(Ordering::SeqCst), 0).unwrap()),
        );
        assert!(again.get(&m.visual_id).is_some());
        // the index names no text or path
        let index = std::fs::read_to_string(s.dir().join(INDEX_FILE)).unwrap();
        assert!(
            !index.contains("description") && !index.contains("title") && !index.contains("path")
        );
    }

    #[test]
    fn expiry_sweeps_the_file() {
        let clock = Arc::new(AtomicI64::new(1_800_000_000));
        let (_d, s) = store(&clock);
        let m = s.offer("t", 1, &pic(50)).unwrap();
        clock.fetch_add(OFFER_TTL_SECS, Ordering::SeqCst);
        assert!(s.get(&m.visual_id).is_none());
        s.sweep();
        assert!(!s.dir().join(m.file_name()).exists());
    }

    #[test]
    fn the_caps() {
        let clock = Arc::new(AtomicI64::new(1_800_000_000));
        let (_d, s) = store(&clock);
        for _ in 0..4 {
            s.offer("t", 1, &pic(20)).unwrap();
        }
        assert_eq!(s.offer("t", 1, &pic(20)).unwrap_err(), TURN_LIMIT);
        // other turns, up to 20 an hour for the tag
        for turn in 2..=6 {
            for _ in 0..4 {
                if turn == 6 && s.lock().len() >= 20 {
                    break;
                }
                s.offer("t", turn, &pic(20)).unwrap();
            }
        }
        assert_eq!(s.offer("t", 9, &pic(20)).unwrap_err(), HOUR_LIMIT);
        // another focus is unaffected
        assert!(s.offer("other", 1, &pic(20)).is_ok());
        // an hour later the count is clear
        clock.fetch_add(3601, Ordering::SeqCst);
        assert!(s.offer("t", 9, &pic(20)).is_ok());
    }

    #[test]
    fn stray_and_mismatched_files_go() {
        let clock = Arc::new(AtomicI64::new(1_800_000_000));
        let (_d, s) = store(&clock);
        let m = s.offer("t", 1, &pic(50)).unwrap();
        let stray = format!("{}.png", "v_0123456789012345678901");
        assert!(is_well_formed_id("v_0123456789012345678901"));
        std::fs::write(s.dir().join(&stray), b"x").unwrap();
        std::fs::write(s.dir().join("v_abcdefghijABCDEFGHIJ-_.tmp"), b"x").unwrap();
        std::fs::write(s.dir().join("notes.txt"), b"keep").unwrap();
        std::fs::write(s.dir().join("stray.png"), b"keep").unwrap();
        std::fs::write(s.dir().join(m.file_name()), b"short").unwrap();
        assert!(s.get(&m.visual_id).is_none());
        s.sweep();
        assert!(!s.dir().join(&stray).exists());
        assert!(
            s.dir().join("notes.txt").exists(),
            "an unrelated file survives"
        );
        assert!(
            s.dir().join("stray.png").exists(),
            "so does a name that is no picture id"
        );
        assert!(!s.dir().join("v_abcdefghijABCDEFGHIJ-_.tmp").exists());
        assert!(s.lock().is_empty());
    }
}
