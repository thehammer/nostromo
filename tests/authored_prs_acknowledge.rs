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

#[path = "support/authored_prs_rig.rs"]
mod rig;

use std::path::PathBuf;

use chrono::{DateTime, Duration as Chrono, Utc};
use nostromo::data::authored_prs::actions::Acker;
use nostromo::data::authored_prs::notice::attention_key;
use nostromo::data::authored_prs::snapshot::{AuthoredPr, Group};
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
        .get("threads_acknowledged")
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
    rig.actions.mark_handled(
        REPO,
        n,
        Acker::Operator,
        Some((r.new_comments, r.unresolved_threads)),
    )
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

    rig.actions.record_told(&before, "alpha");
    publish(&mut rig).await;

    let after = row(&rig, 1);
    assert_eq!(after.group, Group::Ready);
    assert_eq!(after.unresolved_threads, 1, "the raw count stays");
    assert_eq!(after.new_comments, 0, "the comment is older than the click");
    let field = ack_field(&rig, 1);
    assert_eq!(field["by"], "operator", "{field}");
    assert!(field.get("name").is_none(), "no name for the operator");
    assert!(field["at"].is_string());
    // One persist holds both: who was told by click, and the acknowledgement.
    let entry = &links_file(&rig)[key(1)];
    assert_eq!(entry["told"]["source"], "click");
    assert_eq!(entry["acked"]["by"], "operator");
    assert_eq!(entry["acked"]["at"], entry["told"]["at"], "the same moment");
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
    let field = wire(&r)["threads_acknowledged"].clone();
    assert_eq!(field["by"], "operator");
    assert_eq!(
        field["at"], acked_at,
        "the same acknowledgement, not a new one"
    );
}

#[tokio::test]
async fn at8_a_focus_acknowledgement_survives_a_restart_and_is_still_attributed_to_the_focus() {
    let (mut rig, fake) = boot(vec![thread_pr(1)]).await;
    rig.open_focus("alpha", "Alpha");
    rig.link_to(REPO, 1, "alpha").await;
    rig.actions
        .mark_handled(REPO, 1, Acker::Focus("alpha".into()), None)
        .unwrap();
    publish(&mut rig).await;
    assert_eq!(group(&rig, 1), Group::Ready);

    rig.stop_engine();
    let mut again = Rig::start_again_on(fake, RigOpts::default(), rig.state_root.clone()).await;
    again.open_focus("alpha", "Alpha");
    again.visible_and_settled().await;
    again.run(secs(5), secs(1)).await;

    let r = again.row(REPO, 1).expect("listed again");
    assert_eq!(r.group, Group::Ready);
    let field = wire(&r)["threads_acknowledged"].clone();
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
    rig.open_focus("alpha", "Alpha");
    rig.link_to(REPO, 1, "alpha").await;
    let before = links_file(&rig);

    rig.actions
        .mark_handled(REPO, 1, Acker::Focus("alpha".into()), None)
        .expect("alpha owns it");
    publish(&mut rig).await;

    let r = row(&rig, 1);
    assert_eq!(r.group, Group::Ready);
    let field = ack_field(&rig, 1);
    assert_eq!(field["by"], "focus");
    assert_eq!(field["name"], "Alpha", "the focus's name");
    let entry = &links_file(&rig)[key(1)];
    assert_eq!(
        sorted_keys(entry),
        ["acked", "link"],
        "nothing but the acknowledgement was added"
    );
    assert_eq!(
        entry["link"],
        before[key(1)]["link"],
        "the link is as it was"
    );
    assert_eq!(sorted_keys(&entry["acked"]), ["at", "by", "head", "tag"]);
    assert_eq!(entry["acked"]["by"], "focus");
    assert_eq!(entry["acked"]["tag"], "alpha");
    assert_eq!(entry["acked"]["head"], HEAD);
    assert_eq!(entry["acked"]["at"], field["at"]);
    assert!(entry.get("told").is_none(), "no focus was told");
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
    // The control: the owner is taken.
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
