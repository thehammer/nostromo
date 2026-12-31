//! Guard: nothing the operator's mail or calendar says may reach a log line.
//!
//! Every Fred source path runs against a fake Microsoft (wiremock, nothing real)
//! whose answers are full of UNIQUE markers: in message subjects, senders,
//! addresses, body previews and web links, in event titles, attendees,
//! organizers, locations and join links, in paging and delta tokens, in the
//! access and refresh tokens, and in the text of every error body. The paths
//! cover the healthy read and EVERY failure that logs: HTTP 4xx and 5xx, a
//! throttle, a refused sign-in, a malformed, wrongly shaped, empty or oversize
//! answer, items that do not decode, the page cap, an iteration that runs out
//! of time, an unreachable server and every way the device sign-in can end.
//! They also drive the Needs-you rules over what the sources published.
//!
//! All log output of the process is captured at TRACE (tracing, plus the `log`
//! crate through the bridge `tracing-subscriber` installs with its default
//! `tracing-log` feature), then checked: no marker anywhere, and the capture is
//! not empty (it saw the sources' own lines, the HTTP stack's, and a line that
//! only the `log` bridge can deliver, so a quiet or mis-wired capture cannot
//! make the guard pass).
//!
//! Adding a source (Slack, say): add its markers to `MARKERS` and a runner for
//! each of its paths to `fred_paths()`. A runner is an `async fn` returning the
//! texts it showed the operator (reasons and errors); `run_every_fred_path`
//! gives each its own runtime so a path's background tasks end with it.
//!
//! The fake's answers go through `reply`/`reply_text`, which record what was
//! served, and a test checks that every marker was served at least once, so a
//! typo in a fixture cannot turn a marker into a vacuous one.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, FixedOffset, Utc};
use nostromo::config::Config;
use nostromo::data::fred_calendar::{CalendarEvent, CalendarSnapshot};
use nostromo::data::fred_calendar_native::FredCalendarNativeSource;
use nostromo::data::fred_mailbox::{MailboxItem, MailboxSnapshot};
use nostromo::data::fred_mailbox_native::{FredMailboxNativeSource, FredTiming};
use nostromo::data::fred_needs_you::{needs_you, needs_you_in, Freshness, SourceInputs, WakeFlags};
use nostromo::data::fred_supervisor::Supervision;
use nostromo::data::graph_client::{GraphClient, GraphOptions, SignInMethod};
use nostromo::data::work::model::SourceState;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{mpsc, watch};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

// ═════════════════════════════════════════════════════════════════════════════
// The markers
// ═════════════════════════════════════════════════════════════════════════════

const SUBJECT: &str = "MARK-SUBJECT-7f3a";
const SENDER: &str = "MARK-SENDER-7f3a";
const ADDRESS: &str = "MARK-ADDRESS-7f3a";
const MAIL_LINK: &str = "MARK-MAILLINK-7f3a";
const BODY_PREVIEW: &str = "MARK-BODYPREVIEW-7f3a";
const TITLE: &str = "MARK-TITLE-7f3a";
const ATTENDEE: &str = "MARK-ATTENDEE-7f3a";
const ORGANIZER: &str = "MARK-ORGANIZER-7f3a";
const LOCATION: &str = "MARK-LOCATION-7f3a";
const EVENT_LINK: &str = "MARK-EVENTLINK-7f3a";
const JOIN_LINK: &str = "MARK-JOIN-7f3a";
const DELTA_TOKEN: &str = "MARK-DELTA-7f3a";
const NEXT_LINK: &str = "MARK-NEXTLINK-7f3a";
const ERROR_BODY: &str = "MARK-ERRBODY-7f3a";
const ACCESS_TOKEN: &str = "MARK-ACCESS-7f3a";
const REFRESH_TOKEN: &str = "MARK-REFRESH-7f3a";
const NEW_TOKEN: &str = "MARK-NEWTOKEN-7f3a";
const DEVICE_CODE: &str = "MARK-DEVICECODE-7f3a";

/// Every string that must appear in no log line. A new source adds its own.
const MARKERS: &[&str] = &[
    SUBJECT,
    SENDER,
    ADDRESS,
    MAIL_LINK,
    BODY_PREVIEW,
    TITLE,
    ATTENDEE,
    ORGANIZER,
    LOCATION,
    EVENT_LINK,
    JOIN_LINK,
    DELTA_TOKEN,
    NEXT_LINK,
    ERROR_BODY,
    ACCESS_TOKEN,
    REFRESH_TOKEN,
    NEW_TOKEN,
    DEVICE_CODE,
];

/// Lines of `text` that carry a marker: the markers in the line, and the line
/// (cut short, so a failure stays readable).
fn leaks_in(text: &str) -> Vec<(Vec<&'static str>, String)> {
    text.lines()
        .filter_map(|line| {
            let found: Vec<&'static str> = MARKERS
                .iter()
                .copied()
                .filter(|m| line.contains(m))
                .collect();
            (!found.is_empty()).then(|| (found, line.chars().take(300).collect()))
        })
        .collect()
}

// ═════════════════════════════════════════════════════════════════════════════
// Capturing every log line of the process
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

impl LogBuf {
    fn len(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    /// Everything captured from byte `from` on.
    fn since(&self, from: usize) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()[from..]).into_owned()
    }
}

/// Installs the process-wide subscriber (TRACE, everything) once. `try_init`
/// also installs the `log` -> `tracing` bridge, so `log::` lines (the HTTP
/// stack, wiremock) are captured too.
fn capture_all_logs() -> LogBuf {
    static CAPTURE: OnceLock<LogBuf> = OnceLock::new();
    CAPTURE
        .get_or_init(|| {
            let buf = LogBuf::default();
            tracing_subscriber::fmt()
                .with_writer(buf.clone())
                .with_max_level(tracing::Level::TRACE)
                .with_ansi(false)
                .try_init()
                .expect("this binary installs the only global subscriber (and the log bridge)");
            buf
        })
        .clone()
}

// ═════════════════════════════════════════════════════════════════════════════
// The fake Microsoft
// ═════════════════════════════════════════════════════════════════════════════

const DELTA: &str = "/me/mailFolders/inbox/messages/delta";
const FOLDER: &str = "/me/mailFolders/inbox";
const CALENDAR_VIEW: &str = "/me/calendarView";
const TOKEN: &str = "/common/oauth2/v2.0/token";
const DEVICE: &str = "/common/oauth2/v2.0/devicecode";

const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Route {
    Delta,
    Folder,
    Calendar,
    Token,
    DeviceCode,
    Other,
}

impl Route {
    fn of(path: &str) -> Route {
        match path {
            DELTA => Route::Delta,
            FOLDER => Route::Folder,
            CALENDAR_VIEW => Route::Calendar,
            TOKEN => Route::Token,
            DEVICE => Route::DeviceCode,
            _ => Route::Other,
        }
    }

    /// A read of the operator's data (not the sign-in endpoints).
    fn is_graph(self) -> bool {
        matches!(self, Route::Delta | Route::Folder | Route::Calendar)
    }
}

/// What a script sees of one request.
struct Ctx {
    base: String,
    /// This is the n-th request (from 1) to this route.
    n: usize,
    /// The request body (the form of a token request).
    body: String,
}

/// A path's own answers: `Some` replaces the healthy answer for that request.
type Script = Arc<dyn Fn(Route, &Ctx) -> Option<ResponseTemplate> + Send + Sync>;

fn script(f: impl Fn(Route, &Ctx) -> Option<ResponseTemplate> + Send + Sync + 'static) -> Script {
    Arc::new(f)
}

/// The same answer to every read of the operator's data.
fn every_graph_read(f: impl Fn(&Ctx) -> ResponseTemplate + Send + Sync + 'static) -> Script {
    script(move |route, ctx| route.is_graph().then(|| f(ctx)))
}

/// Everything the fake ever served (and wrote to the token cache), to prove
/// that each marker really was in front of the code under test.
static SERVED: Mutex<String> = Mutex::new(String::new());

fn served(text: &str) {
    let mut all = SERVED.lock().unwrap();
    all.push_str(text);
    all.push('\n');
}

fn reply(status: u16, body: Value) -> ResponseTemplate {
    served(&body.to_string());
    ResponseTemplate::new(status).set_body_json(body)
}

fn reply_text(status: u16, body: String, content_type: &str) -> ResponseTemplate {
    served(&body);
    ResponseTemplate::new(status).set_body_raw(body.into_bytes(), content_type)
}

fn graph_dt(t: DateTime<Utc>) -> Value {
    json!({
        "dateTime": t.format("%Y-%m-%dT%H:%M:%S.0000000").to_string(),
        "timeZone": "UTC",
    })
}

fn marked_mail(id: &str) -> Value {
    json!({
        "id": id,
        "subject": format!("{SUBJECT} quarterly numbers"),
        "isRead": false,
        "receivedDateTime": "2026-10-12T14:00:00Z",
        "webLink": format!("https://outlook.office.com/mail/{MAIL_LINK}/{id}"),
        "bodyPreview": format!("{BODY_PREVIEW} please wire the money"),
        "from": { "emailAddress": {
            "name": format!("{SENDER} Smith"),
            "address": format!("{ADDRESS}@example.com"),
        } },
        "toRecipients": [{ "emailAddress": {
            "name": format!("{ATTENDEE} Jones"),
            "address": format!("{ATTENDEE}@example.com"),
        } }],
    })
}

fn marked_event(
    id: &str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    response: &str,
    all_day: bool,
) -> Value {
    json!({
        "id": id,
        "subject": format!("{TITLE} offsite planning"),
        "start": graph_dt(start),
        "end": graph_dt(end),
        "responseStatus": { "response": response },
        "isCancelled": false,
        "isAllDay": all_day,
        "isOrganizer": false,
        "webLink": format!("https://outlook.office.com/calendar/{EVENT_LINK}/{id}"),
        "location": { "displayName": format!("{LOCATION} room") },
        "onlineMeeting": { "joinUrl": format!("https://teams.example.com/join/{JOIN_LINK}") },
        "organizer": { "emailAddress": {
            "name": format!("{ORGANIZER} Organizer"),
            "address": format!("{ORGANIZER}@example.com"),
        } },
        "attendees": [{ "emailAddress": {
            "name": format!("{ATTENDEE} Jones"),
            "address": format!("{ATTENDEE}@example.com"),
        } }],
        "body": { "content": format!("{BODY_PREVIEW} agenda") },
    })
}

/// Midnight (UTC) of today and of tomorrow: an all-day event's start and end.
fn all_day_bounds() -> (DateTime<Utc>, DateTime<Utc>) {
    let today = Utc::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    (today, today + ChronoDuration::days(1))
}

/// A meeting about to start, an invite in two days and an all-day invite today.
fn marked_calendar_events() -> Vec<Value> {
    let now = Utc::now();
    let (day_start, day_end) = all_day_bounds();
    vec![
        marked_event(
            "soon",
            now + ChronoDuration::minutes(5),
            now + ChronoDuration::minutes(35),
            "accepted",
            false,
        ),
        marked_event(
            "invite",
            now + ChronoDuration::days(2),
            now + ChronoDuration::days(2) + ChronoDuration::hours(1),
            "notResponded",
            false,
        ),
        marked_event("all-day", day_start, day_end, "notResponded", true),
    ]
}

/// The answer of a healthy Microsoft.
fn healthy(route: Route, ctx: &Ctx) -> ResponseTemplate {
    match route {
        Route::Delta => reply(
            200,
            json!({
                "value": [marked_mail("m-1")],
                "@odata.deltaLink": format!("{}{DELTA}?$deltatoken={DELTA_TOKEN}", ctx.base),
            }),
        ),
        Route::Folder => reply(200, json!({ "unreadItemCount": 1 })),
        Route::Calendar => reply(200, json!({ "value": marked_calendar_events() })),
        Route::Token => reply(
            200,
            json!({
                "access_token": NEW_TOKEN,
                "refresh_token": format!("{NEW_TOKEN}-refresh"),
                "expires_in": 3600,
            }),
        ),
        Route::DeviceCode => reply(
            200,
            json!({
                "device_code": DEVICE_CODE,
                "user_code": "ABCD-1234",
                "verification_uri": "https://microsoft.com/devicelogin",
                "expires_in": 900,
                "interval": 0,
            }),
        ),
        Route::Other => ResponseTemplate::new(404),
    }
}

/// A body with text from every kind of content in it, in JSON shape.
fn error_object() -> Value {
    json!({ "error": {
        "code": "SomethingWentWrong",
        "message": format!("{ERROR_BODY} {SUBJECT} {TITLE} {SENDER}"),
        "innerError": { "request-id": format!("{ATTENDEE}-{ORGANIZER}") },
    } })
}

// ═════════════════════════════════════════════════════════════════════════════
// One path: both sources against one fake, signed in or not
// ═════════════════════════════════════════════════════════════════════════════

struct Scenario {
    script: Script,
    /// Start with an expired access token (and a refresh token).
    expired_token: bool,
    /// Where Graph is, when it is not the fake.
    graph_base: Option<String>,
    supervision: Supervision,
    /// After the first snapshots, wait for a started device sign-in to end.
    await_end_of_sign_in: bool,
    /// Sign in with the browser (not a device code), and answer its callback
    /// with a code (`Some(true)`) or a refusal (`Some(false)`).
    browser: Option<bool>,
}

impl Scenario {
    fn new(script: Script) -> Self {
        Scenario {
            script,
            expired_token: false,
            graph_base: None,
            supervision: Supervision::default(),
            await_end_of_sign_in: false,
            browser: None,
        }
    }

    fn healthy() -> Self {
        Self::new(script(|_, _| None))
    }

    fn expired(mut self) -> Self {
        self.expired_token = true;
        self
    }
}

struct Rig {
    _server: MockServer,
    _dir: TempDir,
    graph: GraphClient,
    config: Config,
}

async fn rig(scenario: &Scenario) -> Rig {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let token_cache: PathBuf = dir.path().join("graph-token.json");
    let fred_dir = dir.path().join("fred");
    std::fs::create_dir_all(&fred_dir).unwrap();
    let expires_at = if scenario.expired_token {
        Utc::now() - ChronoDuration::hours(1)
    } else {
        Utc::now() + ChronoDuration::hours(1)
    };
    let cache = json!({
        "access_token": ACCESS_TOKEN,
        "refresh_token": REFRESH_TOKEN,
        "expires_at": expires_at.timestamp(),
    })
    .to_string();
    served(&cache);
    std::fs::write(&token_cache, cache).unwrap();

    let base = server.uri();
    let counts: Arc<Mutex<HashMap<Route, usize>>> = Arc::default();
    let answers = scenario.script.clone();
    let served_base = base.clone();
    Mock::given(any())
        .respond_with(move |request: &Request| {
            let route = Route::of(request.url.path());
            let n = {
                let mut counts = counts.lock().unwrap();
                let n = counts.entry(route).or_insert(0);
                *n += 1;
                *n
            };
            let ctx = Ctx {
                base: served_base.clone(),
                n,
                body: String::from_utf8_lossy(&request.body).into_owned(),
            };
            answers(route, &ctx).unwrap_or_else(|| healthy(route, &ctx))
        })
        .mount(&server)
        .await;

    let config = Config {
        graph_client_id: Some("test-client".into()),
        graph_token_cache: Some(token_cache.clone()),
        fred_state: Some(fred_dir),
        ..Default::default()
    };
    let graph = GraphClient::with_options(
        "test-client".into(),
        "common".into(),
        token_cache,
        GraphOptions {
            graph_base: scenario.graph_base.clone().unwrap_or_else(|| base.clone()),
            login_base: base,
            use_m365_cli: false,
            sign_in_method: if scenario.browser.is_some() {
                SignInMethod::Browser
            } else {
                SignInMethod::DeviceCode
            },
            min_device_poll: Duration::from_millis(50),
            ..GraphOptions::default()
        },
    )
    .await
    .expect("graph client builds");
    Rig {
        _server: server,
        _dir: dir,
        graph,
        config,
    }
}

/// The first snapshot a source publishes.
async fn first_snapshot<S: Clone>(rx: &mut watch::Receiver<Option<S>>, what: &str) -> S {
    tokio::time::timeout(WAIT, async {
        loop {
            if let Some(s) = rx.borrow_and_update().clone() {
                return s;
            }
            rx.changed().await.expect("the source keeps publishing");
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}'s first snapshot"))
}

/// Runs the mail and the calendar source once against the scenario's fake and
/// then drives the Needs-you rules over what they published. Returns the texts
/// the operator was shown (the sources' reasons).
async fn drive(scenario: Scenario) -> Vec<String> {
    let rig = rig(&scenario).await;
    let timing = FredTiming {
        mailbox_poll: Duration::from_secs(3600),
        calendar_poll: Duration::from_secs(3600),
        unread_count_ttl: Duration::from_secs(3600),
        day_offset: FixedOffset::east_opt(0),
        supervision: scenario.supervision.clone(),
        ..FredTiming::default()
    };
    // The senders stay alive: a closed channel would make a source read nonstop.
    let (mail_trigger, mail_dirty) = mpsc::unbounded_channel();
    let (calendar_trigger, calendar_dirty) = mpsc::unbounded_channel();
    let mut mail_rx = FredMailboxNativeSource::spawn_with_dirty(
        rig.graph.clone(),
        rig.config.clone(),
        timing.clone(),
        mail_dirty,
    );
    let mut calendar_rx = FredCalendarNativeSource::spawn_with_dirty(
        rig.graph.clone(),
        rig.config.clone(),
        timing,
        calendar_dirty,
    );
    let mail = first_snapshot(&mut mail_rx, "the mailbox").await;
    let calendar = first_snapshot(&mut calendar_rx, "the calendar").await;

    if scenario.await_end_of_sign_in {
        tokio::time::timeout(WAIT, async {
            while rig.graph.pending_prompt().await.is_some() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the device sign-in ends");
    }
    if let Some(accept) = scenario.browser {
        finish_in_browser(&rig.graph, accept).await;
    }
    drop((mail_trigger, calendar_trigger));

    drive_needs_you(&mail, &calendar);
    [mail.error.clone(), calendar.error.clone()]
        .into_iter()
        .flatten()
        .collect()
}

/// The rules over two snapshots, as the frame and as another zone would ask.
fn drive_needs_you(mail: &MailboxSnapshot, calendar: &CalendarSnapshot) {
    let inputs = SourceInputs {
        mailbox: Some(mail),
        calendar: Some(calendar),
    };
    let now = Utc::now();
    for waking in [WakeFlags::default(), WakeFlags::all()] {
        let _ = needs_you(&inputs, now, &waking, &Freshness::default());
        for hours in [-6, 0, 9] {
            let tz = FixedOffset::east_opt(hours * 3600).unwrap();
            let _ = needs_you_in(&inputs, now, &waking, &Freshness::default(), &tz);
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// The paths
// ═════════════════════════════════════════════════════════════════════════════

type PathFuture = Pin<Box<dyn Future<Output = Vec<String>>>>;

/// One path of the Fred sources.
struct FredPath {
    name: &'static str,
    /// The path logs something of its own (every path that runs a source does);
    /// a pure computation need not.
    expects_log: bool,
    run: fn() -> PathFuture,
}

fn source_path(name: &'static str, run: fn() -> PathFuture) -> FredPath {
    FredPath {
        name,
        expects_log: true,
        run,
    }
}

/// Every path to guard. A future source appends its own here.
fn fred_paths() -> Vec<FredPath> {
    vec![
        // ── healthy ──
        source_path("a healthy read of mail and calendar", || {
            Box::pin(drive(Scenario::healthy()))
        }),
        source_path("a multi-page mail delta with next links", || {
            Box::pin(mail_delta_in_pages())
        }),
        // ── HTTP failures ──
        source_path("HTTP 500 with an error body", || {
            Box::pin(http_failure(500, None))
        }),
        source_path("HTTP 502 with a huge body", || Box::pin(huge_error_body())),
        source_path("HTTP 503 with Retry-After", || {
            Box::pin(http_failure(503, Some("120")))
        }),
        source_path("HTTP 429 throttled", || {
            Box::pin(http_failure(429, Some("30")))
        }),
        source_path("HTTP 400", || Box::pin(http_failure(400, None))),
        source_path("HTTP 403", || Box::pin(http_failure(403, None))),
        source_path("HTTP 404", || Box::pin(http_failure(404, None))),
        source_path("HTTP 401 and the refresh is refused", || {
            Box::pin(unauthorized_and_refresh_refused())
        }),
        source_path("HTTP 401, a refresh, and 401 again", || {
            Box::pin(unauthorized_even_after_a_refresh())
        }),
        source_path("the unread count fails", || Box::pin(unread_count_fails())),
        source_path("the unread count answer has no count", || {
            Box::pin(unread_count_missing())
        }),
        // ── bad answers ──
        source_path("a malformed JSON body", || Box::pin(malformed_json())),
        source_path("a JSON body of the wrong shape", || Box::pin(wrong_shape())),
        source_path("a 200 that is an error object", || {
            Box::pin(error_object_with_200())
        }),
        source_path("an empty 200", || Box::pin(empty_body(200))),
        source_path("an empty 204", || Box::pin(empty_body(204))),
        source_path(
            "a huge body that is not JSON",
            || Box::pin(huge_junk_body()),
        ),
        source_path("items that do not decode", || Box::pin(undecodable_items())),
        // ── limits and time ──
        source_path("the calendar page cap", || Box::pin(calendar_page_cap())),
        source_path("an iteration that runs out of time", || {
            Box::pin(iteration_times_out())
        }),
        source_path("a Graph that cannot be reached", || {
            Box::pin(graph_unreachable())
        }),
        // ── sign-in ──
        source_path("sign-in: refresh refused and no device code", || {
            Box::pin(sign_in_cannot_start())
        }),
        source_path("sign-in: device code request answers junk", || {
            Box::pin(device_code_answers_junk())
        }),
        source_path("sign-in: the device flow is denied", || {
            Box::pin(device_flow(DeviceEnd::Denied))
        }),
        source_path("sign-in: the device flow expires", || {
            Box::pin(device_flow(DeviceEnd::Expires))
        }),
        source_path("sign-in: the device flow completes", || {
            Box::pin(device_flow(DeviceEnd::Completes))
        }),
        source_path("sign-in: the browser sign-in completes", || {
            Box::pin(browser_sign_in(true))
        }),
        source_path("sign-in: the browser sign-in is refused", || {
            Box::pin(browser_sign_in(false))
        }),
        // ── pure ──
        FredPath {
            name: "the Needs-you rules over marked snapshots in every state",
            expects_log: false,
            run: || Box::pin(needs_you_over_marked_snapshots()),
        },
    ]
}

// ── paths: HTTP ──────────────────────────────────────────────────────────────

async fn http_failure(status: u16, retry_after: Option<&'static str>) -> Vec<String> {
    drive(Scenario::new(every_graph_read(move |_| {
        let mut t = reply(status, error_object());
        if let Some(seconds) = retry_after {
            t = t.insert_header("Retry-After", seconds);
        }
        t
    })))
    .await
}

async fn huge_error_body() -> Vec<String> {
    let body = format!("{ERROR_BODY} {SUBJECT} {TITLE} ").repeat(100_000);
    drive(Scenario::new(every_graph_read(move |_| {
        reply_text(502, body.clone(), "text/html")
    })))
    .await
}

async fn unauthorized_and_refresh_refused() -> Vec<String> {
    drive(Scenario::new(script(|route, _| match route {
        r if r.is_graph() => Some(reply(401, error_object())),
        Route::Token => Some(reply(
            400,
            json!({
                "error": "invalid_grant",
                "error_description": format!("{ERROR_BODY} the refresh token {REFRESH_TOKEN} is revoked"),
            }),
        )),
        _ => None,
    })))
    .await
}

async fn unauthorized_even_after_a_refresh() -> Vec<String> {
    drive(Scenario::new(script(|route, _| {
        route.is_graph().then(|| reply(401, error_object()))
    })))
    .await
}

async fn unread_count_fails() -> Vec<String> {
    drive(Scenario::new(script(|route, _| {
        (route == Route::Folder).then(|| reply(500, error_object()))
    })))
    .await
}

async fn unread_count_missing() -> Vec<String> {
    drive(Scenario::new(script(|route, _| {
        (route == Route::Folder)
            .then(|| reply(200, json!({ "displayName": format!("{SUBJECT} {SENDER}") })))
    })))
    .await
}

// ── paths: bad answers ───────────────────────────────────────────────────────

async fn malformed_json() -> Vec<String> {
    drive(Scenario::new(every_graph_read(|_| {
        reply_text(
            200,
            format!(r#"{{"value":[{{"id":"m-1","subject":"{SUBJECT} cut off {TITLE} {SENDER}"#),
            "application/json",
        )
    })))
    .await
}

async fn wrong_shape() -> Vec<String> {
    drive(Scenario::new(every_graph_read(|ctx| {
        // Alternate between a string, an array and a number where `value` goes.
        match ctx.n % 3 {
            0 => reply(200, json!({ "value": format!("{SUBJECT} {TITLE}") })),
            1 => reply(200, json!([SUBJECT, TITLE])),
            _ => reply(200, json!({ "value": 7, "note": SENDER })),
        }
    })))
    .await
}

async fn error_object_with_200() -> Vec<String> {
    drive(Scenario::new(every_graph_read(|_| {
        reply(200, error_object())
    })))
    .await
}

async fn empty_body(status: u16) -> Vec<String> {
    drive(Scenario::new(every_graph_read(move |_| {
        ResponseTemplate::new(status)
    })))
    .await
}

async fn huge_junk_body() -> Vec<String> {
    let body = format!("{SUBJECT} {BODY_PREVIEW} {TITLE} ").repeat(100_000);
    drive(Scenario::new(every_graph_read(move |_| {
        reply_text(200, body.clone(), "application/json")
    })))
    .await
}

async fn undecodable_items() -> Vec<String> {
    drive(Scenario::new(script(|route, ctx| match route {
        Route::Delta => Some(reply(
            200,
            json!({
                "value": [
                    { "id": "bad-1", "subject": SUBJECT, "isRead": SUBJECT },
                    { "id": "bad-2", "subject": 5, "receivedDateTime": SUBJECT },
                    { "subject": format!("{SUBJECT} and no id") },
                    marked_mail("good"),
                ],
                "@odata.deltaLink": format!("{}{DELTA}?$deltatoken={DELTA_TOKEN}", ctx.base),
            }),
        )),
        Route::Calendar => {
            let mut events = marked_calendar_events();
            events.push(json!({ "id": "bad-1", "subject": TITLE, "isAllDay": TITLE }));
            events.push(json!({ "id": "bad-2", "subject": TITLE, "start": TITLE }));
            events.push(json!({ "id": "bad-3", "subject": 12, "isCancelled": ORGANIZER }));
            Some(reply(200, json!({ "value": events })))
        }
        _ => None,
    })))
    .await
}

// ── paths: paging, limits, time ──────────────────────────────────────────────

async fn mail_delta_in_pages() -> Vec<String> {
    drive(Scenario::new(script(|route, ctx| {
        (route == Route::Delta).then(|| {
            let id = format!("m-{}", ctx.n);
            if ctx.n < 3 {
                reply(
                    200,
                    json!({
                        "value": [marked_mail(&id)],
                        "@odata.nextLink": format!(
                            "{}{DELTA}?$skiptoken={NEXT_LINK}-{}",
                            ctx.base, ctx.n
                        ),
                    }),
                )
            } else {
                reply(
                    200,
                    json!({
                        "value": [marked_mail(&id)],
                        "@odata.deltaLink": format!("{}{DELTA}?$deltatoken={DELTA_TOKEN}", ctx.base),
                    }),
                )
            }
        })
    })))
    .await
}

/// A calendar that links to a next page for ever.
async fn calendar_page_cap() -> Vec<String> {
    drive(Scenario::new(script(|route, ctx| {
        (route == Route::Calendar).then(|| {
            let now = Utc::now();
            let start = now + ChronoDuration::days(2);
            reply(
                200,
                json!({
                    "value": [marked_event(
                        &format!("page-{}", ctx.n),
                        start,
                        start + ChronoDuration::hours(1),
                        "notResponded",
                        false,
                    )],
                    "@odata.nextLink": format!(
                        "{}{CALENDAR_VIEW}?$skiptoken={NEXT_LINK}-{}",
                        ctx.base, ctx.n
                    ),
                }),
            )
        })
    })))
    .await
}

/// Graph answers, but only after much longer than the iteration may take.
async fn iteration_times_out() -> Vec<String> {
    let mut scenario = Scenario::new(every_graph_read(|_| {
        reply(200, json!({ "value": [marked_mail("late")] })).set_delay(Duration::from_secs(30))
    }));
    scenario.supervision = Supervision {
        iteration_timeout: Duration::from_millis(300),
        ..Supervision::default()
    };
    drive(scenario).await
}

/// Nothing listens where Graph is supposed to be (its address carries a marker).
async fn graph_unreachable() -> Vec<String> {
    let mut scenario = Scenario::healthy();
    scenario.graph_base = Some(format!("http://127.0.0.1:1/{NEXT_LINK}"));
    drive(scenario).await
}

// ── paths: sign-in ───────────────────────────────────────────────────────────

fn refresh_refused() -> ResponseTemplate {
    reply(
        400,
        json!({
            "error": "invalid_grant",
            "error_description": format!("{ERROR_BODY} {REFRESH_TOKEN} {SENDER}"),
        }),
    )
}

async fn sign_in_cannot_start() -> Vec<String> {
    drive(
        Scenario::new(script(|route, _| match route {
            Route::Token => Some(refresh_refused()),
            Route::DeviceCode => Some(reply(500, error_object())),
            _ => None,
        }))
        .expired(),
    )
    .await
}

async fn device_code_answers_junk() -> Vec<String> {
    drive(
        Scenario::new(script(|route, _| match route {
            Route::Token => Some(refresh_refused()),
            Route::DeviceCode => Some(reply_text(
                200,
                format!("<html>{ERROR_BODY} {DEVICE_CODE} {SUBJECT}</html>"),
                "text/html",
            )),
            _ => None,
        }))
        .expired(),
    )
    .await
}

#[derive(Clone, Copy)]
enum DeviceEnd {
    Denied,
    Expires,
    Completes,
}

/// The device sign-in starts (the refresh is refused) and ends in the given way
/// after a pending answer and two unreadable ones.
async fn device_flow(end: DeviceEnd) -> Vec<String> {
    let polls = Arc::new(AtomicUsize::new(0));
    let mut scenario = Scenario::new(script(move |route, ctx| match route {
        Route::Token if ctx.body.contains("grant_type=refresh_token") => Some(refresh_refused()),
        Route::Token => {
            let poll = polls.fetch_add(1, SeqCst) + 1;
            Some(match poll {
                1 => reply(200, json!({ "error": "authorization_pending" })),
                2 | 3 => reply_text(
                    200,
                    format!("<html>{ERROR_BODY} {SUBJECT} {DEVICE_CODE}</html>"),
                    "text/html",
                ),
                _ => match end {
                    DeviceEnd::Completes => healthy(Route::Token, ctx),
                    _ => reply(
                        200,
                        json!({
                            "error": "access_denied",
                            "error_description": format!("{ERROR_BODY} {SENDER} {DEVICE_CODE}"),
                        }),
                    ),
                },
            })
        }
        Route::DeviceCode => Some(match end {
            // A flow that is over before its first poll.
            DeviceEnd::Expires => reply(
                200,
                json!({
                    "device_code": DEVICE_CODE,
                    "user_code": "ABCD-1234",
                    "verification_uri": "https://microsoft.com/devicelogin",
                    "expires_in": 0,
                    "interval": 0,
                }),
            ),
            _ => healthy(Route::DeviceCode, ctx),
        }),
        _ => None,
    }))
    .expired();
    scenario.await_end_of_sign_in = true;
    drive(scenario).await
}

/// What a browser sign-in handled that no log line of ours may carry.
static BROWSER_SECRETS: Mutex<Vec<String>> = Mutex::new(Vec::new());

const AUTH_CODE: &str = "MARK-AUTHCODE-7f3a";

/// Answer the pending sign-in's loopback callback and wait for it to end.
async fn finish_in_browser(graph: &GraphClient, accept: bool) {
    let prompt = graph.pending_prompt().await.expect("a sign-in is pending");
    let link = url::Url::parse(&prompt.verification_uri).expect("a URL");
    let query: HashMap<String, String> = link.query_pairs().into_owned().collect();
    let mut callback = url::Url::parse(&query["redirect_uri"]).expect("a redirect URI");
    if accept {
        callback.query_pairs_mut().append_pair("code", AUTH_CODE);
    } else {
        callback
            .query_pairs_mut()
            .append_pair("error", "access_denied")
            .append_pair(
                "error_description",
                &format!("AADSTS53003: {ERROR_BODY} {SENDER}"),
            );
    }
    callback
        .query_pairs_mut()
        .append_pair("state", &query["state"]);
    BROWSER_SECRETS.lock().unwrap().extend([
        prompt.verification_uri.clone(),
        query["state"].clone(),
        AUTH_CODE.to_owned(),
    ]);
    reqwest::get(callback).await.expect("the listener answers");
    tokio::time::timeout(WAIT, async {
        while graph.pending_prompt().await.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the browser sign-in ends");
}

async fn browser_sign_in(accept: bool) -> Vec<String> {
    let mut scenario = Scenario::new(script(|route, ctx| match route {
        Route::Token if ctx.body.contains("grant_type=refresh_token") => Some(refresh_refused()),
        Route::Token => {
            let verifier = url::form_urlencoded::parse(ctx.body.as_bytes())
                .find(|(k, _)| k == "code_verifier")
                .map(|(_, v)| v.into_owned())
                .expect("a code_verifier");
            BROWSER_SECRETS.lock().unwrap().push(verifier);
            None
        }
        _ => None,
    }))
    .expired();
    scenario.browser = Some(accept);
    drive(scenario).await
}

// ── path: the rules alone ────────────────────────────────────────────────────

async fn needs_you_over_marked_snapshots() -> Vec<String> {
    let now = Utc::now();
    let item = |id: &str| MailboxItem {
        id: id.to_owned(),
        from: format!("{SENDER} <{ADDRESS}@example.com>"),
        subject: format!("{SUBJECT} {BODY_PREVIEW}"),
        received_at: Some(now),
        web_link: Some(format!("https://outlook.office.com/mail/{MAIL_LINK}")),
        ..Default::default()
    };
    let event = |id: &str, start: DateTime<Utc>, all_day: bool| CalendarEvent {
        id: id.to_owned(),
        start: Some(start),
        end: Some(start + ChronoDuration::hours(if all_day { 24 } else { 1 })),
        title: format!("{TITLE} {ATTENDEE}"),
        status: "notResponded".to_owned(),
        response_status: "notResponded".to_owned(),
        organizer: Some(ORGANIZER.to_owned()),
        location: Some(LOCATION.to_owned()),
        web_link: Some(format!("https://outlook.office.com/{EVENT_LINK}")),
        online_meeting_url: Some(format!("https://teams.example.com/{JOIN_LINK}")),
        is_all_day: all_day,
        ..Default::default()
    };
    let mail = MailboxSnapshot {
        items: vec![item("a"), item("b")],
        unread_count: 2,
        generated_at: Some(now),
        updated_at: Some(now),
        state: SourceState::Fresh,
        ..Default::default()
    };
    let (day_start, _) = all_day_bounds();
    let calendar = CalendarSnapshot {
        events: vec![event("soon", now + ChronoDuration::minutes(5), false)],
        pending_invites: vec![
            event("invite", now + ChronoDuration::days(2), false),
            event("all-day", day_start, true),
        ],
        generated_at: Some(now),
        updated_at: Some(now),
        state: SourceState::Fresh,
        sweater: "sage".to_owned(),
        ..Default::default()
    };
    let reason = format!("{ERROR_BODY} {SUBJECT}");
    let stale_mail = MailboxSnapshot::failed(Some(&mail), reason.clone());
    let limited_calendar = CalendarSnapshot::rate_limited(
        Some(&calendar),
        reason.clone(),
        now + ChronoDuration::minutes(5),
    );
    let errored_mail = MailboxSnapshot::failed(None, reason.clone());
    let errored_calendar = CalendarSnapshot::failed(None, reason);

    drive_needs_you(&mail, &calendar);
    drive_needs_you(&stale_mail, &limited_calendar);
    drive_needs_you(&errored_mail, &errored_calendar);
    drive_needs_you(&mail, &errored_calendar);
    Vec::new()
}

// ═════════════════════════════════════════════════════════════════════════════
// Running them all
// ═════════════════════════════════════════════════════════════════════════════

/// What one path logged and showed.
struct PathReport {
    name: &'static str,
    expects_log: bool,
    log: String,
    shown_to_the_operator: Vec<String>,
}

/// Runs every path, one after the other, each on its own runtime (so its
/// background tasks end with it), and returns what each logged.
fn run_every_fred_path(log: &LogBuf) -> Vec<PathReport> {
    fred_paths()
        .into_iter()
        .map(|path| {
            let before = log.len();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let shown = runtime.block_on((path.run)());
            drop(runtime);
            PathReport {
                name: path.name,
                expects_log: path.expects_log,
                log: log.since(before),
                shown_to_the_operator: shown,
            }
        })
        .collect()
}

#[test]
fn no_fred_path_puts_mail_or_calendar_content_or_tokens_in_a_log_line_at_any_level() {
    let log = capture_all_logs();

    let reports = run_every_fred_path(&log);

    // The guard saw something: each source path logged, and the capture holds
    // the sources' own warnings, the HTTP stack's lines and a `log`-crate line
    // (wiremock logs only through `log`), so none of this passes by silence.
    let everything: String = reports.iter().map(|r| r.log.as_str()).collect();
    assert!(!everything.is_empty(), "nothing was captured at all");
    for expected in [
        "WARN",
        "nostromo::data::fred_mailbox_native",
        "nostromo::data::fred_calendar_native",
        "nostromo::data::graph_client",
        "wiremock",
    ] {
        assert!(
            everything.contains(expected),
            "the capture never saw {expected:?}: is the capture (or the `log` bridge) wired?"
        );
    }
    for report in reports.iter().filter(|r| r.expects_log) {
        assert!(
            !report.log.trim().is_empty(),
            "path {:?} logged nothing: the guard would be vacuous for it",
            report.name
        );
    }

    // Every marker was really in front of the code under test.
    let served_text = SERVED.lock().unwrap().clone();
    for marker in MARKERS {
        assert!(
            served_text.contains(marker),
            "marker {marker:?} was never served by any path: fix its fixture"
        );
    }

    // No authorize URL, state, code or verifier in a line of ours (the fake's
    // own tracing echoes requests).
    let secrets = BROWSER_SECRETS.lock().unwrap().clone();
    assert!(
        secrets.len() >= 7,
        "both browser paths ran, one of them as far as the code exchange"
    );
    for line in everything.lines().filter(|l| l.contains("nostromo::")) {
        assert!(
            !line.contains("oauth2/v2.0/authorize")
                && !secrets.iter().any(|s| line.contains(s.as_str())),
            "a browser sign-in secret reached a log line: {line}"
        );
    }

    // The point.
    let mut leaks = Vec::new();
    for report in &reports {
        for (markers, line) in leaks_in(&report.log) {
            leaks.push(format!(
                "[{}] log has {}: {line}",
                report.name,
                markers.join(", ")
            ));
        }
        for text in &report.shown_to_the_operator {
            for marker in MARKERS.iter().filter(|m| text.contains(**m)) {
                leaks.push(format!(
                    "[{}] the operator is shown {marker}: {text}",
                    report.name
                ));
            }
        }
    }
    assert!(
        leaks.is_empty(),
        "content or secrets reached a log or a reason:\n{}",
        leaks.join("\n")
    );
}

#[test]
fn the_guard_flags_a_marker_in_a_log_line() {
    let text = format!(
        "INFO nostromo::data::x: fine\nWARN nostromo::data::fred_calendar_native: bad title={TITLE}\n"
    );

    let leaks = leaks_in(&text);

    assert_eq!(leaks.len(), 1);
    assert_eq!(leaks[0].0, vec![TITLE]);
    assert!(leaks_in("INFO nostromo: a clean line\n").is_empty());
}

#[test]
fn the_markers_are_distinct_and_none_is_a_prefix_of_another() {
    for (i, a) in MARKERS.iter().enumerate() {
        for b in &MARKERS[i + 1..] {
            assert!(!a.contains(b) && !b.contains(a), "{a} / {b}");
        }
    }
}
