//! The one-time import of the ignore file Perri kept by hand
//! (`<perri_state_dir>/ignore.jsonl`, one JSON object per line: `repo`,
//! `number`, `head` or `head_sha`, `reason`, `note`).
//!
//! It runs once a queue fetch has landed, and only while there is no import
//! marker and the holds file was readable (a store it could not read may have
//! lost states the operator cleared since: re-importing could hide them).  The
//! marker is saved before any line is: when it cannot be, nothing is imported.
//! The file is opened read-only, a symlink is refused, and at
//! most 256 KiB and 50 lines are read.  A line becomes `ignored` (back on a new
//! head, set by `import`) only when its PR is open and its head is still the
//! line's; otherwise it goes to the audit alone.  Lines that do not parse, and
//! lines past the limit, are counted in one audit entry each.  The file is
//! never written, renamed or deleted, and never read again once the marker is
//! set.  A missing file sets no marker.

use std::io::Read;
use std::path::Path;

use serde::Deserialize;

use super::audit::{AuditCause, AuditEntry, AuditEvent};
use super::handle::{QueueOp, QueueOpError, ReplicaLink};
use super::store::HiddenEntry;
use super::{validate, ManualState, SetBy};
use crate::approvals::device::is_hidden_char;
use crate::data::github_client::GithubClient;
use crate::data::perri_queue_native::QueueCaches;
use crate::data::perri_queue_targeted::{probe_pr, ProbeResult};

/// The file's name in Perri's state directory.
pub const IGNORE_FILE: &str = "ignore.jsonl";
/// At most this many bytes are read.
pub const MAX_BYTES: u64 = 256 * 1024;
/// At most this many lines are read; the rest are counted skipped.
pub const MAX_LINES: usize = 50;
/// The pane's "Imported n holds" notice lasts this long.
pub const NOTICE_HOURS: i64 = 24;
/// The reason an imported line gets when its own reason and note are empty.
const EMPTY_REASON: &str = "Imported from Perri's notes";

/// What one run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportOutcome {
    /// The file was read and the marker set.
    pub ran: bool,
    pub imported: u32,
    /// Closed, out of date, unreadable, or already set by someone.
    pub skipped: u32,
    pub malformed: u32,
    pub over_limit: u32,
    /// A replica could not start yet (the primary's set has not arrived):
    /// ask again at the next fetch.
    pub waiting: bool,
    /// A replica import stopped with no marker because the primary gave no
    /// definitive answer for a line (its closed code): the next start retries.
    pub retry: Option<&'static str>,
}

#[derive(Deserialize)]
struct Line {
    repo: String,
    number: u64,
    #[serde(default)]
    head: Option<String>,
    #[serde(default)]
    head_sha: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

/// Run the import if it has not run.  `perri_state_dir` is
/// `Config::perri_state_dir()`.
pub async fn run(
    client: &GithubClient,
    me: &str,
    caches: &mut QueueCaches,
    perri_state_dir: &Path,
) -> ImportOutcome {
    let store = &caches.manual.store;
    if store.import_done().is_some() || store.unreadable() {
        return ImportOutcome::default();
    }
    let Some(text) = read_capped(&perri_state_dir.join(IGNORE_FILE)) else {
        return ImportOutcome::default();
    };

    // The marker first: if it cannot be saved, nothing is imported, so the
    // next start cannot import the same lines over states the operator has
    // cleared since.  It is written again with the count once done.
    if !caches
        .manual
        .store
        .mark_import_done(caches.manual.clock.now(), 0)
    {
        tracing::warn!(
            outcome = "marker_not_saved",
            "perri ignore file not imported: the import marker could not be saved"
        );
        return ImportOutcome::default();
    }

    let (lines, malformed, over_limit) = parse_lines(&text);
    let mut out = ImportOutcome {
        ran: true,
        malformed,
        over_limit,
        ..Default::default()
    };

    for (repo, number, head, reason) in lines {
        let now = caches.manual.clock.now();
        if caches.manual.store.get(&repo, number).is_some() {
            let mut line = AuditEntry::bare(now, &repo, number, AuditEvent::ImportedSkipped)
                .with_cause(AuditCause::Existing);
            line.set_by = Some(SetBy::import());
            line.head_sha = Some(head.clone());
            caches.manual.audit.append(&line);
            out.skipped += 1;
            continue;
        }
        let open_head = match ledger_head(caches, &repo, number) {
            Some(h) => Ok(h),
            None => match probe_pr(client, &repo, number, me).await {
                ProbeResult::Open(p) => Ok(p.head_sha),
                ProbeResult::Terminal { .. } => Err(AuditCause::Closed),
                ProbeResult::Failed(_) => Err(AuditCause::Unreadable),
            },
        };
        // A short head in the file matches the full one it starts.
        let same = |full: &str| full == head || (head.len() >= 7 && full.starts_with(&head));
        let (skip, current) = match &open_head {
            Ok(h) if same(h) => (None, h.clone()),
            Ok(_) => (Some(AuditCause::OutOfDate), head.clone()),
            Err(cause) => (Some(*cause), head.clone()),
        };
        let entry = HiddenEntry {
            repo: repo.clone(),
            number,
            state: ManualState::Ignored,
            reason,
            deferred_to: None,
            set_by: SetBy::import(),
            set_at: now,
            head_sha: current,
            until: None,
            resurface_on_new_head: true,
            target_version: None,
        };
        match skip {
            None => {
                let line = AuditEntry::about(now, AuditEvent::Imported, &entry);
                let before = caches.manual.store.entries().to_vec();
                if caches.manual.store.put(entry).saved {
                    caches.manual.audit.append(&line);
                    out.imported += 1;
                } else {
                    // Never hide a row on a state that would not survive.
                    caches.manual.store.restore(before);
                    out.skipped += 1;
                }
            }
            Some(cause) => {
                let mut line = AuditEntry::about(now, AuditEvent::ImportedSkipped, &entry);
                line.state = None;
                line.reason_code = None;
                line.cause = Some(cause);
                caches.manual.audit.append(&line);
                out.skipped += 1;
            }
        }
    }

    let now = caches.manual.clock.now();
    for (cause, count) in [
        (AuditCause::Malformed, out.malformed),
        (AuditCause::OverLimit, out.over_limit),
    ] {
        if count > 0 {
            let mut line =
                AuditEntry::bare(now, "", 0, AuditEvent::ImportedSkipped).with_cause(cause);
            line.set_by = Some(SetBy::import());
            line.count = Some(count);
            caches.manual.audit.append(&line);
        }
    }
    // A failed rewrite leaves the first marker: never imported again, only
    // the notice's count is lost (logged by the store).
    caches.manual.store.mark_import_done(now, out.imported);
    tracing::info!(
        imported = out.imported,
        skipped = out.skipped,
        malformed = out.malformed,
        over_limit = out.over_limit,
        "perri ignore file imported"
    );
    out
}

/// `(repo, number, head, reason)` of one line to import.
type ImportLine = (String, u64, String, String);

/// The lines worth importing, the count that did not parse, and the count past
/// the limit.
fn parse_lines(text: &str) -> (Vec<ImportLine>, u32, u32) {
    let (mut malformed, mut over_limit) = (0, 0);
    let mut lines = Vec::new();
    for (i, raw) in text.lines().filter(|l| !l.trim().is_empty()).enumerate() {
        if i >= MAX_LINES {
            over_limit += 1;
            continue;
        }
        match parse(raw) {
            Some(line) => lines.push(line),
            None => malformed += 1,
        }
    }
    (lines, malformed, over_limit)
}

/// [`run`] on a personal satellite: the lines go **through the primary**, which
/// keeps the states, as ignores set by the import.  The marker is set only
/// after the primary has given a definitive answer for every line it was asked
/// about: accepted, already set, or refused for good (invalid input, a closed
/// PR).  When it gave none (unreachable, `perri_off`, `not_saved`, a code this
/// build does not know, or `not_found`, because it may not have fetched that PR
/// yet) nothing is marked and the next start tries again.  Nothing is written
/// here but the marker, and the file itself is never touched.
pub async fn run_replica(
    client: &GithubClient,
    me: &str,
    caches: &mut QueueCaches,
    perri_state_dir: &Path,
    link: &ReplicaLink,
) -> ImportOutcome {
    if caches.manual.store.import_done().is_some() {
        return ImportOutcome::default();
    }
    let Some(text) = read_capped(&perri_state_dir.join(IGNORE_FILE)) else {
        return ImportOutcome::default();
    };
    // The primary's set decides what is already there: until it has arrived,
    // an import could overwrite a state the operator set.
    if !caches.manual.store.mirror_received() {
        return ImportOutcome {
            waiting: true,
            ..Default::default()
        };
    }
    let (lines, malformed, over_limit) = parse_lines(&text);
    let mut out = ImportOutcome {
        malformed,
        over_limit,
        ..Default::default()
    };
    for (repo, number, head, reason) in lines {
        if caches.manual.store.get(&repo, number).is_some() {
            out.skipped += 1;
            continue;
        }
        let open_head = match ledger_head(caches, &repo, number) {
            Some(h) => Some(h),
            None => match probe_pr(client, &repo, number, me).await {
                ProbeResult::Open(p) => Some(p.head_sha),
                ProbeResult::Terminal { .. } | ProbeResult::Failed(_) => None,
            },
        };
        let same = |full: &str| full == head || (head.len() >= 7 && full.starts_with(&head));
        if !open_head.as_deref().is_some_and(same) {
            out.skipped += 1;
            continue;
        }
        let op = QueueOp::Ignore {
            repo,
            number,
            reason,
            until: None,
            until_head_changes: Some(true),
        };
        match link.write(op, SetBy::import()).await {
            Ok(_) => out.imported += 1,
            // Not a definitive answer about this line (the primary did not
            // answer, is not running the queue, could not save, has not
            // fetched the PR yet, or spoke a code this build does not know):
            // no marker, the file untouched, ask again at the next start.
            Err(
                e @ (QueueOpError::PrimaryUnreachable
                | QueueOpError::PerriOff
                | QueueOpError::NotSaved
                | QueueOpError::NotFound),
            ) => return retry_later(out, e.code()),
            Err(e) if e.is_unknown_code() => return retry_later(out, "unknown_code"),
            // Refused for good: invalid input, a head that could not be read.
            Err(_) => out.skipped += 1,
        }
    }
    out.ran = true;
    if !caches
        .manual
        .store
        .mark_import_done(caches.manual.clock.now(), out.imported)
    {
        tracing::warn!(
            outcome = "marker_not_saved",
            "perri ignore file import marker could not be saved"
        );
    }
    tracing::info!(
        imported = out.imported,
        skipped = out.skipped,
        malformed = out.malformed,
        over_limit = out.over_limit,
        "perri ignore file sent to the primary"
    );
    out
}

/// Stop a replica import with no marker, so the next start tries again.
fn retry_later(out: ImportOutcome, code: &'static str) -> ImportOutcome {
    tracing::warn!(
        outcome = code,
        "perri ignore file not fully imported: no definitive answer from the primary, will retry at the next start"
    );
    ImportOutcome {
        imported: out.imported,
        retry: Some(code),
        ..Default::default()
    }
}

/// The file's first [`MAX_BYTES`], read-only; `None` when it is missing, a
/// symlink or unreadable.
fn read_capped(path: &Path) -> Option<String> {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => {
            tracing::warn!("perri ignore file is a symlink; not imported");
            return None;
        }
        Ok(m) if !m.is_file() => return None,
        Ok(_) => {}
        Err(_) => return None,
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let mut bytes = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// `(repo, number, head, reason)` from one line, or `None` when it does not
/// parse or names no PR or head.  Unknown keys are ignored.
fn parse(raw: &str) -> Option<(String, u64, String, String)> {
    let line: Line = serde_json::from_str(raw).ok()?;
    validate::pr(&line.repo, line.number).ok()?;
    let head = line
        .head
        .or(line.head_sha)
        .map(|h| h.trim().to_owned())
        .filter(|h| {
            !h.is_empty()
                && h.len() <= 64
                && h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })?;
    let reason = [line.reason, line.note]
        .into_iter()
        .flatten()
        .map(|t| clean(&t))
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let reason: String = reason
        .chars()
        .take(validate::MAX_REASON_SCALARS)
        .collect::<String>()
        .trim()
        .to_owned();
    let reason = if reason.is_empty() {
        EMPTY_REASON.to_owned()
    } else {
        reason
    };
    Some((line.repo, line.number, head, reason))
}

/// One line with every character a person cannot see dropped.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\n' || c == '\t' { ' ' } else { c })
        .filter(|c| !c.is_control() && !is_hidden_char(*c))
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The head of an open PR the ledger knows, when it knows one.
fn ledger_head(caches: &QueueCaches, repo: &str, number: u64) -> Option<String> {
    caches
        .candidates
        .values()
        .find(|c| c.number == number && c.repo.eq_ignore_ascii_case(repo))
        .filter(|c| !c.closed_or_merged && !c.head_sha.is_empty())
        .map(|c| c.head_sha.clone())
}
