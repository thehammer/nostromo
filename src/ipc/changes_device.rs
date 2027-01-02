//! Each Mac's open pull requests, for paired iPhones and iPads, read only
//! (`docs/authored-prs.md`, "On a phone or iPad").
//!
//! This is the only place a device's row is built. [`project`] takes the
//! engine's rows and builds a new type field by field: nothing is serialised
//! and then deleted, so a field added to [`AuthoredPr`] reaches no phone until
//! someone names it here. Nothing in this file can act on a PR.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch, Notify};
use tokio::time::Instant;

use crate::data::authored_prs::exclude::ExcludedOrgs;
use crate::data::authored_prs::links::{key_string, AckBy, AuthoredPrStore};
use crate::data::authored_prs::snapshot::{
    valid_repo, Acknowledged, AuthoredPr, AuthoredPrsSnapshot, Candidate, Checks, ChecksState,
    Group, Lifecycle, MergeVia, Owner, OwnerKind, PerriRow, QueueRow, Review, TokenState, Via,
    MAX_CANDIDATES, MAX_LOGINS, MAX_NAME, MAX_TITLE,
};
use crate::data::authored_prs::verdicts::plain_text;
use crate::data::authored_prs::{AuthoredPrsHandle, DemandBoard, DeviceStatus};

use super::chat_safe::redact_text;
use super::device_hub::DeviceHub;
use super::device_read::{device_read_decision, ReadHost};
use super::peer::SensitiveTags;
use super::protocol::{FocusMeta, ServerMsg};
use super::uplink::{publish_frame_len, PhiScope};
use super::uplink_jobs_cap::PRIMARY_PUBLISH_CAP;

/// A device's look is a lease: repeated every 60 s, lapsed after this.
pub const LEASE_TTL: Duration = Duration::from_secs(90);

/// The largest frame published, as it travels on the uplink. A satellite
/// measures before its host name is stamped on, so this leaves room under the
/// primary's limit.
const MAX_FRAME_BYTES: usize = PRIMARY_PUBLISH_CAP - 1024;
/// Frames are published at most this often.
const PUBLISH_EVERY: Duration = Duration::from_secs(1);
/// And sent again, changed or not, this often.
const REFRESH_EVERY: Duration = Duration::from_secs(300);
/// `changes_watch` from one device: this many at once, then one per
/// [`WATCH_EVERY`]. `visible: false` is never limited.
const WATCH_BURST: f64 = 10.0;
const WATCH_EVERY: Duration = Duration::from_secs(2);

// ── the row ──────────────────────────────────────────────────────────────────

/// Where a projection's judgements come from.
pub struct ProjectionRules<'a> {
    /// Is this repository protected (after this Mac's exemptions)? `None` when
    /// it cannot be decided, which withholds the row.
    pub protected: &'a dyn Fn(&str) -> Option<bool>,
    /// Owners that are neither listed nor counted.
    pub excluded: &'a ExcludedOrgs,
    /// May a paired device read the session with this focus tag?
    pub may_read: &'a dyn Fn(&str) -> bool,
    /// The focus tag that marked this PR's comments handled, if one did.
    pub acked_by: &'a dyn Fn(&str, u64) -> Option<String>,
}

pub struct Projection {
    pub rows: Vec<ChangesRow>,
    pub withheld_count: u32,
}

/// One PR as a device sees it: an allow-list, with the same JSON keys as
/// [`AuthoredPr`] so the Mac's presentation code reads it unchanged.
///
/// Deliberately absent, and to stay absent:
/// - `told`, `pill`: whether a session was told is about acting, not reading.
/// - `checks.failing_names`: names come from the repository's build setup and
///   can say what the change touches.
/// - `base_ref`: a branch name is free text the presentation does not need for
///   group, order, badge or merge reason.
/// - `owner.job_id` and candidates' `job_id`, paths and the evidence for a
///   branch's owner: nothing a phone can open.
/// - The snapshot's token or account details, relay org, hidden or excluded
///   organisation names and usage counts: facts about this Mac's setup.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChangesRow {
    pub repo: String,
    pub number: u64,
    /// Rebuilt from `repo` and `number`, never copied.
    pub url: String,
    pub title: String,
    pub draft: bool,
    pub updated_at: DateTime<Utc>,
    pub group: Group,
    pub lifecycle: Lifecycle,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub details_unavailable: bool,
    pub checks: ChangesChecks,
    pub review: Review,
    pub new_comments: u32,
    pub unresolved_threads: u32,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub threads_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledged: Option<Acknowledged>,
    pub owner: ChangesOwner,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head_sha_short: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub perri: Option<PerriRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_via: Option<MergeVia>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<QueueRow>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub conflicts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflicts_checked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesChecks {
    pub state: ChecksState,
    pub passed: u32,
    pub failed: u32,
    pub pending: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangesOwnerKind {
    MotherJob,
    Linked,
    OnBranch,
    Ambiguous,
    Closed,
    Unknown,
    /// A session owns it, and this device may not be told which.
    Owned,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesCandidate {
    /// Empty, with `name`, when the device may not read the session.
    pub tag: String,
    pub name: String,
    pub via: Via,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesOwner {
    pub kind: ChangesOwnerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Via>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<ChangesCandidate>,
}

impl ChangesOwner {
    fn bare(kind: ChangesOwnerKind) -> Self {
        ChangesOwner {
            kind,
            tag: None,
            name: None,
            via: None,
            candidates: Vec::new(),
        }
    }
}

/// Free text as a device is sent it: plain, secrets redacted, then capped.
fn free_text(s: &str, max: usize) -> String {
    // Plain first, so a secret split by invisible characters is still matched.
    plain_text(&redact_text(&plain_text(s, usize::MAX)), max)
}

/// The rows a device may see, in the engine's order.
pub fn project(prs: &[AuthoredPr], rules: &ProjectionRules<'_>) -> Projection {
    let mut rows = Vec::new();
    let mut withheld_count = 0;
    for pr in prs {
        if rules.excluded.covers_repo(&pr.repo) {
            continue;
        }
        if !valid_repo(&pr.repo) || (rules.protected)(&pr.repo) != Some(false) {
            withheld_count += 1;
            continue;
        }
        rows.push(row(pr, rules));
    }
    Projection {
        rows,
        withheld_count,
    }
}

fn row(pr: &AuthoredPr, rules: &ProjectionRules<'_>) -> ChangesRow {
    // No `..`: a new field does not compile until it is sent or withheld here.
    let AuthoredPr {
        repo,
        number,
        url: _,
        title,
        draft,
        updated_at,
        group,
        lifecycle,
        ended_at,
        base_ref: _,
        details_unavailable,
        checks,
        review,
        new_comments,
        unresolved_threads,
        threads_truncated,
        acknowledged,
        owner,
        told: _,
        pill: _,
        head_sha_short,
        perri,
        merge_via,
        queue,
        conflicts,
        conflicts_checked_at,
        attention_key: _,
        base_name: _,
        ready: _,
    } = pr;
    let Checks {
        state,
        passed,
        failed,
        pending,
        failing_names: _,
    } = checks;
    ChangesRow {
        repo: repo.clone(),
        number: *number,
        url: format!("https://github.com/{repo}/pull/{number}"),
        title: free_text(title, MAX_TITLE),
        draft: *draft,
        updated_at: *updated_at,
        group: *group,
        lifecycle: *lifecycle,
        ended_at: *ended_at,
        details_unavailable: *details_unavailable,
        checks: ChangesChecks {
            state: *state,
            passed: *passed,
            failed: *failed,
            pending: *pending,
        },
        review: Review {
            state: review.state,
            logins: review
                .logins
                .iter()
                .take(MAX_LOGINS)
                .map(|l| free_text(l, MAX_NAME))
                .collect(),
        },
        new_comments: *new_comments,
        unresolved_threads: *unresolved_threads,
        threads_truncated: *threads_truncated,
        acknowledged: acknowledged.as_ref().map(|a| {
            let Acknowledged {
                by,
                name,
                at,
                hides_comments,
                hides_threads,
            } = a;
            let readable = *by == AckBy::Focus
                && (rules.acked_by)(repo, *number).is_some_and(|t| (rules.may_read)(&t));
            Acknowledged {
                by: *by,
                name: name
                    .as_deref()
                    .filter(|_| readable)
                    .map(|n| free_text(n, MAX_NAME)),
                at: *at,
                hides_comments: *hides_comments,
                hides_threads: *hides_threads,
            }
        }),
        owner: owner_row(owner, rules),
        head_sha_short: head_sha_short.clone(),
        perri: perri.as_ref().map(|p| perri_row(p, rules)),
        merge_via: *merge_via,
        queue: *queue,
        conflicts: *conflicts,
        conflicts_checked_at: *conflicts_checked_at,
    }
}

fn owner_row(owner: &Owner, rules: &ProjectionRules<'_>) -> ChangesOwner {
    let Owner {
        kind,
        tag,
        name,
        job_id: _,
        via,
        candidates,
    } = owner;
    let kind = match kind {
        OwnerKind::MotherJob => ChangesOwnerKind::MotherJob,
        OwnerKind::Linked => ChangesOwnerKind::Linked,
        OwnerKind::OnBranch => ChangesOwnerKind::OnBranch,
        OwnerKind::Ambiguous => ChangesOwnerKind::Ambiguous,
        OwnerKind::Closed => ChangesOwnerKind::Closed,
        OwnerKind::Unknown => return ChangesOwner::bare(ChangesOwnerKind::Unknown),
    };
    let candidates = candidates
        .iter()
        .take(MAX_CANDIDATES)
        .map(|c| {
            let Candidate {
                tag,
                name,
                via,
                job_id: _,
                closed,
            } = c;
            let readable = (rules.may_read)(tag);
            ChangesCandidate {
                tag: if readable { tag.clone() } else { String::new() },
                name: if readable {
                    free_text(name, MAX_NAME)
                } else {
                    String::new()
                },
                via: *via,
                closed: *closed,
            }
        })
        .collect();
    let readable = tag.as_deref().is_some_and(|t| (rules.may_read)(t));
    // Only an ambiguous owner names no single session.
    if kind != ChangesOwnerKind::Ambiguous && !readable {
        return ChangesOwner::bare(ChangesOwnerKind::Owned);
    }
    ChangesOwner {
        kind,
        tag: tag.clone().filter(|_| readable),
        name: name
            .as_deref()
            .filter(|_| readable)
            .map(|n| free_text(n, MAX_NAME)),
        via: *via,
        candidates,
    }
}

/// `by` is `<agent>:<tag>`; the tag of a session the device may not read is
/// replaced, and a `by` of any other shape is dropped.
fn perri_row(perri: &PerriRow, rules: &ProjectionRules<'_>) -> PerriRow {
    let PerriRow {
        verdict,
        at,
        by,
        for_current_head,
    } = perri;
    PerriRow {
        verdict: *verdict,
        at: *at,
        by: by
            .as_deref()
            .and_then(|b| b.split_once(':'))
            .map(|(agent, tag)| {
                let tag = if (rules.may_read)(tag) { tag } else { "hidden" };
                free_text(&format!("{agent}:{tag}"), MAX_NAME)
            }),
        for_current_head: *for_current_head,
    }
}

// ── the frame ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangesGate {
    Open,
    /// A work Mac: the frame says this and nothing else.
    StaysOnHost,
    /// The PR list is turned off on this Mac.
    Off,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangesPollState {
    Ok,
    RateLimited,
    Failing,
    NeverChecked,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesPoll {
    pub state: ChangesPollState,
    /// When the limit ends; only with `rate_limited`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangesToken {
    Ok,
    Missing,
    #[serde(other)]
    Unknown,
}

/// A frame holding a host and a gate and nothing else: all a work Mac ever
/// says, and all an off one needs to.
pub fn gate_only(host: Option<String>, local: bool, gate: ChangesGate) -> ServerMsg {
    ServerMsg::ChangesDeviceState {
        host,
        gate,
        rows: Vec::new(),
        withheld_count: None,
        truncated: false,
        checked_at: None,
        poll: None,
        token: None,
        updated_at: None,
        local,
    }
}

fn poll_of(snapshot: Option<&AuthoredPrsSnapshot>, status: &DeviceStatus) -> ChangesPoll {
    let state = if status.limited_until.is_some() {
        ChangesPollState::RateLimited
    } else if status.failing {
        ChangesPollState::Failing
    } else if snapshot.is_none_or(|s| s.poll.checked_at.is_none()) {
        ChangesPollState::NeverChecked
    } else {
        ChangesPollState::Ok
    };
    ChangesPoll {
        state,
        until: status.limited_until,
    }
}

/// The open frame, within the frame limit: rows are dropped from the end.
fn open_frame(
    host: Option<String>,
    local: bool,
    snapshot: Option<&AuthoredPrsSnapshot>,
    status: &DeviceStatus,
    rules: &ProjectionRules<'_>,
    now: DateTime<Utc>,
) -> ServerMsg {
    let projected = project(snapshot.map_or(&[][..], |s| &s.prs), rules);
    let mut frame = ServerMsg::ChangesDeviceState {
        host,
        gate: ChangesGate::Open,
        rows: projected.rows,
        withheld_count: snapshot.map(|_| projected.withheld_count),
        truncated: snapshot.is_some_and(|s| s.total_open > s.shown),
        checked_at: snapshot.and_then(|s| s.poll.checked_at),
        poll: Some(poll_of(snapshot, status)),
        token: snapshot.map(|s| match s.token {
            TokenState::Connected => ChangesToken::Ok,
            TokenState::Missing | TokenState::Rejected => ChangesToken::Missing,
        }),
        updated_at: Some(now),
        local,
    };
    while publish_frame_len(&frame) > MAX_FRAME_BYTES {
        let ServerMsg::ChangesDeviceState {
            rows, truncated, ..
        } = &mut frame
        else {
            break;
        };
        if rows.pop().is_none() {
            break;
        }
        *truncated = true;
    }
    frame
}

/// `frame` as compared for "did anything change": never its own time, and not
/// the check time either while no device is looking.
fn comparable(frame: &ServerMsg, watched: bool) -> Vec<u8> {
    let mut frame = frame.clone();
    if let ServerMsg::ChangesDeviceState {
        updated_at,
        checked_at,
        ..
    } = &mut frame
    {
        *updated_at = None;
        if !watched {
            *checked_at = None;
        }
    }
    serde_json::to_vec(&frame).unwrap_or_default()
}

// ── the publisher ────────────────────────────────────────────────────────────

/// What the publisher reads from this Mac's engine.
#[derive(Clone)]
pub struct ChangesSource {
    board: Arc<DemandBoard>,
    snapshot: watch::Receiver<Option<AuthoredPrsSnapshot>>,
    status: watch::Receiver<DeviceStatus>,
    store: Arc<AuthoredPrStore>,
    exclude: ExcludedOrgs,
}

impl ChangesSource {
    pub fn of(handle: &AuthoredPrsHandle) -> Self {
        ChangesSource {
            board: Arc::clone(&handle.demand),
            snapshot: handle.snapshot.clone(),
            status: handle.device_status.clone(),
            store: Arc::clone(&handle.store),
            exclude: handle.exclude.clone(),
        }
    }
}

/// Where this daemon's PR list stands.
#[derive(Clone, Default)]
pub(crate) enum SourceState {
    /// Not started yet: nothing is published.
    #[default]
    Pending,
    /// Turned off in the config.
    Off,
    On(ChangesSource),
}

impl SourceState {
    pub(crate) fn of(source: Option<ChangesSource>) -> Self {
        source.map_or(SourceState::Off, SourceState::On)
    }

    pub(crate) fn board(&self) -> Option<&Arc<DemandBoard>> {
        match self {
            SourceState::On(s) => Some(&s.board),
            _ => None,
        }
    }
}

/// Publishes this Mac's frame whenever it changes (at most once a second), and
/// every [`REFRESH_EVERY`] whether or not it changed.
pub(crate) struct Publisher {
    pub source: watch::Receiver<SourceState>,
    /// Is any device looking at this daemon?
    pub live: watch::Receiver<bool>,
    pub tags: SensitiveTags,
    pub phi_repos: Vec<String>,
    /// A satellite's `[uplink] share_transcripts`; `None` on the primary. An
    /// owner is named only to a device that could read that session.
    pub share_transcripts: Option<bool>,
    /// `[uplink] publish_topics` leaves `authored_prs` out: the list is not
    /// published from this Mac (`gate: off`).
    pub narrowed: bool,
    pub focuses: Box<dyn Fn() -> Vec<FocusMeta> + Send + Sync>,
    /// A work Mac: only the gate is ever published.
    pub work: bool,
    /// The primary's name for itself; `None` on a satellite (the uplink
    /// stamps it).
    pub host: Option<String>,
    pub local: bool,
    pub tx: broadcast::Sender<ServerMsg>,
    /// Bumped when the retained frames were dropped and must be sent again.
    pub republish: Option<watch::Receiver<u64>>,
}

impl Publisher {
    fn frame(&self, state: &SourceState) -> Option<ServerMsg> {
        let host = self.host.clone();
        let source = match state {
            SourceState::Pending => return None,
            _ if self.work => {
                return Some(gate_only(host, self.local, ChangesGate::StaysOnHost));
            }
            SourceState::On(source) if !self.narrowed => source,
            _ => return Some(gate_only(host, self.local, ChangesGate::Off)),
        };
        let phi_repos = self.phi_repos.clone();
        let mut phi = PhiScope::new(phi_repos);
        phi.refresh(&(self.focuses)());
        let tags = self.tags.for_devices();
        let read_host = match self.share_transcripts {
            Some(share_transcripts) => ReadHost::Satellite {
                phi: &phi,
                share_transcripts,
            },
            None => ReadHost::Primary,
        };
        let agent_of = |tag: &str| phi.agent_of(tag);
        let protected = |repo: &str| Some(phi.path_is_phi(repo));
        // The registry must know the session and hold it unprotected (on the
        // primary too), and a device must be able to read it.
        let may_read = |tag: &str| {
            phi.is_known(tag)
                && !phi.tag_is_phi(tag)
                && device_read_decision(&tags, read_host, &agent_of, tag).is_ok()
        };
        let snapshot = source.snapshot.borrow().clone();
        let status = source.status.borrow().clone();
        // The store may already hold a newer acknowledgement than the snapshot
        // shows: its tag says nothing about the name in the snapshot.
        let acked_by = |repo: &str, number: u64| {
            let shown = snapshot
                .as_ref()?
                .prs
                .iter()
                .find(|p| p.repo == repo && p.number == number)?
                .acknowledged
                .as_ref()?
                .at;
            let entry = source.store.get(&key_string(repo, number))?;
            entry.ack().filter(|a| a.at == shown)?.tag.clone()
        };
        Some(open_frame(
            host,
            self.local,
            snapshot.as_ref(),
            &status,
            &ProjectionRules {
                protected: &protected,
                excluded: &source.exclude,
                may_read: &may_read,
                acked_by: &acked_by,
            },
            Utc::now(),
        ))
    }

    pub(crate) async fn run(mut self) {
        let mut tags = Some(self.tags.subscribe_changes());
        let mut events = self.tx.subscribe();
        let mut engine = None;
        let mut last: Option<Vec<u8>> = None;
        let mut resend = false;
        // Moves only when a frame goes out, so unrelated wake-ups cannot put
        // the periodic resend off for ever.
        let mut resend_at = Instant::now() + REFRESH_EVERY;
        loop {
            if engine.is_none() {
                engine = match &*self.source.borrow_and_update() {
                    SourceState::On(s) => Some((s.snapshot.clone(), s.status.clone())),
                    _ => None,
                };
            }
            if let Some((snapshot, status)) = &mut engine {
                snapshot.borrow_and_update();
                status.borrow_and_update();
            }
            let watched = *self.live.borrow_and_update();
            let state = self.source.borrow().clone();
            if let Some(frame) = self.frame(&state) {
                let bare = comparable(&frame, watched);
                if resend || last.as_ref() != Some(&bare) {
                    last = Some(bare);
                    let _ = self.tx.send(frame);
                    resend_at = Instant::now() + REFRESH_EVERY;
                }
            }
            resend = false;
            let (snapshot, status) = match &mut engine {
                Some((a, b)) => (Some(a), Some(b)),
                None => (None, None),
            };
            tokio::select! {
                r = self.source.changed() => match r {
                    // Read the engine's channels again from the new source.
                    Ok(()) => engine = None,
                    Err(_) => return,
                },
                r = self.live.changed() => if r.is_err() { return },
                Some(r) = async { Some(snapshot?.changed().await) } => if r.is_err() { return },
                Some(r) = async { Some(status?.changed().await) } => if r.is_err() { return },
                Some(r) = async { Some(tags.as_mut()?.changed().await) } => if r.is_err() { tags = None },
                Some(r) = async { Some(self.republish.as_mut()?.changed().await) } => {
                    match r {
                        Ok(()) => resend = true,
                        Err(_) => self.republish = None,
                    }
                }
                () = focuses_changed(&mut events) => {}
                () = tokio::time::sleep_until(resend_at) => {
                    resend = true;
                    resend_at = Instant::now() + REFRESH_EVERY;
                }
            }
            tokio::time::sleep(PUBLISH_EVERY).await;
        }
    }
}

/// Resolves when the focus registry changes (or may have, having lagged).
async fn focuses_changed(events: &mut broadcast::Receiver<ServerMsg>) {
    loop {
        match events.recv().await {
            Ok(ServerMsg::FocusRegistryUpdated { .. } | ServerMsg::FocusCreated { .. }) => return,
            Ok(_) => {}
            Err(broadcast::error::RecvError::Lagged(_)) => return,
            Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
        }
    }
}

// ── this daemon's part ───────────────────────────────────────────────────────

/// The holder a satellite keeps the primary's routed lease under.
pub(crate) const UPLINK_HOLDER: &str = "uplink";

#[derive(Default)]
struct CellState {
    source: watch::Sender<SourceState>,
    /// This primary is a work Mac: a device's look asks its engine nothing.
    primary_work: AtomicBool,
    /// Set on a primary: where looks are forwarded to satellites.
    hub: OnceLock<Weak<DeviceHub>>,
}

impl CellState {
    fn board(&self) -> Option<Arc<DemandBoard>> {
        if self.primary_work.load(Ordering::Relaxed) {
            return None;
        }
        self.source.borrow().board().cloned()
    }
}

impl DemandSink for CellState {
    fn demand(&self, live: bool, look: bool) {
        if let Some(board) = self.board() {
            board.demand(live, look);
        }
        if let Some(hub) = self.hub.get().and_then(Weak::upgrade) {
            hub.router().changes_watch(live, look);
        }
    }
}

/// One daemon's side of Changes: the engine it publishes, and who is looking.
#[derive(Default)]
pub(crate) struct ChangesCell {
    state: Arc<CellState>,
    watch: OnceLock<Arc<ChangesWatch>>,
}

impl ChangesCell {
    /// A primary's looks are also forwarded to its personal satellites.
    pub(crate) fn set_hub(&self, hub: &Arc<DeviceHub>) {
        let _ = self.state.hub.set(Arc::downgrade(hub));
    }

    /// The engine has started (`None`: the PR list is turned off).
    pub(crate) fn configure(&self, source: Option<ChangesSource>, primary_work: bool) {
        self.state
            .primary_work
            .store(primary_work, Ordering::Relaxed);
        self.state.source.send_replace(SourceState::of(source));
        // A device that was already looking.
        if let Some(watch) = self.watch.get() {
            watch.reannounce();
        }
    }

    /// The leases. Must first be called inside a runtime.
    pub(crate) fn leases(&self) -> &Arc<ChangesWatch> {
        self.watch
            .get_or_init(|| ChangesWatch::new(Arc::clone(&self.state) as Arc<dyn DemandSink>))
    }

    /// End a connection's lease, if it ever held one.
    pub(crate) fn drop_holder(&self, holder: &str) {
        if let Some(watch) = self.watch.get() {
            watch.drop_holder(holder);
        }
    }

    pub(crate) fn drop_device(&self, device_id: &str) {
        if let Some(watch) = self.watch.get() {
            watch.drop_device(device_id);
        }
    }

    pub(crate) fn subscribe_source(&self) -> watch::Receiver<SourceState> {
        self.state.source.subscribe()
    }
}

// ── who is looking ───────────────────────────────────────────────────────────

/// Who is looking. Leases are per holder (a connection); every accepted change,
/// and every lapse, is passed to the [`DemandSink`].
pub trait DemandSink: Send + Sync {
    /// `live`: at least one lease is held. `look`: a lease just began, or the
    /// device asked for a refresh.
    fn demand(&self, live: bool, look: bool);
}

impl DemandSink for DemandBoard {
    fn demand(&self, live: bool, look: bool) {
        self.set_device(live);
        if look {
            self.look();
        }
    }
}

struct Lease {
    device_id: Option<String>,
    until: Instant,
}

/// One device's allowance of `changes_watch`.
struct Allowance {
    tokens: f64,
    at: Instant,
}

impl Allowance {
    fn take(&mut self, now: Instant) -> bool {
        let earned =
            now.saturating_duration_since(self.at).as_secs_f64() / WATCH_EVERY.as_secs_f64();
        self.tokens = (self.tokens + earned).min(WATCH_BURST);
        self.at = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

#[derive(Default)]
struct Leases {
    held: HashMap<String, Lease>,
    allowances: HashMap<String, Allowance>,
}

pub struct ChangesWatch {
    sink: Arc<dyn DemandSink>,
    leases: Mutex<Leases>,
    live: watch::Sender<bool>,
    /// A lease was taken: the lapse timer has something to wait for.
    taken: Arc<Notify>,
}

impl ChangesWatch {
    /// Lapses are timed on tokio's clock. Must be called inside a runtime.
    pub fn new(sink: Arc<dyn DemandSink>) -> Arc<Self> {
        let taken = Arc::new(Notify::new());
        let watch = Arc::new(ChangesWatch {
            sink,
            leases: Mutex::default(),
            live: watch::channel(false).0,
            taken: Arc::clone(&taken),
        });
        tokio::spawn(lapse(Arc::downgrade(&watch), taken));
        watch
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Leases> {
        self.leases.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tell everyone where the leases stand. Called under the lock, so that two
    /// changes cannot be passed on out of order.
    fn announce(&self, leases: &Leases, look: bool) {
        let live = !leases.held.is_empty();
        self.live
            .send_if_modified(|cur| std::mem::replace(cur, live) != live);
        self.sink.demand(live, look);
    }

    /// Say again that devices are looking, to a sink that only now can act on
    /// it. Under the lock, so it cannot overtake a lease that is ending.
    fn reannounce(&self) {
        let leases = self.lock();
        if !leases.held.is_empty() {
            self.announce(&leases, true);
        }
    }

    /// `holder` (a connection) says it is, or is no longer, looking. A repeat
    /// within [`LEASE_TTL`] renews the lease.
    pub fn watch(&self, holder: &str, device_id: Option<&str>, visible: bool, refresh: bool) {
        if !visible {
            self.drop_holder(holder);
            return;
        }
        let now = Instant::now();
        let mut leases = self.lock();
        let allowance = leases
            .allowances
            .entry(device_id.unwrap_or(holder).to_owned())
            .or_insert(Allowance {
                tokens: WATCH_BURST,
                at: now,
            });
        if !allowance.take(now) {
            return;
        }
        let lease = Lease {
            device_id: device_id.map(str::to_owned),
            until: now + LEASE_TTL,
        };
        let began = leases
            .held
            .insert(holder.to_owned(), lease)
            .is_none_or(|old| old.until <= now);
        self.announce(&leases, began || refresh);
        drop(leases);
        self.taken.notify_one();
    }

    fn drop_where(&self, gone: impl Fn(&str, &Lease) -> bool) {
        let mut leases = self.lock();
        let before = leases.held.len();
        leases.held.retain(|holder, lease| !gone(holder, lease));
        if leases.held.len() != before {
            self.announce(&leases, false);
        }
    }

    /// The connection closed.
    pub fn drop_holder(&self, holder: &str) {
        self.drop_where(|h, _| h == holder);
    }

    /// The device was unpaired or revoked.
    pub fn drop_device(&self, device_id: &str) {
        self.drop_where(|_, l| l.device_id.as_deref() == Some(device_id));
    }

    pub fn live(&self) -> bool {
        !self.lock().held.is_empty()
    }

    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.live.subscribe()
    }
}

impl Drop for ChangesWatch {
    fn drop(&mut self) {
        // Wakes the lapse timer so that it ends too.
        self.taken.notify_one();
    }
}

/// Ends leases that were not renewed.
async fn lapse(watch: Weak<ChangesWatch>, taken: Arc<Notify>) {
    loop {
        let next = match watch.upgrade() {
            Some(w) => w.lock().held.values().map(|l| l.until).min(),
            None => return,
        };
        match next {
            Some(at) => tokio::select! {
                () = tokio::time::sleep_until(at) => {}
                () = taken.notified() => {}
            },
            None => taken.notified().await,
        }
        let Some(w) = watch.upgrade() else { return };
        let now = Instant::now();
        let mut leases = w.lock();
        let before = leases.held.len();
        leases.held.retain(|_, l| l.until > now);
        // Only the last lapse changes what is asked for.
        if leases.held.len() != before && leases.held.is_empty() {
            w.announce(&leases, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::authored_prs::{AuthoredPrsSource, Deps, SystemClock};
    use crate::data::relay_client::RelayStatus;

    #[tokio::test]
    async fn a_mac_narrowed_away_from_authored_prs_says_off_and_a_work_mac_says_it_stays() {
        let (_jobs, jobs_rx) = watch::channel(Vec::new());
        // No token and nobody looking: the engine makes no request.
        let handle = AuthoredPrsSource::spawn(Deps {
            api_base: "http://127.0.0.1:9".into(),
            github: None,
            token_resolver: None,
            relay_status: Arc::new(RelayStatus::new()),
            relay_configured: false,
            relay_rx: None,
            jobs_rx,
            focuses: Arc::new(Vec::new),
            projects_root: std::path::PathBuf::new(),
            clock: Arc::new(SystemClock),
            state_root: None,
            exclude_orgs: ExcludedOrgs::default(),
            ready_notice: false,
        });
        let on = SourceState::On(ChangesSource::of(&handle));
        for (narrowed, work, expected) in [
            (false, false, ChangesGate::Open),
            (true, false, ChangesGate::Off),
            (false, true, ChangesGate::StaysOnHost),
            (true, true, ChangesGate::StaysOnHost),
        ] {
            let publisher = Publisher {
                source: watch::channel(on.clone()).1,
                live: watch::channel(false).1,
                tags: SensitiveTags::in_memory(),
                phi_repos: Vec::new(),
                share_transcripts: Some(true),
                narrowed,
                focuses: Box::new(Vec::new),
                work,
                host: None,
                local: false,
                tx: broadcast::channel(1).0,
                republish: None,
            };
            let Some(ServerMsg::ChangesDeviceState { gate, .. }) = publisher.frame(&on) else {
                panic!("no frame");
            };
            assert_eq!(gate, expected, "narrowed={narrowed} work={work}");
        }
        handle.task.abort();
    }

    /// A satellite weighs its frame before the uplink stamps the host name on,
    /// so the trim has to leave room for one.
    #[test]
    fn a_frame_too_big_to_publish_is_trimmed_from_the_end_with_room_for_a_host_name() {
        use crate::ipc::uplink_jobs_cap::PRIMARY_PUBLISH_CAP;

        let limit = PRIMARY_PUBLISH_CAP - 1024;
        let ServerMsg::AuthoredPrs { mut snapshot } = serde_json::from_str(include_str!(
            "../../tests/fixtures/authored_prs/frame-authored-prs.json"
        ))
        .expect("the authored_prs fixture") else {
            panic!("not an authored_prs frame");
        };
        let one = snapshot.prs[0].clone();
        snapshot.prs = (1..=2000)
            .map(|number| AuthoredPr {
                repo: "example-org/app".into(),
                number,
                ..one.clone()
            })
            .collect();
        snapshot.total_open = 2000;
        snapshot.shown = 2000;

        let excluded = ExcludedOrgs::default();
        let rules = ProjectionRules {
            protected: &|_| Some(false),
            excluded: &excluded,
            may_read: &|_| true,
            acked_by: &|_, _| None,
        };
        let all = project(&snapshot.prs, &rules).rows;
        let mut frame = open_frame(
            None,
            false,
            Some(&snapshot),
            &DeviceStatus::default(),
            &rules,
            DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
        );

        let size = publish_frame_len(&frame);
        assert!(size <= limit, "{size} bytes, over {limit}");
        let ServerMsg::ChangesDeviceState {
            rows,
            truncated,
            host,
            ..
        } = &mut frame
        else {
            panic!("not a changes frame");
        };
        assert!(
            *truncated,
            "rows were dropped and the frame does not say so"
        );
        assert!(!rows.is_empty() && rows.len() < all.len());
        assert_eq!(rows[..], all[..rows.len()], "rows are dropped from the end");
        let next = serde_json::to_vec(&all[rows.len()]).unwrap().len() + 1;
        assert!(
            size + next > limit,
            "{size} bytes: another {next} byte row would have fitted"
        );

        *host = Some("h".repeat(255));
        let stamped = publish_frame_len(&frame);
        assert!(
            stamped < PRIMARY_PUBLISH_CAP,
            "{stamped} bytes once stamped"
        );
    }
}
