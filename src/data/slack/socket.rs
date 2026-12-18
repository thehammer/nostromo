//! Fred's live Slack channel: Socket Mode, an outbound WebSocket (no public
//! endpoint).
//!
//! The app-level token opens a single-use `wss://` URL (`apps.connections.open`,
//! Tier 1). Slack sends `hello`, then envelopes that must be acknowledged;
//! [`translate`] turns the `events_api` ones into the source's
//! [`SlackEvent`]s, which travel to the engine as commands. The engine runs in
//! reconcile mode while the socket is up and in polling mode (`live_off`) while
//! it is not; this module only says which, plus *why* when Slack said so.
//!
//! Rules this file keeps:
//! * Live is shown only after `hello` **and** a successful reconcile pass (the
//!   engine owns the second half: [`SlackCommand::GoLive`]).
//! * Every envelope with an `envelope_id` is acked before it is processed.
//! * No frame (pings included) for the read deadline: the socket is dead.
//! * Five failed reconnects in a row: one try every five minutes until Retry or
//!   a wake, which reset the count. A drop after a session whose last frame
//!   came `stable_after` (30 s) after its `hello`, and a wake, are not
//!   failures; a connection that drops sooner, or that was silent since its
//!   `hello`, is one (a server that greets and drops at once reaches the slow
//!   retry).
//! * The socket URL carries a ticket and is never logged, nor is any error that
//!   might quote it. Log lines carry closed words and counts only. It is also
//!   parsed and checked before anything connects: `wss`, no userinfo, no port,
//!   a host under `slack.com` ([`socket_url_ok`]).
//! * An envelope is applied only when its authorised user and team are the
//!   signed-in ones; any other is acked and dropped.
//! * When the engine goes away (its view sender or command receiver closed) the
//!   channel ends for good, and so does the channel when its owner drops the
//!   [`LiveChannel`].
//!
//! The channel reads time from the same [`Clock`] as the source, so a manual
//! test clock drives it.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, info};
use url::{Host, Url};

use crate::data::fred_needs_you::FredSourceState;
use crate::data::fred_supervisor::{self, Heartbeat, Supervision};

use super::client::{SlackClient, SlackMethod};
use super::credentials::SlackCredentials;
use super::error::SlackError;
use super::limiter::Clock;
use super::model::{ConvKind, Message, Ts};
use super::source::{LiveOffReason, SlackCommand, SlackEvent, SlackHandle, SlackView};

/// How the channel paces itself. `Default` is production; tests shrink it.
#[derive(Debug, Clone)]
pub struct SocketTiming {
    /// `hello` must follow the connection within this.
    pub hello_timeout: Duration,
    /// Connecting the WebSocket (after `apps.connections.open`).
    pub connect_timeout: Duration,
    /// No frame, pings included, for this long: the socket is dead.
    pub read_deadline: Duration,
    /// The wait before a reconnect, by failures so far (see [`delay_after`]).
    pub backoff: [Duration; 5],
    /// ± this fraction of every backoff.
    pub jitter: f64,
    /// After five failures in a row: one try this often.
    pub slow_retry: Duration,
    /// A connection that stayed up this long was healthy: its drop restarts
    /// the backoff. One that dropped sooner counts as a failure.
    pub stable_after: Duration,
    /// An envelope id (and a message ts) seen again within this is a duplicate.
    pub dedupe_ttl: Duration,
    /// An event that could not be queued (a flood) owes the engine one
    /// `Resync` (a catch-up); at most one is sent per this interval.
    pub resync_gap: Duration,
    /// With a manual clock, how often (real time) a wait looks at it.
    pub manual_poll: Duration,
    pub supervision: Supervision,
    /// Tests only: accept a `ws://127.0.0.1` socket URL (the fake Slack). The
    /// field does not exist in a release build, so neither can the exception.
    #[cfg(any(test, feature = "test-support"))]
    pub allow_loopback_ws: bool,
}

impl Default for SocketTiming {
    fn default() -> Self {
        Self {
            hello_timeout: Duration::from_secs(10),
            connect_timeout: Duration::from_secs(15),
            read_deadline: Duration::from_secs(60),
            backoff: [2, 4, 8, 16, 32].map(Duration::from_secs),
            jitter: 0.2,
            slow_retry: Duration::from_secs(5 * 60),
            stable_after: Duration::from_secs(30),
            dedupe_ttl: Duration::from_secs(10 * 60),
            resync_gap: Duration::from_secs(5 * 60),
            manual_poll: Duration::from_millis(2),
            supervision: Supervision::default(),
            #[cfg(any(test, feature = "test-support"))]
            allow_loopback_ws: false,
        }
    }
}

/// The largest message or frame read from the socket. Slack's envelopes are a
/// few kilobytes; tungstenite's defaults (64 MiB, 16 MiB) are not for us.
pub const MAX_SOCKET_BYTES: usize = 1 << 20;

fn ws_config() -> WebSocketConfig {
    WebSocketConfig {
        max_message_size: Some(MAX_SOCKET_BYTES),
        max_frame_size: Some(MAX_SOCKET_BYTES),
        ..WebSocketConfig::default()
    }
}

/// `Some(url)` when `raw` is a socket URL we may connect to, parsed (never by
/// string prefix):
///
/// * scheme `wss`, no userinfo, the default port, and a host that is a domain
///   name `<label>.slack.com` (labels of letters, digits, `-`) (a dot boundary: `evilslack.com`,
///   `slack.com.evil.com` and a trailing-dot host are refused; the URL parser
///   turns an IDN lookalike into its `xn--` form, which does not match);
/// * with `loopback` (tests only: the argument does nothing in a release
///   build), a plain `ws` URL to the IPv4 loopback address itself, no userinfo.
#[cfg_attr(not(any(test, feature = "test-support")), allow(unused_variables))]
pub fn socket_url_ok(raw: &str, loopback: bool) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.scheme() {
        "wss" => (url.port().is_none() && slack_host(&url)).then_some(url),
        #[cfg(any(test, feature = "test-support"))]
        "ws" if loopback => {
            matches!(url.host(), Some(Host::Ipv4(ip)) if ip.is_loopback()).then_some(url)
        }
        _ => None,
    }
}

fn slack_host(url: &Url) -> bool {
    let Some(Host::Domain(host)) = url.host() else {
        return false;
    };
    let Some(sub) = host.strip_suffix(".slack.com") else {
        return false;
    };
    !sub.is_empty()
        && sub.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

/// Failures in a row before the channel falls back to `slow_retry`.
pub const FAILURES_BEFORE_SLOW: u32 = 5;

/// The wait before the next attempt, by consecutive failed attempts so far: a
/// dropped healthy session is 0 (the first backoff), the fifth failure in a row
/// and beyond is the slow retry.
pub fn delay_after(failures: u32, t: &SocketTiming) -> Duration {
    match t.backoff.get(failures as usize) {
        Some(d) if failures < FAILURES_BEFORE_SLOW => *d,
        _ => t.slow_retry,
    }
}

/// The parts of a running source the channel talks to.
#[derive(Clone)]
pub struct LiveLink {
    pub cmd: mpsc::Sender<SlackCommand>,
    pub view: watch::Receiver<SlackView>,
    /// Goes up when the operator asks for a retry.
    pub retry: watch::Receiver<u64>,
}

impl LiveLink {
    pub fn of(handle: &SlackHandle) -> Self {
        Self {
            cmd: handle.cmd.clone(),
            view: handle.rx.clone(),
            retry: handle.subscribe_retry(),
        }
    }
}

/// The running live channel. Dropping it stops the supervisor and the loop under
/// it: nothing reconnects afterwards and no connection stays open.
pub struct LiveChannel {
    task: tokio::task::JoinHandle<()>,
}

impl Drop for LiveChannel {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Aborts a task when dropped (a dropped tokio `JoinHandle` only detaches).
struct AbortOnDrop(tokio::task::AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Start the live channel for a running source, under the Fred supervisor.
/// `None` when the credentials carry no app token (Socket Mode is not set up:
/// the source simply keeps polling). The caller keeps the [`LiveChannel`]:
/// dropping it stops the channel, and so does the source going away.
///
/// The app token is read from `client` once, here: after a credential change
/// the caller must drop this channel and start a new one with the new client.
pub fn start_live(
    handle: &SlackHandle,
    client: SlackClient,
    creds: &SlackCredentials,
    wake: Option<watch::Receiver<u64>>,
    clock: Clock,
) -> Option<LiveChannel> {
    start_live_with(handle, client, creds, wake, clock, SocketTiming::default())
}

/// [`start_live`] with its pacing given (tests shrink it).
pub fn start_live_with(
    handle: &SlackHandle,
    client: SlackClient,
    creds: &SlackCredentials,
    wake: Option<watch::Receiver<u64>>,
    clock: Clock,
    timing: SocketTiming,
) -> Option<LiveChannel> {
    creds.app_token.as_ref()?;
    let client = Arc::new(client);
    let link = LiveLink::of(handle);
    let supervision = timing.supervision.clone();
    let poll = timing.read_deadline;
    let gone = (link.cmd.clone(), link.view.clone());
    let supervisor =
        fred_supervisor::supervise("slack-socket", poll, supervision, move |heartbeat| {
            SocketChannel::run(
                client.clone(),
                link.clone(),
                wake.clone(),
                timing.clone(),
                clock.clone(),
                Some(heartbeat),
            )
        });
    let task = tokio::spawn(async move {
        // The supervisor restarts a loop that ends, so "the engine is gone"
        // is decided here: stop the supervisor (and with it the loop) for good.
        let _stop = AbortOnDrop(supervisor.abort_handle());
        let (cmd, mut view) = gone;
        tokio::select! {
            () = cmd.closed() => {}
            () = async { while view.changed().await.is_ok() {} } => {}
            _ = supervisor => {}
        }
    });
    Some(LiveChannel { task })
}

pub struct SocketChannel;

impl SocketChannel {
    /// Keep the socket up until the task is aborted, or for good once the
    /// engine is gone (its view sender or command receiver closed).
    pub async fn run(
        client: Arc<SlackClient>,
        link: LiveLink,
        wake: Option<watch::Receiver<u64>>,
        timing: SocketTiming,
        clock: Clock,
        heartbeat: Option<Heartbeat>,
    ) {
        let LiveLink { cmd, view, retry } = link;
        let dial = Dialer {
            client,
            timing: timing.clone(),
            clock: clock.clone(),
            heartbeat: heartbeat.clone(),
        };
        let mut ctx = Ctx {
            dial,
            cmd,
            view,
            timing,
            clock,
            heartbeat,
            signals: Signals { wake, retry },
            seen: Seen::default(),
            sent_off: None,
            last_frame: 0,
            retried: false,
        };
        ctx.run().await;
    }
}

// ── the loop ──────────────────────────────────────────────────────────────

struct Ctx {
    dial: Dialer,
    cmd: mpsc::Sender<SlackCommand>,
    view: watch::Receiver<SlackView>,
    timing: SocketTiming,
    clock: Clock,
    heartbeat: Option<Heartbeat>,
    signals: Signals,
    seen: Seen,
    /// The last `LiveOff` told to the engine, so a failing loop does not keep
    /// restarting its polling.
    sent_off: Option<Option<LiveOffReason>>,
    /// Clock time of the last frame read on the connection being served (its
    /// `hello` to begin with): how long it was seen alive, for `stable_after`.
    last_frame: u64,
    /// The operator asked for a retry while a connection was up: the failure
    /// count starts over when it ends.
    retried: bool,
}

struct Signals {
    wake: Option<watch::Receiver<u64>>,
    retry: watch::Receiver<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    Wake,
    Retry,
}

impl Signals {
    async fn next(&mut self) -> Signal {
        tokio::select! {
            () = changed(&mut self.retry) => Signal::Retry,
            () = async {
                match &mut self.wake {
                    Some(w) => changed(w).await,
                    None => std::future::pending().await,
                }
            } => Signal::Wake,
        }
    }
}

/// Resolves when the value changes; never when the sender is gone.
async fn changed(rx: &mut watch::Receiver<u64>) {
    if rx.changed().await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// An open, greeted connection.
struct Conn {
    ws: Ws,
    /// Clock time of the last frame of any kind.
    last_frame: u64,
}

type Ws =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// A connection being opened beside the one being served (a handover).
type Dialing = Pin<Box<dyn Future<Output = Result<Conn, OpenFailure>> + Send>>;

enum OpenFailure {
    /// Slack refused the app token.
    AppToken,
    /// Anything else; the least wait Slack asked for, if it asked.
    Other(Duration),
}

enum End {
    /// The machine woke: reconnect at once, not a failure.
    Wake,
    /// The connection went away (closed, errored or went silent).
    Dropped,
    LinkDisabled,
    SignedOut,
    /// The engine is gone: nothing left to serve.
    EngineGone,
}

impl Ctx {
    async fn run(&mut self) {
        let mut failures: u32 = 0;
        let mut wait: Option<Duration> = None;
        loop {
            if self.engine_gone() {
                return;
            }
            self.beat(self.timing.slow_retry);
            if !self.signed_in() {
                if !self.wait_for_sign_in().await {
                    return;
                }
                continue;
            }
            if let Some(d) = wait.take() {
                if self.sleep_or_signal(d).await.is_some() {
                    failures = 0;
                }
                if !self.signed_in() {
                    continue;
                }
            }
            match self.dial.clone().establish().await {
                Ok(conn) => {
                    // A `hello` is not health yet: a server that greets and drops
                    // at once must still reach the slow retry. The count resets
                    // only once a connection has stayed up (see `End::Dropped`).
                    let up_at = self.clock.now_ms();
                    self.last_frame = up_at;
                    self.retried = false;
                    self.sent_off = None;
                    if self.cmd.send(SlackCommand::GoLive).await.is_err() {
                        close(conn).await;
                        return;
                    }
                    info!("slack live channel up");
                    match self.serve(conn).await {
                        End::Wake => {
                            failures = 0;
                            self.tell_off(None).await;
                            debug!("slack live channel closed for a wake");
                        }
                        End::Dropped => {
                            self.tell_off(None).await;
                            if std::mem::take(&mut self.retried) {
                                failures = 0;
                            }
                            // Alive until its last frame, not until the drop was
                            // noticed: a connection silent since its `hello` is
                            // given up only after `read_deadline` (longer than
                            // `stable_after`) and was never healthy.
                            let up_ms = self.last_frame.saturating_sub(up_at);
                            if up_ms >= self.timing.stable_after.as_millis() as u64 {
                                // A healthy session ended: start the backoff over.
                                failures = 0;
                            } else {
                                failures += 1;
                            }
                            debug!(failures, "slack live channel dropped");
                            wait = Some(self.wait_after(failures));
                        }
                        End::LinkDisabled => {
                            self.tell_off(Some(LiveOffReason::SocketModeOff)).await;
                            info!(reason = "socket_mode_off", "slack live channel off");
                            self.park().await;
                            failures = 0;
                        }
                        // Not the socket's fault; a new sign-in starts afresh.
                        End::SignedOut => failures = 0,
                        End::EngineGone => return,
                    }
                }
                Err(OpenFailure::AppToken) => {
                    self.tell_off(Some(LiveOffReason::AppTokenInvalid)).await;
                    info!(reason = "app_token_invalid", "slack live channel off");
                    self.park().await;
                    failures = 0;
                }
                Err(OpenFailure::Other(asked)) => {
                    failures += 1;
                    self.tell_off(None).await;
                    debug!(failures, "slack live channel could not connect");
                    wait = Some(self.wait_after(failures).max(asked));
                }
            }
        }
    }

    /// The engine dropped its view sender or its command receiver.
    fn engine_gone(&self) -> bool {
        self.cmd.is_closed() || self.view.has_changed().is_err()
    }

    /// [`delay_after`] with jitter on the backoff steps (never on the slow
    /// retry, which promises at most one try per interval).
    fn wait_after(&self, failures: u32) -> Duration {
        let d = delay_after(failures, &self.timing);
        let j = self.timing.jitter;
        if j <= 0.0 || failures >= FAILURES_BEFORE_SLOW {
            d
        } else {
            d.mul_f64(rand::thread_rng().gen_range((1.0 - j)..=(1.0 + j)))
        }
    }

    fn beat(&self, pause: Duration) {
        if let Some(h) = &self.heartbeat {
            h.beat(pause);
        }
    }

    fn signed_in(&self) -> bool {
        !matches!(
            self.view.borrow().input.status.state,
            FredSourceState::SignedOut | FredSourceState::NotSetUp
        )
    }

    /// The user token is gone: nothing to be live for until the view moves on.
    /// False when the engine went away meanwhile.
    async fn wait_for_sign_in(&mut self) -> bool {
        self.beat(Duration::from_secs(24 * 3600));
        while !self.signed_in() {
            if self.view.changed().await.is_err() {
                return false;
            }
        }
        true
    }

    async fn tell_off(&mut self, reason: Option<LiveOffReason>) {
        if self.sent_off != Some(reason) {
            self.sent_off = Some(reason);
            // A gone engine is noticed at the top of the loop.
            let _ = self.cmd.send(SlackCommand::LiveOff(reason)).await;
        }
    }

    /// Wait for a retry or a wake (the operator can fix the cause meanwhile).
    async fn park(&mut self) {
        self.beat(Duration::from_secs(24 * 3600));
        tokio::select! {
            _ = self.signals.next() => {}
            () = self.cmd.closed() => {}
        }
    }

    /// Sleep `d` on the shared clock; `Some` when a retry or wake cut it short.
    async fn sleep_or_signal(&mut self, d: Duration) -> Option<Signal> {
        self.beat(d);
        let until = self.clock.now_ms() + d.as_millis() as u64;
        tokio::select! {
            () = wait_until(&self.clock, until, self.timing.manual_poll) => None,
            s = self.signals.next() => Some(s),
            () = self.cmd.closed() => None,
        }
    }

    // ── serving ───────────────────────────────────────────────────────────

    async fn serve(&mut self, mut conn: Conn) -> End {
        let read_ms = self.timing.read_deadline.as_millis() as u64;
        // A handover in progress: the old connection is read and acked as
        // usual until the new one has said `hello`.
        let mut dialing: Option<Dialing> = None;
        loop {
            self.beat(self.timing.read_deadline);
            let dead_at = conn.last_frame + read_ms;
            let event = tokio::select! {
                biased;
                s = self.signals.next() => Event::Signal(s),
                r = self.view.changed() => Event::View(r.is_ok()),
                next = async {
                    match dialing.as_mut() {
                        Some(d) => d.await,
                        None => std::future::pending().await,
                    }
                } => Event::Dialed(Box::new(next)),
                () = wait_until(&self.clock, dead_at, self.timing.manual_poll) => Event::Silent,
                f = conn.ws.next() => Event::Frame(f),
            };
            let frame = match event {
                Event::Signal(Signal::Wake) => {
                    close(conn).await;
                    return End::Wake;
                }
                Event::Signal(Signal::Retry) => {
                    self.retried = true;
                    continue;
                }
                Event::View(false) => {
                    close(conn).await;
                    return End::EngineGone;
                }
                Event::View(true) => {
                    if !self.signed_in() {
                        close(conn).await;
                        return End::SignedOut;
                    }
                    continue;
                }
                Event::Dialed(next) => {
                    dialing = None;
                    match *next {
                        Ok(next) => {
                            self.last_frame = next.last_frame;
                            let old = std::mem::replace(&mut conn, next);
                            close(old).await;
                            debug!("slack live channel handed over to a new connection");
                            continue;
                        }
                        Err(_) => {
                            close(conn).await;
                            return End::Dropped;
                        }
                    }
                }
                // Silent for the whole deadline: dead, whatever TCP says.
                Event::Silent => return End::Dropped,
                Event::Frame(f) => f,
            };
            let msg = match frame {
                Some(Ok(m)) => m,
                _ => return End::Dropped,
            };
            conn.last_frame = self.clock.now_ms();
            self.last_frame = conn.last_frame;
            match msg {
                WsMessage::Text(text) => match self.handle_text(&mut conn, &text).await {
                    Flow::Continue => {}
                    Flow::Handoff => {
                        if dialing.is_none() {
                            dialing = Some(Box::pin(self.dial.clone().establish()));
                        }
                    }
                    Flow::LinkDisabled => {
                        close(conn).await;
                        return End::LinkDisabled;
                    }
                    Flow::Broken => return End::Dropped,
                    Flow::EngineGone => {
                        close(conn).await;
                        return End::EngineGone;
                    }
                },
                WsMessage::Ping(d) => {
                    if conn.ws.send(WsMessage::Pong(d)).await.is_err() {
                        return End::Dropped;
                    }
                    // An owed resync does not wait for the next event.
                    if !self.send_owed_resync() {
                        close(conn).await;
                        return End::EngineGone;
                    }
                }
                WsMessage::Close(_) => return End::Dropped,
                _ => {}
            }
        }
    }

    /// Is this payload for the signed-in user in the signed-in workspace?
    fn is_for_me(&self, payload: &Value) -> bool {
        let view = self.view.borrow();
        match (&view.me_user_id, &view.team) {
            (Some(user), Some(team)) => authorized_for(payload, user, &team.id),
            _ => false,
        }
    }

    async fn handle_text(&mut self, conn: &mut Conn, text: &str) -> Flow {
        let Ok(v) = serde_json::from_str::<Value>(text) else {
            return Flow::Continue;
        };
        match v["type"].as_str() {
            Some("hello") => return Flow::Continue,
            Some("disconnect") => {
                return match v["reason"].as_str() {
                    Some("link_disabled") => Flow::LinkDisabled,
                    // `warning`, `refresh_requested` and anything newer: a new
                    // connection first, then the old one closes.
                    _ => Flow::Handoff,
                };
            }
            _ => {}
        }
        let Some(id) = v["envelope_id"].as_str() else {
            return Flow::Continue;
        };
        // Acked before anything else happens to it: Slack retries after 3 s.
        // The ack is the id and nothing else, whatever the envelope carried.
        let ack = json!({ "envelope_id": id }).to_string();
        if conn.ws.send(WsMessage::Text(ack)).await.is_err() {
            return Flow::Broken;
        }
        if v["type"].as_str() != Some("events_api") {
            return Flow::Continue;
        }
        let payload = &v["payload"];
        if !self.is_for_me(payload) {
            debug!("slack live: envelope not for the signed-in user dropped");
            return Flow::Continue;
        }
        let now = self.clock.now_ms();
        let ttl = self.timing.dedupe_ttl.as_millis() as u64;
        // A resend can carry the same envelope id, or (a retry) the same event.
        let dup_envelope = self.seen.envelope(id, now, ttl);
        let dup_event = payload["event_id"]
            .as_str()
            .is_some_and(|e| self.seen.event(e, now, ttl));
        if dup_envelope || dup_event {
            debug!("slack live: duplicate envelope");
            return Flow::Continue;
        }
        let events = {
            let view = self.view.borrow();
            translate(payload, |c| view.conversations.iter().any(|x| x.id == c))
        };
        if events.is_empty() {
            debug!("slack live: envelope ignored");
        }
        for e in events {
            if let SlackEvent::Message {
                conversation,
                message,
            } = &e
            {
                if self.seen.message(conversation, message.ts, now, ttl) {
                    continue;
                }
            }
            match self.cmd.try_send(SlackCommand::Event(e)) {
                Ok(()) => {}
                Err(mpsc::error::TrySendError::Full(_)) => self.seen.need_resync = true,
                Err(mpsc::error::TrySendError::Closed(_)) => return Flow::EngineGone,
            }
        }
        if self.send_owed_resync() {
            Flow::Continue
        } else {
            Flow::EngineGone
        }
    }

    /// Send the `Resync` an overflowing queue owes, if the last one is long
    /// enough ago. False when the engine is gone.
    fn send_owed_resync(&mut self) -> bool {
        if !self.seen.need_resync {
            return true;
        }
        let now = self.clock.now_ms();
        let gap = self.timing.resync_gap.as_millis() as u64;
        if self
            .seen
            .last_resync
            .is_some_and(|at| now.saturating_sub(at) < gap)
        {
            return true;
        }
        match self.cmd.try_send(SlackCommand::Event(SlackEvent::Resync)) {
            Ok(()) => {
                self.seen.need_resync = false;
                self.seen.last_resync = Some(now);
                true
            }
            Err(mpsc::error::TrySendError::Full(_)) => true,
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }
}

// ── opening ───────────────────────────────────────────────────────────────

/// What it takes to open a connection, apart from the loop that serves it, so a
/// handover can be dialled while the old connection keeps being read.
#[derive(Clone)]
struct Dialer {
    client: Arc<SlackClient>,
    timing: SocketTiming,
    clock: Clock,
    heartbeat: Option<Heartbeat>,
}

impl Dialer {
    fn beat(&self, pause: Duration) {
        if let Some(h) = &self.heartbeat {
            h.beat(pause);
        }
    }

    fn loopback_ok(&self) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        {
            self.timing.allow_loopback_ws
        }
        #[cfg(not(any(test, feature = "test-support")))]
        {
            false
        }
    }

    /// `apps.connections.open`, the WebSocket and `hello`.
    async fn establish(self) -> Result<Conn, OpenFailure> {
        #[derive(Deserialize)]
        struct Opened {
            url: String,
        }
        let opened: Opened = self
            .client
            .call(SlackMethod::AppsConnectionsOpen, &[])
            .await
            .map_err(|e| match e {
                SlackError::Auth(_) => OpenFailure::AppToken,
                SlackError::RateLimited { retry_in, .. } => OpenFailure::Other(retry_in),
                _ => OpenFailure::Other(Duration::ZERO),
            })?;
        // The URL carries a ticket: it goes to the connector and nowhere else,
        // and only when it is a Slack host (never a string-prefix check).
        let Some(url) = socket_url_ok(&opened.url, self.loopback_ok()) else {
            return Err(OpenFailure::Other(Duration::ZERO));
        };
        let ws = match tokio::time::timeout(
            self.timing.connect_timeout,
            tokio_tungstenite::connect_async_with_config(url.as_str(), Some(ws_config()), false),
        )
        .await
        {
            Ok(Ok((ws, _))) => ws,
            _ => return Err(OpenFailure::Other(Duration::ZERO)),
        };
        let mut conn = Conn {
            ws,
            last_frame: self.clock.now_ms(),
        };
        let hello_by = self.clock.now_ms() + self.timing.hello_timeout.as_millis() as u64;
        loop {
            self.beat(self.timing.hello_timeout);
            let frame = tokio::select! {
                f = conn.ws.next() => Some(f),
                () = wait_until(&self.clock, hello_by, self.timing.manual_poll) => None,
            };
            let Some(frame) = frame else {
                close(conn).await;
                return Err(OpenFailure::Other(Duration::ZERO));
            };
            match frame {
                Some(Ok(WsMessage::Text(t))) => match type_of(&t).as_deref() {
                    Some("hello") => {
                        conn.last_frame = self.clock.now_ms();
                        return Ok(conn);
                    }
                    Some("disconnect") => return Err(OpenFailure::Other(Duration::ZERO)),
                    _ => {}
                },
                Some(Ok(WsMessage::Ping(d))) => {
                    let _ = conn.ws.send(WsMessage::Pong(d)).await;
                }
                Some(Ok(WsMessage::Close(_))) | None | Some(Err(_)) => {
                    return Err(OpenFailure::Other(Duration::ZERO));
                }
                Some(Ok(_)) => {}
            }
        }
    }
}

enum Event {
    Signal(Signal),
    View(bool),
    Dialed(Box<Result<Conn, OpenFailure>>),
    Silent,
    Frame(Option<Result<WsMessage, tokio_tungstenite::tungstenite::Error>>),
}

enum Flow {
    Continue,
    Handoff,
    LinkDisabled,
    Broken,
    EngineGone,
}

async fn close(mut conn: Conn) {
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.ws.close(None)).await;
}

fn type_of(text: &str) -> Option<String> {
    serde_json::from_str::<Value>(text)
        .ok()?
        .get("type")?
        .as_str()
        .map(str::to_owned)
}

/// Wait until the clock reads `until_ms`. A real clock sleeps; a manual one is
/// looked at every `poll` of real time.
async fn wait_until(clock: &Clock, until_ms: u64, poll: Duration) {
    if clock.is_manual() {
        while clock.now_ms() < until_ms {
            tokio::time::sleep(poll).await;
        }
    } else {
        let left = until_ms.saturating_sub(clock.now_ms());
        tokio::time::sleep(Duration::from_millis(left)).await;
    }
}

// ── duplicates ────────────────────────────────────────────────────────────

/// What was seen lately, by clock time: envelope ids, event ids and message
/// timestamps.
#[derive(Default)]
struct Seen {
    envelopes: Recent<String>,
    events: Recent<String>,
    messages: Recent<(String, Ts)>,
    /// An event could not be queued: a resync is owed.
    need_resync: bool,
    /// When the last owed resync was sent.
    last_resync: Option<u64>,
}

impl Seen {
    /// Record an envelope id; true when it was already seen within `ttl`.
    fn envelope(&mut self, id: &str, now: u64, ttl: u64) -> bool {
        self.envelopes.seen(id.to_owned(), now, ttl)
    }

    /// Slack's `event_id`: the same event in a retried envelope has it too.
    fn event(&mut self, id: &str, now: u64, ttl: u64) -> bool {
        self.events.seen(id.to_owned(), now, ttl)
    }

    fn message(&mut self, conversation: &str, ts: Ts, now: u64, ttl: u64) -> bool {
        self.messages.seen((conversation.to_owned(), ts), now, ttl)
    }
}

/// Keys with the clock time they were last seen. Old keys are pruned when the
/// map outgrows `limit` (then the limit doubles if they are all fresh), so a
/// busy socket does not scan the whole map on every event.
struct Recent<K> {
    at: HashMap<K, u64>,
    limit: usize,
}

const PRUNE_AT: usize = 512;

impl<K> Default for Recent<K> {
    fn default() -> Self {
        Self {
            at: HashMap::new(),
            limit: PRUNE_AT,
        }
    }
}

impl<K: std::hash::Hash + Eq> Recent<K> {
    /// Record `key` at `now`; true when it was seen within `ttl` before.
    fn seen(&mut self, key: K, now: u64, ttl: u64) -> bool {
        let dup = self
            .at
            .insert(key, now)
            .is_some_and(|before| now.saturating_sub(before) < ttl);
        if self.at.len() > self.limit {
            self.at.retain(|_, at| now.saturating_sub(*at) < ttl);
            self.limit = (self.at.len() * 2).max(PRUNE_AT);
        }
        dup
    }
}

// ── envelopes to events ───────────────────────────────────────────────────

/// Is the delivery authorised for this user in this workspace? Slack names who
/// the event was delivered for in `authorizations[0]`; a missing or different
/// user or team is someone else's (another install of the app).
pub fn authorized_for(payload: &Value, user_id: &str, team_id: &str) -> bool {
    let auth = &payload["authorizations"][0];
    auth["user_id"].as_str() == Some(user_id) && auth["team_id"].as_str() == Some(team_id)
}

/// Turn an `events_api` payload into model events. `known` says whether the
/// model already lists a conversation. Bot-authorised deliveries, other event
/// types and the subtypes S1 has no use for come back empty.
pub fn translate(payload: &Value, known: impl Fn(&str) -> bool) -> Vec<SlackEvent> {
    // The deliveries S1 listens to are user-scope: `is_bot: true` is someone
    // else's authorisation.
    if payload["authorizations"][0]["is_bot"].as_bool() == Some(true) {
        return Vec::new();
    }
    let event = &payload["event"];
    if event["type"].as_str() != Some("message") {
        return Vec::new();
    }
    let Some(conversation) = event["channel"].as_str() else {
        return Vec::new();
    };
    let body = match event["subtype"].as_str() {
        None | Some("thread_broadcast") | Some("file_share") | Some("me_message") => {
            Body::New(Message::from_json(event))
        }
        Some("message_changed") => Body::Changed(Message::from_json(&event["message"])),
        Some("message_deleted") => Body::Deleted(event["deleted_ts"].as_str().and_then(Ts::parse)),
        Some(_) => return Vec::new(),
    };
    let conversation = conversation.to_owned();
    let mut out = Vec::new();
    match body {
        Body::New(Some(message)) => {
            if !known(&conversation) {
                out.push(SlackEvent::Opened {
                    kind: kind_of(event, &conversation),
                    conversation: conversation.clone(),
                });
            }
            out.push(SlackEvent::Message {
                conversation,
                message,
            });
        }
        Body::Changed(Some(message)) => out.push(SlackEvent::MessageChanged {
            conversation,
            message,
        }),
        Body::Deleted(Some(ts)) => out.push(SlackEvent::MessageDeleted { conversation, ts }),
        _ => {}
    }
    out
}

enum Body {
    New(Option<Message>),
    Changed(Option<Message>),
    Deleted(Option<Ts>),
}

fn kind_of(event: &Value, conversation: &str) -> ConvKind {
    match event["channel_type"].as_str() {
        Some("im") => ConvKind::Im,
        Some("mpim") => ConvKind::Mpim,
        Some("group") => ConvKind::Private,
        Some("channel") => ConvKind::Public,
        _ => match conversation.as_bytes().first() {
            Some(b'D') => ConvKind::Im,
            Some(b'G') => ConvKind::Private,
            _ => ConvKind::Public,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_are_two_to_thirty_two_seconds_then_five_minutes() {
        let t = SocketTiming::default();
        let secs: Vec<u64> = (0..7).map(|n| delay_after(n, &t).as_secs()).collect();
        assert_eq!(secs, [2, 4, 8, 16, 32, 300, 300]);
    }

    #[test]
    fn slack_socket_hosts_are_accepted() {
        for u in [
            "wss://wss-primary.slack.com/link/?ticket=abc&app_id=A1",
            "wss://wss-backup.slack.com/link/?ticket=abc",
            "wss://WSS-PRIMARY.Slack.COM/link/?ticket=abc",
            "wss://a.b.slack.com/link/",
        ] {
            assert!(socket_url_ok(u, false).is_some(), "{u}");
        }
    }

    #[test]
    fn hostile_socket_urls_are_refused_with_and_without_the_test_loopback() {
        for u in [
            "wss://evilslack.com/link/",
            "wss://slack.com/link/",
            "wss://slack.com.evil.example/link/",
            "wss://wss-primary.slack.com.evil.example/link/",
            "wss://wss-primary.slack.com./link/",
            "wss://wss-primary.slack.com@evil.example/link/",
            "wss://user:pw@wss-primary.slack.com/link/",
            "wss://wss-primary.slack.com:8443/link/",
            "wss://wss-primary.slack.com:443@evil.example/link/",
            "ws://wss-primary.slack.com/link/",
            "wss://wss-primary.sl\u{0430}ck.com/link/",
            "wss://.slack.com/link/",
            "wss://a..slack.com/link/",
            "wss://34.1.1.1/link/",
            "wss://127.0.0.1/link/",
            "https://wss-primary.slack.com/link/",
            "ws://127.0.0.1@localhost:9/link/",
            "ws://localhost:9/link/",
            "ws://127.0.0.1.evil.example:9/link/",
            "ws://[::1]:9/link/",
            "not a url",
            "",
        ] {
            assert!(socket_url_ok(u, false).is_none(), "accepted {u}");
            assert!(socket_url_ok(u, true).is_none(), "accepted {u} for tests");
        }
    }

    #[test]
    fn a_loopback_ws_url_is_for_tests_and_has_to_be_asked_for() {
        assert!(!SocketTiming::default().allow_loopback_ws);
        assert!(socket_url_ok("ws://127.0.0.1:4010/link/?ticket=t", false).is_none());
        assert!(socket_url_ok("ws://127.0.0.1:4010/link/?ticket=t", true).is_some());
    }

    #[test]
    fn only_the_signed_in_user_and_team_are_authorised() {
        let p = |user: &str, team: &str| json!({"authorizations": [{"is_bot": false, "user_id": user, "team_id": team}]});
        assert!(authorized_for(&p("U1", "T1"), "U1", "T1"));
        assert!(!authorized_for(&p("U2", "T1"), "U1", "T1"));
        assert!(!authorized_for(&p("U1", "T2"), "U1", "T1"));
        assert!(!authorized_for(&json!({}), "U1", "T1"));
        assert!(!authorized_for(&json!({"authorizations": []}), "U1", "T1"));
        assert!(!authorized_for(
            &json!({"authorizations": [{"user_id": "U1"}]}),
            "U1",
            "T1"
        ));
    }

    #[test]
    fn a_key_seen_again_within_the_ttl_is_a_duplicate_and_old_keys_are_pruned() {
        let mut r: Recent<u32> = Recent::default();
        assert!(!r.seen(1, 0, 100));
        assert!(r.seen(1, 50, 100));
        // seen again at 50: the ttl runs from there
        assert!(r.seen(1, 140, 100));
        assert!(!r.seen(1, 300, 100));
        let mut r: Recent<u32> = Recent::default();
        for k in 0..PRUNE_AT as u32 {
            r.seen(k, 0, 100);
        }
        // one more, long after: the stale ones go
        r.seen(99_999, 10_000, 100);
        assert!(r.at.len() <= 2, "{}", r.at.len());
    }

    #[test]
    fn a_bot_authorised_event_is_ignored() {
        let p = json!({
            "authorizations": [{"is_bot": true}],
            "event": {"type": "message", "channel": "D1", "user": "U1", "text": "x", "ts": "1.1"}
        });
        assert!(translate(&p, |_| true).is_empty());
    }
}
