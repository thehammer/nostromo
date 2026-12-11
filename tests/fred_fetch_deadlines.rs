//! Fred's mail and calendar fetchers must never park for good after the
//! network drops ("turn Wi-Fi off, turn it on": the panes recover by
//! themselves).
//!
//! What this file pins down, for BOTH the mailbox and the calendar source:
//!  * a Graph server that accepts the connection and never answers, or sends
//!    part of a body and stalls, ends the fetch iteration at its deadline: the
//!    snapshot becomes Error (nothing fetched yet) or Stale (previous data kept)
//!    with a plain "timed out" reason, and the NEXT poll still happens;
//!  * the HTTP client's own request timeout covers the whole request, body
//!    included;
//!  * the `m365` shell-out is killed at its deadline and tried again next time;
//!  * no lock is held across a slow network call or the shell-out, so one stuck
//!    fetch cannot stall the other source or a plain Graph read;
//!  * the watchdog (`fred_supervisor::supervise`) restarts a loop that goes
//!    silent, panics or ends, with a content-free log line, at most once per
//!    `restart_gap`, and never restarts a healthy or deliberately quiet loop;
//!  * a successful fetch is logged at most once per interval; failures never put
//!    response bodies, subjects, addresses or error text in the log;
//!  * concurrent token writes never fail with "renaming token file ...";
//!  * `fred_refresh::request()` wakes the sources through the dirty files, also
//!    after a watchdog restart.
//!
//! Timing technique. Tests that use real sockets run on real time with tiny
//! injected deadlines: assertions use LOWER bounds that cannot flake (a source
//! can only be slower than its deadline) and UPPER bounds with seconds of
//! slack. The "Microsoft" here is a raw TCP server that can hold a connection,
//! stall mid-body or serve canned JSON, switchable at any moment. Paused tokio
//! time is used ONLY by the watchdog tests, which do no real I/O (paused time
//! with real sockets races, see `fred_rate_limit.rs`).

use std::future::pending;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Duration as ChronoDuration, FixedOffset, Timelike, Utc};
use nostromo::config::Config;
use nostromo::data::fred_calendar::CalendarSnapshot;
use nostromo::data::fred_calendar_native::FredCalendarNativeSource;
use nostromo::data::fred_mailbox::MailboxSnapshot;
use nostromo::data::fred_mailbox_native::{FredMailboxNativeSource, FredTiming};
use nostromo::data::fred_refresh::{Debounce, REQUEST_DEBOUNCE};
use nostromo::data::fred_supervisor::{
    supervise, supervise_with_progress, within_deadline, DeadlineExceeded, Supervision,
};
use nostromo::data::graph_client::{failure_reason, GraphClient, GraphOptions};
use nostromo::data::work::model::SourceState;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Generous bound for anything that happens at the speed of loopback HTTP.
const WAIT: Duration = Duration::from_secs(20);
/// Bound for "the source must have reacted by now" with deadlines of a few
/// hundred milliseconds.
const REACT: Duration = Duration::from_secs(5);
/// A timeout so long that the layer under test must be the one that fires.
const LONG: Duration = Duration::from_secs(600);

const DELTA: &str = "/me/mailFolders/inbox/messages/delta";
const FOLDER: &str = "/me/mailFolders/inbox";
const CALENDAR_VIEW: &str = "/me/calendarView";
const PING: &str = "/me/ping";
const TOKEN_ENDPOINT: &str = "/common/oauth2/v2.0/token";
const DEVICE_ENDPOINT: &str = "/common/oauth2/v2.0/devicecode";

const UNREAD: u64 = 7;

// ═════════════════════════════════════════════════════════════════════════════
// Log capture (thread-local, so parallel tests do not see each other's lines)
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
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }

    fn lines_with(&self, needle: &str) -> Vec<String> {
        self.text()
            .lines()
            .filter(|l| l.contains(needle))
            .map(str::to_owned)
            .collect()
    }

    /// Restart warnings of one fetcher (the watchdog's only log line).
    fn restarts_of(&self, fetcher: &str) -> Vec<String> {
        let tag = format!("fetcher=\"{fetcher}\"");
        self.lines_with("restarting")
            .into_iter()
            .filter(|l| l.contains(&tag))
            .collect()
    }

    /// Captures every event on this thread. `#[tokio::test]` defaults to a
    /// current-thread runtime, so the sources' spawned tasks log here too.
    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        // tracing-core treats a lone live dispatcher as the global one; a second,
        // kept alive for the whole binary, keeps every live dispatcher consulted
        // (see tests/ipc_operator_app.rs for the failure this avoids).
        static KEEP_MULTI_DISPATCH: std::sync::OnceLock<tracing::Dispatch> =
            std::sync::OnceLock::new();
        KEEP_MULTI_DISPATCH
            .get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(self.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish();
        tracing::subscriber::set_default(subscriber)
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Mock "Microsoft": a raw TCP server that can hold, stall or answer
// ═════════════════════════════════════════════════════════════════════════════

#[derive(Clone, Debug)]
enum Behavior {
    /// Read the request, then never answer (the socket stays open).
    Hold,
    /// Send the response head promising a long body and a few bytes of it, then
    /// never send the rest.
    StallBody,
    /// HTTP 200 with this JSON body.
    Json(String),
    /// Any status with this body.
    Status(u16, String),
}

type Script = Box<dyn Fn(&str) -> Behavior + Send + Sync>;

#[derive(Clone, Debug)]
struct Req {
    /// Path and query, as sent.
    target: String,
}

impl Req {
    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }
}

struct ServerState {
    script: Mutex<Script>,
    requests: Mutex<Vec<Req>>,
}

#[derive(Clone)]
struct RawServer {
    base: String,
    state: Arc<ServerState>,
}

impl RawServer {
    /// Starts in `Hold` mode for every path.
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(ServerState {
            script: Mutex::new(Box::new(|_| Behavior::Hold)),
            requests: Mutex::new(Vec::new()),
        });
        let st = state.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(handle(stream, st.clone()));
            }
        });
        RawServer { base, state }
    }

    /// From now on, requests are answered by `script(path)`.
    fn set(&self, script: impl Fn(&str) -> Behavior + Send + Sync + 'static) {
        *self.state.script.lock().unwrap() = Box::new(script);
    }

    fn requests(&self) -> Vec<Req> {
        self.state.requests.lock().unwrap().clone()
    }

    fn total(&self) -> usize {
        self.requests().len()
    }

    fn count(&self, p: &str) -> usize {
        self.requests().iter().filter(|r| r.path() == p).count()
    }
}

async fn handle(mut s: TcpStream, st: Arc<ServerState>) {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 2048];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        match s.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let content_len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < head_end + content_len {
        match s.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let target = head.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let req = Req { target };
    let behavior = {
        let script = st.script.lock().unwrap();
        script(req.path())
    };
    st.requests.lock().unwrap().push(req);

    match behavior {
        Behavior::Hold => hold(s).await,
        Behavior::StallBody => {
            let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100000\r\n\r\n{\"value\":[";
            let _ = s.write_all(head.as_bytes()).await;
            let _ = s.flush().await;
            hold(s).await
        }
        Behavior::Json(body) => respond(s, 200, &body).await,
        Behavior::Status(code, body) => respond(s, code, &body).await,
    }
}

async fn hold(s: TcpStream) {
    let _keep_open = s;
    pending::<()>().await
}

async fn respond(mut s: TcpStream, code: u16, body: &str) {
    let head = format!(
        "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = s.write_all(head.as_bytes()).await;
    let _ = s.write_all(body.as_bytes()).await;
    let _ = s.shutdown().await;
}

fn all(b: Behavior) -> impl Fn(&str) -> Behavior + Send + Sync + 'static {
    move |_| b.clone()
}

fn mail(id: &str, subject: &str, is_read: bool, received: &str) -> Value {
    json!({
        "id": id,
        "subject": subject,
        "isRead": is_read,
        "receivedDateTime": received,
        "webLink": format!("https://outlook.office.com/mail/{id}"),
        "from": { "emailAddress": { "name": "Alice Smith", "address": "alice@x.com" } },
    })
}

fn graph_dt(t: DateTime<Utc>) -> Value {
    json!({ "dateTime": t.format("%Y-%m-%dT%H:%M:%S.0000000").to_string(), "timeZone": "UTC" })
}

/// Healthy Graph answers for every path Fred reads, except the paths in
/// `hold`, which are never answered.
fn healthy(
    base: &str,
    hold: &'static [&'static str],
) -> impl Fn(&str) -> Behavior + Send + Sync + 'static {
    let delta = json!({
        "value": [
            mail("m1", "Quarterly numbers", false, "2026-10-12T14:00:00Z"),
            mail("m2", "FYI notes", true, "2026-10-12T15:00:00Z"),
        ],
        "@odata.deltaLink": format!("{base}{DELTA}?$deltatoken=d1"),
    })
    .to_string();
    let now = DateTime::from_timestamp(Utc::now().timestamp(), 0).unwrap();
    let calendar = json!({ "value": [{
        "id": "e1",
        "subject": "Eng sync",
        "start": graph_dt(now + ChronoDuration::minutes(60)),
        "end": graph_dt(now + ChronoDuration::minutes(120)),
        "responseStatus": { "response": "accepted" },
        "isCancelled": false,
        "isAllDay": false,
    }] })
    .to_string();
    let hold: Vec<String> = hold.iter().map(|h| (*h).to_owned()).collect();
    move |p| {
        if hold.iter().any(|h| h == p) {
            return Behavior::Hold;
        }
        match p {
            DELTA => Behavior::Json(delta.clone()),
            FOLDER => Behavior::Json(json!({ "unreadItemCount": UNREAD }).to_string()),
            CALENDAR_VIEW => Behavior::Json(calendar.clone()),
            PING => Behavior::Json(json!({ "ok": true }).to_string()),
            _ => Behavior::Status(404, "{}".to_owned()),
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Environment
// ═════════════════════════════════════════════════════════════════════════════

const OLD_AT: &str = "fake-at";
const REFRESH_TOKEN: &str = "fake-rt";

#[derive(Clone, Copy)]
enum Token {
    Valid,
    Expired,
    Absent,
}

struct Env {
    server: RawServer,
    /// Keeps the temp dir (token cache, state dir) alive.
    _dir: TempDir,
    graph: GraphClient,
    config: Config,
}

async fn env(token: Token, tweak: impl FnOnce(&mut GraphOptions)) -> Env {
    let server = RawServer::start().await;
    let dir = TempDir::new().unwrap();
    let cache = dir.path().join("graph-token.json");
    let fred_dir = dir.path().join("fred");
    std::fs::create_dir_all(&fred_dir).unwrap();
    let expires_at = match token {
        Token::Valid => Some(Utc::now() + ChronoDuration::hours(1)),
        Token::Expired => Some(Utc::now() - ChronoDuration::hours(1)),
        Token::Absent => None,
    };
    if let Some(at) = expires_at {
        std::fs::write(
            &cache,
            json!({
                "access_token": OLD_AT,
                "refresh_token": REFRESH_TOKEN,
                "expires_at": at.timestamp(),
            })
            .to_string(),
        )
        .unwrap();
    }
    let config = Config {
        graph_client_id: Some("test-client".into()),
        graph_token_cache: Some(cache.clone()),
        fred_state: Some(fred_dir),
        ..Default::default()
    };
    let mut opts = GraphOptions {
        graph_base: server.base.clone(),
        login_base: server.base.clone(),
        use_m365_cli: false,
        min_device_poll: Duration::from_millis(100),
        request_timeout: LONG,
        ..GraphOptions::default()
    };
    tweak(&mut opts);
    let graph = GraphClient::with_options("test-client".into(), "common".into(), cache, opts)
        .await
        .expect("graph client builds");
    Env {
        server,
        _dir: dir,
        graph,
        config,
    }
}

/// An offset at which it is currently 12:00 local time, so "today" never rolls
/// over mid-test.
fn noon_offset() -> FixedOffset {
    let secs_into_utc_day = Utc::now().num_seconds_from_midnight() as i32;
    FixedOffset::east_opt(12 * 3600 - secs_into_utc_day).unwrap()
}

fn fast() -> Duration {
    Duration::from_millis(100)
}

fn an_hour() -> Duration {
    Duration::from_secs(3600)
}

/// Deadlines only: the watchdog is out of the picture (it needs two minutes
/// of silence).
fn sup(iteration: Duration) -> Supervision {
    Supervision {
        iteration_timeout: iteration,
        ..Supervision::default()
    }
}

/// The watchdog in a hurry: a loop silent for 1 s is restarted, and no
/// iteration deadline gets in its way.
fn quick_watchdog(poll_is_an_hour: bool) -> Supervision {
    Supervision {
        iteration_timeout: LONG,
        // With an hour's poll, the threshold must not scale with it.
        stale_factor: if poll_is_an_hour { 0 } else { 5 },
        stale_min: Duration::from_secs(1),
        check_every: Duration::from_millis(50),
        restart_gap: Duration::from_millis(100),
        success_log_every: Duration::from_secs(600),
    }
}

fn timing(poll: Duration, supervision: Supervision) -> FredTiming {
    FredTiming {
        mailbox_poll: poll,
        calendar_poll: poll,
        unread_count_ttl: an_hour(),
        day_offset: Some(noon_offset()),
        backoff_base: Duration::from_millis(250),
        supervision,
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Snapshots, subjects (mailbox / calendar) and waiting
// ═════════════════════════════════════════════════════════════════════════════

trait Snap: Clone + std::fmt::Debug + serde::Serialize {
    fn state(&self) -> SourceState;
    fn error(&self) -> Option<&str>;
    fn is_stale(&self) -> bool;
    /// The user code of the sign-in prompt the snapshot shows, if any.
    fn prompt_code(&self) -> Option<&str>;
}

macro_rules! impl_snap {
    ($t:ty) => {
        impl Snap for $t {
            fn state(&self) -> SourceState {
                self.state
            }
            fn error(&self) -> Option<&str> {
                self.error.as_deref()
            }
            fn is_stale(&self) -> bool {
                self.stale
            }
            fn prompt_code(&self) -> Option<&str> {
                self.auth_prompt.as_ref().map(|p| p.user_code.as_str())
            }
        }
    };
}
impl_snap!(MailboxSnapshot);
impl_snap!(CalendarSnapshot);

trait Subject {
    type S: Snap;
    const NAME: &'static str;
    /// The path of its main collection (delta page / calendarView).
    const MAIN: &'static str;
    /// What its iteration deadline says.
    const TIMED_OUT: &'static str;
    fn spawn(e: &Env, t: FredTiming) -> watch::Receiver<Option<Self::S>>;
    /// What "the data" looks like; equal across snapshots that keep it.
    fn fingerprint(s: &Self::S) -> String;
    /// No data at all.
    fn is_blank(s: &Self::S) -> bool;
}

struct Mailbox;
struct Calendar;

impl Subject for Mailbox {
    type S = MailboxSnapshot;
    const NAME: &'static str = "mailbox";
    const MAIN: &'static str = DELTA;
    const TIMED_OUT: &'static str = "Mail fetch timed out";

    fn spawn(e: &Env, t: FredTiming) -> watch::Receiver<Option<MailboxSnapshot>> {
        FredMailboxNativeSource::spawn_with(e.graph.clone(), e.config.clone(), t)
    }
    fn fingerprint(s: &MailboxSnapshot) -> String {
        let ids: Vec<&str> = s.items.iter().map(|i| i.id.as_str()).collect();
        format!("unread={} ids={ids:?}", s.unread_count)
    }
    fn is_blank(s: &MailboxSnapshot) -> bool {
        s.items.is_empty() && s.unread_count == 0
    }
}

impl Subject for Calendar {
    type S = CalendarSnapshot;
    const NAME: &'static str = "calendar";
    const MAIN: &'static str = CALENDAR_VIEW;
    const TIMED_OUT: &'static str = "Calendar fetch timed out";

    fn spawn(e: &Env, t: FredTiming) -> watch::Receiver<Option<CalendarSnapshot>> {
        FredCalendarNativeSource::spawn_with(e.graph.clone(), e.config.clone(), t)
    }
    fn fingerprint(s: &CalendarSnapshot) -> String {
        let titles: Vec<&str> = s.events.iter().map(|e| e.title.as_str()).collect();
        format!("events={titles:?}")
    }
    fn is_blank(s: &CalendarSnapshot) -> bool {
        s.events.is_empty()
    }
}

/// Wait (bounded) for a snapshot satisfying `pred`.
async fn wait_for<S: Snap>(
    rx: &mut watch::Receiver<Option<S>>,
    what: &str,
    limit: Duration,
    pred: impl Fn(&S) -> bool,
) -> S {
    let waited = tokio::time::timeout(limit, async {
        loop {
            let hit = {
                let guard = rx.borrow_and_update();
                guard.as_ref().and_then(|s| pred(s).then(|| s.clone()))
            };
            if let Some(s) = hit {
                return s;
            }
            if rx.changed().await.is_err() {
                panic!("source stopped publishing while waiting for {what}");
            }
        }
    })
    .await;
    match waited {
        Ok(s) => s,
        Err(_) => panic!(
            "timed out after {limit:?} waiting for {what}; last snapshot: {:?}",
            rx.borrow().clone()
        ),
    }
}

fn is_healthy<S: Snap>(s: &S) -> bool {
    matches!(s.state(), SourceState::Fresh | SourceState::Empty)
}

/// Poll `cond` until it holds (bounded).
async fn until(what: &str, limit: Duration, cond: impl Fn() -> bool) {
    let waited = tokio::time::timeout(limit, async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        waited.is_ok(),
        "timed out after {limit:?} waiting for {what}"
    );
}

/// Plain English: no URL, token or response body.
fn assert_plain_reason(reason: &str) {
    assert!(!reason.trim().is_empty(), "the reason must not be blank");
    for bad in [
        "://",
        "127.0.0.1",
        "localhost",
        "/me/",
        "Bearer",
        OLD_AT,
        REFRESH_TOKEN,
    ] {
        assert!(!reason.contains(bad), "reason leaks {bad:?}: {reason}");
    }
}

macro_rules! both {
    ($mailbox:ident, $calendar:ident, $scenario:ident $(, $arg:expr)*) => {
        #[tokio::test]
        async fn $mailbox() {
            $scenario::<Mailbox>($($arg),*).await
        }
        #[tokio::test]
        async fn $calendar() {
            $scenario::<Calendar>($($arg),*).await
        }
    };
}

// ═════════════════════════════════════════════════════════════════════════════
// 1 + 2. A server that never answers / stalls mid-body: the iteration deadline
// ═════════════════════════════════════════════════════════════════════════════

async fn a_stuck_iteration_ends_at_its_deadline_and_the_next_poll_still_happens<X: Subject>(
    stuck: Behavior,
) {
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(all(stuck));
    let started = Instant::now();
    // The HTTP request timeout is 10 minutes: only the iteration deadline can end this.
    let mut rx = X::spawn(&e, timing(fast(), sup(Duration::from_millis(300))));

    let snap = wait_for(&mut rx, "a failed snapshot", REACT, |s| {
        s.state() != SourceState::Loading
    })
    .await;
    assert!(
        started.elapsed() >= Duration::from_millis(290),
        "the failure arrived before the 300 ms iteration deadline: {:?}",
        started.elapsed()
    );
    assert_eq!(
        snap.state(),
        SourceState::Error,
        "nothing was ever fetched, so an error: {snap:?}"
    );
    assert!(X::is_blank(&snap), "no fake data: {snap:?}");
    let reason = snap.error().expect("a reason");
    assert!(
        reason.contains(X::TIMED_OUT),
        "the reason says it timed out: {reason}"
    );
    assert_plain_reason(reason);

    // The loop goes on to its next poll: a second request reaches the server.
    until("a second request (the next poll)", REACT, || {
        e.server.total() >= 2
    })
    .await;
}
both!(
    mailbox_iteration_ends_at_its_deadline_when_graph_never_answers_and_polling_continues,
    calendar_iteration_ends_at_its_deadline_when_graph_never_answers_and_polling_continues,
    a_stuck_iteration_ends_at_its_deadline_and_the_next_poll_still_happens,
    Behavior::Hold
);
both!(
    mailbox_iteration_ends_at_its_deadline_when_graph_stalls_mid_body_and_polling_continues,
    calendar_iteration_ends_at_its_deadline_when_graph_stalls_mid_body_and_polling_continues,
    a_stuck_iteration_ends_at_its_deadline_and_the_next_poll_still_happens,
    Behavior::StallBody
);

async fn a_stuck_iteration_after_good_data_keeps_the_data_as_stale<X: Subject>(stuck: Behavior) {
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(healthy(&e.server.base, &[]));
    let mut rx = X::spawn(&e, timing(fast(), sup(Duration::from_millis(300))));
    let good = wait_for(&mut rx, "a fresh first snapshot", WAIT, |s| {
        s.state() == SourceState::Fresh
    })
    .await;
    assert!(!X::is_blank(&good), "fixture must start with data");
    let fp = X::fingerprint(&good);

    e.server.set(all(stuck));
    let snap = wait_for(&mut rx, "a degraded snapshot", REACT, |s| !is_healthy(s)).await;
    assert_eq!(snap.state(), SourceState::Stale, "{snap:?}");
    assert!(snap.is_stale());
    assert_eq!(
        X::fingerprint(&snap),
        fp,
        "previous data kept, never replaced by an empty one: {snap:?}"
    );
    let reason = snap.error().expect("a reason");
    assert!(reason.contains(X::TIMED_OUT), "{reason}");
    assert_plain_reason(reason);
}
both!(
    mailbox_goes_stale_keeping_its_data_when_graph_stops_answering,
    calendar_goes_stale_keeping_its_events_when_graph_stops_answering,
    a_stuck_iteration_after_good_data_keeps_the_data_as_stale,
    Behavior::Hold
);
both!(
    mailbox_goes_stale_keeping_its_data_when_graph_stalls_mid_body,
    calendar_goes_stale_keeping_its_events_when_graph_stalls_mid_body,
    a_stuck_iteration_after_good_data_keeps_the_data_as_stale,
    Behavior::StallBody
);

// ═════════════════════════════════════════════════════════════════════════════
// 3. The HTTP request timeout covers the whole request
// ═════════════════════════════════════════════════════════════════════════════

fn has_reqwest_timeout(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<reqwest::Error>()
            .is_some_and(|r| r.is_timeout())
    })
}

async fn a_get_that_gets_no_answer_fails_at_the_request_timeout(stuck: Behavior) {
    // Tiny connect + request timeouts must be accepted by the client.
    let e = env(Token::Valid, |o| {
        o.connect_timeout = Duration::from_millis(100);
        o.request_timeout = Duration::from_millis(250);
    })
    .await;
    e.server.set(all(stuck));

    let started = Instant::now();
    let err = tokio::time::timeout(REACT, e.graph.get_json::<Value>(PING))
        .await
        .expect("the request ended long before the test's own bound")
        .expect_err("a stalled server is an error");
    assert!(
        started.elapsed() >= Duration::from_millis(240),
        "failed before the 250 ms request timeout: {:?}",
        started.elapsed()
    );
    assert!(has_reqwest_timeout(&err), "not a timeout: {err:#}");
    let reason = failure_reason("Mail fetch failed", &err);
    assert!(
        reason.contains("could not reach Microsoft Graph"),
        "{reason}"
    );
    assert_plain_reason(&reason);
}

#[tokio::test]
async fn a_request_the_server_never_answers_fails_at_the_request_timeout() {
    a_get_that_gets_no_answer_fails_at_the_request_timeout(Behavior::Hold).await;
}

#[tokio::test]
async fn a_response_that_stalls_mid_body_fails_at_the_request_timeout() {
    a_get_that_gets_no_answer_fails_at_the_request_timeout(Behavior::StallBody).await;
}

async fn a_request_timeout_reads_as_could_not_reach_graph_not_as_an_iteration_timeout<
    X: Subject,
>() {
    let e = env(Token::Valid, |o| {
        o.request_timeout = Duration::from_millis(250)
    })
    .await;
    e.server.set(all(Behavior::Hold));
    // The iteration deadline is 10 minutes, so the request timeout is what fires.
    let mut rx = X::spawn(&e, timing(fast(), sup(LONG)));
    let snap = wait_for(&mut rx, "a failed snapshot", REACT, |s| {
        s.state() != SourceState::Loading
    })
    .await;
    assert_eq!(snap.state(), SourceState::Error, "{snap:?}");
    let reason = snap.error().unwrap();
    assert!(
        reason.contains("could not reach Microsoft Graph"),
        "{reason}"
    );
    assert!(
        !reason.contains("timed out"),
        "this is the request layer's failure, not the iteration deadline's: {reason}"
    );
    assert_plain_reason(reason);
}
both!(
    mailbox_request_timeout_fails_the_fetch_as_could_not_reach_graph,
    calendar_request_timeout_fails_the_fetch_as_could_not_reach_graph,
    a_request_timeout_reads_as_could_not_reach_graph_not_as_an_iteration_timeout
);

// ═════════════════════════════════════════════════════════════════════════════
// 4. The m365 shell-out has a deadline and does not leak the child
// ═════════════════════════════════════════════════════════════════════════════

/// Tests that write an executable script and then run it take turns: under
/// `cargo test` (one process, many threads) a `fork` in one test while another
/// still has a script open for writing makes that script's `exec` fail with
/// "Text file busy".
static SCRIPTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// A fake `m365` that records its pid and each run, then sleeps for an hour.
struct HangingM365 {
    program: PathBuf,
    pid_file: PathBuf,
    runs_file: PathBuf,
}

impl HangingM365 {
    fn new(dir: &Path) -> Self {
        let pid_file = dir.join("m365.pid");
        let runs_file = dir.join("m365.runs");
        let program = write_script(
            dir,
            "m365-hangs",
            &format!(
                "echo $$ > \"{}\"\necho run >> \"{}\"\nexec sleep 3600",
                pid_file.display(),
                runs_file.display()
            ),
        );
        Self {
            program,
            pid_file,
            runs_file,
        }
    }

    fn runs(&self) -> usize {
        std::fs::read_to_string(&self.runs_file)
            .map(|s| s.lines().count())
            .unwrap_or(0)
    }

    fn pid(&self) -> Option<i32> {
        std::fs::read_to_string(&self.pid_file)
            .ok()
            .and_then(|s| s.trim().parse().ok())
    }
}

/// Alive, and not merely a zombie waiting to be reaped.
fn is_running(pid: i32) -> bool {
    // SAFETY: signal 0 only probes for the process.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !stat
            .rsplit(')')
            .next()
            .unwrap_or("")
            .trim_start()
            .starts_with('Z'),
        Err(_) => true,
    }
}

async fn m365_client(
    dir: &Path,
    program: &Path,
    m365_timeout: Duration,
    login_base: &str,
    graph_base: &str,
) -> GraphClient {
    GraphClient::with_options(
        "test-client".into(),
        "common".into(),
        dir.join("graph-token.json"),
        GraphOptions {
            graph_base: graph_base.to_owned(),
            login_base: login_base.to_owned(),
            use_m365_cli: true,
            min_device_poll: Duration::from_millis(100),
            m365_timeout,
            m365_program: program.as_os_str().to_owned(),
            ..GraphOptions::default()
        },
    )
    .await
    .expect("client builds")
}

async fn mount_device_flow(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path(DEVICE_ENDPOINT))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": "dev-code",
            "user_code": "ABCD-EFGH",
            "verification_uri": "https://microsoft.com/devicelogin",
            "expires_in": 900,
            "interval": 1
        })))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(TOKEN_ENDPOINT))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "error": "authorization_pending" })),
        )
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_hung_m365_is_killed_at_its_deadline_and_sign_in_falls_through_to_the_device_flow() {
    let _turn = SCRIPTS.lock().await;
    let server = MockServer::start().await;
    mount_device_flow(&server).await;
    let dir = TempDir::new().unwrap();
    let m365 = HangingM365::new(dir.path());
    let graph = m365_client(
        dir.path(),
        &m365.program,
        Duration::from_millis(200),
        &server.uri(),
        &server.uri(),
    )
    .await;

    let started = Instant::now();
    let prompt = tokio::time::timeout(REACT, graph.ensure_authed())
        .await
        .expect("ensure_authed returned long before the script's hour")
        .expect("falls through to the device flow instead of failing");
    assert!(
        started.elapsed() >= Duration::from_millis(190),
        "returned before the 200 ms shell-out deadline: {:?}",
        started.elapsed()
    );
    let prompt = prompt.expect("a device-flow prompt");
    assert_eq!(prompt.user_code, "ABCD-EFGH");
    assert_eq!(m365.runs(), 1);

    // The child is dead, not left sleeping for an hour.
    let pid = m365.pid().expect("the script recorded its pid");
    until("the hung m365 to be killed", REACT, || !is_running(pid)).await;

    // "No token this time": the next call tries m365 again.
    let again = tokio::time::timeout(REACT, graph.ensure_authed())
        .await
        .expect("second call returned")
        .expect("second call ok");
    assert!(
        again.is_some(),
        "still signing in, so the same prompt is shown"
    );
    assert_eq!(m365.runs(), 2, "the script runs again on the next call");
    let pid2 = m365.pid().expect("second pid");
    until("the second hung m365 to be killed", REACT, || {
        !is_running(pid2)
    })
    .await;
}

fn fake_jwt(exp: i64) -> String {
    use base64::Engine;
    let enc = |v: Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string());
    format!(
        "{}.{}.sig",
        enc(json!({ "alg": "none" })),
        enc(json!({ "exp": exp }))
    )
}

#[tokio::test]
async fn an_m365_that_prints_a_token_quickly_still_signs_in() {
    let _turn = SCRIPTS.lock().await;
    let server = MockServer::start().await;
    let jwt = fake_jwt((Utc::now() + ChronoDuration::hours(1)).timestamp());
    Mock::given(method("GET"))
        .and(path(PING))
        .and(header("authorization", format!("Bearer {jwt}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "ok": true })))
        .mount(&server)
        .await;
    let dir = TempDir::new().unwrap();
    let program = write_script(dir.path(), "m365-ok", &format!("printf '%s\\n' '{jwt}'"));
    let graph = m365_client(
        dir.path(),
        &program,
        Duration::from_secs(10),
        &server.uri(),
        &server.uri(),
    )
    .await;

    let prompt = graph.ensure_authed().await.expect("ensure_authed ok");
    assert!(prompt.is_none(), "a borrowed token means no sign-in prompt");
    let page: Value = graph.get_json(PING).await.expect("the token is used");
    assert_eq!(page["ok"], json!(true));
    let cached = dir.path().join("graph-token.json");
    assert!(cached.exists(), "the token is cached");
    assert_eq!(
        std::fs::metadata(&cached).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[tokio::test]
async fn a_missing_m365_program_falls_through_to_the_device_flow() {
    let server = MockServer::start().await;
    mount_device_flow(&server).await;
    let dir = TempDir::new().unwrap();
    let graph = m365_client(
        dir.path(),
        &dir.path().join("no-such-m365"),
        Duration::from_secs(10),
        &server.uri(),
        &server.uri(),
    )
    .await;
    let prompt = tokio::time::timeout(REACT, graph.ensure_authed())
        .await
        .expect("returned")
        .expect("ok");
    assert!(prompt.is_some());
}

// ═════════════════════════════════════════════════════════════════════════════
// 5. No lock is held across a slow call: one stuck fetch cannot stall another
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_stuck_mail_fetch_does_not_delay_the_calendar_on_the_shared_client() {
    let e = env(Token::Valid, |_| {}).await;
    // Mail never answers; the calendar answers at once. ONE shared client.
    e.server.set(healthy(&e.server.base, &[DELTA, FOLDER]));
    let t = timing(fast(), sup(LONG));
    let mail_rx = Mailbox::spawn(&e, t.clone());
    let mut cal_rx = Calendar::spawn(&e, t);

    let cal = wait_for(&mut cal_rx, "a fresh calendar", REACT, |s| {
        s.state() == SourceState::Fresh
    })
    .await;
    assert!(!Calendar::is_blank(&cal), "{cal:?}");
    assert!(
        mail_rx.borrow().is_none(),
        "harness check: the mail fetch is still stuck: {:?}",
        mail_rx.borrow()
    );
    assert!(e.server.count(DELTA) >= 1, "harness check");
}

#[tokio::test]
async fn an_expired_token_whose_refresh_hangs_does_not_block_other_users_of_the_client() {
    let e = env(Token::Expired, |_| {}).await;
    e.server.set(|p| match p {
        TOKEN_ENDPOINT => Behavior::Hold,
        PING => Behavior::Json(json!({ "ok": true }).to_string()),
        _ => Behavior::Status(400, json!({ "error": "unsupported" }).to_string()),
    });

    // Two callers both find the token expired and both start a refresh.
    let a = tokio::spawn({
        let g = e.graph.clone();
        async move { g.ensure_authed().await }
    });
    let b = tokio::spawn({
        let g = e.graph.clone();
        async move { g.ensure_authed().await }
    });
    // Both refreshes are in flight at the same time: the second is not queued
    // behind the first one's lock.
    until("two concurrent refresh requests", REACT, || {
        e.server.count(TOKEN_ENDPOINT) >= 2
    })
    .await;

    // ... and an unrelated read and the prompt lookup are not stuck behind them.
    let page = tokio::time::timeout(Duration::from_secs(3), e.graph.get_json::<Value>(PING))
        .await
        .expect("a plain Graph read waited behind a hung token refresh")
        .expect("read ok");
    assert_eq!(page["ok"], json!(true));
    let prompt = tokio::time::timeout(Duration::from_secs(3), e.graph.pending_prompt())
        .await
        .expect("pending_prompt waited behind a hung token refresh");
    assert!(prompt.is_none());

    a.abort();
    b.abort();
}

#[tokio::test]
async fn a_hung_m365_shell_out_does_not_block_other_users_of_the_client() {
    let _turn = SCRIPTS.lock().await;
    let server = RawServer::start().await;
    server.set(healthy(&server.base, &[]));
    let dir = TempDir::new().unwrap();
    let m365 = HangingM365::new(dir.path());
    // The shell-out deadline is 10 minutes: it is hung for the whole test.
    let graph = m365_client(dir.path(), &m365.program, LONG, &server.base, &server.base).await;

    let stuck = tokio::spawn({
        let g = graph.clone();
        async move { g.ensure_authed().await }
    });
    until("the script to start", REACT, || m365.pid().is_some()).await;

    let page = tokio::time::timeout(Duration::from_secs(3), graph.get_json::<Value>(PING))
        .await
        .expect("a plain Graph read waited behind the m365 shell-out")
        .expect("read ok");
    assert_eq!(page["ok"], json!(true));
    let prompt = tokio::time::timeout(Duration::from_secs(3), graph.pending_prompt())
        .await
        .expect("pending_prompt waited behind the m365 shell-out");
    assert!(prompt.is_none());

    // Cancelling the caller also kills the child.
    let pid = m365.pid().unwrap();
    stuck.abort();
    until("the cancelled shell-out's child to die", REACT, || {
        !is_running(pid)
    })
    .await;
}

/// What Microsoft answers once the network is back: a device code, and "still
/// waiting for the user" on every token poll.
fn device_flow_served() -> impl Fn(&str) -> Behavior + Send + Sync + 'static {
    |p| match p {
        DEVICE_ENDPOINT => Behavior::Json(
            json!({
                "device_code": "dev-code",
                "user_code": "ABCD-EFGH",
                "verification_uri": "https://microsoft.com/devicelogin",
                "expires_in": 900,
                "interval": 1
            })
            .to_string(),
        ),
        TOKEN_ENDPOINT => Behavior::Json(json!({ "error": "authorization_pending" }).to_string()),
        _ => Behavior::Status(404, "{}".to_owned()),
    }
}

/// The task was cancelled (not finished, not panicked).
async fn assert_cancelled<T>(handle: tokio::task::JoinHandle<T>) {
    match handle.await {
        Err(e) => assert!(
            e.is_cancelled(),
            "the task did not end by being aborted: {e:?}"
        ),
        Ok(_) => panic!("the task finished instead of being aborted"),
    }
}

#[tokio::test]
async fn a_hung_device_code_request_does_not_make_the_next_sign_in_caller_wait() {
    let e = env(Token::Absent, |_| {}).await;
    e.server.set(all(Behavior::Hold));

    let first = tokio::spawn({
        let g = e.graph.clone();
        async move { g.ensure_authed().await }
    });
    until("the device-code request to arrive", REACT, || {
        e.server.count(DEVICE_ENDPOINT) >= 1
    })
    .await;

    // The second caller is told without waiting for the first one's request:
    // either "sign-in is starting" or a prompt, never "signed in".
    let second = tokio::time::timeout(Duration::from_secs(3), e.graph.ensure_authed())
        .await
        .expect("a second sign-in caller waited behind a hung device-code request");
    match &second {
        Err(err) => assert!(
            format!("{err:#}").contains("sign-in is starting"),
            "unexpected sign-in failure: {err:#}"
        ),
        Ok(prompt) => assert!(
            prompt.is_some(),
            "no token exists, so it cannot be signed in"
        ),
    }
    assert_eq!(
        e.server.count(DEVICE_ENDPOINT),
        1,
        "two callers must not start two device flows (two codes)"
    );

    // The first caller goes away (deadline, watchdog abort): the network is
    // back, and a later caller gets the sign-in prompt, not the stale error.
    first.abort();
    assert_cancelled(first).await;
    e.server.set(device_flow_served());
    let third = tokio::time::timeout(REACT, e.graph.ensure_authed())
        .await
        .expect("the third caller returned")
        .expect("the third caller is not told 'sign-in is starting' for ever")
        .expect("a sign-in prompt");
    assert_eq!(third.user_code, "ABCD-EFGH");
}

#[tokio::test]
async fn sign_in_starts_normally_for_the_next_caller_after_the_first_caller_is_cancelled_mid_request(
) {
    let e = env(Token::Absent, |_| {}).await;
    e.server.set(all(Behavior::Hold));
    let first = tokio::spawn({
        let g = e.graph.clone();
        async move { g.ensure_authed().await }
    });
    until("the device-code request to arrive", REACT, || {
        e.server.count(DEVICE_ENDPOINT) >= 1
    })
    .await;
    first.abort();
    assert_cancelled(first).await;

    // Microsoft answers again.
    e.server.set(device_flow_served());
    let prompt = tokio::time::timeout(REACT, e.graph.ensure_authed())
        .await
        .expect("returned")
        .expect("a cancelled sign-in attempt must not leave 'sign-in is starting' behind")
        .expect("a sign-in prompt");
    assert_eq!(prompt.user_code, "ABCD-EFGH");

    // The flow now in flight is the one everybody shows.
    let shown = e
        .graph
        .pending_prompt()
        .await
        .expect("the prompt is pending");
    assert_eq!(shown.user_code, "ABCD-EFGH");
    let again = e
        .graph
        .ensure_authed()
        .await
        .expect("ok")
        .expect("still the same prompt");
    assert_eq!(again.user_code, "ABCD-EFGH");
    assert_eq!(
        e.server.count(DEVICE_ENDPOINT),
        2,
        "one cancelled request, one served: no third device flow"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 6. The watchdog (paused time, no real I/O)
// ═════════════════════════════════════════════════════════════════════════════

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A watchdog that checks every 5 s and calls a loop stalled after 25 s
/// (5 polls of 5 s) without an iteration.
fn watchdog(restart_gap: Duration) -> Supervision {
    Supervision {
        iteration_timeout: secs(60),
        stale_factor: 5,
        stale_min: secs(20),
        check_every: secs(5),
        restart_gap,
        success_log_every: secs(600),
    }
}
const WD_POLL: Duration = Duration::from_secs(5);

/// The fields after the message of a restart line, e.g. `fetcher="x" age_secs=30`.
fn fields_after_message(line: &str) -> Vec<String> {
    line.split("restarting")
        .nth(1)
        .unwrap_or("")
        .split_whitespace()
        .map(str::to_owned)
        .collect()
}

fn age_secs(line: &str) -> u64 {
    fields_after_message(line)
        .iter()
        .find_map(|f| f.strip_prefix("age_secs=").and_then(|n| n.parse().ok()))
        .unwrap_or_else(|| panic!("no age_secs in {line:?}"))
}

type StartTimes = Arc<Mutex<Vec<tokio::time::Instant>>>;

#[tokio::test(start_paused = true)]
async fn a_loop_that_never_beats_is_restarted_exactly_once_after_it_goes_stale() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let starts = Arc::new(AtomicUsize::new(0));
    let s = starts.clone();
    let _h = supervise("wd-never", WD_POLL, watchdog(secs(10)), move |_hb| {
        s.fetch_add(1, SeqCst);
        async { pending::<()>().await }
    });

    // Silent, but not for long enough: no restart yet (stale after 25 s).
    tokio::time::sleep(Duration::from_millis(22_500)).await;
    assert_eq!(starts.load(SeqCst), 1);
    assert!(log.restarts_of("wd-never").is_empty());

    // Past the threshold: exactly one restart, exactly one warning.
    tokio::time::sleep(secs(11)).await; // t = 33.5 s
    assert_eq!(starts.load(SeqCst), 2, "restarted once");
    let lines = log.restarts_of("wd-never");
    assert_eq!(lines.len(), 1, "one warning per restart: {lines:?}");
    let age = age_secs(&lines[0]);
    assert!((25..=35).contains(&age), "age {age}: {}", lines[0]);

    // Nothing more until the NEW loop has been silent for the whole threshold.
    tokio::time::sleep(secs(20)).await; // t = 53.5 s
    assert_eq!(starts.load(SeqCst), 2);
    assert_eq!(log.restarts_of("wd-never").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_restart_warning_carries_the_fetchers_name_and_an_age_and_nothing_else() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let _h = supervise("wd-quiet", WD_POLL, watchdog(secs(10)), |_hb| async {
        pending::<()>().await
    });
    tokio::time::sleep(secs(33)).await;
    let lines = log.restarts_of("wd-quiet");
    assert_eq!(lines.len(), 1, "{lines:?}");
    let fields = fields_after_message(&lines[0]);
    assert_eq!(fields.len(), 2, "name and age only: {fields:?}");
    assert!(
        fields.contains(&"fetcher=\"wd-quiet\"".to_owned()),
        "{fields:?}"
    );
    assert!(
        fields.iter().any(|f| f.starts_with("age_secs=")),
        "{fields:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn restarts_of_a_stuck_loop_are_never_closer_together_than_the_restart_gap() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let starts: StartTimes = Arc::default();
    let s = starts.clone();
    let _h = supervise("wd-gap", WD_POLL, watchdog(secs(100)), move |_hb| {
        s.lock().unwrap().push(tokio::time::Instant::now());
        async { pending::<()>().await }
    });
    tokio::time::sleep(secs(520)).await;

    let starts = starts.lock().unwrap().clone();
    assert!(
        starts.len() >= 4,
        "the loop keeps being restarted: {} starts",
        starts.len()
    );
    for pair in starts.windows(2) {
        assert!(
            pair[1] - pair[0] >= secs(100),
            "two starts only {:?} apart (restart_gap is 100 s)",
            pair[1] - pair[0]
        );
    }
    // One warning per restart, however long the gap.
    // (Each start but the first follows one restart, and the loop that started
    // last has not been judged stale yet.)
    assert_eq!(
        log.restarts_of("wd-gap").len(),
        starts.len() - 1,
        "one warning per restart"
    );
}

#[tokio::test(start_paused = true)]
async fn a_healthy_loop_that_beats_every_poll_is_never_restarted() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let starts = Arc::new(AtomicUsize::new(0));
    let s = starts.clone();
    let _h = supervise("wd-healthy", WD_POLL, watchdog(secs(10)), move |hb| {
        s.fetch_add(1, SeqCst);
        async move {
            loop {
                hb.beat(WD_POLL);
                tokio::time::sleep(WD_POLL).await;
            }
        }
    });
    tokio::time::sleep(secs(600)).await;
    assert_eq!(starts.load(SeqCst), 1, "never restarted");
    assert!(
        log.lines_with("wd-healthy").is_empty(),
        "and nothing logged: {}",
        log.text()
    );
}

#[tokio::test(start_paused = true)]
async fn a_loop_that_announces_a_long_pause_is_left_alone_until_the_pause_and_the_threshold_pass() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let starts = Arc::new(AtomicUsize::new(0));
    let s = starts.clone();
    // Quiet for 15 minutes on purpose (a throttled fetcher), then stuck for good.
    let _h = supervise("wd-pause", WD_POLL, watchdog(secs(10)), move |hb| {
        s.fetch_add(1, SeqCst);
        async move {
            hb.beat(secs(900));
            pending::<()>().await
        }
    });

    tokio::time::sleep(secs(900)).await;
    assert_eq!(
        starts.load(SeqCst),
        1,
        "no restart during the announced pause"
    );
    // Pause + threshold = 925 s: still not.
    tokio::time::sleep(Duration::from_millis(27_500)).await; // t = 927.5 s
    assert_eq!(
        starts.load(SeqCst),
        1,
        "no restart before pause + threshold"
    );
    assert!(log.restarts_of("wd-pause").is_empty());

    // Then it is stalled like any other loop.
    tokio::time::sleep(secs(8)).await; // t = 935.5 s
    assert_eq!(starts.load(SeqCst), 2, "restarted after pause + threshold");
    let lines = log.restarts_of("wd-pause");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        age_secs(&lines[0]) >= 925,
        "the age includes the pause: {}",
        lines[0]
    );
}

#[tokio::test(start_paused = true)]
async fn a_loop_that_panics_is_restarted_with_a_warning_that_has_no_panic_text_and_at_the_restart_gap(
) {
    let log = LogBuf::default();
    let _guard = log.capture();
    let starts: StartTimes = Arc::default();
    let s = starts.clone();
    let _h = supervise("wd-panic", WD_POLL, watchdog(secs(30)), move |_hb| {
        s.lock().unwrap().push(tokio::time::Instant::now());
        async {
            if std::hint::black_box(true) {
                panic!("secret-subject-line-from-a-mail");
            }
        }
    });
    tokio::time::sleep(secs(105)).await;

    let starts = starts.lock().unwrap().clone();
    assert!(starts.len() >= 3, "restarted after each panic: {starts:?}");
    for pair in starts.windows(2) {
        assert!(
            pair[1] - pair[0] >= secs(30),
            "restarted only {:?} after the previous start",
            pair[1] - pair[0]
        );
    }
    let lines = log.lines_with("fetcher=\"wd-panic\"");
    assert_eq!(
        lines.len(),
        starts.len(),
        "one warning per panic: {lines:?}"
    );
    assert!(
        !log.text().contains("secret-subject-line"),
        "the panic payload must not be logged: {}",
        log.text()
    );
}

#[tokio::test(start_paused = true)]
async fn a_loop_that_returns_is_restarted_with_one_warning_each_time() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let starts: StartTimes = Arc::default();
    let s = starts.clone();
    let _h = supervise("wd-return", WD_POLL, watchdog(secs(30)), move |_hb| {
        s.lock().unwrap().push(tokio::time::Instant::now());
        async {}
    });
    tokio::time::sleep(secs(105)).await;

    let starts = starts.lock().unwrap().clone();
    assert!(starts.len() >= 3, "{starts:?}");
    for pair in starts.windows(2) {
        assert!(pair[1] - pair[0] >= secs(30), "{:?}", pair[1] - pair[0]);
    }
    assert_eq!(log.lines_with("fetcher=\"wd-return\"").len(), starts.len());
}

#[tokio::test(start_paused = true)]
async fn aborting_the_supervisor_handle_stops_the_loop_and_any_restart() {
    let ticks = Arc::new(AtomicUsize::new(0));
    let starts = Arc::new(AtomicUsize::new(0));
    let (t, s) = (ticks.clone(), starts.clone());
    let handle = supervise("wd-abort", WD_POLL, watchdog(secs(10)), move |hb| {
        s.fetch_add(1, SeqCst);
        let t = t.clone();
        async move {
            loop {
                hb.beat(secs(1));
                t.fetch_add(1, SeqCst);
                tokio::time::sleep(secs(1)).await;
            }
        }
    });
    tokio::time::sleep(Duration::from_millis(5_500)).await;
    assert!(ticks.load(SeqCst) >= 5, "the loop was running");

    handle.abort();
    assert!(handle.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_millis(100)).await;
    let frozen = ticks.load(SeqCst);
    tokio::time::sleep(secs(300)).await;
    assert_eq!(ticks.load(SeqCst), frozen, "the loop kept running");
    assert_eq!(starts.load(SeqCst), 1, "and was never started again");
}

#[tokio::test(start_paused = true)]
async fn an_iteration_that_makes_no_progress_ends_at_the_deadline() {
    let progress = AtomicU64::new(0);
    let started = tokio::time::Instant::now();
    // The outer timeout (virtual time) turns "never ends" into a failure, not a hang.
    let out = tokio::time::timeout(
        secs(300),
        within_deadline(secs(60), &progress, pending::<()>()),
    )
    .await
    .expect("the iteration deadline never fired");
    assert_eq!(out, Err(DeadlineExceeded));
    let took = started.elapsed();
    assert!(took >= secs(60) && took < secs(61), "{took:?}");
}

#[tokio::test(start_paused = true)]
async fn a_long_multi_page_iteration_keeps_going_while_pages_keep_arriving() {
    let progress = AtomicU64::new(0);
    // Ten pages, 30 s apart: far longer than the 60 s deadline in total, but it
    // never goes 60 s without a page.
    let pages = async {
        for _ in 0..10 {
            tokio::time::sleep(secs(30)).await;
            progress.fetch_add(1, SeqCst);
        }
        "all pages"
    };
    let out = within_deadline(secs(60), &progress, pages).await;
    assert_eq!(out, Ok("all pages"));
}

// ═════════════════════════════════════════════════════════════════════════════
// 7. Wi-Fi off, Wi-Fi on: real sources keep polling and recover by themselves
// ═════════════════════════════════════════════════════════════════════════════

async fn polling_continues_through_an_outage_and_the_pane_recovers_without_a_restart<X: Subject>(
    good_first: bool,
) {
    let log = LogBuf::default();
    let _guard = log.capture();
    let e = env(Token::Valid, |_| {}).await;
    let base = e.server.base.clone();
    let mut rx = X::spawn(&e, timing(fast(), sup(Duration::from_millis(200))));
    let mut fp = None;
    if good_first {
        e.server.set(healthy(&base, &[]));
        let good = wait_for(&mut rx, "a fresh first snapshot", WAIT, |s| {
            s.state() == SourceState::Fresh
        })
        .await;
        fp = Some(X::fingerprint(&good));
    }

    // Wi-Fi off: nothing is ever answered.
    e.server.set(all(Behavior::Hold));
    let mark = e.server.total();
    let down = wait_for(&mut rx, "a failed snapshot", REACT, |s| !is_healthy(s)).await;
    let expected = if good_first {
        SourceState::Stale
    } else {
        SourceState::Error
    };
    assert_eq!(down.state(), expected, "{down:?}");
    until("polling to go on during the outage", REACT, || {
        e.server.total() >= mark + 3
    })
    .await;

    // Wi-Fi on: the pane returns to Fresh by itself.
    e.server.set(healthy(&base, &[]));
    let back = wait_for(&mut rx, "recovery", WAIT, |s| {
        s.state() == SourceState::Fresh
    })
    .await;
    assert!(back.error().is_none() && !back.is_stale(), "{back:?}");
    assert!(!X::is_blank(&back));
    if let Some(fp) = fp {
        assert_eq!(X::fingerprint(&back), fp);
    }

    // It was the deadline that kept it alive: the loop was never restarted.
    assert!(
        !log.lines_with("exceeded its deadline").is_empty(),
        "harness check: the iteration deadline fired"
    );
    assert!(
        log.lines_with("restarting").is_empty(),
        "nothing needed restarting: {}",
        log.text()
    );
}
both!(
    mailbox_keeps_polling_through_an_outage_that_starts_with_data_and_recovers,
    calendar_keeps_polling_through_an_outage_that_starts_with_data_and_recovers,
    polling_continues_through_an_outage_and_the_pane_recovers_without_a_restart,
    true
);
both!(
    mailbox_keeps_polling_through_an_outage_from_the_start_and_recovers,
    calendar_keeps_polling_through_an_outage_from_the_start_and_recovers,
    polling_continues_through_an_outage_and_the_pane_recovers_without_a_restart,
    false
);

async fn the_watchdog_restarts_a_loop_stuck_beyond_its_deadlines_and_the_source_recovers<
    X: Subject,
>() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(all(Behavior::Hold));
    // No iteration deadline in the way (10 minutes): only the watchdog can help.
    let mut rx = X::spawn(&e, timing(fast(), quick_watchdog(false)));

    until("two watchdog restarts", WAIT, || {
        log.restarts_of(X::NAME).len() >= 2
    })
    .await;
    assert!(
        rx.borrow().is_none(),
        "harness check: the stuck loop never completed an iteration"
    );
    for line in log.restarts_of(X::NAME) {
        let fields = fields_after_message(&line);
        assert_eq!(fields.len(), 2, "name and age only: {line}");
    }

    e.server.set(healthy(&e.server.base, &[]));
    wait_for(&mut rx, "recovery", WAIT, |s| {
        s.state() == SourceState::Fresh
    })
    .await;

    // A healthy loop is not restarted any more.
    let restarts = log.restarts_of(X::NAME).len();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(log.restarts_of(X::NAME).len(), restarts);
}
both!(
    mailbox_watchdog_restarts_a_loop_stuck_beyond_its_deadlines_and_it_recovers,
    calendar_watchdog_restarts_a_loop_stuck_beyond_its_deadlines_and_it_recovers,
    the_watchdog_restarts_a_loop_stuck_beyond_its_deadlines_and_the_source_recovers
);

#[tokio::test]
async fn a_restarted_mailbox_loop_does_a_full_sync_from_scratch() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(healthy(&e.server.base, &[]));
    let mut rx = Mailbox::spawn(&e, timing(fast(), quick_watchdog(false)));
    wait_for(&mut rx, "a fresh first snapshot", WAIT, |s| {
        s.state() == SourceState::Fresh
    })
    .await;
    // Harness check: later polls use the delta link from the first answer.
    until("a delta-token poll", REACT, || {
        e.server
            .requests()
            .iter()
            .any(|r| r.target.contains("$deltatoken"))
    })
    .await;

    e.server.set(all(Behavior::Hold));
    let mark = e.server.total();
    until("a watchdog restart", WAIT, || {
        !log.restarts_of("mailbox").is_empty()
    })
    .await;
    // The new loop starts over from the initial delta query, not the old token.
    until("the restarted loop's first request", WAIT, || {
        e.server.requests()[mark..]
            .iter()
            .any(|r| r.path() == DELTA && r.target.contains("$top=25"))
    })
    .await;
}

// ═════════════════════════════════════════════════════════════════════════════
// 8. Logging: successes are rare, failures never carry content
// ═════════════════════════════════════════════════════════════════════════════

async fn many_fast_successes_log_once_per_interval<X: Subject>() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(healthy(&e.server.base, &[]));
    let supervision = Supervision {
        success_log_every: secs(600),
        ..sup(LONG)
    };
    let mut rx = X::spawn(&e, timing(Duration::from_millis(20), supervision));
    wait_for(&mut rx, "a fresh snapshot", WAIT, |s| {
        s.state() == SourceState::Fresh
    })
    .await;
    until("fifteen fetches", WAIT, || e.server.count(X::MAIN) >= 15).await;

    let tag = format!("fetcher=\"{}\"", X::NAME);
    let infos: Vec<String> = log
        .lines_with(&tag)
        .into_iter()
        .filter(|l| l.contains("INFO"))
        .collect();
    assert_eq!(
        infos.len(),
        1,
        "one success line for 15 fetches within 10 minutes: {infos:?}"
    );
}
both!(
    mailbox_logs_a_successful_fetch_at_most_once_per_interval,
    calendar_logs_a_successful_fetch_at_most_once_per_interval,
    many_fast_successes_log_once_per_interval
);

async fn with_a_zero_interval_every_success_logs<X: Subject>() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(healthy(&e.server.base, &[]));
    let supervision = Supervision {
        success_log_every: Duration::ZERO,
        ..sup(LONG)
    };
    let mut rx = X::spawn(&e, timing(Duration::from_millis(20), supervision));
    wait_for(&mut rx, "a fresh snapshot", WAIT, |s| {
        s.state() == SourceState::Fresh
    })
    .await;
    until("fifteen fetches", WAIT, || e.server.count(X::MAIN) >= 15).await;

    let tag = format!("fetcher=\"{}\"", X::NAME);
    let infos = log
        .lines_with(&tag)
        .into_iter()
        .filter(|l| l.contains("INFO"))
        .count();
    assert!(
        infos >= 10,
        "every success logs when the interval is zero: {infos} lines for 15 fetches"
    );
}
both!(
    mailbox_logs_every_success_when_the_interval_is_zero,
    calendar_logs_every_success_when_the_interval_is_zero,
    with_a_zero_interval_every_success_logs
);

const MARKER: &str = "DISTINCTIVE-SECRET-BODY-MARKER";

fn failing_with_content() -> impl Fn(&str) -> Behavior + Send + Sync + 'static {
    |_| {
        Behavior::Status(
            500,
            json!({ "error": {
                "code": "InternalServerError",
                "message": format!("{MARKER} subject: Quarterly Secret Subject from alice@secret.example"),
            } })
            .to_string(),
        )
    }
}

async fn a_failed_fetch_never_puts_response_content_in_the_snapshot_error<X: Subject>() {
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(failing_with_content());
    let mut rx = X::spawn(&e, timing(fast(), sup(LONG)));
    let snap = wait_for(&mut rx, "a failed snapshot", REACT, |s| {
        s.state() != SourceState::Loading
    })
    .await;
    assert_eq!(snap.state(), SourceState::Error, "{snap:?}");
    let json = serde_json::to_string(&snap).unwrap();
    for secret in [MARKER, "Quarterly Secret Subject", "alice@secret.example"] {
        assert!(!json.contains(secret), "snapshot leaks {secret:?}: {json}");
    }
    assert_plain_reason(snap.error().unwrap());
}
both!(
    mailbox_error_snapshot_never_carries_the_response_body,
    calendar_error_snapshot_never_carries_the_response_body,
    a_failed_fetch_never_puts_response_content_in_the_snapshot_error
);

async fn a_failed_fetch_never_puts_response_content_or_error_text_in_the_log<X: Subject>() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(failing_with_content());
    let mut rx = X::spawn(&e, timing(fast(), sup(LONG)));
    wait_for(&mut rx, "a failed snapshot", REACT, |s| {
        s.state() != SourceState::Loading
    })
    .await;
    until("three failed polls", REACT, || e.server.count(X::MAIN) >= 3).await;

    let text = log.text();
    assert!(
        text.contains("WARN"),
        "harness check: failures are logged as warnings: {text}"
    );
    for secret in [
        MARKER,
        "Quarterly Secret Subject",
        "alice@secret.example",
        OLD_AT,
        REFRESH_TOKEN,
    ] {
        assert!(
            !text.contains(secret),
            "the log leaks {secret:?} from the failed response:\n{text}"
        );
    }
}
both!(
    mailbox_failure_log_never_carries_response_content,
    calendar_failure_log_never_carries_response_content,
    a_failed_fetch_never_puts_response_content_or_error_text_in_the_log
);

// ═════════════════════════════════════════════════════════════════════════════
// 9. Token file: concurrent writers through the real client
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sign_ins_through_m365_never_fail_with_a_renaming_error() {
    let _turn = SCRIPTS.lock().await;
    let dir = TempDir::new().unwrap();
    // Expires in 30 s: inside the client's 60 s skew, so every call is "expired",
    // runs m365 and writes the token file again.
    let jwt = fake_jwt((Utc::now() + ChronoDuration::seconds(30)).timestamp());
    let program = write_script(dir.path(), "m365-ok", &format!("printf '%s\\n' '{jwt}'"));
    let unused = "http://127.0.0.1:9";
    // Two clients (the Fred sources share one in production; two make the
    // writes race for sure) on the SAME cache file, two tasks each.
    let clients = [
        m365_client(
            dir.path(),
            &program,
            Duration::from_secs(10),
            unused,
            unused,
        )
        .await,
        m365_client(
            dir.path(),
            &program,
            Duration::from_secs(10),
            unused,
            unused,
        )
        .await,
    ];
    let mut tasks = Vec::new();
    for g in clients.iter().flat_map(|g| [g.clone(), g.clone()]) {
        tasks.push(tokio::spawn(async move {
            let mut failures = Vec::new();
            for _ in 0..15 {
                if let Err(e) = g.ensure_authed().await {
                    failures.push(format!("{e:#}"));
                }
            }
            failures
        }));
    }
    let mut failures = Vec::new();
    for t in tasks {
        failures.extend(t.await.unwrap());
    }
    assert!(
        failures.is_empty(),
        "ensure_authed failed under concurrent token writes: {failures:?}"
    );

    let cache = dir.path().join("graph-token.json");
    let parsed: Value = serde_json::from_str(&std::fs::read_to_string(&cache).unwrap())
        .expect("the token file is whole");
    assert!(parsed["access_token"].is_string());
    let leftovers: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// 10. `fred_refresh::request()` wakes the sources, also after a restart
// ═════════════════════════════════════════════════════════════════════════════

/// `fred_refresh` keeps the state directory in process-wide state; tests in this
/// binary that use it take turns.
static FRED_REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn a_refresh_request_fetches_now_although_the_poll_is_an_hour<X: Subject>() {
    let _turn = FRED_REFRESH.lock().await;
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(healthy(&e.server.base, &[]));
    let mut rx = X::spawn(&e, timing(an_hour(), sup(LONG)));
    wait_for(&mut rx, "a fresh first snapshot", WAIT, |s| {
        s.state() == SourceState::Fresh
    })
    .await;
    // Harness check: with an hour's poll nothing else fetches.
    tokio::time::sleep(Duration::from_millis(800)).await;
    let before = e.server.count(X::MAIN);
    assert_eq!(before, 1, "an hour's poll must not fetch again by itself");

    nostromo::data::fred_refresh::install(e.config.fred_state_dir());
    assert!(nostromo::data::fred_refresh::request());

    // The dirty-file watcher polls every 500 ms.
    until(
        "a fetch right after the request",
        Duration::from_secs(4),
        || e.server.count(X::MAIN) > before,
    )
    .await;
}
both!(
    mailbox_fetches_right_after_a_refresh_request,
    calendar_fetches_right_after_a_refresh_request,
    a_refresh_request_fetches_now_although_the_poll_is_an_hour
);

async fn a_source_restarted_by_the_watchdog_still_honours_a_refresh_request<X: Subject>() {
    let _turn = FRED_REFRESH.lock().await;
    let log = LogBuf::default();
    let _guard = log.capture();
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(all(Behavior::Hold));
    // An hour's poll, but a loop silent for 1 s is stalled.
    let mut rx = X::spawn(&e, timing(an_hour(), quick_watchdog(true)));
    until("a watchdog restart", WAIT, || {
        !log.restarts_of(X::NAME).is_empty()
    })
    .await;

    // The network is back: the restarted loop completes an iteration, then
    // sleeps for an hour.
    e.server.set(healthy(&e.server.base, &[]));
    wait_for(&mut rx, "recovery", WAIT, |s| {
        s.state() == SourceState::Fresh
    })
    .await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let before = e.server.count(X::MAIN);

    nostromo::data::fred_refresh::install(e.config.fred_state_dir());
    assert!(nostromo::data::fred_refresh::request());
    until(
        "a fetch right after the request, from the restarted loop",
        Duration::from_secs(4),
        || e.server.count(X::MAIN) > before,
    )
    .await;
}
both!(
    mailbox_restarted_by_the_watchdog_still_honours_a_refresh_request,
    calendar_restarted_by_the_watchdog_still_honours_a_refresh_request,
    a_source_restarted_by_the_watchdog_still_honours_a_refresh_request
);

// ═════════════════════════════════════════════════════════════════════════════
// 11. Follow-ups: sign-in recovers after a cut-short attempt, the watchdog
//     counts progress, each source has its own progress, connect timeout,
//     Retry debounce
// ═════════════════════════════════════════════════════════════════════════════

// ── 11a. A sign-in attempt cut short by a deadline never blocks the next one ──

async fn a_sign_in_cut_short_by_the_iteration_deadline_does_not_block_the_next_attempt<
    X: Subject,
>() {
    let e = env(Token::Absent, |_| {}).await;
    // Microsoft's device-code endpoint accepts the request and never answers.
    e.server.set(all(Behavior::Hold));
    let mut rx = X::spawn(&e, timing(fast(), sup(Duration::from_millis(300))));

    let first = wait_for(&mut rx, "the first iteration to time out", REACT, |s| {
        s.state() != SourceState::Loading
    })
    .await;
    assert_eq!(first.state(), SourceState::Error, "{first:?}");
    assert!(first.error().unwrap().contains(X::TIMED_OUT), "{first:?}");
    assert!(
        e.server.count(DEVICE_ENDPOINT) >= 1,
        "harness check: the device-code request was the one that hung"
    );

    // The network is back.
    e.server.set(device_flow_served());
    let snap = wait_for(
        &mut rx,
        "the sign-in prompt (not stuck on 'sign-in is starting')",
        WAIT,
        |s| s.state() == SourceState::Unauthenticated,
    )
    .await;
    assert_eq!(snap.prompt_code(), Some("ABCD-EFGH"), "{snap:?}");
}
both!(
    mailbox_shows_the_sign_in_prompt_after_an_iteration_deadline_cut_the_first_attempt_short,
    calendar_shows_the_sign_in_prompt_after_an_iteration_deadline_cut_the_first_attempt_short,
    a_sign_in_cut_short_by_the_iteration_deadline_does_not_block_the_next_attempt
);

async fn a_sign_in_cut_short_by_a_watchdog_abort_does_not_block_the_next_attempt<X: Subject>() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let e = env(Token::Absent, |_| {}).await;
    e.server.set(all(Behavior::Hold));
    // No iteration deadline in the way (10 minutes): only the watchdog can end
    // the hung device-code request.
    let mut rx = X::spawn(&e, timing(fast(), quick_watchdog(false)));

    until("a watchdog restart", WAIT, || {
        !log.restarts_of(X::NAME).is_empty()
    })
    .await;
    assert!(
        e.server.count(DEVICE_ENDPOINT) >= 1,
        "harness check: the device-code request was the one that hung"
    );
    assert!(
        rx.borrow().is_none(),
        "harness check: no iteration ever completed"
    );

    // The network is back.
    e.server.set(device_flow_served());
    let snap = wait_for(
        &mut rx,
        "the sign-in prompt (not stuck on 'sign-in is starting')",
        WAIT,
        |s| s.state() == SourceState::Unauthenticated,
    )
    .await;
    assert_eq!(snap.prompt_code(), Some("ABCD-EFGH"), "{snap:?}");
}
both!(
    mailbox_shows_the_sign_in_prompt_after_a_watchdog_abort_cut_the_first_attempt_short,
    calendar_shows_the_sign_in_prompt_after_a_watchdog_abort_cut_the_first_attempt_short,
    a_sign_in_cut_short_by_a_watchdog_abort_does_not_block_the_next_attempt
);

// ── 11b. The watchdog counts Graph progress as liveness (paused time) ─────────

/// Like `watchdog`, but a stall needs a full minute of silence.
fn progress_watchdog() -> Supervision {
    Supervision {
        iteration_timeout: secs(60),
        stale_factor: 5,
        stale_min: secs(60),
        check_every: secs(5),
        restart_gap: secs(10),
        success_log_every: secs(600),
    }
}

#[tokio::test(start_paused = true)]
async fn a_loop_that_never_beats_but_keeps_getting_graph_pages_is_never_restarted() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let starts = Arc::new(AtomicUsize::new(0));
    let progress = Arc::new(AtomicU64::new(0));
    let (s, p) = (starts.clone(), progress.clone());
    // A long first sync: a page every 20 s, and no iteration completes.
    let _h = supervise_with_progress(
        "wd-pages",
        WD_POLL,
        progress_watchdog(),
        progress.clone(),
        move |_hb| {
            s.fetch_add(1, SeqCst);
            let p = p.clone();
            async move {
                loop {
                    p.fetch_add(1, SeqCst);
                    tokio::time::sleep(secs(20)).await;
                }
            }
        },
    );
    tokio::time::sleep(secs(600)).await;
    assert_eq!(starts.load(SeqCst), 1, "never restarted");
    assert!(
        log.lines_with("wd-pages").is_empty(),
        "and nothing logged: {}",
        log.text()
    );
}

#[tokio::test(start_paused = true)]
async fn a_loop_with_no_beats_and_no_progress_is_restarted_exactly_once_after_the_stall_threshold()
{
    let log = LogBuf::default();
    let _guard = log.capture();
    let starts = Arc::new(AtomicUsize::new(0));
    let progress = Arc::new(AtomicU64::new(0));
    let s = starts.clone();
    let _h = supervise_with_progress(
        "wd-nothing",
        WD_POLL,
        progress_watchdog(),
        progress.clone(),
        move |_hb| {
            s.fetch_add(1, SeqCst);
            async { pending::<()>().await }
        },
    );

    // Silent, but not for a whole minute yet.
    tokio::time::sleep(secs(55)).await;
    assert_eq!(starts.load(SeqCst), 1);
    assert!(log.restarts_of("wd-nothing").is_empty());

    // Past the threshold, and before the NEW loop can be judged stalled (t = 125 s).
    tokio::time::sleep(secs(45)).await; // t = 100 s
    assert_eq!(starts.load(SeqCst), 2, "restarted once");
    let lines = log.restarts_of("wd-nothing");
    assert_eq!(lines.len(), 1, "one warning per restart: {lines:?}");
    let age = age_secs(&lines[0]);
    assert!((60..=70).contains(&age), "age {age}: {}", lines[0]);
}

#[tokio::test(start_paused = true)]
async fn a_loop_whose_graph_pages_stop_arriving_is_restarted_a_threshold_after_the_last_one() {
    let log = LogBuf::default();
    let _guard = log.capture();
    let starts = Arc::new(AtomicUsize::new(0));
    let progress = Arc::new(AtomicU64::new(0));
    let (s, p) = (starts.clone(), progress.clone());
    // First run: five pages, 20 s apart (the last at t = 80 s), then stuck.
    // Later runs: stuck at once.
    let _h = supervise_with_progress(
        "wd-pages-stop",
        WD_POLL,
        progress_watchdog(),
        progress.clone(),
        move |_hb| {
            let run = s.fetch_add(1, SeqCst);
            let p = p.clone();
            async move {
                if run == 0 {
                    for _ in 0..5 {
                        p.fetch_add(1, SeqCst);
                        tokio::time::sleep(secs(20)).await;
                    }
                }
                pending::<()>().await
            }
        },
    );

    // 120 s: far past the 60 s threshold counted from the START, but the pages
    // kept coming until t = 80 s.
    tokio::time::sleep(secs(120)).await;
    assert_eq!(starts.load(SeqCst), 1, "pages were arriving until t = 80 s");
    assert!(log.restarts_of("wd-pages-stop").is_empty());

    // 60 s after the last page (t = 140 s, found at the next check): restarted.
    tokio::time::sleep(secs(50)).await; // t = 170 s
    assert_eq!(starts.load(SeqCst), 2, "restarted after the pages stopped");
    assert_eq!(log.restarts_of("wd-pages-stop").len(), 1);
}

// ── 11c. Each source's deadline and watchdog see only its own Graph pages ─────

#[tokio::test]
async fn own_progress_handles_count_only_their_own_graph_pages() {
    let e = env(Token::Valid, |_| {}).await;
    e.server.set(healthy(&e.server.base, &[]));
    let a = e.graph.with_own_progress();
    let b = e.graph.with_own_progress();
    let (pa, pb, base) = (a.progress(), b.progress(), e.graph.progress());
    let (a0, b0, base0) = (pa.load(SeqCst), pb.load(SeqCst), base.load(SeqCst));

    let page: Value = a.get_json(PING).await.expect("a read through handle a");
    assert_eq!(page["ok"], json!(true));
    let a1 = pa.load(SeqCst);
    assert!(a1 > a0, "a's own counter moved");
    assert_eq!(pb.load(SeqCst), b0, "b's counter did not move");
    assert_eq!(
        base.load(SeqCst),
        base0,
        "the base client's counter did not move"
    );

    let _: Value = b.get_json(PING).await.expect("a read through handle b");
    assert!(pb.load(SeqCst) > b0, "b's own counter moved");
    assert_eq!(pa.load(SeqCst), a1, "a's counter did not move again");
}

#[tokio::test]
async fn own_progress_handles_still_share_one_sign_in() {
    let e = env(Token::Absent, |_| {}).await;
    e.server.set(device_flow_served());
    let mail = e.graph.with_own_progress();
    let calendar = e.graph.with_own_progress();

    let prompt = mail
        .ensure_authed()
        .await
        .expect("ok")
        .expect("a sign-in prompt");
    assert_eq!(prompt.user_code, "ABCD-EFGH");

    // The other source shows the same code instead of starting its own flow.
    let shown = calendar
        .ensure_authed()
        .await
        .expect("ok")
        .expect("the same sign-in prompt");
    assert_eq!(shown.user_code, "ABCD-EFGH");
    assert_eq!(
        e.graph.pending_prompt().await.map(|p| p.user_code),
        Some("ABCD-EFGH".to_owned())
    );
    assert_eq!(
        e.server.count(DEVICE_ENDPOINT),
        1,
        "two sources, one device flow (one code)"
    );
}

#[tokio::test]
async fn a_healthy_mailbox_does_not_extend_the_calendars_iteration_deadline_on_a_shared_client() {
    let e = env(Token::Valid, |_| {}).await;
    // Mail answers at once, over and over; the calendar's request is never answered.
    e.server.set(healthy(&e.server.base, &[CALENDAR_VIEW]));
    let t = timing(fast(), sup(Duration::from_millis(300)));
    let mut mail_rx = Mailbox::spawn(&e, t.clone());
    let mut cal_rx = Calendar::spawn(&e, t);

    // The mail Graph pages keep arriving on the same client, yet the calendar
    // still gives up at its own deadline.
    let cal = wait_for(
        &mut cal_rx,
        "the calendar to time out (mail progress must not keep it alive)",
        REACT,
        |s| s.state() != SourceState::Loading,
    )
    .await;
    assert_eq!(cal.state(), SourceState::Error, "{cal:?}");
    let reason = cal.error().expect("a reason");
    assert!(reason.contains(Calendar::TIMED_OUT), "{reason}");
    assert_plain_reason(reason);

    // Harness check: mail really was polling, and healthy, all along.
    wait_for(&mut mail_rx, "a fresh mailbox", REACT, |s| {
        s.state() == SourceState::Fresh
    })
    .await;
    assert!(
        e.server.count(DELTA) >= 2,
        "harness check: mail polled while the calendar waited"
    );
}

// ── 11d. The connect timeout ends a handshake that never completes ────────────

#[cfg(target_os = "linux")]
fn has_reqwest_connect_failure(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<reqwest::Error>()
            .is_some_and(|r| r.is_timeout() || r.is_connect())
    })
}

/// Linux only: a listener whose accept queue is full drops further SYNs, so a
/// client's connect just hangs. macOS answers differently (and not always the
/// same way), which would make this test flaky there.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_connection_that_never_completes_fails_at_the_connect_timeout_not_the_request_timeout() {
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let listener = socket.listen(1).unwrap();
    let addr = listener.local_addr().unwrap();

    // Fill the accept queue with connections nobody accepts, until one more
    // connect hangs.
    let mut queued = Vec::new();
    let mut full = false;
    for _ in 0..16 {
        match tokio::time::timeout(Duration::from_millis(500), TcpStream::connect(addr)).await {
            Ok(Ok(s)) => queued.push(s),
            Ok(Err(e)) => panic!("harness: the connect was refused: {e}"),
            Err(_) => {
                full = true;
                break;
            }
        }
    }
    assert!(full, "harness: could not fill the accept queue");

    let base = format!("http://{addr}");
    let e = env(Token::Valid, |o| {
        o.graph_base = base;
        o.connect_timeout = Duration::from_millis(200);
        o.request_timeout = Duration::from_secs(30);
    })
    .await;

    let started = Instant::now();
    let err = tokio::time::timeout(REACT, e.graph.get_json::<Value>(PING))
        .await
        .expect("the connect attempt was not cut short by the 200 ms connect timeout")
        .expect_err("a handshake that never completes is an error");
    assert!(
        started.elapsed() >= Duration::from_millis(190),
        "failed before the 200 ms connect timeout: {:?}",
        started.elapsed()
    );
    assert!(
        has_reqwest_connect_failure(&err),
        "not a connect timeout: {err:#}"
    );
    let reason = failure_reason("Mail fetch failed", &err);
    assert!(
        reason.contains("could not reach Microsoft Graph"),
        "{reason}"
    );
    assert_plain_reason(&reason);
    drop(queued);
}

// ── 11e. Retry debounce ───────────────────────────────────────────────────────

#[test]
fn the_retry_debounce_window_is_two_seconds() {
    assert_eq!(REQUEST_DEBOUNCE, secs(2));
}

#[test]
fn ten_retry_requests_spread_over_two_seconds_let_at_most_two_through() {
    let mut d = Debounce::new(REQUEST_DEBOUNCE);
    let t0 = Instant::now();
    let mut accepted = Vec::new();
    for i in 0..10u64 {
        let at = t0 + Duration::from_millis(i * 2000 / 9);
        if d.allow("calendar", at) {
            accepted.push(i);
        }
    }
    assert_eq!(accepted.first(), Some(&0), "the first request goes through");
    assert!(
        accepted.len() <= 2,
        "a burst over two seconds is dropped, got {accepted:?}"
    );
}

#[test]
fn a_retry_request_is_dropped_inside_the_window_and_accepted_two_seconds_after_the_last_accepted_one(
) {
    let mut d = Debounce::new(REQUEST_DEBOUNCE);
    let t0 = Instant::now();
    assert!(d.allow("mailbox", t0));
    assert!(!d.allow("mailbox", t0 + Duration::from_millis(1999)));
    assert!(
        d.allow("mailbox", t0 + secs(2)),
        "two seconds after the last accepted request"
    );
}

#[test]
fn dropped_retry_requests_do_not_push_the_window_out() {
    let mut d = Debounce::new(REQUEST_DEBOUNCE);
    let t0 = Instant::now();
    // A request every 500 ms for ten seconds: the window counts from the last
    // ACCEPTED one, so one in every four (0, 2, 4, 6, 8 and 10 s) goes through.
    let accepted: Vec<u64> = (0..=20u64)
        .filter(|i| d.allow("calendar", t0 + Duration::from_millis(i * 500)))
        .map(|i| i * 500)
        .collect();
    assert_eq!(accepted, vec![0, 2000, 4000, 6000, 8000, 10000]);
}

#[test]
fn retry_requests_for_different_sources_are_debounced_independently() {
    let mut d = Debounce::new(REQUEST_DEBOUNCE);
    let t0 = Instant::now();
    assert!(d.allow("calendar", t0));
    assert!(
        d.allow("mailbox", t0 + Duration::from_millis(10)),
        "the mailbox is not held back by the calendar's request"
    );
    assert!(!d.allow("calendar", t0 + Duration::from_millis(500)));
    assert!(!d.allow("mailbox", t0 + Duration::from_millis(510)));
    assert!(d.allow("calendar", t0 + secs(2)));
    assert!(
        !d.allow("mailbox", t0 + Duration::from_millis(2005)),
        "the mailbox's window runs from its own accepted request"
    );
    assert!(d.allow("mailbox", t0 + Duration::from_millis(2010)));
}
