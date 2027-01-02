//! What each linked pull request holds, for Lambert: the names it adds and the
//! list in its body of what it left for another task. Cached on disk at
//! `<dir>/pr-contents.json`, with which join warnings sessions have been told.
//!
//! **No patch and no body is kept**, on disk or here: only what `lambert-core`
//! read out of them. The daemon fills the cache
//! (`lambert_host::pr_refresh`); answering from it never reaches the network.
//!
//! What was not read is never answered as read. A failed read keeps what was
//! held, under its old head; once the pull request is known to have moved past
//! that head, its old names are no longer given.
//!
//! A missing or unreadable file is an empty cache: everything reads as "not
//! checked" until it is fetched again.
//!
//! What is kept holds words from the added lines and UI strings in full, so the
//! file is its owner's only (mode 0600).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use lambert_core::loose_ends::{LooseEnd, Report};
use lambert_core::pr_names::PrNames;
use lambert_core::sources::{LooseEndsFact, PrNamesFact};
use serde::{Deserialize, Serialize};

const FILE: &str = "pr-contents.json";
const NOT_YET: &str = "not checked yet";

/// [`Report`] as stored: the crate's own type cannot be read back.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredReport {
    Listed(Vec<StoredEnd>),
    NoReport,
    Unreadable { why: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredEnd {
    missing: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task: Option<String>,
    until_then: String,
}

impl From<Report> for StoredReport {
    fn from(report: Report) -> Self {
        match report {
            Report::Listed(ends) => Self::Listed(
                ends.into_iter()
                    .map(|e| StoredEnd {
                        missing: e.missing,
                        name: e.name,
                        task: e.task,
                        until_then: e.until_then,
                    })
                    .collect(),
            ),
            Report::NoReport => Self::NoReport,
            Report::Unreadable { why } => Self::Unreadable { why },
        }
    }
}

impl From<StoredReport> for Report {
    fn from(stored: StoredReport) -> Self {
        match stored {
            StoredReport::Listed(ends) => Self::Listed(
                ends.into_iter()
                    .map(|e| LooseEnd {
                        missing: e.missing,
                        name: e.name,
                        task: e.task,
                        until_then: e.until_then,
                    })
                    .collect(),
            ),
            StoredReport::NoReport => Self::NoReport,
            StoredReport::Unreadable { why } => Self::Unreadable { why },
        }
    }
}

/// A pull request whose changed files were read.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Read {
    head: String,
    names: PrNames,
    fetched_at: DateTime<Utc>,
    /// It was merged when read, so it is not read again.
    merged: bool,
}

/// Why the last read of a pull request did not succeed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Failed {
    why: String,
    /// The head seen since the one held, whose files were not read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved_to: Option<String>,
    /// `moved_to` has more changed files than are read, and always will.
    #[serde(default)]
    too_many: bool,
    /// It was merged when that was found.
    #[serde(default)]
    merged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    read: Option<Read>,
    /// What the body said was left when it was last read, whether or not the
    /// changed files could be.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    left: Option<StoredReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failed: Option<Failed>,
    /// When a read was last tried.
    tried_at: DateTime<Utc>,
}

/// Where telling one session about one warning stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Telling {
    /// Told, or given up on: nothing more is sent.
    Done,
    /// Not delivered yet; first tried at `since`.
    Failing { since: DateTime<Utc> },
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    /// By canonical URL. Required, so that a file of another shape is not
    /// mistaken for an empty cache.
    prs: HashMap<String, Entry>,
    /// By warning key, then session tag.
    #[serde(default)]
    told: BTreeMap<String, BTreeMap<String, Telling>>,
    /// Warnings seen with no open pull request, which nobody is told of.
    #[serde(default)]
    known: BTreeSet<String>,
}

/// The cache. [`PrContents::default`] is held in memory only.
#[derive(Default)]
pub struct PrContents {
    path: Option<PathBuf>,
    stored: Mutex<Stored>,
}

/// A successful read of a pull request, as [`PrContents::store`] takes it.
pub struct NewRead {
    pub head: String,
    pub names: PrNames,
    pub left: Report,
    pub merged: bool,
}

/// A read that did not succeed, as [`PrContents::fail`] takes it.
#[derive(Default)]
pub struct NewFailure {
    /// A short reason in our own words.
    pub why: String,
    /// The head the pull request has now, when that was learnt.
    pub head: Option<String>,
    /// What its body says was left, when the body was read.
    pub left: Option<Report>,
    pub too_many: bool,
    pub merged: bool,
}

impl PrContents {
    /// Loads `<dir>/pr-contents.json`.
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        let path = dir.into().join(FILE);
        let stored = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!(
                    line = e.line(),
                    column = e.column(),
                    "the PR-contents cache does not parse; starting empty"
                );
                Stored::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                tracing::info!("no PR-contents cache yet; starting empty");
                Stored::default()
            }
            Err(e) => {
                tracing::warn!(error = %e, "the PR-contents cache cannot be read; starting empty");
                Stored::default()
            }
        };
        Self {
            path: Some(path),
            stored: Mutex::new(stored),
        }
    }

    /// The names the pull request at `url` adds.
    pub fn pr_names(&self, url: &str) -> PrNamesFact {
        let stored = self.lock();
        let not_checked = |why: &str| PrNamesFact::NotChecked {
            why: why.to_owned(),
        };
        let Some(entry) = stored.prs.get(url) else {
            return not_checked(NOT_YET);
        };
        match (&entry.read, &entry.failed) {
            (_, Some(f)) if f.moved_to.is_some() => not_checked(&f.why),
            (Some(read), _) => PrNamesFact::Checked {
                head: read.head.clone(),
                names: read.names.clone(),
            },
            (None, Some(f)) => not_checked(&f.why),
            (None, None) => not_checked(NOT_YET),
        }
    }

    /// What the body of the pull request at `url` says was left.
    pub fn loose_ends(&self, url: &str) -> LooseEndsFact {
        let stored = self.lock();
        let not_fetched = |why: &str| LooseEndsFact::NotFetched {
            why: why.to_owned(),
        };
        let Some(entry) = stored.prs.get(url) else {
            return not_fetched(NOT_YET);
        };
        match (&entry.left, &entry.failed) {
            (Some(left), _) => LooseEndsFact::Fetched(left.clone().into()),
            (None, Some(f)) => not_fetched(&f.why),
            (None, None) => not_fetched(NOT_YET),
        }
    }

    /// Whether nothing more is ever to be read of `url`: it was read, or found
    /// unreadable for good, after it merged.
    pub fn is_final(&self, url: &str) -> bool {
        self.entry_is(url, |e| match (&e.read, &e.failed) {
            (_, Some(f)) => f.too_many && f.merged,
            (Some(read), None) => read.merged,
            (None, None) => false,
        })
    }

    pub fn tried_at(&self, url: &str) -> Option<DateTime<Utc>> {
        self.lock().prs.get(url).map(|e| e.tried_at)
    }

    /// Whether the files of `head` were already read, so that only the body of
    /// `url` can have changed.
    pub fn holds_head(&self, url: &str, head: &str) -> bool {
        self.entry_is(url, |e| e.read.as_ref().is_some_and(|r| r.head == head))
    }

    /// Whether `head` of `url` is known to have too many changed files.
    pub fn has_too_many(&self, url: &str, head: &str) -> bool {
        self.entry_is(url, |e| {
            e.failed
                .as_ref()
                .is_some_and(|f| f.too_many && f.moved_to.as_deref() == Some(head))
        })
    }

    /// The body was read again at the head already held.
    pub fn update_body(&self, url: &str, left: Report, merged: bool, now: DateTime<Utc>) {
        let mut stored = self.lock();
        let Some(entry) = stored.prs.get_mut(url) else {
            return;
        };
        let Some(read) = entry.read.as_mut() else {
            return;
        };
        read.merged = merged;
        read.fetched_at = now;
        entry.left = Some(left.into());
        entry.failed = None;
        entry.tried_at = now;
        self.persist(&stored);
    }

    pub fn store(&self, url: &str, new: NewRead, now: DateTime<Utc>) {
        let mut stored = self.lock();
        let read = Read {
            head: new.head,
            names: new.names,
            fetched_at: now,
            merged: new.merged,
        };
        stored.prs.insert(
            url.to_owned(),
            Entry {
                read: Some(read),
                left: Some(new.left.into()),
                failed: None,
                tried_at: now,
            },
        );
        self.persist(&stored);
    }

    /// Notes that the changed files of `url`, or all of it, could not be read.
    /// Names already held stay, under their old head; a body that was read
    /// replaces the list held.
    pub fn fail(&self, url: &str, new: NewFailure, now: DateTime<Utc>) {
        let mut stored = self.lock();
        note_failure(&mut stored, url, new, now);
        self.persist(&stored);
    }

    /// The same failure, which learnt nothing of any head, for each of `urls`:
    /// the file is written once for all of them.
    pub fn fail_all<'a>(
        &self,
        urls: impl IntoIterator<Item = &'a str>,
        why: &str,
        now: DateTime<Utc>,
    ) {
        let mut stored = self.lock();
        for url in urls {
            let failure = NewFailure {
                why: why.to_owned(),
                ..NewFailure::default()
            };
            note_failure(&mut stored, url, failure, now);
        }
        self.persist(&stored);
    }

    pub fn telling(&self, key: &str, session: &str) -> Option<Telling> {
        self.lock().told.get(key)?.get(session).copied()
    }

    /// Records `telling` for `session` of each warning in `keys`.
    pub fn set_telling<'a>(
        &self,
        session: &str,
        keys: impl IntoIterator<Item = &'a str>,
        telling: impl Fn(Option<Telling>) -> Telling,
    ) {
        let mut stored = self.lock();
        for key in keys {
            let sessions = stored.told.entry(key.to_owned()).or_default();
            let next = telling(sessions.get(session).copied());
            sessions.insert(session.to_owned(), next);
        }
        self.persist(&stored);
    }

    /// Records warnings nobody is to be told of.
    pub fn note_known<'a>(&self, keys: impl IntoIterator<Item = &'a str>) {
        let mut stored = self.lock();
        let mut added = false;
        for key in keys {
            added |= stored.known.insert(key.to_owned());
        }
        if added {
            self.persist(&stored);
        }
    }

    /// Whether anything is held of `url` and `test` is true of it.
    fn entry_is(&self, url: &str, test: impl FnOnce(&Entry) -> bool) -> bool {
        self.lock().prs.get(url).is_some_and(test)
    }

    fn lock(&self) -> MutexGuard<'_, Stored> {
        self.stored.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn persist(&self, stored: &Stored) {
        let Some(path) = &self.path else {
            return;
        };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let bytes = serde_json::to_vec(stored).map_err(std::io::Error::other)?;
            let tmp = path.with_extension("json.tmp");
            write_private(&tmp, &bytes)?;
            std::fs::rename(&tmp, path)
        };
        if let Err(e) = write() {
            tracing::warn!(error = %e, "could not persist the PR-contents cache");
        }
    }
}

/// [`PrContents::fail`] on what is held, without saving it.
fn note_failure(stored: &mut Stored, url: &str, new: NewFailure, now: DateTime<Utc>) {
    let entry = stored.prs.entry(url.to_owned()).or_insert(Entry {
        read: None,
        left: None,
        failed: None,
        tried_at: now,
    });
    if let Some(left) = new.left {
        entry.left = Some(left.into());
    }
    let held = entry.read.as_ref().map(|r| r.head.as_str());
    let failed = match new.head {
        Some(head) => Failed {
            why: new.why,
            moved_to: (held != Some(head.as_str())).then_some(head),
            too_many: new.too_many,
            merged: new.merged,
        },
        // Nothing was learnt about the head: what was known stands.
        None => Failed {
            why: new.why,
            ..entry.failed.take().unwrap_or_default()
        },
    };
    entry.failed = Some(failed);
    entry.tried_at = now;
}

/// Writes `bytes` to `path`, which only its owner can then read.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    // A file left over from before keeps its own mode through `mode` above.
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    file.write_all(bytes)
}
