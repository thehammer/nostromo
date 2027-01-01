//! [`PerriAuto`], the service: it holds the permission, answers the engine's
//! gate, considers each new decision and follows what its posts came to.
//!
//! One task ([`PerriAuto::spawn`]) does it all in order: one decision at a time,
//! oldest first, and the next one only once GitHub's answer to the last is in,
//! so a trip takes effect before another review is sent.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::{broadcast, watch};

use super::audit::{AuditEvent, AuditLog, AuditRow};
use super::card::{card_of, device_arm, AutoCard, DeviceArmFacts};
use super::github::pr_facts;
use super::policy::{consider, in_scope, is_own, Consider, HostFacts, PrFacts};
use super::store::{AutoStore, Ending, Outcome, StoreError};
use super::{
    scope_digest, AutoSetError, AutoState, AutoStatus, By, ByKind, Clock, HostEgress, Lapse, Trip,
    Unavailable,
};
use crate::data::perri_decisions::post::PostEventTrigger;
use crate::data::perri_decisions::store::TransitionError;
use crate::data::perri_decisions::{
    review_digest, review_for, Answer, AutoAnswerResult, AutoGate, AutoSkip, DecisionState, Engine,
    PerriDecision, PostEvent, PrResult, Recommendation,
};
use crate::data::perri_queue::{PrQueueItem, PrQueueSnapshot};
use crate::ipc::act::activity_log::ActivityLog;
use crate::ipc::act::perri::PERRI_TAG;
use crate::ipc::act::{ActivityEntry, ActivityKind};
use crate::ipc::protocol::ServerMsg;

/// The longest the service sleeps between looks at its deadlines. tokio's clock
/// stops while the Mac sleeps; the wall clock does not.
const TICK: Duration = Duration::from_secs(60);
/// How often the token's login is asked for while GitHub has not said.
const LOGIN_RETRY: Duration = Duration::from_secs(60);

/// What the service is built from.
pub struct PerriAutoDeps {
    pub state_root: PathBuf,
    /// This Mac's name: `by.name` for its own person and its local processes.
    pub host: String,
    pub egress: HostEgress,
    pub perri_enabled: bool,
    pub clock: Arc<dyn Clock>,
}

type FollowerTx = UnboundedSender<ServerMsg>;

/// Auto mode on this Mac. Share it behind an `Arc`.
pub struct PerriAuto {
    store: AutoStore,
    audit: AuditLog,
    host: String,
    egress: HostEgress,
    perri_enabled: bool,
    clock: Arc<dyn Clock>,
    engine: OnceLock<Arc<Engine>>,
    /// The engine's outcomes, subscribed before its start-up reconcile.
    events: Mutex<Option<broadcast::Receiver<PostEvent>>>,
    queue: Mutex<Option<watch::Receiver<Option<PrQueueSnapshot>>>>,
    /// The "Perri from devices" switch.
    device_switch: Mutex<Option<watch::Receiver<bool>>>,
    activity: Mutex<Option<Arc<ActivityLog>>>,
    changed: watch::Sender<u64>,
    followers: Mutex<HashMap<String, FollowerTx>>,
}

impl PerriAuto {
    /// Load the permission. A permission given under other rules lapses here.
    pub fn open(deps: PerriAutoDeps) -> Arc<Self> {
        let store = AutoStore::open(&deps.state_root, Arc::clone(&deps.clock));
        Self::with_store(deps, store)
    }

    /// [`Self::open`] with another rules version (tests of a bump).
    #[doc(hidden)]
    pub fn open_with_rules(deps: PerriAutoDeps, rules_version: u32) -> Arc<Self> {
        let store =
            AutoStore::open_with_rules(&deps.state_root, Arc::clone(&deps.clock), rules_version);
        Self::with_store(deps, store)
    }

    fn with_store(deps: PerriAutoDeps, store: AutoStore) -> Arc<Self> {
        let now = time_of(deps.clock.now_ms());
        let auto = Arc::new(PerriAuto {
            audit: AuditLog::open(&deps.state_root, now),
            store,
            host: deps.host,
            egress: deps.egress,
            perri_enabled: deps.perri_enabled,
            clock: deps.clock,
            engine: OnceLock::new(),
            events: Mutex::default(),
            queue: Mutex::default(),
            device_switch: Mutex::default(),
            activity: Mutex::default(),
            changed: watch::Sender::new(0),
            followers: Mutex::default(),
        });
        if auto.store.rules_changed() {
            auto.lapse(Lapse::RulesChanged);
        }
        auto
    }

    /// The engine whose gate this is. Call it before the engine reconciles, so
    /// what that finds is recorded too.
    pub fn attach_engine(&self, engine: &Arc<Engine>) {
        if self.engine.set(Arc::clone(engine)).is_ok() {
            *lock(&self.events) = Some(engine.store().subscribe_events());
        }
    }

    /// Perri's queue, for whether the operator reviewed a head already.
    pub fn attach_queue(&self, queue: watch::Receiver<Option<PrQueueSnapshot>>) {
        *lock(&self.queue) = Some(queue);
    }

    /// The "Perri from devices" switch, for `device_arm`. Call it before
    /// [`Self::spawn`], which tells of its changes.
    pub fn attach_device_switch(&self, switch: watch::Receiver<bool>) {
        *lock(&self.device_switch) = Some(switch);
    }

    /// This Mac's own Device activity log.
    pub fn attach_activity(&self, log: Arc<ActivityLog>) {
        *lock(&self.activity) = Some(log);
    }

    #[doc(hidden)]
    pub fn store(&self) -> &AutoStore {
        &self.store
    }

    /// Is Perri set up on this Mac? Only then is there a card to show.
    pub fn perri_enabled(&self) -> bool {
        self.perri_enabled
    }

    /// This Mac's name.
    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn egress(&self) -> HostEgress {
        self.egress
    }

    fn login(&self) -> Option<String> {
        self.engine.get()?.pinned_login()
    }

    // ── reads ─────────────────────────────────────────────────────────────────

    /// Why it cannot be turned on here now.
    fn unavailable(&self) -> Option<Unavailable> {
        if !self.perri_enabled {
            Some(Unavailable::PerriDisabled)
        } else if self.login().is_none() {
            Some(Unavailable::NoLogin)
        } else {
            None
        }
    }

    /// The whole state, for local peers.
    pub fn state(&self) -> AutoState {
        let s = self.store.snapshot();
        // A permission that is on stays on while GitHub is slow to say who the
        // token is; with Perri turned off here it is not.
        let why = self
            .unavailable()
            .filter(|w| *w == Unavailable::PerriDisabled || !s.status.is_armed());
        let state = match why {
            Some(_) => AutoStatus::Unavailable,
            None => s.status,
        };
        AutoState {
            state,
            why_unavailable: why,
            trip: s.trip,
            lapse: s.lapse,
            armed_at_ms: s.armed_at_ms,
            confirmed_at_ms: s.confirmed_at_ms,
            reconfirm_due_at_ms: s.reconfirm_due_at_ms,
            lapses_at_ms: s.lapses_at_ms,
            ended_at_ms: s.ended_at_ms,
            armed_by: s.armed_by,
            ended_by: s.ended_by,
            posts_since_armed: s.posts_since_armed,
            last_post_at_ms: s.last_post_at_ms,
            rules_version: self.store.rules_version(),
            scope_digest: scope_digest(self.store.rules_version()),
            configured_at_mac: s.configured_at_mac,
            account: self.login().unwrap_or_default(),
            host_egress: self.egress,
            device_arm: device_arm(&DeviceArmFacts {
                egress: self.egress,
                perri_from_devices: lock(&self.device_switch)
                    .as_ref()
                    .is_some_and(|s| *s.borrow()),
                perri_enabled: self.perri_enabled,
                configured_at_mac: s.configured_at_mac,
                state,
            }),
        }
    }

    /// What a device may see of it; `None` when Perri is not set up here.
    pub fn card(&self) -> Option<AutoCard> {
        self.perri_enabled.then(|| card_of(&self.state()))
    }

    /// The `perri_auto_state` frame.
    pub fn frame(&self, request_id: Option<String>, error: Option<AutoSetError>) -> ServerMsg {
        ServerMsg::PerriAutoState {
            request_id,
            // A peer refused an arm is told nothing else.
            auto: (error != Some(AutoSetError::NotOperatorApp)).then(|| self.state()),
            error,
        }
    }

    /// The audit's newest rows, without any grant.
    pub fn log(&self, since_ms: Option<i64>, limit: u16) -> Vec<AuditRow> {
        self.audit.query(since_ms, limit)
    }

    /// A signal that moves whenever [`Self::state`] may have changed.
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// An operator-app connection is told every change from now on.
    pub fn follow(&self, conn_key: &str, tx: &FollowerTx) {
        lock(&self.followers).insert(conn_key.to_string(), tx.clone());
    }

    fn notify(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
        let mut followers = lock(&self.followers);
        if !followers.is_empty() {
            let frame = self.frame(None, None);
            followers.retain(|_, tx| tx.send(frame.clone()).is_ok());
        }
    }

    // ── turning it on and off ─────────────────────────────────────────────────

    /// Turn it on as `by`, who agreed to the rules `digest` names. The caller
    /// has checked that `by` may: the operator app with its nonce, or a
    /// device's signed verb on a personal Mac.
    pub fn arm(&self, by: By, digest: &str) -> Result<(), ArmError> {
        if self.unavailable().is_some() {
            return Err(ArmError::Unavailable);
        }
        self.check_scope(digest)?;
        if by.kind == ByKind::Device && self.egress != HostEgress::Personal {
            return Err(ArmError::Unavailable);
        }
        if !self.audit.writable() {
            return Err(ArmError::SaveFailed);
        }
        let login = self.login().ok_or(ArmError::Unavailable)?;
        let grant = self.store.arm(by.clone(), &login)?;
        self.announce(AuditEvent::Armed, ActivityKind::AutoModeOn, by, Some(grant));
        Ok(())
    }

    /// Keep it on as `by`, who agreed again to the rules `digest` names.
    pub fn reconfirm(&self, by: By, digest: &str) -> Result<(), ArmError> {
        if self.unavailable() == Some(Unavailable::PerriDisabled) {
            return Err(ArmError::Unavailable);
        }
        self.check_scope(digest)?;
        if by.kind == ByKind::Device {
            if self.egress != HostEgress::Personal {
                return Err(ArmError::Unavailable);
            }
            if !self.store.snapshot().configured_at_mac {
                return Err(ArmError::NotConfiguredAtMac);
            }
        }
        if !self.audit.writable() {
            return Err(ArmError::SaveFailed);
        }
        let grant = self.store.reconfirm()?;
        self.announce(
            AuditEvent::Reconfirmed,
            ActivityKind::AutoModeReconfirmed,
            by,
            Some(grant),
        );
        Ok(())
    }

    fn check_scope(&self, digest: &str) -> Result<(), ArmError> {
        if digest == scope_digest(self.store.rules_version()) {
            Ok(())
        } else {
            Err(ArmError::ScopeChanged)
        }
    }

    /// Turn it off as `by`: nothing new is posted from here on. Already off is
    /// `Ok(false)` and records nothing.
    pub fn off(&self, by: By) -> Result<bool, AutoSetError> {
        let grant = self.store.current_grant();
        let ended = self.store.off(by.clone());
        if ended == Ok(Ending::Ended) {
            self.record_by_hand(AuditEvent::TurnedOff, ActivityKind::AutoModeOff, by, grant);
        }
        if ended != Ok(Ending::AlreadyEnded) {
            self.notify();
        }
        ended
            .map(|e| e == Ending::Ended)
            .map_err(|_| AutoSetError::SaveFailed)
    }

    fn trip(&self, why: Trip) {
        let grant = self.store.current_grant();
        let ended = self.store.trip(why);
        self.after_self_end(ended, grant, Some(why), None);
    }

    fn lapse(&self, why: Lapse) {
        let grant = self.store.current_grant();
        let ended = self.store.lapse(why);
        self.after_self_end(ended, grant, None, Some(why));
    }

    fn after_self_end(
        &self,
        ended: Result<Ending, StoreError>,
        grant: Option<String>,
        trip: Option<Trip>,
        lapse: Option<Lapse>,
    ) {
        if ended == Ok(Ending::Ended) {
            self.record_self_end(grant, trip, lapse);
        }
        if ended != Ok(Ending::AlreadyEnded) {
            self.notify();
        }
    }

    fn record_self_end(&self, grant: Option<String>, trip: Option<Trip>, lapse: Option<Lapse>) {
        let (event, by, activity, reason) = match (trip, lapse) {
            (Some(t), _) => (
                AuditEvent::Tripped,
                ByKind::Trip,
                ActivityKind::AutoModeTripped,
                t.as_str(),
            ),
            (None, Some(l)) => (
                AuditEvent::Lapsed,
                ByKind::Lapse,
                ActivityKind::AutoModeLapsed,
                l.as_str(),
            ),
            (None, None) => return,
        };
        tracing::info!(code = reason, "perri auto mode turned itself off");
        self.record_permission(event, By::new(by, ""), grant, Some(reason));
        self.write_activity(activity, "", None);
    }

    // ── records ───────────────────────────────────────────────────────────────

    fn now(&self) -> DateTime<Utc> {
        time_of(self.clock.now_ms())
    }

    fn record(&self, rows: &[AuditRow]) {
        if !rows.is_empty() && self.audit.append(rows).is_err() {
            tracing::warn!(
                rows = rows.len(),
                "perri auto mode: the audit could not be written"
            );
        }
    }

    fn record_permission(
        &self,
        event: AuditEvent,
        by: By,
        grant_id: Option<String>,
        reason: Option<&str>,
    ) {
        self.record(&[AuditRow {
            by: Some(by),
            grant_id,
            rules_version: Some(self.store.rules_version()),
            reason: reason.map(str::to_owned),
            ..AuditRow::new(self.now(), event)
        }]);
    }

    /// The audit row and the Device activity line for what `by` did to the
    /// permission.
    fn record_by_hand(
        &self,
        event: AuditEvent,
        activity: ActivityKind,
        by: By,
        grant_id: Option<String>,
    ) {
        self.record_permission(event, by.clone(), grant_id, None);
        self.activity_by(activity, &by);
    }

    /// [`Self::record_by_hand`], then tell everyone who is watching.
    fn announce(
        &self,
        event: AuditEvent,
        activity: ActivityKind,
        by: By,
        grant_id: Option<String>,
    ) {
        self.record_by_hand(event, activity, by, grant_id);
        self.notify();
    }

    /// A Device activity line for `by`. A device's own verb already has its
    /// lines, written by the act executor with the device's id.
    fn activity_by(&self, kind: ActivityKind, by: &By) {
        if by.kind != ByKind::Device {
            self.write_activity(kind, &by.name, None);
        }
    }

    fn write_activity(&self, kind: ActivityKind, who: &str, focus_label: Option<String>) {
        let Some(log) = lock(&self.activity).clone() else {
            return;
        };
        log.append(&ActivityEntry {
            ts: self.now(),
            device_id: String::new(),
            device_name: who.to_string(),
            host: self.host.clone(),
            tag: PERRI_TAG.to_string(),
            focus_label,
            kind,
            action_id: String::new(),
            result: None,
            reason: None,
            suppressed: 0,
            image_count: 0,
            image_bytes: 0,
            op: None,
            agent: None,
        });
    }

    /// Say on the card and in the audit why `d` is left to a person. `false`,
    /// and nothing audited, when someone answered it meanwhile. A reason the
    /// card could not save is audited all the same.
    fn skip(&self, engine: &Engine, d: &PerriDecision, why: AutoSkip) -> bool {
        match engine.store().set_auto_skip(&d.id, why) {
            Ok(()) | Err(TransitionError::SaveFailed) => {}
            Err(_) => return false,
        }
        self.record_skipped(d, why);
        true
    }

    /// A `skipped` row for each PR of `d`.
    fn record_skipped(&self, d: &PerriDecision, why: AutoSkip) {
        let now = self.now();
        let rows: Vec<AuditRow> = d
            .prs
            .iter()
            .map(|pr| AuditRow {
                reason: Some(why.as_str().to_string()),
                ..AuditRow::about(now, AuditEvent::Skipped, d, pr)
            })
            .collect();
        self.record(&rows);
    }

    /// The "authored by you" line, for the PRs of `d` that are `me`'s only.
    fn log_own_prs(&self, me: &str, d: &PerriDecision, facts: &[PrFacts]) {
        for (i, pr) in d.prs.iter().enumerate() {
            if is_own(me, pr, facts.get(i)) {
                self.write_activity(
                    ActivityKind::AutoSkippedOwnPr,
                    "",
                    Some(label(&pr.repo, pr.number)),
                );
            }
        }
    }

    // ── the runner ────────────────────────────────────────────────────────────

    /// Start considering decisions, following outcomes and watching the clock.
    /// Every decision that exists now is left alone (auto mode is never
    /// retroactive). Call it once, after the engine reconciled.
    pub fn spawn(self: &Arc<Self>) -> Option<tokio::task::JoinHandle<()>> {
        let engine = Arc::clone(self.engine.get()?);
        let events = lock(&self.events).take()?;
        let changes = engine.store().subscribe_changes();
        let seen = engine.store().list().into_iter().map(|d| d.id).collect();
        let runner = Runner {
            auto: Arc::clone(self),
            engine,
            events,
            changes,
            seen,
        };
        Some(tokio::spawn(runner.run()))
    }

    /// The timers' work: an ending that could not be saved, then a lapse that
    /// is due, then a state that changed with the clock alone.
    fn tick(&self, last: &mut AutoStatus) {
        let grant = self.store.current_grant();
        if let Some((by, trip, lapse)) = self.store.retry_held() {
            if trip.is_none() && lapse.is_none() {
                self.record_by_hand(AuditEvent::TurnedOff, ActivityKind::AutoModeOff, by, grant);
            } else {
                self.record_self_end(grant, trip, lapse);
            }
            self.notify();
        }
        let s = self.store.snapshot();
        if s.status == AutoStatus::Lapsed && s.ended_at_ms.is_none() {
            self.lapse(Lapse::NotReconfirmed);
        } else if s.status != *last {
            self.notify();
        }
        *last = self.store.snapshot().status;
    }

    fn until_next_look(&self) -> Duration {
        let left = self
            .store
            .next_deadline_ms()
            .map(|at| at.saturating_sub(self.clock.now_ms()).max(0) as u64);
        left.map_or(TICK, |ms| Duration::from_millis(ms).min(TICK))
            .max(Duration::from_millis(1))
    }

    /// A `posted` or `not_posted` row for each PR of an outcome.
    fn outcome_rows(&self, engine: &Engine, e: &PostEvent) -> Vec<AuditRow> {
        let d = engine.store().get(&e.decision_id);
        let digest = d.as_ref().and_then(intended_digest);
        let confidence = d.as_ref().map(|d| d.confidence);
        let now = self.now();
        e.per_pr
            .iter()
            .map(|pr| {
                let posted = pr.result == PrResult::Posted;
                let event = if posted {
                    AuditEvent::Posted
                } else {
                    AuditEvent::NotPosted
                };
                AuditRow {
                    grant_id: e.grant_id.clone(),
                    decision_id: Some(e.decision_id.clone()),
                    repo: Some(pr.repo.clone()),
                    number: Some(pr.number),
                    head: Some(pr.head.clone()),
                    review_event: Some(pr.event),
                    review_id: pr.review_id,
                    text_sha256: pr.digest.clone().or_else(|| digest.clone()),
                    confidence,
                    code: (!posted).then(|| pr.result.as_str().to_string()),
                    ..AuditRow::new(now, event)
                }
            })
            .collect()
    }

    /// One engine outcome.
    fn on_event(&self, engine: &Engine, e: &PostEvent) {
        if e.trigger != PostEventTrigger::Auto {
            return;
        }
        let grant = e.grant_id.clone().unwrap_or_default();
        // First, so nobody ever sees a counted post that is not on record.
        self.record(&self.outcome_rows(engine, e));
        let mut trip = None;
        let mut failed = false;
        let mut identity_changed = false;
        for pr in &e.per_pr {
            match pr.result {
                PrResult::Posted => {
                    self.store.count(&grant, Outcome::Posted);
                    self.write_activity(
                        ActivityKind::AutoPosted,
                        "",
                        Some(label(&pr.repo, pr.number)),
                    );
                }
                PrResult::GithubRefused => trip = trip.or(Some(Trip::GithubRefused)),
                PrResult::RateLimited => trip = trip.or(Some(Trip::GithubRateLimited)),
                PrResult::OutcomeUnknown => trip = trip.or(Some(Trip::OutcomeUnknown)),
                // The strict CI read hides a rate limit it met.
                PrResult::CiNotGreen if engine.rate_limited_now() => {
                    trip = trip.or(Some(Trip::GithubRateLimited));
                }
                // Auto's own refusals, and a review the operator made himself.
                PrResult::CiNotGreen | PrResult::TurnedOff | PrResult::AnsweredOnGithub => {}
                PrResult::IdentityChanged => identity_changed = true,
                PrResult::HeadMoved
                | PrResult::PrClosed
                | PrResult::OwnPr
                | PrResult::AnchorGone
                | PrResult::GithubUnreachable
                | PrResult::Unknown => failed = true,
            }
        }
        // An outcome of an earlier arming says nothing about this one.
        if self.store.is_ours(&grant) {
            // A decision is one post, however many PRs its batch has.
            let repeated = failed && self.store.count(&grant, Outcome::Failed);
            if let Some(why) = trip {
                self.trip(why);
            } else if identity_changed {
                self.lapse(Lapse::IdentityChanged);
            } else if repeated {
                self.trip(Trip::RepeatedFailures);
            }
        }
        self.notify();
    }
}

impl AutoGate for PerriAuto {
    /// The kill switch: the permission is on now, under this very grant.
    fn still_armed(&self, grant_id: &str) -> bool {
        self.perri_enabled && self.store.grant_is_good(grant_id)
    }
}

/// Why turning it on, or keeping it on, changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArmError {
    Unavailable,
    ScopeChanged,
    /// A device, before anyone turned these rules on at this Mac.
    NotConfiguredAtMac,
    /// A keep-on of a permission that is not on.
    NotArmed,
    SaveFailed,
}

impl From<StoreError> for ArmError {
    fn from(e: StoreError) -> ArmError {
        match e {
            StoreError::NotConfiguredAtMac => ArmError::NotConfiguredAtMac,
            StoreError::NotArmed => ArmError::NotArmed,
            StoreError::SaveFailed => ArmError::SaveFailed,
        }
    }
}

impl ArmError {
    /// What the operator app is told.
    pub fn for_app(self) -> AutoSetError {
        match self {
            ArmError::ScopeChanged => AutoSetError::ScopeChanged,
            ArmError::SaveFailed => AutoSetError::SaveFailed,
            ArmError::Unavailable | ArmError::NotConfiguredAtMac | ArmError::NotArmed => {
                AutoSetError::Unavailable
            }
        }
    }
}

struct Runner {
    auto: Arc<PerriAuto>,
    engine: Arc<Engine>,
    events: broadcast::Receiver<PostEvent>,
    changes: watch::Receiver<u64>,
    /// Every decision already looked at. A decision is considered once.
    seen: HashSet<String>,
}

impl Runner {
    async fn run(mut self) {
        let mut last = self.auto.store.snapshot().status;
        let mut settings = self.auto.subscribe_changes();
        let mut switch = lock(&self.auto.device_switch).clone();
        // The login is asked for until GitHub says.
        let mut ask_login_at = tokio::time::Instant::now();
        loop {
            self.consider_new().await;
            self.auto.tick(&mut last);
            if self.engine.pinned_login().is_none() && tokio::time::Instant::now() >= ask_login_at {
                ask_login_at = tokio::time::Instant::now() + LOGIN_RETRY;
                if self.engine.own_login().await.is_ok() {
                    self.check_identity();
                    self.auto.notify();
                }
            } else {
                self.check_identity();
            }
            tokio::select! {
                e = self.events.recv() => match e {
                    Ok(e) => self.auto.on_event(&self.engine, &e),
                    Err(broadcast::error::RecvError::Lagged(_)) => self.missed_outcomes(),
                    Err(broadcast::error::RecvError::Closed) => return,
                },
                r = self.changes.changed() => if r.is_err() { return },
                // A new arming moves the deadline.
                _ = settings.changed() => {}
                // What a device may do changed with it (`device_arm`).
                Some(r) = async { Some(switch.as_mut()?.changed().await) } => match r {
                    Ok(()) => self.auto.notify(),
                    Err(_) => switch = None,
                },
                () = tokio::time::sleep(self.auto.until_next_look()) => {}
            }
        }
    }

    /// The token's account is not the one that armed it.
    fn check_identity(&self) {
        if let (Some(now), Some(armed)) =
            (self.engine.pinned_login(), self.auto.store.armed_login())
        {
            if !now.eq_ignore_ascii_case(&armed) {
                self.auto.lapse(Lapse::IdentityChanged);
            }
        }
    }

    /// Outcomes were lost, and one of them may have been a reason to stop.
    fn missed_outcomes(&self) {
        self.auto.trip(Trip::OutcomeUnknown);
    }

    /// Take every outcome that is waiting: one may turn auto mode off.
    fn drain_outcomes(&mut self) {
        loop {
            match self.events.try_recv() {
                Ok(e) => self.auto.on_event(&self.engine, &e),
                Err(broadcast::error::TryRecvError::Lagged(_)) => self.missed_outcomes(),
                Err(
                    broadcast::error::TryRecvError::Empty | broadcast::error::TryRecvError::Closed,
                ) => return,
            }
        }
    }

    /// Every decision not looked at yet, oldest first, one at a time.
    async fn consider_new(&mut self) {
        loop {
            let list = self.engine.store().list();
            let known: HashSet<&str> = list.iter().map(|d| d.id.as_str()).collect();
            self.seen.retain(|id| known.contains(id.as_str()));
            let Some(d) = list
                .iter()
                .filter(|d| !self.seen.contains(&d.id))
                .min_by_key(|d| d.created_at)
                .cloned()
            else {
                return;
            };
            self.seen.insert(d.id.clone());
            if d.state == DecisionState::Open {
                self.consider_one(&d).await;
            } else if d.state == DecisionState::Left
                && d.recommendation == Recommendation::Skip
                && in_scope(&self.auto.store.permission(), &d)
            {
                // `skip` is never open: there is no card to put a reason on.
                self.auto.record_skipped(&d, AutoSkip::Recommendation);
            }
        }
    }

    async fn consider_one(&mut self, d: &PerriDecision) {
        let auto = Arc::clone(&self.auto);
        if !auto.perri_enabled || !in_scope(&auto.store.permission(), d) {
            return;
        }
        let queue: Vec<PrQueueItem> = lock(&auto.queue)
            .as_ref()
            .and_then(|q| q.borrow().as_ref().map(|s| s.items.clone()))
            .unwrap_or_default();
        let (facts, limited) = pr_facts(&self.engine, d, &queue).await;
        let host = HostFacts {
            egress: auto.egress,
            login: self.engine.own_login().await.ok(),
            rules_version: auto.store.rules_version(),
        };
        // Read again: it may have been turned off while GitHub answered, or an
        // earlier post's outcome may be about to.
        self.drain_outcomes();
        match consider(&auto.store.permission(), &host, d, &facts) {
            Consider::Ignore => {}
            Consider::Skip(why) => {
                if auto.skip(&self.engine, d, why) && why == AutoSkip::OwnPr {
                    auto.log_own_prs(host.login.as_deref().unwrap_or_default(), d, &facts);
                }
            }
            Consider::Lapse(why) => {
                auto.skip(&self.engine, d, AutoSkip::IdentityChanged);
                auto.lapse(why);
            }
            Consider::Post { grant_id, .. } => self.post(d, &grant_id).await,
        }
        if limited {
            auto.trip(Trip::GithubRateLimited);
        }
    }

    /// Answer it and wait for what GitHub said, taking every outcome on the way.
    async fn post(&mut self, d: &PerriDecision, grant_id: &str) {
        match self.engine.answer_auto(&d.id, grant_id) {
            AutoAnswerResult::Accepted(_) => {}
            AutoAnswerResult::Skipped(why) => {
                self.auto.skip(&self.engine, d, why);
                return;
            }
            // A person was first, it went stale, or it could not be saved: it
            // is as it was, for a person.
            AutoAnswerResult::AnsweredElsewhere { .. }
            | AutoAnswerResult::NotOpen
            | AutoAnswerResult::Stale
            | AutoAnswerResult::SaveFailed => return,
        }
        loop {
            match self.events.recv().await {
                Ok(e) => {
                    self.auto.on_event(&self.engine, &e);
                    if e.decision_id == d.id {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    // This decision's outcome may be among the lost ones.
                    self.missed_outcomes();
                    return;
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    }
}

/// `"<repo name> #<n>"`, for a Device activity line.
fn label(repo: &str, number: u64) -> String {
    let name = repo.rsplit('/').next().unwrap_or(repo);
    let name: String = name.chars().take(60).collect();
    format!("{name} #{number}")
}

/// The digest of what auto mode posts for `d`, whatever state it is in now.
fn intended_digest(d: &PerriDecision) -> Option<String> {
    let answer = match (&d.answered, d.recommendation) {
        (Some(a), _) if a.answer != Answer::Unknown => a.answer,
        (_, Recommendation::RequestChanges) => Answer::RequestChanges,
        _ => Answer::Approve,
    };
    review_for(d, answer).as_ref().map(review_digest)
}

fn time_of(ms: i64) -> DateTime<Utc> {
    DateTime::from_timestamp_millis(ms).unwrap_or_default()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}
