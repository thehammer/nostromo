//! A satellite's `mother_jobs` frame, bounded to fit the primary's publish cap.
//!
//! The primary drops any `publish` frame over `UplinkLimits::max_publish_bytes`
//! (256 KiB), and a queue only grows: every finished job stays until Mother
//! archives it. The uplink therefore shapes the job list it sends up (and only
//! that one: the satellite's own clients get the full list):
//!
//! 1. every job is slimmed to the keys a client of the primary reads
//!    ([`KEPT_JOB_KEYS`], [`PRIMARY_READ_JOB_KEYS`]);
//! 2. while the list is over [`JOBS_FRAME_BUDGET`], the oldest finished job
//!    (`succeeded` or `cancelled`, finished more than [`RECENT_FINISH`] ago) is
//!    dropped, by `finished_at` (else `created_at`), then `created_at`, then id;
//! 3. still over: the free-text fields are cut to a bound;
//! 4. still over: the surplus jobs (finished first, jobs waiting on the
//!    operator last, oldest first) keep only their row (id, state, title,
//!    repo, pull request, plan path, origin, times) and the short fields the
//!    primary's push engine decides by (see [`minimal`]).
//!
//! Every step is a pure function of the list and `now`, so the hourly replay of
//! the same queue sends the same bytes.

use chrono::{DateTime, Utc};

use crate::mother::MotherJob;

/// The primary drops a `publish` frame larger than this
/// (`UplinkLimits::default().max_publish_bytes`).
pub const PRIMARY_PUBLISH_CAP: usize = 256 * 1024;

/// What the job list itself is bounded to: the rest of the cap is headroom for
/// the envelope and the host stamp.
pub const JOBS_FRAME_BUDGET: usize = 192 * 1024;

/// A finished job this recent is never dropped.
pub const RECENT_FINISH: chrono::Duration = chrono::Duration::hours(24);

/// The `MotherJob` wire keys a client of the primary reads: the union of
/// NostromoKit's `MotherJob.CodingKeys`
/// (`Shared/NostromoKit/Sources/NostromoKit/Wire/MotherJob.swift`), its
/// `MotherCrewState.Keys` (`Shared/NostromoKit/Sources/NostromoKit/Mother/MotherCrewWire.swift`)
/// and what the Mac app reads of a `mother_jobs` frame (`id` and `nostromo`,
/// `macOS/Nostromo/Data/NostromodClient.swift`). `branch` and `crew` are keys
/// the Rust job never writes; they are listed because the decoders read them.
/// `tests/swift_rust_source_guards.rs` holds this list to those decoders.
pub const KEPT_JOB_KEYS: &[&str] = &[
    "id",
    "state",
    "title",
    "repo",
    "branch",
    "question",
    "origin",
    "nostromo",
    "paused_reason",
    "status_line",
    "pr_url",
    "created_at",
    "started_at",
    "finished_at",
    "crew",
    "crew_opt_in",
    "activity",
    "gates",
    "decision",
    "attention",
    "progress",
    "review_wave",
    "attention_reasons",
    "last_answer",
    "criteria_source",
];

/// Keys no client decodes but the primary's own daemon reads of a satellite's
/// jobs: `paused_at` starts the push engine's grace delay, and `plan_path` is
/// one of the paths a push text's PHI check looks at (`push::detail`).
pub const PRIMARY_READ_JOB_KEYS: &[&str] = &["paused_at", "plan_path"];

/// What bounding a list did, for the satellite's log: counts and sizes only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobsTrim {
    pub jobs_in: usize,
    pub jobs_out: usize,
    /// Old finished jobs left out.
    pub dropped: usize,
    /// Jobs whose free text was cut.
    pub truncated: usize,
    /// Jobs reduced to their row and push facts (see [`minimal`]).
    pub minimized: usize,
    /// The list as shaped for the primary, before slimming.
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub budget: usize,
}

/// A cut title keeps at most this many characters.
const TITLE_BOUND: usize = 200;
/// A cut question keeps at most this many characters.
const QUESTION_BOUND: usize = 1_000;

/// `job` with only the keys in [`KEPT_JOB_KEYS`] and [`PRIMARY_READ_JOB_KEYS`]
/// (every other field at its default). A field added to `MotherJob` later is
/// left out until it is listed here.
pub fn slim_job(job: MotherJob) -> MotherJob {
    MotherJob {
        id: job.id,
        state: job.state,
        repo: job.repo,
        title: job.title,
        created_at: job.created_at,
        started_at: job.started_at,
        finished_at: job.finished_at,
        plan_path: job.plan_path,
        question: job.question,
        paused_reason: job.paused_reason,
        paused_at: job.paused_at,
        origin: job.origin,
        nostromo: job.nostromo,
        status_line: job.status_line,
        activity: job.activity,
        pr_url: job.pr_url,
        crew_opt_in: job.crew_opt_in,
        gates: job.gates,
        review_wave: job.review_wave,
        decision: job.decision,
        attention: job.attention,
        attention_reasons: job.attention_reasons,
        last_answer: job.last_answer,
        progress: job.progress,
        criteria_source: job.criteria_source,
        ..MotherJob::default()
    }
}

/// `jobs` slimmed and bounded to `budget` bytes of JSON (see the module doc),
/// with what was trimmed beyond slimming; `None` when slimming alone fits.
/// The jobs that remain keep their order.
pub fn bound_jobs(
    jobs: Vec<MotherJob>,
    now: DateTime<Utc>,
    budget: usize,
) -> (Vec<MotherJob>, Option<JobsTrim>) {
    let bytes_before = json_len(&jobs);
    let jobs_in = jobs.len();
    let mut list = SizedJobs::new(jobs.into_iter().map(slim_job).collect());
    if list.len() <= budget {
        return (list.jobs, None);
    }
    let dropped = list.drop_old_finished(now, budget);
    let truncated = if list.len() > budget {
        list.cut_text()
    } else {
        0
    };
    let minimized = if list.len() > budget {
        list.minimize(budget)
    } else {
        0
    };
    let bytes_after = list.len();
    let jobs = list.jobs;
    let trim = JobsTrim {
        jobs_in,
        jobs_out: jobs.len(),
        dropped,
        truncated,
        minimized,
        bytes_before,
        bytes_after,
        budget,
    };
    (jobs, Some(trim))
}

/// A job list with each job's JSON length, so the list's length is known
/// without serializing it again after every change.
struct SizedJobs {
    jobs: Vec<MotherJob>,
    sizes: Vec<usize>,
}

impl SizedJobs {
    fn new(jobs: Vec<MotherJob>) -> Self {
        let sizes = jobs.iter().map(json_len).collect();
        Self { jobs, sizes }
    }

    /// The list's JSON length: brackets, the jobs and the commas between them.
    fn len(&self) -> usize {
        2 + self.sizes.iter().sum::<usize>() + self.sizes.len().saturating_sub(1)
    }

    /// Leave out old finished jobs, oldest first, until the list fits. How
    /// many went.
    fn drop_old_finished(&mut self, now: DateTime<Utc>, budget: usize) -> usize {
        let mut old: Vec<usize> = (0..self.jobs.len())
            .filter(|&i| is_old_finished(&self.jobs[i], now))
            .collect();
        old.sort_by(|&a, &b| drop_order(&self.jobs[a]).cmp(&drop_order(&self.jobs[b])));
        let mut total = self.len();
        let mut remaining = self.jobs.len();
        let mut gone = vec![false; self.jobs.len()];
        for i in old {
            if total <= budget {
                break;
            }
            // A job and the comma that joined it to the list.
            total -= self.sizes[i] + usize::from(remaining > 1);
            remaining -= 1;
            gone[i] = true;
        }
        let jobs = std::mem::take(&mut self.jobs);
        let sizes = std::mem::take(&mut self.sizes);
        for ((job, size), gone) in jobs.into_iter().zip(sizes).zip(&gone) {
            if !gone {
                self.jobs.push(job);
                self.sizes.push(size);
            }
        }
        gone.iter().filter(|g| **g).count()
    }

    /// Cut every job's title and question to their bounds. How many jobs
    /// changed.
    fn cut_text(&mut self) -> usize {
        let mut cut = 0;
        for (job, size) in self.jobs.iter_mut().zip(&mut self.sizes) {
            let mut changed = false;
            if let Some(title) = bounded(&job.title, TITLE_BOUND) {
                job.title = title;
                changed = true;
            }
            if let Some(q) = job
                .question
                .as_deref()
                .and_then(|q| bounded(q, QUESTION_BOUND))
            {
                job.question = Some(q);
                changed = true;
            }
            if changed {
                *size = json_len(job);
                cut += 1;
            }
        }
        cut
    }

    /// Reduce jobs to [`minimal`], finished first and oldest first, until the
    /// list fits. How many jobs changed.
    fn minimize(&mut self, budget: usize) -> usize {
        let mut order: Vec<usize> = (0..self.jobs.len()).collect();
        order.sort_by(|&a, &b| minimize_order(&self.jobs[a]).cmp(&minimize_order(&self.jobs[b])));
        let mut total = self.len();
        let mut changed = 0;
        for i in order {
            if total <= budget {
                break;
            }
            let small = minimal(&self.jobs[i]);
            if small == self.jobs[i] {
                continue;
            }
            let size = json_len(&small);
            total = total - self.sizes[i] + size;
            self.jobs[i] = small;
            self.sizes[i] = size;
            changed += 1;
        }
        changed
    }
}

fn json_len<T: serde::Serialize>(value: &T) -> usize {
    // A job always serializes (non-finite numbers are written as null).
    serde_json::to_vec(value).map_or(0, |b| b.len())
}

fn is_done(job: &MotherJob) -> bool {
    matches!(job.state.as_str(), "succeeded" | "cancelled" | "canceled")
}

/// A `succeeded` or `cancelled` job that finished (or, without a finish time,
/// was created) more than [`RECENT_FINISH`] before `now`. A job with neither
/// time cannot be shown to be old, so it is not.
fn is_old_finished(job: &MotherJob, now: DateTime<Utc>) -> bool {
    is_done(job)
        && job
            .finished_at
            .or(job.created_at)
            .is_some_and(|t| t < now - RECENT_FINISH)
}

/// Oldest first: by finish time (the creation time when there is none), then
/// creation time, then id.
fn drop_order(job: &MotherJob) -> (Option<DateTime<Utc>>, Option<DateTime<Utc>>, &str) {
    (job.finished_at.or(job.created_at), job.created_at, &job.id)
}

/// Done work first, then failed work, then other live work, and the jobs
/// waiting on the operator (awaiting, or with an open decision) last; oldest
/// first in each.
fn minimize_order(job: &MotherJob) -> (u8, Option<DateTime<Utc>>, &str) {
    let rank = match job.state.as_str() {
        _ if is_done(job) => 0,
        "failed" => 1,
        _ if job.is_awaiting() || job.open_decision().is_some() => 3,
        _ => 2,
    };
    (rank, job.finished_at.or(job.created_at), &job.id)
}

/// What a job is reduced to as a last resort. Its row: id, state, title, repo,
/// pull request and times. Its origin, which says whether a notification may
/// show the title. Its plan path, so the primary's own PHI checks on the job's
/// text (repo, plan path, pull request) still see every path they judge by.
/// And the short fields the primary's push engine decides by: why it paused,
/// what it is doing, its open decision and its attention flags (a quota pause
/// that lost its reason would be pushed as a job waiting on the operator).
fn minimal(job: &MotherJob) -> MotherJob {
    MotherJob {
        id: job.id.clone(),
        state: job.state.clone(),
        title: job.title.clone(),
        repo: job.repo.clone(),
        pr_url: job.pr_url.clone(),
        plan_path: job.plan_path.clone(),
        origin: job.origin.clone(),
        created_at: job.created_at,
        started_at: job.started_at,
        finished_at: job.finished_at,
        paused_at: job.paused_at,
        paused_reason: job.paused_reason.clone(),
        activity: job.activity.clone(),
        decision: job.decision.clone(),
        attention: job.attention.clone(),
        attention_reasons: job.attention_reasons.clone(),
        ..MotherJob::default()
    }
}

/// `text` cut to `max` characters, ending in an ellipsis; `None` when it is
/// within the bound already.
fn bounded(text: &str, max: usize) -> Option<String> {
    if text.chars().count() <= max {
        return None;
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    Some(out)
}

#[cfg(test)]
#[path = "uplink_jobs_cap_tests.rs"]
mod tests;
