//! The stand-up reports folder: which files count, and how they are read.
//!
//! Everything in the folder is untrusted. A symbolic link is never followed
//! (not the folder, not a file), only regular files named
//! `YYYY-MM-DD.json` / `YYYY-MM-DD.md` are considered, and a file is read
//! with `O_NOFOLLOW`, re-checked with `fstat` and never past
//! [`MAX_FILE_BYTES`] + 1 bytes.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

use chrono::NaiveDate;

use super::contract::{self, ParseCtx, MAX_FILE_BYTES};
use super::wire::{DaySummary, MalformedCode, StandupDay, StandupOutcome};

/// What the folder itself is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderCheck {
    /// A real directory.
    Directory,
    /// Missing, a symbolic link, or not a directory.
    NotSetUp,
    /// It exists but cannot be inspected.
    Unreadable,
}

/// `lstat` the folder: a link counts as not set up and is never followed.
pub fn check_folder(dir: &Path) -> FolderCheck {
    match fs::symlink_metadata(dir) {
        Ok(meta) if meta.is_dir() => FolderCheck::Directory,
        Ok(_) => FolderCheck::NotSetUp,
        Err(e) if e.kind() == io::ErrorKind::NotFound => FolderCheck::NotSetUp,
        Err(e) if e.raw_os_error() == Some(libc::ENOTDIR) => FolderCheck::NotSetUp,
        Err(_) => FolderCheck::Unreadable,
    }
}

/// The date of a `YYYY-MM-DD.json` / `YYYY-MM-DD.md` file name, and whether it
/// is the JSON. Anything else (dotfiles, temp files, other names) is `None`.
pub fn parse_name(name: &str) -> Option<(NaiveDate, bool)> {
    let (stem, is_json) = match name.rsplit_once('.')? {
        (stem, "json") => (stem, true),
        (stem, "md") => (stem, false),
        _ => return None,
    };
    let b = stem.as_bytes();
    let shape = b.len() == 10
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            _ => c.is_ascii_digit(),
        });
    if !shape {
        return None;
    }
    let date = NaiveDate::parse_from_str(stem, "%Y-%m-%d").ok()?;
    Some((date, is_json))
}

/// A cheap fingerprint of a file: if it is unchanged the cached parse is kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileKey {
    len: u64,
    mtime: Option<SystemTime>,
    ino: u64,
}

/// What the folder holds for one date.
#[derive(Debug, Clone, Default)]
pub struct DayFiles {
    pub json: Option<FileKey>,
    pub md: bool,
}

/// The regular `.json` and `.md` files of `dir` by date. A symbolic link, a
/// subfolder, a dotfile or a name that does not match is not listed.
pub fn list(dir: &Path) -> io::Result<BTreeMap<NaiveDate, DayFiles>> {
    let mut days: BTreeMap<NaiveDate, DayFiles> = BTreeMap::new();
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some((date, is_json)) = name.to_str().and_then(parse_name) else {
            continue;
        };
        // `DirEntry::metadata` does not follow links.
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let files = days.entry(date).or_default();
        if is_json {
            files.json = Some(FileKey {
                len: meta.len(),
                mtime: meta.modified().ok(),
                ino: meta.ino(),
            });
        } else {
            files.md = true;
        }
    }
    Ok(days)
}

/// Reads files and counts how many it opened (a test seam: a refused request
/// must open none).
#[derive(Debug, Clone, Default)]
pub struct Reader {
    reads: Arc<AtomicU64>,
}

impl Reader {
    /// How many files were opened for reading so far.
    pub fn count(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }

    /// The file's bytes, at most [`MAX_FILE_BYTES`] + 1 of them. Refuses
    /// anything that is not a regular file and never follows a link.
    pub fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if !fs::symlink_metadata(path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        // `O_NONBLOCK` so a file swapped for a FIFO after the check above
        // cannot make the open wait for a writer.
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?;
        read_bounded(file)
    }
}

fn read_bounded(file: File) -> io::Result<Vec<u8>> {
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// A parsed day and its list entry, computed once per change of the file.
#[derive(Debug, Clone)]
pub struct ParsedDay {
    pub day: Arc<StandupDay>,
    pub summary: DaySummary,
}

impl ParsedDay {
    pub fn new(day: StandupDay) -> Self {
        let summary = DaySummary {
            date: day.date.clone(),
            outcome: day.outcome,
            item_count: contract::item_count(&day),
            has_json: day.outcome != StandupOutcome::MarkdownOnly,
            has_md: day.has_md,
        };
        ParsedDay {
            day: Arc::new(day),
            summary,
        }
    }
}

/// Parses are cached per date, keyed by the file's fingerprint and the parts
/// of the context that change the result. A day that could not be read is
/// never cached: it is tried again on the next build (a `chmod` changes only
/// the file's ctime, which the fingerprint does not see).
#[derive(Default)]
pub struct ParseCache {
    entries: HashMap<NaiveDate, Cached>,
}

struct Cached {
    key: FileKey,
    has_md: bool,
    jira_host: Option<String>,
    parsed: ParsedDay,
}

impl ParseCache {
    /// The parsed day for `date`'s JSON, re-reading it only when it changed.
    pub fn day(
        &mut self,
        reader: &Reader,
        dir: &Path,
        date: NaiveDate,
        key: &FileKey,
        ctx: &ParseCtx,
    ) -> ParsedDay {
        if let Some(c) = self.entries.get(&date) {
            if &c.key == key && c.has_md == ctx.has_md && c.jira_host == ctx.jira_host {
                return c.parsed.clone();
            }
        }
        let parsed = ParsedDay::new(read_day(reader, dir, date, ctx));
        if parsed.day.malformed_code == Some(MalformedCode::Unreadable) {
            self.entries.remove(&date);
        } else {
            self.entries.insert(
                date,
                Cached {
                    key: key.clone(),
                    has_md: ctx.has_md,
                    jira_host: ctx.jira_host.clone(),
                    parsed: parsed.clone(),
                },
            );
        }
        parsed
    }

    /// Forget dates that no longer have a JSON file.
    pub fn retain(&mut self, keep: impl Fn(&NaiveDate) -> bool) {
        self.entries.retain(|d, _| keep(d));
    }
}

/// The path of `date`'s file with the extension `ext`.
pub fn file_path(dir: &Path, date: NaiveDate, ext: &str) -> PathBuf {
    dir.join(format!("{date}.{ext}"))
}

/// Read and parse `date`'s JSON. A failed read is an `unreadable` day.
pub fn read_day(reader: &Reader, dir: &Path, date: NaiveDate, ctx: &ParseCtx) -> StandupDay {
    match reader.read(&file_path(dir, date, "json")) {
        Ok(bytes) => {
            let day = contract::parse(date, &bytes, ctx);
            tracing::debug!(
                date = %day.date,
                outcome = ?day.outcome,
                malformed_code = ?day.malformed_code,
                bytes = bytes.len(),
                "standup: report parsed"
            );
            day
        }
        Err(e) => {
            tracing::debug!(date = %date, error_kind = ?e.kind(), "standup: report unreadable");
            contract::unreadable(date, ctx)
        }
    }
}
