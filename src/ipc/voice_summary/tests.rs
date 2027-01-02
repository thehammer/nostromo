//! Unit tests of the voice summary builder (`super::build`).

use super::*;
use crate::push::wire::{AgentClass, PushKind};
use crate::push::{VoiceWaiting, VoiceWaitingItem};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};

const LOCAL: &str = "tokyo";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap()
}

/// 2026-12-14 at `h:m` UTC.
fn at(h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 14, h, m, 0).unwrap()
}

fn ms(t: DateTime<Utc>) -> i64 {
    t.timestamp_millis()
}

/// The phone's local midnight in these tests: 06:00 UTC.
fn day_start() -> i64 {
    ms(at(6, 0))
}

// ── frames, as a device's session writes them ─────────────────────────────

fn on(mut frame: Value, host: Option<&str>) -> Value {
    if let Some(h) = host {
        frame["host"] = json!(h);
    }
    frame
}

fn hosts(list: &[(&str, &str)]) -> Value {
    json!({"type": "hosts", "hosts": list.iter().map(|(name, egress)| json!({
        "name": name, "egress": egress,
        "connected_since": "2026-12-14T07:00:00Z", "last_seen": "2026-12-14T11:59:00Z",
    })).collect::<Vec<_>>()})
}

fn jobs(host: Option<&str>, jobs: Vec<Value>) -> Value {
    on(json!({"type": "mother_jobs", "jobs": jobs}), host)
}

fn job(id: &str, state: &str, title: &str) -> Value {
    json!({"id": id, "state": state, "title": title})
}

fn held_job(id: &str, title: &str, paused_reason: &str, paused_at: &str) -> Value {
    json!({"id": id, "state": "awaiting", "title": title,
           "paused_reason": paused_reason, "paused_at": paused_at})
}

fn failed_job(id: &str, title: &str, finished_at: &str) -> Value {
    json!({"id": id, "state": "failed", "title": title, "finished_at": finished_at})
}

fn sessions(host: Option<&str>, list: &[(&str, &str, Option<&str>)]) -> Value {
    let list: Vec<Value> = list
        .iter()
        .map(|(tag, state, problem)| {
            let mut s = json!({
                "tag": tag, "agent_name": "cody", "view_name": "Cody", "session_id": null,
                "alive": true, "remote_control": false, "state": state,
            });
            if let Some(p) = problem {
                s["last_problem"] = json!(p);
            }
            s
        })
        .collect();
    on(json!({"type": "session_list_resp", "sessions": list}), host)
}

/// A focus list: `(tag, label)`, display name "Cody in Project One".
fn focuses(host: Option<&str>, list: &[(&str, Option<&str>)]) -> Value {
    let list: Vec<Value> = list
        .iter()
        .map(|(tag, label)| {
            let mut f = json!({
                "tag": tag, "agent_name": "cody", "display_name": "Cody in Project One",
                "project_name": "Project One", "org": "Personal", "is_built_in": false,
            });
            if let Some(l) = label {
                f["label"] = json!(l);
            }
            f
        })
        .collect();
    on(json!({"type": "focus_list_resp", "focuses": list}), host)
}

fn approval_pending(host: Option<&str>, tag: &str, count: u32) -> Value {
    on(
        json!({"type": "approval_pending", "tag": tag, "count": count,
               "devices_may_answer": true, "agent_class": "claudia"}),
        host,
    )
}

fn decision_request(host: Option<&str>, request_id: &str, agent: &str) -> Value {
    on(
        json!({"type": "decision_request", "tag": "claudia", "request_id": request_id,
               "prompt": "Which one?", "agent_class": agent,
               "choices": [{"id": "a", "label": "A"}, {"id": "b", "label": "B"}]}),
        host,
    )
}

fn decision_resolved(host: Option<&str>, request_id: &str) -> Value {
    on(
        json!({"type": "decision_resolved", "tag": "claudia", "request_id": request_id,
               "resolution": "answered", "choice_id": "a"}),
        host,
    )
}

// ── waiting items, as the push engine reduces them ────────────────────────

fn w_approval(
    host: &str,
    tag: &str,
    agent: AgentClass,
    since: Option<DateTime<Utc>>,
    approvals: u32,
) -> VoiceWaitingItem {
    VoiceWaitingItem {
        kind: PushKind::Approval,
        host: host.into(),
        agent: Some(agent),
        since,
        approvals,
        reason: None,
        join: Some(tag.into()),
        sensitive: false,
    }
}

fn w_decision(host: &str, agent: AgentClass, since: Option<DateTime<Utc>>) -> VoiceWaitingItem {
    VoiceWaitingItem {
        kind: PushKind::Decision,
        host: host.into(),
        agent: Some(agent),
        since,
        approvals: 0,
        reason: None,
        join: None,
        sensitive: false,
    }
}

fn w_review(host: &str, since: Option<DateTime<Utc>>) -> VoiceWaitingItem {
    VoiceWaitingItem {
        kind: PushKind::Review,
        host: host.into(),
        agent: None,
        since,
        approvals: 0,
        reason: None,
        join: None,
        sensitive: false,
    }
}

fn w_mother(
    host: &str,
    job_id: &str,
    reason: &'static str,
    since: Option<DateTime<Utc>>,
) -> VoiceWaitingItem {
    VoiceWaitingItem {
        kind: PushKind::Mother,
        host: host.into(),
        agent: None,
        since,
        approvals: 0,
        reason: Some(reason),
        join: Some(job_id.into()),
        sensitive: false,
    }
}

/// A waiting list whose badge counts its items, as the engine's does.
fn waiting(items: Vec<VoiceWaitingItem>) -> VoiceWaiting {
    VoiceWaiting {
        badge: items.len() as u32,
        items,
        withheld_sensitive_approvals: 0,
        reviews_current: true,
    }
}

fn summarize(view: &[Value], waiting: Option<VoiceWaiting>) -> VoiceSummary {
    build(view, waiting, &[], LOCAL, Some(day_start()), now())
}

/// With a push engine, every counted thing is either in the badge or one of
/// the two things the badge leaves out.
fn assert_identity(s: &VoiceSummary) {
    let badge = s.badge.expect("a push engine gives a badge") as usize;
    assert_eq!(
        s.now.count + s.waiting.count + s.decisions.count,
        badge + s.not_in_badge.problems + s.not_in_badge.private,
        "the counts do not add up: {s:#?}"
    );
}

fn names(items: &[Item]) -> Vec<Option<&str>> {
    items.iter().map(|i| i.name.as_deref()).collect()
}

// ── classification ────────────────────────────────────────────────────────

#[test]
fn one_personal_approval_and_one_held_mother_job_are_a_now_item_then_a_waiting_item() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        focuses(Some("kobe"), &[("cody-1", Some("PORT-12"))]),
        approval_pending(Some("kobe"), "cody-1", 2),
        jobs(
            Some("kobe"),
            vec![held_job(
                "job-1",
                "Port the importer",
                "user",
                "2026-12-14T09:00:00Z",
            )],
        ),
    ];
    let s = summarize(
        &view,
        Some(waiting(vec![
            w_approval("kobe", "cody-1", AgentClass::Claudia, Some(at(10, 0)), 2),
            w_mother("kobe", "job-1", "user", Some(at(9, 0))),
        ])),
    );
    assert_eq!((s.v, s.profile.as_str()), (1, "voice"));
    assert_eq!(s.as_of_ms, ms(now()));

    assert_eq!(s.now.count, 1);
    let a = &s.now.items[0];
    assert_eq!(a.kind, ItemKind::Approval);
    assert_eq!(a.reason, "approval");
    assert_eq!(a.host.as_deref(), Some("kobe"));
    assert!(!a.work);
    assert_eq!(a.agent.as_deref(), Some("claudia"));
    assert_eq!(a.name.as_deref(), Some("PORT-12"));
    assert_eq!(a.approvals, Some(2));
    assert_eq!(a.private, None);
    assert_eq!(a.since_ms, Some(ms(at(10, 0))));

    assert_eq!(s.waiting.count, 1);
    let m = &s.waiting.items[0];
    assert_eq!(m.kind, ItemKind::MotherJob);
    assert_eq!(m.reason, "user");
    assert_eq!(m.host.as_deref(), Some("kobe"));
    assert!(!m.work);
    assert_eq!(m.name.as_deref(), Some("Port the importer"));
    assert_eq!(m.agent, None, "agent is only for a decision or an approval");
    assert_eq!(m.since_ms, Some(ms(at(9, 0))));

    assert_eq!(s.decisions.count, 0);
    assert_eq!(s.badge, Some(2));
    assert_eq!(
        s.not_in_badge,
        NotInBadge {
            problems: 0,
            private: 0
        }
    );
    assert_identity(&s);
}

#[test]
fn four_approvals_on_four_focuses_are_four_now_items_and_one_focus_is_one_item() {
    let tags = ["cody-1", "cody-2", "cody-3", "cody-4"];
    let mut view = vec![hosts(&[("kobe", "personal")])];
    let mut items = Vec::new();
    for (i, tag) in tags.iter().enumerate() {
        let held = [3u32, 1, 2, 1][i];
        view.push(approval_pending(Some("kobe"), tag, held));
        items.push(w_approval(
            "kobe",
            tag,
            AgentClass::Claudia,
            Some(at(9, i as u32)),
            held,
        ));
    }
    let s = summarize(&view, Some(waiting(items)));
    assert_eq!(s.now.count, 4, "{s:#?}");
    assert_eq!(s.now.items.len(), 4);
    assert!(s.now.items.iter().all(|i| i.kind == ItemKind::Approval));
    let held: Vec<Option<u32>> = s.now.items.iter().map(|i| i.approvals).collect();
    assert_eq!(held, vec![Some(3), Some(1), Some(2), Some(1)]);
    assert_eq!(s.badge, Some(4));
}

#[test]
fn an_open_decision_is_a_decision_item_and_never_a_now_item() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        decision_request(Some("kobe"), "r1", "perri"),
    ];
    let s = summarize(
        &view,
        Some(waiting(vec![w_decision(
            "kobe",
            AgentClass::Perri,
            Some(at(10, 0)),
        )])),
    );
    assert_eq!(s.now.count, 0, "{s:#?}");
    assert_eq!(s.waiting.count, 0);
    assert_eq!(s.decisions.count, 1);
    let d = &s.decisions.items[0];
    assert_eq!(d.kind, ItemKind::Decision);
    assert_eq!(d.reason, "decision");
    assert_eq!(d.host.as_deref(), Some("kobe"));
    assert!(!d.work);
    assert_eq!(d.agent.as_deref(), Some("perri"));
    assert_eq!(d.name, None, "a decision never carries a name");
    assert_eq!(d.since_ms, Some(ms(at(10, 0))));
    assert_identity(&s);
}

#[test]
fn a_decision_names_its_agent_by_class_code() {
    for (class, code) in [
        (AgentClass::Mother, "mother"),
        (AgentClass::Perri, "perri"),
        (AgentClass::Claudia, "claudia"),
        (AgentClass::Other, "other"),
    ] {
        let view = vec![hosts(&[("kobe", "personal")])];
        let s = summarize(
            &view,
            Some(waiting(vec![w_decision("kobe", class, Some(at(10, 0)))])),
        );
        assert_eq!(s.decisions.items[0].agent.as_deref(), Some(code));
    }
}

#[test]
fn a_review_is_a_waiting_item_of_kind_review_and_is_never_named() {
    let view = vec![hosts(&[("kobe", "personal")])];
    let s = summarize(
        &view,
        Some(waiting(vec![w_review("kobe", Some(at(9, 30)))])),
    );
    assert_eq!(s.now.count, 0);
    assert_eq!(s.decisions.count, 0);
    assert_eq!(s.waiting.count, 1);
    let r = &s.waiting.items[0];
    assert_eq!(r.kind, ItemKind::Review);
    assert_eq!(r.reason, "review");
    assert_eq!(r.name, None);
    assert_eq!(r.agent, None);
    assert_eq!(r.host.as_deref(), Some("kobe"));
    assert_eq!(r.since_ms, Some(ms(at(9, 30))));
}

#[test]
fn a_crashed_session_is_a_now_item_with_reason_crashed_and_is_not_in_the_badge() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        focuses(Some("kobe"), &[("cody-2", Some("EXPORT-3"))]),
        sessions(
            Some("kobe"),
            &[
                ("cody-2", "crashed", Some("crashed")),
                ("cody-5", "idle", None),
            ],
        ),
    ];
    let s = summarize(&view, Some(waiting(vec![])));
    assert_eq!(s.now.count, 1, "{s:#?}");
    let p = &s.now.items[0];
    assert_eq!(p.kind, ItemKind::SessionProblem);
    assert_eq!(p.reason, "crashed");
    assert_eq!(p.host.as_deref(), Some("kobe"));
    assert!(!p.work);
    assert_eq!(p.name.as_deref(), Some("EXPORT-3"));
    assert_eq!(p.agent, None);
    assert_eq!(s.badge, Some(0));
    assert_eq!(s.not_in_badge.problems, 1);
    assert_identity(&s);
}

#[test]
fn a_problem_session_says_crashed_for_a_crash_and_problem_for_any_other_kind_and_a_stop_is_none() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        sessions(
            Some("kobe"),
            &[
                ("a", "crashed", Some("crashed")),
                ("b", "crashed", Some("crash_loop_guard")),
                ("c", "idle", Some("turn_error")),
                ("d", "idle", Some("api_error")),
                ("e", "idle", Some("rate_limited")),
                ("f", "idle", Some("stopped")),
                ("g", "idle", None),
            ],
        ),
    ];
    let s = summarize(&view, Some(waiting(vec![])));
    let mut reasons: Vec<&str> = s.now.items.iter().map(|i| i.reason.as_str()).collect();
    reasons.sort_unstable();
    assert_eq!(
        reasons,
        vec!["crashed", "crashed", "problem", "problem", "problem"],
        "{s:#?}"
    );
    assert_eq!(s.now.count, 5, "an operator's stop is not a problem");
    assert_eq!(s.not_in_badge.problems, 5);
    assert!(s
        .now
        .items
        .iter()
        .all(|i| i.kind == ItemKind::SessionProblem));
}

#[test]
fn a_problem_session_counts_without_a_push_engine_too() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        sessions(Some("kobe"), &[("a", "crashed", Some("crashed"))]),
    ];
    let s = summarize(&view, None);
    assert_eq!(s.badge, None);
    assert_eq!(s.now.count, 1);
    assert_eq!(s.not_in_badge.problems, 1);
}

#[test]
fn with_nothing_waiting_every_count_is_zero_and_the_activity_is_still_reported() {
    let view = vec![
        hosts(&[("kobe", "personal"), ("wk", "work")]),
        jobs(
            None,
            vec![job("a", "running", "x"), job("b", "running", "y")],
        ),
        jobs(
            Some("kobe"),
            vec![job("c", "running", "z"), job("d", "done", "w")],
        ),
        sessions(
            None,
            &[("own-1", "mid_turn", None), ("own-2", "idle", None)],
        ),
        sessions(
            Some("kobe"),
            &[
                ("cody-1", "mid_turn", None),
                ("cody-2", "awaiting_permission", None),
            ],
        ),
        sessions(Some("wk"), &[("w-1", "mid_turn", None)]),
    ];
    let s = summarize(&view, Some(waiting(vec![])));
    for (what, count, items) in [
        ("now", s.now.count, s.now.items.len()),
        ("waiting", s.waiting.count, s.waiting.items.len()),
        ("decisions", s.decisions.count, s.decisions.items.len()),
        ("held", s.mother.held.count, s.mother.held.items.len()),
        (
            "failed_today",
            s.mother.failed_today.count,
            s.mother.failed_today.items.len(),
        ),
    ] {
        assert_eq!((count, items), (0, 0), "{what}");
    }
    assert_eq!(s.badge, Some(0));
    assert_eq!(
        s.not_in_badge,
        NotInBadge {
            problems: 0,
            private: 0
        }
    );
    assert_eq!(
        s.activity,
        Activity {
            sessions_working: 3,
            mother_running: 3
        },
        "sessions mid-turn, on every host, and Mother's running jobs"
    );
    assert_eq!(s.mother.running, 3);
    assert!(s.stale_hosts.is_empty());
}

#[test]
fn a_work_host_item_never_carries_a_name_or_an_agent() {
    let view = vec![
        hosts(&[("wk", "work")]),
        focuses(
            Some("wk"),
            &[("wk-1", Some("WORK-LABEL")), ("w-9", Some("OTHER-LABEL"))],
        ),
        approval_pending(Some("wk"), "wk-1", 1),
        sessions(Some("wk"), &[("w-9", "idle", Some("turn_error"))]),
        jobs(
            Some("wk"),
            vec![
                held_job(
                    "job-w",
                    "Work job title",
                    "cost_cap",
                    "2026-12-14T08:00:00Z",
                ),
                failed_job("job-wf", "Failed work title", "2026-12-14T09:00:00Z"),
            ],
        ),
    ];
    let s = summarize(
        &view,
        Some(waiting(vec![
            w_approval("wk", "wk-1", AgentClass::Claudia, Some(at(10, 0)), 1),
            w_mother("wk", "job-w", "cost_cap", Some(at(8, 0))),
            w_decision("wk", AgentClass::Perri, Some(at(10, 5))),
            w_review("wk", Some(at(9, 0))),
        ])),
    );
    let all: Vec<&Item> = s
        .now
        .items
        .iter()
        .chain(&s.waiting.items)
        .chain(&s.decisions.items)
        .collect();
    assert_eq!(all.len(), 5, "{s:#?}");
    for item in all {
        assert_eq!(item.host.as_deref(), Some("wk"), "{item:?}");
        assert!(item.work, "{item:?}");
        assert_eq!(item.name, None, "{item:?}");
        assert_eq!(item.agent, None, "{item:?}");
    }
    let jobs: Vec<&Job> = s
        .mother
        .held
        .items
        .iter()
        .chain(&s.mother.failed_today.items)
        .collect();
    assert_eq!(jobs.len(), 2);
    for j in jobs {
        assert_eq!(j.host, "wk");
        assert!(j.work, "{j:?}");
        assert_eq!(j.name, None, "{j:?}");
    }
}

#[test]
fn a_fred_or_teri_decision_is_one_private_item_in_decisions_with_nothing_to_say_of_it() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        decision_request(Some("kobe"), "r-fred", "fred"),
        decision_request(Some("kobe"), "r-teri", "teri"),
    ];
    let s = summarize(
        &view,
        Some(waiting(vec![
            w_decision("kobe", AgentClass::Fred, Some(at(10, 0))),
            w_decision("kobe", AgentClass::Teri, Some(at(10, 1))),
            w_decision("kobe", AgentClass::Perri, Some(at(10, 2))),
        ])),
    );
    assert_eq!(s.decisions.count, 3, "private items are counted: {s:#?}");
    assert_eq!(s.now.count, 0, "a private decision is still not a now item");
    let private: Vec<&Item> = s
        .decisions
        .items
        .iter()
        .filter(|i| i.private == Some(true))
        .collect();
    assert_eq!(private.len(), 2, "{s:#?}");
    for p in private {
        assert_eq!(p.kind, ItemKind::Decision);
        assert_eq!(p.host, None);
        assert_eq!(p.agent, None);
        assert_eq!(p.name, None);
    }
    let public: Vec<&Item> = s
        .decisions
        .items
        .iter()
        .filter(|i| i.private != Some(true))
        .collect();
    assert_eq!(public.len(), 1);
    assert_eq!(public[0].agent.as_deref(), Some("perri"));
    assert_identity(&s);
}

#[test]
fn a_withheld_sensitive_approval_is_one_private_now_item_counted_and_outside_the_badge() {
    let view = vec![hosts(&[("kobe", "personal")])];
    let mut w = waiting(vec![w_approval(
        "kobe",
        "cody-1",
        AgentClass::Claudia,
        Some(at(10, 0)),
        1,
    )]);
    w.withheld_sensitive_approvals = 2;
    let s = summarize(&view, Some(w));
    assert_eq!(s.now.count, 3, "{s:#?}");
    let private: Vec<&Item> = s
        .now
        .items
        .iter()
        .filter(|i| i.private == Some(true))
        .collect();
    assert_eq!(private.len(), 2, "one private item each: {s:#?}");
    for p in private {
        assert_eq!(p.kind, ItemKind::Approval);
        assert_eq!(p.reason, "approval");
        assert_eq!(p.host, None);
        assert_eq!(p.agent, None);
        assert_eq!(p.name, None);
    }
    assert_eq!(s.badge, Some(1), "the badge is the engine's own");
    assert_eq!(s.not_in_badge.private, 2);
    assert_identity(&s);
}

#[test]
fn a_mother_item_says_why_it_waits_in_the_code_the_engine_gave() {
    for reason in [
        "user",
        "adherence_blocked",
        "operator_hold",
        "cost_cap",
        "pipeline_blocked",
        "needs_you",
    ] {
        let view = vec![
            hosts(&[("kobe", "personal")]),
            jobs(Some("kobe"), vec![job("job-1", "awaiting", "T")]),
        ];
        let s = summarize(
            &view,
            Some(waiting(vec![w_mother(
                "kobe",
                "job-1",
                reason,
                Some(at(9, 0)),
            )])),
        );
        assert_eq!(s.waiting.items[0].reason, reason);
    }
}

#[test]
fn a_held_job_says_why_it_is_held_by_paused_reason_then_activity_else_needs_you() {
    let mut pipeline = job("p", "awaiting", "T");
    pipeline["activity"] = json!("pipeline_blocked");
    let mut other = job("o", "awaiting", "T");
    other["activity"] = json!("gate_hold");
    let view = vec![
        hosts(&[("kobe", "personal")]),
        jobs(
            Some("kobe"),
            vec![
                held_job("u", "T", "user", "2026-12-14T09:00:00Z"),
                held_job("a", "T", "adherence_blocked", "2026-12-14T09:01:00Z"),
                held_job("h", "T", "operator_hold", "2026-12-14T09:02:00Z"),
                held_job("c", "T", "cost_cap", "2026-12-14T09:03:00Z"),
                pipeline,
                other,
            ],
        ),
    ];
    let s = summarize(&view, Some(waiting(vec![])));
    let mut reasons: Vec<&str> = s
        .mother
        .held
        .items
        .iter()
        .map(|j| j.reason.as_str())
        .collect();
    reasons.sort_unstable();
    assert_eq!(
        reasons,
        vec![
            "adherence_blocked",
            "cost_cap",
            "needs_you",
            "operator_hold",
            "pipeline_blocked",
            "user"
        ]
    );
}

#[test]
fn a_personal_name_is_one_line_and_at_most_sixty_characters() {
    let long_title = format!("Port   the\nimporter {}", "x".repeat(200));
    let long_label = "L".repeat(200);
    let view = vec![
        hosts(&[("kobe", "personal")]),
        focuses(Some("kobe"), &[("cody-1", Some(long_label.as_str()))]),
        jobs(Some("kobe"), vec![job("job-1", "awaiting", &long_title)]),
    ];
    let s = summarize(
        &view,
        Some(waiting(vec![
            w_approval("kobe", "cody-1", AgentClass::Claudia, Some(at(10, 0)), 1),
            w_mother("kobe", "job-1", "user", Some(at(9, 0))),
        ])),
    );
    let label = s.now.items[0].name.as_deref().expect("a label");
    assert!(label.chars().count() <= 60, "{label}");
    assert!(label.starts_with("LLLL"), "{label}");
    let title = s.waiting.items[0].name.as_deref().expect("a title");
    assert!(title.chars().count() <= 60, "{title}");
    assert!(title.starts_with("Port the importer "), "{title}");
    assert!(!title.contains('\n'));
    assert_eq!(
        s.mother.held.items[0].name.as_deref(),
        Some(title),
        "the held list names the job the same way"
    );
}

#[test]
fn a_focus_with_no_label_is_named_by_its_agent_in_its_repo() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        focuses(Some("kobe"), &[("cody-1", None)]),
    ];
    let s = summarize(
        &view,
        Some(waiting(vec![w_approval(
            "kobe",
            "cody-1",
            AgentClass::Claudia,
            Some(at(10, 0)),
            1,
        )])),
    );
    // The agent is the item's class (Claudia), spoken through the fixed
    // display table, never the focus's own agent name.
    assert_eq!(
        s.now.items[0].name.as_deref(),
        Some("Claudia in Project One")
    );
}

#[test]
fn an_item_whose_focus_or_job_the_view_does_not_know_is_still_an_item_with_no_name() {
    let view = vec![hosts(&[("kobe", "personal")])];
    let s = summarize(
        &view,
        Some(waiting(vec![
            w_approval("kobe", "cody-1", AgentClass::Claudia, Some(at(10, 0)), 1),
            w_mother("kobe", "gone-job", "user", Some(at(9, 0))),
        ])),
    );
    assert_eq!(s.now.count, 1);
    assert_eq!(s.now.items[0].name, None);
    assert_eq!(s.waiting.count, 1);
    assert_eq!(s.waiting.items[0].name, None);
}

#[test]
fn the_primarys_own_items_carry_the_local_host_label_and_are_not_work() {
    let view = vec![
        hosts(&[("wk", "work")]),
        focuses(None, &[("own-1", Some("OWN-1"))]),
        approval_pending(None, "own-1", 1),
        jobs(
            None,
            vec![held_job("job-p", "Own job", "user", "2026-12-14T09:00:00Z")],
        ),
    ];
    let s = summarize(
        &view,
        Some(waiting(vec![
            w_approval(LOCAL, "own-1", AgentClass::Claudia, Some(at(10, 0)), 1),
            w_mother(LOCAL, "job-p", "user", Some(at(9, 0))),
        ])),
    );
    let a = &s.now.items[0];
    assert_eq!(a.host.as_deref(), Some(LOCAL));
    assert!(!a.work);
    assert_eq!(a.name.as_deref(), Some("OWN-1"));
    let m = &s.waiting.items[0];
    assert_eq!(m.host.as_deref(), Some(LOCAL));
    assert!(!m.work);
    assert_eq!(m.name.as_deref(), Some("Own job"));
    assert_eq!(s.mother.held.items[0].host, LOCAL);
}

#[test]
fn a_frame_type_or_key_outside_the_allowlist_is_never_read() {
    let mut view = vec![
        hosts(&[("kobe", "personal")]),
        focuses(Some("kobe"), &[("cody-1", Some("PORT-12"))]),
        approval_pending(Some("kobe"), "cody-1", 1),
    ];
    view[2]["command"] = json!("SEED-UNIT-CMD");
    view.push(
        json!({"type": "approval_card", "host": "kobe", "tag": "cody-1",
                     "command": "SEED-UNIT-CMD"}),
    );
    view.push(json!({"type": "session_turns", "host": "kobe", "text": "SEED-UNIT-TEXT"}));
    let s = summarize(
        &view,
        Some(waiting(vec![w_approval(
            "kobe",
            "cody-1",
            AgentClass::Claudia,
            Some(at(10, 0)),
            1,
        )])),
    );
    let text = serde_json::to_string(&s).unwrap();
    assert!(!text.contains("SEED-UNIT"), "{text}");
    assert!(VOICE_VIEW_FRAMES.contains(&"approval_pending"));
    assert!(!VOICE_VIEW_FRAMES.contains(&"approval_card"));
    assert!(!VOICE_VIEW_FRAMES.contains(&"session_turns"));
}

// ── ordering and the cap ──────────────────────────────────────────────────

#[test]
fn each_group_lists_the_longest_waiting_first_and_an_item_with_no_start_last() {
    let tags = ["cody-1", "cody-2", "cody-3", "cody-4"];
    let view = vec![
        hosts(&[("kobe", "personal")]),
        focuses(
            Some("kobe"),
            &[
                ("cody-1", Some("NEW")),
                ("cody-2", Some("OLD")),
                ("cody-3", Some("NONE")),
                ("cody-4", Some("MID")),
            ],
        ),
    ];
    let items = vec![
        w_approval("kobe", tags[0], AgentClass::Claudia, Some(at(11, 0)), 1),
        w_approval("kobe", tags[1], AgentClass::Claudia, Some(at(8, 0)), 1),
        w_approval("kobe", tags[2], AgentClass::Claudia, None, 1),
        w_approval("kobe", tags[3], AgentClass::Claudia, Some(at(9, 30)), 1),
        w_decision("kobe", AgentClass::Perri, Some(at(11, 0))),
        w_decision("kobe", AgentClass::Claudia, Some(at(7, 0))),
        w_decision("kobe", AgentClass::Mother, None),
        w_review("kobe", Some(at(10, 0))),
        w_review("kobe", Some(at(6, 0))),
    ];
    let s = summarize(&view, Some(waiting(items)));
    assert_eq!(
        names(&s.now.items),
        vec![Some("OLD"), Some("MID"), Some("NEW"), Some("NONE")]
    );
    let decided: Vec<Option<i64>> = s.decisions.items.iter().map(|i| i.since_ms).collect();
    assert_eq!(decided, vec![Some(ms(at(7, 0))), Some(ms(at(11, 0))), None]);
    let reviewed: Vec<Option<i64>> = s.waiting.items.iter().map(|i| i.since_ms).collect();
    assert_eq!(reviewed, vec![Some(ms(at(6, 0))), Some(ms(at(10, 0)))]);
}

#[test]
fn twelve_items_are_spoken_across_the_groups_in_order_and_the_counts_stay_true() {
    // Ten approvals, three held Mother jobs, two decisions: the cap keeps
    // the first twelve in spoken order (now, waiting, decisions).
    let mut view = vec![hosts(&[("kobe", "personal")])];
    let mut items = Vec::new();
    for n in 0..10u32 {
        let tag = format!("cody-{n}");
        view.push(approval_pending(Some("kobe"), &tag, 1));
        items.push(w_approval(
            "kobe",
            &tag,
            AgentClass::Claudia,
            Some(at(8, n)),
            1,
        ));
    }
    for n in 0..3u32 {
        items.push(w_mother(
            "kobe",
            &format!("job-{n}"),
            "user",
            Some(at(7, n)),
        ));
    }
    for n in 0..2u32 {
        items.push(w_decision("kobe", AgentClass::Perri, Some(at(6, n))));
    }
    let s = summarize(&view, Some(waiting(items)));
    assert_eq!(
        (s.now.count, s.waiting.count, s.decisions.count),
        (10, 3, 2),
        "counts are always the true ones"
    );
    assert_eq!(s.now.items.len(), 10);
    assert_eq!(s.waiting.items.len(), 2);
    assert_eq!(s.decisions.items.len(), 0);
    assert_eq!(
        s.now.items.len() + s.waiting.items.len() + s.decisions.items.len(),
        MAX_ITEMS
    );
    // The ones kept in `waiting` are the longest waiting.
    let kept: Vec<Option<i64>> = s.waiting.items.iter().map(|i| i.since_ms).collect();
    assert_eq!(kept, vec![Some(ms(at(7, 0))), Some(ms(at(7, 1)))]);
    assert_identity(&s);
}

#[test]
fn more_now_items_than_the_cap_keep_the_longest_waiting_twelve_and_count_them_all() {
    let mut view = vec![hosts(&[("kobe", "personal")])];
    let mut items = Vec::new();
    // Fifteen approvals, the first listed the newest.
    for n in 0..15u32 {
        let tag = format!("cody-{n}");
        view.push(approval_pending(Some("kobe"), &tag, 1));
        items.push(w_approval(
            "kobe",
            &tag,
            AgentClass::Claudia,
            Some(at(11, 59 - n)),
            1,
        ));
    }
    items.push(w_mother("kobe", "job-1", "user", Some(at(1, 0))));
    items.push(w_decision("kobe", AgentClass::Perri, Some(at(1, 0))));
    let s = summarize(&view, Some(waiting(items)));
    assert_eq!(s.now.count, 15);
    assert_eq!(s.now.items.len(), 12);
    assert_eq!(s.waiting.count, 1);
    assert_eq!(s.waiting.items.len(), 0, "the cap is spent in `now`");
    assert_eq!(s.decisions.count, 1);
    assert_eq!(s.decisions.items.len(), 0);
    let oldest_kept = s.now.items.iter().filter_map(|i| i.since_ms).min().unwrap();
    let newest_kept = s.now.items.iter().filter_map(|i| i.since_ms).max().unwrap();
    assert_eq!(oldest_kept, ms(at(11, 45)));
    assert_eq!(newest_kept, ms(at(11, 56)));
}

#[test]
fn decisions_get_the_room_the_other_groups_leave() {
    let mut view = vec![hosts(&[("kobe", "personal")])];
    let mut items = Vec::new();
    for n in 0..10u32 {
        let tag = format!("cody-{n}");
        view.push(approval_pending(Some("kobe"), &tag, 1));
        items.push(w_approval(
            "kobe",
            &tag,
            AgentClass::Claudia,
            Some(at(8, n)),
            1,
        ));
    }
    for n in 0..4u32 {
        items.push(w_decision("kobe", AgentClass::Perri, Some(at(6, n))));
    }
    let s = summarize(&view, Some(waiting(items)));
    assert_eq!(
        (
            s.now.items.len(),
            s.waiting.items.len(),
            s.decisions.items.len()
        ),
        (10, 0, 2)
    );
    assert_eq!(s.decisions.count, 4);
}

// ── the badge ─────────────────────────────────────────────────────────────

#[test]
fn the_badge_is_the_waiting_lists_own_badge() {
    let view = vec![hosts(&[("kobe", "personal")])];
    let mut w = waiting(vec![w_review("kobe", Some(at(9, 0)))]);
    w.badge = 7;
    let s = summarize(&view, Some(w));
    assert!(s.complete, "an engine answered");
    assert_eq!(s.badge, Some(7), "never recounted from the groups");
}

#[test]
fn the_counts_add_up_with_one_crashed_session_and_one_withheld_sensitive_approval() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        sessions(Some("kobe"), &[("cody-2", "crashed", Some("crashed"))]),
        jobs(
            Some("kobe"),
            vec![held_job("job-1", "T", "user", "2026-12-14T09:00:00Z")],
        ),
    ];
    let mut w = waiting(vec![
        w_approval("kobe", "cody-1", AgentClass::Claudia, Some(at(10, 0)), 1),
        w_mother("kobe", "job-1", "user", Some(at(9, 0))),
        w_review("kobe", Some(at(9, 30))),
        w_decision("kobe", AgentClass::Perri, Some(at(10, 30))),
        w_decision("kobe", AgentClass::Fred, Some(at(10, 31))),
    ]);
    w.withheld_sensitive_approvals = 1;
    let s = summarize(&view, Some(w));
    assert_eq!(s.badge, Some(5));
    assert_eq!(
        s.not_in_badge,
        NotInBadge {
            problems: 1,
            private: 1
        }
    );
    // 1 approval + 1 problem + 1 private in now; 2 waiting; 2 decisions.
    assert_eq!((s.now.count, s.waiting.count, s.decisions.count), (3, 2, 2));
    assert_identity(&s);
}

#[test]
fn what_the_device_turned_off_is_absent_from_the_groups_even_when_the_view_still_holds_it() {
    // The view carries a held Mother job and an open decision, but the
    // device's own list (its kind switches applied) lists neither.
    let view = vec![
        hosts(&[("kobe", "personal")]),
        jobs(
            Some("kobe"),
            vec![held_job("job-1", "T", "user", "2026-12-14T09:00:00Z")],
        ),
        decision_request(Some("kobe"), "r1", "perri"),
        approval_pending(Some("kobe"), "cody-1", 1),
    ];
    let s = summarize(
        &view,
        Some(waiting(vec![w_approval(
            "kobe",
            "cody-1",
            AgentClass::Claudia,
            Some(at(10, 0)),
            1,
        )])),
    );
    assert_eq!(s.badge, Some(1));
    assert_eq!(s.waiting.count, 0, "{s:#?}");
    assert_eq!(s.decisions.count, 0, "{s:#?}");
    assert_eq!(s.now.count, 1);
    assert_identity(&s);
    // The Mother summary is the view's, whatever the device wants to hear.
    assert_eq!(s.mother.held.count, 1);
}

#[test]
fn without_a_push_engine_the_badge_is_null_and_the_groups_come_from_the_view() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        focuses(Some("kobe"), &[("cody-1", Some("PORT-12"))]),
        approval_pending(Some("kobe"), "cody-1", 2),
        approval_pending(Some("kobe"), "cody-7", 0),
        decision_request(Some("kobe"), "r-open", "perri"),
        decision_request(Some("kobe"), "r-done", "perri"),
        decision_resolved(Some("kobe"), "r-done"),
        jobs(
            Some("kobe"),
            vec![
                held_job("job-1", "Port the importer", "user", "2026-12-14T09:00:00Z"),
                job("job-2", "running", "busy"),
            ],
        ),
    ];
    let s = summarize(&view, None);
    assert_eq!(s.badge, None, "no engine, no badge: null, never 0");
    assert!(
        !s.complete,
        "the needs-me groups are partial without an engine"
    );
    assert_eq!(s.now.count, 1, "{s:#?}");
    assert_eq!(s.now.items[0].kind, ItemKind::Approval);
    assert_eq!(s.now.items[0].name.as_deref(), Some("PORT-12"));
    assert_eq!(s.now.items[0].approvals, Some(2));
    assert_eq!(s.waiting.count, 1);
    assert_eq!(s.waiting.items[0].kind, ItemKind::MotherJob);
    assert_eq!(
        s.waiting.items[0].name.as_deref(),
        Some("Port the importer")
    );
    assert_eq!(s.decisions.count, 1, "an answered decision is not open");
    assert_eq!(s.decisions.items[0].kind, ItemKind::Decision);
    assert_eq!(s.decisions.items[0].agent.as_deref(), Some("perri"));
    assert_eq!(
        s.not_in_badge,
        NotInBadge {
            problems: 0,
            private: 0
        }
    );
}

#[test]
fn without_a_push_engine_there_are_no_reviews_and_a_fred_decision_is_still_private() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        decision_request(Some("kobe"), "r-fred", "fred"),
    ];
    let s = summarize(&view, None);
    assert_eq!(s.waiting.count, 0, "reviews are absent without an engine");
    assert_eq!(s.decisions.count, 1);
    let d = &s.decisions.items[0];
    assert_eq!(d.private, Some(true));
    assert_eq!(d.host, None);
    assert_eq!(d.agent, None);
}

// ── Mother ────────────────────────────────────────────────────────────────

#[test]
fn mother_counts_running_and_queued_jobs_over_every_host_in_the_view() {
    let view = vec![
        hosts(&[("kobe", "personal"), ("wk", "work")]),
        jobs(
            None,
            vec![job("p1", "running", "a"), job("p2", "queued", "b")],
        ),
        jobs(
            Some("kobe"),
            vec![
                job("k1", "running", "c"),
                job("k2", "queued", "d"),
                job("k3", "queued", "e"),
                job("k4", "done", "f"),
            ],
        ),
        jobs(
            Some("wk"),
            vec![job("w1", "running", "g"), job("w2", "cancelled", "h")],
        ),
    ];
    let s = summarize(&view, Some(waiting(vec![])));
    assert_eq!(s.mother.running, 3);
    assert_eq!(s.mother.queued, 3);
    assert_eq!(s.activity.mother_running, 3);
    assert_eq!(s.mother.held.count, 0);
}

#[test]
fn held_jobs_are_the_awaiting_ones_longest_held_first() {
    let view = vec![
        hosts(&[("kobe", "personal"), ("wk", "work")]),
        jobs(
            Some("kobe"),
            vec![
                held_job("new", "NEW", "user", "2026-12-14T11:00:00Z"),
                held_job("old", "OLD", "user", "2026-12-14T07:00:00Z"),
                job("running", "running", "RUN"),
            ],
        ),
        jobs(
            Some("wk"),
            vec![held_job("mid", "MID", "cost_cap", "2026-12-14T09:00:00Z")],
        ),
    ];
    let s = summarize(&view, Some(waiting(vec![])));
    assert_eq!(s.mother.held.count, 3);
    let order: Vec<(&str, Option<i64>)> = s
        .mother
        .held
        .items
        .iter()
        .map(|j| (j.host.as_str(), j.since_ms))
        .collect();
    assert_eq!(
        order,
        vec![
            ("kobe", Some(ms(at(7, 0)))),
            ("wk", Some(ms(at(9, 0)))),
            ("kobe", Some(ms(at(11, 0)))),
        ]
    );
    assert_eq!(s.mother.held.items[0].name.as_deref(), Some("OLD"));
    assert_eq!(
        s.mother.held.items[1].name, None,
        "a work host's job has no name"
    );
}

#[test]
fn a_failure_counts_for_today_from_the_day_start_and_one_millisecond_before_is_excluded() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        jobs(
            Some("kobe"),
            vec![
                failed_job("on", "ON", "2026-12-14T06:00:00.000Z"),
                failed_job("after", "AFTER", "2026-12-14T09:00:00Z"),
                failed_job("before", "BEFORE", "2026-12-14T05:59:59.999Z"),
                failed_job("yesterday", "YESTERDAY", "2026-12-13T12:00:00Z"),
                job("never-finished", "failed", "NOFINISH"),
            ],
        ),
    ];
    let s = summarize(&view, Some(waiting(vec![])));
    let mut got: Vec<&str> = s
        .mother
        .failed_today
        .items
        .iter()
        .filter_map(|j| j.name.as_deref())
        .collect();
    got.sort_unstable();
    assert_eq!(got, vec!["AFTER", "ON"], "{s:#?}");
    assert_eq!(s.mother.failed_today.count, 2);
    for j in &s.mother.failed_today.items {
        assert!(!j.reason.is_empty());
        assert!(
            j.reason.chars().all(|c| c.is_ascii_lowercase() || c == '_'),
            "a reason is a code: {j:?}"
        );
        assert!(j.since_ms.is_some());
    }
}

#[test]
fn with_no_day_start_or_a_negative_one_a_failure_counts_when_it_is_within_the_last_day() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        jobs(
            Some("kobe"),
            vec![
                failed_job("recent", "RECENT", "2026-12-13T13:00:00Z"),
                failed_job("old", "OLD", "2026-12-13T11:00:00Z"),
            ],
        ),
    ];
    for day in [None, Some(-1), Some(i64::MIN)] {
        let s = build(&view, Some(waiting(vec![])), &[], LOCAL, day, now());
        let got: Vec<&str> = s
            .mother
            .failed_today
            .items
            .iter()
            .filter_map(|j| j.name.as_deref())
            .collect();
        assert_eq!(got, vec!["RECENT"], "day_start_ms {day:?}");
        assert_eq!(s.mother.failed_today.count, 1, "day_start_ms {day:?}");
    }
}

// ── stale hosts ───────────────────────────────────────────────────────────

#[test]
fn a_satellite_the_registry_knows_that_is_not_connected_is_a_stale_host() {
    let view = vec![hosts(&[("kobe", "personal"), ("wk", "work")])];
    let registry = vec![
        RegistrySatellite {
            host: "kobe".into(),
            last_seen: Some(at(11, 59)),
            work: false,
        },
        RegistrySatellite {
            host: "wk".into(),
            last_seen: Some(at(11, 58)),
            work: true,
        },
        RegistrySatellite {
            host: "oslo".into(),
            last_seen: Some(at(8, 0)),
            work: false,
        },
        RegistrySatellite {
            host: "wk-old".into(),
            last_seen: None,
            work: true,
        },
    ];
    let s = build(
        &view,
        Some(waiting(vec![])),
        &registry,
        LOCAL,
        Some(day_start()),
        now(),
    );
    let mut stale = s.stale_hosts.clone();
    stale.sort_by(|a, b| a.host.cmp(&b.host));
    assert_eq!(
        stale,
        vec![
            StaleHost {
                host: "oslo".into(),
                work: false,
                last_seen_ms: Some(ms(at(8, 0)))
            },
            StaleHost {
                host: "wk-old".into(),
                work: true,
                last_seen_ms: None
            },
        ]
    );
}

#[test]
fn a_connected_host_the_registry_does_not_list_is_not_stale_and_nothing_enrolled_is_none() {
    let view = vec![hosts(&[("kobe", "personal")])];
    let s = summarize(&view, Some(waiting(vec![])));
    assert!(s.stale_hosts.is_empty());
    let registry = vec![RegistrySatellite {
        host: "kobe".into(),
        last_seen: Some(at(11, 59)),
        work: false,
    }];
    let s = build(&view, None, &registry, LOCAL, None, now());
    assert!(s.stale_hosts.is_empty(), "{s:#?}");
}

// ── the phone's own screens ───────────────────────────────────────────────

/// The waiting list a phone was given (`push_waiting`, in the view) with the
/// join keys the engine holds for each item.
fn waiting_from_parity(fixture: &Value) -> (VoiceWaiting, u32) {
    let frame = fixture["view"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["type"] == "push_waiting")
        .expect("the phone's own push_waiting");
    let facts = &fixture["engine_facts"];
    let mut items = Vec::new();
    for item in frame["items"].as_array().unwrap() {
        let fact = &facts["items"][item["item_ref"].as_str().unwrap()];
        items.push(VoiceWaitingItem {
            kind: serde_json::from_value(item["kind"].clone()).unwrap(),
            host: item["host"].as_str().unwrap().into(),
            agent: item
                .get("agent_class")
                .map(|c| serde_json::from_value(c.clone()).unwrap()),
            since: item
                .get("since")
                .map(|s| s.as_str().unwrap().parse().unwrap()),
            approvals: fact["approvals"].as_u64().unwrap_or(0) as u32,
            reason: fact["reason"].as_str().map(|r| match r {
                "user" => "user",
                "needs_you" => "needs_you",
                other => panic!("a reason this fixture does not use: {other}"),
            }),
            join: fact["join"].as_str().map(str::to_string),
            sensitive: false,
        });
    }
    let badge = frame["badge"].as_u64().unwrap() as u32;
    (
        VoiceWaiting {
            items,
            badge,
            reviews_current: true,
            withheld_sensitive_approvals: facts["withheld_sensitive_approvals"].as_u64().unwrap()
                as usize,
        },
        badge,
    )
}

#[test]
fn the_summary_agrees_with_what_the_phones_own_screens_count_from_the_same_view() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/voice/view-parity.json"
    ))
    .expect("view-parity.json");
    let view: Vec<Value> = fixture["view"].as_array().unwrap().clone();
    let (w, badge) = waiting_from_parity(&fixture);
    let s = build(
        &view,
        Some(w),
        &[],
        fixture["local_host"].as_str().unwrap(),
        Some(fixture["day_start_ms"].as_i64().unwrap()),
        fixture["now"].as_str().unwrap().parse().unwrap(),
    );
    let expect = &fixture["expect"];
    let n = |k: &str| expect[k].as_u64().unwrap() as usize;

    // The summary meets its own expectations ...
    assert_eq!(s.badge, Some(expect["badge"].as_u64().unwrap() as u32));
    assert_eq!(
        badge,
        s.badge.unwrap(),
        "the frame's badge is the summary's"
    );
    assert_eq!(s.now.count, n("now"), "{s:#?}");
    assert_eq!(s.waiting.count, n("waiting"), "{s:#?}");
    assert_eq!(s.decisions.count, n("decisions"), "{s:#?}");
    assert_eq!(s.not_in_badge.problems, n("problems"));
    assert_eq!(s.not_in_badge.private, n("private"));

    // ... and agrees with each of the phone's screens.
    let approvals_not_private = s
        .now
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Approval && i.private != Some(true))
        .count();
    assert_eq!(
        s.decisions.count + approvals_not_private,
        n("sessions"),
        "Sessions: decisions and approvals"
    );
    let mother = s
        .waiting
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::MotherJob)
        .count();
    assert_eq!(mother, n("queue"), "Queue: Mother items");
    let reviews = s
        .waiting
        .items
        .iter()
        .filter(|i| i.kind == ItemKind::Review)
        .count();
    assert_eq!(reviews, n("perri"), "Perri: reviews");
    assert_identity(&s);
}

fn sensitive(mut w: VoiceWaitingItem) -> VoiceWaitingItem {
    w.sensitive = true;
    w
}

#[test]
fn an_item_on_a_sensitive_focus_or_job_is_private_whatever_its_agent_and_is_counted() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        focuses(Some("kobe"), &[("secret-focus", Some("SEED-LABEL"))]),
    ];
    let s = summarize(
        &view,
        Some(waiting(vec![
            sensitive(w_decision("kobe", AgentClass::Claudia, Some(at(10, 0)))),
            sensitive(w_decision("kobe", AgentClass::Perri, Some(at(10, 1)))),
            sensitive(w_decision("kobe", AgentClass::Other, Some(at(10, 2)))),
            sensitive(w_approval(
                "kobe",
                "secret-focus",
                AgentClass::Claudia,
                Some(at(10, 3)),
                1,
            )),
            sensitive(w_mother("kobe", "job-s", "user", Some(at(9, 0)))),
        ])),
    );
    assert_eq!((s.now.count, s.waiting.count, s.decisions.count), (1, 1, 3));
    for item in s
        .now
        .items
        .iter()
        .chain(&s.waiting.items)
        .chain(&s.decisions.items)
    {
        assert_eq!(item.private, Some(true), "{item:?}");
        assert_eq!((&item.host, &item.agent, &item.name), (&None, &None, &None));
    }
    let text = serde_json::to_string(&s).unwrap();
    assert!(!text.contains("SEED-") && !text.contains("kobe"), "{text}");
    assert_identity(&s);
}

#[test]
fn a_future_day_start_is_capped_at_now_so_failed_today_is_not_emptied() {
    let view = vec![
        hosts(&[("kobe", "personal")]),
        jobs(
            Some("kobe"),
            vec![failed_job("job-f", "T", "2026-12-14T12:00:00Z")],
        ),
    ];
    let s = build(&view, None, &[], LOCAL, Some(ms(now()) + 86_400_000), now());
    assert_eq!(s.mother.failed_today.count, 1, "{s:#?}");
}

// Bites: a work org's, an unknown org's or a PHI repo's name spoken in a focus name (the same
// rule as the wall); a personal org losing its name.
#[test]
fn a_focus_name_carries_its_repo_only_for_a_known_personal_owner_and_never_a_phi_repo() {
    let cfg = crate::config::PushConfig {
        work_owners: vec!["Acme Corp".to_string()],
        phi_repos: vec!["secret-repo".to_string()],
        ..Default::default()
    };
    let cases = [
        (Some("Carefeed"), "MARKER-WORK-DEFAULT", false),
        (Some("Acme Corp"), "MARKER-WORK-CONFIG", false),
        (None, "MARKER-UNKNOWN", false),
        (Some("Personal"), "secret-repo", false),
        (Some("Personal"), "MARKER-PERSONAL", true),
    ];
    for (org, project, shown) in cases {
        let mut focus = focuses(Some("kobe"), &[("cody-1", None)]);
        let entry = &mut focus["focuses"][0];
        entry["project_name"] = json!(project);
        match org {
            Some(org) => entry["org"] = json!(org),
            None => {
                entry.as_object_mut().unwrap().remove("org");
            }
        }
        let view = vec![hosts(&[("kobe", "personal")]), focus];
        let waiting = waiting(vec![w_approval(
            "kobe",
            "cody-1",
            AgentClass::Claudia,
            Some(at(10, 0)),
            1,
        )]);
        let s = build_with(
            &view,
            Some(waiting),
            &[],
            LOCAL,
            Some(day_start()),
            now(),
            RepoRule::from_config(&cfg),
        );
        let text = serde_json::to_string(&s).unwrap();
        assert_eq!(text.contains(project), shown, "{org:?} {project}: {text}");
        assert!(
            text.contains("Claudia"),
            "control: the agent is still named: {text}"
        );
    }
}

// Bites: a work-owned PR's job title, or a work-org focus's label, being spoken on a personal host.
#[test]
fn a_work_owned_job_and_a_work_org_focus_label_are_not_spoken() {
    let mut focus = focuses(Some("kobe"), &[("cody-1", Some("MARK-LABEL"))]);
    focus["focuses"][0]["org"] = json!("Carefeed");
    let mut work_job = held_job("job-1", "MARK-WORK-TITLE", "user", "2026-12-14T09:00:00Z");
    work_job["pr_url"] = json!("https://github.com/Carefeed/tool/pull/1");
    let mut own_job = held_job("job-2", "MARK-OWN-TITLE", "user", "2026-12-14T09:00:00Z");
    own_job["pr_url"] = json!("https://github.com/personal/tool/pull/1");
    let view = vec![
        hosts(&[("kobe", "personal")]),
        focus,
        approval_pending(Some("kobe"), "cody-1", 1),
        jobs(Some("kobe"), vec![work_job, own_job]),
    ];
    let s = summarize(
        &view,
        Some(waiting(vec![
            w_approval("kobe", "cody-1", AgentClass::Claudia, Some(at(10, 0)), 1),
            w_mother("kobe", "job-1", "user", Some(at(9, 0))),
            w_mother("kobe", "job-2", "user", Some(at(9, 0))),
        ])),
    );
    let text = serde_json::to_string(&s).unwrap();
    for never in ["MARK-LABEL", "MARK-WORK-TITLE"] {
        assert!(!text.contains(never), "{never}: {text}");
    }
    assert!(text.contains("MARK-OWN-TITLE"), "{text}");
}

// ── what the answer says it knows ─────────────────────────────────────────

/// A zero that may be spoken needs the builder to say what it rests on: the
/// review flag is the waiting list's own, and without an engine there is none.
/// `jobs_current` is the route's to set (it knows the feed); a view holding a
/// job frame is no evidence that the latest `mother list` succeeded.
#[test]
fn the_builder_takes_reviews_current_from_the_waiting_list_and_never_claims_jobs_current() {
    let view = vec![jobs(Some("kobe"), vec![])];
    for current in [true, false] {
        let mut w = waiting(vec![]);
        w.reviews_current = current;
        let s = summarize(&view, Some(w));
        assert_eq!(s.reviews_current, current);
        assert!(!s.jobs_current);
    }
    let none = summarize(&view, None);
    assert!(!none.reviews_current, "no engine, nothing known of reviews");
    assert!(!none.jobs_current);
    // Both are always on the wire, false included.
    let json = serde_json::to_value(&none).unwrap();
    assert_eq!(json["reviews_current"], false);
    assert_eq!(json["jobs_current"], false);
}
