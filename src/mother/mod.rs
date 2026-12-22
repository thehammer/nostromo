//! Mother job queue client — async helpers for interacting with the Mother CLI
//! and its on-disk state directory.
//!
//! **Env overrides:**
//! - `MOTHER_BIN`             — path to the `mother` binary (default: `mother`)
//! - `MOTHER_ROOT`            — state root (default: `$HOME/.mother`)
//! - `MOTHER_BROKER_SOCK`     — broker socket (default: `$MOTHER_ROOT/broker.sock`)
//! - `MOTHER_STATUSLINE_CACHE`— statusline cache file (default: `/tmp/.mother-statusline`)
//! - `NOSTROMO_MOTHER_CLI_TIMEOUT_MS` — bound on every `mother` CLI call (default: 30000)

pub mod audit;
pub mod broker_client;
pub mod crew;
pub mod decode;
pub mod feed;
pub mod history;
pub mod notices;
pub mod origin;
pub mod plan_fingerprint;
pub mod plan_sources;
pub mod protocol;

pub use feed::{JobsFeed, MotherSourceState};
pub use origin::{JobAnnotation, OriginBook, SessionHistory};

use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tracing::warn;

use crew::{AttentionEntry, CrewDecision, CrewGates, CrewProgress, LastAnswer, ReviewWave};

// ── env helpers ──────────────────────────────────────────────────────────────

pub fn mother_bin() -> String {
    std::env::var("MOTHER_BIN").unwrap_or_else(|_| "mother".into())
}

pub fn mother_root() -> PathBuf {
    std::env::var("MOTHER_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dirs_next::home_dir()
                .unwrap_or_else(|| PathBuf::from("/tmp"))
                .join(".mother")
        })
}

pub fn statusline_cache_path() -> PathBuf {
    std::env::var("MOTHER_STATUSLINE_CACHE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/tmp/.mother-statusline"))
}

/// Path to the Mother broker Unix socket.
///
/// Resolution order: `MOTHER_BROKER_SOCK` env → `$MOTHER_ROOT/broker.sock`.
pub fn broker_sock_path() -> PathBuf {
    std::env::var("MOTHER_BROKER_SOCK")
        .map(PathBuf::from)
        .unwrap_or_else(|_| mother_root().join("broker.sock"))
}

// ── MotherStatus ─────────────────────────────────────────────────────────────

/// Summary counts parsed from the statusline cache.
///
/// Cache format: `running:queued:failed:awaiting` (four colon-separated
/// integers).  Three-field caches (pre-`awaiting` field) are handled by
/// defaulting the missing field to 0.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MotherStatus {
    pub running: usize,
    pub queued: usize,
    pub failed: usize,
    pub awaiting: usize,
    /// The satellite this came from; `None` is the daemon's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

impl MotherStatus {
    /// Parse from a statusline string (e.g. `"1:2:0:1"`).
    pub fn parse(s: &str) -> Self {
        let s = s.trim();
        let parts: Vec<&str> = s.split(':').collect();
        let get = |i: usize| {
            parts
                .get(i)
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0usize)
        };
        Self {
            running: get(0),
            queued: get(1),
            failed: get(2),
            awaiting: get(3),
            host: None,
        }
    }

    /// Load from the statusline cache file.  Returns `Default` on any error.
    pub fn load() -> Self {
        let path = statusline_cache_path();
        match std::fs::read_to_string(&path) {
            Ok(s) => Self::parse(&s),
            Err(_) => Self::default(),
        }
    }

    /// Derive status counts from a live job slice.
    ///
    /// Replaces `MotherStatus::load()` when the broker source feeds live state.
    pub fn from_jobs(jobs: &[MotherJob]) -> Self {
        let mut status = Self::default();
        for job in jobs {
            match job.state.as_str() {
                "running" => status.running += 1,
                "queued" | "ready" => status.queued += 1,
                "failed" => status.failed += 1,
                "awaiting" => status.awaiting += 1,
                _ => {}
            }
        }
        status
    }

    /// Short string suitable for the global status bar.
    pub fn status_line(&self) -> String {
        if self.awaiting > 0 {
            format!("⚙ mother: {} awaiting", self.awaiting)
        } else if self.running > 0 || self.queued > 0 {
            format!("⚙ mother: {} running, {} queued", self.running, self.queued)
        } else {
            "⚙ mother: idle".to_string()
        }
    }
}

// ── Phase progress types ──────────────────────────────────────────────────────

/// A single agent phase within a Mother job (pipeline cycle or flat sequence).
///
/// `state` is a plain `String` so unknown future values are tolerated without
/// parse errors.  `findings` is present only on review-type phases.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct PhaseInfo {
    #[serde(default)]
    pub agent: String,
    #[serde(default)]
    pub request_type: String,
    #[serde(default)]
    pub state: String,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub findings: Option<u32>,
}

/// One cycle within a pipeline Mother job.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct CycleInfo {
    #[serde(default)]
    pub cycle: u32,
    #[serde(default)]
    pub phases: Vec<PhaseInfo>,
}

// ── MotherJob ─────────────────────────────────────────────────────────────────

/// A Mother job record, deserialised from `mother list --format json` or the
/// broker snapshot/event stream.
///
/// All optional fields are `None` when absent in the JSON; extra fields added
/// by future Mother versions are silently ignored via `#[serde(default)]`.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize, PartialEq)]
pub struct MotherJob {
    pub id: String,
    pub state: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub isolation: String,
    #[serde(default)]
    pub title: String,
    pub created_at: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub plan_path: Option<String>,
    /// Question written by a worker that called `mother await --question "..."`.
    pub question: Option<String>,
    /// `"user"` when paused by an explicit `mother await`; `"adherence_blocked"` when
    /// the Perri adherence reviewer blocked the job for human inspection.
    pub paused_reason: Option<String>,
    /// When the job last paused (Mother's `paused_at`), read leniently: a
    /// value that is not a timestamp is none. The push engine's grace delay
    /// starts here (W13).
    #[serde(
        default,
        deserialize_with = "lenient_paused_at",
        skip_serializing_if = "Option::is_none"
    )]
    pub paused_at: Option<DateTime<Utc>>,
    /// Narrative from the Perri adherence reviewer explaining what to inspect or fix.
    pub adherence_notes: Option<String>,
    /// Result of the Perri adherence pass: `"passed"`, `"blocked_for_human"`, etc.
    pub adherence_status: Option<String>,
    /// Which escalation tier spawned the current worker.
    pub current_tier: Option<String>,
    /// Most recent activity description from the broker `current_activity` event.
    #[serde(default)]
    pub current_activity: Option<String>,
    /// Job kind — `"pipeline"` for multi-cycle jobs, absent for standard jobs.
    pub kind: Option<String>,
    /// Flat phase sequence for standard (non-pipeline) jobs.
    ///
    /// Absent in older/non-pipeline job records; decoded defensively via
    /// `#[serde(default)]`.
    #[serde(default)]
    pub phases: Vec<PhaseInfo>,
    /// Per-cycle phase sequences for pipeline jobs.
    ///
    /// Absent in non-pipeline job records; decoded defensively via
    /// `#[serde(default)]`.
    #[serde(default)]
    pub cycles: Vec<CycleInfo>,
    /// Where the job came from (`mother add --label`, `--origin-focus`,
    /// `--origin-session`): a claim, not a fact. See [`MotherJobOrigin`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<MotherJobOrigin>,
    /// What the daemon knows that Mother does not: who queued the job, as the
    /// daemon vouches for it ([`origin`]). Set by [`origin::OriginBook::annotate`]
    /// on every publish of the job feed; never read from Mother.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nostromo: Option<JobAnnotation>,
    /// Mother's free-form `.failure_reason` of the latest `failed` transition
    /// (a notice names only its class, `notices::element::failure_class`).
    #[serde(
        default,
        deserialize_with = "lenient_reason",
        skip_serializing_if = "Option::is_none"
    )]
    pub failure_reason: Option<String>,
    /// Mother's `.actual_cost_usd` (cumulative spend; a notice's `cost_usd`).
    #[serde(
        default,
        deserialize_with = "lenient_cost",
        skip_serializing_if = "Option::is_none"
    )]
    pub actual_cost_usd: Option<f64>,
    /// Mother's `status_line`: one plain line on why the job is held or what it
    /// is running (`held: cost cap since 14:02`). Text produced by another
    /// program, so it is read leniently (a non-string is none, never a lost job)
    /// and bounded at decode: one line, no control or invisible characters, at
    /// most [`STATUS_LINE_READ_MAX_CHARS`] (a network peer is sent at most
    /// [`STATUS_LINE_MAX_CHARS`], redacted first). Mother's `status_facts` is not read: its
    /// `text` is always this line.
    ///
    /// Free text (gate names, reasons): it never leaves a `work` host
    /// (`ipc::uplink_redact`) and a network peer sees it only when paired
    /// (`ipc::peer`).
    #[serde(
        default,
        deserialize_with = "lenient_status_line",
        skip_serializing_if = "Option::is_none"
    )]
    pub status_line: Option<String>,

    // ── headless-crew keys ────────────────────────────────────────────────
    //
    // All optional and additive (see `crew` and `tests/fixtures/mother-contract/`).
    // Each is read leniently: a malformed key falls back to its default with a
    // content-free warning and never costs the job. Skipped when empty on the
    // way out, so a job without crew data serializes exactly as before.
    /// What the job is doing now (`gating`, `review_wave`, `gate_hold`, ...).
    #[serde(
        default,
        deserialize_with = "crew::lenient::activity",
        skip_serializing_if = "Option::is_none"
    )]
    pub activity: Option<String>,
    /// The job's pull request.
    #[serde(
        default,
        deserialize_with = "crew::lenient::pr_url",
        skip_serializing_if = "Option::is_none"
    )]
    pub pr_url: Option<String>,
    /// The repo opted in to the crew: Mother's `crew` key is present and non-null.
    /// The blob itself (repo gate commands and hints) is deliberately not kept
    /// or forwarded. Serialized as `crew_opt_in`.
    #[serde(
        default,
        rename = "crew_opt_in",
        alias = "crew",
        deserialize_with = "crew::lenient::present",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub crew_opt_in: bool,
    #[serde(
        default,
        deserialize_with = "crew::lenient::gates",
        skip_serializing_if = "Option::is_none"
    )]
    pub gates: Option<CrewGates>,
    #[serde(
        default,
        deserialize_with = "crew::lenient::review_wave",
        skip_serializing_if = "Option::is_none"
    )]
    pub review_wave: Option<ReviewWave>,
    #[serde(
        default,
        deserialize_with = "crew::lenient::decision",
        skip_serializing_if = "Option::is_none"
    )]
    pub decision: Option<CrewDecision>,
    /// Mother's `attention` (`[{reason, since}]`).
    #[serde(
        default,
        deserialize_with = "crew::lenient::attention",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub attention: Vec<AttentionEntry>,
    /// Mother's derived `attention_reasons` (`[{reason, since, acked}]`); preferred over `attention`.
    #[serde(
        default,
        deserialize_with = "crew::lenient::attention_reasons",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub attention_reasons: Vec<AttentionEntry>,
    #[serde(
        default,
        deserialize_with = "crew::lenient::last_answer",
        skip_serializing_if = "Option::is_none"
    )]
    pub last_answer: Option<LastAnswer>,
    /// Mother's `.progress` overlay.
    #[serde(
        default,
        deserialize_with = "crew::lenient::progress",
        skip_serializing_if = "Option::is_none"
    )]
    pub progress: Option<CrewProgress>,
    /// `checklist` or `ledger`.
    #[serde(
        default,
        deserialize_with = "crew::lenient::criteria_source",
        skip_serializing_if = "Option::is_none"
    )]
    pub criteria_source: Option<String>,
}

/// The `origin` object of a Mother job record.
///
/// `label` is read as the record has it. `focus`, `focus_name` and `session`
/// are what the job *claims* about the Nostromo focus that queued it (Mother's
/// `--origin-focus`, `--origin-focus-name`, `--origin-session`); each is read
/// leniently (a malformed one is `None`, never a lost job). They are never
/// serialised: the claim and the session id stay in the daemon, and the
/// annotation ([`MotherJob::nostromo`]) is the public face.
#[derive(Debug, Clone, Default, serde::Serialize, Deserialize, PartialEq)]
pub struct MotherJobOrigin {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default, deserialize_with = "lenient_text", skip_serializing)]
    pub focus: Option<String>,
    #[serde(default, deserialize_with = "lenient_text", skip_serializing)]
    pub focus_name: Option<String>,
    #[serde(default, deserialize_with = "lenient_text", skip_serializing)]
    pub session: Option<String>,
}

fn lenient_paused_at<'de, D>(d: D) -> Result<Option<DateTime<Utc>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // A malformed time is no time; it never costs the job.
    let value = serde_json::Value::deserialize(d)?;
    Ok(value
        .as_str()
        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.with_timezone(&Utc)))
}

fn lenient_text<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // Mother records an absent claim as `""` (`origin.session` always): that is
    // no claim, and reads as none.
    let text: Option<String> =
        crew::lenient::decode_key(d, "origin", crew::lenient::Shape::Scalar)?;
    Ok(text.filter(|t| !t.trim().is_empty()))
}

fn lenient_reason<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text: Option<String> =
        crew::lenient::decode_key(d, "failure_reason", crew::lenient::Shape::Scalar)?;
    Ok(text.filter(|t| !t.trim().is_empty()))
}

fn lenient_cost<'de, D>(d: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_f64().filter(|c| c.is_finite() && *c >= 0.0))
}

/// Longest `status_line` a network peer is sent, in characters (a longer one
/// ends in `…`). The cut is made on the network path, after the secret redactor
/// has seen the whole line, so a token straddling the cut cannot slip through.
pub const STATUS_LINE_MAX_CHARS: usize = 160;

/// Longest `status_line` the daemon holds, in characters: only a bound on what
/// another program can make it keep, well above any line Mother writes.
pub const STATUS_LINE_READ_MAX_CHARS: usize = 512;

fn lenient_status_line<'de, D>(d: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text: Option<String> =
        crew::lenient::decode_key(d, "status_line", crew::lenient::Shape::Scalar)?;
    Ok(text
        .map(|t| crate::data::work::untrusted::one_line(&t, STATUS_LINE_READ_MAX_CHARS))
        .filter(|t| !t.is_empty()))
}

/// The `--label` of every Mother job queued from a work item (Send to agent).
/// Such a job holds item text in its plan, so it is work-derived from the
/// moment `mother add` returns: the label lets the daemon withhold it from a
/// network peer even before it has recorded the job id.
pub const WORK_SEND_JOB_LABEL: &str = "teri-send";

impl MotherJob {
    /// Was this job queued from a work item (carries [`WORK_SEND_JOB_LABEL`])?
    pub fn is_work_send(&self) -> bool {
        self.origin.as_ref().and_then(|o| o.label.as_deref()) == Some(WORK_SEND_JOB_LABEL)
    }

    /// True when this job is waiting for operator input.
    pub fn is_awaiting(&self) -> bool {
        self.state == "awaiting"
    }

    /// True when this job completed successfully.
    pub fn is_succeeded(&self) -> bool {
        self.state == "succeeded"
    }

    /// True when this job has failed (terminal).
    pub fn is_failed(&self) -> bool {
        self.state == "failed"
    }

    /// The decision waiting for an operator's answer, if one is open.
    pub fn open_decision(&self) -> Option<&CrewDecision> {
        self.decision.as_ref().filter(|d| d.resolved_at.is_none())
    }

    /// Attention reasons that have not been acknowledged. `attention_reasons`
    /// (which carries `acked`) wins over `attention` when it has entries.
    pub fn unacked_attention(&self) -> impl Iterator<Item = &AttentionEntry> {
        let entries = if self.attention_reasons.is_empty() {
            &self.attention
        } else {
            &self.attention_reasons
        };
        entries.iter().filter(|a| a.acked != Some(true))
    }

    /// True when the job is stopped for the operator's choice: a gate or review
    /// hold, or an open decision.
    pub fn is_held_for_operator(&self) -> bool {
        let held_activity = self.is_awaiting()
            && matches!(self.activity.as_deref(), Some("gate_hold" | "review_hold"));
        held_activity || self.open_decision().is_some()
    }
}

// ── async helpers ─────────────────────────────────────────────────────────────

/// List all Mother jobs by shelling out to `mother list --format json`.
///
/// A non-zero exit is an `Err` carrying the CLI's stderr — a failed list must
/// never read as "no jobs".
pub async fn list_jobs() -> Result<Vec<MotherJob>> {
    Ok(list_jobs_counted().await?.0)
}

/// Like [`list_jobs`], also returning how many jobs could not be read and were
/// skipped (see [`decode::parse_jobs`]).
pub async fn list_jobs_counted() -> Result<(Vec<MotherJob>, usize)> {
    let out = run_output(&["list", "--format", "json"]).await?;
    if !out.status.success() {
        let detail = trimmed_stderr(&out.stderr);
        warn!("mother list failed: {detail}");
        return Err(cli_failure("list", detail).into());
    }
    // The serde message can embed a payload value; report only the class.
    decode::parse_jobs(&out.stdout).map_err(|e| {
        anyhow::anyhow!(
            "mother list output is not a readable JSON job array ({:?})",
            e.classify()
        )
    })
}

/// Read the last `n` lines from the job's log file using pure Rust I/O
/// (no shell-out).
pub async fn tail_log(id: &str, n: usize) -> Result<String> {
    let path = mother_root().join("logs").join(format!("{id}.log"));
    let content = tokio::fs::read_to_string(&path).await.unwrap_or_default();
    let lines: Vec<&str> = content.lines().collect();
    let start = lines.len().saturating_sub(n);
    Ok(lines[start..].join("\n"))
}

/// Archive a single terminal-state job by id.
/// Mother CLI silently skips jobs that are not in a terminal state.
pub async fn archive(id: &str) -> Result<()> {
    validate_job_id(id)?;
    run_mother(&["archive", id]).await
}

/// Cancel a running or queued job by id.
pub async fn cancel(id: &str) -> Result<()> {
    validate_job_id(id)?;
    run_mother(&["cancel", id]).await
}

/// Retry a failed or cancelled job by id.
///
/// Deliberately NOT `--yes`: `mother retry` has no confirmation prompt, and in
/// the real CLI `--yes` exists only to override the "this job's branch already
/// has an open pull request" guard. Passing it would silently turn that guard
/// off for every MCP/IPC retry. Without it the CLI refuses (stderr names the
/// open PR and points at `mother reconcile`), which `cli_failure` maps to
/// `MotherCliError::OpenPr`.
pub async fn retry(id: &str) -> Result<()> {
    validate_job_id(id)?;
    run_mother(&["retry", id]).await
}

/// Force-start a queued job by id, skipping the quota-cap confirmation.
///
/// `--yes` is required when non-interactive (the CLI refuses without it), and
/// in the real CLI it also overrides the open-pull-request guard. Only the IPC
/// `MotherAction::ForceStart` path reaches this (an explicit operator action in
/// the app), never an MCP tool.
pub async fn force_start(id: &str) -> Result<()> {
    validate_job_id(id)?;
    run_mother(&["force-start", "--yes", id]).await
}

/// Resume an awaiting job by id, supplying the operator's answer.
///
/// The answer is operator text: it can start with a dash or span lines, so it
/// never goes on the command line. It is written to a private temp file and
/// handed over as `mother resume <id> --from-file <path>`. The `mother` CLI
/// has no `--` end-of-options separator, so `id` is kept flag-safe by
/// `validate_job_id` instead.
pub async fn resume(id: &str, answer: &str) -> Result<()> {
    validate_job_id(id)?;
    let file = AnswerFile::write(answer)?;
    let path = file.path().to_string_lossy().into_owned();
    run_mother(&["resume", id, "--from-file", &path]).await
}

/// Reject job ids that look like CLI flags or contain unexpected characters.
///
/// Mother job ids are UUID-like hex strings (e.g. `ab12cd34`).  Accepting
/// arbitrary strings here would let a malicious client smuggle flags like
/// `--debug` or `-x` into the `mother` argv.
pub(crate) fn validate_job_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.starts_with('-')
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        anyhow::bail!("invalid job id: {id:?}");
    }
    Ok(())
}

/// A `mother` CLI failure, split by what the caller can do about it.
#[derive(Debug, thiserror::Error)]
pub enum MotherCliError {
    /// The `mother` binary is not on `PATH` (a host that runs no Mother, such
    /// as a Linux primary). Callers should log once and back off.
    #[error("mother CLI not found on PATH")]
    MotherUnavailable,
    /// The call did not finish within the CLI timeout; the process was killed.
    #[error("mother {cmd} timed out after {millis} ms")]
    Timeout { cmd: String, millis: u128 },
    /// The CLI refused because the job's branch already has an open PR.
    #[error("mother {cmd} failed: {detail}")]
    OpenPr { cmd: String, detail: String },
    /// Any other non-zero exit.
    #[error("mother {cmd} failed: {detail}")]
    Failed { cmd: String, detail: String },
}

fn cli_failure(cmd: &str, detail: String) -> MotherCliError {
    let cmd = cmd.to_owned();
    // The real CLI says "... already has an open pull request: URL ... use
    // 'mother reconcile ...'" (note: "pull request", not "PR"). Match both.
    let lower = detail.to_lowercase();
    if lower.contains("open pull request") || lower.contains("open pr") {
        MotherCliError::OpenPr { cmd, detail }
    } else {
        MotherCliError::Failed { cmd, detail }
    }
}

/// How long a single `mother` CLI call may run.
fn cli_timeout() -> Duration {
    let ms = std::env::var("NOSTROMO_MOTHER_CLI_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(30_000);
    Duration::from_millis(ms)
}

/// A `mother` command that can never block on the terminal (stdin is closed,
/// so a confirmation prompt sees EOF) and dies with its future.
fn mother_command() -> tokio::process::Command {
    mother_command_at(mother_bin())
}

/// [`mother_command`] for the binary at `bin`.
fn mother_command_at(bin: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null()).kill_on_drop(true);
    cmd
}

/// Run `cmd` to completion within [`cli_timeout`]. On timeout the child is
/// killed (the future owning it is dropped) and the call is an
/// [`MotherCliError::Timeout`].
async fn output_bounded(mut cmd: tokio::process::Command, label: &str) -> Result<Output> {
    let limit = cli_timeout();
    match tokio::time::timeout(limit, cmd.output()).await {
        Ok(Ok(out)) => Ok(out),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(MotherCliError::MotherUnavailable.into())
        }
        Ok(Err(e)) => Err(e.into()),
        Err(_) => {
            warn!("mother {label} timed out after {} ms", limit.as_millis());
            Err(MotherCliError::Timeout {
                cmd: label.to_owned(),
                millis: limit.as_millis(),
            }
            .into())
        }
    }
}

async fn run_output(args: &[&str]) -> Result<Output> {
    let mut cmd = mother_command();
    cmd.args(args);
    output_bounded(cmd, args.first().copied().unwrap_or("")).await
}

/// Shell out to the `mother` binary with the given arguments.
///
/// A non-zero exit is an `Err` carrying the CLI's (trimmed) stderr.
async fn run_mother(args: &[&str]) -> Result<()> {
    let label = args.first().copied().unwrap_or("");
    let out = run_output(args).await?;
    if !out.status.success() {
        let detail = trimmed_stderr(&out.stderr);
        warn!("mother {label} failed: {detail}");
        return Err(cli_failure(label, detail).into());
    }
    Ok(())
}

/// A private (0600) temp file holding a resume answer; removed on drop.
struct AnswerFile(PathBuf);

impl AnswerFile {
    fn write(answer: &str) -> Result<Self> {
        use std::io::Write;
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "nostromo-mother-answer-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&path)?;
        let file = Self(path);
        f.write_all(answer.as_bytes())?;
        Ok(file)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for AnswerFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Stderr as text, trimmed and capped at 500 chars.
fn trimmed_stderr(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .trim()
        .chars()
        .take(500)
        .collect()
}

/// [`trimmed_stderr`] with every Claude session id removed: `session` as given
/// and anything shaped like one (a UUID). The scrub runs before the cap, so a
/// cut cannot leave half an id behind.
fn scrubbed_stderr(stderr: &[u8], session: Option<&str>) -> String {
    static UUID: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let uuid = UUID.get_or_init(|| {
        regex::Regex::new("(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
            .expect("a valid pattern")
    });
    let mut text = String::from_utf8_lossy(stderr).into_owned();
    if let Some(session) = session.filter(|s| !s.is_empty()) {
        text = text.replace(session, "<session>");
    }
    let text = uuid.replace_all(&text, "<session>");
    trimmed_stderr(text.as_bytes())
}

/// Archive every terminal-state job, regardless of age
/// (`mother archive --older-than 0`).
pub async fn archive_all() -> Result<()> {
    let out = run_output(&["archive", "--older-than", "0"]).await?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        warn!("mother archive --older-than 0 failed: {stderr}");
    }
    Ok(())
}

/// Parameters for `mother add`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AddJobRequest {
    pub plan_file: PathBuf,
    pub repo: String,
    pub repo_path: Option<String>,
    pub branch: String,
    pub base: Option<String>,
    pub max_cost: Option<f64>,
    pub label: Option<String>,
    pub depends_on: Vec<String>,
    /// The Claude session that queued the job (`--origin-session`; the flag
    /// exists in every `mother`).
    pub origin_session: Option<String>,
    /// The Nostromo focus tag that queued it (`--origin-focus`). Only passed
    /// when `mother add` takes the flag (see [`origin::supports_origin_focus`]).
    pub origin_focus: Option<String>,
    /// That focus's name now (`--origin-focus-name`), a snapshot.
    pub origin_focus_name: Option<String>,
}

impl AddJobRequest {
    /// Reject values the CLI could mistake for flags, and a relative plan
    /// path (the daemon's cwd is not the caller's).
    ///
    /// `mother add` takes `--flag VALUE` pairs, so a value that starts with
    /// `-` could be parsed as another option.
    pub fn validate(&self) -> Result<()> {
        if !self.plan_file.is_absolute() {
            anyhow::bail!(
                "plan_path must be an absolute path: {}",
                self.plan_file.display()
            );
        }
        let singles = [
            ("repo", Some(self.repo.as_str())),
            ("branch", Some(self.branch.as_str())),
            ("repo_path", self.repo_path.as_deref()),
            ("base", self.base.as_deref()),
            ("label", self.label.as_deref()),
            ("origin_session", self.origin_session.as_deref()),
            ("origin_focus", self.origin_focus.as_deref()),
            ("origin_focus_name", self.origin_focus_name.as_deref()),
        ];
        for (name, value) in singles {
            if value.is_some_and(|v| v.starts_with('-')) {
                anyhow::bail!("{name} must not start with '-'");
            }
        }
        if self.depends_on.iter().any(|d| d.starts_with('-')) {
            anyhow::bail!("depends_on entries must not start with '-'");
        }
        Ok(())
    }
}

/// Enqueue a plan via `mother add --plan-file .. --repo .. --branch .. --format text`
/// and return the printed job id.
///
/// The origin fields are passed as given; a caller sets `origin_focus` and
/// `origin_focus_name` only when `mother` takes them (an older one exits
/// non-zero on an unknown flag).
///
/// An invalid request, a non-zero exit or empty stdout is an `Err`; a CLI
/// failure carries the CLI's stderr.
pub async fn add_job(req: AddJobRequest) -> Result<String> {
    req.validate()?;
    let mut cmd = mother_command();
    cmd.arg("add")
        .arg("--plan-file")
        .arg(&req.plan_file)
        .args(["--repo", &req.repo])
        .args(["--branch", &req.branch]);
    if let Some(v) = &req.repo_path {
        cmd.args(["--repo-path", v]);
    }
    if let Some(v) = &req.base {
        cmd.args(["--base", v]);
    }
    if let Some(v) = req.max_cost {
        cmd.args(["--max-cost", &v.to_string()]);
    }
    if let Some(v) = &req.label {
        cmd.args(["--label", v]);
    }
    if !req.depends_on.is_empty() {
        cmd.args(["--depends-on", &req.depends_on.join(",")]);
    }
    if let Some(v) = &req.origin_session {
        cmd.args(["--origin-session", v]);
    }
    if let Some(v) = &req.origin_focus {
        cmd.args(["--origin-focus", v]);
    }
    if let Some(v) = &req.origin_focus_name {
        cmd.args(["--origin-focus-name", v]);
    }
    cmd.args(["--format", "text"]);
    let out = output_bounded(cmd, "add").await?;
    let id = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if !out.status.success() || id.is_empty() {
        let detail = scrubbed_stderr(&out.stderr, req.origin_session.as_deref());
        // No plan path in the log: a plan is the user's text. No session id
        // either: argv carries `--origin-session <sid>` and Mother may echo it.
        warn!("mother add failed: {detail}");
        return Err(cli_failure("add", detail).into());
    }
    Ok(id)
}

// ── peek types ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default, PartialEq)]
pub struct PeekTodo {
    pub status: String,
    pub content: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default, PartialEq)]
pub struct PeekToolCall {
    pub tool: String,
    pub brief: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, Default)]
pub struct PeekSnapshot {
    #[serde(default)]
    pub todos: Vec<PeekTodo>,
    #[serde(default)]
    pub tool_trail: Vec<PeekToolCall>,
    #[serde(default)]
    pub last_text: String,
    pub question: Option<String>,
}

/// Fetch a live snapshot of a running job via `mother peek <id> --format json`.
pub async fn peek(id: &str) -> Result<PeekSnapshot> {
    let out = run_output(&["peek", id, "--format", "json", "--tail", "5"]).await?;
    if out.stdout.is_empty() {
        return Ok(PeekSnapshot::default());
    }
    let snap: PeekSnapshot = serde_json::from_slice(&out.stdout).unwrap_or_default();
    Ok(snap)
}
