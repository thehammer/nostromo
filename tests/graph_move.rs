//! `GraphClient::move_message`: the one Graph write Fred makes, moving a
//! message between Inbox and Archive. Everything runs against a fake Graph.

#[path = "support/fake_graph.rs"]
mod fake_graph;

use std::time::Duration;

use chrono::{TimeZone, Utc};
use fake_graph::{FakeGraph, FakeMail, Folder, MoveOutcome, Write};
use nostromo::data::graph_client::{
    GraphClient, GraphOptions, MoveDestination, MoveError, MovedMessage, ThrottleBackoff,
    WriteToken,
};
use percent_encoding::percent_decode_str;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

const READ_AT: &str = "read-access-token";
const WRITE_AT: &str = "write-access-token";
/// Needs percent-encoding in a path.
const ID: &str = "AAMk/one+two=";
const LIMIT: Duration = Duration::from_secs(5);
const SHORT_LIMIT: Duration = Duration::from_millis(300);

async fn fake_with_one_message() -> FakeGraph {
    let graph = FakeGraph::start().await;
    graph.seed(
        Folder::Inbox,
        FakeMail {
            id: ID.into(),
            subject: "Hello".into(),
            sender: "pat@example.invalid".into(),
            is_read: false,
            received: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap(),
        },
    );
    graph
}

async fn client_with(
    graph_base: String,
    login_base: String,
    request_timeout: Duration,
    dir: &TempDir,
) -> GraphClient {
    let cache = dir.path().join("graph-token.json");
    std::fs::write(
        &cache,
        json!({
            "access_token": READ_AT,
            "refresh_token": "read-rt",
            "expires_at": (Utc::now() + chrono::Duration::hours(1)).timestamp(),
        })
        .to_string(),
    )
    .unwrap();
    GraphClient::with_options(
        "test-client".into(),
        "common".into(),
        cache,
        GraphOptions {
            graph_base,
            login_base,
            use_m365_cli: false,
            min_device_poll: Duration::from_millis(50),
            request_timeout,
            ..GraphOptions::default()
        },
    )
    .await
    .expect("graph client builds")
}

async fn client_for(graph: &FakeGraph, dir: &TempDir) -> GraphClient {
    client_with(
        graph.uri(),
        graph.uri(),
        GraphOptions::default().request_timeout,
        dir,
    )
    .await
}

fn write_token() -> WriteToken {
    WriteToken::from_grant(WRITE_AT.to_owned(), "Mail.ReadWrite Mail.Read")
        .expect("a Mail.ReadWrite grant makes a write token")
}

async fn archive(client: &GraphClient, id: &str) -> Result<MovedMessage, MoveError> {
    client
        .move_message(&write_token(), id, MoveDestination::Archive, LIMIT)
        .await
}

/// Every request of any method the fake received.
async fn request_count(graph: &FakeGraph) -> usize {
    graph
        .server()
        .received_requests()
        .await
        .expect("request recording is on")
        .len()
}

/// The decoded id in a `/me/messages/{id}/move` path, which must be one segment.
fn id_in(write: &Write) -> String {
    let segment = write
        .path
        .strip_prefix("/me/messages/")
        .and_then(|p| p.strip_suffix("/move"))
        .unwrap_or_else(|| panic!("not a move path: {}", write.path));
    assert!(!segment.contains('/'), "id split the path: {}", write.path);
    percent_decode_str(segment)
        .decode_utf8()
        .unwrap()
        .into_owned()
}

/// A move answered with `reply`, and the proof that only one request was made.
async fn move_answered_with(reply: ResponseTemplate) -> Result<MovedMessage, MoveError> {
    let graph = fake_with_one_message().await;
    let dir = TempDir::new().unwrap();
    Mock::given(method("POST"))
        .respond_with(reply)
        .mount(graph.server())
        .await;
    let client = client_for(&graph, &dir).await;
    let result = archive(&client, "AAMkPlain").await;
    assert_eq!(request_count(&graph).await, 1, "exactly one request");
    result
}

/// A move against a scripted fake outcome, and the proof that only one request
/// was made.
async fn move_scripted(outcome: MoveOutcome) -> Result<MovedMessage, MoveError> {
    let graph = fake_with_one_message().await;
    let dir = TempDir::new().unwrap();
    graph.script_move(outcome.clone());
    let client = client_for(&graph, &dir).await;
    let result = archive(&client, ID).await;
    assert_eq!(
        request_count(&graph).await,
        1,
        "one request for {outcome:?}"
    );
    assert_eq!(graph.folder_of(ID), Folder::Inbox);
    result
}

fn graph_error(code: &str) -> Value {
    json!({ "error": { "code": code, "message": "secret-server-detail" } })
}

// ── The request and the success ──────────────────────────────────────────────

#[test]
fn destinations_are_the_well_known_folder_names() {
    assert_eq!(MoveDestination::Archive.well_known_name(), "archive");
    assert_eq!(MoveDestination::Inbox.well_known_name(), "inbox");
}

#[tokio::test]
async fn a_message_can_be_archived_and_moved_back_with_the_returned_id() {
    let graph = fake_with_one_message().await;
    let dir = TempDir::new().unwrap();
    let client = client_for(&graph, &dir).await;

    let archived = archive(&client, ID).await.expect("archive succeeds");
    assert_eq!(archived.id, graph.current_id(ID));
    assert_ne!(archived.id, ID);
    assert_eq!(graph.folder_of(ID), Folder::Archive);

    let restored = client
        .move_message(&write_token(), &archived.id, MoveDestination::Inbox, LIMIT)
        .await
        .expect("move back succeeds");
    assert_eq!(restored.id, graph.current_id(ID));
    assert_eq!(graph.folder_of(ID), Folder::Inbox);
    assert_eq!(graph.graph_writes().await.len(), 2);
}

#[tokio::test]
async fn a_move_is_one_post_with_the_write_token_the_destination_and_no_prefer_header() {
    let graph = fake_with_one_message().await;
    let dir = TempDir::new().unwrap();
    let client = client_for(&graph, &dir).await;

    archive(&client, ID).await.unwrap();
    let new_id = graph.current_id(ID);
    client
        .move_message(&write_token(), &new_id, MoveDestination::Inbox, LIMIT)
        .await
        .unwrap();

    let writes = graph.graph_writes().await;
    assert_eq!(request_count(&graph).await, 2, "nothing but the two moves");
    for (write, (id, destination)) in writes
        .iter()
        .zip([(ID, "archive"), (new_id.as_str(), "inbox")])
    {
        assert_eq!(write.method, "POST");
        assert_eq!(id_in(write), id);
        assert_eq!(
            serde_json::from_str::<Value>(&write.body).unwrap(),
            json!({ "destinationId": destination })
        );
        assert_eq!(
            write.authorization.as_deref(),
            Some(format!("Bearer {WRITE_AT}").as_str())
        );
        assert_eq!(write.prefer, None);
    }
}

#[tokio::test]
async fn ids_of_the_allowed_characters_and_lengths_are_sent() {
    let longest = "a".repeat(512);
    for id in ["a", "AZaz09+/=_-", longest.as_str()] {
        let graph = FakeGraph::start().await;
        let dir = TempDir::new().unwrap();
        let client = client_for(&graph, &dir).await;

        // The fake knows no such message: reaching it is what matters.
        assert_eq!(archive(&client, id).await, Err(MoveError::Gone), "{id}");

        let writes = graph.graph_writes().await;
        assert_eq!(writes.len(), 1, "{id}");
        assert_eq!(id_in(&writes[0]), id);
    }
}

#[tokio::test]
async fn an_id_with_any_other_shape_is_refused_and_nothing_is_sent() {
    let graph = fake_with_one_message().await;
    let dir = TempDir::new().unwrap();
    let client = client_for(&graph, &dir).await;
    let too_long = "a".repeat(513);

    for id in [
        "",
        too_long.as_str(),
        "label:id",
        "a,b",
        "..",
        "a.b",
        "a b",
        "a?x",
        "a#x",
        "a%2F",
        "a\\b",
        "a\n",
        "caf\u{e9}",
    ] {
        assert_eq!(
            archive(&client, id).await,
            Err(MoveError::InvalidId),
            "{id:?}"
        );
    }
    assert_eq!(request_count(&graph).await, 0);
}

#[tokio::test]
async fn any_success_status_with_an_id_succeeds() {
    for status in [200, 201, 202] {
        let reply = ResponseTemplate::new(status).set_body_json(json!({ "id": "new-id" }));
        assert_eq!(
            move_answered_with(reply).await,
            Ok(MovedMessage {
                id: "new-id".into()
            }),
            "{status}"
        );
    }
}

#[tokio::test]
async fn a_success_without_a_usable_id_is_an_unreadable_reply() {
    let replies = [
        ResponseTemplate::new(201).set_body_json(json!({})),
        ResponseTemplate::new(201).set_body_json(json!({ "id": "" })),
        ResponseTemplate::new(201).set_body_json(json!({ "id": 7 })),
        ResponseTemplate::new(201).set_body_json(json!({ "id": null })),
        ResponseTemplate::new(200).set_body_string("<html>not json</html>"),
        ResponseTemplate::new(204),
    ];
    for reply in replies {
        let shown = format!("{reply:?}");
        assert_eq!(
            move_answered_with(reply).await,
            Err(MoveError::UnreadableReply),
            "{shown}"
        );
    }
}

// ── Failures ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_401_is_token_rejected_and_is_not_refreshed_or_retried() {
    let graph = fake_with_one_message().await;
    let dir = TempDir::new().unwrap();
    graph.script_move(MoveOutcome::Unauthorized);
    let client = client_for(&graph, &dir).await;
    let cache = dir.path().join("graph-token.json");
    let cached_before = std::fs::read_to_string(&cache).unwrap();
    Mock::given(method("GET"))
        .and(path("/me/things"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "value": [] })))
        .mount(graph.server())
        .await;

    assert_eq!(archive(&client, ID).await, Err(MoveError::TokenRejected));
    assert_eq!(request_count(&graph).await, 1, "no refresh and no retry");
    assert_eq!(std::fs::read_to_string(&cache).unwrap(), cached_before);

    // The read sign-in still works with the token it had.
    client.get_json::<Value>("/me/things").await.unwrap();
    let requests = graph.server().received_requests().await.unwrap();
    assert_eq!(requests.len(), 2);
    let sent = requests[1].headers.get("authorization").unwrap();
    assert_eq!(sent.as_bytes(), format!("Bearer {READ_AT}").as_bytes());
}

#[tokio::test]
async fn a_403_is_forbidden() {
    assert_eq!(
        move_scripted(MoveOutcome::Forbidden).await,
        Err(MoveError::Forbidden)
    );
}

#[tokio::test]
async fn a_404_for_the_item_means_the_message_is_gone() {
    assert_eq!(
        move_scripted(MoveOutcome::NotFound("ErrorItemNotFound".into())).await,
        Err(MoveError::Gone)
    );
}

#[tokio::test]
async fn any_other_404_means_the_destination_is_missing() {
    let replies = [
        ResponseTemplate::new(404).set_body_json(graph_error("ErrorFolderNotFound")),
        ResponseTemplate::new(404).set_body_json(json!({})),
        ResponseTemplate::new(404).set_body_string("ErrorItemNotFound"),
        ResponseTemplate::new(404),
    ];
    for reply in replies {
        let shown = format!("{reply:?}");
        assert_eq!(
            move_answered_with(reply).await,
            Err(MoveError::DestinationMissing),
            "{shown}"
        );
    }
}

#[tokio::test]
async fn a_429_is_throttled_with_the_servers_wait_and_is_not_retried() {
    assert_eq!(
        move_scripted(MoveOutcome::Throttled(Some(7))).await,
        Err(MoveError::Throttled {
            retry_after: Some(Duration::from_secs(7))
        })
    );
    assert_eq!(
        move_scripted(MoveOutcome::Throttled(None)).await,
        Err(MoveError::Throttled { retry_after: None })
    );
}

#[tokio::test]
async fn a_503_with_retry_after_is_throttled() {
    let reply = ResponseTemplate::new(503).insert_header("Retry-After", "11");
    assert_eq!(
        move_answered_with(reply).await,
        Err(MoveError::Throttled {
            retry_after: Some(Duration::from_secs(11))
        })
    );
}

#[tokio::test]
async fn other_5xx_answers_are_server_errors() {
    for status in [500, 502, 503, 504] {
        assert_eq!(
            move_scripted(MoveOutcome::ServerError(status)).await,
            Err(MoveError::Server { status })
        );
    }
}

#[tokio::test]
async fn any_other_refusal_is_rejected_with_its_status() {
    for status in [400, 405, 409, 412, 423] {
        let reply = ResponseTemplate::new(status).set_body_json(graph_error("ErrorOther"));
        assert_eq!(
            move_answered_with(reply).await,
            Err(MoveError::Rejected { status })
        );
    }
}

// ── No usable answer ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_connection_that_was_never_made_cannot_have_applied_the_move() {
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };
    let graph = FakeGraph::start().await;
    let dir = TempDir::new().unwrap();
    let client = client_with(closed, graph.uri(), LIMIT, &dir).await;

    assert_eq!(
        archive(&client, ID).await,
        Err(MoveError::Unreachable {
            maybe_applied: false
        })
    );
    assert_eq!(request_count(&graph).await, 0, "no fallback elsewhere");
}

#[tokio::test]
async fn a_timeout_may_have_applied_the_move_and_is_not_retried() {
    for outcome in [
        MoveOutcome::Timeout,
        // The move happens, but the answer arrives too late.
        MoveOutcome::Delay(Duration::from_secs(60)),
    ] {
        let graph = fake_with_one_message().await;
        let dir = TempDir::new().unwrap();
        graph.script_move(outcome.clone());
        let client = client_for(&graph, &dir).await;

        let result = tokio::time::timeout(
            LIMIT,
            client.move_message(&write_token(), ID, MoveDestination::Archive, SHORT_LIMIT),
        )
        .await
        .expect("the limit passed to the move bounds it");

        assert_eq!(
            result,
            Err(MoveError::Unreachable {
                maybe_applied: true
            }),
            "{outcome:?}"
        );
        assert_eq!(request_count(&graph).await, 1, "{outcome:?}");
    }
}

#[tokio::test]
async fn the_limit_passed_to_the_move_replaces_the_clients_read_timeout() {
    let graph = fake_with_one_message().await;
    let dir = TempDir::new().unwrap();
    graph.script_move(MoveOutcome::Delay(Duration::from_millis(500)));
    let client = client_with(graph.uri(), graph.uri(), Duration::from_millis(100), &dir).await;

    archive(&client, ID)
        .await
        .expect("the answer is within the move's own limit");
}

#[tokio::test]
async fn a_connection_lost_after_sending_may_have_applied_the_move() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let connections = Arc::new(AtomicUsize::new(0));
    let seen = connections.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            seen.fetch_add(1, Ordering::SeqCst);
            // Take the whole request, then hang up without answering.
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !String::from_utf8_lossy(&request).contains("\"archive\"}") {
                match socket.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&chunk[..n]),
                }
            }
        }
    });
    let dir = TempDir::new().unwrap();
    let client = client_with(base.clone(), base, LIMIT, &dir).await;

    assert_eq!(
        archive(&client, ID).await,
        Err(MoveError::Unreachable {
            maybe_applied: true
        })
    );
    assert_eq!(connections.load(Ordering::SeqCst), 1, "not sent again");
    server.abort();
}

// ── Secrets stay out of anything printable ───────────────────────────────────

#[test]
fn a_write_token_needs_the_mail_read_write_scope() {
    assert!(WriteToken::from_grant(WRITE_AT.into(), "Mail.ReadWrite").is_some());
    assert!(WriteToken::from_grant(WRITE_AT.into(), "Mail.Read Calendars.Read").is_none());
    assert!(WriteToken::from_grant(WRITE_AT.into(), "").is_none());
}

#[test]
fn a_write_token_does_not_print_its_secret() {
    let shown = format!("{:?} {:#?}", write_token(), write_token());
    assert!(!shown.contains(WRITE_AT), "{shown}");
}

#[tokio::test]
async fn a_move_error_prints_no_token_url_id_or_server_text() {
    let mut errors = vec![
        MoveError::InvalidId,
        MoveError::Forbidden,
        MoveError::Gone,
        MoveError::DestinationMissing,
        MoveError::Throttled { retry_after: None },
        MoveError::Server { status: 500 },
        MoveError::TokenRejected,
        MoveError::Unreachable {
            maybe_applied: false,
        },
        MoveError::Unreachable {
            maybe_applied: true,
        },
        MoveError::Rejected { status: 400 },
        MoveError::UnreadableReply,
    ];
    let reply = ResponseTemplate::new(400).set_body_json(graph_error("ErrorOther"));
    errors.push(move_answered_with(reply).await.unwrap_err());

    for error in errors {
        let display = error.to_string();
        assert!(!display.is_empty(), "{error:?}");
        let shown = format!("{display} {error:?}");
        for secret in [
            WRITE_AT,
            READ_AT,
            "AAMk",
            "http",
            "127.0.0.1",
            "/me/messages",
            "secret-server-detail",
            "ErrorOther",
        ] {
            assert!(!shown.contains(secret), "{shown} contains {secret}");
        }
    }
}

// ── Throttling stays with the caller ─────────────────────────────────────────

#[test]
fn a_throttled_move_waits_as_long_as_the_server_asked() {
    let mut backoff = ThrottleBackoff::with_base(Duration::from_secs(2));
    let error = MoveError::Throttled {
        retry_after: Some(Duration::from_secs(90)),
    };
    assert_eq!(
        error.backoff_wait(&mut backoff),
        Some(Duration::from_secs(90))
    );
}

#[test]
fn a_throttled_move_without_a_server_wait_backs_off_exponentially() {
    let base = Duration::from_millis(100);
    let mut backoff = ThrottleBackoff::with_base(base);
    let error = MoveError::Throttled { retry_after: None };

    for step in [base, base * 2, base * 4] {
        let wait = error.backoff_wait(&mut backoff).expect("throttled");
        // Up to 25% jitter.
        assert!((step..=step.mul_f64(1.25)).contains(&wait), "{wait:?}");
    }
}

#[test]
fn only_a_throttle_waits_and_other_failures_leave_the_backoff_alone() {
    let base = Duration::from_millis(100);
    let mut backoff = ThrottleBackoff::with_base(base);
    for error in [
        MoveError::InvalidId,
        MoveError::Forbidden,
        MoveError::Gone,
        MoveError::DestinationMissing,
        MoveError::Server { status: 503 },
        MoveError::TokenRejected,
        MoveError::Unreachable {
            maybe_applied: false,
        },
        MoveError::Unreachable {
            maybe_applied: true,
        },
        MoveError::Rejected { status: 400 },
        MoveError::UnreadableReply,
    ] {
        assert_eq!(error.backoff_wait(&mut backoff), None, "{error:?}");
    }

    let first = MoveError::Throttled { retry_after: None }
        .backoff_wait(&mut backoff)
        .expect("throttled");
    assert!((base..=base.mul_f64(1.25)).contains(&first), "{first:?}");
}

#[tokio::test]
async fn a_throttled_move_does_not_touch_the_fetchers_backoff_or_progress() {
    let graph = fake_with_one_message().await;
    let dir = TempDir::new().unwrap();
    graph.script_move(MoveOutcome::Throttled(Some(600)));
    Mock::given(method("GET"))
        .and(path("/me/things"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "value": [] })))
        .mount(graph.server())
        .await;
    let client = client_for(&graph, &dir).await;
    let base = Duration::from_millis(100);
    let mut fetcher_backoff = ThrottleBackoff::with_base(base);
    let progress_before = client.progress().load(Ordering::SeqCst);

    let error = archive(&client, ID).await.unwrap_err();

    assert_eq!(client.progress().load(Ordering::SeqCst), progress_before);
    // Reads carry on at once.
    tokio::time::timeout(LIMIT, client.get_json::<Value>("/me/things"))
        .await
        .expect("a throttled move does not delay reads")
        .expect("the read succeeds");
    // The fetcher's own backoff is still at its first step.
    let first = MoveError::Throttled { retry_after: None }
        .backoff_wait(&mut fetcher_backoff)
        .expect("throttled");
    assert!((base..=base.mul_f64(1.25)).contains(&first), "{first:?}");
    assert!(matches!(error, MoveError::Throttled { .. }));
}
