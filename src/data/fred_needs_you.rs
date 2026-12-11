//! Fred's "Needs you" list and the one closed set of source states.
//!
//! Everything here is pure: the daemon hands in the current mailbox and
//! calendar snapshots, the time and the wake flags, and gets back the rows,
//! the badge number and one [`FredSourceStatus`] per source. No model is ever
//! involved; the rules are fixed.
//!
//! The rules:
//!
//! * **R1 `meeting_soon`**: a timed, not cancelled, not declined event with
//!   `start - 10 min <= now < start + 10 min`.
//! * **R2 `invite`**: the calendar's `pending_invites` (its source already
//!   limited them to the next eight days, not the operator's own events, not
//!   cancelled, response `notResponded` / `none`) whose start has not passed.
//! * **R3 `unread_mail` / `vip_mail`**: every unread item of the mailbox
//!   snapshot (per account in multi-account mode).
//! * **R4 count**: the rows, plus the unread mail beyond the snapshot's item
//!   window, so the badge equals the real number.
//! * **R5 order**: `meeting_soon` (soonest first), `vip_mail` (newest first),
//!   `invite` (soonest first), `unread_mail` (newest first).
//! * **R6 states**: one of eight words per source, from its snapshot's state
//!   and the wake flag.
//! * **R7 summary**: `clear` only when there are no rows and every source was
//!   read successfully within its freshness window. Rows of a source whose
//!   data is old stay, `dimmed`.
//! * **R8 wake**: see `fred_wake`; a woken source is `catching_up` until its
//!   next completed read.
//!
//! Shape for later sources: [`SourceInputs`] holds one optional field per
//! source; a new source adds a field and a section of [`needs_you`], and the
//! mail and calendar code is not touched.
//!
//! Privacy: rows carry Fred content, so the frame that carries them is
//! `ServerClass::Sensitive` and never leaves the host. Nothing here logs.

use std::cmp::Reverse;
use std::collections::HashSet;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::data::{
    fred_calendar::{CalendarEvent, CalendarSnapshot},
    fred_mailbox::{AccountStatus, MailboxItem, MailboxSnapshot},
    fred_mailbox_native::MAX_SNAPSHOT_ITEMS,
    work::model::SourceState,
};

/// Most rows a snapshot carries (the count still says how many there are).
pub const MAX_ROWS: usize = 200;

/// How long before its start, and after, a meeting is "soon" (R1).
const MEETING_WINDOW: i64 = 10;

// ── Wire types ────────────────────────────────────────────────────────────────

/// A source Fred reads. `Unknown` is what a newer sender's kind decodes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FredSourceKind {
    Mail,
    Calendar,
    Slack,
    #[serde(other)]
    Unknown,
}

impl FredSourceKind {
    /// Tie-break order when two sources are equally bad: mail, slack, calendar.
    fn tie_rank(self) -> u8 {
        match self {
            FredSourceKind::Mail => 0,
            FredSourceKind::Slack => 1,
            FredSourceKind::Calendar => 2,
            FredSourceKind::Unknown => 3,
        }
    }
}

/// The closed set of words for a source's state. `live` and `live_off` need a
/// push channel and are not produced yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FredSourceState {
    Live,
    Checked,
    CatchingUp,
    LiveOff,
    Stale,
    RateLimited,
    SignedOut,
    NotSetUp,
    #[serde(other)]
    Unknown,
}

impl FredSourceState {
    /// How bad a state is, for naming the worst source.
    pub fn severity(self) -> u8 {
        match self {
            FredSourceState::SignedOut => 6,
            FredSourceState::Stale => 5,
            FredSourceState::RateLimited => 4,
            FredSourceState::LiveOff => 3,
            FredSourceState::CatchingUp => 2,
            FredSourceState::NotSetUp => 1,
            FredSourceState::Live | FredSourceState::Checked | FredSourceState::Unknown => 0,
        }
    }

    /// The source was read (or is being pushed to) successfully.
    fn is_healthy(self) -> bool {
        matches!(self, FredSourceState::Live | FredSourceState::Checked)
    }
}

/// One source's state in the closed vocabulary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FredSourceStatus {
    pub source: FredSourceKind,
    pub state: FredSourceState,
    /// The last successful read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<DateTime<Utc>>,
    /// When the source is rate limited: the earliest time it asks again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry_at: Option<DateTime<Utc>>,
    /// Configured account labels (names from config, not content) whose own
    /// state is stale, rate limited or signed out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failing_accounts: Vec<String>,
    /// Rows from a past success are present.
    #[serde(default)]
    pub has_data: bool,
}

/// What a row asks of the operator. `Unknown` is a newer sender's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouKind {
    MeetingSoon,
    Invite,
    UnreadMail,
    VipMail,
    #[serde(other)]
    Unknown,
}

/// One row of the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NeedsYouRow {
    /// Stable: `mail:<item id>`, `invite:<event id>`, `meeting:<event id>`.
    pub id: String,
    pub source: FredSourceKind,
    pub kind: NeedsYouKind,
    /// Subject or event title.
    pub title: String,
    /// Sender or organizer display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Received or start time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web_link: Option<String>,
    /// `meeting_soon` rows only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_url: Option<String>,
    /// The row's data is old: its source (or its account) is not current.
    #[serde(default)]
    pub dimmed: bool,
}

/// Whether anything needs the operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouSummary {
    /// Nothing, and every source was read recently enough to say so.
    Clear,
    HasItems,
    /// Nothing is listed, but that proves nothing.
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct NeedsYouSnapshot {
    /// At most [`MAX_ROWS`].
    pub rows: Vec<NeedsYouRow>,
    /// The badge number: every row, plus mail beyond the item window.
    pub count: usize,
    pub summary: NeedsYouSummary,
    /// The worst source, when any is not `live` / `checked`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worst: Option<FredSourceStatus>,
}

// ── Inputs ────────────────────────────────────────────────────────────────────

/// What [`needs_you`] reads. A source that has produced nothing yet is `None`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SourceInputs<'a> {
    pub mailbox: Option<&'a MailboxSnapshot>,
    pub calendar: Option<&'a CalendarSnapshot>,
}

/// Sources that were woken (the machine slept) and have not completed a read
/// since: they report `catching_up`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeFlags {
    pub mail: bool,
    pub calendar: bool,
}

impl WakeFlags {
    pub fn all() -> Self {
        Self {
            mail: true,
            calendar: true,
        }
    }
}

/// How old a source's last successful read may be before "nothing needs you"
/// can no longer be said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Freshness {
    pub mail: Duration,
    pub calendar: Duration,
}

impl Freshness {
    /// The mail window follows its poll: three polls, but at least two minutes.
    pub fn for_mail_poll(mail_poll: std::time::Duration) -> Self {
        let three = Duration::from_std(mail_poll * 3).unwrap_or(Duration::minutes(2));
        Self {
            mail: three.max(Duration::minutes(2)),
            calendar: Duration::minutes(5),
        }
    }
}

impl Default for Freshness {
    /// The native mailbox polls every 5 s, so its window is the two-minute floor.
    fn default() -> Self {
        Self::for_mail_poll(std::time::Duration::from_secs(5))
    }
}

// ── The rules ─────────────────────────────────────────────────────────────────

/// The Needs-you list and the per-source states. Pure.
pub fn needs_you(
    inputs: &SourceInputs<'_>,
    now: DateTime<Utc>,
    waking: &WakeFlags,
    windows: &Freshness,
) -> (NeedsYouSnapshot, Vec<FredSourceStatus>) {
    let mut ranked: Vec<(Rank, NeedsYouRow)> = Vec::new();
    let mut remainder = 0usize;
    let mut statuses = Vec::new();
    // Each source: its status, and whether its rows are dimmed.
    let mut fresh_enough = Vec::new();

    let mail = source_status(
        FredSourceKind::Mail,
        inputs.mailbox.map(MailView::from),
        waking.mail,
    );
    if let Some(snap) = inputs.mailbox {
        let dim = Dimming::of(&mail, &snap.accounts);
        remainder += mail_rows(snap, &dim, &mut ranked);
    }
    fresh_enough.push(is_fresh(&mail, now, windows.mail));
    statuses.push(mail);

    let calendar = source_status(
        FredSourceKind::Calendar,
        inputs.calendar.map(CalendarView::from),
        waking.calendar,
    );
    if let Some(snap) = inputs.calendar {
        let dim = Dimming::of(&calendar, &snap.accounts);
        calendar_rows(snap, now, &dim, &mut ranked);
    }
    fresh_enough.push(is_fresh(&calendar, now, windows.calendar));
    statuses.push(calendar);

    ranked.sort_by(|(a, _), (b, _)| a.cmp(b));
    let count = ranked.len() + remainder;
    let rows: Vec<NeedsYouRow> = ranked
        .into_iter()
        .map(|(_, row)| row)
        .take(MAX_ROWS)
        .collect();

    let summary = if count > 0 {
        NeedsYouSummary::HasItems
    } else if fresh_enough.iter().all(|fresh| *fresh) {
        NeedsYouSummary::Clear
    } else {
        NeedsYouSummary::Unknown
    };
    let worst = statuses
        .iter()
        .filter(|s| s.state.severity() > 0)
        .max_by_key(|s| (s.state.severity(), Reverse(s.source.tie_rank())))
        .cloned();

    (
        NeedsYouSnapshot {
            rows,
            count,
            summary,
            worst,
        },
        statuses,
    )
}

/// R6 for a source that has produced a snapshot (or not yet).
fn source_status(
    source: FredSourceKind,
    view: Option<impl SnapshotView>,
    waking: bool,
) -> FredSourceStatus {
    let Some(view) = view else {
        return FredSourceStatus {
            source,
            state: FredSourceState::CatchingUp,
            checked_at: None,
            retry_at: None,
            failing_accounts: Vec::new(),
            has_data: false,
        };
    };
    let state = if waking {
        FredSourceState::CatchingUp
    } else {
        map_state(view.state())
    };
    FredSourceStatus {
        source,
        state,
        checked_at: view.updated_at(),
        retry_at: view
            .retry_at()
            .filter(|_| view.state() == SourceState::RateLimited),
        failing_accounts: failing_accounts(view.accounts()),
        has_data: view.updated_at().is_some(),
    }
}

/// R6: every snapshot state is exactly one of the eight words.
pub fn map_state(state: SourceState) -> FredSourceState {
    match state {
        SourceState::Loading => FredSourceState::CatchingUp,
        SourceState::Fresh | SourceState::Empty => FredSourceState::Checked,
        SourceState::Stale | SourceState::Error => FredSourceState::Stale,
        SourceState::RateLimited => FredSourceState::RateLimited,
        SourceState::Unauthenticated => FredSourceState::SignedOut,
        SourceState::NotConfigured => FredSourceState::NotSetUp,
    }
}

/// Labels of the accounts whose own read is failing.
fn failing_accounts(accounts: &[AccountStatus]) -> Vec<String> {
    accounts
        .iter()
        .filter(|a| {
            matches!(
                map_state(a.state),
                FredSourceState::Stale | FredSourceState::RateLimited | FredSourceState::SignedOut
            )
        })
        .map(|a| a.account.clone())
        .collect()
}

/// R7: the source was read successfully, and recently enough.
fn is_fresh(status: &FredSourceStatus, now: DateTime<Utc>, window: Duration) -> bool {
    status.state.is_healthy() && status.checked_at.is_some_and(|at| now - at <= window)
}

/// Which rows of a source are dimmed.
struct Dimming {
    /// The source's data is old.
    old: bool,
    /// Accounts whose reads fail. When the source has accounts, only theirs dim.
    failing: Vec<String>,
    has_accounts: bool,
}

impl Dimming {
    fn of(status: &FredSourceStatus, accounts: &[AccountStatus]) -> Self {
        Self {
            old: matches!(
                status.state,
                FredSourceState::Stale | FredSourceState::RateLimited
            ),
            failing: status.failing_accounts.clone(),
            has_accounts: !accounts.is_empty(),
        }
    }

    fn dims(&self, account: Option<&str>) -> bool {
        if !self.old {
            return false;
        }
        if !self.has_accounts {
            return true;
        }
        account.is_some_and(|a| self.failing.iter().any(|f| f == a))
    }
}

/// R5's sort key: kind first, then the kind's own order.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    group: u8,
    /// Seconds since the epoch; negated for newest-first groups.
    time: i64,
    /// Keeps equal times in a stable, content-free order.
    id: String,
}

const GROUP_MEETING: u8 = 0;
const GROUP_VIP: u8 = 1;
const GROUP_INVITE: u8 = 2;
const GROUP_MAIL: u8 = 3;

fn time_key(at: Option<DateTime<Utc>>) -> i64 {
    at.map_or(i64::MAX, |t| t.timestamp())
}

/// R3 and the R4 remainder. Returns the unread mail beyond the item window.
fn mail_rows(snap: &MailboxSnapshot, dim: &Dimming, out: &mut Vec<(Rank, NeedsYouRow)>) -> usize {
    let mut unread_in_window = 0usize;
    for (index, item) in snap.items.iter().enumerate().filter(|(_, i)| !i.is_read) {
        unread_in_window += 1;
        let (group, kind) = if item.vip {
            (GROUP_VIP, NeedsYouKind::VipMail)
        } else {
            (GROUP_MAIL, NeedsYouKind::UnreadMail)
        };
        let id = if item.id.is_empty() {
            format!("mail:#{index}")
        } else {
            format!("mail:{}", item.id)
        };
        let row = NeedsYouRow {
            id: id.clone(),
            source: FredSourceKind::Mail,
            kind,
            title: item.subject.clone(),
            from: sender_name(item),
            at: item.received_at,
            account: item.account.clone(),
            web_link: item.web_link.clone(),
            join_url: None,
            dimmed: dim.dims(item.account.as_deref()),
        };
        out.push((
            Rank {
                group,
                // Newest first: a larger time sorts earlier.
                time: item.received_at.map_or(i64::MAX, |t| -t.timestamp()),
                id,
            },
            row,
        ));
    }
    if snap.items.len() >= MAX_SNAPSHOT_ITEMS {
        snap.unread_count.saturating_sub(unread_in_window)
    } else {
        0
    }
}

/// "Name <address>" is shown as the name; a bare address stays as it is.
fn sender_name(item: &MailboxItem) -> Option<String> {
    let from = item.from.trim();
    let name = match from.split_once('<') {
        Some((name, rest)) => {
            let name = name.trim().trim_matches('"').trim();
            if name.is_empty() {
                rest.trim_end_matches('>').trim()
            } else {
                name
            }
        }
        None => from,
    };
    (!name.is_empty()).then(|| name.to_owned())
}

/// R1 and R2.
fn calendar_rows(
    snap: &CalendarSnapshot,
    now: DateTime<Utc>,
    dim: &Dimming,
    out: &mut Vec<(Rank, NeedsYouRow)>,
) {
    // Today's events, plus invites beyond midnight: an event seen in both is one.
    let mut seen: HashSet<&str> = HashSet::new();
    let candidates = snap.events.iter().chain(snap.pending_invites.iter());
    for ev in candidates {
        let Some(start) = ev.start else { continue };
        if !ev.id.is_empty() && !seen.insert(ev.id.as_str()) {
            continue;
        }
        if is_meeting_soon(ev, start, now) {
            let id = format!("meeting:{}", ev.id);
            out.push((
                Rank {
                    group: GROUP_MEETING,
                    time: start.timestamp(),
                    id: id.clone(),
                },
                event_row(ev, id, NeedsYouKind::MeetingSoon, start, dim),
            ));
        }
    }

    let mut invited: HashSet<&str> = HashSet::new();
    for ev in &snap.pending_invites {
        let Some(start) = ev.start else { continue };
        if !is_pending_invite(ev, start, now) {
            continue;
        }
        if !ev.id.is_empty() && !invited.insert(ev.id.as_str()) {
            continue;
        }
        let id = format!("invite:{}", ev.id);
        out.push((
            Rank {
                group: GROUP_INVITE,
                time: time_key(Some(start)),
                id: id.clone(),
            },
            event_row(ev, id, NeedsYouKind::Invite, start, dim),
        ));
    }
}

fn event_row(
    ev: &CalendarEvent,
    id: String,
    kind: NeedsYouKind,
    start: DateTime<Utc>,
    dim: &Dimming,
) -> NeedsYouRow {
    NeedsYouRow {
        id,
        source: FredSourceKind::Calendar,
        kind,
        title: ev.title.clone(),
        from: ev.organizer.clone(),
        at: Some(start),
        account: ev.account.clone(),
        web_link: ev.web_link.clone(),
        join_url: (kind == NeedsYouKind::MeetingSoon)
            .then(|| ev.online_meeting_url.clone())
            .flatten(),
        dimmed: dim.dims(ev.account.as_deref()),
    }
}

fn is_cancelled(ev: &CalendarEvent) -> bool {
    ev.is_cancelled || ev.status == "cancelled"
}

fn is_declined(ev: &CalendarEvent) -> bool {
    ev.status == "declined" || ev.response_status == "declined"
}

/// R1: `start - 10 min <= now < start + 10 min` for a live, timed event.
fn is_meeting_soon(ev: &CalendarEvent, start: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    let window = Duration::minutes(MEETING_WINDOW);
    !ev.is_all_day
        && !is_cancelled(ev)
        && !is_declined(ev)
        && start - window <= now
        && now < start + window
}

/// R2: not the operator's own, not cancelled, not answered, not yet started.
fn is_pending_invite(ev: &CalendarEvent, start: DateTime<Utc>, now: DateTime<Utc>) -> bool {
    !ev.is_organizer
        && !is_cancelled(ev)
        && matches!(ev.response_status.as_str(), "notResponded" | "none")
        && start > now
}

// ── Reading a snapshot ────────────────────────────────────────────────────────

/// The fields of a snapshot every source shares.
trait SnapshotView {
    fn state(&self) -> SourceState;
    fn updated_at(&self) -> Option<DateTime<Utc>>;
    fn retry_at(&self) -> Option<DateTime<Utc>>;
    fn accounts(&self) -> &[AccountStatus];
}

struct MailView<'a>(&'a MailboxSnapshot);
struct CalendarView<'a>(&'a CalendarSnapshot);

impl<'a> From<&'a MailboxSnapshot> for MailView<'a> {
    fn from(s: &'a MailboxSnapshot) -> Self {
        Self(s)
    }
}

impl<'a> From<&'a CalendarSnapshot> for CalendarView<'a> {
    fn from(s: &'a CalendarSnapshot) -> Self {
        Self(s)
    }
}

impl SnapshotView for MailView<'_> {
    fn state(&self) -> SourceState {
        self.0.state
    }
    fn updated_at(&self) -> Option<DateTime<Utc>> {
        self.0.updated_at
    }
    fn retry_at(&self) -> Option<DateTime<Utc>> {
        self.0.retry_at
    }
    fn accounts(&self) -> &[AccountStatus] {
        &self.0.accounts
    }
}

impl SnapshotView for CalendarView<'_> {
    fn state(&self) -> SourceState {
        self.0.state
    }
    fn updated_at(&self) -> Option<DateTime<Utc>> {
        self.0.updated_at
    }
    fn retry_at(&self) -> Option<DateTime<Utc>> {
        self.0.retry_at
    }
    fn accounts(&self) -> &[AccountStatus] {
        &self.0.accounts
    }
}
