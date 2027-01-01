//! The wire contract of session auto-start (`docs/session-autostart.md`):
//! registry schema 2, the `session_autostart_state` frame, and how old and new
//! peers read each other's JSON ("Mixed versions").

use super::*;

use serde_json::{json, Value};

fn utc(s: &str) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339(s)
        .unwrap()
        .with_timezone(&chrono::Utc)
}

/// A focus as every app before schema 2 sent it.
fn old_focus_json() -> Value {
    json!({
        "tag": "sample-1",
        "display_name": "Sample",
        "agent_name": "cody",
        "is_built_in": false,
        "project_name": "Sample"
    })
}

fn meta_json(extra: Value) -> Value {
    let mut v = old_focus_json();
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    v
}

fn decode_push(v: Value) -> (Option<u32>, Vec<FocusMeta>) {
    match serde_json::from_value::<ClientMsg>(v).expect("decodes") {
        ClientMsg::FocusRegistryPush { schema, focuses } => (schema, focuses),
        other => panic!("not a registry push: {other:?}"),
    }
}

// ── new daemon, old app ──────────────────────────────────────────────────────

#[test]
fn a_push_from_an_older_app_decodes_with_no_schema_no_folder_and_no_switch() {
    let (schema, focuses) = decode_push(json!({
        "type": "focus_registry_push",
        "focuses": [old_focus_json()]
    }));
    assert_eq!(schema, None);
    assert_eq!(focuses.len(), 1);
    assert_eq!(focuses[0].cwd, None);
    assert_eq!(focuses[0].keep_running, None);
}

#[test]
fn a_schema_2_push_decodes_with_the_folder_and_the_switch() {
    let (schema, focuses) = decode_push(json!({
        "type": "focus_registry_push",
        "schema": 2,
        "focuses": [
            meta_json(json!({"cwd": "/work/sample", "keep_running": false})),
            meta_json(json!({"tag": "sample-2", "cwd": "/work/other"})),
        ]
    }));
    assert_eq!(schema, Some(2));
    assert_eq!(focuses[0].cwd.as_deref(), Some("/work/sample"));
    assert_eq!(focuses[0].keep_running, Some(false));
    assert_eq!(focuses[1].cwd.as_deref(), Some("/work/other"));
    assert_eq!(focuses[1].keep_running, None, "absent: eligible");
}

// ── old daemon, new app ──────────────────────────────────────────────────────

/// The focus as a daemon before this feature reads it: no `cwd`, no
/// `keep_running`, and (like every daemon type here) no `deny_unknown_fields`.
#[derive(Debug, serde::Deserialize)]
#[allow(dead_code)]
struct OldFocusMeta {
    tag: String,
    display_name: String,
    agent_name: String,
    #[serde(default)]
    project_name: Option<String>,
    is_built_in: bool,
}

#[derive(Debug, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[allow(dead_code)]
enum OldClientMsg {
    FocusRegistryPush { focuses: Vec<OldFocusMeta> },
}

#[test]
fn a_schema_2_push_is_read_by_an_older_daemon_as_the_push_it_always_was() {
    let new = ClientMsg::FocusRegistryPush {
        schema: Some(2),
        focuses: vec![FocusMeta {
            tag: "sample-1".into(),
            display_name: "Sample".into(),
            agent_name: "cody".into(),
            project_name: Some("Sample".into()),
            org: None,
            is_built_in: false,
            session_summary: None,
            label: None,
            project_path: Some("/work/sample".into()),
            select_for_client: None,
            initial_model: None,
            initial_effort: None,
            no_codebase: Some(true),
            cwd: Some("/work/sample".into()),
            keep_running: Some(false),
            started_from: None,
        }],
    };
    let wire = serde_json::to_string(&new).unwrap();
    assert!(wire.contains("\"schema\":2") && wire.contains("\"keep_running\":false"));

    let OldClientMsg::FocusRegistryPush { focuses } =
        serde_json::from_str(&wire).expect("an older daemon decodes a schema-2 push");

    assert_eq!(focuses.len(), 1);
    assert_eq!(focuses[0].tag, "sample-1");
    assert_eq!(focuses[0].agent_name, "cody");
}

// ── the optional keys are not sent when there is nothing to say ─────────────

fn a_focus(cwd: Option<&str>, keep_running: Option<bool>) -> FocusMeta {
    FocusMeta {
        tag: "t".into(),
        display_name: "T".into(),
        agent_name: "cody".into(),
        project_name: None,
        org: None,
        is_built_in: false,
        session_summary: None,
        label: None,
        project_path: None,
        select_for_client: None,
        initial_model: None,
        initial_effort: None,
        no_codebase: None,
        cwd: cwd.map(str::to_owned),
        keep_running,
        started_from: None,
    }
}

#[test]
fn a_focus_without_a_folder_or_a_switch_is_encoded_without_those_keys() {
    let v = serde_json::to_value(a_focus(None, None)).unwrap();
    let o = v.as_object().unwrap();
    assert!(!o.contains_key("cwd"), "{v}");
    assert!(!o.contains_key("keep_running"), "{v}");
}

#[test]
fn a_focus_with_a_folder_and_a_switch_is_encoded_with_both() {
    let v = serde_json::to_value(a_focus(Some("/work/sample"), Some(false))).unwrap();
    assert_eq!(v["cwd"], "/work/sample");
    assert_eq!(v["keep_running"], false);
}

#[test]
fn a_push_without_a_schema_is_encoded_without_the_key_and_one_with_it_says_2() {
    let old = ClientMsg::FocusRegistryPush {
        schema: None,
        focuses: vec![],
    };
    let v = serde_json::to_value(old).unwrap();
    assert!(!v.as_object().unwrap().contains_key("schema"), "{v}");

    let new = ClientMsg::FocusRegistryPush {
        schema: Some(2),
        focuses: vec![],
    };
    assert_eq!(serde_json::to_value(new).unwrap()["schema"], 2);
}

#[test]
fn a_focus_pushed_with_folder_and_switch_survives_a_round_trip() {
    let push = ClientMsg::FocusRegistryPush {
        schema: Some(2),
        focuses: vec![
            a_focus(Some("/work/sample"), Some(false)),
            a_focus(None, None),
        ],
    };
    let json = serde_json::to_string(&push).unwrap();
    let (schema, focuses) = decode_push(serde_json::from_str(&json).unwrap());
    assert_eq!(schema, Some(2));
    assert_eq!(focuses[0], a_focus(Some("/work/sample"), Some(false)));
    assert_eq!(focuses[1], a_focus(None, None));
}

// ── the state frame ──────────────────────────────────────────────────────────

fn a_state_frame() -> ServerMsg {
    ServerMsg::SessionAutostartState {
        max: 30,
        stagger_secs: 3,
        waiting: Some(AutostartWaiting {
            count: 4,
            reason: AutostartWaitReason::LowMemory,
        }),
        entries: vec![
            AutostartEntryState {
                tag: "sample-1".into(),
                eligible: true,
                last_attempt_at: Some(utc("2026-10-20T12:00:00Z")),
                last_started_at: Some(utc("2026-10-20T12:00:00Z")),
                last_trigger: Some(AutostartTrigger::Boot),
                last_outcome: Some(AutostartOutcome::Started),
                held: None,
                failures: 0,
                next_attempt_after: Some(utc("2026-10-20T12:05:00Z")),
                waiting: None,
            },
            AutostartEntryState {
                tag: "sample-2".into(),
                eligible: false,
                last_attempt_at: None,
                last_started_at: None,
                last_trigger: None,
                last_outcome: None,
                held: Some(AutostartHold::CrashLoop),
                failures: 3,
                next_attempt_after: None,
                waiting: None,
            },
            // Queued and never attempted: the reason is its own.
            AutostartEntryState {
                tag: "sample-3".into(),
                eligible: true,
                last_attempt_at: None,
                last_started_at: None,
                last_trigger: None,
                last_outcome: None,
                held: None,
                failures: 0,
                next_attempt_after: None,
                waiting: Some(AutostartWaitReason::LowMemory),
            },
        ],
    }
}

#[test]
fn the_state_frame_survives_a_round_trip() {
    let frame = a_state_frame();
    let json = serde_json::to_string(&frame).unwrap();
    let back: ServerMsg = serde_json::from_str(&json).unwrap();
    assert_eq!(serde_json::to_string(&back).unwrap(), json);
    match back {
        ServerMsg::SessionAutostartState {
            max,
            stagger_secs,
            waiting,
            entries,
        } => {
            assert_eq!((max, stagger_secs), (30, 3));
            assert_eq!(
                waiting,
                Some(AutostartWaiting {
                    count: 4,
                    reason: AutostartWaitReason::LowMemory
                })
            );
            assert_eq!(entries.len(), 3);
            assert_eq!(entries[2].waiting, Some(AutostartWaitReason::LowMemory));
            assert_eq!(entries[1].held, Some(AutostartHold::CrashLoop));
            assert_eq!(entries[1].failures, 3);
            assert_eq!(entries[0].last_outcome, Some(AutostartOutcome::Started));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_state_frame_is_named_session_autostart_state_on_the_wire() {
    let v = serde_json::to_value(a_state_frame()).unwrap();
    assert_eq!(v["type"], "session_autostart_state");
    assert_eq!(v["waiting"]["reason"], "low_memory");
    assert_eq!(v["entries"][1]["held"], "crash_loop");
    assert_eq!(v["entries"][0]["last_outcome"], "started");
    assert_eq!(v["entries"][0]["last_trigger"], "boot");
}

#[test]
fn a_state_frame_with_nothing_waiting_and_a_never_attempted_focus_omits_what_it_lacks() {
    let frame = ServerMsg::SessionAutostartState {
        max: 30,
        stagger_secs: 3,
        waiting: None,
        entries: vec![AutostartEntryState {
            tag: "sample-1".into(),
            eligible: true,
            last_attempt_at: None,
            last_started_at: None,
            last_trigger: None,
            last_outcome: None,
            held: None,
            failures: 0,
            next_attempt_after: None,
            waiting: None,
        }],
    };
    let v = serde_json::to_value(frame).unwrap();
    assert!(!v.as_object().unwrap().contains_key("waiting"), "{v}");
    let entry = v["entries"][0].as_object().unwrap();
    for key in [
        "last_attempt_at",
        "last_started_at",
        "last_trigger",
        "last_outcome",
        "held",
        "next_attempt_after",
        "waiting",
    ] {
        assert!(
            !entry.contains_key(key),
            "{key} is sent for nothing: {entry:?}"
        );
    }
    assert_eq!(entry["failures"], 0);
    assert_eq!(entry["eligible"], true);
}

#[test]
fn a_state_entry_missing_its_optional_facts_still_decodes() {
    let frame: ServerMsg = serde_json::from_value(json!({
        "type": "session_autostart_state",
        "max": 30,
        "stagger_secs": 3,
        "entries": [{"tag": "sample-1", "eligible": true}]
    }))
    .unwrap();
    match frame {
        ServerMsg::SessionAutostartState {
            waiting, entries, ..
        } => {
            assert_eq!(waiting, None);
            assert_eq!(entries[0].failures, 0);
            assert_eq!(entries[0].last_outcome, None);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_state_frame_with_keys_this_daemon_does_not_know_still_decodes() {
    let frame: ServerMsg = serde_json::from_value(json!({
        "type": "session_autostart_state",
        "max": 30,
        "stagger_secs": 3,
        "future_key": [1],
        "entries": [{"tag": "sample-1", "eligible": true, "future_fact": "x"}]
    }))
    .unwrap();
    assert!(matches!(frame, ServerMsg::SessionAutostartState { .. }));
}

// ── words from a newer peer ──────────────────────────────────────────────────

#[test]
fn an_unknown_waiting_reason_decodes_as_unknown() {
    let r = AutostartWaitReason::deserialize(json!("thermal_throttle")).unwrap();
    assert_eq!(r, AutostartWaitReason::Unknown);
}

#[test]
fn an_unknown_trigger_decodes_as_unknown() {
    let t = AutostartTrigger::deserialize(json!("schedule")).unwrap();
    assert_eq!(t, AutostartTrigger::Unknown);
}

#[test]
fn an_unknown_outcome_decodes_as_unknown() {
    let o = AutostartOutcome::deserialize(json!("quarantined")).unwrap();
    assert_eq!(o, AutostartOutcome::Unknown);
}

#[test]
fn an_unknown_hold_decodes_as_unknown() {
    let h = AutostartHold::deserialize(json!("operator_review")).unwrap();
    assert_eq!(h, AutostartHold::Unknown);
}

#[test]
fn a_whole_frame_from_a_newer_daemon_with_new_words_still_decodes() {
    let frame: ServerMsg = serde_json::from_value(json!({
        "type": "session_autostart_state",
        "max": 30,
        "stagger_secs": 3,
        "waiting": {"count": 2, "reason": "thermal_throttle"},
        "entries": [{
            "tag": "sample-1",
            "eligible": true,
            "last_trigger": "schedule",
            "last_outcome": "quarantined",
            "held": "operator_review"
        }]
    }))
    .unwrap();
    match frame {
        ServerMsg::SessionAutostartState {
            waiting, entries, ..
        } => {
            assert_eq!(waiting.unwrap().reason, AutostartWaitReason::Unknown);
            assert_eq!(entries[0].last_trigger, Some(AutostartTrigger::Unknown));
            assert_eq!(entries[0].last_outcome, Some(AutostartOutcome::Unknown));
            assert_eq!(entries[0].held, Some(AutostartHold::Unknown));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_known_word_is_spelled_in_snake_case() {
    let outcomes = [
        (AutostartOutcome::Started, "started"),
        (AutostartOutcome::AlreadyRunning, "already_running"),
        (AutostartOutcome::DeferredNotReady, "deferred_not_ready"),
        (AutostartOutcome::DeferredLowMemory, "deferred_low_memory"),
        (AutostartOutcome::Floor, "floor"),
        (AutostartOutcome::Limit, "limit"),
        (AutostartOutcome::CrashLoop, "crash_loop"),
        (AutostartOutcome::Failed, "failed"),
        (AutostartOutcome::NotEligible, "not_eligible"),
        (AutostartOutcome::OptedOut, "opted_out"),
        (AutostartOutcome::StoppedByUser, "stopped_by_user"),
    ];
    for (outcome, word) in outcomes {
        assert_eq!(serde_json::to_value(outcome).unwrap(), word);
    }
    let reasons = [
        (AutostartWaitReason::LowMemory, "low_memory"),
        (AutostartWaitReason::Limit, "limit"),
        (AutostartWaitReason::Staggering, "staggering"),
        (AutostartWaitReason::NotReady, "not_ready"),
    ];
    for (reason, word) in reasons {
        assert_eq!(serde_json::to_value(reason).unwrap(), word);
    }
    assert_eq!(
        serde_json::to_value(AutostartTrigger::Boot).unwrap(),
        "boot"
    );
    assert_eq!(
        serde_json::to_value(AutostartTrigger::Notice).unwrap(),
        "notice"
    );
    assert_eq!(
        serde_json::to_value(AutostartTrigger::Sweep).unwrap(),
        "sweep"
    );
    assert_eq!(
        serde_json::to_value(AutostartHold::CrashLoop).unwrap(),
        "crash_loop"
    );
}

#[test]
fn the_daemon_names_its_capability_session_autostart_v1() {
    assert_eq!(FEATURE_SESSION_AUTOSTART, "session_autostart_v1");
}
