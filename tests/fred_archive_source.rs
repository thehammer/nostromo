//! The mailbox source publishes its snapshots through the archive overlay.
//!
//! Fake Graph (wiremock) and a fake token cache; every test injects its own
//! `ArchiveOverlay`, never the shared one. No paused tokio time: the tests
//! assert tight lower bounds and generous upper bounds on request gaps.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use nostromo::config::Config;
use nostromo::data::fred_archive_overlay::ArchiveOverlay;
use nostromo::data::fred_mailbox::{MailboxItem, MailboxSnapshot};
use nostromo::data::fred_mailbox_native::{FredMailboxNativeSource, FredTiming};
use nostromo::data::graph_client::{GraphClient, GraphOptions};
use nostromo::data::work::model::SourceState;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::watch;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

/// Anything that happens "promptly", without waiting for a poll.
const PROMPT: Duration = Duration::from_secs(2);
const WAIT: Duration = Duration::from_secs(10);
const AN_HOUR: Duration = Duration::from_secs(3600);

const DELTA: &str = "/me/mailFolders/inbox/messages/delta";
const FOLDER: &str = "/me/mailFolders/inbox";

// ── Fake Graph ──────────────────────────────────────────────────────────────

struct Graph {
    /// The delta answers with this whole listing every time.
    messages: Vec<Value>,
    unread: u64,
    /// `(status, Retry-After seconds)` the delta answers with instead.
    delta_failure: Option<(u16, Option<u64>)>,
    /// Every Graph request served: when, which path, which status.
    hits: Vec<(Instant, &'static str, u16)>,
}

struct Env {
    _server: MockServer,
    _dir: TempDir,
    graph: Arc<Mutex<Graph>>,
    config: Config,
    overlay: ArchiveOverlay,
    rx: watch::Receiver<Option<MailboxSnapshot>>,
}

fn mail(id: &str, received: &str) -> Value {
    json!({
        "id": id,
        "subject": format!("Subject {id}"),
        "isRead": false,
        "receivedDateTime": received,
        "webLink": format!("https://outlook.office.com/mail/{id}"),
        "from": { "emailAddress": { "name": "Alice Smith", "address": "alice@x.com" } },
    })
}

/// Start a source (poll every `poll`, unread count trusted for an hour) and
/// wait for its first good snapshot: m1 and m2, 42 unread.
async fn start(poll: Duration) -> Env {
    let server = MockServer::start().await;
    let graph = Arc::new(Mutex::new(Graph {
        messages: vec![
            mail("m1", "2026-10-12T15:00:00Z"),
            mail("m2", "2026-10-12T14:00:00Z"),
        ],
        unread: 42,
        delta_failure: None,
        hits: Vec::new(),
    }));

    let state = graph.clone();
    let base = server.uri();
    Mock::given(method("GET"))
        .and(path(DELTA))
        .respond_with(move |_: &Request| {
            let mut g = state.lock().unwrap();
            let (status, response) = match g.delta_failure {
                Some((status, retry_after)) => {
                    let mut t = ResponseTemplate::new(status)
                        .set_body_json(json!({ "error": { "code": "Nope", "message": "no" } }));
                    if let Some(secs) = retry_after {
                        t = t.insert_header("Retry-After", secs.to_string().as_str());
                    }
                    (status, t)
                }
                None => (
                    200,
                    ResponseTemplate::new(200).set_body_json(json!({
                        "value": g.messages,
                        "@odata.deltaLink": format!("{base}{DELTA}?$deltatoken=d"),
                    })),
                ),
            };
            g.hits.push((Instant::now(), DELTA, status));
            response
        })
        .mount(&server)
        .await;

    let state = graph.clone();
    Mock::given(method("GET"))
        .and(path(FOLDER))
        .respond_with(move |_: &Request| {
            let mut g = state.lock().unwrap();
            g.hits.push((Instant::now(), FOLDER, 200));
            ResponseTemplate::new(200).set_body_json(json!({ "unreadItemCount": g.unread }))
        })
        .mount(&server)
        .await;

    let dir = TempDir::new().unwrap();
    let token_cache = dir.path().join("graph-token.json");
    let fred_dir = dir.path().join("fred");
    std::fs::create_dir_all(&fred_dir).unwrap();
    std::fs::write(
        &token_cache,
        json!({
            "access_token": "fake-at",
            "refresh_token": "fake-rt",
            "expires_at": Utc::now().timestamp() + 3600,
        })
        .to_string(),
    )
    .unwrap();
    let config = Config {
        graph_client_id: Some("test-client".into()),
        graph_token_cache: Some(token_cache.clone()),
        fred_state: Some(fred_dir),
        ..Default::default()
    };
    let client = GraphClient::with_options(
        "test-client".into(),
        "common".into(),
        token_cache,
        GraphOptions {
            graph_base: server.uri(),
            login_base: server.uri(),
            use_m365_cli: false,
            ..GraphOptions::default()
        },
    )
    .await
    .expect("graph client builds");

    let overlay = ArchiveOverlay::new();
    let timing = FredTiming {
        mailbox_poll: poll,
        unread_count_ttl: AN_HOUR,
        ..FredTiming::default()
    };
    let rx = FredMailboxNativeSource::spawn_with_overlay(
        client,
        config.clone(),
        timing,
        overlay.clone(),
    );
    let mut env = Env {
        _server: server,
        _dir: dir,
        graph,
        config,
        overlay,
        rx,
    };
    env.wait_for("the first snapshot", WAIT, |s| shows(s, &["m1", "m2"], 42))
        .await;
    env
}

impl Env {
    async fn wait_for(
        &mut self,
        what: &str,
        limit: Duration,
        pred: impl Fn(&MailboxSnapshot) -> bool,
    ) -> MailboxSnapshot {
        let found =
            tokio::time::timeout(limit, self.rx.wait_for(|s| s.as_ref().is_some_and(&pred)))
                .await
                .map(|r| r.expect("source stopped publishing").clone());
        match found {
            Ok(s) => s.unwrap(),
            Err(_) => panic!(
                "timed out waiting for {what}; last snapshot: {:?}",
                *self.rx.borrow()
            ),
        }
    }

    fn now_shown(&self) -> MailboxSnapshot {
        self.rx.borrow().clone().expect("a snapshot")
    }

    /// The published row, as the archive request would hand it to the overlay.
    fn row(&self, id: &str) -> MailboxItem {
        self.now_shown()
            .items
            .into_iter()
            .find(|i| i.id == id)
            .unwrap_or_else(|| panic!("no row {id}"))
    }

    fn raw_ids(&self) -> Vec<String> {
        self.overlay.raw_items().into_iter().map(|i| i.id).collect()
    }

    fn count(&self, path: &str) -> usize {
        let g = self.graph.lock().unwrap();
        g.hits.iter().filter(|h| h.1 == path).count()
    }

    async fn wait_for_requests(&self, path: &str, at_least: usize, limit: Duration) {
        let deadline = Instant::now() + limit;
        while self.count(path) < at_least {
            assert!(
                Instant::now() < deadline,
                "expected {at_least} requests of {path}, saw {}",
                self.count(path)
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn touch_dirty(&self) {
        std::fs::write(self.config.fred_state_dir().join("mailbox.dirty"), "").unwrap();
    }
}

fn ids(s: &MailboxSnapshot) -> Vec<&str> {
    s.items.iter().map(|i| i.id.as_str()).collect()
}

fn shows(s: &MailboxSnapshot, rows: &[&str], unread: usize) -> bool {
    ids(s) == rows && s.unread_count == unread
}

// ── Overlaid publishing ─────────────────────────────────────────────────────

#[tokio::test]
async fn an_archive_leaves_the_published_snapshot_without_waiting_for_a_poll() {
    let mut e = start(AN_HOUR).await;

    assert!(e.overlay.begin(e.row("m1"), Instant::now()));
    e.wait_for("m1 to be hidden", PROMPT, |s| shows(s, &["m2"], 41))
        .await;
    assert!(
        e.raw_ids().contains(&"m1".to_owned()),
        "the raw snapshot keeps the hidden row"
    );

    assert!(e.overlay.archive_failed("m1"));
    e.wait_for("m1 to come back", PROMPT, |s| shows(s, &["m1", "m2"], 42))
        .await;
}

#[tokio::test]
async fn an_archived_row_stays_hidden_while_later_polls_still_list_it() {
    let mut e = start(Duration::from_millis(100)).await;

    assert!(e.overlay.begin(e.row("m1"), Instant::now()));
    e.wait_for("m1 to be hidden", PROMPT, |s| shows(s, &["m2"], 41))
        .await;

    let later = e.count(DELTA) + 5;
    let deadline = Instant::now() + WAIT;
    while e.count(DELTA) < later {
        assert!(Instant::now() < deadline, "the source stopped polling");
        let s = e.now_shown();
        assert!(shows(&s, &["m2"], 41), "the archived row came back: {s:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(e.raw_ids().contains(&"m1".to_owned()));
}

#[tokio::test]
async fn dirty_file_re_reads_stay_overlaid_and_a_failed_read_loses_no_data() {
    let mut e = start(AN_HOUR).await;
    assert!(e.overlay.begin(e.row("m1"), Instant::now()));
    e.wait_for("m1 to be hidden", PROMPT, |s| shows(s, &["m2"], 41))
        .await;

    // A good re-read, recognisable by a new message.
    e.graph
        .lock()
        .unwrap()
        .messages
        .push(mail("m3", "2026-10-12T13:00:00Z"));
    e.touch_dirty();
    let s = e
        .wait_for("the re-read", WAIT, |s| ids(s).contains(&"m3"))
        .await;
    assert_eq!(ids(&s), ["m2", "m3"], "the re-read must still be overlaid");
    assert_eq!(s.unread_count, 41);

    // A failed re-read keeps the previous raw data, not the overlaid view.
    e.graph.lock().unwrap().delta_failure = Some((403, None));
    e.touch_dirty();
    let s = e
        .wait_for("the stale snapshot", WAIT, |s| {
            s.state == SourceState::Stale
        })
        .await;
    assert_eq!(ids(&s), ["m2", "m3"]);
    assert_eq!(s.unread_count, 41);
    assert!(e.raw_ids().contains(&"m1".to_owned()));

    assert!(e.overlay.archive_failed("m1"));
    let s = e
        .wait_for("m1 to come back", PROMPT, |s| {
            shows(s, &["m1", "m2", "m3"], 42)
        })
        .await;
    assert_eq!(s.state, SourceState::Stale);
}

// ── Unread re-read after a confirmation ─────────────────────────────────────

#[tokio::test]
async fn confirming_an_archive_or_an_undo_re_reads_the_unread_count_at_once() {
    let e = start(AN_HOUR).await;

    assert!(e.overlay.begin(e.row("m1"), Instant::now()));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = e.count(FOLDER);
    assert!(e.overlay.archived("m1", "arch-m1", Instant::now()));
    e.wait_for_requests(FOLDER, before + 1, PROMPT).await;

    assert!(e.overlay.move_back("m1", Instant::now()));
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = e.count(FOLDER);
    assert!(e.overlay.restored("m1", "m1-back", Instant::now()));
    e.wait_for_requests(FOLDER, before + 1, PROMPT).await;
}

#[tokio::test]
async fn after_a_confirmation_the_published_count_settles_on_graphs_count() {
    let mut e = start(Duration::from_millis(200)).await;

    assert!(e.overlay.begin(e.row("m1"), Instant::now()));
    e.graph.lock().unwrap().unread = 30;
    assert!(e.overlay.archived("m1", "arch-m1", Instant::now()));
    e.wait_for("Graph's count after the archive", WAIT, |s| {
        s.unread_count == 30
    })
    .await;

    assert!(e.overlay.move_back("m1", Instant::now()));
    e.graph.lock().unwrap().unread = 33;
    assert!(e.overlay.restored("m1", "m1-back", Instant::now()));
    e.wait_for("Graph's count after the undo", WAIT, |s| {
        s.unread_count == 33
    })
    .await;
}

// ── Throttling ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn confirming_an_archive_does_not_shorten_a_throttling_wait() {
    let mut e = start(Duration::from_millis(200)).await;
    let row = e.row("m1");

    e.graph.lock().unwrap().delta_failure = Some((429, Some(3)));
    e.wait_for("the throttled snapshot", WAIT, |s| {
        s.state == SourceState::RateLimited
    })
    .await;
    e.graph.lock().unwrap().delta_failure = None;

    assert!(e.overlay.begin(row, Instant::now()));
    assert!(e.overlay.archived("m1", "arch-m1", Instant::now()));
    // The overlay still applies while the source is waiting.
    e.wait_for("m1 to be hidden", PROMPT, |s| ids(s) == ["m2"])
        .await;

    let folder_before = e.count(FOLDER);
    e.wait_for_requests(FOLDER, folder_before + 1, WAIT).await;

    let g = e.graph.lock().unwrap();
    let throttled = g.hits.iter().position(|h| h.2 == 429).expect("a 429");
    let next = g.hits.get(throttled + 1).expect("a request after the 429");
    let gap = next.0 - g.hits[throttled].0;
    assert!(
        gap >= Duration::from_secs(3),
        "a request to {} was sent {gap:?} into a 3 s Retry-After",
        next.1
    );
}
