//! `nostromo tunnel …` and `nostromo policy …`.
//!
//! `tunnel open` blocks until the daemon answers and prints one JSON line:
//! `{"ok":true,"tunnel":…,"port":…,"expires_at":…}` (exit 0) or
//! `{"ok":false,"error":"<code>"}` (exit 3). `policy hash` and `policy check`
//! need no daemon and change nothing.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use serde::Serialize;
use tokio::sync::broadcast;

use super::broker::{PROMPT_TIMEOUT, READY_TIMEOUT};
use super::policy::{self, PolicyLocation, PolicyState};
use crate::ipc::client::DaemonClient;
use crate::ipc::protocol::{ClientMsg, EnvTunnelListEntry, ServerMsg};

pub const EXIT_OK: i32 = 0;
/// A refusal (or a daemon that could not be asked).
pub const EXIT_REFUSED: i32 = 3;
/// The code printed when the daemon cannot be reached or stops answering.
pub const DAEMON_UNAVAILABLE: &str = "daemon_unavailable";
/// How long `tunnel open` waits: the prompt, the start and a margin.
pub const OPEN_WAIT: Duration =
    Duration::from_secs(PROMPT_TIMEOUT.as_secs() + READY_TIMEOUT.as_secs() + 30);
/// How long a close or list waits (a close waits out the kill grace).
pub const SHORT_WAIT: Duration = Duration::from_secs(15);

/// The line `tunnel open` prints for the daemon's reply, and its exit code.
/// `None` for a frame that is not a reply to an open.
pub fn open_reply_line(msg: &ServerMsg) -> Option<(String, i32)> {
    match msg {
        ServerMsg::EnvTunnelOpened {
            tunnel_id,
            port,
            expires_at,
        } => Some((
            line(&OpenedLine {
                ok: true,
                tunnel: tunnel_id,
                port: *port,
                expires_at,
            }),
            EXIT_OK,
        )),
        ServerMsg::EnvTunnelRefused { code } => Some((refused_line(code), EXIT_REFUSED)),
        _ => None,
    }
}

/// `{"ok":false,"error":"<code>"}`.
pub fn refused_line(code: &str) -> String {
    line(&RefusedLine {
        ok: false,
        error: code,
    })
}

// The printed lines are structs, so their keys come out in the documented order.
#[derive(Serialize)]
struct OpenedLine<'a> {
    ok: bool,
    tunnel: &'a str,
    port: u16,
    expires_at: &'a str,
}

#[derive(Serialize)]
struct RefusedLine<'a> {
    ok: bool,
    error: &'a str,
}

#[derive(Serialize)]
struct ListLine<'a> {
    ok: bool,
    tunnels: &'a [EnvTunnelListEntry],
}

#[derive(Serialize)]
struct StateLine<'a> {
    state: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

fn line(value: &impl Serialize) -> String {
    serde_json::to_string(value).expect("a printed line serializes")
}

/// `nostromo tunnel open <id>`.
pub async fn tunnel_open(
    client: &DaemonClient,
    tunnel_id: &str,
    out: &mut impl Write,
) -> Result<i32> {
    let mut rx = client.subscribe();
    client.send(ClientMsg::EnvTunnelOpen {
        tunnel_id: tunnel_id.to_owned(),
    })?;
    let (line, code) = wait_for(&mut rx, OPEN_WAIT, open_reply_line)
        .await
        .unwrap_or_else(|| (refused_line(DAEMON_UNAVAILABLE), EXIT_REFUSED));
    writeln!(out, "{line}")?;
    Ok(code)
}

/// `nostromo tunnel close <id>`.
pub async fn tunnel_close(
    client: &DaemonClient,
    tunnel_id: &str,
    out: &mut impl Write,
) -> Result<i32> {
    let mut rx = client.subscribe();
    client.send(ClientMsg::EnvTunnelClose {
        tunnel_id: tunnel_id.to_owned(),
    })?;
    let (line, code) = wait_for(&mut rx, SHORT_WAIT, |m| match m {
        ServerMsg::EnvTunnelList { .. } => Some((r#"{"ok":true}"#.to_owned(), EXIT_OK)),
        ServerMsg::EnvTunnelRefused { code } => Some((refused_line(code), EXIT_REFUSED)),
        _ => None,
    })
    .await
    .unwrap_or_else(|| (refused_line(DAEMON_UNAVAILABLE), EXIT_REFUSED));
    writeln!(out, "{line}")?;
    Ok(code)
}

/// `nostromo tunnel list`: one JSON line, `{"ok":true,"tunnels":[…]}`.
pub async fn tunnel_list(client: &DaemonClient, out: &mut impl Write) -> Result<i32> {
    let mut rx = client.subscribe();
    client.send(ClientMsg::EnvTunnelList)?;
    let (line, code) = wait_for(&mut rx, SHORT_WAIT, |m| match m {
        ServerMsg::EnvTunnelList { tunnels } => Some((list_line(tunnels), EXIT_OK)),
        _ => None,
    })
    .await
    .unwrap_or_else(|| (refused_line(DAEMON_UNAVAILABLE), EXIT_REFUSED));
    writeln!(out, "{line}")?;
    Ok(code)
}

/// `{"ok":true,"tunnels":[…]}`.
pub fn list_line(tunnels: &[EnvTunnelListEntry]) -> String {
    line(&ListLine { ok: true, tunnels })
}

/// `nostromo policy hash <path>`: the file's SHA-256, lowercase hex.
pub fn policy_hash(path: &Path, out: &mut impl Write) -> Result<i32> {
    let hash = policy::file_sha256(path)?;
    writeln!(out, "{hash}")?;
    Ok(EXIT_OK)
}

/// The line `policy check` prints for `state`: `{"state":"loaded"}`,
/// `{"state":"absent"}` or `{"state":"rejected","reason":"<code>"}`.
pub fn state_line(state: &PolicyState) -> String {
    line(&StateLine {
        state: state.code(),
        reason: state.reason_code(),
    })
}

/// `nostromo policy check`: judge the file the daemon would read (changing
/// nothing). Exit 0 when it would load, 3 otherwise.
pub fn policy_check(loc: &PolicyLocation, out: &mut impl Write) -> Result<i32> {
    let state = policy::load(loc);
    writeln!(out, "{}", state_line(&state))?;
    Ok(match state {
        PolicyState::Loaded(_) => EXIT_OK,
        _ => EXIT_REFUSED,
    })
}

/// The first frame `pick` accepts within `wait`; `None` on timeout or a
/// closed connection.
async fn wait_for<T>(
    rx: &mut broadcast::Receiver<ServerMsg>,
    wait: Duration,
    pick: impl Fn(&ServerMsg) -> Option<T>,
) -> Option<T> {
    let find = async {
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    if let Some(found) = pick(&msg) {
                        return Some(found);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    };
    tokio::time::timeout(wait, find).await.ok().flatten()
}
