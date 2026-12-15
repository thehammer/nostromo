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
//!   `slack_mention` and `slack_dm` (newest first, together), `slack_thread`
//!   (newest first), `invite` (soonest first), `unread_mail` (newest first).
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

use chrono::{DateTime, Duration, TimeZone, Utc};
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

/// Why a source is in its state, when the state alone does not say (a closed
/// list; `Unknown` is a newer sender's word).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FredStateReason {
    SignInEnded,
    KeychainDenied,
    SocketModeOff,
    AppTokenInvalid,
    /// Slack is held by another Mac (named from this host's own config).
    Elsewhere,
    /// This host cannot hold the source (no Keychain).
    Unsupported,
    #[serde(other)]
    Unknown,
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
    /// Why, for the states that need a word (Slack's; absent for mail and calendar).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<FredStateReason>,
}

/// What a row asks of the operator. `Unknown` is a newer sender's kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NeedsYouKind {
    MeetingSoon,
    Invite,
    UnreadMail,
    VipMail,
    /// A direct or group message with unread messages.
    SlackDm,
    /// A channel message that mentions the operator (or one of his groups).
    SlackMention,
    /// A reply, not his, in a thread he is in.
    SlackThread,
    #[serde(other)]
    Unknown,
}

/// One row of the list. `Debug` prints the source and kind only: a row carries
/// a subject or message text and a sender's name.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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

impl std::fmt::Debug for NeedsYouRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NeedsYouRow")
            .field("source", &self.source)
            .field("kind", &self.kind)
            .field("dimmed", &self.dimmed)
            .finish_non_exhaustive()
    }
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
    #[serde(default)]
    pub rows: Vec<NeedsYouRow>,
    /// The badge number: every row, plus mail beyond the item window.
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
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

/// What the Slack source hands in: its state and its rows (already built by the
/// Slack rules; this module only orders and dims them).
#[derive(Clone, PartialEq, Eq)]
pub struct SlackInput {
    pub status: FredSourceStatus,
    pub rows: Vec<NeedsYouRow>,
}

/// `Debug` shows the status and the row count: row titles are message text.
impl std::fmt::Debug for SlackInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackInput")
            .field("status", &self.status)
            .field("rows", &self.rows.len())
            .finish()
    }
}

/// How old Slack's last good tick may be before "nothing needs you" can no
/// longer be said (a few polls of the slowest mode).
pub const SLACK_FRESH_WINDOW_MINUTES: i64 = 5;

/// Sources that were woken (the machine slept) and have not completed a read
/// since: they report `catching_up`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WakeFlags {
    pub mail: bool,
    pub calendar: bool,
}

/// The wake flags the daemon's frame builder publishes, so any other reader
/// (the MCP `fred.get_state` tool) builds its view from the same inputs.
pub type SharedWakeFlags = std::sync::Arc<std::sync::Mutex<WakeFlags>>;

/// The daemon's one shared set of wake flags.
pub fn daemon_wake_flags() -> SharedWakeFlags {
    static FLAGS: std::sync::OnceLock<SharedWakeFlags> = std::sync::OnceLock::new();
    FLAGS.get_or_init(SharedWakeFlags::default).clone()
}

/// Read the flags (a poisoned lock still holds a usable value).
pub fn read_wake_flags(shared: &SharedWakeFlags) -> WakeFlags {
    *shared.lock().unwrap_or_else(|e| e.into_inner())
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
    /// The windows the daemon uses for the frame and for `fred.get_state`: one
    /// value, so the two cannot drift.
    pub fn daemon() -> Self {
        Self::for_mail_poll(crate::data::fred_mailbox_native::FredTiming::default().mailbox_poll)
    }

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
    needs_you_in(inputs, now, waking, windows, &chrono::Local)
}

/// [`needs_you`] with the zone that decides which local date an all-day invite
/// belongs to (the same zone the calendar read's day window uses).
pub fn needs_you_in<Tz: TimeZone>(
    inputs: &SourceInputs<'_>,
    now: DateTime<Utc>,
    waking: &WakeFlags,
    windows: &Freshness,
    tz: &Tz,
) -> (NeedsYouSnapshot, Vec<FredSourceStatus>) {
    needs_you_in_with_slack(inputs, None, now, waking, windows, tz)
}

/// [`needs_you`] with Slack's input, when the daemon has one. `None` is exactly
/// [`needs_you`]: the mail and calendar rules do not change.
pub fn needs_you_with_slack(
    inputs: &SourceInputs<'_>,
    slack: Option<&SlackInput>,
    now: DateTime<Utc>,
    waking: &WakeFlags,
    windows: &Freshness,
) -> (NeedsYouSnapshot, Vec<FredSourceStatus>) {
    needs_you_in_with_slack(inputs, slack, now, waking, windows, &chrono::Local)
}

/// [`needs_you_in`] with Slack's input.
pub fn needs_you_in_with_slack<Tz: TimeZone>(
    inputs: &SourceInputs<'_>,
    slack: Option<&SlackInput>,
    now: DateTime<Utc>,
    waking: &WakeFlags,
    windows: &Freshness,
    tz: &Tz,
) -> (NeedsYouSnapshot, Vec<FredSourceStatus>) {
    let mut ranked: Vec<(Rank, NeedsYouRow)> = Vec::new();
    let mut remainder = 0usize;
    let mut statuses = Vec::new();
    // Each source: its status, and whether its rows are dimmed.
    let mut fresh_enough = Vec::new();

    let mail = source_status(FredSourceKind::Mail, inputs.mailbox, waking.mail, now);
    if let Some(snap) = inputs.mailbox {
        let dim = Dimming::of(&mail, &snap.accounts);
        remainder += mail_rows(snap, &dim, &mut ranked);
    }
    fresh_enough.push(is_fresh(&mail, now, windows.mail));
    statuses.push(mail);

    let calendar = source_status(
        FredSourceKind::Calendar,
        inputs.calendar,
        waking.calendar,
        now,
    );
    if let Some(snap) = inputs.calendar {
        let dim = Dimming::of(&calendar, &snap.accounts);
        calendar_rows(snap, now, tz, &dim, &mut ranked);
    }
    fresh_enough.push(is_fresh(&calendar, now, windows.calendar));
    statuses.push(calendar);

    if let Some(slack) = slack {
        slack_rows(slack, &mut ranked);
        fresh_enough.push(is_fresh(
            &slack.status,
            now,
            Duration::minutes(SLACK_FRESH_WINDOW_MINUTES),
        ));
        statuses.push(slack.status.clone());
    }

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
    now: DateTime<Utc>,
) -> FredSourceStatus {
    let Some(view) = view else {
        return FredSourceStatus {
            source,
            state: FredSourceState::CatchingUp,
            checked_at: None,
            retry_at: None,
            failing_accounts: Vec::new(),
            has_data: false,
            reason: None,
        };
    };
    // A wake does not end a rate-limit pause: the loop is waiting, and says so.
    let paused =
        view.state() == SourceState::RateLimited && view.retry_at().is_some_and(|at| at > now);
    let state = if waking && !paused {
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
        reason: None,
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
const GROUP_SLACK_MESSAGE: u8 = 2;
const GROUP_SLACK_THREAD: u8 = 3;
const GROUP_INVITE: u8 = 4;
const GROUP_MAIL: u8 = 5;

fn time_key(at: Option<DateTime<Utc>>) -> i64 {
    at.map_or(i64::MAX, |t| t.timestamp())
}

/// R3 and the R4 remainder. Returns the unread mail beyond the item window.
/// Slack's rows: mentions and DMs together, then thread replies, each newest
/// first. Rows of a source whose data is old are dimmed.
fn slack_rows(slack: &SlackInput, out: &mut Vec<(Rank, NeedsYouRow)>) {
    let old = matches!(
        slack.status.state,
        FredSourceState::Stale | FredSourceState::RateLimited
    );
    for row in &slack.rows {
        let group = match row.kind {
            NeedsYouKind::SlackThread => GROUP_SLACK_THREAD,
            _ => GROUP_SLACK_MESSAGE,
        };
        let mut row = row.clone();
        row.dimmed = old;
        out.push((
            Rank {
                group,
                time: row.at.map_or(i64::MAX, |t| -t.timestamp()),
                id: row.id.clone(),
            },
            row,
        ));
    }
}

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
fn calendar_rows<Tz: TimeZone>(
    snap: &CalendarSnapshot,
    now: DateTime<Utc>,
    tz: &Tz,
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
        if !is_pending_invite(ev, start, now, tz) {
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
/// An all-day event has no instant: its start is midnight UTC on its date, so
/// it counts by local date and needs the operator until its last local date ends.
fn is_pending_invite<Tz: TimeZone>(
    ev: &CalendarEvent,
    start: DateTime<Utc>,
    now: DateTime<Utc>,
    tz: &Tz,
) -> bool {
    let upcoming = if ev.is_all_day {
        let first = start.date_naive();
        let after = ev
            .end
            .map(|e| e.date_naive())
            .filter(|e| *e > first)
            .unwrap_or_else(|| first.succ_opt().unwrap_or(first));
        now.with_timezone(tz).date_naive() < after
    } else {
        start > now
    };
    !ev.is_organizer
        && !is_cancelled(ev)
        && matches!(ev.response_status.as_str(), "notResponded" | "none")
        && upcoming
}

// ── Reading a snapshot ────────────────────────────────────────────────────────

/// The fields of a snapshot every source shares.
trait SnapshotView {
    fn state(&self) -> SourceState;
    fn updated_at(&self) -> Option<DateTime<Utc>>;
    fn retry_at(&self) -> Option<DateTime<Utc>>;
    fn accounts(&self) -> &[AccountStatus];
}

impl SnapshotView for &MailboxSnapshot {
    fn state(&self) -> SourceState {
        self.state
    }
    fn updated_at(&self) -> Option<DateTime<Utc>> {
        self.updated_at
    }
    fn retry_at(&self) -> Option<DateTime<Utc>> {
        self.retry_at
    }
    fn accounts(&self) -> &[AccountStatus] {
        &self.accounts
    }
}

impl SnapshotView for &CalendarSnapshot {
    fn state(&self) -> SourceState {
        self.state
    }
    fn updated_at(&self) -> Option<DateTime<Utc>> {
        self.updated_at
    }
    fn retry_at(&self) -> Option<DateTime<Utc>> {
        self.retry_at
    }
    fn accounts(&self) -> &[AccountStatus] {
        &self.accounts
    }
}

// ── Tests ─────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const ALL_STATES: [SourceState; 8] = [
        SourceState::Loading,
        SourceState::Fresh,
        SourceState::Stale,
        SourceState::NotConfigured,
        SourceState::Unauthenticated,
        SourceState::RateLimited,
        SourceState::Empty,
        SourceState::Error,
    ];

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 10, 15, 0, 0).unwrap()
    }

    /// `now()` plus `secs` seconds.
    fn at(secs: i64) -> DateTime<Utc> {
        now() + Duration::seconds(secs)
    }

    fn minutes(m: i64) -> i64 {
        m * 60
    }

    // ── builders ──────────────────────────────────────────────────────────────

    fn unread(id: &str, secs_from_now: i64) -> MailboxItem {
        MailboxItem {
            id: id.to_owned(),
            from: format!("Sender of {id} <{id}@example.com>"),
            subject: format!("subject of {id}"),
            received_at: Some(at(secs_from_now)),
            ..Default::default()
        }
    }

    fn read(id: &str, secs_from_now: i64) -> MailboxItem {
        MailboxItem {
            is_read: true,
            ..unread(id, secs_from_now)
        }
    }

    fn vip(id: &str, secs_from_now: i64) -> MailboxItem {
        MailboxItem {
            vip: true,
            ..unread(id, secs_from_now)
        }
    }

    /// A mailbox read ten seconds ago.
    fn mailbox(items: Vec<MailboxItem>, unread_count: usize) -> MailboxSnapshot {
        MailboxSnapshot {
            generated_at: Some(at(-10)),
            unread_count,
            items,
            state: SourceState::Fresh,
            updated_at: Some(at(-10)),
            ..Default::default()
        }
    }

    fn mailbox_in(state: SourceState, updated_at: Option<DateTime<Utc>>) -> MailboxSnapshot {
        MailboxSnapshot {
            state,
            updated_at,
            ..Default::default()
        }
    }

    fn event(id: &str, start_in_secs: i64) -> CalendarEvent {
        CalendarEvent {
            id: id.to_owned(),
            start: Some(at(start_in_secs)),
            end: Some(at(start_in_secs + minutes(30))),
            title: format!("title of {id}"),
            status: "accepted".to_owned(),
            response_status: "accepted".to_owned(),
            ..Default::default()
        }
    }

    fn pending(id: &str, start_in_secs: i64) -> CalendarEvent {
        CalendarEvent {
            status: "notResponded".to_owned(),
            response_status: "notResponded".to_owned(),
            ..event(id, start_in_secs)
        }
    }

    /// A calendar read ten seconds ago.
    fn calendar(
        events: Vec<CalendarEvent>,
        pending_invites: Vec<CalendarEvent>,
    ) -> CalendarSnapshot {
        CalendarSnapshot {
            events,
            pending_invites,
            generated_at: Some(at(-10)),
            state: SourceState::Fresh,
            updated_at: Some(at(-10)),
            sweater: "sage".to_owned(),
            ..Default::default()
        }
    }

    fn calendar_in(state: SourceState, updated_at: Option<DateTime<Utc>>) -> CalendarSnapshot {
        CalendarSnapshot {
            state,
            updated_at,
            ..Default::default()
        }
    }

    fn account(label: &str, state: SourceState) -> AccountStatus {
        AccountStatus {
            account: label.to_owned(),
            provider: "microsoft".to_owned(),
            state,
            ..Default::default()
        }
    }

    fn healthy_mail() -> MailboxSnapshot {
        mailbox(vec![], 0)
    }

    fn healthy_calendar() -> CalendarSnapshot {
        calendar(vec![], vec![])
    }

    fn run_at(
        now: DateTime<Utc>,
        mail: Option<&MailboxSnapshot>,
        cal: Option<&CalendarSnapshot>,
    ) -> (NeedsYouSnapshot, Vec<FredSourceStatus>) {
        needs_you(
            &SourceInputs {
                mailbox: mail,
                calendar: cal,
            },
            now,
            &WakeFlags::default(),
            &Freshness::default(),
        )
    }

    fn run(
        mail: Option<&MailboxSnapshot>,
        cal: Option<&CalendarSnapshot>,
    ) -> (NeedsYouSnapshot, Vec<FredSourceStatus>) {
        run_at(now(), mail, cal)
    }

    /// Only a calendar matters: the mailbox is healthy and empty.
    fn rows_of_calendar(cal: &CalendarSnapshot) -> Vec<NeedsYouRow> {
        run(Some(&healthy_mail()), Some(cal)).0.rows
    }

    /// Only a mailbox matters: the calendar is healthy and empty.
    fn rows_of_mailbox(mail: &MailboxSnapshot) -> Vec<NeedsYouRow> {
        run(Some(mail), Some(&healthy_calendar())).0.rows
    }

    fn ids(rows: &[NeedsYouRow]) -> Vec<&str> {
        rows.iter().map(|r| r.id.as_str()).collect()
    }

    fn status(statuses: &[FredSourceStatus], kind: FredSourceKind) -> FredSourceStatus {
        statuses
            .iter()
            .find(|s| s.source == kind)
            .unwrap_or_else(|| panic!("no status for {kind:?} in {statuses:?}"))
            .clone()
    }

    // ── R1 meeting_soon ───────────────────────────────────────────────────────

    #[test]
    fn a_rows_debug_names_no_subject_sender_or_link() {
        let row = NeedsYouRow {
            id: "slack:CANARY-id".into(),
            source: FredSourceKind::Slack,
            kind: NeedsYouKind::SlackDm,
            title: "CANARY-title".into(),
            from: Some("CANARY-sender".into()),
            at: None,
            account: Some("CANARY-account".into()),
            web_link: Some("https://example.test/CANARY-link".into()),
            join_url: Some("https://example.test/CANARY-join".into()),
            dimmed: false,
        };
        let shown = format!("{row:?} {:?}", vec![row.clone()]);
        assert!(!shown.contains("CANARY"), "{shown}");
        assert!(
            shown.contains("Slack") && shown.contains("SlackDm"),
            "{shown}"
        );
    }

    #[test]
    fn a_meeting_starting_in_ten_minutes_exactly_is_listed_as_meeting_soon() {
        let cal = calendar(vec![event("e1", minutes(10))], vec![]);
        let rows = rows_of_calendar(&cal);
        assert_eq!(ids(&rows), vec!["meeting:e1"]);
        assert_eq!(rows[0].kind, NeedsYouKind::MeetingSoon);
        assert_eq!(rows[0].source, FredSourceKind::Calendar);
        assert_eq!(rows[0].title, "title of e1");
        assert_eq!(rows[0].at, Some(at(minutes(10))));
    }

    #[test]
    fn a_meeting_starting_in_ten_minutes_and_a_second_is_not_listed_yet() {
        let cal = calendar(vec![event("e1", minutes(10) + 1)], vec![]);
        assert!(rows_of_calendar(&cal).is_empty());
    }

    #[test]
    fn a_meeting_stays_listed_until_ten_minutes_after_its_start_and_not_a_second_longer() {
        let cal = calendar(vec![event("e1", 0)], vec![]);
        let listed = |now| ids(&run_at(now, Some(&healthy_mail()), Some(&cal)).0.rows).len();
        assert_eq!(listed(at(0)), 1, "at its start");
        assert_eq!(listed(at(minutes(10) - 1)), 1, "nine minutes 59 seconds in");
        assert_eq!(listed(at(minutes(10))), 0, "ten minutes in: gone");
        assert_eq!(listed(at(minutes(11))), 0, "eleven minutes in: gone");
    }

    #[test]
    fn a_meeting_carries_its_join_link_organizer_and_account() {
        let cal = calendar(
            vec![CalendarEvent {
                online_meeting_url: Some("https://teams.example.com/join/1".to_owned()),
                organizer: Some("Olivia Organizer".to_owned()),
                web_link: Some("https://outlook.example.com/e1".to_owned()),
                account: Some("work".to_owned()),
                ..event("e1", minutes(5))
            }],
            vec![],
        );
        let rows = rows_of_calendar(&cal);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].join_url.as_deref(),
            Some("https://teams.example.com/join/1")
        );
        assert_eq!(rows[0].from.as_deref(), Some("Olivia Organizer"));
        assert_eq!(
            rows[0].web_link.as_deref(),
            Some("https://outlook.example.com/e1")
        );
        assert_eq!(rows[0].account.as_deref(), Some("work"));
    }

    #[test]
    fn all_day_cancelled_and_declined_events_are_never_meeting_soon() {
        let cal = calendar(
            vec![
                CalendarEvent {
                    is_all_day: true,
                    ..event("allday", minutes(5))
                },
                CalendarEvent {
                    is_cancelled: true,
                    ..event("cancelled-flag", minutes(5))
                },
                CalendarEvent {
                    status: "cancelled".to_owned(),
                    ..event("cancelled-status", minutes(5))
                },
                CalendarEvent {
                    response_status: "declined".to_owned(),
                    ..event("declined-response", minutes(5))
                },
                CalendarEvent {
                    status: "declined".to_owned(),
                    ..event("declined-status", minutes(5))
                },
            ],
            vec![],
        );
        assert!(rows_of_calendar(&cal).is_empty());
    }

    #[test]
    fn the_operators_own_event_inside_the_window_is_a_meeting_soon_row() {
        let cal = calendar(
            vec![CalendarEvent {
                is_organizer: true,
                response_status: "organizer".to_owned(),
                ..event("mine", minutes(3))
            }],
            vec![],
        );
        assert_eq!(ids(&rows_of_calendar(&cal)), vec!["meeting:mine"]);
    }

    #[test]
    fn tentative_and_unanswered_meetings_inside_the_window_are_listed() {
        let cal = calendar(
            vec![
                CalendarEvent {
                    response_status: "tentativelyAccepted".to_owned(),
                    ..event("maybe", minutes(2))
                },
                pending("unanswered", minutes(4)),
            ],
            vec![],
        );
        let rows = rows_of_calendar(&cal);
        let meetings: Vec<&str> = rows
            .iter()
            .filter(|r| r.kind == NeedsYouKind::MeetingSoon)
            .map(|r| r.id.as_str())
            .collect();
        assert_eq!(meetings, vec!["meeting:maybe", "meeting:unanswered"]);
    }

    #[test]
    fn a_meeting_seen_in_both_todays_events_and_the_pending_invites_is_one_row() {
        let both = pending("dup", minutes(5));
        let cal = calendar(vec![both.clone()], vec![both]);
        let rows = rows_of_calendar(&cal);
        let meetings = rows
            .iter()
            .filter(|r| r.kind == NeedsYouKind::MeetingSoon)
            .count();
        assert_eq!(meetings, 1);
    }

    #[test]
    fn an_event_without_a_start_is_never_listed() {
        let cal = calendar(
            vec![CalendarEvent {
                start: None,
                ..event("nostart", 0)
            }],
            vec![CalendarEvent {
                start: None,
                ..pending("nostart-invite", 0)
            }],
        );
        assert!(rows_of_calendar(&cal).is_empty());
    }

    // ── R2 invite ─────────────────────────────────────────────────────────────

    #[test]
    fn an_unanswered_invitation_for_tomorrow_is_an_invite_row() {
        let cal = calendar(vec![], vec![pending("inv", minutes(24 * 60))]);
        let rows = rows_of_calendar(&cal);
        assert_eq!(ids(&rows), vec!["invite:inv"]);
        assert_eq!(rows[0].kind, NeedsYouKind::Invite);
        assert_eq!(rows[0].source, FredSourceKind::Calendar);
        assert_eq!(rows[0].at, Some(at(minutes(24 * 60))));
        assert_eq!(
            rows[0].join_url, None,
            "only meeting_soon rows carry a join link"
        );
    }

    #[test]
    fn a_response_of_none_counts_as_unanswered() {
        let cal = calendar(
            vec![],
            vec![CalendarEvent {
                response_status: "none".to_owned(),
                ..event("none", minutes(60))
            }],
        );
        assert_eq!(ids(&rows_of_calendar(&cal)), vec!["invite:none"]);
    }

    #[test]
    fn invitations_the_operator_organized_answered_or_cancelled_are_not_invite_rows() {
        let later = minutes(24 * 60);
        let with_response = |id: &str, response: &str| CalendarEvent {
            response_status: response.to_owned(),
            ..event(id, later)
        };
        let cal = calendar(
            vec![],
            vec![
                CalendarEvent {
                    is_organizer: true,
                    ..pending("organizer", later)
                },
                with_response("accepted", "accepted"),
                with_response("tentative", "tentativelyAccepted"),
                with_response("declined", "declined"),
                CalendarEvent {
                    is_cancelled: true,
                    ..pending("cancelled-flag", later)
                },
                CalendarEvent {
                    status: "cancelled".to_owned(),
                    ..pending("cancelled-status", later)
                },
            ],
        );
        assert!(rows_of_calendar(&cal).is_empty());
    }

    #[test]
    fn an_invitation_leaves_the_list_when_its_start_passes() {
        let cal = calendar(vec![], vec![pending("inv", minutes(30))]);
        let listed = |now| {
            run_at(now, Some(&healthy_mail()), Some(&cal))
                .0
                .rows
                .iter()
                .any(|r| r.id == "invite:inv")
        };
        assert!(listed(at(0)), "before the start");
        assert!(listed(at(minutes(30) - 1)), "a second before the start");
        assert!(
            !listed(at(minutes(30))),
            "at the start it is no longer ahead"
        );
        assert!(!listed(at(minutes(31))), "after the start");
    }

    #[test]
    fn an_invitation_that_already_started_is_not_listed_even_if_unanswered() {
        // Long past, so it is not a meeting_soon row either.
        let cal = calendar(vec![], vec![pending("past", -minutes(30))]);
        assert!(rows_of_calendar(&cal).is_empty());
        // Just started: still a meeting to join, but no longer an invitation.
        let cal = calendar(vec![], vec![pending("just-started", -minutes(5))]);
        let rows = rows_of_calendar(&cal);
        assert_eq!(ids(&rows), vec!["meeting:just-started"]);
    }

    #[test]
    fn an_unanswered_event_that_is_only_in_todays_list_is_not_an_invite_row() {
        // The source decides what is an invite: today's plain events are not.
        let cal = calendar(vec![pending("today-only", minutes(120))], vec![]);
        assert!(rows_of_calendar(&cal).is_empty());
    }

    // ── R3 mail ───────────────────────────────────────────────────────────────

    #[test]
    fn every_unread_mail_is_a_row_and_read_mail_is_not() {
        let mail = mailbox(vec![unread("a", -60), read("b", -30), unread("c", -120)], 2);
        let rows = rows_of_mailbox(&mail);
        assert_eq!(ids(&rows), vec!["mail:a", "mail:c"]);
        assert!(rows.iter().all(|r| r.source == FredSourceKind::Mail));
        assert!(rows.iter().all(|r| r.kind == NeedsYouKind::UnreadMail));
    }

    #[test]
    fn a_vip_sender_makes_a_vip_mail_row() {
        let mail = mailbox(vec![vip("boss", -60), unread("plain", -30)], 2);
        let rows = rows_of_mailbox(&mail);
        let kind_of = |id: &str| rows.iter().find(|r| r.id == id).unwrap().kind;
        assert_eq!(kind_of("mail:boss"), NeedsYouKind::VipMail);
        assert_eq!(kind_of("mail:plain"), NeedsYouKind::UnreadMail);
    }

    #[test]
    fn a_read_vip_mail_is_not_a_row() {
        let mail = mailbox(
            vec![MailboxItem {
                is_read: true,
                ..vip("boss", -60)
            }],
            0,
        );
        assert!(rows_of_mailbox(&mail).is_empty());
    }

    #[test]
    fn a_mail_row_shows_the_senders_name_without_the_address() {
        let from = |raw: &str| {
            let mail = mailbox(
                vec![MailboxItem {
                    from: raw.to_owned(),
                    ..unread("m", -60)
                }],
                1,
            );
            rows_of_mailbox(&mail)[0].from.clone()
        };
        assert_eq!(
            from("Alice Smith <alice@example.com>").as_deref(),
            Some("Alice Smith")
        );
        assert_eq!(
            from("bob@example.com").as_deref(),
            Some("bob@example.com"),
            "a bare address stays as it is"
        );
    }

    #[test]
    fn a_mail_row_carries_the_subject_time_link_and_account() {
        let mail = mailbox(
            vec![MailboxItem {
                web_link: Some("https://outlook.example.com/m".to_owned()),
                account: Some("work".to_owned()),
                ..unread("m", -90)
            }],
            1,
        );
        let rows = rows_of_mailbox(&mail);
        assert_eq!(rows[0].title, "subject of m");
        assert_eq!(rows[0].at, Some(at(-90)));
        assert_eq!(
            rows[0].web_link.as_deref(),
            Some("https://outlook.example.com/m")
        );
        assert_eq!(rows[0].account.as_deref(), Some("work"));
        assert_eq!(rows[0].join_url, None);
    }

    // ── R4 count ──────────────────────────────────────────────────────────────

    fn unread_window(n: usize) -> Vec<MailboxItem> {
        (0..n)
            .map(|i| unread(&format!("m{i}"), -(i as i64)))
            .collect()
    }

    #[test]
    fn when_the_item_window_is_full_the_count_is_the_folders_unread_total() {
        let mail = mailbox(unread_window(100), 130);
        let (snapshot, _) = run(Some(&mail), Some(&healthy_calendar()));
        assert_eq!(snapshot.rows.len(), 100);
        assert_eq!(snapshot.count, 130);
    }

    #[test]
    fn a_full_window_that_holds_read_items_counts_only_the_unread_ones_as_rows() {
        let mut items = unread_window(60);
        items.extend((0..40).map(|i| read(&format!("r{i}"), -1000 - i)));
        let mail = mailbox(items, 90);
        let (snapshot, _) = run(Some(&mail), Some(&healthy_calendar()));
        assert_eq!(snapshot.rows.len(), 60);
        assert_eq!(
            snapshot.count, 90,
            "60 rows plus the 30 unread beyond the window"
        );
    }

    #[test]
    fn when_the_window_is_not_full_the_count_equals_the_rows() {
        // The folder total says more, but the window holds everything it could:
        // below 100 items the snapshot is complete, so the rows are the count.
        let mail = mailbox(unread_window(99), 130);
        let (snapshot, _) = run(Some(&mail), Some(&healthy_calendar()));
        assert_eq!(snapshot.rows.len(), 99);
        assert_eq!(snapshot.count, 99);
    }

    #[test]
    fn a_folder_total_below_the_unread_rows_never_lowers_the_count_below_the_rows() {
        let mail = mailbox(unread_window(100), 40);
        let (snapshot, _) = run(Some(&mail), Some(&healthy_calendar()));
        assert_eq!(snapshot.count, 100);
    }

    #[test]
    fn the_count_adds_calendar_rows_to_mail_rows_and_the_remainder() {
        let mut items = unread_window(100);
        items.push(read("r", -5000));
        let mail = mailbox(items, 110);
        let cal = calendar(
            vec![event("soon", minutes(5))],
            vec![pending("inv", minutes(24 * 60))],
        );
        let (snapshot, _) = run(Some(&mail), Some(&cal));
        assert_eq!(snapshot.rows.len(), 102);
        assert_eq!(
            snapshot.count, 112,
            "102 rows plus 10 unread beyond the window"
        );
    }

    // ── R5 order and cap ──────────────────────────────────────────────────────

    #[test]
    fn rows_are_ordered_meetings_then_vip_mail_then_invites_then_unread_mail() {
        let mail = mailbox(
            vec![
                unread("u-old", -3000),
                vip("v-old", -2000),
                unread("u-new", -100),
                vip("v-new", -50),
                vip("v-mid", -1000),
                unread("u-mid", -1500),
            ],
            6,
        );
        let cal = calendar(
            vec![
                event("m-late", minutes(8)),
                event("m-early", minutes(1)),
                event("m-started", -minutes(5)),
            ],
            vec![
                pending("i-late", minutes(3 * 24 * 60)),
                pending("i-early", minutes(60)),
                pending("i-mid", minutes(24 * 60)),
            ],
        );
        let (snapshot, _) = run(Some(&mail), Some(&cal));
        assert_eq!(
            ids(&snapshot.rows),
            vec![
                // meetings: soonest start first
                "meeting:m-started",
                "meeting:m-early",
                "meeting:m-late",
                // vip mail: newest first
                "mail:v-new",
                "mail:v-mid",
                "mail:v-old",
                // invites: soonest first
                "invite:i-early",
                "invite:i-mid",
                "invite:i-late",
                // unread mail: newest first
                "mail:u-new",
                "mail:u-mid",
                "mail:u-old",
            ]
        );
    }

    #[test]
    fn the_order_does_not_depend_on_the_order_the_sources_listed_things() {
        let mut items = vec![unread("a", -10), unread("b", -20), unread("c", -30)];
        let forward = rows_of_mailbox(&mailbox(items.clone(), 3));
        items.reverse();
        let backward = rows_of_mailbox(&mailbox(items, 3));
        assert_eq!(ids(&forward), vec!["mail:a", "mail:b", "mail:c"]);
        assert_eq!(forward, backward);
    }

    #[test]
    fn only_two_hundred_rows_are_sent_but_the_count_is_the_whole_number() {
        let items: Vec<MailboxItem> = (0..250)
            .map(|i| unread(&format!("m{i:03}"), -(i as i64)))
            .collect();
        let mail = mailbox(items, 300);
        let cal = calendar(vec![event("soon", minutes(5))], vec![]);
        let (snapshot, _) = run(Some(&mail), Some(&cal));
        assert_eq!(MAX_ROWS, 200);
        assert_eq!(snapshot.rows.len(), 200);
        assert_eq!(
            snapshot.count, 301,
            "251 rows plus the 50 unread beyond the item window"
        );
        assert_eq!(
            snapshot.rows[0].id, "meeting:soon",
            "the cap drops the end of the list"
        );
        assert_eq!(snapshot.rows[1].id, "mail:m000", "newest mail first");
        assert_eq!(
            snapshot.rows[199].id, "mail:m198",
            "the oldest mail is what is cut"
        );
    }

    // ── R6 states ─────────────────────────────────────────────────────────────

    fn expected_word(state: SourceState) -> FredSourceState {
        match state {
            SourceState::Loading => FredSourceState::CatchingUp,
            SourceState::Fresh | SourceState::Empty => FredSourceState::Checked,
            SourceState::Stale | SourceState::Error => FredSourceState::Stale,
            SourceState::RateLimited => FredSourceState::RateLimited,
            SourceState::Unauthenticated => FredSourceState::SignedOut,
            SourceState::NotConfigured => FredSourceState::NotSetUp,
        }
    }

    #[test]
    fn every_snapshot_state_maps_to_exactly_one_word() {
        let table = [
            (SourceState::Loading, FredSourceState::CatchingUp),
            (SourceState::Fresh, FredSourceState::Checked),
            (SourceState::Empty, FredSourceState::Checked),
            (SourceState::Stale, FredSourceState::Stale),
            (SourceState::Error, FredSourceState::Stale),
            (SourceState::RateLimited, FredSourceState::RateLimited),
            (SourceState::Unauthenticated, FredSourceState::SignedOut),
            (SourceState::NotConfigured, FredSourceState::NotSetUp),
        ];
        assert_eq!(
            table.len(),
            ALL_STATES.len(),
            "the table covers every state"
        );
        for state in ALL_STATES {
            let expected = table.iter().find(|(s, _)| *s == state).unwrap().1;
            assert_eq!(map_state(state), expected, "{state:?}");
        }
    }

    #[test]
    fn each_source_reports_the_word_for_its_snapshot_state_with_checked_at_and_has_data() {
        let updated = Some(at(-45));
        for state in ALL_STATES {
            let mail = mailbox_in(state, updated);
            let cal = calendar_in(state, updated);
            let (_, statuses) = run(Some(&mail), Some(&cal));
            for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
                let s = status(&statuses, kind);
                assert_eq!(s.state, expected_word(state), "{kind:?} in {state:?}");
                assert_eq!(s.checked_at, updated, "{kind:?} in {state:?}");
                assert!(s.has_data, "{kind:?} in {state:?}");
            }
        }
    }

    #[test]
    fn a_snapshot_that_never_succeeded_has_no_checked_at_and_no_data() {
        for state in ALL_STATES {
            let mail = mailbox_in(state, None);
            let cal = calendar_in(state, None);
            let (_, statuses) = run(Some(&mail), Some(&cal));
            for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
                let s = status(&statuses, kind);
                assert_eq!(s.checked_at, None, "{kind:?} in {state:?}");
                assert!(!s.has_data, "{kind:?} in {state:?}");
            }
        }
    }

    #[test]
    fn retry_at_is_reported_only_while_rate_limited() {
        let retry = Some(at(90));
        for state in ALL_STATES {
            let mail = MailboxSnapshot {
                retry_at: retry,
                ..mailbox_in(state, Some(at(-45)))
            };
            let cal = CalendarSnapshot {
                retry_at: retry,
                ..calendar_in(state, Some(at(-45)))
            };
            let (_, statuses) = run(Some(&mail), Some(&cal));
            for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
                let s = status(&statuses, kind);
                if state == SourceState::RateLimited {
                    assert_eq!(s.retry_at, retry, "{kind:?}");
                    assert_eq!(s.state, FredSourceState::RateLimited);
                } else {
                    assert_eq!(s.retry_at, None, "{kind:?} in {state:?}");
                }
            }
        }
    }

    #[test]
    fn a_source_with_no_snapshot_yet_is_catching_up_with_nothing_checked() {
        let (_, statuses) = run(None, None);
        for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
            let s = status(&statuses, kind);
            assert_eq!(s.state, FredSourceState::CatchingUp, "{kind:?}");
            assert_eq!(s.checked_at, None);
            assert_eq!(s.retry_at, None);
            assert!(!s.has_data);
            assert!(s.failing_accounts.is_empty());
        }
    }

    #[test]
    fn a_woken_source_is_catching_up_whatever_its_last_snapshot_said() {
        for state in ALL_STATES {
            let mail = mailbox_in(state, Some(at(-45)));
            let cal = calendar_in(state, Some(at(-45)));
            let (_, statuses) = needs_you(
                &SourceInputs {
                    mailbox: Some(&mail),
                    calendar: Some(&cal),
                },
                now(),
                &WakeFlags::all(),
                &Freshness::default(),
            );
            for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
                assert_eq!(
                    status(&statuses, kind).state,
                    FredSourceState::CatchingUp,
                    "{kind:?} woken while {state:?}"
                );
            }
        }
    }

    #[test]
    fn waking_one_source_leaves_the_other_alone() {
        let (mail, cal) = (healthy_mail(), healthy_calendar());
        let run_with = |flags: WakeFlags| {
            needs_you(
                &SourceInputs {
                    mailbox: Some(&mail),
                    calendar: Some(&cal),
                },
                now(),
                &flags,
                &Freshness::default(),
            )
            .1
        };
        let only_mail = run_with(WakeFlags {
            mail: true,
            calendar: false,
        });
        assert_eq!(
            status(&only_mail, FredSourceKind::Mail).state,
            FredSourceState::CatchingUp
        );
        assert_eq!(
            status(&only_mail, FredSourceKind::Calendar).state,
            FredSourceState::Checked
        );
        let only_calendar = run_with(WakeFlags {
            mail: false,
            calendar: true,
        });
        assert_eq!(
            status(&only_calendar, FredSourceKind::Mail).state,
            FredSourceState::Checked
        );
        assert_eq!(
            status(&only_calendar, FredSourceKind::Calendar).state,
            FredSourceState::CatchingUp
        );
    }

    #[test]
    fn a_woken_source_with_no_snapshot_is_still_catching_up() {
        let (_, statuses) = needs_you(
            &SourceInputs::default(),
            now(),
            &WakeFlags::all(),
            &Freshness::default(),
        );
        for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
            assert_eq!(status(&statuses, kind).state, FredSourceState::CatchingUp);
        }
    }

    #[test]
    fn failing_accounts_names_the_accounts_whose_own_read_is_failing() {
        let mail = MailboxSnapshot {
            state: SourceState::Stale,
            accounts: vec![
                account("healthy", SourceState::Fresh),
                account("old", SourceState::Stale),
                account("broken", SourceState::Error),
                account("slow-down", SourceState::RateLimited),
                account("signed-out", SourceState::Unauthenticated),
                account("empty-inbox", SourceState::Empty),
                account("loading", SourceState::Loading),
                account("unset", SourceState::NotConfigured),
            ],
            ..mailbox(vec![], 0)
        };
        let (_, statuses) = run(Some(&mail), Some(&healthy_calendar()));
        assert_eq!(
            status(&statuses, FredSourceKind::Mail).failing_accounts,
            vec!["old", "broken", "slow-down", "signed-out"]
        );
        assert!(status(&statuses, FredSourceKind::Calendar)
            .failing_accounts
            .is_empty());
    }

    // ── R7 summary ────────────────────────────────────────────────────────────

    #[test]
    fn with_rows_the_summary_is_has_items() {
        let mail = mailbox(vec![unread("a", -60)], 1);
        let (snapshot, _) = run(Some(&mail), Some(&healthy_calendar()));
        assert_eq!(snapshot.summary, NeedsYouSummary::HasItems);
        assert_eq!(snapshot.count, 1);
    }

    #[test]
    fn with_rows_the_summary_is_has_items_even_when_a_source_is_failing() {
        let mail = MailboxSnapshot {
            state: SourceState::Stale,
            ..mailbox(vec![unread("a", -60)], 1)
        };
        let (snapshot, _) = run(Some(&mail), None);
        assert_eq!(snapshot.summary, NeedsYouSummary::HasItems);
    }

    #[test]
    fn nothing_listed_with_both_sources_freshly_read_is_clear() {
        let (snapshot, _) = run(Some(&healthy_mail()), Some(&healthy_calendar()));
        assert!(snapshot.rows.is_empty());
        assert_eq!(snapshot.count, 0);
        assert_eq!(snapshot.summary, NeedsYouSummary::Clear);
        assert_eq!(snapshot.worst, None);
    }

    #[test]
    fn an_empty_state_counts_as_read_and_so_can_be_clear() {
        let mail = mailbox_in(SourceState::Empty, Some(at(-5)));
        let cal = calendar_in(SourceState::Empty, Some(at(-5)));
        let (snapshot, _) = run(Some(&mail), Some(&cal));
        assert_eq!(snapshot.summary, NeedsYouSummary::Clear);
    }

    #[test]
    fn the_default_freshness_is_two_minutes_for_mail_and_five_for_the_calendar() {
        let w = Freshness::default();
        assert_eq!(w.mail, Duration::minutes(2));
        assert_eq!(w.calendar, Duration::minutes(5));
    }

    #[test]
    fn a_mail_read_exactly_two_minutes_old_still_allows_clear_and_one_second_older_does_not() {
        let cal = healthy_calendar();
        let summary_with_mail_age = |age_secs: i64| {
            let mail = mailbox_in(SourceState::Fresh, Some(at(-age_secs)));
            run(Some(&mail), Some(&cal)).0.summary
        };
        assert_eq!(summary_with_mail_age(minutes(2)), NeedsYouSummary::Clear);
        assert_eq!(
            summary_with_mail_age(minutes(2) + 1),
            NeedsYouSummary::Unknown
        );
    }

    #[test]
    fn a_calendar_read_exactly_five_minutes_old_still_allows_clear_and_one_second_older_does_not() {
        let mail = healthy_mail();
        let summary_with_calendar_age = |age_secs: i64| {
            let cal = calendar_in(SourceState::Fresh, Some(at(-age_secs)));
            run(Some(&mail), Some(&cal)).0.summary
        };
        assert_eq!(
            summary_with_calendar_age(minutes(5)),
            NeedsYouSummary::Clear
        );
        assert_eq!(
            summary_with_calendar_age(minutes(5) + 1),
            NeedsYouSummary::Unknown
        );
    }

    #[test]
    fn a_calendar_read_three_minutes_ago_is_fine_but_a_mail_read_three_minutes_ago_is_not() {
        let (stale_mail, ok_mail) = (
            mailbox_in(SourceState::Fresh, Some(at(-minutes(3)))),
            healthy_mail(),
        );
        let (old_cal, ok_cal) = (
            calendar_in(SourceState::Fresh, Some(at(-minutes(3)))),
            healthy_calendar(),
        );
        assert_eq!(
            run(Some(&ok_mail), Some(&old_cal)).0.summary,
            NeedsYouSummary::Clear
        );
        assert_eq!(
            run(Some(&stale_mail), Some(&ok_cal)).0.summary,
            NeedsYouSummary::Unknown
        );
    }

    #[test]
    fn a_wider_freshness_window_is_honoured() {
        let mail = mailbox_in(SourceState::Fresh, Some(at(-minutes(10))));
        let cal = healthy_calendar();
        let windows = Freshness {
            mail: Duration::minutes(15),
            calendar: Duration::minutes(5),
        };
        let (snapshot, _) = needs_you(
            &SourceInputs {
                mailbox: Some(&mail),
                calendar: Some(&cal),
            },
            now(),
            &WakeFlags::default(),
            &windows,
        );
        assert_eq!(snapshot.summary, NeedsYouSummary::Clear);
    }

    #[test]
    fn nothing_is_ever_clear_when_a_source_is_not_healthy_or_not_read() {
        // Each case: one broken source, the other perfectly fine.
        for state in ALL_STATES {
            if matches!(state, SourceState::Fresh | SourceState::Empty) {
                continue;
            }
            let broken_mail = mailbox_in(state, Some(at(-5)));
            let broken_cal = calendar_in(state, Some(at(-5)));
            assert_eq!(
                run(Some(&broken_mail), Some(&healthy_calendar())).0.summary,
                NeedsYouSummary::Unknown,
                "mail {state:?}"
            );
            assert_eq!(
                run(Some(&healthy_mail()), Some(&broken_cal)).0.summary,
                NeedsYouSummary::Unknown,
                "calendar {state:?}"
            );
        }
    }

    #[test]
    fn at_first_launch_with_nothing_read_the_summary_is_unknown_never_clear() {
        assert_eq!(run(None, None).0.summary, NeedsYouSummary::Unknown);
        assert_eq!(
            run(Some(&healthy_mail()), None).0.summary,
            NeedsYouSummary::Unknown,
            "calendar has not produced anything"
        );
        assert_eq!(
            run(None, Some(&healthy_calendar())).0.summary,
            NeedsYouSummary::Unknown,
            "mail has not produced anything"
        );
    }

    #[test]
    fn a_first_launch_whose_reads_failed_is_unknown_with_nothing_checked() {
        let mail = mailbox_in(SourceState::Error, None);
        let cal = calendar_in(SourceState::Error, None);
        let (snapshot, statuses) = run(Some(&mail), Some(&cal));
        assert_eq!(snapshot.summary, NeedsYouSummary::Unknown);
        assert!(snapshot.rows.is_empty());
        for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
            let s = status(&statuses, kind);
            assert_eq!(s.state, FredSourceState::Stale);
            assert_eq!(s.checked_at, None);
            assert!(!s.has_data);
        }
    }

    #[test]
    fn a_checked_source_with_no_checked_time_is_never_enough_for_clear() {
        let mail = mailbox_in(SourceState::Fresh, None);
        let (snapshot, _) = run(Some(&mail), Some(&healthy_calendar()));
        assert_eq!(snapshot.summary, NeedsYouSummary::Unknown);
    }

    #[test]
    fn a_woken_source_makes_the_summary_unknown_until_it_reads_again() {
        let (mail, cal) = (healthy_mail(), healthy_calendar());
        let (snapshot, _) = needs_you(
            &SourceInputs {
                mailbox: Some(&mail),
                calendar: Some(&cal),
            },
            now(),
            &WakeFlags {
                mail: false,
                calendar: true,
            },
            &Freshness::default(),
        );
        assert_eq!(snapshot.summary, NeedsYouSummary::Unknown);
    }

    #[test]
    fn a_source_that_is_not_set_up_never_lets_the_list_say_clear() {
        let mail = mailbox_in(SourceState::NotConfigured, None);
        let (snapshot, statuses) = run(Some(&mail), Some(&healthy_calendar()));
        assert_eq!(
            status(&statuses, FredSourceKind::Mail).state,
            FredSourceState::NotSetUp
        );
        assert_eq!(snapshot.summary, NeedsYouSummary::Unknown);
    }

    #[test]
    fn the_summary_ages_as_time_passes_with_nothing_new_read() {
        let (mail, cal) = (healthy_mail(), healthy_calendar());
        assert_eq!(
            run_at(at(0), Some(&mail), Some(&cal)).0.summary,
            NeedsYouSummary::Clear
        );
        // Mail was read 10 s before now(); 2 minutes after that it is too old.
        assert_eq!(
            run_at(at(minutes(2)), Some(&mail), Some(&cal)).0.summary,
            NeedsYouSummary::Unknown
        );
    }

    // ── R7 dimming ────────────────────────────────────────────────────────────

    #[test]
    fn rows_of_a_stale_source_stay_but_are_dimmed() {
        let mail = MailboxSnapshot {
            state: SourceState::Stale,
            ..mailbox(vec![unread("a", -60)], 1)
        };
        let rows = rows_of_mailbox(&mail);
        assert_eq!(ids(&rows), vec!["mail:a"]);
        assert!(rows[0].dimmed);
    }

    #[test]
    fn rows_of_a_rate_limited_source_stay_but_are_dimmed() {
        let cal = CalendarSnapshot {
            state: SourceState::RateLimited,
            retry_at: Some(at(60)),
            ..calendar(
                vec![event("m", minutes(5))],
                vec![pending("i", minutes(600))],
            )
        };
        let rows = rows_of_calendar(&cal);
        assert_eq!(ids(&rows), vec!["meeting:m", "invite:i"]);
        assert!(rows.iter().all(|r| r.dimmed));
    }

    #[test]
    fn rows_of_a_healthy_source_are_not_dimmed_and_a_failing_source_does_not_dim_the_other() {
        let mail = MailboxSnapshot {
            state: SourceState::Stale,
            ..mailbox(vec![unread("a", -60)], 1)
        };
        let cal = calendar(vec![event("m", minutes(5))], vec![]);
        let (snapshot, _) = run(Some(&mail), Some(&cal));
        let dimmed = |id: &str| snapshot.rows.iter().find(|r| r.id == id).unwrap().dimmed;
        assert!(dimmed("mail:a"));
        assert!(!dimmed("meeting:m"));

        let fresh_rows = rows_of_mailbox(&mailbox(vec![unread("b", -60)], 1));
        assert!(!fresh_rows[0].dimmed);
    }

    #[test]
    fn in_multi_account_mode_only_the_rows_of_failing_accounts_are_dimmed() {
        let item = |id: &str, account: &str, ago: i64| MailboxItem {
            account: Some(account.to_owned()),
            ..unread(id, -ago)
        };
        let mail = MailboxSnapshot {
            state: SourceState::Stale,
            accounts: vec![
                account("work", SourceState::Stale),
                account("personal", SourceState::Fresh),
            ],
            ..mailbox(
                vec![
                    item("w1", "work", 10),
                    item("p1", "personal", 20),
                    item("w2", "work", 30),
                ],
                3,
            )
        };
        let rows = rows_of_mailbox(&mail);
        let dimmed = |id: &str| rows.iter().find(|r| r.id == id).unwrap().dimmed;
        assert!(dimmed("mail:w1"));
        assert!(dimmed("mail:w2"));
        assert!(
            !dimmed("mail:p1"),
            "the healthy account's row is not dimmed"
        );
    }

    #[test]
    fn in_multi_account_mode_calendar_rows_dim_per_account_too() {
        let on = |account: &str, mut ev: CalendarEvent| {
            ev.account = Some(account.to_owned());
            ev
        };
        let cal = CalendarSnapshot {
            state: SourceState::Stale,
            accounts: vec![
                account("work", SourceState::Stale),
                account("personal", SourceState::Fresh),
            ],
            ..calendar(
                vec![
                    on("work", event("wm", minutes(3))),
                    on("personal", event("pm", minutes(4))),
                ],
                vec![
                    on("work", pending("wi", minutes(600))),
                    on("personal", pending("pi", minutes(700))),
                ],
            )
        };
        let rows = rows_of_calendar(&cal);
        let dimmed = |id: &str| rows.iter().find(|r| r.id == id).unwrap().dimmed;
        assert!(dimmed("meeting:wm"));
        assert!(!dimmed("meeting:pm"));
        assert!(dimmed("invite:wi"));
        assert!(!dimmed("invite:pi"));
    }

    // ── worst ─────────────────────────────────────────────────────────────────

    fn worst_for(mail: SourceState, cal: SourceState) -> Option<FredSourceStatus> {
        let (mail, cal) = (
            mailbox_in(mail, Some(at(-5))),
            calendar_in(cal, Some(at(-5))),
        );
        run(Some(&mail), Some(&cal)).0.worst
    }

    #[test]
    fn there_is_no_worst_source_when_every_source_is_checked() {
        assert_eq!(worst_for(SourceState::Fresh, SourceState::Empty), None);
    }

    #[test]
    fn severity_ranks_the_words_from_signed_out_down_to_checked() {
        let ranked = [
            FredSourceState::SignedOut,
            FredSourceState::Stale,
            FredSourceState::RateLimited,
            FredSourceState::LiveOff,
            FredSourceState::CatchingUp,
            FredSourceState::NotSetUp,
            FredSourceState::Checked,
        ];
        let severities: Vec<u8> = ranked.iter().map(|s| s.severity()).collect();
        assert_eq!(severities, vec![6, 5, 4, 3, 2, 1, 0]);
        assert_eq!(FredSourceState::Live.severity(), 0);
    }

    #[test]
    fn worst_names_the_source_with_the_most_severe_state() {
        // In ascending severity.
        let ladder = [
            SourceState::Fresh,
            SourceState::NotConfigured,
            SourceState::Loading,
            SourceState::RateLimited,
            SourceState::Stale,
            SourceState::Unauthenticated,
        ];
        for (i, lower) in ladder.iter().enumerate() {
            for higher in &ladder[i + 1..] {
                let calendar_is_worse = worst_for(*lower, *higher).expect("something is wrong");
                assert_eq!(
                    calendar_is_worse.source,
                    FredSourceKind::Calendar,
                    "mail {lower:?}, calendar {higher:?}"
                );
                assert_eq!(calendar_is_worse.state, expected_word(*higher));

                let mail_is_worse = worst_for(*higher, *lower).expect("something is wrong");
                assert_eq!(
                    mail_is_worse.source,
                    FredSourceKind::Mail,
                    "mail {higher:?}, calendar {lower:?}"
                );
                assert_eq!(mail_is_worse.state, expected_word(*higher));
            }
        }
    }

    #[test]
    fn equally_bad_sources_are_broken_by_kind_order_mail_first() {
        let worst = worst_for(SourceState::Stale, SourceState::Stale).unwrap();
        assert_eq!(worst.source, FredSourceKind::Mail);
        let worst = worst_for(SourceState::Unauthenticated, SourceState::Unauthenticated).unwrap();
        assert_eq!(worst.source, FredSourceKind::Mail);
        let worst = worst_for(SourceState::Loading, SourceState::Loading).unwrap();
        assert_eq!(worst.source, FredSourceKind::Mail);
    }

    #[test]
    fn stale_and_error_are_equally_bad_because_both_are_the_word_stale() {
        let worst = worst_for(SourceState::Fresh, SourceState::Error).unwrap();
        assert_eq!(worst.source, FredSourceKind::Calendar);
        assert_eq!(worst.state, FredSourceState::Stale);
        let tie = worst_for(SourceState::Error, SourceState::Stale).unwrap();
        assert_eq!(tie.source, FredSourceKind::Mail);
    }

    #[test]
    fn worst_is_the_same_status_the_sources_list_reports() {
        let mail = MailboxSnapshot {
            retry_at: Some(at(30)),
            ..mailbox_in(SourceState::RateLimited, Some(at(-5)))
        };
        let (snapshot, statuses) = run(Some(&mail), Some(&healthy_calendar()));
        assert_eq!(
            snapshot.worst,
            Some(status(&statuses, FredSourceKind::Mail))
        );
        assert_eq!(snapshot.worst.unwrap().retry_at, Some(at(30)));
    }

    #[test]
    fn a_source_that_has_not_read_yet_is_the_worst_over_a_healthy_one() {
        let (snapshot, _) = run(Some(&healthy_mail()), None);
        let worst = snapshot.worst.expect("catching up is worse than checked");
        assert_eq!(worst.source, FredSourceKind::Calendar);
        assert_eq!(worst.state, FredSourceState::CatchingUp);
    }

    // ── the wire words ────────────────────────────────────────────────────────

    #[test]
    fn the_closed_vocabulary_is_spelled_the_documented_way_on_the_wire() {
        fn word<T: Serialize>(v: &T) -> String {
            serde_json::to_string(v).unwrap()
        }
        assert_eq!(word(&FredSourceState::CatchingUp), "\"catching_up\"");
        assert_eq!(word(&FredSourceState::Checked), "\"checked\"");
        assert_eq!(word(&FredSourceState::Stale), "\"stale\"");
        assert_eq!(word(&FredSourceState::RateLimited), "\"rate_limited\"");
        assert_eq!(word(&FredSourceState::SignedOut), "\"signed_out\"");
        assert_eq!(word(&FredSourceState::NotSetUp), "\"not_set_up\"");
        assert_eq!(word(&FredSourceState::Live), "\"live\"");
        assert_eq!(word(&FredSourceState::LiveOff), "\"live_off\"");
        assert_eq!(word(&NeedsYouKind::MeetingSoon), "\"meeting_soon\"");
        assert_eq!(word(&NeedsYouKind::VipMail), "\"vip_mail\"");
        assert_eq!(word(&NeedsYouKind::UnreadMail), "\"unread_mail\"");
        assert_eq!(word(&NeedsYouKind::Invite), "\"invite\"");
        assert_eq!(word(&NeedsYouSummary::HasItems), "\"has_items\"");
        assert_eq!(word(&NeedsYouSummary::Clear), "\"clear\"");
        assert_eq!(word(&NeedsYouSummary::Unknown), "\"unknown\"");
        assert_eq!(word(&FredSourceKind::Mail), "\"mail\"");
    }

    #[test]
    fn a_word_from_a_newer_daemon_decodes_as_unknown_instead_of_failing() {
        let state: FredSourceState = serde_json::from_str("\"snoozed\"").unwrap();
        assert_eq!(state, FredSourceState::Unknown);
        let kind: FredSourceKind = serde_json::from_str("\"teams\"").unwrap();
        assert_eq!(kind, FredSourceKind::Unknown);
        let row: NeedsYouKind = serde_json::from_str("\"reminder\"").unwrap();
        assert_eq!(row, NeedsYouKind::Unknown);
        let summary: NeedsYouSummary = serde_json::from_str("\"mostly_quiet\"").unwrap();
        assert_eq!(summary, NeedsYouSummary::Unknown);
    }

    #[test]
    fn rows_never_leak_unset_options_onto_the_wire() {
        let mail = mailbox(vec![unread("a", -60)], 1);
        let rows = rows_of_mailbox(&mail);
        let json: serde_json::Value = serde_json::to_value(&rows[0]).unwrap();
        assert!(json.get("join_url").is_none());
        assert!(json.get("account").is_none());
        assert_eq!(json["dimmed"], serde_json::json!(false));
    }
}
