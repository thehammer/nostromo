//! A generic pacing driver: run an engine the way its loop does, on a manual
//! clock, for a stretch of simulated time, and bound how many turns, publishes
//! and requests it spends. No Slack types live here, so the authored-PR engine
//! and the auto-start runner can plug in later.
//!
//! Why it exists. A loop of the shape
//! `loop { step(); wait = next_due().max(floor); sleep(wait) }` burns CPU when
//! `next_due()` keeps reporting a deadline that `step()` never advances. A test
//! that advances its clock by a fixed cadence never asks the engine when it
//! wants to run, so it cannot see that. [`drive`] asks, every turn, through
//! [`Paced::wait`] (which must be the engine's own loop wait, not a copy of it),
//! advances the clock by exactly that, and counts.
//!
//! Fail fast. The driver stops at the first violation (at the latest before
//! turn `max_turns + 1`, which it does not run), so a spinning engine costs
//! milliseconds, not hundreds of thousands of fake HTTP calls.
//!
//! The floor. After every step the engine's own wait must be at least its own
//! floor, and never zero: a zero wait is a busy loop whatever `next_due` says.
//!
//! Include with `#[path = "support/spin_guard.rs"] mod spin_guard;`.
#![allow(dead_code)]

use std::time::Duration;

/// What an engine has to offer the driver. All of it is the engine's own
/// answer; the driver adds no knowledge of it.
pub trait Paced {
    /// Run one turn: what the loop does before it computes its wait.
    async fn step(&mut self);

    /// The wait the real loop would sleep now (floor included). The driver
    /// advances the clock by exactly this.
    fn wait(&self) -> Duration;

    /// The shortest wait the engine's loop ever sleeps. The driver records a
    /// violation when [`wait`](Self::wait) is zero or below this.
    fn floor(&self) -> Duration;

    /// Is something due right now, before the loop floor is applied? (The
    /// engine's raw "next due" is zero.)
    fn due_now(&self) -> bool;

    /// The manual clock's reading. A step can move it itself (a rate limiter
    /// waiting on the manual clock), and the driver counts that as simulated
    /// time too.
    fn now(&self) -> Duration;

    /// Move the time the engine sees forward. Async so that an engine on
    /// tokio's paused time can `advance(by).await` it; a manual clock just
    /// returns.
    async fn advance(&mut self, by: Duration);

    /// Views the engine actually sent so far (cumulative; the driver takes its
    /// own baseline). The engine's own count, not a watcher's: a watcher's
    /// `has_changed` sees at most one per look.
    fn publishes(&mut self) -> usize;

    /// Requests sent so far (cumulative; the driver takes its own baseline).
    fn requests(&mut self) -> usize;

    /// May the engine legitimately be due right now? For example mid catch-up
    /// (chunks run back to back), or when the step itself used up simulated
    /// time so that deadlines passed while it ran. A run of such turns is
    /// still bounded by `max_zero_wait_run`.
    fn zero_wait_allowed(&self) -> bool;
}

/// What an engine may spend in one run.
#[derive(Debug, Clone, Copy)]
pub struct PacingBudget {
    /// Simulated time to cover.
    pub sim: Duration,
    pub max_turns: usize,
    pub max_publishes: usize,
    pub max_requests: usize,
    /// Longest run of consecutive turns that end with something due now.
    pub max_zero_wait_run: usize,
}

/// What a run spent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PacingReport {
    /// Steps actually run.
    pub turns: usize,
    pub publishes: usize,
    pub requests: usize,
    pub longest_zero_wait_run: usize,
    /// Simulated time covered (it can be short of the budget's if the run
    /// stopped on a violation).
    pub simulated: Duration,
    /// The first limit crossed, naming the counter and the simulated second.
    pub first_violation: Option<String>,
}

/// Drive `engine` for `budget.sim` of simulated time, one turn at a time:
/// step, check, ask for the wait, advance the clock by it.
pub async fn drive<E: Paced>(engine: &mut E, budget: &PacingBudget) -> PacingReport {
    let publishes0 = engine.publishes();
    let requests0 = engine.requests();
    let started = engine.now();
    let mut report = PacingReport {
        turns: 0,
        publishes: 0,
        requests: 0,
        longest_zero_wait_run: 0,
        simulated: Duration::ZERO,
        first_violation: None,
    };
    let mut zero_run = 0usize;

    while report.simulated < budget.sim {
        // Stop *before* the (max_turns + 1)th step: a spin costs `max_turns`
        // turns, not the whole simulated span.
        if report.turns >= budget.max_turns {
            let next = report.turns + 1;
            violate(
                &mut report,
                format!("turns exceeded {}", budget.max_turns),
                next,
            );
            break;
        }
        engine.step().await;
        report.turns += 1;
        let turn = report.turns;
        report.simulated = engine.now() - started;
        report.publishes = engine.publishes() - publishes0;
        report.requests = engine.requests() - requests0;

        let wait = engine.wait();
        let floor = engine.floor();
        if wait.is_zero() || wait < floor {
            violate(
                &mut report,
                format!("wait {wait:?} is below the loop floor {floor:?}"),
                turn,
            );
            break;
        }

        if engine.due_now() {
            zero_run += 1;
            report.longest_zero_wait_run = report.longest_zero_wait_run.max(zero_run);
            if !engine.zero_wait_allowed() {
                violate(
                    &mut report,
                    "still due now after a step, outside the allowed states".into(),
                    turn,
                );
                break;
            }
            if zero_run > budget.max_zero_wait_run {
                violate(
                    &mut report,
                    format!(
                        "{zero_run} zero-wait turns in a row, at most {} allowed",
                        budget.max_zero_wait_run
                    ),
                    turn,
                );
                break;
            }
        } else {
            zero_run = 0;
        }
        if report.publishes > budget.max_publishes {
            violate(
                &mut report,
                format!("publishes exceeded {}", budget.max_publishes),
                turn,
            );
            break;
        }
        if report.requests > budget.max_requests {
            violate(
                &mut report,
                format!("requests exceeded {}", budget.max_requests),
                turn,
            );
            break;
        }

        engine.advance(wait).await;
        report.simulated = engine.now() - started;
    }
    report
}

fn violate(report: &mut PacingReport, what: String, turn: usize) {
    if report.first_violation.is_none() {
        report.first_violation = Some(format!(
            "{what} (turn {turn}, simulated second {})",
            report.simulated.as_secs()
        ));
    }
}

/// Fail the test if `report` crossed a limit, naming the mode, the counter and
/// the simulated second of the first violation.
pub fn assert_within(label: &str, report: &PacingReport, budget: &PacingBudget) {
    if let Some(v) = &report.first_violation {
        panic!(
            "pacing [{label}]: {v}. Spent {} turns, {} publishes, {} requests, longest zero-wait run {}, over {} s of the {} s simulated; budget: {} turns, {} publishes, {} requests, zero-wait run {}",
            report.turns,
            report.publishes,
            report.requests,
            report.longest_zero_wait_run,
            report.simulated.as_secs(),
            budget.sim.as_secs(),
            budget.max_turns,
            budget.max_publishes,
            budget.max_requests,
            budget.max_zero_wait_run,
        );
    }
}
