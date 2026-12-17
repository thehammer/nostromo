//! Rig for the Socket Mode (S1c) tests: the Slack engine and the live channel
//! running as two spawned tasks against the fake Slack, on ONE manual clock.
//!
//! Time. The clock (`Clock::manual()`) is shared by the engine, the HTTP client
//! and the channel, so a test "advances time" with [`Live::tick`] (one simulated
//! second, then a few real milliseconds for the I/O to settle). The I/O itself
//! (the loopback WebSocket and HTTP fakes, the 1 ms engine pump, the channel's
//! 2 ms look at the clock) runs in real time. There is no `tokio::time::pause`:
//! it would fire the HTTP client's request timeout against the fake.
//!
//! The channel's own client has its own limiter: `apps.connections.open` is a
//! Tier-1 method (one a minute), and a manual-clock wait in the limiter jumps
//! the clock forward at once. So tests assert on `fake.opens()` and on states,
//! never on exact clock reads after a reconnect.
//!
//! Include with `#[path = "support/slack_socket_rig.rs"] mod live;` after
//! `fake_slack` and `slack_source_rig` (as `rig`).
#![allow(dead_code)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nostromo::data::fred_needs_you::{FredSourceState, NeedsYouKind};
use nostromo::data::power_source::PowerSource;
use nostromo::data::slack::credentials::{MemoryStore, SlackCredentialStore, SlackCredentials};
use nostromo::data::slack::limiter::Clock;
use nostromo::data::slack::model::{Message, Ts};
use nostromo::data::slack::socket::{LiveLink, SocketChannel, SocketTiming};
use nostromo::data::slack::source::{
    ConversationSummary, LiveOffReason, RefreshReason, SlackCommand, SlackConfig, SlackSource,
    SlackView,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::fake_slack::FakeSlack;
use crate::rig::{creds, factory};

/// Real milliseconds a simulated second is given to settle.
pub const SETTLE_MS: u64 = 8;

/// Production timing but for the two things tests must control: no jitter (so
/// the exact delays can be asserted) and a short real-time look at the manual
/// clock. Every clock-based duration (hello 10 s, read deadline 60 s, backoff
/// 2/4/8/16/32 s, then 300 s) stays at its production value.
pub fn fast_timing() -> SocketTiming {
    SocketTiming {
        jitter: 0.0,
        manual_poll: Duration::from_millis(2),
        allow_loopback_ws: true,
        ..SocketTiming::default()
    }
}

#[derive(Default, Clone)]
pub struct Opts {
    /// On battery (polling ticks every 120 s instead of 60 s).
    pub battery: bool,
    /// The sign-in the engine and the channel's client use (default: the rig's).
    pub creds: Option<SlackCredentials>,
    /// The engine's per-iteration deadline, real time (default: production).
    pub iteration_timeout: Option<Duration>,
}

pub struct Live {
    pub fake: FakeSlack,
    pub clock: Clock,
    pub rx: watch::Receiver<SlackView>,
    pub cmd: mpsc::Sender<SlackCommand>,
    wake_tx: watch::Sender<u64>,
    wake_rx: watch::Receiver<u64>,
    retry_rx: watch::Receiver<u64>,
    creds: SlackCredentials,
    /// Send a ping frame at every simulated step, as Slack does, so a quiet
    /// socket is not taken for dead. A silent fake ignores it.
    pub keepalive: bool,
    /// Every distinct state the engine published, in order, noted by the
    /// engine's own task right after each command and step (see [`pump`]).
    journal: Journal,
    engine: JoinHandle<()>,
    channel: Option<JoinHandle<()>>,
}

type Journal = Arc<Mutex<Vec<FredSourceState>>>;

/// Append the view's state to `journal` when it differs from the last one.
fn note(journal: &Journal, rx: &watch::Receiver<SlackView>) {
    let state = rx.borrow().input.status.state;
    let mut seen = journal.lock().unwrap();
    if seen.last() != Some(&state) {
        seen.push(state);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.engine.abort();
        if let Some(c) = &self.channel {
            c.abort();
        }
    }
}

/// The engine's task. The engine publishes on a `watch` channel, which keeps
/// only the latest value: an observer that waits for `changed()` misses a state
/// that was replaced before it ran. So the journal is written here, straight
/// after each call that can publish, before anything else can.
async fn pump(
    mut src: SlackSource,
    mut cmds: mpsc::Receiver<SlackCommand>,
    rx: watch::Receiver<SlackView>,
    journal: Journal,
) {
    loop {
        tokio::select! {
            cmd = cmds.recv() => match cmd {
                Some(c) => {
                    src.handle(c).await;
                    note(&journal, &rx);
                }
                None => return,
            },
            _ = tokio::time::sleep(Duration::from_millis(1)) => {}
        }
        src.step().await;
        note(&journal, &rx);
    }
}

/// Poll `cond` in real time until it holds or `max_ms` passed.
pub async fn until(mut cond: impl FnMut() -> bool, max_ms: u64) -> bool {
    let end = Instant::now() + Duration::from_millis(max_ms);
    loop {
        if cond() {
            return true;
        }
        if Instant::now() >= end {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

pub async fn real_ms(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

impl Live {
    /// The engine only (polling), with the first catch-up done. The channel is
    /// not started: see [`Live::start_channel`].
    pub async fn engine(fake: FakeSlack, opts: Opts) -> Live {
        let clock = Clock::manual();
        let creds = opts.creds.clone().unwrap_or_else(creds);
        let store = MemoryStore::new();
        store.save(&creds).unwrap();
        let store: Arc<dyn SlackCredentialStore> = Arc::new(store);
        let (power, _flag) = PowerSource::fixed(opts.battery);
        let (wake_tx, wake_rx) = watch::channel(0u64);
        let mut cfg = SlackConfig::new(clock.clone());
        cfg.power = power;
        cfg.wake = Some(wake_rx.clone());
        if let Some(d) = opts.iteration_timeout {
            cfg.timing.supervision.iteration_timeout = d;
        }
        let (src, rx) = SlackSource::new(store, factory(fake.base_url(), clock.clone()), cfg);
        let retry_rx = src.subscribe_retry();
        let (cmd, cmd_rx) = mpsc::channel(32);
        let journal: Journal = Arc::new(Mutex::new(Vec::new()));
        note(&journal, &rx);
        let engine = tokio::spawn(pump(src, cmd_rx, rx.clone(), journal.clone()));
        let live = Live {
            fake,
            clock,
            rx,
            cmd,
            wake_tx,
            wake_rx,
            retry_rx,
            creds,
            keepalive: true,
            journal,
            engine,
            channel: None,
        };
        let ready = until(|| live.state() == FredSourceState::Checked, 8_000).await;
        assert!(
            ready,
            "the engine never finished its first catch-up (state {:?})",
            live.state()
        );
        live
    }

    /// Run the live channel (as production does, minus the supervisor).
    pub fn start_channel(&mut self, timing: SocketTiming) {
        let client = Arc::new((factory(self.fake.base_url(), self.clock.clone()))(
            self.creds.clone(),
        ));
        let link = LiveLink {
            cmd: self.cmd.clone(),
            view: self.rx.clone(),
            retry: self.retry_rx.clone(),
        };
        let wake = Some(self.wake_rx.clone());
        let clock = self.clock.clone();
        self.channel = Some(tokio::spawn(SocketChannel::run(
            client, link, wake, timing, clock, None,
        )));
    }

    /// Engine, channel, and wait for the first `Live`.
    pub async fn up(fake: FakeSlack) -> Live {
        Live::up_with(fake, Opts::default()).await
    }

    pub async fn up_with(fake: FakeSlack, opts: Opts) -> Live {
        let mut live = Live::engine(fake, opts).await;
        live.start_channel(fast_timing());
        let ok = until(|| live.state() == FredSourceState::Live, 8_000).await;
        assert!(
            ok,
            "the channel never went Live (state {:?}, opens {}, connections {}, requests {:?})",
            live.state(),
            live.fake.opens(),
            live.fake.connections(),
            crate::rig::METHODS
                .iter()
                .zip(crate::rig::counts(&live.fake))
                .filter(|(_, n)| *n > 0)
                .collect::<Vec<_>>()
        );
        live
    }

    /// The engine task ends: its view sender and command receiver drop.
    pub fn kill_engine(&self) {
        self.engine.abort();
    }

    /// Has the channel task ended (never started counts as ended)?
    pub fn channel_finished(&self) -> bool {
        self.channel.as_ref().is_none_or(|c| c.is_finished())
    }

    // ── what the view says ────────────────────────────────────────────────

    pub fn view(&self) -> SlackView {
        self.rx.borrow().clone()
    }

    pub fn state(&self) -> FredSourceState {
        self.rx.borrow().input.status.state
    }

    pub fn live_reason(&self) -> Option<LiveOffReason> {
        self.rx.borrow().live_reason
    }

    /// `(id, kind)` of every Needs-you row, sorted by id.
    pub fn rows(&self) -> Vec<(String, NeedsYouKind)> {
        let mut rows: Vec<(String, NeedsYouKind)> = self
            .rx
            .borrow()
            .input
            .rows
            .iter()
            .map(|r| (r.id.clone(), r.kind))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        rows
    }

    pub fn has_row(&self, id: &str) -> bool {
        self.rx.borrow().input.rows.iter().any(|r| r.id == id)
    }

    pub fn row_title(&self, id: &str) -> Option<String> {
        self.rx
            .borrow()
            .input
            .rows
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.title.clone())
    }

    pub fn conv(&self, id: &str) -> Option<ConversationSummary> {
        self.rx
            .borrow()
            .conversations
            .iter()
            .find(|c| c.id == id)
            .cloned()
    }

    // ── what the operator and the machine can do ──────────────────────────

    /// The machine woke.
    pub fn wake(&self) {
        self.wake_tx.send_modify(|n| *n += 1);
    }

    /// The operator pressed Retry.
    pub async fn retry(&self) {
        self.cmd
            .send(SlackCommand::Refresh(RefreshReason::Retry))
            .await
            .expect("the engine is running");
    }

    pub async fn messages(
        &self,
        conversation: &str,
        thread: Option<Ts>,
        before: Option<Ts>,
        limit: usize,
    ) -> Vec<Message> {
        let (tx, rx) = oneshot::channel();
        self.cmd
            .send(SlackCommand::Messages {
                conversation: conversation.into(),
                thread,
                before,
                limit,
                reply: tx,
            })
            .await
            .expect("the engine is running");
        tokio::time::timeout(Duration::from_secs(5), rx)
            .await
            .expect("the engine answered in time")
            .expect("the engine answered")
    }

    // ── time ──────────────────────────────────────────────────────────────

    /// Move the clock `secs`, ping the socket, and give the I/O a moment.
    pub async fn tick(&self, secs: u64) {
        self.clock.advance(Duration::from_secs(secs));
        if self.keepalive {
            self.fake.ping();
        }
        real_ms(SETTLE_MS).await;
    }

    /// `secs` simulated seconds, one tick each.
    pub async fn advance(&self, secs: u64) {
        for _ in 0..secs {
            self.tick(1).await;
        }
    }

    /// `total` simulated seconds in `step`-second ticks.
    pub async fn advance_by(&self, total: u64, step: u64) {
        for _ in 0..(total / step) {
            self.tick(step).await;
        }
    }

    /// Tick one simulated second at a time until `cond` holds; the number of
    /// ticks it took, or `None` when `max_secs` passed without it.
    pub async fn advance_until(&self, cond: impl FnMut() -> bool, max_secs: u64) -> Option<u64> {
        self.advance_until_by(cond, max_secs, 1).await
    }

    pub async fn advance_until_by(
        &self,
        mut cond: impl FnMut() -> bool,
        max_secs: u64,
        step: u64,
    ) -> Option<u64> {
        let mut spent = 0;
        while spent < max_secs {
            self.tick(step).await;
            spent += step;
            let patience = if spent >= max_secs { 400 } else { 8 };
            if until(&mut cond, patience).await {
                return Some(spent);
            }
        }
        None
    }

    // ── watching ──────────────────────────────────────────────────────────

    /// Record every distinct state the engine publishes from now on (and the
    /// one it is in now). Lossless: see [`pump`].
    pub fn record(&self) -> StateLog {
        let from = self.journal.lock().unwrap().len().saturating_sub(1);
        StateLog {
            journal: self.journal.clone(),
            from: Mutex::new(from),
        }
    }
}

pub struct StateLog {
    journal: Journal,
    from: Mutex<usize>,
}

impl StateLog {
    pub fn states(&self) -> Vec<FredSourceState> {
        let from = *self.from.lock().unwrap();
        self.journal.lock().unwrap()[from..].to_vec()
    }

    pub fn saw(&self, s: FredSourceState) -> bool {
        self.states().contains(&s)
    }

    /// Forget what was seen so far.
    pub fn clear(&self) {
        *self.from.lock().unwrap() = self.journal.lock().unwrap().len();
    }
}
