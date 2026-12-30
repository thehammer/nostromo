//! Perri's review decisions on the local wire (`docs/perri-decisions.md`):
//!
//! * the frames as committed fixtures, built from the real serialiser
//!   (`tests/fixtures/perri_decisions/*`; the Mac decodes these in its Swift
//!   tests), with the contract written out here independently of the daemon;
//! * where the frames may go: local peers only, never a network peer, an uplink
//!   or the push engine; both verbs refused for every network peer;
//! * the operator-app verbs over a real daemon socket: the list (draft text
//!   included) to the verified Mac app, followed afterwards; an answer only from
//!   that app with its connection's nonce; nothing to anyone else.
//!
//! Regenerate the fixtures with
//! `UPDATE_GOLDEN=1 cargo test --test perri_decisions_wire`.

#![allow(dead_code)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, TimeZone, Utc};
use nostromo::data::perri_decisions::post::{mac, EngineConfig};
use nostromo::data::perri_decisions::store::NewDecision;
use nostromo::data::perri_decisions::{
    review_digest, Answer, AnswerResult, Answered, AnsweredBy, AnsweredByKind, AutoSkip,
    BatchLabel, Confidence, DecisionKind, DecisionPr, DecisionState, DecisionStore, Engine,
    FindingCounts, InlineComment, NotPosted, PerriDecision, PerriDecisionWire, PostOutcome,
    PostedReview, PrResult, Recommendation, ReviewDraft, ReviewEvent, Side, StaleReason,
};
use nostromo::data::perri_queue::CiState;
use nostromo::ipc::devices::SatelliteAdmin;
use nostromo::ipc::peer::{
    classify_server_msg, may_receive, outbound, redact_for_uplink_metadata, refuse_for_network,
    refused_for_network, satellite_allowed, PeerTrust, SensitiveTags, ServerClass,
};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, FEATURE_PERRI_DECISIONS};
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ═══ the fixtures ═════════════════════════════════════════════════════════════

/// The files this test commits.
const FILES: &[&str] = &[
    "server-perri-decisions.json",
    "client-perri-decision-answer.json",
    "server-perri-decision-answer-result.json",
    // Perri's run (job 2): built by `tests/perri_run_wire.rs`.
    "server-perri-run-state.json",
    "server-perri-run-start-result.json",
    "client-perri-run-start.json",
    // Perri's auto mode (job 7a): built by `tests/perri_auto_golden.rs`.
    "client-perri-auto.json",
    "server-perri-auto-state.json",
    "server-perri-auto-log-rows.json",
    "auto-skip-vocabulary.json",
];

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/perri_decisions")
}

fn updating() -> bool {
    std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1")
}

fn check<T: serde::Serialize>(name: &str, value: &T) {
    let mut want = serde_json::to_string_pretty(value).expect("serialise");
    want.push('\n');
    if updating() {
        std::fs::create_dir_all(dir()).unwrap();
        std::fs::write(dir().join(name), &want).unwrap_or_else(|e| panic!("write {name}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(dir().join(name)).unwrap_or_else(|e| {
        panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test perri_decisions_wire")
    });
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces. If the wire change is intended, \
         regenerate with UPDATE_GOLDEN=1 and check the Swift fixture tests still pass.\n\
         --- committed:\n{have}\n--- produced:\n{want}"
    );
}

const REPO: &str = "sample-org/sample-app";

/// A fixed 22-character id (base64url alphabet) for a stable fixture.
fn fid(stem: &str) -> String {
    let id = format!("{stem:0<22}");
    assert_eq!(id.len(), 22, "{stem}");
    id
}

fn at(hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, hour, 0, 0).unwrap()
}

fn pr(n: u64, head: char) -> DecisionPr {
    DecisionPr {
        repo: REPO.into(),
        number: n,
        head_sha: head.to_string().repeat(40),
        title: format!("Sample change {n}"),
        author: "sample-author".into(),
        changed_lines: Some(n % 97),
        ci: CiState::Success,
        protected: false,
    }
}

fn rc_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::RequestChanges,
        body: "Please handle the timeout.\n\nDetails inline.".into(),
        comments: vec![
            InlineComment {
                path: "app/Importer.php".into(),
                line: 42,
                side: Side::Right,
                body: "This loop never backs off.".into(),
            },
            InlineComment {
                path: "app/Legacy/Guard.php".into(),
                line: 7,
                side: Side::Left,
                body: "The guard removed here was load-bearing.".into(),
            },
        ],
    }
}

fn approve_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::Approve,
        body: "Looks good.".into(),
        comments: vec![],
    }
}

fn comment_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::Approve,
        body: "Two small notes, neither blocking.".into(),
        comments: vec![InlineComment {
            path: "app/Report.php".into(),
            line: 12,
            side: Side::Right,
            body: "nit: this name could be clearer.".into(),
        }],
    }
}

fn answered(kind: AnsweredByKind, name: &str, answer: Answer, grant: Option<&str>) -> Answered {
    Answered {
        by: AnsweredBy {
            kind,
            name: name.into(),
        },
        answer,
        at: at(10),
        grant_id: grant.map(str::to_owned),
    }
}

fn decision(
    stem: &str,
    prs: Vec<DecisionPr>,
    recommendation: Recommendation,
    draft: Option<ReviewDraft>,
    state: DecisionState,
) -> PerriDecision {
    let batch = prs.len() > 1;
    PerriDecision {
        id: fid(stem),
        // "n-" and at most 20 characters of the stem: still 22 once padded.
        nonce: fid(&format!("n-{}", &stem[..stem.len().min(20)])),
        offered_at_ms: at(9).timestamp_millis(),
        created_at: at(9),
        run_id: None,
        kind: if batch {
            DecisionKind::Batch
        } else {
            DecisionKind::Single
        },
        prs,
        recommendation,
        confidence: Confidence::High,
        checks_incomplete: false,
        denied_commands: 0,
        draft_secret: false,
        auto_skip: None,
        counts: FindingCounts::default(),
        reasoning: "Sample reasoning.".into(),
        reasoning_redacted: false,
        draft,
        batch_label: batch.then_some(BatchLabel::DependencyBumps),
        state,
        stale_reason: None,
        answered: None,
        outcome: None,
        ended_at: None,
    }
}

fn approval_digest() -> String {
    review_digest(&PostedReview {
        event: ReviewEvent::Approve,
        body: "Looks good.".into(),
        comments: vec![],
    })
}

/// One decision per state, both kinds, a protected PR, an auto-posted one and
/// an open one auto mode skipped; with the answers each offers, written out
/// here from the mapping table (not asked of the daemon).
fn records() -> Vec<(PerriDecision, Value)> {
    let mut open = decision(
        "open-single",
        vec![pr(6463, 'a')],
        Recommendation::RequestChanges,
        Some(rc_draft()),
        DecisionState::Open,
    );
    open.confidence = Confidence::Medium;
    open.counts = FindingCounts {
        blocking: 2,
        minor: 1,
        nit: 0,
    };
    open.reasoning = "The retry loop never backs off.".into();

    let mut posting = decision(
        "posting",
        vec![pr(6464, 'b')],
        Recommendation::Approve,
        Some(approve_draft()),
        DecisionState::Posting,
    );
    posting.answered = Some(answered(
        AnsweredByKind::Mac,
        "sample-mac",
        Answer::Approve,
        None,
    ));

    let mut posted = decision(
        "posted-device",
        vec![pr(6465, 'c')],
        Recommendation::Approve,
        Some(approve_draft()),
        DecisionState::Posted,
    );
    posted.answered = Some(answered(
        AnsweredByKind::Device,
        "Sample iPhone",
        Answer::Approve,
        None,
    ));
    posted.outcome = Some(PostOutcome {
        reason: None,
        review_ids: vec![101],
        posted_digests: vec![approval_digest()],
        per_pr: vec![],
    });
    posted.ended_at = Some(at(11));

    let mut not_posted = decision(
        "not-posted",
        vec![pr(6466, 'd')],
        Recommendation::RequestChanges,
        Some(rc_draft()),
        DecisionState::NotPosted,
    );
    not_posted.answered = Some(answered(
        AnsweredByKind::Mac,
        "sample-mac",
        Answer::RequestChanges,
        None,
    ));
    not_posted.outcome = Some(PostOutcome {
        reason: Some(NotPosted::HeadMoved),
        ..PostOutcome::default()
    });
    not_posted.ended_at = Some(at(11));

    let left = decision(
        "left-discuss",
        vec![pr(6467, 'e')],
        Recommendation::Discuss,
        None,
        DecisionState::Left,
    );

    let left_rc = decision(
        "left-request-changes",
        vec![pr(6472, '9')],
        Recommendation::RequestChanges,
        Some(rc_draft()),
        DecisionState::Left,
    );

    let mut stale = decision(
        "stale-comment",
        vec![pr(6468, 'f')],
        Recommendation::Comment,
        Some(comment_draft()),
        DecisionState::Stale,
    );
    stale.stale_reason = Some(StaleReason::LeftQueue);
    stale.ended_at = Some(at(11));

    let mut on_github = decision(
        "on-github",
        vec![pr(6469, '1')],
        Recommendation::Approve,
        Some(approve_draft()),
        DecisionState::AnsweredOnGithub,
    );
    on_github.answered = Some(answered(
        AnsweredByKind::Github,
        "sample-mac",
        Answer::Approve,
        None,
    ));
    on_github.ended_at = Some(at(11));

    let mut protected = pr(7002, '3');
    protected.repo = "sample-org/sample-portal".into();
    protected.protected = true;
    let batch_open = decision(
        "batch-open",
        vec![pr(7001, '2'), protected, pr(7003, '4')],
        Recommendation::Approve,
        None,
        DecisionState::Open,
    );

    let mut auto_posted = decision(
        "auto-posted",
        vec![pr(6470, '5')],
        Recommendation::Approve,
        Some(approve_draft()),
        DecisionState::Posted,
    );
    auto_posted.answered = Some(answered(
        AnsweredByKind::Auto,
        "sample-mac",
        Answer::Approve,
        Some("grant-0001"),
    ));
    auto_posted.outcome = Some(PostOutcome {
        reason: None,
        review_ids: vec![202],
        posted_digests: vec![approval_digest()],
        per_pr: vec![],
    });
    auto_posted.ended_at = Some(at(11));

    let mut auto_skipped = decision(
        "open-auto-skip",
        vec![pr(6471, '6')],
        Recommendation::Comment,
        Some(comment_draft()),
        DecisionState::Open,
    );
    auto_skipped.confidence = Confidence::Low;
    auto_skipped.auto_skip = Some(AutoSkip::LowConfidence);
    auto_skipped.checks_incomplete = true;
    auto_skipped.denied_commands = 2;
    auto_skipped.draft_secret = true;
    auto_skipped.reasoning_redacted = true;
    auto_skipped.reasoning = "A credential-shaped string was [redacted].".into();

    let mut batch_partial = decision(
        "batch-partial",
        vec![pr(7004, '7'), pr(7005, '8')],
        Recommendation::Approve,
        None,
        DecisionState::NotPosted,
    );
    batch_partial.batch_label = Some(BatchLabel::TrivialChanges);
    batch_partial.answered = Some(answered(
        AnsweredByKind::Mac,
        "sample-mac",
        Answer::Approve,
        None,
    ));
    batch_partial.outcome = Some(PostOutcome {
        reason: Some(NotPosted::HeadMoved),
        review_ids: vec![303],
        posted_digests: vec![review_digest(&PostedReview::bare_approval())],
        per_pr: vec![(7004, PrResult::Posted), (7005, PrResult::HeadMoved)],
    });
    batch_partial.ended_at = Some(at(11));

    vec![
        (open, json!(["request_changes", "approve", "leave"])),
        (posting, json!([])),
        (posted, json!([])),
        (not_posted, json!([])),
        // Discuss offers only Leave; a left decision offers no Leave.
        (left, json!([])),
        (left_rc, json!(["request_changes", "approve"])),
        (stale, json!([])),
        (on_github, json!([])),
        (batch_open, json!(["approve", "leave"])),
        (auto_posted, json!([])),
        (auto_skipped, json!(["approve", "leave"])),
        (batch_partial, json!([])),
    ]
}

fn wires() -> Vec<PerriDecisionWire> {
    records()
        .iter()
        .map(|(d, _)| PerriDecisionWire::from(d))
        .collect()
}

fn round_trips_server(v: &Value) {
    let back: ServerMsg = serde_json::from_value(v.clone()).expect("decodes");
    assert_eq!(&serde_json::to_value(&back).unwrap(), v);
}

fn round_trips_client(v: &Value) {
    let back: ClientMsg = serde_json::from_value(v.clone()).expect("decodes");
    assert_eq!(&serde_json::to_value(&back).unwrap(), v);
}

#[test]
fn a_decision_on_the_wire_is_the_record_without_its_nonce_with_the_answers_it_offers() {
    for (record, answers) in records() {
        let wire = serde_json::to_value(PerriDecisionWire::from(&record)).unwrap();
        let mut want = serde_json::to_value(&record).unwrap();
        let obj = want.as_object_mut().unwrap();
        assert!(obj.remove("nonce").is_some(), "the record has a nonce");
        obj.insert("answers".into(), answers);
        assert_eq!(wire, want, "{}", record.id);
        assert!(
            !wire.to_string().contains(&record.nonce),
            "{}: the nonce's value is on the wire",
            record.id
        );
    }
}

#[test]
fn the_decisions_frame_is_committed() {
    let wires = wires();
    // Every state is in the fixture.
    for state in DecisionState::ALL {
        assert!(
            wires.iter().any(|w| w.state == *state),
            "no decision is {state:?}"
        );
    }
    let frames = json!({
        "reply": ServerMsg::PerriDecisions {
            request_id: Some("req-1".into()),
            decisions: wires.clone(),
        },
        "pushed": ServerMsg::PerriDecisions {
            request_id: None,
            decisions: vec![wires[0].clone()],
        },
        "empty": ServerMsg::PerriDecisions {
            request_id: Some("req-2".into()),
            decisions: vec![],
        },
    });
    check("server-perri-decisions.json", &frames);

    // The contract, written out here.
    let reply = &frames["reply"];
    assert_eq!(reply["type"], "perri_decisions");
    assert_eq!(reply["request_id"], "req-1");
    assert!(
        frames["pushed"].get("request_id").is_none(),
        "absent, not null, when pushed"
    );
    assert_eq!(frames["empty"]["decisions"], json!([]));
    let by_id = |stem: &str| -> Value {
        reply["decisions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == fid(stem))
            .unwrap_or_else(|| panic!("{stem}"))
            .clone()
    };
    for d in reply["decisions"].as_array().unwrap() {
        assert!(d.get("nonce").is_none(), "a nonce on the wire: {d}");
        assert!(d["answers"].is_array(), "no answers: {d}");
    }
    let open = by_id("open-single");
    assert_eq!(open["kind"], "single");
    assert_eq!(open["state"], "open");
    assert_eq!(open["recommendation"], "request_changes");
    assert_eq!(open["confidence"], "medium");
    assert_eq!(open["draft"]["event"], "request_changes");
    assert_eq!(open["draft"]["comments"][1]["side"], "left");
    assert_eq!(open["prs"][0]["ci"], "success");
    assert_eq!(open["counts"], json!({"blocking": 2, "minor": 1, "nit": 0}));
    for absent in [
        "answered",
        "outcome",
        "ended_at",
        "stale_reason",
        "auto_skip",
        "batch_label",
        "run_id",
    ] {
        assert!(
            open.get(absent).is_none(),
            "an open decision has {absent}: {open}"
        );
    }
    let batch = by_id("batch-open");
    assert_eq!(batch["kind"], "batch");
    assert_eq!(batch["batch_label"], "dependency_bumps");
    assert!(batch.get("draft").is_none());
    assert_eq!(batch["prs"].as_array().unwrap().len(), 3);
    assert_eq!(batch["prs"][1]["protected"], true);
    let auto = by_id("auto-posted");
    assert_eq!(auto["state"], "posted");
    assert_eq!(auto["answered"]["by"]["kind"], "auto");
    assert_eq!(auto["answered"]["grant_id"], "grant-0001");
    assert_eq!(
        auto["outcome"]["posted_digests"].as_array().unwrap().len(),
        1
    );
    let skipped = by_id("open-auto-skip");
    assert_eq!(skipped["auto_skip"], "low_confidence");
    assert_eq!(skipped["draft_secret"], true);
    assert_eq!(skipped["reasoning_redacted"], true);
    let partial = by_id("batch-partial");
    assert_eq!(partial["outcome"]["reason"], "head_moved");
    assert_eq!(
        partial["outcome"]["per_pr"],
        json!([[7004, "posted"], [7005, "head_moved"]])
    );
    let stale = by_id("stale-comment");
    assert_eq!(stale["stale_reason"], "left_queue");
    let device = by_id("posted-device");
    assert_eq!(
        device["answered"]["by"],
        json!({"kind": "device", "name": "Sample iPhone"})
    );
    assert!(device["answered"].get("grant_id").is_none());

    for name in ["reply", "pushed", "empty"] {
        round_trips_server(&frames[name]);
    }
}

#[test]
fn the_verbs_are_committed() {
    let frames = json!({
        "get": ClientMsg::PerriDecisionsGet { request_id: "req-1".into() },
        "answer": ClientMsg::PerriDecisionAnswer {
            request_id: "req-2".into(),
            decision_id: fid("open-single"),
            answer: Answer::Approve,
            operator_nonce: Some("nonce-1".into()),
        },
        "answer_request_changes": ClientMsg::PerriDecisionAnswer {
            request_id: "req-3".into(),
            decision_id: fid("open-single"),
            answer: Answer::RequestChanges,
            operator_nonce: Some("nonce-1".into()),
        },
        "answer_leave_without_nonce": ClientMsg::PerriDecisionAnswer {
            request_id: "req-4".into(),
            decision_id: fid("open-single"),
            answer: Answer::Leave,
            operator_nonce: None,
        },
    });
    check("client-perri-decision-answer.json", &frames);

    assert_eq!(
        frames["get"],
        json!({"type": "perri_decisions_get", "request_id": "req-1"})
    );
    assert_eq!(
        frames["answer"],
        json!({
            "type": "perri_decision_answer", "request_id": "req-2",
            "decision_id": fid("open-single"), "answer": "approve",
            "operator_nonce": "nonce-1"
        })
    );
    assert_eq!(
        frames["answer_request_changes"]["answer"],
        "request_changes"
    );
    assert_eq!(frames["answer_leave_without_nonce"]["answer"], "leave");
    assert!(frames["answer_leave_without_nonce"]
        .get("operator_nonce")
        .is_none());
    for name in [
        "get",
        "answer",
        "answer_request_changes",
        "answer_leave_without_nonce",
    ] {
        round_trips_client(&frames[name]);
    }

    // An answer a newer app sends decodes as unknown (and is then not offered).
    let future: ClientMsg = serde_json::from_value(json!({
        "type": "perri_decision_answer", "request_id": "r",
        "decision_id": fid("open-single"), "answer": "maybe_later"
    }))
    .unwrap();
    assert!(matches!(
        future,
        ClientMsg::PerriDecisionAnswer {
            answer: Answer::Unknown,
            operator_nonce: None,
            ..
        }
    ));
}

#[test]
fn every_answer_result_is_committed() {
    let result = |r: AnswerResult| ServerMsg::PerriDecisionAnswerResult {
        request_id: "req-5".into(),
        decision_id: fid("open-single"),
        result: r,
    };
    let frames = json!({
        "accepted": result(AnswerResult::Accepted),
        "answered_elsewhere_by_the_mac": result(AnswerResult::AnsweredElsewhere {
            by: AnsweredBy { kind: AnsweredByKind::Mac, name: "sample-mac".into() },
            answer: Answer::Approve,
        }),
        "answered_elsewhere_by_a_device": result(AnswerResult::AnsweredElsewhere {
            by: AnsweredBy { kind: AnsweredByKind::Device, name: "Sample iPhone".into() },
            answer: Answer::RequestChanges,
        }),
        "answered_elsewhere_by_auto": result(AnswerResult::AnsweredElsewhere {
            by: AnsweredBy { kind: AnsweredByKind::Auto, name: "sample-mac".into() },
            answer: Answer::Approve,
        }),
        "not_offered": result(AnswerResult::NotOffered),
        "stale": result(AnswerResult::Stale),
        "not_open": result(AnswerResult::NotOpen),
        "not_operator_app": result(AnswerResult::NotOperatorApp),
        "save_failed": result(AnswerResult::SaveFailed),
    });
    check("server-perri-decision-answer-result.json", &frames);

    let accepted = &frames["accepted"];
    assert_eq!(accepted["type"], "perri_decision_answer_result");
    assert_eq!(accepted["request_id"], "req-5");
    assert_eq!(accepted["decision_id"], fid("open-single"));
    assert_eq!(accepted["result"], json!({"code": "accepted"}));
    assert_eq!(
        frames["answered_elsewhere_by_the_mac"]["result"],
        json!({"code": "answered_elsewhere", "by": {"kind": "mac", "name": "sample-mac"}, "answer": "approve"})
    );
    assert_eq!(
        frames["answered_elsewhere_by_a_device"]["result"],
        json!({"code": "answered_elsewhere", "by": {"kind": "device", "name": "Sample iPhone"}, "answer": "request_changes"})
    );
    for code in [
        "not_offered",
        "stale",
        "not_open",
        "not_operator_app",
        "save_failed",
    ] {
        assert_eq!(frames[code]["result"], json!({"code": code}), "{code}");
    }
    for frame in frames.as_object().unwrap().values() {
        round_trips_server(frame);
    }

    // A code a newer daemon adds decodes as unknown.
    let future: AnswerResult = serde_json::from_value(json!({"code": "from_the_future"})).unwrap();
    assert_eq!(future, AnswerResult::Unknown);
}

#[test]
fn the_files_listed_are_the_files_committed_here() {
    if updating() {
        return;
    }
    let mut have: Vec<String> = std::fs::read_dir(dir())
        .unwrap_or_else(|e| {
            panic!(
                "{} is missing ({e}); run with UPDATE_GOLDEN=1",
                dir().display()
            )
        })
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    for name in FILES {
        assert!(have.iter().any(|h| h == name), "{name} is not committed");
    }
    have.retain(|h| FILES.contains(&h.as_str()));
    assert_eq!(have.len(), FILES.len());
    let all = std::fs::read_dir(dir()).unwrap().count();
    assert_eq!(
        all,
        FILES.len(),
        "a file in the directory is not listed here"
    );
}

#[test]
fn no_fixture_holds_a_credential() {
    if updating() {
        return;
    }
    for name in FILES {
        let text = std::fs::read_to_string(dir().join(name)).unwrap();
        for shape in ["ghp_", "github_pat_", "AKIA", "sk-", "BEGIN ", "Bearer "] {
            assert!(!text.contains(shape), "{name} holds {shape}");
        }
        let _: Value = serde_json::from_str(&text).unwrap();
    }
}

// ═══ where the frames may go ══════════════════════════════════════════════════

fn server_frames() -> Vec<ServerMsg> {
    let open = PerriDecisionWire::from(&records()[0].0);
    vec![
        ServerMsg::PerriDecisions {
            request_id: Some("req-1".into()),
            decisions: vec![open.clone()],
        },
        ServerMsg::PerriDecisions {
            request_id: None,
            decisions: vec![open],
        },
        ServerMsg::PerriDecisionAnswerResult {
            request_id: "req-2".into(),
            decision_id: fid("open-single"),
            result: AnswerResult::Accepted,
        },
        ServerMsg::PerriDecisionAnswerResult {
            request_id: "req-3".into(),
            decision_id: fid("open-single"),
            result: AnswerResult::AnsweredElsewhere {
                by: mac("sample-mac"),
                answer: Answer::Approve,
            },
        },
    ]
}

fn client_verbs() -> Vec<ClientMsg> {
    vec![
        ClientMsg::PerriDecisionsGet {
            request_id: "r".into(),
        },
        ClientMsg::PerriDecisionAnswer {
            request_id: "r".into(),
            decision_id: fid("open-single"),
            answer: Answer::Approve,
            operator_nonce: Some("guess".into()),
        },
        ClientMsg::PerriDecisionAnswer {
            request_id: "r".into(),
            decision_id: fid("open-single"),
            answer: Answer::Leave,
            operator_nonce: None,
        },
    ]
}

fn network_trusts() -> Vec<PeerTrust> {
    vec![
        PeerTrust::Tcp,
        PeerTrust::Paired,
        PeerTrust::Routed,
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Full,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::RevokeOnly,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::ReadOnly,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Off,
        },
    ]
}

#[test]
fn both_server_frames_are_local_only_and_no_network_peer_may_receive_them() {
    let tags = SensitiveTags::default();
    for frame in server_frames() {
        assert_eq!(
            classify_server_msg(&frame),
            ServerClass::LocalOnly,
            "{frame:?}"
        );
        for trust in network_trusts() {
            assert!(
                trust.is_network(),
                "precondition: {trust:?} is a network peer"
            );
            assert!(
                !may_receive(trust, &frame, &tags),
                "{trust:?} may receive {frame:?}"
            );
            assert!(
                outbound(trust, frame.clone(), &tags).is_none(),
                "{trust:?} is sent {frame:?}"
            );
        }
        // Control: the operator app may.
        assert!(may_receive(PeerTrust::OperatorApp, &frame, &tags));
    }
}

#[test]
fn neither_server_frame_rides_a_satellites_uplink() {
    let tags = SensitiveTags::default();
    for frame in server_frames() {
        assert!(
            redact_for_uplink_metadata(frame.clone(), &[7u8; 32], &tags).is_none(),
            "{frame:?} would be uplinked"
        );
    }
}

#[test]
fn both_verbs_are_refused_for_every_network_peer() {
    let tags = SensitiveTags::default();
    for verb in client_verbs() {
        assert!(refused_for_network(&verb), "{verb:?}");
        assert!(refuse_for_network(&verb, &tags), "{verb:?}");
        assert!(!satellite_allowed(&verb), "a satellite may send {verb:?}");
    }
}

#[test]
fn the_push_engine_maps_neither_frame_and_handles_neither_verb() {
    use nostromo::push::{Dispatched, PushEngine};
    let dir = tempfile::tempdir().unwrap();
    let cfg = nostromo::config::PushConfig {
        state_dir: Some(dir.path().join("push")),
        ..Default::default()
    };
    let engine = PushEngine::with_sender(
        Arc::new(move || cfg.clone()),
        "local".into(),
        None,
        Arc::new(nostromo::push::transport::RecordingTransport::new()),
        nostromo::push::SenderInfo::default(),
    )
    .expect("engine");
    for frame in server_frames() {
        assert!(
            !engine.ingest(frame.clone(), Utc::now()),
            "{frame:?} was ingested"
        );
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    for verb in client_verbs() {
        assert_eq!(
            engine.dispatch(&verb, PeerTrust::Paired, Some("d1"), &tx),
            Dispatched::NotHandled,
            "{verb:?}"
        );
    }
    assert!(
        rx.try_recv().is_err(),
        "the push engine answered a decisions verb"
    );
}

// ═══ the operator-app verbs over a real daemon socket ═════════════════════════

/// The store's host name: `by.name` of a Mac answer.
const HOST: &str = "kobe";

struct World {
    rig: Rig,
    engine: Arc<Engine>,
}

impl World {
    fn store(&self) -> &Arc<DecisionStore> {
        self.engine.store()
    }

    fn state(&self, id: &str) -> DecisionState {
        self.store().get(id).expect("recorded").state
    }

    /// Record a decision as a proposal would; its id.
    fn seed(
        &self,
        n: u64,
        recommendation: Recommendation,
        draft: Option<ReviewDraft>,
        reasoning: &str,
    ) -> String {
        self.store()
            .propose(NewDecision {
                run_id: None,
                kind: DecisionKind::Single,
                prs: vec![DecisionPr {
                    repo: REPO.into(),
                    number: n,
                    head_sha: "a".repeat(40),
                    title: format!("Change {n}"),
                    author: "dev-author".into(),
                    changed_lines: Some(10),
                    ci: CiState::Success,
                    protected: false,
                }],
                recommendation,
                confidence: Confidence::High,
                checks_incomplete: false,
                denied_commands: 0,
                draft_secret: false,
                counts: FindingCounts::default(),
                reasoning: reasoning.into(),
                reasoning_redacted: false,
                draft,
                batch_label: None,
            })
            .expect("seeded")
            .id
    }

    async fn app(&self) -> Conn {
        let app = self.rig.unix(vec![], true).await;
        assert!(
            app.operator_nonce().is_some(),
            "precondition: verified as the app"
        );
        app
    }

    async fn plain(&self) -> Conn {
        let plain = self.rig.unix(vec![], false).await;
        assert!(
            plain.operator_nonce().is_none(),
            "precondition: not the app"
        );
        plain
    }

    async fn tcp(&self) -> Conn {
        let mut c = self.rig.tcp_raw().await;
        // The app's claim never lifts a network peer.
        c.handshake(&[], vec![], true).await;
        c
    }

    async fn device(&self) -> Conn {
        let minted = self.rig.mint_device("Sample iPhone");
        self.rig.device(&minted.token, &[], vec![]).await
    }
}

/// A daemon whose decisions engine posts to `api_base` with `token` (none: no
/// request can be made at all).
async fn world_with(api_base: String, token: Option<&'static str>) -> World {
    let rig = Rig::new().await;
    let store = Arc::new(DecisionStore::in_memory(HOST));
    let token: Option<String> = token.map(String::from);
    let engine = Engine::new(
        store,
        EngineConfig::new(api_base, Arc::new(move || token.clone()), None),
    );
    rig.session_mgr
        .lock()
        .unwrap()
        .configure_perri_decisions(Arc::clone(&engine));
    World { rig, engine }
}

async fn world() -> World {
    world_with("http://127.0.0.1:9".into(), None).await
}

fn draft_with(body: &str, comment_path: &str, comment_body: &str) -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::RequestChanges,
        body: body.into(),
        comments: vec![InlineComment {
            path: comment_path.into(),
            line: 3,
            side: Side::Right,
            body: comment_body.into(),
        }],
    }
}

fn approve_with(body: &str) -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::Approve,
        body: body.into(),
        comments: vec![],
    }
}

/// `perri_decisions_get`: the reply with this request's id.
async fn get(conn: &mut Conn) -> Vec<PerriDecisionWire> {
    let rid = request_id();
    conn.send(&ClientMsg::PerriDecisionsGet {
        request_id: rid.clone(),
    })
    .await;
    let reply = conn
        .next_matching("the decisions list", move |m| {
            matches!(m, ServerMsg::PerriDecisions { request_id: Some(r), .. } if *r == rid)
        })
        .await;
    match reply {
        ServerMsg::PerriDecisions { decisions, .. } => decisions,
        _ => unreachable!(),
    }
}

/// `perri_decision_answer`: the decision id and result of the reply.
async fn answer(
    conn: &mut Conn,
    id: &str,
    answer: Answer,
    nonce: Option<String>,
) -> (String, AnswerResult) {
    let rid = request_id();
    conn.send(&ClientMsg::PerriDecisionAnswer {
        request_id: rid.clone(),
        decision_id: id.into(),
        answer,
        operator_nonce: nonce,
    })
    .await;
    let reply = conn
        .next_matching("the answer's result", move |m| {
            matches!(m, ServerMsg::PerriDecisionAnswerResult { request_id: r, .. } if *r == rid)
        })
        .await;
    match reply {
        ServerMsg::PerriDecisionAnswerResult {
            decision_id,
            result,
            ..
        } => (decision_id, result),
        _ => unreachable!(),
    }
}

fn is_decisions_frame(m: &ServerMsg) -> bool {
    matches!(
        m,
        ServerMsg::PerriDecisions { .. } | ServerMsg::PerriDecisionAnswerResult { .. }
    )
}

fn is_refusal(m: &ServerMsg) -> bool {
    matches!(m, ServerMsg::Error { message } if message.contains("requires_secure_connection"))
}

#[tokio::test]
async fn the_welcome_names_perri_decisions_to_local_peers_when_the_engine_runs_and_never_to_a_network_peer(
) {
    // Not wired: not named.
    let bare = Rig::new().await;
    let app = bare.unix(vec![], true).await;
    assert!(
        !app.features().iter().any(|f| f == FEATURE_PERRI_DECISIONS),
        "named without an engine: {:?}",
        app.features()
    );
    drop(app);
    drop(bare);

    let w = world().await;
    let app = w.app().await;
    assert!(
        app.features().iter().any(|f| f == FEATURE_PERRI_DECISIONS),
        "the operator app: {:?}",
        app.features()
    );
    let plain = w.plain().await;
    assert!(
        plain
            .features()
            .iter()
            .any(|f| f == FEATURE_PERRI_DECISIONS),
        "a local peer: {:?}",
        plain.features()
    );
    let tcp = w.tcp().await;
    assert!(
        !tcp.features().iter().any(|f| f == FEATURE_PERRI_DECISIONS),
        "a TCP peer: {:?}",
        tcp.features()
    );
    let device = w.device().await;
    assert!(
        !device
            .features()
            .iter()
            .any(|f| f == FEATURE_PERRI_DECISIONS),
        "a paired device: {:?}",
        device.features()
    );
}

#[tokio::test]
async fn the_operator_app_is_sent_the_whole_list_with_the_draft_text_and_then_every_change() {
    let w = world().await;
    let body = "wire-body-marker-6a1f: please add a backoff.";
    let cpath = "src/wire-path-marker-0b3c/Importer.php";
    let cbody = "wire-comment-marker-e47d: this spins.";
    let reasoning = "wire-reason-marker-19c2.";
    let id = w.seed(
        6463,
        Recommendation::RequestChanges,
        Some(draft_with(body, cpath, cbody)),
        reasoning,
    );
    let nonce_value = w.store().get(&id).unwrap().nonce;

    let mut app = w.app().await;
    let list = get(&mut app).await;
    assert_eq!(list.len(), 1, "{list:?}");
    let d = &list[0];
    assert_eq!(d.id, id);
    assert_eq!(d.state, DecisionState::Open);
    assert_eq!(
        d.answers,
        vec![Answer::RequestChanges, Answer::Approve, Answer::Leave]
    );
    assert_eq!(d.reasoning, reasoning);
    let draft = d.draft.as_ref().expect("the draft's full text");
    assert_eq!(draft.body, body);
    assert_eq!(draft.comments[0].path, cpath);
    assert_eq!(draft.comments[0].body, cbody);
    assert_eq!(d.prs[0].title, "Change 6463");
    assert!(
        !app.raw.iter().any(|r| r.contains(&nonce_value)),
        "the decision's nonce reached the app"
    );

    // Others on the same daemon: a plain local process, a TCP peer, a device.
    let mut plain = w.plain().await;
    assert!(get(&mut plain).await.is_empty());
    let mut tcp = w.tcp().await;
    let mut device = w.device().await;

    // A change reaches the app unasked.
    w.store().stale(&id, StaleReason::HeadMoved).unwrap();
    let pushed = app
        .next_matching("the changed list", |m| {
            matches!(
                m,
                ServerMsg::PerriDecisions {
                    request_id: None,
                    ..
                }
            )
        })
        .await;
    let ServerMsg::PerriDecisions { decisions, .. } = pushed else {
        unreachable!()
    };
    assert_eq!(decisions.len(), 1);
    assert_eq!(decisions[0].id, id);
    assert_eq!(decisions[0].state, DecisionState::Stale);
    assert_eq!(decisions[0].stale_reason, Some(StaleReason::HeadMoved));
    assert!(decisions[0].answers.is_empty());

    // And no one else.
    for (who, conn) in [
        ("plain", &mut plain),
        ("tcp", &mut tcp),
        ("device", &mut device),
    ] {
        conn.sync().await;
        assert!(
            !conn.inbox.iter().any(is_decisions_frame),
            "{who} was sent a decisions frame: {:?}",
            conn.inbox
        );
        for mark in [body, cpath, cbody, reasoning] {
            assert!(
                !conn.raw.iter().any(|r| r.contains(mark)),
                "{who} saw {mark}"
            );
        }
    }
    let logs = captured_logs();
    for mark in [body, cpath, cbody, reasoning, "Change 6463"] {
        assert!(!logs.contains(mark), "the daemon logged {mark}");
    }
}

#[tokio::test]
async fn a_plain_local_process_asking_for_the_list_is_sent_an_empty_one() {
    let w = world().await;
    let body = "wire-body-marker-plain-77e0";
    w.seed(
        6463,
        Recommendation::Approve,
        Some(approve_with(body)),
        "fine",
    );
    w.seed(6464, Recommendation::Discuss, None, "talk");

    let mut plain = w.plain().await;
    let list = get(&mut plain).await;
    assert!(
        list.is_empty(),
        "a plain local process was sent decisions: {list:?}"
    );
    assert!(!plain.raw.iter().any(|r| r.contains(body)));

    // Control: the app is sent both.
    let mut app = w.app().await;
    assert_eq!(get(&mut app).await.len(), 2);
}

#[tokio::test]
async fn an_answer_is_taken_only_from_the_operator_app_with_its_own_nonce() {
    let w = world().await;
    let id = w.seed(
        6463,
        Recommendation::RequestChanges,
        Some(draft_with("Please fix.", "app/X.php", "here")),
        "r",
    );
    let mut app = w.app().await;
    let nonce = app.operator_nonce().unwrap();
    let other_app = w.app().await;
    let others_nonce = other_app.operator_nonce().unwrap();
    assert_ne!(nonce, others_nonce, "precondition: a nonce per connection");

    // A plain local process, even holding the app's nonce.
    let mut plain = w.plain().await;
    assert_eq!(
        answer(&mut plain, &id, Answer::Leave, Some(nonce.clone())).await,
        (id.clone(), AnswerResult::NotOperatorApp)
    );
    // The app without a nonce, with a made-up one, with another connection's.
    for (what, n) in [
        ("no nonce", None),
        (
            "a made-up nonce",
            Some("a-nonce-that-is-not-its-own".to_string()),
        ),
        ("another connection's nonce", Some(others_nonce)),
    ] {
        assert_eq!(
            answer(&mut app, &id, Answer::Leave, n).await,
            (id.clone(), AnswerResult::NotOperatorApp),
            "{what}"
        );
    }
    assert_eq!(w.state(&id), DecisionState::Open, "nothing changed");

    // The app with its nonce.
    assert_eq!(
        answer(&mut app, &id, Answer::Leave, Some(nonce)).await,
        (id.clone(), AnswerResult::Accepted)
    );
    assert_eq!(w.state(&id), DecisionState::Left);
}

#[tokio::test]
async fn an_answer_not_offered_a_stale_decision_and_an_unknown_one_are_told_so_and_change_nothing()
{
    let w = world().await;
    let mut app = w.app().await;
    let nonce = app.operator_nonce().unwrap();

    // Discuss offers only Leave.
    let discuss = w.seed(6463, Recommendation::Discuss, None, "talk");
    for a in [Answer::Approve, Answer::RequestChanges] {
        assert_eq!(
            answer(&mut app, &discuss, a, Some(nonce.clone())).await,
            (discuss.clone(), AnswerResult::NotOffered),
            "{a:?}"
        );
    }
    assert_eq!(w.state(&discuss), DecisionState::Open);

    let stale = w.seed(
        6464,
        Recommendation::Approve,
        Some(approve_with("ok")),
        "ok",
    );
    w.store().stale(&stale, StaleReason::LeftQueue).unwrap();
    assert_eq!(
        answer(&mut app, &stale, Answer::Leave, Some(nonce.clone())).await,
        (stale.clone(), AnswerResult::Stale)
    );
    assert_eq!(w.state(&stale), DecisionState::Stale);

    let unknown = fid("nobody-has-this-id");
    assert_eq!(
        answer(&mut app, &unknown, Answer::Leave, Some(nonce)).await,
        (unknown, AnswerResult::NotOpen)
    );
    assert_eq!(w.store().list().len(), 2);
}

#[tokio::test]
async fn a_mac_approval_is_recorded_under_this_hosts_name_and_posts_the_review_once() {
    let github = MockServer::start().await;
    let n = 6465u64;
    let head = "a".repeat(40);
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"login": "op-login"})))
        .mount(&github)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/repos/{REPO}/pulls/{n}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": n, "state": "open", "merged": false,
            "head": {"sha": head}, "user": {"login": "dev-author"}
        })))
        .mount(&github)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/repos/{REPO}/pulls/{n}/reviews")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .mount(&github)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/repos/{REPO}/pulls/{n}/reviews")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": 9001})))
        .mount(&github)
        .await;
    let w = world_with(github.uri(), Some("ghp_test")).await;
    let id = w.seed(
        n,
        Recommendation::Approve,
        Some(approve_with("Ship it.")),
        "ok",
    );

    let mut app = w.app().await;
    let nonce = app.operator_nonce().unwrap();
    assert_eq!(
        answer(&mut app, &id, Answer::Approve, Some(nonce.clone())).await,
        (id.clone(), AnswerResult::Accepted)
    );
    let answered = w.store().get(&id).unwrap().answered.expect("answered");
    assert_eq!(
        answered.by,
        mac(HOST),
        "by the Mac, under the store's host name"
    );
    assert_eq!(answered.answer, Answer::Approve);

    let store = Arc::clone(w.store());
    let posted_id = id.clone();
    Rig::wait_until("the review to be posted", move || {
        store.get(&posted_id).unwrap().state == DecisionState::Posted
    })
    .await;
    let d = w.store().get(&id).unwrap();
    assert_eq!(d.outcome.expect("an outcome").review_ids, vec![9001]);
    let posts: Vec<_> = github
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() != "GET")
        .collect();
    assert_eq!(posts.len(), 1, "exactly one write: {posts:?}");
    assert_eq!(posts[0].method.as_str(), "POST");
    assert_eq!(
        posts[0].url.path(),
        format!("/repos/{REPO}/pulls/{n}/reviews")
    );

    // A second answer is told who answered first, and posts nothing more.
    assert_eq!(
        answer(&mut app, &id, Answer::Approve, Some(nonce)).await,
        (
            id.clone(),
            AnswerResult::AnsweredElsewhere {
                by: mac(HOST),
                answer: Answer::Approve
            }
        )
    );
    let writes = github
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method.as_str() != "GET")
        .count();
    assert_eq!(writes, 1);
}

#[tokio::test]
async fn a_leave_from_the_app_sends_nothing_to_github() {
    let github = MockServer::start().await;
    let w = world_with(github.uri(), Some("ghp_test")).await;
    let id = w.seed(
        6466,
        Recommendation::RequestChanges,
        Some(draft_with("Please fix.", "app/X.php", "here")),
        "r",
    );
    let mut app = w.app().await;
    let nonce = app.operator_nonce().unwrap();
    assert_eq!(
        answer(&mut app, &id, Answer::Leave, Some(nonce)).await.1,
        AnswerResult::Accepted
    );
    assert_eq!(w.state(&id), DecisionState::Left);
    app.sync().await;
    assert!(
        github.received_requests().await.unwrap().is_empty(),
        "leaving a decision reached GitHub"
    );
}

#[tokio::test]
async fn a_network_peer_sending_either_verb_is_refused_and_nothing_changes() {
    let w = world().await;
    let body = "wire-body-marker-net-3d9a";
    let id = w.seed(
        6463,
        Recommendation::RequestChanges,
        Some(draft_with(body, "app/X.php", "here")),
        "r",
    );
    let mut tcp = w.tcp().await;
    let mut device = w.device().await;
    for (who, conn) in [("tcp", &mut tcp), ("device", &mut device)] {
        for verb in [
            ClientMsg::PerriDecisionsGet {
                request_id: "r-get".into(),
            },
            ClientMsg::PerriDecisionAnswer {
                request_id: "r-answer".into(),
                decision_id: id.clone(),
                answer: Answer::Leave,
                operator_nonce: Some("guess".into()),
            },
        ] {
            conn.send(&verb).await;
            conn.sync().await;
            let frames = conn.take_all();
            assert!(
                frames.iter().any(is_refusal),
                "{who}: {verb:?} was not refused: {frames:?}"
            );
            assert!(
                !frames.iter().any(is_decisions_frame),
                "{who}: {verb:?} was answered: {frames:?}"
            );
        }
        assert!(
            !conn.raw.iter().any(|r| r.contains(body)),
            "{who} saw the draft"
        );
    }
    assert_eq!(
        w.state(&id),
        DecisionState::Open,
        "a network peer changed it"
    );
}
