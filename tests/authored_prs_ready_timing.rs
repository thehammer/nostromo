//! When the "ready to merge" notice may reach the owning focus, and when it
//! must not.
//!
//! Everything runs the daemon's own path: the authored-PR engine over a fake
//! GitHub (`support/authored_prs_rig.rs`), the real notice engine, and
//! `auto_tell::spawn` between them. What is checked is what the session port
//! is handed, and where in the fake's request log that happened.
//!
//! A notice the session accepts starts a turn there, so every delivery is
//! answered with that turn starting and ending.

#[path = "support/authored_prs_rig.rs"]
mod rig;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nostromo::data::authored_prs::auto_tell;
use nostromo::ipc::session_manager::{NoticeDelivery, TurnAuthor, TurnEvent};
use nostromo::mother::notices::{
    Clock as _, ManualClock, NoticeConfig, NoticeEngine, NoticeScope, NoticeStatus, SessionPort,
};
use nostromo::mother::origin::{JobAnnotation, NotifyLevel, OriginKind, OriginView};
use nostromo::mother::MotherJob;
use rig::*;

const REPO: &str = "Carefeed/app";
const TAG: &str = "cody";
const REVIEW: &str = "; GitHub still requires a review";

// ── the PRs ──────────────────────────────────────────────────────────────────

/// A 40-hex head made of one digit.
fn sha(c: char) -> String {
    c.to_string().repeat(40)
}

/// An open PR at head `c`, on a base branch that requires `test`.
fn pr(n: u64, c: char) -> FakePr {
    FakePr::new(REPO, n)
        .head(&format!("feat/{n}"), &sha(c))
        .requires(&["test"])
}

/// Required check passed: ready to merge.
fn green(n: u64, c: char) -> FakePr {
    pr(n, c).passing("test")
}

/// Required check still running.
fn waiting(n: u64, c: char) -> FakePr {
    pr(n, c).pending("test").merge_state("BLOCKED")
}

fn opts() -> RigOpts {
    RigOpts {
        ready_notice: true,
        ..Default::default()
    }
}

fn mother_job(id: &str, number: u64, state: &str) -> MotherJob {
    MotherJob {
        id: id.into(),
        state: state.into(),
        title: format!("Job {id}"),
        pr_url: Some(format!("https://github.com/{REPO}/pull/{number}")),
        nostromo: Some(JobAnnotation {
            origin: OriginView {
                kind: OriginKind::Focus,
                focus_tag: Some(TAG.to_owned()),
                name_snapshot: Some("cody".to_owned()),
                focus_name: Some("cody".to_owned()),
                closed: None,
                session_prefix: None,
            },
            ..Default::default()
        }),
        ..Default::default()
    }
}

// ── the session ──────────────────────────────────────────────────────────────

/// One message handed to the session.
#[derive(Debug, Clone)]
struct Sent {
    key: String,
    text: String,
    /// How many requests the fake GitHub had answered when it was handed over.
    log_at: usize,
}

struct Port {
    fake: Fake,
    sent: Mutex<Vec<Sent>>,
}

impl SessionPort for Port {
    fn deliver(
        &self,
        _tag: &str,
        key: &str,
        _merged: &str,
        fresh: &str,
    ) -> anyhow::Result<NoticeDelivery> {
        let log_at = self.fake.log_len();
        self.sent.lock().unwrap().push(Sent {
            key: key.to_owned(),
            text: fresh.to_owned(),
            log_at,
        });
        Ok(NoticeDelivery::Woke)
    }
    fn withdraw(&self, _tag: &str) {}
}

/// The element lines of `text` that are about PR `n` (either lane).
fn lines_about(text: &str, n: u64) -> Vec<&str> {
    let url = format!("/pull/{n}\"");
    text.lines()
        .filter(|l| l.starts_with("<nostromo-") && l.contains(&url))
        .collect()
}

fn says_ready(line: &str) -> bool {
    [
        "ready to merge",
        "pr_ready",
        "required checks passed",
        "no required checks",
    ]
    .iter()
    .any(|words| line.contains(words))
}

fn says_attention(line: &str) -> bool {
    line.contains("pr_needs_attention")
        || (line.starts_with("<nostromo-pr-notice") && line.contains(" reason=\""))
}

// ── the daemon ───────────────────────────────────────────────────────────────

struct World {
    rig: Rig,
    engine: Arc<NoticeEngine>,
    clock: ManualClock,
    port: Arc<Port>,
    daemon: tokio::task::JoinHandle<()>,
    /// The rig time the notice engine's clock has caught up with.
    synced: Duration,
    /// Deliveries whose turn has run.
    turns_run: usize,
}

impl World {
    /// The daemon over an already started rig. `now_ms` is the notice
    /// engine's time.
    fn over(rig: Rig, now_ms: i64, store: Option<PathBuf>, pr_routing: bool) -> World {
        let clock = ManualClock::new(now_ms);
        let engine = NoticeEngine::new(NoticeConfig {
            store_path: store,
            audit: nostromo::mother::audit::MotherAudit::disabled(),
            clock: Arc::new(clock.clone()),
            pr_routing,
            review_wake: false,
            calendar_lead_minutes: None,
            subscriptions: false,
            peer_messages: false,
        });
        let port = Arc::new(Port {
            fake: rig.fake.clone(),
            sent: Mutex::new(Vec::new()),
        });
        engine.set_port(port.clone());
        let daemon = auto_tell::spawn(
            Arc::clone(&engine),
            Arc::clone(&rig.actions),
            rig.snap.clone(),
            None,
        );
        let synced = rig.elapsed;
        World {
            rig,
            engine,
            clock,
            port,
            daemon,
            synced,
            turns_run: 0,
        }
    }

    async fn start(prs: Vec<FakePr>, opts: RigOpts, pr_routing: bool) -> World {
        let fake = Fake::new();
        for p in prs {
            fake.put(p);
        }
        let rig = Rig::start(fake, opts).await;
        let now = rig.clock.now().timestamp_millis();
        World::over(rig, now, None, pr_routing)
    }

    /// The app is connected, the focus `TAG` is open and owns `linked`.
    async fn open(&mut self, linked: &[u64]) {
        self.rig.visible_and_settled().await;
        self.rig.open_focus(TAG, "cody");
        for &n in linked {
            self.rig.link_to(REPO, n, TAG).await;
        }
        self.sync();
    }

    /// The same, for PRs their Mother jobs own: the jobs are running, and the
    /// ownership pass has seen the focus.
    async fn open_with_running_jobs(&mut self, jobs: &[(&str, u64)]) {
        let list = jobs
            .iter()
            .map(|(id, n)| mother_job(id, *n, "running"))
            .collect();
        self.jobs(list).await;
        self.open(&[]).await;
        self.run(secs(45)).await;
        for &(_, n) in jobs {
            assert!(
                self.rig.row(REPO, n).and_then(|r| r.ready).is_some(),
                "setup: PR {n} reads ready while its job runs"
            );
        }
    }

    fn sync(&mut self) {
        let passed = self.rig.elapsed - self.synced;
        self.clock.advance(passed.as_millis() as i64);
        self.synced = self.rig.elapsed;
    }

    async fn step(&mut self, d: Duration) {
        self.rig.advance(d).await;
        self.sync();
        self.engine.tick();
        self.rig.settle().await;
        self.run_notice_turns().await;
    }

    async fn run(&mut self, total: Duration) {
        let end = self.rig.elapsed + total;
        while self.rig.elapsed < end {
            self.step(secs(5).min(end - self.rig.elapsed)).await;
        }
    }

    /// Run until `cond` holds; `false` when `max` passed first.
    async fn run_until(&mut self, max: Duration, cond: impl Fn(&World) -> bool) -> bool {
        let end = self.rig.elapsed + max;
        while !cond(self) {
            if self.rig.elapsed >= end {
                return false;
            }
            self.step(secs(5)).await;
        }
        true
    }

    async fn turn(&mut self, author: TurnAuthor) {
        self.engine.on_turn(TAG, &TurnEvent::Started { author });
        self.rig.settle().await;
        self.engine.on_turn(TAG, &TurnEvent::Completed);
        self.rig.settle().await;
    }

    /// Each message not yet answered starts and ends its turn.
    async fn run_notice_turns(&mut self) {
        while let Some(sent) = self.sent().get(self.turns_run).cloned() {
            self.turns_run += 1;
            let key_prefix = sent.key.split(':').next().unwrap_or_default().to_owned();
            self.turn(TurnAuthor::Injected {
                key_prefix,
                key: sent.key,
            })
            .await;
        }
    }

    /// The user's next turn in the focus, and what it releases.
    async fn user_turn(&mut self) {
        self.turn(TurnAuthor::User).await;
        self.run(mins(1)).await;
    }

    fn quiet(&self) {
        self.engine
            .apply_settings(
                NoticeScope::Focus,
                Some(TAG),
                Some(NotifyLevel::Quiet),
                None,
            )
            .expect("a focus setting");
    }

    /// Mother's job list, to the two places the daemon sends it.
    async fn jobs(&mut self, list: Vec<MotherJob>) {
        self.engine.on_jobs(&list);
        self.rig.jobs_tx.send(list).expect("the engine listens");
        self.rig.settle().await;
        self.run_notice_turns().await;
    }

    /// The jobs finish now.
    async fn jobs_succeed(&mut self, jobs: &[(&str, u64)]) {
        let now = self.rig.clock.now();
        let list = jobs
            .iter()
            .map(|(id, n)| {
                let mut job = mother_job(id, *n, "succeeded");
                job.finished_at = Some(now);
                job
            })
            .collect();
        self.jobs(list).await;
    }

    /// Change PR `n` on GitHub in a way that moves its `updatedAt`.
    fn change(&self, n: u64, f: impl FnOnce(&mut FakePr)) {
        let now = self.rig.clock.now();
        self.rig.fake.edit(REPO, n, |p| {
            p.updated_at = now;
            f(p);
        });
    }

    /// The required check of PR `n` now says `conclusion`; `None`: running.
    fn check_is(&self, n: u64, conclusion: Option<&str>) {
        self.change(n, |p| {
            let (status, state) = match conclusion {
                Some("SUCCESS") => ("COMPLETED", "CLEAN"),
                Some(_) => ("COMPLETED", "BLOCKED"),
                None => ("IN_PROGRESS", "BLOCKED"),
            };
            p.checks = vec![(
                "test".to_owned(),
                status.to_owned(),
                conclusion.map(str::to_owned),
            )];
            p.merge_state_status = state.to_owned();
        });
    }

    fn sent(&self) -> Vec<Sent> {
        self.port.sent.lock().unwrap().clone()
    }

    /// The messages that say PR `n` is ready.
    fn ready_about(&self, n: u64) -> Vec<Sent> {
        self.sent()
            .into_iter()
            .filter(|s| lines_about(&s.text, n).iter().any(|l| says_ready(l)))
            .collect()
    }

    /// The messages that say PR `n` needs attention.
    fn attention_about(&self, n: u64) -> Vec<Sent> {
        self.sent()
            .into_iter()
            .filter(|s| lines_about(&s.text, n).iter().any(|l| says_attention(l)))
            .collect()
    }

    fn transcript(&self) -> String {
        let texts: Vec<String> = self.sent().into_iter().map(|s| s.text).collect();
        format!("\n{}\n", texts.join("\n---\n"))
    }

    /// No one message calls a PR ready and says it needs attention.
    fn assert_never_both(&self, prs: &[u64]) {
        for sent in self.sent() {
            for &n in prs {
                let lines = lines_about(&sent.text, n);
                assert!(
                    !(lines.iter().any(|l| says_ready(l))
                        && lines.iter().any(|l| says_attention(l))),
                    "one message says PR {n} is ready and needs attention:\n{}",
                    sent.text
                );
            }
        }
    }

    /// PR `n` was read between request `mark` and the message `sent`.
    fn read_before(&self, n: u64, mark: usize, sent: &Sent) -> bool {
        let target = ("carefeed/app".to_owned(), n);
        self.rig.fake.log()[mark..sent.log_at.max(mark)]
            .iter()
            .any(|r| {
                matches!(r.kind(), Kind::Graphql | Kind::Mergeability)
                    && r.graphql_targets().contains(&target)
            })
    }
}

// ── attention outranks ready ─────────────────────────────────────────────────

#[tokio::test]
async fn a_held_ready_notice_for_a_jobs_pr_gives_way_to_a_required_check_that_then_fails() {
    let mut w = World::start(vec![green(1, 'a')], opts(), false).await;
    w.quiet();
    w.open_with_running_jobs(&[("j1", 1)]).await;
    w.jobs_succeed(&[("j1", 1)]).await;
    w.run(mins(3)).await;
    assert_eq!(w.sent().len(), 0, "setup: a Quiet focus is not woken");

    w.check_is(1, Some("FAILURE"));
    w.run(mins(3)).await;
    w.user_turn().await;

    assert!(
        w.ready_about(1).is_empty(),
        "told ready although the required check now fails:{}",
        w.transcript()
    );
    let attention = w.attention_about(1);
    assert!(
        attention.iter().any(|s| s.text.contains("failing checks")),
        "the failing check is what the next turn hears:{}",
        w.transcript()
    );
    w.assert_never_both(&[1]);
}

#[tokio::test]
async fn a_held_ready_notice_for_a_focus_pr_gives_way_to_a_conflict_and_a_failed_check() {
    let mut w = World::start(vec![green(1, 'a')], opts(), false).await;
    w.quiet();
    w.open(&[1]).await;
    w.run(mins(3)).await;
    assert_eq!(w.sent().len(), 0, "setup: a Quiet focus is not woken");

    w.check_is(1, Some("FAILURE"));
    w.change(1, |p| p.set_mergeable("CONFLICTING"));
    w.run(mins(3)).await;
    w.user_turn().await;

    assert!(
        w.ready_about(1).is_empty(),
        "told ready although the PR now conflicts and fails:{}",
        w.transcript()
    );
    assert!(
        w.attention_about(1)
            .iter()
            .any(|s| s.text.contains("<nostromo-pr-notice") && s.text.contains("failing checks")),
        "the failing check is what the next turn hears:{}",
        w.transcript()
    );
}

#[tokio::test]
async fn a_new_head_takes_back_the_held_ready_notice_and_is_told_once_when_it_goes_green() {
    let mut w = World::start(vec![green(1, 'a')], opts(), false).await;
    w.quiet();
    w.open(&[1]).await;
    w.run(mins(3)).await;

    w.change(1, |p| p.head_sha = sha('b'));
    w.check_is(1, None);
    w.run(mins(3)).await;
    w.user_turn().await;
    assert!(
        w.ready_about(1).is_empty(),
        "told ready for a head that was replaced before the focus heard it:{}",
        w.transcript()
    );

    w.check_is(1, Some("SUCCESS"));
    w.run(mins(3)).await;
    w.user_turn().await;
    w.user_turn().await;
    let ready = w.ready_about(1);
    assert_eq!(ready.len(), 1, "the new head, told once:{}", w.transcript());
    assert!(
        ready[0].text.contains("(head bbbbbbbb)"),
        "{}",
        w.transcript()
    );
    assert!(!w.transcript().contains("aaaaaaaa"), "{}", w.transcript());
}

#[tokio::test]
async fn ready_notices_leave_the_hourly_budget_for_a_pr_that_needs_attention() {
    let prs = (1..=7u64)
        .map(|n| waiting(n, char::from_digit(n as u32, 10).unwrap()))
        .collect();
    let mut w = World::start(prs, opts(), false).await;
    w.open(&[1, 2, 3, 4, 5, 6, 7]).await;
    for n in 1..=6 {
        w.check_is(n, Some("SUCCESS"));
        assert!(
            w.run_until(mins(5), |w| !w.ready_about(n).is_empty()).await,
            "setup: ready notice {n} of six is delivered:{}",
            w.transcript()
        );
    }

    w.check_is(7, Some("FAILURE"));
    assert!(
        w.run_until(mins(4), |w| !w.attention_about(7).is_empty())
            .await,
        "after six ready-only turns the failing PR is still not told (held for the hourly cap):{}",
        w.transcript()
    );
}

// ── only fresh reads are announced ───────────────────────────────────────────

#[tokio::test]
async fn a_job_that_pushes_and_ends_is_not_followed_by_ready_for_the_head_it_replaced() {
    let mut w = World::start(vec![green(1, 'a')], opts(), false).await;
    w.open_with_running_jobs(&[("j1", 1)]).await;

    // The job's last push, and its end, before the daemon reads the PR again.
    w.change(1, |p| p.head_sha = sha('b'));
    w.check_is(1, None);
    w.jobs_succeed(&[("j1", 1)]).await;
    w.run(mins(3)).await;
    assert!(
        w.ready_about(1).is_empty(),
        "told ready from the read made before the job's last push:{}",
        w.transcript()
    );

    w.check_is(1, Some("SUCCESS"));
    w.run(mins(5)).await;
    let ready = w.ready_about(1);
    assert_eq!(ready.len(), 1, "{}", w.transcript());
    assert!(
        ready[0].text.contains("(head bbbbbbbb)"),
        "{}",
        w.transcript()
    );
}

#[tokio::test]
async fn a_finished_job_and_its_ready_pr_are_one_message_sent_after_a_fresh_read() {
    let mut w = World::start(vec![green(1, 'a')], opts(), false).await;
    w.open_with_running_jobs(&[("j1", 1)]).await;

    let ended = w.rig.fake.log_len();
    w.jobs_succeed(&[("j1", 1)]).await;
    w.run(mins(10)).await;

    let ready = w.ready_about(1);
    assert_eq!(ready.len(), 1, "told ready exactly once:{}", w.transcript());
    assert!(
        w.read_before(1, ended, &ready[0]),
        "told ready with no read of the PR since the job ended:{}",
        w.transcript()
    );
    let line = lines_about(&ready[0].text, 1)[0];
    assert!(
        line.contains("state=\"pr_ready\"") && line.contains("since=\"succeeded\""),
        "the job's success and the ready PR are one message:{}",
        w.transcript()
    );
}

#[tokio::test]
async fn with_no_app_connected_nothing_is_ready_and_the_reconnect_tells_only_what_it_reads() {
    let jobs = [("j1", 1), ("j2", 2)];
    let mut w = World::start(vec![green(1, 'a'), green(2, 'b')], opts(), false).await;
    w.open_with_running_jobs(&jobs).await;
    w.rig.set_demand("idle").await;

    for _ in 0..18 {
        w.step(mins(10)).await;
    }
    w.jobs_succeed(&jobs).await;
    w.run(mins(5)).await;
    assert!(
        w.ready_about(1).is_empty() && w.ready_about(2).is_empty(),
        "told ready from a read hours old, with no app connected:{}",
        w.transcript()
    );

    w.check_is(1, Some("FAILURE"));
    let reconnect = w.rig.fake.log_len();
    w.rig.set_demand("visible").await;
    w.run(mins(10)).await;

    assert!(
        w.ready_about(1).is_empty(),
        "PR 1 failed while nobody was connected:{}",
        w.transcript()
    );
    let ready = w.ready_about(2);
    assert_eq!(ready.len(), 1, "PR 2 is still green:{}", w.transcript());
    assert!(
        w.read_before(2, reconnect, &ready[0]),
        "PR 2 told before the reconnect read it:{}",
        w.transcript()
    );
    w.assert_never_both(&[1, 2]);
}

#[tokio::test]
async fn a_ready_notice_held_while_the_app_disconnects_is_not_delivered_from_the_old_read() {
    let mut w = World::start(vec![green(1, 'a')], opts(), false).await;
    w.quiet();
    w.open(&[1]).await;
    w.run(mins(3)).await;
    assert_eq!(w.sent().len(), 0, "setup: a Quiet focus is not woken");

    w.rig.set_demand("idle").await;
    w.step(mins(11)).await;
    w.user_turn().await;

    assert!(
        w.ready_about(1).is_empty(),
        "told ready from a read made before the app left, over ten minutes ago:{}",
        w.transcript()
    );
}

// ── every path takes it back ─────────────────────────────────────────────────

#[tokio::test]
async fn a_push_the_relay_reports_during_the_owners_turn_takes_back_the_waiting_ready_notice() {
    let relayed = RigOpts {
        relay: true,
        ..opts()
    };
    let mut w = World::start(vec![green(1, 'a')], relayed, true).await;
    w.rig.relay_up().await;
    w.open(&[1]).await;
    for _ in 0..20 {
        if w.engine.pr_notice_status(REPO, 1, 0).is_some() {
            break;
        }
        w.step(secs(1)).await;
    }
    assert_eq!(
        w.engine.pr_notice_status(REPO, 1, 0),
        Some(NoticeStatus::Held),
        "setup: the ready notice waits in its batch window"
    );
    assert_eq!(w.sent().len(), 0, "setup: nothing delivered yet");

    w.engine.on_turn(
        TAG,
        &TurnEvent::Started {
            author: TurnAuthor::User,
        },
    );
    w.change(1, |p| p.head_sha = sha('b'));
    w.check_is(1, None);
    let mut push = relay_pr_ev("pr.synchronize", REPO, 1);
    push.head_sha = Some(sha('b'));
    w.engine.ingest_relay(&push);
    w.rig.relay_event(push).await;
    w.run(secs(20)).await;
    w.engine.on_turn(TAG, &TurnEvent::Completed);
    w.run(mins(5)).await;

    assert!(
        w.ready_about(1).is_empty(),
        "told ready for the head the focus has just pushed over:{}",
        w.transcript()
    );
}

#[tokio::test]
async fn a_ready_pr_with_a_failing_advisory_check_is_told_both_in_two_messages_attention_first() {
    let advisory = green(1, 'a').failing("advisory").merge_state("UNSTABLE");
    let mut w = World::start(vec![advisory], opts(), false).await;
    w.open(&[1]).await;
    w.run(mins(10)).await;

    w.assert_never_both(&[1]);
    let attention = w.attention_about(1);
    let ready = w.ready_about(1);
    assert_eq!(attention.len(), 1, "{}", w.transcript());
    assert_eq!(ready.len(), 1, "{}", w.transcript());
    assert!(attention[0].text.contains("advisory"), "{}", w.transcript());
    assert!(
        w.sent()[0].key == attention[0].key,
        "attention comes first:{}",
        w.transcript()
    );
}

// ── a restart ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_ready_notice_held_across_a_restart_is_delivered_only_if_the_pr_is_still_ready() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("mother-notices.json");
    let fake = Fake::new();
    fake.put(green(1, 'a'));
    fake.put(green(2, 'b'));
    let rig = Rig::start(fake.clone(), opts()).await;
    let now = rig.clock.now().timestamp_millis();
    let mut before = World::over(rig, now, Some(store.clone()), false);
    before.quiet();
    before.open(&[1, 2]).await;
    before.run(mins(3)).await;
    assert_eq!(before.sent().len(), 0, "setup: a Quiet focus is not woken");

    // The daemon stops; PR 1's required check fails; it starts again. The old
    // rig stays alive: it owns the state directory.
    before.daemon.abort();
    before.rig.stop_engine();
    before.check_is(1, Some("FAILURE"));
    let again = Rig::start_again_on(fake, opts(), before.rig.state_root.clone()).await;
    let restarted_at = before.clock.now_ms() + 60_000;
    let mut after = World::over(again, restarted_at, Some(store), false);
    after.open(&[]).await;
    after.rig.refresh().await;
    after.run(mins(3)).await;
    after.user_turn().await;
    after.user_turn().await;

    assert!(
        after.ready_about(1).is_empty(),
        "the ready text from before the restart, for a PR that now fails:{}",
        after.transcript()
    );
    assert_eq!(
        after.ready_about(2).len(),
        1,
        "PR 2 is still green: told once:{}",
        after.transcript()
    );
    after.assert_never_both(&[1, 2]);
}

// ── a block a review does not explain ────────────────────────────────────────

#[tokio::test]
async fn a_blocked_pr_is_ready_only_when_a_missing_review_is_all_that_can_be_blocking_it() {
    let blocked = |n: u64| {
        green(n, char::from_digit(n as u32, 16).unwrap())
            .requires_review()
            .merge_state("BLOCKED")
    };
    let ruleset = |n: u64| {
        FakePr::new(REPO, n)
            .head(
                &format!("feat/{n}"),
                &sha(char::from_digit(n as u32, 16).unwrap()),
            )
            .ruleset_requires(&["test"])
            .ruleset_rule("PULL_REQUEST")
            .passing("test")
            .merge_state("BLOCKED")
    };
    let conversations = "requiresConversationResolution";
    let prs = vec![
        // A review is what is missing: told.
        blocked(1),
        blocked(2).review_decision(Some("CHANGES_REQUESTED")),
        blocked(3)
            .protection_has(conversations)
            .unresolved_threads(2)
            .resolve_threads(),
        ruleset(4)
            .ruleset_requires_resolved_threads()
            .unresolved_threads(2)
            .resolve_threads(),
        // Something else is, or may be: not told.
        blocked(5).review_decision(Some("APPROVED")),
        blocked(6)
            .protection_has(conversations)
            .unresolved_threads(1),
        ruleset(7)
            .ruleset_requires_resolved_threads()
            .unresolved_threads(1),
        blocked(8).protection_has("requiresCommitSignatures"),
        blocked(9).protection_has("requiresDeployments"),
        blocked(10).protection_has("lockBranch"),
        blocked(11).protection_has("restrictsPushes"),
        ruleset(12).review_decision(None),
    ];
    let all: Vec<u64> = (1..=12).collect();
    let mut w = World::start(prs, opts(), false).await;
    w.open(&all).await;
    w.run(mins(5)).await;

    let told: Vec<u64> = all
        .iter()
        .copied()
        .filter(|&n| !w.ready_about(n).is_empty())
        .collect();
    assert_eq!(told, [1, 2, 3, 4], "{}", w.transcript());
    for n in told {
        let text = &w.ready_about(n)[0].text;
        assert!(
            lines_about(text, n).iter().any(|l| l.contains(REVIEW)),
            "PR {n} says a review is still required:{}",
            w.transcript()
        );
    }
}
