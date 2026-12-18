//! The device **Act verb `perri_queue`** (Q2c; `docs/device-approvals.md`,
//! "`perri_queue`"): an accepted Act phone defers, ignores, holds or unhides a PR
//! in the operator's Perri queue with a signed `device_act_perri_queue`,
//! addressed to the name the primary tells a network peer in `Welcome.host`. The
//! primary runs it itself, in the gate order the other Act verbs have, against
//! the queue's own manual-state store, and tells the phone `answered` with the
//! queue's new `revision`, or `refused` with a closed reason. Nothing is written
//! to GitHub.
//!
//! The rig is the real primary of `tests/support/ws_rig.rs` (Unix socket, TCP
//! and WebSocket listeners, device registry) and `tests/support/act_world.rs` for
//! the phone, its key and the raw satellites. The Perri queue is the real queue
//! source of `tests/support/queue_fake.rs` (a fake GitHub, the daemon's own
//! `apply_queue_op`, a `HiddenStoreHandle` on the session manager as `nostromd`
//! installs it), so "the next published queue shows it" is observed for real.
//! What the "next `PerriState`" carries is the published `PrQueueSnapshot`; the
//! state's own framing is not under test here.
//!
//! The phone's side is written out independently of the daemon, as frames of
//! JSON: the signed body is
//! `"{op}\n{repo}\n{number}\n{until or -}\n{flags}\n{b64url sha256(reason)}\n{b64url sha256(deferred_to)}"`
//! under the envelope kind `perri_queue` and tag `perri`.
//!
//! The daemon applies an op by blocking a runtime worker on the queue's run loop,
//! so every test here runs on a multi-thread runtime, as the daemon does.
//!
//! Expiry is judged by the Act clock the tests move (`advance_act_clock`), and the
//! queue's own time is a `FixedClock`: no test depends on the hour it runs at.
//! Names are placeholders: `example-primary`, `example-org/app`, `Rivera iPhone`.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    unused_imports,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

include!("support/act_world.rs");
include!("support/queue_fake.rs");

use nostromo::data::perri_curation::{ManualState, SetByKind, StoreMode};
use nostromo::ipc::act::ActivityKind;

/// The feature a primary lists when it runs the verb.
const FEATURE: &str = "act_perri_queue_v1";

const SENTINEL_REASON: &str = "SENTINEL-REASON-7f3a";
const SENTINEL_DEFERRED_TO: &str = "sentinel-dave-7f3a";

// ═════════════════════════════════════════════════════════════════════════════
// the phone's side: a change, signed as the contract says
// ═════════════════════════════════════════════════════════════════════════════

/// One change to the queue, with the arguments the verb carries.
#[derive(Clone)]
struct Change {
    op: &'static str,
    repo: String,
    number: u64,
    reason: Option<String>,
    deferred_to: Option<String>,
    until: Option<String>,
    resurface_on_new_head: Option<bool>,
    until_head_changes: Option<bool>,
}

impl Change {
    fn bare(op: &'static str, number: u64) -> Change {
        Change {
            op,
            repo: REPO.into(),
            number,
            reason: None,
            deferred_to: None,
            until: None,
            resurface_on_new_head: None,
            until_head_changes: None,
        }
    }

    fn hold(number: u64, reason: &str) -> Change {
        Change {
            reason: Some(reason.into()),
            ..Change::bare("hold", number)
        }
    }

    fn defer(number: u64, reason: &str) -> Change {
        Change {
            reason: Some(reason.into()),
            ..Change::bare("defer", number)
        }
    }

    fn ignore(number: u64, reason: &str) -> Change {
        Change {
            reason: Some(reason.into()),
            ..Change::bare("ignore", number)
        }
    }

    fn unhide(number: u64) -> Change {
        Change::bare("unhide", number)
    }

    fn deferred_to(mut self, to: &str) -> Change {
        self.deferred_to = Some(to.into());
        self
    }

    fn until(mut self, until: &str) -> Change {
        self.until = Some(until.into());
        self
    }

    fn resurface(mut self, on: bool) -> Change {
        self.resurface_on_new_head = Some(on);
        self
    }

    fn head_changes(mut self, on: bool) -> Change {
        self.until_head_changes = Some(on);
        self
    }

    /// The bytes the contract names for the signed body, written out here.
    fn body(&self) -> String {
        let sha = |t: &str| URL_SAFE_NO_PAD.encode(Sha256::digest(t.as_bytes()));
        let bit = |f: Option<bool>| if f.unwrap_or(true) { '1' } else { '0' };
        format!(
            "{}\n{}\n{}\n{}\n{}{}\n{}\n{}",
            self.op,
            self.repo,
            self.number,
            self.until.as_deref().unwrap_or("-"),
            bit(self.resurface_on_new_head),
            bit(self.until_head_changes),
            sha(self.reason.as_deref().unwrap_or("")),
            sha(self.deferred_to.as_deref().unwrap_or("")),
        )
    }
}

/// A frame as the phone sends it, JSON, with its action id.
#[derive(Clone)]
struct Signed {
    frame: Value,
    id: String,
}

impl Signed {
    /// The same frame with `field` set to `value` (the signature stays).
    fn with(mut self, field: &str, value: Value) -> Signed {
        self.frame[field] = value;
        self
    }

    fn without(mut self, field: &str) -> Signed {
        self.frame.as_object_mut().unwrap().remove(field);
        self
    }

    fn text(&self) -> String {
        self.frame.to_string()
    }
}

impl<'k> Signer<'k> {
    /// `c`, signed as a `perri_queue` of the `perri` tag for `host`, made at `at_ms`.
    fn change(&self, host: &str, c: &Change, at_ms: u64) -> Signed {
        self.change_signed_for(host, host, "perri_queue", "perri", c, at_ms)
    }

    /// `c`, sent to `frame_host` but signed for `signed_host`, `kind` and `tag`.
    fn change_signed_for(
        &self,
        frame_host: &str,
        signed_host: &str,
        kind: &str,
        tag: &str,
        c: &Change,
        at_ms: u64,
    ) -> Signed {
        let id = fresh_action_id();
        let proof = self.proof(kind, signed_host, tag, c.body().as_bytes(), &id, at_ms);
        let mut frame = json!({
            "type": "device_act_perri_queue",
            "host": frame_host,
            "op": c.op,
            "repo": c.repo,
            "number": c.number,
            "proof": proof,
        });
        if let Some(r) = &c.reason {
            frame["reason"] = json!(r);
        }
        if let Some(d) = &c.deferred_to {
            frame["deferred_to"] = json!(d);
        }
        if let Some(u) = &c.until {
            frame["until"] = json!(u);
        }
        if let Some(f) = c.resurface_on_new_head {
            frame["resurface_on_new_head"] = json!(f);
        }
        if let Some(f) = c.until_head_changes {
            frame["until_head_changes"] = json!(f);
        }
        Signed { frame, id }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// what the phone is told
// ═════════════════════════════════════════════════════════════════════════════

/// One `device_act_result` as a phone reads it.
#[derive(Debug, Clone, PartialEq)]
struct Told {
    state: ActState,
    reason: Option<ActRefusal>,
    revision: Option<u64>,
    by: Option<String>,
    choice: Option<String>,
}

fn told_of(m: &ServerMsg, id: &str) -> Option<Told> {
    match m {
        ServerMsg::DeviceActResult {
            action_id,
            state,
            reason,
            revision,
            by,
            choice,
            ..
        } if action_id == id => Some(Told {
            state: *state,
            reason: *reason,
            revision: *revision,
            by: by.clone(),
            choice: choice.clone(),
        }),
        _ => None,
    }
}

/// Every result for `id` up to and including its last word.
async fn story(phone: &mut Phone, id: &str) -> Vec<Told> {
    let mut out: Vec<Told> = Vec::new();
    loop {
        let what = format!("a result for {id} (so far {out:?})");
        let m = phone
            .conn
            .next_matching(&what, |m| told_of(m, id).is_some())
            .await;
        let told = told_of(&m, id).unwrap();
        let last = is_final(told.state);
        out.push(told);
        if last {
            return out;
        }
    }
}

fn t_received() -> Told {
    Told {
        state: ActState::Received,
        reason: None,
        revision: None,
        by: None,
        choice: None,
    }
}

fn t_refused(reason: ActRefusal) -> Told {
    Told {
        state: ActState::Refused,
        reason: Some(reason),
        revision: None,
        by: None,
        choice: None,
    }
}

/// `received`, then `answered` carrying the queue's revision; that revision.
fn assert_applied(story: &[Told]) -> u64 {
    assert_eq!(story.len(), 2, "received, then answered: {story:?}");
    assert_eq!(story[0], t_received(), "{story:?}");
    let last = &story[1];
    assert_eq!(last.state, ActState::Answered, "{story:?}");
    assert_eq!(last.reason, None, "{story:?}");
    assert_eq!((&last.by, &last.choice), (&None, &None), "{story:?}");
    last.revision
        .unwrap_or_else(|| panic!("an answer with no revision: {story:?}"))
}

// ═════════════════════════════════════════════════════════════════════════════
// the primary, with its queue and a phone
// ═════════════════════════════════════════════════════════════════════════════

struct Pq {
    rig: Rig,
    phone: Phone,
    key: DeviceKey,
    /// The name the primary told the phone it answers to.
    host: String,
    queue: Option<QueueSide>,
    admin: Conn,
    ahead: Duration,
    /// The queue's revision before the test touched it.
    base_revision: u64,
}

impl Pq {
    /// A primary whose queue runs, and a phone that holds Act on it.
    async fn new() -> Pq {
        let queue = QueueSide::start().await;
        let handle = queue.handle.clone();
        Pq::start(Some(handle), Some(queue), true).await
    }

    /// As [`Pq::new`] for a phone that does not hold Act (on Watch, no key).
    async fn without_act() -> Pq {
        let queue = QueueSide::start().await;
        let handle = queue.handle.clone();
        Pq::start(Some(handle), Some(queue), false).await
    }

    /// A primary whose Perri queue is not running: no handle on its session manager.
    async fn without_a_queue() -> Pq {
        Pq::start(None, None, true).await
    }

    async fn start(handle: Option<HiddenStoreHandle>, queue: Option<QueueSide>, act: bool) -> Pq {
        let rig = Rig::new().await;
        // As `nostromd` wires it: before any device connects, because a
        // device's Welcome lists the verb only for a queue that is running.
        if let Some(handle) = handle {
            rig.session_mgr
                .lock()
                .unwrap()
                .configure_perri_queue_handle(handle);
        }
        let mut admin = rig.unix(vec![Topic::Devices], false).await;
        let mut phone = Phone::new(&rig, PHONE).await;
        let key = DeviceKey::new();
        if act {
            grant_act(&mut admin, &mut phone, &key).await;
        }
        let host = match phone.conn.welcome.clone() {
            Some(ServerMsg::Welcome { host: Some(h), .. }) => h,
            other => panic!("the phone's Welcome names no host: {other:?}"),
        };
        let base_revision = queue.as_ref().map_or(0, QueueSide::revision);
        Pq {
            rig,
            phone,
            key,
            host,
            queue,
            admin,
            ahead: Duration::ZERO,
            base_revision,
        }
    }

    fn q(&self) -> &QueueSide {
        self.queue.as_ref().expect("a rig with a queue")
    }

    fn signer(&self) -> Signer<'_> {
        Signer::new(&self.key, &self.phone.id)
    }

    fn now_ms(&self) -> u64 {
        real_now_ms() + self.ahead.as_millis() as u64
    }

    /// Move the Act clock forward (the frames signed before are older for it).
    fn advance(&mut self, by: Duration) {
        self.rig.server.advance_act_clock(by);
        self.ahead += by;
    }

    /// `c` signed now, for the primary.
    fn change(&self, c: &Change) -> Signed {
        self.signer().change(&self.host, c, self.now_ms())
    }

    async fn send(&mut self, s: &Signed) {
        self.phone.conn.send_text(s.text()).await;
    }

    async fn run(&mut self, s: &Signed) -> Vec<Told> {
        self.send(s).await;
        story(&mut self.phone, &s.id).await
    }

    async fn apply(&mut self, c: &Change) -> Vec<Told> {
        let s = self.change(c);
        self.run(&s).await
    }

    fn log_path(&self) -> PathBuf {
        primary_log(&self.rig)
    }

    fn log_lines(&self) -> Vec<ActivityEntry> {
        entries_of(&self.log_path())
    }

    /// The store holds no note, the queue was asked nothing and has not moved,
    /// and no durable `received` record was made.
    fn assert_untouched(&self, what: &str) {
        let q = self.q();
        assert!(q.states().is_empty(), "{what}: the store holds a note");
        assert_eq!(q.applies(), 0, "{what}: the queue was asked to apply");
        assert_eq!(
            q.revision(),
            self.base_revision,
            "{what}: the revision moved"
        );
        assert!(
            received_lines(&self.log_path()).is_empty(),
            "{what}: a received record was made"
        );
    }

    /// Wait for the run loop to publish the store after an apply (it answers
    /// the device a moment before it publishes the store).
    async fn states_settle(&self, what: &str, n: usize) -> Arc<Vec<HiddenEntry>> {
        let q = self.q();
        Rig::wait_until(what, || q.states().len() == n).await;
        q.states()
    }
}

macro_rules! pq_test {
    ($(#[$m:meta])* async fn $name:ident() $body:block) => {
        $(#[$m])*
        #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
        async fn $name() $body
    };
}

// ═════════════════════════════════════════════════════════════════════════════
// Q2c-1: a device that holds Act changes the queue
// ═════════════════════════════════════════════════════════════════════════════

pq_test! {
    async fn an_act_device_that_holds_a_pr_has_it_held_by_the_operator_under_its_name_and_is_told_the_revision() {
        let mut p = Pq::new().await;
        let story = p.apply(&Change::hold(PR_NEEDS_YOU, "parked until the schema lands")).await;
        let revision = assert_applied(&story);
        assert!(revision > p.base_revision, "the queue moved on");

        // The store holds it, as the operator, under the device's name.
        let states = p.states_settle("the store to publish", 1).await;
        let e = &states[0];
        assert_eq!((e.repo.as_str(), e.number), (REPO, PR_NEEDS_YOU));
        assert_eq!(e.state, ManualState::Held);
        assert_eq!(e.reason, "parked until the schema lands");
        assert_eq!(e.set_by.kind, SetByKind::Operator);
        assert_eq!(e.set_by.label, PHONE);
        assert_eq!(e.set_by.via, None);

        // The next published queue shows it, and its revision is the one the
        // device was told.
        assert_eq!(p.q().revision(), revision);
        assert_eq!(p.q().group_of(PR_NEEDS_YOU), QueueGroup::Held);
        let facts = p.q().row(PR_NEEDS_YOU).hidden.expect("the row says why it is hidden");
        assert_eq!(facts.state, ManualState::Held);
        assert_eq!(facts.set_by.kind, SetByKind::Operator);
        assert_eq!(facts.set_by.label, PHONE);
        assert_eq!(facts.reason, "parked until the schema lands");
        assert!(
            p.q().published().items.iter().all(|i| i.number != PR_NEEDS_YOU),
            "a held row is not in Needs you"
        );
        // Another row is where it was.
        assert_eq!(p.q().group_of(PR_NEEDS_YOU_TOO), QueueGroup::NeedsYou);
    }
}

pq_test! {
    async fn a_defer_with_a_person_a_date_and_no_resurfacing_is_stored_as_signed_with_the_at_sign_dropped() {
        let mut p = Pq::new().await;
        let c = Change::defer(PR_NEEDS_YOU_TOO, "waiting on the schema review")
            .deferred_to("@dave")
            .until("2026-12-20T10:00:00Z")
            .resurface(false);
        let revision = assert_applied(&p.apply(&c).await);

        let states = p.states_settle("the store to publish", 1).await;
        let e = &states[0];
        assert_eq!(e.state, ManualState::Deferred);
        assert_eq!(e.deferred_to.as_deref(), Some("dave"));
        assert_eq!(e.until, Some(queue_ts("2026-12-20T10:00:00Z")));
        assert!(!e.resurface_on_new_head);
        assert_eq!(e.set_by.kind, SetByKind::Operator);
        assert_eq!(e.set_by.label, PHONE);
        assert_eq!(p.q().revision(), revision);
        assert_eq!(p.q().group_of(PR_NEEDS_YOU_TOO), QueueGroup::Deferred);
        let facts = p.q().row(PR_NEEDS_YOU_TOO).hidden.expect("hidden facts");
        assert_eq!(facts.deferred_to.as_deref(), Some("dave"));
        assert_eq!(facts.until, Some(queue_ts("2026-12-20T10:00:00Z")));
    }
}

pq_test! {
    async fn an_ignore_with_a_date_and_until_head_changes_off_is_stored_as_signed() {
        let mut p = Pq::new().await;
        let c = Change::ignore(PR_NEEDS_YOU, "not mine to review")
            .until("2026-12-30")
            .head_changes(false);
        assert_applied(&p.apply(&c).await);

        let states = p.states_settle("the store to publish", 1).await;
        let e = &states[0];
        assert_eq!(e.state, ManualState::Ignored);
        // A bare date is midnight of that day in the queue's zone (UTC here).
        assert_eq!(e.until, Some(queue_ts("2026-12-30T00:00:00Z")));
        assert!(!e.resurface_on_new_head);
        assert_eq!(e.set_by.label, PHONE);
        assert_eq!(p.q().group_of(PR_NEEDS_YOU), QueueGroup::Ignored);
    }
}

pq_test! {
    async fn a_defer_and_an_ignore_that_name_no_flag_use_the_defaults_and_a_defer_comes_back_in_seven_days() {
        let mut p = Pq::new().await;
        assert_applied(&p.apply(&Change::defer(PR_NEEDS_YOU, "later")).await);
        assert_applied(&p.apply(&Change::ignore(PR_NEEDS_YOU_TOO, "not mine")).await);
        let states = p.states_settle("the store to publish", 2).await;
        let of = |n: u64| states.iter().find(|e| e.number == n).unwrap().clone();
        let deferred = of(PR_NEEDS_YOU);
        assert!(deferred.resurface_on_new_head, "defer: a new head brings it back");
        assert_eq!(deferred.until, Some(queue_ts("2026-12-22T10:00:00Z")));
        assert_eq!(deferred.deferred_to, None);
        let ignored = of(PR_NEEDS_YOU_TOO);
        assert!(ignored.resurface_on_new_head, "ignore: a new head brings it back");
        assert_eq!(ignored.until, None);
    }
}

pq_test! {
    async fn a_hold_with_an_until_keeps_it_and_a_held_pr_stays_held() {
        let mut p = Pq::new().await;
        let c = Change::hold(PR_NEEDS_YOU, "parked").until("2026-12-25");
        assert_applied(&p.apply(&c).await);
        let states = p.states_settle("the store to publish", 1).await;
        assert_eq!(states[0].until, Some(queue_ts("2026-12-25T00:00:00Z")));
        assert_eq!(states[0].state, ManualState::Held);
    }
}

pq_test! {
    async fn an_unhide_of_a_held_pr_clears_it_and_the_row_is_back_in_needs_you() {
        let mut p = Pq::new().await;
        let held = assert_applied(&p.apply(&Change::hold(PR_NEEDS_YOU, "parked")).await);
        p.states_settle("the hold to publish", 1).await;
        assert_eq!(p.q().group_of(PR_NEEDS_YOU), QueueGroup::Held);

        let shown = assert_applied(&p.apply(&Change::unhide(PR_NEEDS_YOU)).await);
        assert!(shown > held, "the unhide moved the queue on");
        p.states_settle("the clear to publish", 0).await;
        assert_eq!(p.q().group_of(PR_NEEDS_YOU), QueueGroup::NeedsYou);
        assert_eq!(p.q().revision(), shown);
        assert!(p.q().row(PR_NEEDS_YOU).hidden.is_none());
    }
}

pq_test! {
    async fn an_unhide_of_a_row_waiting_on_its_author_shows_it_in_needs_you_as_the_operator() {
        let mut p = Pq::new().await;
        assert_eq!(p.q().group_of(PR_AWAITING_AUTHOR), QueueGroup::AwaitingAuthor);
        assert_applied(&p.apply(&Change::unhide(PR_AWAITING_AUTHOR)).await);
        let states = p.states_settle("the store to publish", 1).await;
        assert_eq!(states[0].state, ManualState::ShownByHand);
        assert_eq!(states[0].set_by.kind, SetByKind::Operator);
        assert_eq!(states[0].set_by.label, PHONE);
        assert_eq!(p.q().group_of(PR_AWAITING_AUTHOR), QueueGroup::NeedsYou);
    }
}

pq_test! {
    async fn two_changes_with_different_action_ids_are_each_applied_and_the_second_sees_the_first() {
        let mut p = Pq::new().await;
        let first = assert_applied(&p.apply(&Change::hold(PR_NEEDS_YOU, "parked")).await);
        let second = assert_applied(
            &p.apply(&Change::ignore(PR_NEEDS_YOU_TOO, "not mine")).await,
        );
        assert!(second > first);
        // The same PR again, with another reason: one note, the latest.
        let third = assert_applied(&p.apply(&Change::hold(PR_NEEDS_YOU, "parked again")).await);
        assert!(third > second);
        let states = p.states_settle("the store to publish", 2).await;
        let held = states.iter().find(|e| e.number == PR_NEEDS_YOU).unwrap();
        assert_eq!(held.reason, "parked again");
        assert_eq!(p.q().applies(), 3);
        // The PR's history says it was set, then changed.
        let history = p.q().handle.history(REPO, PR_NEEDS_YOU).await.unwrap();
        assert_eq!(history.len(), 2, "{history:?}");
    }
}

pq_test! {
    async fn the_same_change_sent_again_under_a_new_action_id_is_answered_and_changes_nothing() {
        let mut p = Pq::new().await;
        let first = assert_applied(&p.apply(&Change::hold(PR_NEEDS_YOU, "parked")).await);
        let again = assert_applied(&p.apply(&Change::hold(PR_NEEDS_YOU, "parked")).await);
        assert_eq!(again, first, "the queue did not move");
        let states = p.states_settle("the store to publish", 1).await;
        assert_eq!(states.len(), 1);
        let history = p.q().handle.history(REPO, PR_NEEDS_YOU).await.unwrap();
        assert_eq!(history.len(), 1, "one write in the audit: {history:?}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Q2c-2: each gate refuses, with its reason, and changes nothing
// ═════════════════════════════════════════════════════════════════════════════

pq_test! {
    async fn a_device_that_does_not_hold_act_is_refused_not_accepted_and_a_refusal_is_for_good() {
        let mut p = Pq::without_act().await;
        let c = Change::hold(PR_NEEDS_YOU, "parked");
        let s = p.change(&c);
        assert_eq!(p.run(&s).await, vec![t_refused(ActRefusal::NotAccepted)]);
        p.assert_untouched("a device on Watch");

        // Raised to Act afterwards, the same frame is told the same: the
        // refusal stands. A new signed frame is a new action and is taken.
        grant_act(&mut p.admin, &mut p.phone, &p.key).await;
        assert_eq!(p.run(&s).await, vec![t_refused(ActRefusal::NotAccepted)]);
        p.assert_untouched("a refused frame sent again");
        assert_applied(&p.apply(&c).await);
    }
}

pq_test! {
    async fn a_device_whose_act_was_withdrawn_is_refused_not_accepted() {
        let mut p = Pq::new().await;
        p.rig
            .registry
            .withdraw_act(&p.phone.id)
            .expect("Act withdrawn");
        let story = p.apply(&Change::hold(PR_NEEDS_YOU, "parked")).await;
        assert_eq!(story, vec![t_refused(ActRefusal::NotAccepted)]);
        p.assert_untouched("a device whose Act was withdrawn");
    }
}

pq_test! {
    async fn a_signature_that_is_not_the_phones_for_this_change_is_bad_proof() {
        let mut p = Pq::new().await;
        let c = Change::hold(PR_NEEDS_YOU, "parked");
        let now = p.now_ms();
        let other_key = DeviceKey::new();
        let host = p.host.clone();

        // 1. Random bytes for a signature.
        let mut junk = p.change(&c);
        junk.frame["proof"]["sig"] = json!(URL_SAFE_NO_PAD.encode([7u8; 70]));
        // 2. A valid signature by another key.
        let by_other = Signer::new(&other_key, &p.phone.id).change(&host, &c, now);
        // 3. Signed for another host, sent to this one.
        let other_host = p.signer().change_signed_for(&host, "sendai", "perri_queue", "perri", &c, now);
        // 4. Signed for another tag (a session's) or another verb.
        let other_tag = p.signer().change_signed_for(&host, &host, "perri_queue", TAG, &c, now);
        let other_kind = p.signer().change_signed_for(&host, &host, "decide", "perri", &c, now);
        // 5. Signed by this phone's key as another device.
        let other_device = Signer::new(&p.key, "dev-someone-else").change(&host, &c, now);
        for (what, s) in [
            ("random bytes", junk),
            ("another key", by_other),
            ("another host", other_host),
            ("another tag", other_tag),
            ("another verb", other_kind),
            ("another device", other_device),
        ] {
            assert_eq!(
                p.run(&s).await,
                vec![t_refused(ActRefusal::BadProof)],
                "{what}"
            );
        }
        p.assert_untouched("a bad proof");
        // A genuine one is taken: the refusals did not burn anything.
        assert_applied(&p.apply(&c).await);
    }
}

pq_test! {
    async fn a_change_older_than_sixty_seconds_is_expired_and_one_from_the_future_is_clock_skew() {
        let mut p = Pq::new().await;
        let c = Change::hold(PR_NEEDS_YOU, "parked");

        let stale = p.change(&c);
        p.advance(Duration::from_secs(61));
        assert_eq!(p.run(&stale).await, vec![t_refused(ActRefusal::Expired)]);

        let host = p.host.clone();
        let future = p.signer().change(&host, &c, p.now_ms() + 11_000);
        assert_eq!(p.run(&future).await, vec![t_refused(ActRefusal::ClockSkew)]);
        p.assert_untouched("a stale or future change");

        // Signed now, it is fresh again.
        assert_applied(&p.apply(&c).await);
    }
}

pq_test! {
    async fn a_change_59_seconds_old_is_taken() {
        let mut p = Pq::new().await;
        let s = p.change(&Change::hold(PR_NEEDS_YOU, "parked"));
        p.advance(Duration::from_secs(59));
        assert_applied(&p.run(&s).await);
    }
}

pq_test! {
    async fn the_proof_is_judged_before_the_age_and_the_age_before_the_content() {
        let mut p = Pq::new().await;
        let host = p.host.clone();
        let c = Change::hold(PR_NEEDS_YOU, "parked");
        let long = Change::hold(PR_NEEDS_YOU, &"x".repeat(141));
        let stale_bad = Signer::new(&DeviceKey::new(), &p.phone.id).change(&host, &c, p.now_ms());
        let stale_long = p.change(&long);
        p.advance(Duration::from_secs(61));
        // Stale and signed by another key: the proof first.
        assert_eq!(p.run(&stale_bad).await, vec![t_refused(ActRefusal::BadProof)]);
        // Stale and over its length: the age first.
        assert_eq!(p.run(&stale_long).await, vec![t_refused(ActRefusal::Expired)]);
        p.assert_untouched("the order of the gates");
    }
}

pq_test! {
    async fn the_same_signed_change_sent_twice_returns_the_recorded_result_and_is_applied_once() {
        let mut p = Pq::new().await;
        let s = p.change(&Change::hold(PR_NEEDS_YOU, "parked"));
        let revision = assert_applied(&p.run(&s).await);

        // Sent again, even long after it would have expired: the recorded
        // result, the same revision, nothing applied.
        for after in [Duration::ZERO, Duration::from_secs(120)] {
            p.advance(after);
            let again = p.run(&s).await;
            assert_eq!(again.len(), 1, "{again:?}");
            assert_eq!(again[0].state, ActState::Answered, "{again:?}");
            assert_eq!(again[0].revision, Some(revision), "{again:?}");
            assert_eq!(again[0].reason, None);
        }
        assert_eq!(p.q().applies(), 1, "the queue was asked once");
        assert_eq!(p.q().revision(), revision);
        let history = p.q().handle.history(REPO, PR_NEEDS_YOU).await.unwrap();
        assert_eq!(history.len(), 1, "one write in the audit: {history:?}");
        assert_eq!(
            received_lines(&p.log_path()).len(),
            1,
            "one durable record of it"
        );
    }
}

pq_test! {
    async fn a_refused_change_sent_again_is_refused_again_and_applied_never() {
        let mut p = Pq::new().await;
        let s = p.change(&Change::hold(PR_NEEDS_YOU, &"é".repeat(141)));
        assert_eq!(p.run(&s).await, vec![t_refused(ActRefusal::TooLong)]);
        assert_eq!(p.run(&s).await, vec![t_refused(ActRefusal::TooLong)]);
        p.assert_untouched("a refused change sent twice");
    }
}

pq_test! {
    async fn a_reason_of_141_characters_is_too_long_and_140_is_taken() {
        let mut p = Pq::new().await;
        // Characters, not bytes: 140 two-byte characters is 280 bytes.
        let story = p.apply(&Change::hold(PR_NEEDS_YOU, &"é".repeat(141))).await;
        assert_eq!(story, vec![t_refused(ActRefusal::TooLong)]);
        p.assert_untouched("a reason of 141 characters");

        let story = p.apply(&Change::hold(PR_NEEDS_YOU, &"é".repeat(140))).await;
        assert_applied(&story);
    }
}

pq_test! {
    async fn a_reason_that_is_blank_or_has_a_line_break_a_tab_or_a_hidden_character_is_malformed() {
        let mut p = Pq::new().await;
        for (what, reason) in [
            ("blank", "   "),
            ("a line break", "one\ntwo"),
            ("a carriage return", "one\rtwo"),
            ("a tab", "one\ttwo"),
            ("a zero-width space", "one\u{200b}two"),
            ("a bidi override", "one\u{202e}two"),
        ] {
            let story = p.apply(&Change::hold(PR_NEEDS_YOU, reason)).await;
            assert_eq!(story, vec![t_refused(ActRefusal::Malformed)], "{what}");
        }
        p.assert_untouched("a reason that is not one line of visible text");
    }
}

pq_test! {
    async fn a_deferred_to_that_is_not_a_login_is_malformed() {
        let mut p = Pq::new().await;
        for bad in ["", "@", "da ve", "dave/x", "dave\n", &"a".repeat(40)] {
            let c = Change::defer(PR_NEEDS_YOU, "later").deferred_to(bad);
            assert_eq!(
                p.apply(&c).await,
                vec![t_refused(ActRefusal::Malformed)],
                "{bad:?}"
            );
        }
        p.assert_untouched("a deferred_to that is not a login");
    }
}

pq_test! {
    async fn a_verb_this_daemon_does_not_know_is_malformed_before_the_signature_is_looked_at() {
        let mut p = Pq::new().await;
        // Signed for `hold`, sent as `frob`: the shape check comes first, so the
        // answer is not bad_proof.
        for op in ["frob", "HOLD", "merge", ""] {
            let s = p.change(&Change::hold(PR_NEEDS_YOU, "parked")).with("op", json!(op));
            assert_eq!(
                p.run(&s).await,
                vec![t_refused(ActRefusal::Malformed)],
                "{op:?}"
            );
        }
        p.assert_untouched("an unknown verb");
    }
}

pq_test! {
    async fn an_argument_the_verb_does_not_take_or_a_missing_one_it_needs_is_malformed() {
        let mut p = Pq::new().await;
        let cases: Vec<(&str, Change)> = vec![
            (
                "deferred_to on a hold",
                Change::hold(PR_NEEDS_YOU, "x").deferred_to("dave"),
            ),
            (
                "deferred_to on an ignore",
                Change::ignore(PR_NEEDS_YOU, "x").deferred_to("dave"),
            ),
            (
                "resurface_on_new_head on a hold",
                Change::hold(PR_NEEDS_YOU, "x").resurface(true),
            ),
            (
                "resurface_on_new_head on an ignore",
                Change::ignore(PR_NEEDS_YOU, "x").resurface(false),
            ),
            (
                "until_head_changes on a hold",
                Change::hold(PR_NEEDS_YOU, "x").head_changes(true),
            ),
            (
                "until_head_changes on a defer",
                Change::defer(PR_NEEDS_YOU, "x").head_changes(false),
            ),
            (
                "a reason on an unhide",
                Change {
                    reason: Some("x".into()),
                    ..Change::unhide(PR_NEEDS_YOU)
                },
            ),
            (
                "an until on an unhide",
                Change::unhide(PR_NEEDS_YOU).until("2026-12-20"),
            ),
            (
                "no reason on a hold",
                Change {
                    reason: None,
                    ..Change::hold(PR_NEEDS_YOU, "x")
                },
            ),
            (
                "no reason on a defer",
                Change {
                    reason: None,
                    ..Change::defer(PR_NEEDS_YOU, "x")
                },
            ),
            (
                "no reason on an ignore",
                Change {
                    reason: None,
                    ..Change::ignore(PR_NEEDS_YOU, "x")
                },
            ),
            (
                "an empty until",
                Change::hold(PR_NEEDS_YOU, "x").until(""),
            ),
            (
                "an until with a line break",
                Change::hold(PR_NEEDS_YOU, "x").until("2026-12-20\nhold"),
            ),
            (
                "PR number zero",
                Change {
                    number: 0,
                    ..Change::hold(PR_NEEDS_YOU, "x")
                },
            ),
            (
                "a repo that is not owner/name",
                Change {
                    repo: "app".into(),
                    ..Change::hold(PR_NEEDS_YOU, "x")
                },
            ),
        ];
        for (what, c) in &cases {
            let story = p.apply(c).await;
            assert_eq!(story, vec![t_refused(ActRefusal::Malformed)], "{what}");
        }
        p.assert_untouched("an argument the verb does not take");
    }
}

pq_test! {
    async fn an_until_in_the_past_or_over_thirty_days_ahead_is_malformed_when_the_queue_judges_it() {
        let mut p = Pq::new().await;
        // The queue's clock is fixed at 2026-12-15T10:00:00Z.
        for (what, until) in [
            ("in the past", "2026-12-14"),
            ("now", "2026-12-15T10:00:00Z"),
            ("past 30 days", "2027-01-20"),
            ("not a date", "next week"),
        ] {
            let story = p
                .apply(&Change::hold(PR_NEEDS_YOU, "parked").until(until))
                .await;
            assert_eq!(
                story,
                vec![t_received(), t_refused(ActRefusal::Malformed)],
                "{what}"
            );
        }
        assert!(p.q().states().is_empty());
        assert_eq!(p.q().revision(), p.base_revision);
        // Exactly 30 days ahead is the last day taken.
        assert_applied(
            &p.apply(&Change::hold(PR_NEEDS_YOU, "parked").until("2027-01-14T10:00:00Z"))
                .await,
        );
    }
}

pq_test! {
    async fn a_pr_that_is_not_in_the_ledger_is_not_found_for_every_verb_and_nothing_is_written() {
        let mut p = Pq::new().await;
        for c in [
            Change::hold(PR_NOT_IN_LEDGER, "parked"),
            Change::defer(PR_NOT_IN_LEDGER, "later"),
            Change::ignore(PR_NOT_IN_LEDGER, "not mine"),
            Change::unhide(PR_NOT_IN_LEDGER),
        ] {
            let story = p.apply(&c).await;
            assert_eq!(
                story,
                vec![t_received(), t_refused(ActRefusal::NotFound)],
                "{}",
                c.op
            );
        }
        assert!(p.q().states().is_empty());
        assert_eq!(p.q().revision(), p.base_revision);
        assert_eq!(p.q().applies(), 4, "the store judged each");
    }
}

pq_test! {
    async fn an_unhide_of_a_row_waiting_on_its_checks_with_no_note_to_clear_has_no_effect_on_checks() {
        let mut p = Pq::new().await;
        assert_eq!(p.q().group_of(PR_WAITING_ON_CHECKS), QueueGroup::CiNotReady);
        let story = p.apply(&Change::unhide(PR_WAITING_ON_CHECKS)).await;
        assert_eq!(
            story,
            vec![t_received(), t_refused(ActRefusal::NoEffectOnChecks)]
        );
        assert!(p.q().states().is_empty());
        assert_eq!(p.q().revision(), p.base_revision);
        assert_eq!(p.q().group_of(PR_WAITING_ON_CHECKS), QueueGroup::CiNotReady);
    }
}

pq_test! {
    async fn a_primary_whose_perri_queue_is_not_running_refuses_perri_off() {
        let mut p = Pq::without_a_queue().await;
        let story = p.apply(&Change::hold(PR_NEEDS_YOU, "parked")).await;
        assert_eq!(story, vec![t_received(), t_refused(ActRefusal::PerriOff)]);
        // The phone is not offered the verb either (Q2c-5).
        assert!(!p.phone.conn.features().iter().any(|f| f == FEATURE));
    }
}

pq_test! {
    async fn a_host_naming_a_satellite_or_a_work_mac_is_host_unreachable_and_that_host_is_sent_nothing() {
        let mut p = Pq::new().await;
        let mut personal = raw_sat(&p.rig, "sat-pq", Egress::Personal).await;
        let mut work = raw_sat(&p.rig, "work-pq", Egress::Work).await;
        let c = Change::hold(PR_NEEDS_YOU, "parked");
        for host in ["sat-pq", "work-pq", "nobody-by-that-name"] {
            let s = p.signer().change(host, &c, p.now_ms());
            assert_eq!(
                p.run(&s).await,
                vec![t_refused(ActRefusal::HostUnreachable)],
                "{host}"
            );
        }
        personal.settle().await;
        work.settle().await;
        assert!(!personal.was_sent_an_act(), "the satellite was sent an action");
        assert!(!work.was_sent_an_act(), "the work Mac was sent an action");
        p.assert_untouched("a host that is not the primary");
    }
}

pq_test! {
    async fn a_refused_host_is_final_even_after_the_satellite_comes_to_hold_the_name() {
        let mut p = Pq::new().await;
        let c = Change::hold(PR_NEEDS_YOU, "parked");
        let s = p.signer().change("sat-pq", &c, p.now_ms());
        assert_eq!(p.run(&s).await, vec![t_refused(ActRefusal::HostUnreachable)]);
        let mut personal = raw_sat(&p.rig, "sat-pq", Egress::Personal).await;
        assert_eq!(p.run(&s).await, vec![t_refused(ActRefusal::HostUnreachable)]);
        personal.settle().await;
        assert!(!personal.was_sent_an_act());
        p.assert_untouched("a change for a satellite");
    }
}

pq_test! {
    async fn the_121st_change_in_an_hour_is_rate_limited_and_the_hour_after_it_is_taken_again() {
        let mut p = Pq::new().await;
        // 120 changes are allowed an hour, however they end: these are signed
        // and fresh and are refused on their content, after the limit counted them.
        let over = "x".repeat(141);
        for _ in 0..120 {
            let story = p.apply(&Change::hold(PR_NEEDS_YOU, &over)).await;
            assert_eq!(story, vec![t_refused(ActRefusal::TooLong)]);
        }
        let story = p.apply(&Change::hold(PR_NEEDS_YOU, "parked")).await;
        assert_eq!(story, vec![t_refused(ActRefusal::RateLimited)]);
        p.assert_untouched("a change over the hourly limit");

        p.advance(Duration::from_secs(3601));
        assert_applied(&p.apply(&Change::hold(PR_NEEDS_YOU, "parked")).await);
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Q2c-3: the signature covers every field of the body
// ═════════════════════════════════════════════════════════════════════════════

pq_test! {
    async fn changing_the_reason_or_deferred_to_after_signing_is_bad_proof() {
        let mut p = Pq::new().await;
        let c = Change::defer(PR_NEEDS_YOU, "waiting on the schema review").deferred_to("dave");
        let signed = p.change(&c);
        let cases: Vec<(&str, Signed)> = vec![
            (
                "another reason",
                signed.clone().with("reason", json!("something else entirely")),
            ),
            (
                "the reason with a space added",
                signed.clone().with("reason", json!("waiting on the schema review ")),
            ),
            (
                "another deferred_to",
                signed.clone().with("deferred_to", json!("mallory")),
            ),
            (
                "deferred_to with the at sign",
                signed.clone().with("deferred_to", json!("@dave")),
            ),
            ("no deferred_to", signed.clone().without("deferred_to")),
        ];
        for (what, s) in &cases {
            assert_eq!(
                p.run(s).await,
                vec![t_refused(ActRefusal::BadProof)],
                "{what}"
            );
        }
        // A deferred_to that was not signed, and added after.
        let bare = p.change(&Change::defer(PR_NEEDS_YOU, "later"));
        let added = bare.clone().with("deferred_to", json!("dave"));
        assert_eq!(p.run(&added).await, vec![t_refused(ActRefusal::BadProof)]);
        p.assert_untouched("a change made after signing");

        // The frames as signed are genuine, and the refusals above did not
        // burn their ids.
        assert_applied(&p.run(&signed).await);
    }
}

pq_test! {
    async fn changing_the_pr_the_verb_the_until_or_a_flag_after_signing_is_bad_proof() {
        let mut p = Pq::new().await;
        let hold = p.change(&Change::hold(PR_NEEDS_YOU, "parked").until("2026-12-20"));
        let defer = p.change(&Change::defer(PR_NEEDS_YOU, "later"));
        let ignore = p.change(&Change::ignore(PR_NEEDS_YOU, "not mine"));
        let cases: Vec<(&str, Signed)> = vec![
            ("another number", hold.clone().with("number", json!(PR_NEEDS_YOU_TOO))),
            ("another repo", hold.clone().with("repo", json!("example-org/other"))),
            ("another until", hold.clone().with("until", json!("2026-12-21"))),
            ("no until", hold.clone().without("until")),
            ("a hold made an ignore", hold.clone().with("op", json!("ignore"))),
            ("a hold made a defer", hold.clone().with("op", json!("defer"))),
            ("an until added", defer.clone().with("until", json!("2026-12-20"))),
            (
                "resurface_on_new_head turned off",
                defer.clone().with("resurface_on_new_head", json!(false)),
            ),
            (
                "until_head_changes turned off",
                ignore.clone().with("until_head_changes", json!(false)),
            ),
        ];
        for (what, s) in &cases {
            assert_eq!(
                p.run(s).await,
                vec![t_refused(ActRefusal::BadProof)],
                "{what}"
            );
        }
        p.assert_untouched("a change made after signing");
        // The three as signed are genuine.
        assert_applied(&p.run(&hold).await);
        assert_applied(&p.run(&ignore).await);
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Q2c-4: only the Act hook takes it; the other queue verbs stay the app's
// ═════════════════════════════════════════════════════════════════════════════

/// Send `text` as a raw frame and everything the peer is told by the time it
/// answers a Ping.
async fn told_by(conn: &mut Conn, text: String) -> Vec<ServerMsg> {
    conn.take_all();
    conn.send_text(text).await;
    conn.sync().await;
    conn.take_all()
}

fn is_a_result(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::DeviceActResult { .. })
}

pq_test! {
    async fn a_tcp_peer_that_sends_a_signed_perri_queue_is_refused_and_nothing_is_applied() {
        let p = Pq::new().await;
        let s = p.change(&Change::hold(PR_NEEDS_YOU, "parked"));
        let mut tcp = p.rig.tcp_raw().await;
        tcp.handshake(&[], vec![], false).await;
        let told = told_by(&mut tcp, s.text()).await;
        assert!(!told.iter().any(is_a_result), "{told:?}");
        assert!(
            told.iter().any(|m| matches!(m, ServerMsg::Error { .. })),
            "a refusal was told: {told:?}"
        );
        p.assert_untouched("a TCP peer");
    }
}

pq_test! {
    async fn a_local_process_and_even_the_verified_app_are_refused_a_perri_queue_and_nothing_is_applied() {
        let p = Pq::new().await;
        let s = p.change(&Change::hold(PR_NEEDS_YOU, "parked"));
        for (who, as_app) in [("a local process", false), ("the verified app", true)] {
            let mut local = p.rig.unix(vec![], as_app).await;
            let told = told_by(&mut local, s.text()).await;
            assert!(!told.iter().any(is_a_result), "{who}: {told:?}");
            assert!(
                told.iter().any(|m| matches!(m, ServerMsg::Error { .. })),
                "{who}: a refusal was told: {told:?}"
            );
        }
        p.assert_untouched("a local peer");
    }
}

pq_test! {
    async fn a_satellites_uplink_that_sends_a_signed_perri_queue_is_refused_and_nothing_is_applied() {
        let p = Pq::new().await;
        let mut sat = raw_sat(&p.rig, "sat-pq", Egress::Personal).await;
        let s = p.change(&Change::hold(PR_NEEDS_YOU, "parked"));
        let msg: ClientMsg = serde_json::from_value(s.frame.clone()).expect("a frame the daemon decodes");
        sat.send(&UplinkFrame::Client { msg }).await;
        sat.next("a refusal", |f| f["msg"]["type"] == "error").await;
        sat.settle().await;
        assert!(!sat.was_sent_an_act());
        p.assert_untouched("a satellite's uplink");
    }
}

pq_test! {
    async fn the_apps_own_queue_verbs_and_a_satellites_forwarded_writes_stay_refused_to_every_network_peer() {
        let mut p = Pq::new().await;
        let act = json!({
            "type": "perri_queue_act", "request_id": "req-1", "op": "hold",
            "repo": REPO, "number": PR_NEEDS_YOU, "reason": "parked"
        });
        let history = json!({
            "type": "perri_queue_history", "request_id": "req-2",
            "repo": REPO, "number": PR_NEEDS_YOU
        });
        let hidden = json!({
            "type": "perri_hidden_write", "request_id": "req-3", "op": "hold",
            "repo": REPO, "number": PR_NEEDS_YOU, "reason": "parked",
            "actor": {"kind": "operator", "label": "example-satellite"}
        });
        let hidden_history = json!({
            "type": "perri_hidden_history", "request_id": "req-4",
            "repo": REPO, "number": PR_NEEDS_YOU
        });
        let mut tcp = p.rig.tcp_raw().await;
        tcp.handshake(&[], vec![], false).await;
        for (peer, conn) in [("a TCP peer", &mut tcp), ("a paired device", &mut p.phone.conn)] {
            for frame in [&act, &history, &hidden, &hidden_history] {
                let told = told_by(conn, frame.to_string()).await;
                let kind = frame["type"].as_str().unwrap();
                // Whatever the refusal is worded as, it is not an `ok` and it
                // carries no revision.
                let outcomes: Vec<&str> = told
                    .iter()
                    .filter_map(|m| match m {
                        ServerMsg::PerriQueueActResult { outcome, revision, group, .. }
                        | ServerMsg::PerriHiddenWriteResult { outcome, revision, group, .. } => {
                            assert!(revision.is_none() && group.is_none(), "{peer} {kind}: {m:?}");
                            Some(outcome.as_str())
                        }
                        ServerMsg::PerriQueueHistoryResp { outcome, entries, .. }
                        | ServerMsg::PerriHiddenHistoryResp { outcome, entries, .. } => {
                            assert!(entries.is_empty(), "{peer} {kind}: {m:?}");
                            Some(outcome.as_str())
                        }
                        _ => None,
                    })
                    .collect();
                assert!(
                    !outcomes.is_empty() && outcomes.iter().all(|o| *o != "ok"),
                    "{peer} {kind}: {told:?}"
                );
            }
        }
        p.assert_untouched("the app's own queue verbs from a network peer");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Q2c-5: only a primary that keeps the states lists the verb
// ═════════════════════════════════════════════════════════════════════════════

pq_test! {
    async fn a_primary_whose_queue_runs_lists_the_verb_to_a_device_and_to_a_local_peer() {
        let p = Pq::new().await;
        assert!(
            p.phone.conn.features().iter().any(|f| f == FEATURE),
            "{:?}",
            p.phone.conn.features()
        );
        let local = p.rig.unix(vec![], false).await;
        assert!(local.features().iter().any(|f| f == FEATURE));
    }
}

pq_test! {
    async fn a_primary_with_no_queue_handle_does_not_list_the_verb() {
        let p = Pq::without_a_queue().await;
        assert!(!p.phone.conn.features().iter().any(|f| f == FEATURE));
        // The rest of what it lists is unchanged.
        assert!(p.phone.conn.features().iter().any(|f| f == "act_decide_v1"));
    }
}

pq_test! {
    async fn a_primary_whose_states_are_a_replica_or_off_does_not_list_the_verb() {
        for mode in [StoreMode::Replica, StoreMode::Off] {
            let (handle, _commands) = HiddenStoreHandle::channel_for("example-primary", mode);
            let p = Pq::start(Some(handle), None, true).await;
            assert!(
                !p.phone.conn.features().iter().any(|f| f == FEATURE),
                "{mode:?}: {:?}",
                p.phone.conn.features()
            );
        }
    }
}

pq_test! {
    async fn a_satellite_and_a_work_mac_never_list_the_verb_even_with_a_queue_handle() {
        let primary = Rig::new().await;
        for (name, egress) in [("sat-pq", Egress::Personal), ("work-pq", Egress::Work)] {
            let sat = join(&primary, name, egress, true).await;
            // The strongest case: its own manual states, in `Home` mode.
            let (handle, _commands) = HiddenStoreHandle::channel("example-satellite");
            sat.session_mgr
                .lock()
                .unwrap()
                .configure_perri_queue_handle(handle);
            let conn = Rig::unix_at(&sat.socket, vec![]).await;
            assert!(
                !conn.features().iter().any(|f| f == FEATURE),
                "{name}: {:?}",
                conn.features()
            );
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Q2c-6: the Device activity log and the daemon's log hold closed words only
// ═════════════════════════════════════════════════════════════════════════════

/// The keys a Device activity line may carry: closed facts, never text.
const LOG_KEYS: &[&str] = &[
    "ts",
    "device_id",
    "device_name",
    "host",
    "tag",
    "focus_label",
    "kind",
    "action_id",
    "result",
    "reason",
    "suppressed",
    "op",
];

pq_test! {
    async fn a_successful_change_is_two_log_lines_of_closed_words_with_exactly_these_keys() {
        let mut p = Pq::new().await;
        let c = Change::defer(PR_NEEDS_YOU, SENTINEL_REASON)
            .deferred_to(SENTINEL_DEFERRED_TO)
            .until("2026-12-20");
        let s = p.change(&c);
        assert_applied(&p.run(&s).await);

        let raw = raw_log(&p.log_path());
        let lines: Vec<Value> = raw
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "received, then answered: {raw}");
        for (line, result) in lines.iter().zip(["received", "answered"]) {
            let mut keys: Vec<&str> = line
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            keys.sort_unstable();
            assert_eq!(
                keys,
                [
                    "action_id", "device_id", "device_name", "host", "kind", "op", "result",
                    "tag", "ts"
                ],
                "{line}"
            );
            assert_eq!(line["kind"], "changed_review_queue");
            assert_eq!(line["op"], "defer");
            assert_eq!(line["result"], result);
            assert_eq!(line["tag"], "perri");
            assert_eq!(line["host"], p.host.as_str());
            assert_eq!(line["action_id"], s.id.as_str());
        }
    }
}

pq_test! {
    async fn no_repo_number_reason_person_or_date_is_in_the_activity_log_or_the_daemons_log_for_any_outcome() {
        let mut p = Pq::new().await;
        let long = format!("{SENTINEL_REASON}{}", "x".repeat(140));

        // Every verb, applied.
        let applied = [
            Change::hold(PR_NEEDS_YOU, SENTINEL_REASON),
            Change::defer(PR_NEEDS_YOU_TOO, SENTINEL_REASON)
                .deferred_to(SENTINEL_DEFERRED_TO)
                .until("2026-12-20"),
            Change::ignore(PR_RULE_HELD, SENTINEL_REASON).until("2026-12-21"),
            Change::unhide(PR_NEEDS_YOU),
        ];
        for c in &applied {
            assert_applied(&p.apply(c).await);
        }
        // And every way to be refused that names the change.
        let tampered = p
            .change(&Change::hold(PR_NEEDS_YOU, SENTINEL_REASON))
            .with("reason", json!(format!("{SENTINEL_REASON}-changed")));
        let expired = p.change(&Change::hold(PR_NEEDS_YOU, SENTINEL_REASON));
        let refused: Vec<(&str, Signed)> = vec![
            ("too long", p.change(&Change::hold(PR_NEEDS_YOU, &long))),
            (
                "malformed",
                p.change(&Change::hold(PR_NEEDS_YOU, &format!("{SENTINEL_REASON}\nsecond"))),
            ),
            (
                "an argument the verb does not take",
                p.change(&Change::hold(PR_NEEDS_YOU, SENTINEL_REASON).deferred_to(SENTINEL_DEFERRED_TO)),
            ),
            ("bad proof", tampered),
            (
                "not found",
                p.change(&Change::hold(PR_NOT_IN_LEDGER, SENTINEL_REASON)),
            ),
            (
                "no effect on checks",
                p.change(&Change::unhide(PR_WAITING_ON_CHECKS)),
            ),
            (
                "another host",
                p.signer().change(
                    "sat-pq",
                    &Change::hold(PR_NEEDS_YOU, SENTINEL_REASON),
                    p.now_ms(),
                ),
            ),
        ];
        for (what, s) in &refused {
            let told = p.run(s).await;
            assert_eq!(told.last().unwrap().state, ActState::Refused, "{what}: {told:?}");
        }
        p.advance(Duration::from_secs(61));
        let told = p.run(&expired).await;
        assert_eq!(told, vec![t_refused(ActRefusal::Expired)]);

        // The activity log: only closed words, whatever the line is about.
        let raw = raw_log(&p.log_path());
        assert!(!raw.is_empty());
        for line in raw.lines() {
            let v: Value = serde_json::from_str(line).unwrap();
            for key in v.as_object().unwrap().keys() {
                assert!(LOG_KEYS.contains(&key.as_str()), "{key} in {line}");
            }
        }
        for entry in p.log_lines() {
            // `op` is one of four closed words wherever a line has one, and a
            // `changed_review_queue` line always has it. (A refusal of a change
            // already recorded is a `refused_action` line, as for every verb.)
            let closed = |op: &Option<String>| {
                matches!(op.as_deref(), Some("defer" | "ignore" | "hold" | "unhide"))
            };
            match entry.kind {
                ActivityKind::ChangedReviewQueue => assert!(closed(&entry.op), "{entry:?}"),
                _ => assert!(entry.op.is_none() || closed(&entry.op), "{entry:?}"),
            }
            // The host is the one the change was addressed to: this one, or
            // (for the refused change that named it) the satellite's name.
            assert!(
                entry.host == p.host || entry.host == "sat-pq",
                "{entry:?}"
            );
        }
        let ops: Vec<String> = p
            .log_lines()
            .into_iter()
            .filter(|e| e.kind == ActivityKind::ChangedReviewQueue && e.result == Some(ActState::Answered))
            .filter_map(|e| e.op)
            .collect();
        assert_eq!(ops, ["hold", "defer", "ignore", "unhide"]);
        for forbidden in ["example-org", "SENTINEL", "sentinel"] {
            assert!(!raw.contains(forbidden), "{forbidden:?} is in the activity log: {raw}");
        }
        // Whatever refusal lines the flood gate let through hold a closed word.
        let reasons: Vec<ActRefusal> = p.log_lines().into_iter().filter_map(|e| e.reason).collect();
        assert!(!reasons.is_empty(), "no refusal line was written");
        assert!(
            reasons.iter().all(|r| *r != ActRefusal::Unknown),
            "{reasons:?}"
        );

        // The daemon's own log: no free text of the change anywhere, and none
        // of the Act path's lines names a repository.
        p.phone.conn.sync().await;
        let logs = captured_logs();
        assert!(logs.contains("nostromo::ipc"), "the capture works");
        for forbidden in [SENTINEL_REASON, SENTINEL_DEFERRED_TO] {
            assert!(!logs.contains(forbidden), "{forbidden} is in the daemon's log");
        }
        for line in logs.lines().filter(|l| l.contains("nostromo::ipc::act")) {
            assert!(
                !line.contains("example-org"),
                "an Act line names a repository: {line}"
            );
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Q2c-7: nothing is written to GitHub
// ═════════════════════════════════════════════════════════════════════════════

pq_test! {
    async fn a_change_asks_github_for_nothing_and_writes_nothing_to_it() {
        let mut p = Pq::new().await;
        let polled = p.q().github_requests().await;
        assert!(!polled.is_empty(), "the first poll read the fake");

        for c in [
            Change::hold(PR_NEEDS_YOU, "parked"),
            Change::defer(PR_NEEDS_YOU_TOO, "later").deferred_to("dave"),
            Change::ignore(PR_RULE_HELD, "not mine"),
            Change::unhide(PR_NEEDS_YOU),
            Change::unhide(PR_AWAITING_AUTHOR),
        ] {
            assert_applied(&p.apply(&c).await);
        }
        // Refused ones too.
        p.apply(&Change::hold(PR_NOT_IN_LEDGER, "x")).await;
        p.apply(&Change::unhide(PR_WAITING_ON_CHECKS)).await;

        let after = p.q().github_requests().await;
        assert_eq!(
            after.len(),
            polled.len(),
            "a change asked GitHub for something: {after:?}"
        );
        for (verb, path, body) in &after {
            let graphql_read = verb == "POST" && path == "/graphql" && !body.contains("mutation");
            assert!(
                verb == "GET" || graphql_read,
                "a request that is not a read reached GitHub: {verb} {path}"
            );
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Q2c-8: the merge rule is not this verb's
// ═════════════════════════════════════════════════════════════════════════════

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// A cheap guard that the Perri queue verb and the merge of the operator's own
/// PRs stay two things: neither side's source names the other's machinery.
#[test]
fn the_merge_code_and_the_perri_queue_verb_do_not_know_each_other() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut merge_side = Vec::new();
    files_under(&root.join("src/data/authored_prs"), &mut merge_side);
    files_under(
        &root.join("Shared/NostromoKit/Sources/NostromoKit/AuthoredPrs"),
        &mut merge_side,
    );
    assert!(merge_side.len() > 10, "the merge sources were found");
    let queue_words = [
        "perri_curation",
        "PerriQueueVerb",
        "perri_queue_handle",
        "HiddenStoreHandle",
        "DeviceActPerriQueue",
        "device_act_perri_queue",
        "ChangedReviewQueue",
        "changed_review_queue",
        "PerriQueueAct",
        "PerriQueue",
    ];
    for file in &merge_side {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        for word in queue_words {
            assert!(
                !text.contains(word),
                "{} mentions {word}: the merge rule and the queue verb are separate",
                file.display()
            );
        }
    }

    let mut act_side = Vec::new();
    files_under(&root.join("src/ipc/act"), &mut act_side);
    assert!(act_side.len() > 10, "the Act sources were found");
    for file in act_side
        .iter()
        .filter(|f| f.extension().is_some_and(|e| e == "rs"))
    {
        let text = std::fs::read_to_string(file).unwrap();
        for word in ["authored_prs", "AuthoredPrMerge", "authored_pr_merge"] {
            assert!(
                !text.contains(word),
                "{} mentions {word}: no device verb merges a PR",
                file.display()
            );
        }
    }
}
