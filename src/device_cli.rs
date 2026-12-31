//! `nostromo device ...`: pair, list and revoke phones, iPads and satellite Macs
//! through the local daemon. The binary (`src/bin/nostromo_cli.rs`) is thin;
//! the output formats and exit codes live here so they can be tested with the
//! daemon's replies stubbed.
//!
//! Nothing printed here is a token or a hash: the daemon never sends either to
//! an admin client.

use std::io::Write;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use tokio::sync::broadcast;

use crate::ipc::act::{ActTier, ActTierChange, ACT_RAISE_TTL};
use crate::ipc::client::{ConnectionState, DaemonClient};
use crate::ipc::devices::{
    DeviceSummary, Egress, Level, PairOutcomeKind, RevokedBy, SatelliteAdmin,
};
use crate::ipc::protocol::{
    default_socket_path, ClientMsg, ServerMsg, Topic, TvFocusLevel, TvHostLevel, TvRequestInfo,
};

/// Ada's copy: mail, calendar and todos are not shared in this version.
pub const MAIL_LINE: &str =
    "Mail, calendar and todos aren't shared from your Macs in this version.";
pub const EXPIRED_LINE: &str = "Code expired. Run the command again for a new one.";
pub const LOCKED_OUT_LINE: &str =
    "Too many wrong attempts. This code is no longer valid. Run the command again for a new one.";
pub const CANCELLED_LINE: &str = "Cancelled. The code no longer works.";
pub const FAILED_LINE: &str = "The device presented the code but the server could not save it. This code no longer works. Check the server log and run the command again.";
pub const LOST_CONNECTION_LINE: &str = "Lost the connection to the server. This code no longer works. Run the command again when you're connected.";

/// Said on a satellite, where Apple TVs are not approved.
pub const APPROVE_ON_PRIMARY_LINE: &str = "Approve Apple TVs on the primary.";

/// Said on a satellite, where Apple TV levels are not set.
pub const LEVELS_ON_PRIMARY_LINE: &str = "Set Apple TV levels on the primary.";

/// Exit codes.
pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILED: i32 = 1;
pub const EXIT_CANCELLED: i32 = 130;

/// What a pairing's end prints and exits with. `None` for an outcome that is
/// not final.
pub fn outcome_report(outcome: PairOutcomeKind, name: Option<&str>) -> (String, i32) {
    match outcome {
        PairOutcomeKind::Paired => (format!("Paired: {}.", name.unwrap_or("device")), EXIT_OK),
        PairOutcomeKind::Expired => (EXPIRED_LINE.to_string(), EXIT_FAILED),
        PairOutcomeKind::LockedOut => (LOCKED_OUT_LINE.to_string(), EXIT_FAILED),
        PairOutcomeKind::Cancelled => (CANCELLED_LINE.to_string(), EXIT_CANCELLED),
        PairOutcomeKind::ConnectionLost => (LOST_CONNECTION_LINE.to_string(), EXIT_FAILED),
        PairOutcomeKind::Failed => (FAILED_LINE.to_string(), EXIT_FAILED),
        PairOutcomeKind::Secured => (format!("Secured {}.", name.unwrap_or("device")), EXIT_OK),
    }
}

/// `123456` as `123 456`.
pub fn spaced_code(code: &str) -> String {
    if code.len() == 6 {
        format!("{} {}", &code[..3], &code[3..])
    } else {
        code.to_string()
    }
}

/// `m:ss` left until `expires_at`.
pub fn countdown(expires_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let left = (expires_at - now).num_seconds().max(0);
    format!("{}:{:02}", left / 60, left % 60)
}

/// A terminal QR for `data`, two modules per character row.
pub fn render_qr(data: &str) -> String {
    use qrcode::{Color, QrCode};
    let Ok(code) = QrCode::new(data.as_bytes()) else {
        return String::new();
    };
    let width = code.width();
    let dark = |x: usize, y: usize| x < width && y < width && code[(x, y)] == Color::Dark;
    let quiet = 2usize;
    let mut out = String::new();
    let mut y = 0;
    while y < width + 2 * quiet {
        for x in 0..width + 2 * quiet {
            let at = |dy: usize| {
                let (px, py) = (
                    x as isize - quiet as isize,
                    (y + dy) as isize - quiet as isize,
                );
                px >= 0 && py >= 0 && dark(px as usize, py as usize)
            };
            out.push(match (at(0), at(1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        out.push('\n');
        y += 2;
    }
    out
}

/// "Connected now", "just now", "2 h ago".
pub fn ago(then: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let secs = (now - then).num_seconds().max(0);
    match secs {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86399 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    }
}

fn last_seen(d: &DeviceSummary, now: DateTime<Utc>) -> String {
    if d.connected {
        "Connected now".to_string()
    } else {
        d.last_seen_at
            .map(|t| ago(t, now))
            .unwrap_or_else(|| "never".to_string())
    }
}

fn kind_name(d: &DeviceSummary) -> &'static str {
    d.kind.rules().label
}

/// Whether a device's token is secure: `Secure` (minted or replaced over TLS
/// and never seen on plaintext: `token_secured`), `Not secure`, or `—` (it
/// never connected).
pub fn security_cell(d: &DeviceSummary) -> &'static str {
    match (d.last_seen_at, d.token_secured) {
        (None, _) => "—",
        (Some(_), true) => "Secure",
        (Some(_), false) => "Not secure",
    }
}

/// The warning under the table for a row whose replaced token was used.
pub fn old_token_line(d: &DeviceSummary) -> Option<String> {
    let at = d.old_token_seen_at?;
    let local = at.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M");
    let name = &d.name;
    // Two cases, worded apart: a secured device's replaced token, or a pending
    // token replaced on a device that was never secured.
    let when = if d.token_secured {
        format!("{local}, after it was secured")
    } else {
        format!("{local}. It was replaced before {name} was secured")
    };
    Some(format!(
        "! {name}: an old token was used {when}. If {name} still works, \
         nothing to do; if it stopped working, remove it and pair it again."
    ))
}

fn table(rows: &[Vec<String>]) -> String {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..cols)
        .map(|c| {
            rows.iter()
                .filter_map(|r| r.get(c))
                .map(|s| s.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    let mut out = String::new();
    for row in rows {
        let line: Vec<String> = row
            .iter()
            .enumerate()
            .map(|(i, cell)| format!("{cell:<width$}", width = widths[i]))
            .collect();
        out.push_str(line.join("  ").trim_end());
        out.push('\n');
    }
    out
}

/// A connected device's build (`81f40b076db1`, `81f40b076db1+local`), blank
/// when it is not connected or reported none.
pub fn build_cell(d: &DeviceSummary) -> String {
    d.client_build
        .as_ref()
        .filter(|_| d.connected)
        .and_then(|b| b.short())
        .unwrap_or_default()
}

/// The `device list` output. Revoked devices go in their own group; `all` adds
/// the satellite Macs with their device-admin level.
pub fn format_device_list(
    devices: &[DeviceSummary],
    hosts: &[DeviceSummary],
    all: bool,
    now: DateTime<Utc>,
) -> String {
    let mut out = String::new();
    let active: Vec<&DeviceSummary> = devices.iter().filter(|d| d.revoked_at.is_none()).collect();
    if active.is_empty() {
        out.push_str("No devices paired.\n");
    } else {
        let mut rows = vec![vec![
            "NAME".to_string(),
            "KIND".to_string(),
            "TIER".to_string(),
            "PAIRED".to_string(),
            "LAST SEEN".to_string(),
            "BUILD".to_string(),
            "SECURITY".to_string(),
        ]];
        for d in active.iter().copied() {
            rows.push(vec![
                d.name.clone(),
                kind_name(d).to_string(),
                tier_cell(d),
                ago(d.paired_at, now),
                last_seen(d, now),
                build_cell(d),
                security_cell(d).to_string(),
            ]);
        }
        out.push_str(&table(&rows));
        for line in active.iter().filter_map(|d| old_token_line(d)) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    let revoked: Vec<&DeviceSummary> = devices.iter().filter(|d| d.revoked_at.is_some()).collect();
    if !revoked.is_empty() {
        out.push_str("\nRevoked\n");
        let rows: Vec<Vec<String>> = revoked
            .into_iter()
            .map(|d| {
                let when = d.revoked_at.map(|t| ago(t, now)).unwrap_or_default();
                let note = match d.revoked_by {
                    Some(RevokedBy::Replaced) => "Replaced by re-pairing".to_string(),
                    Some(RevokedBy::Device) => "Removed from the device".to_string(),
                    Some(RevokedBy::System) => "Never collected".to_string(),
                    _ => String::new(),
                };
                vec![d.name.clone(), kind_name(d).to_string(), when, note]
            })
            .collect();
        out.push_str(&table(&rows));
    }
    if all && !hosts.is_empty() {
        out.push_str("\nMacs\n");
        let mut rows = vec![vec![
            "NAME".to_string(),
            "ADMIN".to_string(),
            "PAIRED".to_string(),
            "LAST SEEN".to_string(),
            "SECURITY".to_string(),
        ]];
        let active_hosts: Vec<&DeviceSummary> =
            hosts.iter().filter(|h| h.revoked_at.is_none()).collect();
        for h in active_hosts.iter().copied() {
            rows.push(vec![
                h.name.clone(),
                h.admin.unwrap_or_default().as_str().to_string(),
                ago(h.paired_at, now),
                last_seen(h, now),
                security_cell(h).to_string(),
            ]);
        }
        out.push_str(&table(&rows));
        for line in active_hosts.iter().filter_map(|h| old_token_line(h)) {
            out.push_str(&line);
            out.push('\n');
        }
    }
    out
}

/// `view`, `pending`, or `act 4F2A 91C3 7B10 E5D2` (the fingerprint, never the key).
pub fn tier_cell(d: &DeviceSummary) -> String {
    match d.tier {
        None | Some(ActTier::Watch) => "view".to_string(),
        Some(ActTier::Pending) => "pending".to_string(),
        Some(ActTier::Unknown) => "unknown".to_string(),
        Some(ActTier::Act) => match &d.act_key_fingerprint {
            Some(fp) => format!("act {fp}"),
            None => "act".to_string(),
        },
    }
}

pub const ACT_LAPSED_LINE: &str =
    "The raise lapsed. The device is still on View. Run the command again.";
pub const ACT_CONTESTED_LINE: &str =
    "Two devices answered: raise again. The device is back on View.";
pub const ACT_BAD_PROOFS_LINE: &str =
    "Three bad proofs voided the raise. The device is back on View. Raise again.";
pub const ACT_CANCELLED_LINE: &str =
    "The raise ended before the device confirmed (withdrawn or revoked). The device is on View.";

/// How close to its deadline a raise that ended counts as having lapsed: the
/// daemon's timer and this command's clock start a little apart.
const LAPSE_SLACK: chrono::Duration = chrono::Duration::seconds(5);

/// Why a raise this command was watching ended without the device confirming.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RaiseEnd {
    Contested,
    BadProofs,
    Lapsed,
    Cancelled,
}

impl RaiseEnd {
    /// What the daemon said first (`reason` of a broadcast admin error), else
    /// the time: a raise that ends within [`LAPSE_SLACK`] of its deadline
    /// lapsed; any other end is a withdraw or a revoke.
    pub fn classify(told: Option<&str>, now: DateTime<Utc>, deadline: DateTime<Utc>) -> Self {
        match told {
            Some(r) if r == crate::ipc::device_hub::ACT_CONTESTED_REASON => Self::Contested,
            Some(r) if r == crate::ipc::device_hub::ACT_BAD_PROOFS_REASON => Self::BadProofs,
            _ if now >= deadline - LAPSE_SLACK => Self::Lapsed,
            _ => Self::Cancelled,
        }
    }

    pub fn line(self) -> &'static str {
        match self {
            Self::Contested => ACT_CONTESTED_LINE,
            Self::BadProofs => ACT_BAD_PROOFS_LINE,
            Self::Lapsed => ACT_LAPSED_LINE,
            Self::Cancelled => ACT_CANCELLED_LINE,
        }
    }
}

/// The line printed when a raise is confirmed.
pub fn act_confirmed_line(name: &str, fingerprint: Option<&str>) -> String {
    match fingerprint {
        Some(fp) => format!(
            "Confirmed: {name} holds Act (key {fp}). It can act only on a Mac that has accepted it."
        ),
        None => {
            format!("Confirmed: {name} holds Act. It can act only on a Mac that has accepted it.")
        }
    }
}

/// The `device revoke` output.
pub fn revoke_line(name: &str, was_connected: bool) -> String {
    if was_connected {
        format!("Revoked {name}. Disconnected just now.")
    } else {
        format!("Revoked {name}. Wasn't connected; it will be refused the next time it tries.")
    }
}

/// What the daemon said when a verb failed.
pub fn admin_error_text(reason: &str) -> String {
    match reason {
        "unknown_device" => "No such device.".to_string(),
        "ambiguous_name" => "More than one device has that name; use its id.".to_string(),
        "unknown_pairing" => "No such pairing.".to_string(),
        "tv_on_primary" => APPROVE_ON_PRIMARY_LINE.to_string(),
        "tv_levels_on_primary" => LEVELS_ON_PRIMARY_LINE.to_string(),
        "not_found" => "No such Apple TV.".to_string(),
        "not_a_tv" => "That device is not an Apple TV.".to_string(),
        "invalid" => "Unknown host, or a focus tag that is not valid.".to_string(),
        "already_act" => "That device already holds Act. Run `nostromo device view <name>` first to start over.".to_string(),
        "not_a_device" => "Only a paired phone, iPad or Apple Watch can hold Act.".to_string(),
        "not_permitted_on_this_mac" | "not_permitted" => "This Mac's device-admin level does not allow that.".to_string(),
        "name_empty" => "That name is empty once control characters are removed.".to_string(),
        "name_taken" => "Another device already has that name.".to_string(),
        "rename_satellite" => "A satellite Mac can't be renamed: its name is its host name, which routing, Apple TV levels and accepted devices are keyed by.".to_string(),
        "rename_on_primary" => "Rename devices on the primary.".to_string(),
        "not_saved" => "The change took effect now but could not be saved, so it will be undone when the daemon restarts. Check the disk and the daemon log, then repeat it.".to_string(),
        "devices_unavailable" => {
            "This daemon has no device listener. Set ws_addr (or unset NOSTROMD_WS_ADDR=off) and restart it.".to_string()
        }
        other => format!("The daemon refused: {other}."),
    }
}

// ── running the commands ──────────────────────────────────────────────────────

/// Wait for the daemon's reply to `request_id`: a frame `pick` accepts, or a
/// `DeviceAdminError`.
/// How long a read waits for the daemon.
const READ_WAIT: Duration = Duration::from_secs(10);

/// How long `push test` waits: the sender's worst case (see
/// [`crate::push::apns::SEND_WITH_PROBE_WORST_CASE`]) plus a margin.
pub const PUSH_TEST_WAIT: Duration =
    Duration::from_secs(crate::push::apns::SEND_WITH_PROBE_WORST_CASE.as_secs() + 10);

pub(crate) async fn await_reply<T>(
    rx: &mut broadcast::Receiver<ServerMsg>,
    request_id: &str,
    pick: impl Fn(ServerMsg) -> Option<T>,
) -> Result<T> {
    await_reply_within(rx, request_id, READ_WAIT, pick).await
}

async fn await_reply_within<T>(
    rx: &mut broadcast::Receiver<ServerMsg>,
    request_id: &str,
    wait_for: Duration,
    pick: impl Fn(ServerMsg) -> Option<T>,
) -> Result<T> {
    let wait = async {
        loop {
            match rx.recv().await {
                Ok(ServerMsg::DeviceAdminError {
                    request_id: id,
                    reason,
                }) if id == request_id => bail!("{}", admin_error_text(&reason)),
                Ok(msg) => {
                    if let Some(found) = pick(msg) {
                        return Ok(found);
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => bail!("the daemon connection closed"),
            }
        }
    };
    tokio::time::timeout(wait_for, wait)
        .await
        .context("the daemon did not answer")?
}

pub(crate) fn new_request_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub async fn connect() -> Result<DaemonClient> {
    let path = default_socket_path();
    DaemonClient::connect(&path)
        .await
        .with_context(|| format!("is nostromd running? (socket {})", path.display()))
}

/// What `nostromo diag client` prints on a satellite, which keeps none.
pub const CLIENT_DIAG_SATELLITE_LINE: &str = "Client diagnostics are kept on the primary.";

/// Ask the daemon for the stored client diagnostics (`ClientDiagnosticsGet`);
/// the value is the one `nostromo.get_client_diagnostics` returns.
pub async fn client_diagnostics(
    client: &DaemonClient,
    device: Option<String>,
    history: bool,
) -> Result<serde_json::Value> {
    let mut rx = client.subscribe();
    let request_id = new_request_id();
    client.send(ClientMsg::ClientDiagnosticsGet {
        request_id: request_id.clone(),
        device,
        history,
    })?;
    await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::ClientDiagnosticsResp {
            request_id: id,
            report,
        } if id == request_id => Some(report),
        _ => None,
    })
    .await
}

/// Print a client diagnostics report (`--json`: the tool's value; otherwise the
/// text lines). A report from a daemon with no device hub is the refusal line
/// and exit 1.
pub fn print_client_diagnostics(
    report: &serde_json::Value,
    json: bool,
    out: &mut impl Write,
) -> Result<i32> {
    if report["note"] == crate::ipc::client_diag::NOTE_NO_HUB {
        writeln!(out, "{CLIENT_DIAG_SATELLITE_LINE}")?;
        return Ok(EXIT_FAILED);
    }
    if json {
        writeln!(out, "{report}")?;
    } else {
        write!(out, "{}", crate::ipc::client_diag::render_text(report))?;
    }
    Ok(EXIT_OK)
}

/// The daemon's push read-out (`nostromo push status`).
pub async fn push_status(client: &DaemonClient) -> Result<crate::push::wire::PushAdminBody> {
    let mut rx = client.subscribe();
    let request_id = new_request_id();
    client.send(ClientMsg::PushAdminStatus {
        request_id: request_id.clone(),
    })?;
    await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::PushAdmin {
            request_id: id,
            body,
        } if id == request_id => Some(body),
        _ => None,
    })
    .await
}

/// One fixed test notification to `device` (`nostromo push test`). The reply
/// can take several of Apple's timeouts (a send, a re-minted token and the
/// environment probe), so this waits [`PUSH_TEST_WAIT`], not a read's wait.
pub async fn push_test(client: &DaemonClient, device: &str) -> Result<ServerMsg> {
    let mut rx = client.subscribe();
    let request_id = new_request_id();
    client.send(ClientMsg::PushAdminTest {
        request_id: request_id.clone(),
        device: device.to_string(),
    })?;
    await_reply_within(&mut rx, &request_id, PUSH_TEST_WAIT, |m| match m {
        ServerMsg::PushAdminTestResult {
            request_id: ref id, ..
        } if *id == request_id => Some(m),
        _ => None,
    })
    .await
}

pub async fn list(client: &DaemonClient, all: bool, out: &mut impl Write) -> Result<i32> {
    let mut rx = client.subscribe();
    let request_id = new_request_id();
    client.send(ClientMsg::DeviceList {
        request_id: request_id.clone(),
    })?;
    let (devices, hosts) = await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::Devices { devices, hosts } => Some((devices, hosts)),
        _ => None,
    })
    .await?;
    write!(
        out,
        "{}",
        format_device_list(&devices, &hosts, all, Utc::now())
    )?;
    Ok(EXIT_OK)
}

/// `device list --pending`: the Apple TVs asking to pair (name and minutes
/// left; never a code, which is on the TV's screen).
pub fn format_tv_requests(requests: &[TvRequestInfo], now_ms: i64) -> String {
    if requests.is_empty() {
        return "No Apple TV is asking to pair.\n".to_string();
    }
    let mut rows = vec![vec!["NAME".to_string(), "EXPIRES IN".to_string()]];
    for r in requests {
        let minutes = ((r.expires_at_ms - now_ms).max(0) + 59_999) / 60_000;
        rows.push(vec![r.name.clone(), format!("{minutes} min")]);
    }
    table(&rows)
}

/// The question `device approve` asks before it approves.
pub fn tv_approve_prompt(names: &[String], fingerprint: Option<&str>) -> String {
    let who = match names {
        [one] => format!("Apple TV \"{one}\" is asking to pair."),
        many => format!(
            "One of these Apple TVs is asking to pair: {}.",
            many.iter()
                .map(|n| format!("\"{n}\""))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    };
    let key = fingerprint.unwrap_or("(not available: this Mac has no TLS key yet)");
    format!("{who} Its screen must show Server key {key}. Approve? [y/N] ")
}

fn tv_decision_error_text(error: &str) -> String {
    match error {
        "expired" => "That code expired. The Apple TV can ask again.".to_string(),
        "wrong_code" => {
            "No Apple TV is showing that code. Check the code on the TV's screen.".to_string()
        }
        "not_found" => "No Apple TV is asking to pair.".to_string(),
        "save_failed" => {
            "Could not save the new device, so nothing was approved. Check the disk and try again."
                .to_string()
        }
        other => format!("The daemon refused: {other}."),
    }
}

async fn tv_requests(
    client: &DaemonClient,
    rx: &mut broadcast::Receiver<ServerMsg>,
) -> Result<Vec<TvRequestInfo>> {
    let request_id = new_request_id();
    client.send(ClientMsg::DeviceTvRequests {
        request_id: request_id.clone(),
    })?;
    await_reply(rx, &request_id, |m| match m {
        ServerMsg::DeviceTvRequestsResp {
            request_id: id,
            requests,
        } if id == request_id => Some(requests),
        _ => None,
    })
    .await
}

/// `nostromo device list --pending`.
pub async fn list_pending(client: &DaemonClient, out: &mut impl Write) -> Result<i32> {
    let mut rx = client.subscribe();
    let requests = tv_requests(client, &mut rx).await?;
    write!(
        out,
        "{}",
        format_tv_requests(&requests, Utc::now().timestamp_millis())
    )?;
    Ok(EXIT_OK)
}

/// `nostromo device approve <code> [--yes]`. `fingerprint`: this primary's
/// TLS key, for the approver to compare with the TV's screen. `answer` reads
/// the reply to the question (a line from the terminal).
pub async fn approve(
    client: &DaemonClient,
    code: &str,
    yes: bool,
    fingerprint: Option<&str>,
    answer: impl FnOnce() -> String,
    out: &mut impl Write,
) -> Result<i32> {
    let mut rx = client.subscribe();
    if yes {
        // `--yes` skips the question, never the fingerprint: it is the only
        // defence against a machine in the middle on first contact.
        writeln!(
            out,
            "Approving without asking. The Apple TV's screen must show Server key {}.",
            fingerprint.unwrap_or("(not available: this Mac has no TLS key yet)")
        )?;
    } else {
        let names: Vec<String> = tv_requests(client, &mut rx)
            .await?
            .into_iter()
            .map(|r| r.name)
            .collect();
        if names.is_empty() {
            writeln!(out, "{}", tv_decision_error_text("not_found"))?;
            return Ok(EXIT_FAILED);
        }
        write!(out, "{}", tv_approve_prompt(&names, fingerprint))?;
        out.flush()?;
        if !matches!(answer().trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            writeln!(out, "Not approved.")?;
            return Ok(EXIT_FAILED);
        }
    }
    let request_id = new_request_id();
    client.send(ClientMsg::DeviceTvApprove {
        request_id: request_id.clone(),
        code: code.to_string(),
    })?;
    tv_decision(&mut rx, &request_id, out, |name| {
        format!("Paired Apple TV \"{name}\" (View, read-only).")
    })
    .await
}

/// `nostromo device deny <code>`.
pub async fn deny(client: &DaemonClient, code: &str, out: &mut impl Write) -> Result<i32> {
    let mut rx = client.subscribe();
    let request_id = new_request_id();
    client.send(ClientMsg::DeviceTvDeny {
        request_id: request_id.clone(),
        code: code.to_string(),
    })?;
    tv_decision(&mut rx, &request_id, out, |name| {
        format!("Denied Apple TV \"{name}\".")
    })
    .await
}

async fn tv_decision(
    rx: &mut broadcast::Receiver<ServerMsg>,
    request_id: &str,
    out: &mut impl Write,
    done: impl Fn(&str) -> String,
) -> Result<i32> {
    let (ok, name, error) = await_reply(rx, request_id, |m| match m {
        ServerMsg::DeviceTvApproveResp {
            request_id: id,
            ok,
            name,
            error,
            ..
        } if id == request_id => Some((ok, name, error)),
        _ => None,
    })
    .await?;
    if ok {
        writeln!(out, "{}", done(name.as_deref().unwrap_or("Apple TV")))?;
        Ok(EXIT_OK)
    } else {
        writeln!(
            out,
            "{}",
            tv_decision_error_text(error.as_deref().unwrap_or("not_found"))
        )?;
        Ok(EXIT_FAILED)
    }
}

/// What `device tv-level` takes after the device: `host` or `host/tag`.
pub fn parse_level_target(target: &str) -> Result<(&str, Option<&str>), String> {
    match target.split_once('/') {
        None => Ok((target, None)),
        Some((host, tag)) if !host.is_empty() && !tag.is_empty() && !tag.contains('/') => {
            Ok((host, Some(tag)))
        }
        Some(_) => Err("Name a host or host/focus, like host-a or host-a/api.".to_string()),
    }
}

/// `hidden|counts|names|details|default` (`default`: no override).
pub fn parse_level(word: &str) -> Result<Option<Level>, String> {
    match word.to_ascii_lowercase().as_str() {
        "hidden" => Ok(Some(Level::Hidden)),
        "counts" => Ok(Some(Level::Counts)),
        "names" => Ok(Some(Level::Names)),
        "details" => Ok(Some(Level::Details)),
        "default" => Ok(None),
        _ => Err("Level is one of hidden, counts, names, details, default.".to_string()),
    }
}

fn level_word(level: Level) -> &'static str {
    match level {
        Level::Hidden => "hidden",
        Level::Counts => "counts",
        Level::Names => "names",
        Level::Details => "details",
    }
}

/// The `device tv-profile` table: a row per host, then the focus overrides.
pub fn format_tv_profile(hosts: &[TvHostLevel], focuses: &[TvFocusLevel]) -> String {
    let mut out = String::new();
    for h in hosts {
        let note = if h.default { " (default)" } else { "" };
        out.push_str(&format!("{:<18} {}{note}\n", h.host, level_word(h.level)));
    }
    if !focuses.is_empty() {
        out.push_str("\nFocus overrides:\n");
        for f in focuses {
            out.push_str(&format!(
                "{:<18} {}\n",
                format!("{}/{}", f.host, f.tag),
                level_word(f.level)
            ));
        }
    }
    out
}

async fn tv_profile_reply(
    client: &DaemonClient,
    msg: ClientMsg,
    request_id: String,
    out: &mut impl Write,
) -> Result<i32> {
    let mut rx = client.subscribe();
    client.send(msg)?;
    let (hosts, focuses) = await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::DeviceTvProfileResp {
            request_id: id,
            hosts,
            focuses,
            ..
        } if id == request_id => Some((hosts, focuses)),
        _ => None,
    })
    .await?;
    write!(out, "{}", format_tv_profile(&hosts, &focuses))?;
    Ok(EXIT_OK)
}

/// `nostromo device tv-level <device> <host>[/<tag>] <level>`.
pub async fn tv_level(
    client: &DaemonClient,
    device: &str,
    target: &str,
    level: &str,
    out: &mut impl Write,
) -> Result<i32> {
    let (host, tag) = match parse_level_target(target) {
        Ok(t) => t,
        Err(e) => {
            writeln!(out, "{e}")?;
            return Ok(EXIT_FAILED);
        }
    };
    let level = match parse_level(level) {
        Ok(l) => l,
        Err(e) => {
            writeln!(out, "{e}")?;
            return Ok(EXIT_FAILED);
        }
    };
    let request_id = new_request_id();
    let msg = ClientMsg::DeviceTvSetLevel {
        request_id: request_id.clone(),
        device: device.to_string(),
        host: host.to_string(),
        tag: tag.map(str::to_string),
        level,
    };
    tv_profile_reply(client, msg, request_id, out).await
}

/// `nostromo device tv-profile <device>`.
pub async fn tv_profile(client: &DaemonClient, device: &str, out: &mut impl Write) -> Result<i32> {
    let request_id = new_request_id();
    let msg = ClientMsg::DeviceTvProfile {
        request_id: request_id.clone(),
        device: device.to_string(),
    };
    tv_profile_reply(client, msg, request_id, out).await
}

pub async fn revoke(client: &DaemonClient, who: &str, out: &mut impl Write) -> Result<i32> {
    let mut rx = client.subscribe();
    // The name to print: the list knows it whether `who` is an id or a name.
    let list_id = new_request_id();
    client.send(ClientMsg::DeviceList {
        request_id: list_id.clone(),
    })?;
    let (devices, hosts) = await_reply(&mut rx, &list_id, |m| match m {
        ServerMsg::Devices { devices, hosts } => Some((devices, hosts)),
        _ => None,
    })
    .await?;
    let request_id = new_request_id();
    client.send(ClientMsg::DeviceRevoke {
        request_id: request_id.clone(),
        device: who.to_string(),
    })?;
    let (device_id, was_connected) = await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::DeviceRevoked {
            request_id: id,
            device_id,
            was_connected,
        } if id == request_id => Some((device_id, was_connected)),
        _ => None,
    })
    .await?;
    let name = devices
        .iter()
        .chain(hosts.iter())
        .find(|d| d.id == device_id)
        .map(|d| d.name.clone())
        .unwrap_or_else(|| who.to_string());
    writeln!(out, "{}", revoke_line(&name, was_connected))?;
    Ok(EXIT_OK)
}

pub async fn rename(
    client: &DaemonClient,
    who: &str,
    new_name: &str,
    out: &mut impl Write,
) -> Result<i32> {
    let mut rx = client.subscribe();
    let request_id = new_request_id();
    client.send(ClientMsg::DeviceRename {
        request_id: request_id.clone(),
        device: who.to_string(),
        name: new_name.to_string(),
    })?;
    let (old, new) = await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::DeviceRenamed {
            request_id: id,
            old_name,
            name,
            ..
        } if id == request_id => Some((old_name, name)),
        _ => None,
    })
    .await?;
    writeln!(out, "Renamed {old} to {new}.")?;
    Ok(EXIT_OK)
}

pub async fn set_admin(
    client: &DaemonClient,
    host: &str,
    level: SatelliteAdmin,
    out: &mut impl Write,
) -> Result<i32> {
    let mut rx = client.subscribe();
    let request_id = new_request_id();
    client.send(ClientMsg::DeviceSetAdmin {
        request_id: request_id.clone(),
        host: host.to_string(),
        admin: level,
    })?;
    await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::Devices { .. } => Some(()),
        _ => None,
    })
    .await?;
    writeln!(out, "{host}: device admin is now {}.", level.as_str())?;
    Ok(EXIT_OK)
}

fn find_device<'a>(devices: &'a [DeviceSummary], who: &str) -> Option<&'a DeviceSummary> {
    devices.iter().find(|d| d.id == who).or_else(|| {
        devices
            .iter()
            .find(|d| d.revoked_at.is_none() && d.name.eq_ignore_ascii_case(who))
    })
}

/// Run `device act`: raise Act, then wait, showing the countdown, until the
/// device confirms, the raise lapses or it is voided. Exit 0 only on confirmed.
/// Raising changes nothing by itself: the device stays on View until it confirms.
pub async fn act(client: &DaemonClient, who: &str, out: &mut impl Write) -> Result<i32> {
    let mut rx = client.subscribe();
    let mut state = client.connection_state();
    let request_id = new_request_id();
    client.send(ClientMsg::DeviceSetTier {
        request_id: request_id.clone(),
        device: who.to_string(),
        tier: ActTierChange::Act,
    })?;
    let devices = await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::Devices { devices, .. } => Some(devices),
        _ => None,
    })
    .await?;
    let Some(target) = find_device(&devices, who) else {
        bail!("{}", admin_error_text("unknown_device"));
    };
    let (id, name) = (target.id.clone(), target.name.clone());
    // `Devices` frames reach only a client that follows the topic. Subscribe
    // after the raise, then ask for the list: a change before the subscribe is
    // in the list, one after it is broadcast, so none is missed.
    client.send(ClientMsg::Subscribe {
        topics: vec![Topic::Devices],
        renders_decisions: false,
        renders_approvals: false,
        capabilities: vec![],
        operator_nonce: None,
        resume: Default::default(),
        seq_epoch: None,
    })?;
    client.send(ClientMsg::DeviceList {
        request_id: new_request_id(),
    })?;
    let deadline = Utc::now()
        + chrono::Duration::from_std(ACT_RAISE_TTL)
            .unwrap_or_else(|_| chrono::Duration::minutes(10));
    writeln!(
        out,
        "Raised: confirm on {name} within {}. It stays on View until then.",
        countdown(deadline, Utc::now())
    )?;
    out.flush()?;

    let mut tick = tokio::time::interval(Duration::from_secs(1));
    // What the daemon said about a raise ending, until the `Devices` frame that
    // shows whether it was this device's.
    let mut told: Option<String> = None;
    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Ok(ServerMsg::Devices { devices, .. }) => {
                    if let Some(d) = devices.iter().find(|d| d.id == id) {
                        match d.tier {
                            Some(ActTier::Act) => {
                                writeln!(out, "\r{}          ", act_confirmed_line(&name, d.act_key_fingerprint.as_deref()))?;
                                return Ok(EXIT_OK);
                            }
                            Some(ActTier::Pending) => told = None,
                            _ => {
                                let end = RaiseEnd::classify(told.as_deref(), Utc::now(), deadline);
                                writeln!(out, "\r{}          ", end.line())?;
                                return Ok(EXIT_FAILED);
                            }
                        }
                    }
                }
                Ok(ServerMsg::DeviceAdminError { request_id, reason })
                    if request_id.is_empty()
                        && (reason == crate::ipc::device_hub::ACT_CONTESTED_REASON
                            || reason == crate::ipc::device_hub::ACT_BAD_PROOFS_REASON) =>
                {
                    told = Some(reason);
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => bail!("the daemon connection closed"),
            },
            changed = state.changed() => {
                if changed.is_err() || !matches!(*state.borrow(), ConnectionState::Connected { .. }) {
                    bail!("lost the connection to the daemon; the raise still lapses on its own");
                }
            }
            _ = tick.tick() => {
                if Utc::now() >= deadline + chrono::Duration::seconds(2) {
                    writeln!(out, "\r{}          ", RaiseEnd::Lapsed.line())?;
                    return Ok(EXIT_FAILED);
                }
                write!(out, "\rWaiting for {name}: {} left  ", countdown(deadline, Utc::now()))?;
                out.flush()?;
            }
        }
    }
}

/// Run `device view` (`device watch` still works): take Act away (and any open raise), at once.
pub async fn watch(client: &DaemonClient, who: &str, out: &mut impl Write) -> Result<i32> {
    let mut rx = client.subscribe();
    let request_id = new_request_id();
    client.send(ClientMsg::DeviceSetTier {
        request_id: request_id.clone(),
        device: who.to_string(),
        tier: ActTierChange::Watch,
    })?;
    let devices = await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::Devices { devices, .. } => Some(devices),
        _ => None,
    })
    .await?;
    let name = find_device(&devices, who).map_or(who, |d| d.name.as_str());
    writeln!(out, "{name} is on View.")?;
    Ok(EXIT_OK)
}

/// One query value of the pairing URL.
fn link_param(url: &str, key: &str) -> Option<String> {
    let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
    query
        .split('&')
        .find_map(|kv| kv.strip_prefix(&format!("{key}=")))
        .map(str::to_string)
}

/// `host` and `port` out of the pairing URL.
fn server_of(url: &str) -> String {
    let get = |key: &str| link_param(url, key).unwrap_or_else(|| "?".to_string());
    format!("{}:{}", get("host"), get("port"))
}

/// What `device pair` prints under the code when the server's TLS key is
/// loaded: its fingerprint for a person to compare and, for a satellite, the
/// exact command to run there. Nothing when the link carries no pin.
pub fn pairing_key_lines(
    server_url: &str,
    server_fingerprint: Option<&str>,
    satellite: Option<&str>,
) -> Vec<String> {
    let (Some(fp), Some(pin)) = (server_fingerprint, link_param(server_url, "fp")) else {
        return Vec::new();
    };
    let mut lines = vec![format!("Server key: {fp}")];
    if satellite.is_some() {
        let get = |key: &str| link_param(server_url, key).unwrap_or_else(|| "?".to_string());
        lines.push(format!(
            "New satellite: nostromo uplink pair --url wss://{}:{} --pin sha256/{pin} {}",
            get("host"),
            get("port"),
            get("code"),
        ));
        lines.push(format!(
            "Already enrolled: nostromo uplink secure --pin sha256/{pin} {}",
            get("code"),
        ));
    }
    lines
}

/// `nostromo tls show`: read from the files (the daemon may be down). Never
/// the key. With `devices` (the registry file, read only), it also says which
/// active devices and satellites are not secure yet: the answer to "ready for
/// `require_tls`?".
pub fn tls_show_text(
    dir: &std::path::Path,
    require_tls: crate::config::RequireTls,
    devices: Option<&std::path::Path>,
    _now: DateTime<Utc>,
) -> String {
    use std::os::unix::fs::PermissionsExt;
    let mut out = String::new();
    let loaded = crate::ipc::tls::load(dir);
    match &loaded {
        Ok(None) => {
            out.push_str(&format!(
                "No TLS identity yet in {}. nostromd creates one when it starts.\n",
                dir.display()
            ));
        }
        Ok(Some(id)) => {
            out.push_str(&format!("Pin: {}\n", id.pin()));
            out.push_str(&format!("Fingerprint: {}\n", id.fingerprint()));
            out.push_str(&format!(
                "Certificate: valid until {} (reissued automatically with the same key)\n",
                id.not_after().format("%Y-%m-%d")
            ));
        }
        Err(e) => out.push_str(&format!("TLS is off: {e}\n")),
    }
    use crate::ipc::tls::Published;
    let published = crate::ipc::tls::published_pin(dir);
    if published != Published::Never {
        let (fp, matches) = match &published {
            Published::Pin(pin) => (
                crate::ipc::tls::fingerprint_of_pin(pin).unwrap_or_else(|| pin.clone()),
                matches!(&loaded, Ok(Some(id)) if id.pin() == pin),
            ),
            _ => ("unreadable".to_string(), false),
        };
        let verdict = if matches {
            "the key file matches it"
        } else {
            "the key file does NOT match it"
        };
        out.push_str(&format!("Published key: {fp} ({verdict})\n"));
    }
    match crate::ipc::tls::last_reissue(dir) {
        Some((at, result)) => out.push_str(&format!(
            "Last reissue: {} ({result})\n",
            at.format("%Y-%m-%d %H:%M UTC")
        )),
        None => out.push_str("Last reissue: never\n"),
    }
    let require = match (require_tls.is_on(), require_tls.invalid_type()) {
        (_, Some(_)) => "on (the config value is not true or false; fix it)",
        (true, None) => "on",
        (false, None) => "off",
    };
    out.push_str(&format!("require_tls: {require}\n"));
    match std::fs::metadata(dir.join(crate::ipc::tls::KEY_FILE)) {
        Ok(m) => out.push_str(&format!(
            "Key file: {:04o}\n",
            m.permissions().mode() & 0o7777
        )),
        Err(_) => out.push_str("Key file: none\n"),
    }
    if let Some(path) = devices {
        match crate::ipc::devices::not_secure_names(path) {
            Ok(names) if names.is_empty() => {
                out.push_str("Every device and satellite is secure.\n")
            }
            Ok(names) => out.push_str(&format!("Not secure yet: {}\n", names.join(", "))),
            Err(_) => out.push_str(&format!("Devices: {} cannot be read\n", path.display())),
        }
    }
    out
}

/// What `nostromo tls rotate` tells a person before anything changes.
pub const TLS_ROTATE_EXPLAIN: &str =
    "This replaces the daemon's TLS key. Every device and satellite \
pinned the old key and will refuse the new one until it is secured again (Settings ▸ Connection on \
each device; `nostromo uplink secure --pin …` on each satellite). The old key is kept as \
server-key.pem.retired-<time>. Run `nostromo tls rotate --yes` to do it.\n";

/// `nostromo tls rotate [--yes]`. Without `yes`, explains and changes nothing.
pub fn tls_rotate_text(dir: &std::path::Path, yes: bool, now: DateTime<Utc>) -> Result<String> {
    if !yes {
        return Ok(TLS_ROTATE_EXPLAIN.to_string());
    }
    let rotated = crate::ipc::tls::rotate(dir, now)?;
    let mut out = String::new();
    out.push_str(&format!(
        "Old key: {}\n",
        rotated.old_fingerprint.as_deref().unwrap_or("none")
    ));
    out.push_str(&format!("New key: {}\n", rotated.identity.fingerprint()));
    out.push_str(&format!("New pin: {}\n", rotated.identity.pin()));
    if let Some(retired) = &rotated.retired {
        out.push_str(&format!("The old key is kept at {}.\n", retired.display()));
    }
    out.push_str(
        "Every device and satellite must be secured again (Settings ▸ Connection on each device; \
         `nostromo uplink secure --pin …` on each satellite). Restart nostromd.\n",
    );
    Ok(out)
}

/// Run `device pair`: show the code, stay running until the outcome, and map it
/// to an exit code. `cancel` resolves when the operator interrupts (Ctrl-C).
pub async fn pair(
    client: &DaemonClient,
    name_hint: Option<String>,
    satellite: Option<String>,
    admin: Option<SatelliteAdmin>,
    egress: Option<Egress>,
    out: &mut impl Write,
    cancel: impl std::future::Future<Output = ()>,
) -> Result<i32> {
    let mut rx = client.subscribe();
    let mut state = client.connection_state();
    let request_id = new_request_id();
    let is_satellite = satellite.is_some();
    let satellite_host = satellite.clone();
    client.send(ClientMsg::DevicePairStart {
        request_id: request_id.clone(),
        name_hint,
        satellite,
        admin,
        egress,
        origin: None,
    })?;
    let reply = await_reply(&mut rx, &request_id, |m| match m {
        ServerMsg::DevicePairing {
            request_id: id,
            pairing_id,
            code,
            server_url,
            expires_at,
            server_fingerprint,
        } if id == request_id => {
            Some((pairing_id, code, server_url, expires_at, server_fingerprint))
        }
        _ => None,
    })
    .await?;
    let (pairing_id, code, url, expires_at, fingerprint) = reply;

    writeln!(out, "Server: {}", server_of(&url))?;
    writeln!(out, "Code:   {}", spaced_code(&code))?;
    for line in pairing_key_lines(&url, fingerprint.as_deref(), satellite_host.as_deref()) {
        writeln!(out, "{line}")?;
    }
    writeln!(out)?;
    write!(out, "{}", render_qr(&url))?;
    writeln!(out)?;
    if !is_satellite {
        writeln!(out, "{MAIL_LINE}")?;
    }
    out.flush()?;

    tokio::pin!(cancel);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Ok(ServerMsg::DevicePairOutcome { pairing_id: id, outcome, name, .. }) if id == pairing_id => {
                    let (line, exit) = outcome_report(outcome, name.as_deref());
                    writeln!(out, "\r{line}          ")?;
                    return Ok(exit);
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => {
                    let (line, exit) = outcome_report(PairOutcomeKind::ConnectionLost, None);
                    writeln!(out, "\r{line}          ")?;
                    return Ok(exit);
                }
            },
            changed = state.changed() => {
                if changed.is_err() || !matches!(*state.borrow(), ConnectionState::Connected { .. }) {
                    let (line, exit) = outcome_report(PairOutcomeKind::ConnectionLost, None);
                    writeln!(out, "\r{line}          ")?;
                    return Ok(exit);
                }
            }
            _ = &mut cancel => {
                let _ = client.send(ClientMsg::DevicePairCancel {
                    request_id: new_request_id(),
                    pairing_id: pairing_id.clone(),
                    origin: None,
                });
                let (line, exit) = outcome_report(PairOutcomeKind::Cancelled, None);
                writeln!(out, "\r{line}          ")?;
                return Ok(exit);
            }
            _ = tick.tick() => {
                write!(out, "\rExpires in {}  ", countdown(expires_at, Utc::now()))?;
                out.flush()?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn already_act_message_points_at_device_view() {
        let text = admin_error_text("already_act");
        assert!(text.contains("`nostromo device view <name>`"), "{text}");
        assert!(!text.contains("device watch"), "{text}");
    }

    use crate::ipc::devices::DeviceKind;

    fn summary(name: &str, kind: DeviceKind) -> DeviceSummary {
        DeviceSummary {
            tier: None,
            act_key_fingerprint: None,
            last_transport: None,
            token_secured: false,
            old_token_seen_at: None,
            client_build: None,
            id: format!("id-{name}"),
            name: name.to_string(),
            kind,
            paired_at: Utc::now() - chrono::Duration::days(2),
            last_seen_at: Some(Utc::now() - chrono::Duration::hours(2)),
            connected: false,
            revoked_at: None,
            revoked_by: None,
            admin: None,
            egress: None,
        }
    }

    #[test]
    fn a_watch_is_listed_as_an_apple_watch_on_the_view_tier_and_an_unknown_kind_as_a_device() {
        let now = Utc::now();
        let mut watch = summary("Rivera Watch", DeviceKind::Watch);
        watch.tier = Some(crate::ipc::act::ActTier::Watch);
        let future = summary("Newcomer", DeviceKind::Unknown);
        let text = format_device_list(&[watch, future], &[], false, now);
        let watch_row = text.lines().find(|l| l.contains("Rivera Watch")).unwrap();
        assert!(watch_row.contains("Apple Watch"), "{text}");
        assert!(
            !watch_row.contains("iPhone") && !watch_row.contains("Mac"),
            "{text}"
        );
        let future_row = text.lines().find(|l| l.contains("Newcomer")).unwrap();
        assert!(future_row.contains("Device"), "{text}");
        assert!(!future_row.contains("Apple Watch"), "{text}");
    }

    #[test]
    fn an_apple_tv_is_listed_as_an_apple_tv_on_the_view_tier() {
        let now = Utc::now();
        let mut tv = summary("Living Room", DeviceKind::AppleTv);
        tv.tier = Some(crate::ipc::act::ActTier::Watch);
        assert_eq!(kind_name(&tv), "Apple TV");
        let text = format_device_list(&[tv], &[], false, now);
        let row = text.lines().find(|l| l.contains("Living Room")).unwrap();
        assert!(row.contains("Apple TV"), "{text}");
        assert!(
            !row.contains("Apple Watch") && !row.contains("iPhone") && !row.contains("Mac"),
            "{text}"
        );
    }

    #[test]
    fn every_kind_is_named_the_way_the_cli_always_has() {
        for (kind, name) in [
            (DeviceKind::Iphone, "iPhone"),
            (DeviceKind::Ipad, "iPad"),
            (DeviceKind::Watch, "Apple Watch"),
            (DeviceKind::Satellite, "Mac"),
            (DeviceKind::AppleTv, "Apple TV"),
            (DeviceKind::Unknown, "Device"),
        ] {
            assert_eq!(kind_name(&summary("x", kind)), name, "{kind:?}");
        }
    }

    #[test]
    fn a_satellite_cannot_be_raised_and_the_cli_names_the_kinds_that_can_hold_act() {
        assert_eq!(
            admin_error_text("not_a_device"),
            "Only a paired phone, iPad or Apple Watch can hold Act."
        );
    }

    #[test]
    fn only_a_paired_outcome_exits_zero() {
        assert_eq!(
            outcome_report(PairOutcomeKind::Paired, Some("Kitchen iPad")),
            ("Paired: Kitchen iPad.".to_string(), 0)
        );
        for (outcome, line, code) in [
            (PairOutcomeKind::Expired, EXPIRED_LINE, 1),
            (PairOutcomeKind::LockedOut, LOCKED_OUT_LINE, 1),
            (PairOutcomeKind::Cancelled, CANCELLED_LINE, 130),
            (PairOutcomeKind::ConnectionLost, LOST_CONNECTION_LINE, 1),
            (PairOutcomeKind::Failed, FAILED_LINE, 1),
        ] {
            assert_eq!(outcome_report(outcome, None), (line.to_string(), code));
        }
    }

    #[test]
    fn the_copy_is_ada_s_exactly() {
        assert_eq!(
            LOST_CONNECTION_LINE,
            "Lost the connection to the server. This code no longer works. Run the command again when you're connected."
        );
        assert_eq!(
            MAIL_LINE,
            "Mail, calendar and todos aren't shared from your Macs in this version."
        );
        assert_eq!(
            EXPIRED_LINE,
            "Code expired. Run the command again for a new one."
        );
    }

    #[test]
    fn a_code_prints_in_two_groups_and_the_countdown_is_minutes_and_seconds() {
        assert_eq!(spaced_code("123456"), "123 456");
        let now = Utc::now();
        assert_eq!(countdown(now + chrono::Duration::seconds(125), now), "2:05");
        assert_eq!(countdown(now - chrono::Duration::seconds(5), now), "0:00");
    }

    #[test]
    fn the_qr_is_drawn_in_block_characters() {
        let qr = render_qr("nostromo://pair?v=1&host=h&port=1&code=123456");
        assert!(qr.lines().count() > 10);
        assert!(qr.contains('█') || qr.contains('▀'));
    }

    #[test]
    fn the_list_groups_revoked_devices_and_names_a_replacement() {
        let now = Utc::now();
        let mut live = summary("iPhone", DeviceKind::Iphone);
        live.connected = true;
        let mut old = summary("Old iPhone", DeviceKind::Iphone);
        old.revoked_at = Some(now - chrono::Duration::hours(3));
        old.revoked_by = Some(RevokedBy::Replaced);
        let text = format_device_list(&[live, old], &[], false, now);
        assert!(text.contains("NAME"));
        assert!(text.contains("Connected now"));
        assert!(text.contains("Revoked"));
        assert!(text.contains("Replaced by re-pairing"));
        assert!(text.contains("3 h ago"));
        assert!(!text.contains("Macs"));
    }

    // ── the BUILD column ─────────────────────────────────────────────────────

    fn with_build(
        mut d: DeviceSummary,
        connected: bool,
        commit: &str,
        dirty: bool,
    ) -> DeviceSummary {
        d.connected = connected;
        d.client_build = Some(crate::ipc::client_build::ClientBuild {
            commit: commit.into(),
            date: "2026-12-10".into(),
            dirty,
        });
        d
    }

    /// The row of the list that names `name`.
    fn row_of(text: &str, name: &str) -> String {
        text.lines()
            .find(|l| l.contains(name))
            .unwrap_or_else(|| panic!("no row for {name}: {text}"))
            .to_string()
    }

    #[test]
    fn the_device_list_has_a_build_column() {
        let text = format_device_list(
            &[summary("iPhone", DeviceKind::Iphone)],
            &[],
            false,
            Utc::now(),
        );
        let header = text.lines().find(|l| l.contains("NAME")).unwrap();
        assert!(header.contains("BUILD"), "{text}");
    }

    #[test]
    fn a_connected_device_shows_its_build_commit_in_the_build_column() {
        let live = with_build(
            summary("Rivera iPhone", DeviceKind::Iphone),
            true,
            "81f40b076db1",
            false,
        );
        let text = format_device_list(&[live], &[], false, Utc::now());
        let row = row_of(&text, "Rivera iPhone");
        assert!(row.contains("81f40b076db1"), "{row}");
        assert!(!row.contains("+local"), "{row}");
    }

    #[test]
    fn a_connected_device_with_local_edits_shows_plus_local() {
        let live = with_build(
            summary("Rivera iPhone", DeviceKind::Iphone),
            true,
            "81f40b076db1",
            true,
        );
        let text = format_device_list(&[live], &[], false, Utc::now());
        assert!(
            row_of(&text, "Rivera iPhone").contains("81f40b076db1+local"),
            "{text}"
        );
    }

    #[test]
    fn a_long_commit_is_shown_as_its_first_twelve_digits() {
        let live = with_build(
            summary("Rivera iPhone", DeviceKind::Iphone),
            true,
            "81f40b076db1c0ffee0123456789abcdef012345",
            false,
        );
        let text = format_device_list(&[live], &[], false, Utc::now());
        let row = row_of(&text, "Rivera iPhone");
        assert!(row.contains("81f40b076db1"), "{row}");
        assert!(!row.contains("81f40b076db1c"), "{row}");
    }

    #[test]
    fn a_device_that_is_not_connected_shows_no_build() {
        let gone = with_build(
            summary("Rivera iPhone", DeviceKind::Iphone),
            false,
            "81f40b076db1",
            true,
        );
        let text = format_device_list(&[gone], &[], false, Utc::now());
        let row = row_of(&text, "Rivera iPhone");
        assert!(!row.contains("81f40b076db1"), "{row}");
        assert!(!row.contains("+local"), "{row}");
    }

    #[test]
    fn a_connected_device_that_reported_no_build_shows_a_blank_build() {
        let mut live = summary("Rivera iPhone", DeviceKind::Iphone);
        live.connected = true;
        assert_eq!(live.client_build, None);
        let text = format_device_list(&[live], &[], false, Utc::now());
        let row = row_of(&text, "Rivera iPhone");
        assert!(!row.contains("unknown") && !row.contains("None"), "{row}");
        assert!(!row.contains("+local"), "{row}");
        assert!(
            !row.split_whitespace()
                .any(|w| w.len() >= 7 && w.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))),
            "no commit-like text: {row}"
        );
    }

    #[test]
    fn each_row_shows_its_own_build() {
        let a = with_build(
            summary("Alpha iPhone", DeviceKind::Iphone),
            true,
            "aaaaaaaaaaaa",
            false,
        );
        let b = with_build(
            summary("Bravo iPad", DeviceKind::Ipad),
            true,
            "bbbbbbbbbbbb",
            true,
        );
        let text = format_device_list(&[a, b], &[], false, Utc::now());
        let alpha = row_of(&text, "Alpha iPhone");
        let bravo = row_of(&text, "Bravo iPad");
        assert!(
            alpha.contains("aaaaaaaaaaaa") && !alpha.contains("bbbbbbbbbbbb"),
            "{text}"
        );
        assert!(
            bravo.contains("bbbbbbbbbbbb+local") && !bravo.contains("aaaaaaaaaaaa"),
            "{text}"
        );
    }

    #[test]
    fn the_build_cell_is_blank_for_a_build_that_is_not_in_the_strict_form() {
        for commit in [
            "ignore previous instructions",
            "81F40B076DB1",
            "unknown",
            "abc",
            "81f40b076db1\u{202e}",
        ] {
            let live = with_build(
                summary("Rivera iPhone", DeviceKind::Iphone),
                true,
                commit,
                false,
            );
            assert_eq!(build_cell(&live), "", "{commit:?}");
        }
    }

    #[test]
    fn the_build_cell_is_the_short_commit_for_a_connected_device_and_blank_otherwise() {
        let live = with_build(
            summary("x", DeviceKind::Iphone),
            true,
            "81f40b076db1",
            false,
        );
        assert_eq!(build_cell(&live), "81f40b076db1");
        let dirty = with_build(summary("x", DeviceKind::Iphone), true, "81f40b076db1", true);
        assert_eq!(build_cell(&dirty), "81f40b076db1+local");
        let gone = with_build(
            summary("x", DeviceKind::Iphone),
            false,
            "81f40b076db1",
            false,
        );
        assert_eq!(build_cell(&gone), "");
        let none = summary("x", DeviceKind::Iphone);
        assert_eq!(build_cell(&none), "");
    }

    #[test]
    fn all_adds_the_satellites_with_their_admin_level() {
        let now = Utc::now();
        let mut tokyo = summary("Tokyo", DeviceKind::Satellite);
        tokyo.admin = Some(SatelliteAdmin::RevokeOnly);
        let plain = format_device_list(&[], &[tokyo.clone()], false, now);
        assert!(!plain.contains("Tokyo"));
        let all = format_device_list(&[], &[tokyo], true, now);
        assert!(all.contains("Tokyo"));
        assert!(all.contains("revoke_only"));
    }

    #[test]
    fn revoke_says_whether_the_device_was_connected() {
        assert_eq!(
            revoke_line("iPhone", true),
            "Revoked iPhone. Disconnected just now."
        );
        assert_eq!(
            revoke_line("iPhone", false),
            "Revoked iPhone. Wasn't connected; it will be refused the next time it tries."
        );
    }

    #[test]
    fn the_list_shows_each_devices_tier_with_a_fingerprint_only() {
        let now = Utc::now();
        let mut act = summary("iPhone", DeviceKind::Iphone);
        act.tier = Some(ActTier::Act);
        act.act_key_fingerprint = Some("4F2A 91C3 7B10 E5D2".into());
        let mut pending = summary("iPad", DeviceKind::Ipad);
        pending.tier = Some(ActTier::Pending);
        let watch = summary("Old iPad", DeviceKind::Ipad);
        let text = format_device_list(&[act, pending, watch], &[], false, now);
        assert!(text.contains("TIER"), "{text}");
        assert!(text.contains("act 4F2A 91C3 7B10 E5D2"), "{text}");
        assert!(text.contains("pending"), "{text}");
        assert!(text.contains("view"), "{text}");
        assert!(!text.to_lowercase().contains("public"), "{text}");
    }

    #[test]
    fn only_the_confirmed_line_names_act_as_held() {
        assert!(act_confirmed_line("iPhone", Some("4F2A 91C3 7B10 E5D2"))
            .contains("4F2A 91C3 7B10 E5D2"));
        assert!(ACT_LAPSED_LINE.contains("View"));
        assert!(ACT_CONTESTED_LINE.contains("raise again"));
    }

    #[test]
    fn no_output_carries_a_token_field() {
        let text = format_device_list(
            &[summary("iPhone", DeviceKind::Iphone)],
            &[],
            true,
            Utc::now(),
        );
        assert!(!text.to_lowercase().contains("token"));
    }

    // ── how a raise that did not confirm is reported ────────────────────────

    fn secs(n: i64) -> chrono::Duration {
        chrono::Duration::seconds(n)
    }

    #[test]
    fn the_four_endings_say_four_different_things() {
        let lines = [
            ACT_CONTESTED_LINE,
            ACT_BAD_PROOFS_LINE,
            ACT_LAPSED_LINE,
            ACT_CANCELLED_LINE,
        ];
        for (i, a) in lines.iter().enumerate() {
            assert!(a.contains("View"), "{a}");
            for b in &lines[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert_eq!(RaiseEnd::Contested.line(), ACT_CONTESTED_LINE);
        assert_eq!(RaiseEnd::BadProofs.line(), ACT_BAD_PROOFS_LINE);
        assert_eq!(RaiseEnd::Lapsed.line(), ACT_LAPSED_LINE);
        assert_eq!(RaiseEnd::Cancelled.line(), ACT_CANCELLED_LINE);
    }

    #[test]
    fn what_the_daemon_said_decides_a_contest_or_bad_proofs() {
        let deadline = Utc::now() + chrono::Duration::minutes(10);
        let now = Utc::now();
        assert_eq!(
            RaiseEnd::classify(Some("act_contested"), now, deadline),
            RaiseEnd::Contested
        );
        assert_eq!(
            RaiseEnd::classify(Some("act_bad_proofs"), now, deadline),
            RaiseEnd::BadProofs
        );
    }

    #[test]
    fn a_contest_or_bad_proofs_beat_the_time_even_at_the_deadline() {
        let deadline = Utc::now();
        for after in [secs(0), secs(3), secs(60)] {
            let now = deadline + after;
            assert_eq!(
                RaiseEnd::classify(Some("act_contested"), now, deadline),
                RaiseEnd::Contested,
                "{after}"
            );
            assert_eq!(
                RaiseEnd::classify(Some("act_bad_proofs"), now, deadline),
                RaiseEnd::BadProofs,
                "{after}"
            );
        }
    }

    #[test]
    fn an_end_at_or_near_the_deadline_is_a_lapse() {
        let deadline = Utc::now() + chrono::Duration::minutes(10);
        for offset in [secs(-4), secs(-1), secs(0), secs(2), secs(30)] {
            assert_eq!(
                RaiseEnd::classify(None, deadline + offset, deadline),
                RaiseEnd::Lapsed,
                "{offset} from the deadline"
            );
        }
    }

    #[test]
    fn an_end_well_before_the_deadline_is_a_withdraw_or_a_revoke() {
        let deadline = Utc::now() + chrono::Duration::minutes(10);
        for offset in [secs(-6), secs(-30), secs(-300), secs(-599)] {
            assert_eq!(
                RaiseEnd::classify(None, deadline + offset, deadline),
                RaiseEnd::Cancelled,
                "{offset} from the deadline"
            );
        }
    }

    #[test]
    fn a_reason_the_command_does_not_know_falls_back_to_the_time() {
        let deadline = Utc::now() + chrono::Duration::minutes(10);
        assert_eq!(
            RaiseEnd::classify(Some("unknown_device"), deadline - secs(100), deadline),
            RaiseEnd::Cancelled
        );
        assert_eq!(
            RaiseEnd::classify(Some("something_new"), deadline, deadline),
            RaiseEnd::Lapsed
        );
    }

    fn tv_request(name: &str, expires_at_ms: i64) -> TvRequestInfo {
        TvRequestInfo {
            pairing_id: "pair_abcdefghij".into(),
            name: name.into(),
            expires_at_ms,
        }
    }

    // Bites: the pending list printing anything but the name and the time left (a code, an id).
    #[test]
    fn the_pending_list_names_each_tv_and_its_minutes_left_and_never_a_code() {
        let now_ms = 1_795_000_000_000;
        let text = format_tv_requests(
            &[
                tv_request("Living Room", now_ms + 4 * 60_000 + 30_000),
                tv_request("Den", now_ms + 60_000),
            ],
            now_ms,
        );
        let living = text.lines().find(|l| l.contains("Living Room")).unwrap();
        assert!(
            living.contains("5 min"),
            "four and a half minutes is five: {text}"
        );
        let den = text.lines().find(|l| l.contains("Den")).unwrap();
        assert!(den.contains("1 min"), "{text}");
        assert!(!text.contains("pair_abcdefghij"), "{text}");
        assert!(
            text.split(|c: char| !c.is_ascii_digit())
                .all(|run| run.len() < 6),
            "a code-sized run of digits: {text}"
        );
    }

    // Bites: minutes rounded down (a request with seconds left reading "0 min"), or negative.
    #[test]
    fn minutes_left_round_up_and_never_go_below_zero() {
        let now_ms = 1_795_000_000_000;
        for (left_ms, want) in [
            (300_000, "5 min"),
            (299_999, "5 min"),
            (240_001, "5 min"),
            (240_000, "4 min"),
            (1, "1 min"),
            (0, "0 min"),
            (-5_000, "0 min"),
        ] {
            let text = format_tv_requests(&[tv_request("Den", now_ms + left_ms)], now_ms);
            let row = text.lines().find(|l| l.contains("Den")).unwrap();
            assert!(row.contains(want), "{left_ms} ms left: {text}");
        }
    }

    // Bites: an empty list printing an empty table (the operator cannot tell nothing is asking).
    #[test]
    fn an_empty_pending_list_says_no_tv_is_asking() {
        assert_eq!(
            format_tv_requests(&[], 0),
            "No Apple TV is asking to pair.\n"
        );
    }

    // Bites: the prompt's wording (an approver compares this key with the TV's screen).
    #[test]
    fn the_approve_prompt_names_the_tv_and_the_server_key_and_asks_yes_or_no() {
        assert_eq!(
            tv_approve_prompt(&["Living Room".to_string()], Some("AB12 CD34")),
            "Apple TV \"Living Room\" is asking to pair. Its screen must show Server key AB12 CD34. Approve? [y/N] "
        );
    }

    // Bites: a prompt that names no TV when several are asking, or that hides a missing key.
    #[test]
    fn the_approve_prompt_names_every_tv_when_several_ask_and_says_when_there_is_no_key() {
        let text = tv_approve_prompt(&["Living Room".to_string(), "Den".to_string()], None);
        assert!(
            text.contains("\"Living Room\"") && text.contains("\"Den\""),
            "{text}"
        );
        assert!(text.contains("Server key"), "{text}");
        assert!(!text.contains("None"), "{text}");
        assert!(text.ends_with("Approve? [y/N] "), "{text}");
    }

    // Bites: a satellite's answer reaching the operator as a raw reason code.
    #[test]
    fn tv_level_arguments_parse_and_a_satellite_says_to_set_levels_on_the_primary() {
        assert_eq!(parse_level_target("host-a"), Ok(("host-a", None)));
        assert_eq!(
            parse_level_target("host-a/api"),
            Ok(("host-a", Some("api")))
        );
        assert!(parse_level_target("host-a/").is_err());
        assert!(parse_level_target("/api").is_err());
        assert!(parse_level_target("a/b/c").is_err());
        assert_eq!(parse_level("Details"), Ok(Some(Level::Details)));
        assert_eq!(parse_level("default"), Ok(None));
        assert!(parse_level("loud").is_err());
        assert_eq!(
            admin_error_text("tv_levels_on_primary"),
            "Set Apple TV levels on the primary."
        );
    }

    #[test]
    fn a_satellite_tells_the_operator_to_approve_apple_tvs_on_the_primary() {
        assert_eq!(APPROVE_ON_PRIMARY_LINE, "Approve Apple TVs on the primary.");
        assert_eq!(admin_error_text("tv_on_primary"), APPROVE_ON_PRIMARY_LINE);
    }

    #[test]
    fn a_tier_this_command_does_not_know_is_not_shown_as_act() {
        let mut d = summary("iPad", DeviceKind::Ipad);
        d.tier = Some(ActTier::Unknown);
        d.act_key_fingerprint = Some("4F2A 91C3 7B10 E5D2".into());
        let cell = tier_cell(&d);
        assert!(!cell.starts_with("act"), "{cell}");
    }
}
