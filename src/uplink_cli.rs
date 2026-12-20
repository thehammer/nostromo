//! `nostromo uplink pair`, `secure` and `status`: this Mac as a satellite of
//! a primary.
//!
//! * `pair` redeems an enrolment code (from `nostromo device pair --satellite
//!   <host>` on the primary) on the primary's pairing socket, without a token,
//!   and writes the returned token (0600). With `--pin` it does so over TLS
//!   pinned to the primary's key and writes `[uplink] url` and `pin` too.
//! * `secure` replaces an enrolled satellite's token over pinned TLS, with a
//!   code from the primary's own terminal (`DeviceRotateToken`), and switches
//!   `[uplink]` to `wss://` with the pin.
//! * `status` probes the primary's key with a TLS handshake only.
//!
//! The pin comes only from the operator (a flag copied from the primary's
//! terminal), never from a frame. A token or a code is never printed, logged or
//! put in an error. See `docs/device-tls.md`.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

use crate::config::UplinkTransport;
use crate::ipc::devices::{DeviceKind, Egress, PairRefusedReason};
use crate::ipc::protocol::{ClientMsg, HelloRole, ServerMsg, PROTOCOL_VERSION};
use crate::ipc::tls::{self, ConnectFail};
use crate::ipc::uplink_wire::UplinkFrame;

pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILED: i32 = 1;
/// A usage error (a missing code).
pub const EXIT_USAGE: i32 = 2;

/// How long to wait for the primary's answer.
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);

/// Write `token` to `path`, mode 0600, creating the parent directory. An
/// existing file is replaced (a re-enrolment).
pub fn write_token(path: &Path, token: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    // Remove first so the new file is created with the right mode even over
    // an old, looser one.
    let _ = std::fs::remove_file(path);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(path)
        .with_context(|| format!("writing the token to {}", path.display()))?;
    f.write_all(token.as_bytes())?;
    f.write_all(b"\n")?;
    Ok(())
}

/// Redeem `code` against `url` (`ws://`, the pairing socket) as `host_name`,
/// save the token at `token_path`, and print one line. Returns the exit code.
pub async fn pair(
    url: &str,
    code: &str,
    host_name: &str,
    token_path: &Path,
    out: &mut impl Write,
) -> Result<i32> {
    let (mut ws, _) = tokio::time::timeout(REPLY_TIMEOUT, tokio_tungstenite::connect_async(url))
        .await
        .context("timed out connecting to the primary")?
        .with_context(|| format!("connecting to {url}"))?;
    let reply = redeem(&mut ws, code, host_name).await;
    let _ = ws.close(None).await;
    match reply? {
        Redeemed::Token(token, name) => {
            write_token(token_path, &token)?;
            // A token minted in the clear is not secured, and an older
            // token's leftovers must never be presented with it.
            let _ = std::fs::remove_file(secured_marker_path(token_path));
            let _ = std::fs::remove_file(previous_token_path(token_path));
            name_line(out, &name, host_name)?;
            writeln!(out, "Enrolled {host_name} with {}", server_of(url))?;
            Ok(EXIT_OK)
        }
        Redeemed::Refused(line) => {
            writeln!(out, "{line}")?;
            Ok(EXIT_FAILED)
        }
    }
}

/// What the primary answered a `Pair`.
enum Redeemed {
    /// The token and the record's name.
    Token(String, String),
    /// A refusal, in words.
    Refused(&'static str),
}

/// Send `Hello` and one satellite `Pair` on a pairing socket and read the
/// answer.
async fn redeem(ws: &mut tls::UplinkWs, code: &str, host_name: &str) -> Result<Redeemed> {
    let pair = ClientMsg::Pair {
        code: code.trim().replace(' ', ""),
        name: host_name.to_string(),
        kind: DeviceKind::Satellite,
        replace: false,
    };
    // A `Hello` first is optional on a pairing socket; the version check is.
    let hello = ClientMsg::Hello {
        client_id: "nostromo-uplink-pair".into(),
        protocol_version: PROTOCOL_VERSION,
        client_kind: None,
        client_build: None,
        capabilities: vec![],
        role: None,
    };
    ws.send(Message::Text(serde_json::to_string(&hello)?))
        .await?;
    ws.send(Message::Text(serde_json::to_string(&pair)?))
        .await?;
    let reply = tokio::time::timeout(REPLY_TIMEOUT, async {
        while let Some(frame) = ws.next().await {
            if let Message::Text(t) = frame? {
                match serde_json::from_str::<ServerMsg>(&t) {
                    Ok(m @ (ServerMsg::Paired { .. } | ServerMsg::PairRefused { .. })) => {
                        return Ok::<_, anyhow::Error>(Some(m))
                    }
                    Ok(ServerMsg::Error { message }) => bail!("the primary refused: {message}"),
                    _ => {}
                }
            }
        }
        Ok(None)
    })
    .await
    .context("timed out waiting for the primary")??;
    match reply {
        Some(ServerMsg::Paired { token, name, .. }) => Ok(Redeemed::Token(token.0, name)),
        Some(ServerMsg::PairRefused { reason }) => Ok(Redeemed::Refused(match reason {
            PairRefusedReason::Expired => {
                "That code has expired. Run `nostromo device pair --satellite <host>` on the primary for a new one."
            }
            PairRefusedReason::Invalid => {
                "That code is not valid. A wrong code counts against every open code on the primary; 5 wrong tries lock them out."
            }
        })),
        _ => bail!("the primary closed the connection without answering"),
    }
}

fn name_line(out: &mut impl Write, name: &str, host_name: &str) -> Result<()> {
    if name != host_name {
        writeln!(
            out,
            "Enrolled as {name}, but host_name is {host_name}: set host_name to match or re-enrol."
        )?;
    }
    Ok(())
}

/// Write `bytes` to `path` (0600) through a temp file and a rename, so a crash
/// leaves the old file or the new one, never half of either.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp-{}", std::process::id()));
    let tmp = std::path::PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp);
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let written = opts.open(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    if let Err(e) = written.and_then(|()| std::fs::rename(&tmp, path)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    Ok(())
}

/// The token in `path`, trimmed (never in an error).
fn read_token_file(path: &Path) -> Result<String> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading the uplink token at {}", path.display()))?;
    let token = raw.trim().to_string();
    if token.is_empty() {
        bail!("the uplink token file {} is empty", path.display());
    }
    Ok(token)
}

/// `url` with its scheme replaced by `wss`: the same host and port.
fn wss_url(url: &str) -> Option<String> {
    let (_, rest) = url.trim().split_once("://")?;
    (!rest.is_empty()).then(|| format!("wss://{rest}"))
}

/// The line for a pinned dial that did not open.
fn connect_fail_line(fail: &ConnectFail, url: &str) -> String {
    match fail {
        ConnectFail::KeyChanged { seen_fingerprint } => format!(
            "The primary's key is {seen_fingerprint}, not the one you gave. Check `nostromo tls show` on the primary."
        ),
        ConnectFail::SecureLinkNeeded => {
            "The primary refused a plaintext link (it needs TLS): use a wss:// url.".to_string()
        }
        ConnectFail::WrongScheme => "That url must start with wss://.".to_string(),
        ConnectFail::Unreachable(why) => {
            format!("Couldn't reach the primary at {}: {why}.", server_of(url))
        }
    }
}

/// What `uplink pair` and `uplink secure` say, before anything else, when run
/// as root or under `sudo`: the token, marker and config belong to the
/// account that runs nostromd.
pub const ROOT_REFUSAL: &str = "Run this as the account that runs nostromd, not with sudo.";

/// Whether a command that writes the uplink's token, marker or config must
/// refuse: the effective uid is 0, or `SUDO_UID` is set.
pub fn refuses_root(euid: u32, sudo_uid: Option<&std::ffi::OsStr>) -> bool {
    euid == 0 || sudo_uid.is_some()
}

/// [`refuses_root`] for this process.
pub fn running_as_root() -> bool {
    // SAFETY: geteuid cannot fail and has no preconditions.
    let euid = unsafe { libc::geteuid() };
    refuses_root(euid, std::env::var_os("SUDO_UID").as_deref())
}

/// The line for a `config.toml` that `uplink secure` / `uplink pair --pin`
/// could not rewrite: said before anything is sent or written.
pub fn config_problem_line(problem: crate::config::edit::UplinkEditProblem, path: &Path) -> String {
    use crate::config::edit::UplinkEditProblem as P;
    let path = path.display();
    let why = match problem {
        P::Unreadable => format!("{path} can't be read"),
        P::Unparseable => format!("{path} is not valid TOML"),
        P::NotATable => {
            format!("{path} has `uplink = {{ … }}` on one line; turn it into an [uplink] section")
        }
        P::NotWritable => {
            format!("{path} (or its folder) can't be written by this account; fix its permissions")
        }
    };
    format!("Nothing was changed: {why}, then run this again.")
}

/// `launchctl kickstart -k gui/<uid>/dev.nostromo.nostromd`: how this Mac's
/// daemon is restarted (its launchd label, `dist/launchd`).
pub fn restart_command() -> String {
    // SAFETY: getuid cannot fail and has no preconditions.
    let uid = unsafe { libc::getuid() };
    format!("launchctl kickstart -k gui/{uid}/dev.nostromo.nostromd")
}

/// The words for a refusal of `DeviceRotateToken` (one per reason in
/// `tests/fixtures/tls/rotate-refusal-reasons.json`).
pub fn rotate_refusal_line(reason: &str, host: &str) -> String {
    let new_code =
        format!("Run `nostromo device pair --satellite {host}` on the primary for a new one.");
    match reason {
        "tls_required" => {
            "The primary only secures a link over TLS, and this one was not. Check the url and try again.".to_string()
        }
        "token_not_current" => format!(
            "This Mac's token is not the primary's current one for {host} (it was replaced). Remove {host} on the primary (`nostromo device revoke {host}`) and enrol it again with `nostromo uplink pair --url wss://… --pin sha256/… <code>`."
        ),
        "rate_limited" => format!(
            "Too many tries to secure {host} in the last hour. Try again within the hour; if it keeps happening, remove {host} on the primary (`nostromo device revoke {host}`) and pair it again."
        ),
        "proof_required" | "bad_proof" => format!(
            "The primary asked {host} for an Act key, which a satellite does not hold. Remove {host} on the primary (`nostromo device revoke {host}`) and enrol it again."
        ),
        "code_invalid" => format!(
            "That code is wrong or was not made for {host}. {new_code} (A wrong code counts against every open code there; 5 wrong tries lock them out. If the primary's record for this Mac has another name than {host}, remove it there (`nostromo device revoke <name>`) and enrol {host} again with `nostromo uplink pair --url wss://… --pin sha256/… <code>`.)"
        ),
        "code_expired" => format!("That code has expired (codes last 5 minutes). {new_code}"),
        "issuer_not_secure" => format!(
            "That code was not started on a secure link. Run `nostromo device pair --satellite {host}` on the primary's own terminal for a new one."
        ),
        "not_permitted" => format!(
            "The primary did not allow this. Check that {host} is enrolled and active there (`nostromo device list`)."
        ),
        _ => "The primary refused to secure this Mac's link.".to_string(),
    }
}

/// Hello as a satellite on `ws`, and wait for the `Welcome`. `Err` with a line
/// for the operator when the primary refuses the token.
async fn satellite_hello(
    ws: &mut tls::UplinkWs,
    host: &str,
    egress: Egress,
) -> Result<std::result::Result<(), String>> {
    let hello = UplinkFrame::Client {
        msg: ClientMsg::Hello {
            client_id: format!("nostromo-uplink-secure-{host}"),
            protocol_version: PROTOCOL_VERSION,
            client_kind: None,
            client_build: None,
            capabilities: vec![],
            // The primary admits the role only for the record's host and egress.
            role: Some(HelloRole::Satellite {
                host: host.to_string(),
                egress,
            }),
        },
    };
    ws.send(Message::Text(serde_json::to_string(&hello)?))
        .await?;
    tokio::time::timeout(REPLY_TIMEOUT, async {
        while let Some(frame) = ws.next().await {
            match frame? {
                Message::Text(t) => match serde_json::from_str::<UplinkFrame>(&t) {
                    Ok(UplinkFrame::Server {
                        msg: ServerMsg::Welcome { .. },
                    }) => return Ok(Ok(())),
                    Ok(UplinkFrame::Server {
                        msg: ServerMsg::Unauthorized { .. },
                    }) => return Ok(Err(unknown_token_line(host))),
                    _ => {}
                },
                Message::Close(_) => return Ok(Err(unknown_token_line(host))),
                _ => {}
            }
        }
        Ok(Err(unknown_token_line(host)))
    })
    .await
    .context("timed out waiting for the primary")?
}

fn unknown_token_line(host: &str) -> String {
    format!(
        "The primary did not accept this Mac's token. Remove {host} there (`nostromo device revoke {host}`) and enrol it again with `nostromo uplink pair --url wss://… --pin sha256/… <code>`."
    )
}

/// `<token>.previous`: the token `uplink secure` replaced, kept until the new
/// one has worked once (mode 0600).
pub fn previous_token_path(token_path: &Path) -> std::path::PathBuf {
    sibling(token_path, "previous")
}

/// `<token>.secured`: an empty marker (0600) saying the token in `token_path`
/// was minted over TLS and must never be sent on `ws://`.
pub fn secured_marker_path(token_path: &Path) -> std::path::PathBuf {
    sibling(token_path, "secured")
}

fn sibling(token_path: &Path, ext: &str) -> std::path::PathBuf {
    let mut name = token_path.as_os_str().to_owned();
    name.push(".");
    name.push(ext);
    std::path::PathBuf::from(name)
}

/// What `nostromo uplink pair` was given.
#[derive(Debug, Clone)]
pub struct PairArgs<'a> {
    /// The primary's url, `ws://` or `wss://`.
    pub url: &'a str,
    /// `--pin`: required for `wss://`.
    pub pin: Option<&'a str>,
    /// The enrolment code from `nostromo device pair --satellite <host>`.
    pub code: &'a str,
    /// This satellite's host name.
    pub host_name: &'a str,
    /// Where the token is written (0600).
    pub token_path: &'a Path,
    /// `config.toml`, where a pinned enrolment writes `[uplink] url` and `pin`.
    pub config_path: &'a Path,
}

/// `nostromo uplink pair`: with `--pin`, over pinned TLS (the token never
/// crosses plaintext), writing the token, the secured marker and `[uplink]
/// url` and `pin`; a `wss://` url without `--pin` is refused; a `ws://` url
/// pairs as before, with a warning. Nothing is written on any failure.
pub async fn pair_with(args: &PairArgs<'_>, out: &mut impl Write) -> Result<i32> {
    let scheme = tls::scheme_of(args.url);
    let pin = match (scheme.as_str(), args.pin) {
        ("ws", None) => {
            writeln!(
                out,
                "Warning: ws:// is not encrypted; the token crosses the network in the clear. Use --url wss://… --pin sha256/… (from `nostromo tls show` on the primary)."
            )?;
            return pair(args.url, args.code, args.host_name, args.token_path, out).await;
        }
        ("ws", Some(_)) => {
            writeln!(
                out,
                "A pinned enrolment must use wss://: give --url wss://<host>:<port>."
            )?;
            return Ok(EXIT_FAILED);
        }
        ("wss", None) => {
            writeln!(
                out,
                "A wss:// url needs the primary's key: add --pin from `nostromo tls show` on the primary."
            )?;
            return Ok(EXIT_FAILED);
        }
        ("wss", Some(pin)) => match tls::parse_pin(pin) {
            Ok(pin) => pin,
            Err(e) => {
                writeln!(
                    out,
                    "That pin is not usable ({e}). Copy it from `nostromo tls show` on the primary."
                )?;
                return Ok(EXIT_FAILED);
            }
        },
        _ => {
            writeln!(out, "The url must start with wss:// (or ws://).")?;
            return Ok(EXIT_FAILED);
        }
    };
    if let Err(problem) =
        crate::config::edit::check_uplink_url_pin(args.config_path, args.url.trim(), Some(&pin))
    {
        writeln!(out, "{}", config_problem_line(problem, args.config_path))?;
        return Ok(EXIT_FAILED);
    }
    let transport = UplinkTransport::Pinned(pin.clone());
    let mut ws = match tokio::time::timeout(
        REPLY_TIMEOUT,
        tls::connect_uplink(args.url, &transport, None),
    )
    .await
    {
        Ok(Ok(ws)) => ws,
        Ok(Err(fail)) => {
            writeln!(out, "{}", connect_fail_line(&fail, args.url))?;
            return Ok(EXIT_FAILED);
        }
        Err(_) => {
            writeln!(
                out,
                "Couldn't reach the primary at {}: no answer.",
                server_of(args.url)
            )?;
            return Ok(EXIT_FAILED);
        }
    };
    let reply = redeem(&mut ws, args.code, args.host_name).await;
    let _ = ws.close(None).await;
    match reply? {
        Redeemed::Token(token, name) => {
            // Minted over TLS: marked secured before the token lands, so it can
            // never be sent on ws://, and no older token is ever presented.
            write_atomic(&secured_marker_path(args.token_path), b"")?;
            write_atomic(args.token_path, format!("{token}\n").as_bytes())?;
            let _ = std::fs::remove_file(previous_token_path(args.token_path));
            crate::config::edit::set_uplink_url_pin(args.config_path, args.url.trim(), Some(&pin))?;
            name_line(out, &name, args.host_name)?;
            writeln!(
                out,
                "Enrolled {} with {} over a secure link (key {}).",
                args.host_name,
                server_of(args.url),
                tls::fingerprint_of_pin(&pin).unwrap_or_default()
            )?;
            Ok(EXIT_OK)
        }
        Redeemed::Refused(line) => {
            writeln!(out, "{line}")?;
            Ok(EXIT_FAILED)
        }
    }
}

/// A step of `uplink secure`'s writes, after which a test makes it stop (a
/// crash between two files).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecureStep {
    /// `uplink-token.previous` written.
    Previous,
    /// The secured marker written.
    Marker,
    /// The new `uplink-token` written.
    Token,
}

/// What `nostromo uplink secure` was given.
#[derive(Debug, Clone)]
pub struct SecureArgs<'a> {
    /// `--pin sha256/…` from the primary.
    pub pin: &'a str,
    /// The code from `nostromo device pair --satellite <this host>` (empty:
    /// a usage error).
    pub code: &'a str,
    /// This satellite's host name.
    pub host_name: &'a str,
    /// `[uplink] egress`: the `Hello` must name the record's host and egress.
    pub egress: Egress,
    /// The current `[uplink] url` (`ws://` or `wss://`; the same host and port
    /// are dialled over `wss://`).
    pub url: &'a str,
    /// The current token, replaced on success.
    pub token_path: &'a Path,
    /// `config.toml`, whose `[uplink] url` and `pin` are rewritten.
    pub config_path: &'a Path,
    /// Tests only: stop (an error) after this write.
    pub fail_after: Option<SecureStep>,
}

/// `nostromo uplink secure`: replace this satellite's token over pinned TLS
/// with a code from the primary's terminal. See `docs/device-tls.md`.
pub async fn secure(args: &SecureArgs<'_>, out: &mut impl Write) -> Result<i32> {
    let host = args.host_name;
    let code = args.code.trim().replace(' ', "");
    if code.is_empty() {
        writeln!(
            out,
            "Usage: nostromo uplink secure --pin sha256/… <code>. Run `nostromo device pair --satellite {host}` on the primary and run the `Already enrolled:` line it prints here."
        )?;
        return Ok(EXIT_USAGE);
    }
    let pin = match tls::parse_pin(args.pin) {
        Ok(pin) => pin,
        Err(e) => {
            writeln!(
                out,
                "That pin is not usable ({e}). Copy it from `nostromo tls show` on the primary."
            )?;
            return Ok(EXIT_FAILED);
        }
    };
    let Some(url) = wss_url(args.url) else {
        writeln!(
            out,
            "[uplink] url is not usable: it must be ws://<host>:<port> or wss://<host>:<port>."
        )?;
        return Ok(EXIT_FAILED);
    };
    // The config is rewritten last; if it could not be, the token would be
    // replaced and the marker down while the config still says ws://.
    if let Err(problem) =
        crate::config::edit::check_uplink_url_pin(args.config_path, &url, Some(&pin))
    {
        writeln!(out, "{}", config_problem_line(problem, args.config_path))?;
        return Ok(EXIT_FAILED);
    }
    let old = match read_token_file(args.token_path) {
        Ok(t) => t,
        Err(_) => {
            writeln!(
                out,
                "This Mac has no uplink token at {}: enrol it with `nostromo uplink pair --url {url} --pin {pin} <code>`.",
                args.token_path.display()
            )?;
            return Ok(EXIT_FAILED);
        }
    };
    let transport = UplinkTransport::Pinned(pin.clone());
    let mut ws = match tokio::time::timeout(
        REPLY_TIMEOUT,
        tls::connect_uplink(&url, &transport, Some(&old)),
    )
    .await
    {
        Ok(Ok(ws)) => ws,
        Ok(Err(fail)) => {
            writeln!(out, "{}", connect_fail_line(&fail, &url))?;
            return Ok(EXIT_FAILED);
        }
        Err(_) => {
            writeln!(
                out,
                "Couldn't reach the primary at {}: no answer.",
                server_of(&url)
            )?;
            return Ok(EXIT_FAILED);
        }
    };
    if let Err(line) = satellite_hello(&mut ws, host, args.egress).await? {
        let _ = ws.close(None).await;
        writeln!(out, "{line}")?;
        return Ok(EXIT_FAILED);
    }
    // As the daemon's uplink does: the primary writes a satellite's answers
    // once it has subscribed.
    let subscribe = UplinkFrame::Client {
        msg: ClientMsg::Subscribe {
            topics: vec![crate::ipc::protocol::Topic::Devices],
            renders_decisions: false,
            renders_approvals: false,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        },
    };
    ws.send(Message::Text(serde_json::to_string(&subscribe)?))
        .await?;
    let request_id = uuid::Uuid::new_v4().to_string();
    let rotate = UplinkFrame::Client {
        msg: ClientMsg::DeviceRotateToken {
            request_id: request_id.clone(),
            code,
            proof: None,
        },
    };
    ws.send(Message::Text(serde_json::to_string(&rotate)?))
        .await?;
    let answer = tokio::time::timeout(REPLY_TIMEOUT, async {
        while let Some(frame) = ws.next().await {
            let Message::Text(t) = frame? else { continue };
            match serde_json::from_str::<UplinkFrame>(&t) {
                Ok(UplinkFrame::Server {
                    msg: m @ ServerMsg::DeviceTokenRotated { .. },
                })
                | Ok(UplinkFrame::Server {
                    msg: m @ ServerMsg::DeviceAdminError { .. },
                }) if answers(&m, &request_id) => return Ok::<_, anyhow::Error>(Some(m)),
                _ => {}
            }
        }
        Ok(None)
    })
    .await;
    let _ = ws.close(None).await;
    let new = match answer {
        Ok(Ok(Some(ServerMsg::DeviceTokenRotated { token, .. }))) => token.0,
        Ok(Ok(Some(ServerMsg::DeviceAdminError { reason, .. }))) => {
            writeln!(out, "{}", rotate_refusal_line(&reason, host))?;
            return Ok(EXIT_FAILED);
        }
        _ => {
            writeln!(
                out,
                "The primary did not answer. Nothing changed here; run `nostromo device pair --satellite {host}` on the primary for a new code and try again."
            )?;
            return Ok(EXIT_FAILED);
        }
    };
    // The new token is in hand. In this order, so a crash between two writes
    // never leaves a secured token that ws:// could carry, nor loses the one
    // that still works: the old token aside, the marker, the new token, the
    // config.
    let stop = |step: SecureStep| -> Result<()> {
        if args.fail_after == Some(step) {
            bail!("stopped after writing {step:?} (test)");
        }
        Ok(())
    };
    write_atomic(
        &previous_token_path(args.token_path),
        format!("{old}\n").as_bytes(),
    )?;
    stop(SecureStep::Previous)?;
    write_atomic(&secured_marker_path(args.token_path), b"")?;
    stop(SecureStep::Marker)?;
    write_atomic(args.token_path, format!("{new}\n").as_bytes())?;
    stop(SecureStep::Token)?;
    crate::config::edit::set_uplink_url_pin(args.config_path, &url, Some(&pin))?;
    writeln!(
        out,
        "Secured: the primary's key {} ({}).",
        tls::fingerprint_of_pin(&pin).unwrap_or_default(),
        server_of(&url)
    )?;
    writeln!(
        out,
        "Token replaced; it becomes the only one when nostromd restarts."
    )?;
    writeln!(out, "Restart nostromd now: {}", restart_command())?;
    Ok(EXIT_OK)
}

/// Is `msg` the answer to `request_id`?
fn answers(msg: &ServerMsg, request_id: &str) -> bool {
    match msg {
        ServerMsg::DeviceTokenRotated { request_id: r, .. }
        | ServerMsg::DeviceAdminError { request_id: r, .. } => r == request_id,
        _ => false,
    }
}

/// The `uplink status` line for a token secured while `config.toml` still
/// says `ws://` (a stop before the config write, or a manual edit).
pub const RESECURE_LINE: &str = "The token was secured but [uplink] url is still ws://: a restart won't help. Run `nostromo uplink secure` again (with a new code from `nostromo device pair --satellite <host>` on the primary).";

/// `nostromo uplink status`: the url, whether it is pinned, and a TLS probe
/// that sends no token. With `token_path`, a secured token under a `ws://`
/// url is said first ([`RESECURE_LINE`]).
pub async fn status(
    url: &str,
    pin: Option<&str>,
    token_path: Option<&Path>,
    out: &mut impl Write,
) -> Result<i32> {
    writeln!(out, "url: {}", url.trim())?;
    if tls::scheme_of(url.trim()) == "ws"
        && token_path.is_some_and(|p| secured_marker_path(p).exists())
    {
        writeln!(out, "{RESECURE_LINE}")?;
    }
    match pin.and_then(tls::fingerprint_of_pin) {
        Some(fp) => writeln!(out, "pinned: yes ({fp})")?,
        None => writeln!(out, "pinned: no")?,
    }
    let line = match tls::probe(url, pin, PROBE_TIMEOUT).await {
        tls::Probe::KeyMatches => "wss · key matches".to_string(),
        tls::Probe::KeyChanged { fingerprint } => format!("key changed: now {fingerprint}"),
        tls::Probe::Unreachable => "unreachable".to_string(),
        tls::Probe::Plaintext => "plaintext (ws://)".to_string(),
        tls::Probe::NotPinned => {
            "wss without a pin: checked against public certificate authorities".to_string()
        }
    };
    writeln!(out, "{line}")?;
    Ok(EXIT_OK)
}

/// How long `status` waits for the handshake.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// The `host:port` of a WebSocket URL, for the confirmation line.
fn server_of(url: &str) -> String {
    url.split_once("://")
        .map_or(url, |(_, rest)| rest)
        .trim_end_matches('/')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_file_is_0600_even_over_a_looser_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a").join("uplink-token");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "old").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        write_token(&path, "secret-token").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap().trim(),
            "secret-token"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn the_server_is_shown_without_the_scheme() {
        assert_eq!(server_of("ws://10.0.0.5:47101/"), "10.0.0.5:47101");
    }
}
