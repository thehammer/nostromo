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

use nostromo::data::perri_curation::audit::{AuditCause, AuditEntry, AuditEvent};
use nostromo::data::perri_curation::{
    AlsoReviewed, DependabotFacts, Ecosystem, ImportNotice, ManualState, MyVerdict, QueueCounts,
    QueueCuration, QueueGroup, QueueReason, Resurface, SetBy, UpdateType,
};
use nostromo::data::perri_queue::{CiState, HiddenFacts, PrQueueItem, PrQueueSnapshot};
use nostromo::ipc::perri_state::build_perri_state;
use nostromo::ipc::protocol::{ClientMsg, PerriQueueVerb, ServerMsg};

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
        // The dependabot rule's hold: no reason, no time, set by the rule.
        hidden: Some(HiddenFacts {
            state: ManualState::Held,
            set_by: SetBy::rule(),
            resurface_on: vec![Resurface::TargetVersion],
            ..Default::default()
        }),
        ..row(121, QueueGroup::Held, QueueReason::HeldRuleMajor)
    };
    // A manual defer: who, why, to whom, until when.
    let deferred = PrQueueItem {
        hidden: Some(HiddenFacts {
            state: ManualState::Deferred,
            reason: "waiting on the schema review".into(),
            deferred_to: Some("dave".into()),
            set_by: SetBy::operator("test-mac"),
            set_at: Some("2026-12-15T08:00:00Z".parse().unwrap()),
            until: Some("2026-12-22T08:00:00Z".parse().unwrap()),
            resurface_on: vec![Resurface::NewHead, Resurface::Until, Resurface::Rerequested],
        }),
        ..row(131, QueueGroup::Deferred, QueueReason::ManualDefer)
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
        hidden: vec![waiting, held, deferred],
        curation: Some(QueueCuration {
            revision: 7,
            counts: QueueCounts {
                needs_you: 2,
                awaiting_author: 1,
                held: 1,
                deferred: 1,
                ..Default::default()
            },
            import_notice: Some(ImportNotice {
                imported: 3,
                at: "2026-12-15T08:30:00Z".parse().unwrap(),
            }),
            store: Default::default(),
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
            assert_eq!(queue_hidden.len(), 3);
            assert_eq!(curation.unwrap().revision, 7);
            assert_eq!(queue_hidden[0].group, Some(QueueGroup::AwaitingAuthor));
            let held = queue_hidden[1].hidden.as_ref().unwrap();
            assert_eq!(held.state, ManualState::Held);
            assert_eq!(held.set_by, SetBy::rule());
            let deferred = queue_hidden[2].hidden.as_ref().unwrap();
            assert_eq!(deferred.state, ManualState::Deferred);
            assert_eq!(deferred.deferred_to.as_deref(), Some("dave"));
            assert_eq!(curation.unwrap().import_notice.unwrap().imported, 3);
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

// ── The manual-state messages ────────────────────────────────────────────────

/// Compare `value`'s pretty JSON with the committed file `name` (or write it
/// with `UPDATE_GOLDEN=1`).
fn golden<T: serde::Serialize>(name: &str, value: &T) {
    let mut want = serde_json::to_string_pretty(value).unwrap();
    want.push('\n');
    let path = fixture_path(name);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &want).unwrap();
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test perri_queue_wire_golden")
    });
    assert_eq!(
        have, want,
        "{name} no longer matches what the daemon serialises"
    );
}

fn act() -> ClientMsg {
    ClientMsg::PerriQueueAct {
        request_id: "req-1".into(),
        op: PerriQueueVerb::Defer,
        repo: "example-org/app".into(),
        number: 102,
        reason: Some("waiting on the schema review".into()),
        deferred_to: Some("dave".into()),
        until: Some("2026-12-22".into()),
        resurface_on_new_head: Some(true),
        until_head_changes: None,
    }
}

fn history_msg() -> ClientMsg {
    ClientMsg::PerriQueueHistory {
        request_id: "req-2".into(),
        repo: "example-org/app".into(),
        number: 102,
    }
}

fn act_result() -> ServerMsg {
    ServerMsg::PerriQueueActResult {
        request_id: "req-1".into(),
        outcome: "ok".into(),
        revision: Some(8),
        group: Some(QueueGroup::Deferred),
    }
}

fn history_resp() -> ServerMsg {
    let at: chrono::DateTime<chrono::Utc> = "2026-12-15T08:00:00Z".parse().unwrap();
    let set = AuditEntry {
        ts: at,
        repo: "example-org/app".into(),
        number: 102,
        event: AuditEvent::Set,
        state: Some(ManualState::Deferred),
        reason_code: Some("deferred".into()),
        reason: Some("waiting on the schema review".into()),
        deferred_to: Some("dave".into()),
        set_by: Some(SetBy::operator("test-mac")),
        head_sha: Some("sha-102".into()),
        resurface_on: vec![Resurface::NewHead, Resurface::Until, Resurface::Rerequested],
        cause: None,
        count: None,
    };
    let back = AuditEntry {
        ts: "2026-12-16T09:00:00Z".parse().unwrap(),
        event: AuditEvent::Resurfaced,
        state: None,
        reason_code: None,
        reason: None,
        deferred_to: None,
        set_by: None,
        resurface_on: Vec::new(),
        cause: Some(AuditCause::Rerequested),
        ..set.clone()
    };
    ServerMsg::PerriQueueHistoryResp {
        request_id: "req-2".into(),
        entries: vec![back, set],
        outcome: "ok".into(),
    }
}

/// A history whose newest line is a mention clearing a state.
fn history_mention_resp() -> ServerMsg {
    let entry = AuditEntry {
        ts: "2026-12-17T09:00:00Z".parse().unwrap(),
        repo: "example-org/app".into(),
        number: 102,
        event: AuditEvent::Resurfaced,
        state: None,
        reason_code: None,
        reason: None,
        deferred_to: None,
        set_by: None,
        head_sha: Some("sha-102".into()),
        resurface_on: Vec::new(),
        cause: Some(AuditCause::MentionedYou),
        count: None,
    };
    ServerMsg::PerriQueueHistoryResp {
        request_id: "req-3".into(),
        entries: vec![entry],
        outcome: "ok".into(),
    }
}

#[test]
fn a_history_line_for_a_mention_carries_the_cause_mentioned_you_on_the_wire() {
    golden(
        "frame-perri-queue-history-mention-resp.json",
        &history_mention_resp(),
    );
    let text = std::fs::read_to_string(fixture_path("frame-perri-queue-history-mention-resp.json"))
        .unwrap();
    let msg: ServerMsg = serde_json::from_str(&text).unwrap();
    match msg {
        ServerMsg::PerriQueueHistoryResp { entries, .. } => {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].event, AuditEvent::Resurfaced);
            assert_eq!(entries[0].cause, Some(AuditCause::MentionedYou));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        serde_json::to_value(AuditCause::MentionedYou).unwrap(),
        "mentioned_you"
    );
}

#[test]
fn the_manual_state_messages_match_their_committed_golden_files_byte_for_byte() {
    golden("frame-perri-queue-act.json", &act());
    golden("frame-perri-queue-history.json", &history_msg());
    golden("frame-perri-queue-act-result.json", &act_result());
    golden("frame-perri-queue-history-resp.json", &history_resp());
}

#[test]
fn the_golden_manual_state_messages_decode_and_reencode_identically() {
    let read = |name: &str| std::fs::read_to_string(fixture_path(name)).unwrap();
    let again = |v: &dyn erased::Ser| v.pretty();

    let text = read("frame-perri-queue-act.json");
    let msg: ClientMsg = serde_json::from_str(&text).unwrap();
    assert!(matches!(
        msg,
        ClientMsg::PerriQueueAct {
            op: PerriQueueVerb::Defer,
            number: 102,
            ..
        }
    ));
    assert_eq!(again(&msg), text);

    let text = read("frame-perri-queue-history.json");
    let msg: ClientMsg = serde_json::from_str(&text).unwrap();
    assert!(matches!(
        msg,
        ClientMsg::PerriQueueHistory { number: 102, .. }
    ));
    assert_eq!(again(&msg), text);

    let text = read("frame-perri-queue-act-result.json");
    let msg: ServerMsg = serde_json::from_str(&text).unwrap();
    assert!(matches!(
        msg,
        ServerMsg::PerriQueueActResult {
            revision: Some(8),
            group: Some(QueueGroup::Deferred),
            ..
        }
    ));
    assert_eq!(again(&msg), text);

    let text = read("frame-perri-queue-history-resp.json");
    let msg: ServerMsg = serde_json::from_str(&text).unwrap();
    match &msg {
        ServerMsg::PerriQueueHistoryResp {
            entries, outcome, ..
        } => {
            assert_eq!(outcome, "ok");
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].event, AuditEvent::Resurfaced);
            assert_eq!(entries[0].cause, Some(AuditCause::Rerequested));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(again(&msg), text);
}

mod erased {
    pub trait Ser {
        fn pretty(&self) -> String;
    }
    impl<T: serde::Serialize> Ser for T {
        fn pretty(&self) -> String {
            let mut s = serde_json::to_string_pretty(self).unwrap();
            s.push('\n');
            s
        }
    }
}

#[test]
fn an_act_message_without_the_optional_arguments_omits_their_keys() {
    let msg = ClientMsg::PerriQueueAct {
        request_id: "r".into(),
        op: PerriQueueVerb::Unhide,
        repo: "example-org/app".into(),
        number: 1,
        reason: None,
        deferred_to: None,
        until: None,
        resurface_on_new_head: None,
        until_head_changes: None,
    };
    let v = serde_json::to_value(&msg).unwrap();
    for key in [
        "reason",
        "deferred_to",
        "until",
        "resurface_on_new_head",
        "until_head_changes",
    ] {
        assert!(v.get(key).is_none(), "{key}");
    }
    assert_eq!(v["op"], "unhide");
}

#[test]
fn an_unknown_verb_decodes_to_unknown_rather_than_failing_the_frame() {
    let text =
        r#"{"type":"perri_queue_act","request_id":"r","op":"teleport","repo":"a/b","number":1}"#;
    match serde_json::from_str::<ClientMsg>(text).unwrap() {
        ClientMsg::PerriQueueAct { op, .. } => assert_eq!(op, PerriQueueVerb::Unknown),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_manual_state_words_are_snake_case_on_the_wire() {
    assert_eq!(
        serde_json::to_string(&ManualState::ShownByHand).unwrap(),
        "\"shown_by_hand\""
    );
    assert_eq!(
        serde_json::to_string(&QueueReason::ManualHold).unwrap(),
        "\"manual_hold\""
    );
    assert_eq!(
        serde_json::to_string(&QueueReason::ManualDefer).unwrap(),
        "\"manual_defer\""
    );
    assert_eq!(
        serde_json::to_string(&QueueReason::ManualIgnore).unwrap(),
        "\"manual_ignore\""
    );
    assert_eq!(
        serde_json::to_string(&QueueReason::ShownByHand).unwrap(),
        "\"shown_by_hand\""
    );
    assert_eq!(
        serde_json::from_str::<ManualState>("\"brand_new\"").unwrap(),
        ManualState::Unknown
    );
}
