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
//!   a wake, which reset the count. A drop after a healthy session and a wake
//!   are not failures.
//! * The socket URL carries a ticket and is never logged, nor is any error that
//!   might quote it. Log lines carry closed words and counts only.
//!
//! The channel reads time from the same [`Clock`] as the source, so a manual
//! test clock drives it.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rand::Rng;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, info};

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
    /// An envelope id (and a message ts) seen again within this is a duplicate.
    pub dedupe_ttl: Duration,
    /// With a manual clock, how often (real time) a wait looks at it.
    pub manual_poll: Duration,
    pub supervision: Supervision,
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
            dedupe_ttl: Duration::from_secs(10 * 60),
            manual_poll: Duration::from_millis(2),
            supervision: Supervision::default(),
        }
    }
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

/// Start the live channel for a running source, under the Fred supervisor.
/// `None` when the credentials carry no app token (Socket Mode is not set up:
/// the source simply keeps polling). The caller keeps the handle; aborting it
/// stops the channel.
pub fn start_live(
    handle: &SlackHandle,
    client: SlackClient,
    creds: &SlackCredentials,
    wake: Option<watch::Receiver<u64>>,
    clock: Clock,
) -> Option<tokio::task::JoinHandle<()>> {
    creds.app_token.as_ref()?;
    let timing = SocketTiming::default();
    let client = Arc::new(client);
    let link = LiveLink::of(handle);
    let supervision = timing.supervision.clone();
    let poll = timing.read_deadline;
    Some(fred_supervisor::supervise(
        "slack-socket",
        poll,
        supervision,
        move |heartbeat| {
            SocketChannel::run(
                client.clone(),
                link.clone(),
                wake.clone(),
                timing.clone(),
                clock.clone(),
                Some(heartbeat),
            )
        },
    ))
}

pub struct SocketChannel;

impl SocketChannel {
    /// Keep the socket up until the task is aborted.
    pub async fn run(
        client: Arc<SlackClient>,
        link: LiveLink,
        wake: Option<watch::Receiver<u64>>,
        timing: SocketTiming,
        clock: Clock,
        heartbeat: Option<Heartbeat>,
    ) {
        let LiveLink { cmd, view, retry } = link;
        let mut ctx = Ctx {
            client,
            cmd,
            view,
            timing,
            clock,
            heartbeat,
            signals: Signals { wake, retry },
            seen: Seen::default(),
            sent_off: None,
        };
        ctx.run().await;
    }
}

// ── the loop ──────────────────────────────────────────────────────────────

struct Ctx {
    client: Arc<SlackClient>,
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
}

impl Ctx {
    async fn run(&mut self) {
        let mut failures: u32 = 0;
        let mut wait: Option<Duration> = None;
        loop {
            self.beat(self.timing.slow_retry);
            if !self.signed_in() {
                self.wait_for_sign_in().await;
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
            match self.establish().await {
                Ok(conn) => {
                    failures = 0;
                    self.sent_off = None;
                    let _ = self.cmd.send(SlackCommand::GoLive).await;
                    info!("slack live channel up");
                    match self.serve(conn).await {
                        End::Wake => {
                            self.tell_off(None).await;
                            debug!("slack live channel closed for a wake");
                        }
                        End::Dropped => {
                            self.tell_off(None).await;
                            debug!("slack live channel dropped");
                            wait = Some(self.wait_after(0));
                        }
                        End::LinkDisabled => {
                            self.tell_off(Some(LiveOffReason::SocketModeOff)).await;
                            info!(reason = "socket_mode_off", "slack live channel off");
                            self.park().await;
                        }
                        End::SignedOut => {}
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
    async fn wait_for_sign_in(&mut self) {
        self.beat(Duration::from_secs(24 * 3600));
        while !self.signed_in() {
            if self.view.changed().await.is_err() {
                std::future::pending::<()>().await;
            }
        }
    }

    async fn tell_off(&mut self, reason: Option<LiveOffReason>) {
        if self.sent_off != Some(reason) {
            self.sent_off = Some(reason);
            let _ = self.cmd.send(SlackCommand::LiveOff(reason)).await;
        }
    }

    /// Wait for a retry or a wake (the operator can fix the cause meanwhile).
    async fn park(&mut self) {
        self.beat(Duration::from_secs(24 * 3600));
        self.signals.next().await;
    }

    /// Sleep `d` on the shared clock; `Some` when a retry or wake cut it short.
    async fn sleep_or_signal(&mut self, d: Duration) -> Option<Signal> {
        self.beat(d);
        let until = self.clock.now_ms() + d.as_millis() as u64;
        tokio::select! {
            () = wait_until(&self.clock, until, self.timing.manual_poll) => None,
            s = self.signals.next() => Some(s),
        }
    }

    // ── opening ───────────────────────────────────────────────────────────

    /// `apps.connections.open`, the WebSocket and `hello`.
    async fn establish(&mut self) -> Result<Conn, OpenFailure> {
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
        // The URL carries a ticket: it goes to the connector and nowhere else.
        if !(opened.url.starts_with("wss://") || opened.url.starts_with("ws://127.0.0.1")) {
            return Err(OpenFailure::Other(Duration::ZERO));
        }
        let ws = match tokio::time::timeout(
            self.timing.connect_timeout,
            tokio_tungstenite::connect_async(opened.url.as_str()),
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

    // ── serving ───────────────────────────────────────────────────────────

    async fn serve(&mut self, mut conn: Conn) -> End {
        let read_ms = self.timing.read_deadline.as_millis() as u64;
        loop {
            self.beat(self.timing.read_deadline);
            let dead_at = conn.last_frame + read_ms;
            let event = tokio::select! {
                biased;
                s = self.signals.next() => Event::Signal(s),
                r = self.view.changed() => Event::View(r.is_ok()),
                () = wait_until(&self.clock, dead_at, self.timing.manual_poll) => Event::Silent,
                f = conn.ws.next() => Event::Frame(f),
            };
            let frame = match event {
                Event::Signal(Signal::Wake) => {
                    close(conn).await;
                    return End::Wake;
                }
                Event::Signal(Signal::Retry) => continue,
                Event::View(open) => {
                    if open && !self.signed_in() {
                        close(conn).await;
                        return End::SignedOut;
                    }
                    continue;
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
            match msg {
                WsMessage::Text(text) => match self.handle_text(&mut conn, &text).await {
                    Flow::Continue => {}
                    Flow::Handoff => match self.establish().await {
                        Ok(next) => {
                            let old = std::mem::replace(&mut conn, next);
                            close(old).await;
                            debug!("slack live channel handed over to a new connection");
                        }
                        Err(_) => {
                            close(conn).await;
                            return End::Dropped;
                        }
                    },
                    Flow::LinkDisabled => {
                        close(conn).await;
                        return End::LinkDisabled;
                    }
                    Flow::Broken => return End::Dropped,
                },
                WsMessage::Ping(d) => {
                    if conn.ws.send(WsMessage::Pong(d)).await.is_err() {
                        return End::Dropped;
                    }
                }
                WsMessage::Close(_) => return End::Dropped,
                _ => {}
            }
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
        let ack = json!({ "envelope_id": id }).to_string();
        if conn.ws.send(WsMessage::Text(ack)).await.is_err() {
            return Flow::Broken;
        }
        if v["type"].as_str() != Some("events_api") {
            return Flow::Continue;
        }
        let now = self.clock.now_ms();
        let ttl = self.timing.dedupe_ttl.as_millis() as u64;
        if self.seen.envelope(id, now, ttl) {
            debug!("slack live: duplicate envelope");
            return Flow::Continue;
        }
        let events = {
            let view = self.view.borrow();
            translate(&v["payload"], |c| {
                view.conversations.iter().any(|x| x.id == c)
            })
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
            if self.cmd.try_send(SlackCommand::Event(e)).is_err() {
                self.seen.need_resync = true;
            }
        }
        if self.seen.need_resync
            && self
                .cmd
                .try_send(SlackCommand::Event(SlackEvent::Resync))
                .is_ok()
        {
            self.seen.need_resync = false;
        }
        Flow::Continue
    }
}

enum Event {
    Signal(Signal),
    View(bool),
    Silent,
    Frame(Option<Result<WsMessage, tokio_tungstenite::tungstenite::Error>>),
}

enum Flow {
    Continue,
    Handoff,
    LinkDisabled,
    Broken,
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

/// What was seen lately: envelope ids and message timestamps, by clock time.
#[derive(Default)]
struct Seen {
    envelopes: HashMap<String, u64>,
    messages: HashMap<(String, Ts), u64>,
    /// An event could not be queued: a resync is owed.
    need_resync: bool,
}

impl Seen {
    /// Record an envelope id; true when it was already seen within `ttl`.
    fn envelope(&mut self, id: &str, now: u64, ttl: u64) -> bool {
        self.envelopes.retain(|_, at| now.saturating_sub(*at) < ttl);
        self.envelopes.insert(id.to_owned(), now).is_some()
    }

    fn message(&mut self, conversation: &str, ts: Ts, now: u64, ttl: u64) -> bool {
        self.messages.retain(|_, at| now.saturating_sub(*at) < ttl);
        self.messages
            .insert((conversation.to_owned(), ts), now)
            .is_some()
    }
}

// ── envelopes to events ───────────────────────────────────────────────────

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
    fn a_bot_authorised_event_is_ignored() {
        let p = json!({
            "authorizations": [{"is_bot": true}],
            "event": {"type": "message", "channel": "D1", "user": "U1", "text": "x", "ts": "1.1"}
        });
        assert!(translate(&p, |_| true).is_empty());
    }
}
