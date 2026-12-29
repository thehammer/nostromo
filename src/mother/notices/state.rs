//! The engine's state machine: everything computed under its one lock.
//!
//! Three parts, all Jonesy's shape (<https://github.com/thehammer/jonesy>):
//!
//! * **Sources** say what happened. [`MotherSource`] reads the job feed
//!   (`source`); the GitHub source (`jonesy_github::Pulls`) reports a PR's
//!   end. Neither decides who is told.
//! * **Claims** say who hears it: the focus that queued a job claims the job
//!   and, about the job, its PR.
//! * The **hub** ([`jonesy_core::Hub`]) routes each event to the focuses that
//!   claimed its subject and decides when they are told: batch windows, the
//!   switches, holds, the cap, the loop guard. The focus is its actor.
//!
//! The calendar source (`calendar_source`, with `NoticeConfig::calendar_lead_minutes`)
//! has no lane: nobody claims `calendar://`, so what it announces is shown to
//! observers only.
//!
//! The hub has three lanes (a fourth, `review`, with `perri_review_wake`). Job notices (and a job's PR, told as a change of
//! the job) go in the main lane. A PR a focus opened itself is told in the
//! `pr` lane (`pr_notice`): a message of its own kind with its own hourly cap,
//! under the same switches. With PR routing on, the focus also **claims** such
//! a PR (`pr_claims`), and the relay's reviews, pushes and finished checks on
//! it are routed to that claim in the same lane, as they happen. What a followed terminal sends its follower goes
//! in the `terminal` lane (`terminal_lane`): no window, no cap, no switches,
//! nothing stored. With `perri_review_wake` on, a review the relay reports as
//! requested of the user is told to the built-in Perri focus in the `review`
//! lane (`review_request`): the PR lane's delivery rules, its own key and cap,
//! and one standing claim on every subject under `github-review://`.
//!
//! What is left here is the edge between Jonesy's vocabulary and this
//! module's: the job records as the hub's host (each job's notice record and
//! the notice text), the audit lines, and the engine's inputs.
//!
//! [`State`] never touches the session, the audit log or the change channel.
//! Its methods record what happened (in the store, `audits`, `dirty` and
//! `changed`) and return [`Effect`]s for the engine to run once the lock is
//! released (see the lock-order note in the module docs).

mod ready;

use std::collections::{BTreeMap, BTreeSet};

pub(super) use self::ready::UnwantedReady;
use self::ready::{FreeTurn, ReadyNote};
use jonesy_core::{
    Audit, Author, Claim, DropWhy, Event, EventItem, Host, Hub, Level, Observed, ObserverId,
    Outcome, Policy, Reason, Record, Signal, Source, Status, Turn, MAIN_LANE,
};
use jonesy_github::{PullOutcome, Pulls};

use super::calendar_source::{self, CalendarRead, CalendarSource, ReadOutcome, SeriesActivityRead};
use super::detect::{JobEvent, PULL_READY};
use super::element::{self, job_id_of};
use super::peer_traffic::{self, PeerLedger, TurnKind};
use super::pr_claims::{
    self, Decision, Ledger, PrClaim, PrClaimRecord, PrNoticeFacts, PrTold, TurnMark,
};
use super::pr_notice::{self, PrRecord, PR_ATTENTION_KIND, PR_LANE, PR_RECORD_MAX_MS};
use super::pr_state::{self, PrCandidate};
use super::review_request::{self, REVIEW_CLAIM, REVIEW_LANE, REVIEW_SUBJECT_PREFIX};
use super::source::{self, MotherSource};
use super::store::{FocusRecord, JobRecord, Store};
use super::subscription::{
    self, Subscription, SubscriptionSet, SUBJECT_PREFIX as SUBSCRIPTION_SUBJECT_PREFIX,
    SUBSCRIPTION_LANE,
};
use super::subscription_quiet::{self, QuietCase};
use super::terminal_lane::{self, TERMINAL_LANE};
use super::{
    gen_of, FocusNoticeState, HeldSummary, NoticeHistoryEntry, NoticeReason, NoticeScope,
    NoticeStatus, SettingsError, HISTORY_MAX,
};
use crate::data::authored_prs::auto_tell::JobPhase;
use crate::data::authored_prs::notice::JobEnd;
use crate::data::authored_prs::snapshot::valid_login;
use crate::data::perri_current_pr::BUILTIN_PERRI_TAG;
use crate::data::perri_queue_targeted::logins_match;
use crate::data::relay_client::RelayEvent;
use crate::data::relay_source::{self, RelaySource};
use crate::ipc::session_manager::{NoticeDelivery, PeerReceipt, TurnAuthor, TurnEvent};
use crate::mother::audit::MotherAuditEvent;
use crate::mother::origin::{is_tag_like, NotifyLevel};

/// Something to do once the engine's lock is released: Jonesy's, with the
/// focus tag as `actor`, and the lane it is for ([`MAIN_LANE`]: job notices;
/// [`PR_LANE`]: PR notices).
pub(super) use jonesy_core::{Effect, LaneEffect};

// ── Jonesy's vocabulary and this module's ───────────────────────────────────

impl From<NotifyLevel> for Level {
    fn from(l: NotifyLevel) -> Self {
        match l {
            NotifyLevel::Wake => Self::Wake,
            NotifyLevel::Quiet => Self::Quiet,
            NotifyLevel::Off => Self::Off,
        }
    }
}

impl From<Level> for NotifyLevel {
    fn from(l: Level) -> Self {
        match l {
            Level::Wake => Self::Wake,
            Level::Quiet => Self::Quiet,
            Level::Off => Self::Off,
        }
    }
}

impl From<Status> for NoticeStatus {
    fn from(s: Status) -> Self {
        match s {
            Status::Told => Self::Told,
            Status::Held => Self::Held,
            Status::Dropped => Self::Dropped,
            Status::NotSent => Self::NotSent,
            Status::None => Self::None,
        }
    }
}

impl From<Reason> for NoticeReason {
    fn from(r: Reason) -> Self {
        match r {
            Reason::Batching => Self::Batching,
            Reason::Busy => Self::Busy,
            Reason::Cap => Self::Cap,
            Reason::LoopGuard => Self::LoopGuard,
            Reason::SessionNotRunning => Self::SessionNotRunning,
            Reason::Quiet => Self::Quiet,
            Reason::ActorOff => Self::FocusOff,
            Reason::GlobalOff => Self::GlobalOff,
            Reason::ActorClosed => Self::FocusClosed,
        }
    }
}

impl From<NoticeDelivery> for Outcome {
    fn from(d: NoticeDelivery) -> Self {
        match d {
            NoticeDelivery::Woke => Self::Woke,
            NoticeDelivery::Queued => Self::Queued,
            NoticeDelivery::Replaced => Self::Replaced,
        }
    }
}

/// The session's turn event as the delivery engine names it: a turn whose
/// message is a notice is an event turn of that notice's generation.
fn turn_of(event: &TurnEvent) -> Turn {
    match event {
        TurnEvent::Started { author } => Turn::Started {
            author: match author {
                TurnAuthor::Injected { key, .. } if began_by(event).is_some() => Author::Event {
                    gen: gen_of(key).unwrap_or(0),
                },
                TurnAuthor::User => Author::User,
                _ => Author::Other,
            },
        },
        TurnEvent::Completed => Turn::Completed,
        TurnEvent::Exited => Turn::Exited,
        TurnEvent::Discarded => Turn::Discarded,
        // Handled before the delivery engine (`State::on_turn`), which never
        // sees it; were it ever reordered, a receipt is a harmless "other"
        // start rather than a panic on the notices worker.
        TurnEvent::Peer(_) | TurnEvent::SessionStarted => Turn::Started {
            author: Author::Other,
        },
    }
}

/// The lane whose message began the turn `event` starts, if a notice did.
fn began_by(event: &TurnEvent) -> Option<&'static str> {
    match event {
        TurnEvent::Started { author } if author.is_notice() => Some(MAIN_LANE),
        TurnEvent::Started { author } if author.is_pr_notice() => Some(PR_LANE),
        TurnEvent::Started { author } if author.is_terminal_follow() => Some(TERMINAL_LANE),
        TurnEvent::Started { author } if author.is_review_request() => Some(REVIEW_LANE),
        TurnEvent::Started { author } if author.is_subscription() => Some(SUBSCRIPTION_LANE),
        _ => None,
    }
}

/// Queue the ledger's audit lines, and log a suspected loop: tags and counts
/// only. Nothing is written to any session.
fn keep_peer_audits(queue: &mut Vec<MotherAuditEvent>, audits: Vec<MotherAuditEvent>) {
    for audit in &audits {
        if let MotherAuditEvent::PeerLoopSuspected {
            focuses,
            messages,
            window_s,
        } = audit
        {
            tracing::info!(
                focuses = %focuses.join(","),
                messages,
                window_s,
                "peer messages: a suspected loop between focuses (audited only; no session is told)"
            );
        }
    }
    queue.extend(audits);
}

/// The audit line for something the PR lane did. Its switches are the job
/// lane's, set together and audited once, there.
fn pr_audit_of(audit: Audit) -> Option<MotherAuditEvent> {
    Some(match audit {
        Audit::Delivered {
            subjects,
            actor,
            wake,
        } => MotherAuditEvent::PrNoticeDelivered {
            focus: actor,
            wake,
            combined: subjects.len(),
        },
        Audit::Held { actor, reason } => MotherAuditEvent::PrNoticeHeld {
            focus: actor,
            reason: reason.into(),
        },
        Audit::Dropped { actor, why } => MotherAuditEvent::PrNoticeDropped {
            focus: actor,
            reason: drop_word(why),
        },
        Audit::ActorModeSet { .. } | Audit::EnabledSet { .. } => return None,
    })
}

/// The audit line for something the review lane did (its switches are the job
/// lane's, audited once, there).
fn review_audit_of(audit: Audit) -> Option<MotherAuditEvent> {
    Some(match audit {
        Audit::Delivered {
            subjects,
            actor,
            wake,
        } => MotherAuditEvent::ReviewRequestDelivered {
            focus: actor,
            wake,
            combined: subjects.len(),
        },
        Audit::Held { actor, reason } => MotherAuditEvent::ReviewRequestHeld {
            focus: actor,
            reason: reason.into(),
        },
        Audit::Dropped { actor, why } => MotherAuditEvent::ReviewRequestDropped {
            focus: actor,
            reason: drop_word(why),
        },
        Audit::ActorModeSet { .. } | Audit::EnabledSet { .. } => return None,
    })
}

/// The audit line for something the subscription lane did (its switches are
/// the job lane's, audited once, there).
fn subscription_audit_of(audit: Audit) -> Option<MotherAuditEvent> {
    Some(match audit {
        Audit::Delivered {
            subjects,
            actor,
            wake,
        } => MotherAuditEvent::SubscriptionDelivered {
            focus: actor,
            wake,
            combined: subjects.len(),
        },
        Audit::Held { actor, reason } => MotherAuditEvent::SubscriptionHeld {
            focus: actor,
            reason: reason.into(),
        },
        Audit::Dropped { actor, why } => MotherAuditEvent::SubscriptionDropped {
            focus: actor,
            reason: drop_word(why),
        },
        Audit::ActorModeSet { .. } | Audit::EnabledSet { .. } => return None,
    })
}

fn drop_word(why: DropWhy) -> &'static str {
    match why {
        DropWhy::ActorOff => "focus_off",
        DropWhy::GlobalOff => "global_off",
        DropWhy::ActorClosed => "focus_closed",
        DropWhy::Expired => "expired",
    }
}

/// The audit line for something the delivery engine did.
fn audit_of(audit: Audit) -> MotherAuditEvent {
    match audit {
        Audit::Delivered {
            subjects,
            actor,
            wake,
        } => MotherAuditEvent::JobNoticeDelivered {
            combined: subjects.len(),
            job_ids: subjects
                .iter()
                .filter_map(|s| job_id_of(s))
                .map(str::to_owned)
                .collect(),
            focus: actor,
            wake,
        },
        Audit::Held { actor, reason } => MotherAuditEvent::JobNoticeHeld {
            focus: actor,
            reason: reason.into(),
        },
        Audit::Dropped { actor, why } => MotherAuditEvent::JobNoticeDropped {
            focus: actor,
            reason: drop_word(why),
        },
        Audit::ActorModeSet { actor, mode } => MotherAuditEvent::MotherNoticeSettingsChanged {
            scope: NoticeScope::Focus,
            focus: Some(actor),
            mode: Some(mode.into()),
            enabled: None,
        },
        Audit::EnabledSet { enabled } => MotherAuditEvent::MotherNoticeSettingsChanged {
            scope: NoticeScope::Global,
            focus: None,
            mode: None,
            enabled: Some(enabled),
        },
    }
}

/// The job and PR records as the hub's host: each job's notice record is
/// where it writes what became of a change, and a job's item is drawn as this
/// module's notice ([`element::render_message`]). A PR told directly (the PR
/// lane) has its record in `prs` and is drawn as a PR notice
/// ([`pr_notice::render_message`]). An item about neither would be drawn as
/// Jonesy's own element.
///
/// The third field is the told ledger (`State::told`). When the hub records
/// that a PR item was dropped or never sent (a switch, a closed or departed
/// focus, the 24 h expiry), the subject's whole ledger goes with it: what it
/// says was told may never have reached the focus. Forgetting more than the
/// dropped item can make a later summary or relay repeat say again something
/// told earlier; it can never swallow news.
///
/// The fourth is the ready notices (`State::ready`): the hub's record of an item
/// that carries one is what became of it.
struct Jobs<'a>(
    &'a mut BTreeMap<String, JobRecord>,
    &'a mut BTreeMap<String, PrRecord>,
    &'a mut BTreeMap<String, Ledger>,
    &'a mut BTreeMap<String, ReadyNote>,
);

impl Host<EventItem> for Jobs<'_> {
    fn status(&self, subject: &str) -> Option<(Status, Option<Reason>)> {
        if let Some(pr) = self.1.get(subject) {
            return Some((pr.status, None));
        }
        let view = &self.0.get(job_id_of(subject)?)?.notice;
        let status = match view.status {
            NoticeStatus::Told => Status::Told,
            NoticeStatus::Held => Status::Held,
            NoticeStatus::Dropped => Status::Dropped,
            NoticeStatus::NotSent => Status::NotSent,
            NoticeStatus::None => Status::None,
        };
        let reason = view.reason.and_then(|r| match r {
            NoticeReason::Batching => Some(Reason::Batching),
            NoticeReason::Busy => Some(Reason::Busy),
            NoticeReason::Cap => Some(Reason::Cap),
            NoticeReason::LoopGuard => Some(Reason::LoopGuard),
            NoticeReason::SessionNotRunning => Some(Reason::SessionNotRunning),
            NoticeReason::Quiet => Some(Reason::Quiet),
            NoticeReason::FocusOff => Some(Reason::ActorOff),
            NoticeReason::GlobalOff => Some(Reason::GlobalOff),
            NoticeReason::FocusClosed => Some(Reason::ActorClosed),
            // The Mother source's own: the hub never set it.
            NoticeReason::NotNotifiable => None,
        });
        Some((status, reason))
    }

    fn record(&mut self, subject: &str, rec: Record<'_, String>) -> bool {
        if rec.states.iter().any(|s| s == PULL_READY) {
            if let Some(note) = self.3.get_mut(subject) {
                note.settle(rec.status, rec.at_ms);
            }
        }
        if let Some(pr) = self.1.get_mut(subject) {
            if pr.status == rec.status && !rec.history {
                return false;
            }
            pr.status = rec.status;
            pr.at_ms = rec.at_ms;
            if matches!(rec.status, Status::Dropped | Status::NotSent) {
                self.2.remove(subject);
            }
            return true;
        }
        let Some(job) = job_id_of(subject).and_then(|id| self.0.get_mut(id)) else {
            return false;
        };
        let status = NoticeStatus::from(rec.status);
        let reason = rec.reason.map(NoticeReason::from);
        let states: Vec<JobEvent> = rec
            .states
            .iter()
            .filter_map(|k| JobEvent::from_kind(k))
            .collect();
        let view = &mut job.notice;
        let same = view.status == status && view.reason == reason;
        if same && !rec.history {
            return false;
        }
        view.status = status;
        view.reason = reason;
        if let Some(last) = states.last() {
            view.last_state = Some(*last);
        }
        view.at_ms = Some(rec.at_ms);
        if rec.history {
            view.history.push(NoticeHistoryEntry {
                states,
                status,
                reason,
                wake: rec.wake,
                at_ms: rec.at_ms,
            });
            let excess = view.history.len().saturating_sub(HISTORY_MAX);
            view.history.drain(..excess);
        }
        if matches!(
            status,
            NoticeStatus::Told | NoticeStatus::Dropped | NoticeStatus::NotSent
        ) {
            job.accounted_state = Some(job.state.clone());
        }
        true
    }

    fn render(&self, items: &[EventItem]) -> String {
        let notices: Vec<_> = items.iter().filter_map(element::notice_item).collect();
        // A lane's message holds only that lane's items: the review lane's
        // is its own elements.
        if items
            .iter()
            .any(|i| i.subject.starts_with(REVIEW_SUBJECT_PREFIX))
        {
            return review_request::render_message(items);
        }
        // The subscription lane's is its own pairs of lines.
        if items
            .iter()
            .any(|i| i.subject.starts_with(SUBSCRIPTION_SUBJECT_PREFIX))
        {
            return subscription::render_message(items);
        }
        // The terminal lane's message is follow's own text, and only that.
        if items
            .iter()
            .any(|i| i.subject.starts_with(terminal_lane::SUBJECT_PREFIX))
        {
            return terminal_lane::render_message(items);
        }
        let (prs, others): (Vec<EventItem>, Vec<EventItem>) = items
            .iter()
            .filter(|i| job_id_of(&i.subject).is_none())
            .cloned()
            .partition(|i| i.subject.starts_with(relay_source::SUBJECT_PREFIX));
        let mut out = element::render_message(&notices);
        let pr_text = pr_notice::render_message(&prs);
        if !pr_text.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&pr_text);
        }
        if !others.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&jonesy_core::event::render(&others));
        }
        out
    }
}

/// What is wrong with a subscription's focus (reported once per run).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SubscriptionFault {
    /// The hub knows the focus is closed: nothing is published.
    Closed,
    /// No registry push has ever named the focus: published and held.
    Unseen,
}

pub(super) struct State {
    /// Focuses whose running notice turn only says PRs are ready to merge.
    ready_only_turns: BTreeSet<String>,
    /// The ready notices handed over, by the subject of the item each is part
    /// of (see `ready`). In memory only, like the six below.
    ready: BTreeMap<String, ReadyNote>,
    /// When each PR last changed so that an earlier read says nothing about
    /// its readiness, by PR subject.
    pr_moved: BTreeMap<String, i64>,
    /// When each focus's turns that only said PRs are ready started.
    ready_turns: BTreeMap<String, Vec<i64>>,
    /// The newest such turn of each focus, until its next turn starts.
    free_turns: BTreeMap<String, FreeTurn>,
    /// The focuses whose session is between turns, as far as its events say.
    idle: BTreeSet<String>,
    /// The newest generation handed to each focus's session, by tag and lane.
    handed: BTreeMap<(String, String), u64>,
    /// When this state was made.
    started_ms: i64,
    /// Who hears what, and when: Jonesy's claims and delivery engine.
    hub: Hub,
    /// The job feed as a source, and what it knows of each job.
    mother: MotherSource,
    /// The PRs told directly (the PR lane), by subject.
    prs: BTreeMap<String, PrRecord>,
    /// PR routing is on (`NoticeConfig::pr_routing`): claims and per-event
    /// notices. Everything below it is empty and inert while it is off.
    pr_routing: bool,
    /// The review lane exists (`NoticeConfig::review_wake`).
    review_wake: bool,
    /// The user's GitHub login, once known: a review requested of it is told.
    review_login: Option<String>,
    /// The PRs a focus claimed, by PR subject (`Store::pr_claims`).
    pr_claims: BTreeMap<String, PrClaimRecord>,
    /// What each claimed PR's owner was told, by PR subject (not stored).
    told: BTreeMap<String, Ledger>,
    /// Where each focus's turns are: a push it made itself is not news.
    turns: BTreeMap<String, TurnMark>,
    /// `pr_claims` changed in a way the store file must record.
    claims_dirty: bool,
    /// How many hand-overs the terminal lane has taken: their order.
    terminal_seq: u64,
    /// Fred's calendar monitor's source; `None` while it is off.
    calendar: Option<CalendarSource>,
    /// The announced set changed in a way the store file must record.
    calendar_dirty: bool,
    /// The subscriptions in force; `None` while `focus_subscriptions` is off
    /// (no lane, no claims).
    subscriptions: Option<Vec<Subscription>>,
    /// Subscriptions (by definition) already warned about and audited this
    /// run, and why: a changed subscription is a new one.
    faults_reported: BTreeSet<(SubscriptionFault, String)>,
    /// Subscriptions (by definition) already warned about as quiet this run;
    /// re-armed when a later read shows one that is no longer quiet.
    quiet_warned: BTreeSet<String>,
    /// Every tag any focus registry push has named since the daemon started;
    /// `None` until the first push (before it nothing says which focuses
    /// exist). Kept only while `focus_subscriptions` is on.
    seen_focuses: Option<BTreeSet<String>>,
    /// What waited in the subscription lane through a restart: never delivered
    /// until a read of the calendar confirms it (see `confirm_restored`).
    unconfirmed: Vec<Unconfirmed>,
    /// Audit lines the delivery engine does not write (refusals, loads, drops
    /// of restored items).
    extra_audits: Vec<MotherAuditEvent>,
    /// The peer-message ledger; `None` while `NoticeConfig::peer_messages` is
    /// off. In memory only.
    peers: Option<PeerLedger>,
    /// Warned this run that a peer message's tag could not be part of a
    /// subject (counted and audited, not published).
    peer_unpublishable_warned: bool,
    /// Logged this run that a peer message came with no verified sender pid.
    peer_unverified_logged: bool,
    /// Store snapshots taken, so a write can tell it is stale.
    pub(super) saves: u64,
}

/// What becomes of one restored item (see `State::confirm_restored`).
enum Verdict<'r> {
    /// Dropped, with the audited reason.
    Drop(&'static str),
    /// Kept for a later load or read.
    Wait,
    /// Confirmed by `instance` of the read; goes back into the lane.
    Confirm(
        Subscription,
        &'r calendar_source::CalendarInstance,
        &'r CalendarRead,
    ),
}

/// A subscription item restored from the store, waiting for a read to confirm
/// it. Kept in memory only. Its item is in the stored form
/// (`subscription::is_stored_form`): a derived subject, a kind and four facts (three on a legacy item).
struct Unconfirmed {
    tag: String,
    item: EventItem,
    /// When it last changed (the lane's hold is measured from here).
    since_ms: i64,
}

// ── construction and hand-off to the engine ─────────────────────────────────

impl State {
    /// State over a loaded `store`; `existed` is whether its file did.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        mut store: Store,
        existed: bool,
        now: i64,
        pr_routing: bool,
        review_wake: bool,
        calendar_lead_minutes: Option<u32>,
        subscriptions: bool,
        peer_messages: bool,
    ) -> Self {
        for focuses in [&mut store.focuses, &mut store.pr_focuses] {
            ready::forget_restored(focuses, &mut store.jobs);
        }
        let mut mother = MotherSource::new(store.jobs, existed);
        // Messages in flight died with the previous daemon's queue: the
        // delivery engine makes them wait for the session's next turn.
        // The PR lane follows each focus's switch.
        let mut pr_focuses = store.pr_focuses;
        for (tag, focus) in &store.focuses {
            if focus.mode.is_some() || pr_focuses.contains_key(tag) {
                pr_focuses.entry(tag.clone()).or_default().mode = focus.mode;
            }
        }
        // The review lane's too, when there is one; with it off the key is not
        // loaded and the next write drops it.
        let mut review_focuses = if review_wake {
            store.review_focuses
        } else {
            BTreeMap::new()
        };
        if review_wake {
            for (tag, focus) in &store.focuses {
                if focus.mode.is_some() || review_focuses.contains_key(tag) {
                    review_focuses.entry(tag.clone()).or_default().mode = focus.mode;
                }
            }
        }
        // The subscription lane's too, when there is one. What waited through the
        // restart is taken out of the lane and kept apart (`unconfirmed`): a read
        // of the calendar must confirm it before it can be delivered. The lane
        // keeps its counters.
        let mut subscription_focuses = if subscriptions {
            store.subscription_focuses
        } else {
            BTreeMap::new()
        };
        let mut unconfirmed = Vec::new();
        let mut extra_audits = Vec::new();
        let mut invalid = 0usize;
        if subscriptions {
            for (tag, focus) in &store.focuses {
                if focus.mode.is_some() || subscription_focuses.contains_key(tag) {
                    subscription_focuses.entry(tag.clone()).or_default().mode = focus.mode;
                }
            }
            for (tag, focus) in subscription_focuses.iter_mut() {
                let bucket = &mut focus.bucket;
                let waiting = std::mem::take(&mut bucket.items)
                    .into_iter()
                    .map(|pending| (pending.item, pending.updated_ms));
                // A message already written to an idle session was told.
                let flying = std::mem::take(&mut bucket.inflight)
                    .into_iter()
                    .filter(|flying| !flying.told)
                    .map(|flying| (flying.item, flying.at_ms));
                for (item, since_ms) in waiting.chain(flying) {
                    // Only what this daemon wrote is read back; anything else
                    // (an instruction, an id, a start that is no instant) was
                    // put there by something else and is never delivered.
                    if subscription::is_stored_form(&item) {
                        unconfirmed.push(Unconfirmed {
                            tag: tag.clone(),
                            item,
                            since_ms,
                        });
                    } else {
                        invalid += 1;
                        extra_audits.push(dropped_audit(tag, DROP_INVALID));
                    }
                }
                bucket.window = None;
                bucket.hold = None;
            }
            if invalid > 0 {
                tracing::warn!(
                    dropped = invalid,
                    "subscription items in the store are not in the form this daemon writes; dropped"
                );
            }
        }
        let mut hub = Hub::new(store.enabled, store.focuses, now);
        hub.add_lane(
            PR_LANE,
            relay_source::SUBJECT_PREFIX,
            store.enabled,
            pr_focuses,
            Policy::default(),
            now,
        );
        if review_wake {
            hub.add_lane(
                REVIEW_LANE,
                REVIEW_SUBJECT_PREFIX,
                store.enabled,
                review_focuses,
                Policy::default(),
                now,
            );
        }
        if subscriptions {
            hub.add_lane(
                SUBSCRIPTION_LANE,
                SUBSCRIPTION_SUBJECT_PREFIX,
                store.enabled,
                subscription_focuses,
                subscription::policy(),
                now,
            );
        }
        // Terminal follow: always on, nothing kept (a new daemon follows nothing).
        hub.add_lane(
            TERMINAL_LANE,
            terminal_lane::SUBJECT_PREFIX,
            true,
            BTreeMap::new(),
            terminal_lane::policy(),
            now,
        );
        // A PR notice that waited through the restart is still drawn as one.
        let mut prs = BTreeMap::new();
        let mut told = BTreeMap::new();
        let mut ready = BTreeMap::new();
        for lane_name in [PR_LANE, REVIEW_LANE] {
            let Some(lane) = hub.lane(lane_name) else {
                continue;
            };
            for (tag, focus) in lane.actors() {
                let bucket = &focus.bucket;
                let waiting = bucket.items.iter().map(|p| &p.item);
                for item in waiting.chain(bucket.inflight.iter().map(|f| &f.item)) {
                    prs.insert(
                        item.subject.clone(),
                        PrRecord {
                            tag: tag.clone(),
                            status: Status::Held,
                            at_ms: now,
                        },
                    );
                }
            }
        }
        // Claims are not stored: the records say who queued what.
        let claims = mother.claims();
        hub.apply(
            &mut Jobs(&mut mother.jobs, &mut prs, &mut told, &mut ready),
            claims,
            now,
        );
        // Perri's one standing claim: every review requested of the user.
        if review_wake {
            hub.apply(
                &mut Jobs(&mut mother.jobs, &mut prs, &mut told, &mut ready),
                vec![Signal::Claim(Claim::new(BUILTIN_PERRI_TAG, REVIEW_CLAIM))],
                now,
            );
        }
        // The PRs a focus claimed come back with the store, before the relay
        // reports anything or a snapshot is read. With routing off they are
        // not loaded, and the next write drops them.
        let mut pr_claims = BTreeMap::new();
        if pr_routing {
            for (subject, record) in store.pr_claims {
                if is_tag_like(&record.tag) {
                    hub.apply(
                        &mut Jobs(&mut mother.jobs, &mut prs, &mut told, &mut ready),
                        vec![Signal::Claim(Claim::new(&record.tag, &subject))],
                        now,
                    );
                    pr_claims.insert(subject, record);
                }
            }
        }
        Self {
            ready_only_turns: BTreeSet::new(),
            ready,
            pr_moved: BTreeMap::new(),
            ready_turns: BTreeMap::new(),
            free_turns: BTreeMap::new(),
            idle: BTreeSet::new(),
            handed: BTreeMap::new(),
            started_ms: now,
            hub,
            mother,
            prs,
            pr_routing,
            review_wake,
            review_login: None,
            pr_claims,
            told,
            turns: BTreeMap::new(),
            claims_dirty: false,
            terminal_seq: 0,
            calendar: calendar_lead_minutes
                .map(|lead| CalendarSource::new(lead, store.calendar_announced)),
            calendar_dirty: false,
            subscriptions: subscriptions.then(Vec::new),
            faults_reported: BTreeSet::new(),
            quiet_warned: BTreeSet::new(),
            seen_focuses: None,
            unconfirmed,
            extra_audits,
            peers: peer_messages.then(PeerLedger::new),
            peer_unpublishable_warned: false,
            peer_unverified_logged: false,
            saves: 0,
        }
    }

    /// Everything the store file holds, as of now.
    pub(super) fn store(&self) -> Store {
        Store {
            enabled: self.hub.delivery().enabled(),
            focuses: self.hub.delivery().actors().clone(),
            pr_focuses: self
                .hub
                .lane(PR_LANE)
                .map(|lane| {
                    lane.actors()
                        .iter()
                        .filter(|(_, focus)| !focus.bucket.is_empty() || !focus.limits.is_empty())
                        .map(|(tag, focus)| (tag.clone(), focus.clone()))
                        .collect()
                })
                .unwrap_or_default(),
            review_focuses: self
                .hub
                .lane(REVIEW_LANE)
                .map(|lane| {
                    lane.actors()
                        .iter()
                        .filter(|(_, focus)| !focus.bucket.is_empty() || !focus.limits.is_empty())
                        .map(|(tag, focus)| (tag.clone(), focus.clone()))
                        .collect()
                })
                .unwrap_or_default(),
            subscription_focuses: self
                .hub
                .lane(SUBSCRIPTION_LANE)
                .map(|lane| {
                    lane.actors()
                        .iter()
                        .filter(|(_, focus)| !focus.bucket.is_empty() || !focus.limits.is_empty())
                        .map(|(tag, focus)| (tag.clone(), stored_subscription_focus(focus)))
                        .collect()
                })
                .unwrap_or_default(),
            pr_claims: if self.pr_routing {
                self.pr_claims.clone()
            } else {
                BTreeMap::new()
            },
            calendar_announced: self
                .calendar
                .as_ref()
                .map(|c| c.announced().to_vec())
                .unwrap_or_default(),
            jobs: self.mother.jobs.clone(),
        }
    }

    /// What is known of each job.
    pub(super) fn jobs(&self) -> &BTreeMap<String, JobRecord> {
        &self.mother.jobs
    }

    /// The global switch.
    pub(super) fn enabled(&self) -> bool {
        self.hub.delivery().enabled()
    }

    /// Does the store need writing? Clears the flag.
    pub(super) fn take_dirty(&mut self) -> bool {
        let delivery = self.hub.delivery_mut().take_dirty();
        let prs = self
            .hub
            .lane_mut(PR_LANE)
            .is_some_and(|lane| lane.take_dirty());
        let review = self
            .hub
            .lane_mut(REVIEW_LANE)
            .is_some_and(|lane| lane.take_dirty());
        let subscription = self
            .hub
            .lane_mut(SUBSCRIPTION_LANE)
            .is_some_and(|lane| lane.take_dirty());
        // Nothing of the terminal lane is stored.
        if let Some(lane) = self.hub.lane_mut(TERMINAL_LANE) {
            lane.take_dirty();
        }
        let claims = std::mem::take(&mut self.claims_dirty);
        let calendar = std::mem::take(&mut self.calendar_dirty);
        self.mother.take_dirty() | delivery | prs | review | subscription | claims | calendar
    }

    /// Did something the app or the feed shows change? Clears the flag.
    pub(super) fn take_changed(&mut self) -> bool {
        let delivery = self.hub.delivery_mut().take_changed();
        let prs = self
            .hub
            .lane_mut(PR_LANE)
            .is_some_and(|lane| lane.take_changed());
        let review = self
            .hub
            .lane_mut(REVIEW_LANE)
            .is_some_and(|lane| lane.take_changed());
        let subscription = self
            .hub
            .lane_mut(SUBSCRIPTION_LANE)
            .is_some_and(|lane| lane.take_changed());
        // Nor shown: the terminal's own state says who follows it.
        if let Some(lane) = self.hub.lane_mut(TERMINAL_LANE) {
            lane.take_changed();
        }
        self.mother.take_changed() | delivery | prs | review | subscription
    }

    /// The audit events recorded since the last call.
    pub(super) fn take_audits(&mut self) -> Vec<MotherAuditEvent> {
        let mut audits: Vec<MotherAuditEvent> = self
            .hub
            .delivery_mut()
            .take_audits()
            .into_iter()
            .map(audit_of)
            .collect();
        if let Some(lane) = self.hub.lane_mut(PR_LANE) {
            audits.extend(lane.take_audits().into_iter().filter_map(pr_audit_of));
        }
        if let Some(lane) = self.hub.lane_mut(REVIEW_LANE) {
            audits.extend(lane.take_audits().into_iter().filter_map(review_audit_of));
        }
        if let Some(lane) = self.hub.lane_mut(SUBSCRIPTION_LANE) {
            audits.extend(
                lane.take_audits()
                    .into_iter()
                    .filter_map(subscription_audit_of),
            );
        }
        audits.append(&mut self.extra_audits);
        // Follow audits itself (`terminal::audit`).
        if let Some(lane) = self.hub.lane_mut(TERMINAL_LANE) {
            lane.take_audits();
        }
        audits
    }

    /// `tag` just queued a job, created at `created_ms` when known. It is
    /// notice-born (loop guard) if `tag` is in a notice turn, or if it was
    /// created inside the turn that just ended and the feed showed it late.
    pub(super) fn note_job_origin(&mut self, tag: &str, now: i64) {
        // Nothing to run: with no creation time only a running turn counts.
        let _ = self.caused_in_free_turn(tag, None, now);
        self.hub.delivery_mut().note_origin(tag, None);
    }

    /// Apply what a source reported. (What observers would be shown is
    /// dropped: nothing observes the job feed's events.)
    ///
    /// A focus the hub learns is closed (`Signal::ActorClosed`, from the
    /// origin book after a restart) gives up its claims; what the release
    /// takes back is returned.
    fn apply(&mut self, signals: Vec<Signal>, now: i64) -> Vec<LaneEffect> {
        let mut effects = Vec::new();
        for signal in &signals {
            if let Signal::Caused { actor, at_ms } = signal {
                effects.extend(self.caused_in_free_turn(actor, *at_ms, now));
            }
        }
        let closed: Vec<String> = signals
            .iter()
            .filter_map(|signal| match signal {
                Signal::ActorClosed { actor } => Some(actor.clone()),
                _ => None,
            })
            .collect();
        self.hub.apply(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            signals,
            now,
        );
        for tag in closed {
            effects.extend(self.release_claims_of(&tag, now));
        }
        effects
    }
}

// ── the sources ─────────────────────────────────────────────────────────────

impl State {
    /// A new job list from the feed: the Mother source says what it means.
    pub(super) fn on_jobs(
        &mut self,
        jobs: &[crate::mother::MotherJob],
        now: i64,
    ) -> Vec<LaneEffect> {
        let signals = self.mother.ingest(jobs, now);
        self.apply(signals, now)
    }

    /// See `NoticeEngine::pr_candidates`.
    pub(super) fn pr_candidates(&self, now: i64) -> Option<Vec<PrCandidate>> {
        if !self.mother.fed() {
            return None;
        }
        let delivery = self.hub.delivery();
        if !delivery.enabled() {
            return Some(Vec::new());
        }
        let candidates = self
            .mother
            .jobs
            .iter()
            .filter(|(id, rec)| {
                rec.pr_final.is_none()
                    && self.mother.in_feed(id)
                    && rec
                        .finished_ms
                        .is_none_or(|f| now - f < pr_state::TRACK_MAX_MS)
            })
            .filter_map(|(id, rec)| {
                let tag = rec.focus.as_ref().filter(|t| !delivery.is_closed(t))?;
                let mode = delivery.mode_of(tag);
                jonesy_core::effective(true, mode, rec.notify.map(Level::from)).ok()?;
                Some(PrCandidate {
                    job_id: id.clone(),
                    pr_url: rec.snapshot.pr_url.clone()?,
                    finished_ms: rec.finished_ms,
                })
            })
            .collect();
        Some(candidates)
    }

    /// `job_id`'s PR was merged or closed (the tracker's poll found it): the
    /// GitHub source reports it on the PR's subject.
    pub(super) fn pr_event(&mut self, job_id: &str, merged: bool, now: i64) -> Vec<LaneEffect> {
        let Some(rec) = self.mother.jobs.get(job_id) else {
            return Vec::new();
        };
        let subject = source::pr_subject(job_id, rec);
        let mut effects = self.pr_moved(&subject, now);
        // Before the outcome: the hub would route it to a plain claim on the
        // subject as an item with no reason and no update.
        effects.extend(self.release_claim(&subject, now));
        let signals = Pulls.ingest(
            PullOutcome {
                subject: &subject,
                merged,
                closed_at: None,
            },
            now,
        );
        for signal in signals {
            if let Signal::Event(event) = signal {
                self.pr_outcome(&[job_id.to_owned()], &event, now);
            }
        }
        effects
    }

    /// A PR outcome (`event`, staged, on the PR's subject) reported for
    /// `job_ids`' PR. Each job's focus hears it through its claim on the PR
    /// (about the job), as does the focus of any other job on the same PR.
    fn pr_outcome(&mut self, job_ids: &[String], event: &Event, now: i64) {
        let merged = event.stage >= Some(jonesy_github::STAGE_MERGED);
        let mut claims = Vec::new();
        let mut heard_by_a_focus = false;
        for job_id in job_ids {
            let Some(rec) = self.mother.jobs.get_mut(job_id) else {
                continue;
            };
            // Once merged, nothing more is said; once closed, only a merge is news.
            if rec.pr_final == Some(true) || rec.pr_final == Some(merged) {
                continue;
            }
            // The claims as they stood before this outcome (what the PR claim
            // has heard comes from `pr_final`), with the job's snapshot as of now.
            claims.extend(source::claims_of(job_id, rec));
            rec.pr_final = Some(merged);
            self.mother.dirty = true;
            heard_by_a_focus |= rec.focus.is_some();
        }
        if !heard_by_a_focus {
            return;
        }
        self.apply(claims, now);
        self.hub.publish(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            event,
            now,
        );
        // Another job on the same PR heard it too: its record says so, so a
        // report for that job (or a restart) does not announce it again.
        for claim in self.hub.claims().matching(&event.subject) {
            let job = claim.about.as_ref().and_then(|a| job_id_of(&a.subject));
            let Some(rec) = job.and_then(|id| self.mother.jobs.get_mut(id)) else {
                continue;
            };
            let heard = claim.heard.map(|s| s >= jonesy_github::STAGE_MERGED);
            if heard.is_some() && rec.pr_final != Some(true) && rec.pr_final != heard {
                rec.pr_final = heard;
                self.mother.dirty = true;
            }
        }
    }

    /// `job_id`'s PR needs attention, for `reason` (already one clean line).
    /// The job's focus hears it through its claim on the PR, as a change of
    /// the job: `state="pr_needs_attention"` with that reason. Returns whether
    /// there was anyone to tell (a job a verified focus queued).
    pub(super) fn pr_attention(
        &mut self,
        job_id: &str,
        reason: &str,
        now: i64,
    ) -> (bool, Vec<LaneEffect>) {
        let tag = self.job_focus(job_id);
        let mut effects = tag.map_or_else(Vec::new, |tag| self.yield_ready(&tag, now));
        let (routed, more) = self.pr_change(job_id, reason, JobEvent::PrNeedsAttention, now);
        effects.extend(more);
        (routed, effects)
    }

    /// `job_id`'s PR is ready to merge, for `reason`: `state="pr_ready"`,
    /// otherwise as [`State::pr_attention`]. Also true when there is someone to
    /// tell and it may not go now (`Outcome::Later`).
    pub(super) fn pr_ready(
        &mut self,
        job_id: &str,
        reason: &str,
        now: i64,
    ) -> (bool, Vec<LaneEffect>) {
        let (Some(tag), Some(pr)) = (self.job_focus(job_id), self.job_pr(job_id)) else {
            return (false, Vec::new());
        };
        let subject = element::job_subject(job_id);
        if !self.note_ready(&subject, pr, &tag, now) {
            return (true, Vec::new());
        }
        let (routed, effects) = self.pr_change(job_id, reason, JobEvent::PrReady, now);
        if !routed {
            self.ready.remove(&subject);
        }
        (routed, effects)
    }

    /// Where the job is, for a ready notice to wait on. A failed or cancelled
    /// job whose own notice is still held counts as running, so that its
    /// failure reason is not replaced (a held ready notice came after it).
    pub(super) fn job_phase(&self, job_id: &str) -> JobPhase {
        let Some(rec) = self.mother.jobs.get(job_id) else {
            return JobPhase::Unknown;
        };
        let end = match rec.state.as_str() {
            "succeeded" => JobEnd::Succeeded,
            "failed" => JobEnd::Failed,
            "cancelled" => JobEnd::Cancelled,
            _ => return JobPhase::Running,
        };
        if end != JobEnd::Succeeded
            && rec.notice.status == NoticeStatus::Held
            && rec.notice.last_state != Some(JobEvent::PrReady)
        {
            return JobPhase::Running;
        }
        JobPhase::Ended(end)
    }

    /// The focus that queued `job_id`.
    fn job_focus(&self, job_id: &str) -> Option<String> {
        self.mother.jobs.get(job_id)?.focus.clone()
    }

    /// A change of `job_id`'s PR that the authored-PR list worked out.
    fn pr_change(
        &mut self,
        job_id: &str,
        reason: &str,
        change: JobEvent,
        now: i64,
    ) -> (bool, Vec<LaneEffect>) {
        let Some(rec) = self.mother.jobs.get(job_id) else {
            return (false, Vec::new());
        };
        if rec.focus.is_none() {
            return (false, Vec::new());
        }
        // A PR a job reports on has a job's owner, which never holds a plain
        // claim: one here is stale (a fix-up job pushing to a PR that was
        // linked). Released first, the hub's publish would draw it as nothing.
        let subject = source::pr_subject(job_id, rec);
        let effects = self.release_claim(&subject, now);
        let Some(rec) = self.mother.jobs.get(job_id) else {
            return (false, effects);
        };
        let claims = source::claims_saying(job_id, rec, Some(reason));
        let event = Event {
            id: None,
            source: jonesy_github::SOURCE.to_owned(),
            kind: change.kind().to_owned(),
            subject: source::pr_subject(job_id, rec),
            time_ms: now,
            facts: Default::default(),
            content: None,
            waking: change.is_waking(),
            stage: None,
            append: false,
        };
        self.apply(claims, now);
        let routed = self.hub.publish(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            &event,
            now,
        ) > 0;
        (routed, effects)
    }

    /// Watch every GitHub event the relay reports.
    pub(super) fn observe_github(&mut self) -> ObserverId {
        self.hub.observe(relay_source::SUBJECT_PREFIX)
    }

    /// One event from the github-relay. Every observer of the plane is shown
    /// it. A PR's end is also routed to the focuses that claimed the PR, for
    /// the jobs whose PRs the tracker follows ([`State::pr_candidates`]). With
    /// PR routing on, a review, a push or a finished check on a PR a focus
    /// claimed itself is told to it in the PR lane ([`State::route_pr_event`]),
    /// and a PR's end releases that claim.
    pub(super) fn ingest_relay(
        &mut self,
        ev: &RelayEvent,
        now: i64,
    ) -> (Vec<(ObserverId, Observed)>, Vec<LaneEffect>) {
        let mut shown = Vec::new();
        let mut effects = Vec::new();
        for signal in RelaySource.ingest(ev, now) {
            let Signal::Event(event) = signal else {
                continue;
            };
            // The relay's per-delivery id: a redelivery of one webhook is
            // dropped before observers and routing. Staged events carry no
            // id, so the later `hub.publish` in `pr_outcome` is not affected
            // (Jonesy's rule: never `first_report` then `publish` an id'd
            // event).
            debug_assert!(event.stage.is_none() || event.id.is_none());
            if !self.hub.first_report(&event) {
                continue;
            }
            shown.extend(self.hub.observed(&event));
            self.note_pr_push(&event, now);
            effects.extend(self.ready_after_relay(&event, now));
            effects.extend(self.route_review_request(&event, now));
            if event.stage.is_some() {
                // Before the outcome: the hub would route it to the PR lane
                // as an item with no reason and no update.
                effects.extend(self.release_claim(&event.subject, now));
            } else {
                effects.extend(self.route_pr_event(&event, now));
                continue;
            }
            let job_ids: Vec<String> = self
                .pr_candidates(now)
                .unwrap_or_default()
                .into_iter()
                .filter(|c| {
                    self.mother
                        .jobs
                        .get(&c.job_id)
                        .is_some_and(|rec| source::pr_subject(&c.job_id, rec) == event.subject)
                })
                .map(|c| c.job_id)
                .collect();
            if !job_ids.is_empty() {
                self.pr_outcome(&job_ids, &event, now);
            }
        }
        (shown, effects)
    }

    /// The relay reconnected: it buffers nothing, so it may have missed events.
    pub(super) fn relay_gap(&mut self, now: i64) -> Vec<(ObserverId, Observed)> {
        let gap = Signal::Gap {
            source: jonesy_github::SOURCE.to_owned(),
        };
        self.hub.apply(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            vec![gap],
            now,
        )
    }
}

// ── turns, registry, timers and settings ────────────────────────────────────

impl State {
    /// The outcome of handing `lane`'s generation `gen` to `tag`'s session
    /// (`None`: no live session).
    pub(super) fn delivered(
        &mut self,
        tag: &str,
        lane: &str,
        gen: u64,
        outcome: Option<NoticeDelivery>,
        now: i64,
    ) {
        self.hub.delivered(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            tag,
            lane,
            gen,
            outcome.map(Outcome::from),
            now,
        );
    }

    /// `tag`'s PR lane was handed a message with nothing in it (every item
    /// waiting was undrawable): the items that cannot be drawn are taken back,
    /// so they are not handed over again and again.
    pub(super) fn drop_undrawable(&mut self, tag: &str, lane: &str, now: i64) -> Vec<LaneEffect> {
        let drawable: fn(&EventItem) -> bool = match lane {
            PR_LANE => pr_notice::is_drawable,
            REVIEW_LANE => review_request::is_drawable,
            SUBSCRIPTION_LANE => subscription::is_drawable,
            _ => return Vec::new(),
        };
        let subjects: Vec<String> = self
            .hub
            .lane(lane)
            .and_then(|lane| lane.actors().get(tag))
            .map(|actor| {
                actor
                    .bucket
                    .items
                    .iter()
                    .map(|p| &p.item)
                    .filter(|item| !drawable(item))
                    .map(|item| item.subject.clone())
                    .collect()
            })
            .unwrap_or_default();
        let mut effects = Vec::new();
        for subject in subjects {
            effects.extend(self.hub.retract(
                &mut Jobs(
                    &mut self.mother.jobs,
                    &mut self.prs,
                    &mut self.told,
                    &mut self.ready,
                ),
                tag,
                &subject,
                now,
            ));
        }
        effects
    }

    /// Does the PR lane hold nothing for `tag`: no item waiting, no window, no
    /// hold (tests only)?
    #[cfg(test)]
    pub(super) fn pr_lane_idle(&self, tag: &str) -> bool {
        self.hub
            .lane(PR_LANE)
            .and_then(|lane| lane.actors().get(tag))
            .is_none_or(|actor| {
                let bucket = &actor.bucket;
                bucket.items.is_empty() && bucket.window.is_none() && bucket.hold.is_none()
            })
    }

    /// Does the subscription lane hold any registry or once-only bookkeeping
    /// (tests only)?
    #[cfg(test)]
    pub(super) fn subscription_bookkeeping_held(&self) -> bool {
        self.seen_focuses.is_some()
            || !self.faults_reported.is_empty()
            || !self.quiet_warned.is_empty()
    }

    /// Route `item` to `tag` in the PR lane as it is (tests only).
    #[cfg(test)]
    pub(super) fn route_raw_pr_item(&mut self, tag: &str, item: EventItem, now: i64) {
        let subject = item.subject.clone();
        self.prs.insert(
            subject.clone(),
            PrRecord {
                tag: tag.to_owned(),
                status: Status::None,
                at_ms: now,
            },
        );
        let lane = self.hub.lane_mut(PR_LANE).expect("the PR lane");
        lane.route(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            &subject,
            tag,
            None,
            item,
            PR_ATTENTION_KIND.to_owned(),
            true,
            now,
        );
    }

    #[cfg(test)]
    pub(super) fn peer_holds(&self, tag: &str) -> bool {
        self.peers.as_ref().is_some_and(|l| l.holds(tag))
    }

    pub(super) fn observes_peer_messages(&self) -> bool {
        self.peers.is_some()
    }

    /// Watch every peer-message observation.
    pub(super) fn observe_peers(&mut self) -> ObserverId {
        self.hub.observe(peer_traffic::SUBJECT_PREFIX)
    }

    /// A peer message reached `tag`'s session: counted by the loop rule and
    /// audited, and published to observers when its tags can be a subject. A
    /// repeat (same message id to the same focus) is dropped by the ledger's
    /// own memory; the hub's shared repeat memory is never touched (the event
    /// carries no id). A no-op while peer observation is off.
    pub(super) fn on_peer(
        &mut self,
        tag: &str,
        receipt: &PeerReceipt,
        now: i64,
    ) -> Vec<(ObserverId, Observed)> {
        let Some(ledger) = self.peers.as_mut() else {
            return Vec::new();
        };
        if !ledger.first_seen(tag, receipt.msg_id.as_deref()) {
            return Vec::new();
        }
        if receipt.unverified && !self.peer_unverified_logged {
            self.peer_unverified_logged = true;
            tracing::info!(
                "peer message without a verified sender pid: senders will be counted as outside"
            );
        }
        let sender_turn = receipt
            .from
            .as_deref()
            .map_or(TurnKind::None, |from| ledger.sender_turn(from));
        keep_peer_audits(&mut self.extra_audits, ledger.on_receipt(tag, receipt, now));
        let Some(event) = peer_traffic::event_of(tag, receipt, sender_turn, now) else {
            if !self.peer_unpublishable_warned {
                self.peer_unpublishable_warned = true;
                tracing::warn!(
                    "peer messages: a focus tag cannot be a subject; counted and audited, not published"
                );
            }
            return Vec::new();
        };
        self.hub.observed(&event)
    }

    pub(super) fn on_turn(&mut self, tag: &str, event: &TurnEvent, now: i64) -> Vec<LaneEffect> {
        if matches!(event, TurnEvent::Peer(_)) {
            return Vec::new();
        }
        if matches!(event, TurnEvent::SessionStarted) {
            return self.session_started(tag, now);
        }
        if let Some(ledger) = self.peers.as_mut() {
            let hint = match event {
                TurnEvent::Started {
                    author: TurnAuthor::User,
                } => TurnKind::User,
                _ if began_by(event).is_some() => TurnKind::Event,
                _ => TurnKind::Other,
            };
            keep_peer_audits(
                &mut self.extra_audits,
                ledger.on_turn(tag, event, hint, now),
            );
        }
        if self.pr_routing {
            let mark = self.turns.entry(tag.to_owned()).or_default();
            match event {
                TurnEvent::Started { .. } => mark.in_turn = true,
                TurnEvent::Completed | TurnEvent::Exited => {
                    mark.in_turn = false;
                    mark.ended_ms = Some(now);
                }
                // A discarded turn did not run: it opens no self-echo window.
                TurnEvent::Discarded => mark.in_turn = false,
                TurnEvent::Peer(_) | TurnEvent::SessionStarted => {}
            }
        }
        match event {
            TurnEvent::Completed | TurnEvent::Discarded => self.idle.insert(tag.to_owned()),
            _ => self.idle.remove(tag),
        };
        let mut effects = Vec::new();
        // What an exit loses waits again, and is looked at by the next tick.
        if !matches!(event, TurnEvent::Exited) {
            effects.extend(self.expire_ready(Some((tag, event)), now));
        }
        self.before_turn(tag, event, now);
        // Decided before the hub sees the start: it takes the items out of
        // flight.
        let ready_alone = self.is_ready_alone(tag, event);
        if self.is_ready_only_turn(tag, event) {
            self.ready_only_turns.insert(tag.to_owned());
        } else {
            self.ready_only_turns.remove(tag);
        }
        effects.extend(self.hub_turn(tag, began_by(event), turn_of(event), now));
        if ready_alone {
            self.free_turn(tag, event, now);
        }
        if matches!(event, TurnEvent::Exited) {
            // Following ends with the follower's session: what the terminal
            // lane still held for it is never handed to a later session.
            self.terminal_forget(tag, now);
        }
        effects
    }

    /// Is `event` the start of a notice turn that only says PRs are ready to
    /// merge? Every item of its generation (and any older one still untold, so
    /// that doubt counts toward the loop guard) has `ready` as its newest state
    /// and holds nothing to act on: no attention, failure or question, and no
    /// relay entry asking for something.
    fn is_ready_only_turn(&self, tag: &str, event: &TurnEvent) -> bool {
        let TurnEvent::Started {
            author: TurnAuthor::Injected { key, .. },
        } = event
        else {
            return false;
        };
        let delivery = match began_by(event) {
            Some(MAIN_LANE) => Some(self.hub.delivery()),
            Some(PR_LANE) => self.hub.lane(PR_LANE),
            _ => None,
        };
        let (Some(actor), Some(gen)) = (delivery.and_then(|d| d.actors().get(tag)), gen_of(key))
        else {
            return false;
        };
        let mut items = actor
            .bucket
            .inflight
            .iter()
            .filter(|f| f.gen == gen || (!f.told && f.gen < gen))
            .peekable();
        items.peek().is_some()
            && items.all(|f| {
                f.item.states.last().is_some_and(|s| s == PULL_READY)
                    && !f.item.states.iter().any(|s| {
                        s == PR_ATTENTION_KIND
                            || s == JobEvent::Failed.kind()
                            || s == JobEvent::Awaiting.kind()
                    })
                    && !f.item.entries.iter().any(pr_notice::asks_for_action)
            })
    }

    /// `tag`'s session started: what was held because it was not running is
    /// delivered (Quiet still waits for a turn).
    pub(super) fn session_started(&mut self, tag: &str, now: i64) -> Vec<LaneEffect> {
        let mut effects = self.expire_ready(None, now);
        effects.extend(self.hub.session_started(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            tag,
            now,
        ));
        effects
    }

    pub(super) fn on_registry(&mut self, present: &[String], departed: &[String], now: i64) {
        // The hub first: its `drop_all` takes everything waiting for a
        // departed focus, so the releases below find nothing to retract.
        self.hub.on_registry(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            present,
            departed,
            now,
        );
        let gone: Vec<String> = self
            .pr_claims
            .iter()
            .filter(|(_, claim)| departed.contains(&claim.tag))
            .map(|(subject, _)| subject.clone())
            .collect();
        for subject in gone {
            // Called under the session manager's lock: nothing is delivered
            // here. A departed focus's session is gone, so a Withdraw for it
            // would be moot.
            let _ = self.release_claim(&subject, now);
        }
        for tag in departed {
            self.turns.remove(tag);
            if let Some(ledger) = self.peers.as_mut() {
                ledger.forget(tag);
            }
        }
        // Which tags the app has ever named: what tells a subscription's tag
        // that never appeared (a typo) from one a partial push left out.
        if self.subscriptions.is_some() {
            self.seen_focuses
                .get_or_insert_default()
                .extend(present.iter().cloned());
        }
    }

    pub(super) fn tick(&mut self, now: i64) -> (Vec<LaneEffect>, Vec<(ObserverId, Observed)>) {
        self.confirm_restored(None, now);
        if let Some(ledger) = self.peers.as_mut() {
            keep_peer_audits(&mut self.extra_audits, ledger.tick(now));
        }
        let (mut effects, shown) = self.calendar_due(now);
        effects.extend(self.expire_ready(None, now));
        self.prune_ready(now);
        effects.extend(self.hub.tick(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            now,
        ));
        let forgotten = self.mother.forget_absent(now);
        effects.extend(self.apply(forgotten, now));
        self.prs.retain(|_, pr| now - pr.at_ms <= PR_RECORD_MAX_MS);
        // Expired, or its focus is closed (however the hub came to know).
        let delivery = self.hub.delivery();
        let ended: Vec<String> = self
            .pr_claims
            .iter()
            .filter(|(_, claim)| {
                now - claim.asserted_ms > PR_RECORD_MAX_MS || delivery.is_closed(&claim.tag)
            })
            .map(|(subject, _)| subject.clone())
            .collect();
        for subject in ended {
            effects.extend(self.release_claim(&subject, now));
        }
        let (claims, prs) = (&self.pr_claims, &self.prs);
        self.told
            .retain(|subject, _| claims.contains_key(subject) || prs.contains_key(subject));
        (effects, shown)
    }

    /// Watch every calendar announcement.
    pub(super) fn observe_calendar(&mut self) -> ObserverId {
        self.hub.observe(calendar_source::SUBJECT_PREFIX)
    }

    /// A fresh read of an account's calendar: what it makes due is announced
    /// to observers now, and routed to the subscriptions that match. Returns
    /// the effects of what it takes back and the take-backs themselves
    /// (withdrawn and moved subjects).
    ///
    /// Order (the source's contract): what waited through a restart is
    /// confirmed against the read, the source reads, **then** the take-backs
    /// are applied to the subscription lane, and only then is anything
    /// announced, so a moved meeting leaves one message, for the new time. A
    /// no-op while the monitor is off.
    pub(super) fn calendar_read(
        &mut self,
        read: CalendarRead,
        now: i64,
    ) -> (Vec<LaneEffect>, Vec<(ObserverId, Observed)>, ReadOutcome) {
        if self.calendar.is_none() {
            return (Vec::new(), Vec::new(), ReadOutcome::default());
        }
        self.confirm_restored(Some(&read), now);
        let Some(source) = self.calendar.as_mut() else {
            return (Vec::new(), Vec::new(), ReadOutcome::default());
        };
        let outcome = source.read(read);
        let mut effects = self.take_back_subscriptions(&outcome, now);
        let (due_effects, shown) = self.calendar_due(now);
        effects.extend(due_effects);
        (effects, shown, outcome)
    }

    /// Announce what is due: observers, and the subscriptions that match.
    /// Publishing returns no effects (the lane's window delivers on a later
    /// tick), so the effects are those of the take-backs and drops made while
    /// routing; there are none today, but a caller applies whatever it returns.
    fn calendar_due(&mut self, now: i64) -> (Vec<LaneEffect>, Vec<(ObserverId, Observed)>) {
        let Some(source) = self.calendar.as_mut() else {
            return (Vec::new(), Vec::new());
        };
        source.prune(now);
        let events = source.due(now);
        self.calendar_dirty |= source.take_dirty();
        let mut shown = Vec::new();
        for event in events {
            if self.hub.first_report(&event) {
                shown.extend(self.hub.observed(&event));
                self.route_subscriptions(&event, now);
            }
        }
        (Vec::new(), shown)
    }

    /// The switches are one set: the PR and review lanes follow the job lane's.
    pub(super) fn apply_settings(
        &mut self,
        scope: NoticeScope,
        tag: Option<&str>,
        mode: Option<NotifyLevel>,
        enabled: Option<bool>,
        now: i64,
    ) -> Result<Vec<LaneEffect>, SettingsError> {
        let host = &mut Jobs(
            &mut self.mother.jobs,
            &mut self.prs,
            &mut self.told,
            &mut self.ready,
        );
        let mut out = Vec::new();
        match scope {
            NoticeScope::Focus => {
                let (Some(tag), Some(mode)) = (tag.filter(|t| is_tag_like(t)), mode) else {
                    return Err(SettingsError::FocusNeedsTagAndMode);
                };
                for lane in [MAIN_LANE, PR_LANE, REVIEW_LANE, SUBSCRIPTION_LANE] {
                    let Some(delivery) = self.hub.lane_mut(lane) else {
                        continue;
                    };
                    for effect in delivery.set_actor_mode(host, tag, mode.into(), now) {
                        out.push(LaneEffect {
                            lane: lane.to_owned(),
                            effect,
                        });
                    }
                }
            }
            NoticeScope::Global => {
                let Some(enabled) = enabled else {
                    return Err(SettingsError::GlobalNeedsEnabled);
                };
                for lane in [MAIN_LANE, PR_LANE, REVIEW_LANE, SUBSCRIPTION_LANE] {
                    let Some(delivery) = self.hub.lane_mut(lane) else {
                        continue;
                    };
                    for effect in delivery.set_enabled(host, enabled, now) {
                        out.push(LaneEffect {
                            lane: lane.to_owned(),
                            effect,
                        });
                    }
                }
            }
        }
        Ok(out)
    }
}

// ── terminal follow ─────────────────────────────────────────────────────────

impl State {
    /// Follow hands `tag` (the follower) `text` about `terminal_id`: a
    /// delivery, a notice, or both, as follow built it. It is delivered now
    /// unless a message of this lane is running its turn, in which case it
    /// joins what goes when that turn ends.
    pub(super) fn terminal_output(
        &mut self,
        tag: &str,
        terminal_id: &str,
        text: &str,
        now: i64,
    ) -> Vec<LaneEffect> {
        self.terminal_seq += 1;
        let item = terminal_lane::item(terminal_id, self.terminal_seq, text, now);
        let subject = item.subject.clone();
        let host = &mut Jobs(
            &mut self.mother.jobs,
            &mut self.prs,
            &mut self.told,
            &mut self.ready,
        );
        let Some(lane) = self.hub.lane_mut(TERMINAL_LANE) else {
            return Vec::new();
        };
        lane.route(
            host,
            &subject,
            tag,
            None,
            item,
            terminal_lane::OUTPUT_KIND.to_owned(),
            true,
            now,
        );
        // No window: the lane is looked at the moment something is handed over.
        lane.tick(host, now)
            .into_iter()
            .map(|effect| LaneEffect {
                lane: TERMINAL_LANE.to_owned(),
                effect,
            })
            .collect()
    }

    /// `tag` no longer follows `terminal_id`: what waits about it is taken
    /// back (see `Hub::retract`).
    pub(super) fn terminal_retract(
        &mut self,
        tag: &str,
        terminal_id: &str,
        now: i64,
    ) -> Vec<LaneEffect> {
        self.hub.retract(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            tag,
            &terminal_lane::subject(terminal_id),
            now,
        )
    }

    /// `tag` has no live session: what the terminal lane holds for it is
    /// lost, as it always was for a follower whose session is down.
    pub(super) fn terminal_forget(&mut self, tag: &str, now: i64) {
        let subjects: Vec<String> = self
            .hub
            .lane(TERMINAL_LANE)
            .and_then(|lane| lane.actors().get(tag))
            .map(|actor| {
                let bucket = &actor.bucket;
                let waiting = bucket.items.iter().map(|p| &p.item);
                waiting
                    .chain(bucket.inflight.iter().map(|f| &f.item))
                    .map(|item| item.subject.clone())
                    .collect()
            })
            .unwrap_or_default();
        for subject in subjects {
            // Its effects would hand the rest to the same dead session.
            self.hub.retract(
                &mut Jobs(
                    &mut self.mother.jobs,
                    &mut self.prs,
                    &mut self.told,
                    &mut self.ready,
                ),
                tag,
                &subject,
                now,
            );
        }
    }
}

// ── PRs told directly ───────────────────────────────────────────────────────

impl State {
    /// `tag` owns the PR `repo#number` (it opened it itself: no job is
    /// involved), and the PR needs attention, for `reason` (already one clean
    /// line). The focus is told in the PR lane. Returns whether there was
    /// anyone to tell.
    ///
    /// Nothing is claimed here: the caller (the authored-PR list) decides who
    /// owns the PR and claims it ([`State::claim_prs`]). `facts` are what the
    /// reason was composed from; with PR routing on they are noted as told, so
    /// the relay does not say them again.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn pr_notice(
        &mut self,
        tag: &str,
        repo: &str,
        number: u64,
        url: &str,
        reason: &str,
        facts: &PrNoticeFacts,
        now: i64,
    ) -> (bool, Vec<LaneEffect>) {
        if !is_tag_like(tag) || reason.trim().is_empty() {
            return (false, Vec::new());
        }
        let Some(subject) = pr_subject_of(repo, number) else {
            return (false, Vec::new());
        };
        let effects = self.yield_ready(tag, now);
        let item = EventItem {
            facts: pr_notice::facts_of(repo, number, url, reason),
            ..EventItem::new(subject.clone())
        };
        if !self.route_own_pr(tag, &subject, item, PR_ATTENTION_KIND, now) {
            return (false, effects);
        }
        // Noted as told only when the switch did not throw it away.
        if self.pr_routing && !self.route_refused(&subject, now) {
            self.told.entry(subject).or_default().record_summary(facts);
        }
        (true, effects)
    }

    /// `tag`'s own PR `repo#number` is ready to merge: one waking entry of the
    /// PR in the PR lane, routed as a relay update is. Nothing goes into the
    /// told ledger. Also true when it may not go now (`Outcome::Later`).
    pub(super) fn pr_ready_notice(
        &mut self,
        tag: &str,
        repo: &str,
        number: u64,
        url: &str,
        reason: &str,
        now: i64,
    ) -> bool {
        if !is_tag_like(tag) || reason.trim().is_empty() {
            return false;
        }
        let Some(subject) = pr_subject_of(repo, number) else {
            return false;
        };
        if !self.note_ready(&subject, subject.clone(), tag, now) {
            return true;
        }
        let mut item = EventItem {
            facts: pr_notice::update_facts_of(repo, number, url),
            entries: vec![pr_notice::ready_entry(reason, now)],
            ..EventItem::new(subject.clone())
        };
        self.carry_waiting_reason(tag, &subject, &mut item);
        let routed = self.route_own_pr(tag, &subject, item, PULL_READY, now);
        if !routed {
            self.ready.remove(&subject);
        }
        routed
    }

    /// Record `tag` as the owner of `subject` and route `item` to it in the PR
    /// lane as a waking `kind`. `false` when there is no PR lane.
    fn route_own_pr(
        &mut self,
        tag: &str,
        subject: &str,
        item: EventItem,
        kind: &str,
        now: i64,
    ) -> bool {
        self.prs.insert(
            subject.to_owned(),
            PrRecord {
                tag: tag.to_owned(),
                status: Status::None,
                at_ms: now,
            },
        );
        let Some(lane) = self.hub.lane_mut(PR_LANE) else {
            return false;
        };
        lane.route(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            subject,
            tag,
            None,
            item,
            kind.to_owned(),
            true,
            now,
        );
        true
    }

    /// Did the route just made at `now` end in a drop or a "not sent" (a
    /// switch refused it)?
    fn route_refused(&self, subject: &str, now: i64) -> bool {
        self.prs.get(subject).is_some_and(|pr| {
            matches!(pr.status, Status::Dropped | Status::NotSent) && pr.at_ms == now
        })
    }

    /// What became of the notice about `repo#number` handed over at
    /// `since_ms`: its status, or `None` when nothing is known of it.
    pub(super) fn pr_notice_status(
        &self,
        repo: &str,
        number: u64,
        since_ms: i64,
    ) -> Option<Status> {
        let (owner, name) = jonesy_github::split_repo(repo)?;
        let pr = self
            .prs
            .get(&jonesy_github::pull_subject(owner, name, number))?;
        Some(if pr.at_ms >= since_ms {
            pr.status
        } else {
            Status::None
        })
    }

    /// The relay reported `event`. A push to a PR its focus was told about,
    /// made in the turn that notice began, is work the notice caused: it
    /// counts toward the loop guard, so fix, fail, tell, fix cannot run on
    /// without the user. With PR routing on, so is a push to any PR the focus
    /// holds a claim on, a PR a Mother job opened included.
    fn note_pr_push(&mut self, event: &Event, now: i64) {
        if event.kind != jonesy_github::PULL_SYNCHRONIZED {
            return;
        }
        let mut actors: BTreeSet<String> = BTreeSet::new();
        if self.pr_routing {
            actors.extend(
                self.hub
                    .claims()
                    .matching(&event.subject)
                    .map(|claim| claim.actor.clone()),
            );
        }
        if let Some(pr) = self.prs.get(&event.subject) {
            actors.insert(pr.tag.clone());
        }
        let caused: Vec<Signal> = actors
            .into_iter()
            // A turn that was only told a PR is ready caused nothing to guard.
            .filter(|actor| !self.ready_only_turns.contains(actor))
            .map(|actor| Signal::Caused {
                actor,
                at_ms: Some(now),
            })
            .collect();
        self.apply(caused, now);
    }
}

// ── a review requested of the user ──────────────────────────────────────────

impl State {
    /// The user's GitHub login. Kept only when it is one; says whether it was.
    pub(super) fn set_review_login(&mut self, login: &str) -> bool {
        let valid = valid_login(login);
        if valid {
            self.review_login = Some(login.to_owned());
        }
        valid
    }

    /// What the relay reports about a PR, as it concerns Perri (the review
    /// lane). A request naming the user is published on the PR's subject in
    /// the lane; a removal, a review the user submitted, a merge or a close
    /// takes back what waits. Facts only: the title is never read. Nothing
    /// unless the lane exists and the user's login is known.
    fn route_review_request(&mut self, event: &Event, now: i64) -> Vec<LaneEffect> {
        if !self.review_wake {
            return Vec::new();
        }
        // A PR that is over takes back what waits whoever the user is: after a
        // restart, requests kept in the store wait before the login is known.
        if matches!(
            event.kind.as_str(),
            jonesy_github::PULL_MERGED | jonesy_github::PULL_CLOSED
        ) {
            return self.retract_review(event, now);
        }
        let Some(login) = self.review_login.clone() else {
            return Vec::new();
        };
        let text = |key: &str| event.facts.get(key).and_then(|v| v.as_str());
        let mine = text("reviewer").is_some_and(|r| logins_match(r, &login));
        match event.kind.as_str() {
            jonesy_github::REVIEW_REQUESTED if mine => {
                let number = event.facts.get("number").and_then(|v| v.as_u64());
                let (Some(repo), Some(number)) = (text("repo"), number) else {
                    return Vec::new();
                };
                let Some(derived) = review_request::event_of(repo, number, text("author"), now)
                else {
                    return Vec::new();
                };
                self.prs.insert(
                    derived.subject.clone(),
                    PrRecord {
                        tag: BUILTIN_PERRI_TAG.to_owned(),
                        status: Status::None,
                        at_ms: now,
                    },
                );
                self.hub.publish(
                    &mut Jobs(
                        &mut self.mother.jobs,
                        &mut self.prs,
                        &mut self.told,
                        &mut self.ready,
                    ),
                    &derived,
                    now,
                );
                Vec::new()
            }
            jonesy_github::REVIEW_REQUEST_REMOVED if mine => self.retract_review(event, now),
            jonesy_github::REVIEW_SUBMITTED if mine => {
                // Perri's own review is work she caused: it counts toward her
                // loop guard, like a push she made.
                self.apply(
                    vec![Signal::Caused {
                        actor: BUILTIN_PERRI_TAG.to_owned(),
                        at_ms: Some(now),
                    }],
                    now,
                );
                self.retract_review(event, now)
            }
            _ => Vec::new(),
        }
    }

    /// Take back what waits for Perri about the PR `event` is about.
    fn retract_review(&mut self, event: &Event, now: i64) -> Vec<LaneEffect> {
        let Some(rest) = event.subject.strip_prefix("github://") else {
            return Vec::new();
        };
        let subject = format!("{REVIEW_SUBJECT_PREFIX}{rest}");
        self.hub.retract(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            BUILTIN_PERRI_TAG,
            &subject,
            now,
        )
    }
}

// ── subscriptions: claims the user configured ──────────────────────────────

/// The instant of a calendar fact (`%Y-%m-%dT%H:%M:%SZ`), in epoch ms.
fn instant_ms(facts: &jonesy_core::Facts, name: &str) -> Option<i64> {
    let text = facts.get(name)?.as_str()?;
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// Why a restored subscription item was not delivered: its meeting is over or
/// changed (or its subscription is gone), or it is not what this daemon wrote.
const DROP_STALE: &str = "stale";
const DROP_INVALID: &str = "invalid";

fn dropped_audit(tag: &str, reason: &'static str) -> MotherAuditEvent {
    MotherAuditEvent::SubscriptionDropped {
        focus: tag.to_owned(),
        reason,
    }
}

/// `focus` as the store keeps a subscription lane's focus: each item in its
/// stored form (`subscription::stored_form`), never an instruction or an id.
fn stored_subscription_focus(focus: &FocusRecord) -> FocusRecord {
    let mut stored = focus.clone();
    for pending in &mut stored.bucket.items {
        pending.item = subscription::stored_form(&pending.item);
    }
    for flying in &mut stored.bucket.inflight {
        flying.item = subscription::stored_form(&flying.item);
    }
    stored
}

/// The account label of a `calendar://<account>/…` subject.
fn calendar_account_of(subject: &str) -> Option<&str> {
    let rest = subject.strip_prefix(calendar_source::SUBJECT_PREFIX)?;
    rest.split('/')
        .next()
        .filter(|a| calendar_source::valid_account(a))
}

impl State {
    /// The set of subscriptions the user configured is `set` (`rejected` entries
    /// of the file were refused): a removed or changed subscription (by name and
    /// definition) has its claims released and what waits for it taken back (a
    /// message already handed to a busy session is withdrawn); a new or changed
    /// one is claimed. A change that only moves the series ids (same name,
    /// focus, action and series form) releases and takes back only what was
    /// under a removed id, and claims only the added ones: what waits under a
    /// kept id stays. A no-op while `focus_subscriptions` is off.
    pub(super) fn set_subscriptions(
        &mut self,
        set: &SubscriptionSet,
        rejected: usize,
        now: i64,
    ) -> Vec<LaneEffect> {
        let Some(current) = self.subscriptions.take() else {
            return Vec::new();
        };
        let new = set.subscriptions();
        let unchanged =
            |a: &Subscription, b: &Subscription| a.name == b.name && a.definition == b.definition;
        let mut effects = Vec::new();
        for old in current
            .iter()
            .filter(|o| !new.iter().any(|n| unchanged(o, n)))
        {
            let id_only = new
                .iter()
                .find(|n| n.name == old.name && n.same_but_series(old));
            let released: Vec<Signal> = old
                .patterns
                .iter()
                .filter(|p| id_only.is_none_or(|n| !n.patterns.contains(p)))
                .map(|p| Signal::Release {
                    actor: old.focus.clone(),
                    subject: subscription::derived_subject(&old.name, p),
                    about: None,
                })
                .collect();
            effects.extend(self.apply(released, now));
            effects.extend(self.retract_subscription_items(
                &old.focus,
                &old.name,
                |source| id_only.is_none_or(|n| !n.matches(source)),
                now,
            ));
        }
        let claims: Vec<Signal> = new
            .iter()
            .filter(|n| !current.iter().any(|o| unchanged(o, n)))
            .flat_map(|n| {
                let kept = current
                    .iter()
                    .find(|o| o.name == n.name && n.same_but_series(o));
                n.patterns
                    .iter()
                    .filter(move |p| kept.is_none_or(|o| !o.patterns.contains(p)))
                    .map(|p| {
                        Signal::Claim(Claim::new(
                            &n.focus,
                            subscription::derived_subject(&n.name, p),
                        ))
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        effects.extend(self.apply(claims, now));
        self.subscriptions = Some(new.to_vec());
        self.faults_reported
            .retain(|(_, definition)| new.iter().any(|n| &n.definition == definition));
        self.quiet_warned
            .retain(|definition| new.iter().any(|n| &n.definition == definition));
        self.extra_audits
            .push(MotherAuditEvent::SubscriptionsLoaded {
                count: new.len(),
                rejected,
            });
        // What waited through a restart under a subscription that is gone, or
        // that changed (an id-only change included), is never going to be
        // confirmed: it carries the old definition.
        self.drop_unconfirmed();
        effects
    }

    /// What the calendar monitor's series read of one pass showed: warn, once
    /// per subscription per run, that a subscribed series has gone quiet (a log
    /// line and an audit event: tags, indices, cases and counts only). A
    /// subscription that is not quiet is re-armed. Nothing is sent to any
    /// session and the store is not touched. A no-op while
    /// `focus_subscriptions` is off.
    pub(super) fn series_activity(&mut self, read: &SeriesActivityRead) {
        let Some(subs) = self.subscriptions.as_ref() else {
            return;
        };
        for sub in subs {
            match subscription_quiet::assess(sub, read) {
                subscription_quiet::Verdict::Quiet { case, series, past } => {
                    if !self.quiet_warned.insert(sub.definition.clone()) {
                        continue;
                    }
                    match case {
                        QuietCase::PastOnly => tracing::warn!(
                            config_index = sub.index,
                            focus = %sub.focus,
                            case = case.as_str(),
                            series,
                            past,
                            "subscription quiet: its series had instances in the last 31 days and has none in the next 35 days (re-created? add the new series id)"
                        ),
                        QuietCase::None => tracing::warn!(
                            config_index = sub.index,
                            focus = %sub.focus,
                            case = case.as_str(),
                            series,
                            past,
                            "subscription quiet: its series has no instance in the last 31 days or the next 35 days (check the series id)"
                        ),
                    }
                    self.extra_audits.push(MotherAuditEvent::SubscriptionQuiet {
                        focus: sub.focus.clone(),
                        index: sub.index,
                        case: case.as_str(),
                        series,
                        past,
                    });
                }
                subscription_quiet::Verdict::NotQuiet => {
                    self.quiet_warned.remove(&sub.definition);
                }
                subscription_quiet::Verdict::Unknown => {}
            }
        }
    }

    /// Take back what waits (or was handed to a session and not yet written)
    /// in the subscription lane for `focus` under subscription `name`, for each
    /// item whose source subject (the derived subject without the name's
    /// prefix) `take(source)` says to take.
    fn retract_subscription_items(
        &mut self,
        focus: &str,
        name: &str,
        take: impl Fn(&str) -> bool,
        now: i64,
    ) -> Vec<LaneEffect> {
        let prefix = subscription::derived_subject(name, "");
        let subjects: Vec<String> = self
            .hub
            .lane(SUBSCRIPTION_LANE)
            .and_then(|lane| lane.actors().get(focus))
            .map(|actor| {
                let bucket = &actor.bucket;
                let waiting = bucket.items.iter().map(|p| &p.item);
                waiting
                    .chain(bucket.inflight.iter().map(|f| &f.item))
                    .map(|item| item.subject.clone())
                    .filter(|subject| subject.strip_prefix(&prefix).is_some_and(&take))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        subjects
            .iter()
            .flat_map(|subject| {
                self.hub.retract(
                    &mut Jobs(
                        &mut self.mother.jobs,
                        &mut self.prs,
                        &mut self.told,
                        &mut self.ready,
                    ),
                    focus,
                    subject,
                    now,
                )
            })
            .collect()
    }

    /// The subscriptions in force whose pattern covers `subject` (cloned, so
    /// the caller can mutate the state while it works through them).
    fn matching_subscriptions(&self, subject: &str) -> Vec<Subscription> {
        self.subscriptions
            .iter()
            .flatten()
            .filter(|s| s.matches(subject))
            .cloned()
            .collect()
    }

    /// An event of a subscribable source was first reported: each subscription
    /// whose pattern matches it hears it, with its standing instruction filled
    /// from the event's validated facts. A fact that fails its check refuses
    /// that subscription's message (audited by count; no value is kept). A
    /// subscription whose focus is closed publishes nothing. One whose focus no
    /// registry push has ever named is reported once (probably a typo) and
    /// routes like any other: a push that merely omits a focus is no evidence
    /// that it is gone.
    fn route_subscriptions(&mut self, event: &Event, now: i64) {
        for sub in self.matching_subscriptions(&event.subject) {
            if self.hub.delivery().is_closed(&sub.focus) {
                self.report_subscription_fault(&sub, SubscriptionFault::Closed);
                continue;
            }
            let never_seen = self
                .seen_focuses
                .as_ref()
                .is_some_and(|seen| !seen.contains(&sub.focus));
            if never_seen {
                self.report_subscription_fault(&sub, SubscriptionFault::Unseen);
            }
            let Ok(instruction) = sub.action.fill(&event.facts) else {
                self.extra_audits
                    .push(MotherAuditEvent::SubscriptionRefused {
                        focus: sub.focus.clone(),
                        refused: 1,
                    });
                tracing::warn!(
                    config_index = sub.index,
                    "subscription refused: a fact failed validation"
                );
                continue;
            };
            let mut facts = event.facts.clone();
            facts.insert(
                subscription::FACT_SUBSCRIPTION.to_owned(),
                sub.name.clone().into(),
            );
            facts.insert(
                subscription::FACT_INSTRUCTION.to_owned(),
                instruction.into(),
            );
            facts.insert(
                subscription::FACT_DEFINITION.to_owned(),
                sub.definition.clone().into(),
            );
            let derived = Event {
                // The source event's id already passed `first_report`.
                id: None,
                source: event.source.clone(),
                kind: event.kind.clone(),
                subject: subscription::derived_subject(&sub.name, &event.subject),
                time_ms: event.time_ms,
                facts,
                content: None,
                waking: event.waking,
                stage: None,
                append: false,
            };
            self.note_subscription_record(&derived.subject, &sub.focus, now);
            self.hub.publish(
                &mut Jobs(
                    &mut self.mother.jobs,
                    &mut self.prs,
                    &mut self.told,
                    &mut self.ready,
                ),
                &derived,
                now,
            );
        }
    }

    /// Warn and audit, once per subscription per run, that `sub`'s focus is
    /// closed or was never seen. Tags and config indices only.
    fn report_subscription_fault(&mut self, sub: &Subscription, fault: SubscriptionFault) {
        if !self.faults_reported.insert((fault, sub.definition.clone())) {
            return;
        }
        let focus = sub.focus.clone();
        match fault {
            SubscriptionFault::Closed => {
                tracing::warn!(
                    config_index = sub.index,
                    "subscription inert: its focus is not open"
                );
                self.extra_audits
                    .push(MotherAuditEvent::SubscriptionFocusClosed { focus });
            }
            SubscriptionFault::Unseen => {
                tracing::warn!(
                    config_index = sub.index,
                    "subscription focus not seen in the app's focus list"
                );
                self.extra_audits
                    .push(MotherAuditEvent::SubscriptionFocusUnseen { focus });
            }
        }
    }

    /// The hub's record of what became of a subscription item.
    fn note_subscription_record(&mut self, subject: &str, focus: &str, now: i64) {
        self.prs.insert(
            subject.to_owned(),
            PrRecord {
                tag: focus.to_owned(),
                status: Status::None,
                at_ms: now,
            },
        );
    }

    /// A read took back announced instances (`outcome`): what waits about
    /// them, in every subscription that matches, is retracted (a message
    /// already handed to a busy session is withdrawn). The subjects are the
    /// ones the instances were announced on, as the source gives them.
    fn take_back_subscriptions(&mut self, outcome: &ReadOutcome, now: i64) -> Vec<LaneEffect> {
        let mut effects = Vec::new();
        let subjects = outcome.withdrawn.iter().chain(outcome.moved.iter());
        for subject in subjects {
            for sub in self.matching_subscriptions(subject) {
                effects.extend(self.hub.retract(
                    &mut Jobs(
                        &mut self.mother.jobs,
                        &mut self.prs,
                        &mut self.told,
                        &mut self.ready,
                    ),
                    &sub.focus,
                    &subscription::derived_subject(&sub.name, subject),
                    now,
                ));
            }
        }
        effects
    }

    /// What waited through a restart is confirmed before it can be delivered
    /// (the source cannot say what changed while the daemon was down). `read`
    /// is the calendar read just taken, when there is one. For each restored
    /// item:
    ///
    /// * its meeting has started, or it is older than the lane's hold: dropped
    ///   (`stale`);
    /// * no subscription in force has its name and definition: it waits for the
    ///   load (and is dropped `stale` by it if there is none);
    /// * the subscription's focus is not the item's focus, or the item's subject
    ///   is not one the subscription matches: dropped `invalid`;
    /// * `read` is of its account and contains its instance (found by the
    ///   subject the instance derives, never by a stored id) at the same start,
    ///   not cancelled or declined: **rebuilt** from that read and the current
    ///   configuration and routed into the lane (see [`State::confirm`]);
    /// * `read` contains it cancelled, declined or at another start, or is
    ///   complete and covers its start without it: dropped `stale` (a moved
    ///   instance is announced again by the source at its new time);
    /// * otherwise (no read, or an incomplete one that lacks it): it waits.
    fn confirm_restored(&mut self, read: Option<&CalendarRead>, now: i64) {
        if self.unconfirmed.is_empty() {
            return;
        }
        let waiting = std::mem::take(&mut self.unconfirmed);
        let mut invalid = 0usize;
        for u in waiting {
            let verdict = match self.judge_restored(&u, read, now) {
                Verdict::Wait => {
                    self.unconfirmed.push(u);
                    continue;
                }
                Verdict::Drop(reason) => reason,
                Verdict::Confirm(sub, instance, read) => {
                    if self.confirm(&u, &sub, read, instance, now) {
                        continue;
                    }
                    DROP_INVALID
                }
            };
            invalid += usize::from(verdict == DROP_INVALID);
            self.drop_restored(&u, verdict);
        }
        if invalid > 0 {
            tracing::warn!(
                dropped = invalid,
                "restored subscription items failed their checks; dropped"
            );
        }
    }

    /// What `confirm_restored` does with one restored item (see its rules).
    fn judge_restored<'r>(
        &self,
        u: &Unconfirmed,
        read: Option<&'r CalendarRead>,
        now: i64,
    ) -> Verdict<'r> {
        let Some(start) = instant_ms(&u.item.facts, calendar_source::F_START) else {
            return Verdict::Drop(DROP_INVALID);
        };
        if start <= now || now - u.since_ms > subscription::policy().hold_max_ms {
            return Verdict::Drop(DROP_STALE);
        }
        let Some(sub) = self.restored_subscription(&u.item) else {
            // Its subscription is not in force (yet): wait for the load.
            return Verdict::Wait;
        };
        let source = u
            .item
            .subject
            .strip_prefix(&subscription::derived_subject(&sub.name, ""))
            .filter(|s| sub.matches(s))
            .and_then(|s| Some((s, calendar_account_of(s)?)));
        let (Some((source, account)), true) = (source, sub.focus == u.tag) else {
            return Verdict::Drop(DROP_INVALID);
        };
        let Some(read) = read.filter(|r| r.account == account) else {
            return Verdict::Wait;
        };
        let found = read.instances.iter().find(|i| {
            calendar_source::instance_subject(&read.account, i.series_id.as_deref(), &i.instance_id)
                .as_deref()
                == Some(source)
        });
        match found {
            Some(i) if !i.cancelled && !i.declined && i.start_ms == start => {
                Verdict::Confirm(sub, i, read)
            }
            Some(_) => Verdict::Drop(DROP_STALE),
            None if read.skipped == 0 && read.covers.0 <= start && start < read.covers.1 => {
                Verdict::Drop(DROP_STALE)
            }
            None => Verdict::Wait,
        }
    }

    /// The subscription in force that `item` was routed for (its name and
    /// definition), if there is one.
    fn restored_subscription(&self, item: &EventItem) -> Option<Subscription> {
        let text = |key: &str| item.facts.get(key).and_then(|v| v.as_str());
        let (name, definition) = (
            text(subscription::FACT_SUBSCRIPTION)?,
            text(subscription::FACT_DEFINITION)?,
        );
        self.subscriptions
            .iter()
            .flatten()
            .find(|s| s.name == name && s.definition == definition)
            .cloned()
    }

    /// A restored item a read confirmed goes back into the lane, **rebuilt**:
    /// its facts are the calendar source's own for `instance` of `read`, plus
    /// the subscription's name and definition, and its instruction is filled
    /// from `sub`'s template, the one in force now, exactly as the live path
    /// does. Nothing the store held but the three facts it was matched by
    /// reaches the lane.
    ///
    /// This is the only way a restored item enters the lane. The store is not a
    /// source of text: do not add another. Returns false when the facts cannot
    /// be rebuilt or the action cannot be filled (the item is then dropped).
    fn confirm(
        &mut self,
        u: &Unconfirmed,
        sub: &Subscription,
        read: &CalendarRead,
        instance: &calendar_source::CalendarInstance,
        now: i64,
    ) -> bool {
        let Some(lead) = self.calendar.as_ref().map(CalendarSource::lead_minutes) else {
            return false;
        };
        // The announcement's own instant (absent on a legacy item): it must lie
        // in the due rule's window, `start - lead <= at < start`, and not in
        // the future; it is a bounded instant, never other text.
        let announced_at = instant_ms(&u.item.facts, calendar_source::F_ANNOUNCED_AT);
        if u.item.facts.contains_key(calendar_source::F_ANNOUNCED_AT) {
            let in_window = announced_at.is_some_and(|at| {
                at >= instance.start_ms - i64::from(lead) * 60_000
                    && at < instance.start_ms
                    && at <= now
            });
            if !in_window {
                return false;
            }
        }
        let Some(mut facts) =
            calendar_source::facts_of(&read.account, instance, lead, announced_at)
        else {
            return false;
        };
        let Ok(instruction) = sub.action.fill(&facts) else {
            return false;
        };
        facts.insert(
            subscription::FACT_SUBSCRIPTION.to_owned(),
            sub.name.clone().into(),
        );
        facts.insert(
            subscription::FACT_INSTRUCTION.to_owned(),
            instruction.into(),
        );
        facts.insert(
            subscription::FACT_DEFINITION.to_owned(),
            sub.definition.clone().into(),
        );
        let subject = u.item.subject.clone();
        let item = EventItem {
            facts,
            ..EventItem::new(subject.clone())
        };
        self.note_subscription_record(&subject, &u.tag, now);
        let Some(lane) = self.hub.lane_mut(SUBSCRIPTION_LANE) else {
            return false;
        };
        lane.route(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            &subject,
            &u.tag,
            None,
            item,
            calendar_source::STARTING_SOON.to_owned(),
            true,
            now,
        );
        true
    }

    /// A restored item that was not delivered is dropped (audited by count).
    fn drop_restored(&mut self, u: &Unconfirmed, reason: &'static str) {
        self.extra_audits.push(dropped_audit(&u.tag, reason));
    }

    /// Drop every restored item whose subscription (by name and definition)
    /// is not in force.
    fn drop_unconfirmed(&mut self) {
        for u in std::mem::take(&mut self.unconfirmed) {
            if self.restored_subscription(&u.item).is_some() {
                self.unconfirmed.push(u);
            } else {
                self.drop_restored(&u, DROP_STALE);
            }
        }
    }

    /// Route `event` to the subscriptions that match it, without the source's
    /// own validation (tests only).
    #[cfg(test)]
    pub(super) fn publish_raw(&mut self, event: Event, now: i64) {
        if self.hub.first_report(&event) {
            self.route_subscriptions(&event, now);
        }
    }
}

// ── what the app sees ───────────────────────────────────────────────────────

impl State {
    pub(super) fn focus_states(&self, now: i64) -> Vec<FocusNoticeState> {
        self.hub
            .delivery()
            .actor_states(now)
            .into_iter()
            .map(|a| FocusNoticeState {
                tag: a.actor,
                mode: a.mode.into(),
                held: a.held.map(|h| HeldSummary {
                    count: h.count,
                    reason: h.reason.into(),
                }),
                chain_held: a.chain_held,
                wakes_by_day: a.wakes_by_day,
            })
            .collect()
    }
}

// ── claims on PRs, and what the relay reports about them ────────────────────

/// A claim's `asserted_ms` is written to the store at most this often when
/// nothing else about it changed. The in-memory value advances only when it is
/// written, so it always equals the stored one: after a restart a claim is
/// never judged older than it was, and expiry comes at most this much early.
const CLAIM_REWRITE_MS: i64 = 60 * 60 * 1000;

fn pr_subject_of(repo: &str, number: u64) -> Option<String> {
    let (owner, name) = jonesy_github::split_repo(repo)?;
    Some(jonesy_github::pull_subject(owner, name, number))
}

impl State {
    /// The authored-PR list was read. `claims` are the open PRs a focus owns
    /// itself (`Linked`, `OnBranch`): each is claimed by its focus, and one
    /// claimed by another focus is taken from it. `unclaimed` are PRs the list
    /// says nobody owns that way now (another kind of owner, no longer open):
    /// any plain claim on them is released. A PR in neither is left as it is:
    /// the list can be partial.
    pub(super) fn claim_prs(
        &mut self,
        claims: &[PrClaim],
        unclaimed: &[(String, u64)],
        now: i64,
    ) -> Vec<LaneEffect> {
        let mut effects = Vec::new();
        if !self.pr_routing {
            return effects;
        }
        for (repo, number) in unclaimed {
            if let Some(subject) = pr_subject_of(repo, *number) {
                effects.extend(self.release_claim(&subject, now));
            }
        }
        for claim in claims {
            if !is_tag_like(&claim.tag) || self.hub.delivery().is_closed(&claim.tag) {
                continue;
            }
            let Some(subject) = pr_subject_of(&claim.repo, claim.number) else {
                continue;
            };
            let head8 = claim.head8.as_deref().and_then(pr_claims::head8_of);
            if self
                .pr_claims
                .get(&subject)
                .is_some_and(|held| held.tag != claim.tag)
            {
                effects.extend(self.release_claim(&subject, now));
            }
            match self.pr_claims.get_mut(&subject) {
                Some(held) => {
                    let mut changed = false;
                    if let Some(head) = head8 {
                        if held.head8.as_deref() == Some(head.as_str()) {
                            changed |= !held.relay_superseded.is_empty();
                            held.relay_superseded.clear();
                        } else if !held.relay_superseded.contains(&head) {
                            // A head the relay did not supersede: taken. One it
                            // did is a snapshot read before that push: ignored.
                            held.head8 = Some(head);
                            held.relay_superseded.clear();
                            changed = true;
                        }
                    }
                    if now - held.asserted_ms > CLAIM_REWRITE_MS {
                        held.asserted_ms = now;
                        changed = true;
                    }
                    self.claims_dirty |= changed;
                }
                None => {
                    self.pr_claims.insert(
                        subject.clone(),
                        PrClaimRecord {
                            tag: claim.tag.clone(),
                            repo: claim.repo.clone(),
                            number: claim.number,
                            head8,
                            author: None,
                            relay_superseded: Vec::new(),
                            asserted_ms: now,
                        },
                    );
                    self.claims_dirty = true;
                }
            }
            effects.extend(self.apply(vec![Signal::Claim(Claim::new(&claim.tag, &subject))], now));
        }
        effects
    }

    /// What was told about `repo#number` already, for the list to leave out.
    pub(super) fn pr_told(&self, repo: &str, number: u64) -> PrTold {
        pr_subject_of(repo, number)
            .and_then(|subject| self.told.get(&subject))
            .map(Ledger::told)
            .unwrap_or_default()
    }

    /// The plain claim on `subject` (about nothing) is over: it is released,
    /// and so is what was told about it. What still waits for the old owner
    /// about the PR is taken back (the effects withdraw a message already
    /// handed to its session).
    fn release_claim(&mut self, subject: &str, now: i64) -> Vec<LaneEffect> {
        let Some(held) = self.pr_claims.remove(subject) else {
            return Vec::new();
        };
        // First, so that a ready notice is "later" (another owner may be told),
        // not dropped.
        let mut effects = self.take_back_ready_about(subject, now);
        self.told.remove(subject);
        self.claims_dirty = true;
        let mut signals = vec![Signal::Release {
            actor: held.tag.clone(),
            subject: subject.to_owned(),
            about: None,
        }];
        // Releasing names no "about", so it also took the focus's claim on
        // the same PR about a job it queued. That one is the job's: give it back.
        for (id, rec) in &self.mother.jobs {
            if rec.focus.as_deref() == Some(held.tag.as_str())
                && source::pr_subject(id, rec) == subject
            {
                signals.extend(source::claims_of(id, rec));
            }
        }
        effects.extend(self.apply(signals, now));
        effects.extend(self.hub.retract(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            &held.tag,
            subject,
            now,
        ));
        effects
    }

    /// Every plain claim `tag` holds is over (its focus is closed).
    fn release_claims_of(&mut self, tag: &str, now: i64) -> Vec<LaneEffect> {
        let subjects: Vec<String> = self
            .pr_claims
            .iter()
            .filter(|(_, claim)| claim.tag == tag)
            .map(|(subject, _)| subject.clone())
            .collect();
        subjects
            .iter()
            .flat_map(|subject| self.release_claim(subject, now))
            .collect()
    }

    /// The PR subjects `event` is about, among those a focus claimed: the PR
    /// itself, or for a check result reported on a commit, the PR whose head
    /// it is.
    fn claimed_subjects(&self, event: &Event) -> Vec<String> {
        if self.pr_claims.contains_key(&event.subject) {
            return vec![event.subject.clone()];
        }
        let text = |key: &str| event.facts.get(key).and_then(|v| v.as_str());
        match (event.kind.as_str(), text("repo"), text("head_sha")) {
            (jonesy_github::CI_COMPLETED, Some(repo), Some(sha)) => {
                pr_claims::claims_for_commit(&self.pr_claims, repo, sha)
            }
            _ => Vec::new(),
        }
    }

    /// Route one relay event, not an end, to the focus that claimed its PR: a
    /// review, a push or a finished check, as a one-entry item of the PR in the
    /// PR lane (never the hub's `publish`, which would also hand it to a focus
    /// that only follows the PR because of a job). Facts decide everything;
    /// the PR title is never looked at.
    fn route_pr_event(&mut self, event: &Event, now: i64) -> Vec<LaneEffect> {
        if !self.pr_routing {
            return Vec::new();
        }
        self.claimed_subjects(event)
            .iter()
            .flat_map(|subject| self.route_to_claim(subject, event, now))
            .collect()
    }

    /// An update replaces the item's facts, so the summary's reason is carried
    /// as a fact: a message that replaces the unwritten summary keeps it. It is
    /// drawn only where the item's states include the summary's, never in an
    /// update-only message.
    fn carry_waiting_reason(&self, tag: &str, subject: &str, item: &mut EventItem) {
        let Some(actor) = self
            .hub
            .lane(PR_LANE)
            .and_then(|lane| lane.actors().get(tag))
        else {
            return;
        };
        let bucket = &actor.bucket;
        let waiting = bucket.items.iter().find(|p| p.item.subject == subject);
        // One subject can have an untold entry in more than one generation: the
        // newest holds the reason last given.
        let inflight = bucket
            .inflight
            .iter()
            .filter(|f| !f.told && f.item.subject == subject)
            .max_by_key(|f| f.gen);
        if let Some(older) = waiting.map(|p| &p.item).or(inflight.map(|f| &f.item)) {
            pr_notice::carry_reason(item, older);
        }
    }

    fn route_to_claim(&mut self, subject: &str, event: &Event, now: i64) -> Vec<LaneEffect> {
        let text = |key: &str| {
            event
                .facts
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|v| !v.is_empty())
        };
        // What the claim learns from the event; a check is judged against the
        // head the claim had before it.
        let (held, learned) = {
            let Some(held) = self.pr_claims.get_mut(subject) else {
                return Vec::new();
            };
            let before = held.clone();
            if let Some(author) = text("author") {
                if held.author.as_deref() != Some(author) {
                    held.author = Some(author.to_owned());
                }
            }
            if matches!(
                event.kind.as_str(),
                jonesy_github::PULL_SYNCHRONIZED | jonesy_github::PULL_OPENED
            ) {
                if let Some(head) = pr_claims::event_head8(event) {
                    held.move_head(head);
                }
            }
            let learned = *held != before;
            (before, learned)
        };
        self.claims_dirty |= learned;
        let mark = self.turns.get(&held.tag).copied();
        let decision = pr_claims::decide(event, &held, mark.as_ref(), self.told.get(subject), now);
        let (entry, waking) = match decision {
            Decision::Tell { entry, waking } => (entry, waking),
            Decision::Covered { entry } => {
                self.told
                    .entry(subject.to_owned())
                    .or_default()
                    .record(&entry);
                return Vec::new();
            }
            _ => return Vec::new(),
        };
        // Before the item is made: it carries over what still waits.
        let effects = if pr_notice::asks_for_action(&entry) {
            self.yield_ready(&held.tag, now)
        } else {
            Vec::new()
        };
        let repo = text("repo").unwrap_or(held.repo.as_str()).to_owned();
        let url = format!("https://github.com/{repo}/pull/{}", held.number);
        let mut item = EventItem {
            facts: pr_notice::update_facts_of(&repo, held.number, &url),
            entries: vec![entry.clone()],
            ..EventItem::new(subject)
        };
        self.carry_waiting_reason(&held.tag, subject, &mut item);
        match self.prs.get_mut(subject) {
            Some(record) => record.tag = held.tag.clone(),
            None => {
                self.prs.insert(
                    subject.to_owned(),
                    PrRecord {
                        tag: held.tag.clone(),
                        status: Status::None,
                        at_ms: now,
                    },
                );
            }
        }
        let Some(lane) = self.hub.lane_mut(PR_LANE) else {
            return effects;
        };
        lane.route(
            &mut Jobs(
                &mut self.mother.jobs,
                &mut self.prs,
                &mut self.told,
                &mut self.ready,
            ),
            subject,
            &held.tag,
            None,
            item,
            entry.kind.clone(),
            waking,
            now,
        );
        // Told, or on its way, unless a switch just threw it away.
        if !self.route_refused(subject, now) {
            self.told
                .entry(subject.to_owned())
                .or_default()
                .record(&entry);
        }
        effects
    }
}

#[cfg(test)]
mod turn_of_tests {
    use super::*;

    #[test]
    fn a_peer_receipt_maps_to_an_other_start_and_never_panics() {
        let receipt = PeerReceipt {
            from: None,
            msg_id: None,
            bytes: 0,
            hops: 0,
            began_turn: false,
            unverified: false,
        };
        assert_eq!(
            turn_of(&TurnEvent::Peer(receipt)),
            Turn::Started {
                author: Author::Other
            }
        );
    }
}
