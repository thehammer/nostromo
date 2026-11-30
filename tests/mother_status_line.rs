//! Mother's `status_line`: one plain line on why a job is held or what it is
//! running (`held: cost cap since 14:02`).
//!
//! The contract, from the outside:
//!
//! * DECODE: both job sources (the `mother list --format json` poll and the
//!   broker snapshot) read the key leniently. A wrong-typed or absent line is
//!   no line, never a lost job; a string is one clean line of at most 512
//!   characters (a network peer is sent at most 160, cut after redaction). Mother's `status_facts` object is not read.
//! * WORK EGRESS: a `work` host never publishes the line, and the primary
//!   refuses a work host's job that carries one.
//! * NETWORK PEERS: only the operator's own devices (a paired phone, the routed
//!   read) are sent the line, redacted for secrets; an unauthenticated TCP peer
//!   is not, and a sensitive job is withheld exactly as before. A personal
//!   satellite may publish it (it is what a paired device would be sent).
//! * WIRE: the `mother_jobs` frame the Kit decodes is pinned by
//!   `tests/fixtures/mother-v2/mother-jobs-status-line.json` (`UPDATE_GOLDEN=1`
//!   rewrites it; only do that deliberately).

#![recursion_limit = "512"]

use std::collections::BTreeMap;
use std::path::PathBuf;

use nostromo::ipc::devices::{Egress, SatelliteAdmin};
use nostromo::ipc::peer::{
    is_uplink_metadata_shape, outbound, outbound_for_personal_host, redact_for_network,
    redact_for_network_as, redact_for_uplink_metadata as redact_with_tags, PeerTrust,
    SensitiveTags,
};
use nostromo::ipc::protocol::ServerMsg;
use nostromo::ipc::router::{ingest_from_satellite, IngestDrop, SatelliteRecord};
use nostromo::mother::decode::parse_jobs;
use nostromo::mother::protocol::SnapshotData;
use nostromo::mother::{MotherJob, STATUS_LINE_MAX_CHARS, STATUS_LINE_READ_MAX_CHARS};
use serde_json::{json, Value};

const KEY: [u8; 32] = [7u8; 32];
const HOST: &str = "kobe";

/// Fake-looking credential: the right shape, no real secret.
const FAKE_GH_TOKEN: &str = "ghp_FAKEfakeFAKEfake0123456789abcd";

// ── builders ─────────────────────────────────────────────────────────────────

/// A job as `mother list --format json` writes it, plus `extra` keys.
fn job_json(id: &str, state: &str, extra: Value) -> Value {
    let mut job = json!({
        "id": id,
        "title": format!("title of {id}"),
        "repo": "nostromo",
        "isolation": "worktree",
        "state": state,
        "created_at": "2026-11-20T15:00:00Z",
        "started_at": "2026-11-20T15:00:03Z",
        "finished_at": null,
    });
    for (k, v) in extra.as_object().expect("extra is an object") {
        job[k] = v.clone();
    }
    job
}

fn decode_list(jobs: Vec<Value>) -> (Vec<MotherJob>, usize) {
    parse_jobs(&serde_json::to_vec(&jobs).unwrap()).expect("the list parses")
}

fn decode_snapshot(jobs: Vec<Value>) -> (Vec<MotherJob>, usize) {
    let snap = SnapshotData::decode(json!({"sub": "state", "jobs": jobs})).expect("snapshot");
    (snap.jobs, snap.skipped)
}

/// One decoded job (through the list path) with this `status_line` JSON value.
fn job_with(id: &str, state: &str, line: &str) -> MotherJob {
    let (mut jobs, skipped) = decode_list(vec![job_json(id, state, json!({"status_line": line}))]);
    assert_eq!(skipped, 0);
    jobs.remove(0)
}

fn lines_by_id(msg: &ServerMsg) -> BTreeMap<String, Option<String>> {
    match msg {
        ServerMsg::MotherJobs { jobs, .. } => jobs
            .iter()
            .map(|j| (j.id.clone(), j.status_line.clone()))
            .collect(),
        other => panic!("not a MotherJobs frame: {other:?}"),
    }
}

fn jobs_frame(jobs: Vec<MotherJob>, host: Option<&str>) -> ServerMsg {
    ServerMsg::MotherJobs {
        jobs,
        host: host.map(str::to_string),
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Decode tolerance
// ═════════════════════════════════════════════════════════════════════════════

/// `None` stands for the key being absent.
fn decode_cases() -> Vec<(&'static str, Option<Value>, Option<String>)> {
    let exactly_cap = "x".repeat(STATUS_LINE_READ_MAX_CHARS);
    let one_over = "x".repeat(STATUS_LINE_READ_MAX_CHARS + 1);
    let capped_multibyte = format!("{}…", "é".repeat(STATUS_LINE_READ_MAX_CHARS - 1));
    // Longer than a network peer is sent, shorter than the read bound: kept whole here.
    let past_the_wire_cap = "y".repeat(STATUS_LINE_MAX_CHARS + 1);
    vec![
        ("absent", None, None),
        ("null", Some(json!(null)), None),
        ("number", Some(json!(42)), None),
        ("float", Some(json!(1.5)), None),
        ("bool true", Some(json!(true)), None),
        ("bool false", Some(json!(false)), None),
        ("object", Some(json!({"text": "held: cost cap"})), None),
        ("array", Some(json!(["held: cost cap"])), None),
        (
            "plain string",
            Some(json!("running: gate swift-ci (attempt 1/2), 14 min")),
            Some("running: gate swift-ci (attempt 1/2), 14 min".into()),
        ),
        ("empty string", Some(json!("")), None),
        ("whitespace only", Some(json!("  \t \n\r\n ")), None),
        (
            "surrounding whitespace is trimmed",
            Some(json!("  held: cost cap since 14:02 \n")),
            Some("held: cost cap since 14:02".into()),
        ),
        (
            "multi-line becomes one line",
            Some(json!("running: gate a\r\n  gate b\tgate c\ngate d")),
            Some("running: gate a gate b gate c gate d".into()),
        ),
        (
            "control, escape, bidi and zero-width characters are dropped",
            Some(json!(
                "held:\u{0007} cost\u{001b}[31m cap\u{202E} since\u{200B} 14:02"
            )),
            Some("held: cost[31m cap since 14:02".into()),
        ),
        (
            "only invisible characters",
            Some(json!("\u{0007}\u{200B}\u{202E}")),
            None,
        ),
        (
            "exactly the cap is kept whole",
            Some(json!(exactly_cap)),
            Some(exactly_cap.clone()),
        ),
        (
            "one over the cap ends in an ellipsis at the cap",
            Some(json!(one_over)),
            Some(format!("{}…", "x".repeat(STATUS_LINE_READ_MAX_CHARS - 1))),
        ),
        (
            "past the wire cap but within the read cap is kept whole",
            Some(json!(past_the_wire_cap)),
            Some(past_the_wire_cap.clone()),
        ),
        (
            "very long multibyte text is capped by characters, not bytes",
            Some(json!("é".repeat(1500))),
            Some(capped_multibyte),
        ),
    ]
}

/// A job with the key put as the case says, after a sibling that always
/// decodes: the table proves the job is kept and its other fields are intact.
fn assert_decode_case(
    path: &str,
    decode: fn(Vec<Value>) -> (Vec<MotherJob>, usize),
    name: &str,
    value: &Option<Value>,
    expected: &Option<String>,
) {
    let extra = match value {
        Some(v) => {
            json!({"status_line": v, "question": "Proceed?", "pr_url": "https://example.test/pr/1"})
        }
        None => json!({"question": "Proceed?", "pr_url": "https://example.test/pr/1"}),
    };
    let before = job_json(
        "job-before",
        "queued",
        json!({"status_line": "queued: waiting"}),
    );
    let probe = job_json("job-probe", "awaiting", extra);
    let after = job_json("job-after", "running", json!({}));
    let (jobs, skipped) = decode(vec![before, probe, after]);

    assert_eq!(skipped, 0, "{path} / {name}: no job may be skipped");
    assert_eq!(jobs.len(), 3, "{path} / {name}: every job is kept");
    let got = &jobs[1];
    assert_eq!(&got.status_line, expected, "{path} / {name}");
    assert_eq!(got.id, "job-probe", "{path} / {name}");
    assert_eq!(got.state, "awaiting", "{path} / {name}");
    assert_eq!(got.title, "title of job-probe", "{path} / {name}");
    assert_eq!(got.repo, "nostromo", "{path} / {name}");
    assert_eq!(got.question.as_deref(), Some("Proceed?"), "{path} / {name}");
    assert_eq!(
        got.pr_url.as_deref(),
        Some("https://example.test/pr/1"),
        "{path} / {name}"
    );
    // Neighbours are untouched by the probe's line.
    assert_eq!(
        jobs[0].status_line.as_deref(),
        Some("queued: waiting"),
        "{path} / {name}"
    );
    assert_eq!(jobs[2].status_line, None, "{path} / {name}");
    assert_eq!(jobs[2].state, "running", "{path} / {name}");
}

#[test]
fn the_mother_list_poll_reads_status_line_leniently_and_never_loses_a_job() {
    for (name, value, expected) in decode_cases() {
        assert_decode_case("mother list", decode_list, name, &value, &expected);
    }
}

#[test]
fn the_broker_snapshot_reads_status_line_exactly_like_the_poll() {
    for (name, value, expected) in decode_cases() {
        assert_decode_case("broker snapshot", decode_snapshot, name, &value, &expected);
    }
}

#[test]
fn status_facts_is_not_read_and_does_not_disturb_the_line_or_the_job() {
    let facts = json!({
        "text": "held: cost cap since 14:02",
        "facts": [{"kind": "cost_cap", "since": "2026-11-20T14:02:00Z"}],
    });
    for decode in [decode_list, decode_snapshot] {
        // Facts alone give no line (it is not a fallback for a missing one).
        let (jobs, skipped) = decode(vec![job_json(
            "a",
            "running",
            json!({"status_facts": facts}),
        )]);
        assert_eq!(skipped, 0);
        assert_eq!(jobs[0].status_line, None, "status_facts is not the line");

        // Both present: the line is the `status_line` string.
        let (jobs, skipped) = decode(vec![job_json(
            "b",
            "running",
            json!({"status_line": "running: gate swift-ci", "status_facts": facts}),
        )]);
        assert_eq!(skipped, 0);
        assert_eq!(
            jobs[0].status_line.as_deref(),
            Some("running: gate swift-ci")
        );

        // And no `status_facts` key is written back out.
        let wire = serde_json::to_value(&jobs[0]).unwrap();
        assert!(wire.get("status_facts").is_none(), "{wire}");
    }
}

#[test]
fn status_line_serialises_only_when_present_and_round_trips_to_a_fixed_point() {
    let (jobs, _) = decode_list(vec![
        job_json("none", "running", json!({})),
        job_json(
            "some",
            "awaiting",
            json!({"status_line": "held: cost cap since 14:02"}),
        ),
        job_json("capped", "running", json!({"status_line": "é".repeat(900)})),
    ]);

    let none = serde_json::to_value(&jobs[0]).unwrap();
    assert!(
        none.get("status_line").is_none(),
        "an absent line is not written as null: {none}"
    );
    let some = serde_json::to_value(&jobs[1]).unwrap();
    assert_eq!(some["status_line"], "held: cost cap since 14:02");

    for job in &jobs {
        let wire = serde_json::to_string(job).unwrap();
        let back: MotherJob = serde_json::from_str(&wire).unwrap();
        assert_eq!(&back, job, "deserialize(serialize(job)) is the job");
        assert_eq!(serde_json::to_string(&back).unwrap(), wire, "fixed point");
    }
    // The capped line survives its own round trip at the cap.
    let line = jobs[2].status_line.as_deref().unwrap();
    assert_eq!(line.chars().count(), STATUS_LINE_READ_MAX_CHARS);
    assert!(line.ends_with('…'));
}

// ═════════════════════════════════════════════════════════════════════════════
// Work-host egress
// ═════════════════════════════════════════════════════════════════════════════

/// Jobs a work host might publish, each with a line (and the facts around it).
fn work_host_jobs() -> Vec<MotherJob> {
    let (jobs, skipped) = decode_list(vec![
        job_json(
            "11111111-running",
            "running",
            json!({"status_line": "running: gate swift-ci (attempt 1/2), 14 min",
                   "current_activity": "editing src/secret.rs"}),
        ),
        job_json(
            "22222222-awaiting",
            "awaiting",
            json!({"status_line": "held: cost cap since 14:02", "paused_reason": "user",
                   "question": "SECRET-MARKER-question"}),
        ),
        job_json(
            "33333333-queued",
            "queued",
            json!({"status_line": "queued: waiting on SECRET-MARKER-dependency"}),
        ),
        job_json(
            "44444444-failed",
            "failed",
            json!({"status_line": "failed: SECRET-MARKER-reason", "failure_reason": "SECRET-MARKER-fail"}),
        ),
    ]);
    assert_eq!(skipped, 0);
    assert!(jobs.iter().all(|j| j.status_line.is_some()));
    jobs
}

fn published(jobs: Vec<MotherJob>) -> ServerMsg {
    redact_with_tags(
        jobs_frame(jobs, Some(HOST)),
        &KEY,
        &SensitiveTags::in_memory(),
    )
    .expect("MotherJobs is published by a work host")
}

#[test]
fn a_work_host_never_publishes_a_status_line_and_what_it_publishes_passes_the_shape_check() {
    let out = published(work_host_jobs());
    let ServerMsg::MotherJobs { jobs, host } = &out else {
        panic!("{out:?}")
    };
    assert_eq!(host.as_deref(), Some(HOST));
    assert_eq!(jobs.len(), 4, "the jobs themselves are still published");
    for job in jobs {
        assert_eq!(
            job.status_line, None,
            "{}: the line stays on the host",
            job.id
        );
    }
    assert!(is_uplink_metadata_shape(&out));

    let wire = serde_json::to_string(&out).unwrap();
    assert!(!wire.contains("status_line"), "no key at all: {wire}");
    for fragment in ["swift-ci", "cost cap", "SECRET-MARKER", "14:02"] {
        assert!(!wire.contains(fragment), "{fragment} leaked: {wire}");
    }
}

#[test]
fn the_shape_check_refuses_a_work_hosts_job_that_carries_a_line_and_accepts_it_without() {
    let clean = published(work_host_jobs());
    assert!(
        is_uplink_metadata_shape(&clean),
        "control: the redacted frame"
    );

    for line in [
        "running",
        "held: cost cap since 14:02",
        "SECRET-MARKER-status_line",
        "x",
    ] {
        // Tamper with each job in turn: any one job with a line spoils the frame.
        let wire = serde_json::to_value(&clean).unwrap();
        let count = wire["jobs"].as_array().unwrap().len();
        for i in 0..count {
            let mut tampered = wire.clone();
            tampered["jobs"][i]["status_line"] = json!(line);
            let msg: ServerMsg = serde_json::from_value(tampered).unwrap();
            assert!(
                !is_uplink_metadata_shape(&msg),
                "job {i} with line {line:?} must fail the shape check"
            );
        }
    }
}

#[test]
fn the_primary_refuses_a_work_satellites_job_with_a_line_and_accepts_the_redacted_one() {
    let tags = SensitiveTags::in_memory();
    let record = SatelliteRecord {
        name: HOST.into(),
        egress: Egress::Work,
    };

    let clean = published(work_host_jobs());
    assert!(
        ingest_from_satellite(&record, clean.clone(), &tags).is_ok(),
        "control: the redacted frame is admitted"
    );

    let mut with_line = serde_json::to_value(&clean).unwrap();
    with_line["jobs"][0]["status_line"] = json!("running: gate swift-ci (attempt 1/2), 14 min");
    let with_line: ServerMsg = serde_json::from_value(with_line).unwrap();
    assert_eq!(
        ingest_from_satellite(&record, with_line, &tags).unwrap_err(),
        IngestDrop::Shape
    );

    // A raw, unredacted frame from a work host (the daemon's own job list)
    // is not a metadata shape either way: it never gets in.
    assert_eq!(
        ingest_from_satellite(&record, jobs_frame(work_host_jobs(), Some(HOST)), &tags)
            .unwrap_err(),
        IngestDrop::Shape
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// Personal satellite ingest
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn the_primary_admits_a_personal_satellites_job_with_a_line_it_would_send_a_paired_device() {
    let tags = SensitiveTags::in_memory();
    let record = SatelliteRecord {
        name: HOST.into(),
        egress: Egress::Personal,
    };
    let jobs = vec![
        job_with(
            "p-running",
            "running",
            "running: gate swift-ci (attempt 1/2), 14 min",
        ),
        job_with("p-held", "awaiting", "held: cost cap since 14:02"),
    ];
    let admitted = ingest_from_satellite(&record, jobs_frame(jobs.clone(), Some(HOST)), &tags)
        .expect("a personal host's line is admitted");
    assert_eq!(
        lines_by_id(&admitted),
        lines_by_id(&jobs_frame(jobs, None)),
        "the primary forwards the frame it checked, lines intact"
    );
}

#[test]
fn a_secret_straddling_the_wire_cap_is_redacted_whole_before_the_line_is_cut() {
    // The cut at the wire cap must come after the redactor has seen the whole line: a token
    // that crosses it would otherwise be cut to a prefix the redactor does not match.
    let tags = SensitiveTags::in_memory();
    let lead = format!("held:{}", " x".repeat(72)); // 149 characters, the token starts at 150
    assert!(lead.chars().count() < STATUS_LINE_MAX_CHARS);
    let raw = format!("{lead} {FAKE_GH_TOKEN} and more");
    assert!(raw.chars().count() > STATUS_LINE_MAX_CHARS);
    let job = job_with("job-straddle", "awaiting", &raw);
    assert_eq!(
        job.status_line.as_deref(),
        Some(raw.as_str()),
        "the daemon holds the whole line"
    );

    for (frame_name, frame) in one_job_frames(&job) {
        for trust in [PeerTrust::Paired, PeerTrust::Routed] {
            let got = outcome_of(outbound(trust, frame.clone(), &tags));
            let Outcome::Line(sent) = got else {
                panic!("{frame_name} / {trust:?}: the line is still sent, got {got:?}")
            };
            assert!(
                !sent.contains("ghp_FAKE"),
                "{frame_name} / {trust:?}: a token prefix leaked: {sent}"
            );
            assert!(sent.chars().count() <= STATUS_LINE_MAX_CHARS, "{sent}");
        }
    }
}

#[test]
fn the_primary_refuses_a_personal_satellites_line_that_carries_a_secret() {
    let tags = SensitiveTags::in_memory();
    let record = SatelliteRecord {
        name: HOST.into(),
        egress: Egress::Personal,
    };
    let jobs = vec![job_with(
        "p-secret",
        "awaiting",
        &format!("held: auth failed for {FAKE_GH_TOKEN}"),
    )];
    assert_eq!(
        ingest_from_satellite(&record, jobs_frame(jobs, Some(HOST)), &tags).unwrap_err(),
        IngestDrop::Egress,
        "the network filter would change this frame, so it is not admitted"
    );
}

#[test]
fn a_personal_satellites_sensitive_job_is_still_refused_with_or_without_a_line() {
    let tags = SensitiveTags::in_memory();
    tags.mark_job("p-sensitive");
    let record = SatelliteRecord {
        name: HOST.into(),
        egress: Egress::Personal,
    };
    for line in [None, Some("held: cost cap since 14:02")] {
        let extra = match line {
            Some(l) => json!({"status_line": l}),
            None => json!({}),
        };
        let (jobs, _) = decode_list(vec![job_json("p-sensitive", "awaiting", extra)]);
        assert_eq!(
            ingest_from_satellite(&record, jobs_frame(jobs, Some(HOST)), &tags).unwrap_err(),
            IngestDrop::Egress,
            "line {line:?}"
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Network peers
// ═════════════════════════════════════════════════════════════════════════════

/// What a peer ends up with for one job's line.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// The frame is not sent at all.
    FrameWithheld,
    /// The job is sent without a line.
    NoLine,
    /// The job is sent with exactly this line.
    Line(String),
}

fn outcome_of(sent: Option<ServerMsg>) -> Outcome {
    match sent {
        None => Outcome::FrameWithheld,
        Some(ServerMsg::MotherJobs { jobs, .. }) => {
            assert_eq!(jobs.len(), 1, "exactly the one job");
            line_outcome(&jobs[0])
        }
        Some(ServerMsg::MotherAwaitDetected(job)) => line_outcome(&job),
        Some(other) => panic!("unexpected frame {other:?}"),
    }
}

fn line_outcome(job: &MotherJob) -> Outcome {
    match &job.status_line {
        Some(l) => Outcome::Line(l.clone()),
        None => Outcome::NoLine,
    }
}

fn one_job_frames(job: &MotherJob) -> Vec<(&'static str, ServerMsg)> {
    vec![
        ("mother_jobs", jobs_frame(vec![job.clone()], None)),
        (
            "mother_await_detected",
            ServerMsg::MotherAwaitDetected(Box::new(job.clone())),
        ),
    ]
}

#[test]
fn each_peer_kind_is_sent_the_line_only_where_the_operators_own_devices_are() {
    let line = "held: cost cap since 14:02";
    let job = job_with("job-peers", "awaiting", line);
    let tags = SensitiveTags::in_memory();
    let satellite = PeerTrust::Satellite {
        admin: SatelliteAdmin::Full,
    };

    // What `outbound` (the one path every frame takes to a peer) sends each.
    let expected: Vec<(&str, PeerTrust, Outcome)> = vec![
        (
            "paired device",
            PeerTrust::Paired,
            Outcome::Line(line.into()),
        ),
        ("routed read", PeerTrust::Routed, Outcome::Line(line.into())),
        ("unauthenticated tcp", PeerTrust::Tcp, Outcome::NoLine),
        // A satellite uplink is a publisher: it is sent no job frames at all.
        ("satellite uplink", satellite, Outcome::FrameWithheld),
        // Local peers are not trimmed: the app sees what the daemon knows.
        (
            "operator app",
            PeerTrust::OperatorApp,
            Outcome::Line(line.into()),
        ),
        (
            "other local peer",
            PeerTrust::LocalOther,
            Outcome::Line(line.into()),
        ),
    ];
    for (frame_name, frame) in one_job_frames(&job) {
        for (peer, trust, want) in &expected {
            assert_eq!(
                &outcome_of(outbound(*trust, frame.clone(), &tags)),
                want,
                "{frame_name} to {peer}"
            );
        }
    }
}

#[test]
fn trimming_for_the_network_keeps_the_line_for_paired_and_routed_and_drops_it_for_the_rest() {
    let line = "running: gate swift-ci (attempt 1/2), 14 min";
    let job = job_with("job-trim", "running", line);
    let tags = SensitiveTags::in_memory();

    for (frame_name, frame) in one_job_frames(&job) {
        for (peer, trust, want) in [
            ("paired", PeerTrust::Paired, Outcome::Line(line.into())),
            ("routed", PeerTrust::Routed, Outcome::Line(line.into())),
            ("tcp", PeerTrust::Tcp, Outcome::NoLine),
            (
                "satellite",
                PeerTrust::Satellite {
                    admin: SatelliteAdmin::Full,
                },
                Outcome::NoLine,
            ),
        ] {
            assert_eq!(
                outcome_of(Some(redact_for_network_as(trust, frame.clone(), &tags))),
                want,
                "{frame_name} trimmed for {peer}"
            );
        }
        // The strict form is the unauthenticated peer's.
        assert_eq!(
            outcome_of(Some(redact_for_network(frame, &tags))),
            Outcome::NoLine,
            "{frame_name}: strict redact_for_network"
        );
    }
}

#[test]
fn a_paired_device_is_sent_the_line_redacted_for_secrets_and_never_unredacted() {
    let tags = SensitiveTags::in_memory();
    let raw = format!("held: auth failed for {FAKE_GH_TOKEN}, retry later");
    let job = job_with("job-secret", "awaiting", &raw);
    assert!(job.status_line.is_some());

    for (frame_name, frame) in one_job_frames(&job) {
        for trust in [PeerTrust::Paired, PeerTrust::Routed] {
            let got = outcome_of(outbound(trust, frame.clone(), &tags));
            let Outcome::Line(sent) = got else {
                panic!("{frame_name} / {trust:?}: the redacted line is still sent, got {got:?}")
            };
            assert!(
                !sent.contains(FAKE_GH_TOKEN),
                "{frame_name} / {trust:?}: {sent}"
            );
            assert!(
                !sent.contains("ghp_FAKE"),
                "{frame_name} / {trust:?}: {sent}"
            );
            assert!(sent.starts_with("held: auth failed for"), "{sent}");
            assert!(!sent.contains('\n') && sent.chars().count() <= STATUS_LINE_MAX_CHARS);
        }
        assert_eq!(
            outcome_of(outbound(PeerTrust::Tcp, frame, &tags)),
            Outcome::NoLine,
            "{frame_name}: and an unauthenticated peer gets nothing of it"
        );
    }
}

#[test]
fn a_line_never_makes_a_sensitive_job_visible_to_a_network_peer() {
    let tags = SensitiveTags::in_memory();
    tags.mark_job("job-sensitive");

    let sensitive = job_with("job-sensitive", "awaiting", "held: cost cap since 14:02");
    let (mut work_send, _) = decode_list(vec![job_json(
        "job-work-send",
        "awaiting",
        json!({"origin": {"label": "teri-send"}, "status_line": "held: SECRET-MARKER"}),
    )]);
    let work_send = work_send.remove(0);
    let ordinary = job_with("job-ordinary", "awaiting", "held: cost cap since 14:02");

    for trust in [PeerTrust::Paired, PeerTrust::Routed, PeerTrust::Tcp] {
        // The list drops the sensitive and the work-derived job, keeps the ordinary one.
        let sent = outbound(
            trust,
            jobs_frame(
                vec![sensitive.clone(), work_send.clone(), ordinary.clone()],
                None,
            ),
            &tags,
        )
        .expect("the list is sent, trimmed");
        let ids: Vec<String> = lines_by_id(&sent).into_keys().collect();
        assert_eq!(ids, vec!["job-ordinary".to_string()], "{trust:?}");
        assert!(
            !serde_json::to_string(&sent)
                .unwrap()
                .contains("SECRET-MARKER"),
            "{trust:?}"
        );

        // A single await alert for either is not sent at all.
        for job in [&sensitive, &work_send] {
            assert!(
                outbound(
                    trust,
                    ServerMsg::MotherAwaitDetected(Box::new(job.clone())),
                    &tags
                )
                .is_none(),
                "{trust:?}: {}",
                job.id
            );
        }
    }
}

#[test]
fn a_status_line_does_not_bring_back_the_free_text_a_network_peer_never_had() {
    let (mut jobs, _) = decode_list(vec![job_json(
        "job-text",
        "failed",
        json!({"status_line": "failed: gate swift-ci", "failure_reason": "SECRET-MARKER-fail"}),
    )]);
    let job = jobs.remove(0);
    for trust in [PeerTrust::Paired, PeerTrust::Routed, PeerTrust::Tcp] {
        let sent = outbound(
            trust,
            jobs_frame(vec![job.clone()], None),
            &SensitiveTags::in_memory(),
        )
        .unwrap();
        let wire = serde_json::to_string(&sent).unwrap();
        assert!(!wire.contains("SECRET-MARKER"), "{trust:?}: {wire}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// The Rust to Swift golden
// ═════════════════════════════════════════════════════════════════════════════

fn golden_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/mother-v2/mother-jobs-status-line.json")
}

/// The jobs the golden carries, decoded through the real `mother list` path.
fn golden_jobs() -> Vec<MotherJob> {
    let (jobs, skipped) = decode_list(vec![
        job_json(
            "sl-running",
            "running",
            json!({
                "status_line": "running: gate swift-ci (attempt 1/2), 14 min",
                "status_facts": {
                    "text": "running: gate swift-ci (attempt 1/2), 14 min",
                    "facts": [{"kind": "gate", "name": "swift-ci", "attempt": 1}]
                }
            }),
        ),
        job_json(
            "sl-awaiting",
            "awaiting",
            json!({"status_line": "held: cost cap since 14:02", "paused_reason": "user"}),
        ),
        job_json("sl-null", "queued", json!({"status_line": null})),
        job_json("sl-wrong-type", "ready", json!({"status_line": 42})),
        job_json(
            "sl-multiline",
            "running",
            json!({"status_line": "running: gate a\r\n  gate b\u{0007}\tgate\u{202E} c\u{200B}"}),
        ),
        job_json(
            "sl-succeeded",
            "succeeded",
            json!({"status_line": "succeeded", "pr_url": "https://github.com/thehammer/nostromo/pull/7",
                   "finished_at": "2026-11-20T16:00:00Z"}),
        ),
    ]);
    assert_eq!(skipped, 0, "every golden job decodes");
    jobs
}

/// What the golden's lines are on the wire (the sanitised multi-line one included).
fn golden_lines() -> BTreeMap<String, Option<String>> {
    [
        (
            "sl-running",
            Some("running: gate swift-ci (attempt 1/2), 14 min"),
        ),
        ("sl-awaiting", Some("held: cost cap since 14:02")),
        ("sl-null", None),
        ("sl-wrong-type", None),
        ("sl-multiline", Some("running: gate a gate b gate c")),
        ("sl-succeeded", Some("succeeded")),
    ]
    .into_iter()
    .map(|(id, line)| (id.to_string(), line.map(str::to_string)))
    .collect()
}

fn golden_frame() -> String {
    serde_json::to_string_pretty(&jobs_frame(golden_jobs(), None)).expect("serialize frame")
}

#[test]
fn the_status_line_mother_jobs_frame_matches_the_golden_the_kit_decodes() {
    let path = golden_path();
    let frame = golden_frame();

    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).expect("create the fixture directory");
        std::fs::write(&path, &frame).expect("write golden");
        return;
    }

    let golden = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {}: {e} (UPDATE_GOLDEN=1 to create)", path.display()));
    assert_eq!(
        frame, golden,
        "the status_line MotherJobs wire form changed; the Kit decodes this file, regenerate with UPDATE_GOLDEN=1 only if intended"
    );
}

#[test]
fn the_golden_job_set_decodes_to_the_lines_the_kit_tests_expect() {
    // Independent of the file comparison: what the Swift golden tests rely on.
    assert_eq!(
        lines_by_id(&jobs_frame(golden_jobs(), None)),
        golden_lines()
    );

    let wire: Value = serde_json::from_str(&golden_frame()).unwrap();
    assert_eq!(wire["type"], "mother_jobs");
    let jobs = wire["jobs"].as_array().unwrap();
    let by_id = |id: &str| {
        jobs.iter()
            .find(|j| j["id"] == id)
            .unwrap_or_else(|| panic!("{id}"))
    };
    assert_eq!(
        by_id("sl-running")["status_line"],
        "running: gate swift-ci (attempt 1/2), 14 min"
    );
    assert!(by_id("sl-null").get("status_line").is_none());
    assert!(by_id("sl-wrong-type").get("status_line").is_none());
    assert!(
        jobs.iter().all(|j| j.get("status_facts").is_none()),
        "status_facts is not forwarded"
    );
}

#[test]
fn the_golden_jobs_keep_their_lines_to_a_paired_device_and_lose_them_to_an_unauthenticated_peer() {
    let tags = SensitiveTags::in_memory();
    let frame = jobs_frame(golden_jobs(), None);

    let to_paired_host = outbound_for_personal_host(frame.clone(), &tags).expect("sent");
    assert_eq!(lines_by_id(&to_paired_host), golden_lines());
    let to_paired = redact_for_network_as(PeerTrust::Paired, frame.clone(), &tags);
    assert_eq!(lines_by_id(&to_paired), golden_lines());

    let to_tcp = outbound(PeerTrust::Tcp, frame.clone(), &tags).expect("sent");
    let none: BTreeMap<String, Option<String>> =
        golden_lines().into_keys().map(|id| (id, None)).collect();
    assert_eq!(lines_by_id(&to_tcp), none);
    assert!(!serde_json::to_string(&to_tcp)
        .unwrap()
        .contains("status_line"));
    assert_eq!(
        lines_by_id(&redact_for_network_as(PeerTrust::Tcp, frame, &tags)),
        none
    );
}
