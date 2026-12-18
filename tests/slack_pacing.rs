//! Pacing of Fred's Slack engine: drive it exactly as `run_loop` does (step,
//! then `loop_wait()`, then sleep that long) for ten simulated minutes per
//! mode, and bound loop turns, published views and API requests.
//!
//! Why. On 2026-12-17 the engine spun in Live (Reconcile) mode: `next_due()`
//! kept reporting a deadline that `run_due()` never advanced, so the loop
//! waited the floor (then 1 ms, now 50 ms) and published the view every turn.
//! `slack_source.rs` advances its clock by a fixed cadence, so it could not see
//! that. Here the clock only moves by what the engine itself asks for.
//!
//! The invariant, checked after every step: `next_due() > 0` unless the state
//! is `CatchingUp` (which works through chunks back to back), and no more than
//! `max_zero_wait_run` such turns in a row. Also after every step: the loop's
//! wait is never zero and never below the loop floor (`MIN_LOOP_WAIT`).
//!
//! A step that itself moves the manual clock (the rate limiter waiting for
//! tokens) leaves deadlines due that fell inside the wait; that is allowed for
//! one turn, since a spin never advances time. A run of zero-wait turns is
//! bounded by `zero_wait_run` either way.
//!
//! Determinism: the manual clock, never `start_paused` (a paused tokio clock
//! fires the client's request timeout against the HTTP fake). No sleeps, no
//! wall clock, no real Slack.
//!
//! Each case's bounds sit next to what the current engine measured. Requests
//! are the hourly budgets of `slack_source.rs` (section 6) scaled to ten
//! minutes and rounded up; turns and publishes are about twice the measured
//! value (and far under one turn per simulated second).
//!
//! # Covered by J3 (the engine pacing hardening)
//!
//! Before J3 these modes spun or churned. They were run on the engine as of
//! #776/#780 and recorded here as the "before"; the cases below now pin the
//! fixed behaviour. Every "before" tripped the zero-wait invariant at turn 2,
//! simulated second 60.
//!
//! | Case | What went wrong | Before, in 10 simulated minutes (healthy: 10 turns, 10 publishes) |
//! |---|---|---|
//! | Network down (`go_down()` after settling), Polling and Reconcile | `last_user_ok` moves only on success, so once `auth_heartbeat` (60 s) had passed `run_due` sent a failing `auth.test` every turn and `next_due` stayed 0 | 407 turns, 407 publishes, 416 requests (Reconcile; 415 was a mis-count) |
//! | Rate-limited (`rate_limit_all(30)` after settling), Polling and Reconcile | the same heartbeat deadline was never advanced, and the failing call is held back by the limiter, so it was a pure spin at the 1 ms floor | 540 000 turns, 540 000 publishes, 22 requests (Reconcile; 27 was a mis-count) |
//! | `Phase::Active` with no client | cannot be reached through the public API: `load_credentials` sets both together, and `CredentialsChanged` / `drop_content` leave `Active`. Covered by the in-module test at the bottom of `src/data/slack/source.rs` | none |
//!
//! The fixes these cases pin: the loop floor is 50 ms; a heartbeat
//! (`auth.test`) is due when `now >= max(last_user_ok + interval, next_heartbeat)`
//! and an attempt moves `next_heartbeat` on (backing off 60, 120, 240, 480 s,
//! at most 10 minutes, while it fails; any success starts over); `next_due`
//! never reports "now" for a source that is `Active` without a client; and a
//! step that leaves the view as it was publishes nothing.
//!
//! The recovery cases (`come_back()`, `clear_rate_limit()`) run the engine the
//! same way and bound how long it takes to be healthy again, and that the
//! heartbeat is back to its 60 s interval rather than the backed-off one.
//!
//! The last cases (`driver_*`) test the driver itself with toy engines that
//! have no Slack in them: a driver that cannot fail is no guard.

use std::time::Duration;

use nostromo::data::fred_needs_you::FredSourceState;
use nostromo::data::slack::credentials::{MemoryStore, SlackCredentialStore};
use nostromo::data::slack::source::{RefreshReason, SlackCommand, SlackMode, MIN_LOOP_WAIT};
use tokio::sync::watch;

#[path = "support/fake_slack.rs"]
mod fake_slack;
#[path = "support/slack_source_rig.rs"]
mod rig;

use fake_slack::{ConvKind, FakeMessage, FakeSlack};
use rig::spin_guard::{assert_within, drive, Paced, PacingBudget, PacingReport};
use rig::{seed_busy, seed_idle, seed_read, ts_at, Opts, Rig, BASE, DAY};

const SIM: Duration = Duration::from_secs(600);

/// What a case may spend in ten simulated minutes.
struct Caps {
    turns: usize,
    publishes: usize,
    requests: usize,
    zero_wait_run: usize,
}

/// A case that is never due right after a step (at most two zero-wait turns in
/// a row, when a step's own limiter wait made deadlines pass).
const fn caps(turns: usize, publishes: usize, requests: usize) -> Caps {
    Caps {
        turns,
        publishes,
        requests,
        zero_wait_run: 2,
    }
}

fn budget(c: &Caps) -> PacingBudget {
    PacingBudget {
        sim: SIM,
        max_turns: c.turns,
        max_publishes: c.publishes,
        max_requests: c.requests,
        max_zero_wait_run: c.zero_wait_run,
    }
}

/// Pace `rig` for `SIM` and fail on the first violation. Prints the measured
/// values (visible with `--nocapture`).
async fn pace(label: &str, rig: &mut Rig, c: &Caps) -> PacingReport {
    pace_for(label, rig, SIM, c).await
}

async fn pace_for(label: &str, rig: &mut Rig, sim: Duration, c: &Caps) -> PacingReport {
    let b = budget(c);
    let r = rig.pace(sim, b).await;
    let methods: Vec<String> = rig::METHODS
        .iter()
        .zip(rig::counts(&rig.fake))
        .filter(|(_, n)| *n > 0)
        .map(|(m, n)| format!("{m}={n}"))
        .collect();
    eprintln!(
        "[pace] {label}: turns={} publishes={} requests={} zero_wait_run={} simulated={}s (all requests since the start: {})",
        r.turns,
        r.publishes,
        r.requests,
        r.longest_zero_wait_run,
        r.simulated.as_secs(),
        methods.join(" ")
    );
    assert_within(label, &r, &b);
    r
}

async fn settled(seed: fn(&FakeSlack), battery: bool) -> Rig {
    let fake = FakeSlack::start().await;
    seed(&fake);
    let mut rig = Rig::with(
        fake,
        Opts {
            battery,
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    assert_eq!(rig.state(), FredSourceState::Checked);
    // Let the rate limiter's per-minute buckets refill (it moves the manual
    // clock when it waits), then run what that made due.
    rig.clock.advance(Duration::from_secs(2 * 60));
    rig.settle().await;
    rig
}

async fn live(rig: &mut Rig, via_set_mode: bool) {
    if via_set_mode {
        rig.src
            .handle(SlackCommand::SetMode(SlackMode::Reconcile))
            .await;
    } else {
        rig.src.handle(SlackCommand::GoLive).await;
    }
}

// ── Polling ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn polling_on_power_idle() {
    let mut rig = settled(seed_idle, false).await;
    // measured: 10 turns, 9 publishes, 135 requests. Hourly budget 1100 -> 184.
    pace("polling/power/idle", &mut rig, &caps(20, 20, 184)).await;
}

#[tokio::test]
async fn polling_on_power_busy() {
    let mut rig = settled(seed_busy, false).await;
    // measured: 10 turns, 9 publishes, 450 requests. Hourly budget 3000 -> 500.
    pace("polling/power/busy", &mut rig, &caps(20, 20, 500)).await;
}

#[tokio::test]
async fn polling_on_battery_idle() {
    let mut rig = settled(seed_idle, true).await;
    // measured: 10 turns, 4 publishes, 60 requests. Hourly budget 550 -> 92.
    pace("polling/battery/idle", &mut rig, &caps(20, 20, 92)).await;
}

#[tokio::test]
async fn polling_on_battery_busy() {
    let mut rig = settled(seed_busy, true).await;
    // measured: 10 turns, 4 publishes, 200 requests. Hourly budget 1500 -> 250.
    pace("polling/battery/busy", &mut rig, &caps(20, 20, 250)).await;
}

// ── Reconcile (Live) ────────────────────────────────────────────────────────

#[tokio::test]
async fn reconcile_after_go_live_idle() {
    let mut rig = settled(seed_idle, false).await;
    live(&mut rig, false).await;
    // measured: 10 turns, 10 publishes, 30 requests. Hourly budget 200 -> 34.
    pace("reconcile/go-live/idle", &mut rig, &caps(20, 20, 34)).await;
}

#[tokio::test]
async fn reconcile_after_go_live_busy() {
    let mut rig = settled(seed_busy, false).await;
    live(&mut rig, false).await;
    // measured: 15 turns, 10 publishes, 122 requests. Hourly budget 800 -> 134.
    pace("reconcile/go-live/busy", &mut rig, &caps(30, 30, 134)).await;
}

#[tokio::test]
async fn reconcile_after_set_mode_idle() {
    let mut rig = settled(seed_idle, false).await;
    live(&mut rig, true).await;
    // measured: 10 turns, 9 publishes, 19 requests. Hourly budget 200 -> 34.
    pace("reconcile/set-mode/idle", &mut rig, &caps(20, 20, 34)).await;
}

#[tokio::test]
async fn reconcile_after_set_mode_busy() {
    let mut rig = settled(seed_busy, false).await;
    live(&mut rig, true).await;
    // measured: 10 turns, 9 publishes, 111 requests. Hourly budget 800 -> 134.
    pace("reconcile/set-mode/busy", &mut rig, &caps(20, 20, 134)).await;
}

/// #776: past a tick interval (60 s on power) the old `next_due` read "due
/// now" forever. Several tick intervals pass here.
#[tokio::test]
async fn reconcile_well_past_a_tick_interval() {
    let mut rig = settled(seed_idle, false).await;
    live(&mut rig, false).await;
    rig.clock.advance(Duration::from_secs(5 * 60));
    // measured: 10 turns, 10 publishes, 30 requests. Hourly budget 200 -> 34.
    pace("reconcile/past-a-tick", &mut rig, &caps(20, 20, 34)).await;
}

// ── LiveOff ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn live_off_after_go_live() {
    let mut rig = settled(seed_idle, false).await;
    live(&mut rig, false).await;
    rig.src.handle(SlackCommand::LiveOff(None)).await;
    // measured: 10 turns, 9 publishes, 150 requests (polling again, with the
    // first pass after LiveOff). Polling on power, idle: 184.
    pace("live-off/idle", &mut rig, &caps(20, 20, 184)).await;
}

// ── Catching up ─────────────────────────────────────────────────────────────

fn seed_hundred(fake: &FakeSlack) {
    for i in 1..=20u64 {
        seed_read(
            fake,
            &format!("D{i:03}"),
            ConvKind::Im,
            "",
            vec![FakeMessage::new(&ts_at(BASE - 3_600 + i), "U0PEER", "hi")],
        );
    }
    for i in 1..=80u64 {
        seed_read(
            fake,
            &format!("C{i:03}"),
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

#[tokio::test]
async fn catching_up_on_a_hundred_conversations() {
    let fake = FakeSlack::start().await;
    seed_hundred(&fake);
    let mut rig = Rig::new(fake).await;
    // measured: 20 turns, 20 publishes, 415 requests, 12 zero-wait turns in a
    // row (the catch-up chunks). Requests: 200 conversation requests for the
    // catch-up (the five-minute budget in `slack_source.rs`) plus ten minutes
    // of polling a workspace with 20 hot DMs (busy, on power: 500), less the
    // overlap.
    let caps = Caps {
        zero_wait_run: 24,
        ..caps(40, 40, 700)
    };
    pace("catch-up/100", &mut rig, &caps).await;
    assert_eq!(rig.state(), FredSourceState::Checked);
}

#[tokio::test]
async fn a_wake_in_the_middle_of_a_run() {
    let fake = FakeSlack::start().await;
    seed_hundred(&fake);
    let (tx, wake_rx) = watch::channel(0u64);
    let mut rig = Rig::with(
        fake,
        Opts {
            wake: Some(wake_rx),
            ..Default::default()
        },
    )
    .await;
    rig.settle().await;
    // Before the wake: 300 s of polling, measured 5 turns, 5 publishes, 120
    // requests (busy, five minutes: 250).
    let before = PacingBudget {
        sim: Duration::from_secs(300),
        max_turns: 10,
        max_publishes: 10,
        max_requests: 250,
        max_zero_wait_run: 2,
    };
    let first = rig.pace(before.sim, before).await;
    assert_within("wake/before", &first, &before);
    tx.send_modify(|n| *n += 1);
    // After it: a catch-up of 100 conversations inside 300 s, measured 15
    // turns, 15 publishes, 265 requests and 12 zero-wait turns in a row. Requests:
    // the catch-up's 200 plus five minutes of polling (250).
    let after = PacingBudget {
        max_turns: 30,
        max_publishes: 30,
        max_requests: 450,
        max_zero_wait_run: 24,
        ..before
    };
    let second = rig.pace(after.sim, after).await;
    eprintln!(
        "[pace] wake: before turns={} publishes={} requests={}; after turns={} publishes={} requests={} zero_wait_run={}",
        first.turns,
        first.publishes,
        first.requests,
        second.turns,
        second.publishes,
        second.requests,
        second.longest_zero_wait_run
    );
    assert_within("wake/after", &second, &after);
}

// ── No client ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn not_set_up() {
    let fake = FakeSlack::start().await;
    let store: std::sync::Arc<dyn nostromo::data::slack::credentials::SlackCredentialStore> =
        std::sync::Arc::new(nostromo::data::slack::credentials::MemoryStore::new());
    let mut rig = Rig::with(
        fake,
        Opts {
            store: Some(store),
            ..Default::default()
        },
    )
    .await;
    rig.step().await;
    assert_eq!(rig.state(), FredSourceState::NotSetUp);
    // measured: 10 turns, 0 publishes, 0 requests (it wakes once a minute).
    // Publishes: a step that changes nothing sends nothing (it was one per turn
    // before J3), so 2 at most.
    pace("no-client/not-set-up", &mut rig, &caps(20, 2, 0)).await;
}

#[tokio::test]
async fn signed_out() {
    let mut rig = settled(seed_idle, false).await;
    rig.fake.revoke();
    rig.clock.advance(Duration::from_secs(2 * 60));
    rig.step().await;
    assert_eq!(rig.state(), FredSourceState::SignedOut);
    // measured: 10 turns, 0 publishes, 0 requests (it wakes once a minute).
    pace("no-client/signed-out", &mut rig, &caps(20, 2, 0)).await;
}

#[tokio::test]
async fn a_retry_from_not_set_up_goes_back_to_starting_and_then_waits_a_minute_at_a_time() {
    let fake = FakeSlack::start().await;
    let store: std::sync::Arc<dyn SlackCredentialStore> = std::sync::Arc::new(MemoryStore::new());
    let mut rig = Rig::with(
        fake,
        Opts {
            store: Some(store),
            ..Default::default()
        },
    )
    .await;
    rig.step().await;
    assert_eq!(rig.state(), FredSourceState::NotSetUp);
    // The operator's Retry puts the engine back to Starting (CatchingUp in the
    // view): it reads the (still empty) store again on its next step.
    rig.src
        .handle(SlackCommand::Refresh(RefreshReason::Retry))
        .await;
    assert_eq!(rig.state(), FredSourceState::CatchingUp);
    // measured: 10 turns, 1 publish (the view leaves CatchingUp), 0 requests;
    // it wakes once a minute. On the engine as of #780: 10 turns, 10 publishes.
    pace("no-client/retry-from-not-set-up", &mut rig, &caps(20, 2, 0)).await;
    assert_eq!(rig.state(), FredSourceState::NotSetUp);
}

// ── The loop floor ──────────────────────────────────────────────────────────

/// Fifty milliseconds is the floor: a loop that wakes 1000 times a second is a
/// busy loop even when each turn is cheap.
#[tokio::test]
async fn the_loop_floor_is_fifty_milliseconds() {
    assert_eq!(MIN_LOOP_WAIT, Duration::from_millis(50));

    // Even while catching up (chunks run back to back: `next_due()` is 0) the
    // loop never waits less than the floor.
    let fake = FakeSlack::start().await;
    seed_hundred(&fake);
    let mut rig = Rig::new(fake).await;
    let mut chunk_turns = 0;
    for _ in 0..100 {
        rig.step().await;
        if rig.state() == FredSourceState::CatchingUp && rig.src.next_due() == Duration::ZERO {
            chunk_turns += 1;
            assert!(
                rig.src.loop_wait() >= MIN_LOOP_WAIT,
                "while catching up the loop would wait {:?}, below the floor {:?}",
                rig.src.loop_wait(),
                MIN_LOOP_WAIT
            );
        }
        if rig.state() != FredSourceState::CatchingUp {
            break;
        }
    }
    assert!(
        chunk_turns > 0,
        "the catch-up never had a turn that was due at once: the check above saw nothing"
    );
}

// ── Failing without a spin ──────────────────────────────────────────────────

/// Where the engine is when the failure starts.
#[derive(Clone, Copy, Debug)]
enum Mode {
    /// Polling.
    Polling,
    /// Live was asked for (`GoLive`) and its first pass has not run yet.
    Reconcile,
    /// Live, and its first pass has succeeded.
    ReconcileAfterAPass,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Mode::Polling => "polling",
            Mode::Reconcile => "reconcile",
            Mode::ReconcileAfterAPass => "reconcile-after-a-pass",
        }
    }
}

/// An idle workspace in `mode`, healthy, with nothing due.
async fn running(mode: Mode) -> Rig {
    let mut rig = settled(seed_idle, false).await;
    match mode {
        Mode::Polling => {}
        Mode::Reconcile => live(&mut rig, false).await,
        Mode::ReconcileAfterAPass => {
            live(&mut rig, false).await;
            rig.step().await;
            assert_eq!(rig.state(), FredSourceState::Live, "the first pass failed");
        }
    }
    rig
}

/// Ten minutes of a failing network or a rate limit, with the heartbeat backing
/// off (60, 120, 240, 480 s) and the ticks every 60 s trying and failing fast:
/// about 10 turns and 13 to 15 requests. The caps leave room for the details.
///
/// Publishes: the view changes once (to `Stale`, or `RateLimited`) and a step
/// that leaves it as it was publishes nothing. In `ReconcileAfterAPass` the 60 s
/// unread check (idle: it makes no call, so it "succeeds") clears the failure
/// and moves `checked_at` every minute, so that one legitimately publishes more.
fn failing_caps(mode: Mode) -> Caps {
    match mode {
        // measured: 10 turns, 1 publish (the view turns Stale once), 13
        // requests (Polling) / 14 (Reconcile).
        Mode::Polling | Mode::Reconcile => Caps {
            publishes: 5,
            ..caps(20, 20, 30)
        },
        // measured: 10 turns, 8 publishes (the call-free unread check clears
        // `failing` and a failed heartbeat sets it again), 5 requests.
        Mode::ReconcileAfterAPass => caps(20, 20, 30),
    }
}

/// Bounds for the ten minutes after recovery: the healthy idle ones.
fn healthy_caps(mode: Mode) -> Caps {
    match mode {
        Mode::Polling => caps(20, 20, 184),
        Mode::Reconcile | Mode::ReconcileAfterAPass => caps(20, 20, 34),
    }
}

/// Run until `done` holds, the way the loop does (step, `loop_wait()`, advance),
/// giving up when the next step would be more than `within` after the start.
/// Returns how long it took.
async fn run_until(
    rig: &mut Rig,
    within: Duration,
    mut done: impl FnMut(&Rig) -> bool,
) -> Option<Duration> {
    let start = rig.clock.now_ms();
    let end = start + within.as_millis() as u64;
    for _ in 0..2_000 {
        rig.step().await;
        if done(rig) {
            return Some(Duration::from_millis(rig.clock.now_ms() - start));
        }
        let wait = rig.src.loop_wait();
        if rig.clock.now_ms() + wait.as_millis() as u64 > end {
            return None;
        }
        rig.clock.advance(wait);
    }
    None
}

/// The engine is healthy again: polling is `Checked` within one tick interval;
/// Live has a successful reconcile pass within one reconcile interval, and the
/// heartbeat is back at its 60 s interval (an `auth.test` within two minutes of
/// that pass), not at the backed-off one (which would be minutes away). Then a
/// quiet ten minutes within the healthy bounds.
async fn assert_recovered(mode: Mode, rig: &mut Rig) {
    match mode {
        Mode::Polling => {
            let tick = Duration::from_secs(60);
            let at = run_until(rig, tick + MIN_LOOP_WAIT, |r| {
                r.state() == FredSourceState::Checked
            })
            .await;
            assert!(
                at.is_some(),
                "polling was not Checked within one tick interval of the network coming back (state {:?})",
                rig.state()
            );
        }
        Mode::Reconcile | Mode::ReconcileAfterAPass => {
            let passes = rig.fake.requests("users.conversations");
            let reconcile = Duration::from_secs(5 * 60);
            let at = run_until(rig, reconcile + Duration::from_secs(5), |r| {
                r.fake.requests("users.conversations") > passes
                    && r.state() == FredSourceState::Live
            })
            .await;
            assert!(
                at.is_some(),
                "no successful reconcile pass within 5 minutes of the network coming back (state {:?}, users.conversations {} -> {})",
                rig.state(),
                passes,
                rig.fake.requests("users.conversations")
            );
            let beats = rig.fake.requests("auth.test");
            let beat = run_until(rig, Duration::from_secs(2 * 60), |r| {
                r.fake.requests("auth.test") > beats
            })
            .await;
            assert!(
                beat.is_some(),
                "no auth.test within two minutes of the recovery: the heartbeat is still backed off"
            );
        }
    }
    let label = format!("{}/recovered", mode.name());
    pace(&label, rig, &healthy_caps(mode)).await;
}

async fn network_down(mode: Mode) -> Rig {
    let mut rig = running(mode).await;
    rig.fake.go_down();
    // measured: 10 turns; 13 requests on Polling (9 failing ticks and 4
    // heartbeats at 60, 120, 240 and 480 s). See `failing_caps`. Before J3:
    // 407 turns, 407 publishes, 416 requests (Reconcile) and a zero-wait spin
    // from turn 2, simulated second 60.
    pace(
        &format!("network-down/{}", mode.name()),
        &mut rig,
        &failing_caps(mode),
    )
    .await;
    rig
}

#[tokio::test]
async fn network_down_while_polling_does_not_spin() {
    network_down(Mode::Polling).await;
}

#[tokio::test]
async fn network_down_while_live_does_not_spin() {
    network_down(Mode::Reconcile).await;
}

#[tokio::test]
async fn network_down_while_live_after_a_pass_does_not_spin() {
    network_down(Mode::ReconcileAfterAPass).await;
}

#[tokio::test]
async fn polling_recovers_when_the_network_comes_back() {
    let mut rig = network_down(Mode::Polling).await;
    rig.fake.come_back();
    assert_recovered(Mode::Polling, &mut rig).await;
}

#[tokio::test]
async fn live_recovers_when_the_network_comes_back() {
    let mut rig = network_down(Mode::Reconcile).await;
    rig.fake.come_back();
    assert_recovered(Mode::Reconcile, &mut rig).await;
}

#[tokio::test]
async fn live_after_a_pass_recovers_when_the_network_comes_back() {
    let mut rig = network_down(Mode::ReconcileAfterAPass).await;
    rig.fake.come_back();
    assert_recovered(Mode::ReconcileAfterAPass, &mut rig).await;
}

async fn rate_limited(mode: Mode) -> Rig {
    let mut rig = running(mode).await;
    rig.fake.rate_limit_all(30);
    // measured: 10 turns; 9 publishes and 13 requests (Polling), 10 and 8
    // (Reconcile). The first call of each kind is answered 429 and blocks that
    // kind for 30 s; the rest are held back locally. Before J3: 540 000 turns,
    // 540 000 publishes, 22 requests (Reconcile) at the floor.
    pace(
        &format!("rate-limited/{}", mode.name()),
        &mut rig,
        &caps(20, 20, 30),
    )
    .await;
    rig
}

#[tokio::test]
async fn rate_limited_while_polling_does_not_spin() {
    rate_limited(Mode::Polling).await;
}

#[tokio::test]
async fn rate_limited_while_live_does_not_spin() {
    rate_limited(Mode::Reconcile).await;
}

#[tokio::test]
async fn polling_recovers_when_the_rate_limit_is_lifted() {
    let mut rig = rate_limited(Mode::Polling).await;
    rig.fake.clear_rate_limit();
    assert_recovered(Mode::Polling, &mut rig).await;
}

#[tokio::test]
async fn live_recovers_when_the_rate_limit_is_lifted() {
    let mut rig = rate_limited(Mode::Reconcile).await;
    rig.fake.clear_rate_limit();
    assert_recovered(Mode::Reconcile, &mut rig).await;
}

// ── Publish only on change ──────────────────────────────────────────────────

/// A step with nothing due leaves the view as it was: nothing is sent, so a
/// watcher is not woken for nothing.
#[tokio::test]
async fn a_step_that_changes_nothing_publishes_nothing() {
    let mut rig = settled(seed_idle, false).await;
    assert!(
        rig.src.next_due() > Duration::ZERO,
        "the rig is not idle: something is due"
    );
    rig.rx.borrow_and_update();
    let before = rig.src.publishes();

    rig.src.step().await;
    rig.src.step().await;

    assert!(
        !rig.rx.has_changed().unwrap(),
        "two idle steps woke a watcher of the view"
    );
    assert_eq!(
        rig.src.publishes(),
        before,
        "two idle steps sent a view that had not changed"
    );
}

/// Over ten idle minutes a view goes out when a pass moved `checked_at` and not
/// otherwise. Both modes run about ten passes in ten minutes (Polling: a tick
/// every 60 s; Reconcile: the reconcile pass or the 60 s unread check, which
/// counts as a pass), and each legitimately changes `checked_at`; two more are
/// allowed for a state change at the edges. A step that is only a heartbeat or a
/// no-op must not add a publish.
///
/// Passes on the engine as of #780 (every step publishes and every step is a
/// pass there), so this is a guard against churn the heartbeat or a no-op step
/// could add, not a red case; `a_step_that_changes_nothing_publishes_nothing`
/// and the failing cases above are the red ones.
async fn idle_publishes_follow_the_passes(mode: Mode) {
    let mut rig = running(mode).await;
    let passes = 10;
    // measured: 10 turns; 9 publishes (Polling), 10 (Reconcile). Before J3:
    // 10 turns, 10 publishes.
    let c = Caps {
        publishes: passes + 2,
        ..caps(20, 20, 184)
    };
    pace(&format!("idle-publishes/{}", mode.name()), &mut rig, &c).await;
}

#[tokio::test]
async fn an_idle_polling_run_publishes_no_more_than_its_passes() {
    idle_publishes_follow_the_passes(Mode::Polling).await;
}

#[tokio::test]
async fn an_idle_live_run_publishes_no_more_than_its_passes() {
    idle_publishes_follow_the_passes(Mode::Reconcile).await;
}

// ── The driver itself ───────────────────────────────────────────────────────

/// A stand-in engine with no Slack in it: each step publishes `per_step` views,
/// the loop waits `wait` and the floor is `floor`. It is never due.
struct Toy {
    per_step: usize,
    wait: Duration,
    floor: Duration,
    published: usize,
    clock: Duration,
}

impl Toy {
    fn new(per_step: usize, wait: Duration) -> Self {
        Toy {
            per_step,
            wait,
            floor: Duration::from_millis(50),
            published: 0,
            clock: Duration::ZERO,
        }
    }
}

impl Paced for Toy {
    async fn step(&mut self) {
        self.published += self.per_step;
    }
    fn wait(&self) -> Duration {
        self.wait
    }
    fn floor(&self) -> Duration {
        self.floor
    }
    fn due_now(&self) -> bool {
        false
    }
    fn now(&self) -> Duration {
        self.clock
    }
    async fn advance(&mut self, by: Duration) {
        self.clock += by;
    }
    fn publishes(&mut self) -> usize {
        self.published
    }
    fn requests(&mut self) -> usize {
        0
    }
    fn zero_wait_allowed(&self) -> bool {
        false
    }
}

fn toy_budget() -> PacingBudget {
    PacingBudget {
        sim: SIM,
        max_turns: 1_000,
        max_publishes: 20,
        max_requests: 20,
        max_zero_wait_run: 2,
    }
}

#[tokio::test]
async fn driver_a_healthy_engine_is_not_flagged() {
    let mut toy = Toy::new(1, Duration::from_secs(60));
    let r = drive(&mut toy, &toy_budget()).await;
    assert_eq!(r.first_violation, None);
    assert_eq!(r.turns, 10);
    assert_eq!(r.publishes, 10);
}

#[tokio::test]
async fn driver_flags_an_engine_that_publishes_fifty_times_a_step() {
    let mut toy = Toy::new(50, Duration::from_secs(60));
    let r = drive(&mut toy, &toy_budget()).await;
    let v = r
        .first_violation
        .expect("the driver let a publish storm by");
    assert!(v.contains("publishes exceeded"), "{v}");
}

#[tokio::test]
async fn driver_flags_a_wait_of_zero_and_names_the_floor() {
    let mut toy = Toy::new(0, Duration::ZERO);
    let r = drive(&mut toy, &toy_budget()).await;
    let v = r.first_violation.expect("the driver let a zero wait by");
    assert!(v.contains("floor"), "{v}");
    assert!(
        v.contains("50ms"),
        "the violation does not name the floor value: {v}"
    );
}

#[tokio::test]
async fn driver_flags_a_wait_below_the_floor_and_names_the_floor() {
    let mut toy = Toy::new(0, Duration::from_millis(10));
    let r = drive(&mut toy, &toy_budget()).await;
    let v = r
        .first_violation
        .expect("the driver let a wait below the floor by");
    assert!(v.contains("floor"), "{v}");
    assert!(
        v.contains("10ms"),
        "the violation does not name the wait: {v}"
    );
}

#[tokio::test]
async fn driver_counts_the_steps_it_actually_ran() {
    let mut toy = Toy::new(0, Duration::from_secs(1));
    let budget = PacingBudget {
        max_turns: 20,
        ..toy_budget()
    };
    let r = drive(&mut toy, &budget).await;
    let v = r.first_violation.expect("600 one-second turns are over 20");
    assert!(v.contains("turns exceeded 20"), "{v}");
    assert_eq!(r.turns, 20, "20 steps ran, not 21");
}
