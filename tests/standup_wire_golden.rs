//! Golden wire frames for the Stand-up tab.
//!
//! `tests/fixtures/standup/wire/*.json` are the exact bytes serde produces for
//! the `standup_state` and `standup_day` frames the daemon sends. The Mac's
//! contract tests decode the same files, so they are never edited by hand:
//! after an intended change to the wire shape (or to a report fixture, whose
//! digest every frame carries) regenerate them with
//!
//!   UPDATE_GOLDEN=1 cargo test --test standup_wire_golden
//!
//! and review the diff (the Mac must still decode them).
//!
//! **Where each frame comes from.** A real `StandupHandle` runs over a temp
//! folder at the pinned clock `2026-12-02T15:50:00Z` (9:50 am CT) with Jira
//! host `example.atlassian.net`, and the frame is the one the source
//! broadcasts (state) or the one the daemon would send for a request (day):
//! `ServerMsg` through `serde_json`. Files are `pretty` with a trailing newline,
//! the repo's committed form for goldens (`tests/run_command_wire_golden.rs`);
//! one test also reads the frames off a real socket and checks the compact wire
//! text is the same JSON. No scenario has a `.md` file, so no frame carries an
//! absolute temp path (a guard test checks no golden mentions one).

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{DateTime, NaiveDate, Utc};
use nostromo::data::authored_prs::Clock;
use nostromo::data::standup::day_facts::{DayFacts, DerivedDay, StandupDayFacts, UnknownDayFacts};
use nostromo::data::standup::wire::{FolderState, StandupState, TodayKind};
use nostromo::data::standup::{
    install_standup_service, loading_state, reset_for_test, spawn, StandupDeps, StandupHandle,
};
use nostromo::data::work::credentials::JiraSite;
use nostromo::data::work::service::{install_work_service, reset_for_test as reset_work};
use nostromo::data::work::NullWorkService;
use nostromo::data::work::WorkResult;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, Topic};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{broadcast, watch};

#[path = "support/ws_rig.rs"]
mod rig;

const JIRA: &str = "example.atlassian.net";

// ── environment ───────────────────────────────────────────────────────────────

fn isolate_home() {
    static HOME: OnceLock<TempDir> = OnceLock::new();
    HOME.get_or_init(|| {
        let dir = TempDir::new().expect("tempdir for $HOME");
        std::fs::create_dir_all(dir.path().join(".nostromo")).unwrap();
        std::env::set_var("HOME", dir.path());
        dir
    });
}

fn wire_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standup/wire")
}

fn fixture_bytes(file: &str) -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/standup/reports")
            .join(file),
    )
    .unwrap_or_else(|e| panic!("{file}: {e}"))
}

fn utc(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

struct Pinned(DateTime<Utc>);

impl Clock for Pinned {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

struct FakeFacts(DayFacts);

impl StandupDayFacts for FakeFacts {
    fn for_date(&self, _date: NaiveDate) -> DayFacts {
        self.0.clone()
    }

    fn changed(&self) -> Option<watch::Receiver<()>> {
        None
    }
}

fn put(dir: &Path, name: &str, bytes: &[u8]) {
    std::fs::write(dir.join(name), bytes).unwrap();
}

/// Valid `ok` report for 2026-12-01, the day before the pinned day.
fn yesterdays_report() -> Vec<u8> {
    let mut v: Value = serde_json::from_slice(&fixture_bytes("f19-replace-a.json")).unwrap();
    v["report_date"] = json!("2026-12-01");
    v["generated_at"] = json!("2026-12-01T09:45:00-06:00");
    v["window"] = json!({
        "start": "2026-11-30T10:00:00-06:00",
        "end": "2026-12-01T10:00:00-06:00",
    });
    serde_json::to_vec(&v).unwrap()
}

/// A running source over a temp folder at the pinned clock.
struct Source {
    tmp: TempDir,
    handle: StandupHandle,
    first: StandupState,
}

impl Source {
    async fn start(
        create_folder: bool,
        facts: Arc<dyn StandupDayFacts>,
        seed: impl FnOnce(&Path),
    ) -> Source {
        isolate_home();
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path().join(".claude").join("standup-reports");
        std::fs::create_dir_all(tmp.path().join(".claude")).unwrap();
        if create_folder {
            std::fs::create_dir_all(&dir).unwrap();
        }
        seed(&dir);
        let (tx, mut rx) = broadcast::channel(64);
        let handle = spawn(StandupDeps {
            dir,
            broadcast_tx: tx,
            republish_rx: None,
            jira_site: JiraSite::new(Some(JIRA.into()), tmp.path().join("no-credentials.env")),
            facts,
            clock: Arc::new(Pinned(utc("2026-12-02T15:50:00Z"))),
            debounce: None,
        });
        let first = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Ok(ServerMsg::StandupState { state }) = rx.recv().await {
                    return state;
                }
            }
        })
        .await
        .expect("the source published its first state");
        Source { tmp, handle, first }
    }

    async fn with_files(seed: impl FnOnce(&Path)) -> Source {
        Source::start(true, Arc::new(UnknownDayFacts), seed).await
    }

    /// The frame the source broadcast first.
    fn state_frame(&self) -> ServerMsg {
        ServerMsg::StandupState {
            state: self.first.clone(),
        }
    }

    /// The reply the daemon sends to a `standup_day_request` for `date`.
    async fn day_reply(&self, date: &str) -> ServerMsg {
        ServerMsg::StandupDay {
            request_id: "req-1".into(),
            result: self.handle.day(date).await.into(),
        }
    }
}

// ── the golden convention ─────────────────────────────────────────────────────

/// Pretty JSON with a trailing newline: the committed form.
fn rendered(msg: &ServerMsg) -> String {
    let mut text = serde_json::to_string_pretty(msg).expect("serialise");
    text.push('\n');
    text
}

/// Compares `msg`'s rendering with the committed file, or writes the file when
/// `UPDATE_GOLDEN=1`. Returns the file's text.
fn check_golden(name: &str, msg: &ServerMsg, source: &Source) -> String {
    let want = rendered(msg);
    assert!(
        !want.contains(&*source.tmp.path().to_string_lossy()),
        "{name}: the frame names a temp path"
    );
    let path = wire_dir().join(name);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &want).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
        return want;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path:?} is missing ({e}); generate it with UPDATE_GOLDEN=1 on this test file")
    });
    assert!(
        have == want,
        "{name} drifted from what serde produces; if the change is intended, regenerate it \
         with UPDATE_GOLDEN=1 and review the diff\n--- file\n{have}\n--- serde\n{want}"
    );
    // What the Mac decodes is what the daemon would send back out.
    let decoded: ServerMsg = serde_json::from_str(&have).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(
        serde_json::to_value(&decoded).unwrap(),
        serde_json::from_str::<Value>(&have).unwrap(),
        "{name}: does not round-trip"
    );
    have
}

fn golden_value(name: &str) -> Value {
    serde_json::from_str(&std::fs::read_to_string(wire_dir().join(name)).unwrap()).unwrap()
}

// ── state frames ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn state_f1_today() {
    let s = Source::with_files(|dir| {
        put(
            dir,
            "2026-12-02.json",
            &fixture_bytes("f01-teri-structure.json"),
        )
    })
    .await;
    // A golden of the wrong scenario would still "match": say what it must show first.
    assert_eq!(
        s.first.today_state.kind,
        TodayKind::Ok,
        "{:?}",
        s.first.latest
    );
    assert_eq!(s.first.today_state.count, Some(14));
    check_golden("state-f1-today.json", &s.state_frame(), &s);
}

#[tokio::test]
async fn state_none_unknown() {
    let s = Source::with_files(|dir| put(dir, "2026-12-01.json", &yesterdays_report())).await;
    assert_eq!(s.first.today_state.kind, TodayKind::None);
    assert_eq!(s.first.today_state.derived, Some(DerivedDay::Unknown));
    assert_eq!(
        s.first.latest.as_ref().map(|d| d.date.as_str()),
        Some("2026-12-01")
    );
    check_golden("state-none-unknown.json", &s.state_frame(), &s);
}

fn instance(start: &str, cancelled: bool, declined: bool) -> DayFacts {
    DayFacts::Instance {
        start: utc(start),
        cancelled,
        declined,
    }
}

async fn derived(name: &str, facts: DayFacts, want: DerivedDay) {
    let s = Source::start(true, Arc::new(FakeFacts(facts)), |_| {}).await;
    assert_eq!(s.first.today_state.kind, TodayKind::None);
    assert_eq!(s.first.today_state.derived, Some(want));
    check_golden(name, &s.state_frame(), &s);
}

#[tokio::test]
async fn state_derived_no_meeting() {
    derived(
        "state-derived-no_meeting.json",
        DayFacts::NoInstance,
        DerivedDay::NoMeeting,
    )
    .await;
}

#[tokio::test]
async fn state_derived_cancelled() {
    derived(
        "state-derived-cancelled.json",
        instance("2026-12-02T16:00:00Z", true, false),
        DerivedDay::Cancelled,
    )
    .await;
}

#[tokio::test]
async fn state_derived_declined() {
    derived(
        "state-derived-declined.json",
        instance("2026-12-02T16:00:00Z", false, true),
        DerivedDay::Declined,
    )
    .await;
}

#[tokio::test]
async fn state_derived_upcoming() {
    derived(
        "state-derived-upcoming.json",
        instance("2026-12-02T16:00:00Z", false, false),
        DerivedDay::Upcoming,
    )
    .await;
}

#[tokio::test]
async fn state_derived_missed() {
    derived(
        "state-derived-missed.json",
        instance("2026-12-02T15:30:00Z", false, false),
        DerivedDay::Missed,
    )
    .await;
}

#[tokio::test]
async fn state_today_skipped() {
    let s = Source::with_files(|dir| {
        put(
            dir,
            "2026-12-02.json",
            &fixture_bytes("f05-skipped-manual.json"),
        )
    })
    .await;
    assert_eq!(s.first.today_state.kind, TodayKind::Skipped);
    check_golden("state-today-skipped.json", &s.state_frame(), &s);
}

#[tokio::test]
async fn state_today_failed() {
    let s = Source::with_files(|dir| {
        put(
            dir,
            "2026-12-02.json",
            &fixture_bytes("f06-failed-calendar.json"),
        )
    })
    .await;
    assert_eq!(s.first.today_state.kind, TodayKind::Failed);
    check_golden("state-today-failed.json", &s.state_frame(), &s);
}

#[tokio::test]
async fn state_today_malformed() {
    let s = Source::with_files(|dir| {
        put(
            dir,
            "2026-12-02.json",
            &fixture_bytes("f08-duplicate-id.json"),
        )
    })
    .await;
    assert_eq!(s.first.today_state.kind, TodayKind::Unreadable);
    check_golden("state-today-malformed.json", &s.state_frame(), &s);
}

#[tokio::test]
async fn state_not_set_up() {
    let s = Source::start(false, Arc::new(UnknownDayFacts), |_| {}).await;
    assert_eq!(s.first.folder, FolderState::NotSetUp);
    check_golden("state-not-set-up.json", &s.state_frame(), &s);
}

#[tokio::test]
async fn state_loading() {
    let s = Source::with_files(|_| {}).await;
    let frame = ServerMsg::StandupState {
        state: loading_state(NaiveDate::from_ymd_opt(2026, 12, 2).unwrap()),
    };
    check_golden("state-loading.json", &frame, &s);
}

// ── day frames ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn day_f11_spring() {
    let s = Source::with_files(|dir| {
        put(
            dir,
            "2027-03-15.json",
            &fixture_bytes("f11-spring-dst.json"),
        )
    })
    .await;
    check_golden("day-f11-spring.json", &s.day_reply("2027-03-15").await, &s);
}

#[tokio::test]
async fn day_f13() {
    let s = Source::with_files(|dir| {
        put(
            dir,
            "2026-12-02.json",
            &fixture_bytes("f13-plain-text.json"),
        )
    })
    .await;
    check_golden("day-f13.json", &s.day_reply("2026-12-02").await, &s);
}

#[tokio::test]
async fn day_f12b_pr_number_bound() {
    let s = Source::with_files(|dir| {
        put(
            dir,
            "2026-12-02.json",
            &fixture_bytes("f12b-pr-number-bound.json"),
        )
    })
    .await;
    check_golden("day-f12b.json", &s.day_reply("2026-12-02").await, &s);
}

#[tokio::test]
async fn day_f18() {
    let s = Source::with_files(|dir| {
        put(
            dir,
            "2026-12-08.json",
            &fixture_bytes("f18-skipped-days-window.json"),
        )
    })
    .await;
    check_golden("day-f18.json", &s.day_reply("2026-12-08").await, &s);
}

#[tokio::test]
async fn day_reply_unknown() {
    let s = Source::with_files(|_| {}).await;
    let reply = s.day_reply("2026-12-09").await;
    assert!(matches!(
        &reply,
        ServerMsg::StandupDay { result: WorkResult::Err(e), .. } if e.code == "unknown_item"
    ));
    check_golden("day-reply-unknown.json", &reply, &s);
}

// ── the directory and the wire itself ─────────────────────────────────────────

#[test]
fn the_wire_directory_holds_exactly_these_goldens() {
    let expected: std::collections::BTreeSet<&str> = [
        "state-f1-today.json",
        "state-none-unknown.json",
        "state-derived-no_meeting.json",
        "state-derived-cancelled.json",
        "state-derived-declined.json",
        "state-derived-upcoming.json",
        "state-derived-missed.json",
        "state-today-skipped.json",
        "state-today-failed.json",
        "state-today-malformed.json",
        "state-not-set-up.json",
        "state-loading.json",
        "day-f11-spring.json",
        "day-f12b.json",
        "day-f13.json",
        "day-f18.json",
        "day-reply-unknown.json",
    ]
    .into_iter()
    .collect();
    let on_disk: std::collections::BTreeSet<String> = std::fs::read_dir(wire_dir())
        .expect("tests/fixtures/standup/wire exists; generate it with UPDATE_GOLDEN=1")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        on_disk
            .iter()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>(),
        expected
    );
}

#[test]
fn the_frame_types_are_the_names_the_mac_decodes() {
    for (name, ty) in [
        ("state-loading.json", "standup_state"),
        ("state-not-set-up.json", "standup_state"),
        ("day-reply-unknown.json", "standup_day"),
    ] {
        assert_eq!(golden_value(name)["type"], ty, "{name}");
    }
}

static SERVICE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn the_server_sends_exactly_the_serialised_frames_and_advertises_the_feature() {
    isolate_home();
    let _guard = SERVICE.lock().await;
    let rig = rig::Rig::new().await;
    let home = TempDir::new().unwrap();
    let dir = home.path().join(".claude").join("standup-reports");
    std::fs::create_dir_all(&dir).unwrap();
    put(
        &dir,
        "2026-12-02.json",
        &fixture_bytes("f13-plain-text.json"),
    );
    let handle = spawn(StandupDeps {
        dir,
        broadcast_tx: rig.server.tx.clone(),
        republish_rx: Some(rig.server.subscribe_republish()),
        jira_site: JiraSite::new(Some(JIRA.into()), home.path().join("none.env")),
        facts: Arc::new(UnknownDayFacts),
        clock: Arc::new(Pinned(utc("2026-12-02T15:50:00Z"))),
        debounce: None,
    });
    install_standup_service(handle.clone());
    rig::Rig::wait_until("the source to read today's report", || {
        handle.state().latest.is_some()
    })
    .await;

    // The work service is what Send to agent runs on: with it installed (and
    // the stand-up source above), the Welcome advertises the send feature.
    install_work_service(Arc::new(NullWorkService));

    // The attach snapshot of the operator's app (retention is asynchronous).
    let mut app = None;
    for _ in 0..200 {
        let conn = rig.unix(vec![Topic::Work], true).await;
        if conn.raw.iter().any(|r| r.contains("\"standup_state\"")) {
            app = Some(conn);
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let mut app = app.expect("the retained state was replayed to the app");
    assert!(
        app.features().iter().any(|f| f == "standup_reports_v1"),
        "the Welcome advertises the feature: {:?}",
        app.features()
    );
    assert!(
        app.features().iter().any(|f| f == "standup_send_v1"),
        "the Welcome advertises Send to agent for report items: {:?}",
        app.features()
    );
    let raw_state = app
        .raw
        .iter()
        .find(|r| r.contains("\"standup_state\""))
        .unwrap()
        .clone();
    let want_state = serde_json::to_string(&ServerMsg::StandupState {
        state: handle.state(),
    })
    .unwrap();
    assert_eq!(
        raw_state, want_state,
        "the wire text is the compact serde encoding"
    );

    // A day request is answered with the golden frame, byte for byte in JSON terms.
    app.send(&ClientMsg::StandupDayRequest {
        request_id: "req-1".into(),
        date: "2026-12-02".into(),
    })
    .await;
    app.next_matching("the day reply", |m| {
        matches!(m, ServerMsg::StandupDay { .. })
    })
    .await;
    let raw_day = app
        .raw
        .iter()
        .rev()
        .find(|r| r.contains("\"standup_day\""))
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(raw_day).unwrap(),
        golden_value("day-f13.json")
    );
    let unknown = {
        app.send(&ClientMsg::StandupDayRequest {
            request_id: "req-1".into(),
            date: "2026-12-09".into(),
        })
        .await;
        app.next_matching("the unknown reply", |m| {
            matches!(
                m,
                ServerMsg::StandupDay {
                    result: WorkResult::Err(_),
                    ..
                }
            )
        })
        .await;
        app.raw
            .iter()
            .rev()
            .find(|r| r.contains("\"standup_day\""))
            .unwrap()
            .clone()
    };
    assert_eq!(
        serde_json::from_str::<Value>(&unknown).unwrap(),
        golden_value("day-reply-unknown.json")
    );
    reset_work();
    reset_for_test();
}

/// The Welcome's features for a fresh operator-app connection, with the
/// stand-up source and the work service installed as asked.
async fn welcome_features(standup: bool, work: bool) -> Vec<String> {
    let _guard = SERVICE.lock().await;
    isolate_home();
    reset_for_test();
    reset_work();
    let rig = rig::Rig::new().await;
    let home = TempDir::new().unwrap();
    let dir = home.path().join(".claude").join("standup-reports");
    std::fs::create_dir_all(&dir).unwrap();
    if standup {
        let handle = spawn(StandupDeps {
            dir,
            broadcast_tx: rig.server.tx.clone(),
            republish_rx: Some(rig.server.subscribe_republish()),
            jira_site: JiraSite::new(Some(JIRA.into()), home.path().join("none.env")),
            facts: Arc::new(UnknownDayFacts),
            clock: Arc::new(Pinned(utc("2026-12-02T15:50:00Z"))),
            debounce: None,
        });
        install_standup_service(handle);
    }
    if work {
        install_work_service(Arc::new(NullWorkService));
    }
    let app = rig.unix(vec![Topic::Work], true).await;
    let features = app.features();
    reset_work();
    reset_for_test();
    features
}

#[tokio::test]
async fn send_to_agent_for_report_items_is_advertised_only_when_both_halves_are_installed() {
    let both = welcome_features(true, true).await;
    assert!(both.iter().any(|f| f == "standup_send_v1"), "{both:?}");
    assert!(both.iter().any(|f| f == "standup_reports_v1"), "{both:?}");

    let no_standup = welcome_features(false, true).await;
    assert!(
        !no_standup.iter().any(|f| f == "standup_send_v1"),
        "no stand-up source, so nothing to send: {no_standup:?}"
    );

    let no_work = welcome_features(true, false).await;
    assert!(
        !no_work.iter().any(|f| f == "standup_send_v1"),
        "no work service, so Send would fail: {no_work:?}"
    );
}
