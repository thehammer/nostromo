//! Acknowledging a PR's comments and threads (`authored_prs_ack_v1`): what the
//! operator or an agent saying "handled" does to the list, from outside. The
//! real engine runs against a fake GitHub on paused time (see
//! `support/authored_prs_rig.rs`); everything is observed through the rows the
//! engine publishes, the file it keeps, the requests the fake saw and the
//! messages the daemon composes.
//!
//! * An approved, green PR whose only open items are comments and unresolved
//!   threads leaves Needs you once the operator tells its focus by click or
//!   marks it handled (or its own focus says so); its row keeps the raw thread
//!   count and says who acknowledged them.
//! * Thread activity by another human after the acknowledgement (a review that
//!   carries comments) brings the PR back, whatever was pushed since; the PR's
//!   author, a bot, a bare commit or a review without comments do not.
//! * Failing checks and changes requested hold the PR whatever was said;
//!   resolving the last thread releases it, acknowledged or not.
//! * Auto-tell never acknowledges. Marking handled makes no GitHub request,
//!   tells nobody and leaves the told record as it was.
//! * An acknowledgement survives a restart; a told record from before this
//!   feature counts as one by the operator at its time; an excluded owner's is
//!   never taken and is forgotten at the next start.
//! * The attention key is untouched by any of it, and the query still reads no
//!   body.
//! * The acknowledgement is dated by what the daemon had READ of the PR (the time
//!   the request behind its last successful detail read was sent), never later,
//!   on every path (Tell click, Mark as handled, an agent's tool): a review that
//!   lands between that read and the call brings the PR back on the next read.
//! * An agent may only acknowledge what it was told: its own focus must have been
//!   told about the PR (a click or an auto-tell to its tag; a claim is no tell,
//!   another focus's tell is not its own), and its acknowledgement is dated no
//!   later than that tell. A call an existing acknowledgement already covers
//!   succeeds and changes nothing.
//! * The row's `acknowledged` field says who, when and what it hides
//!   (`hides_comments`, `hides_threads`); it is there while an acknowledgement is
//!   in force and hides something (or a focus's has no push after it), and gone
//!   once a newer review with comments or a push has overtaken it.
//! * A focus's acknowledgement is audited (focus, repo, number, head, outcome or
//!   refusal code; never text); the operator's and an excluded owner's are not.
//! * A failed save answers `not_saved` and changes nothing, in memory or on disk.
//! * A state file written by a newer daemon (an unknown `told.source` or
//!   `acked.by`) still loads; an unknown acknowledgement is none.

#[path = "support/authored_prs_rig.rs"]
mod rig;

use std::path::PathBuf;

use chrono::{DateTime, Duration as Chrono, Utc};
use nostromo::data::authored_prs::actions::Acker;
use nostromo::data::authored_prs::links::AuthoredPrStore;
use nostromo::data::authored_prs::notice::attention_key;
use nostromo::data::authored_prs::snapshot::{AuthoredPr, Group, Via};
use nostromo::data::authored_prs::wire::{AuthoredPrResult, Done};
use nostromo::mother::origin::{JobAnnotation, OriginKind, OriginView};
use nostromo::mother::MotherJob;
use rig::*;
use serde_json::Value;

const REPO: &str = "Carefeed/app";
const HEAD: &str = "sha-carefeed-app-1";

fn key(n: u64) -> String {
    format!("carefeed/app#{n}")
}

/// When the reviewer's inline comment (and the thread it started) came: after
/// the last push (3 hours before the start), before anything the operator does.
fn review_at() -> DateTime<Utc> {
    t0() - Chrono::minutes(30)
}

/// A time after any acknowledgement a test makes in its first minutes.
fn later() -> DateTime<Utc> {
    t0() + Chrono::minutes(5)
}

/// Approved, checks passing, one unresolved thread that a reviewer started with
/// one inline comment: Needs you only because of that comment and that thread.
fn thread_pr(n: u64) -> FakePr {
    FakePr::new(REPO, n)
        .passing("build")
        .approved_by("alice")
        .unresolved_threads(1)
        .review_comment_by("reviewer", review_at(), 1)
}

/// A rig with `prs` on the fake GitHub, visible, and one full read done.
async fn boot(prs: Vec<FakePr>) -> (Rig, Fake) {
    boot_with(prs, RigOpts::default()).await
}

async fn boot_with(prs: Vec<FakePr>, opts: RigOpts) -> (Rig, Fake) {
    let fake = Fake::new();
    for p in prs {
        fake.put(p);
    }
    let mut rig = Rig::start(fake.clone(), opts).await;
    rig.visible_and_settled().await;
    rig.run(secs(5), secs(1)).await;
    (rig, fake)
}

/// The engine publishes after something it was told about.
async fn publish(rig: &mut Rig) {
    rig.run(secs(3), secs(1)).await;
}

fn row(rig: &Rig, n: u64) -> AuthoredPr {
    rig.row(REPO, n).expect("the PR is listed")
}

fn group(rig: &Rig, n: u64) -> Group {
    row(rig, n).group
}

/// The row as it goes over the wire.
fn wire(row: &AuthoredPr) -> Value {
    serde_json::to_value(row).unwrap()
}

/// What the row says about acknowledged threads (`null` when it says nothing).
fn ack_field(rig: &Rig, n: u64) -> Value {
    wire(&row(rig, n))
        .get("acknowledged")
        .cloned()
        .unwrap_or(Value::Null)
}

fn links_path(rig: &Rig) -> PathBuf {
    rig.state_root.join("authored-pr-links.json")
}

/// The file's bytes, `None` when nothing has been written.
fn links_bytes(rig: &Rig) -> Option<Vec<u8>> {
    std::fs::read(links_path(rig)).ok()
}

/// No acknowledgement is on disk (the file may not exist at all).
fn nothing_acked_on_file(rig: &Rig) -> bool {
    links_bytes(rig).is_none_or(|b| !String::from_utf8_lossy(&b).contains("acked"))
}

fn links_file(rig: &Rig) -> Value {
    serde_json::from_slice(&links_bytes(rig).expect("the file was written")).unwrap()
}

fn sorted_keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

/// The operator marks the PR handled, as the app's button does: with the counts
/// its row shows.
fn operator_marks(rig: &Rig, n: u64) -> Result<(), &'static str> {
    let r = row(rig, n);
    rig.actions
        .mark_handled(
            REPO,
            n,
            Acker::Operator,
            Some((r.new_comments, r.unresolved_threads)),
        )
        .map(|_| ())
}

/// A focus marks the PR handled, as the MCP tool does.
fn focus_marks(rig: &Rig, n: u64, tag: &str) -> Result<bool, &'static str> {
    rig.actions
        .mark_handled(REPO, n, Acker::Focus(tag.into()), None)
}

/// The focus `tag` (named `name`) owns `REPO#n` by the operator's link.
async fn owned_by(rig: &mut Rig, n: u64, tag: &str, name: &str) {
    rig.open_focus(tag, name);
    rig.link_to(REPO, n, tag).await;
}

/// `tag` is told about `REPO#n` by the daemon on its own (an auto-tell): the
/// told record, and no acknowledgement.
fn auto_told(rig: &Rig, n: u64, tag: &str) {
    let key = row(rig, n).attention_key;
    rig.actions.record_told_key(REPO, n, tag, &key);
}

/// When the request behind the engine's last read of any PR was sent: what the
/// daemon had seen, and the latest time an acknowledgement may be dated.
fn last_read_at(rig: &Rig) -> DateTime<Utc> {
    let last = [Kind::Graphql, Kind::Mergeability]
        .into_iter()
        .flat_map(|k| rig.of_kind(k))
        .map(|(at, _)| at)
        .max()
        .expect("the engine has read the PR");
    t0() + Chrono::from_std(last).unwrap()
}

fn instant(v: &Value) -> DateTime<Utc> {
    v.as_str()
        .unwrap_or_else(|| panic!("not a time: {v}"))
        .parse()
        .unwrap()
}

fn acked_at_on_file(rig: &Rig, n: u64) -> DateTime<Utc> {
    instant(&links_file(rig)[key(n)]["acked"]["at"])
}

/// GitHub changed `number` (its `updated_at` moves to `t0 + 10 min`; `edit`
/// says how); step until the engine has read it, or fail after three minutes
/// of virtual time.
async fn changed_on_github(
    rig: &mut Rig,
    fake: &Fake,
    number: u64,
    edit: impl FnOnce(&mut FakePr),
) {
    let moved = t0() + Chrono::minutes(10);
    fake.edit(REPO, number, |p| {
        p.updated_at = moved;
        edit(p);
    });
    rig.run_until(mins(3), secs(1), |r| {
        r.row(REPO, number).is_some_and(|p| p.updated_at == moved)
    })
    .await
    .expect("the change on GitHub reaches the list");
    rig.run(secs(3), secs(1)).await;
}

/// Like [`changed_on_github`], but moves `updated_at` ten minutes past what the
/// list shows, so it can be used again and again: the engine reads the PR anew.
async fn read_again(rig: &mut Rig, fake: &Fake, number: u64, edit: impl FnOnce(&mut FakePr)) {
    let moved = row(rig, number).updated_at + Chrono::minutes(10);
    fake.edit(REPO, number, |p| {
        p.updated_at = moved;
        edit(p);
    });
    rig.run_until(mins(3), secs(1), |r| {
        r.row(REPO, number).is_some_and(|p| p.updated_at == moved)
    })
    .await
    .expect("the change on GitHub reaches the list");
    rig.run(secs(3), secs(1)).await;
}

/// A review with comments by another human lands on GitHub AFTER the engine's
/// last read of the PR (the engine is not told and reads nothing more), and a
/// little time passes before anyone acknowledges anything. The time it landed.
async fn review_lands_unseen(rig: &mut Rig, fake: &Fake, number: u64) -> DateTime<Utc> {
    let mark = rig.fake.log_len();
    rig.advance(secs(10)).await;
    let landed = rig.clock.now();
    assert!(
        landed > last_read_at(rig),
        "the review is newer than the read"
    );
    fake.edit(REPO, number, |p| {
        p.reviews_with_comments
            .push((landed, "carol".into(), "User".into(), 1));
    });
    rig.advance(secs(10)).await;
    let reads = rig.count_since(mark, Kind::Graphql) + rig.count_since(mark, Kind::Mergeability);
    assert_eq!(
        reads, 0,
        "the engine read nothing since: it has not seen it"
    );
    assert!(
        row(rig, number).unresolved_threads == 1 && ack_field(rig, number).is_null(),
        "the list still shows what it read"
    );
    landed
}

/// The PR is back in Needs you because of the review that landed unseen: after
/// the next read it counts as a new comment, and the acknowledgement that was
/// made is not in force any more.
async fn assert_unseen_review_brings_the_pr_back(rig: &mut Rig, fake: &Fake, path: &str) {
    read_again(rig, fake, 1, |_| {}).await;
    let r = row(rig, 1);
    assert_eq!(
        r.group,
        Group::NeedsYou,
        "{path}: the review was not swallowed"
    );
    assert_eq!(r.new_comments, 1, "{path}: the review's comment is new");
    assert_eq!(r.unresolved_threads, 1, "{path}");
    assert_eq!(
        ack_field(rig, 1),
        Value::Null,
        "{path}: a newer review supersedes the acknowledgement"
    );
}

/// `thread_pr(1)` acknowledged by the operator, then `edit` happens on GitHub
/// and the engine reads it.
async fn acknowledged_then(edit: impl FnOnce(&mut FakePr)) -> (Rig, Fake) {
    let (mut rig, fake) = boot(vec![thread_pr(1)]).await;
    assert_eq!(group(&rig, 1), Group::NeedsYou, "the starting point");
    operator_marks(&rig, 1).unwrap();
    publish(&mut rig).await;
    assert_eq!(group(&rig, 1), Group::Ready, "the starting point, handled");
    changed_on_github(&mut rig, &fake, 1, edit).await;
    (rig, fake)
}

fn mother_job(id: &str, number: u64, tag: &str) -> MotherJob {
    MotherJob {
        id: id.into(),
        pr_url: Some(format!("https://github.com/{REPO}/pull/{number}")),
        nostromo: Some(JobAnnotation {
            origin: OriginView {
                kind: OriginKind::Focus,
                focus_tag: Some(tag.to_owned()),
                name_snapshot: Some(format!("{tag} (then)")),
                focus_name: Some(format!("{tag} now")),
                closed: None,
                session_prefix: None,
            },
            ..Default::default()
        }),
        ..Default::default()
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-1: the reported case
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at1_a_tell_click_takes_an_approved_green_pr_with_one_acknowledged_thread_out_of_needs_you()
{
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    rig.open_focus("alpha", "Alpha");
    rig.link_to(REPO, 1, "alpha").await;
    let before = row(&rig, 1);
    assert_eq!(before.group, Group::NeedsYou);
    assert_eq!((before.new_comments, before.unresolved_threads), (1, 1));
    assert_eq!(ack_field(&rig, 1), Value::Null);

    rig.run(secs(7), secs(1)).await;
    let read = last_read_at(&rig);
    rig.actions.record_told(&before, "alpha");
    publish(&mut rig).await;

    let after = row(&rig, 1);
    assert_eq!(after.group, Group::Ready);
    assert_eq!(after.unresolved_threads, 1, "the raw count stays");
    assert_eq!(after.new_comments, 0, "the comment is older than the click");
    let field = ack_field(&rig, 1);
    assert_eq!(field["by"], "operator", "{field}");
    assert!(field.get("name").is_none(), "no name for the operator");
    assert_eq!(field["hides_threads"], 1, "{field}");
    assert_eq!(field["hides_comments"], 1, "{field}");
    // One persist holds both: who was told by click, and the acknowledgement,
    // dated by what the daemon had read, which is earlier than the click.
    let entry = &links_file(&rig)[key(1)];
    assert_eq!(entry["told"]["source"], "click");
    assert_eq!(entry["acked"]["by"], "operator");
    assert_eq!(
        instant(&entry["acked"]["at"]),
        read,
        "the acknowledgement is dated by the last read"
    );
    assert!(
        instant(&entry["acked"]["at"]) < instant(&entry["told"]["at"]),
        "and the click came later: {entry}"
    );
    assert_eq!(field["at"], entry["acked"]["at"], "the row says the same");
    assert!(entry["acked"].get("tag").is_none());
    assert_eq!(entry["acked"]["head"], HEAD, "the head it was at");
}

#[tokio::test]
async fn at1_marking_it_handled_as_the_operator_does_the_same() {
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    assert_eq!(group(&rig, 1), Group::NeedsYou);

    operator_marks(&rig, 1).expect("the counts are the row's");
    publish(&mut rig).await;

    let after = row(&rig, 1);
    assert_eq!(after.group, Group::Ready);
    assert_eq!(after.unresolved_threads, 1);
    assert_eq!(after.new_comments, 0);
    assert_eq!(ack_field(&rig, 1)["by"], "operator");
    let entry = &links_file(&rig)[key(1)];
    assert_eq!(
        sorted_keys(entry),
        ["acked"],
        "nothing but the acknowledgement"
    );
    assert_eq!(sorted_keys(&entry["acked"]), ["at", "by", "head"]);
    assert_eq!(entry["acked"]["by"], "operator");
}

#[tokio::test]
async fn a_plain_comment_after_the_acknowledgement_counts_and_brings_the_pr_back_but_not_the_threads(
) {
    let (rig, _fake) = acknowledged_then(|p| {
        p.comments.push((later(), "reviewer".into(), "User".into()));
    })
    .await;

    let r = row(&rig, 1);
    assert_eq!(
        r.new_comments, 1,
        "only the comment after the acknowledgement"
    );
    assert_eq!(r.group, Group::NeedsYou);
    assert_eq!(
        ack_field(&rig, 1)["by"],
        "operator",
        "a comment on the PR is no thread activity: the threads stay acknowledged"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-2: thread activity after the acknowledgement
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at2_a_review_with_comments_by_another_human_after_the_ack_brings_the_pr_back() {
    let (rig, _fake) = acknowledged_then(|p| {
        p.reviews_with_comments
            .push((later(), "carol".into(), "User".into(), 1));
    })
    .await;

    let r = row(&rig, 1);
    assert_eq!(r.group, Group::NeedsYou);
    assert_eq!(r.new_comments, 1);
    assert_eq!(r.unresolved_threads, 1);
    assert_eq!(ack_field(&rig, 1), Value::Null, "the field is dropped");
}

#[tokio::test]
async fn at2_a_review_with_comments_by_the_prs_author_after_the_ack_changes_nothing() {
    let (rig, _fake) = acknowledged_then(|p| {
        // The author replying in their own threads.
        p.reviews_with_comments
            .push((later(), ME.into(), "User".into(), 2));
    })
    .await;

    assert_eq!(group(&rig, 1), Group::Ready);
    assert_eq!(row(&rig, 1).new_comments, 0);
    assert_eq!(ack_field(&rig, 1)["by"], "operator");
}

#[tokio::test]
async fn at2_a_review_with_comments_by_a_bot_after_the_ack_changes_nothing() {
    let (rig, _fake) = acknowledged_then(|p| {
        p.reviews_with_comments
            .push((later(), "renovate[bot]".into(), "Bot".into(), 3));
    })
    .await;

    assert_eq!(group(&rig, 1), Group::Ready);
    assert_eq!(row(&rig, 1).new_comments, 0);
    assert_eq!(ack_field(&rig, 1)["by"], "operator");
}

#[tokio::test]
async fn at2_a_review_without_comments_after_the_ack_changes_nothing() {
    let (rig, _fake) = acknowledged_then(|p| {
        p.reviews_with_comments
            .push((later(), "carol".into(), "User".into(), 0));
    })
    .await;

    assert_eq!(group(&rig, 1), Group::Ready);
    assert_eq!(ack_field(&rig, 1)["by"], "operator");
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-3: a new thread
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at3_a_new_unresolved_thread_by_another_human_after_the_ack_brings_the_pr_back() {
    let (rig, _fake) = acknowledged_then(|p| {
        p.threads = vec![false, false];
        p.reviews_with_comments
            .push((later(), "carol".into(), "User".into(), 1));
    })
    .await;

    let r = row(&rig, 1);
    assert_eq!(r.group, Group::NeedsYou);
    assert_eq!(r.unresolved_threads, 2);
    assert_eq!(ack_field(&rig, 1), Value::Null);
}

#[tokio::test]
async fn at3_the_new_thread_is_not_hidden_again_by_a_commit_pushed_after_it() {
    let (rig, _fake) = acknowledged_then(|p| {
        p.threads = vec![false, false];
        p.reviews_with_comments
            .push((later(), "carol".into(), "User".into(), 1));
        // The author pushes after the review: the comment no longer counts as
        // new, but the thread still holds the PR.
        p.committed = later() + Chrono::minutes(3);
    })
    .await;

    let r = row(&rig, 1);
    assert_eq!(r.new_comments, 0, "the comment is older than the push");
    assert_eq!(r.group, Group::NeedsYou, "the thread still holds it");
    assert_eq!(ack_field(&rig, 1), Value::Null);
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-4: a commit acknowledges nothing and releases nothing
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at4_a_commit_after_the_ack_with_no_new_comment_leaves_the_pr_out_of_needs_you() {
    let (rig, _fake) = acknowledged_then(|p| p.committed = later()).await;

    assert_eq!(group(&rig, 1), Group::Ready);
    assert_eq!(row(&rig, 1).new_comments, 0);
    assert_eq!(ack_field(&rig, 1)["by"], "operator");
}

#[tokio::test]
async fn at4_a_commit_does_not_acknowledge_an_unacknowledged_thread() {
    let (mut rig, fake) = boot(vec![thread_pr(1)]).await;
    assert_eq!(group(&rig, 1), Group::NeedsYou);

    changed_on_github(&mut rig, &fake, 1, |p| p.committed = later()).await;

    let r = row(&rig, 1);
    assert_eq!(r.new_comments, 0, "the comment is older than the push now");
    assert_eq!(r.unresolved_threads, 1);
    assert_eq!(r.group, Group::NeedsYou, "the thread alone holds it");
    assert_eq!(ack_field(&rig, 1), Value::Null);
    assert!(
        nothing_acked_on_file(&rig),
        "an acknowledgement was written"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-5: resolving, failing checks, changes requested
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at5_resolving_the_last_thread_releases_the_pr_whether_or_not_it_was_acknowledged() {
    // A PR held by its thread alone (no comment events).
    let held = |n| {
        FakePr::new(REPO, n)
            .passing("build")
            .approved_by("alice")
            .unresolved_threads(1)
    };
    let (mut rig, fake) = boot(vec![held(1), held(2)]).await;
    assert_eq!(group(&rig, 1), Group::NeedsYou);
    assert_eq!(group(&rig, 2), Group::NeedsYou);
    operator_marks(&rig, 2).unwrap();
    publish(&mut rig).await;
    assert_eq!(group(&rig, 2), Group::Ready);
    assert_eq!(ack_field(&rig, 2)["by"], "operator");

    for n in [1, 2] {
        changed_on_github(&mut rig, &fake, n, |p| p.resolve_all_threads()).await;
    }

    for n in [1, 2] {
        let r = row(&rig, n);
        assert_eq!(r.unresolved_threads, 0, "#{n}");
        assert_eq!(r.group, Group::Ready, "#{n}");
        assert_eq!(
            ack_field(&rig, n),
            Value::Null,
            "#{n}: no threads, no field"
        );
    }
}

#[tokio::test]
async fn at5_a_failing_check_keeps_the_pr_in_needs_you_whatever_was_acknowledged() {
    let (mut rig, _fake) = boot(vec![FakePr::new(REPO, 1)
        .failing("lint")
        .approved_by("alice")
        .unresolved_threads(1)
        .review_comment_by("reviewer", review_at(), 1)])
    .await;

    operator_marks(&rig, 1).unwrap();
    publish(&mut rig).await;

    let r = row(&rig, 1);
    assert_eq!(r.group, Group::NeedsYou, "the failing check holds it");
    assert_eq!(r.new_comments, 0, "the comment itself was acknowledged");
}

#[tokio::test]
async fn at5_changes_requested_keeps_the_pr_in_needs_you_whatever_was_acknowledged() {
    let (mut rig, _fake) = boot(vec![FakePr::new(REPO, 1)
        .passing("build")
        .changes_requested_by("dana")
        .unresolved_threads(1)
        .review_comment_by("dana", review_at(), 1)])
    .await;

    operator_marks(&rig, 1).unwrap();
    publish(&mut rig).await;

    assert_eq!(group(&rig, 1), Group::NeedsYou);
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-6: auto-tell never acknowledges
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at6_a_pr_auto_told_about_a_comment_and_a_thread_stays_in_needs_you_with_its_count() {
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    rig.open_focus("alpha", "Alpha");
    rig.link_to(REPO, 1, "alpha").await;
    assert!(row(&rig, 1).pill, "the focus pill is up");

    let mut tell = AutoDriver::new();
    rig.run_telling(&mut tell, secs(10), secs(1)).await;

    assert_eq!(
        tell.told_count(),
        1,
        "alpha was told: {:?}",
        tell.told_prs()
    );
    assert_eq!(tell.told_prs()[0].0, "alpha");
    let r = row(&rig, 1);
    assert_eq!(r.told.as_ref().map(|t| t.tag.as_str()), Some("alpha"));
    assert_eq!(r.group, Group::NeedsYou, "nobody looked at it");
    assert_eq!(r.new_comments, 1, "the count did not restart");
    assert_eq!(r.unresolved_threads, 1);
    assert_eq!(ack_field(&rig, 1), Value::Null);
    let entry = &links_file(&rig)[key(1)];
    assert_eq!(entry["told"]["source"], "auto");
    assert!(entry.get("acked").is_none(), "{entry}");

    // However long it stays that way.
    rig.run_telling(&mut tell, mins(3), secs(5)).await;
    assert_eq!(row(&rig, 1).new_comments, 1);
    assert_eq!(group(&rig, 1), Group::NeedsYou);
    assert!(links_file(&rig)[key(1)].get("acked").is_none());
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-7: Mark as handled reads nothing, tells nobody, leaves the told record
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at7_marking_handled_makes_no_github_request_tells_nobody_and_keeps_the_told_record() {
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    rig.open_focus("alpha", "Alpha");
    rig.link_to(REPO, 1, "alpha").await;
    let mut tell = AutoDriver::new();
    rig.run_telling(&mut tell, secs(10), secs(1)).await;
    assert_eq!(tell.told_count(), 1, "the starting point: alpha was told");
    let told_before = links_file(&rig)[key(1)]["told"].clone();
    let told_row_before = row(&rig, 1).told.clone();
    assert_eq!(group(&rig, 1), Group::NeedsYou);

    let mark = rig.fake.log_len();
    operator_marks(&rig, 1).unwrap();
    rig.run_telling(&mut tell, secs(4), secs(1)).await;

    assert_eq!(group(&rig, 1), Group::Ready, "it was published");
    assert_eq!(
        rig.fake.log_len(),
        mark,
        "no GitHub request of any kind: {:?}",
        rig.since(mark)
    );
    assert_eq!(
        tell.told_count(),
        1,
        "nobody was told: {:?}",
        tell.told_prs()
    );
    let file = links_file(&rig);
    assert_eq!(
        file[key(1)]["told"],
        told_before,
        "the told record is as it was"
    );
    assert_eq!(file[key(1)]["acked"]["by"], "operator");
    assert_eq!(row(&rig, 1).told, told_row_before);
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-8: a restart
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at8_an_operator_acknowledgement_survives_a_restart_with_no_new_activity() {
    let (mut rig, fake) = boot(vec![thread_pr(1)]).await;
    operator_marks(&rig, 1).unwrap();
    publish(&mut rig).await;
    let acked_at = ack_field(&rig, 1)["at"].clone();
    assert_eq!(group(&rig, 1), Group::Ready);

    rig.stop_engine();
    let mut again = Rig::start_again_on(fake, RigOpts::default(), rig.state_root.clone()).await;
    again.visible_and_settled().await;
    again.run(secs(5), secs(1)).await;

    let r = again.row(REPO, 1).expect("listed again");
    assert_eq!(r.group, Group::Ready, "still out of Needs you");
    assert_eq!(r.new_comments, 0);
    assert_eq!(r.unresolved_threads, 1);
    let field = wire(&r)["acknowledged"].clone();
    assert_eq!(field["by"], "operator");
    assert_eq!(
        field["at"], acked_at,
        "the same acknowledgement, not a new one"
    );
}

#[tokio::test]
async fn at8_a_focus_acknowledgement_survives_a_restart_and_is_still_attributed_to_the_focus() {
    let (mut rig, fake) = boot(vec![thread_pr(1)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    auto_told(&rig, 1, "alpha");
    assert_eq!(focus_marks(&rig, 1, "alpha"), Ok(true));
    publish(&mut rig).await;
    assert_eq!(group(&rig, 1), Group::Ready);

    rig.stop_engine();
    let mut again = Rig::start_again_on(fake, RigOpts::default(), rig.state_root.clone()).await;
    again.open_focus("alpha", "Alpha");
    again.visible_and_settled().await;
    again.run(secs(5), secs(1)).await;

    let r = again.row(REPO, 1).expect("listed again");
    assert_eq!(r.group, Group::Ready);
    let field = wire(&r)["acknowledged"].clone();
    assert_eq!(field["by"], "focus");
    assert_eq!(field["name"], "Alpha");
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-9: the upgrade, and the attention key
// ═════════════════════════════════════════════════════════════════════════════

/// A rig on a state directory that already holds `links` (an
/// `authored-pr-links.json` written by an older daemon), 0600, with `prs` on the
/// fake GitHub. Not yet looking at anything.
async fn start_over_old_file(prs: Vec<FakePr>, links: Value) -> (Rig, Rig, Fake) {
    let fake = Fake::new();
    for p in prs {
        fake.put(p);
    }
    // A first rig only to have a state directory and the paused clock.
    let seed = Rig::start(Fake::new(), RigOpts::default()).await;
    seed.stop_engine();
    let file = seed.state_root.join("authored-pr-links.json");
    std::fs::write(&file, serde_json::to_vec_pretty(&links).unwrap()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let rig = Rig::start_again_on(fake.clone(), RigOpts::default(), seed.state_root.clone()).await;
    (seed, rig, fake)
}

#[tokio::test]
async fn at9_a_told_record_from_before_counts_as_an_acknowledgement_by_the_operator_at_its_time() {
    let told_at = t0() - Chrono::minutes(10);
    // The state the PR was in when alpha was told, as the old daemon keyed it.
    let same_state = attention_key(&[], &[], Some(review_at()), 1, None);
    let old = serde_json::json!({
        (key(1)): {
            "link": {"tag": "alpha", "at": "2026-11-14T10:00:00Z"},
            "told": {"tag": "alpha", "at": told_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                     "attention_key": same_state},
        },
        // A record the new daemon wrote for an auto-tell: no acknowledgement.
        (key(2)): {
            "link": {"tag": "alpha", "at": "2026-11-14T10:00:00Z"},
            "told": {"tag": "alpha", "at": told_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                     "attention_key": same_state, "source": "auto"},
        },
    });
    let (seed, mut rig, _fake) = start_over_old_file(vec![thread_pr(1), thread_pr(2)], old).await;
    rig.open_focus("alpha", "Alpha");

    rig.visible_and_settled().await;
    let mut tell = AutoDriver::new();
    rig.run_telling(&mut tell, secs(30), secs(1)).await;

    let r = row(&rig, 1);
    assert_eq!(
        r.group,
        Group::Ready,
        "the told time is the acknowledgement"
    );
    assert_eq!(r.new_comments, 0);
    assert_eq!(r.unresolved_threads, 1);
    let field = ack_field(&rig, 1);
    assert_eq!(field["by"], "operator", "{field}");
    assert_eq!(
        field["at"],
        told_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "at the time alpha was told"
    );
    // An auto-told record never acknowledged anything.
    assert_eq!(group(&rig, 2), Group::NeedsYou);
    assert_eq!(ack_field(&rig, 2), Value::Null);
    // The upgrade raised no pill and told nobody.
    assert!(!r.pill);
    assert!(
        !row(&rig, 2).pill,
        "the state it was told about is the same"
    );
    assert_eq!(tell.told_count(), 0, "{:?}", tell.told_prs());
    assert_eq!(r.attention_key, same_state, "the key is what it always was");
    // The record itself is untouched.
    let file: Value = serde_json::from_slice(
        &std::fs::read(seed.state_root.join("authored-pr-links.json")).unwrap(),
    )
    .unwrap();
    assert!(file[key(1)]["told"].get("source").is_none());
    assert_eq!(file[key(1)]["told"]["attention_key"], same_state);
}

#[tokio::test]
async fn at9_the_attention_key_is_made_of_the_same_facts_and_acknowledging_does_not_change_it() {
    let (mut rig, _fake) = boot(vec![FakePr::new(REPO, 1)
        .failing("lint")
        .changes_requested_by("dana")
        .unresolved_threads(2)
        .review_comment_by("reviewer", review_at(), 1)])
    .await;
    let before = row(&rig, 1);
    let expected = attention_key(
        &["lint".to_owned()],
        &["dana".to_owned()],
        Some(review_at()),
        2,
        None,
    );
    assert_eq!(before.attention_key, expected, "the facts it hashes");

    operator_marks(&rig, 1).unwrap();
    publish(&mut rig).await;

    let after = row(&rig, 1);
    assert_eq!(after.new_comments, 0, "the acknowledgement did something");
    assert_eq!(after.attention_key, expected, "and the key did not notice");
}

#[test]
fn at9_the_attention_key_hash_is_pinned() {
    // Computed by the daemon as it was before acknowledgements existed: a told
    // record written then must still match the state it was told about.
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let comment = Some(t0() - Chrono::minutes(30));
    assert_eq!(
        attention_key(&s(&["lint", "build"]), &s(&["dana"]), comment, 2, None),
        "d15d3fd63d04294101c660d812868f82ed80c80c728325d3f720adcf54025738"
    );
    assert_eq!(
        attention_key(&s(&["lint"]), &[], None, 0, Some("0123abcd")),
        "9cd92ed1c97f6a153f35c9de8124fdbfe31bbd48bb36994b9c92d16ec823da8b"
    );
    assert_eq!(
        attention_key(&[], &[], comment, 1, None),
        "cb55f4c41bb275d74b52f56c01a080129fe335e621dcde7ecd8e291efa38db71"
    );
    assert_eq!(
        attention_key(&[], &[], None, 0, None),
        "4bfd399ab3ec11395c40af8409be19c040b26c9b4778a18b6aad8d0f52903830"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-11: an excluded owner
// ═════════════════════════════════════════════════════════════════════════════

fn excluding(orgs: &[&str]) -> RigOpts {
    RigOpts {
        exclude_orgs: orgs.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

#[tokio::test]
async fn at11_marking_handled_in_an_excluded_repo_is_unknown_and_changes_and_logs_nothing() {
    let other = "thehammer/nostromo";
    let (mut rig, _fake) = boot_with(
        vec![thread_pr(1), FakePr::new(other, 2).unresolved_threads(1)],
        excluding(&["carefeed"]),
    )
    .await;
    assert!(rig.row(REPO, 1).is_none(), "the excluded PR is not listed");
    // Something is already on disk, to see it unchanged.
    assert!(rig
        .actions
        .mark_handled(other, 2, Acker::Operator, None)
        .is_ok());
    publish(&mut rig).await;
    let before = links_bytes(&rig);
    assert!(before.is_some());

    let (log, guard) = capture_logs();
    let answers = [
        rig.actions
            .mark_handled("Carefeed/app", 1, Acker::Operator, None),
        rig.actions
            .mark_handled("carefeed/app", 1, Acker::Operator, Some((1, 1))),
        rig.actions
            .mark_handled("CAREFEED/APP", 1, Acker::Focus("alpha".into()), None),
    ];
    drop(guard);

    for a in answers {
        assert_eq!(a, Err("unknown_pr"));
    }
    assert_eq!(links_bytes(&rig), before, "the file is as it was");
    assert!(
        log.text().trim().is_empty(),
        "nothing was logged: {}",
        log.text()
    );
}

#[tokio::test]
async fn at11_an_acknowledgement_of_an_owner_excluded_later_is_gone_after_the_next_start() {
    let other = "thehammer/nostromo";
    let fake = Fake::new();
    fake.put(thread_pr(1));
    fake.put(FakePr::new(other, 2).unresolved_threads(1));
    let mut first = Rig::start(fake.clone(), RigOpts::default()).await;
    first.visible_and_settled().await;
    first.run(secs(5), secs(1)).await;
    first
        .actions
        .mark_handled(REPO, 1, Acker::Operator, None)
        .unwrap();
    first
        .actions
        .mark_handled(other, 2, Acker::Operator, None)
        .unwrap();
    publish(&mut first).await;
    assert!(std::fs::read_to_string(links_path(&first))
        .unwrap()
        .to_lowercase()
        .contains("carefeed"));
    first.stop_engine();

    let mut again =
        Rig::start_again_on(fake, excluding(&["carefeed"]), first.state_root.clone()).await;
    again.visible_and_settled().await;
    again.run(secs(10), secs(1)).await;

    let text = std::fs::read_to_string(links_path(&again)).unwrap();
    assert!(
        !text.to_lowercase().contains("carefeed"),
        "the excluded owner is still named:\n{text}"
    );
    let file = links_file(&again);
    assert_eq!(
        file[format!("{other}#2")]["acked"]["by"],
        "operator",
        "the rest is kept"
    );
    assert!(again.row(REPO, 1).is_none());
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-12: no body is read
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at12_the_detail_query_still_selects_no_body_and_no_text_reaches_the_file_or_the_list() {
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    operator_marks(&rig, 1).unwrap();
    publish(&mut rig).await;
    rig.run(mins(2), secs(10)).await;

    let queries: Vec<String> = rig
        .of_kind(Kind::Graphql)
        .into_iter()
        .map(|(_, r)| r.graphql_query())
        .collect();
    assert!(!queries.is_empty(), "a detail request was made");
    let words = regex::Regex::new(r"\b(body|bodyText|bodyHTML)\b").unwrap();
    for q in &queries {
        assert!(q.contains("AuthoredPrDetail"), "{q}");
        if let Some(m) = words.find(q) {
            panic!("the query selects `{}`:\n{q}", m.as_str());
        }
    }
    // GitHub sent a body anyway: none of it was kept.
    let file = String::from_utf8(links_bytes(&rig).unwrap()).unwrap();
    for never in [CANARY_BODY, INJECTION] {
        assert!(!file.contains(never), "`{never}` was written:\n{file}");
        assert!(!rig.wire_text().contains(never), "`{never}` was published");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-15: what the Tell preview says
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn at15_the_tell_text_names_the_tool_only_when_there_are_comments_or_threads_to_deal_with() {
    let (rig, _fake) = boot(vec![
        // comments and threads, and a failing check
        FakePr::new(REPO, 1)
            .failing("lint")
            .unresolved_threads(1)
            .review_comment_by("reviewer", review_at(), 2),
        // a failing check and nothing else
        FakePr::new(REPO, 2).failing("lint"),
        // threads alone
        FakePr::new(REPO, 3)
            .passing("build")
            .approved_by("alice")
            .unresolved_threads(2),
        // a comment alone
        FakePr::new(REPO, 4)
            .passing("build")
            .approved_by("alice")
            .comment_by("reviewer", review_at()),
    ])
    .await;
    let text = |n| {
        rig.actions
            .compose_for(REPO, n)
            .expect("something to say")
            .text
    };

    for n in [1, 3, 4] {
        let t = text(n);
        assert!(t.contains("nostromo.mark_pr_handled"), "#{n}:\n{t}");
    }
    let only_checks = text(2);
    assert!(
        !only_checks.contains("nostromo.mark_pr_handled"),
        "{only_checks}"
    );
    assert!(only_checks.contains("lint"), "{only_checks}");
}

// ═════════════════════════════════════════════════════════════════════════════
// An agent's mark, and what the operator's must match
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_focus_marking_its_own_pr_handled_writes_who_which_head_and_when_and_the_row_names_it() {
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    auto_told(&rig, 1, "alpha");
    let before = links_file(&rig);
    let read = last_read_at(&rig);

    assert_eq!(
        focus_marks(&rig, 1, "alpha"),
        Ok(true),
        "alpha owns it and was told"
    );
    publish(&mut rig).await;

    let r = row(&rig, 1);
    assert_eq!(r.group, Group::Ready);
    let field = ack_field(&rig, 1);
    assert_eq!(field["by"], "focus");
    assert_eq!(field["name"], "Alpha", "the focus's name");
    assert_eq!(field["hides_threads"], 1, "{field}");
    assert_eq!(field["hides_comments"], 1, "{field}");
    let entry = &links_file(&rig)[key(1)];
    assert_eq!(
        sorted_keys(entry),
        ["acked", "link", "told"],
        "nothing but the acknowledgement was added"
    );
    assert_eq!(
        entry["link"],
        before[key(1)]["link"],
        "the link is as it was"
    );
    assert_eq!(
        entry["told"],
        before[key(1)]["told"],
        "the tell is as it was"
    );
    assert_eq!(sorted_keys(&entry["acked"]), ["at", "by", "head", "tag"]);
    assert_eq!(entry["acked"]["by"], "focus");
    assert_eq!(entry["acked"]["tag"], "alpha");
    assert_eq!(entry["acked"]["head"], HEAD);
    assert_eq!(entry["acked"]["at"], field["at"]);
    assert_eq!(
        acked_at_on_file(&rig, 1),
        read,
        "dated by the last read: the tell came after it"
    );
}

#[tokio::test]
async fn a_focus_may_not_mark_a_pr_it_does_not_own_and_nothing_is_written() {
    let (mut rig, _fake) = boot(vec![thread_pr(1), thread_pr(2), thread_pr(3), thread_pr(4)]).await;
    rig.open_focus("alpha", "Alpha");
    rig.open_focus("beta", "Beta");
    // #1 is alpha's; #2 nobody's; #3 two jobs' (ambiguous); #4 a closed focus's.
    rig.store.link(&key(1), "alpha", t0());
    rig.store.link(&key(4), "ghost", t0());
    rig.jobs_tx
        .send(vec![
            mother_job("j1", 3, "alpha"),
            mother_job("j2", 3, "beta"),
        ])
        .unwrap();
    for n in 1..=4 {
        rig.demand
            .pr_changed(nostromo::data::authored_prs::ownership::PrKey {
                repo: "carefeed/app".into(),
                number: n,
            });
    }
    publish(&mut rig).await;
    let acker = |tag: &str| Acker::Focus(tag.into());

    assert_eq!(
        rig.actions.mark_handled(REPO, 1, acker("beta"), None),
        Err("not_your_pr"),
        "another focus's PR"
    );
    assert_eq!(
        rig.actions.mark_handled(REPO, 2, acker("alpha"), None),
        Err("not_your_pr"),
        "no owner"
    );
    assert_eq!(
        rig.actions.mark_handled(REPO, 3, acker("alpha"), None),
        Err("not_your_pr"),
        "several candidates"
    );
    assert_eq!(
        rig.actions.mark_handled(REPO, 4, acker("ghost"), None),
        Err("not_your_pr"),
        "an owner that is closed"
    );
    publish(&mut rig).await;

    for n in 1..=4 {
        assert!(
            rig.store.get(&key(n)).and_then(|e| e.acked).is_none(),
            "#{n}: something was written"
        );
        assert_eq!(group(&rig, n), Group::NeedsYou, "#{n}");
        assert_eq!(ack_field(&rig, n), Value::Null, "#{n}");
    }
    // The control: the owner is taken, once it has been told.
    auto_told(&rig, 1, "alpha");
    assert!(rig
        .actions
        .mark_handled(REPO, 1, acker("alpha"), None)
        .is_ok());
}

#[tokio::test]
async fn a_pr_that_is_not_listed_is_unknown_and_nothing_is_written() {
    let (rig, _fake) = boot(vec![thread_pr(1)]).await;

    assert_eq!(
        rig.actions.mark_handled(REPO, 99, Acker::Operator, None),
        Err("unknown_pr")
    );
    assert_eq!(
        rig.actions
            .mark_handled(REPO, 99, Acker::Focus("alpha".into()), None),
        Err("unknown_pr")
    );
    assert!(nothing_acked_on_file(&rig));
}

#[tokio::test]
async fn the_operator_marking_with_counts_that_are_no_longer_the_rows_is_told_changed_and_nothing_is_written(
) {
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    let r = row(&rig, 1);
    assert_eq!((r.new_comments, r.unresolved_threads), (1, 1));

    for seen in [(0, 1), (1, 0), (2, 1), (1, 2), (0, 0)] {
        assert_eq!(
            rig.actions
                .mark_handled(REPO, 1, Acker::Operator, Some(seen)),
            Err("changed"),
            "{seen:?}"
        );
    }
    publish(&mut rig).await;

    assert!(nothing_acked_on_file(&rig), "something was written");
    assert_eq!(group(&rig, 1), Group::NeedsYou);
    // The control: what the row shows is taken.
    assert!(rig
        .actions
        .mark_handled(REPO, 1, Acker::Operator, Some((1, 1)))
        .is_ok());
}

#[tokio::test]
async fn marking_again_later_never_moves_the_acknowledgement_back() {
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    operator_marks(&rig, 1).unwrap();
    publish(&mut rig).await;
    let first = ack_field(&rig, 1)["at"]
        .as_str()
        .unwrap()
        .parse::<DateTime<Utc>>()
        .unwrap();

    rig.run(secs(20), secs(5)).await;
    operator_marks(&rig, 1).unwrap();
    publish(&mut rig).await;

    let second = ack_field(&rig, 1)["at"]
        .as_str()
        .unwrap()
        .parse::<DateTime<Utc>>()
        .unwrap();
    assert!(second >= first, "{second} < {first}");
    assert_eq!(group(&rig, 1), Group::Ready);
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-16: what the row says an acknowledgement hides (comment-only PRs too)
// ═════════════════════════════════════════════════════════════════════════════

/// Approved, green, no review thread at all: one plain comment by a reviewer
/// after the last push.
fn comment_pr(n: u64) -> FakePr {
    FakePr::new(REPO, n)
        .passing("build")
        .approved_by("alice")
        .comment_by("reviewer", review_at())
}

/// The same, but the comment is one inline comment of a review whose thread
/// nobody left open.
fn review_comment_pr(n: u64) -> FakePr {
    FakePr::new(REPO, n)
        .passing("build")
        .approved_by("alice")
        .review_comment_by("reviewer", review_at(), 1)
}

/// Approved, green, nothing to read at all.
fn quiet_pr(n: u64) -> FakePr {
    FakePr::new(REPO, n).passing("build").approved_by("alice")
}

#[tokio::test]
async fn a_focus_acknowledging_a_comment_only_pr_leaves_needs_you_and_the_row_says_what_it_hides() {
    let (mut rig, _fake) = boot(vec![comment_pr(1), review_comment_pr(2)]).await;
    rig.open_focus("alpha", "Alpha");
    for n in [1, 2] {
        rig.link_to(REPO, n, "alpha").await;
        let r = row(&rig, n);
        assert_eq!(r.group, Group::NeedsYou, "#{n}: the comment holds it");
        assert_eq!((r.new_comments, r.unresolved_threads), (1, 0), "#{n}");
        assert_eq!(ack_field(&rig, n), Value::Null, "#{n}");
        auto_told(&rig, n, "alpha");
        assert_eq!(focus_marks(&rig, n, "alpha"), Ok(true), "#{n}");
    }
    publish(&mut rig).await;

    for n in [1, 2] {
        let r = row(&rig, n);
        assert_eq!(r.group, Group::Ready, "#{n}");
        assert_eq!((r.new_comments, r.unresolved_threads), (0, 0), "#{n}");
        let field = ack_field(&rig, n);
        assert_eq!(field["by"], "focus", "#{n}: {field}");
        assert_eq!(field["name"], "Alpha", "#{n}: {field}");
        assert_eq!(field["hides_comments"], 1, "#{n}: {field}");
        assert_eq!(field["hides_threads"], 0, "#{n}: {field}");
        assert!(field["at"].is_string(), "#{n}: {field}");
    }
}

#[tokio::test]
async fn the_operator_acknowledging_a_comment_only_pr_leaves_needs_you_and_the_row_says_what_it_hides(
) {
    let (mut rig, _fake) = boot(vec![comment_pr(1), review_comment_pr(2)]).await;

    for n in [1, 2] {
        assert_eq!(group(&rig, n), Group::NeedsYou, "#{n}");
        operator_marks(&rig, n).unwrap();
    }
    publish(&mut rig).await;

    for n in [1, 2] {
        assert_eq!(group(&rig, n), Group::Ready, "#{n}");
        let field = ack_field(&rig, n);
        assert_eq!(field["by"], "operator", "#{n}: {field}");
        assert!(field.get("name").is_none(), "#{n}: {field}");
        assert_eq!(field["hides_comments"], 1, "#{n}: {field}");
        assert_eq!(field["hides_threads"], 0, "#{n}: {field}");
    }
}

#[tokio::test]
async fn a_focus_acknowledgement_that_hides_nothing_still_shows_while_it_is_in_force_and_an_operators_does_not(
) {
    let (mut rig, fake) = boot(vec![quiet_pr(1), quiet_pr(2)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    rig.link_to(REPO, 2, "alpha").await;
    for n in [1, 2] {
        assert_eq!(group(&rig, n), Group::Ready, "#{n}: nothing holds it");
        assert_eq!(ack_field(&rig, n), Value::Null, "#{n}");
    }

    auto_told(&rig, 1, "alpha");
    assert_eq!(focus_marks(&rig, 1, "alpha"), Ok(true));
    operator_marks(&rig, 2).unwrap();
    publish(&mut rig).await;

    let field = ack_field(&rig, 1);
    assert_eq!(field["by"], "focus", "{field}");
    assert_eq!(field["name"], "Alpha", "{field}");
    assert_eq!(field["hides_comments"], 0, "{field}");
    assert_eq!(field["hides_threads"], 0, "{field}");
    assert_eq!(
        ack_field(&rig, 2),
        Value::Null,
        "an operator's acknowledgement of nothing says nothing"
    );

    // A push after it makes what the focus handled old: the field goes.
    let pushed = rig.clock.now();
    read_again(&mut rig, &fake, 1, |p| p.committed = pushed).await;
    assert_eq!(ack_field(&rig, 1), Value::Null);
    assert_eq!(group(&rig, 1), Group::Ready);
}

#[tokio::test]
async fn a_newer_review_with_comments_takes_the_acknowledgement_off_a_comment_only_pr() {
    let (mut rig, fake) = boot(vec![comment_pr(1), comment_pr(2)]).await;
    owned_by(&mut rig, 2, "alpha", "Alpha").await;
    auto_told(&rig, 2, "alpha");
    operator_marks(&rig, 1).unwrap();
    assert_eq!(focus_marks(&rig, 2, "alpha"), Ok(true));
    publish(&mut rig).await;
    for n in [1, 2] {
        assert_eq!(group(&rig, n), Group::Ready, "#{n}: the starting point");
        assert_eq!(ack_field(&rig, n)["hides_comments"], 1, "#{n}");
    }

    for n in [1, 2] {
        read_again(&mut rig, &fake, n, |p| {
            p.reviews_with_comments
                .push((later(), "carol".into(), "User".into(), 1));
        })
        .await;
    }

    for n in [1, 2] {
        let r = row(&rig, n);
        assert_eq!(r.group, Group::NeedsYou, "#{n}");
        assert_eq!(r.new_comments, 1, "#{n}: carol's comment");
        assert_eq!(ack_field(&rig, n), Value::Null, "#{n}: superseded");
    }
}

#[tokio::test]
async fn a_push_that_makes_the_hidden_comments_old_takes_the_field_off_a_comment_only_pr() {
    let (mut rig, fake) = boot(vec![comment_pr(1), comment_pr(2)]).await;
    owned_by(&mut rig, 2, "alpha", "Alpha").await;
    auto_told(&rig, 2, "alpha");
    operator_marks(&rig, 1).unwrap();
    assert_eq!(focus_marks(&rig, 2, "alpha"), Ok(true));
    publish(&mut rig).await;
    for n in [1, 2] {
        assert_eq!(
            ack_field(&rig, n)["hides_comments"],
            1,
            "#{n}: it hides one"
        );
    }

    let pushed = rig.clock.now();
    for n in [1, 2] {
        read_again(&mut rig, &fake, n, |p| p.committed = pushed).await;
    }

    for n in [1, 2] {
        let r = row(&rig, n);
        assert_eq!(r.group, Group::Ready, "#{n}");
        assert_eq!(
            r.new_comments, 0,
            "#{n}: the comment is older than the push"
        );
        assert_eq!(
            ack_field(&rig, n),
            Value::Null,
            "#{n}: nothing left to hide"
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-17: the acknowledgement is dated by what the daemon had read
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_review_that_lands_after_the_last_read_is_not_swallowed_by_a_tell_click() {
    let (mut rig, fake) = boot(vec![thread_pr(1)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    let landed = review_lands_unseen(&mut rig, &fake, 1).await;

    rig.actions.record_told(&row(&rig, 1), "alpha");

    assert!(
        acked_at_on_file(&rig, 1) < landed,
        "dated before the review that the daemon had not read"
    );
    assert_unseen_review_brings_the_pr_back(&mut rig, &fake, "tell click").await;
}

#[tokio::test]
async fn a_review_that_lands_after_the_last_read_is_not_swallowed_by_mark_as_handled() {
    let (mut rig, fake) = boot(vec![thread_pr(1)]).await;
    let landed = review_lands_unseen(&mut rig, &fake, 1).await;

    operator_marks(&rig, 1).expect("the counts are what the list shows");
    publish(&mut rig).await;

    assert!(
        acked_at_on_file(&rig, 1) < landed,
        "dated before the review that the daemon had not read"
    );
    assert_eq!(
        group(&rig, 1),
        Group::Ready,
        "what the daemon has read is handled"
    );
    assert_unseen_review_brings_the_pr_back(&mut rig, &fake, "mark as handled").await;
}

#[tokio::test]
async fn a_review_that_lands_after_the_last_read_is_not_swallowed_by_an_agents_mark() {
    let (mut rig, fake) = boot(vec![thread_pr(1)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    let landed = review_lands_unseen(&mut rig, &fake, 1).await;
    // Alpha is told (a later time than the review) and says it dealt with it all.
    auto_told(&rig, 1, "alpha");
    assert!(links_file(&rig)[key(1)]["told"]["at"].is_string());

    assert_eq!(focus_marks(&rig, 1, "alpha"), Ok(true));
    publish(&mut rig).await;

    assert!(
        acked_at_on_file(&rig, 1) < landed,
        "dated before the review that the daemon had not read, though the tell is after it"
    );
    // (The tell makes the daemon read the PR again, so the review may already
    // have brought it back; either way the next read must show it.)
    assert_unseen_review_brings_the_pr_back(&mut rig, &fake, "agent").await;
}

#[tokio::test]
async fn a_focus_can_acknowledge_only_up_to_its_tell_and_needs_a_new_tell_for_a_newer_review() {
    let (mut rig, fake) = boot(vec![thread_pr(1)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    assert_eq!(group(&rig, 1), Group::NeedsYou);

    // Told, then the daemon reads the PR again, so the tell is the bound.
    auto_told(&rig, 1, "alpha");
    let told_at = instant(&links_file(&rig)[key(1)]["told"]["at"]);
    read_again(&mut rig, &fake, 1, |_| {}).await;
    assert!(last_read_at(&rig) > told_at, "a read after the tell");
    assert_eq!(focus_marks(&rig, 1, "alpha"), Ok(true));
    publish(&mut rig).await;
    assert_eq!(
        group(&rig, 1),
        Group::Ready,
        "told, then handled: it leaves"
    );
    assert_eq!(acked_at_on_file(&rig, 1), told_at, "no later than the tell");

    // A review lands after the tell, and the daemon reads it.
    rig.advance(secs(5)).await;
    let landed = rig.clock.now();
    read_again(&mut rig, &fake, 1, |p| {
        p.reviews_with_comments
            .push((landed, "carol".into(), "User".into(), 1));
    })
    .await;
    assert_eq!(group(&rig, 1), Group::NeedsYou, "it is back");
    assert_eq!(ack_field(&rig, 1), Value::Null);

    // The same focus, with nothing new to be told: nothing to acknowledge.
    assert_eq!(
        focus_marks(&rig, 1, "alpha"),
        Ok(false),
        "the acknowledgement it already made is all it may make"
    );
    publish(&mut rig).await;
    assert_eq!(group(&rig, 1), Group::NeedsYou, "the review is not covered");
    assert_eq!(
        acked_at_on_file(&rig, 1),
        told_at,
        "and nothing was written"
    );

    // Told again (about the newer review), it can.
    auto_told(&rig, 1, "alpha");
    assert_eq!(focus_marks(&rig, 1, "alpha"), Ok(true));
    publish(&mut rig).await;
    assert_eq!(
        group(&rig, 1),
        Group::Ready,
        "the newer review is covered now"
    );
    assert!(acked_at_on_file(&rig, 1) >= landed);
    assert_eq!(ack_field(&rig, 1)["by"], "focus");
}

#[tokio::test]
async fn a_focus_never_told_about_the_pr_may_not_mark_it_handled_and_nothing_is_written() {
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    let before = links_bytes(&rig);

    assert_eq!(focus_marks(&rig, 1, "alpha"), Err("not_told"));
    publish(&mut rig).await;

    assert_eq!(links_bytes(&rig), before, "the file is as it was");
    assert!(rig.store.get(&key(1)).and_then(|e| e.acked).is_none());
    assert_eq!(group(&rig, 1), Group::NeedsYou);
    assert_eq!(ack_field(&rig, 1), Value::Null);
}

#[tokio::test]
async fn a_claim_alone_is_no_tell() {
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    rig.open_focus("alpha", "Alpha");
    assert_eq!(rig.store.claim(&key(1), "alpha", t0(), None), Ok(true));
    rig.demand
        .pr_changed(nostromo::data::authored_prs::ownership::PrKey {
            repo: "carefeed/app".into(),
            number: 1,
        });
    publish(&mut rig).await;
    assert_eq!(
        row(&rig, 1).owner.via,
        Some(Via::Claimed),
        "the starting point: alpha owns it by a claim"
    );
    let before = links_bytes(&rig);

    assert_eq!(focus_marks(&rig, 1, "alpha"), Err("not_told"));

    assert_eq!(links_bytes(&rig), before, "nothing was written");
    assert!(rig.store.get(&key(1)).and_then(|e| e.acked).is_none());
    // The control: once told, it may.
    auto_told(&rig, 1, "alpha");
    assert_eq!(focus_marks(&rig, 1, "alpha"), Ok(true));
}

#[tokio::test]
async fn a_tell_to_another_focus_is_not_the_owners_tell() {
    let (mut rig, _fake) = boot(vec![thread_pr(1), thread_pr(2)]).await;
    rig.open_focus("alpha", "Alpha");
    rig.open_focus("beta", "Beta");
    for n in [1, 2] {
        rig.link_to(REPO, n, "alpha").await;
    }
    // #1: only beta was ever told. #2: alpha was told, then beta (one told
    // record per PR: it is beta's now).
    auto_told(&rig, 1, "beta");
    auto_told(&rig, 2, "alpha");
    rig.advance(secs(1)).await;
    auto_told(&rig, 2, "beta");
    let before = links_bytes(&rig);

    for n in [1, 2] {
        assert_eq!(focus_marks(&rig, n, "alpha"), Err("not_told"), "#{n}");
        assert_eq!(
            focus_marks(&rig, n, "beta"),
            Err("not_your_pr"),
            "#{n}: it is told, but not its PR"
        );
    }
    publish(&mut rig).await;

    assert_eq!(links_bytes(&rig), before, "nothing was written");
    for n in [1, 2] {
        assert_eq!(group(&rig, n), Group::NeedsYou, "#{n}");
    }
}

#[tokio::test]
async fn a_tell_click_is_a_tell_so_the_focus_may_mark_the_pr_handled_after_it() {
    let (mut rig, _fake) = boot(vec![thread_pr(1)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    rig.run(secs(5), secs(1)).await;
    rig.actions.record_told(&row(&rig, 1), "alpha");
    publish(&mut rig).await;
    assert_eq!(group(&rig, 1), Group::Ready);

    assert!(
        focus_marks(&rig, 1, "alpha").is_ok(),
        "a click told it: it is not refused"
    );

    publish(&mut rig).await;
    assert_eq!(group(&rig, 1), Group::Ready);
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-18: the audit line of a focus's acknowledgement
// ═════════════════════════════════════════════════════════════════════════════

const AUDIT_HEAD: &str = "deadbeefcafef00d0123456789abcdef01234567";
const TITLE_CANARY: &str = "TITLE-CANARY-do-not-log";

fn audited_pr(n: u64) -> FakePr {
    thread_pr(n)
        .head("feat/audited", AUDIT_HEAD)
        .title(TITLE_CANARY)
}

/// One audit line: its message and its `key=value` fields (values unquoted).
#[derive(Debug)]
struct Audit {
    message: &'static str,
    fields: std::collections::BTreeMap<String, String>,
}

impl Audit {
    fn get(&self, k: &str) -> &str {
        self.fields
            .get(k)
            .unwrap_or_else(|| panic!("no `{k}` in {self:?}"))
    }
    fn keys(&self) -> Vec<&str> {
        self.fields.keys().map(String::as_str).collect()
    }
}

/// Every acknowledgement audit line in `text`.
fn audit_lines(text: &str) -> Vec<Audit> {
    const OK: &str = "authored-pr acknowledged";
    const REFUSED: &str = "authored-pr acknowledge refused";
    text.lines()
        .filter_map(|line| {
            let message = if line.contains(REFUSED) {
                REFUSED
            } else if line.contains(OK) {
                OK
            } else {
                return None;
            };
            let fields = line
                .split_whitespace()
                .filter_map(|tok| tok.split_once('='))
                .filter(|(k, _)| k.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
                .map(|(k, v)| (k.to_owned(), v.trim_matches('"').to_owned()))
                .collect();
            Some(Audit { message, fields })
        })
        .collect()
}

/// Nothing a person or GitHub wrote is in the log.
fn assert_no_free_text(text: &str) {
    for never in [
        TITLE_CANARY,
        CANARY_BODY,
        INJECTION,
        "reviewer",
        "carol",
        "feat/audited",
    ] {
        assert!(!text.contains(never), "`{never}` was logged:\n{text}");
    }
}

#[tokio::test]
async fn a_focus_acknowledgement_is_audited_with_the_closed_facts_and_nothing_else() {
    let (mut rig, _fake) = boot(vec![audited_pr(1)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    auto_told(&rig, 1, "alpha");

    let (log, guard) = capture_logs();
    let first = focus_marks(&rig, 1, "alpha");
    let again = focus_marks(&rig, 1, "alpha");
    drop(guard);

    assert_eq!((first, again), (Ok(true), Ok(false)));
    let lines = audit_lines(&log.text());
    assert_eq!(lines.len(), 2, "one line per call:\n{}", log.text());
    for (line, outcome) in lines.iter().zip(["acknowledged", "unchanged"]) {
        assert_eq!(line.message, "authored-pr acknowledged");
        assert_eq!(line.get("focus"), "alpha");
        assert_eq!(line.get("repo").to_ascii_lowercase(), "carefeed/app");
        assert_eq!(line.get("number"), "1");
        assert_eq!(line.get("head"), "deadbeef", "the first 8 hex of the head");
        assert_eq!(line.get("outcome"), outcome);
        assert_eq!(
            line.keys(),
            ["focus", "head", "number", "outcome", "repo"],
            "closed facts only"
        );
    }
    assert!(
        !log.text().contains(AUDIT_HEAD),
        "only 8 digits of the head:\n{}",
        log.text()
    );
    assert_no_free_text(&log.text());
}

#[tokio::test]
async fn a_refused_focus_acknowledgement_is_audited_with_its_code() {
    let (mut rig, _fake) = boot(vec![audited_pr(1)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    rig.open_focus("beta", "Beta");
    let before = links_bytes(&rig);

    let (log, guard) = capture_logs();
    let never_told = focus_marks(&rig, 1, "alpha");
    let not_theirs = focus_marks(&rig, 1, "beta");
    let unlisted = focus_marks(&rig, 99, "alpha");
    // A tag with a line break and a lie in it is not repeated.
    let hostile = focus_marks(
        &rig,
        1,
        "evil\nauthored-pr acknowledged outcome=acknowledged",
    );
    drop(guard);

    assert_eq!(never_told, Err("not_told"));
    assert_eq!(not_theirs, Err("not_your_pr"));
    assert_eq!(unlisted, Err("unknown_pr"));
    assert_eq!(hostile, Err("not_your_pr"));
    assert_eq!(links_bytes(&rig), before, "nothing was written");
    let lines = audit_lines(&log.text());
    assert_eq!(lines.len(), 4, "one line each:\n{}", log.text());
    for line in &lines {
        assert_eq!(line.message, "authored-pr acknowledge refused", "{line:?}");
        assert!(!line.fields.contains_key("outcome"), "{line:?}");
    }
    let listed = |line: &Audit, focus: &str, code: &str| {
        assert_eq!(line.get("focus"), focus, "{line:?}");
        assert_eq!(line.get("code"), code, "{line:?}");
        assert_eq!(line.get("repo").to_ascii_lowercase(), "carefeed/app");
        assert_eq!(line.get("number"), "1");
        assert_eq!(line.get("head"), "deadbeef");
    };
    listed(&lines[0], "alpha", "not_told");
    listed(&lines[1], "beta", "not_your_pr");
    // A PR that is not listed has no repo, number or head to name.
    assert_eq!(lines[2].get("focus"), "alpha");
    assert_eq!(lines[2].get("code"), "unknown_pr");
    assert_eq!(lines[2].get("repo"), "none");
    assert_eq!(lines[2].get("number"), "0");
    assert_eq!(lines[2].get("head"), "none");
    listed(&lines[3], "invalid", "not_your_pr");
    assert_no_free_text(&log.text());
    assert!(!log.text().contains("evil"), "{}", log.text());
}

#[tokio::test]
async fn the_operators_acknowledgements_are_not_audited() {
    let (mut rig, _fake) = boot(vec![audited_pr(1), audited_pr(2)]).await;
    owned_by(&mut rig, 2, "alpha", "Alpha").await;
    rig.run(secs(5), secs(1)).await;

    let (log, guard) = capture_logs();
    let refused = rig
        .actions
        .mark_handled(REPO, 1, Acker::Operator, Some((9, 9)));
    let marked = operator_marks(&rig, 1);
    rig.actions.record_told(&row(&rig, 2), "alpha");
    drop(guard);

    assert_eq!(refused, Err("changed"));
    assert_eq!(marked, Ok(()));
    assert_eq!(audit_lines(&log.text()).len(), 0, "{}", log.text());
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-19: a failed save
// ═════════════════════════════════════════════════════════════════════════════

/// Make every write of the links file fail: a directory stands where the file
/// should be (the write renames a temporary file over it).
fn break_the_links_file(rig: &Rig) {
    let path = links_path(rig);
    let _ = std::fs::remove_file(&path);
    std::fs::create_dir(&path).expect("a directory where the file was");
}

fn repair_the_links_file(rig: &Rig) {
    std::fs::remove_dir(links_path(rig)).expect("the directory is empty");
}

#[tokio::test]
async fn an_acknowledgement_that_cannot_be_saved_is_refused_and_changes_nothing() {
    let (mut rig, _fake) = boot(vec![audited_pr(1)]).await;
    owned_by(&mut rig, 1, "alpha", "Alpha").await;
    auto_told(&rig, 1, "alpha");
    let bytes = links_bytes(&rig).expect("link and tell are on file");
    let before = rig.store.get(&key(1)).unwrap();
    let before_row = row(&rig, 1);
    break_the_links_file(&rig);

    let (log, guard) = capture_logs();
    let verb = nostromo::ipc::authored_pr_verbs::mark_handled(&rig.actions, REPO, 1, 1, 1);
    let tool = focus_marks(&rig, 1, "alpha");
    drop(guard);
    publish(&mut rig).await;

    assert_eq!(verb, AuthoredPrResult::<Done>::err("not_saved"));
    assert_eq!(tool, Err("not_saved"));
    let after = rig.store.get(&key(1)).unwrap();
    assert_eq!(after, before, "the entry in memory is as it was");
    // ... which is what the file holds.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("authored-pr-links.json"), bytes).unwrap();
    assert_eq!(
        AuthoredPrStore::open(dir.path()).get(&key(1)).unwrap(),
        after,
        "memory and file agree"
    );
    let r = row(&rig, 1);
    assert_eq!(r.group, before_row.group);
    assert_eq!(r.new_comments, before_row.new_comments);
    assert_eq!(ack_field(&rig, 1), Value::Null, "the row is unchanged");
    // The refusal is audited with its code, and no success is.
    let lines = audit_lines(&log.text());
    assert_eq!(lines.len(), 1, "{}", log.text());
    assert_eq!(lines[0].message, "authored-pr acknowledge refused");
    assert_eq!(lines[0].get("code"), "not_saved");

    // Once the disk is back, the same call works.
    repair_the_links_file(&rig);
    assert_eq!(focus_marks(&rig, 1, "alpha"), Ok(true));
    assert!(acked_at_on_file(&rig, 1) <= rig.clock.now());
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-20: a state file from a newer daemon
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_state_file_with_values_from_a_newer_daemon_loads_and_an_unknown_acknowledgement_is_none()
{
    let at =
        |m: i64| (t0() - Chrono::minutes(m)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let link = serde_json::json!({"tag": "alpha", "at": "2026-11-14T10:00:00Z"});
    let old = serde_json::json!({
        // told by something this daemon has never heard of
        (key(1)): {
            "link": link,
            "told": {"tag": "alpha", "at": at(10), "attention_key": "k", "source": "carrier-pigeon"},
        },
        // acknowledged by someone this daemon has never heard of
        (key(2)): {
            "link": link,
            "acked": {"at": at(10), "by": "robot"},
        },
        // a normal acknowledgement beside them
        (key(3)): {
            "link": link,
            "acked": {"at": at(10), "by": "operator"},
        },
    });
    let (_seed, mut rig, _fake) =
        start_over_old_file(vec![thread_pr(1), thread_pr(2), thread_pr(3)], old).await;
    rig.open_focus("alpha", "Alpha");

    rig.visible_and_settled().await;
    rig.run(secs(10), secs(1)).await;

    // The file loaded: the ordinary record is honoured.
    assert_eq!(group(&rig, 3), Group::Ready);
    assert_eq!(ack_field(&rig, 3)["by"], "operator");
    // An unknown tell source is not an acknowledgement, and the tell is kept.
    assert_eq!(group(&rig, 1), Group::NeedsYou);
    assert_eq!(ack_field(&rig, 1), Value::Null);
    assert_eq!(
        row(&rig, 1).told.map(|t| t.tag),
        Some("alpha".to_owned()),
        "the record is kept"
    );
    // An unknown acknowledgement is no acknowledgement ...
    assert_eq!(group(&rig, 2), Group::NeedsYou);
    assert_eq!(ack_field(&rig, 2), Value::Null);
    // ... and a real one takes its place.
    operator_marks(&rig, 2).unwrap();
    publish(&mut rig).await;
    assert_eq!(group(&rig, 2), Group::Ready);
    assert_eq!(ack_field(&rig, 2)["by"], "operator");
}

// ═════════════════════════════════════════════════════════════════════════════
// AT-21: the Tell text names the tool only while something is left to handle
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn the_tell_text_stops_naming_the_tool_once_every_thread_is_acknowledged_and_starts_again_with_news(
) {
    let held = |n| {
        FakePr::new(REPO, n)
            .failing("lint")
            .approved_by("alice")
            .unresolved_threads(1)
            .review_comment_by("reviewer", review_at(), 1)
    };
    let (mut rig, fake) = boot(vec![held(1), held(2), held(3)]).await;
    let text = |rig: &Rig, n| {
        rig.actions
            .compose_for(REPO, n)
            .expect("something to say")
            .text
    };
    let tool = "nostromo.mark_pr_handled";
    for n in [1, 2, 3] {
        assert!(
            text(&rig, n).contains(tool),
            "#{n}: nothing acknowledged yet"
        );
    }

    // #1 and #3 are acknowledged: the failing check is all there is left to fix.
    operator_marks(&rig, 1).unwrap();
    operator_marks(&rig, 3).unwrap();
    publish(&mut rig).await;
    assert!(!text(&rig, 1).contains(tool), "{}", text(&rig, 1));
    assert!(text(&rig, 1).contains("lint"), "{}", text(&rig, 1));
    assert!(text(&rig, 2).contains(tool), "#2 is not acknowledged");

    // News on #1: a second thread by a reviewer. On #3: a plain comment.
    read_again(&mut rig, &fake, 1, |p| {
        p.threads = vec![false, false];
        p.reviews_with_comments
            .push((later(), "carol".into(), "User".into(), 1));
    })
    .await;
    read_again(&mut rig, &fake, 3, |p| {
        p.comments.push((later(), "reviewer".into(), "User".into()));
    })
    .await;
    assert!(
        text(&rig, 1).contains(tool),
        "a new thread: {}",
        text(&rig, 1)
    );
    assert!(
        text(&rig, 3).contains(tool),
        "a new comment on an acknowledged thread: {}",
        text(&rig, 3)
    );
}
