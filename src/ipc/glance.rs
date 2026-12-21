//! The one summary rule: what a device view says needs the operator.
//!
//! Pure. Two surfaces speak from a device's own view, the voice summary
//! (`voice_summary`) and the Apple TV wall (`tv_wall`), and both must call the
//! same rule: when is a session a problem, when is a Mother job waiting on the
//! operator or failed, when is a focus mid-turn. This file holds those rules
//! ([`problem_of`], [`job_class`], [`is_mid_turn`]) and, for the wall,
//! [`Glance::read`]: the view reduced to one classified entry per focus per
//! host, each class kept separate. A surface maps the classes to its own bands.
//!
//! **The bands differ on purpose.** The wall maps an open decision to
//! *waiting* (TV D5, as on the Mac, where a decision is in neither bar); Siri's
//! settled D5 maps decisions to its own "now" group. The wall also counts a
//! stopped session as red (as the Mac's red bar does), which the voice summary
//! does not ([`problem_of`] leaves it out; the wall uses [`wall_problem_of`]).
//! Both divergences are deliberate and listed in `docs/device-tv.md` T6.
//!
//! Only an allowlist of frame types is read ([`GLANCE_VIEW_FRAMES`]) and only
//! the fields named here. No text of any frame is kept but a focus's names and
//! a job's title and status line, which a surface decides whether to show.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::focus_activity::ProblemKind;
use super::protocol::{FocusMeta, SessionInfo};
use super::stream_json::SessionState;
use super::uplink::PhiScope;
use crate::config::PushConfig;
use crate::mother::MotherJob;
use crate::push::owner::parse_github_url;
use crate::push::vocab::{host_label, is_work_owner};
use crate::push::wire::AgentClass;

/// The frame types [`Glance::read`] reads from a device's view.
pub const GLANCE_VIEW_FRAMES: &[&str] = &[
    "mother_jobs",
    "session_list_resp",
    "focus_list_resp",
    "focus_registry_updated",
    "approval_pending",
    "decision_request",
    "decision_resolved",
    "tracker_summary",
    "hosts",
];

// ── the rules ─────────────────────────────────────────────────────────────────

/// Why a session is a problem (red on the Mac), if it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// The process crashed, or the crash-loop guard gave up on it.
    Crashed,
    /// A turn ended in an error, an API error or a limit.
    Errored,
    /// A message is held for a sign-in, or could not be sent.
    Held,
    /// A turn finished without a reply.
    NoReply,
    /// The session was stopped. Only [`wall_problem_of`] gives this one.
    Stopped,
}

/// The problem a session has, if any: a crash, or a turn that failed.
pub fn problem_of(s: &SessionInfo) -> Option<Problem> {
    match (s.state, s.last_problem) {
        (SessionState::Crashed, _)
        | (_, Some(ProblemKind::Crashed | ProblemKind::CrashLoopGuard)) => Some(Problem::Crashed),
        (_, Some(ProblemKind::Stopped) | None) => None,
        (_, Some(ProblemKind::LoginHold | ProblemKind::SendRefused)) => Some(Problem::Held),
        (_, Some(ProblemKind::NoText)) => Some(Problem::NoReply),
        (_, Some(_)) => Some(Problem::Errored),
    }
}

/// The problem a session has for the wall: [`problem_of`], and also a stopped
/// session, which is red on the Mac ("crashed or was stopped").
pub fn wall_problem_of(s: &SessionInfo) -> Option<Problem> {
    match (problem_of(s), s.last_problem) {
        (None, Some(ProblemKind::Stopped)) => Some(Problem::Stopped),
        (problem, _) => problem,
    }
}

/// Is the session in the middle of a turn?
pub fn is_mid_turn(s: &SessionInfo) -> bool {
    s.state == SessionState::MidTurn
}

/// What a Mother job is, for the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobClass {
    Running,
    /// Awaiting the operator, or held for them.
    Waiting,
    /// Failed, and finished at or after the `failed_since` the caller gave.
    Failed,
    /// Queued, finished well, or failed before `failed_since`.
    Other,
}

/// Classify a job. `failed_since_ms` is the earliest finish a failure still
/// counts from (a voice summary's day start; the wall's last 24 hours).
pub fn job_class(job: &MotherJob, failed_since_ms: i64) -> JobClass {
    if job.is_awaiting() || job.is_held_for_operator() {
        JobClass::Waiting
    } else if job.is_failed() {
        match job.finished_at {
            Some(t) if t.timestamp_millis() >= failed_since_ms => JobClass::Failed,
            _ => JobClass::Other,
        }
    } else if job.state == "running" {
        JobClass::Running
    } else {
        JobClass::Other
    }
}

/// The wall's bound for a failed job: it counts for the last 24 hours. The
/// `failed_since_ms` to give [`job_class`] and [`Glance::read`].
pub fn failed_since(now: DateTime<Utc>) -> i64 {
    (now - chrono::Duration::hours(24)).timestamp_millis()
}

/// An agent whose focus is never shown by a shared surface: Fred and Teri.
pub fn is_sensitive_agent(class: AgentClass) -> bool {
    matches!(class, AgentClass::Fred | AgentClass::Teri)
}

// ── repository names ──────────────────────────────────────────────────────────

/// Which repository names a shared surface may show: push's work-owner and PHI rules, with the owner read from the focus's `org` (see `docs/device-tv.md`). An
/// unknown or work owner gives no name ([`is_work_owner`]; Carefeed is always
/// one), and neither does a PHI repository.
#[derive(Debug, Clone)]
pub struct RepoRule {
    work_owners: Vec<String>,
    phi: PhiScope,
}

/// Two rules are equal when they name the same work owners and PHI repositories.
impl PartialEq for RepoRule {
    fn eq(&self, other: &Self) -> bool {
        self.work_owners == other.work_owners && self.phi.repos() == other.phi.repos()
    }
}

impl Eq for RepoRule {}

impl RepoRule {
    pub fn from_config(cfg: &PushConfig) -> Self {
        Self {
            work_owners: cfg.resolved_work_owners(),
            phi: PhiScope::new(cfg.resolved_phi_repos()),
        }
    }

    /// The project name of `meta` if a shared surface may name it.
    pub fn shown<'a>(&self, meta: &'a FocusMeta) -> Option<&'a str> {
        if is_work_owner(meta.org.as_deref(), &self.work_owners) {
            return None;
        }
        let repo = meta.project_name.as_deref()?;
        (!self.phi.name_is_phi(repo)).then_some(repo)
    }

    /// May a shared surface show this Mother job's title and status line? Not
    /// when the job is PHI by its repo, plan path, pull-request URL or queuing
    /// focus name ([`PhiScope::job_text_is_phi`]), nor when its pull request's
    /// owner is a work owner (a pull-request URL that does not parse counts as
    /// one). A job with no pull request is judged by the PHI check alone.
    pub fn job_shown(&self, job: &MotherJob) -> bool {
        if self.phi.job_text_is_phi(job) {
            return false;
        }
        job.pr_url.as_deref().is_none_or(|url| {
            let owner = parse_github_url(url).map(|r| r.owner);
            !is_work_owner(owner.as_deref(), &self.work_owners)
        })
    }
}

/// The strictest rule: the defaults only (Carefeed is work, the built-in PHI
/// repositories).
impl Default for RepoRule {
    fn default() -> Self {
        Self::from_config(&PushConfig::default())
    }
}

// ── the view, classified ──────────────────────────────────────────────────────

/// A focus, as the glance sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct FocusGlance {
    pub tag: String,
    /// The registry's entry, when the view lists one.
    pub meta: Option<FocusMeta>,
    pub agent: AgentClass,
    /// Held approval requests.
    pub approvals: u32,
    /// Open decisions the focus's agent asked.
    pub decisions: u32,
    /// Tracker items marked needs-you.
    pub tracker_needs_you: u32,
    pub problem: Option<Problem>,
    pub mid_turn: bool,
}

/// The one state a focus is in. Precedence: blocked, problem, waiting, working.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusState {
    /// A pending approval: the agent is stopped until the operator decides.
    Blocked,
    Problem,
    /// A decision is open, or a tracker item needs the operator.
    Waiting,
    Working,
    Idle,
}

impl FocusGlance {
    pub fn state(&self) -> FocusState {
        if self.approvals > 0 {
            FocusState::Blocked
        } else if self.problem.is_some() {
            FocusState::Problem
        } else if self.decisions > 0 || self.tracker_needs_you > 0 {
            FocusState::Waiting
        } else if self.mid_turn {
            FocusState::Working
        } else {
            FocusState::Idle
        }
    }
}

/// A Mother job, as the glance sees it.
#[derive(Debug, Clone, PartialEq)]
pub struct JobGlance {
    pub class: JobClass,
    pub job: MotherJob,
}

/// What the view says of one host.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostGlance {
    pub focuses: BTreeMap<String, FocusGlance>,
    /// Fred and Teri focuses that are blocked or have a problem: `(tag, state)`.
    /// Counted, never named; the tag is only for the profile's Hidden check.
    pub private_red: Vec<(String, FocusState)>,
    pub jobs: Vec<JobGlance>,
}

/// A device view, classified.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Glance {
    /// By host label; the primary's frames (no `host`) are under `local_host`.
    pub hosts: BTreeMap<String, HostGlance>,
    /// The satellites the view's latest `hosts` frame lists as connected.
    pub connected: BTreeSet<String>,
}

impl Glance {
    /// Read `view`. `local_host` labels the primary's own frames;
    /// `failed_since_ms` bounds which failed jobs count.
    pub fn read(view: &[Value], local_host: &str, failed_since_ms: i64) -> Self {
        let local = host_label(local_host).to_string();
        let host_of = |frame: &Value| match str_of(frame, "host").filter(|h| !h.is_empty()) {
            Some(h) => host_label(h).to_string(),
            None => local.clone(),
        };
        let mut raw = Raw::default();
        let mut connected = BTreeSet::new();
        // The latest `hosts` frame is the connected set.
        if let Some(frame) = view.iter().rev().find(|f| frame_type(f) == Some("hosts")) {
            for h in list::<Value>(frame, "hosts") {
                if let Some(name) = h.get("name").and_then(Value::as_str) {
                    connected.insert(host_label(name).to_string());
                }
            }
        }
        for frame in view {
            let Some(kind) = frame_type(frame) else {
                continue;
            };
            let host = host_of(frame);
            match kind {
                "mother_jobs" => {
                    raw.jobs.insert(host, list(frame, "jobs"));
                }
                "session_list_resp" => {
                    raw.sessions.insert(host, list(frame, "sessions"));
                }
                "focus_list_resp" | "focus_registry_updated" => {
                    raw.focuses.insert(host, list(frame, "focuses"));
                }
                "approval_pending" => {
                    let tag = str_of(frame, "tag").unwrap_or_default().to_string();
                    let count = u32_of(frame.get("count"));
                    raw.approvals.insert((host, tag), (count, agent_of(frame)));
                }
                "decision_request" => {
                    let id = str_of(frame, "request_id").unwrap_or_default().to_string();
                    let tag = str_of(frame, "tag").unwrap_or_default().to_string();
                    raw.decisions.insert((host, id), (tag, agent_of(frame)));
                }
                "decision_resolved" => {
                    let id = str_of(frame, "request_id").unwrap_or_default().to_string();
                    raw.decisions.remove(&(host, id));
                }
                "tracker_summary" => {
                    let tag = str_of(frame, "tag").unwrap_or_default().to_string();
                    let needs = u32_of(frame.pointer("/counts/needs_you"));
                    raw.tracker.insert((host, tag), needs);
                }
                _ => {}
            }
        }
        Self {
            hosts: raw.classify(failed_since_ms),
            connected,
        }
    }
}

/// The latest of each fact, before they are joined per focus.
#[derive(Default)]
struct Raw {
    jobs: BTreeMap<String, Vec<MotherJob>>,
    sessions: BTreeMap<String, Vec<SessionInfo>>,
    focuses: BTreeMap<String, Vec<FocusMeta>>,
    approvals: BTreeMap<(String, String), (u32, Option<AgentClass>)>,
    decisions: BTreeMap<(String, String), (String, Option<AgentClass>)>,
    tracker: BTreeMap<(String, String), u32>,
}

impl Raw {
    fn classify(self, failed_since_ms: i64) -> BTreeMap<String, HostGlance> {
        let mut out: BTreeMap<String, HostGlance> = BTreeMap::new();
        for (host, metas) in self.focuses {
            for m in metas {
                let f = focus_in(
                    &mut out,
                    &host,
                    &m.tag,
                    Some(AgentClass::from_agent_name(&m.agent_name)),
                    true,
                );
                f.meta = Some(m);
            }
        }
        for (host, sessions) in self.sessions {
            for s in sessions {
                let f = focus_in(
                    &mut out,
                    &host,
                    &s.tag,
                    Some(AgentClass::from_agent_name(&s.agent_name)),
                    true,
                );
                f.problem = wall_problem_of(&s);
                f.mid_turn = is_mid_turn(&s);
            }
        }
        for ((host, tag), (count, agent)) in self.approvals {
            if count > 0 {
                focus_in(&mut out, &host, &tag, agent, false).approvals = count;
            }
        }
        for ((host, _), (tag, agent)) in self.decisions {
            focus_in(&mut out, &host, &tag, agent, false).decisions += 1;
        }
        for ((host, tag), needs) in self.tracker {
            if needs > 0 {
                focus_in(&mut out, &host, &tag, None, false).tracker_needs_you = needs;
            }
        }
        for (host, jobs) in self.jobs {
            let entry = out.entry(host).or_default();
            entry.jobs = jobs
                .into_iter()
                // A job queued from a work item is work data.
                .filter(|j| !j.is_work_send())
                .map(|job| JobGlance {
                    class: job_class(&job, failed_since_ms),
                    job,
                })
                .collect();
        }
        // Fred and Teri are never on a shared surface, whatever the view held;
        // their trouble still counts, anonymously, so red stays the Mac's red.
        for host in out.values_mut() {
            let mut red = Vec::new();
            host.focuses.retain(|tag, f| {
                if !is_sensitive_agent(f.agent) {
                    return true;
                }
                if matches!(f.state(), FocusState::Blocked | FocusState::Problem) {
                    red.push((tag.clone(), f.state()));
                }
                false
            });
            host.private_red = red;
        }
        out
    }
}

/// The focus `tag` of `host`, added as an unknown one when the view has not
/// listed it yet; `class` (when a frame names the agent) sets its agent. A
/// sensitive agent is never overwritten by a frame that says otherwise.
fn focus_in<'a>(
    out: &'a mut BTreeMap<String, HostGlance>,
    host: &str,
    tag: &str,
    class: Option<AgentClass>,
    from_focus_or_session: bool,
) -> &'a mut FocusGlance {
    let f = out
        .entry(host.to_string())
        .or_default()
        .focuses
        .entry(tag.to_string())
        .or_insert_with(|| FocusGlance {
            tag: tag.to_string(),
            meta: None,
            agent: class.unwrap_or(AgentClass::Other),
            approvals: 0,
            decisions: 0,
            tracker_needs_you: 0,
            problem: None,
            mid_turn: false,
        });
    // Session and registry entries name the agent; an approval's or a decision's
    // own `agent_class` can only make a focus sensitive, never rename it.
    match (class, from_focus_or_session) {
        (Some(class), true) if !is_sensitive_agent(f.agent) => f.agent = class,
        (Some(class), false) if is_sensitive_agent(class) => f.agent = class,
        _ => {}
    }
    f
}

/// The `agent_class` a frame carries, if it decodes.
fn agent_of(frame: &Value) -> Option<AgentClass> {
    serde_json::from_value(frame.get("agent_class")?.clone()).ok()
}

/// A count field, saturating at `u32::MAX`; absent or not a number is 0.
fn u32_of(count: Option<&Value>) -> u32 {
    let n = count.and_then(Value::as_u64).unwrap_or(0);
    n.min(u32::MAX as u64) as u32
}

fn frame_type(frame: &Value) -> Option<&str> {
    let kind = frame.get("type")?.as_str()?;
    GLANCE_VIEW_FRAMES.contains(&kind).then_some(kind)
}

pub(super) fn str_of<'a>(frame: &'a Value, key: &str) -> Option<&'a str> {
    frame.get(key)?.as_str()
}

/// The entries of `frame[key]` that decode; one that does not is skipped.
pub(super) fn list<T: serde::de::DeserializeOwned>(frame: &Value, key: &str) -> Vec<T> {
    frame
        .get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|v| serde_json::from_value(v.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
