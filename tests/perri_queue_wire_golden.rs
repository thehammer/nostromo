//! The golden wire frame of the curated Perri queue (`ServerMsg::PerriState`
//! with `queue_hidden` and `curation`).
//!
//! `tests/fixtures/perri_queue/frame-perri-state-curated.json` is the exact
//! bytes serde produces for the state built below, so it is never edited by
//! hand: after an intended change to the wire shape, regenerate it with
//!
//!   UPDATE_GOLDEN=1 cargo test --test perri_queue_wire_golden
//!
//! and review the diff.  Everything here is a constant; the rows are
//! placeholders.

use std::path::PathBuf;

use nostromo::data::perri_curation::{
    AlsoReviewed, DependabotFacts, Ecosystem, MyVerdict, QueueCounts, QueueCuration, QueueGroup,
    QueueReason, UpdateType,
};
use nostromo::data::perri_queue::{CiState, PrQueueItem, PrQueueSnapshot};
use nostromo::ipc::perri_state::build_perri_state;
use nostromo::ipc::protocol::ServerMsg;

const FRAME: &str = "frame-perri-state-curated.json";

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/perri_queue")
        .join(name)
}

fn row(number: u64, group: QueueGroup, reason: QueueReason) -> PrQueueItem {
    PrQueueItem {
        repo: "example-org/app".into(),
        number,
        title: format!("PR {number}"),
        author: "alice".into(),
        bucket: "needs_review".into(),
        url: format!("https://github.com/example-org/app/pull/{number}"),
        ci_state: CiState::Success,
        head_sha: format!("sha-{number}"),
        group: Some(group),
        reason: Some(reason),
        also_reviewed: Some(AlsoReviewed::None),
        ..Default::default()
    }
}

fn snapshot() -> PrQueueSnapshot {
    let waiting = PrQueueItem {
        my_last_verdict: Some(MyVerdict::ChangesRequested),
        my_last_reviewed_head: Some("sha-111".into()),
        also_reviewed: Some(AlsoReviewed::Reviewed),
        ..row(
            111,
            QueueGroup::AwaitingAuthor,
            QueueReason::WaitingChangesRequested,
        )
    };
    let held = PrQueueItem {
        author: "dependabot[bot]".into(),
        bucket: "dependabot".into(),
        is_bot: true,
        dependabot: Some(DependabotFacts {
            update_type: Some(UpdateType::Major),
            ecosystem: Ecosystem::Npm,
            from_version: Some("1.4.2".into()),
            to_version: Some("2.0.0".into()),
            package: Some("left-pad".into()),
            batch_ready: false,
            has_foreign_commits: Some(false),
        }),
        ..row(121, QueueGroup::Held, QueueReason::HeldRuleMajor)
    };
    PrQueueSnapshot {
        generated_at: Some("2026-12-15T09:00:00Z".parse().unwrap()),
        items: vec![
            row(101, QueueGroup::NeedsYou, QueueReason::ReviewRequested),
            row(102, QueueGroup::NeedsYou, QueueReason::NewPr),
        ],
        stale: false,
        error: None,
        review_rules: Default::default(),
        hidden: vec![waiting, held],
        curation: Some(QueueCuration {
            revision: 7,
            counts: QueueCounts {
                needs_you: 2,
                awaiting_author: 1,
                held: 1,
                ..Default::default()
            },
            import_notice: None,
        }),
    }
}

fn frame() -> ServerMsg {
    build_perri_state("f-00000000", Some(&snapshot()), None, None)
}

fn rendered(msg: &ServerMsg) -> String {
    let mut text = serde_json::to_string_pretty(msg).unwrap();
    text.push('\n');
    text
}

#[test]
fn the_curated_frame_matches_the_committed_golden_file_byte_for_byte() {
    let want = rendered(&frame());
    let path = fixture_path(FRAME);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &want).unwrap();
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{FRAME} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test perri_queue_wire_golden")
    });
    assert_eq!(
        have, want,
        "{FRAME} no longer matches what the daemon serialises"
    );
}

#[test]
fn the_golden_frame_decodes_and_reencodes_identically() {
    let text = std::fs::read_to_string(fixture_path(FRAME)).unwrap();
    let msg: ServerMsg = serde_json::from_str(&text).unwrap();
    match &msg {
        ServerMsg::PerriState {
            queue,
            queue_hidden,
            curation,
            ..
        } => {
            assert_eq!(queue.len(), 2);
            assert_eq!(queue_hidden.len(), 2);
            assert_eq!(curation.unwrap().revision, 7);
            assert_eq!(queue_hidden[0].group, Some(QueueGroup::AwaitingAuthor));
        }
        other => panic!("expected perri_state, got {other:?}"),
    }
    assert_eq!(rendered(&msg), text);
}

#[test]
fn an_older_frame_without_the_new_keys_decodes() {
    let old = r#"{"type":"perri_state","tag":"perri","queue":[
        {"repo":"a/b","number":1,"title":"t","author":"x","url":"u","bucket":"requested"}
    ],"current":null}"#;
    match serde_json::from_str::<ServerMsg>(old).unwrap() {
        ServerMsg::PerriState {
            queue,
            queue_hidden,
            curation,
            ..
        } => {
            assert_eq!(queue[0].group, None);
            assert!(queue_hidden.is_empty());
            assert_eq!(curation, None);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_frame_without_hidden_rows_or_counts_omits_the_keys() {
    let msg = build_perri_state("f-00000000", None, None, None);
    let v = serde_json::to_value(&msg).unwrap();
    assert!(v.get("queue_hidden").is_none());
    assert!(v.get("curation").is_none());
}

#[test]
fn every_new_enum_decodes_an_unknown_word_to_unknown() {
    use serde_json::from_str;
    assert_eq!(
        from_str::<QueueGroup>("\"brand_new\"").unwrap(),
        QueueGroup::Unknown
    );
    assert_eq!(
        from_str::<QueueReason>("\"brand_new\"").unwrap(),
        QueueReason::Unknown
    );
    assert_eq!(
        from_str::<AlsoReviewed>("\"brand_new\"").unwrap(),
        AlsoReviewed::Unknown
    );
    assert_eq!(
        from_str::<MyVerdict>("\"brand_new\"").unwrap(),
        MyVerdict::Unknown
    );
    assert_eq!(
        from_str::<UpdateType>("\"brand_new\"").unwrap(),
        UpdateType::Unknown
    );
    assert_eq!(
        from_str::<Ecosystem>("\"brand_new\"").unwrap(),
        Ecosystem::Unknown
    );
}

#[test]
fn a_row_with_unknown_words_still_decodes_whole() {
    let row = r#"{"repo":"a/b","number":1,"title":"t","author":"x","url":"u",
        "group":"somewhere_new","reason":"a_new_reason","also_reviewed":"x","my_last_verdict":"y",
        "dependabot":{"update_type":"z","ecosystem":"w"}}"#;
    let item: PrQueueItem = serde_json::from_str(row).unwrap();
    assert_eq!(item.group, Some(QueueGroup::Unknown));
    assert_eq!(item.reason, Some(QueueReason::Unknown));
    assert_eq!(
        item.dependabot.unwrap().update_type,
        Some(UpdateType::Unknown)
    );
}

#[test]
fn every_enum_value_round_trips_through_snake_case() {
    for g in [
        QueueGroup::NeedsYou,
        QueueGroup::BumpsReady,
        QueueGroup::AwaitingAuthor,
        QueueGroup::Held,
        QueueGroup::Deferred,
        QueueGroup::Ignored,
        QueueGroup::CiNotReady,
    ] {
        let s = serde_json::to_string(&g).unwrap();
        assert_eq!(serde_json::from_str::<QueueGroup>(&s).unwrap(), g);
    }
    assert_eq!(
        serde_json::to_string(&QueueGroup::CiNotReady).unwrap(),
        "\"ci_not_ready\""
    );
    assert_eq!(
        serde_json::to_string(&QueueReason::HeldRuleOurCommits).unwrap(),
        "\"held_rule_our_commits\""
    );
}

#[test]
fn the_new_target_version_reason_has_its_own_wire_word() {
    assert_eq!(
        serde_json::to_string(&QueueReason::NewTargetVersion).unwrap(),
        "\"new_target_version\""
    );
    assert_eq!(
        serde_json::from_str::<QueueReason>("\"new_target_version\"").unwrap(),
        QueueReason::NewTargetVersion
    );
    // A held row carrying it survives a round trip through the frame.
    let held = PrQueueItem {
        bucket: "dependabot".into(),
        ..row(121, QueueGroup::Held, QueueReason::NewTargetVersion)
    };
    let item: PrQueueItem = serde_json::from_str(&serde_json::to_string(&held).unwrap()).unwrap();
    assert_eq!(item.group, Some(QueueGroup::Held));
    assert_eq!(item.reason, Some(QueueReason::NewTargetVersion));
}
