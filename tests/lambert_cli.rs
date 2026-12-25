//! `nostromo lambert list`: the scriptable board (NS5).
//!
//! Drives `lambert_host::cli::list` against a tiny fake daemon on a temp Unix
//! socket, plus one test of the real binary.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nostromo::lambert_host::cli::{list, ListArgs, EXIT_UNAVAILABLE, TIMEOUT};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

// ── fake daemon ───────────────────────────────────────────────────────────────

#[derive(Clone)]
enum Reply {
    /// A tool result whose text content is this string.
    Text(String),
    /// A raw JSON-RPC reply frame.
    Raw(Value),
    /// Accept, read, never answer.
    Silent,
}

struct Fake {
    _dir: TempDir,
    socket: PathBuf,
    hello: Arc<Mutex<Option<Value>>>,
    call: Arc<Mutex<Option<Value>>>,
}

impl Fake {
    fn arguments(&self) -> Value {
        self.call
            .lock()
            .unwrap()
            .clone()
            .expect("a tools/call was sent")["params"]["arguments"]
            .clone()
    }
}

async fn fake(reply: Reply) -> Fake {
    let dir = TempDir::new().unwrap();
    let socket = dir.path().join("mcp.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    let hello = Arc::new(Mutex::new(None));
    let call = Arc::new(Mutex::new(None));
    let (h, c) = (hello.clone(), call.clone());
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (h, c, reply) = (h.clone(), c.clone(), reply.clone());
            tokio::spawn(async move {
                let (read, mut write) = tokio::io::split(stream);
                let mut reader = BufReader::new(read);
                let mut line = String::new();
                reader.read_line(&mut line).await.unwrap();
                *h.lock().unwrap() = serde_json::from_str(line.trim()).ok();
                line.clear();
                reader.read_line(&mut line).await.unwrap();
                *c.lock().unwrap() = serde_json::from_str(line.trim()).ok();
                let frame = match reply {
                    Reply::Silent => {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        return;
                    }
                    Reply::Text(t) => json!({"jsonrpc":"2.0","id":1,
                        "result":{"content":[{"type":"text","text":t}]}}),
                    Reply::Raw(v) => v,
                };
                let mut bytes = serde_json::to_vec(&frame).unwrap();
                bytes.push(b'\n');
                write.write_all(&bytes).await.unwrap();
                tokio::time::sleep(Duration::from_secs(60)).await;
            });
        }
    });
    Fake {
        _dir: dir,
        socket,
        hello,
        call,
    }
}

async fn run(socket: &Path, args: &ListArgs, json: bool) -> (i32, String, String) {
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = list(socket, args, json, &mut out, &mut err).await;
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn assert_one_line_failure(code: i32, out: &str, err: &str) {
    assert_eq!(code, EXIT_UNAVAILABLE);
    assert_eq!(EXIT_UNAVAILABLE, 3);
    assert!(out.is_empty(), "stdout must be empty, got {out:?}");
    assert!(err.ends_with('\n'), "stderr ends with a newline: {err:?}");
    assert!(
        !err.trim_end_matches('\n').contains('\n'),
        "one line only: {err:?}"
    );
    assert!(!err.trim().is_empty());
}

fn board() -> Value {
    json!({
        "as_of": "2026-01-01T00:00:00Z",
        "nodes": [
            {"node_id":"alpha","title":"Alpha","status":"in_progress",
             "progress":{"done":2,"total":5},"attention":["blocked_on_operator","stale"],
             "children":[
                {"node_id":"alpha/one","title":"One","status":"done",
                 "progress":{"done":1,"total":1},"attention":[],
                 "children":[
                    {"node_id":"alpha/one/leaf","title":"Leaf","status":"ready",
                     "progress":null,"attention":[]}]}]},
            {"node_id":"beta","title":"Beta","status":"ready","progress":null,"attention":[]}
        ],
        "unregistered": []
    })
}

// ── NS5-1: --json is the tool's JSON, filters map to arguments ───────────────

#[tokio::test]
async fn json_output_equals_what_the_tool_returned() {
    let f = fake(Reply::Text(board().to_string())).await;
    let (code, out, err) = run(&f.socket, &ListArgs::default(), true).await;
    assert_eq!(code, 0, "stderr: {err}");
    assert!(err.is_empty());
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), board());
    assert_eq!(f.hello.lock().unwrap().clone().unwrap()["type"], "hello");
    assert_eq!(
        f.call.lock().unwrap().clone().unwrap()["params"]["name"],
        "lambert.list"
    );
}

#[tokio::test]
async fn every_filter_is_sent_as_the_argument_of_the_same_name() {
    let f = fake(Reply::Text(board().to_string())).await;
    let args = ListArgs {
        status: vec!["ready".into(), "blocked".into()],
        grain: Some("epic".into()),
        tag: Some("infra".into()),
        priority: vec!["p0".into()],
        blocked_on_operator: true,
        include_closed: true,
        depth: Some("2".into()),
        flat: true,
    };
    let (code, _, err) = run(&f.socket, &args, true).await;
    assert_eq!(code, 0, "stderr: {err}");
    assert_eq!(
        f.arguments(),
        json!({"status":["ready","blocked"],"grain":"epic","tag":"infra","priority":["p0"],
               "blocked_on_operator":true,"include_closed":true,"depth":2,"flat":true})
    );
}

#[tokio::test]
async fn no_filters_sends_no_arguments() {
    let f = fake(Reply::Text(board().to_string())).await;
    run(&f.socket, &ListArgs::default(), true).await;
    assert_eq!(f.arguments(), json!({}));
}

#[test]
fn to_arguments_omits_unset_and_types_depth() {
    assert_eq!(ListArgs::default().to_arguments(), json!({}));
    let all = ListArgs {
        depth: Some("all".into()),
        ..Default::default()
    };
    assert_eq!(all.to_arguments(), json!({"depth":"all"}));
    let n = ListArgs {
        depth: Some("3".into()),
        ..Default::default()
    };
    assert_eq!(n.to_arguments(), json!({"depth":3}));
    let one = ListArgs {
        flat: true,
        tag: Some("t".into()),
        ..Default::default()
    };
    assert_eq!(one.to_arguments(), json!({"flat":true,"tag":"t"}));
}

// ── NS5-2: failure contract ──────────────────────────────────────────────────

#[tokio::test]
async fn no_socket_exits_3_with_one_stderr_line() {
    let dir = TempDir::new().unwrap();
    let (code, out, err) = run(&dir.path().join("absent.sock"), &ListArgs::default(), false).await;
    assert_one_line_failure(code, &out, &err);
}

#[tokio::test]
async fn a_daemon_that_never_answers_times_out_with_exit_3() {
    let f = fake(Reply::Silent).await;
    let started = Instant::now();
    let (code, out, err) = run(&f.socket, &ListArgs::default(), true).await;
    assert!(
        started.elapsed() < TIMEOUT + Duration::from_secs(1),
        "took {:?}",
        started.elapsed()
    );
    assert_one_line_failure(code, &out, &err);
}

#[tokio::test]
async fn a_not_on_this_host_error_exits_3_with_one_stderr_line() {
    let text = json!({"error":"not_on_this_host","detail":"requires nostromd"}).to_string();
    for json_mode in [true, false] {
        let f = fake(Reply::Text(text.clone())).await;
        let (code, out, err) = run(&f.socket, &ListArgs::default(), json_mode).await;
        assert_one_line_failure(code, &out, &err);
        assert!(err.contains("not_on_this_host"), "{err:?}");
    }
}

#[tokio::test]
async fn a_json_rpc_error_exits_3_with_one_stderr_line() {
    let f = fake(Reply::Raw(json!({"jsonrpc":"2.0","id":1,
        "error":{"code":-32601,"message":"unknown\ntool"}})))
    .await;
    let (code, out, err) = run(&f.socket, &ListArgs::default(), false).await;
    assert_one_line_failure(code, &out, &err);
}

// ── NS5-3: human rows ────────────────────────────────────────────────────────

#[tokio::test]
async fn rows_are_one_line_each_with_children_indented() {
    let f = fake(Reply::Text(board().to_string())).await;
    let (code, out, err) = run(&f.socket, &ListArgs::default(), false).await;
    assert_eq!(code, 0, "stderr: {err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines,
        vec![
            "alpha  in_progress  2/5  blocked_on_operator,stale",
            "  alpha/one  done  1/1  -",
            "    alpha/one/leaf  ready  -  -",
            "beta  ready  -  -",
        ]
    );
}

// ── the real binary ──────────────────────────────────────────────────────────

#[test]
fn binary_lambert_list_exits_3_when_no_daemon_is_listening() {
    let dir = TempDir::new().unwrap();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_nostromo"))
        .args(["lambert", "list"])
        .env("NOSTROMO_MCP_SOCKET", dir.path().join("absent.sock"))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(3));
    assert!(output.stdout.is_empty());
    let err = String::from_utf8(output.stderr).unwrap();
    assert_eq!(err.trim_end_matches('\n').lines().count(), 1, "{err:?}");
    assert!(err.ends_with('\n'));
}
