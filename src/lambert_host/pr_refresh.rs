//! One run of reading what linked pull requests hold: fetch what the cache
//! ([`PrContents`]) lacks, refresh the daemon's answers and tell sessions about
//! new join warnings. The daemon runs it after each PR-state refresh.
//!
//! Which pull requests are wanted, and what is read out of one, is
//! `lambert-core`'s. A pull request's names are taken from all of its changed
//! files or not at all; the list in its body is kept whenever the body was read.
//!
//! Reading patches and rewriting the cache file happen on blocking threads.
//!
//! Logs carry counts and our own words only.

use std::sync::Arc;
use std::time::Duration;

use lambert_core::engine::View;
use lambert_core::loose_ends;
use lambert_core::pr_names::{self, ChangedFile, FileStatus};
use tokio::time::{timeout_at, Instant};
use tracing::{info, warn};

use super::LambertHost;
use crate::data::authored_prs::github::{Api, ApiError, PullFile, FILES_PER_PAGE};
use crate::data::pr_contents::{NewFailure, NewRead, PrContents};
use crate::data::pr_states::{PrRef, PrStatus};
use crate::mother::MotherJob;

/// Most pull requests read in one run.
const PR_BUDGET: usize = 30;
/// Longest one run may spend on GitHub.
const RUN_LIMIT: Duration = Duration::from_secs(60);
/// Most pages of changed files read for one pull request.
const MAX_PAGES: usize = 10;

const TIMED_OUT: &str = "GitHub did not answer in time";

/// One run. Does nothing while the PR-state cache is rebuilding, as a read of
/// the tree would then write statuses from a cache that is not whole.
pub async fn refresh(host: &Arc<LambertHost>, live: &[MotherJob]) {
    // With no GitHub client at all there is nothing to read, and every answer
    // is "not checked" already.
    if host.prs.is_rebuilding() || host.api.is_none() {
        return;
    }
    let Some(view) = read_view(host, live).await else {
        return;
    };
    read_wanted(host, wanted(host, &view)).await;

    let Some(view) = read_view(host, live).await else {
        return;
    };
    let (host, live) = (Arc::clone(host), live.to_vec());
    let told = tokio::task::spawn_blocking(move || host.tell_joins(&view, &live)).await;
    if let Err(e) = told {
        warn!(error = %e, "join notices task failed");
    }
}

/// The tree read on a blocking thread, its answers remembered.
async fn read_view(host: &Arc<LambertHost>, live: &[MotherJob]) -> Option<View> {
    let (host, live) = (Arc::clone(host), live.to_vec());
    match tokio::task::spawn_blocking(move || host.read_view(&live)).await {
        Ok(Ok(view)) => Some(view),
        Ok(Err(e)) => {
            warn!(error = %e, "pull request contents: could not read the tree");
            None
        }
        Err(e) => {
            warn!(error = %e, "pull request contents: reading the tree failed");
            None
        }
    }
}

/// What to read, in order: open ones before merged ones, and within each the
/// one longest waiting, never tried before all.
fn wanted(host: &LambertHost, view: &View) -> Vec<(String, PrRef)> {
    let is_merged = |url: &str| {
        host.prs
            .get(url)
            .is_some_and(|s| s.status == PrStatus::Merged)
    };
    let mut wanted: Vec<(bool, String)> = view
        .pr_urls_to_check()
        .into_iter()
        .map(|url| (is_merged(&url), url))
        .filter(|(merged, url)| !(*merged && host.contents.is_final(url)))
        .collect();
    wanted.sort_by_cached_key(|(merged, url)| (*merged, host.contents.tried_at(url)));
    wanted
        .into_iter()
        .filter_map(|(_, url)| PrRef::parse(&url).map(|pr| (url, pr)))
        .collect()
}

/// How reading one pull request went, as far as the run cares.
enum Outcome {
    Read,
    /// GitHub answered, and the failure is this pull request's own.
    Refused,
    /// GitHub could not be reached, or would not take the token.
    Unreachable,
    /// Nothing more is to be asked in this run.
    Stop,
}

async fn read_wanted(host: &Arc<LambertHost>, wanted: Vec<(String, PrRef)>) {
    if wanted.is_empty() {
        return;
    }
    let Some(api) = host.api.as_ref().and_then(|factory| factory()) else {
        let count = wanted.len();
        let now = host.engine.clock().now();
        save(host, move |contents| {
            let urls = wanted.iter().map(|(url, _)| url.as_str());
            contents.fail_all(urls, "no GitHub token", now);
        })
        .await;
        warn!(
            wanted = count,
            "pull request contents not read: no GitHub token"
        );
        return;
    };

    let deadline = Instant::now() + RUN_LIMIT;
    let (mut read, mut failed, mut in_a_row) = (0, 0, 0);
    for (url, pr) in wanted.iter().take(PR_BUDGET) {
        match read_one(host, &api, url, pr, deadline).await {
            Outcome::Read => {
                read += 1;
                in_a_row = 0;
            }
            // One that fails for good must not keep the rest from being read.
            Outcome::Refused => {
                failed += 1;
                in_a_row = 0;
            }
            Outcome::Unreachable => {
                failed += 1;
                in_a_row += 1;
            }
            Outcome::Stop => {
                failed += 1;
                break;
            }
        }
        if in_a_row >= 2 {
            break;
        }
    }
    let wanted = wanted.len();
    if failed > 0 {
        warn!(
            read,
            failed, wanted, "some pull request contents not read; retrying next run"
        );
    } else {
        info!(read, wanted, "pull request contents read");
    }
}

/// Changes the cache on a blocking thread: `write` rewrites the whole file, and
/// may first have patches to read.
async fn save(host: &Arc<LambertHost>, write: impl FnOnce(&PrContents) + Send + 'static) {
    let host = Arc::clone(host);
    let saved = tokio::task::spawn_blocking(move || write(&host.contents)).await;
    if saved.is_err() {
        // A panic's own text could quote what was being read.
        warn!("pull request contents: saving failed");
    }
}

/// [`PrContents::fail`], on a blocking thread.
async fn save_failure(host: &Arc<LambertHost>, url: &str, failure: NewFailure) {
    let (url, now) = (url.to_owned(), host.engine.clock().now());
    save(host, move |contents| contents.fail(&url, failure, now)).await;
}

/// Reads one pull request into the cache.
async fn read_one(
    host: &Arc<LambertHost>,
    api: &Api,
    url: &str,
    pr: &PrRef,
    deadline: Instant,
) -> Outcome {
    let contents = &host.contents;
    let now = || host.engine.clock().now();
    let pull = match timeout_at(deadline, api.pull(&pr.owner, &pr.repo, pr.number)).await {
        Ok(Ok(pull)) => pull,
        Ok(Err(f)) => {
            save_failure(host, url, head_unknown(why(f.error))).await;
            return outcome_of(f.error);
        }
        Err(_) => {
            save_failure(host, url, head_unknown(TIMED_OUT)).await;
            return Outcome::Stop;
        }
    };
    let left = loose_ends::read(&pull.body);
    if contents.holds_head(url, &pull.head) {
        let (url, merged, now) = (url.to_owned(), pull.merged, now());
        save(host, move |contents| {
            contents.update_body(&url, left, merged, now)
        })
        .await;
        return Outcome::Read;
    }

    // A head already known to have too many files is not listed again.
    let files = if contents.has_too_many(url, &pull.head) {
        Ok(Err(FilesError::TooMany))
    } else {
        timeout_at(deadline, files_of(api, pr, pull.changed_files)).await
    };
    let (why, too_many, outcome) = match files {
        Ok(Ok(files)) => {
            let (url, now) = (url.to_owned(), now());
            save(host, move |contents| {
                let new = NewRead {
                    head: pull.head,
                    names: pr_names::read(&files),
                    left,
                    merged: pull.merged,
                };
                contents.store(&url, new, now);
            })
            .await;
            return Outcome::Read;
        }
        // A fact about the pull request, not a failure to reach GitHub.
        Ok(Err(FilesError::TooMany)) => ("too many changed files".to_owned(), true, Outcome::Read),
        Ok(Err(FilesError::Incomplete)) => (
            "not all changed files were listed".to_owned(),
            false,
            Outcome::Refused,
        ),
        Ok(Err(FilesError::Api(error))) => (why(error), false, outcome_of(error)),
        Err(_) => (TIMED_OUT.to_owned(), false, Outcome::Stop),
    };
    let failure = NewFailure {
        why,
        head: Some(pull.head),
        left: Some(left),
        too_many,
        merged: pull.merged,
    };
    save_failure(host, url, failure).await;
    outcome
}

/// A failure that learnt nothing of the pull request's head.
fn head_unknown(why: impl Into<String>) -> NewFailure {
    NewFailure {
        why: why.into(),
        ..NewFailure::default()
    }
}

fn outcome_of(error: ApiError) -> Outcome {
    match error {
        ApiError::RateLimited { .. } => Outcome::Stop,
        ApiError::Unauthorized | ApiError::Transport => Outcome::Unreachable,
        ApiError::Status(status) if status >= 500 => Outcome::Unreachable,
        ApiError::Forbidden | ApiError::Status(_) | ApiError::Malformed => Outcome::Refused,
    }
}

fn why(error: ApiError) -> String {
    format!("the request to GitHub failed ({})", error.class())
}

enum FilesError {
    TooMany,
    Incomplete,
    Api(ApiError),
}

/// Every page of the changed files of `pr`, or why they are not all of them.
/// The patches go no further than the read of their names.
async fn files_of(
    api: &Api,
    pr: &PrRef,
    changed: Option<u64>,
) -> Result<Vec<ChangedFile>, FilesError> {
    let limit = (MAX_PAGES * FILES_PER_PAGE) as u64;
    if changed.is_some_and(|n| n > limit) {
        return Err(FilesError::TooMany);
    }
    let mut files = Vec::new();
    for page in 1..=MAX_PAGES {
        let batch = api
            .pull_files(&pr.owner, &pr.repo, pr.number, page)
            .await
            .map_err(|f| FilesError::Api(f.error))?;
        let is_last = batch.len() < FILES_PER_PAGE;
        files.extend(batch.into_iter().map(changed_file));
        if is_last {
            if changed.is_some_and(|n| (files.len() as u64) < n) {
                return Err(FilesError::Incomplete);
            }
            return Ok(files);
        }
    }
    // Ten full pages: all of it only if GitHub said there is no more.
    if changed == Some(files.len() as u64) {
        Ok(files)
    } else {
        Err(FilesError::TooMany)
    }
}

fn changed_file(file: PullFile) -> ChangedFile {
    let status = match file.status.as_str() {
        "added" | "copied" => FileStatus::Added,
        "removed" => FileStatus::Removed,
        // With no patch the crate takes a rename for a pure one, so one whose
        // contents changed too is given as modified.
        "renamed" if file.patch.is_some() || file.changes == 0 => FileStatus::Renamed,
        _ => FileStatus::Modified,
    };
    ChangedFile {
        path: file.filename,
        status,
        previous_path: file.previous_filename,
        patch: file.patch,
    }
}
