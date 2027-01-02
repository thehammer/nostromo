//! Unit tests of the one summary rule (`super`): when a session is a problem,
//! when a Mother job is waiting or failed, how a focus's one state is chosen,
//! and how `Glance::read` reduces a device's view to one entry per focus per
//! host. The wall (`tv_wall`) and the voice summary both stand on it, so the
//! last tests here pin that they agree where the rule is shared and differ
//! where they are meant to.
//!
//! Every test carries a `// Bites:` line: the change to the code that would
//! make it fail. Placeholders only: hosts `host-a`, `host-b`, `host-c`.

use super::*;
use crate::ipc::protocol::ServerMsg;
use crate::mother::WORK_SEND_JOB_LABEL;
use crate::push::VoiceWaiting;
use chrono::TimeZone;
use serde_json::json;

const LOCAL: &str = "host-a";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap()
}

fn ms(t: DateTime<Utc>) -> i64 {
    t.timestamp_millis()
}

/// The earliest finish a failure still counts from, as the wall says it.
fn cutoff() -> i64 {
    failed_since(now())
}

// ── frames, as the real wire types write them ─────────────────────────────────

/// `v` decoded as a real `ServerMsg` and written again, so a canned frame has
/// exactly the shape the daemon sends (a wrong field name fails here).
fn real(v: Value) -> Value {
    let msg: ServerMsg = serde_json::from_value(v).expect("a real ServerMsg frame");
    serde_json::to_value(&msg).expect("serialise a ServerMsg")
}

fn on(mut frame: Value, host: Option<&str>) -> Value {
    if let Some(h) = host {
        frame["host"] = json!(h);
    }
    frame
}

fn hosts_frame(names: &[&str]) -> Value {
    let list: Vec<Value> = names
        .iter()
        .map(|n| {
            json!({
                "name": n, "egress": "personal",
                "connected_since": "2026-12-14T07:00:00Z", "last_seen": "2026-12-14T11:59:00Z",
            })
        })
        .collect();
    real(json!({"type": "hosts", "hosts": list}))
}

/// A `SessionInfo` as JSON; `problem` is a `ProblemKind`'s wire name.
fn session_json(tag: &str, agent: &str, state: &str, problem: Option<&str>) -> Value {
    let mut s = json!({
        "tag": tag, "agent_name": agent, "view_name": "View", "session_id": null,
        "alive": true, "remote_control": false, "state": state,
    });
    if let Some(p) = problem {
        s["last_problem"] = json!(p);
    }
    s
}

fn sessions_frame(host: Option<&str>, list: Vec<Value>) -> Value {
    real(on(
        json!({"type": "session_list_resp", "sessions": list}),
        host,
    ))
}

fn focus_json(tag: &str, agent: &str, project: Option<&str>) -> Value {
    let mut f = json!({
        "tag": tag, "agent_name": agent, "display_name": "Some Display Name",
        "is_built_in": false,
    });
    if let Some(p) = project {
        f["project_name"] = json!(p);
    }
    f
}

fn focuses_frame(host: Option<&str>, list: Vec<Value>) -> Value {
    real(on(
        json!({"type": "focus_list_resp", "focuses": list}),
        host,
    ))
}

fn registry_frame(host: Option<&str>, list: Vec<Value>) -> Value {
    real(on(
        json!({"type": "focus_registry_updated", "focuses": list}),
        host,
    ))
}

fn approval(host: Option<&str>, tag: &str, count: u32) -> Value {
    real(on(
        json!({"type": "approval_pending", "tag": tag, "count": count}),
        host,
    ))
}

fn decision(host: Option<&str>, tag: &str, request_id: &str) -> Value {
    real(on(
        json!({"type": "decision_request", "tag": tag, "request_id": request_id,
               "prompt": "Which one?",
               "choices": [{"id": "a", "label": "A"}, {"id": "b", "label": "B"}]}),
        host,
    ))
}

fn resolved(host: Option<&str>, tag: &str, request_id: &str) -> Value {
    real(on(
        json!({"type": "decision_resolved", "tag": tag, "request_id": request_id,
               "resolution": "answered", "choice_id": "a"}),
        host,
    ))
}

fn tracker(host: Option<&str>, tag: &str, needs_you: u32) -> Value {
    real(on(
        json!({"type": "tracker_summary", "tag": tag, "has_tracker": true,
               "counts": {"todo": 0, "in_progress": 0, "blocked": 0,
                          "needs_you": needs_you, "done": 0}}),
        host,
    ))
}

fn jobs_frame(host: Option<&str>, list: Vec<Value>) -> Value {
    real(on(json!({"type": "mother_jobs", "jobs": list}), host))
}

fn job_json(id: &str, state: &str, title: &str) -> Value {
    json!({"id": id, "state": state, "title": title})
}

fn failed_json(id: &str, finished_at: &str) -> Value {
    json!({"id": id, "state": "failed", "title": id, "finished_at": finished_at})
}

fn mother_job(v: Value) -> MotherJob {
    serde_json::from_value(v).expect("a MotherJob")
}

fn info(state: &str, problem: Option<ProblemKind>) -> SessionInfo {
    serde_json::from_value(json!({
        "tag": "t", "agent_name": "cody", "view_name": "View", "session_id": null,
        "alive": true, "remote_control": false, "state": state,
        "last_problem": problem,
    }))
    .expect("a SessionInfo")
}

fn read(view: &[Value]) -> Glance {
    Glance::read(view, LOCAL, cutoff())
}

fn focus_of<'a>(g: &'a Glance, host: &str, tag: &str) -> Option<&'a FocusGlance> {
    g.hosts.get(host)?.focuses.get(tag)
}

fn tags_of(g: &Glance, host: &str) -> Vec<String> {
    g.hosts
        .get(host)
        .map(|h| h.focuses.keys().cloned().collect())
        .unwrap_or_default()
}

// ── problem_of ────────────────────────────────────────────────────────────────

// Bites: a ProblemKind mapped to another Problem (Mac red/problem reasons drift), or Stopped
// made a problem (an operator's own stop would turn the wall red).
#[test]
fn every_problem_kind_maps_to_its_problem_and_an_operators_stop_is_none() {
    let want = [
        (ProblemKind::Crashed, Some(Problem::Crashed)),
        (ProblemKind::Stopped, None),
        (ProblemKind::CrashLoopGuard, Some(Problem::Crashed)),
        (ProblemKind::TurnError, Some(Problem::Errored)),
        (ProblemKind::ApiError, Some(Problem::Errored)),
        (ProblemKind::RateLimited, Some(Problem::Errored)),
        (ProblemKind::LoginHold, Some(Problem::Held)),
        (ProblemKind::SendRefused, Some(Problem::Held)),
        (ProblemKind::NoText, Some(Problem::NoReply)),
    ];
    assert_eq!(
        want.len(),
        ProblemKind::ALL.len(),
        "control: a kind was added; say what it is here"
    );
    for kind in ProblemKind::ALL {
        let expected = want
            .iter()
            .find(|(k, _)| *k == kind)
            .unwrap_or_else(|| panic!("{kind:?} is not in the table"))
            .1;
        assert_eq!(problem_of(&info("idle", Some(kind))), expected, "{kind:?}");
    }
}

// Bites: the Crashed state not being a problem by itself (a crash whose problem record was
// lost would read as fine), or a recorded Stopped hiding a crashed process.
#[test]
fn a_session_in_the_crashed_state_is_a_crash_whatever_its_last_problem_says() {
    assert_eq!(problem_of(&info("crashed", None)), Some(Problem::Crashed));
    assert_eq!(
        problem_of(&info("crashed", Some(ProblemKind::Stopped))),
        Some(Problem::Crashed)
    );
    assert_eq!(
        problem_of(&info("crashed", Some(ProblemKind::TurnError))),
        Some(Problem::Crashed)
    );
}

// Bites: a healthy session reported as a problem (a green wall turning red for nothing).
#[test]
fn a_session_with_no_problem_recorded_is_not_a_problem_in_any_live_state() {
    for state in ["idle", "mid_turn", "awaiting_permission"] {
        assert_eq!(problem_of(&info(state, None)), None, "{state}");
        assert_eq!(
            problem_of(&info(state, Some(ProblemKind::Stopped))),
            None,
            "{state}"
        );
    }
}

// Bites: a kind a newer daemon added being ignored (it must fail loud, not read as fine).
#[test]
fn a_problem_kind_this_build_does_not_know_is_an_error_not_silence() {
    assert_eq!(
        problem_of(&info("idle", Some(ProblemKind::Unknown))),
        Some(Problem::Errored)
    );
}

// Bites: is_mid_turn true for another state (a waiting-for-permission session counted as working).
#[test]
fn only_the_mid_turn_state_is_mid_turn() {
    assert!(is_mid_turn(&info("mid_turn", None)));
    for state in ["idle", "awaiting_permission", "crashed"] {
        assert!(!is_mid_turn(&info(state, None)), "{state}");
    }
}

// ── job_class ─────────────────────────────────────────────────────────────────

// Bites: an awaiting job not read as waiting on the operator (Mac slot 2).
#[test]
fn an_awaiting_job_is_waiting_and_a_gate_hold_is_too() {
    assert_eq!(
        job_class(&mother_job(job_json("j", "awaiting", "T")), cutoff()),
        JobClass::Waiting
    );
    let held = mother_job(json!({"id": "j", "state": "awaiting", "title": "T",
                                 "activity": "gate_hold"}));
    assert_eq!(job_class(&held, cutoff()), JobClass::Waiting);
}

// Bites: a running job with an open decision read as merely running (the operator is
// the one holding it up).
#[test]
fn a_running_job_with_an_open_decision_is_waiting_on_the_operator() {
    let held = mother_job(json!({
        "id": "j", "state": "running", "title": "T",
        "decision": {"id": "d1", "kind": "gate", "options": [],
                     "opened_at": "2026-12-14T09:00:00Z"},
    }));
    assert_eq!(job_class(&held, cutoff()), JobClass::Waiting);
}

// Bites: running misclassified, or a queued or finished job counted as running.
#[test]
fn running_is_running_and_queued_or_succeeded_is_other() {
    assert_eq!(
        job_class(&mother_job(job_json("j", "running", "T")), cutoff()),
        JobClass::Running
    );
    for state in ["queued", "succeeded", "cancelled"] {
        assert_eq!(
            job_class(&mother_job(job_json("j", state, "T")), cutoff()),
            JobClass::Other,
            "{state}"
        );
    }
}

// Bites: the cutoff compared with > instead of >=, flipped, or ignored; a failure with no
// finish time counted as recent.
#[test]
fn a_failed_job_counts_only_from_the_cutoff_and_one_before_it_or_undated_is_other() {
    let at = |s: &str| job_class(&mother_job(failed_json("j", s)), cutoff());
    assert_eq!(at("2026-12-14T09:00:00Z"), JobClass::Failed);
    assert_eq!(
        at("2026-12-13T12:00:00Z"),
        JobClass::Failed,
        "exactly on the cutoff"
    );
    assert_eq!(
        at("2026-12-13T11:59:59.999Z"),
        JobClass::Other,
        "1 ms before"
    );
    assert_eq!(at("2026-12-01T12:00:00Z"), JobClass::Other);
    assert_eq!(
        job_class(&mother_job(job_json("j", "failed", "T")), cutoff()),
        JobClass::Other,
        "a failure with no finish time"
    );
}

// Bites: the wall's window not being the last 24 hours.
#[test]
fn the_wall_counts_failures_from_exactly_the_last_twenty_four_hours() {
    assert_eq!(failed_since(now()), ms(now()) - 24 * 60 * 60 * 1000);
}

// ── FocusGlance::state ────────────────────────────────────────────────────────

fn fg() -> FocusGlance {
    FocusGlance {
        tag: "t".into(),
        meta: None,
        agent: AgentClass::Other,
        approvals: 0,
        decisions: 0,
        tracker_needs_you: 0,
        problem: None,
        mid_turn: false,
    }
}

// Bites: any reordering of the precedence blocked > problem > waiting > working > idle.
#[test]
fn a_focus_is_in_its_highest_state_blocked_then_problem_then_waiting_then_working_then_idle() {
    let everything = FocusGlance {
        approvals: 1,
        decisions: 1,
        tracker_needs_you: 1,
        problem: Some(Problem::Crashed),
        mid_turn: true,
        ..fg()
    };
    assert_eq!(everything.state(), FocusState::Blocked);

    let no_approval = FocusGlance {
        approvals: 0,
        ..everything.clone()
    };
    assert_eq!(no_approval.state(), FocusState::Problem);

    let no_problem = FocusGlance {
        problem: None,
        ..no_approval.clone()
    };
    assert_eq!(no_problem.state(), FocusState::Waiting);

    let working = FocusGlance {
        decisions: 0,
        tracker_needs_you: 0,
        ..no_problem
    };
    assert_eq!(working.state(), FocusState::Working);

    assert_eq!(fg().state(), FocusState::Idle);
}

// Bites: an open decision or a tracker needs-you not making a focus Waiting (each alone).
#[test]
fn an_open_decision_or_a_tracker_item_needing_you_each_alone_make_a_focus_waiting() {
    let decision = FocusGlance {
        decisions: 2,
        ..fg()
    };
    let tracker = FocusGlance {
        tracker_needs_you: 1,
        ..fg()
    };
    assert_eq!(decision.state(), FocusState::Waiting);
    assert_eq!(tracker.state(), FocusState::Waiting);
}

// ── Glance::read ──────────────────────────────────────────────────────────────

// Bites: a count of 0 not clearing an earlier pending approval (a resolved approval
// would stay red on the wall).
#[test]
fn an_approval_pending_with_count_zero_clears_the_earlier_one() {
    let view = vec![
        approval(Some("host-b"), "cody-1", 2),
        approval(Some("host-b"), "cody-1", 0),
    ];
    let g = read(&view);
    let f = focus_of(&g, "host-b", "cody-1");
    assert_eq!(f.map(|f| f.approvals).unwrap_or(0), 0);
    assert_eq!(
        f.map(FocusGlance::state).unwrap_or(FocusState::Idle),
        FocusState::Idle
    );
}

// Bites: the first frame winning, or counts adding up across frames.
#[test]
fn the_latest_approval_count_per_host_and_tag_wins() {
    let view = vec![
        approval(Some("host-b"), "cody-1", 1),
        approval(Some("host-b"), "cody-1", 3),
        approval(Some("host-c"), "cody-1", 7),
    ];
    let g = read(&view);
    assert_eq!(focus_of(&g, "host-b", "cody-1").unwrap().approvals, 3);
    assert_eq!(
        focus_of(&g, "host-c", "cody-1").unwrap().approvals,
        7,
        "the same tag on another host is another focus"
    );
}

// Bites: the primary's frames (no host) filed under another label than the local host.
#[test]
fn the_primarys_own_frames_have_no_host_and_are_filed_under_the_local_host() {
    let view = vec![
        approval(None, "cody-1", 1),
        approval(Some("host-b"), "cody-2", 1),
    ];
    let g = read(&view);
    assert_eq!(tags_of(&g, "host-a"), vec!["cody-1".to_string()]);
    assert_eq!(tags_of(&g, "host-b"), vec!["cody-2".to_string()]);
}

// Bites: a session list that adds to the earlier one instead of replacing it (a crashed
// session that restarted would stay a problem for ever).
#[test]
fn the_latest_session_list_per_host_replaces_the_earlier_one() {
    let view = vec![
        sessions_frame(
            Some("host-b"),
            vec![session_json("cody-1", "cody", "crashed", Some("crashed"))],
        ),
        sessions_frame(
            Some("host-b"),
            vec![session_json("cody-1", "cody", "idle", None)],
        ),
    ];
    let g = read(&view);
    let f = focus_of(&g, "host-b", "cody-1").expect("the session is a focus");
    assert_eq!(f.problem, None);
    assert_eq!(f.state(), FocusState::Idle);
}

// Bites: a session's problem and mid-turn flag read from the wrong fields.
#[test]
fn a_session_list_gives_each_focus_its_problem_and_its_mid_turn_flag() {
    let view = vec![sessions_frame(
        Some("host-b"),
        vec![
            session_json("a", "cody", "crashed", Some("crashed")),
            session_json("b", "cody", "mid_turn", None),
            session_json("c", "cody", "idle", Some("login_hold")),
            session_json("d", "cody", "idle", Some("stopped")),
        ],
    )];
    let g = read(&view);
    let state = |t: &str| focus_of(&g, "host-b", t).unwrap().state();
    assert_eq!(state("a"), FocusState::Problem);
    assert_eq!(state("b"), FocusState::Working);
    assert_eq!(
        focus_of(&g, "host-b", "c").unwrap().problem,
        Some(Problem::Held)
    );
    assert_eq!(
        focus_of(&g, "host-b", "d").unwrap().problem,
        Some(Problem::Stopped),
        "the wall counts a stop as red, as the Mac does"
    );
    assert_eq!(state("d"), FocusState::Problem);
}

// Bites: a decision_resolved not clearing its request (an answered question stays amber).
#[test]
fn a_decision_resolved_clears_its_request_and_only_that_one() {
    let view = vec![
        decision(Some("host-b"), "cody-1", "r1"),
        decision(Some("host-b"), "cody-1", "r2"),
        resolved(Some("host-b"), "cody-1", "r1"),
    ];
    let g = read(&view);
    assert_eq!(focus_of(&g, "host-b", "cody-1").unwrap().decisions, 1);

    let all_done = vec![
        decision(Some("host-b"), "cody-1", "r1"),
        resolved(Some("host-b"), "cody-1", "r1"),
    ];
    let g = read(&all_done);
    assert_eq!(
        focus_of(&g, "host-b", "cody-1")
            .map(|f| f.decisions)
            .unwrap_or(0),
        0
    );
}

// Bites: requests keyed by id alone (another host's resolve closing this host's question),
// or two open decisions on one focus counted as one.
#[test]
fn decisions_are_counted_per_focus_and_resolved_per_host() {
    let view = vec![
        decision(Some("host-b"), "cody-1", "r1"),
        decision(Some("host-b"), "cody-1", "r2"),
        decision(Some("host-b"), "cody-2", "r3"),
        resolved(Some("host-c"), "cody-1", "r1"),
    ];
    let g = read(&view);
    assert_eq!(focus_of(&g, "host-b", "cody-1").unwrap().decisions, 2);
    assert_eq!(focus_of(&g, "host-b", "cody-2").unwrap().decisions, 1);
}

// Bites: tracker needs-you not read, read from another count (in_progress, blocked), or a
// later zero not clearing it.
#[test]
fn a_tracker_summary_marks_needs_you_and_the_latest_one_wins() {
    let view = vec![tracker(Some("host-b"), "cody-1", 2)];
    let g = read(&view);
    let f = focus_of(&g, "host-b", "cody-1").unwrap();
    assert_eq!(f.tracker_needs_you, 2);
    assert_eq!(f.state(), FocusState::Waiting);

    let cleared = vec![
        tracker(Some("host-b"), "cody-1", 2),
        tracker(Some("host-b"), "cody-1", 0),
    ];
    let g = read(&cleared);
    assert_eq!(
        focus_of(&g, "host-b", "cody-1")
            .map(|f| f.tracker_needs_you)
            .unwrap_or(0),
        0
    );

    // Only needs_you counts: items that are merely blocked or in progress do not.
    let other = vec![real(json!({
        "type": "tracker_summary", "tag": "cody-1", "has_tracker": true, "host": "host-b",
        "counts": {"todo": 4, "in_progress": 3, "blocked": 2, "needs_you": 0, "done": 9},
    }))];
    let g = read(&other);
    assert_eq!(
        focus_of(&g, "host-b", "cody-1")
            .map(|f| f.state())
            .unwrap_or(FocusState::Idle),
        FocusState::Idle
    );
}

// Bites: a mother_jobs frame that adds to the earlier list (a job that finished would
// stay in the wall's count).
#[test]
fn the_latest_job_list_per_host_replaces_the_earlier_one() {
    let view = vec![
        jobs_frame(
            Some("host-b"),
            vec![
                job_json("j1", "running", "One"),
                job_json("j2", "running", "Two"),
            ],
        ),
        jobs_frame(Some("host-b"), vec![job_json("j2", "running", "Two")]),
        jobs_frame(Some("host-c"), vec![job_json("j9", "awaiting", "Nine")]),
    ];
    let g = read(&view);
    let b: Vec<&str> = g.hosts["host-b"]
        .jobs
        .iter()
        .map(|j| j.job.id.as_str())
        .collect();
    assert_eq!(b, vec!["j2"]);
    assert_eq!(g.hosts["host-c"].jobs[0].class, JobClass::Waiting);
}

// Bites: a job's class computed without the cutoff the caller gave.
#[test]
fn each_job_carries_its_class_computed_with_the_failed_since_the_caller_gave() {
    let view = vec![jobs_frame(
        Some("host-b"),
        vec![
            failed_json("recent", "2026-12-14T09:00:00Z"),
            failed_json("old", "2026-12-12T09:00:00Z"),
            job_json("run", "running", "Run"),
        ],
    )];
    let class_of = |g: &Glance, id: &str| {
        g.hosts["host-b"]
            .jobs
            .iter()
            .find(|j| j.job.id == id)
            .unwrap()
            .class
    };
    let g = read(&view);
    assert_eq!(class_of(&g, "recent"), JobClass::Failed);
    assert_eq!(class_of(&g, "old"), JobClass::Other);
    assert_eq!(class_of(&g, "run"), JobClass::Running);
    // A later cutoff makes the recent one old.
    let later = Glance::read(
        &view,
        LOCAL,
        ms(Utc.with_ymd_and_hms(2026, 12, 14, 10, 0, 0).unwrap()),
    );
    assert_eq!(class_of(&later, "recent"), JobClass::Other);
}

// Bites: the work-send filter removed (a job queued from a work item would be counted and
// named on a shared screen).
#[test]
fn a_job_queued_from_a_work_item_is_dropped_and_other_labels_are_kept() {
    let mut work = job_json("work-1", "awaiting", "Work item title");
    work["origin"] = json!({"label": WORK_SEND_JOB_LABEL});
    let mut other = job_json("other-1", "awaiting", "Another job");
    other["origin"] = json!({"label": "some-other-label"});
    let view = vec![
        jobs_frame(
            Some("host-b"),
            vec![work, other, job_json("plain", "running", "Plain")],
        ),
        jobs_frame(
            None,
            vec![{
                let mut w = job_json("work-2", "failed", "Own work item");
                w["origin"] = json!({"label": WORK_SEND_JOB_LABEL});
                w["finished_at"] = json!("2026-12-14T09:00:00Z");
                w
            }],
        ),
    ];
    let g = read(&view);
    let ids: Vec<&str> = g.hosts["host-b"]
        .jobs
        .iter()
        .map(|j| j.job.id.as_str())
        .collect();
    assert_eq!(ids, vec!["other-1", "plain"]);
    let own_jobs = g.hosts.get("host-a").map(|h| h.jobs.len()).unwrap_or(0);
    assert_eq!(own_jobs, 0, "the primary's own work job is dropped too");
}

// Bites: the Fred/Teri filter removed or applied before a late frame (approval, decision,
// tracker) re-creates the focus; a case-sensitive agent match.
#[test]
fn a_fred_or_teri_focus_is_never_in_the_glance_whatever_frame_names_it() {
    let view = vec![
        focuses_frame(
            Some("host-b"),
            vec![
                focus_json("cody-1", "cody", Some("Project One")),
                focus_json("fred-1", "fred", None),
                focus_json("teri-1", "teri", None),
                focus_json("fred-2", "Fred", None),
                focus_json("claudia-1", "claudia", None),
            ],
        ),
        sessions_frame(
            Some("host-b"),
            vec![
                session_json("fred-1", "fred", "mid_turn", None),
                session_json("teri-1", "teri", "crashed", Some("crashed")),
                session_json("cody-1", "cody", "mid_turn", None),
            ],
        ),
        approval(Some("host-b"), "teri-1", 2),
        decision(Some("host-b"), "fred-1", "r1"),
        tracker(Some("host-b"), "teri-1", 3),
        approval(Some("host-b"), "fred-2", 1),
    ];
    let g = read(&view);
    assert_eq!(
        tags_of(&g, "host-b"),
        vec!["claudia-1".to_string(), "cody-1".to_string()]
    );
}

// Bites: a decision's own `agent_class` ignored, so a Fred or Teri decision on a tag the view
// lists no focus or session for still turns the wall amber.
#[test]
fn a_decision_asked_by_fred_or_teri_is_dropped_even_with_no_focus_entry() {
    let ask = |tag: &str, id: &str, class: &str| {
        real(on(
            json!({"type": "decision_request", "tag": tag, "request_id": id,
                   "prompt": "Which one?", "agent_class": class,
                   "choices": [{"id": "a", "label": "A"}, {"id": "b", "label": "B"}]}),
            Some("host-b"),
        ))
    };
    let view = vec![
        ask("orphan-fred", "r1", "fred"),
        ask("orphan-teri", "r2", "teri"),
        ask("orphan-perri", "r3", "perri"),
    ];
    let g = read(&view);
    assert_eq!(tags_of(&g, "host-b"), vec!["orphan-perri".to_string()]);
}

// Bites: GLANCE_VIEW_FRAMES widened (a frame type read that the wall's contract does not name).
#[test]
fn the_frame_types_read_are_exactly_the_documented_allowlist() {
    let mut read: Vec<&str> = GLANCE_VIEW_FRAMES.to_vec();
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
            "tracker_summary",
        ]
    );
}

// Bites: any frame outside the allowlist read for its tag, count or host (a transcript, a
// pane, a queue, an approval's command, a PR list would then shape the wall).
#[test]
fn a_frame_outside_the_allowlist_changes_nothing_even_one_that_has_a_tag_and_a_count() {
    let view: Vec<Value> = [
        "session_turns",
        "session_turn_delta",
        "pane_content",
        "activity_snapshot",
        "session_queue",
        "approval_request",
        "approvals_snapshot",
        "approval_preview",
        "authored_prs",
        "session_approval_card",
        "push_waiting",
        "teri_state",
        "fred_state",
    ]
    .iter()
    .map(|ty| {
        json!({"type": ty, "tag": "leak-tag", "count": 3, "host": "host-b",
               "request_id": "leak-req", "needs_you": 4,
               "jobs": [{"id": "leak-job", "state": "awaiting", "title": "Leak"}],
               "sessions": [session_json("leak-tag", "cody", "crashed", Some("crashed"))],
               "focuses": [focus_json("leak-tag", "cody", Some("Leak"))]})
    })
    .collect();
    assert_eq!(read(&view), Glance::default());
}

// Bites: a frame without a usable `type`, or a malformed entry in a list, taking the whole
// read down (the wall would go blank over one bad frame).
#[test]
fn a_malformed_frame_or_list_entry_is_skipped_and_the_rest_still_reads() {
    let view = vec![
        json!("not an object"),
        json!({"no_type": true}),
        json!({"type": 5}),
        json!({"type": "approval_pending", "tag": "cody-1", "host": "host-b", "count": "many"}),
        json!({"type": "session_list_resp", "host": "host-b",
               "sessions": [{"tag": "broken"}, session_json("cody-2", "cody", "mid_turn", None)]}),
        approval(Some("host-b"), "cody-3", 1),
    ];
    let g = read(&view);
    assert_eq!(
        focus_of(&g, "host-b", "cody-2").unwrap().state(),
        FocusState::Working
    );
    assert_eq!(focus_of(&g, "host-b", "cody-3").unwrap().approvals, 1);
    assert!(focus_of(&g, "host-b", "broken").is_none());
}

// Bites: `connected` taken from the first hosts frame, or from frames that are not `hosts`
// (an offline satellite would look online).
#[test]
fn the_connected_hosts_are_those_of_the_latest_hosts_frame() {
    let view = vec![
        hosts_frame(&["host-b"]),
        approval(Some("host-c"), "cody-1", 1),
        hosts_frame(&["host-c"]),
    ];
    let g = read(&view);
    let want: BTreeSet<String> = ["host-c".to_string()].into_iter().collect();
    assert_eq!(g.connected, want);

    let none = read(&[approval(Some("host-b"), "cody-1", 1)]);
    assert!(
        none.connected.is_empty(),
        "frames of a host do not connect it"
    );
}

// Bites: a focus's registry entry (names, label) dropped, so a surface that may name it
// cannot; or the entry of one host kept for another.
#[test]
fn a_focus_keeps_its_registry_entry_from_either_focus_frame_type() {
    let mut with_label = focus_json("cody-1", "cody", Some("Project One"));
    with_label["label"] = json!("PORT-12");
    let view = vec![
        focuses_frame(Some("host-b"), vec![with_label]),
        registry_frame(
            Some("host-c"),
            vec![focus_json("cody-1", "cody", Some("Project Two"))],
        ),
    ];
    let g = read(&view);
    let b = focus_of(&g, "host-b", "cody-1")
        .unwrap()
        .meta
        .as_ref()
        .unwrap();
    assert_eq!(b.project_name.as_deref(), Some("Project One"));
    assert_eq!(b.label.as_deref(), Some("PORT-12"));
    let c = focus_of(&g, "host-c", "cody-1")
        .unwrap()
        .meta
        .as_ref()
        .unwrap();
    assert_eq!(c.project_name.as_deref(), Some("Project Two"));
}

// ── the voice summary and the wall agree where the rule is shared ─────────────

fn voice_json(view: &[Value], waiting: Option<VoiceWaiting>) -> Value {
    let day_start = ms(Utc.with_ymd_and_hms(2026, 12, 14, 6, 0, 0).unwrap());
    let summary =
        crate::ipc::voice_summary::build(view, waiting, &[], LOCAL, Some(day_start), now());
    serde_json::to_value(&summary).expect("serialise a voice summary")
}

fn no_waiting() -> Option<VoiceWaiting> {
    Some(VoiceWaiting {
        badge: 0,
        items: Vec::new(),
        withheld_sensitive_approvals: 0,
        reviews_current: true,
    })
}

// Bites: the voice summary and the wall deciding "a session is a problem" or "a job failed
// today" by different rules again (one of them reading the old inline match).
#[test]
fn a_crashed_session_and_a_failed_job_are_the_same_fact_for_the_voice_summary_and_the_wall() {
    let day_start = ms(Utc.with_ymd_and_hms(2026, 12, 14, 6, 0, 0).unwrap());
    let view = vec![
        hosts_frame(&["host-b"]),
        focuses_frame(
            Some("host-b"),
            vec![
                focus_json("cody-1", "cody", Some("Project One")),
                focus_json("cody-2", "cody", Some("Project Two")),
                focus_json("cody-3", "cody", Some("Project Three")),
            ],
        ),
        sessions_frame(
            Some("host-b"),
            vec![
                session_json("cody-1", "cody", "crashed", Some("crashed")),
                session_json("cody-2", "cody", "idle", Some("turn_error")),
                session_json("cody-3", "cody", "idle", Some("stopped")),
            ],
        ),
        jobs_frame(
            Some("host-b"),
            vec![
                failed_json("today", "2026-12-14T09:00:00Z"),
                failed_json("yesterday", "2026-12-13T05:00:00Z"),
            ],
        ),
    ];
    let g = Glance::read(&view, LOCAL, day_start);
    let problems = g.hosts["host-b"]
        .focuses
        .values()
        .filter(|f| f.problem.is_some())
        .count();
    let failed = g.hosts["host-b"]
        .jobs
        .iter()
        .filter(|j| j.class == JobClass::Failed)
        .count();
    // The wall also counts the stopped session; the voice summary does not.
    assert_eq!((problems, failed), (3, 1), "the wall's rule");

    let voice = voice_json(&view, no_waiting());
    let kinds: Vec<&str> = voice["now"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "session_problem")
        .map(|i| i["reason"].as_str().unwrap())
        .collect();
    assert_eq!(kinds.len(), problems - 1, "{voice}");
    assert!(kinds.contains(&"crashed"));
    assert_eq!(voice["mother"]["failed_today"]["count"], failed, "{voice}");
}

// Bites: the wall adopting the voice summary's decision band (decisions in "now"), or the
// voice summary losing its own decisions group (SP1's settled mapping).
#[test]
fn an_open_decision_is_waiting_for_the_wall_while_the_voice_summary_keeps_its_own_group() {
    let view = vec![
        hosts_frame(&["host-b"]),
        decision(Some("host-b"), "cody-1", "r1"),
    ];
    let g = read(&view);
    assert_eq!(
        focus_of(&g, "host-b", "cody-1").unwrap().state(),
        FocusState::Waiting,
        "the wall: waiting, as the Mac's attention dot, never red"
    );

    let voice = voice_json(&view, None);
    assert_eq!(voice["decisions"]["count"], 1, "{voice}");
    assert_eq!(voice["now"]["count"], 0, "{voice}");
    assert_eq!(voice["waiting"]["count"], 0, "{voice}");
    assert_eq!(voice["decisions"]["items"][0]["kind"], "decision");
}
