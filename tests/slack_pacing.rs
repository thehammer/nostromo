//! Pacing of Fred's Slack engine: drive it exactly as `run_loop` does (step,
//! then `loop_wait()`, then sleep that long) for ten simulated minutes per
//! mode, and bound loop turns, published views and API requests.
//!
//! Why. On 2026-12-17 the engine spun in Live (Reconcile) mode: `next_due()`
//! kept reporting a deadline that `run_due()` never advanced, so the loop
//! waited the 1 ms floor and published the view every turn. `slack_source.rs`
//! advances its clock by a fixed cadence, so it could not see that. Here the
//! clock only moves by what the engine itself asks for.
//!
//! The invariant, checked after every step: `next_due() > 0` unless the state
//! is `CatchingUp` (which works through chunks back to back), and no more than
//! `max_zero_wait_run` such turns in a row.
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
//! # Not covered here yet (J3, with the fixes)
//!
//! These modes were run on the engine as of #776 and fail, so they are not
//! committed. J3 adds them together with their fixes. All four trip the
//! zero-wait invariant at turn 2, simulated second 60:
//!
//! | Case | What goes wrong | In 10 simulated minutes (healthy: 10 turns, 10 publishes) |
//! |---|---|---|
//! | Network down (`go_down()` after settling), Polling and Reconcile | `last_user_ok` moves only on success, so once `auth_heartbeat` (60 s) has passed `run_due` sends a failing `auth.test` every turn and `next_due` stays 0 | 407 turns, 407 publishes, 415 requests |
//! | Rate-limited (`rate_limit_all(30)` after settling), Polling and Reconcile | the same heartbeat deadline is never advanced, and the failing call is held back by the limiter, so it is a pure spin at the 1 ms floor | 540 000 turns, 540 000 publishes, 27 requests |
//! | `Phase::Active` with no client | cannot be reached through the public API: `load_credentials` sets both together, and `CredentialsChanged` / `drop_content` leave `Active`. J3 covers it with an in-module test | none |

use std::time::Duration;

use nostromo::data::fred_needs_you::FredSourceState;
use nostromo::data::slack::source::{SlackCommand, SlackMode};
use tokio::sync::watch;

#[path = "support/fake_slack.rs"]
mod fake_slack;
#[path = "support/slack_source_rig.rs"]
mod rig;

use fake_slack::{ConvKind, FakeMessage, FakeSlack};
use rig::spin_guard::{assert_within, PacingBudget, PacingReport};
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
    let b = budget(c);
    let r = rig.pace(SIM, b).await;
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
    // measured: 10 turns, 10 publishes, 135 requests. Hourly budget 1100 -> 184.
    pace("polling/power/idle", &mut rig, &caps(20, 20, 184)).await;
}

#[tokio::test]
async fn polling_on_power_busy() {
    let mut rig = settled(seed_busy, false).await;
    // measured: 10 turns, 10 publishes, 450 requests. Hourly budget 3000 -> 500.
    pace("polling/power/busy", &mut rig, &caps(20, 20, 500)).await;
}

#[tokio::test]
async fn polling_on_battery_idle() {
    let mut rig = settled(seed_idle, true).await;
    // measured: 10 turns, 10 publishes, 60 requests. Hourly budget 550 -> 92.
    pace("polling/battery/idle", &mut rig, &caps(20, 20, 92)).await;
}

#[tokio::test]
async fn polling_on_battery_busy() {
    let mut rig = settled(seed_busy, true).await;
    // measured: 10 turns, 10 publishes, 200 requests. Hourly budget 1500 -> 250.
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
    // measured: 15 turns, 15 publishes, 122 requests. Hourly budget 800 -> 134.
    pace("reconcile/go-live/busy", &mut rig, &caps(30, 30, 134)).await;
}

#[tokio::test]
async fn reconcile_after_set_mode_idle() {
    let mut rig = settled(seed_idle, false).await;
    live(&mut rig, true).await;
    // measured: 10 turns, 10 publishes, 19 requests. Hourly budget 200 -> 34.
    pace("reconcile/set-mode/idle", &mut rig, &caps(20, 20, 34)).await;
}

#[tokio::test]
async fn reconcile_after_set_mode_busy() {
    let mut rig = settled(seed_busy, false).await;
    live(&mut rig, true).await;
    // measured: 10 turns, 10 publishes, 111 requests. Hourly budget 800 -> 134.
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
    // measured: 10 turns, 10 publishes, 150 requests (polling again, with the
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
    // measured: 10 turns, 10 publishes, 0 requests (it wakes once a minute).
    pace("no-client/not-set-up", &mut rig, &caps(20, 20, 0)).await;
}

#[tokio::test]
async fn signed_out() {
    let mut rig = settled(seed_idle, false).await;
    rig.fake.revoke();
    rig.clock.advance(Duration::from_secs(2 * 60));
    rig.step().await;
    assert_eq!(rig.state(), FredSourceState::SignedOut);
    // measured: 10 turns, 10 publishes, 0 requests (it wakes once a minute).
    pace("no-client/signed-out", &mut rig, &caps(20, 20, 0)).await;
}
