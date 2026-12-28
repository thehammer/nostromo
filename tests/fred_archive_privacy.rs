//! AC38, second half: no archive log output carries mail content.
//!
//! Every message's subject, sender name, sender address and body preview, and
//! the text of Graph's error body, hold a unique marker. The installed archive
//! service then runs a successful archive, a successful undo, a refused undo
//! and a failed archive. All log output of the process is captured at TRACE
//! (tracing, plus the `log` crate through its bridge) and, with the activity
//! log, must hold no marker.
//!
//! The capture is process-wide, so this binary holds this one test.

#[path = "support/fake_graph.rs"]
mod fake_graph;
#[path = "support/fred_archive_world.rs"]
mod fred_archive_world;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use chrono::{SecondsFormat, Utc};
use fake_graph::{FakeGraph, FakeMail, Folder};
use fred_archive_world::{App, FredArchiveWorld};
use nostromo::ipc::fred_archive_verbs::FredArchiveReason;
use nostromo::ipc::protocol::ServerMsg;
use nostromo::model::activity::ACTIVITY_PATH_ENV;
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, Request, ResponseTemplate};

const SUBJECT: &str = "MARK-SUBJECT-9c2e";
const SENDER: &str = "MARK-SENDER-9c2e";
const ADDRESS: &str = "MARK-ADDRESS-9c2e";
const PREVIEW: &str = "MARK-PREVIEW-9c2e";
const MARKERS: [&str; 4] = [SUBJECT, SENDER, ADDRESS, PREVIEW];

// Message ids hold no marker: ids may be logged.
const A: &str = "AAMk-a-11=";
const B: &str = "AAMk-b-22=";
const C: &str = "AAMk-c-33=";

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

/// Install the process-wide subscriber (TRACE, everything). `try_init` also
/// installs the `log` -> `tracing` bridge.
fn capture_all_logs() -> LogBuf {
    let buf = LogBuf::default();
    tracing_subscriber::fmt()
        .with_writer(buf.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .try_init()
        .expect("this binary installs the only global subscriber");
    buf
}

/// The lines of `text` that carry a marker, cut short.
fn leaks_in(source: &str, text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| MARKERS.iter().any(|m| line.contains(m)))
        .map(|line| {
            let line: String = line.chars().take(400).collect();
            format!("[{source}] {line}")
        })
        .collect()
}

fn marked_sender() -> Value {
    json!({"emailAddress": {
        "name": format!("{SENDER} Smith"),
        "address": format!("{ADDRESS}@example.com"),
    }})
}

/// The Inbox listing with marked mail, mounted ahead of the world's own.
async fn mount_marked_listing(fake: &FakeGraph) {
    const DELTA: &str = "/me/mailFolders/inbox/messages/delta";
    let inbox = fake.inbox_reader();
    let listed = Mutex::new(BTreeSet::<String>::new());
    let delta_link = format!("{}{DELTA}?$deltatoken=d", fake.uri());
    Mock::given(method("GET"))
        .and(path(DELTA))
        .respond_with(move |_: &Request| {
            let mail = inbox();
            let now: BTreeSet<String> = mail.iter().map(|m| m.id.clone()).collect();
            let mut value: Vec<Value> = mail
                .iter()
                .map(|m| {
                    json!({
                        "id": m.id,
                        "subject": m.subject,
                        "isRead": m.is_read,
                        "receivedDateTime": m.received.to_rfc3339_opts(SecondsFormat::Secs, true),
                        "from": marked_sender(),
                        "bodyPreview": format!("{PREVIEW} please wire the money"),
                    })
                })
                .collect();
            let mut listed = listed.lock().unwrap();
            value.extend(
                listed
                    .difference(&now)
                    .map(|id| json!({"id": id, "@removed": {"reason": "deleted"}})),
            );
            listed.extend(now);
            ResponseTemplate::new(200)
                .set_body_json(json!({"value": value, "@odata.deltaLink": delta_link}))
        })
        .with_priority(1)
        .mount(fake.server())
        .await;
}

/// C's move fails with a 500 full of mail content, and reading it back says it
/// is still there.
async fn mount_failing_move_of_c(fake: &FakeGraph) {
    let message = format!("/me/messages/{}", C.replace('=', "%3D"));
    let error = format!("{SUBJECT} {SENDER} {ADDRESS} {PREVIEW}");
    Mock::given(method("POST"))
        .and(path(format!("{message}/move")))
        .respond_with(ResponseTemplate::new(500).set_body_json(json!({"error": {
            "code": "InternalServerError",
            "message": error,
        }})))
        .with_priority(1)
        .mount(fake.server())
        .await;
    Mock::given(method("GET"))
        .and(path(message))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": C,
            "subject": format!("{SUBJECT} quarterly numbers"),
            "from": marked_sender(),
            "bodyPreview": PREVIEW,
        })))
        .with_priority(1)
        .mount(fake.server())
        .await;
}

/// Wait for the result of `request`; it may already have been taken in.
async fn result_of(app: &mut App, request: &str) -> (bool, Option<FredArchiveReason>) {
    let is_it = |m: &ServerMsg| matches!(m, ServerMsg::FredArchiveResult { request_id, .. } if request_id == request);
    let msg = match app.log.iter().find(|m| is_it(m)) {
        Some(msg) => msg.clone(),
        None => app.wait_for(request, is_it).await,
    };
    match msg {
        ServerMsg::FredArchiveResult { ok, reason, .. } => (ok, reason),
        other => panic!("not a result: {other:?}"),
    }
}

#[tokio::test]
async fn no_archive_log_output_carries_mail_content_at_any_level() {
    let log = capture_all_logs();

    let fake = FakeGraph::start().await;
    for (id, age_mins) in [(A, 5), (B, 10), (C, 20)] {
        fake.seed(
            Folder::Inbox,
            FakeMail {
                id: id.into(),
                subject: format!("{SUBJECT} quarterly numbers"),
                sender: format!("{ADDRESS}@example.com"),
                is_read: false,
                received: Utc::now() - chrono::Duration::minutes(age_mins),
            },
        );
    }
    fake.set_move_sender(&format!("{SENDER} Smith"), PREVIEW);
    mount_marked_listing(&fake).await;
    mount_failing_move_of_c(&fake).await;

    let world = FredArchiveWorld::build(fake, 0).await;
    // The world's temporary log, never the real one.
    let activity = std::env::var(ACTIVITY_PATH_ENV).expect("the world sets the activity log");
    let mut app = world.connect_app().await;
    let listed = app
        .wait_state("the three messages", |_, m| m.items.len() == 3)
        .await;
    let listed = serde_json::to_string(&listed).unwrap();
    for marker in [SUBJECT, SENDER] {
        assert!(listed.contains(marker), "{marker} never reached the daemon");
    }

    app.archive("archive-a", A).await;
    assert_eq!(result_of(&mut app, "archive-a").await, (true, None));
    app.undo("undo-a", A).await;
    assert_eq!(result_of(&mut app, "undo-a").await, (true, None));

    // Past the undo window, still inside the commit window.
    let committed = Utc::now().timestamp_millis() - 6_000;
    app.archive_at("archive-b", B, committed).await;
    assert_eq!(result_of(&mut app, "archive-b").await, (true, None));
    app.undo("undo-b", B).await;
    assert_eq!(
        result_of(&mut app, "undo-b").await,
        (false, Some(FredArchiveReason::UndoNotAllowed))
    );

    app.archive("archive-c", C).await;
    assert_eq!(
        result_of(&mut app, "archive-c").await,
        (false, Some(FredArchiveReason::ServerError))
    );

    // The failing answers really were in front of the service.
    let requests = world.fake.server().received_requests().await.unwrap();
    let c = format!("/me/messages/{}", C.replace('=', "%3D"));
    let asked = |verb: &str, at: &str| {
        requests
            .iter()
            .any(|r| r.method == verb && r.url.path() == at)
    };
    assert!(asked("POST", &format!("{c}/move")), "C was never moved");
    assert!(asked("GET", &c), "C was never read back");

    let activity = std::fs::read_to_string(activity).expect("the activity log");
    let audited: Vec<(String, String)> = activity
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("a JSON activity line"))
        .filter(|l| l["kind"] == "fred_archive")
        .map(|l| {
            let text = |key: &str| l[key].as_str().unwrap().to_owned();
            (text("action"), text("outcome"))
        })
        .collect();
    let expected = [
        ("archive", "ok"),
        ("undo", "ok"),
        ("archive", "ok"),
        ("refused", "undo_window_closed"),
        ("archive", "server"),
    ]
    .map(|(a, o)| (a.to_owned(), o.to_owned()));
    assert_eq!(audited, expected);

    let captured = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    // The capture saw the service's own lines and a `log`-crate one.
    for expected in [
        "nostromo::data::fred_archive",
        "archive move failed",
        "wiremock",
    ] {
        assert!(
            captured.contains(expected),
            "the capture never saw {expected:?}"
        );
    }

    let mut leaks = leaks_in("tracing", &captured);
    leaks.extend(leaks_in("activity log", &activity));
    assert!(
        leaks.is_empty(),
        "mail content reached log output ({} lines):\n{}",
        leaks.len(),
        leaks.join("\n")
    );
}
