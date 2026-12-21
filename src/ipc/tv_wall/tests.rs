//! Unit tests of the wall builder (`super::build`, `docs/device-tv.md` T5 and
//! T6) over canned device views.
//!
//! Every frame is written as the daemon's own `ServerMsg` (a canned frame is
//! decoded as the real type and written again, so a wrong field name fails
//! here, not in the TV). A test names the Mac input it mirrors where it has one:
//! a pending approval is the Mac's slot 1 (red), a session problem is its red
//! problem, a Mother job held, awaiting or failed is its slot 2, an open decision
//! is the Mac's attention dot (a TV "waiting").
//!
//! Every test carries a `// Bites:` line: the change to the builder that would
//! make it fail. Placeholders only: hosts `host-a` (the primary), `host-b`,
//! `host-c`, `host-d`; focus names like "A session in Project One".

use super::*;
use crate::ipc::devices::{Level, TvProfile};
use crate::ipc::peer::disclosable_text;
use crate::ipc::protocol::ServerMsg;
use crate::mother::WORK_SEND_JOB_LABEL;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

const SALT: &[u8] = b"salt-one-for-the-tests";
const OTHER_SALT: &[u8] = b"salt-two-for-the-tests";
const PRIMARY: &str = "host-a";
const FAKE_GH_TOKEN: &str = "ghp_FAKEfakeFAKEfake0123456789abcd";

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap()
}

fn at(h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 14, h, m, 0).unwrap()
}

fn ms(t: DateTime<Utc>) -> i64 {
    t.timestamp_millis()
}

// ── frames, as the daemon's own types write them ──────────────────────────────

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

fn meta_json(tag: &str, agent: &str, project: Option<&str>) -> Value {
    let mut f = json!({
        "tag": tag, "agent_name": agent, "display_name": "Some Display Name",
        "is_built_in": false, "org": "Personal",
    });
    if let Some(p) = project {
        f["project_name"] = json!(p);
    }
    f
}

fn sessions_frame(host: Option<&str>, list: Vec<Value>) -> Value {
    real(on(
        json!({"type": "session_list_resp", "sessions": list}),
        host,
    ))
}

fn focuses_frame(host: Option<&str>, list: Vec<Value>) -> Value {
    real(on(
        json!({"type": "focus_list_resp", "focuses": list}),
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

fn held_json(id: &str, title: &str) -> Value {
    json!({"id": id, "state": "awaiting", "title": title, "activity": "gate_hold",
           "paused_at": "2026-12-14T09:00:00Z"})
}

fn failed_json(id: &str, title: &str, finished_at: &str) -> Value {
    json!({"id": id, "state": "failed", "title": title, "finished_at": finished_at})
}

/// One focus, as the view describes it: a registry entry and a session.
#[derive(Clone)]
struct Fx {
    host: Option<&'static str>,
    tag: String,
    agent: &'static str,
    project: Option<String>,
    org: Option<&'static str>,
    state: &'static str,
    problem: Option<&'static str>,
    label: Option<String>,
    summary: Option<String>,
}

/// A focus of agent `cody` in "Project One", idle, on `host` (`None`: the primary).
fn fx(host: Option<&'static str>, tag: &str) -> Fx {
    Fx {
        host,
        tag: tag.to_string(),
        agent: "cody",
        project: Some("Project One".to_string()),
        org: Some("Personal"),
        state: "idle",
        problem: None,
        label: None,
        summary: None,
    }
}

impl Fx {
    fn working(mut self) -> Self {
        self.state = "mid_turn";
        self
    }

    fn crashed(mut self) -> Self {
        self.state = "crashed";
        self.problem = Some("crashed");
        self
    }

    fn problem(mut self, p: &'static str) -> Self {
        self.problem = Some(p);
        self
    }

    fn agent(mut self, a: &'static str) -> Self {
        self.agent = a;
        self
    }

    fn project(mut self, p: &str) -> Self {
        self.project = Some(p.to_string());
        self
    }

    fn no_project(mut self) -> Self {
        self.project = None;
        self
    }

    fn label(mut self, l: &str) -> Self {
        self.label = Some(l.to_string());
        self
    }

    fn summary(mut self, s: &str) -> Self {
        self.summary = Some(s.to_string());
        self
    }

    fn session(&self) -> Value {
        session_json(&self.tag, self.agent, self.state, self.problem)
    }

    fn meta(&self) -> Value {
        let mut m = meta_json(&self.tag, self.agent, self.project.as_deref());
        match self.org {
            Some(org) => m["org"] = json!(org),
            None => {
                m.as_object_mut().unwrap().remove("org");
            }
        }
        if let Some(l) = &self.label {
            m["label"] = json!(l);
        }
        if let Some(s) = &self.summary {
            m["session_summary"] = json!(s);
        }
        m
    }
}

/// A view: the `hosts` frame listing `online` satellites, then each host's
/// session list and focus list, then `extra` frames.
fn view(online: &[&str], fxs: &[Fx], extra: Vec<Value>) -> Vec<Value> {
    let mut out = vec![hosts_frame(online)];
    let mut by_host: BTreeMap<Option<&'static str>, (Vec<Value>, Vec<Value>)> = BTreeMap::new();
    for f in fxs {
        let entry = by_host.entry(f.host).or_default();
        entry.0.push(f.session());
        entry.1.push(f.meta());
    }
    for (host, (sessions, metas)) in by_host {
        out.push(sessions_frame(host, sessions));
        out.push(focuses_frame(host, metas));
    }
    out.extend(extra);
    out
}

// ── inputs ────────────────────────────────────────────────────────────────────

fn sat(host: &str) -> SatelliteState {
    SatelliteState {
        host: host.to_string(),
        last_seen: Some(at(11, 30)),
    }
}

/// The registry's satellites and the config's `names_hosts`.
fn states(sats: &[&str], names: &[&str]) -> HostStates {
    HostStates {
        primary: PRIMARY.to_string(),
        satellites: sats.iter().map(|h| sat(h)).collect(),
        names_hosts: names.iter().map(|h| h.to_string()).collect(),
        ..Default::default()
    }
}

fn profile(hosts: &[(&str, Level)], focuses: &[(&str, Level)]) -> TvProfile {
    TvProfile {
        hosts: hosts.iter().map(|(h, l)| (h.to_string(), *l)).collect(),
        focuses: focuses.iter().map(|(h, l)| (h.to_string(), *l)).collect(),
    }
}

fn plain() -> TvProfile {
    TvProfile::default()
}

fn make(view: &[Value], hs: &HostStates, p: &TvProfile) -> TvWall {
    build(view, hs, p, false, SALT, now())
}

// ── reading the answer ────────────────────────────────────────────────────────

fn col<'a>(w: &'a TvWall, host: &str) -> &'a HostColumn {
    w.hosts
        .iter()
        .find(|h| h.host == host)
        .unwrap_or_else(|| panic!("no column for {host}: {:?}", hosts_of(w)))
}

fn hosts_of(w: &TvWall) -> Vec<String> {
    w.hosts.iter().map(|h| h.host.clone()).collect()
}

fn tiles<'a>(w: &'a TvWall, host: &str) -> &'a [Tile] {
    col(w, host)
        .tiles
        .as_deref()
        .unwrap_or_else(|| panic!("{host} has no tiles: {:?}", col(w, host)))
}

fn tile_names(w: &TvWall, host: &str) -> Vec<String> {
    tiles(w, host).iter().map(|t| t.name.clone()).collect()
}

fn jobs_of(w: &TvWall) -> Vec<&JobRow> {
    w.mother
        .jobs
        .as_deref()
        .unwrap_or_default()
        .iter()
        .collect()
}

fn text_of(w: &TvWall) -> String {
    serde_json::to_string(w).expect("serialise the wall")
}

/// The summary, which is never grey whatever the view.
fn summary_of(view: &[Value], hs: &HostStates, p: &TvProfile) -> Summary {
    let w = make(view, hs, p);
    assert_ne!(w.summary.state, Dot::Grey, "the primary never says grey");
    w.summary
}

fn zero() -> Counts {
    Counts::default()
}

// ── 1. the summary and its bar inputs ─────────────────────────────────────────

// Bites: a pending approval not counted as "now" (the Mac's slot 1), or counted as waiting.
#[test]
fn a_pending_approval_on_a_shown_online_focus_is_red_now() {
    let v = view(
        &["host-b"],
        &[fx(Some("host-b"), "cody-1")],
        vec![approval(Some("host-b"), "cody-1", 1)],
    );
    let w = make(&v, &states(&["host-b"], &["host-b"]), &plain());
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Red,
            now: 1,
            waiting: 0
        }
    );
    assert_eq!(col(&w, "host-b").dot, Dot::Red);
    assert_eq!(
        col(&w, "host-b").counts,
        Counts {
            blocked: 1,
            ..zero()
        }
    );
}

// Bites: any problem kind not red (the Mac's red problem: last_problem / the Crashed state),
// or the operator's own stop red.
#[test]
fn a_crashed_session_or_a_failed_last_turn_is_red_and_a_stop_is_not() {
    let hs = states(&["host-b"], &["host-b"]);
    for problem in [
        "crashed",
        "crash_loop_guard",
        "turn_error",
        "api_error",
        "rate_limited",
        "login_hold",
        "send_refused",
        "no_text",
    ] {
        let v = view(
            &["host-b"],
            &[fx(Some("host-b"), "cody-1").problem(problem)],
            vec![],
        );
        let s = summary_of(&v, &hs, &plain());
        assert_eq!(
            s,
            Summary {
                state: Dot::Red,
                now: 1,
                waiting: 0
            },
            "{problem}"
        );
    }
    // The Crashed state with no recorded problem is red too.
    let mut crashed = fx(Some("host-b"), "cody-1");
    crashed.state = "crashed";
    let s = summary_of(&view(&["host-b"], &[crashed], vec![]), &hs, &plain());
    assert_eq!(s.state, Dot::Red);

    let stopped = view(
        &["host-b"],
        &[fx(Some("host-b"), "cody-1").problem("stopped")],
        vec![],
    );
    // A stopped session is red on the Mac ("crashed or was stopped"), so it is red here.
    let s = summary_of(&stopped, &hs, &plain());
    assert_eq!(
        s,
        Summary {
            state: Dot::Red,
            now: 1,
            waiting: 0
        }
    );
}

// Bites: a held, awaiting or recently failed Mother job not amber (the Mac's slot 2), or
// counted red.
#[test]
fn a_mother_job_awaiting_held_or_failed_in_the_last_day_is_amber_waiting() {
    let hs = states(&["host-b"], &["host-b"]);
    let cases: Vec<(&str, Value)> = vec![
        ("awaiting", job_json("j1", "awaiting", "Job")),
        ("held at a gate", held_json("j1", "Job")),
        (
            "failed 2h ago",
            failed_json("j1", "Job", "2026-12-14T10:00:00Z"),
        ),
        (
            "failed 23h ago",
            failed_json("j1", "Job", "2026-12-13T13:00:00Z"),
        ),
    ];
    for (what, job) in cases {
        let v = view(
            &["host-b"],
            &[],
            vec![jobs_frame(Some("host-b"), vec![job])],
        );
        let s = summary_of(&v, &hs, &plain());
        assert_eq!(
            s,
            Summary {
                state: Dot::Amber,
                now: 0,
                waiting: 1
            },
            "{what}"
        );
    }
    let primary_job = view(
        &[],
        &[],
        vec![jobs_frame(None, vec![job_json("j1", "awaiting", "Job")])],
    );
    let s = summary_of(&primary_job, &hs, &plain());
    assert_eq!(s.state, Dot::Amber, "the primary's own job");
}

// Bites: a failure older than a day, a queued, running or succeeded job counted as waiting.
#[test]
fn an_old_failure_and_a_running_queued_or_finished_job_leave_it_green() {
    let hs = states(&["host-b"], &["host-b"]);
    let v = view(
        &["host-b"],
        &[],
        vec![jobs_frame(
            Some("host-b"),
            vec![
                failed_json("old", "Old", "2026-12-13T11:59:00Z"),
                job_json("undated", "failed", "Undated"),
                job_json("run", "running", "Run"),
                job_json("queued", "queued", "Queued"),
                job_json("done", "succeeded", "Done"),
            ],
        )],
    );
    let w = make(&v, &hs, &plain());
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Green,
            now: 0,
            waiting: 0
        }
    );
    assert_eq!(
        (w.mother.running, w.mother.awaiting, w.mother.failed),
        (1, 0, 0)
    );
}

// Bites: tracker needs-you not read (a "needs you" item waits unseen), or read as red.
#[test]
fn a_tracker_item_that_needs_you_is_amber_and_none_is_nothing() {
    let hs = states(&["host-b"], &["host-b"]);
    let f = [fx(Some("host-b"), "cody-1")];
    let v = view(&["host-b"], &f, vec![tracker(Some("host-b"), "cody-1", 2)]);
    let w = make(&v, &hs, &plain());
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Amber,
            now: 0,
            waiting: 1
        }
    );
    assert_eq!(
        col(&w, "host-b").counts,
        Counts {
            waiting: 1,
            ..zero()
        }
    );
    assert_eq!(
        tiles(&w, "host-b")[0].waiting_items,
        WaitingItems {
            approvals: 0,
            decisions: 0,
            tracker: 2
        }
    );

    let v = view(&["host-b"], &f, vec![tracker(Some("host-b"), "cody-1", 0)]);
    assert_eq!(summary_of(&v, &hs, &plain()).state, Dot::Green);
}

// Bites: an open decision red (the voice summary's band), or a resolved one still counted.
#[test]
fn an_open_decision_is_amber_never_red_and_a_resolved_one_is_nothing() {
    let hs = states(&["host-b"], &["host-b"]);
    let f = [fx(Some("host-b"), "cody-1")];
    let open = view(
        &["host-b"],
        &f,
        vec![decision(Some("host-b"), "cody-1", "r1")],
    );
    let w = make(&open, &hs, &plain());
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Amber,
            now: 0,
            waiting: 1
        }
    );
    assert_eq!(
        tiles(&w, "host-b")[0].waiting_items,
        WaitingItems {
            approvals: 0,
            decisions: 1,
            tracker: 0
        }
    );

    let done = view(
        &["host-b"],
        &f,
        vec![
            decision(Some("host-b"), "cody-1", "r1"),
            resolved(Some("host-b"), "cody-1", "r1"),
        ],
    );
    assert_eq!(
        summary_of(&done, &hs, &plain()),
        Summary {
            state: Dot::Green,
            now: 0,
            waiting: 0
        }
    );
}

// Bites: amber beating red, or the waiting count dropping what is waiting when something is red.
#[test]
fn red_beats_amber_and_the_waiting_count_still_counts_what_waits() {
    let hs = states(&["host-b"], &["host-b"]);
    let f = [fx(Some("host-b"), "cody-1"), fx(Some("host-b"), "cody-2")];
    let v = view(
        &["host-b"],
        &f,
        vec![
            approval(Some("host-b"), "cody-1", 1),
            decision(Some("host-b"), "cody-2", "r1"),
            jobs_frame(
                Some("host-b"),
                vec![
                    job_json("j1", "awaiting", "One"),
                    failed_json("j2", "Two", "2026-12-14T10:00:00Z"),
                ],
            ),
        ],
    );
    let s = summary_of(&v, &hs, &plain());
    assert_eq!(
        s,
        Summary {
            state: Dot::Red,
            now: 1,
            waiting: 3
        }
    );
}

// Bites: a focus counted in every state it qualifies for, not once in the highest (the
// precedence blocked > problem > waiting > working).
#[test]
fn a_focus_is_counted_once_in_its_highest_state() {
    let hs = states(&["host-b"], &["host-b"]);
    let f = [fx(Some("host-b"), "cody-1").working().problem("turn_error")];
    let v = view(
        &["host-b"],
        &f,
        vec![
            approval(Some("host-b"), "cody-1", 1),
            decision(Some("host-b"), "cody-1", "r1"),
            tracker(Some("host-b"), "cody-1", 1),
        ],
    );
    let w = make(&v, &hs, &plain());
    assert_eq!(
        col(&w, "host-b").counts,
        Counts {
            blocked: 1,
            ..zero()
        }
    );
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Red,
            now: 1,
            waiting: 0
        }
    );
    let t = &tiles(&w, "host-b")[0];
    assert_eq!((t.section, t.state), (Section::Now, TileState::Blocked));
    assert_eq!(
        t.waiting_items,
        WaitingItems {
            approvals: 1,
            decisions: 1,
            tracker: 1
        }
    );
}

// Bites: a mid-turn focus raising the summary, or a view with nothing in it answering grey.
#[test]
fn a_working_focus_and_an_empty_view_are_green_and_the_primary_is_never_grey() {
    let working = view(&[], &[fx(None, "cody-1").working()], vec![]);
    let w = make(&working, &states(&[], &[]), &plain());
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Green,
            now: 0,
            waiting: 0
        }
    );
    assert_eq!(
        col(&w, "host-a").counts,
        Counts {
            working: 1,
            ..zero()
        }
    );
    assert_eq!(col(&w, "host-a").dot, Dot::Green);

    let w = make(&[], &states(&[], &[]), &plain());
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Green,
            now: 0,
            waiting: 0
        }
    );
    assert_eq!(hosts_of(&w), vec!["host-a".to_string()]);
    let primary = col(&w, "host-a");
    assert!(primary.primary && primary.online);
    assert_eq!(primary.dot, Dot::Green);
}

// Bites: the summary counting only hosts that name things (a Counts host's red would be hidden).
#[test]
fn a_host_shown_as_counts_still_counts_toward_the_summary_and_names_nothing() {
    let v = view(
        &["host-c"],
        &[fx(Some("host-c"), "cody-1")],
        vec![approval(Some("host-c"), "cody-1", 1)],
    );
    let w = make(&v, &states(&["host-c"], &[]), &plain());
    assert_eq!(w.summary.state, Dot::Red);
    let c = col(&w, "host-c");
    assert_eq!((c.level, c.dot), (Level::Counts, Dot::Red));
    assert_eq!(c.counts.blocked, 1);
    assert!(c.tiles.is_none() && c.more.is_none());
}

// Bites: a host's dot taking the whole screen's state, or ignoring its own Mother jobs.
#[test]
fn each_host_has_its_own_dot_by_the_same_rule() {
    let hs = states(&["host-b", "host-c"], &["host-b", "host-c"]);
    let v = view(
        &["host-b", "host-c"],
        &[
            fx(Some("host-b"), "cody-1"),
            fx(Some("host-c"), "cody-2"),
            fx(None, "cody-3"),
        ],
        vec![
            approval(Some("host-b"), "cody-1", 1),
            jobs_frame(Some("host-c"), vec![job_json("j1", "awaiting", "Job")]),
        ],
    );
    let w = make(&v, &hs, &plain());
    assert_eq!(col(&w, "host-a").dot, Dot::Green);
    assert_eq!(col(&w, "host-b").dot, Dot::Red);
    assert_eq!(col(&w, "host-c").dot, Dot::Amber);
    assert_eq!(w.summary.state, Dot::Red);
}

// ── columns: counts, tiles, sections ──────────────────────────────────────────

fn every_state() -> Vec<Value> {
    let f = [
        fx(None, "a-blocked").project("Project A"),
        fx(None, "b-problem").crashed().project("Project B"),
        fx(None, "c-decision").project("Project C"),
        fx(None, "d-tracker").project("Project D"),
        fx(None, "e-working").working().project("Project E"),
        fx(None, "f-idle").project("Project F"),
        fx(None, "g-idle").project("Project G"),
    ];
    view(
        &[],
        &f,
        vec![
            approval(None, "a-blocked", 2),
            decision(None, "c-decision", "r1"),
            tracker(None, "d-tracker", 1),
        ],
    )
}

// Bites: a state mapped to the wrong count, an idle focus tiled, or the sections out of order.
#[test]
fn counts_hold_every_focus_idle_ones_are_counted_and_never_tiled_and_sections_run_now_waiting_working(
) {
    let w = make(&every_state(), &states(&[], &[]), &plain());
    let c = col(&w, "host-a");
    assert_eq!(
        c.counts,
        Counts {
            blocked: 1,
            problem: 1,
            waiting: 2,
            working: 1,
            idle: 2
        }
    );
    let got: Vec<(Section, TileState)> = tiles(&w, "host-a")
        .iter()
        .map(|t| (t.section, t.state))
        .collect();
    assert_eq!(
        got,
        vec![
            (Section::Now, TileState::Blocked),
            (Section::Now, TileState::Problem),
            (Section::Waiting, TileState::Waiting),
            (Section::Waiting, TileState::Waiting),
            (Section::Working, TileState::Working),
        ]
    );
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Red,
            now: 2,
            waiting: 2
        }
    );
}

// Bites: waiting_items read from the wrong source (jobs instead of tracker; a decision
// counted as an approval) or the counts not following the frames.
#[test]
fn a_tile_says_how_many_approvals_decisions_and_tracker_items_it_waits_on() {
    let w = make(&every_state(), &states(&[], &[]), &plain());
    let items: Vec<WaitingItems> = tiles(&w, "host-a")
        .iter()
        .map(|t| t.waiting_items)
        .collect();
    assert_eq!(
        items,
        vec![
            WaitingItems {
                approvals: 2,
                decisions: 0,
                tracker: 0
            },
            WaitingItems {
                approvals: 0,
                decisions: 0,
                tracker: 0
            },
            WaitingItems {
                approvals: 0,
                decisions: 1,
                tracker: 0
            },
            WaitingItems {
                approvals: 0,
                decisions: 0,
                tracker: 1
            },
            WaitingItems {
                approvals: 0,
                decisions: 0,
                tracker: 0
            },
        ]
    );
}

// Bites: a problem kind mapped to another tile problem, a stop not tiled as stopped, or `problem` set on a
// tile that has none.
#[test]
fn a_problem_tile_says_which_kind_and_other_tiles_say_none() {
    let f = [
        fx(None, "a").crashed(),
        fx(None, "b").problem("turn_error"),
        fx(None, "c").problem("login_hold"),
        fx(None, "d").problem("no_text"),
        fx(None, "e").problem("crash_loop_guard"),
        fx(None, "f").problem("rate_limited"),
        fx(None, "g").problem("stopped"),
        fx(None, "h").working(),
    ];
    let w = make(&view(&[], &f, vec![]), &states(&[], &[]), &plain());
    let got: Vec<Option<TileProblem>> = tiles(&w, "host-a").iter().map(|t| t.problem).collect();
    assert_eq!(
        got,
        vec![
            Some(TileProblem::Crashed),
            Some(TileProblem::Errored),
            Some(TileProblem::Held),
            Some(TileProblem::NoReply),
            Some(TileProblem::Crashed),
            Some(TileProblem::Errored),
            Some(TileProblem::Stopped),
            None, // h, working
        ]
    );
    assert_eq!(
        col(&w, "host-a").counts,
        Counts {
            problem: 7,
            working: 1,
            idle: 0,
            ..zero()
        }
    );
}

// Bites: a focus tile carrying a time it has no source for (since_ms must be absent).
#[test]
fn a_focus_tile_has_no_since_ms_because_no_frame_dates_it() {
    let w = make(&every_state(), &states(&[], &[]), &plain());
    for t in tiles(&w, "host-a") {
        assert_eq!(t.since_ms, None);
    }
    let text = text_of(&w);
    assert!(!text.contains("since_ms"), "{text}");
    assert!(!text.contains("last_activity_ms"), "{text}");
    assert!(!text.contains("progress"), "{text}");
}

// Bites: a focus known only from the registry (no session) dropped from the idle count.
#[test]
fn a_focus_the_registry_lists_with_no_session_is_idle_and_counted() {
    let v = vec![focuses_frame(
        None,
        vec![meta_json("cody-1", "cody", Some("Project One"))],
    )];
    let w = make(&v, &states(&[], &[]), &plain());
    assert_eq!(col(&w, "host-a").counts, Counts { idle: 1, ..zero() });
    assert_eq!(
        col(&w, "host-a").tiles.as_deref().map(<[Tile]>::len),
        Some(0)
    );
}

// ── names, and what Names and Details add ─────────────────────────────────────

// Bites: the name taken from display_name, label or summary, or the agent title-cased wrongly.
#[test]
fn a_tile_is_named_agent_in_project_and_never_by_display_name_label_or_summary() {
    let f = [
        fx(None, "a-both")
            .project("Project Zero")
            .label("LABEL-MARK")
            .summary("SUMMARY-MARK"),
        fx(None, "b-agent-only").no_project().agent("claudia"),
        fx(None, "c-other").project("Project Two").agent("perri"),
    ];
    let v = view(
        &[],
        &f,
        vec![
            approval(None, "a-both", 1),
            approval(None, "b-agent-only", 1),
            approval(None, "c-other", 1),
        ],
    );
    let w = make(&v, &states(&[], &[]), &plain());
    assert_eq!(
        tile_names(&w, "host-a"),
        vec![
            "A session in Project Zero".to_string(),
            "Claudia".to_string(),
            "Perri in Project Two".to_string()
        ]
    );
    let text = text_of(&w);
    for never in ["Some Display Name", "LABEL-MARK", "SUMMARY-MARK"] {
        assert!(!text.contains(never), "{never}: {text}");
    }
    for t in tiles(&w, "host-a") {
        assert_eq!(
            (t.label.as_deref(), t.summary.as_deref()),
            (None, None),
            "{t:?}"
        );
    }
}

// Bites: the name not passed through disclosable_text (a token in a project name reaches the TV).
#[test]
fn a_name_is_redacted_like_any_text_that_leaves_the_primary() {
    let project = format!("Deploy with {FAKE_GH_TOKEN} today");
    let f = [fx(None, "a").project(&project)];
    let v = view(&[], &f, vec![approval(None, "a", 1)]);
    let w = make(&v, &states(&[], &[]), &plain());
    let name = &tile_names(&w, "host-a")[0];
    assert!(!name.contains("ghp_FAKEfake"), "{name}");
    assert!(name.starts_with("A session in Deploy with"), "{name}");
    assert!(!text_of(&w).contains("ghp_FAKEfake"));
}

// Bites: label or summary shown below Details, or not exactly as disclosable_text writes them.
#[test]
fn details_adds_label_and_summary_exactly_as_disclosable_text_gives_them_and_names_does_not() {
    let label = format!("Ship it with {FAKE_GH_TOKEN} soon");
    let summary = format!("Line one\n\nline two {}", "word ".repeat(80));
    let f = [
        fx(None, "a-full")
            .project("Project A")
            .label(&label)
            .summary(&summary),
        fx(None, "b-bare").project("Project B"),
    ];
    let v = view(
        &[],
        &f,
        vec![approval(None, "a-full", 1), approval(None, "b-bare", 1)],
    );

    let names = make(&v, &states(&[], &[]), &plain());
    for t in tiles(&names, "host-a") {
        assert_eq!(
            (t.label.as_deref(), t.summary.as_deref()),
            (None, None),
            "{t:?}"
        );
        assert_eq!(t.focus_level, Level::Names);
    }

    let details = make(
        &v,
        &states(&[], &[]),
        &profile(&[("host-a", Level::Details)], &[]),
    );
    let t = tiles(&details, "host-a");
    assert_eq!(t[0].label, disclosable_text(&label, 120));
    assert_eq!(t[0].summary, disclosable_text(&summary, 120));
    assert!(t[0].label.as_deref().unwrap().len() > 5);
    assert!(!t[0].label.as_deref().unwrap().contains("ghp_FAKEfake"));
    assert!(
        t[0].summary.as_deref().unwrap().ends_with('…'),
        "a long summary is cut"
    );
    assert!(!t[0].summary.as_deref().unwrap().contains('\n'));
    assert_eq!(
        (t[1].label.as_deref(), t[1].summary.as_deref()),
        (None, None),
        "none given, none shown"
    );
    assert_eq!(t[0].focus_level, Level::Details);
}

// ── 2. defaults ───────────────────────────────────────────────────────────────

fn defaults_view() -> Vec<Value> {
    let f = [
        fx(None, "cody-1"),
        fx(Some("host-b"), "cody-1"),
        fx(Some("host-c"), "cody-1"),
        fx(Some("host-d"), "cody-1"),
    ];
    view(
        &["host-b", "host-c", "host-d"],
        &f,
        vec![
            approval(None, "cody-1", 1),
            approval(Some("host-b"), "cody-1", 1),
            approval(Some("host-c"), "cody-1", 1),
            approval(Some("host-d"), "cody-1", 1),
        ],
    )
}

// Bites: any default changed (primary not Names, a names_hosts satellite not Names, another
// host not Counts, or a host that no registry knows given more than Counts).
#[test]
fn the_primary_and_a_names_hosts_satellite_default_to_names_and_every_other_host_to_counts() {
    // host-b is in names_hosts; host-c is registered; host-d is known to no registry.
    let hs = states(&["host-b", "host-c"], &["host-b"]);
    let w = make(&defaults_view(), &hs, &plain());
    let levels: Vec<(String, Level)> = w.hosts.iter().map(|h| (h.host.clone(), h.level)).collect();
    assert_eq!(
        levels,
        vec![
            ("host-a".to_string(), Level::Names),
            ("host-b".to_string(), Level::Names),
            ("host-c".to_string(), Level::Counts),
            ("host-d".to_string(), Level::Counts),
        ]
    );
    assert!(col(&w, "host-a").primary);
    assert!(!col(&w, "host-b").primary);
    assert_eq!(tiles(&w, "host-a").len(), 1);
    assert_eq!(tiles(&w, "host-b").len(), 1);
    assert!(col(&w, "host-c").tiles.is_none());
    assert!(col(&w, "host-d").tiles.is_none());
    for h in ["host-a", "host-b", "host-c", "host-d"] {
        assert_eq!(col(&w, h).counts.blocked, 1, "{h}");
        assert!(col(&w, h).online, "{h}");
    }
}

// Bites: names_hosts read for the primary only or matched loosely (a prefix, another case).
#[test]
fn names_hosts_names_only_the_hosts_it_lists() {
    let hs = states(&["host-b", "host-c"], &["host-bb"]);
    let w = make(&defaults_view(), &hs, &plain());
    assert_eq!(col(&w, "host-b").level, Level::Counts);
    assert_eq!(col(&w, "host-c").level, Level::Counts);
}

// Bites: the profile ignored, or a default winning over a profile entry (either way).
#[test]
fn a_profile_entry_overrides_the_default_up_or_down_and_for_any_host() {
    let hs = states(&["host-b", "host-c"], &["host-b"]);
    let p = profile(
        &[
            ("host-a", Level::Counts),
            ("host-b", Level::Counts),
            ("host-c", Level::Details),
            ("host-d", Level::Names),
        ],
        &[],
    );
    let w = make(&defaults_view(), &hs, &p);
    let level = |h: &str| col(&w, h).level;
    assert_eq!(level("host-a"), Level::Counts);
    assert_eq!(level("host-b"), Level::Counts);
    assert_eq!(level("host-c"), Level::Details);
    assert_eq!(level("host-d"), Level::Names);
    assert!(col(&w, "host-a").tiles.is_none() && col(&w, "host-b").tiles.is_none());
    assert_eq!(tiles(&w, "host-c").len(), 1);
    assert_eq!(tiles(&w, "host-d").len(), 1);
}

// Bites: hosts in the wrong order (primary first, then satellites by name).
#[test]
fn hosts_run_primary_first_then_satellites_by_name_registered_or_first_seen() {
    let hs = states(&["host-c", "host-b"], &[]);
    let w = make(&defaults_view(), &hs, &plain());
    assert_eq!(
        hosts_of(&w),
        vec!["host-a", "host-b", "host-c", "host-d"]
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>()
    );
}

// Bites: a tile's focus_level not the level its host (or its override) gave it.
#[test]
fn a_tiles_focus_level_is_its_effective_level() {
    let hs = states(&["host-b"], &["host-b"]);
    let w = make(
        &defaults_view(),
        &hs,
        &profile(&[("host-b", Level::Details)], &[]),
    );
    assert_eq!(tiles(&w, "host-a")[0].focus_level, Level::Names);
    assert_eq!(tiles(&w, "host-b")[0].focus_level, Level::Details);
}

// ── focus overrides ───────────────────────────────────────────────────────────

fn two_focus_view() -> Vec<Value> {
    let f = [
        fx(Some("host-c"), "cody-1")
            .project("Project One")
            .label("LABEL-ONE")
            .summary("SUMMARY-ONE"),
        fx(Some("host-c"), "cody-2")
            .project("Project Two")
            .label("LABEL-TWO")
            .summary("SUMMARY-TWO"),
    ];
    view(
        &["host-c"],
        &f,
        vec![
            approval(Some("host-c"), "cody-1", 1),
            approval(Some("host-c"), "cody-2", 1),
        ],
    )
}

// Bites: an override that cannot raise one focus on a Counts host, or that raises the others
// with it, or that leaks the host's other focuses' names.
#[test]
fn an_override_raises_one_focus_on_a_counts_host_and_only_that_one_is_a_tile() {
    let hs = states(&["host-c"], &[]);
    let p = profile(&[], &[("host-c/cody-1", Level::Names)]);
    let w = make(&two_focus_view(), &hs, &p);
    let c = col(&w, "host-c");
    assert_eq!(c.level, Level::Counts);
    assert_eq!(c.counts.blocked, 2, "everything is still counted");
    assert_eq!(
        tile_names(&w, "host-c"),
        vec!["A session in Project One".to_string()]
    );
    assert_eq!(tiles(&w, "host-c")[0].focus_level, Level::Names);
    assert!(!text_of(&w).contains("Project Two"));
}

// Bites: an override to Details not adding label and summary to that tile alone.
#[test]
fn an_override_to_details_adds_the_label_and_summary_of_that_focus_alone() {
    let hs = states(&["host-c"], &[]);
    let p = profile(&[], &[("host-c/cody-2", Level::Details)]);
    let w = make(&two_focus_view(), &hs, &p);
    let t = tiles(&w, "host-c");
    assert_eq!(t.len(), 1);
    assert_eq!(t[0].name, "A session in Project Two");
    assert_eq!(t[0].label.as_deref(), Some("LABEL-TWO"));
    assert_eq!(t[0].summary.as_deref(), Some("SUMMARY-TWO"));
    assert_eq!(t[0].focus_level, Level::Details);
    let text = text_of(&w);
    for gone in ["LABEL-ONE", "SUMMARY-ONE", "Project One"] {
        assert!(!text.contains(gone), "{gone}: {text}");
    }
}

// Bites: an override that cannot lower one focus on a Names host (it would still be named).
#[test]
fn an_override_lowers_one_focus_to_counts_and_it_is_counted_but_not_tiled() {
    let hs = states(&["host-c"], &["host-c"]);
    let p = profile(&[], &[("host-c/cody-1", Level::Counts)]);
    let w = make(&two_focus_view(), &hs, &p);
    assert_eq!(
        tile_names(&w, "host-c"),
        vec!["A session in Project Two".to_string()]
    );
    assert_eq!(col(&w, "host-c").counts.blocked, 2);
    assert!(!text_of(&w).contains("Project One"));
}

// Bites: a Hidden override leaving the focus in the counts, the summary or the bytes.
#[test]
fn a_hidden_override_removes_the_focus_before_anything_is_counted() {
    let hs = states(&["host-c"], &["host-c"]);
    let f = [fx(Some("host-c"), "cody-1").project("Secret Project")];
    let v = view(&["host-c"], &f, vec![approval(Some("host-c"), "cody-1", 1)]);
    // Control: shown, it is red and named.
    let shown = make(&v, &hs, &plain());
    assert_eq!(shown.summary.state, Dot::Red);
    assert!(text_of(&shown).contains("Secret Project"));

    let p = profile(&[], &[("host-c/cody-1", Level::Hidden)]);
    let w = make(&v, &hs, &p);
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Green,
            now: 0,
            waiting: 0
        }
    );
    assert_eq!(col(&w, "host-c").counts, zero());
    assert_eq!(col(&w, "host-c").dot, Dot::Green);
    assert!(!text_of(&w).contains("Secret Project"));
}

// Bites: the override keyed by tag alone (it would apply to the same tag on every host), or
// by the wrong host.
#[test]
fn an_override_is_keyed_by_host_and_tag_and_applies_to_nothing_else() {
    let hs = states(&["host-b", "host-c"], &["host-b", "host-c"]);
    let f = [fx(Some("host-b"), "cody-1"), fx(Some("host-c"), "cody-1")];
    let v = view(
        &["host-b", "host-c"],
        &f,
        vec![
            approval(Some("host-b"), "cody-1", 1),
            approval(Some("host-c"), "cody-1", 1),
        ],
    );
    let p = profile(
        &[],
        &[("host-b/cody-1", Level::Hidden), ("cody-1", Level::Hidden)],
    );
    let w = make(&v, &hs, &p);
    assert_eq!(col(&w, "host-b").counts, zero());
    assert_eq!(col(&w, "host-c").counts.blocked, 1);
}

// ── 3. Counts: no words ───────────────────────────────────────────────────────

/// A unique marker for `kind` on host number `i`.
fn mk(kind: &str, i: usize) -> String {
    format!("MK-{kind}-{i}-7q")
}

/// What a host's view can hold that the wall must never send at any level.
const NEVER_KINDS: &[&str] = &[
    "DISPLAY",
    "PATH",
    "CWD",
    "ORG",
    "SEL",
    "MODEL",
    "FREDPROJ",
    "FREDLABEL",
    "TERIPROJ",
    "TRK",
    "REPO",
    "OWNER",
    "PROMPT",
    "DETAIL",
    "CHOICE",
    "CHOICEDETAIL",
    "PANEID",
    "DREPO",
    "Q",
    "FAIL",
    "PLAN",
    "PRURL",
    "NOTES",
    "CURACT",
    "WTITLE",
    "WJOBID",
    "TURN",
    "PANE",
    "ACT",
    "QUEUE",
    "CMD",
    "CMD2",
    "PR",
];

/// Text the wall may send, and from which level: a focus's project in its name
/// and a job's title from Names, a label, a summary and a status line at Details.
const NAMED_KINDS: &[&str] = &["PROJ", "TITLE"];
const DETAIL_KINDS: &[&str] = &["LABEL", "SUMMARY", "STATUS"];

/// Three hosts (the primary, `host-b`, `host-c`), each with a visible focus that
/// has a pending approval, an open decision, a tracker need and a crashed
/// session, a Fred focus and a Teri focus, a Mother job, a work-send job, and a
/// frame of every kind the wall never reads. Every free-text field holds a
/// unique marker. `text`: the visible focus and job also carry names, a label, a
/// summary and a status line (the text a level may show).
fn leaky_view(text: bool) -> Vec<Value> {
    let mut out = vec![hosts_frame(&["host-b", "host-c"])];
    for (i, host) in [None, Some("host-b"), Some("host-c")]
        .into_iter()
        .enumerate()
    {
        let tag = format!("tag-never-{i}");
        let fred_tag = format!("fred-never-{i}");
        let teri_tag = format!("teri-never-{i}");
        let project = if text {
            mk("PROJ", i)
        } else {
            "Project Visible".to_string()
        };
        let title = if text {
            mk("TITLE", i)
        } else {
            "Visible Title".to_string()
        };

        let mut visible = meta_json(&tag, "cody", Some(project.as_str()));
        visible["display_name"] = json!(mk("DISPLAY", i));
        visible["project_path"] = json!(format!("/tmp/x/{}", mk("PATH", i)));
        visible["cwd"] = json!(format!("/tmp/x/{}", mk("CWD", i)));
        visible["org"] = json!(mk("ORG", i));
        visible["select_for_client"] = json!(mk("SEL", i));
        visible["initial_model"] = json!(mk("MODEL", i));
        if text {
            visible["label"] = json!(mk("LABEL", i));
            visible["session_summary"] = json!(mk("SUMMARY", i));
        }
        let mut fred = meta_json(&fred_tag, "fred", Some(mk("FREDPROJ", i).as_str()));
        fred["label"] = json!(mk("FREDLABEL", i));
        let teri = meta_json(&teri_tag, "teri", Some(mk("TERIPROJ", i).as_str()));
        out.push(focuses_frame(host, vec![visible, fred, teri]));
        out.push(sessions_frame(
            host,
            vec![
                session_json(&tag, "cody", "crashed", Some("crashed")),
                session_json(&fred_tag, "fred", "mid_turn", None),
            ],
        ));
        out.push(real(on(
            json!({"type": "approval_pending", "tag": tag, "count": 2,
                   "devices_may_answer": true, "agent_class": "claudia",
                   "repo": mk("REPO", i), "repo_owner": mk("OWNER", i)}),
            host,
        )));
        out.push(approval(host, &fred_tag, 1));
        out.push(real(on(
            json!({"type": "decision_request", "tag": tag,
                   "request_id": format!("req-never-{i}"),
                   "prompt": mk("PROMPT", i), "detail": mk("DETAIL", i),
                   "choices": [{"id": "a", "label": mk("CHOICE", i),
                                "detail": mk("CHOICEDETAIL", i)}],
                   "context_pane_id": mk("PANEID", i), "repo": mk("DREPO", i)}),
            host,
        )));
        // Raw, so a key the real type does not know survives into the view.
        out.push(on(
            json!({"type": "tracker_summary", "tag": tag, "has_tracker": true,
                   "counts": {"todo": 0, "in_progress": 0, "blocked": 0,
                              "needs_you": 1, "done": 0},
                   "title": mk("TRK", i)}),
            host,
        ));
        let mut job = json!({
            "id": format!("job-never-{i}"), "state": "awaiting", "title": title,
            "question": mk("Q", i), "failure_reason": mk("FAIL", i),
            "plan_path": format!("/tmp/x/{}", mk("PLAN", i)),
            "pr_url": format!("https://github.com/personal-owner/{}/pull/1", mk("PRURL", i)),
            "adherence_notes": mk("NOTES", i),
            "current_activity": mk("CURACT", i), "actual_cost_usd": 7.31994137,
        });
        if text {
            job["status_line"] = json!(mk("STATUS", i));
        }
        let work = json!({"id": mk("WJOBID", i), "state": "awaiting",
                          "title": mk("WTITLE", i),
                          "origin": {"label": WORK_SEND_JOB_LABEL}});
        out.push(jobs_frame(host, vec![job, work]));
        // Frames the wall never reads, each carrying the tag and a marker.
        for (ty, kind) in [
            ("session_turns", "TURN"),
            ("pane_content", "PANE"),
            ("activity_snapshot", "ACT"),
            ("session_queue", "QUEUE"),
            ("approval_request", "CMD"),
            ("approvals_snapshot", "CMD2"),
            ("authored_prs", "PR"),
        ] {
            out.push(on(
                json!({"type": ty, "tag": tag, "count": 9,
                       "payload": {"text": mk(kind, i)}, "command": mk(kind, i)}),
                host,
            ));
        }
    }
    out
}

fn markers_of(kinds: &[&str]) -> Vec<String> {
    kinds
        .iter()
        .flat_map(|k| (0..3).map(move |i| mk(k, i)))
        .collect()
}

fn leaky_states() -> HostStates {
    states(&["host-b", "host-c"], &[])
}

fn all_at(level: Level) -> TvProfile {
    profile(
        &[("host-a", level), ("host-b", level), ("host-c", level)],
        &[],
    )
}

// Bites: a name, tag, label, summary or job name sent for a Counts host (AC8), or the Counts
// level not applying to the primary when the profile says so.
#[test]
fn at_counts_the_bytes_hold_no_name_tag_label_summary_or_job_name() {
    let v = leaky_view(true);
    let raw = serde_json::to_string(&v).unwrap();
    for m in markers_of(NAMED_KINDS)
        .iter()
        .chain(&markers_of(DETAIL_KINDS))
    {
        assert!(raw.contains(m.as_str()), "control: {m} is in the view");
    }
    let w = make(&v, &leaky_states(), &all_at(Level::Counts));
    let text = text_of(&w);
    for m in markers_of(NAMED_KINDS)
        .iter()
        .chain(&markers_of(DETAIL_KINDS))
        .chain(&markers_of(NEVER_KINDS))
    {
        assert!(
            !text.contains(m.as_str()),
            "{m} reached a Counts host: {text}"
        );
    }
    for never in ["tag-never-", "job-never-", "req-never-", "Project Visible"] {
        assert!(!text.contains(never), "{never}: {text}");
    }
    for h in ["host-a", "host-b", "host-c"] {
        let c = col(&w, h);
        assert_eq!(c.level, Level::Counts, "{h}");
        assert!(c.tiles.is_none() && c.more.is_none(), "{h}");
        assert_eq!(
            c.counts,
            // The visible focus, and Fred's approval counted with no name.
            Counts {
                blocked: 2,
                ..zero()
            },
            "{h}"
        );
    }
    assert_eq!(
        (w.mother.running, w.mother.awaiting, w.mother.failed),
        (0, 3, 0),
        "counted: one job a host, the work-send ones are not"
    );
    assert!(jobs_of(&w).is_empty());
}

// Bites: a level showing more than it should (a label at Names, a status line below Details)
// or less (a project name missing at Names).
#[test]
fn each_level_names_exactly_what_it_may_and_no_more() {
    let v = leaky_view(true);
    for (level, named, detailed) in [
        (Level::Counts, false, false),
        (Level::Names, true, false),
        (Level::Details, true, true),
    ] {
        let w = make(&v, &leaky_states(), &all_at(level));
        let text = text_of(&w);
        for m in markers_of(NAMED_KINDS) {
            assert_eq!(text.contains(m.as_str()), named, "{level:?} {m}: {text}");
        }
        for m in markers_of(DETAIL_KINDS) {
            assert_eq!(text.contains(m.as_str()), detailed, "{level:?} {m}: {text}");
        }
        for m in markers_of(NEVER_KINDS) {
            assert!(!text.contains(m.as_str()), "{level:?} {m}: {text}");
        }
    }
}

// ── 4. never sent, at any level ───────────────────────────────────────────────

// Bites: any field outside T5 copied into the answer at any level (AC9, AC18): a transcript,
// pane, activity, queue or approval frame, a command, a decision's prompt, detail or choices,
// a PR list, a project path or cwd, a Fred or Teri focus, a work-send job, a job's failure
// reason, cost, PR url, question or plan path, a raw tag, job id or request id.
#[test]
fn nothing_the_wall_does_not_name_is_sent_at_any_level_including_details() {
    let v = leaky_view(false);
    let raw = serde_json::to_string(&v).unwrap();
    for m in markers_of(NEVER_KINDS) {
        assert!(raw.contains(m.as_str()), "control: {m} is in the view");
    }
    for level in [Level::Counts, Level::Names, Level::Details] {
        let w = make(&v, &leaky_states(), &all_at(level));
        let text = text_of(&w);
        for m in markers_of(NEVER_KINDS) {
            assert!(
                !text.contains(m.as_str()),
                "{level:?}: {m} was sent: {text}"
            );
        }
        for never in [
            "tag-never-",
            "fred-never-",
            "teri-never-",
            "req-never-",
            "job-never-",
            "7.31994137",
            "/tmp/x",
            "Some Display Name",
            "\"devices_may_answer\"",
            "\"agent_class\"",
            "\"request_id\"",
            "\"prompt\"",
            "\"choices\"",
            "\"command\"",
            "\"project_path\"",
            "\"cwd\"",
        ] {
            assert!(!text.contains(never), "{level:?}: {never} was sent: {text}");
        }
    }
}

// Bites: a Fred or Teri focus shown or named, or a work-send job shown or counted.
#[test]
fn fred_and_teri_focuses_are_never_named_and_work_send_jobs_are_neither_shown_nor_counted() {
    let w = make(&leaky_view(false), &leaky_states(), &all_at(Level::Details));
    for h in ["host-a", "host-b", "host-c"] {
        let c = col(&w, h);
        assert_eq!(
            c.counts.blocked, 2,
            "{h}: the visible focus, and Fred's approval counted with no name"
        );
        assert_eq!(
            c.counts.working, 0,
            "{h}: Fred's mid-turn session is not counted"
        );
        assert_eq!(
            tile_names(&w, h),
            vec!["A session in Project Visible".to_string()],
            "{h}"
        );
    }
    assert_eq!(
        w.mother.awaiting, 3,
        "the work-send job on each host is not counted"
    );
    let rows = jobs_of(&w);
    assert_eq!(rows.len(), 3);
    assert!(rows
        .iter()
        .all(|r| r.name.as_deref() == Some("Visible Title")));
}

// ── 5. hidden hosts ───────────────────────────────────────────────────────────

// Bites: a Hidden host left in `hosts`, in the summary or Mother counts, or in the bytes.
#[test]
fn a_hidden_host_is_absent_from_hosts_the_summary_the_mother_counts_and_the_bytes() {
    let v = leaky_view(true);
    let all = make(&v, &leaky_states(), &all_at(Level::Details));
    // Control: shown, the three hosts make the summary red with 3 jobs.
    assert_eq!(all.summary.now, 6, "{:?}", all.summary);
    assert_eq!(all.mother.awaiting, 3);

    let p = profile(
        &[
            ("host-a", Level::Details),
            ("host-b", Level::Hidden),
            ("host-c", Level::Details),
        ],
        &[],
    );
    let w = make(&v, &leaky_states(), &p);
    assert_eq!(
        hosts_of(&w),
        vec!["host-a".to_string(), "host-c".to_string()]
    );
    assert_eq!(
        w.summary.now, 4,
        "each shown host: the visible focus and Fred's approval"
    );
    assert_eq!(w.mother.awaiting, 2);
    assert_eq!(jobs_of(&w).len(), 2);
    assert!(jobs_of(&w).iter().all(|j| j.host != "host-b"));
    let text = text_of(&w);
    assert!(!text.contains("host-b"), "{text}");
    for kind in NAMED_KINDS.iter().chain(DETAIL_KINDS) {
        assert!(!text.contains(mk(kind, 1).as_str()), "{kind}: {text}");
    }
}

// Bites: a focus override raising a focus of a Hidden host (the host must stay absent).
#[test]
fn a_focus_override_cannot_show_a_focus_of_a_hidden_host() {
    let hs = states(&["host-c"], &[]);
    let v = view(
        &["host-c"],
        &[fx(Some("host-c"), "cody-1").project("Secret Project")],
        vec![approval(Some("host-c"), "cody-1", 1)],
    );
    let p = profile(
        &[("host-c", Level::Hidden)],
        &[("host-c/cody-1", Level::Details)],
    );
    let w = make(&v, &hs, &p);
    assert_eq!(hosts_of(&w), vec!["host-a".to_string()]);
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Green,
            now: 0,
            waiting: 0
        }
    );
    assert!(!text_of(&w).contains("Secret Project"));
}

// Bites: the primary being unhideable (a profile that hides it must leave nothing of it).
#[test]
fn the_primary_can_be_hidden_too_and_then_nothing_of_it_is_sent() {
    let v = view(
        &[],
        &[fx(None, "cody-1").project("Secret Project")],
        vec![approval(None, "cody-1", 1)],
    );
    let w = make(
        &v,
        &states(&[], &[]),
        &profile(&[("host-a", Level::Hidden)], &[]),
    );
    assert!(w.hosts.is_empty(), "{:?}", hosts_of(&w));
    assert_eq!(w.summary.state, Dot::Green);
    assert!(!text_of(&w).contains("Secret Project"));
}

// ── 6. offline satellites ─────────────────────────────────────────────────────

fn offline_view(listed: &[&str]) -> Vec<Value> {
    let f = [
        fx(Some("host-b"), "cody-1")
            .crashed()
            .project("Offline Project"),
        fx(Some("host-c"), "cody-2").project("Online Project"),
    ];
    view(
        listed,
        &f,
        vec![
            approval(Some("host-b"), "cody-1", 3),
            decision(Some("host-b"), "cody-1", "r1"),
            jobs_frame(
                Some("host-b"),
                vec![
                    job_json("stale-job", "awaiting", "Offline Job"),
                    failed_json("stale-fail", "Offline Failure", "2026-12-14T10:00:00Z"),
                ],
            ),
        ],
    )
}

// Bites: an offline satellite dropped, shown online, or its stale frames still counted or
// named (a last-known red must never count: T6).
#[test]
fn an_offline_satellite_is_a_grey_column_with_nothing_counted_and_its_last_known_state_ignored() {
    let hs = states(&["host-b", "host-c"], &["host-b", "host-c"]);
    // Control: listed as connected, host-b is red and named.
    let up = make(&offline_view(&["host-b", "host-c"]), &hs, &plain());
    assert_eq!(col(&up, "host-b").dot, Dot::Red);
    assert!(text_of(&up).contains("Offline Project"));
    assert_eq!(up.summary.state, Dot::Red);

    let w = make(&offline_view(&["host-c"]), &hs, &plain());
    let b = col(&w, "host-b");
    assert!(!b.online);
    assert_eq!(b.offline_since_ms, Some(ms(at(11, 30))));
    assert_eq!(b.dot, Dot::Grey);
    assert_eq!(b.counts, zero());
    assert!(b.tiles.is_none() && b.more.is_none());
    assert!(!b.primary);
    let c = col(&w, "host-c");
    assert!(c.online && c.offline_since_ms.is_none());
    assert_eq!(c.dot, Dot::Green);
    // Excluded from the summary and Mother's counts: a red offline host leaves it green.
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Green,
            now: 0,
            waiting: 0
        }
    );
    assert_eq!(
        (w.mother.running, w.mother.awaiting, w.mother.failed),
        (0, 0, 0)
    );
    assert!(jobs_of(&w).is_empty());
    let text = text_of(&w);
    for word in [
        "Offline Project",
        "Offline Job",
        "Offline Failure",
        "stale-job",
        "cody-1",
    ] {
        assert!(!text.contains(word), "{word}: {text}");
    }
    assert_eq!(
        hosts_of(&w),
        vec![
            "host-a".to_string(),
            "host-b".to_string(),
            "host-c".to_string()
        ],
        "the column keeps its place"
    );
}

// Bites: the online green host's state lost when another host is offline (D7), or the offline
// host's level forgotten.
#[test]
fn an_offline_host_keeps_its_level_and_an_online_host_still_gives_the_summary_its_colour() {
    let hs = states(&["host-b", "host-c"], &["host-b"]);
    let v = offline_view(&["host-c"]);
    let w = make(&v, &hs, &profile(&[("host-c", Level::Names)], &[]));
    assert_eq!(col(&w, "host-b").level, Level::Names);
    assert_eq!(w.summary.state, Dot::Green);
    assert_eq!(col(&w, "host-c").dot, Dot::Green);
    assert!(
        tiles(&w, "host-c").is_empty(),
        "an idle focus is counted, never tiled"
    );
    assert_eq!(col(&w, "host-c").counts.idle, 1);
}

// Bites: a satellite that has never been seen given a made-up offline time.
#[test]
fn an_offline_satellite_never_seen_has_no_offline_since() {
    let hs = HostStates {
        primary: PRIMARY.to_string(),
        satellites: vec![SatelliteState {
            host: "host-b".to_string(),
            last_seen: None,
        }],
        names_hosts: vec![],
        ..Default::default()
    };
    let w = make(&[], &hs, &plain());
    let b = col(&w, "host-b");
    assert_eq!(
        (b.online, b.offline_since_ms, b.dot),
        (false, None, Dot::Grey)
    );
}

// Bites: a Hidden host reappearing as a grey column once it is offline.
#[test]
fn a_hidden_offline_satellite_is_still_absent() {
    let hs = states(&["host-b"], &[]);
    let w = make(&[], &hs, &profile(&[("host-b", Level::Hidden)], &[]));
    assert_eq!(hosts_of(&w), vec!["host-a".to_string()]);
}

// ── 7. privacy ────────────────────────────────────────────────────────────────

// Bites: privacy not capping every host (a Details host or a raised focus keeps its words),
// not capping overrides, or changing the summary (the TV still needs the colour).
#[test]
fn privacy_lowers_every_host_and_every_focus_override_to_counts_and_keeps_the_summary() {
    let v = leaky_view(true);
    let p = profile(
        &[
            ("host-a", Level::Details),
            ("host-b", Level::Names),
            ("host-c", Level::Details),
        ],
        &[
            ("host-b/tag-never-1", Level::Details),
            ("host-c/tag-never-2", Level::Names),
        ],
    );
    let open = make(&v, &leaky_states(), &p);
    assert!(!open.privacy);
    assert!(
        text_of(&open).contains(mk("PROJ", 1).as_str()),
        "control: shown without privacy"
    );

    let w = build(&v, &leaky_states(), &p, true, SALT, now());
    assert!(w.privacy);
    for h in ["host-a", "host-b", "host-c"] {
        let c = col(&w, h);
        assert_eq!(c.level, Level::Counts, "{h}");
        assert!(c.tiles.is_none(), "{h}");
    }
    let text = text_of(&w);
    for m in markers_of(NAMED_KINDS)
        .iter()
        .chain(&markers_of(DETAIL_KINDS))
    {
        assert!(!text.contains(m.as_str()), "{m}: {text}");
    }
    assert!(jobs_of(&w).is_empty());
    assert_eq!(
        w.summary, open.summary,
        "privacy hides words, not the colour"
    );
    assert_eq!(w.mother.awaiting, open.mother.awaiting);
}

// Bites: privacy raising a host (a Hidden host appearing), or "at most" read as "exactly".
#[test]
fn privacy_never_raises_a_level_a_hidden_host_stays_hidden() {
    let v = leaky_view(true);
    let p = profile(&[("host-b", Level::Hidden), ("host-c", Level::Counts)], &[]);
    let w = build(&v, &leaky_states(), &p, true, SALT, now());
    assert_eq!(
        hosts_of(&w),
        vec!["host-a".to_string(), "host-c".to_string()]
    );
    assert_eq!(col(&w, "host-c").level, Level::Counts);
}

// Bites: the privacy flag not echoed (the TV could not tell its own request was honoured).
#[test]
fn the_answer_says_whether_privacy_was_asked() {
    assert!(!make(&[], &states(&[], &[]), &plain()).privacy);
    assert!(build(&[], &states(&[], &[]), &plain(), true, SALT, now()).privacy);
}

// ── 8. mother ─────────────────────────────────────────────────────────────────

fn mother_view() -> Vec<Value> {
    view(
        &[],
        &[],
        vec![jobs_frame(
            None,
            vec![
                job_json("run-1", "running", "Running One"),
                job_json("run-2", "running", "Running Two"),
                held_json("held-1", "Held One"),
                failed_json("fail-1", "Failed Recently", "2026-12-14T09:00:00Z"),
                failed_json("fail-old", "Failed Long Ago", "2026-12-10T09:00:00Z"),
                job_json("queued-1", "queued", "Queued One"),
                job_json("done-1", "succeeded", "Done One"),
            ],
        )],
    )
}

// Bites: a count over the wrong class, a queued or finished job listed, an old failure counted.
#[test]
fn mother_counts_running_awaiting_and_recently_failed_and_lists_those_jobs_by_name() {
    let w = make(&mother_view(), &states(&[], &[]), &plain());
    assert_eq!(
        (w.mother.running, w.mother.awaiting, w.mother.failed),
        (2, 1, 1)
    );
    let rows = jobs_of(&w);
    let mut got: Vec<(JobState, String, String)> = rows
        .iter()
        .map(|r| (r.state, r.name.clone().unwrap_or_default(), r.host.clone()))
        .collect();
    got.sort_by(|a, b| a.1.cmp(&b.1));
    assert_eq!(
        got,
        vec![
            (
                JobState::Failed,
                "Failed Recently".to_string(),
                "host-a".to_string()
            ),
            (
                JobState::Awaiting,
                "Held One".to_string(),
                "host-a".to_string()
            ),
            (
                JobState::Running,
                "Running One".to_string(),
                "host-a".to_string()
            ),
            (
                JobState::Running,
                "Running Two".to_string(),
                "host-a".to_string()
            ),
        ]
    );
    for r in rows {
        assert_eq!(r.status_line, None, "a status line is Details only");
    }
}

// Bites: a job row at a Counts host (jobs follow their host's level), or the Counts host's
// jobs left out of the counts.
#[test]
fn a_counts_host_counts_its_jobs_and_lists_none_and_a_names_host_lists_its_own() {
    let hs = states(&["host-b", "host-c"], &["host-b"]);
    let v = view(
        &["host-b", "host-c"],
        &[],
        vec![
            jobs_frame(
                Some("host-b"),
                vec![job_json("b1", "running", "Named Job B")],
            ),
            jobs_frame(
                Some("host-c"),
                vec![
                    job_json("c1", "running", "Counted Job C"),
                    held_json("c2", "Held C"),
                ],
            ),
        ],
    );
    let w = make(&v, &hs, &plain());
    assert_eq!((w.mother.running, w.mother.awaiting), (2, 1));
    let rows = jobs_of(&w);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (rows[0].host.as_str(), rows[0].name.as_deref()),
        ("host-b", Some("Named Job B"))
    );
    assert!(!text_of(&w).contains("Counted Job C"));
}

// Bites: status_line sent below Details, not through disclosable_text(…, 120), or a title not
// through disclosable_text(…, 60).
#[test]
fn a_job_name_is_cut_at_sixty_and_a_status_line_at_a_hundred_and_twenty_and_only_at_details() {
    let title = format!("A very long job title {}", "word ".repeat(40));
    let status = format!(
        "held: cost cap since 14:02 {FAKE_GH_TOKEN} {}",
        "x".repeat(300)
    );
    let mut job = job_json("j1", "running", &title);
    job["status_line"] = json!(status);
    let bare = job_json("j2", "running", "No Status");
    let v = view(&[], &[], vec![jobs_frame(None, vec![job, bare])]);

    let long_name = disclosable_text(&title, 60);
    let by_name = |rows: Vec<&JobRow>, name: Option<String>| -> JobRow {
        (*rows
            .iter()
            .find(|r| r.name == name)
            .unwrap_or_else(|| panic!("no job named {name:?}")))
        .clone()
    };

    let names = make(&v, &states(&[], &[]), &plain());
    assert_eq!(jobs_of(&names).len(), 2);
    for r in jobs_of(&names) {
        assert_eq!(r.status_line, None);
    }
    let long = by_name(jobs_of(&names), long_name.clone());
    assert_eq!(long.name.as_ref().unwrap().chars().count(), 60);
    by_name(jobs_of(&names), Some("No Status".to_string()));

    let details = make(
        &v,
        &states(&[], &[]),
        &profile(&[("host-a", Level::Details)], &[]),
    );
    let long = by_name(jobs_of(&details), long_name);
    assert_eq!(long.status_line, disclosable_text(&status, 120));
    assert!(!long
        .status_line
        .as_deref()
        .unwrap()
        .contains("ghp_FAKEfake"));
    let bare = by_name(jobs_of(&details), Some("No Status".to_string()));
    assert_eq!(bare.status_line, None, "a job with none shows none");
}

// Bites: Hidden or offline hosts counted in Mother's band.
#[test]
fn mother_counts_only_hosts_that_are_shown_and_online() {
    let hs = states(
        &["host-b", "host-c", "host-d"],
        &["host-b", "host-c", "host-d"],
    );
    let v = view(
        &["host-b", "host-c"],
        &[],
        vec![
            jobs_frame(None, vec![job_json("a1", "running", "A")]),
            jobs_frame(Some("host-b"), vec![job_json("b1", "running", "B")]),
            jobs_frame(Some("host-c"), vec![job_json("c1", "running", "C")]),
            jobs_frame(Some("host-d"), vec![job_json("d1", "running", "D")]),
        ],
    );
    let p = profile(&[("host-c", Level::Hidden)], &[]);
    let w = make(&v, &hs, &p);
    assert_eq!(
        w.mother.running, 2,
        "host-a and host-b: host-c hidden, host-d offline"
    );
    let mut hosts: Vec<&str> = jobs_of(&w).iter().map(|r| r.host.as_str()).collect();
    hosts.sort_unstable();
    assert_eq!(hosts, vec!["host-a", "host-b"]);
}

// Bites: the job list unbounded or cut below 20, or the counts following the cut.
#[test]
fn the_job_list_is_twenty_at_most_while_the_counts_hold_them_all() {
    let jobs: Vec<Value> = (0..25)
        .map(|n| job_json(&format!("j-{n:02}"), "running", &format!("Job {n:02}")))
        .collect();
    let v = view(&[], &[], vec![jobs_frame(None, jobs)]);
    let w = make(&v, &states(&[], &[]), &plain());
    assert_eq!(w.mother.running, 25);
    assert_eq!(jobs_of(&w).len(), MAX_JOBS);
    assert_eq!(MAX_JOBS, 20);
}

// ── 9. ids ────────────────────────────────────────────────────────────────────

fn tile_ids(w: &TvWall) -> Vec<String> {
    w.hosts
        .iter()
        .flat_map(|h| h.tiles.iter().flatten().map(|t| t.id.clone()))
        .collect()
}

fn ids_view() -> Vec<Value> {
    let f = [
        fx(None, "secret-tag-one"),
        fx(None, "secret-tag-two").working(),
        fx(Some("host-b"), "secret-tag-one"),
    ];
    view(
        &["host-b"],
        &f,
        vec![
            approval(None, "secret-tag-one", 1),
            approval(Some("host-b"), "secret-tag-one", 1),
            jobs_frame(None, vec![job_json("secret-job-id", "running", "Job")]),
        ],
    )
}

// Bites: ids derived from the tag alone (the same on two hosts), unstable across builds,
// not keyed by the salt, or carrying the tag (or the job id) itself.
#[test]
fn tile_and_job_ids_are_sixteen_opaque_characters_stable_per_salt_and_per_host() {
    let hs = states(&["host-b"], &["host-b"]);
    let v = ids_view();
    let a = make(&v, &hs, &plain());
    let ids = tile_ids(&a);
    assert_eq!(ids.len(), 3);
    for id in &ids {
        assert_eq!(id.len(), 16, "{id}");
        assert!(
            id.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "{id}"
        );
        assert!(!id.contains("secret"), "{id}");
    }
    let unique: BTreeSet<&String> = ids.iter().collect();
    assert_eq!(
        unique.len(),
        3,
        "the same tag on two hosts has two ids: {ids:?}"
    );

    // Stable across builds, whatever the time.
    let later = build(&v, &hs, &plain(), false, SALT, at(12, 5));
    assert_eq!(tile_ids(&later), ids);
    // Different salt, different ids.
    let other = build(&v, &hs, &plain(), false, OTHER_SALT, now());
    let other_ids = tile_ids(&other);
    assert_eq!(other_ids.len(), 3);
    for (mine, theirs) in ids.iter().zip(&other_ids) {
        assert_ne!(mine, theirs);
    }
    // A job's id likewise.
    let rows = jobs_of(&a);
    let job = rows[0];
    assert_eq!(job.id.len(), 16);
    assert!(!job.id.contains("secret"));
    assert_eq!(jobs_of(&later)[0].id, job.id);
    assert_ne!(jobs_of(&other)[0].id, job.id);
    assert_eq!(job.host, "host-a");
}

// Bites: an id that changes with the level (the TV's focus would jump when its level changed).
#[test]
fn an_id_does_not_change_when_the_level_or_the_state_does() {
    let hs = states(&["host-b"], &["host-b"]);
    let v = ids_view();
    let names = make(&v, &hs, &plain());
    let details = make(
        &v,
        &hs,
        &profile(
            &[("host-a", Level::Details), ("host-b", Level::Details)],
            &[],
        ),
    );
    assert_eq!(tile_ids(&names), tile_ids(&details));
    // The override that raises a focus on a Counts host gives the tile the id it has at Names.
    let counts = make(
        &v,
        &hs,
        &profile(
            &[("host-b", Level::Counts)],
            &[("host-b/secret-tag-one", Level::Names)],
        ),
    );
    assert_eq!(
        tiles(&counts, "host-b")[0].id,
        tiles(&names, "host-b")[0].id
    );
}

// ── 10. rev and unchanged ─────────────────────────────────────────────────────

// Bites: rev not set by build, not the first sixteen hex characters, or not what rev_of says.
#[test]
fn build_sets_a_sixteen_hex_rev_that_rev_of_reproduces() {
    let w = make(&every_state(), &states(&[], &[]), &plain());
    assert_eq!(w.rev.len(), 16, "{}", w.rev);
    assert!(
        w.rev
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "{}",
        w.rev
    );
    assert_eq!(rev_of(&w), w.rev);
    assert_eq!(w.v, 1);
    assert_eq!(w.as_of_ms, ms(now()));
}

// Bites: as_of_ms (or rev itself) feeding the rev: a TV would never see "unchanged".
#[test]
fn the_rev_ignores_the_clock_and_itself_so_an_unchanged_wall_keeps_it() {
    let hs = states(&[], &[]);
    let a = build(&every_state(), &hs, &plain(), false, SALT, now());
    let b = build(
        &every_state(),
        &hs,
        &plain(),
        false,
        SALT,
        at(12, 0) + chrono::Duration::seconds(30),
    );
    assert_ne!(a.as_of_ms, b.as_of_ms);
    assert_eq!(a.rev, b.rev);
    let mut scribbled = a.clone();
    scribbled.rev = "not-the-rev".to_string();
    scribbled.as_of_ms += 99;
    assert_eq!(rev_of(&scribbled), a.rev);
}

// Bites: a field of the answer left out of the rev (a TV told "unchanged" while that field changed).
#[test]
fn any_change_in_the_view_the_profile_or_privacy_makes_a_new_rev() {
    let hs = states(&["host-b"], &["host-b"]);
    let base_view = view(
        &["host-b"],
        &[fx(None, "a").working(), fx(Some("host-b"), "b")],
        vec![],
    );
    let base = make(&base_view, &hs, &plain());
    let with = |extra: Vec<Value>| {
        let mut v = base_view.clone();
        v.extend(extra);
        make(&v, &hs, &plain()).rev
    };
    let changes: Vec<(&str, String)> = vec![
        ("an approval", with(vec![approval(None, "a", 1)])),
        (
            "a decision",
            with(vec![decision(Some("host-b"), "b", "r1")]),
        ),
        ("a tracker need", with(vec![tracker(None, "a", 1)])),
        (
            "a job",
            with(vec![jobs_frame(None, vec![job_json("j", "running", "J")])]),
        ),
        (
            "a failed job",
            with(vec![jobs_frame(
                Some("host-b"),
                vec![failed_json("j", "J", "2026-12-14T09:00:00Z")],
            )]),
        ),
        ("a session going mid-turn to idle", {
            let mut v = vec![hosts_frame(&["host-b"])];
            v.push(sessions_frame(
                None,
                vec![session_json("a", "cody", "idle", None)],
            ));
            v.push(focuses_frame(
                None,
                vec![meta_json("a", "cody", Some("Project One"))],
            ));
            v.push(sessions_frame(
                Some("host-b"),
                vec![session_json("b", "cody", "idle", None)],
            ));
            v.push(focuses_frame(
                Some("host-b"),
                vec![meta_json("b", "cody", Some("Project One"))],
            ));
            make(&v, &hs, &plain()).rev
        }),
        (
            "a host's level",
            make(&base_view, &hs, &profile(&[("host-b", Level::Counts)], &[])).rev,
        ),
        (
            "privacy",
            build(&base_view, &hs, &plain(), true, SALT, now()).rev,
        ),
        (
            "the salt",
            build(&base_view, &hs, &plain(), false, OTHER_SALT, now()).rev,
        ),
        (
            "a host going offline",
            make(
                &base_view,
                &states(&["host-b", "host-c"], &["host-b"]),
                &plain(),
            )
            .rev,
        ),
    ];
    for (what, rev) in &changes {
        assert_ne!(rev, &base.rev, "{what} did not change the rev");
    }
    // And the same inputs give the same rev, every time.
    assert_eq!(make(&base_view, &hs, &plain()).rev, base.rev);
}

// ── 12. ordering and the tile limit ───────────────────────────────────────────

fn sixty() -> Vec<Fx> {
    // The lowest tags are the quietest, so a tag-ordered list would put them first.
    (0..60)
        .map(|n| {
            let f = fx(Some("host-b"), &format!("t-{n:03}")).project(&format!("P-{n:03}"));
            match n {
                0..=19 => f.working(),
                20..=39 => f,
                _ => f.crashed(),
            }
        })
        .collect()
}

fn sixty_view() -> Vec<Value> {
    let decisions: Vec<Value> = (20..40)
        .map(|n| decision(Some("host-b"), &format!("t-{n:03}"), &format!("r-{n}")))
        .collect();
    view(&["host-b"], &sixty(), decisions)
}

// Bites: tiles unsorted by section, more than 50 tiles, `more` wrong, or the counts following
// the cut instead of holding all 60.
#[test]
fn sixty_focuses_give_fifty_tiles_by_section_then_more_ten_and_counts_for_all_sixty() {
    let hs = states(&["host-b"], &["host-b"]);
    let w = make(&sixty_view(), &hs, &plain());
    let c = col(&w, "host-b");
    assert_eq!(
        c.counts,
        Counts {
            problem: 20,
            waiting: 20,
            working: 20,
            ..zero()
        }
    );
    let t = tiles(&w, "host-b");
    assert_eq!(t.len(), MAX_TILES);
    assert_eq!(MAX_TILES, 50);
    assert_eq!(c.more, Some(10));
    let want: Vec<String> = (40..60)
        .chain(20..40)
        .chain(0..10)
        .map(|n| format!("A session in P-{n:03}"))
        .collect();
    assert_eq!(tile_names(&w, "host-b"), want);
    let rank = |s: Section| match s {
        Section::Now => 0,
        Section::Waiting => 1,
        Section::Working => 2,
    };
    let ranks: Vec<u8> = t.iter().map(|t| rank(t.section)).collect();
    assert!(ranks.windows(2).all(|p| p[0] <= p[1]), "{ranks:?}");
    assert_eq!(
        w.summary,
        Summary {
            state: Dot::Red,
            now: 20,
            waiting: 20
        }
    );
}

// Bites: the order changing between two identical builds (tiles jumping on a TV).
#[test]
fn the_order_of_tiles_is_the_same_on_every_build() {
    let hs = states(&["host-b"], &["host-b"]);
    let a = make(&sixty_view(), &hs, &plain());
    let b = build(&sixty_view(), &hs, &plain(), false, SALT, at(12, 1));
    assert_eq!(tile_names(&a, "host-b"), tile_names(&b, "host-b"));
    assert_eq!(tile_ids(&a), tile_ids(&b));
}

// Bites: `more` present at 0 (or an off-by-one at the limit).
#[test]
fn more_is_absent_up_to_fifty_tiles_and_one_at_fifty_one() {
    let hs = states(&["host-b"], &["host-b"]);
    for (n, more) in [(49usize, None), (50, None), (51, Some(1u32))] {
        let f: Vec<Fx> = (0..n)
            .map(|i| fx(Some("host-b"), &format!("t-{i:03}")).working())
            .collect();
        let w = make(&view(&["host-b"], &f, vec![]), &hs, &plain());
        assert_eq!(col(&w, "host-b").more, more, "{n} focuses");
        assert_eq!(tiles(&w, "host-b").len(), n.min(50), "{n} focuses");
        let text = text_of(&w);
        assert_eq!(text.contains("\"more\""), more.is_some(), "{n}: {text}");
    }
}

// Bites: Counts hosts given tiles or a `more`, however many focuses they have.
#[test]
fn a_counts_host_with_sixty_focuses_has_no_tiles_and_no_more() {
    let hs = states(&["host-b"], &[]);
    let w = make(&sixty_view(), &hs, &plain());
    let c = col(&w, "host-b");
    assert_eq!(
        c.counts,
        Counts {
            problem: 20,
            waiting: 20,
            working: 20,
            ..zero()
        }
    );
    assert!(c.tiles.is_none() && c.more.is_none());
}

// ── repository names and anonymous red ────────────────────────────────────────

fn with_org(mut f: Fx, org: Option<&'static str>) -> Fx {
    f.org = org;
    f
}

fn repo_states() -> HostStates {
    let cfg = crate::config::PushConfig {
        work_owners: vec!["Acme Corp".to_string()],
        phi_repos: vec!["secret-repo".to_string()],
        ..Default::default()
    };
    HostStates {
        primary: PRIMARY.to_string(),
        repos: RepoRule::from_config(&cfg),
        ..Default::default()
    }
}

// Bites: a work org's, an unknown org's or a PHI repo's name reaching the wall at Names or
// Details (the PRD's "never shown whatever the profile"); a personal org losing its name.
#[test]
fn a_repo_name_is_shown_only_for_a_known_personal_owner_and_never_for_a_phi_repo() {
    for level in [Level::Names, Level::Details] {
        let cases = [
            (Some("Carefeed"), "MARKER-WORK-DEFAULT", false),
            (Some("carefeed"), "MARKER-WORK-CASE", false),
            (Some("Acme Corp"), "MARKER-WORK-CONFIG", false),
            (None, "MARKER-UNKNOWN", false),
            (Some("Personal"), "MARKER-PERSONAL", true),
            (Some("Personal"), "secret-repo", false),
            (Some("Personal"), "Secret Repo", false),
            (Some("Personal"), "admin-portal-feat-x", false),
        ];
        for (org, project, shown) in cases {
            let f = with_org(fx(None, "a").project(project).working(), org);
            let w = make(&view(&[], &[f], vec![]), &repo_states(), &all_at(level));
            let name = tile_names(&w, "host-a").remove(0);
            assert_eq!(
                name.contains(project),
                shown,
                "{level:?} {org:?} {project}: {name}"
            );
            assert_eq!(
                text_of(&w).contains(project),
                shown,
                "{level:?} {org:?} {project}: the bytes"
            );
            if shown {
                assert!(name.ends_with(&format!(" in {project}")), "{name}");
            }
        }
    }
}

// Bites: Fred's or Teri's trouble not counting (the wall green while the Mac's bar is red), or
// counting with a name, a host, a tag or an agent.
#[test]
fn a_fred_or_teri_approval_or_problem_turns_the_wall_red_with_a_count_and_no_text() {
    let hs = states(&["host-b"], &[]);
    for agent in ["fred", "teri"] {
        let marked = |f: Fx| f.project("MARKER-PRIVATE-PROJ").agent(agent);
        let approval_view = view(
            &["host-b"],
            &[marked(fx(Some("host-b"), "MARKER-PRIVATE-TAG"))],
            vec![approval(Some("host-b"), "MARKER-PRIVATE-TAG", 1)],
        );
        let problem_view = view(
            &["host-b"],
            &[marked(fx(Some("host-b"), "MARKER-PRIVATE-TAG")).crashed()],
            vec![],
        );
        for (what, v, blocked, problem) in [
            ("approval", approval_view, 1, 0),
            ("problem", problem_view, 0, 1),
        ] {
            let w = make(&v, &hs, &all_at(Level::Details));
            assert_eq!(w.summary.state, Dot::Red, "{agent} {what}");
            assert_eq!(w.summary.now, 1, "{agent} {what}");
            let c = col(&w, "host-b");
            assert_eq!(c.dot, Dot::Red);
            assert_eq!((c.counts.blocked, c.counts.problem), (blocked, problem));
            assert!(tiles(&w, "host-b").is_empty(), "{agent} {what}");
            let text = text_of(&w);
            for secret in ["MARKER-PRIVATE", agent, "Fred", "Teri"] {
                assert!(!text.contains(secret), "{agent} {what}: {secret} in {text}");
            }
        }
    }
}

// Bites: a stopped session counted as no problem on the wall while it is red on the Mac.
#[test]
fn a_stopped_session_is_red_with_a_tile_that_says_stopped() {
    let f = fx(None, "a").problem("stopped");
    let w = make(&view(&[], &[f], vec![]), &states(&[], &[]), &plain());
    assert_eq!((w.summary.state, w.summary.now), (Dot::Red, 1));
    assert_eq!(tiles(&w, "host-a")[0].problem, Some(TileProblem::Stopped));
}

// RFC 4231 test cases 1, 2, 3 and 6 (a key longer than the block size), HMAC-SHA-256.
#[test]
fn hmac_sha256_matches_the_rfc_4231_vectors() {
    let hex = |b: [u8; 32]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    assert_eq!(
        hex(hmac_sha256(&[0x0b; 20], b"Hi There")),
        "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
    );
    assert_eq!(
        hex(hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
        "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
    );
    assert_eq!(
        hex(hmac_sha256(&[0xaa; 20], &[0xdd; 50])),
        "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
    );
    assert_eq!(
        hex(hmac_sha256(
            &[0xaa; 131],
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        )),
        "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
    );
}

// Bites: a Fred focus the profile hides (host or focus override) still counted.
#[test]
fn a_hidden_override_removes_a_fred_focus_from_the_red_count() {
    let hs = states(&["host-b"], &[]);
    let v = view(
        &["host-b"],
        &[fx(Some("host-b"), "fred-1").agent("fred")],
        vec![approval(Some("host-b"), "fred-1", 1)],
    );
    let open = make(&v, &hs, &all_at(Level::Names));
    assert_eq!(open.summary.now, 1, "control: counted when shown");
    let p = profile(
        &[("host-b", Level::Names)],
        &[("host-b/fred-1", Level::Hidden)],
    );
    let w = make(&v, &hs, &p);
    assert_eq!((w.summary.state, w.summary.now), (Dot::Green, 0));
}

// Bites: a PHI or work-owned job's title or status line reaching the wall; a personal job
// losing its title; a withheld job not still being counted.
#[test]
fn a_phi_or_work_job_is_counted_but_never_named_and_a_personal_job_still_shows() {
    let job = |id: &str, title: &str, repo: &str, pr: Option<&str>| {
        let mut j = json!({"id": id, "state": "awaiting", "title": title,
                           "status_line": format!("{title}-STATUS"), "repo": repo});
        if let Some(pr) = pr {
            j["pr_url"] = json!(pr);
        }
        j
    };
    let jobs = vec![
        job("j1", "MARK-PHI-REPO", "secret-repo", None),
        job(
            "j2",
            "MARK-PHI-PR",
            "x",
            Some("https://github.com/personal/secret-repo/pull/3"),
        ),
        job(
            "j3",
            "MARK-WORK-OWNER",
            "x",
            Some("https://github.com/Acme-Corp/tool/pull/3"),
        ),
        job("j4", "MARK-BAD-PR", "x", Some("not a url")),
        job(
            "j5",
            "MARK-PERSONAL",
            "tool",
            Some("https://github.com/personal/tool/pull/3"),
        ),
    ];
    let mut hs = repo_states();
    hs.repos = RepoRule::from_config(&crate::config::PushConfig {
        work_owners: vec!["Acme-Corp".to_string()],
        phi_repos: vec!["secret-repo".to_string()],
        ..Default::default()
    });
    let w = make(
        &[jobs_frame(None, jobs)].into_iter().collect::<Vec<_>>(),
        &hs,
        &all_at(Level::Details),
    );
    let text = text_of(&w);
    for never in [
        "MARK-PHI-REPO",
        "MARK-PHI-PR",
        "MARK-WORK-OWNER",
        "MARK-BAD-PR",
    ] {
        assert!(!text.contains(never), "{never}: {text}");
    }
    assert!(text.contains("MARK-PERSONAL"), "{text}");
    assert!(text.contains("MARK-PERSONAL-STATUS"), "{text}");
    assert_eq!(w.mother.awaiting, 5);
}

// Bites: a focus's label or summary reaching the wall at Details while its repo name is
// withheld (work or unknown org, PHI repo); a personal focus losing them.
#[test]
fn a_focus_label_and_summary_follow_the_repo_name_rule() {
    let cases = [
        (Some("Acme Corp"), "proj-a", false),
        (None, "proj-b", false),
        (Some("Personal"), "secret-repo", false),
        (Some("Personal"), "proj-c", true),
    ];
    for (org, project, shown) in cases {
        let f = with_org(
            fx(None, "a")
                .project(project)
                .label("MARK-LABEL")
                .summary("MARK-SUMMARY")
                .working(),
            org,
        );
        let w = make(
            &view(&[], &[f], vec![]),
            &repo_states(),
            &all_at(Level::Details),
        );
        let text = text_of(&w);
        assert_eq!(
            text.contains("MARK-LABEL"),
            shown,
            "{org:?} {project}: {text}"
        );
        assert_eq!(
            text.contains("MARK-SUMMARY"),
            shown,
            "{org:?} {project}: {text}"
        );
    }
}
