//! The shared fake Graph (tests/support/fake_graph.rs), driven with plain
//! reqwest.

#[path = "support/fake_graph.rs"]
mod fake_graph;

use std::time::Duration;

use chrono::{TimeZone, Utc};
use fake_graph::{FakeGraph, FakeMail, Folder, MoveOutcome};
use reqwest::{Response, StatusCode};
use serde_json::{json, Value};
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};

/// Needs percent-encoding in a path.
const ID: &str = "AAMk/one+two=";
const ENCODED: &str = "AAMk%2Fone%2Btwo%3D";
const LIMIT: Duration = Duration::from_millis(300);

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

async fn move_to(graph: &FakeGraph, id: &str, destination: &str) -> reqwest::Result<Response> {
    let id = id
        .replace('/', "%2F")
        .replace('+', "%2B")
        .replace('=', "%3D");
    reqwest::Client::new()
        .post(format!("{}/me/messages/{id}/move", graph.uri()))
        .bearer_auth("tok")
        .header("Prefer", "IdType=\"ImmutableId\"")
        .timeout(LIMIT)
        .json(&json!({ "destinationId": destination }))
        .send()
        .await
}

async fn error_code(resp: Response) -> String {
    let body: Value = resp.json().await.unwrap();
    body["error"]["code"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn archive_then_move_back_with_the_returned_id() {
    let graph = fake_with_one_message().await;

    let resp = move_to(&graph, ID, "archive").await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let moved: Value = resp.json().await.unwrap();
    let new_id = moved["id"].as_str().unwrap().to_owned();
    assert_ne!(new_id, ID);
    assert_eq!(moved["isRead"], false);
    assert_eq!(moved["receivedDateTime"], "2026-01-02T03:04:05Z");
    assert_eq!(graph.folder_of(ID), Folder::Archive);
    assert_eq!(graph.current_id(ID), new_id);

    let gone = move_to(&graph, ID, "inbox").await.unwrap();
    assert_eq!(gone.status(), StatusCode::NOT_FOUND);
    assert_eq!(error_code(gone).await, "ErrorItemNotFound");

    let back = move_to(&graph, &new_id, "inbox").await.unwrap();
    assert_eq!(back.status(), StatusCode::CREATED);
    assert_eq!(graph.folder_of(ID), Folder::Inbox);
    assert_ne!(graph.current_id(ID), new_id);
}

#[tokio::test]
async fn scripted_failures_are_used_in_order_and_leave_the_message() {
    let graph = fake_with_one_message().await;
    let cases = [
        (MoveOutcome::Unauthorized, 401, "InvalidAuthenticationToken"),
        (MoveOutcome::Forbidden, 403, "ErrorAccessDenied"),
        (
            MoveOutcome::NotFound("ErrorOther".into()),
            404,
            "ErrorOther",
        ),
        (MoveOutcome::Throttled(Some(7)), 429, "TooManyRequests"),
        (MoveOutcome::Throttled(None), 429, "TooManyRequests"),
        (MoveOutcome::ServerError(503), 503, "InternalServerError"),
    ];
    for (outcome, _, _) in &cases {
        graph.script_move(outcome.clone());
    }

    for (outcome, status, code) in cases {
        let resp = move_to(&graph, ID, "archive").await.unwrap();
        assert_eq!(resp.status().as_u16(), status, "{outcome:?}");
        let retry_after = resp
            .headers()
            .get("retry-after")
            .map(|v| v.to_str().unwrap().to_owned());
        let expected = matches!(outcome, MoveOutcome::Throttled(Some(_))).then(|| "7".to_owned());
        assert_eq!(retry_after, expected, "{outcome:?}");
        assert_eq!(error_code(resp).await, code);
        assert_eq!(graph.folder_of(ID), Folder::Inbox);
        assert_eq!(graph.current_id(ID), ID);
    }

    let resp = move_to(&graph, ID, "archive").await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
}

#[tokio::test]
async fn delays_and_timeouts() {
    let graph = fake_with_one_message().await;

    graph.script_move(MoveOutcome::Timeout);
    assert!(move_to(&graph, ID, "archive")
        .await
        .unwrap_err()
        .is_timeout());
    assert_eq!(graph.folder_of(ID), Folder::Inbox);

    graph.script_move(MoveOutcome::Delay(Duration::from_millis(20)));
    let resp = move_to(&graph, ID, "archive").await.unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);

    // The hidden success: the client gives up, but the move happened.
    graph.script_move(MoveOutcome::Delay(Duration::from_secs(60)));
    let id = graph.current_id(ID);
    assert!(move_to(&graph, &id, "inbox")
        .await
        .unwrap_err()
        .is_timeout());
    assert_eq!(graph.folder_of(ID), Folder::Inbox);
    assert_ne!(graph.current_id(ID), id);
}

#[tokio::test]
async fn every_write_is_recorded_and_unsupported_ones_change_nothing() {
    let graph = fake_with_one_message().await;
    graph.script_move(MoveOutcome::Forbidden);
    let http = reqwest::Client::new();
    let message = format!("{}/me/messages/{ENCODED}", graph.uri());

    for request in [
        http.delete(&message),
        http.patch(&message).json(&json!({"isRead": true})),
        http.post(format!("{}/me/sendMail", graph.uri())),
    ] {
        assert_eq!(
            request.send().await.unwrap().status(),
            StatusCode::METHOD_NOT_ALLOWED
        );
    }
    let elsewhere = move_to(&graph, ID, "deleteditems").await.unwrap();
    assert_eq!(elsewhere.status(), StatusCode::BAD_REQUEST);
    assert_eq!(graph.folder_of(ID), Folder::Inbox);
    assert_eq!(graph.current_id(ID), ID);

    // None of the refusals used up the scripted outcome.
    let resp = move_to(&graph, ID, "archive").await.unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let writes = graph.graph_writes().await;
    let sent: Vec<_> = writes
        .iter()
        .map(|w| (w.method.as_str(), w.path.as_str()))
        .collect();
    let message_path = format!("/me/messages/{ENCODED}");
    let move_path = format!("{message_path}/move");
    assert_eq!(
        sent,
        [
            ("DELETE", message_path.as_str()),
            ("PATCH", message_path.as_str()),
            ("POST", "/me/sendMail"),
            ("POST", move_path.as_str()),
            ("POST", move_path.as_str()),
        ]
    );
    let last = writes.last().unwrap();
    assert_eq!(last.body, r#"{"destinationId":"archive"}"#);
    assert_eq!(last.authorization.as_deref(), Some("Bearer tok"));
    assert_eq!(last.prefer.as_deref(), Some("IdType=\"ImmutableId\""));
}

#[tokio::test]
async fn a_tests_own_mocks_answer_and_oauth_is_not_a_graph_write() {
    let graph = FakeGraph::start().await;
    Mock::given(method("GET"))
        .and(path("/me/messages"))
        .respond_with(ResponseTemplate::new(200))
        .mount(graph.server())
        .await;
    Mock::given(method("POST"))
        .and(path("/common/oauth2/v2.0/token"))
        .respond_with(ResponseTemplate::new(200))
        .mount(graph.server())
        .await;
    let http = reqwest::Client::new();

    let read = http.get(format!("{}/me/messages", graph.uri()));
    assert_eq!(read.send().await.unwrap().status(), StatusCode::OK);
    for endpoint in ["token", "devicecode"] {
        http.post(format!("{}/common/oauth2/v2.0/{endpoint}", graph.uri()))
            .send()
            .await
            .unwrap();
    }

    let writes = graph.writes().await;
    assert_eq!(writes.len(), 2);
    assert!(writes.iter().all(|w| w.is_oauth()));
    assert!(graph.graph_writes().await.is_empty());
}
