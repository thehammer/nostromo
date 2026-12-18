//! Shared rig for the Slack source tests: a manual clock, a fake Slack on
//! loopback, an in-memory credential store and helpers that drive the engine
//! one `step()` at a time. No test using it sleeps, reads the wall clock (the
//! one spawn-based test builds its own) or calls the real Slack.
//!
//! Include with
//! `#[path = "support/fake_slack.rs"] mod fake_slack;` and
//! `#[path = "support/slack_source_rig.rs"] mod rig;` in the test crate root.
#![allow(dead_code)]

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use nostromo::data::fred_needs_you::{FredSourceState, NeedsYouKind};
use nostromo::data::power_source::PowerSource;
use nostromo::data::slack::client::{SlackClient, SlackOptions};
use nostromo::data::slack::credentials::{
    MemoryStore, SlackCredentialStore, SlackCredentials, SlackSecret,
};
use nostromo::data::slack::limiter::Clock;
use nostromo::data::slack::model::{Message, Ts};
use nostromo::data::slack::source::{
    ClientFactory, ConversationSummary, SlackCommand, SlackConfig, SlackSource, SlackView,
};
use tokio::sync::{oneshot, watch};

use crate::fake_slack::{
    conversation, ConvKind, FakeConversation, FakeMessage, FakeSlack, APP_TOKEN, USER_TOKEN,
};

/// The generic pacing driver (no Slack types in it), included here so every
/// test crate that has the rig has it, too.
#[path = "spin_guard.rs"]
pub mod spin_guard;
use spin_guard::{Paced, PacingBudget, PacingReport};

/// The manual clock's UTC base (2030-01-01), in seconds.
pub const BASE: u64 = 1_893_456_000;
pub const DAY: u64 = 86_400;

/// A Slack timestamp `n` seconds after the clock's base, in Slack's canonical
/// form (`secs.micros6`).
pub fn ts(n: u64) -> String {
    format!("{}.000100", BASE + n)
}

/// A Slack timestamp at absolute `secs`.
pub fn ts_at(secs: u64) -> String {
    format!("{secs}.000100")
}

pub fn t(n: u64) -> Ts {
    Ts::parse(&ts(n)).expect("a timestamp")
}

pub fn msg(n: u64, user: &str, text: &str) -> FakeMessage {
    FakeMessage::new(&ts(n), user, text)
}

/// The model-side message for `SlackEvent`s.
pub fn model_msg(n: u64, user: &str, text: &str) -> Message {
    Message {
        ts: t(n),
        user: user.into(),
        text: text.into(),
        thread_ts: None,
        reply_count: 0,
        edited: false,
        subtype: None,
        files: vec![],
    }
}

pub fn creds_with(token: &str) -> SlackCredentials {
    SlackCredentials {
        user_token: SlackSecret::new(token.into()),
        app_token: Some(SlackSecret::new(APP_TOKEN.into())),
        team_id: "T0FAKE".into(),
        user_id: "U0ME".into(),
    }
}

pub fn creds() -> SlackCredentials {
    creds_with(USER_TOKEN)
}

pub fn factory(base: String, clock: Clock) -> ClientFactory {
    Arc::new(move |c| {
        SlackClient::new(
            SlackOptions::for_tests(&base)
                .expect("the fake is on loopback")
                .with_clock(clock.clone()),
            c,
        )
    })
}

fn newest_ts(msgs: &[FakeMessage]) -> String {
    msgs.iter()
        .filter(|m| m.thread_ts.is_none())
        .map(|m| m.ts.clone())
        .max_by(|a, b| {
            a.parse::<f64>()
                .unwrap()
                .total_cmp(&b.parse::<f64>().unwrap())
        })
        .unwrap_or_else(|| "0".into())
}

/// A conversation with `msgs`, read up to `last_read` (a Slack ts string).
pub fn seed(
    fake: &FakeSlack,
    id: &str,
    kind: ConvKind,
    name: &str,
    msgs: Vec<FakeMessage>,
    last_read: &str,
) {
    let mut c: FakeConversation = conversation(id, kind, name);
    c.messages = msgs;
    c.last_read = last_read.into();
    fake.add_conversation(c);
}

/// As `seed`, read up to its newest top-level message (nothing unread).
pub fn seed_read(fake: &FakeSlack, id: &str, kind: ConvKind, name: &str, msgs: Vec<FakeMessage>) {
    let read = newest_ts(&msgs);
    seed(fake, id, kind, name, msgs, &read);
}

/// 5 DMs and 40 channels, nothing unread, nothing arriving.
pub fn seed_idle(fake: &FakeSlack) {
    for i in 1..=5u64 {
        seed_read(
            fake,
            &format!("D{i:02}"),
            ConvKind::Im,
            "",
            vec![FakeMessage::new(&ts_at(BASE - DAY + i), "U0PEER", "hi")],
        );
    }
    for i in 1..=40u64 {
        seed_read(
            fake,
            &format!("C{i:02}"),
            ConvKind::Public,
            &format!("chan-{i}"),
            vec![FakeMessage::new(
                &ts_at(BASE - 3 * DAY + i),
                "U0PEER",
                "old",
            )],
        );
    }
}

/// 30 recently active DMs (the whole hot set), 10 of them with an unread
/// message that stays unread, plus 15 quiet channels.
pub fn seed_busy(fake: &FakeSlack) {
    for i in 1..=30u64 {
        let m = FakeMessage::new(&ts_at(BASE - 3_600 + i), "U0PEER", "hi");
        let id = format!("D{i:02}");
        if i <= 10 {
            seed(fake, &id, ConvKind::Im, "", vec![m], "0");
        } else {
            seed_read(fake, &id, ConvKind::Im, "", vec![m]);
        }
    }
    for i in 1..=15u64 {
        seed_read(
            fake,
            &format!("C{i:02}"),
            ConvKind::Public,
            &format!("chan-{i}"),
            vec![FakeMessage::new(
                &ts_at(BASE - 3 * DAY + i),
                "U0PEER",
                "old",
            )],
        );
    }
}

/// Options of a [`Rig`].
#[derive(Default, Clone)]
pub struct Opts {
    pub battery: bool,
    pub state_file: bool,
    pub wake: Option<watch::Receiver<u64>>,
    pub store: Option<Arc<dyn SlackCredentialStore>>,
}

pub struct Rig {
    pub fake: FakeSlack,
    pub clock: Clock,
    pub src: SlackSource,
    pub rx: watch::Receiver<SlackView>,
    pub store: Arc<dyn SlackCredentialStore>,
    pub battery: Arc<AtomicBool>,
    pub dir: tempfile::TempDir,
    opts: Opts,
}

fn build(
    fake: &FakeSlack,
    clock: &Clock,
    store: &Arc<dyn SlackCredentialStore>,
    battery: &Arc<AtomicBool>,
    state_path: Option<std::path::PathBuf>,
    wake: Option<watch::Receiver<u64>>,
) -> (SlackSource, watch::Receiver<SlackView>) {
    let mut cfg = SlackConfig::new(clock.clone());
    cfg.power = PowerSource::Fixed(battery.clone());
    cfg.state_path = state_path;
    cfg.wake = wake;
    SlackSource::new(store.clone(), factory(fake.base_url(), clock.clone()), cfg)
}

impl Rig {
    pub async fn new(fake: FakeSlack) -> Rig {
        Rig::with(fake, Opts::default()).await
    }

    pub async fn with(fake: FakeSlack, opts: Opts) -> Rig {
        let clock = Clock::manual();
        let store: Arc<dyn SlackCredentialStore> = match &opts.store {
            Some(s) => s.clone(),
            None => {
                let s = MemoryStore::new();
                s.save(&creds()).unwrap();
                Arc::new(s)
            }
        };
        let battery = Arc::new(AtomicBool::new(opts.battery));
        let dir = tempfile::tempdir().expect("tempdir");
        let state_path = opts
            .state_file
            .then(|| dir.path().join("fred").join("slack-local.json"));
        let (src, rx) = build(
            &fake,
            &clock,
            &store,
            &battery,
            state_path,
            opts.wake.clone(),
        );
        Rig {
            fake,
            clock,
            src,
            rx,
            store,
            battery,
            dir,
            opts,
        }
    }

    pub fn state_path(&self) -> std::path::PathBuf {
        self.dir.path().join("fred").join("slack-local.json")
    }

    /// Drop the engine and build a new one on the same state file, store, fake
    /// and clock: a daemon restart.
    pub fn restart(&mut self) {
        let state_path = self.opts.state_file.then(|| self.state_path());
        let (src, rx) = build(
            &self.fake,
            &self.clock,
            &self.store,
            &self.battery,
            state_path,
            self.opts.wake.clone(),
        );
        self.src = src;
        self.rx = rx;
    }

    pub fn view(&self) -> SlackView {
        self.rx.borrow().clone()
    }

    pub fn state(&self) -> FredSourceState {
        self.rx.borrow().input.status.state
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

    pub fn conv(&self, id: &str) -> ConversationSummary {
        self.rx
            .borrow()
            .conversations
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("the view has no conversation {id}"))
            .clone()
    }

    pub fn has_conv(&self, id: &str) -> bool {
        self.rx.borrow().conversations.iter().any(|c| c.id == id)
    }

    pub async fn step(&mut self) {
        self.src.step().await;
    }

    /// Step (without moving the clock) until nothing is due now: catch-up is
    /// finished and no tick is waiting. Capped.
    pub async fn settle(&mut self) {
        for _ in 0..600 {
            self.src.step().await;
            if self.src.next_due() > Duration::ZERO {
                return;
            }
        }
        panic!("the source never settled (state {:?})", self.state());
    }

    /// Step until the state is not `CatchingUp` (clock still). Capped.
    pub async fn until_not_catching_up(&mut self) {
        for _ in 0..600 {
            if self.state() != FredSourceState::CatchingUp {
                return;
            }
            self.src.step().await;
        }
        panic!("still catching up after 600 steps");
    }

    /// Move the clock `total` seconds forward in `every`-second steps, running
    /// the engine after each.
    pub async fn run_for(&mut self, total: u64, every: u64) {
        for _ in 0..(total / every) {
            self.clock.advance(Duration::from_secs(every));
            self.src.step().await;
        }
    }

    /// A minute (a polling tick on power).
    pub async fn minute(&mut self) {
        self.run_for(60, 5).await;
    }

    pub async fn messages(
        &mut self,
        conversation: &str,
        thread: Option<Ts>,
        before: Option<Ts>,
        limit: usize,
    ) -> Vec<Message> {
        let (tx, rx) = oneshot::channel();
        self.src
            .handle(SlackCommand::Messages {
                conversation: conversation.into(),
                thread,
                before,
                limit,
                reply: tx,
            })
            .await;
        rx.await.expect("the source answered")
    }

    pub fn now_ms(&self) -> u64 {
        self.clock.now_ms()
    }

    /// Run `total` simulated seconds in `every`-second steps and count what
    /// reached the fake.
    pub async fn meter(&mut self, total: u64, every: u64) -> Meter {
        let mut prev = counts(&self.fake);
        let start = prev;
        let mut buckets: std::collections::HashMap<(u64, usize), usize> = Default::default();
        for _ in 0..(total / every) {
            self.clock.advance(Duration::from_secs(every));
            self.src.step().await;
            let now = counts(&self.fake);
            let minute = self.clock.now_ms() / 60_000;
            for i in 0..METHODS.len() {
                *buckets.entry((minute, i)).or_default() += now[i] - prev[i];
            }
            prev = now;
        }
        let mut per_method = [0usize; 12];
        for i in 0..METHODS.len() {
            per_method[i] = prev[i] - start[i];
        }
        let (worst_idx, worst_minute) = buckets
            .iter()
            .map(|((_, i), n)| (*i, *n))
            .max_by_key(|(_, n)| *n)
            .unwrap_or((0, 0));
        Meter {
            total: per_method.iter().sum(),
            per_method,
            worst_method: METHODS[worst_idx],
            worst_per_minute: worst_minute,
        }
    }
}

/// The pacing driver's view of the Slack engine: its own `loop_wait` and
/// `next_due`, the view's `watch` channel for publishes and the fake's request
/// counters. The clock is the rig's manual one.
struct SlackPaced<'a> {
    src: &'a mut SlackSource,
    clock: &'a Clock,
    fake: &'a FakeSlack,
    rx: watch::Receiver<SlackView>,
    published: usize,
    /// A run of zero-wait turns that began in `CatchingUp`. The view leaves
    /// `CatchingUp` once the priority conversations are read, but the engine
    /// goes on reading the rest in zero-wait chunks until the queue is empty,
    /// so such a run may go on (the budget's `max_zero_wait_run` bounds it).
    in_catch_up_run: bool,
    /// The last step moved the manual clock itself (the rate limiter waiting
    /// for tokens), so deadlines that fell inside that wait are due at once.
    /// A spin never does this: it advances no time.
    step_took_time: bool,
}

impl Paced for SlackPaced<'_> {
    async fn step(&mut self) {
        let before = self.clock.now_ms();
        self.src.step().await;
        self.step_took_time = self.clock.now_ms() > before;
        // `step` always publishes; a publish is a `send_replace`, which marks
        // the receiver changed (`has_changed` is once per step at most).
        if self.rx.has_changed().unwrap_or(false) {
            self.published += 1;
            self.rx.borrow_and_update();
        }
        if !self.due_now() {
            self.in_catch_up_run = false;
        } else if self.rx.borrow().input.status.state == FredSourceState::CatchingUp {
            self.in_catch_up_run = true;
        }
    }

    fn wait(&self) -> Duration {
        self.src.loop_wait()
    }

    fn due_now(&self) -> bool {
        self.src.next_due() == Duration::ZERO
    }

    fn now(&self) -> Duration {
        Duration::from_millis(self.clock.now_ms())
    }

    fn advance(&mut self, by: Duration) {
        self.clock.advance(by);
    }

    fn publishes(&mut self) -> usize {
        self.published
    }

    fn requests(&mut self) -> usize {
        total_requests(self.fake)
    }

    fn zero_wait_allowed(&self) -> bool {
        self.in_catch_up_run || self.step_took_time
    }
}

impl Rig {
    /// Drive the engine as `run_loop` does for `sim` of simulated time: step,
    /// ask `loop_wait()`, advance the manual clock by exactly that, repeat.
    /// Returns what it spent; call `spin_guard::assert_within` on it. The
    /// budget's own `sim` is overridden by `sim`.
    pub async fn pace(&mut self, sim: Duration, budget: PacingBudget) -> PacingReport {
        let budget = PacingBudget { sim, ..budget };
        let mut rx = self.rx.clone();
        rx.borrow_and_update();
        let mut paced = SlackPaced {
            src: &mut self.src,
            clock: &self.clock,
            fake: &self.fake,
            rx,
            published: 0,
            in_catch_up_run: false,
            step_took_time: false,
        };
        spin_guard::drive(&mut paced, &budget).await
    }
}

/// The twelve methods the client can call.
pub const METHODS: [&str; 12] = [
    "auth.test",
    "auth.revoke",
    "users.conversations",
    "conversations.info",
    "conversations.history",
    "conversations.replies",
    "conversations.mark",
    "users.info",
    "usergroups.list",
    "team.info",
    "emoji.list",
    "apps.connections.open",
];

pub fn counts(fake: &FakeSlack) -> [usize; 12] {
    let mut out = [0usize; 12];
    for (i, m) in METHODS.iter().enumerate() {
        out[i] = fake.requests(m);
    }
    out
}

pub fn total_requests(fake: &FakeSlack) -> usize {
    counts(fake).iter().sum()
}

#[derive(Debug, Clone)]
pub struct Meter {
    pub total: usize,
    pub per_method: [usize; 12],
    /// The method with the most requests in one simulated minute, and how many.
    pub worst_method: &'static str,
    pub worst_per_minute: usize,
}

impl Meter {
    pub fn describe(&self) -> String {
        let parts: Vec<String> = METHODS
            .iter()
            .zip(self.per_method.iter())
            .filter(|(_, n)| **n > 0)
            .map(|(m, n)| format!("{m}={n}"))
            .collect();
        format!(
            "total {} ({}); busiest minute {} of {}",
            self.total,
            parts.join(", "),
            self.worst_per_minute,
            self.worst_method
        )
    }
}
