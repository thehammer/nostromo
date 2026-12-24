//! A satellite's uplink always finds its way back, and a primary says when a
//! connection of its ended.
//!
//! The bug: the primary closed a satellite's uplink while the Mac slept, and the
//! satellite never dialled again. It was parked in an await with no deadline on
//! a socket whose peer was gone. The behaviour these tests hold, from outside
//! the daemon:
//!
//! * (a) a primary that closes the socket mid-stream is redialled within the
//!   backoff (a hand-written primary, and a real one that closes for a level
//!   change);
//! * (b) a primary that goes quiet after its `Welcome` (never reads again, never
//!   answers the close) is dropped for silence and redialled;
//!   a quiet session whose primary keeps pinging is *not* dropped;
//!   a peer that stopped reading while the satellite writes does not hold the
//!   satellite in that write for ever;
//! * (c) frames the satellite published into a connection that died, and ones it
//!   broadcast while it was down, are replayed after the redial, and publishing
//!   works again;
//! * (d) a dial that accepts TCP but never answers the upgrade, and one that
//!   never sends the `Welcome`, time out, say so in the log and are retried;
//! * (e) the watchdog redials a satellite whose own deadlines are an hour
//!   away, both for a first dial and for one that follows a session that ended;
//! * (g) the primary logs one INFO line when a satellite's or a device's
//!   connection ends, with the reason (and nothing else about its end).
//!
//! The wall-clock jumps (f) need a clock a test can move, so they, and the
//! rest of the watchdog's behaviour, are unit tests in `src/ipc/uplink.rs`.
//!
//! Every wait here has its own deadline: a satellite that never redials fails
//! its test, it does not hang the suite. The satellites run with short
//! `UplinkTimings` (real time, a few seconds a test); the backoff is the
//! daemon's own (1 s for the first retry, 2 s for the second).

#![allow(clippy::result_large_err)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use nostromo::config::{SatelliteSetup, UplinkConfig};
use nostromo::ipc::decisions::DecisionRegistry;
use nostromo::ipc::devices::{DeviceKind, Egress, SatelliteAdmin};
use nostromo::ipc::peer_verify::testing::FakePeerVerifier;
use nostromo::ipc::protocol::{ServerMsg, Topic, PROTOCOL_VERSION};
use nostromo::ipc::server::Server;
use nostromo::ipc::uplink::UplinkTimings;
use nostromo::ipc::ws::WsLimits;
use nostromo::ipc::SessionManager;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::{JoinHandle, JoinSet};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// Short deadlines, real time. `idle` is a second: the fake primary pings every
/// 100 ms, so a live session is never idle for anything near it.
fn quick() -> UplinkTimings {
    UplinkTimings {
        connect: ms(300),
        welcome: ms(300),
        send: ms(300),
        close: ms(200),
        idle: ms(1000),
        guard_tick: ms(100),
        ..UplinkTimings::default()
    }
}

// ── a satellite ───────────────────────────────────────────────────────────────

struct Sat {
    server: Server,
    _tmp: TempDir,
}

fn start_sat(url: String, token: &str, name: &str, timings: UplinkTimings) -> Sat {
    let tmp = TempDir::new().unwrap();
    let socket: PathBuf = tmp.path().join("sat.sock");
    let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        tmp.path().join("ids.json"),
    )));
    let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
    let perri = tmp.path().join("perri");
    let server = Server::bind(
        &socket,
        Arc::clone(&session_mgr),
        perri.clone(),
        Arc::clone(&decisions),
        Arc::new(FakePeerVerifier::always_app()),
        false,
        nostromo::terminal::TerminalManager::in_memory(),
    )
    .expect("bind the satellite's socket");
    let token_path = tmp.path().join("uplink-token");
    nostromo::uplink_cli::write_token(&token_path, token).unwrap();
    server.bind_uplink_with_timings(
        SatelliteSetup {
            host: name.to_string(),
            uplink: UplinkConfig {
                share_pictures: true,
                url,
                token_path,
                egress: Egress::Personal,
                phi_repos: vec![],
                phi_repos_exempt: vec![],
                publish_topics: None,
                device_admin: SatelliteAdmin::Full,
                share_transcripts: true,
                pin: None,
            },
            phi_repos: vec!["admin-portal".into()],
        },
        tmp.path().join("tag-key"),
        session_mgr,
        perri,
        decisions,
        timings,
    );
    Sat { server, _tmp: tmp }
}

fn jobs_frame(id: &str, marker: &str, filler: usize) -> ServerMsg {
    let job: nostromo::mother::MotherJob = serde_json::from_value(json!({
        "id": id, "state": "awaiting", "title": marker, "repo": "/code/blog",
        "question": "x".repeat(filler), "activity": "gate_hold",
    }))
    .unwrap();
    ServerMsg::MotherJobs {
        jobs: vec![job],
        host: None,
    }
}

/// A burst of `mother_jobs` frames, 24 MiB in all (as the one frame this used
/// to be), far more than any socket buffer holds: on a Linux loopback the write
/// blocked about 8 MB in, some 3 s after the burst (publishing is paced).
///
/// It cannot be one frame any more: the uplink bounds every `mother_jobs`
/// frame to what the primary accepts (cutting long text, reducing jobs), so a
/// single huge frame is not sent as it was built, and one that stays over every
/// buffer once bounded (tens of thousands of live jobs) takes seconds to shape
/// in a debug build. Each frame here is one job inside the budget, which the
/// uplink sends whole and shapes in milliseconds; it queues them all and writes
/// them one after another, so the write that blocks is a real one.
fn wedge_burst() -> Vec<ServerMsg> {
    // Fewer than the 512 broadcasts the satellite's channel holds, so none is
    // lost to a lagging reader.
    (0..384)
        .map(|i| jobs_frame(&format!("{i:016x}"), "WEDGE", 64 * 1024))
        .collect()
}

// ── a hand-written primary ────────────────────────────────────────────────────

/// What a hand-written primary does with the n-th connection it accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Plan {
    /// Upgrade, `Welcome` (with `uplink`), read everything, ping every 100 ms.
    Healthy,
    /// Upgrade, `Welcome`, read the `Subscribe`, then read nothing, write
    /// nothing, close nothing: the socket stays open and silent (a peer that
    /// went away mid-sleep).
    GoesQuiet,
    /// As `GoesQuiet`, with a receive window of a couple of KB, so that what
    /// the satellite writes to it soon blocks the satellite's write.
    Wedged,
    /// Upgrade and read the `Hello`, never answer it.
    NoWelcome,
    /// Accept the TCP connection and never answer the upgrade request.
    NoUpgrade,
    /// Upgrade, `Welcome`, read the `Subscribe`, send a Close frame, then
    /// never read the satellite's answer to it nor close the socket.
    ClosesMidStream,
}

struct Accepted {
    at: Instant,
    frames: Vec<Value>,
}

struct FakePrimary {
    port: u16,
    accepted: Arc<Mutex<Vec<Accepted>>>,
    task: JoinHandle<()>,
}

impl Drop for FakePrimary {
    fn drop(&mut self) {
        // The accept task owns every connection's task (a `JoinSet`): all go.
        self.task.abort();
    }
}

/// Shrink the receive buffer of `listener`, and so of every connection it
/// accepts: the window the primary advertises is then a couple of KB.
fn shrink_receive_buffer(listener: &TcpListener) {
    let size: libc::c_int = 1;
    // SAFETY: a plain setsockopt on a descriptor the listener keeps open, with a
    // pointer to a live c_int of the size passed.
    unsafe {
        libc::setsockopt(
            std::os::fd::AsRawFd::as_raw_fd(listener),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            std::ptr::addr_of!(size).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

async fn fake_primary(plans: Vec<Plan>, rest: Plan) -> FakePrimary {
    install_log_capture();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    if plans.contains(&Plan::Wedged) || rest == Plan::Wedged {
        shrink_receive_buffer(&listener);
    }
    let port = listener.local_addr().unwrap().port();
    let accepted: Arc<Mutex<Vec<Accepted>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&accepted);
    let task = tokio::spawn(async move {
        let mut conns = JoinSet::new();
        loop {
            let Ok((sock, _)) = listener.accept().await else {
                return;
            };
            let idx = {
                let mut log = log.lock().unwrap();
                log.push(Accepted {
                    at: Instant::now(),
                    frames: Vec::new(),
                });
                log.len() - 1
            };
            let plan = plans.get(idx).copied().unwrap_or(rest);
            conns.spawn(serve(sock, plan, idx, Arc::clone(&log)));
        }
    });
    FakePrimary {
        port,
        accepted,
        task,
    }
}

async fn serve(sock: TcpStream, plan: Plan, idx: usize, log: Arc<Mutex<Vec<Accepted>>>) {
    if plan == Plan::NoUpgrade {
        // Holds the socket for as long as the task lives.
        let _held = sock;
        std::future::pending::<()>().await;
        return;
    }
    let Ok(mut ws) = tokio_tungstenite::accept_async(sock).await else {
        return;
    };
    let welcome = json!({"uplink": "server", "msg": {
        "type": "welcome", "protocol_version": PROTOCOL_VERSION,
        "daemon_pid": 1, "features": ["uplink"],
    }});
    let mut welcomed = false;
    let mut ping = tokio::time::interval(ms(100));
    loop {
        tokio::select! {
            frame = ws.next() => match frame {
                Some(Ok(Message::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).expect("the satellite sends JSON");
                    let kind = v["msg"]["type"].as_str().unwrap_or("").to_string();
                    log.lock().unwrap()[idx].frames.push(v);
                    if kind == "hello" && !welcomed && plan != Plan::NoWelcome {
                        welcomed = true;
                        if ws.send(Message::Text(welcome.to_string())).await.is_err() {
                            return;
                        }
                    }
                    if kind == "subscribe" {
                        // The satellite is live now.
                        match plan {
                            Plan::ClosesMidStream => {
                                let _ = ws.send(Message::Close(None)).await;
                                break;
                            }
                            Plan::GoesQuiet | Plan::Wedged => break,
                            _ => {}
                        }
                    }
                }
                Some(Ok(_)) => {}
                _ => return,
            },
            _ = ping.tick(), if plan == Plan::Healthy && welcomed => {
                let _ = ws.send(Message::Ping(Vec::new())).await;
            }
        }
    }
    // Reads nothing from here, answers nothing, never completes a close.
    let _held = ws;
    std::future::pending::<()>().await;
}

impl FakePrimary {
    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    fn count(&self) -> usize {
        self.accepted.lock().unwrap().len()
    }

    /// When connection `conn` was accepted, waiting up to `within` for it.
    async fn connection(&self, conn: usize, within: Duration) -> Instant {
        let start = Instant::now();
        loop {
            if let Some(a) = self.accepted.lock().unwrap().get(conn) {
                return a.at;
            }
            assert!(
                start.elapsed() < within,
                "the satellite never dialled connection #{} within {within:?} (it made {})",
                conn + 1,
                self.count()
            );
            tokio::time::sleep(ms(20)).await;
        }
    }

    /// The first frame of connection `conn` that `pred` accepts, within `within`.
    async fn frame(
        &self,
        conn: usize,
        what: &str,
        within: Duration,
        pred: impl Fn(&Value) -> bool,
    ) -> Value {
        let start = Instant::now();
        loop {
            let frames = self
                .accepted
                .lock()
                .unwrap()
                .get(conn)
                .map(|a| a.frames.clone())
                .unwrap_or_default();
            if let Some(f) = frames.into_iter().find(&pred) {
                return f;
            }
            assert!(
                start.elapsed() < within,
                "no {what} on connection #{} within {within:?}; connections: {}",
                conn + 1,
                self.count()
            );
            tokio::time::sleep(ms(20)).await;
        }
    }

    async fn subscribe(&self, conn: usize, within: Duration) -> Value {
        self.frame(conn, "subscribe", within, |f| {
            f["msg"]["type"] == "subscribe"
        })
        .await
    }

    async fn published(&self, conn: usize, marker: &str, within: Duration) -> Value {
        let marker = marker.to_string();
        self.frame(conn, &format!("publish of {marker}"), within, move |f| {
            f["uplink"] == "publish" && f.to_string().contains(&marker)
        })
        .await
    }
}

// ── (a) the primary closes the socket mid-stream ──────────────────────────────

#[tokio::test]
async fn a_satellite_redials_within_the_backoff_after_the_primary_closes_the_socket_mid_stream() {
    let fake = fake_primary(vec![Plan::ClosesMidStream], Plan::Healthy).await;
    let _sat = start_sat(fake.url(), "tok", "sat-a1", quick());
    let first = fake.connection(0, Duration::from_secs(5)).await;
    fake.subscribe(0, Duration::from_secs(5)).await;

    let second = fake.connection(1, Duration::from_secs(5)).await;
    let gap = second.duration_since(first);
    assert!(
        gap < Duration::from_secs(4),
        "redialled {gap:?} after the first dial; the backoff is a second"
    );
    // A fresh session, not a bare socket: Hello and Subscribe again.
    fake.frame(1, "hello", Duration::from_secs(5), |f| {
        f["msg"]["type"] == "hello"
    })
    .await;
    fake.subscribe(1, Duration::from_secs(5)).await;
}

#[tokio::test]
async fn a_satellite_is_back_on_a_real_primary_after_it_closed_the_uplink_for_a_level_change() {
    let primary = Rig::new().await;
    let record = primary
        .registry
        .redeem_with_egress(
            "sat-a2",
            DeviceKind::Satellite,
            Some(SatelliteAdmin::Full),
            Some(Egress::Personal),
            None,
        )
        .expect("a satellite record");
    let sat = start_sat(
        format!("ws://127.0.0.1:{}", primary.ws_port),
        &record.token,
        "sat-a2",
        UplinkTimings::default(),
    );
    Rig::wait_until("the uplink to be admitted", || {
        primary.hub.router().is_connected("sat-a2")
    })
    .await;

    // The primary closes the uplink (1012, "level changed").
    primary
        .registry
        .set_admin("sat-a2", SatelliteAdmin::RevokeOnly)
        .expect("the level changes");
    Rig::wait_until("the primary to drop the uplink", || {
        !primary.hub.router().is_connected("sat-a2")
    })
    .await;
    Rig::wait_until("the satellite to redial and be admitted again", || {
        primary.hub.router().is_connected("sat-a2")
    })
    .await;

    // And it is a working uplink: its broadcasts reach the primary's subscribers.
    let mut watcher = primary.unix(vec![Topic::MotherJobs], false).await;
    sat.server
        .broadcast(jobs_frame("0123456789abcdef", "AFTER-REDIAL", 0));
    let m = watcher
        .next_matching("the satellite's jobs", |m| {
            matches!(m, ServerMsg::MotherJobs { .. })
        })
        .await;
    match m {
        ServerMsg::MotherJobs { jobs, host } => {
            assert_eq!(host.as_deref(), Some("sat-a2"));
            assert_eq!(jobs[0].title, "AFTER-REDIAL");
        }
        _ => unreachable!(),
    }
}

// ── (b) a primary that went away without a word ───────────────────────────────

#[tokio::test]
async fn a_primary_that_goes_quiet_and_never_answers_the_close_is_dropped_and_redialled() {
    let fake = fake_primary(vec![Plan::GoesQuiet], Plan::Healthy).await;
    let timings = quick();
    let _sat = start_sat(fake.url(), "tok", "sat-b1", timings);
    let first = fake.connection(0, Duration::from_secs(5)).await;
    fake.subscribe(0, Duration::from_secs(5)).await;

    // Nothing is ever read from the satellite again and the close handshake is
    // never answered. Silence for `idle`, a close that gets `close`, a backoff
    // of a second: the satellite is back well inside this.
    let deadline = timings.idle + timings.close + Duration::from_secs(1) + Duration::from_secs(3);
    let second = fake.connection(1, deadline).await;
    let gap = second.duration_since(first);
    assert!(
        gap >= timings.idle,
        "dropped after {gap:?}: before the primary had been silent for the idle limit ({:?})",
        timings.idle
    );
    fake.subscribe(1, Duration::from_secs(5)).await;
}

#[tokio::test]
async fn a_quiet_session_whose_primary_keeps_pinging_is_not_dropped_for_idleness() {
    let fake = fake_primary(vec![], Plan::Healthy).await;
    let timings = quick();
    let _sat = start_sat(fake.url(), "tok", "sat-b2", timings);
    fake.connection(0, Duration::from_secs(5)).await;
    fake.subscribe(0, Duration::from_secs(5)).await;

    // Two and a half times the idle limit, the satellite publishing nothing and
    // the primary saying nothing but its pings.
    tokio::time::sleep(timings.idle * 5 / 2).await;
    assert_eq!(
        fake.count(),
        1,
        "the satellite dropped a connection whose primary was pinging it"
    );
}

#[tokio::test]
async fn a_write_that_blocks_on_a_peer_that_stopped_reading_does_not_hold_the_satellite_for_ever() {
    let fake = fake_primary(vec![Plan::Wedged], Plan::Healthy).await;
    // No idle rescue: only the write's own deadline can end this session.
    let timings = UplinkTimings {
        idle: Duration::from_secs(300),
        ..quick()
    };
    let sat = start_sat(fake.url(), "tok", "sat-b3", timings);
    fake.connection(0, Duration::from_secs(5)).await;
    fake.subscribe(0, Duration::from_secs(5)).await;

    // More than any socket buffer holds, to a primary that reads nothing.
    for frame in wedge_burst() {
        sat.server.broadcast(frame);
    }

    fake.connection(1, Duration::from_secs(10)).await;
    fake.subscribe(1, Duration::from_secs(5)).await;
    // And it was the blocked write that ended the first session.
    wait_for_log(
        "the write's deadline ended the wedged session",
        &["uplink ended", "took no data"],
    )
    .await;
}

// ── (c) frames in flight when the connection dies ─────────────────────────────

#[tokio::test]
async fn frames_published_into_a_dead_connection_or_while_down_are_replayed_after_the_redial() {
    // 1: goes quiet (dies by idle); 2: never answers the upgrade (the satellite
    // is down, and is told to publish); 3: healthy.
    let fake = fake_primary(vec![Plan::GoesQuiet, Plan::NoUpgrade], Plan::Healthy).await;
    let sat = start_sat(fake.url(), "tok", "sat-c1", quick());
    fake.connection(0, Duration::from_secs(5)).await;
    fake.subscribe(0, Duration::from_secs(5)).await;

    // Written into the socket of a primary that is gone: never seen again.
    sat.server
        .broadcast(jobs_frame("aaaaaaaaaaaaaaaa", "INTO-THE-VOID", 0));

    // Down, between connections: nothing to write to.
    fake.connection(1, Duration::from_secs(10)).await;
    sat.server
        .broadcast(jobs_frame("bbbbbbbbbbbbbbbb", "WHILE-DOWN", 0));

    // The third connection is told what the primary last knew of this satellite.
    fake.connection(2, Duration::from_secs(10)).await;
    let replayed = fake
        .published(2, "WHILE-DOWN", Duration::from_secs(5))
        .await;
    assert_eq!(replayed["msg"]["host"], "sat-c1");

    // And it is live: something broadcast now is published on it.
    sat.server
        .broadcast(jobs_frame("cccccccccccccccc", "AFTER-REDIAL", 0));
    fake.published(2, "AFTER-REDIAL", Duration::from_secs(5))
        .await;
}

// ── (d) a dial that never completes ───────────────────────────────────────────

fn log_lines_with(needles: &[&str]) -> Vec<String> {
    captured_logs()
        .lines()
        .filter(|l| needles.iter().all(|n| l.contains(n)))
        .map(String::from)
        .collect()
}

async fn wait_for_log(what: &str, needles: &[&str]) -> Vec<String> {
    let start = Instant::now();
    loop {
        let lines = log_lines_with(needles);
        if !lines.is_empty() {
            return lines;
        }
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "no log line with {needles:?} ({what}); logs: {}",
            captured_logs()
                .lines()
                .filter(|l| l.contains("uplink"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        tokio::time::sleep(ms(20)).await;
    }
}

#[tokio::test]
async fn a_dial_that_accepts_tcp_but_never_answers_the_upgrade_times_out_says_so_and_retries() {
    let fake = fake_primary(vec![], Plan::NoUpgrade).await;
    let _sat = start_sat(fake.url(), "tok", "sat-d1", quick());
    let first = fake.connection(0, Duration::from_secs(5)).await;

    // Given up on after `connect`, told in the log, dialled again after the backoff.
    let port = fake.port.to_string();
    let lines = wait_for_log(
        "the connect timeout",
        &[
            "uplink could not connect:",
            &format!("127.0.0.1:{port}"),
            "retrying in 1s",
        ],
    )
    .await;
    assert!(
        lines[0].contains("WARN"),
        "a failed dial is a warning: {}",
        lines[0]
    );
    let second = fake.connection(1, Duration::from_secs(5)).await;
    let gap = second.duration_since(first);
    assert!(
        gap >= ms(900) && gap < Duration::from_secs(4),
        "the retry came {gap:?} after the first dial"
    );
}

#[tokio::test]
async fn a_primary_that_never_sends_the_welcome_is_given_up_on_logged_and_retried() {
    let fake = fake_primary(vec![], Plan::NoWelcome).await;
    let _sat = start_sat(fake.url(), "tok", "sat-d2", quick());
    let first = fake.connection(0, Duration::from_secs(5)).await;
    fake.frame(0, "hello", Duration::from_secs(5), |f| {
        f["msg"]["type"] == "hello"
    })
    .await;

    wait_for_log(
        "the welcome timeout",
        &["uplink could not connect: no Welcome from the primary; retrying in 1s"],
    )
    .await;
    let second = fake.connection(1, Duration::from_secs(5)).await;
    let gap = second.duration_since(first);
    assert!(
        gap < Duration::from_secs(4),
        "the retry came {gap:?} after the first dial"
    );
    // And the retry is a real attempt: it says Hello again.
    fake.frame(1, "hello", Duration::from_secs(5), |f| {
        f["msg"]["type"] == "hello"
    })
    .await;
}

// ── (e) the watchdog: no await of the loop's own can hold the satellite ───────
//
// The satellite's own deadlines are set to an hour, so that only the watchdog
// (a task of its own, with a tick and a slack of a second or two here) can get
// it dialling again. Real time, bounded waits.

fn only_the_watchdog_can_help() -> UplinkTimings {
    UplinkTimings {
        connect: Duration::from_secs(3600),
        watchdog_tick: ms(100),
        watchdog_slack: ms(1500),
        ..quick()
    }
}

#[tokio::test]
async fn a_first_dial_with_an_hour_to_live_is_redialled_by_the_watchdog() {
    // Accepts every connection and never answers the upgrade.
    let fake = fake_primary(vec![], Plan::NoUpgrade).await;
    let _sat = start_sat(fake.url(), "tok", "sat-e1", only_the_watchdog_can_help());
    let first = fake.connection(0, Duration::from_secs(5)).await;

    let second = fake.connection(1, Duration::from_secs(15)).await;
    assert!(
        second.duration_since(first) >= ms(1000),
        "redialled after {:?}: before the loop was overdue",
        second.duration_since(first)
    );
    // Told in the log, at WARN, and again if the new dial hangs too.
    let lines = wait_for_log(
        "the watchdog's warning",
        &["uplink stalled for", "forcing a redial"],
    )
    .await;
    assert!(lines[0].contains("WARN"), "{}", lines[0]);
    fake.connection(2, Duration::from_secs(15)).await;
}

#[tokio::test]
async fn a_satellite_whose_session_ended_and_whose_next_dial_hangs_is_redialled_by_the_watchdog() {
    // The field scenario: a live session, the primary closes it, and the dial
    // that follows goes into an await that never finishes.
    let fake = fake_primary(vec![Plan::ClosesMidStream], Plan::NoUpgrade).await;
    let _sat = start_sat(fake.url(), "tok", "sat-e2", only_the_watchdog_can_help());
    fake.connection(0, Duration::from_secs(5)).await;
    fake.subscribe(0, Duration::from_secs(5)).await;

    // The redial after the backoff: accepted, never upgraded.
    fake.connection(1, Duration::from_secs(10)).await;
    // And with the session gone, nothing but the watchdog gets a third dial.
    fake.connection(2, Duration::from_secs(15)).await;
    wait_for_log(
        "the watchdog's warning",
        &["WARN", "uplink stalled for", "forcing a redial"],
    )
    .await;
}

// ── (g) the primary says when a connection of its ended ───────────────────────

/// A satellite's uplink as a raw client: upgrade with its token, Hello and
/// Subscribe in the uplink's envelopes, until admitted. Nothing is read from it
/// afterwards unless the test reads.
async fn admitted_uplink(rig: &Rig, name: &str) -> (Minted, Ws) {
    let record = rig
        .registry
        .redeem_with_egress(
            name,
            DeviceKind::Satellite,
            Some(SatelliteAdmin::RevokeOnly),
            Some(Egress::Work),
            None,
        )
        .expect("a satellite record");
    let minted = Minted {
        device_id: record.device_id,
        token: record.token,
        name: record.name,
    };
    let mut req = format!("ws://127.0.0.1:{}/", rig.ws_port)
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", minted.token)).unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("the upgrade completes");
    let envelope = |msg: Value| Message::Text(json!({"uplink": "client", "msg": msg}).to_string());
    ws.send(envelope(json!({
        "type": "hello",
        "client_id": "redial-satellite",
        "protocol_version": PROTOCOL_VERSION,
        "role": {"kind": "satellite", "host": name, "egress": Egress::Work.as_str()},
    })))
    .await
    .expect("send the Hello");
    read_text_until(&mut ws, "the Welcome", |t| t.contains("\"welcome\"")).await;
    ws.send(envelope(json!({"type": "subscribe", "topics": []})))
        .await
        .expect("send the Subscribe");
    read_text_until(&mut ws, "the admission", |t| {
        t.contains("device_admin_level")
    })
    .await;
    (minted, ws)
}

async fn read_text_until(ws: &mut Ws, what: &str, is: impl Fn(&str) -> bool) {
    loop {
        match tokio::time::timeout(READ_TIMEOUT, ws.next()).await {
            Ok(Some(Ok(Message::Text(text)))) if is(&text) => return,
            Ok(Some(Ok(_))) => continue,
            other => panic!("waiting for {what}: {other:?}"),
        }
    }
}

fn heartbeat_limits() -> WsLimits {
    WsLimits {
        ping_every: ms(200),
        pong_timeout: ms(600),
        ..Default::default()
    }
}

/// The one "connection ended" line about `who` (a `key=value` the line must
/// carry), once it is logged; and that there is only one, shortly after.
async fn the_one_ended_line(what: &str, who: &str) -> String {
    let lines = wait_for_log(what, &["connection ended", who]).await;
    tokio::time::sleep(ms(300)).await;
    let lines = {
        let again = log_lines_with(&["connection ended", who]);
        assert!(again.len() >= lines.len());
        again
    };
    assert_eq!(
        lines.len(),
        1,
        "exactly one line when the connection ends: {lines:#?}"
    );
    let line = lines.into_iter().next().unwrap();
    assert!(
        line.trim_start().starts_with("INFO"),
        "logged at INFO: {line}"
    );
    line
}

/// The connection's end is one line, not two: the older "device disconnected"
/// line about the same device is gone. (Call it after [`the_one_ended_line`],
/// which waits long enough for a second line to have appeared.)
fn assert_no_device_disconnected_line(device_id: &str) {
    let lines = log_lines_with(&["device disconnected", &format!("device={device_id}")]);
    assert!(
        lines.is_empty(),
        "the end of a connection is logged once, but there is also: {lines:#?}"
    );
}

/// A device's kind is logged as a bare word (`kind=Iphone`), not a quoted
/// string with escapes (`kind="Iphone"`).
fn assert_kind_is_plain(line: &str, kind: &str) {
    assert!(line.contains(&format!("kind={kind}")), "its kind: {line}");
    assert!(
        !line.contains("kind=\""),
        "the kind is a bare word, not a quoted string: {line}"
    );
}

#[tokio::test]
async fn the_primary_logs_one_line_with_the_reason_when_a_satellite_closes_its_uplink() {
    let rig = Rig::new().await;
    let (minted, mut ws) = admitted_uplink(&rig, "sat-g1").await;
    ws.close(None).await.expect("close the uplink");

    let line = the_one_ended_line("a satellite that hung up", "satellite=sat-g1").await;
    assert!(line.contains("satellite connection ended"), "{line}");
    assert!(line.contains("peer closed"), "the reason: {line}");
    assert!(
        !line.contains(&minted.token),
        "names only, never a credential: {line}"
    );
    assert_no_device_disconnected_line(&minted.device_id);
}

#[tokio::test]
async fn the_primary_logs_a_heartbeat_timeout_when_a_satellites_uplink_swallows_its_pings() {
    let rig = Rig::with_limits(heartbeat_limits()).await;
    // Held, not read: a client that reads nothing answers no ping.
    let (minted, _ws) = admitted_uplink(&rig, "sat-g2").await;

    let line = the_one_ended_line("a satellite that stopped answering", "satellite=sat-g2").await;
    assert!(line.contains("satellite connection ended"), "{line}");
    assert!(line.contains("heartbeat timeout"), "the reason: {line}");
    assert!(!line.contains(&minted.token), "{line}");
    assert!(!rig.hub.router().is_connected("sat-g2"));
    assert_no_device_disconnected_line(&minted.device_id);
}

#[tokio::test]
async fn the_primary_logs_one_line_with_the_reason_when_a_phone_says_goodbye() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("phone-g3");
    let mut req = format!("ws://127.0.0.1:{}/", rig.ws_port)
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {}", phone.token)).unwrap(),
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("the upgrade completes");
    ws.send(Message::Text(
        serde_json::to_string(&Conn::hello(&[], false)).unwrap(),
    ))
    .await
    .expect("send the Hello");
    read_text_until(&mut ws, "the Welcome", |t| t.contains("\"welcome\"")).await;
    ws.close(None).await.expect("close the socket");

    let who = format!("device={}", phone.device_id);
    let line = the_one_ended_line("a phone that said goodbye", &who).await;
    assert!(line.contains("device connection ended"), "{line}");
    assert!(line.contains("peer closed"), "the reason: {line}");
    assert!(line.contains("phone-g3"), "who it was: {line}");
    assert_kind_is_plain(&line, "Iphone");
    assert!(!line.contains(&phone.token), "{line}");
    assert_no_device_disconnected_line(&phone.device_id);
}

#[tokio::test]
async fn the_primary_logs_one_line_when_a_phone_drops_the_connection_without_a_goodbye() {
    let rig = Rig::new().await;
    let phone = rig.mint_device("phone-g5");
    let conn = rig.device(&phone.token, &[], vec![]).await;
    drop(conn);

    let who = format!("device={}", phone.device_id);
    let line = the_one_ended_line("a phone that vanished", &who).await;
    assert!(line.contains("device connection ended"), "{line}");
    assert!(line.contains("reason="), "it says why: {line}");
    assert_kind_is_plain(&line, "Iphone");
    assert!(!line.contains(&phone.token), "{line}");
    assert_no_device_disconnected_line(&phone.device_id);
}

#[tokio::test]
async fn the_primary_logs_a_heartbeat_timeout_when_a_phone_swallows_its_pings() {
    let rig = Rig::with_limits(heartbeat_limits()).await;
    let phone = rig.mint_device("phone-g4");
    // Held, not read: answers no ping.
    let _conn = rig.device(&phone.token, &[], vec![]).await;

    let who = format!("device={}", phone.device_id);
    let line = the_one_ended_line("a phone that stopped answering", &who).await;
    assert!(line.contains("device connection ended"), "{line}");
    assert!(line.contains("heartbeat timeout"), "the reason: {line}");
    assert!(!line.contains(&phone.token), "{line}");
    assert_no_device_disconnected_line(&phone.device_id);
}
