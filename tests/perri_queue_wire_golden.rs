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
use nostromo::data::perri_curation::store::HiddenEntry;
use nostromo::data::perri_curation::{
    AlsoReviewed, DependabotFacts, Ecosystem, ImportNotice, ManualState, MyVerdict, QueueCounts,
    QueueCuration, QueueGroup, QueueReason, Resurface, SetBy, StoreMode, UpdateType,
};
use nostromo::data::perri_queue::{CiState, HiddenFacts, PrQueueItem, PrQueueSnapshot};
use nostromo::ipc::perri_state::build_perri_state;
use nostromo::ipc::protocol::{ClientMsg, PaneContentWire, PerriQueueVerb, PrListItem, ServerMsg};

const FRAME: &str = "frame-perri-state-curated.json";
const APPROVED_REPLIES_FRAME: &str = "frame-perri-state-curated-approved-replies.json";
const PANE_FRAME: &str = "frame-perri-pane-pr-list.json";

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
            mirror: Default::default(),
        }),
        unlisted: Vec::new(),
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
        QueueGroup::ApprovedReplies,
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

// ── Several Macs: the satellite's forwarded writes and the primary's states ──

fn hidden_write() -> ClientMsg {
    ClientMsg::PerriHiddenWrite {
        request_id: "h1".into(),
        op: PerriQueueVerb::Defer,
        repo: "example-org/app".into(),
        number: 102,
        reason: Some("waiting on the schema review".into()),
        deferred_to: Some("dave".into()),
        until: Some("2026-12-22".into()),
        resurface_on_new_head: Some(true),
        until_head_changes: None,
        actor: SetBy::operator("example-satellite"),
    }
}

fn hidden_history() -> ClientMsg {
    ClientMsg::PerriHiddenHistory {
        request_id: "h2".into(),
        repo: "example-org/app".into(),
        number: 102,
    }
}

fn hidden_entry(number: u64, state: ManualState, by: SetBy) -> HiddenEntry {
    HiddenEntry {
        repo: "example-org/app".into(),
        number,
        state,
        reason: "waiting on the schema review".into(),
        deferred_to: (state == ManualState::Deferred).then(|| "dave".to_owned()),
        set_by: by,
        set_at: "2026-12-15T08:00:00Z".parse().unwrap(),
        head_sha: format!("sha-{number}"),
        until: Some("2026-12-22T08:00:00Z".parse().unwrap()),
        resurface_on_new_head: true,
        target_version: None,
    }
}

fn hidden_sync() -> ServerMsg {
    ServerMsg::PerriHiddenSync {
        store_revision: 12,
        entries: vec![
            hidden_entry(102, ManualState::Deferred, SetBy::operator("test-mac")),
            hidden_entry(
                121,
                ManualState::Held,
                SetBy::perri("focus-7").via("example-satellite"),
            ),
        ],
    }
}

fn hidden_write_result() -> ServerMsg {
    ServerMsg::PerriHiddenWriteResult {
        request_id: "h1".into(),
        outcome: "ok".into(),
        revision: Some(9),
        group: Some(QueueGroup::Deferred),
    }
}

fn hidden_history_resp() -> ServerMsg {
    let entry = AuditEntry {
        ts: "2026-12-15T08:00:00Z".parse().unwrap(),
        repo: "example-org/app".into(),
        number: 102,
        event: AuditEvent::Set,
        state: Some(ManualState::Deferred),
        reason_code: Some("deferred".into()),
        reason: Some("waiting on the schema review".into()),
        deferred_to: Some("dave".into()),
        set_by: Some(SetBy::operator("test-mac").via("example-satellite")),
        head_sha: Some("sha-102".into()),
        resurface_on: vec![Resurface::NewHead, Resurface::Until],
        cause: None,
        count: None,
    };
    ServerMsg::PerriHiddenHistoryResp {
        request_id: "h2".into(),
        entries: vec![entry],
        outcome: "ok".into(),
    }
}

/// The curated frame of a personal satellite: the same rows, `store` replica.
fn replica_frame() -> ServerMsg {
    let mut snap = snapshot();
    snap.curation = snap.curation.map(|c| QueueCuration {
        store: StoreMode::Replica,
        ..c
    });
    build_perri_state("f-00000000", Some(&snap), None, None)
}

#[test]
fn the_several_macs_messages_match_their_committed_golden_files_byte_for_byte() {
    golden("frame-perri-hidden-write.json", &hidden_write());
    golden("frame-perri-hidden-history.json", &hidden_history());
    golden("frame-perri-hidden-sync.json", &hidden_sync());
    golden(
        "frame-perri-hidden-write-result.json",
        &hidden_write_result(),
    );
    golden(
        "frame-perri-hidden-history-resp.json",
        &hidden_history_resp(),
    );
    golden("frame-perri-state-curated-replica.json", &replica_frame());
}

#[test]
fn the_golden_several_macs_messages_decode_and_reencode_identically() {
    let read = |name: &str| std::fs::read_to_string(fixture_path(name)).unwrap();
    let again = |v: &dyn erased::Ser| v.pretty();

    let text = read("frame-perri-hidden-write.json");
    let msg: ClientMsg = serde_json::from_str(&text).unwrap();
    match &msg {
        ClientMsg::PerriHiddenWrite {
            op, number, actor, ..
        } => {
            assert_eq!((*op, *number), (PerriQueueVerb::Defer, 102));
            assert_eq!(*actor, SetBy::operator("example-satellite"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(again(&msg), text);

    let text = read("frame-perri-hidden-history.json");
    let msg: ClientMsg = serde_json::from_str(&text).unwrap();
    assert!(matches!(
        msg,
        ClientMsg::PerriHiddenHistory { number: 102, .. }
    ));
    assert_eq!(again(&msg), text);

    let text = read("frame-perri-hidden-sync.json");
    let msg: ServerMsg = serde_json::from_str(&text).unwrap();
    match &msg {
        ServerMsg::PerriHiddenSync {
            store_revision,
            entries,
        } => {
            assert_eq!(*store_revision, 12);
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].set_by.via, None);
            assert_eq!(entries[1].set_by.via.as_deref(), Some("example-satellite"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(again(&msg), text);

    let text = read("frame-perri-hidden-write-result.json");
    let msg: ServerMsg = serde_json::from_str(&text).unwrap();
    assert!(matches!(
        msg,
        ServerMsg::PerriHiddenWriteResult {
            revision: Some(9),
            group: Some(QueueGroup::Deferred),
            ..
        }
    ));
    assert_eq!(again(&msg), text);

    let text = read("frame-perri-hidden-history-resp.json");
    let msg: ServerMsg = serde_json::from_str(&text).unwrap();
    match &msg {
        ServerMsg::PerriHiddenHistoryResp {
            entries, outcome, ..
        } => {
            assert_eq!(outcome, "ok");
            assert_eq!(
                entries[0].set_by.as_ref().unwrap().via.as_deref(),
                Some("example-satellite")
            );
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(again(&msg), text);

    let text = read("frame-perri-state-curated-replica.json");
    let msg: ServerMsg = serde_json::from_str(&text).unwrap();
    match &msg {
        ServerMsg::PerriState { curation, .. } => {
            assert_eq!(curation.unwrap().store, StoreMode::Replica);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(again(&msg), text);
}

#[test]
fn a_write_result_refusal_carries_a_code_and_no_revision_or_group() {
    let msg = ServerMsg::PerriHiddenWriteResult {
        request_id: "h1".into(),
        outcome: "primary_unreachable".into(),
        revision: None,
        group: None,
    };
    let v = serde_json::to_value(&msg).unwrap();
    assert_eq!(v["outcome"], "primary_unreachable");
    assert!(v.get("revision").is_none() && v.get("group").is_none());
}

#[test]
fn an_older_history_answer_without_an_outcome_reads_as_ok() {
    let text = r#"{"type":"perri_hidden_history_resp","request_id":"h2","entries":[]}"#;
    match serde_json::from_str::<ServerMsg>(text).unwrap() {
        ServerMsg::PerriHiddenHistoryResp { outcome, .. } => assert_eq!(outcome, "ok"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_frame_from_a_home_mac_omits_the_store_word_and_the_others_carry_it() {
    // The default stays off the wire, so every frame an older Mac decodes is
    // unchanged; the committed curated golden carries no `store` key.
    let home = serde_json::to_value(snapshot().curation.unwrap()).unwrap();
    assert!(home.get("store").is_none(), "{home}");
    let committed = std::fs::read_to_string(fixture_path(FRAME)).unwrap();
    assert!(!committed.contains("\"store\""));

    for (mode, word) in [(StoreMode::Replica, "replica"), (StoreMode::Off, "off")] {
        let c = QueueCuration {
            store: mode,
            ..snapshot().curation.unwrap()
        };
        assert_eq!(serde_json::to_value(c).unwrap()["store"], word);
    }
    assert_eq!(
        serde_json::from_str::<StoreMode>("\"brand_new\"").unwrap(),
        StoreMode::Unknown,
        "a word this build does not know decodes, it does not fail the frame"
    );
}

#[test]
fn the_mirror_word_is_left_off_when_live_and_carried_when_stale_and_a_new_word_decodes() {
    use nostromo::data::perri_curation::MirrorState;
    let live = serde_json::to_value(snapshot().curation.unwrap()).unwrap();
    assert!(live.get("mirror").is_none(), "{live}");
    let committed = std::fs::read_to_string(fixture_path(FRAME)).unwrap();
    assert!(!committed.contains("\"mirror\""));

    let stale = QueueCuration {
        store: StoreMode::Replica,
        mirror: MirrorState::Stale,
        ..snapshot().curation.unwrap()
    };
    assert_eq!(serde_json::to_value(stale).unwrap()["mirror"], "stale");
    // A frame from before the word existed decodes as live.
    let old: QueueCuration = serde_json::from_str(r#"{"revision":1}"#).unwrap();
    assert_eq!(old.mirror, MirrorState::Live);
    assert_eq!(
        serde_json::from_str::<MirrorState>("\"half_asleep\"").unwrap(),
        MirrorState::Unknown
    );
}

#[test]
fn a_set_by_without_via_decodes_and_omits_the_key() {
    let old: SetBy = serde_json::from_str(r#"{"kind":"operator","label":"test-mac"}"#).unwrap();
    assert_eq!(old, SetBy::operator("test-mac"));
    let v = serde_json::to_value(&old).unwrap();
    assert!(v.get("via").is_none());
    let via = serde_json::to_value(SetBy::operator("test-mac").via("example-satellite")).unwrap();
    assert_eq!(via["via"], "example-satellite");
}

// ── the pane's `pr_list`: a hidden row carries its manual state ─────────────────

fn pane_item(number: u64, group: QueueGroup, state: Option<ManualState>) -> PrListItem {
    PrListItem {
        repo: "example-org/app".into(),
        number,
        title: format!("PR {number}"),
        author: "alice".into(),
        bucket: "needs_review".into(),
        ci_state: CiState::Success,
        url: format!("https://github.com/example-org/app/pull/{number}"),
        head_sha: format!("sha-{number}"),
        group: Some(group),
        chip: Some(QueueReason::ManualDefer),
        reason_code: (group != QueueGroup::NeedsYou).then_some(group),
        state,
        ..Default::default()
    }
}

fn pane_frame() -> ServerMsg {
    ServerMsg::PaneContent {
        tag: "perri".into(),
        pane_id: "queue".into(),
        content: PaneContentWire::PrList {
            items: vec![
                pane_item(101, QueueGroup::NeedsYou, None),
                pane_item(131, QueueGroup::Deferred, Some(ManualState::Deferred)),
                pane_item(125, QueueGroup::Held, Some(ManualState::Held)),
            ],
            curation: None,
        },
        freshness: None,
        address: None,
        author: None,
    }
}

#[test]
fn the_pane_pr_list_carries_the_manual_state_and_matches_its_golden() {
    let want = rendered(&pane_frame());
    let path = fixture_path(PANE_FRAME);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(&path, &want).unwrap();
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{PANE_FRAME} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test perri_queue_wire_golden")
    });
    assert_eq!(
        have, want,
        "{PANE_FRAME} no longer matches what the daemon serialises"
    );
    let msg: ServerMsg = serde_json::from_str(&have).unwrap();
    let ServerMsg::PaneContent {
        content: PaneContentWire::PrList { items, .. },
        ..
    } = &msg
    else {
        panic!("expected a pr_list pane, got {msg:?}");
    };
    assert_eq!(items[0].state, None, "a Needs you row has no manual state");
    assert_eq!(items[1].state, Some(ManualState::Deferred));
    assert_eq!(items[2].state, Some(ManualState::Held));
    assert!(
        !have.contains("\"state\": null"),
        "an absent state is omitted"
    );
}

#[test]
fn a_pane_row_from_an_older_daemon_without_state_decodes_to_none() {
    let old = r#"{"repo":"a/b","number":1,"title":"t","author":"x","bucket":"held","ci_state":"success"}"#;
    let item: PrListItem = serde_json::from_str(old).unwrap();
    assert_eq!(item.state, None);
    let newer = r#"{"repo":"a/b","number":1,"title":"t","author":"x","bucket":"held","ci_state":"success","state":"from_the_future"}"#;
    let item: PrListItem = serde_json::from_str(newer).unwrap();
    assert_eq!(item.state, Some(ManualState::Unknown));
}

// ── The approved_replies group ───────────────────────────────────────────────

/// A queue whose only hidden row is an approved PR the author only replied on.
fn approved_replies_snapshot() -> PrQueueSnapshot {
    let replied = PrQueueItem {
        my_last_verdict: Some(MyVerdict::Approved),
        my_last_reviewed_head: Some("sha-141".into()),
        author_responded: true,
        ..row(141, QueueGroup::ApprovedReplies, QueueReason::AuthorReplied)
    };
    PrQueueSnapshot {
        generated_at: Some("2026-12-15T09:00:00Z".parse().unwrap()),
        items: vec![row(101, QueueGroup::NeedsYou, QueueReason::ReviewRequested)],
        stale: false,
        error: None,
        review_rules: Default::default(),
        hidden: vec![replied],
        curation: Some(QueueCuration {
            revision: 8,
            counts: QueueCounts {
                needs_you: 1,
                approved_replies: 1,
                ..Default::default()
            },
            import_notice: None,
            store: Default::default(),
            mirror: Default::default(),
        }),
        unlisted: Vec::new(),
    }
}

#[test]
fn the_approved_replies_frame_matches_its_committed_golden_file_byte_for_byte() {
    let msg = build_perri_state("f-00000000", Some(&approved_replies_snapshot()), None, None);
    golden(APPROVED_REPLIES_FRAME, &msg);
}

#[test]
fn the_golden_approved_replies_frame_decodes_with_its_row_and_count_and_reencodes_identically() {
    let text = std::fs::read_to_string(fixture_path(APPROVED_REPLIES_FRAME)).unwrap();
    assert!(text.contains("\"group\": \"approved_replies\""), "{text}");
    assert!(text.contains("\"approved_replies\": 1"), "{text}");
    let msg: ServerMsg = serde_json::from_str(&text).unwrap();
    match &msg {
        ServerMsg::PerriState {
            queue,
            queue_hidden,
            curation,
            ..
        } => {
            assert_eq!(queue.len(), 1);
            assert_eq!(queue_hidden.len(), 1);
            assert_eq!(queue_hidden[0].group, Some(QueueGroup::ApprovedReplies));
            assert_eq!(queue_hidden[0].reason, Some(QueueReason::AuthorReplied));
            assert_eq!(queue_hidden[0].number, 141);
            let counts = curation.unwrap().counts;
            assert_eq!((counts.needs_you, counts.approved_replies), (1, 1));
        }
        other => panic!("expected perri_state, got {other:?}"),
    }
    assert_eq!(rendered(&msg), text);
}

#[test]
fn the_approved_replies_word_is_snake_case_and_a_neighbouring_new_word_is_unknown() {
    assert_eq!(
        serde_json::to_string(&QueueGroup::ApprovedReplies).unwrap(),
        "\"approved_replies\""
    );
    assert_eq!(
        serde_json::from_str::<QueueGroup>("\"approved_replies\"").unwrap(),
        QueueGroup::ApprovedReplies
    );
    // A build older than this group reads the word as unknown; a build newer
    // than this one decodes its own new words the same way.
    assert_eq!(
        serde_json::from_str::<QueueGroup>("\"approved_replies_later\"").unwrap(),
        QueueGroup::Unknown
    );
    let row = r#"{"repo":"a/b","number":1,"title":"t","author":"x","url":"u",
        "group":"approved_replies","reason":"author_replied"}"#;
    let item: PrQueueItem = serde_json::from_str(row).unwrap();
    assert_eq!(item.group, Some(QueueGroup::ApprovedReplies));
}

#[test]
fn counts_from_a_daemon_before_the_group_read_it_as_zero_and_the_count_round_trips() {
    let old: QueueCounts = serde_json::from_str(
        r#"{"needs_you":2,"bumps_ready":0,"awaiting_author":1,"held":0,"deferred":0,"ignored":0,"ci_not_ready":0}"#,
    )
    .unwrap();
    assert_eq!(old.approved_replies, 0);
    let counts = QueueCounts {
        approved_replies: 3,
        ..Default::default()
    };
    let back: QueueCounts = serde_json::from_str(&serde_json::to_string(&counts).unwrap()).unwrap();
    assert_eq!(back.approved_replies, 3);
}

#[test]
fn a_replica_frame_with_a_stale_mirror_carries_the_approved_replies_row_and_count() {
    use nostromo::data::perri_curation::MirrorState;
    let mut snap = approved_replies_snapshot();
    snap.curation = snap.curation.map(|c| QueueCuration {
        store: StoreMode::Replica,
        mirror: MirrorState::Stale,
        ..c
    });
    let msg = build_perri_state("f-00000000", Some(&snap), None, None);
    let text = rendered(&msg);
    let back: ServerMsg = serde_json::from_str(&text).unwrap();
    match &back {
        ServerMsg::PerriState {
            queue_hidden,
            curation,
            ..
        } => {
            let c = curation.unwrap();
            assert_eq!(
                (c.store, c.mirror),
                (StoreMode::Replica, MirrorState::Stale)
            );
            assert_eq!(c.counts.approved_replies, 1);
            assert_eq!(queue_hidden[0].group, Some(QueueGroup::ApprovedReplies));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(rendered(&back), text);
}
