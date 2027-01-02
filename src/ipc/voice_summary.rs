//! The voice-profile summary (`POST /v1/voice/summary`, `docs/device-voice.md`).
//!
//! Pure: [`build`] reads a device's own view (the frames its paired session
//! wrote) and its waiting list, and returns what Siri may speak. One allowlist
//! of frame types is read and only the fields named in the wire contract are
//! taken from them; the response has no free-text field but `name` and `host`.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::glance::{self, list, str_of, JobClass, Problem, RepoRule};
use super::peer::disclosable_text;
use super::protocol::{FocusMeta, SessionInfo};
use crate::mother::MotherJob;
use crate::push::items::mother_items;
use crate::push::vocab::{agent_name, host_label};
use crate::push::wire::{AgentClass, PushKind};
use crate::push::{mother_reason_code, VoiceWaiting, VoiceWaitingItem};

/// The longest a spoken name is, in characters.
const NAME_MAX_CHARS: usize = 60;

/// Items spoken across the three groups, in spoken order.
pub const MAX_ITEMS: usize = 12;

/// The frame types [`build`] reads from a device's view.
pub const VOICE_VIEW_FRAMES: &[&str] = &[
    "mother_jobs",
    "session_list_resp",
    "focus_list_resp",
    "focus_registry_updated",
    "hosts",
    "approval_pending",
    "decision_request",
    "decision_resolved",
];

/// What the registry knows of a satellite, for `stale_hosts`.
#[derive(Debug, Clone, PartialEq)]
pub struct RegistrySatellite {
    pub host: String,
    pub last_seen: Option<DateTime<Utc>>,
    /// The satellite's egress is `work`.
    pub work: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VoiceSummary {
    pub v: u32,
    pub profile: String,
    pub as_of_ms: i64,
    pub now: Group<Item>,
    pub waiting: Group<Item>,
    pub decisions: Group<Item>,
    /// `null` when the primary runs no push engine.
    pub badge: Option<u32>,
    /// `false` exactly when `badge` is `null`: with no push engine the needs-me
    /// groups are partial (the primary's own decisions and a satellite's are
    /// not in the view), so an app must not say nothing needs the user.
    pub complete: bool,
    /// The primary's latest `mother list` worked and every job in it was read.
    /// When false `mother`'s counts are unknown or old, not zero.
    #[serde(default)]
    pub jobs_current: bool,
    /// [`VoiceWaiting::reviews_current`]; false with no push engine.
    #[serde(default)]
    pub reviews_current: bool,
    pub not_in_badge: NotInBadge,
    pub mother: MotherSummary,
    pub activity: Activity,
    pub stale_hosts: Vec<StaleHost>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group<T> {
    /// The true count, whatever the cap kept in `items`.
    pub count: usize,
    pub items: Vec<T>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    Approval,
    SessionProblem,
    MotherJob,
    Review,
    Decision,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub kind: ItemKind,
    /// A code, never text.
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub work: bool,
    /// An `AgentClass` code (`mother`, `perri`, `claudia`, `other`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approvals: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotInBadge {
    pub problems: usize,
    pub private: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MotherSummary {
    pub running: usize,
    pub queued: usize,
    pub held: Group<Job>,
    pub failed_today: Group<Job>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub host: String,
    pub work: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub sessions_working: usize,
    pub mother_running: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StaleHost {
    pub host: String,
    pub work: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_ms: Option<i64>,
}

/// Build the summary. `view` is every frame the device's own paired session
/// wrote (only [`VOICE_VIEW_FRAMES`] are read); `waiting` is the device's
/// waiting list when the primary runs a push engine, else `None`;
/// `local_host` labels the primary's own items; `day_start_ms` is the phone's
/// local midnight (`None` or negative: `now` minus 24 h; a future value is capped at `now`).
pub fn build(
    view: &[Value],
    waiting: Option<VoiceWaiting>,
    registry_satellites: &[RegistrySatellite],
    local_host: &str,
    day_start_ms: Option<i64>,
    now: DateTime<Utc>,
) -> VoiceSummary {
    build_with(
        view,
        waiting,
        registry_satellites,
        local_host,
        day_start_ms,
        now,
        RepoRule::default(),
    )
}

/// [`build`] with the repository-name rule the daemon's config gives: a focus
/// name carries its repository only when `repos` allows it.
pub fn build_with(
    view: &[Value],
    waiting: Option<VoiceWaiting>,
    registry_satellites: &[RegistrySatellite],
    local_host: &str,
    day_start_ms: Option<i64>,
    now: DateTime<Utc>,
    repos: RepoRule,
) -> VoiceSummary {
    let mut world = World::read(view, local_host);
    world.repos = repos;
    let day_start = day_start_ms.filter(|ms| *ms >= 0).map_or_else(
        || (now - Duration::hours(24)).timestamp_millis(),
        // A midnight in the future must not empty `failed_today`.
        |ms| ms.min(now.timestamp_millis()),
    );

    let badge = waiting.as_ref().map(|w| w.badge);
    let reviews_current = waiting.as_ref().is_some_and(|w| w.reviews_current);
    let (waiting_items, private_approvals) = match waiting {
        Some(w) => (w.items, w.withheld_sensitive_approvals),
        None => (world.fallback_items(), 0),
    };

    let mut items: Vec<Item> = waiting_items.iter().map(|w| world.item_of(w)).collect();
    let problems = world.problem_items();
    let not_in_badge = NotInBadge {
        problems: problems.len(),
        private: private_approvals,
    };
    items.extend(problems);
    items.extend((0..private_approvals).map(|_| private_item(ItemKind::Approval, "approval")));

    let mut groups: [Vec<Item>; 3] = Default::default();
    for item in items {
        groups[group_of(item.kind) as usize].push(item);
    }
    for g in &mut groups {
        // Longest-waiting first; an item with no start last (the sort is stable).
        g.sort_by_key(|i| i.since_ms.unwrap_or(i64::MAX));
    }
    let [red, amber, purple] = groups;
    let mut room = MAX_ITEMS;
    let [now_g, waiting_g, decisions_g] = [red, amber, purple].map(|g| {
        let count = g.len();
        let kept: Vec<Item> = g.into_iter().take(room).collect();
        room -= kept.len();
        Group { count, items: kept }
    });

    let mother = world.mother(day_start);
    VoiceSummary {
        v: 1,
        profile: "voice".to_string(),
        as_of_ms: now.timestamp_millis().max(0),
        now: now_g,
        waiting: waiting_g,
        decisions: decisions_g,
        badge,
        complete: badge.is_some(),
        // Not in a view: the route, which holds the job feed, sets it.
        jobs_current: false,
        reviews_current,
        not_in_badge,
        activity: Activity {
            sessions_working: world.sessions_working(),
            mother_running: mother.running,
        },
        mother,
        stale_hosts: world.stale_hosts(registry_satellites),
    }
}

// ── the three groups ──────────────────────────────────────────────────────────

/// The Mac's colours, in spoken order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Colour {
    Red,
    Amber,
    Purple,
}

/// The one place an item is given its colour: an open decision is purple,
/// never red. (The Apple TV wall maps an open decision to *waiting* instead,
/// TV D5, matching the Mac; the two settled decisions differ on purpose, see
/// `glance` and `docs/device-tv.md` T6. This mapping stays.)
fn group_of(kind: ItemKind) -> Colour {
    match kind {
        ItemKind::Approval | ItemKind::SessionProblem => Colour::Red,
        ItemKind::MotherJob | ItemKind::Review => Colour::Amber,
        ItemKind::Decision => Colour::Purple,
    }
}

fn private_item(kind: ItemKind, reason: &str) -> Item {
    Item {
        kind,
        reason: reason.to_string(),
        host: None,
        work: false,
        agent: None,
        name: None,
        private: Some(true),
        approvals: None,
        since_ms: None,
    }
}

/// The `AgentClass` code a voice answer may carry. Fred and Teri are never one:
/// their items are private.
fn agent_code(class: AgentClass) -> &'static str {
    match class {
        AgentClass::Mother => "mother",
        AgentClass::Perri => "perri",
        AgentClass::Claudia => "claudia",
        AgentClass::Fred | AgentClass::Teri | AgentClass::Other => "other",
    }
}

/// The one place that decides whether text may be spoken as a name: only for
/// a personal host, and only once it is disclosable (redacted, one line,
/// bounded).
fn spoken(work: bool, text: &str) -> Option<String> {
    if work {
        return None;
    }
    disclosable_text(text, NAME_MAX_CHARS)
}

fn ms(t: DateTime<Utc>) -> i64 {
    t.timestamp_millis()
}

// ── the device's view ─────────────────────────────────────────────────────────

/// What a view says, reduced to the fields the summary names.
struct World {
    local_host: String,
    /// Which repository names a focus name may carry.
    repos: RepoRule,
    /// Connected hosts and whether each is a work host.
    hosts: BTreeMap<String, bool>,
    /// Jobs by host label (the latest frame of each host wins).
    jobs: BTreeMap<String, Vec<MotherJob>>,
    sessions: BTreeMap<String, Vec<SessionInfo>>,
    focuses: BTreeMap<String, Vec<FocusMeta>>,
    /// Held approvals, `(host, tag, count, agent)`: the no-push-engine path.
    approvals: BTreeMap<(String, String), (u32, Option<AgentClass>)>,
    /// Open decisions of a satellite, `(host, request_id)` -> agent.
    decisions: BTreeMap<(String, String), Option<AgentClass>>,
}

impl World {
    fn read(view: &[Value], local_host: &str) -> Self {
        let mut w = World {
            local_host: host_label(local_host).to_string(),
            repos: RepoRule::default(),
            hosts: BTreeMap::new(),
            jobs: BTreeMap::new(),
            sessions: BTreeMap::new(),
            focuses: BTreeMap::new(),
            approvals: BTreeMap::new(),
            decisions: BTreeMap::new(),
        };
        // Hosts first: every other frame's work flag reads them.
        for frame in view.iter().rev() {
            if frame_type(frame) == Some("hosts") {
                // Two hosts that fall to one label (a name not in the allowed
                // shape) cannot be told apart: the label is then work, so
                // nothing about either is named or attributed. A satellite
                // named like the primary is refused at admission.
                for h in list::<Value>(frame, "hosts") {
                    let Some(name) = h.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let work = h.get("egress").and_then(Value::as_str) != Some("personal");
                    w.hosts
                        .entry(host_label(name).to_string())
                        .and_modify(|seen| *seen = true)
                        .or_insert(work);
                }
                break;
            }
        }
        for frame in view {
            let host = w.host_of(frame);
            match frame_type(frame) {
                Some("mother_jobs") => {
                    w.jobs.insert(host, list(frame, "jobs"));
                }
                Some("session_list_resp") => {
                    w.sessions.insert(host, list(frame, "sessions"));
                }
                Some("focus_list_resp" | "focus_registry_updated") => {
                    w.focuses.insert(host, list(frame, "focuses"));
                }
                Some("approval_pending") if has_remote_host(frame) => {
                    let tag = str_of(frame, "tag").unwrap_or_default().to_string();
                    let count = frame.get("count").and_then(Value::as_u64).unwrap_or(0) as u32;
                    if count == 0 {
                        w.approvals.remove(&(host, tag));
                    } else {
                        let agent = agent_of(frame);
                        w.approvals.insert((host, tag), (count, agent));
                    }
                }
                Some("decision_request") if has_remote_host(frame) => {
                    let id = str_of(frame, "request_id").unwrap_or_default().to_string();
                    w.decisions.insert((host, id), agent_of(frame));
                }
                Some("decision_resolved") if has_remote_host(frame) => {
                    let id = str_of(frame, "request_id").unwrap_or_default().to_string();
                    w.decisions.remove(&(host, id));
                }
                _ => {}
            }
        }
        w
    }

    /// The label of the host a frame came from; the primary's own has none.
    fn host_of(&self, frame: &Value) -> String {
        match str_of(frame, "host").filter(|h| !h.is_empty()) {
            Some(h) => host_label(h).to_string(),
            None => self.local_host.clone(),
        }
    }

    /// Does `host` egress as work? The primary is personal; a host the view
    /// does not list (away) is treated as work: nothing named or attributed.
    fn is_work(&self, host: &str) -> bool {
        if host == self.local_host {
            return false;
        }
        self.hosts.get(host).copied().unwrap_or(true)
    }

    fn focus(&self, host: &str, tag: &str) -> Option<&FocusMeta> {
        self.focuses.get(host)?.iter().find(|f| f.tag == tag)
    }

    /// The spoken name of the focus `tag` on a personal `host`: its label when
    /// disclosable, else `<Agent> in <Repo>`.
    fn focus_name(&self, host: &str, tag: &str, agent: Option<AgentClass>) -> Option<String> {
        if self.is_work(host) {
            return None;
        }
        // A focus the view does not list is not one the device may see by name.
        let focus = self.focus(host, tag)?;
        // The label follows the repo name's rule: withheld with it.
        if self.repos.shown(focus).is_some() {
            if let Some(name) = focus.label.as_deref().and_then(|l| spoken(false, l)) {
                return Some(name);
            }
        }
        let class = agent.unwrap_or_else(|| AgentClass::from_agent_name(&focus.agent_name));
        let who = agent_name(class);
        let repo = self.repos.shown(focus).and_then(|r| spoken(false, r));
        Some(match repo {
            Some(repo) => format!("{who} in {repo}"),
            None => who.to_string(),
        })
    }

    fn job_name(&self, host: &str, job: &MotherJob) -> Option<String> {
        if !self.repos.job_shown(job) {
            return None;
        }
        spoken(self.is_work(host), &job.title)
    }

    /// The needs-me items of a view alone: no push engine to ask. Reviews are
    /// not in a view, so they are absent.
    fn fallback_items(&self) -> Vec<VoiceWaitingItem> {
        let mut out = Vec::new();
        for (host, jobs) in &self.jobs {
            out.extend(mother_items(host, jobs).iter().map(VoiceWaitingItem::of));
        }
        for ((host, tag), (count, agent)) in &self.approvals {
            out.push(VoiceWaitingItem {
                kind: PushKind::Approval,
                host: host.clone(),
                agent: *agent,
                since: None,
                approvals: *count,
                reason: None,
                join: Some(tag.clone()),
                sensitive: false,
            });
        }
        for ((host, _), agent) in &self.decisions {
            out.push(VoiceWaitingItem {
                kind: PushKind::Decision,
                host: host.clone(),
                agent: *agent,
                since: None,
                approvals: 0,
                reason: None,
                join: None,
                sensitive: false,
            });
        }
        out
    }

    /// One waiting item as a spoken one.
    fn item_of(&self, w: &VoiceWaitingItem) -> Item {
        let host = host_label(&w.host).to_string();
        let work = self.is_work(&host);
        let since_ms = w.since.map(ms);
        let (kind, reason) = match w.kind {
            PushKind::Approval => (ItemKind::Approval, "approval"),
            PushKind::Decision => (ItemKind::Decision, "decision"),
            PushKind::Review => (ItemKind::Review, "review"),
            PushKind::Mother => (ItemKind::MotherJob, w.reason.unwrap_or("needs_you")),
        };
        // An asking agent that is Fred or Teri, or a sensitive focus or job,
        // makes the item private.
        if (w.sensitive || w.agent.is_some_and(glance::is_sensitive_agent)) && !work {
            let mut item = private_item(kind, reason);
            item.since_ms = since_ms;
            return item;
        }
        let personal_agent = || w.agent.filter(|_| !work).map(|a| agent_code(a).to_string());
        let name = match (kind, &w.join) {
            (ItemKind::Approval, Some(tag)) => self.focus_name(&host, tag, w.agent),
            (ItemKind::MotherJob, Some(id)) => self
                .jobs
                .get(&host)
                .and_then(|jobs| jobs.iter().find(|j| &j.id == id))
                .and_then(|j| self.job_name(&host, j)),
            // A decision is spoken by agent and host, a review as a pull request.
            _ => None,
        };
        Item {
            kind,
            reason: reason.to_string(),
            host: Some(host),
            work,
            agent: match kind {
                ItemKind::Approval | ItemKind::Decision => personal_agent(),
                _ => None,
            },
            name,
            private: None,
            approvals: (kind == ItemKind::Approval && w.approvals > 0).then_some(w.approvals),
            since_ms,
        }
    }

    /// Sessions with a problem: red on the Mac, never a notification item.
    fn problem_items(&self) -> Vec<Item> {
        let mut out = Vec::new();
        for (host, sessions) in &self.sessions {
            let work = self.is_work(host);
            for s in sessions {
                let Some(reason) = problem_reason(s) else {
                    continue;
                };
                let class = AgentClass::from_agent_name(&s.agent_name);
                if glance::is_sensitive_agent(class) {
                    out.push(private_item(ItemKind::SessionProblem, reason));
                    continue;
                }
                out.push(Item {
                    kind: ItemKind::SessionProblem,
                    reason: reason.to_string(),
                    host: Some(host.clone()),
                    work,
                    agent: None,
                    name: self.focus_name(host, &s.tag, Some(class)),
                    private: None,
                    approvals: None,
                    since_ms: None,
                });
            }
        }
        out
    }

    fn sessions_working(&self) -> usize {
        self.sessions
            .values()
            .flatten()
            .filter(|s| glance::is_mid_turn(s))
            .count()
    }

    fn mother(&self, day_start: i64) -> MotherSummary {
        let (mut running, mut queued) = (0, 0);
        let mut held: Vec<Job> = Vec::new();
        let mut failed: Vec<Job> = Vec::new();
        for (host, jobs) in &self.jobs {
            let work = self.is_work(host);
            for j in jobs {
                match j.state.as_str() {
                    "running" => running += 1,
                    "queued" | "ready" => queued += 1,
                    _ => {}
                }
                let job = |since: Option<DateTime<Utc>>| Job {
                    host: host.clone(),
                    work,
                    name: self.job_name(host, j),
                    reason: mother_reason_code(j).to_string(),
                    since_ms: since.map(ms),
                };
                match glance::job_class(j, day_start) {
                    JobClass::Waiting => held.push(job(j.paused_at)),
                    JobClass::Failed => failed.push(job(j.finished_at)),
                    JobClass::Running | JobClass::Other => {}
                }
            }
        }
        held.sort_by_key(|j| j.since_ms.unwrap_or(i64::MAX));
        failed.sort_by_key(|j| j.since_ms.unwrap_or(i64::MAX));
        MotherSummary {
            running,
            queued,
            held: Group {
                count: held.len(),
                items: held,
            },
            failed_today: Group {
                count: failed.len(),
                items: failed,
            },
        }
    }

    fn stale_hosts(&self, satellites: &[RegistrySatellite]) -> Vec<StaleHost> {
        let connected: BTreeSet<&str> = self.hosts.keys().map(String::as_str).collect();
        satellites
            .iter()
            .filter(|s| !connected.contains(host_label(&s.host)))
            .map(|s| StaleHost {
                host: host_label(&s.host).to_string(),
                work: s.work,
                last_seen_ms: s.last_seen.map(ms),
            })
            .collect()
    }
}

/// Why a session is red, if it is: the one rule is `glance::problem_of`.
fn problem_reason(s: &SessionInfo) -> Option<&'static str> {
    glance::problem_of(s).map(|p| match p {
        Problem::Crashed => "crashed",
        Problem::Errored | Problem::Held | Problem::NoReply | Problem::Stopped => "problem",
    })
}

fn frame_type(frame: &Value) -> Option<&str> {
    let kind = frame.get("type")?.as_str()?;
    VOICE_VIEW_FRAMES.contains(&kind).then_some(kind)
}

fn has_remote_host(frame: &Value) -> bool {
    str_of(frame, "host").is_some_and(|h| !h.is_empty())
}

fn agent_of(frame: &Value) -> Option<AgentClass> {
    serde_json::from_value(frame.get("agent_class")?.clone()).ok()
}

// ── tests ─────────────────────────────────────────────────────────────────────
//
// `build` from outside: canned views (the frames a device's paired session
// writes) and canned waiting lists in, the spoken summary out. Written from the
// wire contract (`docs/device-voice.md`), not from the builder's code.

#[cfg(test)]
mod tests;
