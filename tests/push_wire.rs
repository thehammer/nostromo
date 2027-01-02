//! The wire of the push feature (W13): what a phone sends, what the primary
//! answers, the presence verb the Mac app sends, and the gates around them.
//!
//! * additive: every frame a W9-W12 peer sends still decodes, and a frame that
//!   does not use a new field is byte-identical to what it was;
//! * `RegisterPush` without `capabilities` decodes with every flag false;
//! * `OperatorPresence` is exactly `{"type":"operator_presence","state":"active"|"away"}`;
//!   the golden files in `tests/fixtures/presence/` are what the Mac app's
//!   `ClientOperatorPresence` (macOS/Nostromo/Data/DeviceWire.swift) must write
//!   and, like `tests/fixtures/device-admin/`, are regenerated deliberately with
//!   `UPDATE_GOLDEN=1 cargo test --test push_wire`;
//! * none of the five new verbs is a network verb (`network_policy` refuses them)
//!   and none is a satellite's (`satellite_allowed`);
//! * `redact_for_uplink_metadata` keeps what the push engine needs from a work
//!   satellite's `DecisionRequest` and drops what a work host must not send.
//!
//! What a connection is actually sent and who may send what to a live server is in
//! `tests/push_server.rs`.

use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use nostromo::ipc::peer::{network_policy, satellite_allowed, NetworkPolicy, SensitiveTags};
use nostromo::ipc::protocol::{ClientMsg, DecisionChoice, ServerMsg};
use nostromo::ipc::uplink_redact::{is_uplink_metadata_shape, redact_for_uplink_metadata};
use nostromo::push::wire::{
    AgentClass, HostClass, Presence, PushAdminBody, PushAdminCooldown, PushAdminDevice,
    PushCapabilities, PushEnded, PushEndedHow, PushEnvironment, PushKind, PushOutcome, PushPrefs,
    PushResultClass, PushSentEntry, PushStatusBody, PushWaitingItem,
};
use serde_json::{json, Value};

// ── RegisterPush and its capabilities (W13-37) ───────────────────────────────

fn register_push(json_text: &str) -> ClientMsg {
    serde_json::from_str(json_text).unwrap_or_else(|e| panic!("{json_text}: {e}"))
}

#[test]
fn a_register_push_without_capabilities_decodes_with_every_flag_false() {
    let msg = register_push(
        r#"{"type":"register_push","apns_token":"abab","environment":"sandbox","tz":"America/Chicago"}"#,
    );
    match msg {
        ClientMsg::RegisterPush {
            apns_token,
            environment,
            tz,
            capabilities,
        } => {
            assert_eq!(apns_token, "abab");
            assert_eq!(environment, PushEnvironment::Sandbox);
            assert_eq!(tz, "America/Chicago");
            assert_eq!(capabilities, PushCapabilities::default());
            assert!(!capabilities.nse_withdraw);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn capabilities_present_but_empty_or_with_flags_a_daemon_predates_read_as_false() {
    for caps in [r#"{}"#, r#"{"some_future_flag":true}"#, r#"null"#] {
        let text = format!(
            r#"{{"type":"register_push","apns_token":"abab","environment":"production","tz":"UTC","capabilities":{caps}}}"#
        );
        // `null` is not an object: only the absent and `{}` forms are the contract.
        if caps == "null" {
            continue;
        }
        match register_push(&text) {
            ClientMsg::RegisterPush { capabilities, .. } => {
                assert_eq!(capabilities, PushCapabilities::default(), "{caps}");
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_flag_that_is_set_is_read_and_one_that_is_not_known_is_ignored() {
    let msg = register_push(
        r#"{"type":"register_push","apns_token":"abab","environment":"sandbox","tz":"UTC","capabilities":{"nse_withdraw":true,"nse":true}}"#,
    );
    match msg {
        ClientMsg::RegisterPush { capabilities, .. } => assert!(capabilities.nse_withdraw),
        other => panic!("{other:?}"),
    }
}

#[test]
fn register_push_round_trips_and_names_its_fields() {
    let msg = ClientMsg::RegisterPush {
        apns_token: "ab".repeat(32),
        environment: PushEnvironment::Production,
        tz: "UTC".into(),
        capabilities: PushCapabilities {
            nse_withdraw: false,
            ..Default::default()
        },
    };
    let v = serde_json::to_value(&msg).unwrap();
    assert_eq!(v["type"], "register_push");
    assert_eq!(v["environment"], "production");
    assert_eq!(
        v["capabilities"],
        json!({"nse": false, "nse_withdraw": false, "approvals": false})
    );
    let back: ClientMsg = serde_json::from_value(v).unwrap();
    assert_eq!(
        serde_json::to_value(&back).unwrap(),
        serde_json::to_value(&msg).unwrap()
    );
}

#[test]
fn the_other_push_verbs_have_their_wire_names() {
    assert_eq!(
        serde_json::to_value(ClientMsg::PushSentLog).unwrap(),
        json!({"type": "push_sent_log"})
    );
    assert_eq!(
        serde_json::to_value(ClientMsg::PushWaiting).unwrap(),
        json!({"type": "push_waiting"})
    );
    let set = serde_json::to_value(ClientMsg::SetPushPrefs {
        prefs: PushPrefs::default(),
    })
    .unwrap();
    assert_eq!(set["type"], "set_push_prefs");
    assert!(set["prefs"].is_object());
}

// ── settings and their defaults ──────────────────────────────────────────────

#[test]
fn settings_with_nothing_set_are_the_prds_defaults() {
    let prefs: PushPrefs = serde_json::from_str("{}").unwrap();
    assert!(
        prefs.kinds.mother && prefs.kinds.decision && prefs.kinds.review,
        "every kind on"
    );
    assert_eq!(prefs.quiet.start, "22:00");
    assert_eq!(prefs.quiet.end, "07:00");
    assert!(prefs.quiet.enabled);
    assert_eq!(prefs.evening_summary.as_deref(), Some("17:30"));
    assert_eq!(prefs.tz, "UTC");
    assert_eq!(prefs, PushPrefs::default());
}

#[test]
fn settings_decode_partially_and_an_explicit_null_turns_the_evening_summary_off() {
    let prefs: PushPrefs = serde_json::from_value(json!({
        "kinds": {"review": false},
        "quiet": {"start": "21:00"},
        "evening_summary": null,
        "tz": "Asia/Tokyo",
    }))
    .unwrap();
    assert!(prefs.kinds.mother && prefs.kinds.decision && !prefs.kinds.review);
    assert_eq!(prefs.quiet.start, "21:00");
    assert_eq!(prefs.quiet.end, "07:00");
    assert_eq!(prefs.evening_summary, None);
    assert_eq!(prefs.tz, "Asia/Tokyo");
}

// ── the frames a phone is sent ───────────────────────────────────────────────

#[test]
fn push_status_names_prefs_host_classes_and_work_owners_and_omits_what_is_unknown() {
    let status = ServerMsg::PushStatus(PushStatusBody {
        prefs: PushPrefs::default(),
        host_classes: [
            ("kobe".to_string(), HostClass::Work),
            ("sendai".to_string(), HostClass::Personal),
        ]
        .into(),
        work_owners: vec!["Carefeed".into()],
        last_ok_at: None,
        failing_since: None,
        review_queue_unfetched: vec![],
        registrations_refused: false,
    });
    let v = serde_json::to_value(&status).unwrap();
    assert_eq!(v["type"], "push_status");
    assert_eq!(
        v["host_classes"],
        json!({"kobe": "work", "sendai": "personal"})
    );
    assert_eq!(v["work_owners"], json!(["Carefeed"]));
    assert!(
        v.get("last_ok_at").is_none() && v.get("failing_since").is_none(),
        "{v}"
    );
    assert!(v["prefs"]["kinds"].is_object() && v["prefs"]["quiet"].is_object());

    let failing = ServerMsg::PushStatus(PushStatusBody {
        prefs: PushPrefs::default(),
        host_classes: Default::default(),
        work_owners: vec!["Carefeed".into()],
        last_ok_at: Some(Utc.with_ymd_and_hms(2026, 11, 26, 9, 0, 0).unwrap()),
        failing_since: Some(Utc.with_ymd_and_hms(2026, 11, 26, 9, 30, 0).unwrap()),
        review_queue_unfetched: vec![],
        registrations_refused: false,
    });
    let v = serde_json::to_value(&failing).unwrap();
    assert_eq!(v["last_ok_at"], "2026-11-26T09:00:00Z");
    assert_eq!(v["failing_since"], "2026-11-26T09:30:00Z");
    let back: ServerMsg = serde_json::from_value(v).unwrap();
    assert!(matches!(back, ServerMsg::PushStatus(_)));
}

fn status_body(review_queue_unfetched: Vec<String>, registrations_refused: bool) -> PushStatusBody {
    PushStatusBody {
        prefs: PushPrefs::default(),
        host_classes: Default::default(),
        work_owners: vec!["Carefeed".into()],
        last_ok_at: None,
        failing_since: None,
        review_queue_unfetched,
        registrations_refused,
    }
}

#[test]
fn a_status_with_nothing_unfetched_and_no_refusal_is_the_same_frame_as_before_the_two_fields() {
    let v = serde_json::to_value(ServerMsg::PushStatus(status_body(vec![], false))).unwrap();
    let mut keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["host_classes", "prefs", "type", "work_owners"],
        "{v}"
    );
}

#[test]
fn unfetched_review_queues_are_named_by_host_and_omitted_when_there_are_none() {
    let v = serde_json::to_value(ServerMsg::PushStatus(status_body(
        vec!["kobe".into(), "tokyo".into()],
        false,
    )))
    .unwrap();
    assert_eq!(v["review_queue_unfetched"], json!(["kobe", "tokyo"]));
    assert!(v.get("registrations_refused").is_none(), "{v}");
    let back: ServerMsg = serde_json::from_value(v).unwrap();
    match back {
        ServerMsg::PushStatus(body) => {
            assert_eq!(body.review_queue_unfetched, ["kobe", "tokyo"]);
            assert!(!body.registrations_refused);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_refusal_of_registrations_is_a_true_flag_that_is_omitted_when_false() {
    let v = serde_json::to_value(ServerMsg::PushStatus(status_body(vec![], true))).unwrap();
    assert_eq!(v["registrations_refused"], json!(true));
    assert!(v.get("review_queue_unfetched").is_none(), "{v}");
    let back: ServerMsg = serde_json::from_value(v).unwrap();
    match back {
        ServerMsg::PushStatus(body) => {
            assert!(body.registrations_refused);
            assert!(body.review_queue_unfetched.is_empty());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_push_status_from_before_the_two_fields_still_decodes_with_them_empty() {
    let old = r#"{"type":"push_status","prefs":{},"host_classes":{"kobe":"work"},"work_owners":["Carefeed"]}"#;
    match serde_json::from_str::<ServerMsg>(old).unwrap() {
        ServerMsg::PushStatus(body) => {
            assert!(body.review_queue_unfetched.is_empty());
            assert!(!body.registrations_refused);
            assert_eq!(body.work_owners, ["Carefeed"]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn push_waiting_lists_items_with_a_ref_only_when_there_is_one() {
    let msg = ServerMsg::PushWaiting {
        items: vec![
            PushWaitingItem {
                item_ref: "0123456789abcdef".into(),
                kind: PushKind::Mother,
                host: "kobe".into(),
                ref_: Some("Job 3f9a1c2e".into()),
                may_answer: false,
                agent_class: None,
                since: None,
                deadline: None,
                request_id: None,
                tag: None,
            },
            PushWaitingItem {
                item_ref: "fedcba9876543210".into(),
                kind: PushKind::Decision,
                host: "kobe".into(),
                ref_: None,
                may_answer: false,
                agent_class: None,
                since: None,
                deadline: None,
                request_id: None,
                tag: None,
            },
        ],
        badge: 2,
    };
    let v = serde_json::to_value(&msg).unwrap();
    assert_eq!(v["type"], "push_waiting");
    assert_eq!(v["badge"], 2);
    assert_eq!(v["items"][0]["ref"], "Job 3f9a1c2e");
    assert_eq!(v["items"][0]["kind"], "mother");
    assert_eq!(v["items"][1]["kind"], "decision");
    assert!(
        v["items"][1].get("ref").is_none(),
        "a decision has no reference: {v}"
    );
}

#[test]
fn the_sent_log_names_exactly_the_seven_outcomes_and_never_a_device_reference() {
    let all = [
        (PushOutcome::DeliveredToApple, "delivered_to_apple"),
        (PushOutcome::RejectedByApple, "rejected_by_apple"),
        (PushOutcome::RelayUnreachable, "relay_unreachable"),
        (PushOutcome::HeldQuietHours, "held_quiet_hours"),
        (PushOutcome::Coalesced, "coalesced"),
        (PushOutcome::Withdrawn, "withdrawn"),
        (
            PushOutcome::SkippedResolvedInGrace,
            "skipped_resolved_in_grace",
        ),
    ];
    for (outcome, word) in all {
        assert_eq!(serde_json::to_value(outcome).unwrap(), json!(word));
        assert_eq!(
            serde_json::from_value::<PushOutcome>(json!(word)).unwrap(),
            outcome
        );
    }
    let entry = PushSentEntry {
        ts: Utc.with_ymd_and_hms(2026, 11, 26, 9, 0, 0).unwrap(),
        kind: "mother".into(),
        host: "kobe".into(),
        title: "Mother · kobe".into(),
        body: "Job 3f9a1c2e asked a question".into(),
        outcome: PushOutcome::DeliveredToApple,
    };
    let v = serde_json::to_value(ServerMsg::PushSentLog {
        entries: vec![entry],
    })
    .unwrap();
    assert_eq!(v["type"], "push_sent_log");
    let keys: std::collections::BTreeSet<&str> = v["entries"][0]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        ["body", "host", "kind", "outcome", "title", "ts"].into()
    );
}

#[test]
fn the_closed_enums_use_their_documented_words() {
    for (v, word) in [(Presence::Active, "active"), (Presence::Away, "away")] {
        assert_eq!(serde_json::to_value(v).unwrap(), json!(word));
    }
    for (v, word) in [
        (AgentClass::Mother, "mother"),
        (AgentClass::Perri, "perri"),
        (AgentClass::Fred, "fred"),
        (AgentClass::Teri, "teri"),
        (AgentClass::Claudia, "claudia"),
        (AgentClass::Other, "other"),
    ] {
        assert_eq!(serde_json::to_value(v).unwrap(), json!(word));
    }
    assert_eq!(
        serde_json::to_value(HostClass::Work).unwrap(),
        json!("work")
    );
    assert_eq!(
        serde_json::to_value(HostClass::Personal).unwrap(),
        json!("personal")
    );
    assert_eq!(
        HostClass::default(),
        HostClass::Work,
        "unclassified is work"
    );
    assert_eq!(
        serde_json::to_value(PushEnvironment::Sandbox).unwrap(),
        json!("sandbox")
    );
    assert_eq!(
        serde_json::to_value(PushEnvironment::Production).unwrap(),
        json!("production")
    );
    assert_eq!(PushKind::Mother.as_str(), "mother");
    assert_eq!(PushKind::Decision.as_str(), "decision");
    assert_eq!(PushKind::Review.as_str(), "review");
}

// ── DecisionRequest: additive ────────────────────────────────────────────────

/// A `DecisionRequest` frame as a W6-W12 daemon wrote it: none of the W13 fields.
fn old_decision_frame() -> Value {
    json!({
        "type": "decision_request",
        "tag": "claudia",
        "request_id": "req-1",
        "prompt": "Which branch?",
        "detail": "Two candidates.",
        "choices": [
            {"id": "a", "label": "main"},
            {"id": "b", "label": "develop", "detail": "the long-lived one", "is_default": true},
        ],
        "context_pane_id": "pane-1",
        "host": "kobe",
    })
}

#[test]
fn an_old_decision_request_still_decodes_and_encodes_byte_identically() {
    let old = old_decision_frame();
    let msg: ServerMsg = serde_json::from_value(old.clone()).expect("an old frame decodes");
    match &msg {
        ServerMsg::DecisionRequest {
            deadline,
            agent_class,
            operator_presence,
            repo,
            repo_owner,
            ..
        } => {
            assert_eq!(*deadline, None);
            assert_eq!(*agent_class, None);
            assert_eq!(*operator_presence, None);
            assert_eq!(*repo, None);
            assert_eq!(*repo_owner, None);
        }
        other => panic!("{other:?}"),
    }
    // Nothing new appears: not even a `null`.
    assert_eq!(serde_json::to_value(&msg).unwrap(), old);
    assert_eq!(
        serde_json::to_string(&msg).unwrap(),
        serde_json::to_string(&serde_json::from_value::<ServerMsg>(old).unwrap()).unwrap()
    );
}

#[test]
fn a_decision_request_with_the_new_facts_round_trips_with_exactly_those_keys() {
    let mut frame = old_decision_frame();
    let o = frame.as_object_mut().unwrap();
    o.insert("deadline".into(), json!("2026-11-26T10:05:00Z"));
    o.insert("agent_class".into(), json!("claudia"));
    o.insert("operator_presence".into(), json!("away"));
    o.insert("repo".into(), json!("bishop"));
    o.insert("repo_owner".into(), json!("thehammer"));
    let msg: ServerMsg = serde_json::from_value(frame.clone()).unwrap();
    match &msg {
        ServerMsg::DecisionRequest {
            deadline,
            agent_class,
            operator_presence,
            repo,
            repo_owner,
            ..
        } => {
            assert_eq!(
                *deadline,
                Some(Utc.with_ymd_and_hms(2026, 11, 26, 10, 5, 0).unwrap())
            );
            assert_eq!(*agent_class, Some(AgentClass::Claudia));
            assert_eq!(*operator_presence, Some(Presence::Away));
            assert_eq!(repo.as_deref(), Some("bishop"));
            assert_eq!(repo_owner.as_deref(), Some("thehammer"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(serde_json::to_value(&msg).unwrap(), frame);
}

// ── OperatorPresence golden files ────────────────────────────────────────────

fn presence_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/presence")
}

fn presence_fixtures() -> Vec<(&'static str, ClientMsg)> {
    vec![
        (
            "client-operator-presence-active.json",
            ClientMsg::OperatorPresence {
                state: Presence::Active,
            },
        ),
        (
            "client-operator-presence-away.json",
            ClientMsg::OperatorPresence {
                state: Presence::Away,
            },
        ),
    ]
}

fn rendered(msg: &ClientMsg) -> String {
    let mut text = serde_json::to_string_pretty(msg).expect("serialise");
    text.push('\n');
    text
}

#[test]
fn every_presence_verb_matches_its_committed_golden_file_byte_for_byte() {
    let updating = std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1");
    for (name, msg) in presence_fixtures() {
        let want = rendered(&msg);
        if updating {
            std::fs::create_dir_all(presence_dir()).unwrap();
            std::fs::write(presence_dir().join(name), &want).unwrap();
            continue;
        }
        let have = std::fs::read_to_string(presence_dir().join(name)).unwrap_or_else(|e| {
            panic!("{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test push_wire")
        });
        assert!(
            have == want,
            "{name} no longer matches what the daemon serialises. If the wire change is intended, regenerate with \
             UPDATE_GOLDEN=1 cargo test --test push_wire and check the Mac app's ClientOperatorPresence still writes it.\n\
             --- committed:\n{have}\n--- produced:\n{want}"
        );
    }
}

#[test]
fn the_presence_golden_files_decode_and_reencode_identically_and_hold_only_type_and_state() {
    for (name, _) in presence_fixtures() {
        let text = std::fs::read_to_string(presence_dir().join(name)).unwrap();
        let msg: ClientMsg = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(rendered(&msg), text, "{name}: decode then encode");
        let v: Value = serde_json::from_str(&text).unwrap();
        let keys: std::collections::BTreeSet<&str> =
            v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["state", "type"].into(), "{name}");
        assert_eq!(v["type"], "operator_presence");
    }
}

#[test]
fn the_presence_verb_is_exactly_the_compact_json_the_mac_app_documents() {
    assert_eq!(
        serde_json::to_string(&ClientMsg::OperatorPresence {
            state: Presence::Active
        })
        .unwrap(),
        r#"{"type":"operator_presence","state":"active"}"#
    );
    assert_eq!(
        serde_json::to_string(&ClientMsg::OperatorPresence {
            state: Presence::Away
        })
        .unwrap(),
        r#"{"type":"operator_presence","state":"away"}"#
    );
}

#[test]
fn what_the_mac_app_encodes_decodes_whatever_its_key_order() {
    // Swift's JSONEncoder (sorted keys, as the app's own test pins) writes `state` first.
    for (text, want) in [
        (
            r#"{"state":"active","type":"operator_presence"}"#,
            Presence::Active,
        ),
        (
            r#"{"state":"away","type":"operator_presence"}"#,
            Presence::Away,
        ),
        (
            r#"{"type":"operator_presence","state":"away"}"#,
            Presence::Away,
        ),
    ] {
        match serde_json::from_str::<ClientMsg>(text).unwrap() {
            ClientMsg::OperatorPresence { state } => assert_eq!(state, want, "{text}"),
            other => panic!("{text}: {other:?}"),
        }
    }
    for bad in [
        r#"{"type":"operator_presence","state":"idle"}"#,
        r#"{"type":"operator_presence","state":"Away"}"#,
        r#"{"type":"operator_presence"}"#,
        r#"{"type":"operator_presence","state":true}"#,
    ] {
        assert!(
            serde_json::from_str::<ClientMsg>(bad).is_err(),
            "{bad} must not decode"
        );
    }
}

#[test]
fn the_presence_fixture_directory_holds_exactly_the_files_built_here() {
    let mut want: Vec<String> = presence_fixtures()
        .into_iter()
        .map(|(n, _)| n.to_string())
        .collect();
    want.sort();
    let mut have: Vec<String> = std::fs::read_dir(presence_dir())
        .expect("fixture directory")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    have.sort();
    assert_eq!(have, want, "a stale or unlisted fixture");
}

// ── none of the new verbs is a network or satellite verb ─────────────────────

fn the_five_new_verbs() -> Vec<ClientMsg> {
    vec![
        ClientMsg::RegisterPush {
            apns_token: "ab".repeat(32),
            environment: PushEnvironment::Sandbox,
            tz: "UTC".into(),
            capabilities: Default::default(),
        },
        ClientMsg::SetPushPrefs {
            prefs: PushPrefs::default(),
        },
        ClientMsg::PushSentLog,
        ClientMsg::PushWaiting,
        ClientMsg::OperatorPresence {
            state: Presence::Away,
        },
    ]
}

#[test]
fn a_network_peer_is_refused_all_five_new_verbs() {
    for msg in the_five_new_verbs() {
        assert_eq!(network_policy(&msg), NetworkPolicy::Refused, "{msg:?}");
    }
}

#[test]
fn a_satellites_uplink_may_send_none_of_the_five_new_verbs() {
    for msg in the_five_new_verbs() {
        assert!(!satellite_allowed(&msg), "{msg:?}");
    }
}

#[test]
fn answering_and_resuming_stay_refused_to_a_network_peer() {
    // W13-29: a phone never answers, acks or resumes; nothing in this wedge changes that.
    use nostromo::ipc::protocol::MotherActionKind;
    let verbs = [
        ClientMsg::DecisionAnswer {
            request_id: "r".into(),
            choice_id: Some("a".into()),
            operator_nonce: None,
        },
        ClientMsg::MotherResume {
            job_id: "j".into(),
            answer: "yes".into(),
        },
        ClientMsg::MotherAction {
            job_id: "j".into(),
            action: MotherActionKind::Cancel,
        },
    ];
    for msg in verbs {
        assert_eq!(network_policy(&msg), NetworkPolicy::Refused, "{msg:?}");
        assert!(!satellite_allowed(&msg), "{msg:?}");
    }
}

// ── a work satellite's DecisionRequest (B9) ──────────────────────────────────

fn full_decision() -> ServerMsg {
    ServerMsg::DecisionRequest {
        tag: "claudia-MARKER-session".into(),
        request_id: "req-1".into(),
        prompt: "MARKER-prompt".into(),
        detail: Some("MARKER-detail".into()),
        choices: (0..3)
            .map(|i| DecisionChoice {
                id: format!("opt-{i}"),
                label: "MARKER-choice-label".into(),
                detail: Some("MARKER-choice-detail".into()),
                is_default: i == 0,
            })
            .collect(),
        context_pane_id: Some("MARKER-pane".into()),
        host: Some("kobe".into()),
        deadline: Some(Utc.with_ymd_and_hms(2026, 11, 26, 10, 5, 0).unwrap()),
        agent_class: Some(AgentClass::Claudia),
        operator_presence: Some(Presence::Away),
        repo: Some("MARKER-repo".into()),
        repo_owner: Some("MARKER-owner".into()),
        devices_may_answer: false,
        stays_on_host: None,
        you_may_answer: false,
    }
}

fn redacted(msg: ServerMsg) -> ServerMsg {
    redact_for_uplink_metadata(msg, &[7u8; 32], &SensitiveTags::in_memory())
        .expect("a metadata frame")
}

#[test]
fn the_work_metadata_arm_keeps_deadline_agent_class_and_presence_and_drops_everything_else() {
    let out = redacted(full_decision());
    match &out {
        ServerMsg::DecisionRequest {
            tag,
            request_id,
            prompt,
            detail,
            choices,
            context_pane_id,
            host,
            deadline,
            agent_class,
            operator_presence,
            repo,
            repo_owner,
            ..
        } => {
            assert_eq!(
                *deadline,
                Some(Utc.with_ymd_and_hms(2026, 11, 26, 10, 5, 0).unwrap())
            );
            assert_eq!(*agent_class, Some(AgentClass::Claudia));
            assert_eq!(*operator_presence, Some(Presence::Away));
            assert_eq!(request_id, "req-1");
            assert_eq!(host.as_deref(), Some("kobe"));
            assert_eq!(choices.len(), 3, "the count survives");
            // Everything a person or agent wrote is gone.
            assert!(prompt.is_empty() && detail.is_none() && context_pane_id.is_none());
            assert!(choices
                .iter()
                .all(|c| c.label.is_empty() && c.detail.is_none()));
            assert_eq!(*repo, None, "a work host's repository name is work data");
            assert_eq!(*repo_owner, None);
            assert!(tag.starts_with("f-") && !tag.contains("MARKER"), "{tag}");
        }
        other => panic!("{other:?}"),
    }
    let text = serde_json::to_string(&out).unwrap();
    assert!(!text.to_ascii_lowercase().contains("marker"), "{text}");
    assert!(
        is_uplink_metadata_shape(&out),
        "what the arm writes is what the primary accepts"
    );
}

#[test]
fn the_primary_rejects_a_work_decision_frame_that_carries_a_repository() {
    // A satellite that did not blank `repo` or `repo_owner` is not sending metadata.
    for (repo, owner) in [
        (Some("bishop"), None),
        (None, Some("thehammer")),
        (Some("bishop"), Some("thehammer")),
    ] {
        let mut frame = redacted(full_decision());
        if let ServerMsg::DecisionRequest {
            repo: r,
            repo_owner: o,
            ..
        } = &mut frame
        {
            *r = repo.map(str::to_string);
            *o = owner.map(str::to_string);
        }
        assert!(!is_uplink_metadata_shape(&frame), "{repo:?}/{owner:?}");
    }
    // The control: the same frame without them is fine, and with the push facts set.
    assert!(is_uplink_metadata_shape(&redacted(full_decision())));
}

#[test]
fn the_primary_rejects_a_work_decision_frame_with_text_in_it() {
    let mut frame = redacted(full_decision());
    if let ServerMsg::DecisionRequest { prompt, .. } = &mut frame {
        *prompt = "MARKER-prompt".into();
    }
    assert!(!is_uplink_metadata_shape(&frame));
}

#[test]
fn a_work_satellites_job_frame_keeps_when_the_job_paused() {
    // BUG if this fails: the plan has the metadata arm keep `paused_at` (a
    // timestamp), because the grace delay of a Kobe job counts from it.
    let jobs: Vec<nostromo::mother::MotherJob> = serde_json::from_value(json!([{
        "id": "20261126T100000Z-3f9a1c2e", "state": "awaiting", "paused_reason": "user",
        "paused_at": "2026-11-26T09:58:00Z", "title": "MARKER-title",
    }]))
    .unwrap();
    let out = redacted(ServerMsg::MotherJobs {
        jobs,
        host: Some("kobe".into()),
    });
    match &out {
        ServerMsg::MotherJobs { jobs, .. } => {
            assert_eq!(
                jobs[0].paused_at,
                Some(Utc.with_ymd_and_hms(2026, 11, 26, 9, 58, 0).unwrap()),
                "paused_at was dropped by the metadata arm"
            );
        }
        other => panic!("{other:?}"),
    }
    assert!(
        is_uplink_metadata_shape(&out),
        "and the primary still accepts the frame"
    );
}

#[test]
fn a_work_satellites_job_frame_keeps_the_reasons_the_push_engine_reads() {
    // `paused_reason` and `activity` keep `user`, `adherence_blocked`,
    // `operator_hold`, `cost_cap` and `pipeline_blocked`, and attention reasons
    // keep `progress_stalled`, `burn_ahead` and `gates_incomplete`; any quota
    // pause (`quota_*`) stays recognisable as the one fixed token `quota_limit`,
    // never with the rest of its text, so that it can be left out.
    let jobs: Vec<nostromo::mother::MotherJob> = serde_json::from_value(json!([
        {"id": "20261126T100000Z-0000aaa1", "state": "awaiting", "paused_reason": "user"},
        {"id": "20261126T100000Z-0000aaa2", "state": "awaiting", "paused_reason": "adherence_blocked"},
        {"id": "20261126T100000Z-0000aaa3", "state": "awaiting", "paused_reason": "operator_hold"},
        {"id": "20261126T100000Z-0000aaa4", "state": "awaiting", "paused_reason": "cost_cap"},
        {"id": "20261126T100000Z-0000aaa5", "state": "awaiting", "activity": "pipeline_blocked"},
        {"id": "20261126T100000Z-0000aaa6", "state": "awaiting", "paused_reason": "quota_5h"},
        {"id": "20261126T100000Z-0000aaa7", "state": "running", "attention_reasons": [
            {"reason": "progress_stalled", "since": "2026-11-26T09:00:00Z", "acked": false},
            {"reason": "burn_ahead", "since": "2026-11-26T09:00:00Z", "acked": false},
            {"reason": "gates_incomplete", "since": "2026-11-26T09:00:00Z", "acked": false}]},
        {"id": "20261126T100000Z-0000aaa8", "state": "awaiting", "paused_reason": "quota_MARKER-secret-text"},
    ]))
    .unwrap();
    let out = redacted(ServerMsg::MotherJobs {
        jobs,
        host: Some("kobe".into()),
    });
    let ServerMsg::MotherJobs { jobs, .. } = out else {
        panic!()
    };
    let reasons: Vec<Option<&str>> = jobs
        .iter()
        .take(4)
        .map(|j| j.paused_reason.as_deref())
        .collect();
    assert_eq!(
        reasons,
        vec![
            Some("user"),
            Some("adherence_blocked"),
            Some("operator_hold"),
            Some("cost_cap")
        ],
        "paused_reason"
    );
    assert_eq!(
        jobs[4].activity.as_deref(),
        Some("pipeline_blocked"),
        "activity"
    );
    for quota in [&jobs[5], &jobs[7]] {
        assert_eq!(
            quota.paused_reason.as_deref(),
            Some("quota_limit"),
            "any quota pause is sent as the one fixed token"
        );
    }
    let attention: Vec<&str> = jobs[6]
        .attention_reasons
        .iter()
        .map(|a| a.reason.as_str())
        .collect();
    assert_eq!(
        attention,
        vec!["progress_stalled", "burn_ahead", "gates_incomplete"],
        "attention reasons"
    );
}

#[test]
fn a_work_satellites_unfetched_queue_marker_survives_the_uplink() {
    // The primary must be able to tell "the satellite has not fetched its queue
    // yet" from "nothing is waiting", or a restart looks like every review leaving.
    for unfetched in [true, false] {
        let out = redacted(ServerMsg::PerriState {
            tag: "perri".into(),
            queue: vec![],
            current: None,
            jira_site: None,
            host: Some("kobe".into()),
            queue_unfetched: unfetched,
            queue_stale: false,
            queue_hidden: vec![],
            curation: None,
        });
        let ServerMsg::PerriState {
            queue_unfetched, ..
        } = &out
        else {
            panic!()
        };
        assert_eq!(*queue_unfetched, unfetched);
        assert!(nostromo::ipc::uplink_redact::is_uplink_metadata_shape(&out));
    }
}

#[test]
fn a_work_satellites_review_frame_keeps_that_its_queue_is_stale() {
    // Lost here, the primary would speak an old queue from this host as current.
    for stale in [true, false] {
        let out = redacted(ServerMsg::PerriState {
            tag: "perri".into(),
            queue: vec![],
            current: None,
            jira_site: None,
            host: Some("kobe".into()),
            queue_unfetched: false,
            queue_stale: stale,
            queue_hidden: vec![],
            curation: None,
        });
        let ServerMsg::PerriState { queue_stale, .. } = &out else {
            panic!()
        };
        assert_eq!(*queue_stale, stale);
        assert!(nostromo::ipc::uplink_redact::is_uplink_metadata_shape(&out));
    }
}

#[test]
fn a_work_satellites_review_frame_keeps_the_changed_lines_number() {
    // The PerriState metadata arm keeps `number`, `bucket` and `changed_lines`,
    // so a Kobe review can say "small change".
    let queue = vec![nostromo::data::perri_queue::PrQueueItem {
        repo: "Carefeed/admin-portal".into(),
        number: 4821,
        title: "MARKER-title".into(),
        author: "MARKER-author".into(),
        bucket: "requested".into(),
        changed_lines: Some(10),
        ..Default::default()
    }];
    let out = redacted(ServerMsg::PerriState {
        tag: "perri".into(),
        queue,
        current: None,
        jira_site: None,
        host: Some("kobe".into()),
        queue_unfetched: false,
        queue_stale: false,
        queue_hidden: vec![],
        curation: None,
    });
    let ServerMsg::PerriState { queue, .. } = &out else {
        panic!()
    };
    assert_eq!(queue[0].number, 4821);
    assert_eq!(
        queue[0].changed_lines,
        Some(10),
        "changed_lines was dropped by the metadata arm"
    );
    assert!(queue[0].title.is_empty() && queue[0].author.is_empty());
    // The repository is pseudonymous (`r-` + 8 hex), so two PRs with one number
    // in two repositories stay two items, and the name itself never leaves.
    let repo = &queue[0].repo;
    assert!(
        repo.len() == 10
            && repo.starts_with("r-")
            && repo[2..].bytes().all(|b| b.is_ascii_hexdigit()),
        "repo {repo:?}"
    );
    assert!(!repo.contains("admin-portal") && !repo.contains("Carefeed"));
    assert!(is_uplink_metadata_shape(&out));
}

// ── W13-19: the engine never answers anything ────────────────────────────────

/// The only `ClientMsg` variants `src/push/` may name: the paired phone's
/// verbs (the four of W13 and W16's `PushDetail`), which it matches (never
/// builds) in `PushEngine::dispatch`, and the operator's two (`PushAdminStatus`
/// and `PushAdminTest`, P1b), which `push::admin` matches and answers with a
/// read-out and a fixed test.
const PUSH_ENGINE_CLIENT_VERBS: [&str; 7] = [
    "RegisterPush",
    "SetPushPrefs",
    "PushSentLog",
    "PushWaiting",
    "PushDetail",
    "PushAdminStatus",
    "PushAdminTest",
];

/// What in `src` (a `src/push/` file) would let the engine answer something:
/// an answer type, or a `ClientMsg::` variant outside the four push verbs.
fn engine_answer_violations(file: &str, src: &str) -> Vec<String> {
    let code: String = src
        .lines()
        .map(|l| l.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = Vec::new();
    for word in ["DecisionAnswer", "ApprovalAnswer"] {
        if code.contains(word) {
            out.push(format!("{file} mentions {word}"));
        }
    }
    for part in code.split("ClientMsg::").skip(1) {
        let variant: String = part
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if !PUSH_ENGINE_CLIENT_VERBS.contains(&variant.as_str()) {
            out.push(format!("{file} names ClientMsg::{variant}"));
        }
    }
    out
}

const PUSH_SOURCES: [(&str, &str); 17] = [
    ("admin.rs", include_str!("../src/push/admin.rs")),
    ("apns.rs", include_str!("../src/push/apns.rs")),
    ("apns_jwt.rs", include_str!("../src/push/apns_jwt.rs")),
    ("apns_key.rs", include_str!("../src/push/apns_key.rs")),
    ("cli.rs", include_str!("../src/push/cli.rs")),
    ("detail.rs", include_str!("../src/push/detail.rs")),
    ("devices.rs", include_str!("../src/push/devices.rs")),
    ("items.rs", include_str!("../src/push/items.rs")),
    ("mod.rs", include_str!("../src/push/mod.rs")),
    ("owner.rs", include_str!("../src/push/owner.rs")),
    ("publisher.rs", include_str!("../src/push/publisher.rs")),
    ("schedule.rs", include_str!("../src/push/schedule.rs")),
    ("sent_log.rs", include_str!("../src/push/sent_log.rs")),
    ("transport.rs", include_str!("../src/push/transport.rs")),
    ("vocab.rs", include_str!("../src/push/vocab.rs")),
    ("voice.rs", include_str!("../src/push/voice.rs")),
    ("wire.rs", include_str!("../src/push/wire.rs")),
];

#[test]
fn the_push_engine_source_builds_no_answer_and_sends_only_notification_requests() {
    // A file added to src/push/ must be added to the list above, or it escapes the scan.
    let mut on_disk: Vec<String> =
        std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src/push"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
    on_disk.sort();
    let listed: Vec<String> = PUSH_SOURCES.iter().map(|(n, _)| n.to_string()).collect();
    assert_eq!(
        on_disk, listed,
        "src/push/ changed: list the new file in PUSH_SOURCES"
    );

    for (name, src) in PUSH_SOURCES {
        assert_eq!(engine_answer_violations(name, src), Vec::<String>::new());
    }
    // Not vacuous: the engine does build notification requests.
    assert!(PUSH_SOURCES.iter().any(|(_, s)| s.contains("RelayRequest")));
}

#[test]
fn the_answer_scan_bites_on_an_answer_a_foreign_verb_and_ignores_comments() {
    assert_eq!(
        engine_answer_violations("x.rs", "let m = ClientMsg::DecisionAnswer { request_id };").len(),
        2,
        "the type name and the foreign variant"
    );
    assert_eq!(
        engine_answer_violations("x.rs", "tx.send(ClientMsg::MotherAction { id });").len(),
        1
    );
    assert_eq!(
        engine_answer_violations("x.rs", "ClientMsg::ApprovalAnswer { .. }").len(),
        2
    );
    assert!(engine_answer_violations("x.rs", "ClientMsg::PushWaiting => {}").is_empty());
    assert!(engine_answer_violations("x.rs", "// never ClientMsg::DecisionAnswer").is_empty());
}

// ── W16: the `nse` capability and PushDetail ─────────────────────────────────

#[test]
fn capabilities_decode_each_flag_on_its_own_and_an_empty_object_is_all_false() {
    let decode = |text: &str| -> PushCapabilities {
        serde_json::from_str(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    };
    let none = decode("{}");
    assert!(!none.nse && !none.nse_withdraw, "{none:?}");
    assert_eq!(none, PushCapabilities::default());

    let nse_only = decode(r#"{"nse":true}"#);
    assert!(nse_only.nse && !nse_only.nse_withdraw, "{nse_only:?}");

    let withdraw_only = decode(r#"{"nse_withdraw":true}"#);
    assert!(
        !withdraw_only.nse && withdraw_only.nse_withdraw,
        "{withdraw_only:?}"
    );

    let both = decode(r#"{"nse":true,"nse_withdraw":true}"#);
    assert!(both.nse && both.nse_withdraw, "{both:?}");

    let explicit_false = decode(r#"{"nse":false,"nse_withdraw":false}"#);
    assert_eq!(explicit_false, PushCapabilities::default());

    // A flag a later build adds does not stop an older daemon reading the ones it knows.
    let future = decode(r#"{"nse":true,"some_future_flag":true}"#);
    assert!(future.nse && !future.nse_withdraw, "{future:?}");
}

#[test]
fn register_push_carries_the_nse_flag_and_without_capabilities_it_is_false() {
    match register_push(
        r#"{"type":"register_push","apns_token":"abab","environment":"sandbox","tz":"UTC","capabilities":{"nse":true}}"#,
    ) {
        ClientMsg::RegisterPush { capabilities, .. } => {
            assert!(capabilities.nse, "{capabilities:?}");
            assert!(
                !capabilities.nse_withdraw,
                "independent of the withdrawal flag"
            );
        }
        other => panic!("{other:?}"),
    }
    match register_push(
        r#"{"type":"register_push","apns_token":"abab","environment":"sandbox","tz":"UTC"}"#,
    ) {
        ClientMsg::RegisterPush { capabilities, .. } => {
            assert!(
                !capabilities.nse && !capabilities.nse_withdraw,
                "{capabilities:?}"
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_nse_flag_survives_a_round_trip_and_is_named_nse() {
    let caps = PushCapabilities {
        nse: true,
        nse_withdraw: false,
        approvals: false,
    };
    let v = serde_json::to_value(caps).unwrap();
    assert_eq!(v["nse"], true);
    assert_ne!(v.get("nse_withdraw"), Some(&json!(true)), "{v}");
    let back: PushCapabilities = serde_json::from_value(v).unwrap();
    assert_eq!(back, caps);
}

#[test]
fn push_detail_verb_is_a_type_and_an_item_ref_and_nothing_else() {
    let msg = ClientMsg::PushDetail {
        item_ref: "0123456789abcdef".into(),
    };
    let v = serde_json::to_value(&msg).unwrap();
    assert_eq!(
        v,
        json!({"type": "push_detail", "item_ref": "0123456789abcdef"})
    );

    let back: ClientMsg = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), v);
    match back {
        ClientMsg::PushDetail { item_ref } => assert_eq!(item_ref, "0123456789abcdef"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_push_detail_verb_with_a_field_this_daemon_does_not_know_still_decodes_and_without_a_ref_does_not(
) {
    let msg: ClientMsg = serde_json::from_str(
        r#"{"type":"push_detail","item_ref":"0123456789abcdef","future_field":{"a":1}}"#,
    )
    .unwrap();
    assert!(matches!(msg, ClientMsg::PushDetail { .. }), "{msg:?}");

    assert!(serde_json::from_str::<ClientMsg>(r#"{"type":"push_detail"}"#).is_err());
}

#[test]
fn a_push_detail_reply_names_its_fields_and_omits_text_and_host_when_absent() {
    let with_text = ServerMsg::PushDetail {
        item_ref: "0123456789abcdef".into(),
        waiting: true,
        text: Some("Should I split the uploader module?".into()),
        host: Some("sendai".into()),
        tag: None,
        may_answer: false,
        request_id: None,
        ended: None,
    };
    assert_eq!(
        serde_json::to_value(&with_text).unwrap(),
        json!({
            "type": "push_detail",
            "item_ref": "0123456789abcdef",
            "waiting": true,
            "text": "Should I split the uploader module?",
            "host": "sendai",
        })
    );

    // Not waiting, or nothing may be shown: no `text` key and no `host` key,
    // not `null`s.
    let bare = ServerMsg::PushDetail {
        item_ref: "fedcba9876543210".into(),
        waiting: false,
        text: None,
        host: None,
        tag: None,
        may_answer: false,
        request_id: None,
        ended: None,
    };
    let v = serde_json::to_value(&bare).unwrap();
    assert_eq!(
        v,
        json!({"type": "push_detail", "item_ref": "fedcba9876543210", "waiting": false})
    );
    assert!(v.get("text").is_none() && v.get("host").is_none(), "{v}");

    // Waiting, but with no text to show (a work host, PHI, a work owner...).
    let no_text = ServerMsg::PushDetail {
        item_ref: "0123456789abcdef".into(),
        waiting: true,
        text: None,
        host: Some("kobe".into()),
        tag: None,
        may_answer: false,
        request_id: None,
        ended: None,
    };
    let v = serde_json::to_value(&no_text).unwrap();
    assert_eq!(
        v,
        json!({"type": "push_detail", "item_ref": "0123456789abcdef", "waiting": true, "host": "kobe"})
    );
}

#[test]
fn a_push_detail_reply_round_trips_and_tolerates_unknown_fields_and_absent_optionals() {
    for frame in [
        json!({"type":"push_detail","item_ref":"0123456789abcdef","waiting":true,"text":"One line","host":"sendai"}),
        json!({"type":"push_detail","item_ref":"0123456789abcdef","waiting":false}),
        json!({"type":"push_detail","item_ref":"0123456789abcdef","waiting":true,"host":"kobe"}),
    ] {
        let msg: ServerMsg = serde_json::from_value(frame.clone()).unwrap();
        assert_eq!(serde_json::to_value(&msg).unwrap(), frame);
    }

    // A later daemon's extra field, and explicit nulls, still decode.
    let msg: ServerMsg = serde_json::from_str(
        r#"{"type":"push_detail","item_ref":"0123456789abcdef","waiting":true,"text":null,"host":"sendai","future":[1,2]}"#,
    )
    .unwrap();
    match msg {
        ServerMsg::PushDetail {
            item_ref,
            waiting,
            text,
            host,
            tag,
            ..
        } => {
            assert_eq!(tag, None);
            assert_eq!(item_ref, "0123456789abcdef");
            assert!(waiting);
            assert_eq!(text, None);
            assert_eq!(host.as_deref(), Some("sendai"));
        }
        other => panic!("{other:?}"),
    }
}

// ── device approvals slice 2b: the Approval kind on the wire ─────────────────
//
// Additive like everything else here: a phone (or a stored settings file) from
// before the kind existed decodes with the kind ON and the capability OFF, so an
// old phone is never sent a kind it cannot decode.

#[test]
fn the_approval_kind_is_the_word_approval_on_the_relay_and_on_the_wire() {
    assert_eq!(PushKind::Approval.as_str(), "approval");
    assert_eq!(
        serde_json::to_value(PushKind::Approval).unwrap(),
        json!("approval")
    );
    let back: PushKind = serde_json::from_value(json!("approval")).unwrap();
    assert_eq!(back, PushKind::Approval);
}

#[test]
fn the_approval_switch_defaults_on_when_absent_and_is_its_own_switch() {
    use nostromo::push::wire::PushKinds;

    // Absent: on, whatever else is said.
    let none: PushKinds = serde_json::from_str("{}").unwrap();
    assert!(
        none.approval && none.enabled(PushKind::Approval),
        "{none:?}"
    );
    assert_eq!(none, PushKinds::default());
    assert!(PushKinds::default().approval);
    let old: PushKinds =
        serde_json::from_str(r#"{"mother":false,"decision":true,"review":true}"#).unwrap();
    assert!(
        old.approval,
        "a settings file from before the kind: {old:?}"
    );

    // An explicit off turns off that kind only.
    let off: PushKinds = serde_json::from_str(r#"{"approval":false}"#).unwrap();
    assert!(!off.approval && !off.enabled(PushKind::Approval));
    assert!(off.mother && off.decision && off.review);
    assert!(off.enabled(PushKind::Mother) && off.enabled(PushKind::Decision));
    assert!(off.enabled(PushKind::Review));

    // And no other switch governs it.
    let only_approval = PushKinds {
        mother: false,
        decision: false,
        review: false,
        approval: true,
    };
    assert!(only_approval.enabled(PushKind::Approval));
    assert!(!only_approval.enabled(PushKind::Mother));
    assert!(!only_approval.enabled(PushKind::Decision));
    assert!(!only_approval.enabled(PushKind::Review));

    // Named `approval` on the wire, in the prefs a phone reads back.
    let v = serde_json::to_value(PushPrefs::default()).unwrap();
    assert_eq!(v["kinds"]["approval"], true, "{v}");
    let prefs: PushPrefs = serde_json::from_value(json!({"kinds": {"approval": false}})).unwrap();
    assert!(!prefs.kinds.approval && prefs.kinds.mother);
    let status = ServerMsg::PushStatus(PushStatusBody {
        prefs,
        host_classes: Default::default(),
        work_owners: vec!["Carefeed".into()],
        last_ok_at: None,
        failing_since: None,
        review_queue_unfetched: vec![],
        registrations_refused: false,
    });
    let v = serde_json::to_value(&status).unwrap();
    assert_eq!(v["prefs"]["kinds"]["approval"], false, "{v}");
}

#[test]
fn the_approvals_capability_defaults_off_and_each_flag_stands_alone() {
    let decode = |text: &str| -> PushCapabilities {
        serde_json::from_str(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    };
    let none = decode("{}");
    assert!(!none.approvals, "{none:?}");
    assert_eq!(none, PushCapabilities::default());
    // A phone that predates the flag: the other flags decode, this one is off.
    let old = decode(r#"{"nse":true,"nse_withdraw":false}"#);
    assert!(old.nse && !old.approvals, "{old:?}");

    let only = decode(r#"{"approvals":true}"#);
    assert!(
        only.approvals && !only.nse && !only.nse_withdraw,
        "{only:?}"
    );
    let nse_only = decode(r#"{"nse":true}"#);
    assert!(nse_only.nse && !nse_only.approvals);

    let caps = PushCapabilities {
        approvals: true,
        ..Default::default()
    };
    let v = serde_json::to_value(caps).unwrap();
    assert_eq!(v["approvals"], true, "named `approvals`: {v}");
    let back: PushCapabilities = serde_json::from_value(v).unwrap();
    assert_eq!(back, caps);
}

#[test]
fn a_register_push_says_whether_the_phone_can_show_approvals_and_one_that_does_not_still_decodes() {
    // The capability object from before the flag existed.
    let old = register_push(
        r#"{"type":"register_push","apns_token":"abab","environment":"production","tz":"UTC","capabilities":{"nse":true}}"#,
    );
    // No capability object at all.
    let bare = register_push(
        r#"{"type":"register_push","apns_token":"abab","environment":"production","tz":"UTC"}"#,
    );
    let new = register_push(
        r#"{"type":"register_push","apns_token":"abab","environment":"production","tz":"UTC","capabilities":{"nse":false,"nse_withdraw":false,"approvals":true}}"#,
    );
    let caps = |m: ClientMsg| match m {
        ClientMsg::RegisterPush { capabilities, .. } => capabilities,
        other => panic!("{other:?}"),
    };
    assert!(!caps(old).approvals);
    assert!(!caps(bare).approvals);
    assert!(caps(new).approvals);
}

#[test]
fn a_push_waiting_item_of_the_approval_kind_names_it_and_has_no_ref() {
    let msg = ServerMsg::PushWaiting {
        items: vec![PushWaitingItem {
            item_ref: "0123456789abcdef".into(),
            kind: PushKind::Approval,
            host: "sendai".into(),
            ref_: None,
            may_answer: false,
            agent_class: None,
            since: None,
            deadline: None,
            request_id: None,
            tag: None,
        }],
        badge: 1,
    };
    let v = serde_json::to_value(&msg).unwrap();
    assert_eq!(v["items"][0]["kind"], "approval", "{v}");
    assert!(v["items"][0].get("ref").is_none(), "{v}");
    let back: ServerMsg = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), v);
}

#[test]
fn a_push_detail_reply_carries_a_tag_only_when_there_is_one() {
    let with_tag = ServerMsg::PushDetail {
        item_ref: "0123456789abcdef".into(),
        waiting: true,
        text: None,
        host: Some("sendai".into()),
        tag: Some("claudia-1".into()),
        may_answer: false,
        request_id: None,
        ended: None,
    };
    assert_eq!(
        serde_json::to_value(&with_tag).unwrap(),
        json!({
            "type": "push_detail",
            "item_ref": "0123456789abcdef",
            "waiting": true,
            "host": "sendai",
            "tag": "claudia-1",
        })
    );
    // An older reply (no `tag` key) decodes with none; the key is never written as null.
    let msg: ServerMsg = serde_json::from_value(json!({
        "type": "push_detail", "item_ref": "0123456789abcdef", "waiting": true, "host": "sendai"
    }))
    .unwrap();
    match &msg {
        ServerMsg::PushDetail { tag, .. } => assert_eq!(*tag, None),
        other => panic!("{other:?}"),
    }
    assert!(serde_json::to_value(&msg).unwrap().get("tag").is_none());
}

// ── the operator's push verbs (P1b) ──────────────────────────────────────────

#[test]
fn the_push_admin_messages_serialise_as_specified() {
    let status = ClientMsg::PushAdminStatus {
        request_id: "r1".into(),
    };
    assert_eq!(
        serde_json::to_value(&status).unwrap(),
        json!({"type": "push_admin_status", "request_id": "r1"})
    );
    let test = ClientMsg::PushAdminTest {
        request_id: "r2".into(),
        device: "phone".into(),
    };
    assert_eq!(
        serde_json::to_value(&test).unwrap(),
        json!({"type": "push_admin_test", "request_id": "r2", "device": "phone"})
    );

    let result = ServerMsg::PushAdminTestResult {
        request_id: "r2".into(),
        class: Some(PushResultClass::DeadToken),
        status: Some(400),
        reason: Some("BadDeviceToken".into()),
        environment: None,
        refused: None,
    };
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        json!({
            "type": "push_admin_test_result", "request_id": "r2",
            "class": "dead_token", "status": 400, "reason": "BadDeviceToken"
        })
    );
    let refused = ServerMsg::PushAdminTestResult {
        request_id: "r3".into(),
        class: None,
        status: None,
        reason: None,
        environment: None,
        refused: Some("rate_limited".into()),
    };
    assert_eq!(
        serde_json::to_value(&refused).unwrap(),
        json!({"type": "push_admin_test_result", "request_id": "r3", "refused": "rate_limited"})
    );

    let body = PushAdminBody {
        mode: "apns".into(),
        off_reason: None,
        key_id_fp: Some("sha256:1a2b3c4d".into()),
        team_id: Some("<TEAM_ID>".into()),
        topic: Some("<BUNDLE_ID>".into()),
        jwt_age_min: Some(12),
        cooldown: PushAdminCooldown {
            sandbox_secs: 0,
            production_secs: 120,
        },
        credentials_refused: false,
        devices: vec![PushAdminDevice {
            device_id: "phone".into(),
            reported_env: PushEnvironment::Production,
            confirmed_env: Some(PushEnvironment::Sandbox),
            last_result: Some(PushResultClass::Delivered),
            last_ok_at: None,
            failing_since: None,
        }],
    };
    let msg = ServerMsg::PushAdmin {
        request_id: "r1".into(),
        body,
    };
    let value = serde_json::to_value(&msg).unwrap();
    assert_eq!(value["type"], "push_admin");
    assert_eq!(value["body"]["mode"], "apns");
    assert_eq!(value["body"]["key_id_fp"], "sha256:1a2b3c4d");
    assert_eq!(value["body"]["cooldown"]["production_secs"], 120);
    assert_eq!(value["body"]["devices"][0]["confirmed_env"], "sandbox");
    assert_eq!(value["body"]["devices"][0]["last_result"], "delivered");
    let back: ServerMsg = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), value);
}

#[test]
fn neither_push_admin_verb_is_a_network_or_a_satellite_verb() {
    let verbs = [
        ClientMsg::PushAdminStatus {
            request_id: "r".into(),
        },
        ClientMsg::PushAdminTest {
            request_id: "r".into(),
            device: "phone".into(),
        },
    ];
    for msg in &verbs {
        assert_eq!(network_policy(msg), NetworkPolicy::Refused, "{msg:?}");
        assert!(!satellite_allowed(msg), "{msg:?}");
    }
}

#[test]
fn a_push_admin_reply_is_never_delivered_to_a_network_or_paired_peer() {
    use nostromo::ipc::peer::{outbound, PeerTrust};
    let tags = SensitiveTags::in_memory();
    let reply = ServerMsg::PushAdminTestResult {
        request_id: "r".into(),
        class: Some(PushResultClass::Delivered),
        status: Some(200),
        reason: None,
        environment: Some(PushEnvironment::Sandbox),
        refused: None,
    };
    for trust in [PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed] {
        assert!(outbound(trust, reply.clone(), &tags).is_none(), "{trust:?}");
    }
    assert!(outbound(PeerTrust::LocalOther, reply, &tags).is_some());
}

// ── P1: the facts a waiting item and a push_detail carry ─────────────────────

fn bare_item(kind: PushKind) -> PushWaitingItem {
    PushWaitingItem {
        item_ref: "0123456789abcdef".into(),
        kind,
        host: "sendai".into(),
        ref_: None,
        may_answer: false,
        agent_class: None,
        since: None,
        deadline: None,
        request_id: None,
        tag: None,
    }
}

#[test]
fn a_waiting_item_with_no_facts_is_byte_identical_to_before() {
    let v = serde_json::to_value(bare_item(PushKind::Decision)).unwrap();
    assert_eq!(
        v,
        json!({"item_ref": "0123456789abcdef", "kind": "decision", "host": "sendai"})
    );
}

#[test]
fn a_waiting_item_names_each_fact_it_has_and_omits_the_rest() {
    let since = Utc.with_ymd_and_hms(2026, 12, 14, 10, 0, 0).unwrap();
    let deadline = Utc.with_ymd_and_hms(2026, 12, 14, 10, 5, 0).unwrap();
    let mut decision = bare_item(PushKind::Decision);
    decision.may_answer = true;
    decision.agent_class = Some(AgentClass::Claudia);
    decision.since = Some(since);
    decision.deadline = Some(deadline);
    decision.request_id = Some("5b0c1f0e-8a5e-4a43-9d58-9a3c1c6b2f11".into());
    let v = serde_json::to_value(&decision).unwrap();
    assert_eq!(v["may_answer"], true, "{v}");
    assert_eq!(v["agent_class"], "claudia", "{v}");
    assert_eq!(v["since"], "2026-12-14T10:00:00Z", "{v}");
    assert_eq!(v["deadline"], "2026-12-14T10:05:00Z", "{v}");
    assert_eq!(
        v["request_id"], "5b0c1f0e-8a5e-4a43-9d58-9a3c1c6b2f11",
        "{v}"
    );
    assert!(v.get("tag").is_none(), "{v}");

    let mut approval = bare_item(PushKind::Approval);
    approval.may_answer = true;
    approval.agent_class = Some(AgentClass::Fred);
    approval.since = Some(since);
    approval.tag = Some("claudia-1".into());
    let v = serde_json::to_value(&approval).unwrap();
    assert_eq!(v["tag"], "claudia-1", "{v}");
    assert!(
        v.get("deadline").is_none() && v.get("request_id").is_none(),
        "{v}"
    );

    // `may_answer: false` is never written.
    let v = serde_json::to_value(bare_item(PushKind::Review)).unwrap();
    assert!(v.get("may_answer").is_none(), "{v}");
}

#[test]
fn a_push_waiting_with_facts_round_trips_and_an_older_item_decodes_with_none() {
    let mut decision = bare_item(PushKind::Decision);
    decision.may_answer = true;
    decision.agent_class = Some(AgentClass::Perri);
    decision.since = Some(Utc.with_ymd_and_hms(2026, 12, 14, 10, 0, 0).unwrap());
    decision.request_id = Some("5b0c1f0e-8a5e-4a43-9d58-9a3c1c6b2f11".into());
    let msg = ServerMsg::PushWaiting {
        items: vec![decision.clone()],
        badge: 1,
    };
    let v = serde_json::to_value(&msg).unwrap();
    let back: ServerMsg = serde_json::from_value(v.clone()).unwrap();
    assert_eq!(serde_json::to_value(&back).unwrap(), v);
    match back {
        ServerMsg::PushWaiting { items, .. } => assert_eq!(items, vec![decision]),
        other => panic!("{other:?}"),
    }

    let older: ServerMsg = serde_json::from_value(json!({
        "type": "push_waiting",
        "items": [{"item_ref": "0123456789abcdef", "kind": "decision", "host": "sendai"}],
        "badge": 1
    }))
    .unwrap();
    match older {
        ServerMsg::PushWaiting { items, .. } => {
            assert_eq!(items, vec![bare_item(PushKind::Decision)])
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_push_detail_names_may_answer_request_id_and_ended_only_when_present() {
    let at = Utc.with_ymd_and_hms(2026, 12, 14, 10, 2, 0).unwrap();
    let open = ServerMsg::PushDetail {
        item_ref: "0123456789abcdef".into(),
        waiting: true,
        text: None,
        host: Some("sendai".into()),
        tag: None,
        may_answer: true,
        request_id: Some("5b0c1f0e-8a5e-4a43-9d58-9a3c1c6b2f11".into()),
        ended: None,
    };
    assert_eq!(
        serde_json::to_value(&open).unwrap(),
        json!({
            "type": "push_detail",
            "item_ref": "0123456789abcdef",
            "waiting": true,
            "host": "sendai",
            "may_answer": true,
            "request_id": "5b0c1f0e-8a5e-4a43-9d58-9a3c1c6b2f11",
        })
    );

    let ended = ServerMsg::PushDetail {
        item_ref: "0123456789abcdef".into(),
        waiting: false,
        text: None,
        host: None,
        tag: None,
        may_answer: false,
        request_id: None,
        ended: Some(PushEnded {
            how: PushEndedHow::Answered,
            by_device: Some("Ada's iPad".into()),
            by_host: None,
            at,
        }),
    };
    assert_eq!(
        serde_json::to_value(&ended).unwrap(),
        json!({
            "type": "push_detail",
            "item_ref": "0123456789abcdef",
            "waiting": false,
            "ended": {"how": "answered", "by_device": "Ada's iPad", "at": "2026-12-14T10:02:00Z"},
        })
    );
    for msg in [open, ended] {
        let v = serde_json::to_value(&msg).unwrap();
        let back: ServerMsg = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(&back).unwrap(), v);
    }
}

#[test]
fn an_ended_item_omits_the_who_it_does_not_have() {
    let at = Utc.with_ymd_and_hms(2026, 12, 14, 10, 2, 0).unwrap();
    let by_host = serde_json::to_value(PushEnded {
        how: PushEndedHow::Dismissed,
        by_device: None,
        by_host: Some("sendai".into()),
        at,
    })
    .unwrap();
    assert_eq!(
        by_host,
        json!({"how": "dismissed", "by_host": "sendai", "at": "2026-12-14T10:02:00Z"})
    );
    let nobody = serde_json::to_value(PushEnded {
        how: PushEndedHow::TimedOut,
        by_device: None,
        by_host: None,
        at,
    })
    .unwrap();
    assert_eq!(
        nobody,
        json!({"how": "timed_out", "at": "2026-12-14T10:02:00Z"})
    );
}

#[test]
fn every_ended_how_has_its_word_and_an_unknown_one_decodes_unknown() {
    for (how, word) in [
        (PushEndedHow::Answered, "answered"),
        (PushEndedHow::Dismissed, "dismissed"),
        (PushEndedHow::TimedOut, "timed_out"),
        (PushEndedHow::Cancelled, "cancelled"),
        (PushEndedHow::Ended, "ended"),
    ] {
        assert_eq!(serde_json::to_value(how).unwrap(), json!(word));
        assert_eq!(
            serde_json::from_value::<PushEndedHow>(json!(word)).unwrap(),
            how
        );
    }
    assert_eq!(
        serde_json::from_value::<PushEndedHow>(json!("withdrawn_by_aliens")).unwrap(),
        PushEndedHow::Unknown
    );
    // A later daemon's `how` inside a whole reply still decodes.
    let msg: ServerMsg = serde_json::from_value(json!({
        "type": "push_detail", "item_ref": "0123456789abcdef", "waiting": false,
        "ended": {"how": "teleported", "at": "2026-12-14T10:02:00Z", "future": 1}
    }))
    .unwrap();
    match msg {
        ServerMsg::PushDetail { ended: Some(e), .. } => assert_eq!(e.how, PushEndedHow::Unknown),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_waiting_item_with_an_unknown_agent_class_still_decodes() {
    let item: PushWaitingItem = serde_json::from_value(json!({
        "item_ref": "0123456789abcdef", "kind": "decision", "host": "sendai",
        "agent_class": "somebody_new", "may_answer": true, "future": [1]
    }))
    .unwrap();
    assert_eq!(item.agent_class, Some(AgentClass::Other));
    assert!(item.may_answer);
}
