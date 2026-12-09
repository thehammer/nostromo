//! When a notification is sent (W13): a pure state machine per device, driven by
//! an injected clock (`now` is passed in; nothing here reads the time), so tests
//! run on a fabricated timeline.
//!
//! One notification per item over its lifetime; a grace delay for Mother and
//! review items; a decision's own timing (S7a); an approval's own grace, its
//! silence while the device is attached with cards and its quiet re-ask (device
//! approvals slice 2); burst coalescing with exact lookahead (S2); per-device
//! quiet hours; the morning and evening summaries; per-kind switches; and
//! withdrawal when an item leaves the waiting set.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use chrono::{DateTime, Duration, NaiveDate, NaiveTime, Utc};
use chrono_tz::Tz;

use crate::push::items::{Detail, ItemKey, Waiting};
use crate::push::wire::{Presence, PushOutcome, PushPrefs, QuietHours};

/// A Summary replaces the individual notifications of this many grace items
/// (or more) that come due within one grace delay.
pub const BURST_THRESHOLD: usize = 4;
/// A daily summary later than this after its time is skipped (the daemon slept).
const SUMMARY_LATE_LIMIT: Duration = Duration::minutes(10);
/// A session that asks again this soon after its last audible approval alert to
/// a device is told silently (passive), in place.
pub const APPROVAL_REASK_QUIET: Duration = Duration::seconds(120);
/// How long an approval item whose host is away (uplink dropped, or reconnected
/// and not yet settled) is kept as it is: no withdrawal, no alert, still in the
/// badge. Past it the item is withdrawn once, passively. The engine forgets a
/// disconnected host's items after the same time.
pub const APPROVAL_AWAY_LIMIT: Duration = Duration::minutes(10);
/// The relay-traffic ceiling, enforced in one place ([`Budget`]): per approval
/// session, at most this many badge-only corrections in [`BUDGET_WINDOW`]. It
/// never counts a new request's own announcement (audible, or the silent
/// in-place [`Effect::PassiveAlert`] inside [`APPROVAL_REASK_QUIET`]): each
/// request is owed exactly one post, and a flap cannot make a new request (a
/// reconnect sends a request already told straight to "counted"). Genuine
/// re-asks are bounded by the approval grace: a request must wait
/// [`ScheduleCfg::approval_grace`] (30 s) before its post, so at most about two
/// per minute per session. A withdrawal of a delivered notification is not
/// counted (what the lock screen says must not be left stale when a request is
/// answered); it is bounded instead because the next withdrawal of the same
/// request needs a restore ([`Effect::PassiveAlert`] on its return) in between,
/// and a restore is counted here, or waits [`APPROVAL_RESTORE_SETTLE`].
///
/// What the lock screen says, in the cases where a request leaves the phone's
/// reach and comes back while the host stays connected (the session kept on the
/// Mac then shared again, acceptance removed then restored, the switch turned
/// off then on; the Mac's "Approvals from devices" switch, the session's device
/// switch or network steering likewise, while the session still holds the
/// request): the delivered notification is withdrawn ("no longer needs
/// you") once, and when the SAME request returns (within [`APPROVAL_AWAY_LIMIT`])
/// ONE passive in-place update ("<Agent> is waiting for your approval", no
/// sound) makes the lock screen and badge true again. At most one update per
/// (request, withdrawal) pair. When the budget is spent the update waits until
/// the request has stayed back for [`APPROVAL_RESTORE_SETTLE`] (then it is sent,
/// uncounted), so a fast flap posts nothing more, and the LAST post in any
/// sequence is true once the flap has stopped for that long: shared again says
/// "is waiting", kept says "no longer needs you". In between, the lock screen
/// may say "no longer needs you" for at most that long. Past
/// [`APPROVAL_AWAY_LIMIT`] the memory of the alert is gone: the returning
/// request is new, and gets a second time-sensitive alert (the phone had been
/// told "no longer needs you"; ten minutes later it is news again).
pub const SESSION_PASSIVE_CAP: usize = 4;
/// The same ceiling for all of one device's approval sessions together.
pub const DEVICE_PASSIVE_CAP: usize = 24;
/// How long a returned request must stay reachable before its restore update is
/// sent when the budget has none to spare.
pub const APPROVAL_RESTORE_SETTLE: Duration = Duration::seconds(30);
/// The window the caps are counted over.
pub const BUDGET_WINDOW: Duration = Duration::minutes(10);

#[derive(Debug, Clone, Copy)]
pub struct ScheduleCfg {
    /// Mother and review items wait this long before they are pushed.
    pub grace: Duration,
    /// A decision waits this long when the Mac is in use.
    pub decision_grace: Duration,
    /// A session's held approval requests wait this long (answered at the Mac
    /// in that time, nothing is sent).
    pub approval_grace: Duration,
}

impl Default for ScheduleCfg {
    fn default() -> Self {
        Self {
            grace: Duration::seconds(120),
            decision_grace: Duration::seconds(30),
            approval_grace: Duration::seconds(30),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SummaryReason {
    Burst,
    Morning,
    Evening,
}

/// What the engine should do now for one device.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Send this item's own notification.
    Alert(Waiting),
    /// Send this approval item's notification silently (passive): its session
    /// had an audible one less than [`APPROVAL_REASK_QUIET`] ago.
    PassiveAlert(Waiting),
    /// This approval item came due while the device is attached to its session
    /// with cards: nothing is sent; it counts in the badge, and its end corrects
    /// only the badge.
    Suppressed(Waiting),
    /// Send a Summary of everything waiting. For a burst, `covered` are the
    /// items it replaces (each is logged as coalesced); empty otherwise.
    Summary {
        reason: SummaryReason,
        covered: Vec<Waiting>,
    },
    /// The item left the waiting set. With `had_notification` the delivered
    /// notification is replaced in place; without, only the badge is corrected.
    Withdraw {
        item: Waiting,
        had_notification: bool,
    },
    /// Nothing is sent; the attempt is only logged.
    Log { item: Waiting, outcome: PushOutcome },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    /// Waiting out its grace delay.
    Pending,
    /// Its own notification was sent.
    Notified,
    /// Covered by a Summary.
    Coalesced,
    /// Due during quiet hours: never pushed individually.
    HeldQuiet,
    /// Counted in badge and summaries only: already waiting when the device
    /// (or the daemon) started, or a count-only item.
    Counted,
}

#[derive(Debug, Clone)]
struct Tracked {
    item: Waiting,
    first_seen: DateTime<Utc>,
    status: Status,
}

impl Tracked {
    fn start(&self) -> DateTime<Utc> {
        self.item.start.unwrap_or(self.first_seen)
    }

    /// When the item is due: a decision at once if its Mac is away, else after
    /// the decision grace; an approval after the approval grace; anything else
    /// after the grace delay.
    fn due_at(&self, cfg: &ScheduleCfg) -> DateTime<Utc> {
        match &self.item.detail {
            Detail::Decision { presence, .. } => {
                if *presence == Some(Presence::Away) {
                    self.start()
                } else {
                    self.start() + cfg.decision_grace
                }
            }
            Detail::Approval { .. } => self.start() + cfg.approval_grace,
            _ => self.start() + cfg.grace,
        }
    }

    /// A decision or an approval keeps its own timing: never coalesced into a
    /// Summary and never counted toward a burst.
    fn own_timing(&self) -> bool {
        matches!(
            self.item.detail,
            Detail::Decision { .. } | Detail::Approval { .. }
        )
    }
}

/// A request (an approval item and its start time) this device was already
/// told about, or had attached cards for.
#[derive(Debug)]
struct Episode {
    start: DateTime<Utc>,
    /// Since when the item has been absent from what the device may be told.
    absent_since: Option<DateTime<Utc>>,
    /// The delivered notification was withdrawn ("no longer needs you") and has
    /// not been restored since.
    withdrawn: bool,
    /// Since when the request has been back, while `withdrawn`.
    back_since: Option<DateTime<Utc>>,
}

/// The badge-only corrections an approval session and the device have cost the
/// relay lately.
#[derive(Debug, Default)]
struct Budget {
    per_session: BTreeMap<ItemKey, VecDeque<DateTime<Utc>>>,
    device: VecDeque<DateTime<Utc>>,
}

impl Budget {
    /// Spend one badge-only post on `key`: false (and nothing spent) past a cap.
    fn spend(&mut self, key: &ItemKey, now: DateTime<Utc>) -> bool {
        self.device.retain(|at| now - *at < BUDGET_WINDOW);
        let session = self.per_session.entry(key.clone()).or_default();
        session.retain(|at| now - *at < BUDGET_WINDOW);
        if session.len() >= SESSION_PASSIVE_CAP || self.device.len() >= DEVICE_PASSIVE_CAP {
            return false;
        }
        session.push_back(now);
        self.device.push_back(now);
        true
    }

    fn prune(&mut self, now: DateTime<Utc>) {
        self.per_session.retain(|_, q| {
            q.retain(|at| now - *at < BUDGET_WINDOW);
            !q.is_empty()
        });
    }
}

/// One device's schedule.
#[derive(Debug, Default)]
pub struct DeviceSchedule {
    items: BTreeMap<ItemKey, Tracked>,
    last_morning: Option<NaiveDate>,
    last_evening: Option<NaiveDate>,
    /// When each session last had an audible approval alert on this device.
    last_audible: BTreeMap<ItemKey, DateTime<Utc>>,
    /// The approval requests already notified, by session: the same request is
    /// never alerted twice, whatever happens to its host's uplink meanwhile.
    episodes: BTreeMap<ItemKey, Episode>,
    /// Since when each approval item's host has been away.
    away_since: BTreeMap<ItemKey, DateTime<Utc>>,
    budget: Budget,
}

impl DeviceSchedule {
    pub fn new() -> Self {
        Self::default()
    }

    /// Advance to `now` given everything waiting (every kind; the device's own
    /// switches are applied here). While `baseline` is true (this device's
    /// first step), items first seen are counted but never pushed: they were
    /// already waiting before the device registered, and count as already
    /// notified, like an item marked `preexisting` by the engine.
    pub fn step(
        &mut self,
        now: DateTime<Utc>,
        waiting: &[Waiting],
        prefs: &PushPrefs,
        cfg: &ScheduleCfg,
        baseline: bool,
    ) -> Vec<Effect> {
        self.step_with(now, waiting, prefs, cfg, baseline, &|_| false)
    }

    /// [`Self::step`], where `attached(item)` says whether the device is
    /// attached to an approval item's session with cards when it comes due (it
    /// is then [`Effect::Suppressed`]).
    pub fn step_with(
        &mut self,
        now: DateTime<Utc>,
        waiting: &[Waiting],
        prefs: &PushPrefs,
        cfg: &ScheduleCfg,
        baseline: bool,
        attached: &dyn Fn(&Waiting) -> bool,
    ) -> Vec<Effect> {
        self.step_full(now, waiting, prefs, cfg, baseline, attached, &|_| false)
    }

    /// [`Self::step_with`], where `away(item)` says an approval item's host is
    /// away (its uplink dropped, or it reconnected and has not yet republished):
    /// whether the device may be told about it is then unknown, not no. A tracked
    /// item is kept exactly as it is for [`APPROVAL_AWAY_LIMIT`] (nothing sent,
    /// nothing withdrawn); an untracked one is ignored until its host settles.
    #[allow(clippy::too_many_arguments)]
    pub fn step_full(
        &mut self,
        now: DateTime<Utc>,
        waiting: &[Waiting],
        prefs: &PushPrefs,
        cfg: &ScheduleCfg,
        baseline: bool,
        attached: &dyn Fn(&Waiting) -> bool,
        away: &dyn Fn(&Waiting) -> bool,
    ) -> Vec<Effect> {
        let mut fx = Vec::new();
        self.last_audible
            .retain(|_, at| now - *at < APPROVAL_REASK_QUIET);
        let live_all: Vec<&Waiting> = waiting.iter().filter(|w| !expired(w, now)).collect();
        self.note_presence(now, &live_all);

        // Approval items whose host is away: kept while tracked and not away for
        // too long; otherwise treated as absent.
        let mut held: BTreeSet<ItemKey> = BTreeSet::new();
        let mut live: Vec<&Waiting> = Vec::new();
        for w in &live_all {
            if !away(w) {
                self.away_since.remove(&w.key);
                live.push(w);
                continue;
            }
            let since = *self.away_since.entry(w.key.clone()).or_insert(now);
            if self.items.contains_key(&w.key) && now - since < APPROVAL_AWAY_LIMIT {
                held.insert(w.key.clone());
            }
        }
        self.away_since
            .retain(|k, _| live_all.iter().any(|w| w.key == *k && away(w)));
        let present: BTreeSet<&ItemKey> = live.iter().map(|w| &w.key).chain(held.iter()).collect();
        // A request with a new start is a new episode, however quickly it
        // replaced the old one.
        let replaced: BTreeSet<&ItemKey> = live
            .iter()
            .filter(|w| {
                matches!(w.detail, Detail::Approval { .. })
                    && self
                        .items
                        .get(&w.key)
                        .is_some_and(|t| t.item.start != w.start)
            })
            .map(|w| &w.key)
            .collect();

        // 1. Items that left the waiting set.
        let gone: Vec<ItemKey> = self
            .items
            .keys()
            .filter(|k| !present.contains(k) || replaced.contains(k))
            .cloned()
            .collect();
        for key in gone {
            let Some(t) = self.items.remove(&key) else {
                continue;
            };
            if !prefs.kinds.enabled(key.kind()) {
                continue;
            }
            match t.status {
                Status::Pending => fx.push(Effect::Log {
                    item: t.item,
                    outcome: PushOutcome::SkippedResolvedInGrace,
                }),
                Status::Notified => {
                    if let Some(e) = self.episodes.get_mut(&key) {
                        e.withdrawn = e.start == t.start();
                    }
                    fx.push(Effect::Withdraw {
                        item: t.item,
                        had_notification: true,
                    })
                }
                Status::Coalesced | Status::HeldQuiet | Status::Counted => {
                    fx.push(Effect::Withdraw {
                        item: t.item,
                        had_notification: false,
                    })
                }
            }
        }

        // 2. New items; a snapshot refresh for known ones (presence, deadline).
        for w in &live {
            match self.items.get_mut(&w.key) {
                Some(t) => t.item = (*w).clone(),
                None => {
                    let known_episode = self
                        .episodes
                        .get_mut(&w.key)
                        .filter(|e| Some(e.start) == w.start)
                        .map(|e| {
                            if e.withdrawn {
                                e.back_since = Some(now);
                            }
                        })
                        .is_some();
                    let status = if baseline || w.preexisting || w.is_count_only() || known_episode
                    {
                        Status::Counted
                    } else {
                        Status::Pending
                    };
                    self.items.insert(
                        w.key.clone(),
                        Tracked {
                            item: (*w).clone(),
                            first_seen: now,
                            status,
                        },
                    );
                }
            }
        }

        // 3. What is due.
        let tz = parse_tz(&prefs.tz);
        let local = now.with_timezone(&tz);
        let quiet = prefs.quiet.enabled && in_quiet(local.time(), &prefs.quiet);
        let enabled = |t: &Tracked| prefs.kinds.enabled(t.item.kind());
        self.restore_returned(now, &held, &enabled, attached, &mut fx);
        let due: Vec<ItemKey> = self
            .items
            .iter()
            .filter(|(k, t)| {
                t.status == Status::Pending
                    && enabled(t)
                    && !held.contains(*k)
                    && t.due_at(cfg) <= now
            })
            .map(|(k, _)| k.clone())
            .collect();
        if quiet {
            for key in due {
                if let Some(t) = self.items.get_mut(&key) {
                    t.status = Status::HeldQuiet;
                    fx.push(Effect::Log {
                        item: t.item.clone(),
                        outcome: PushOutcome::HeldQuietHours,
                    });
                }
            }
        } else {
            let (own, grace_due): (Vec<ItemKey>, Vec<ItemKey>) = due
                .into_iter()
                .partition(|k| self.items.get(k).is_some_and(Tracked::own_timing));
            // A decision or an approval is never coalesced and never counts
            // toward a burst.
            for key in own {
                self.notify_own(&key, now, attached, &mut fx);
            }
            if !grace_due.is_empty() {
                // Exact lookahead: the grace items still pending that come due
                // within the next grace delay count with the ones due now.
                let lookahead: Vec<ItemKey> = self
                    .items
                    .iter()
                    .filter(|(k, t)| {
                        !grace_due.contains(k)
                            && t.status == Status::Pending
                            && enabled(t)
                            && !t.own_timing()
                            && t.due_at(cfg) > now
                            && t.due_at(cfg) < now + cfg.grace
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                if grace_due.len() + lookahead.len() >= BURST_THRESHOLD {
                    let mut covered = Vec::new();
                    for key in grace_due.iter().chain(&lookahead) {
                        if let Some(t) = self.items.get_mut(key) {
                            t.status = Status::Coalesced;
                            covered.push(t.item.clone());
                        }
                    }
                    fx.push(Effect::Summary {
                        reason: SummaryReason::Burst,
                        covered,
                    });
                } else {
                    for key in grace_due {
                        self.notify(&key, &mut fx);
                    }
                }
            }
        }

        // 4. The morning digest at the end of quiet hours, and the evening summary.
        let anything = self.items.values().any(enabled);
        let date = local.date_naive();
        let morning_at = parse_hhmm(&prefs.quiet.end).unwrap_or_else(default_morning);
        if due_daily(
            &mut self.last_morning,
            date,
            local.time(),
            morning_at,
            baseline,
        ) && anything
        {
            fx.push(Effect::Summary {
                reason: SummaryReason::Morning,
                covered: Vec::new(),
            });
        }
        if let Some(at) = prefs.evening_summary.as_deref().and_then(parse_hhmm) {
            let inside_quiet = prefs.quiet.enabled && in_quiet(at, &prefs.quiet);
            if due_daily(&mut self.last_evening, date, local.time(), at, baseline)
                && !inside_quiet
                && anything
            {
                fx.push(Effect::Summary {
                    reason: SummaryReason::Evening,
                    covered: Vec::new(),
                });
            }
        }
        self.cap(now, fx)
    }

    /// A request whose delivered notification was withdrawn and that is back:
    /// one passive in-place update says it is waiting again (see
    /// [`SESSION_PASSIVE_CAP`] for when it is sent). Never while the device is
    /// attached to the session with cards.
    fn restore_returned(
        &mut self,
        now: DateTime<Utc>,
        held: &BTreeSet<ItemKey>,
        enabled: &dyn Fn(&Tracked) -> bool,
        attached: &dyn Fn(&Waiting) -> bool,
        fx: &mut Vec<Effect>,
    ) {
        let back: Vec<ItemKey> = self
            .items
            .iter()
            .filter(|(k, t)| {
                t.status == Status::Counted
                    && t.item.is_approval()
                    && enabled(t)
                    && !held.contains(*k)
                    // Attached with cards: the card on screen already says it
                    // (D4). The update waits, and is sent when the device
                    // detaches and the request still waits.
                    && !attached(&t.item)
                    && self
                        .episodes
                        .get(*k)
                        .is_some_and(|e| e.withdrawn && Some(e.start) == t.item.start)
            })
            .map(|(k, _)| k.clone())
            .collect();
        for key in back {
            let settled = self
                .episodes
                .get(&key)
                .and_then(|e| e.back_since)
                .is_some_and(|since| now - since >= APPROVAL_RESTORE_SETTLE);
            if !(self.budget.spend(&key, now) || settled) {
                continue;
            }
            if let Some(e) = self.episodes.get_mut(&key) {
                e.withdrawn = false;
                e.back_since = None;
            }
            if let Some(t) = self.items.get_mut(&key) {
                t.status = Status::Notified;
                fx.push(Effect::PassiveAlert(t.item.clone()));
            }
        }
    }

    /// Is `key` tracked (a held item still counts in the badge)?
    pub fn tracks(&self, key: &ItemKey) -> bool {
        self.items.contains_key(key)
    }

    /// Forget episodes whose item has been absent for [`APPROVAL_AWAY_LIMIT`].
    fn note_presence(&mut self, now: DateTime<Utc>, live: &[&Waiting]) {
        self.episodes.retain(|k, e| {
            if live.iter().any(|w| w.key == *k) {
                e.absent_since = None;
                return true;
            }
            let since = *e.absent_since.get_or_insert(now);
            now - since < APPROVAL_AWAY_LIMIT
        });
        self.budget.prune(now);
    }

    /// The one place relay traffic for approvals is bounded: a badge-only
    /// correction past [`SESSION_PASSIVE_CAP`] for its session, or
    /// [`DEVICE_PASSIVE_CAP`] for the device, in [`BUDGET_WINDOW`], is dropped.
    /// A new request's announcement (`Alert`, `PassiveAlert`) is never dropped
    /// here: it is the one post the request is owed. Eligibility that flaps
    /// while connected is bounded by this cap on the corrections it causes.
    fn cap(&mut self, now: DateTime<Utc>, fx: Vec<Effect>) -> Vec<Effect> {
        fx.into_iter()
            .filter(|e| match e {
                Effect::Withdraw {
                    item,
                    had_notification: false,
                } if item.is_approval() => self.budget.spend(&item.key, now),
                _ => true,
            })
            .collect()
    }

    /// The engine could not hand `w`'s post to the publisher (nothing to
    /// render): the item is not told. It goes back to waiting its turn, and
    /// the request is no episode, so the next step tries again and a later end
    /// is a badge-only correction, never a withdrawal.
    ///
    /// For an approval this branch exists for the type's sake and cannot be
    /// reached today: `render_alert` returns `None` only for `Detail::Attention`,
    /// and an approval always renders. Do not delete it: a future approval shape
    /// that does not render must not be recorded as told before its post is
    /// enqueued (the item would never be sent and its end would withdraw a
    /// notification the phone never got).
    pub fn not_sent(&mut self, w: &Waiting, audible: bool) {
        let Some(t) = self.items.get_mut(&w.key) else {
            return;
        };
        if t.status != Status::Notified || t.item.start != w.start {
            return;
        }
        t.status = Status::Pending;
        if w.is_approval() {
            self.episodes.remove(&w.key);
            if audible {
                self.last_audible.remove(&w.key);
            }
        }
    }

    fn notify(&mut self, key: &ItemKey, fx: &mut Vec<Effect>) {
        if let Some(t) = self.items.get_mut(key) {
            t.status = Status::Notified;
            fx.push(Effect::Alert(t.item.clone()));
        }
    }

    /// A decision's or an approval's own notification. An approval sends
    /// nothing to a device attached to its session with cards, and is silent
    /// when its session had an audible alert less than
    /// [`APPROVAL_REASK_QUIET`] ago (a silent one does not restart that).
    fn notify_own(
        &mut self,
        key: &ItemKey,
        now: DateTime<Utc>,
        attached: &dyn Fn(&Waiting) -> bool,
        fx: &mut Vec<Effect>,
    ) {
        let Some(t) = self.items.get_mut(key) else {
            return;
        };
        if !matches!(t.item.detail, Detail::Approval { .. }) {
            t.status = Status::Notified;
            fx.push(Effect::Alert(t.item.clone()));
            return;
        }
        self.episodes.insert(
            key.clone(),
            Episode {
                start: t.start(),
                absent_since: None,
                withdrawn: false,
                back_since: None,
            },
        );
        if attached(&t.item) {
            t.status = Status::Counted;
            fx.push(Effect::Suppressed(t.item.clone()));
            return;
        }
        t.status = Status::Notified;
        if self.last_audible.contains_key(key) {
            fx.push(Effect::PassiveAlert(t.item.clone()));
        } else {
            self.last_audible.insert(key.clone(), now);
            fx.push(Effect::Alert(t.item.clone()));
        }
    }
}

/// A decision past its deadline is no longer waiting: its asker gave up.
fn expired(w: &Waiting, now: DateTime<Utc>) -> bool {
    matches!(&w.detail, Detail::Decision { deadline: Some(d), .. } if *d <= now)
}

/// Everything waiting that a device's switches leave on, as the badge and the
/// summaries count it.
pub fn enabled_waiting<'a>(
    waiting: &'a [Waiting],
    prefs: &PushPrefs,
    now: DateTime<Utc>,
) -> Vec<&'a Waiting> {
    waiting
        .iter()
        .filter(|w| prefs.kinds.enabled(w.kind()) && !expired(w, now))
        .collect()
}

/// A daily event at `at` (local): true once per local date, within
/// [`SUMMARY_LATE_LIMIT`] of `at`. While `baseline` it is only marked done, so a
/// restart after `at` does not fire it.
fn due_daily(
    last: &mut Option<NaiveDate>,
    date: NaiveDate,
    time: NaiveTime,
    at: NaiveTime,
    baseline: bool,
) -> bool {
    if *last == Some(date) || time < at {
        return false;
    }
    *last = Some(date);
    !baseline && time - at < SUMMARY_LATE_LIMIT
}

/// Is the local time inside quiet hours? `start == end` is empty; `start > end`
/// wraps midnight. The end is exclusive.
pub fn in_quiet(time: NaiveTime, quiet: &QuietHours) -> bool {
    let start = parse_hhmm(&quiet.start).unwrap_or_else(default_quiet_start);
    let end = parse_hhmm(&quiet.end).unwrap_or_else(default_morning);
    match start.cmp(&end) {
        std::cmp::Ordering::Equal => false,
        std::cmp::Ordering::Less => start <= time && time < end,
        std::cmp::Ordering::Greater => time >= start || time < end,
    }
}

pub fn parse_hhmm(s: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(s.trim(), "%H:%M").ok()
}

/// The IANA zone, or UTC for a name this build does not know.
pub fn parse_tz(name: &str) -> Tz {
    name.parse().unwrap_or(Tz::UTC)
}

fn default_quiet_start() -> NaiveTime {
    NaiveTime::from_hms_opt(22, 0, 0).unwrap()
}

fn default_morning() -> NaiveTime {
    NaiveTime::from_hms_opt(7, 0, 0).unwrap()
}
