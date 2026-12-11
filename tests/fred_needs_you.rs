//! Fred's "Needs you" list, end to end: what the real Microsoft sources
//! publish, run through `needs_you`, is what the operator sees.
//!
//! Every source test runs its own wiremock "Microsoft" (Graph on one server)
//! and its own temp dir, and drives the real native sources through
//! `spawn_with_dirty(GraphClient, Config, FredTiming, dirty_rx)` exactly as the
//! daemon does (ONE shared `GraphClient`). The mock is a small stateful fake
//! (`Fake`): a test changes what Graph answers between reads instead of
//! re-mounting mocks. Nothing here touches the user's config, token cache,
//! daemon, Graph, m365 or Google.
//!
//! Determinism. Most tests set the poll interval to an hour and make each read
//! happen on demand through the dirty channel, so ONE trigger is exactly ONE
//! read and the next published snapshot is that read's result. Times in the
//! pure tests are built from a fixed UTC instant. Tests that use real sockets
//! run on real time; the one test of the poll rate uses a tiny injected poll and
//! asserts a bound that real time can only make looser. Tests that touch the
//! process-global `fred_refresh` state take `GLOBAL` (one at a time); the wake
//! test runs on paused time and has no sockets.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{
    DateTime, Duration as ChronoDuration, FixedOffset, NaiveDate, TimeZone, Timelike, Utc,
};
use chrono_tz::America::Chicago;
use nostromo::config::{Config, FredAccount, FredProvider};
use nostromo::data::fred_accounts::{merge_calendars, merge_mailboxes};
use nostromo::data::fred_calendar::{CalendarEvent, CalendarSnapshot};
use nostromo::data::fred_calendar_native::{
    read_window, FredCalendarNativeSource, CALENDAR_PAGE_SIZE, INCOMPLETE_REASON,
    MAX_CALENDAR_PAGES,
};
use nostromo::data::fred_mailbox::{MailboxItem, MailboxSnapshot};
use nostromo::data::fred_mailbox_native::{FredMailboxNativeSource, FredTiming, CALENDAR_POLL};
use nostromo::data::fred_needs_you::{
    needs_you, needs_you_in, FredSourceKind, FredSourceState, FredSourceStatus, Freshness,
    NeedsYouKind, NeedsYouRow, NeedsYouSnapshot, NeedsYouSummary, SourceInputs, WakeFlags,
};
use nostromo::data::fred_refresh::{self, FredRefreshReason};
use nostromo::data::fred_wake;
use nostromo::data::graph_client::{GraphClient, GraphOptions};
use nostromo::data::work::model::SourceState;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{mpsc, watch};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// Upper bound for anything we wait on. Generous: the happy path takes
/// milliseconds; this only matters when something is broken.
const WAIT: Duration = Duration::from_secs(20);

const DELTA: &str = "/me/mailFolders/inbox/messages/delta";
const FOLDER: &str = "/me/mailFolders/inbox";
const CALENDAR_VIEW: &str = "/me/calendarView";

const ACCESS_TOKEN: &str = "fake-at";
const REFRESH_TOKEN: &str = "fake-rt";

/// Held by every test that installs a state directory into `fred_refresh`
/// (process-wide state) so they run one at a time.
static GLOBAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

// ═════════════════════════════════════════════════════════════════════════════
// The fake Microsoft
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Default)]
struct Fake {
    /// The first delta answer (the inbox window); afterwards `changes`.
    initial_mail: Mutex<Option<Vec<Value>>>,
    /// Messages the NEXT delta call reports (then cleared).
    mail_changes: Mutex<Vec<Value>>,
    unread: AtomicU64,
    /// What `calendarView` answers.
    events: Mutex<Vec<Value>>,
    delta_hits: AtomicUsize,
    calendar_hits: AtomicUsize,
    /// Every mail / calendar request fails with a 500.
    fail_mail: AtomicBool,
    fail_calendar: AtomicBool,
    /// When set, `calendarView` answers in pages (see [`PagedCalendar`]).
    paged_calendar: Mutex<Option<PagedCalendar>>,
    /// Every `calendarView` request URL, in arrival order.
    calendar_urls: Mutex<Vec<String>>,
    /// Number every answer ("read-N" for the N-th request) so a test can tell
    /// WHICH read a published snapshot came from, whatever the scheduling.
    stamp_reads: AtomicBool,
    /// `calendarView` answers 400 to `$top=1000` (and 200 to a smaller page).
    refuse_big_pages: AtomicBool,
}

/// A calendar that answers one event per page, linking each page to the next
/// until `pages` (never, for `usize::MAX`).
#[derive(Clone)]
struct PagedCalendar {
    pages: usize,
    /// The operator's response on every event ("notResponded" is an invite).
    response: &'static str,
    start: DateTime<Utc>,
}

impl Fake {
    fn set_inbox(&self, window: Vec<Value>, unread: u64) {
        *self.initial_mail.lock().unwrap() = Some(window);
        self.unread.store(unread, SeqCst);
    }

    /// The next mail read reports these changes; the folder says `unread`.
    fn change_inbox(&self, changes: Vec<Value>, unread: u64) {
        *self.mail_changes.lock().unwrap() = changes;
        self.unread.store(unread, SeqCst);
    }

    fn set_events(&self, events: Vec<Value>) {
        *self.events.lock().unwrap() = events;
    }

    fn calendar_reads(&self) -> usize {
        self.calendar_hits.load(SeqCst)
    }

    fn mail_reads(&self) -> usize {
        self.delta_hits.load(SeqCst)
    }

    fn calendar_urls(&self) -> Vec<String> {
        self.calendar_urls.lock().unwrap().clone()
    }

    /// The calendar answers `pages` pages of one event each (`usize::MAX`: a
    /// next page forever). Returns when the events start.
    fn page_calendar(&self, pages: usize, response: &'static str) -> DateTime<Utc> {
        let start = whole_seconds_now() + ChronoDuration::days(2);
        *self.paged_calendar.lock().unwrap() = Some(PagedCalendar {
            pages,
            response,
            start,
        });
        start
    }
}

struct Env {
    _server: MockServer,
    _dir: TempDir,
    graph: GraphClient,
    config: Config,
    fake: Arc<Fake>,
}

impl Env {
    fn state_dir(&self) -> PathBuf {
        self.config.fred_state_dir()
    }
}

/// A mock Microsoft with a signed-in client, the fake wired up for the mail
/// and calendar paths, and a temp Fred state directory.
async fn env(vip_senders: &[&str]) -> Env {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let token_cache = dir.path().join("graph-token.json");
    let fred_dir = dir.path().join("fred");
    std::fs::create_dir_all(&fred_dir).unwrap();
    std::fs::write(
        &token_cache,
        json!({
            "access_token": ACCESS_TOKEN,
            "refresh_token": REFRESH_TOKEN,
            "expires_at": (Utc::now() + ChronoDuration::hours(1)).timestamp(),
        })
        .to_string(),
    )
    .unwrap();
    let config = Config {
        graph_client_id: Some("test-client".into()),
        graph_token_cache: Some(token_cache.clone()),
        fred_state: Some(fred_dir),
        vip_senders: vip_senders.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    };
    let graph = GraphClient::with_options(
        "test-client".into(),
        "common".into(),
        token_cache,
        GraphOptions {
            graph_base: server.uri(),
            login_base: server.uri(),
            use_m365_cli: false,
            min_device_poll: Duration::from_millis(100),
            ..GraphOptions::default()
        },
    )
    .await
    .expect("graph client builds");

    let fake = Arc::new(Fake::default());
    fake.set_inbox(vec![], 0);
    let base = server.uri();
    let calendar_base = base.clone();
    let delta_fake = fake.clone();
    Mock::given(method("GET"))
        .and(path(DELTA))
        .respond_with(move |_: &Request| {
            let hits = delta_fake.delta_hits.fetch_add(1, SeqCst) + 1;
            if delta_fake.fail_mail.load(SeqCst) {
                return server_error();
            }
            let initial = delta_fake.initial_mail.lock().unwrap().take();
            let value = initial
                .unwrap_or_else(|| std::mem::take(&mut *delta_fake.mail_changes.lock().unwrap()));
            let value = if delta_fake.stamp_reads.load(SeqCst) {
                vec![mail_json(
                    &format!("read-{hits}"),
                    "Stamped",
                    false,
                    "2026-10-12T14:00:00Z",
                    "Alice Smith",
                    "alice@x.com",
                )]
            } else {
                value
            };
            ResponseTemplate::new(200).set_body_json(json!({
                "value": value,
                "@odata.deltaLink": format!("{base}{DELTA}?$deltatoken=d{hits}"),
            }))
        })
        .mount(&server)
        .await;
    let folder_fake = fake.clone();
    Mock::given(method("GET"))
        .and(path(FOLDER))
        .respond_with(move |_: &Request| {
            if folder_fake.fail_mail.load(SeqCst) {
                return server_error();
            }
            ResponseTemplate::new(200)
                .set_body_json(json!({ "unreadItemCount": folder_fake.unread.load(SeqCst) }))
        })
        .mount(&server)
        .await;
    let calendar_fake = fake.clone();
    Mock::given(method("GET"))
        .and(path(CALENDAR_VIEW))
        .respond_with(move |request: &Request| {
            let hit = calendar_fake.calendar_hits.fetch_add(1, SeqCst) + 1;
            calendar_fake
                .calendar_urls
                .lock()
                .unwrap()
                .push(request.url.to_string());
            if calendar_fake.fail_calendar.load(SeqCst) {
                return server_error();
            }
            let asked_top = request
                .url
                .query_pairs()
                .find(|(key, _)| key == "$top")
                .map(|(_, value)| value.into_owned());
            if calendar_fake.refuse_big_pages.load(SeqCst) && asked_top.as_deref() == Some("1000") {
                return ResponseTemplate::new(400).set_body_string("bad request");
            }
            let paged = calendar_fake.paged_calendar.lock().unwrap().clone();
            if let Some(paged) = paged {
                let page: usize = request
                    .url
                    .query_pairs()
                    .find(|(key, _)| key == "page")
                    .and_then(|(_, value)| value.parse().ok())
                    .unwrap_or(1);
                let mut body = json!({ "value": [event_json(
                    &format!("page-{page}"),
                    &format!("Event on page {page}"),
                    paged.start,
                    paged.response,
                    false,
                )] });
                if page < paged.pages {
                    body["@odata.nextLink"] =
                        json!(format!("{calendar_base}{CALENDAR_VIEW}?page={}", page + 1));
                }
                return ResponseTemplate::new(200).set_body_json(body);
            }
            let events = if calendar_fake.stamp_reads.load(SeqCst) {
                vec![event_json(
                    &format!("read-{hit}"),
                    "Stamped",
                    whole_seconds_now() + ChronoDuration::days(2),
                    "notResponded",
                    false,
                )]
            } else {
                calendar_fake.events.lock().unwrap().clone()
            };
            ResponseTemplate::new(200).set_body_json(json!({ "value": events }))
        })
        .mount(&server)
        .await;

    Env {
        _server: server,
        _dir: dir,
        graph,
        config,
        fake,
    }
}

fn server_error() -> ResponseTemplate {
    ResponseTemplate::new(500).set_body_string("internal server error")
}

// ── what the fake serves ─────────────────────────────────────────────────────

fn mail_json(
    id: &str,
    subject: &str,
    is_read: bool,
    received: &str,
    name: &str,
    addr: &str,
) -> Value {
    json!({
        "id": id,
        "subject": subject,
        "isRead": is_read,
        "receivedDateTime": received,
        "webLink": format!("https://outlook.office.com/mail/{id}"),
        "from": { "emailAddress": { "name": name, "address": addr } },
    })
}

fn graph_dt(t: DateTime<Utc>) -> Value {
    json!({
        "dateTime": t.format("%Y-%m-%dT%H:%M:%S.0000000").to_string(),
        "timeZone": "UTC",
    })
}

/// A timed event of one hour with the operator's response and `isOrganizer`.
fn event_json(
    id: &str,
    subject: &str,
    start: DateTime<Utc>,
    response: &str,
    is_organizer: bool,
) -> Value {
    json!({
        "id": id,
        "subject": subject,
        "start": graph_dt(start),
        "end": graph_dt(start + ChronoDuration::hours(1)),
        "responseStatus": { "response": response },
        "isCancelled": false,
        "isAllDay": false,
        "isOrganizer": is_organizer,
        "organizer": { "emailAddress": { "name": "Olivia Organizer" } },
    })
}

fn with(mut event: Value, key: &str, value: Value) -> Value {
    event[key] = value;
    event
}

fn whole_seconds_now() -> DateTime<Utc> {
    DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap()
}

/// An offset at which it is currently 12:00 local time, so "today" never rolls
/// over mid-test and "tomorrow" is a day away.
fn noon_offset() -> FixedOffset {
    let secs_into_utc_day = Utc::now().num_seconds_from_midnight() as i32;
    FixedOffset::east_opt(12 * 3600 - secs_into_utc_day).unwrap()
}

fn an_hour() -> Duration {
    Duration::from_secs(3600)
}

/// Both sources poll once an hour: reads happen when the dirty channel is poked.
fn manual() -> FredTiming {
    timing(an_hour())
}

fn timing(poll: Duration) -> FredTiming {
    FredTiming {
        mailbox_poll: poll,
        calendar_poll: poll,
        unread_count_ttl: an_hour(),
        day_offset: Some(noon_offset()),
        ..FredTiming::default()
    }
}

// ── running the sources ──────────────────────────────────────────────────────

type MailRx = watch::Receiver<Option<MailboxSnapshot>>;
type CalRx = watch::Receiver<Option<CalendarSnapshot>>;
type Trigger = mpsc::UnboundedSender<()>;

fn spawn_mail(e: &Env, t: FredTiming) -> (MailRx, Trigger) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        FredMailboxNativeSource::spawn_with_dirty(e.graph.clone(), e.config.clone(), t, rx),
        tx,
    )
}

fn spawn_calendar(e: &Env, t: FredTiming) -> (CalRx, Trigger) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        FredCalendarNativeSource::spawn_with_dirty(e.graph.clone(), e.config.clone(), t, rx),
        tx,
    )
}

/// Wait (bounded) for a published snapshot satisfying `pred`.
async fn first<S: Clone + std::fmt::Debug>(
    rx: &mut watch::Receiver<Option<S>>,
    what: &str,
    pred: impl Fn(&S) -> bool,
) -> S {
    let waited = tokio::time::timeout(WAIT, async {
        loop {
            let hit = rx.borrow_and_update().as_ref().filter(|s| pred(s)).cloned();
            if let Some(s) = hit {
                return s;
            }
            if rx.changed().await.is_err() {
                panic!("source stopped publishing while waiting for {what}");
            }
        }
    })
    .await;
    waited.unwrap_or_else(|_| {
        panic!(
            "timed out waiting for {what}; last snapshot: {:?}",
            rx.borrow().clone()
        )
    })
}

/// Poke the source once and return the snapshot of THAT read. Call only after
/// the previous snapshot was observed (the source is then waiting).
async fn read_again<S: Clone>(rx: &mut watch::Receiver<Option<S>>, trigger: &Trigger) -> S {
    rx.borrow_and_update();
    trigger.send(()).expect("the source is listening");
    tokio::time::timeout(WAIT, rx.changed())
        .await
        .expect("the source read again")
        .expect("the source is alive");
    let snapshot = rx.borrow().clone();
    snapshot.expect("a snapshot")
}

fn is_ok_state(state: SourceState) -> bool {
    matches!(state, SourceState::Fresh | SourceState::Empty)
}

/// Poll until `cond` holds (real time, tiny steps).
async fn until(what: &str, cond: impl Fn() -> bool) {
    let waited = tokio::time::timeout(WAIT, async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "timed out waiting for {what}");
}

// ── asking the rules ─────────────────────────────────────────────────────────

fn needs(
    mail: &MailboxSnapshot,
    cal: &CalendarSnapshot,
    now: DateTime<Utc>,
) -> (NeedsYouSnapshot, Vec<FredSourceStatus>) {
    needs_you(
        &SourceInputs {
            mailbox: Some(mail),
            calendar: Some(cal),
        },
        now,
        &WakeFlags::default(),
        &Freshness::default(),
    )
}

fn ids(rows: &[NeedsYouRow]) -> Vec<&str> {
    rows.iter().map(|r| r.id.as_str()).collect()
}

fn row<'a>(snapshot: &'a NeedsYouSnapshot, id: &str) -> &'a NeedsYouRow {
    snapshot
        .rows
        .iter()
        .find(|r| r.id == id)
        .unwrap_or_else(|| panic!("no row {id} in {:?}", ids(&snapshot.rows)))
}

fn status(statuses: &[FredSourceStatus], kind: FredSourceKind) -> FredSourceStatus {
    statuses
        .iter()
        .find(|s| s.source == kind)
        .unwrap_or_else(|| panic!("no status for {kind:?}"))
        .clone()
}

// ═════════════════════════════════════════════════════════════════════════════
// 1. What appears and what does not
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn unread_mail_a_pending_invite_and_a_meeting_in_five_minutes_appear_with_their_source_and_kind(
) {
    let e = env(&[]).await;
    let base = whole_seconds_now();
    let minutes = ChronoDuration::minutes;
    let hours = ChronoDuration::hours;
    e.fake.set_inbox(
        vec![
            mail_json(
                "m-unread",
                "Quarterly numbers",
                false,
                "2026-10-12T14:00:00Z",
                "Alice Smith",
                "alice@x.com",
            ),
            mail_json(
                "m-read",
                "FYI notes",
                true,
                "2026-10-12T15:00:00Z",
                "Bob Jones",
                "bob@x.com",
            ),
        ],
        1,
    );
    e.fake.set_events(vec![
        // Needs the operator: a meeting about to start, and an unanswered invite for tomorrow.
        with(
            event_json("soon", "Standup", base + minutes(5), "accepted", false),
            "onlineMeeting",
            json!({ "joinUrl": "https://teams.example.com/join/soon" }),
        ),
        event_json(
            "invite",
            "Offsite planning",
            base + hours(24),
            "notResponded",
            false,
        ),
        // Does not: an accepted meeting two hours away,
        event_json("later", "Design review", base + hours(2), "accepted", false),
        // the operator's own events (as organizer, answered or not),
        event_json("mine", "Focus time", base + hours(26), "organizer", true),
        event_json("mine-none", "Blocked", base + hours(27), "none", true),
        // and an invite already declined.
        event_json(
            "declined",
            "Sales call",
            base + hours(28),
            "declined",
            false,
        ),
    ]);
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;
    let cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;

    let (snapshot, statuses) = needs(&mail, &cal, Utc::now());

    assert_eq!(
        ids(&snapshot.rows),
        vec!["meeting:soon", "invite:invite", "mail:m-unread"],
        "meeting, then invite, then unread mail; nothing else"
    );
    assert_eq!(snapshot.count, 3);
    assert_eq!(snapshot.summary, NeedsYouSummary::HasItems);

    let meeting = row(&snapshot, "meeting:soon");
    assert_eq!(meeting.kind, NeedsYouKind::MeetingSoon);
    assert_eq!(meeting.source, FredSourceKind::Calendar);
    assert_eq!(meeting.title, "Standup");
    assert_eq!(meeting.at, Some(base + minutes(5)));
    assert_eq!(
        meeting.join_url.as_deref(),
        Some("https://teams.example.com/join/soon")
    );
    assert_eq!(meeting.from.as_deref(), Some("Olivia Organizer"));

    let invite = row(&snapshot, "invite:invite");
    assert_eq!(invite.kind, NeedsYouKind::Invite);
    assert_eq!(invite.source, FredSourceKind::Calendar);
    assert_eq!(invite.title, "Offsite planning");
    assert_eq!(invite.at, Some(base + hours(24)));

    let unread = row(&snapshot, "mail:m-unread");
    assert_eq!(unread.kind, NeedsYouKind::UnreadMail);
    assert_eq!(unread.source, FredSourceKind::Mail);
    assert_eq!(unread.title, "Quarterly numbers");
    assert_eq!(
        unread.from.as_deref(),
        Some("Alice Smith"),
        "the name, not the address"
    );
    assert_eq!(
        unread.web_link.as_deref(),
        Some("https://outlook.office.com/mail/m-unread")
    );

    assert!(snapshot.rows.iter().all(|r| !r.dimmed));
    for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
        let s = status(&statuses, kind);
        assert_eq!(s.state, FredSourceState::Checked, "{kind:?}");
        assert!(s.checked_at.is_some() && s.has_data);
    }
}

#[tokio::test]
async fn mail_from_a_configured_vip_sender_is_listed_as_vip_mail_ahead_of_invites() {
    let e = env(&["boss@x.com"]).await;
    let base = whole_seconds_now();
    e.fake.set_inbox(
        vec![
            mail_json(
                "plain",
                "Lunch?",
                false,
                "2026-10-12T16:00:00Z",
                "Carol Diaz",
                "carol@x.com",
            ),
            mail_json(
                "boss",
                "Urgent",
                false,
                "2026-10-12T14:00:00Z",
                "The Boss",
                "boss@x.com",
            ),
        ],
        2,
    );
    e.fake.set_events(vec![event_json(
        "invite",
        "Offsite",
        base + ChronoDuration::hours(24),
        "notResponded",
        false,
    )]);
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;
    let cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;

    let (snapshot, _) = needs(&mail, &cal, Utc::now());

    assert_eq!(
        ids(&snapshot.rows),
        vec!["mail:boss", "invite:invite", "mail:plain"]
    );
    assert_eq!(row(&snapshot, "mail:boss").kind, NeedsYouKind::VipMail);
    assert_eq!(row(&snapshot, "mail:plain").kind, NeedsYouKind::UnreadMail);
}

#[tokio::test]
async fn the_calendar_source_only_offers_invites_that_start_between_midnight_today_and_eight_days_out(
) {
    let e = env(&[]).await;
    let base = whole_seconds_now();
    let days = ChronoDuration::days;
    e.fake.set_events(vec![
        event_json(
            "in-a-week",
            "Next week",
            base + days(7),
            "notResponded",
            false,
        ),
        // The mock ignores the window it was asked for, as a sloppy server might:
        // the source must still cut what lies beyond eight days.
        event_json(
            "in-nine-days",
            "Far away",
            base + days(9),
            "notResponded",
            false,
        ),
        // Earlier today (the fixed zone is at noon): inside the window, already started.
        event_json(
            "this-morning",
            "Missed it",
            base - ChronoDuration::hours(3),
            "notResponded",
            false,
        ),
        // Yesterday: before midnight today.
        event_json("yesterday", "Gone", base - days(1), "notResponded", false),
    ]);
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;

    let offered: Vec<&str> = cal
        .pending_invites
        .iter()
        .map(|ev| ev.id.as_str())
        .collect();
    assert_eq!(
        offered,
        vec!["this-morning", "in-a-week"],
        "sorted by start"
    );

    // The rules then drop the one that already started.
    let (snapshot, _) = needs(&mail, &cal, Utc::now());
    assert_eq!(ids(&snapshot.rows), vec!["invite:in-a-week"]);
}

#[tokio::test]
async fn the_calendar_source_never_offers_an_event_the_operator_organized_as_an_invite() {
    let e = env(&[]).await;
    let base = whole_seconds_now() + ChronoDuration::days(2);
    // Graph marks an event the operator organized with `isOrganizer`; some of
    // them (made by a delegate) still carry an unanswered response.
    e.fake.set_events(vec![
        event_json("mine", "My own meeting", base, "none", true),
        event_json("mine-too", "Mine as well", base, "notResponded", true),
        event_json("theirs", "Someone else's", base, "notResponded", false),
    ]);
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;

    let offered: Vec<&str> = cal
        .pending_invites
        .iter()
        .map(|ev| ev.id.as_str())
        .collect();
    assert_eq!(offered, vec!["theirs"]);
    assert!(
        cal.events.is_empty(),
        "none of them is today, so today's list is empty"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 2. Things leave the list when they stop needing the operator
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_mail_marked_read_leaves_the_list_at_the_next_mail_read() {
    let e = env(&[]).await;
    e.fake.set_inbox(
        vec![
            mail_json(
                "m1",
                "First",
                false,
                "2026-10-12T14:00:00Z",
                "Alice Smith",
                "alice@x.com",
            ),
            mail_json(
                "m2",
                "Second",
                false,
                "2026-10-12T13:00:00Z",
                "Bob Jones",
                "bob@x.com",
            ),
        ],
        2,
    );
    let (mut mail_rx, mail_trigger) = spawn_mail(&e, manual());
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let before = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;
    let cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;
    let (listed, _) = needs(&before, &cal, Utc::now());
    assert_eq!(ids(&listed.rows), vec!["mail:m1", "mail:m2"]);
    assert_eq!(listed.count, 2);

    // The operator reads m1 in Outlook.
    e.fake.change_inbox(
        vec![mail_json(
            "m1",
            "First",
            true,
            "2026-10-12T14:00:00Z",
            "Alice Smith",
            "alice@x.com",
        )],
        1,
    );
    let after = read_again(&mut mail_rx, &mail_trigger).await;

    let (listed, _) = needs(&after, &cal, Utc::now());
    assert_eq!(ids(&listed.rows), vec!["mail:m2"], "m1 is gone, m2 stays");
    assert_eq!(listed.count, 1);
}

#[tokio::test]
async fn reading_the_last_unread_mail_makes_the_list_clear() {
    let e = env(&[]).await;
    e.fake.set_inbox(
        vec![mail_json(
            "m1",
            "Only one",
            false,
            "2026-10-12T14:00:00Z",
            "Alice Smith",
            "alice@x.com",
        )],
        1,
    );
    let (mut mail_rx, mail_trigger) = spawn_mail(&e, manual());
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;
    let cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;

    e.fake.change_inbox(
        vec![mail_json(
            "m1",
            "Only one",
            true,
            "2026-10-12T14:00:00Z",
            "Alice Smith",
            "alice@x.com",
        )],
        0,
    );
    let after = read_again(&mut mail_rx, &mail_trigger).await;

    let (listed, _) = needs(&after, &cal, Utc::now());
    assert!(listed.rows.is_empty());
    assert_eq!(listed.summary, NeedsYouSummary::Clear);
}

#[tokio::test]
async fn an_invite_that_is_answered_leaves_the_list_at_the_next_calendar_read() {
    let e = env(&[]).await;
    let base = whole_seconds_now();
    let tomorrow = base + ChronoDuration::hours(24);
    e.fake.set_events(vec![
        event_json("inv1", "Offsite", tomorrow, "notResponded", false),
        event_json(
            "inv2",
            "Retro",
            tomorrow + ChronoDuration::hours(1),
            "notResponded",
            false,
        ),
    ]);
    let (mut cal_rx, cal_trigger) = spawn_calendar(&e, manual());
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let before = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;
    let (listed, _) = needs(&mail, &before, Utc::now());
    assert_eq!(ids(&listed.rows), vec!["invite:inv1", "invite:inv2"]);

    // The operator accepts the first.
    e.fake.set_events(vec![
        event_json("inv1", "Offsite", tomorrow, "accepted", false),
        event_json(
            "inv2",
            "Retro",
            tomorrow + ChronoDuration::hours(1),
            "notResponded",
            false,
        ),
    ]);
    let after = read_again(&mut cal_rx, &cal_trigger).await;

    let (listed, _) = needs(&mail, &after, Utc::now());
    assert_eq!(ids(&listed.rows), vec!["invite:inv2"]);
}

#[tokio::test]
async fn a_meeting_is_listed_from_ten_minutes_before_its_start_until_ten_minutes_after() {
    let e = env(&[]).await;
    let start = whole_seconds_now() + ChronoDuration::minutes(30);
    e.fake.set_events(vec![event_json(
        "sync",
        "Weekly sync",
        start,
        "accepted",
        false,
    )]);
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;

    let listed_at = |offset: ChronoDuration| {
        // Keep the read recent as `now` moves, so only the meeting rule is in play.
        let now = start + offset;
        let mut mail = mail.clone();
        let mut cal = cal.clone();
        mail.updated_at = Some(now);
        cal.updated_at = Some(now);
        needs(&mail, &cal, now)
            .0
            .rows
            .iter()
            .any(|r| r.id == "meeting:sync")
    };
    let minutes = ChronoDuration::minutes;
    let seconds = ChronoDuration::seconds;
    assert!(
        !listed_at(-minutes(10) - seconds(1)),
        "just before the window"
    );
    assert!(listed_at(-minutes(10)), "ten minutes before the start");
    assert!(listed_at(minutes(0)), "at the start");
    assert!(
        listed_at(minutes(10) - seconds(1)),
        "nine minutes 59 seconds after"
    );
    assert!(
        !listed_at(minutes(10)),
        "ten minutes after the start it is gone"
    );
    assert!(!listed_at(minutes(11)), "eleven minutes after");
}

// ═════════════════════════════════════════════════════════════════════════════
// 3. The count is the real number of unread mail
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn the_count_includes_unread_mail_beyond_the_hundred_the_snapshot_carries() {
    let e = env(&[]).await;
    let window: Vec<Value> = (0..100u32)
        .map(|i| {
            mail_json(
                &format!("u{i:03}"),
                &format!("Message {i}"),
                false,
                &format!("2026-10-12T{:02}:{:02}:00Z", 10 + i / 60, i % 60),
                "Alice Smith",
                "alice@x.com",
            )
        })
        .collect();
    e.fake.set_inbox(window, 130);
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;
    let cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;
    assert_eq!(mail.items.len(), 100, "the snapshot's window is full");
    assert_eq!(mail.unread_count, 130, "the folder's own number");

    let (snapshot, _) = needs(&mail, &cal, Utc::now());

    assert_eq!(snapshot.rows.len(), 100);
    assert_eq!(
        snapshot.count, 130,
        "100 rows plus the 30 unread beyond the window"
    );
    assert_eq!(snapshot.summary, NeedsYouSummary::HasItems);
}

#[tokio::test]
async fn a_calendar_row_adds_to_the_count_with_the_mail_beyond_the_window() {
    let e = env(&[]).await;
    let window: Vec<Value> = (0..100u32)
        .map(|i| {
            mail_json(
                &format!("u{i:03}"),
                "Message",
                false,
                &format!("2026-10-12T10:{:02}:00Z", i % 60),
                "Alice Smith",
                "alice@x.com",
            )
        })
        .collect();
    e.fake.set_inbox(window, 105);
    e.fake.set_events(vec![event_json(
        "soon",
        "Standup",
        whole_seconds_now() + ChronoDuration::minutes(3),
        "accepted",
        false,
    )]);
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;
    let cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;

    let (snapshot, _) = needs(&mail, &cal, Utc::now());

    assert_eq!(snapshot.rows.len(), 101);
    assert_eq!(snapshot.count, 106);
}

// ═════════════════════════════════════════════════════════════════════════════
// 4. Source states from real source output
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn empty_sources_are_checked_and_with_nothing_listed_the_summary_is_clear() {
    let e = env(&[]).await;
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let mail = first(&mut mail_rx, "the mailbox", |s| {
        s.state == SourceState::Empty
    })
    .await;
    let cal = first(&mut cal_rx, "the calendar", |s| {
        s.state == SourceState::Empty
    })
    .await;

    let (snapshot, statuses) = needs(&mail, &cal, Utc::now());

    assert!(snapshot.rows.is_empty());
    assert_eq!(snapshot.count, 0);
    assert_eq!(snapshot.summary, NeedsYouSummary::Clear);
    assert_eq!(snapshot.worst, None);
    for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
        let s = status(&statuses, kind);
        assert_eq!(s.state, FredSourceState::Checked, "{kind:?}");
        assert_eq!(
            s.checked_at,
            if kind == FredSourceKind::Mail {
                mail.updated_at
            } else {
                cal.updated_at
            }
        );
        assert_eq!(s.retry_at, None);
        assert!(s.failing_accounts.is_empty());
    }
}

#[tokio::test]
async fn a_clear_list_stops_saying_clear_when_the_reads_age_past_their_windows() {
    let e = env(&[]).await;
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;
    let cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;
    let read_at = mail.updated_at.unwrap().max(cal.updated_at.unwrap());

    let summary_after = |secs: i64| {
        needs(&mail, &cal, read_at + ChronoDuration::seconds(secs))
            .0
            .summary
    };

    assert_eq!(summary_after(60), NeedsYouSummary::Clear);
    assert_eq!(
        summary_after(3 * 60),
        NeedsYouSummary::Unknown,
        "the mailbox was last read more than two minutes ago"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 5. Failures never turn into "nothing needs you"
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn reads_that_fail_after_a_success_keep_the_rows_dimmed_and_the_sources_stale_with_the_last_checked_time(
) {
    let e = env(&[]).await;
    let base = whole_seconds_now();
    e.fake.set_inbox(
        vec![mail_json(
            "m1",
            "Quarterly numbers",
            false,
            "2026-10-12T14:00:00Z",
            "Alice Smith",
            "alice@x.com",
        )],
        1,
    );
    e.fake.set_events(vec![
        event_json(
            "soon",
            "Standup",
            base + ChronoDuration::minutes(5),
            "accepted",
            false,
        ),
        event_json(
            "invite",
            "Offsite",
            base + ChronoDuration::hours(24),
            "notResponded",
            false,
        ),
    ]);
    let (mut mail_rx, mail_trigger) = spawn_mail(&e, manual());
    let (mut cal_rx, cal_trigger) = spawn_calendar(&e, manual());
    let good_mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;
    let good_cal = first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;

    e.fake.fail_mail.store(true, SeqCst);
    e.fake.fail_calendar.store(true, SeqCst);
    let mail = read_again(&mut mail_rx, &mail_trigger).await;
    let cal = read_again(&mut cal_rx, &cal_trigger).await;
    assert_eq!(mail.state, SourceState::Stale);
    assert_eq!(cal.state, SourceState::Stale);

    let (snapshot, statuses) = needs(&mail, &cal, Utc::now());

    assert_eq!(
        ids(&snapshot.rows),
        vec!["meeting:soon", "invite:invite", "mail:m1"],
        "the old rows are kept"
    );
    assert!(
        snapshot.rows.iter().all(|r| r.dimmed),
        "and dimmed: {:?}",
        snapshot.rows
    );
    assert_eq!(snapshot.count, 3);
    assert_eq!(snapshot.summary, NeedsYouSummary::HasItems);
    for (kind, good) in [
        (FredSourceKind::Mail, good_mail.updated_at),
        (FredSourceKind::Calendar, good_cal.updated_at),
    ] {
        let s = status(&statuses, kind);
        assert_eq!(s.state, FredSourceState::Stale, "{kind:?}");
        assert_eq!(
            s.checked_at, good,
            "{kind:?}: the last SUCCESSFUL read, not the failed one"
        );
        assert!(s.has_data);
    }
    assert_eq!(
        snapshot.worst.expect("a failing source").state,
        FredSourceState::Stale
    );
}

#[tokio::test]
async fn a_failure_after_an_empty_success_is_never_clear() {
    let e = env(&[]).await;
    let (mut mail_rx, mail_trigger) = spawn_mail(&e, manual());
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    first(&mut mail_rx, "the mailbox", |s| {
        s.state == SourceState::Empty
    })
    .await;
    let cal = first(&mut cal_rx, "the calendar", |s| {
        s.state == SourceState::Empty
    })
    .await;

    e.fake.fail_mail.store(true, SeqCst);
    let mail = read_again(&mut mail_rx, &mail_trigger).await;
    assert_eq!(mail.state, SourceState::Stale);
    assert!(
        mail.updated_at.is_some(),
        "the earlier success is remembered"
    );

    let (snapshot, statuses) = needs(&mail, &cal, Utc::now());

    assert!(snapshot.rows.is_empty());
    assert_eq!(
        snapshot.summary,
        NeedsYouSummary::Unknown,
        "a recent read, but a failed one"
    );
    let mail_status = status(&statuses, FredSourceKind::Mail);
    assert_eq!(mail_status.state, FredSourceState::Stale);
    assert!(mail_status.checked_at.is_some());
}

#[tokio::test]
async fn at_first_launch_with_reads_failing_the_summary_is_unknown_and_nothing_was_checked() {
    let e = env(&[]).await;
    e.fake.fail_mail.store(true, SeqCst);
    e.fake.fail_calendar.store(true, SeqCst);
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let mail = first(&mut mail_rx, "an errored mailbox", |s| {
        s.state == SourceState::Error
    })
    .await;
    let cal = first(&mut cal_rx, "an errored calendar", |s| {
        s.state == SourceState::Error
    })
    .await;

    let (snapshot, statuses) = needs(&mail, &cal, Utc::now());

    assert!(snapshot.rows.is_empty());
    assert_eq!(snapshot.count, 0);
    assert_eq!(snapshot.summary, NeedsYouSummary::Unknown, "never clear");
    for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
        let s = status(&statuses, kind);
        assert_eq!(s.state, FredSourceState::Stale, "{kind:?}");
        assert_eq!(s.checked_at, None, "{kind:?} has never been checked");
        assert!(!s.has_data);
    }
    let worst = snapshot.worst.expect("both are failing");
    assert_eq!(worst.source, FredSourceKind::Mail, "a tie goes to mail");
}

#[tokio::test]
async fn before_a_source_has_published_anything_it_is_catching_up_and_the_summary_is_unknown() {
    let e = env(&[]).await;
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;

    let (snapshot, statuses) = needs_you(
        &SourceInputs {
            mailbox: Some(&mail),
            calendar: None,
        },
        Utc::now(),
        &WakeFlags::default(),
        &Freshness::default(),
    );

    assert_eq!(snapshot.summary, NeedsYouSummary::Unknown);
    let calendar = status(&statuses, FredSourceKind::Calendar);
    assert_eq!(calendar.state, FredSourceState::CatchingUp);
    assert_eq!(calendar.checked_at, None);
    assert_eq!(
        status(&statuses, FredSourceKind::Mail).state,
        FredSourceState::Checked
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 6. How often the calendar is read
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn by_default_the_calendar_is_read_every_two_minutes_which_is_at_most_thirty_one_reads_an_hour() {
    assert_eq!(
        FredTiming::default().calendar_poll,
        Duration::from_secs(120)
    );
    assert_eq!(CALENDAR_POLL, Duration::from_secs(120));
    let hour = 3600;
    let reads_in_an_hour_of_nothing_changing = hour / CALENDAR_POLL.as_secs() + 1;
    assert!(
        reads_in_an_hour_of_nothing_changing <= 31,
        "{reads_in_an_hour_of_nothing_changing}"
    );
    // The mailbox keeps its own, faster rhythm.
    assert_eq!(FredTiming::default().mailbox_poll, Duration::from_secs(5));
}

#[tokio::test]
async fn with_nothing_asking_for_a_read_the_calendar_is_read_no_faster_than_its_poll() {
    // The same property as "at most 31 reads an hour", scaled down: with a poll
    // of P, the k-th read cannot come before (k - 1) * P. Real time only makes
    // the source slower, so both bounds below hold on any machine.
    let e = env(&[]).await;
    let poll = Duration::from_millis(80);
    let started = Instant::now();
    let (mut rx, _trigger) = spawn_calendar(&e, timing(poll));

    first(&mut rx, "the first read", |s| is_ok_state(s.state)).await;
    until("a fourth read", || e.fake.calendar_reads() >= 4).await;
    let reads = e.fake.calendar_reads();
    let elapsed = started.elapsed();

    assert!(
        elapsed >= poll * 3,
        "four reads need three polls of waiting: {elapsed:?}"
    );
    let ceiling = 1 + (elapsed.as_millis() / poll.as_millis()) as usize;
    assert!(
        reads <= ceiling,
        "{reads} reads in {elapsed:?} with a poll of {poll:?} (at most {ceiling})"
    );
}

#[tokio::test]
async fn a_request_to_refresh_the_calendar_when_fred_is_opened_causes_one_immediate_extra_read() {
    let _global = GLOBAL.lock().await;
    let e = env(&[]).await;
    // A poll of an hour: only the signal can cause the second read.
    let mut rx = FredCalendarNativeSource::spawn_with(e.graph.clone(), e.config.clone(), manual());
    first(&mut rx, "the first read", |s| is_ok_state(s.state)).await;
    assert_eq!(e.fake.calendar_reads(), 1);

    fred_refresh::install(e.state_dir());
    assert!(fred_refresh::request_source(
        FredSourceKind::Calendar,
        FredRefreshReason::Opened,
        Instant::now()
    ));

    // The source's watcher picks the file up (it looks twice a second).
    until("the extra read", || e.fake.calendar_reads() >= 2).await;
    assert_eq!(e.fake.calendar_reads(), 2, "one signal, one read");
    assert!(
        !e.state_dir().join("mailbox.dirty").exists(),
        "the mailbox was not asked"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 7. Bursts of refresh requests are one read
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn ten_retry_requests_inside_two_seconds_reach_the_calendar_at_most_twice() {
    let _global = GLOBAL.lock().await;
    let e = env(&[]).await;
    let mut rx = FredCalendarNativeSource::spawn_with(e.graph.clone(), e.config.clone(), manual());
    first(&mut rx, "the first read", |s| is_ok_state(s.state)).await;
    let before = e.fake.calendar_reads();
    assert_eq!(before, 1);

    fred_refresh::install(e.state_dir());
    let accepted = (0..10)
        .filter(|_| {
            fred_refresh::request_source(
                FredSourceKind::Calendar,
                FredRefreshReason::Retry,
                Instant::now(),
            )
        })
        .count();
    assert!(
        (1..=2).contains(&accepted),
        "ten clicks in a few microseconds: {accepted} accepted"
    );

    until("the refresh read", || e.fake.calendar_reads() > before).await;
    let extra = e.fake.calendar_reads() - before;
    assert!(extra <= 2, "{extra} reads for ten clicks");
}

/// Which read of the calendar a snapshot is the result of (see `Fake::stamp_reads`).
fn calendar_read_number(snapshot: &CalendarSnapshot) -> usize {
    snapshot
        .pending_invites
        .iter()
        .filter_map(|ev| ev.id.strip_prefix("read-")?.parse().ok())
        .max()
        .unwrap_or(0)
}

/// Which read of the mailbox a snapshot is the result of (the highest stamped
/// message the store holds).
fn mailbox_read_number(snapshot: &MailboxSnapshot) -> usize {
    snapshot
        .items
        .iter()
        .filter_map(|item| item.id.strip_prefix("read-")?.parse().ok())
        .max()
        .unwrap_or(0)
}

/// How many more one-signal round trips to make after a burst, to see that the
/// burst left nothing behind.
const SENTINELS: usize = 3;

#[tokio::test]
async fn ten_queued_signals_make_the_calendar_read_once_not_ten_times() {
    let e = env(&[]).await;
    e.fake.stamp_reads.store(true, SeqCst);
    let (mut rx, trigger) = spawn_calendar(&e, manual());
    // All ten arrive before the source has had a chance to run.
    for _ in 0..10 {
        trigger.send(()).unwrap();
    }

    // The first read, then ONE read for the ten signals: the snapshot after it
    // is read number two (a wrongly kept signal makes the next snapshots 3, 4...
    // back to back, so a later one could never be this one).
    let burst = first(&mut rx, "the read the ten signals asked for", |s| {
        calendar_read_number(s) >= 2
    })
    .await;
    assert_eq!(calendar_read_number(&burst), 2);

    // Nothing was kept: each further signal is exactly one further read. A
    // source that kept signals would already be reading on its own, and would
    // be ahead of these round trips.
    for expected in 3..3 + SENTINELS {
        let snapshot = read_again(&mut rx, &trigger).await;
        assert_eq!(
            calendar_read_number(&snapshot),
            expected,
            "one signal, one read"
        );
        assert_eq!(
            e.fake.calendar_reads(),
            expected,
            "no read nobody asked for"
        );
    }
}

#[tokio::test]
async fn ten_queued_signals_make_the_mailbox_read_once_not_ten_times() {
    let e = env(&[]).await;
    e.fake.stamp_reads.store(true, SeqCst);
    let (mut rx, trigger) = spawn_mail(&e, manual());
    for _ in 0..10 {
        trigger.send(()).unwrap();
    }

    let burst = first(&mut rx, "the read the ten signals asked for", |s| {
        mailbox_read_number(s) >= 2
    })
    .await;
    assert_eq!(mailbox_read_number(&burst), 2);

    for expected in 3..3 + SENTINELS {
        let snapshot = read_again(&mut rx, &trigger).await;
        assert_eq!(
            mailbox_read_number(&snapshot),
            expected,
            "one signal, one read"
        );
        assert_eq!(e.fake.mail_reads(), expected, "no read nobody asked for");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// 8. Two accounts: only the failing one dims
// ═════════════════════════════════════════════════════════════════════════════

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 15, 0, 0).unwrap()
}

fn at(minutes_from_now: i64) -> DateTime<Utc> {
    now() + ChronoDuration::minutes(minutes_from_now)
}

fn account(label: &str, provider: FredProvider) -> FredAccount {
    FredAccount {
        label: label.to_owned(),
        provider,
        email: None,
        token_cache: PathBuf::from(format!("/nonexistent/{label}.json")),
    }
}

fn work() -> FredAccount {
    account("work", FredProvider::Microsoft)
}

fn client() -> FredAccount {
    account("client", FredProvider::Microsoft)
}

fn unread_item(id: &str, minutes_ago: i64) -> MailboxItem {
    MailboxItem {
        id: id.to_owned(),
        from: format!("Sender of {id} <{id}@example.com>"),
        subject: format!("subject of {id}"),
        received_at: Some(at(-minutes_ago)),
        ..Default::default()
    }
}

fn fresh_mailbox(items: Vec<MailboxItem>) -> MailboxSnapshot {
    MailboxSnapshot {
        generated_at: Some(at(0)),
        unread_count: items.len(),
        state: SourceState::Fresh,
        items,
        updated_at: Some(at(0)),
        ..Default::default()
    }
}

fn cal_event(id: &str, start_in_minutes: i64, response: &str) -> CalendarEvent {
    CalendarEvent {
        id: id.to_owned(),
        start: Some(at(start_in_minutes)),
        end: Some(at(start_in_minutes + 30)),
        title: format!("title of {id}"),
        status: response.to_owned(),
        response_status: response.to_owned(),
        ..Default::default()
    }
}

fn fresh_calendar(events: Vec<CalendarEvent>, invites: Vec<CalendarEvent>) -> CalendarSnapshot {
    CalendarSnapshot {
        events,
        pending_invites: invites,
        generated_at: Some(at(0)),
        state: SourceState::Fresh,
        updated_at: Some(at(0)),
        sweater: "sage".to_owned(),
        ..Default::default()
    }
}

#[test]
fn with_two_accounts_a_failing_one_dims_its_own_mail_rows_and_is_named_while_the_other_is_untouched(
) {
    let (work, client) = (work(), client());
    let good_work = fresh_mailbox(vec![unread_item("w1", 10), unread_item("w2", 30)]);
    let failed_work = MailboxSnapshot::failed(Some(&good_work), "Mail fetch failed".to_owned());
    let client_mail = fresh_mailbox(vec![unread_item("c1", 20)]);
    let merged = merge_mailboxes(
        at(0),
        &[(&work, Some(&failed_work)), (&client, Some(&client_mail))],
    );
    let accounts_before = merged.accounts.clone();
    let healthy_calendar = fresh_calendar(vec![], vec![]);

    let (snapshot, statuses) = needs(&merged, &healthy_calendar, at(0));

    assert_eq!(snapshot.count, 3);
    let dimmed = |id: &str| row(&snapshot, id).dimmed;
    assert!(dimmed("mail:work:w1"));
    assert!(dimmed("mail:work:w2"));
    assert!(
        !dimmed("mail:client:c1"),
        "the healthy account's row stays bright"
    );
    assert_eq!(
        row(&snapshot, "mail:client:c1").account.as_deref(),
        Some("client")
    );

    let mail = status(&statuses, FredSourceKind::Mail);
    assert_eq!(mail.state, FredSourceState::Stale);
    assert_eq!(mail.failing_accounts, vec!["work"]);
    assert!(status(&statuses, FredSourceKind::Calendar)
        .failing_accounts
        .is_empty());

    // The per-account health the merge reports is what it was: the healthy account
    // still says fresh, with no error.
    assert_eq!(merged.accounts, accounts_before);
    let client_status = merged
        .accounts
        .iter()
        .find(|a| a.account == "client")
        .unwrap();
    assert_eq!(client_status.state, SourceState::Fresh);
    assert_eq!(client_status.error, None);
    let work_status = merged
        .accounts
        .iter()
        .find(|a| a.account == "work")
        .unwrap();
    assert_eq!(work_status.state, SourceState::Stale);
}

#[test]
fn with_two_accounts_a_failing_one_dims_its_own_calendar_rows_only() {
    let (work, client) = (work(), client());
    let good_work = fresh_calendar(
        vec![cal_event("wm", 5, "accepted")],
        vec![cal_event("wi", 60 * 24, "notResponded")],
    );
    let failed_work =
        CalendarSnapshot::failed(Some(&good_work), "Calendar fetch failed".to_owned());
    let client_cal = fresh_calendar(
        vec![cal_event("cm", 6, "accepted")],
        vec![cal_event("ci", 60 * 25, "notResponded")],
    );
    let merged = merge_calendars(
        at(0),
        &[(&work, Some(&failed_work)), (&client, Some(&client_cal))],
    );
    let healthy_mail = fresh_mailbox(vec![]);

    let (snapshot, statuses) = needs(&healthy_mail, &merged, at(0));

    assert_eq!(
        snapshot
            .rows
            .iter()
            .map(|r| (r.id.as_str(), r.dimmed))
            .collect::<Vec<_>>(),
        vec![
            ("meeting:work:wm", true),
            ("meeting:client:cm", false),
            ("invite:work:wi", true),
            ("invite:client:ci", false),
        ]
    );
    let calendar = status(&statuses, FredSourceKind::Calendar);
    assert_eq!(calendar.state, FredSourceState::Stale);
    assert_eq!(calendar.failing_accounts, vec!["work"]);
    assert_eq!(snapshot.summary, NeedsYouSummary::HasItems);
}

#[test]
fn with_two_healthy_accounts_nothing_is_dimmed_and_no_account_is_failing() {
    let (work, client) = (work(), client());
    let work_mail = fresh_mailbox(vec![unread_item("w1", 10)]);
    let client_mail = fresh_mailbox(vec![unread_item("c1", 20)]);
    let merged = merge_mailboxes(
        at(0),
        &[(&work, Some(&work_mail)), (&client, Some(&client_mail))],
    );
    let (snapshot, statuses) = needs(&merged, &fresh_calendar(vec![], vec![]), at(0));
    assert_eq!(snapshot.count, 2);
    assert!(snapshot.rows.iter().all(|r| !r.dimmed));
    assert!(status(&statuses, FredSourceKind::Mail)
        .failing_accounts
        .is_empty());
}

#[test]
fn the_merged_calendar_keeps_each_accounts_invites_and_drops_the_same_invitation_seen_twice() {
    let (work, client) = (work(), client());
    let invite = |id: &str, minutes: i64, key: Option<&str>| CalendarEvent {
        dedupe_key: key.map(str::to_owned),
        ..cal_event(id, minutes, "notResponded")
    };
    let work_cal = fresh_calendar(
        vec![],
        vec![
            invite("shared-in-work", 60 * 24, Some("uid-shared")),
            invite("only-work", 60 * 30, Some("uid-work")),
        ],
    );
    let client_cal = fresh_calendar(
        vec![],
        vec![
            // The same meeting, invited to both accounts: same iCalUID, same start.
            invite("shared-in-client", 60 * 24, Some("uid-shared")),
            invite("only-client", 60 * 26, Some("uid-client")),
            // Same iCalUID but another start (a different occurrence): kept.
            invite("next-occurrence", 60 * 48, Some("uid-shared")),
        ],
    );

    let merged = merge_calendars(
        at(0),
        &[(&work, Some(&work_cal)), (&client, Some(&client_cal))],
    );

    let ids: Vec<&str> = merged
        .pending_invites
        .iter()
        .map(|e| e.id.as_str())
        .collect();
    assert_eq!(
        ids,
        vec![
            "work:shared-in-work",
            "client:only-client",
            "work:only-work",
            "client:next-occurrence"
        ],
        "sorted by start; the shared invitation is kept once, from the earlier account"
    );
    assert_eq!(merged.pending_invites[0].account.as_deref(), Some("work"));
    assert!(merged.events.is_empty());

    // And the rules list each once.
    let (snapshot, _) = needs(&fresh_mailbox(vec![]), &merged, at(0));
    assert_eq!(snapshot.count, 4);
    assert_eq!(
        ids_of_kind(&snapshot, NeedsYouKind::Invite),
        vec![
            "invite:work:shared-in-work",
            "invite:client:only-client",
            "invite:work:only-work",
            "invite:client:next-occurrence"
        ]
    );
}

fn ids_of_kind(snapshot: &NeedsYouSnapshot, kind: NeedsYouKind) -> Vec<&str> {
    snapshot
        .rows
        .iter()
        .filter(|r| r.kind == kind)
        .map(|r| r.id.as_str())
        .collect()
}

#[test]
fn a_merged_account_with_no_snapshot_yet_does_not_let_the_list_say_clear() {
    let (work, client) = (work(), client());
    let work_mail = fresh_mailbox(vec![]);
    let merged = merge_mailboxes(at(0), &[(&work, Some(&work_mail)), (&client, None)]);
    let (snapshot, statuses) = needs(&merged, &fresh_calendar(vec![], vec![]), at(0));
    assert_eq!(snapshot.summary, NeedsYouSummary::Unknown);
    assert_ne!(
        status(&statuses, FredSourceKind::Mail).state,
        FredSourceState::Checked
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 9. The worst source
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn worst_is_the_most_severe_source_and_ties_go_to_mail() {
    let good_mail = fresh_mailbox(vec![]);
    let good_cal = fresh_calendar(vec![], vec![]);

    // Rate limited mail, stale calendar: stale is worse.
    let limited_mail = MailboxSnapshot::rate_limited(Some(&good_mail), "slow down".into(), at(1));
    let stale_cal = CalendarSnapshot::failed(Some(&good_cal), "down".into());
    let (snapshot, _) = needs(&limited_mail, &stale_cal, at(0));
    let worst = snapshot.worst.unwrap();
    assert_eq!(worst.source, FredSourceKind::Calendar);
    assert_eq!(worst.state, FredSourceState::Stale);

    // Both stale: mail comes first.
    let stale_mail = MailboxSnapshot::failed(Some(&good_mail), "down".into());
    let (snapshot, _) = needs(&stale_mail, &stale_cal, at(0));
    assert_eq!(snapshot.worst.unwrap().source, FredSourceKind::Mail);

    // Rate limited alone carries its retry time.
    let (snapshot, _) = needs(&limited_mail, &good_cal, at(0));
    let worst = snapshot.worst.unwrap();
    assert_eq!(worst.state, FredSourceState::RateLimited);
    assert_eq!(worst.retry_at, Some(at(1)));

    // Everything checked: no worst.
    assert_eq!(needs(&good_mail, &good_cal, at(0)).0.worst, None);
}

// ═════════════════════════════════════════════════════════════════════════════
// 10. Wake
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(start_paused = true)]
async fn a_wake_asks_both_sources_to_read_now_and_they_are_catching_up_until_they_publish_again() {
    let _global = GLOBAL.lock().await;
    let dir = TempDir::new().unwrap();
    let state = dir.path().join("fred-state");
    fred_refresh::install(state.clone());
    let (mailbox_signal, calendar_signal) =
        (state.join("mailbox.dirty"), state.join("calendar.dirty"));

    // A wall clock the test can jump; tokio's own clock is paused.
    let wall = Arc::new(Mutex::new(UNIX_EPOCH + Duration::from_secs(1_800_000_000)));
    let wakes = Arc::new(AtomicUsize::new(0));
    let (reader, counter) = (wall.clone(), wakes.clone());
    let detector = fred_wake::spawn(
        fred_wake::Clock::from_fn(move || -> SystemTime { *reader.lock().unwrap() }),
        move || {
            counter.fetch_add(1, SeqCst);
            fred_refresh::request_all_now();
        },
    );
    let settle = || async {
        for _ in 0..8 {
            tokio::task::yield_now().await;
        }
    };
    settle().await;

    // Ordinary ticks: nothing happens.
    for _ in 0..3 {
        *wall.lock().unwrap() += fred_wake::CHECK_EVERY;
        tokio::time::advance(fred_wake::CHECK_EVERY).await;
        settle().await;
    }
    assert_eq!(wakes.load(SeqCst), 0);
    assert!(!mailbox_signal.exists() && !calendar_signal.exists());

    // The Mac sleeps for ten minutes: ten seconds on the monotonic clock, ten
    // minutes and ten seconds on the wall clock.
    *wall.lock().unwrap() += Duration::from_secs(600) + fred_wake::CHECK_EVERY;
    tokio::time::advance(fred_wake::CHECK_EVERY).await;
    settle().await;
    detector.abort();

    assert_eq!(wakes.load(SeqCst), 1);
    assert!(
        mailbox_signal.exists(),
        "the mailbox is asked to read at once"
    );
    assert!(
        calendar_signal.exists(),
        "the calendar is asked to read at once"
    );

    // Until they publish again both sources say so, and nothing is "clear".
    let (mail, cal) = (fresh_mailbox(vec![]), fresh_calendar(vec![], vec![]));
    let asked = |flags: WakeFlags| {
        needs_you(
            &SourceInputs {
                mailbox: Some(&mail),
                calendar: Some(&cal),
            },
            at(0),
            &flags,
            &Freshness::default(),
        )
    };
    let (snapshot, statuses) = asked(WakeFlags::all());
    for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
        assert_eq!(
            status(&statuses, kind).state,
            FredSourceState::CatchingUp,
            "{kind:?}"
        );
    }
    assert_eq!(snapshot.summary, NeedsYouSummary::Unknown);

    // Each source's next completed read ends its catching up.
    let (snapshot, statuses) = asked(WakeFlags::default());
    for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
        assert_eq!(
            status(&statuses, kind).state,
            FredSourceState::Checked,
            "{kind:?}"
        );
    }
    assert_eq!(snapshot.summary, NeedsYouSummary::Clear);
}

#[tokio::test]
async fn after_a_wake_the_real_sources_read_again_at_once() {
    let _global = GLOBAL.lock().await;
    let e = env(&[]).await;
    let mut mail_rx =
        FredMailboxNativeSource::spawn_with(e.graph.clone(), e.config.clone(), manual());
    let mut cal_rx =
        FredCalendarNativeSource::spawn_with(e.graph.clone(), e.config.clone(), manual());
    first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;
    first(&mut cal_rx, "the calendar", |s| is_ok_state(s.state)).await;
    let (mail_reads, calendar_reads) = (e.fake.mail_reads(), e.fake.calendar_reads());

    fred_refresh::install(e.state_dir());
    // A Retry a moment ago must not hold a wake back.
    fred_refresh::request_source(
        FredSourceKind::Calendar,
        FredRefreshReason::Retry,
        Instant::now(),
    );
    until("the Retry's read", || {
        e.fake.calendar_reads() > calendar_reads
    })
    .await;
    let calendar_reads = e.fake.calendar_reads();

    assert!(fred_refresh::request_all_now());

    until("the wake's calendar read", || {
        e.fake.calendar_reads() > calendar_reads
    })
    .await;
    until("the wake's mailbox read", || {
        e.fake.mail_reads() > mail_reads
    })
    .await;
}

// ═════════════════════════════════════════════════════════════════════════════
// 11. All-day invites: counted by local date, not by an instant
// ═════════════════════════════════════════════════════════════════════════════
//
// Graph gives an all-day event no zone: its start is midnight (UTC) on its
// date and its end is midnight on the date after its last day. The operator
// still has to answer it until his own calendar date has passed. Times here are
// fixed offsets or a named zone, never the machine's.

fn ct() -> FixedOffset {
    FixedOffset::west_opt(6 * 3600).unwrap()
}

fn jst() -> FixedOffset {
    FixedOffset::east_opt(9 * 3600).unwrap()
}

/// The instant at which a wall clock in `tz` reads this date and time.
fn local<Tz: TimeZone>(tz: &Tz, y: i32, m: u32, d: u32, h: u32, min: u32, s: u32) -> DateTime<Utc> {
    tz.with_ymd_and_hms(y, m, d, h, min, s)
        .single()
        .expect("an unambiguous local time")
        .with_timezone(&Utc)
}

fn midnight_utc(y: i32, m: u32, d: u32) -> DateTime<Utc> {
    Utc.from_utc_datetime(
        &NaiveDate::from_ymd_opt(y, m, d)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap(),
    )
}

/// An unanswered all-day invite for `days` whole days starting on `first`.
fn all_day_invite(id: &str, first: (i32, u32, u32), days: i64) -> CalendarEvent {
    let start = midnight_utc(first.0, first.1, first.2);
    CalendarEvent {
        end: Some(start + ChronoDuration::days(days)),
        ..all_day_without_end(id, first)
    }
}

fn all_day_without_end(id: &str, first: (i32, u32, u32)) -> CalendarEvent {
    CalendarEvent {
        id: id.to_owned(),
        start: Some(midnight_utc(first.0, first.1, first.2)),
        end: None,
        title: format!("title of {id}"),
        status: "notResponded".to_owned(),
        response_status: "notResponded".to_owned(),
        is_all_day: true,
        ..Default::default()
    }
}

/// The ids of the rows the operator sees at `seen_at` for these pending
/// invites, with a calendar and a mailbox that were both read at that moment.
fn listed_invites<Tz: TimeZone>(
    invites: Vec<CalendarEvent>,
    seen_at: DateTime<Utc>,
    tz: &Tz,
) -> Vec<String> {
    let mail = MailboxSnapshot {
        generated_at: Some(seen_at),
        state: SourceState::Fresh,
        updated_at: Some(seen_at),
        ..Default::default()
    };
    let calendar = CalendarSnapshot {
        pending_invites: invites,
        generated_at: Some(seen_at),
        state: SourceState::Fresh,
        updated_at: Some(seen_at),
        sweater: "sage".to_owned(),
        ..Default::default()
    };
    let (snapshot, _) = needs_you_in(
        &SourceInputs {
            mailbox: Some(&mail),
            calendar: Some(&calendar),
        },
        seen_at,
        &WakeFlags::default(),
        &Freshness::default(),
        tz,
    );
    snapshot
        .rows
        .iter()
        .filter(|r| r.kind == NeedsYouKind::Invite)
        .map(|r| r.id.clone())
        .collect()
}

fn listed(invite: &CalendarEvent, seen_at: DateTime<Utc>, tz: &impl TimeZone) -> bool {
    !listed_invites(vec![invite.clone()], seen_at, tz).is_empty()
}

#[test]
fn an_all_day_invite_for_tomorrow_is_listed_in_the_evening_before_even_though_its_utc_midnight_has_passed(
) {
    let tomorrow = all_day_invite("tomorrow", (2026, 12, 12), 1);
    // 7 pm CT on 12-11 is 01:00 UTC on 12-12: after the event's UTC "start".
    let seen = local(&ct(), 2026, 12, 11, 19, 0, 0);
    assert_eq!(seen, Utc.with_ymd_and_hms(2026, 12, 12, 1, 0, 0).unwrap());

    assert_eq!(
        listed_invites(vec![tomorrow], seen, &ct()),
        vec!["invite:tomorrow"],
        "an invite row, by the usual id"
    );
}

#[test]
fn an_all_day_invite_for_today_is_listed_all_day_and_gone_once_the_local_date_changes() {
    let today = all_day_invite("today", (2026, 12, 11), 1);

    assert!(listed(&today, local(&ct(), 2026, 12, 11, 12, 0, 0), &ct()));
    assert!(listed(
        &today,
        local(&ct(), 2026, 12, 11, 23, 59, 59),
        &ct()
    ));
    assert!(
        !listed(&today, local(&ct(), 2026, 12, 12, 0, 0, 0), &ct()),
        "at local midnight the date is over"
    );
    assert!(!listed(&today, local(&ct(), 2026, 12, 12, 0, 30, 0), &ct()));
}

/// Is the invite shown at `seen_at`, having first passed the calendar
/// sources' read window (`ReadWindow::split`, shared by Graph and Google)?
fn listed_through_source(
    invite: &CalendarEvent,
    seen_at: DateTime<Utc>,
    tz: &impl TimeZone,
) -> bool {
    let (_, kept) = read_window(seen_at, tz).split(vec![invite.clone()]);
    !listed_invites(kept, seen_at, tz).is_empty()
}

#[test]
fn a_three_day_all_day_invite_is_listed_through_its_last_local_date() {
    // 12-10, 12-11 and 12-12: Graph's end is midnight on 12-13.
    let trip = all_day_invite("trip", (2026, 12, 10), 3);

    for tz in [ct(), jst()] {
        assert!(listed_through_source(
            &trip,
            local(&tz, 2026, 12, 9, 12, 0, 0),
            &tz
        ));
        assert!(listed_through_source(
            &trip,
            local(&tz, 2026, 12, 10, 12, 0, 0),
            &tz
        ));
        assert!(listed_through_source(
            &trip,
            local(&tz, 2026, 12, 11, 12, 0, 0),
            &tz
        ));
        assert!(listed_through_source(
            &trip,
            local(&tz, 2026, 12, 12, 23, 0, 0),
            &tz
        ));
        assert!(
            !listed_through_source(&trip, local(&tz, 2026, 12, 13, 0, 30, 0), &tz),
            "gone after its last local date ends"
        );
    }
}

#[test]
fn a_single_day_all_day_invite_through_the_source_is_gone_once_its_date_is_over() {
    let today = all_day_invite("today", (2026, 12, 11), 1);
    let tz = ct();

    assert!(listed_through_source(
        &today,
        local(&tz, 2026, 12, 11, 23, 0, 0),
        &tz
    ));
    assert!(!listed_through_source(
        &today,
        local(&tz, 2026, 12, 12, 0, 30, 0),
        &tz
    ));
}

#[test]
fn an_all_day_invite_with_no_usable_end_counts_as_one_day() {
    let missing = all_day_without_end("no-end", (2026, 12, 11));
    let same_as_start = CalendarEvent {
        end: missing.start,
        ..all_day_without_end("end-is-start", (2026, 12, 11))
    };

    for invite in [&missing, &same_as_start] {
        assert!(listed(invite, local(&ct(), 2026, 12, 11, 20, 0, 0), &ct()));
        assert!(!listed(invite, local(&ct(), 2026, 12, 12, 0, 30, 0), &ct()));
    }
}

#[test]
fn in_a_zone_ahead_of_utc_an_all_day_invite_is_listed_through_its_local_day_and_gone_after() {
    let invite = all_day_invite("tokyo", (2026, 12, 12), 1);

    // 7 am on the 11th, a day ahead.
    assert!(listed(
        &invite,
        local(&jst(), 2026, 12, 11, 7, 0, 0),
        &jst()
    ));
    // 08:00 on the 12th is 23:00 UTC on the 11th.
    let early = local(&jst(), 2026, 12, 12, 8, 0, 0);
    assert_eq!(early, Utc.with_ymd_and_hms(2026, 12, 11, 23, 0, 0).unwrap());
    assert!(listed(&invite, early, &jst()));
    assert!(listed(
        &invite,
        local(&jst(), 2026, 12, 12, 23, 59, 0),
        &jst()
    ));
    // 05:00 on the 13th is still the 12th in UTC (20:00), yet the local date is over.
    let over = local(&jst(), 2026, 12, 13, 5, 0, 0);
    assert_eq!(over, Utc.with_ymd_and_hms(2026, 12, 12, 20, 0, 0).unwrap());
    assert!(!listed(&invite, over, &jst()));
    assert!(!listed(
        &invite,
        local(&jst(), 2026, 12, 13, 0, 30, 0),
        &jst()
    ));
}

#[test]
fn the_same_all_day_invite_is_judged_by_the_zone_it_is_asked_in() {
    // 23:30 UTC on 12-11 is still the 11th in Chicago and already the 12th in
    // Tokyo.
    let invite = all_day_invite("zoned", (2026, 12, 11), 1);
    let seen = Utc.with_ymd_and_hms(2026, 12, 11, 23, 30, 0).unwrap();

    assert!(listed(&invite, seen, &ct()));
    assert!(!listed(&invite, seen, &jst()));
}

#[test]
fn across_the_fall_back_day_an_all_day_invite_ends_at_the_real_local_midnight() {
    // 2026-11-01: Chicago repeats 1 am, so the day has 25 hours and its local
    // midnight is 06:00 UTC (a fixed UTC-5 or UTC-6 offset gets it wrong).
    let invite = all_day_invite("fall-back", (2026, 11, 1), 1);

    assert!(listed(
        &invite,
        local(&Chicago, 2026, 11, 1, 23, 30, 0),
        &Chicago
    ));
    let last_second = Utc.with_ymd_and_hms(2026, 11, 2, 5, 59, 59).unwrap();
    assert!(listed(&invite, last_second, &Chicago));
    let midnight = Utc.with_ymd_and_hms(2026, 11, 2, 6, 0, 0).unwrap();
    assert!(!listed(&invite, midnight, &Chicago));
    assert!(!listed(
        &invite,
        local(&Chicago, 2026, 11, 2, 0, 30, 0),
        &Chicago
    ));
}

#[test]
fn across_the_spring_forward_day_an_all_day_invite_ends_at_the_real_local_midnight() {
    // 2026-03-08: Chicago skips 2 am, so the day has 23 hours and ends at
    // 05:00 UTC.
    let invite = all_day_invite("spring-forward", (2026, 3, 8), 1);

    assert!(listed(
        &invite,
        local(&Chicago, 2026, 3, 8, 23, 30, 0),
        &Chicago
    ));
    let last_second = Utc.with_ymd_and_hms(2026, 3, 9, 4, 59, 59).unwrap();
    assert!(listed(&invite, last_second, &Chicago));
    let midnight = Utc.with_ymd_and_hms(2026, 3, 9, 5, 0, 0).unwrap();
    assert!(!listed(&invite, midnight, &Chicago));
    assert!(!listed(
        &invite,
        local(&Chicago, 2026, 3, 9, 0, 30, 0),
        &Chicago
    ));
}

#[test]
fn a_timed_invite_is_listed_only_until_it_starts_in_any_zone() {
    let start = Utc.with_ymd_and_hms(2026, 12, 11, 15, 0, 0).unwrap();
    let timed = CalendarEvent {
        id: "timed".to_owned(),
        start: Some(start),
        end: Some(start + ChronoDuration::hours(1)),
        title: "Offsite planning".to_owned(),
        status: "notResponded".to_owned(),
        response_status: "notResponded".to_owned(),
        ..Default::default()
    };
    let just_before = start - ChronoDuration::seconds(1);

    assert!(listed(&timed, just_before, &ct()));
    assert!(!listed(&timed, start, &ct()));
    assert!(listed(&timed, just_before, &jst()));
    assert!(!listed(&timed, start, &jst()));
    assert!(listed(&timed, just_before, &Chicago));
    assert!(!listed(&timed, start, &Chicago));
}

#[test]
fn an_all_day_invite_the_operator_answered_or_organized_is_never_listed() {
    let seen = local(&ct(), 2026, 12, 11, 12, 0, 0);
    let answered = CalendarEvent {
        response_status: "accepted".to_owned(),
        ..all_day_invite("answered", (2026, 12, 11), 1)
    };
    let mine = CalendarEvent {
        is_organizer: true,
        ..all_day_invite("mine", (2026, 12, 11), 1)
    };
    let cancelled = CalendarEvent {
        is_cancelled: true,
        ..all_day_invite("cancelled", (2026, 12, 11), 1)
    };

    assert!(listed_invites(vec![answered, mine, cancelled], seen, &ct()).is_empty());
}

// ═════════════════════════════════════════════════════════════════════════════
// 12. A rate-limit pause is not undone by a wake
// ═════════════════════════════════════════════════════════════════════════════

fn limited_mail_until(retry_at: DateTime<Utc>) -> MailboxSnapshot {
    MailboxSnapshot::rate_limited(Some(&fresh_mailbox(vec![])), "slow down".into(), retry_at)
}

fn limited_calendar_until(retry_at: DateTime<Utc>) -> CalendarSnapshot {
    CalendarSnapshot::rate_limited(
        Some(&fresh_calendar(vec![], vec![])),
        "slow down".into(),
        retry_at,
    )
}

fn statuses_when_woken(
    mail: &MailboxSnapshot,
    cal: &CalendarSnapshot,
    waking: WakeFlags,
    at_minutes: i64,
) -> Vec<FredSourceStatus> {
    needs_you(
        &SourceInputs {
            mailbox: Some(mail),
            calendar: Some(cal),
        },
        at(at_minutes),
        &waking,
        &Freshness::default(),
    )
    .1
}

#[test]
fn a_woken_source_that_is_rate_limited_until_later_still_says_rate_limited_with_its_retry_time() {
    let (mail, cal) = (limited_mail_until(at(10)), limited_calendar_until(at(10)));

    let statuses = statuses_when_woken(&mail, &cal, WakeFlags::all(), 0);

    for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
        let s = status(&statuses, kind);
        assert_eq!(s.state, FredSourceState::RateLimited, "{kind:?}");
        assert_eq!(s.retry_at, Some(at(10)), "{kind:?}");
    }
}

#[test]
fn a_woken_rate_limited_source_is_catching_up_once_its_retry_time_has_come() {
    let (mail, cal) = (limited_mail_until(at(10)), limited_calendar_until(at(10)));

    for minutes in [10, 11, 60] {
        let statuses = statuses_when_woken(&mail, &cal, WakeFlags::all(), minutes);
        for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
            assert_eq!(
                status(&statuses, kind).state,
                FredSourceState::CatchingUp,
                "{kind:?} {minutes} minutes in"
            );
        }
    }
}

#[test]
fn a_woken_rate_limited_source_with_no_retry_time_is_catching_up() {
    let no_time_mail = MailboxSnapshot {
        retry_at: None,
        ..limited_mail_until(at(10))
    };
    let no_time_cal = CalendarSnapshot {
        retry_at: None,
        ..limited_calendar_until(at(10))
    };

    let statuses = statuses_when_woken(&no_time_mail, &no_time_cal, WakeFlags::all(), 0);

    for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
        assert_eq!(
            status(&statuses, kind).state,
            FredSourceState::CatchingUp,
            "{kind:?}"
        );
    }
}

#[test]
fn a_wake_still_makes_every_other_state_catch_up() {
    let good_mail = fresh_mailbox(vec![]);
    let good_cal = fresh_calendar(vec![], vec![]);
    let stale_mail = MailboxSnapshot::failed(Some(&good_mail), "down".into());
    let stale_cal = CalendarSnapshot::failed(Some(&good_cal), "down".into());
    let errored_mail = MailboxSnapshot::failed(None, "down".into());
    let errored_cal = CalendarSnapshot::failed(None, "down".into());

    for (mail, cal) in [
        (&good_mail, &good_cal),
        (&stale_mail, &stale_cal),
        (&errored_mail, &errored_cal),
    ] {
        let statuses = statuses_when_woken(mail, cal, WakeFlags::all(), 0);
        for kind in [FredSourceKind::Mail, FredSourceKind::Calendar] {
            assert_eq!(
                status(&statuses, kind).state,
                FredSourceState::CatchingUp,
                "{kind:?} in state {:?}",
                mail.state
            );
        }
    }
}

#[test]
fn only_the_woken_source_catches_up_while_the_other_keeps_its_rate_limit() {
    let mail = limited_mail_until(at(10));
    let cal = fresh_calendar(vec![], vec![]);
    let (snapshot, statuses) = needs_you(
        &SourceInputs {
            mailbox: Some(&mail),
            calendar: Some(&cal),
        },
        at(0),
        &WakeFlags {
            mail: true,
            calendar: true,
        },
        &Freshness::default(),
    );

    assert_eq!(
        status(&statuses, FredSourceKind::Mail).state,
        FredSourceState::RateLimited
    );
    assert_eq!(
        status(&statuses, FredSourceKind::Calendar).state,
        FredSourceState::CatchingUp
    );
    assert_ne!(
        snapshot.summary,
        NeedsYouSummary::Clear,
        "a paused source never lets the list say clear"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 13. A calendar with more events than one read covers says so
// ═════════════════════════════════════════════════════════════════════════════

fn invite_ids(snapshot: &CalendarSnapshot) -> Vec<String> {
    let mut ids: Vec<String> = snapshot
        .pending_invites
        .iter()
        .map(|ev| ev.id.clone())
        .collect();
    ids.sort();
    ids
}

fn page_ids(pages: usize) -> Vec<String> {
    let mut ids: Vec<String> = (1..=pages).map(|n| format!("page-{n}")).collect();
    ids.sort();
    ids
}

fn page_param(url: &str) -> Option<usize> {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == "page")
        .and_then(|(_, value)| value.parse().ok())
}

#[tokio::test]
async fn a_calendar_that_never_stops_paging_is_read_in_the_capped_number_of_requests_and_published_as_possibly_incomplete(
) {
    let e = env(&[]).await;
    e.fake.page_calendar(usize::MAX, "notResponded");
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let (mut mail_rx, _m) = spawn_mail(&e, manual());

    let cal = first(&mut cal_rx, "the capped read", |s| {
        s.state == SourceState::Stale
    })
    .await;
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;

    assert_eq!(
        e.fake.calendar_reads(),
        MAX_CALENDAR_PAGES,
        "one read follows the pages, then stops"
    );
    let urls = e.fake.calendar_urls();
    assert_eq!(
        urls.iter().map(|u| page_param(u)).collect::<Vec<_>>(),
        std::iter::once(None)
            .chain((2..=MAX_CALENDAR_PAGES).map(Some))
            .collect::<Vec<_>>(),
        "the first page, then each next link in turn"
    );
    assert!(cal.stale);
    assert!(
        cal.error
            .as_deref()
            .is_some_and(|msg| msg.contains(INCOMPLETE_REASON)),
        "{:?}",
        cal.error
    );
    assert_eq!(cal.retry_at, None, "not a rate limit");
    assert_eq!(
        invite_ids(&cal),
        page_ids(MAX_CALENDAR_PAGES),
        "the events of the pages that were read are kept"
    );

    // The operator is told, and still sees what was read.
    let (snapshot, statuses) = needs(&mail, &cal, Utc::now());
    assert_eq!(
        status(&statuses, FredSourceKind::Calendar).state,
        FredSourceState::Stale
    );
    assert_eq!(snapshot.worst.unwrap().source, FredSourceKind::Calendar);
    assert_eq!(snapshot.count, MAX_CALENDAR_PAGES);
    assert_eq!(snapshot.summary, NeedsYouSummary::HasItems);
}

#[tokio::test]
async fn the_first_calendar_request_asks_for_a_page_of_the_documented_maximum_size() {
    let e = env(&[]).await;
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    first(&mut cal_rx, "the first read", |s| is_ok_state(s.state)).await;

    let urls = e.fake.calendar_urls();
    assert_eq!(urls.len(), 1);
    let top = url::Url::parse(&urls[0])
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == "$top")
        .map(|(_, value)| value.into_owned());
    assert_eq!(top, Some(CALENDAR_PAGE_SIZE.to_string()));
    assert_eq!(CALENDAR_PAGE_SIZE, 1000);
}

#[tokio::test]
async fn a_capped_calendar_read_with_nothing_for_the_operator_never_lets_the_list_say_clear() {
    let e = env(&[]).await;
    // Every event on every page is one the operator already accepted.
    e.fake.page_calendar(usize::MAX, "accepted");
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let (mut mail_rx, _m) = spawn_mail(&e, manual());
    let cal = first(&mut cal_rx, "the capped read", |s| {
        s.state == SourceState::Stale
    })
    .await;
    let mail = first(&mut mail_rx, "the mailbox", |s| is_ok_state(s.state)).await;

    let (snapshot, statuses) = needs(&mail, &cal, Utc::now());

    assert!(snapshot.rows.is_empty());
    assert_eq!(
        snapshot.summary,
        NeedsYouSummary::Unknown,
        "an incomplete read proves nothing"
    );
    assert_eq!(
        status(&statuses, FredSourceKind::Calendar).state,
        FredSourceState::Stale
    );
}

#[tokio::test]
async fn a_calendar_read_that_ends_on_page_three_is_complete_and_fresh() {
    let e = env(&[]).await;
    e.fake.page_calendar(3, "notResponded");
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let cal = first(&mut cal_rx, "the first read", |s| is_ok_state(s.state)).await;

    assert_eq!(e.fake.calendar_reads(), 3);
    assert!(!cal.stale);
    assert_eq!(cal.error, None);
    assert_eq!(invite_ids(&cal), page_ids(3));
}

#[tokio::test]
async fn a_calendar_whose_last_page_is_exactly_the_cap_is_complete_and_fresh() {
    let e = env(&[]).await;
    e.fake.page_calendar(MAX_CALENDAR_PAGES, "notResponded");
    let (mut cal_rx, _c) = spawn_calendar(&e, manual());
    let cal = first(&mut cal_rx, "the first read", |s| is_ok_state(s.state)).await;

    assert_eq!(e.fake.calendar_reads(), MAX_CALENDAR_PAGES);
    assert!(!cal.stale);
    assert_eq!(cal.error, None);
    assert_eq!(invite_ids(&cal), page_ids(MAX_CALENDAR_PAGES));
}

#[tokio::test]
async fn once_the_calendar_fits_in_the_cap_again_the_next_read_is_fresh() {
    let e = env(&[]).await;
    e.fake.page_calendar(usize::MAX, "notResponded");
    let (mut cal_rx, trigger) = spawn_calendar(&e, manual());
    first(&mut cal_rx, "the capped read", |s| {
        s.state == SourceState::Stale
    })
    .await;

    e.fake.page_calendar(2, "notResponded");
    let cal = read_again(&mut cal_rx, &trigger).await;

    assert!(is_ok_state(cal.state), "{:?}", cal.state);
    assert!(!cal.stale);
    assert_eq!(cal.error, None, "the warning goes with the problem");
    assert_eq!(invite_ids(&cal), page_ids(2));
}

// ═════════════════════════════════════════════════════════════════════════════
// 14. Decoding a Needs-you snapshot from an older or partial sender
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn a_needs_you_snapshot_missing_rows_count_or_summary_still_decodes() {
    let empty: NeedsYouSnapshot = serde_json::from_str("{}").unwrap();
    assert_eq!(empty, NeedsYouSnapshot::default());

    let counted: NeedsYouSnapshot = serde_json::from_str(r#"{"count":2}"#).unwrap();
    assert_eq!(counted.count, 2);
    assert!(counted.rows.is_empty());
    assert_eq!(counted.summary, NeedsYouSummary::Unknown);

    let summarised: NeedsYouSnapshot = serde_json::from_str(r#"{"summary":"has_items"}"#).unwrap();
    assert_eq!(summarised.summary, NeedsYouSummary::HasItems);
    assert_eq!((summarised.count, summarised.rows.len()), (0, 0));

    let rows_only: NeedsYouSnapshot = serde_json::from_str(
        r#"{"rows":[{"id":"mail:1","source":"mail","kind":"unread_mail","title":"Hello"}]}"#,
    )
    .unwrap();
    assert_eq!(ids(&rows_only.rows), vec!["mail:1"]);
    assert_eq!(rows_only.count, 0);

    let from_a_newer_sender: NeedsYouSnapshot =
        serde_json::from_str(r#"{"summary":"a_word_from_the_future","count":1}"#).unwrap();
    assert_eq!(from_a_newer_sender.summary, NeedsYouSummary::Unknown);
}

#[test]
fn encoding_a_needs_you_snapshot_still_writes_rows_count_and_summary() {
    let encoded = serde_json::to_value(NeedsYouSnapshot::default()).unwrap();

    assert_eq!(
        encoded,
        json!({ "rows": [], "count": 0, "summary": "unknown" })
    );
}

fn top_of(url: &str) -> Option<String> {
    url::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(key, _)| key == "$top")
        .map(|(_, value)| value.into_owned())
}

#[tokio::test]
async fn a_calendar_refused_the_big_page_size_falls_back_to_100_once_and_stays_there() {
    let e = env(&[]).await;
    e.fake.refuse_big_pages.store(true, SeqCst);
    let (mut cal_rx, _c) = spawn_calendar(&e, timing(Duration::from_millis(300)));
    let first_read = first(&mut cal_rx, "the first read", |s| is_ok_state(s.state)).await;
    assert!(
        first_read.error.is_none(),
        "the calendar is not in error after the fallback"
    );

    let tops: Vec<_> = e.fake.calendar_urls().iter().map(|u| top_of(u)).collect();
    assert_eq!(
        tops,
        vec![Some("1000".to_owned()), Some("100".to_owned())],
        "one refused try, then the smaller page"
    );

    // The next read goes straight to the smaller page.
    until("a second read", || e.fake.calendar_reads() >= 3).await;
    let tops: Vec<_> = e.fake.calendar_urls().iter().map(|u| top_of(u)).collect();
    assert_eq!(tops[2], Some("100".to_owned()));
}
