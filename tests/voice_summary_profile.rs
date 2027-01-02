//! What `POST /v1/voice/summary` may say (`docs/device-voice.md`): the voice
//! profile is a closed vocabulary. Counts, codes, host labels, and a `name`
//! only where the host is personal. Never a prompt, a command, a question, a
//! PR title, a session's words, or anything from Teri or Fred.
//!
//! Two layers:
//!
//! * the builder (`nostromo::ipc::voice_summary::build`) over a seeded view
//!   (`tests/fixtures/voice/view-seeded.json`): every free-text field a frame
//!   can carry holds a unique `SEED-` marker, and none may survive;
//! * the real route over a real daemon front end (`tests/support/ws_rig.rs`),
//!   with a push engine and without, seeded the same way by satellites and the
//!   primary's own approvals and jobs.
//!
//! And the shape itself: a walker over the serialised JSON that knows every key
//! of every object of the V4 shape and fails on one more.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use nostromo::ipc::devices::Egress;
use nostromo::ipc::protocol::{FocusMeta, ServerMsg};
use nostromo::ipc::voice_summary::{
    build, ItemKind, RegistrySatellite, VoiceSummary, MAX_ITEMS, VOICE_VIEW_FRAMES,
};
use nostromo::push::wire::{AgentClass, PushKind};
use nostromo::push::{VoiceWaiting, VoiceWaitingItem};
use serde_json::{json, Map, Value};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use watch::*;
#[path = "support/watch_waiting.rs"]
mod waiting;

const VOICE: &str = "/v1/voice/summary";

// ── the shape: every key of every object ──────────────────────────────────────

const ROOT_KEYS: &[&str] = &[
    "v",
    "profile",
    "as_of_ms",
    "now",
    "waiting",
    "decisions",
    "badge",
    "complete",
    "not_in_badge",
    "mother",
    "activity",
    "stale_hosts",
    "jobs_current",
    "reviews_current",
];
const GROUP_KEYS: &[&str] = &["count", "items"];
const ITEM_KEYS: &[&str] = &[
    "kind",
    "reason",
    "host",
    "work",
    "agent",
    "name",
    "private",
    "approvals",
    "since_ms",
];
const NOT_IN_BADGE_KEYS: &[&str] = &["problems", "private"];
const MOTHER_KEYS: &[&str] = &["running", "queued", "held", "failed_today"];
const JOB_KEYS: &[&str] = &["host", "work", "name", "reason", "since_ms"];
const ACTIVITY_KEYS: &[&str] = &["sessions_working", "mother_running"];
const STALE_KEYS: &[&str] = &["host", "work", "last_seen_ms"];
const KINDS: &[&str] = &[
    "approval",
    "session_problem",
    "mother_job",
    "review",
    "decision",
];
const AGENTS: &[&str] = &["mother", "perri", "claudia", "other"];

fn object<'a>(v: &'a Value, what: &str) -> &'a Map<String, Value> {
    v.as_object()
        .unwrap_or_else(|| panic!("{what} is not an object: {v}"))
}

fn only_keys(v: &Value, allowed: &[&str], what: &str) {
    for key in object(v, what).keys() {
        assert!(
            allowed.contains(&key.as_str()),
            "{what} has a key `{key}` that is not on the voice allowlist: {v}"
        );
    }
}

fn is_code(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
}

fn number(v: &Value, key: &str, what: &str) {
    assert!(v[key].is_number(), "{what}.{key} is not a number: {v}");
}

fn check_group(v: &Value, what: &str, item: fn(&Value, &str)) {
    only_keys(v, GROUP_KEYS, what);
    number(v, "count", what);
    let items = v["items"]
        .as_array()
        .unwrap_or_else(|| panic!("{what}.items is not an array"));
    assert!(
        items.len() as u64 <= v["count"].as_u64().unwrap(),
        "{what} lists more than it counts"
    );
    for (n, i) in items.iter().enumerate() {
        item(i, &format!("{what}.items[{n}]"));
    }
}

fn check_item(v: &Value, what: &str) {
    only_keys(v, ITEM_KEYS, what);
    assert!(
        KINDS.contains(&v["kind"].as_str().unwrap_or("?")),
        "{what}: {v}"
    );
    assert!(is_code(v["reason"].as_str().unwrap_or("")), "{what}: {v}");
    assert!(v["work"].is_boolean(), "{what}: {v}");
    check_free_text_fields(v, what);
    if let Some(agent) = v.get("agent") {
        assert!(
            AGENTS.contains(&agent.as_str().unwrap_or("?")),
            "{what}: {v}"
        );
    }
    if let Some(p) = v.get("private") {
        assert_eq!(p, &json!(true), "{what}: `private` is only ever true: {v}");
        for gone in ["host", "agent", "name"] {
            assert!(
                v.get(gone).is_none(),
                "{what}: a private item has `{gone}`: {v}"
            );
        }
    }
    if v["work"] == json!(true) {
        for gone in ["name", "agent"] {
            assert!(
                v.get(gone).is_none(),
                "{what}: a work item has `{gone}`: {v}"
            );
        }
    }
    if v["kind"] == json!("decision") || v["kind"] == json!("review") {
        assert!(v.get("name").is_none(), "{what}: {v}");
    }
    for n in ["approvals", "since_ms"] {
        if let Some(x) = v.get(n) {
            assert!(x.is_number(), "{what}.{n}: {v}");
        }
    }
}

/// `name` and `host` are the only free text; both strings, both bounded.
fn check_free_text_fields(v: &Value, what: &str) {
    for key in ["name", "host"] {
        if let Some(s) = v.get(key) {
            let s = s
                .as_str()
                .unwrap_or_else(|| panic!("{what}.{key} is not a string: {v}"));
            assert!(!s.is_empty(), "{what}.{key} is empty");
            assert!(s.chars().count() <= 60, "{what}.{key} is long: {s}");
            assert!(!s.contains('\n'), "{what}.{key} is not one line");
        }
    }
}

fn check_job(v: &Value, what: &str) {
    only_keys(v, JOB_KEYS, what);
    assert!(v["host"].is_string(), "{what}: {v}");
    assert!(v["work"].is_boolean(), "{what}: {v}");
    assert!(is_code(v["reason"].as_str().unwrap_or("")), "{what}: {v}");
    check_free_text_fields(v, what);
    if v["work"] == json!(true) {
        assert!(
            v.get("name").is_none(),
            "{what}: a work job has a name: {v}"
        );
    }
    if let Some(x) = v.get("since_ms") {
        assert!(x.is_number(), "{what}: {v}");
    }
}

/// The whole V4 shape. Panics on any key not named, any non-closed value in a
/// field that must be a code, and the rules a work or private item keeps.
fn assert_voice_shape(body: &Value) {
    only_keys(body, ROOT_KEYS, "the response");
    assert_eq!(body["v"], 1);
    assert_eq!(body["profile"], "voice");
    number(body, "as_of_ms", "the response");
    for flag in ["jobs_current", "reviews_current"] {
        assert!(body[flag].is_boolean(), "{flag} is not a bool: {body}");
    }
    for g in ["now", "waiting", "decisions"] {
        check_group(&body[g], g, check_item);
    }
    assert!(
        body["badge"].is_null() || body["badge"].is_number(),
        "badge: {body}"
    );
    assert!(
        body.get("badge").is_some(),
        "badge is present even when null"
    );
    let nib = &body["not_in_badge"];
    only_keys(nib, NOT_IN_BADGE_KEYS, "not_in_badge");
    number(nib, "problems", "not_in_badge");
    number(nib, "private", "not_in_badge");
    let mother = &body["mother"];
    only_keys(mother, MOTHER_KEYS, "mother");
    number(mother, "running", "mother");
    number(mother, "queued", "mother");
    check_group(&mother["held"], "mother.held", check_job);
    check_group(&mother["failed_today"], "mother.failed_today", check_job);
    let act = &body["activity"];
    only_keys(act, ACTIVITY_KEYS, "activity");
    number(act, "sessions_working", "activity");
    number(act, "mother_running", "activity");
    for (n, h) in body["stale_hosts"]
        .as_array()
        .expect("stale_hosts is an array")
        .iter()
        .enumerate()
    {
        let what = format!("stale_hosts[{n}]");
        only_keys(h, STALE_KEYS, &what);
        assert!(h["host"].is_string(), "{what}: {h}");
        assert!(h["work"].is_boolean(), "{what}: {h}");
        if let Some(x) = h.get("last_seen_ms") {
            assert!(x.is_number(), "{what}: {h}");
        }
    }
}

fn golden() -> Value {
    serde_json::from_str(include_str!("fixtures/voice/summary-response.json"))
        .expect("summary-response.json")
}

/// Mutation: a field added to `VoiceSummary`, `Item`, `Job`, `Group`,
/// `MotherSummary`, `Activity`, `StaleHost` or `NotInBadge` and not to the
/// allowlist above is caught by every test that walks a response.
#[test]
fn the_shape_walker_rejects_one_more_key_at_every_level() {
    let base = golden();
    assert_voice_shape(&base); // control: the golden is on the allowlist
    type Mutation = Box<dyn Fn(&mut Value)>;
    fn boxed(f: impl Fn(&mut Value) + 'static) -> Mutation {
        Box::new(f)
    }
    let at: Vec<(&str, Mutation)> = vec![
        ("root", boxed(|v: &mut Value| v["extra"] = json!(1))),
        ("group", boxed(|v: &mut Value| v["now"]["extra"] = json!(1))),
        (
            "now item",
            boxed(|v: &mut Value| v["now"]["items"][0]["command"] = json!("x")),
        ),
        (
            "private item",
            boxed(|v: &mut Value| v["now"]["items"][1]["text"] = json!("x")),
        ),
        (
            "decision item",
            boxed(|v: &mut Value| v["decisions"]["items"][0]["prompt"] = json!("x")),
        ),
        (
            "not_in_badge",
            boxed(|v: &mut Value| v["not_in_badge"]["x"] = json!(1)),
        ),
        ("mother", boxed(|v: &mut Value| v["mother"]["x"] = json!(1))),
        (
            "held job",
            boxed(|v: &mut Value| v["mother"]["held"]["items"][0]["question"] = json!("x")),
        ),
        (
            "failed job",
            boxed(|v: &mut Value| v["mother"]["failed_today"]["items"][0]["notes"] = json!("x")),
        ),
        (
            "activity",
            boxed(|v: &mut Value| v["activity"]["x"] = json!(1)),
        ),
        (
            "stale host",
            boxed(|v: &mut Value| v["stale_hosts"][0]["token"] = json!("x")),
        ),
    ];
    for (what, mutate) in at {
        let mut v = base.clone();
        mutate(&mut v);
        let caught = std::panic::catch_unwind(|| assert_voice_shape(&v)).is_err();
        assert!(caught, "an extra key at {what} was not caught");
    }
    // And the values: a work item with a name, a private item with a host, a
    // free-text reason.
    for (what, mutate) in [
        (
            "a work item with a name",
            boxed(|v: &mut Value| v["waiting"]["items"][0]["name"] = json!("x")),
        ),
        (
            "a private item with a host",
            boxed(|v: &mut Value| v["now"]["items"][1]["host"] = json!("kobe")),
        ),
        (
            "a reason that is a sentence",
            boxed(|v: &mut Value| v["now"]["items"][0]["reason"] = json!("Needs your approval")),
        ),
        (
            "a decision with a name",
            boxed(|v: &mut Value| v["decisions"]["items"][0]["name"] = json!("x")),
        ),
        (
            "an agent outside the closed set",
            boxed(|v: &mut Value| v["now"]["items"][0]["agent"] = json!("fred")),
        ),
    ] {
        let mut v = base.clone();
        mutate(&mut v);
        let caught = std::panic::catch_unwind(|| assert_voice_shape(&v)).is_err();
        assert!(caught, "{what} was not caught");
    }
}

/// Mutation: a serde rename, a dropped `skip_serializing_if`, a field's type
/// changed: the golden no longer round-trips through the real type.
#[test]
fn the_golden_response_round_trips_through_the_real_type() {
    let golden = golden();
    let typed: VoiceSummary = serde_json::from_value(golden.clone()).expect("a VoiceSummary");
    assert_eq!(serde_json::to_value(&typed).unwrap(), golden);
    // And it is a summary that meets its own identity: now + waiting +
    // decisions = badge + not_in_badge.problems + not_in_badge.private.
    assert_eq!(
        typed.now.count + typed.waiting.count + typed.decisions.count,
        typed.badge.unwrap() as usize + typed.not_in_badge.problems + typed.not_in_badge.private
    );
    // Its two now items: one personal approval, one private.
    assert_eq!(typed.now.items[0].kind, ItemKind::Approval);
    assert_eq!(typed.now.items[0].name.as_deref(), Some("PORT-12"));
    assert_eq!(typed.now.items[0].agent.as_deref(), Some("claudia"));
    assert_eq!(typed.now.items[1].private, Some(true));
    assert_eq!(typed.waiting.items[0].name, None, "a work host's job");
    assert!(typed.waiting.items[0].work);
    assert_eq!(typed.decisions.items[0].agent.as_deref(), Some("perri"));
    assert_eq!(typed.decisions.items[0].name, None);
}

// ── the builder over a seeded view ────────────────────────────────────────────

fn seeded() -> Value {
    serde_json::from_str(include_str!("fixtures/voice/view-seeded.json")).expect("view-seeded.json")
}

fn static_reason(r: &str) -> &'static str {
    match r {
        "user" => "user",
        "adherence_blocked" => "adherence_blocked",
        "operator_hold" => "operator_hold",
        "cost_cap" => "cost_cap",
        "pipeline_blocked" => "pipeline_blocked",
        "needs_you" => "needs_you",
        other => panic!("a reason the fixture should not use: {other}"),
    }
}

fn waiting_of(fixture: &Value) -> VoiceWaiting {
    let w = &fixture["waiting"];
    VoiceWaiting {
        badge: w["badge"].as_u64().unwrap() as u32,
        reviews_current: true,
        withheld_sensitive_approvals: w["withheld_sensitive_approvals"].as_u64().unwrap() as usize,
        items: w["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| VoiceWaitingItem {
                kind: serde_json::from_value::<PushKind>(i["kind"].clone()).unwrap(),
                host: i["host"].as_str().unwrap().into(),
                agent: i
                    .get("agent")
                    .map(|a| serde_json::from_value::<AgentClass>(a.clone()).unwrap()),
                since: i
                    .get("since")
                    .map(|s| s.as_str().unwrap().parse::<DateTime<Utc>>().unwrap()),
                approvals: i["approvals"].as_u64().unwrap_or(0) as u32,
                reason: i["reason"].as_str().map(static_reason),
                join: i["join"].as_str().map(str::to_string),
                sensitive: i["sensitive"].as_bool().unwrap_or(false),
            })
            .collect(),
    }
}

fn registry_of(fixture: &Value) -> Vec<RegistrySatellite> {
    fixture["registry"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| RegistrySatellite {
            host: r["host"].as_str().unwrap().into(),
            last_seen: r["last_seen"]
                .as_str()
                .map(|s| s.parse::<DateTime<Utc>>().unwrap()),
            work: r["work"].as_bool().unwrap(),
        })
        .collect()
}

fn built_from_seeded(waiting: Option<VoiceWaiting>) -> (VoiceSummary, Value) {
    let f = seeded();
    let view: Vec<Value> = f["view"].as_array().unwrap().clone();
    let s = build(
        &view,
        waiting,
        &registry_of(&f),
        f["local_host"].as_str().unwrap(),
        Some(f["day_start_ms"].as_i64().unwrap()),
        f["now"].as_str().unwrap().parse().unwrap(),
    );
    (s, f)
}

fn markers(f: &Value) -> Vec<String> {
    f["never"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m.as_str().unwrap().to_string())
        .collect()
}

/// Mutation: any frame key read that is not on the contract (a prompt, a
/// choice label, a question, notes, a plan path, a PR title, a summary, a
/// failure reason, a command, a message), any frame type read outside the
/// allowlist, a work host's title or label used as a name.
#[test]
fn a_seeded_view_leaks_none_of_its_free_text_whichever_way_it_is_built() {
    for engine in [true, false] {
        let f = seeded();
        let raw = serde_json::to_string(&f["view"]).unwrap();
        let never = markers(&f);
        assert!(never.len() >= 20, "control: the fixture seeds many fields");
        for m in &never {
            assert!(raw.contains(m.as_str()), "control: {m} is in the view");
        }
        let (s, _) = built_from_seeded(engine.then(|| waiting_of(&f)));
        let text = serde_json::to_string(&s).unwrap();
        for m in &never {
            assert!(
                !text.contains(m.as_str()),
                "engine={engine}: the response carries {m}: {text}"
            );
        }
        // Nor any `SEED-` at all: a marker never in the list is a leak too.
        assert!(!text.contains("SEED-"), "engine={engine}: {text}");
        assert_voice_shape(&serde_json::to_value(&s).unwrap());
    }
}

#[test]
fn a_seeded_view_gives_the_counts_the_estate_holds_and_they_add_up() {
    let f = seeded();
    let (s, _) = built_from_seeded(Some(waiting_of(&f)));
    assert_eq!(s.badge, Some(8));
    assert_eq!(
        (s.not_in_badge.problems, s.not_in_badge.private),
        (2, 1),
        "two sessions with a problem (one on a work host); one withheld approval"
    );
    // now: two approvals, two problem sessions, one private approval.
    assert_eq!(s.now.count, 5, "{s:#?}");
    // waiting: two Mother items and a review. decisions: three, two private.
    assert_eq!(s.waiting.count, 3, "{s:#?}");
    assert_eq!(s.decisions.count, 3, "{s:#?}");
    assert_eq!(
        s.now.count + s.waiting.count + s.decisions.count,
        8 + 2 + 1,
        "badge + problems + private"
    );
    assert!(
        s.now.items.len() + s.waiting.items.len() + s.decisions.items.len() <= MAX_ITEMS,
        "{s:#?}"
    );
    // Decisions are never in `now`.
    assert!(s.now.items.iter().all(|i| i.kind != ItemKind::Decision));
    assert!(s
        .decisions
        .items
        .iter()
        .all(|i| i.kind == ItemKind::Decision));
}

#[test]
fn a_seeded_work_host_item_has_no_name_and_no_agent_and_a_personal_one_is_named() {
    let f = seeded();
    let (s, _) = built_from_seeded(Some(waiting_of(&f)));
    let all: Vec<&nostromo::ipc::voice_summary::Item> = s
        .now
        .items
        .iter()
        .chain(&s.waiting.items)
        .chain(&s.decisions.items)
        .collect();
    let on_wk: Vec<_> = all
        .iter()
        .filter(|i| i.host.as_deref() == Some("wk"))
        .collect();
    assert_eq!(
        on_wk.len(),
        3,
        "approval, problem session, held job on wk: {s:#?}"
    );
    for i in on_wk {
        assert!(i.work, "{i:?}");
        assert_eq!(
            (i.name.as_deref(), i.agent.as_deref()),
            (None, None),
            "{i:?}"
        );
    }
    let approval = s
        .now
        .items
        .iter()
        .find(|i| i.host.as_deref() == Some("kobe") && i.kind == ItemKind::Approval)
        .expect("kobe's approval");
    assert!(!approval.work);
    assert_eq!(approval.name.as_deref(), Some("PORT-12"));
    assert_eq!(approval.agent.as_deref(), Some("claudia"));
    assert_eq!(approval.approvals, Some(2));
    let problem = s
        .now
        .items
        .iter()
        .find(|i| i.kind == ItemKind::SessionProblem && i.host.as_deref() == Some("kobe"))
        .expect("kobe's crashed session");
    assert_eq!(problem.reason, "crashed");
    assert_eq!(problem.name.as_deref(), Some("EXPORT-3"));
    // Every `name` in the response is one a personal host may be called.
    let names: BTreeSet<String> = all
        .iter()
        .filter_map(|i| i.name.clone())
        .chain(
            s.mother
                .held
                .items
                .iter()
                .chain(&s.mother.failed_today.items)
                .filter_map(|j| j.name.clone()),
        )
        .collect();
    let want: BTreeSet<String> = [
        "PORT-12",
        "EXPORT-3",
        "Port the importer",
        "Port the exporter",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(names, want);
}

/// Mutation: a private item given a host, an agent or a name; a Fred or Teri
/// decision left out of `decisions` or out of the count; the withheld
/// approval left out of `now`.
#[test]
fn a_sensitive_approval_and_a_fred_or_teri_decision_are_private_items_and_are_counted() {
    let f = seeded();
    let (s, _) = built_from_seeded(Some(waiting_of(&f)));
    let private_now: Vec<_> = s
        .now
        .items
        .iter()
        .filter(|i| i.private == Some(true))
        .collect();
    assert_eq!(private_now.len(), 1, "{s:#?}");
    let p = private_now[0];
    assert_eq!(p.kind, ItemKind::Approval);
    assert_eq!(p.reason, "approval");
    assert_eq!(
        (p.host.as_deref(), p.agent.as_deref(), p.name.as_deref()),
        (None, None, None)
    );
    assert!(s.now.count >= 1, "it is counted in now.count");

    let private_decisions: Vec<_> = s
        .decisions
        .items
        .iter()
        .filter(|i| i.private == Some(true))
        .collect();
    assert_eq!(
        private_decisions.len(),
        2,
        "one for Fred, one for Teri: {s:#?}"
    );
    for d in private_decisions {
        assert_eq!(d.kind, ItemKind::Decision);
        assert_eq!(
            (d.host.as_deref(), d.agent.as_deref(), d.name.as_deref()),
            (None, None, None)
        );
    }
    let open_public: Vec<_> = s
        .decisions
        .items
        .iter()
        .filter(|i| i.private != Some(true))
        .collect();
    assert_eq!(open_public.len(), 1);
    assert_eq!(open_public[0].agent.as_deref(), Some("perri"));
    assert_eq!(open_public[0].name, None);
}

#[test]
fn a_seeded_view_counts_mother_over_every_host_and_failed_today_starts_at_the_day_start() {
    let f = seeded();
    let (s, _) = built_from_seeded(Some(waiting_of(&f)));
    assert_eq!((s.mother.running, s.mother.queued), (2, 1), "{s:#?}");
    assert_eq!(s.mother.held.count, 2);
    assert_eq!(
        s.mother.failed_today.count, 1,
        "the failure 1 ms before the day started is not today's: {s:#?}"
    );
    let held: Vec<(&str, bool, Option<&str>, &str)> = s
        .mother
        .held
        .items
        .iter()
        .map(|j| {
            (
                j.host.as_str(),
                j.work,
                j.name.as_deref(),
                j.reason.as_str(),
            )
        })
        .collect();
    assert_eq!(
        held,
        vec![
            ("wk", true, None, "cost_cap"),
            ("kobe", false, Some("Port the importer"), "user")
        ],
        "longest held first; a work host's job has no name"
    );
    assert_eq!(
        s.mother.failed_today.items[0].name.as_deref(),
        Some("Port the exporter")
    );
    assert_eq!(s.activity.mother_running, 2);
    assert_eq!(s.activity.sessions_working, 3);
    let mut stale: Vec<(String, bool, Option<i64>)> = s
        .stale_hosts
        .iter()
        .map(|h| (h.host.clone(), h.work, h.last_seen_ms))
        .collect();
    stale.sort();
    assert_eq!(
        stale,
        vec![
            ("oslo".to_string(), false, Some(1_797_235_200_000)),
            ("wk-old".to_string(), true, None)
        ]
    );
}

#[test]
fn the_view_frames_the_builder_reads_are_the_documented_allowlist() {
    let mut read: Vec<&str> = VOICE_VIEW_FRAMES.to_vec();
    read.sort_unstable();
    assert_eq!(
        read,
        [
            "approval_pending",
            "decision_request",
            "decision_resolved",
            "focus_list_resp",
            "focus_registry_updated",
            "hosts",
            "mother_jobs",
            "session_list_resp",
        ]
    );
    // Never a frame that carries a transcript, a command or a title.
    for never in [
        "session_turns",
        "session_turn_delta",
        "pane_content",
        "approval_card",
        "session_approval_card",
        "perri_queue",
        "push_waiting",
        "push_detail",
        "fred_state",
        "slack_state",
    ] {
        assert!(!VOICE_VIEW_FRAMES.contains(&never), "{never}");
    }
}

// ── the real route ────────────────────────────────────────────────────────────

fn from_json(v: Value) -> ServerMsg {
    serde_json::from_value(v).expect("a ServerMsg")
}

fn focus_meta(tag: &str, label: &str, summary: &str, path: &str) -> FocusMeta {
    serde_json::from_value(json!({
        "tag": tag, "agent_name": "cody", "display_name": "Cody in Project One",
        "project_name": "Project One", "org": "someone-personal", "is_built_in": false, "label": label,
        "session_summary": summary, "project_path": path,
    }))
    .expect("a FocusMeta")
}

fn seeded_job(id: &str, title: &str, reason: &str, seed: &str) -> Value {
    json!({
        "id": id, "state": "awaiting", "title": title, "paused_reason": reason,
        "question": format!("{seed}-Q which database?"),
        "adherence_notes": format!("{seed}-ADH the diff touches billing"),
        "plan_path": format!("/home/{seed}-PLAN/plan.md"),
        "activity": "gate_hold",
    })
}

fn strip_clock(mut body: Value) -> Value {
    body.as_object_mut().unwrap().remove("as_of_ms");
    body
}

async fn voice_body(port: u16, token: &str, request: &str) -> Value {
    let resp = exchange(port, &post(VOICE, Some(token), request)).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    assert_voice_shape(&body);
    body
}

/// Wait until what `token`'s phone is replayed satisfies `done`.
async fn wait_for_view(rig: &Rig, token: &str, what: &str, done: impl Fn(&[Value]) -> bool) {
    let start = Instant::now();
    loop {
        let frames = phone_connect_replay(rig, token).await;
        if done(&frames) {
            return;
        }
        assert!(
            start.elapsed() < READ_TIMEOUT,
            "the primary never replayed {what}: {:?}",
            frames
                .iter()
                .map(|f| format!("{}@{}", f["type"], f["host"]))
                .collect::<Vec<_>>()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn has_frame(frames: &[Value], ty: &str, host: &str) -> bool {
    frames.iter().any(|f| f["type"] == ty && f["host"] == host)
}

/// A primary with the push engine; a personal satellite `kobe` and a work one
/// `wk`, each holding an approval a device may answer, a Mother job asking a
/// question, an open decision and a session with a problem, all seeded with
/// markers; an Act phone both accept, and a plain phone.
struct Estate {
    rig: Rig,
    engine: std::sync::Arc<nostromo::push::PushEngine>,
    _kobe: RawSat,
    _wk: RawSat,
    act: ActPhone,
    plain: Minted,
}

const SEED_DEC: &str = "SEED-DEC-41c2";
const SEEDS: &[&str] = &[
    "SEED-DEC-41c2",
    "SEED-OPT-9a9a",
    "SEED-PK-Q",
    "SEED-PK-ADH",
    "SEED-PK-PLAN",
    "SEED-WK-Q",
    "SEED-WK-ADH",
    "SEED-WK-PLAN",
    "SEED-SUM-a1b2",
    "SEED-PATH-5f5f",
    "SEED-WKTITLE-1b2c",
    "SEED-WKLABEL-5e6f",
    "SEED-FRED-subject-2f2f",
    "SEED-TERI-todo-8c8c",
    "SEED-CMD-7f3a",
];

async fn estate() -> Estate {
    let rig = Rig::new().await;
    let engine = waiting::start_engine(&rig);
    let mut kobe = RawSat::connect(&rig, waiting::SAT, Egress::Personal).await;
    let mut wk = RawSat::connect(&rig, waiting::WORK_SAT, Egress::Work).await;
    let act = act_phone(&rig, "Act iPhone");
    let plain = rig.mint_device("Plain iPhone");
    waiting::register_for_push(&engine, &act.minted.device_id);
    waiting::register_for_push(&engine, &plain.device_id);

    // A personal satellite publishes a focus in the shape the network filter
    // leaves alone (no label, summary or path): anything else is not admitted.
    kobe.publish(ServerMsg::FocusRegistryUpdated {
        focuses: vec![serde_json::from_value(json!({
            "tag": waiting::TAG, "display_name": "Cody in Project One", "agent_name": "cody",
            "project_name": "Project One", "org": "someone-personal", "is_built_in": false,
        }))
        .expect("a FocusMeta")],
        host: Some("kobe".into()),
    })
    .await;
    wk.publish(ServerMsg::FocusRegistryUpdated {
        focuses: vec![focus_meta(
            "wk-appr",
            "SEED-WKLABEL-5e6f",
            "SEED-WKTITLE-1b2c summary",
            "/work/SEED-PATH-5f5f",
        )],
        host: Some("wk".into()),
    })
    .await;
    waiting::accepts(&rig, &mut kobe, &[act.minted.device_id.as_str()]).await;

    kobe.publish(from_json(json!({
        "type": "mother_jobs", "host": "kobe",
        "jobs": [seeded_job("job-1", "Port the importer", "user", "SEED-PK")],
    })))
    .await;
    wk.publish(from_json(json!({
        "type": "mother_jobs", "host": "wk",
        "jobs": [seeded_job("job-w", "SEED-WKTITLE-1b2c", "cost_cap", "SEED-WK")],
    })))
    .await;
    waiting::holds_approval(&mut kobe, waiting::TAG, 2).await;
    waiting::holds_approval(&mut wk, "wk-appr", 1).await;
    kobe.publish(from_json(json!({
        "type": "decision_request", "tag": "claudia", "request_id": "req-open",
        "prompt": format!("{SEED_DEC} which one?"), "host": "kobe",
        "agent_class": "perri",
        "choices": [{"id": "a", "label": "SEED-OPT-9a9a one", "is_default": true},
                    {"id": "b", "label": "SEED-OPT-9a9a two", "is_default": false}],
    })))
    .await;
    kobe.publish(from_json(json!({
        "type": "session_list_resp", "host": "kobe",
        "sessions": [{"tag": "cody-2", "agent_name": "cody", "view_name": "Cody",
                      "session_id": null, "alive": false, "remote_control": false,
                      "state": "crashed", "last_problem": "crashed"}],
    })))
    .await;
    wk.publish(from_json(json!({
        "type": "session_list_resp", "host": "wk",
        "sessions": [{"tag": "w-1", "agent_name": "cody", "view_name": "Cody",
                      "session_id": null, "alive": true, "remote_control": false,
                      "state": "idle", "last_problem": "turn_error"}],
    })))
    .await;

    wait_for_view(&rig, &plain.token, "the two hosts' state", |frames| {
        has_frame(frames, "approval_pending", "kobe")
            && has_frame(frames, "mother_jobs", "kobe")
            && has_frame(frames, "focus_registry_updated", "kobe")
    })
    .await;
    waiting::wait_for_items(&engine, &act.minted.device_id, 2).await;
    Estate {
        rig,
        engine,
        _kobe: kobe,
        _wk: wk,
        act,
        plain,
    }
}

/// Mutation: any field of the view or the waiting list copied into the
/// response that is not on the contract, over the real route with the push
/// engine on.
#[tokio::test]
async fn the_real_route_over_a_seeded_estate_speaks_none_of_it() {
    let e = estate().await;
    // Control: the phone's own view holds the decision's words (so their absence
    // from the summary is the profile's doing, not the estate's).
    let replay =
        serde_json::to_string(&phone_connect_replay(&e.rig, &e.plain.token).await).unwrap();
    assert!(replay.contains("SEED-PK-Q"), "control: {replay}");

    for (who, token) in [("act", &e.act.minted.token), ("plain", &e.plain.token)] {
        let resp = exchange(e.rig.ws_port, &post(VOICE, Some(token), "{}")).await;
        assert_eq!(resp.status, 200, "{who}: {}", resp.text());
        let text = resp.text();
        for seed in SEEDS {
            assert!(
                !text.contains(seed),
                "{who}: the summary carries {seed}: {text}"
            );
        }
        assert!(!text.contains("SEED-"), "{who}: {text}");
        for secret in [
            token.as_str(),
            e.act.minted.device_id.as_str(),
            e.plain.device_id.as_str(),
        ] {
            assert!(
                !text.contains(secret),
                "{who}: an id or token is in the summary"
            );
        }
        assert_voice_shape(&resp.json());
    }
}

#[tokio::test]
async fn the_real_route_gives_a_phone_that_may_answer_its_approvals_as_named_now_items() {
    let e = estate().await;
    let body = voice_body(e.rig.ws_port, &e.act.minted.token, "{}").await;
    let badge = body["badge"].as_u64().expect("an engine gives a badge");
    let sum = |g: &str| body[g]["count"].as_u64().unwrap();
    assert_eq!(
        sum("now") + sum("waiting") + sum("decisions"),
        badge
            + body["not_in_badge"]["problems"].as_u64().unwrap()
            + body["not_in_badge"]["private"].as_u64().unwrap(),
        "{body}"
    );
    let now = body["now"]["items"].as_array().unwrap();
    let kobe = now
        .iter()
        .find(|i| i["host"] == "kobe" && i["kind"] == "approval")
        .unwrap_or_else(|| panic!("kobe's approval: {body}"));
    assert_eq!(kobe["name"], "Claudia in Project One");
    assert_eq!(kobe["approvals"], 2);
    assert_eq!(kobe["work"], false);
    assert_eq!(kobe["agent"], "claudia");
    // (A work host's approval and a satellite's session list never reach a
    // phone's view through this rig; the unit tests cover work items and
    // problem sessions over a canned view.)
    assert_eq!(body["not_in_badge"]["problems"], 0);
    // Decisions are in `decisions`, with the agent and no name.
    let decisions = body["decisions"]["items"].as_array().unwrap();
    assert_eq!(decisions.len(), 1, "{body}");
    assert_eq!(decisions[0]["agent"], "perri");
    assert!(decisions[0].get("name").is_none());
    assert!(now.iter().all(|i| i["kind"] != "decision"));
    // Mother's own count reads the view.
    assert_eq!(body["mother"]["held"]["count"], 1, "{body}");
}

/// Criterion 11: a phone that holds Act (and whose hosts accept it) is told
/// nothing more, in no more fields, than one that does not; and no body the
/// request carries widens the profile.
#[tokio::test]
async fn a_phone_that_holds_act_gets_the_same_shape_and_no_more_words_than_one_that_does_not() {
    let e = estate().await;
    let act = voice_body(e.rig.ws_port, &e.act.minted.token, "{}").await;
    let plain = voice_body(e.rig.ws_port, &e.plain.token, "{}").await;
    for g in ["mother", "activity", "stale_hosts"] {
        assert_eq!(act[g], plain[g], "{g}: Act changes what is said");
    }
    // What differs is what the device may answer: its approvals are counted.
    assert!(
        act["now"]["count"].as_u64() >= plain["now"]["count"].as_u64(),
        "{act} vs {plain}"
    );
    for body in [&act, &plain] {
        let text = body.to_string();
        for seed in SEEDS {
            assert!(!text.contains(seed), "{seed}");
        }
    }
    let _ = &e.engine;
}

/// Mutation: any key of the request body read to widen the profile
/// (`profile`, `include_text`, `v`, anything).
#[tokio::test]
async fn no_key_in_the_request_widens_the_profile() {
    let e = estate().await;
    let token = &e.act.minted.token;
    let base = strip_clock(voice_body(e.rig.ws_port, token, "{}").await);
    for body in [
        json!({"profile": "full"}),
        json!({"include_text": true}),
        json!({"v": 2, "profile": "everything", "include_text": true, "names": "all"}),
        json!({"fields": ["prompt", "question", "command"], "work": true}),
    ] {
        let got = strip_clock(voice_body(e.rig.ws_port, token, &body.to_string()).await);
        assert_eq!(got, base, "{body}");
        assert!(!got.to_string().contains("SEED-"), "{body}");
    }
}

// ── without a push engine ─────────────────────────────────────────────────────

/// Mutation: a work host's frames, a satellite's decision text, the primary's
/// own approval command or Mother job notes read into the response; a Fred
/// decision named; `badge` 0 instead of null with no engine.
#[tokio::test]
async fn without_a_push_engine_the_badge_is_null_and_the_view_alone_gives_the_groups() {
    let rig = Rig::new().await;
    assert!(rig.server.hub_slot().push().is_none(), "control: no engine");
    let mut kobe = RawSat::connect(&rig, "kobe", Egress::Personal).await;
    let phone = rig.mint_device("iPhone");

    // The satellite: a focus, an approval, a Mother job with a question and
    // an open decision from each of Perri, Fred and Teri.
    kobe.publish(ServerMsg::FocusRegistryUpdated {
        // Only a focus the network filter leaves alone is admitted from a host.
        focuses: vec![serde_json::from_value(json!({
            "tag": "cody-1", "display_name": "Cody in Project One", "agent_name": "cody",
            "project_name": "Project One", "org": "someone-personal", "is_built_in": false,
        }))
        .expect("a FocusMeta")],
        host: Some("kobe".into()),
    })
    .await;
    waiting::holds_approval(&mut kobe, "cody-1", 2).await;
    kobe.publish(from_json(json!({
        "type": "mother_jobs", "host": "kobe",
        "jobs": [seeded_job("job-1", "Port the importer", "user", "SEED-PK")],
    })))
    .await;
    for (id, agent, prompt) in [
        ("r-perri", "perri", SEED_DEC),
        ("r-fred", "fred", "SEED-FRED-subject-2f2f"),
        ("r-teri", "teri", "SEED-TERI-todo-8c8c"),
    ] {
        kobe.publish(from_json(json!({
            "type": "decision_request", "tag": "claudia", "request_id": id, "host": "kobe",
            "prompt": prompt, "agent_class": agent,
            "choices": [{"id": "a", "label": "SEED-OPT-9a9a", "is_default": true}],
        })))
        .await;
    }

    // The primary: a held approval whose command carries a marker, and a job.
    rig.session_mgr
        .lock()
        .unwrap()
        .set_focus_registry(vec![focus("own-1", Some("OWN-1"), Some("/SEED/own"))]);
    let primary = PrimaryState::wire(&rig);
    primary.hold("own-1", "echo SEED-CMD-7f3a").await;
    primary.hold("own-1", "echo SEED-CMD-7f3a again").await;
    primary.publish_jobs(
        &rig,
        vec![serde_json::from_value(seeded_job("own-job", "Own job", "user", "SEED-OWN")).unwrap()],
    );

    wait_for_view(&rig, &phone.token, "the satellite's decisions", |frames| {
        has_frame(frames, "approval_pending", "kobe") && has_frame(frames, "mother_jobs", "kobe")
    })
    .await;

    let resp = exchange(rig.ws_port, &post(VOICE, Some(&phone.token), "{}")).await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let text = resp.text();
    assert!(!text.contains("SEED-"), "{text}");
    let body = resp.json();
    assert_voice_shape(&body);
    assert!(body["badge"].is_null(), "no engine, no badge: {body}");
    assert_eq!(body["not_in_badge"], json!({"problems": 0, "private": 0}));
    // Approvals: the satellite's focus (the primary's own is not in a device's
    // view without the push engine).
    assert_eq!(body["now"]["count"], 1, "{body}");
    assert!(body["now"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["host"] == "kobe"
            && i["name"] == "A session in Project One"
            && i["approvals"] == 2));
    // (A satellite's decision is not part of a phone's replay, so the
    // decisions group is built from decision frames in the unit tests.)
    assert!(body["now"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["kind"] != "decision"));
    // Held Mother jobs wait for the operator: the satellite's and the primary's.
    assert_eq!(body["waiting"]["count"], 2, "{body}");
    assert!(
        body["waiting"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["kind"] == "mother_job"),
        "reviews are absent without an engine: {body}"
    );
}

// ── no side effects (V5) ──────────────────────────────────────────────────────

/// The text of `async fn voice_summary` in `src/ipc/watch_http.rs`, without
/// comments.
fn voice_fn_source() -> String {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/ipc/watch_http.rs");
    let src = std::fs::read_to_string(path).expect("watch_http.rs");
    let start = src
        .find("async fn voice_summary(")
        .expect("`async fn voice_summary` in watch_http.rs");
    let rest = &src[start..];
    let end = rest
        .find("// ── addresses")
        .expect("the section after the voice summary function");
    rest[..end]
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Mutation: the route calls `waiting_at` or `waiting_for` (which record what
/// the device was "last given"), or any call that sends, marks read or answers.
#[test]
fn the_voice_route_reads_the_waiting_list_read_only_and_does_nothing_else() {
    let body = voice_fn_source();
    assert!(
        body.contains("voice_waiting("),
        "found the wrong function: {body}"
    );
    for banned in [
        "waiting_at(",
        "waiting_for(",
        "waiting_for_watch(",
        "dispatch(",
        "send_to_device(",
        "ingest(",
        "act_dispatch",
        "mark_",
        "ClientMsg::",
        "sleep(",
    ] {
        assert!(
            !body.contains(banned),
            "the voice route uses `{banned}`: it must only read"
        );
    }
}

/// What the device is told is unchanged by being asked: its own `push_waiting`
/// before and after a run of voice summaries is the same list.
#[tokio::test]
async fn asking_for_a_voice_summary_changes_nothing_the_device_is_told() {
    let e = estate().await;
    let id = e.act.minted.device_id.clone();
    let before = serde_json::to_value(e.engine.waiting_at(&id, chrono::Utc::now())).unwrap();
    for _ in 0..5 {
        voice_body(e.rig.ws_port, &e.act.minted.token, "{}").await;
        voice_body(e.rig.ws_port, &e.plain.token, "{}").await;
    }
    let after = serde_json::to_value(e.engine.waiting_at(&id, chrono::Utc::now())).unwrap();
    assert_eq!(after, before);
    assert!(
        after["badge"].as_u64().unwrap() >= 2,
        "{after}: control: it lists items"
    );
}
