//! `nostromo lambert list`: the board for scripts that cannot speak MCP.
//!
//! A socket client of the daemon's `lambert.list` tool. It forwards the
//! filters and prints the answer; **no Lambert rule lives here** (B13). The
//! contract scripts rely on (PRD c.64): exit 0 with the board on stdout, or
//! exit [`EXIT_UNAVAILABLE`] with nothing on stdout and one line on stderr
//! when the daemon cannot be reached, does not answer within [`TIMEOUT`], or
//! answers with an error (`not_on_this_host` included).

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// Exit code when the board could not be had.
pub const EXIT_UNAVAILABLE: i32 = 3;

/// The whole exchange (connect, call, answer) is bounded by this.
pub const TIMEOUT: Duration = Duration::from_secs(3);

/// The filters of `lambert list`; each maps to the tool argument of the same
/// name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListArgs {
    pub status: Vec<String>,
    pub grain: Option<String>,
    pub tag: Option<String>,
    pub priority: Vec<String>,
    pub blocked_on_operator: bool,
    pub include_closed: bool,
    /// A count or `all`.
    pub depth: Option<String>,
    pub flat: bool,
}

impl ListArgs {
    /// The arguments object of the `lambert.list` call; unset filters are left out.
    pub fn to_arguments(&self) -> Value {
        let mut args = serde_json::Map::new();
        if !self.status.is_empty() {
            args.insert("status".into(), json!(self.status));
        }
        if let Some(grain) = &self.grain {
            args.insert("grain".into(), json!(grain));
        }
        if let Some(tag) = &self.tag {
            args.insert("tag".into(), json!(tag));
        }
        if !self.priority.is_empty() {
            args.insert("priority".into(), json!(self.priority));
        }
        if self.blocked_on_operator {
            args.insert("blocked_on_operator".into(), json!(true));
        }
        if self.include_closed {
            args.insert("include_closed".into(), json!(true));
        }
        if let Some(depth) = &self.depth {
            let value = depth
                .parse::<u64>()
                .map_or_else(|_| json!(depth), |n| json!(n));
            args.insert("depth".into(), value);
        }
        if self.flat {
            args.insert("flat".into(), json!(true));
        }
        Value::Object(args)
    }
}

/// Asks the daemon on `socket` for the board and writes it to `out` (the tool's
/// JSON with `json`, else one line per row). On any failure writes one line to
/// `err`, nothing to `out`, and returns [`EXIT_UNAVAILABLE`]; otherwise 0.
pub async fn list(
    socket: &Path,
    args: &ListArgs,
    json: bool,
    out: &mut impl Write,
    err: &mut impl Write,
) -> i32 {
    let answer = match tokio::time::timeout(TIMEOUT, fetch(socket, &args.to_arguments())).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(reason)) => return fail(err, &reason),
        Err(_) => return fail(err, "the daemon did not answer within 3 seconds"),
    };
    let text = if json {
        answer.to_string()
    } else {
        render_rows(&answer)
    };
    if writeln!(out, "{}", text.trim_end()).is_err() {
        return fail(err, "could not write the board");
    }
    0
}

fn fail(err: &mut impl Write, reason: &str) -> i32 {
    let one_line = reason.split_whitespace().collect::<Vec<_>>().join(" ");
    let _ = writeln!(err, "nostromo lambert list: {one_line}");
    EXIT_UNAVAILABLE
}

async fn fetch(socket: &Path, arguments: &Value) -> Result<Value, String> {
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|e| format!("cannot reach the daemon at {}: {e}", socket.display()))?;
    let (read, mut write) = tokio::io::split(stream);
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": { "name": "lambert.list", "arguments": arguments },
    });
    let frames = format!("{}\n{request}\n", json!({ "type": "hello", "pty_id": "" }));
    write
        .write_all(frames.as_bytes())
        .await
        .map_err(|e| format!("cannot write to the daemon: {e}"))?;

    let mut line = String::new();
    let n = BufReader::new(read)
        .read_line(&mut line)
        .await
        .map_err(|e| format!("cannot read the daemon's answer: {e}"))?;
    if n == 0 {
        return Err("the daemon closed the connection without answering".into());
    }
    let reply: Value =
        serde_json::from_str(line.trim()).map_err(|e| format!("unreadable answer: {e}"))?;
    if let Some(error) = reply.get("error") {
        let message = error.get("message").and_then(Value::as_str);
        return Err(format!(
            "the daemon refused the call: {}",
            message.unwrap_or("error")
        ));
    }
    let text = reply
        .pointer("/result/content/0/text")
        .and_then(Value::as_str)
        .ok_or("the answer carries no content")?;
    let answer: Value = serde_json::from_str(text).map_err(|e| format!("unreadable board: {e}"))?;
    if let Some(code) = answer.get("error").and_then(Value::as_str) {
        let detail = answer.get("detail").and_then(Value::as_str).unwrap_or("");
        return Err(format!("{code}: {detail}"));
    }
    Ok(answer)
}

/// One line per row: `node_id  status  progress  attention`, children indented.
fn render_rows(answer: &Value) -> String {
    let mut lines = Vec::new();
    push_rows(answer.get("nodes"), 0, &mut lines);
    lines.join("\n")
}

fn push_rows(rows: Option<&Value>, depth: usize, lines: &mut Vec<String>) {
    for row in rows.and_then(Value::as_array).into_iter().flatten() {
        let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or("-");
        let progress = match (
            row.pointer("/progress/done").and_then(Value::as_u64),
            row.pointer("/progress/total").and_then(Value::as_u64),
        ) {
            (Some(done), Some(total)) => format!("{done}/{total}"),
            _ => "-".to_string(),
        };
        let attention: Vec<&str> = row
            .get("attention")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let attention = if attention.is_empty() {
            "-".to_string()
        } else {
            attention.join(",")
        };
        lines.push(format!(
            "{}{}  {}  {}  {}",
            "  ".repeat(depth),
            text("node_id"),
            text("status"),
            progress,
            attention
        ));
        push_rows(row.get("children"), depth + 1, lines);
    }
}
