//! Microsoft Graph API client with OAuth2 device-flow auth.
//!
//! # Auth lifecycle
//! On first use (or after token expiry + failed refresh) `ensure_authed` first
//! tries shelling out to `m365 util accesstoken get` (cli-microsoft365) if that
//! binary is on PATH, which reuses an existing browser-authenticated session. If
//! `m365` is unavailable or fails, an interactive sign-in is started and a
//! `DeviceFlowPrompt` is returned for the app to render.
//!
//! The interactive sign-in is the authorization code flow with PKCE and a
//! loopback redirect ([`SignInMethod::Browser`]): a person opens the prompt's
//! URL on the daemon's machine. The device-code flow
//! ([`SignInMethod::DeviceCode`]) is used only when configured, for headless
//! hosts; a failed browser sign-in never falls back to it. The daemon never
//! opens a browser.
//!
//! The resulting token is cached to `~/.cache/nostromo/graph-token.json`
//! (mode 0600, parent dir 0700).
//!
//! # Delta queries
//! `delta()` fetches changes since the last call by persisting the
//! `@odata.deltaLink` returned by Graph to a per-query file.  On the first
//! call (or if the file is missing) it uses the supplied `initial_path`.
//!
//! # The one write
//! Everything above reads or signs in. [`GraphClient::move_message`], which
//! moves one message to Archive or back to Inbox with a [`WriteToken`], is the
//! only Graph write.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use crate::data::google_client::encode_segment;
use crate::data::oauth_loopback::{Answer, Loopback, Redirect, Reply};
use crate::env_access::policy::InstanceFacts;

const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";
const LOGIN_BASE: &str = "https://login.microsoftonline.com";
/// Graph's minimum device-code polling interval.
const MIN_DEVICE_POLL: std::time::Duration = std::time::Duration::from_secs(5);
const SCOPES: &str = "Mail.Read Calendars.Read offline_access";
/// How long a browser sign-in link stays usable.
const LOOPBACK_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// Scopes of the separate, opt-in grant that lets Fred archive mail.
pub const WRITE_SCOPES: &str = "Mail.ReadWrite Mail.Read Calendars.Read offline_access";

// ── Deadlines ─────────────────────────────────────────────────────────────────
// Every wait on the network or on a child process has one of these, so nothing
// the Fred fetchers do can park for good after the network drops.

/// Longest to wait for a TCP + TLS connection to Microsoft.
pub const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
/// Longest for one whole request, body included. Fred's pages are small
/// (`$top=25` with a `$select`, one day of events): Graph answers them in well
/// under a second, so 30 s is generous for a slow link and still ends a dead
/// connection quickly. A long delta sync is many pages, each its own request.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Longest `m365 util accesstoken get` may run before it is killed. The CLI
/// starts Node and may refresh a token itself, which takes a few seconds.
pub const M365_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

// ── Public types ─────────────────────────────────────────────────────────────

/// Rendered in the Fred mailbox panel when auth is required.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceFlowPrompt {
    pub verification_uri: String,
    pub user_code: String,
    pub expires_at: DateTime<Utc>,
    /// "device_code" (Microsoft: show URL + code) or "browser" (Google loopback: open the URL, no code).
    #[serde(default = "device_code_kind")]
    pub kind: String,
    /// Configured account label, set in multi-account mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// "microsoft" | "google".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Why the last sign-in failed, in plain English and safe to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

impl DeviceFlowPrompt {
    /// Why a source is signed out: the last failure, else `ask`, which for a
    /// browser prompt also says where the link works.
    pub fn signed_out_reason(&self, ask: &str) -> String {
        match &self.notice {
            Some(notice) => notice.clone(),
            None if self.kind == "browser" => {
                format!("{ask}, from Nostromo on the Mac that runs it")
            }
            None => ask.to_owned(),
        }
    }
}

fn device_code_kind() -> String {
    "device_code".to_owned()
}

/// How a person signs in interactively.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SignInMethod {
    /// Authorization code + PKCE in a browser on this machine.
    #[default]
    Browser,
    /// A code typed into a Microsoft page on any device. For headless hosts;
    /// a tenant may block it.
    DeviceCode,
}

/// Where the client talks to and how it signs in. `Default` is production;
/// tests point the bases at a mock server and switch the `m365` CLI off.
#[derive(Debug, Clone)]
pub struct GraphOptions {
    /// Base for Graph API paths (replaces `https://graph.microsoft.com/v1.0`).
    pub graph_base: String,
    /// Base for the OAuth endpoints (replaces `https://login.microsoftonline.com`).
    pub login_base: String,
    /// Borrow a token from the `m365` CLI before signing in interactively.
    pub use_m365_cli: bool,
    pub sign_in_method: SignInMethod,
    /// How long a [`SignInMethod::Browser`] sign-in link stays usable.
    pub loopback_ttl: std::time::Duration,
    /// Floor for the device-code polling interval.
    pub min_device_poll: std::time::Duration,
    /// See [`CONNECT_TIMEOUT`].
    pub connect_timeout: std::time::Duration,
    /// See [`REQUEST_TIMEOUT`].
    pub request_timeout: std::time::Duration,
    /// See [`M365_TIMEOUT`].
    pub m365_timeout: std::time::Duration,
    /// The `m365` program to run (production: `m365` from `PATH`; tests point
    /// it at a script).
    pub m365_program: std::ffi::OsString,
}

impl Default for GraphOptions {
    fn default() -> Self {
        Self {
            graph_base: GRAPH_BASE.to_owned(),
            login_base: LOGIN_BASE.to_owned(),
            use_m365_cli: true,
            sign_in_method: SignInMethod::default(),
            loopback_ttl: LOOPBACK_TTL,
            min_device_poll: MIN_DEVICE_POLL,
            connect_timeout: CONNECT_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
            m365_timeout: M365_TIMEOUT,
            m365_program: "m365".into(),
        }
    }
}

/// A non-success HTTP answer from Graph. Typed so callers can turn it into a
/// plain-English reason (`downcast_ref` works through `anyhow` context).
#[derive(Debug)]
pub struct GraphHttpError {
    pub status: reqwest::StatusCode,
    pub url: String,
    pub body: String,
    /// The server's `Retry-After` (already capped), when it sent a usable one.
    pub retry_after: Option<std::time::Duration>,
}

impl GraphHttpError {
    /// Graph is throttling us: a 429, or a 503 that says when to come back.
    pub fn is_throttle(&self) -> bool {
        self.status == reqwest::StatusCode::TOO_MANY_REQUESTS
            || (self.status == reqwest::StatusCode::SERVICE_UNAVAILABLE
                && self.retry_after.is_some())
    }

    /// Graph says the item asked for does not exist under that id. Other 404s
    /// (a mailbox or folder that cannot be found) say nothing about the item.
    pub fn is_item_not_found(&self) -> bool {
        self.status == reqwest::StatusCode::NOT_FOUND
            && serde_json::from_str(&self.body).is_ok_and(|body| names_missing_item(&body))
    }
}

/// Whether a 404's `body` is about the item itself.
fn names_missing_item(body: &serde_json::Value) -> bool {
    body["error"]["code"] == "ErrorItemNotFound"
}

impl std::fmt::Display for GraphHttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Graph GET {} -> {}: {}",
            self.url, self.status, self.body
        )
    }
}

impl std::error::Error for GraphHttpError {}

pub use crate::data::http_backoff::{
    parse_retry_after, throttle_of, ThrottleBackoff, MAX_RETRY_AFTER,
};

/// A short plain-English reason for a failed Graph fetch, safe to show in the
/// UI and MCP results: no URLs, response bodies or tokens.
pub fn failure_reason(what: &str, e: &anyhow::Error) -> String {
    if let Some(http) = e.downcast_ref::<GraphHttpError>() {
        let code = http.status.as_u16();
        return match code {
            401 => format!("{what}: Microsoft rejected the sign-in (401); sign-in will be retried"),
            403 => format!("{what}: Microsoft denied access (403)"),
            429 => format!("{what}: Microsoft is rate limiting requests (429)"),
            500..=599 => format!("{what}: Microsoft Graph is unavailable ({code})"),
            _ => format!("{what}: Microsoft Graph returned {code}"),
        };
    }
    if e.chain().any(|c| {
        c.downcast_ref::<reqwest::Error>()
            .is_some_and(|r| r.is_connect() || r.is_timeout())
    }) {
        return format!("{what}: could not reach Microsoft Graph");
    }
    format!("{what}: unexpected response from Microsoft Graph")
}

/// A closed, content-free class for logging a failed Graph call: never a URL,
/// response body, delta token or decode error's text (those can carry mail
/// subjects and addresses). One of a fixed set of strings.
pub fn failure_class(e: &anyhow::Error) -> &'static str {
    if let Some(http) = e.downcast_ref::<GraphHttpError>() {
        return match http.status.as_u16() {
            401 => "http_401",
            403 => "http_403",
            429 => "http_429",
            400..=499 => "http_4xx",
            500..=599 => "http_5xx",
            _ => "http_other",
        };
    }
    for cause in e.chain() {
        if let Some(r) = cause.downcast_ref::<reqwest::Error>() {
            return if r.is_timeout() {
                "timeout"
            } else if r.is_connect() {
                "connect"
            } else if r.is_decode() {
                "decode"
            } else {
                "request"
            };
        }
        if cause.downcast_ref::<std::io::Error>().is_some() {
            return "local_io";
        }
    }
    "unexpected_response"
}

/// The kind of the I/O error behind `e`, if there is one (a closed set).
pub fn io_kind(e: &anyhow::Error) -> Option<std::io::ErrorKind> {
    e.chain()
        .find_map(|c| c.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind)
}

// ── Write grant ──────────────────────────────────────────────────────────────
// The second, opt-in sign-in. Nothing here touches the read token, its sign-in
// prompt or its cache file: the caller stores the grant.

/// A token within a minute of expiry counts as expired.
fn expired(expires_at: DateTime<Utc>) -> bool {
    Utc::now() >= expires_at - ChronoDuration::seconds(60)
}

/// Whether a space-separated scope list allows writing the user's own mail.
/// `Mail.ReadWrite.Shared` does not.
fn has_mail_read_write(scope: &str) -> bool {
    scope.split_whitespace().any(|s| {
        s.eq_ignore_ascii_case("Mail.ReadWrite")
            || s.eq_ignore_ascii_case("https://graph.microsoft.com/Mail.ReadWrite")
    })
}

/// An access token that may move mail. The write-consent code is the only
/// intended producer; a token borrowed from the `m365` CLI must never be passed
/// in (AC33).
pub struct WriteToken {
    access_token: String,
}

impl WriteToken {
    /// `None` unless `granted_scope` includes `Mail.ReadWrite`.
    pub fn from_grant(access_token: String, granted_scope: &str) -> Option<WriteToken> {
        has_mail_read_write(granted_scope).then_some(Self { access_token })
    }
}

impl std::fmt::Debug for WriteToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WriteToken(<redacted>)")
    }
}

// ── Message move ─────────────────────────────────────────────────────────────

/// Longest message id [`GraphClient::move_message`] accepts.
const MAX_MESSAGE_ID_LEN: usize = 512;

/// The only folders a message may be moved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveDestination {
    Archive,
    Inbox,
}

impl MoveDestination {
    /// Graph's well-known folder name.
    pub fn well_known_name(self) -> &'static str {
        match self {
            Self::Archive => "archive",
            Self::Inbox => "inbox",
        }
    }
}

/// A message that was moved.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MovedMessage {
    /// The id after the move.
    pub id: String,
}

/// Why a move failed. Carries no token, URL, message id or response body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum MoveError {
    /// Refused locally; nothing was sent.
    #[error("not a message id")]
    InvalidId,
    #[error("Microsoft denied the move (403)")]
    Forbidden,
    /// The message no longer exists under this id.
    #[error("the message is gone")]
    Gone,
    /// A 404 that does not say the message is gone.
    #[error("the destination folder was not found")]
    DestinationMissing,
    #[error("Microsoft is rate limiting requests")]
    Throttled {
        retry_after: Option<std::time::Duration>,
    },
    #[error("Microsoft Graph is unavailable ({status})")]
    Server { status: u16 },
    #[error("Microsoft rejected the sign-in (401)")]
    TokenRejected,
    /// No answer. `maybe_applied` is false only when nothing can have been sent.
    #[error("could not reach Microsoft Graph")]
    Unreachable { maybe_applied: bool },
    #[error("Microsoft Graph returned {status}")]
    Rejected { status: u16 },
    /// Success without a usable new id: the move was probably applied.
    #[error("unreadable reply from Microsoft Graph")]
    UnreadableReply,
}

impl MoveError {
    /// How long to stay quiet after this failure, counted on the caller's own
    /// `backoff`; `None` (and `backoff` untouched) unless throttled.
    pub fn backoff_wait(&self, backoff: &mut ThrottleBackoff) -> Option<std::time::Duration> {
        let Self::Throttled { retry_after } = *self else {
            return None;
        };
        backoff.throttled(
            &GraphHttpError {
                status: reqwest::StatusCode::TOO_MANY_REQUESTS,
                url: String::new(),
                body: String::new(),
                retry_after,
            }
            .into(),
        )
    }

    /// The failure a non-success answer stands for.
    async fn from_answer(resp: reqwest::Response) -> Self {
        let status = resp.status();
        match status.as_u16() {
            // Only a 429 says the move was not made: a 503 with a
            // `Retry-After` is a server error like any other 5xx.
            429 => Self::Throttled {
                retry_after: retry_after_of(&resp),
            },
            401 => Self::TokenRejected,
            403 => Self::Forbidden,
            404 => {
                let body: serde_json::Value = resp.json().await.unwrap_or_default();
                if names_missing_item(&body) {
                    Self::Gone
                } else {
                    Self::DestinationMissing
                }
            }
            code @ 500..=599 => Self::Server { status: code },
            code => Self::Rejected { status: code },
        }
    }
}

/// Whether this process may move mail at `graph_base`. A QA daemon may only
/// move mail on a loopback fake; a base that does not parse is refused.
fn may_move_mail(qa_flag: bool, graph_base: &str) -> bool {
    if !qa_flag {
        return true;
    }
    let Ok(base) = url::Url::parse(graph_base) else {
        return false;
    };
    match base.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        Some(url::Host::Domain(name)) => name == "localhost",
        None => false,
    }
}

/// A plain Graph message id: no lists, path tricks or `label:` prefixes.
fn is_message_id(id: &str) -> bool {
    (1..=MAX_MESSAGE_ID_LEN).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=_-".contains(&b))
}

/// The tokens of the write sign-in, with the scopes Microsoft granted.
#[derive(Clone, Serialize, Deserialize)]
pub struct WriteGrant {
    access_token: String,
    refresh_token: Option<String>,
    #[serde(with = "chrono::serde::ts_seconds")]
    expires_at: DateTime<Utc>,
    scope: String,
}

impl WriteGrant {
    /// A token for moving mail, if this grant is unexpired and allows it.
    pub fn write_token(&self) -> Option<WriteToken> {
        if expired(self.expires_at) {
            return None;
        }
        WriteToken::from_grant(self.access_token.clone(), &self.scope)
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub fn has_refresh_token(&self) -> bool {
        self.refresh_token.is_some()
    }

    pub fn expires_at(&self) -> DateTime<Utc> {
        self.expires_at
    }
}

impl std::fmt::Debug for WriteGrant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriteGrant")
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

/// How a write sign-in ended.
#[derive(Debug)]
pub enum WriteSignInEnd {
    Granted(WriteGrant),
    Declined,
    AdminApprovalRequired,
    /// The text of a browser sign-in's failure; `None` on the device-code path.
    Expired(Option<String>),
    Failed(Option<String>),
}

/// Why a browser sign-in failed. Holds only Microsoft's numeric AADSTS code,
/// never the rest of its answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignInFailure {
    AdminApprovalRequired,
    Declined,
    RedirectNotRegistered,
    BlockedByPolicy,
    Refused(Option<i64>),
    Unreachable,
    ScopeMissing,
    Expired,
}

impl SignInFailure {
    /// Classify an OAuth error answer, from the callback or the token endpoint.
    /// The AADSTS codes are more specific than `error`, so they go first.
    fn classify(error: Option<&str>, description: Option<&str>, codes: &[i64]) -> Self {
        let mut codes = codes.to_vec();
        codes.extend(description.map(aadsts_codes).unwrap_or_default());
        let has = |code| codes.contains(&code);
        if has(90094) || has(90095) {
            Self::AdminApprovalRequired
        } else if has(65004) {
            Self::Declined
        } else if has(50011) {
            Self::RedirectNotRegistered
        } else if has(53003) {
            Self::BlockedByPolicy
        } else if error == Some("consent_required") {
            Self::AdminApprovalRequired
        } else if error == Some("access_denied") {
            Self::Declined
        } else {
            Self::Refused(codes.first().copied())
        }
    }

    /// Plain English, safe to show: no URLs from the answer, response text or
    /// tokens.
    fn message(self) -> String {
        let fixed = match self {
            Self::AdminApprovalRequired => {
                "Your Microsoft 365 admin has to approve Nostromo before you can sign in."
            }
            Self::Declined => "The Microsoft sign-in was declined.",
            Self::RedirectNotRegistered => {
                "Microsoft does not have this redirect address registered (AADSTS50011). Add \
                 http://localhost to the app registration under \"Mobile and desktop \
                 applications\"."
            }
            Self::BlockedByPolicy => {
                "Your organisation's sign-in policy blocked this sign-in (AADSTS53003). Ask your \
                 Microsoft 365 admin."
            }
            Self::Refused(Some(code)) => {
                return format!("Microsoft refused the sign-in (AADSTS{code}).")
            }
            Self::Refused(None) => "Microsoft refused the sign-in.",
            Self::Unreachable => "Could not reach Microsoft. Please try again.",
            Self::ScopeMissing => {
                "Permission to change mail was not included in the sign-in, so it was not saved."
            }
            Self::Expired => {
                "The sign-in link expired. If Microsoft's page showed AADSTS50011, add \
                 http://localhost to the app registration."
            }
        };
        fixed.to_owned()
    }
}

/// Every `AADSTS<digits>` number in `text`.
fn aadsts_codes(text: &str) -> Vec<i64> {
    text.split("AADSTS")
        .skip(1)
        .filter_map(|rest| {
            let end = rest
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(rest.len());
            rest[..end].parse().ok()
        })
        .collect()
}

/// Microsoft answered that the read sign-in cannot be refreshed (or there is
/// nothing to refresh it with): only signing in again helps.
#[derive(Debug, thiserror::Error)]
#[error("token refresh error: {0}")]
struct RefreshRejected(String);

/// Why a write grant could not be refreshed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WriteRefreshError {
    /// Microsoft refused: the user has to sign in again.
    #[error("Microsoft rejected the write sign-in")]
    Rejected,
    /// No usable answer; trying again later may work.
    #[error("could not refresh the write sign-in")]
    Unavailable,
}

/// A started write sign-in: show [`prompt`](Self::prompt), then
/// [`wait`](Self::wait). Dropping the handle or the future cancels it.
pub struct WriteSignIn {
    client: GraphClient,
    prompt: DeviceFlowPrompt,
    flow: WriteFlow,
}

enum WriteFlow {
    Browser(Loopback),
    DeviceCode {
        device_code: String,
        interval: std::time::Duration,
    },
}

impl std::fmt::Debug for WriteSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WriteSignIn").finish_non_exhaustive()
    }
}

impl WriteSignIn {
    pub fn prompt(&self) -> &DeviceFlowPrompt {
        &self.prompt
    }

    /// Wait until the sign-in ends.
    pub async fn wait(self) -> WriteSignInEnd {
        match self.flow {
            WriteFlow::Browser(loopback) => self.client.finish_write_in_browser(loopback).await,
            WriteFlow::DeviceCode {
                device_code,
                interval,
            } => {
                let expires_at = self.prompt.expires_at;
                self.client
                    .poll_write_device_code(&device_code, interval, expires_at)
                    .await
            }
        }
    }
}

impl GraphClient {
    async fn finish_write_in_browser(&self, loopback: Loopback) -> WriteSignInEnd {
        let failed = |failure: SignInFailure| match failure {
            SignInFailure::AdminApprovalRequired => WriteSignInEnd::AdminApprovalRequired,
            SignInFailure::Declined => WriteSignInEnd::Declined,
            SignInFailure::Expired => WriteSignInEnd::Expired(Some(failure.message())),
            _ => WriteSignInEnd::Failed(Some(failure.message())),
        };
        let (resp, access_token, reply) = match self.finish_browser(loopback, WRITE_SCOPES).await {
            Ok(signed_in) => signed_in,
            Err((failure, reply)) => {
                warn!(failure = ?failure, "write sign-in failed");
                if let Some(reply) = reply {
                    reply.send(&failure.message()).await;
                }
                return failed(failure);
            }
        };
        let scope = resp.scope.unwrap_or_default();
        if !has_mail_read_write(&scope) {
            warn!(class = "scope_missing", "write sign-in failed");
            reply.send(&SignInFailure::ScopeMissing.message()).await;
            return failed(SignInFailure::ScopeMissing);
        }
        reply.send(SIGNED_IN_PAGE).await;
        WriteSignInEnd::Granted(WriteGrant {
            access_token,
            refresh_token: resp.refresh_token,
            expires_at: expiry_in(resp.expires_in),
            scope,
        })
    }

    async fn poll_write_device_code(
        &self,
        device_code: &str,
        interval: std::time::Duration,
        expires_at: DateTime<Utc>,
    ) -> WriteSignInEnd {
        let params = device_code_grant(device_code);
        loop {
            tokio::time::sleep(interval).await;
            if Utc::now() > expires_at {
                return WriteSignInEnd::Expired(None);
            }

            // Network trouble, a 5xx, throttling or an unreadable answer: poll
            // again until the deadline.
            let resp = match self.post_token(&params).await {
                Ok(r) if is_transient(r.status()) => {
                    warn!(class = "http_transient", "write sign-in poll failed");
                    continue;
                }
                Ok(r) => r.json::<TokenResponse>().await,
                Err(e) => Err(e),
            };
            let resp = match resp {
                Ok(v) => v,
                Err(e) => {
                    let e = anyhow::Error::from(e);
                    warn!(class = failure_class(&e), "write sign-in poll failed");
                    continue;
                }
            };

            // The AADSTS codes are more specific than `error`: check them first.
            let has_code = |code| resp.error_codes.contains(&code);
            let error = resp.error.as_deref();
            if has_code(90094) || has_code(90095) || error == Some("consent_required") {
                return WriteSignInEnd::AdminApprovalRequired;
            }
            if has_code(65004) {
                return WriteSignInEnd::Declined;
            }
            match error {
                Some("authorization_declined" | "access_denied") => {
                    return WriteSignInEnd::Declined
                }
                Some("expired_token") => return WriteSignInEnd::Expired(None),
                Some("authorization_pending") => continue,
                Some("slow_down") => {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    continue;
                }
                Some(_) => {
                    warn!(class = "oauth_error", "write sign-in failed");
                    return WriteSignInEnd::Failed(None);
                }
                None => {}
            }

            if let Some(access_token) = resp.access_token {
                let scope = resp.scope.unwrap_or_default();
                if !has_mail_read_write(&scope) {
                    warn!(class = "scope_missing", "write sign-in failed");
                    return WriteSignInEnd::Failed(None);
                }
                return WriteSignInEnd::Granted(WriteGrant {
                    access_token,
                    refresh_token: resp.refresh_token,
                    expires_at: expiry_in(resp.expires_in),
                    scope,
                });
            }
        }
    }
}

/// The browser tab's page after a successful sign-in.
const SIGNED_IN_PAGE: &str = "Nostromo is signed in to Microsoft 365. You can close this tab.";

// ── OAuth request fields ──────────────────────────────────────────────────────

/// An answer worth asking again for, whatever its body says.
fn is_transient(status: reqwest::StatusCode) -> bool {
    status.is_server_error() || status == reqwest::StatusCode::TOO_MANY_REQUESTS
}

fn expiry_in(expires_in: Option<u64>) -> DateTime<Utc> {
    Utc::now() + ChronoDuration::seconds(expires_in.unwrap_or(3600) as i64)
}

fn device_code_grant(device_code: &str) -> [(&str, &str); 2] {
    [
        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
        ("device_code", device_code),
    ]
}

fn refresh_grant<'a>(refresh_token: &'a str, scope: &'a str) -> [(&'a str, &'a str); 3] {
    [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("scope", scope),
    ]
}

// ── Internal types ────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TokenState {
    access_token: String,
    refresh_token: Option<String>,
    #[serde(with = "chrono::serde::ts_seconds")]
    expires_at: DateTime<Utc>,
}

impl TokenState {
    fn is_expired(&self) -> bool {
        expired(self.expires_at)
    }
}

#[derive(Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: Option<String>,
    refresh_token: Option<String>,
    expires_in: Option<u64>,
    error: Option<String>,
    #[serde(default)]
    error_codes: Vec<i64>,
    /// Read only for its `AADSTS` number; never kept, shown or logged.
    error_description: Option<String>,
    scope: Option<String>,
}

// ── GraphClient ───────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct GraphClient {
    http: reqwest::Client,
    token: Arc<Mutex<Option<TokenState>>>,
    cache_path: PathBuf,
    client_id: String,
    tenant: String,
    /// True while a device flow is starting or its poll task is in flight.
    /// Prevents spawning multiple concurrent poll tasks (each with its own
    /// device code) when `ensure_authed` is called repeatedly while sign-in is
    /// pending. Taken and released through [`DeviceFlowClaim`], so a caller
    /// cancelled mid-start never leaves it set.
    device_flow_active: Arc<AtomicBool>,
    /// Counts completed Graph pages and token acquisitions of this handle; the
    /// fetchers' iteration deadline and watchdog treat a move as liveness (see
    /// `fred_supervisor`). Per handle: see [`GraphClient::with_own_progress`].
    progress: Arc<AtomicU64>,
    /// The prompt of the device flow in flight (cleared when it ends), so every
    /// caller sharing this client shows the same code instead of starting its own.
    pending_prompt: Arc<Mutex<Option<DeviceFlowPrompt>>>,
    /// Why the last interactive read sign-in failed; the next prompt says so.
    last_failure: Arc<StdMutex<Option<SignInFailure>>>,
    opts: GraphOptions,
}

impl GraphClient {
    /// Create a new client, loading any cached token from `cache_path`.
    pub async fn new(client_id: String, tenant: String, cache_path: PathBuf) -> Result<Self> {
        Self::with_options(client_id, tenant, cache_path, GraphOptions::default()).await
    }

    /// The process-wide client for `(client_id, tenant, cache_path)`. The Fred
    /// mailbox and calendar sources both call this so they share one token and
    /// one sign-in (two clients would ask for two). The first caller's `opts`
    /// are the ones used.
    pub async fn shared(
        client_id: String,
        tenant: String,
        cache_path: PathBuf,
        opts: GraphOptions,
    ) -> Result<Self> {
        type Key = (String, String, PathBuf);
        static REGISTRY: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<Key, GraphClient>>,
        > = std::sync::OnceLock::new();
        let registry = REGISTRY.get_or_init(Default::default);
        let key = (client_id.clone(), tenant.clone(), cache_path.clone());
        if let Some(existing) = registry.lock().expect("graph registry").get(&key) {
            return Ok(existing.clone());
        }
        let client = Self::with_options(client_id, tenant, cache_path, opts).await?;
        Ok(registry
            .lock()
            .expect("graph registry")
            .entry(key)
            .or_insert(client)
            .clone())
    }

    /// Create a client with explicit endpoints/sign-in options.
    pub async fn with_options(
        client_id: String,
        tenant: String,
        cache_path: PathBuf,
        opts: GraphOptions,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(concat!("nostromo/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(opts.connect_timeout)
            .timeout(opts.request_timeout)
            .build()
            .context("building reqwest client")?;

        let token = load_cached_token(&cache_path);

        Ok(Self {
            http,
            token: Arc::new(Mutex::new(token)),
            cache_path,
            client_id,
            tenant,
            device_flow_active: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(AtomicU64::new(0)),
            pending_prompt: Arc::new(Mutex::new(None)),
            last_failure: Arc::new(StdMutex::new(None)),
            opts,
        })
    }

    /// The sign-in prompt of the device flow in flight, if any.
    pub async fn pending_prompt(&self) -> Option<DeviceFlowPrompt> {
        self.pending_prompt.lock().await.clone()
    }

    /// How many Graph pages and tokens have arrived so far through this handle.
    /// The Fred loops' iteration deadline and watchdog count a move as liveness.
    pub fn progress(&self) -> Arc<AtomicU64> {
        self.progress.clone()
    }

    /// A handle sharing this client's token, sign-in state and HTTP client but
    /// counting its own [`progress`](Self::progress). The mailbox and calendar
    /// sources share one client; each takes its own handle so one source's
    /// pages can neither extend the other's deadline nor hide its stall.
    pub fn with_own_progress(&self) -> Self {
        Self {
            progress: Arc::new(AtomicU64::new(0)),
            ..self.clone()
        }
    }

    /// Ensure the client is authenticated.
    ///
    /// Returns `None` when a valid token is present.
    /// Returns `Some(DeviceFlowPrompt)` when interactive sign-in is needed; a
    /// background task will complete the flow and update the token.
    ///
    /// No lock is held across a network call or the `m365` shell-out: the
    /// mailbox and calendar sources share this client, and one stuck call under
    /// a lock would stall both.
    pub async fn ensure_authed(&self) -> Result<Option<DeviceFlowPrompt>> {
        // Read the token under the lock, then let go before any I/O.
        let current = self.token.lock().await.clone();

        // A refresh that got no answer; see `refresh_is_final`.
        let mut unanswered = None;
        if let Some(tok) = current {
            if !tok.is_expired() {
                self.signed_in();
                return Ok(None);
            }
            // Try refreshing.
            if let Some(rt) = tok.refresh_token.as_deref() {
                match self.do_refresh(rt).await {
                    Ok(new_tok) => {
                        persist_token(&self.cache_path, &new_tok)?;
                        *self.token.lock().await = Some(new_tok);
                        self.signed_in();
                        return Ok(None);
                    }
                    Err(e) => {
                        // Another caller may have refreshed while we waited.
                        if self.has_valid_token().await {
                            return Ok(None);
                        }
                        warn!(
                            class = failure_class(&e),
                            "token refresh failed, falling through to sign-in"
                        );
                        if !self.refresh_is_final(&e) {
                            unanswered = Some(e);
                        }
                    }
                }
            }
        }

        // No valid token — try m365 CLI first, fall back to signing in.
        if self.opts.use_m365_cli {
            if let Some(tok) = try_m365_token(&self.opts.m365_program, self.opts.m365_timeout).await
            {
                info!("graph token acquired via m365 CLI");
                self.progress.fetch_add(1, Ordering::Relaxed);
                persist_token(&self.cache_path, &tok)?;
                *self.token.lock().await = Some(tok);
                self.signed_in();
                return Ok(None);
            }
        }

        // Offline or Microsoft is down: keep what we have and try again,
        // unless a sign-in is already known to be needed.
        if let Some(e) = unanswered {
            if self.pending_prompt().await.is_none() {
                return Err(e);
            }
        }

        // Claim the device flow so two sources sharing this client cannot both
        // begin one (two sign-in codes). The claim is an atomic flag, not a
        // lock held across the request; its guard clears it on failure AND on
        // cancellation (the iteration deadline or a watchdog abort dropping
        // this future mid-request), so a cut start never wedges sign-in.
        let Some(claim) = DeviceFlowClaim::take(&self.device_flow_active) else {
            // Sign-in still pending: keep showing its prompt. No prompt yet
            // means the flow is starting (or has just completed: the token is
            // stored before the prompt is cleared).
            if let Some(prompt) = self.pending_prompt().await {
                return Ok(Some(prompt));
            }
            if self.has_valid_token().await {
                return Ok(None);
            }
            bail!("sign-in is starting");
        };
        let prompt = match self.opts.sign_in_method {
            SignInMethod::Browser => self.start_browser_flow().await?,
            SignInMethod::DeviceCode => self.start_device_flow().await?,
        };
        // The poll task now owns the flag and clears it when the flow ends.
        claim.hand_to_poll_task();
        Ok(Some(prompt))
    }

    /// Start the opt-in sign-in that adds `Mail.ReadWrite`. The caller owns
    /// the returned handle and its polling; nothing is spawned or stored.
    pub async fn begin_write_sign_in(&self) -> Result<WriteSignIn> {
        let (flow, prompt) = match self.opts.sign_in_method {
            SignInMethod::Browser => {
                let (loopback, prompt) = self.bind_browser_sign_in(WRITE_SCOPES).await?;
                (WriteFlow::Browser(loopback), prompt)
            }
            SignInMethod::DeviceCode => {
                let (dc, prompt) = self.request_device_code(WRITE_SCOPES).await?;
                let flow = WriteFlow::DeviceCode {
                    interval: self.poll_interval(dc.interval),
                    device_code: dc.device_code,
                };
                (flow, prompt)
            }
        };
        Ok(WriteSignIn {
            client: self.clone(),
            prompt,
            flow,
        })
    }

    /// Refresh a write grant. The result keeps the old refresh token and scope
    /// when the answer has none; a narrowed scope shows in
    /// [`WriteGrant::write_token`].
    pub async fn refresh_write_grant(
        &self,
        grant: &WriteGrant,
    ) -> Result<WriteGrant, WriteRefreshError> {
        let Some(refresh_token) = grant.refresh_token.as_deref() else {
            return Err(WriteRefreshError::Rejected);
        };
        let unavailable = |e: reqwest::Error| {
            let e = anyhow::Error::from(e);
            warn!(class = failure_class(&e), "write grant refresh failed");
            WriteRefreshError::Unavailable
        };

        let resp = self
            .post_token(&refresh_grant(refresh_token, WRITE_SCOPES))
            .await
            .map_err(unavailable)?;
        if is_transient(resp.status()) {
            warn!(class = "http_transient", "write grant refresh failed");
            return Err(WriteRefreshError::Unavailable);
        }
        let resp: TokenResponse = resp.json().await.map_err(unavailable)?;

        if resp.error.is_some() {
            warn!(class = "oauth_error", "write grant refresh rejected");
            return Err(WriteRefreshError::Rejected);
        }
        let Some(access_token) = resp.access_token else {
            warn!(class = "unexpected_response", "write grant refresh failed");
            return Err(WriteRefreshError::Unavailable);
        };
        Ok(WriteGrant {
            access_token,
            refresh_token: resp.refresh_token.or_else(|| grant.refresh_token.clone()),
            expires_at: expiry_in(resp.expires_in),
            scope: resp.scope.unwrap_or_else(|| grant.scope.clone()),
        })
    }

    /// Move one message to `destination`, in exactly one attempt: no retry, no
    /// refresh and no fallback to the read token. Leaves this client's token,
    /// [`progress`](Self::progress) and backoff alone.
    ///
    /// The id changes with the folder, so undo must use the returned one
    /// (AC18). `Prefer: IdType="ImmutableId"` is deliberately not requested:
    /// the inbox delta, the detail reads and the saved delta links all use
    /// default ids and would have to switch together.
    ///
    /// Microsoft does not document what a move to `archive` does when the
    /// mailbox has never had an Archive folder. So only `ErrorItemNotFound`
    /// counts as [`MoveError::Gone`]; any other 404 is
    /// [`MoveError::DestinationMissing`], so the caller puts the row back
    /// rather than claim the message was deleted. The real behaviour is a
    /// manual check, never an automated one.
    ///
    /// A QA daemon (`NOSTROMO_QA_DAEMON=1`) gets [`MoveError::Forbidden`],
    /// with nothing sent, unless Graph is a loopback fake.
    pub async fn move_message(
        &self,
        token: &WriteToken,
        message_id: &str,
        destination: MoveDestination,
        limit: std::time::Duration,
    ) -> Result<MovedMessage, MoveError> {
        // The flag alone, not `is_qa_instance`: a badly isolated QA daemon
        // must be refused too.
        let qa_flag = InstanceFacts::from_process().qa_flag;
        self.move_message_as(qa_flag, token, message_id, destination, limit)
            .await
    }

    /// Whether this process refuses every move itself: the
    /// [`MoveError::Forbidden`] then says nothing about Microsoft's permission.
    pub fn refuses_moves_locally(&self) -> bool {
        !may_move_mail(InstanceFacts::from_process().qa_flag, &self.opts.graph_base)
    }

    /// [`move_message`](Self::move_message) with the QA flag passed in.
    async fn move_message_as(
        &self,
        qa_flag: bool,
        token: &WriteToken,
        message_id: &str,
        destination: MoveDestination,
        limit: std::time::Duration,
    ) -> Result<MovedMessage, MoveError> {
        if !may_move_mail(qa_flag, &self.opts.graph_base) {
            return Err(MoveError::Forbidden);
        }
        if !is_message_id(message_id) {
            return Err(MoveError::InvalidId);
        }
        let move_url = format!(
            "{}/me/messages/{}/move",
            self.opts.graph_base,
            encode_segment(message_id)
        );
        let resp = self
            .http
            .post(&move_url)
            .bearer_auth(&token.access_token)
            .json(&serde_json::json!({ "destinationId": destination.well_known_name() }))
            .timeout(limit)
            .send()
            .await
            .map_err(|e| MoveError::Unreachable {
                maybe_applied: !(e.is_connect() || e.is_builder()),
            })?;

        if !resp.status().is_success() {
            return Err(MoveError::from_answer(resp).await);
        }
        resp.json::<MovedMessage>()
            .await
            .ok()
            .filter(|moved| !moved.id.is_empty())
            .ok_or(MoveError::UnreadableReply)
    }

    async fn has_valid_token(&self) -> bool {
        self.token
            .lock()
            .await
            .as_ref()
            .is_some_and(|t| !t.is_expired())
    }

    /// Fetch a JSON resource from Graph (full URL or path under GRAPH_BASE).
    ///
    /// A 401 gets one refresh-and-retry. The first answer and the retried one
    /// go through the same status check, so a failed retry can never be read
    /// as data.
    pub async fn get_json<T: DeserializeOwned>(&self, url: &str) -> Result<T> {
        self.get_json_with_headers(url, &[]).await
    }

    /// [`get_json`](Self::get_json) with extra request headers (e.g. Graph's
    /// `Prefer: outlook.body-content-type="text"`).
    pub async fn get_json_with_headers<T: DeserializeOwned>(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<T> {
        let url = self.absolute_url(url);
        let mut resp = self.authenticated_get(&url, headers).await?;

        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            // If the token cannot be refreshed it is no good any more: forget
            // it so the next `ensure_authed` borrows a new one or starts the
            // device flow.
            if let Err(e) = self.refresh_once().await {
                if self.refresh_is_final(&e) {
                    *self.token.lock().await = None;
                }
                return Err(e.context(GraphHttpError {
                    status: reqwest::StatusCode::UNAUTHORIZED,
                    url,
                    body: String::new(),
                    retry_after: None,
                }));
            }
            resp = self.authenticated_get(&url, headers).await?;
        }

        let resp = ensure_success(resp, &url).await?;
        let page = resp.json::<T>().await.context("deserialising Graph JSON")?;
        self.progress.fetch_add(1, Ordering::Relaxed);
        Ok(page)
    }

    /// Fetch a delta page set.
    ///
    /// Uses the persisted delta link if present; falls back to `initial_path`.
    /// Follows `@odata.nextLink` pagination, persists `@odata.deltaLink`, and
    /// returns `(items, delta_link)`.
    pub async fn delta<T: DeserializeOwned>(
        &self,
        initial_path: &str,
        delta_link_file: &Path,
    ) -> Result<(Vec<T>, String)> {
        let start_url = if delta_link_file.exists() {
            tokio::fs::read_to_string(delta_link_file)
                .await
                .unwrap_or_else(|_| self.absolute_url(initial_path))
                .trim()
                .to_owned()
        } else {
            self.absolute_url(initial_path)
        };

        let mut items: Vec<T> = Vec::new();
        let mut next_url: Option<String> = Some(start_url);
        let mut delta_link = String::new();

        while let Some(url) = next_url.take() {
            let page: serde_json::Value = self
                .get_json(&url)
                .await
                .with_context(|| format!("delta fetch {url}"))?;

            for item in page_values(&page, &url)? {
                match serde_json::from_value::<T>(item.clone()) {
                    Ok(t) => items.push(t),
                    Err(e) => {
                        warn!(class = ?e.classify(), "skipping delta item, deserialise error")
                    }
                }
            }

            // Prefer deltaLink (end of set) over nextLink (more pages).
            if let Some(dl) = page.get("@odata.deltaLink").and_then(|v| v.as_str()) {
                delta_link = dl.to_owned();
            } else if let Some(nl) = page.get("@odata.nextLink").and_then(|v| v.as_str()) {
                next_url = Some(nl.to_owned());
            }
        }

        // Persist the delta link for next call.
        if !delta_link.is_empty() {
            if let Some(parent) = delta_link_file.parent() {
                let _ = tokio::fs::create_dir_all(parent).await;
            }
            // Write-then-rename so a reader (or a crash) never sees the
            // truncated, half-written file a plain overwrite leaves.
            let tmp = delta_link_file.with_extension("delta.tmp");
            if tokio::fs::write(&tmp, &delta_link).await.is_ok() {
                let _ = tokio::fs::rename(&tmp, delta_link_file).await;
            }
        }

        Ok((items, delta_link))
    }

    /// Fetch all pages of a collection endpoint (no delta tracking).
    ///
    /// Follows `@odata.nextLink` pagination and returns every item.
    /// Use this for endpoints where you want the full current state on every
    /// call rather than incremental changes (e.g. `calendarView`).
    pub async fn get_paged<T: DeserializeOwned>(&self, initial_path: &str) -> Result<Vec<T>> {
        Ok(self.get_paged_capped(initial_path, usize::MAX).await?.0)
    }

    /// [`get_paged`](Self::get_paged) that reads at most `max_pages` pages. The
    /// flag is true when Graph still offered a next page: the items are then a
    /// prefix of the collection, not all of it.
    pub async fn get_paged_capped<T: DeserializeOwned>(
        &self,
        initial_path: &str,
        max_pages: usize,
    ) -> Result<(Vec<T>, bool)> {
        let mut items: Vec<T> = Vec::new();
        let mut next_url: Option<String> = Some(self.absolute_url(initial_path));
        let mut pages = 0usize;

        while let Some(url) = next_url.take() {
            if pages >= max_pages {
                return Ok((items, true));
            }
            pages += 1;
            let page: serde_json::Value = self
                .get_json(&url)
                .await
                .with_context(|| format!("paged fetch {url}"))?;

            for item in page_values(&page, &url)? {
                match serde_json::from_value::<T>(item.clone()) {
                    Ok(t) => items.push(t),
                    Err(e) => {
                        warn!(class = ?e.classify(), "skipping paged item, deserialise error")
                    }
                }
            }

            next_url = page
                .get("@odata.nextLink")
                .and_then(|v| v.as_str())
                .map(|s| s.to_owned());
        }

        Ok((items, false))
    }

    // ── Private helpers ───────────────────────────────────────────────────────

    async fn authenticated_get(
        &self,
        url: &str,
        headers: &[(&str, &str)],
    ) -> Result<reqwest::Response> {
        let token = {
            let guard = self.token.lock().await;
            guard
                .as_ref()
                .map(|t| t.access_token.clone())
                .unwrap_or_default()
        };

        let mut req = self.http.get(url).bearer_auth(&token);
        for (name, value) in headers {
            req = req.header(*name, *value);
        }
        req.send().await.with_context(|| format!("GET {url}"))
    }

    async fn refresh_once(&self) -> Result<()> {
        let refresh_token = {
            let guard = self.token.lock().await;
            guard
                .as_ref()
                .and_then(|t| t.refresh_token.clone())
                .ok_or_else(|| RefreshRejected("no refresh token available".to_owned()))?
        };

        let new_tok = self.do_refresh(&refresh_token).await?;
        persist_token(&self.cache_path, &new_tok)?;
        *self.token.lock().await = Some(new_tok);
        self.progress.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Whether a failed refresh means signing in again. A device code cannot
    /// be issued without Microsoft answering, so that path always moves on. A
    /// browser link is built locally: offering one while Microsoft cannot be
    /// reached would replace good data with "signed out".
    fn refresh_is_final(&self, e: &anyhow::Error) -> bool {
        self.opts.sign_in_method == SignInMethod::DeviceCode
            || e.downcast_ref::<RefreshRejected>().is_some()
    }

    async fn do_refresh(&self, refresh_token: &str) -> Result<TokenState> {
        let resp = self
            .post_token(&refresh_grant(refresh_token, SCOPES))
            .await
            .context("refresh token request")?;
        if is_transient(resp.status()) {
            return Err(GraphHttpError {
                status: resp.status(),
                url: "token endpoint".to_owned(),
                body: String::new(),
                retry_after: retry_after_of(&resp),
            }
            .into());
        }
        let resp: TokenResponse = resp.json().await.context("parsing refresh response")?;

        if let Some(err) = resp.error {
            return Err(RefreshRejected(err).into());
        }

        let access_token = resp
            .access_token
            .ok_or_else(|| anyhow::anyhow!("no access_token in refresh response"))?;
        Ok(TokenState {
            access_token,
            refresh_token: resp.refresh_token,
            expires_at: expiry_in(resp.expires_in),
        })
    }

    /// `POST .../token` with this client's id and the grant's own fields.
    async fn post_token(&self, grant: &[(&str, &str)]) -> reqwest::Result<reqwest::Response> {
        let url = format!("{}/{}/oauth2/v2.0/token", self.opts.login_base, self.tenant);
        let mut params = vec![("client_id", self.client_id.as_str())];
        params.extend_from_slice(grant);
        self.http.post(&url).form(&params).send().await
    }

    /// Ask for a device code covering `scope`.
    async fn request_device_code(
        &self,
        scope: &str,
    ) -> Result<(DeviceCodeResponse, DeviceFlowPrompt)> {
        let url = format!(
            "{}/{}/oauth2/v2.0/devicecode",
            self.opts.login_base, self.tenant
        );
        let params = [("client_id", self.client_id.as_str()), ("scope", scope)];

        let dc: DeviceCodeResponse = self
            .http
            .post(&url)
            .form(&params)
            .send()
            .await
            .context("device code request")?
            .json()
            .await
            .context("parsing device code response")?;

        let expires_at = Utc::now() + ChronoDuration::seconds(dc.expires_in as i64);
        let prompt = DeviceFlowPrompt {
            verification_uri: dc.verification_uri.clone(),
            user_code: dc.user_code.clone(),
            expires_at,
            kind: device_code_kind(),
            account: None,
            provider: None,
            notice: None,
        };
        Ok((dc, prompt))
    }

    fn poll_interval(&self, seconds: u64) -> std::time::Duration {
        std::time::Duration::from_secs(seconds).max(self.opts.min_device_poll)
    }

    // ── Browser sign-in ───────────────────────────────────────────────────────

    /// Bind the loopback listener and build the prompt whose URL leads back
    /// to it.
    async fn bind_browser_sign_in(&self, scope: &str) -> Result<(Loopback, DeviceFlowPrompt)> {
        let loopback = Loopback::bind(Redirect::Localhost, self.opts.loopback_ttl)
            .await
            .context("binding loopback listener")?;
        let authorize = format!(
            "{}/{}/oauth2/v2.0/authorize",
            self.opts.login_base, self.tenant
        );
        let url = url::Url::parse_with_params(
            &authorize,
            [
                ("client_id", self.client_id.as_str()),
                ("response_type", "code"),
                ("redirect_uri", loopback.redirect_uri()),
                ("response_mode", "query"),
                ("scope", scope),
                ("state", loopback.state()),
                ("code_challenge", loopback.challenge()),
                ("code_challenge_method", "S256"),
                // Not `consent`, which asks the user to consent even to an
                // app an admin has already approved.
                ("prompt", "select_account"),
            ],
        )
        .context("building the Microsoft sign-in URL")?;
        let ttl = ChronoDuration::from_std(self.opts.loopback_ttl).unwrap_or_default();
        let prompt = DeviceFlowPrompt {
            verification_uri: url.to_string(),
            user_code: String::new(),
            expires_at: Utc::now() + ttl,
            kind: "browser".to_owned(),
            account: None,
            provider: Some("microsoft".to_owned()),
            notice: None,
        };
        Ok((loopback, prompt))
    }

    /// Wait for the redirect and exchange its code, once (a code is single
    /// use). The caller answers the returned browser tab; a failure has one
    /// unless the link expired.
    async fn finish_browser(
        &self,
        loopback: Loopback,
        scope: &str,
    ) -> Result<(TokenResponse, String, Reply), (SignInFailure, Option<Reply>)> {
        let Some(callback) = loopback.wait().await else {
            return Err((SignInFailure::Expired, None));
        };
        let code = match callback.answer {
            Answer::Code(code) => code,
            Answer::Error { error, description } => {
                let failure = SignInFailure::classify(Some(&error), description.as_deref(), &[]);
                return Err((failure, Some(callback.reply)));
            }
        };
        let grant = [
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", callback.redirect_uri.as_str()),
            ("code_verifier", callback.verifier.as_str()),
            ("scope", scope),
        ];
        let answer = match self.post_token(&grant).await {
            Ok(r) if !is_transient(r.status()) => r.json::<TokenResponse>().await.ok(),
            _ => None,
        };
        let failure = match answer {
            Some(mut resp) if resp.error.is_none() && resp.error_codes.is_empty() => {
                match resp.access_token.take() {
                    Some(access_token) => return Ok((resp, access_token, callback.reply)),
                    None => SignInFailure::Unreachable,
                }
            }
            Some(resp) => SignInFailure::classify(
                resp.error.as_deref(),
                resp.error_description.as_deref(),
                &resp.error_codes,
            ),
            None => SignInFailure::Unreachable,
        };
        Err((failure, Some(callback.reply)))
    }

    /// Publish a browser prompt and spawn the task that completes it.
    async fn start_browser_flow(&self) -> Result<DeviceFlowPrompt> {
        let (loopback, mut prompt) = self.bind_browser_sign_in(SCOPES).await?;
        prompt.notice = self.last_failure().map(SignInFailure::message);

        *self.pending_prompt.lock().await = Some(prompt.clone());

        // No await from here to the return: once the prompt is published the
        // task is always spawned, and the caller hands it the claim.
        let client = self.clone();
        tokio::spawn(async move { client.complete_browser_flow(loopback).await });

        Ok(prompt)
    }

    async fn complete_browser_flow(&self, loopback: Loopback) {
        let (page, reply) = match self.finish_browser(loopback, SCOPES).await {
            Ok((resp, access_token, reply)) => {
                self.signed_in();
                self.store_interactive_token(TokenState {
                    access_token,
                    refresh_token: resp.refresh_token,
                    expires_at: expiry_in(resp.expires_in),
                })
                .await;
                (SIGNED_IN_PAGE.to_owned(), Some(reply))
            }
            Err((failure, reply)) => {
                warn!(failure = ?failure, "browser sign-in failed");
                *self.last_failure.lock().unwrap_or_else(|e| e.into_inner()) = Some(failure);
                (failure.message(), reply)
            }
        };
        // The outcome is already recorded: clear the prompt only now.
        self.end_interactive_flow().await;
        if let Some(reply) = reply {
            reply.send(&page).await;
        }
    }

    fn last_failure(&self) -> Option<SignInFailure> {
        *self.last_failure.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A token arrived: the last sign-in failure is history.
    fn signed_in(&self) {
        *self.last_failure.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    async fn store_interactive_token(&self, tok: TokenState) {
        match persist_token(&self.cache_path, &tok) {
            Ok(_) => info!("graph token persisted to {}", self.cache_path.display()),
            Err(e) => warn!(
                class = failure_class(&e),
                io_kind = ?io_kind(&e),
                "could not persist graph token"
            ),
        }
        *self.token.lock().await = Some(tok);
    }

    async fn end_interactive_flow(&self) {
        *self.pending_prompt.lock().await = None;
        self.device_flow_active.store(false, Ordering::Release);
    }

    // ── Device-code sign-in ───────────────────────────────────────────────────

    async fn start_device_flow(&self) -> Result<DeviceFlowPrompt> {
        let (dc, prompt) = self.request_device_code(SCOPES).await?;
        let expires_at = prompt.expires_at;

        *self.pending_prompt.lock().await = Some(prompt.clone());

        // No await from here to the return: once the prompt is published the
        // poll task is always spawned, and the caller hands it the claim.
        // Spawn background poll task.
        let client = self.clone();
        let device_code = dc.device_code.clone();
        let poll_interval = self.poll_interval(dc.interval);
        tokio::spawn(async move {
            client
                .poll_device_code(&device_code, poll_interval, expires_at)
                .await;
        });

        Ok(prompt)
    }

    async fn poll_device_code(
        &self,
        device_code: &str,
        interval: std::time::Duration,
        deadline: DateTime<Utc>,
    ) {
        let params = device_code_grant(device_code);

        loop {
            tokio::time::sleep(interval).await;
            if Utc::now() > deadline {
                warn!("device flow expired before sign-in completed");
                break;
            }

            let resp: TokenResponse = match self.post_token(&params).await {
                // Azure answers "still pending" / "expired" with HTTP 400 and a
                // JSON `error` body, so the body (not the status) decides.
                Ok(r) => match r.json().await {
                    Ok(v) => v,
                    Err(e) => {
                        let e = anyhow::Error::from(e);
                        warn!(class = failure_class(&e), "device poll JSON error");
                        continue;
                    }
                },
                Err(e) => {
                    let e = anyhow::Error::from(e);
                    warn!(class = failure_class(&e), "device poll request error");
                    continue;
                }
            };

            match resp.error.as_deref() {
                Some("authorization_pending") => continue,
                Some("slow_down") => {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                    continue;
                }
                Some(other) => {
                    warn!("device flow terminal error: {other}");
                    break;
                }
                None => {}
            }

            if let Some(access_token) = resp.access_token {
                let tok = TokenState {
                    access_token,
                    refresh_token: resp.refresh_token,
                    expires_at: expiry_in(resp.expires_in),
                };

                self.signed_in();
                self.store_interactive_token(tok).await;
                break;
            }
        }
        // The token (on success) is already stored: clear the prompt only now.
        self.end_interactive_flow().await;
    }
}

/// The device-flow claim of one `ensure_authed` caller. Dropping it (an error,
/// or the caller's future cancelled at any await) releases the claim; only a
/// started flow, whose prompt is published and whose poll task is running,
/// keeps it, via [`hand_to_poll_task`](Self::hand_to_poll_task).
struct DeviceFlowClaim<'a> {
    flag: &'a AtomicBool,
    keep: bool,
}

impl<'a> DeviceFlowClaim<'a> {
    /// The claim, or `None` when another caller holds it.
    fn take(flag: &'a AtomicBool) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self { flag, keep: false })
    }

    fn hand_to_poll_task(mut self) {
        self.keep = true;
    }
}

impl Drop for DeviceFlowClaim<'_> {
    fn drop(&mut self) {
        if !self.keep {
            self.flag.store(false, Ordering::Release);
        }
    }
}

// ── m365 CLI token acquisition ────────────────────────────────────────────────

/// Try to get a Graph access token by shelling out to the `m365` CLI.
///
/// Runs: `m365 util accesstoken get --resource https://graph.microsoft.com`
/// Returns `None` if m365 is not installed, not authenticated, returns an error,
/// or does not finish within `limit` (the child is killed; the next poll tries
/// again).
async fn try_m365_token(
    program: &std::ffi::OsStr,
    limit: std::time::Duration,
) -> Option<TokenState> {
    let mut command = tokio::process::Command::new(program);
    command
        .args([
            "util",
            "accesstoken",
            "get",
            "--resource",
            "https://graph.microsoft.com",
        ])
        .stdin(std::process::Stdio::null())
        // Dropping the future (the deadline below) kills the child.
        .kill_on_drop(true);
    let output = match tokio::time::timeout(limit, command.output()).await {
        Ok(result) => result.ok()?,
        Err(_) => {
            warn!(
                "m365 accesstoken get did not finish in {}s; killed it, will try again next poll",
                limit.as_secs()
            );
            return None;
        }
    };

    if !output.status.success() {
        debug!("m365 accesstoken get failed (exit {})", output.status);
        return None;
    }

    // The command outputs a raw JWT string (may be wrapped in quotes or have
    // trailing whitespace/newlines).
    let raw = String::from_utf8(output.stdout).ok()?;
    let token_str = raw.trim().trim_matches('"').to_owned();

    if token_str.is_empty() {
        return None;
    }

    // Decode the JWT payload (middle segment) to read the `exp` claim.
    let expires_at =
        jwt_expiry(&token_str).unwrap_or_else(|| Utc::now() + ChronoDuration::seconds(45 * 60));

    Some(TokenState {
        access_token: token_str,
        refresh_token: None, // m365 handles its own refresh
        expires_at,
    })
}

/// Parse the `exp` Unix timestamp out of a JWT payload without a crypto library.
fn jwt_expiry(token: &str) -> Option<DateTime<Utc>> {
    use base64::Engine;
    let payload_b64 = token.split('.').nth(1)?;
    // JWT uses base64url without padding.
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64)
        .ok()?;
    let json: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    let exp = json.get("exp")?.as_i64()?;
    DateTime::from_timestamp(exp, 0)
}

// ── Token persistence ─────────────────────────────────────────────────────────

fn load_cached_token(path: &Path) -> Option<TokenState> {
    crate::data::token_store::load(path)
}

fn persist_token(path: &Path, tok: &TokenState) -> Result<()> {
    crate::data::token_store::persist(path, tok)
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// The answer's `Retry-After`, when it has a usable one.
fn retry_after_of(resp: &reqwest::Response) -> Option<std::time::Duration> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, Utc::now()))
}

/// Pass a successful response through; turn anything else into a typed
/// `GraphHttpError` carrying the server's `Retry-After`.
async fn ensure_success(resp: reqwest::Response, url: &str) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let retry_after = retry_after_of(&resp);
    let body = resp.text().await.unwrap_or_default();
    Err(GraphHttpError {
        status,
        url: url.to_owned(),
        body,
        retry_after,
    }
    .into())
}

/// The `value` array of a collection page. A page without one (including a
/// 200 whose body is an error object) is an error, never an empty page.
fn page_values<'a>(page: &'a serde_json::Value, url: &str) -> Result<&'a Vec<serde_json::Value>> {
    page.get("value")
        .and_then(|v| v.as_array())
        .with_context(|| format!("Graph page has no `value` array: {url}"))
}

impl GraphClient {
    fn absolute_url(&self, path_or_url: &str) -> String {
        if path_or_url.starts_with("http") {
            path_or_url.to_owned()
        } else {
            format!("{}{path_or_url}", self.opts.graph_base)
        }
    }
}

#[cfg(test)]
mod tests {
    /// Test names of the two folders a message may be moved to.
    const DESTINATIONS: [&str; 2] = ["archive", "inbox"];

    /// Every way the non-test part of `source` breaks the Graph write rule
    /// (PRD W9, AC37): Graph is read with GET, the OAuth endpoints are POSTed
    /// to, and the one Graph write allowed is a message move to Archive or
    /// Inbox. A textual scan of rustfmt-formatted source, so it errs towards
    /// reporting.
    ///
    /// The move has one accepted shape: one function binds `let move_url =
    /// ...;` with a single string literal (the path) and calls
    /// `.post(&move_url)` itself, once. A retry loops around that call.
    fn graph_write_violations(source: &str) -> Vec<String> {
        let code = match production_source(source) {
            Ok(code) => code,
            Err(violation) => return vec![violation],
        };
        let mut found = Vec::new();

        for verb in ["put", "patch", "delete", "request", "execute"] {
            if code.contains(&format!(".{verb}(")) {
                found.push(format!("must not use .{verb}("));
            }
        }
        // Path-call forms (`reqwest::post(..)`, `Client::post(..)`).
        for verb in ["post", "put", "patch", "delete", "request", "execute"] {
            if code.contains(&format!("::{verb}(")) {
                found.push(format!("must not use ::{verb}("));
            }
        }
        if code.contains("reqwest::Method") {
            found.push("must not use reqwest::Method".into());
        }

        let (mut oauth_posts, mut move_posts) = (0, 0);
        for (at, _) in code.match_indices(".post(") {
            let (before, call) = code.split_at(at);
            let line = before.lines().count();
            if call.starts_with(".post(&url)")
                && binding(before, "url").is_some_and(|s| s.contains("oauth2/v2.0"))
            {
                oauth_posts += 1;
            } else if call.starts_with(".post(&move_url)")
                && binding(before, "move_url").is_some_and(is_move_path)
            {
                move_posts += 1;
            } else {
                found.push(format!(
                    "POST at line {line} is neither OAuth nor a message move"
                ));
            }
        }
        if oauth_posts == 0 {
            found.push("expected the OAuth POSTs to be found".into());
        }
        if !code.contains(".get(url)") {
            found.push("Graph reads must use GET".into());
        }

        match move_posts {
            0 if code.contains("destinationId") => {
                found.push("destinationId without a message move".into());
            }
            0 => {}
            1 => found.extend(destination_violations(code)),
            n => found.push(format!("{n} message moves; only one is allowed")),
        }
        found
    }

    /// The part of `source` before its test module, which must be the only
    /// one and the last item, so that no code can sit outside the scan.
    fn production_source(source: &str) -> Result<&str, String> {
        let lines: Vec<&str> = source.split_inclusive('\n').collect();
        let blocks: Vec<usize> = (0..lines.len())
            .filter(|&i| {
                lines[i].trim() == "#[cfg(test)]"
                    && lines
                        .get(i + 1)
                        .is_some_and(|l| l.trim().starts_with("mod tests"))
            })
            .collect();
        let [start] = blocks[..] else {
            return Err(format!(
                "expected exactly one test module, found {}",
                blocks.len()
            ));
        };
        let module = &lines[start..];
        let close = module.iter().position(|l| l.trim_end() == "}");
        let is_last = close.is_some_and(|c| module[c + 1..].iter().all(|l| l.trim().is_empty()));
        if module[0].trim_end() != "#[cfg(test)]"
            || module[1].trim_end() != "mod tests {"
            || !is_last
        {
            return Err("the test module must be top-level and end the file".into());
        }
        let end = lines[..start].iter().map(|l| l.len()).sum();
        Ok(&source[..end])
    }

    /// The nearest `let <name> = ...;` statement before a call, in the same
    /// function. `None` if the nearest binding of `name` has any other shape.
    fn binding<'a>(before: &'a str, name: &str) -> Option<&'a str> {
        let start = [
            format!("let {name} "),
            format!("let {name}:"),
            format!("let {name}="),
            format!("let mut {name}"),
        ]
        .iter()
        .filter_map(|pattern| before.rfind(pattern.as_str()))
        .max()?;
        let rest = &before[start..];
        if !rest.starts_with(&format!("let {name} =")) || rest.contains("fn ") {
            return None;
        }
        rest.find(';').map(|end| &rest[..end])
    }

    fn string_literals(code: &str) -> Vec<&str> {
        code.split('"').skip(1).step_by(2).collect()
    }

    fn is_move_path(statement: &str) -> bool {
        matches!(
            string_literals(statement)[..],
            [path] if path.contains("/me/messages/") && path.ends_with("/move")
        )
    }

    /// With a move present, its destination must come from a closed set.
    fn destination_violations(code: &str) -> Vec<String> {
        let mut found = Vec::new();
        let code: String = code
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .map(|l| format!("{l}\n"))
            .collect();

        let values: Vec<&str> = code.split("\"destinationId\"").skip(1).collect();
        let closed_value = match values[..] {
            [after] => after
                .trim_start()
                .strip_prefix(':')
                .and_then(|v| v.trim_start().strip_prefix("destination.well_known_name()"))
                .is_some_and(|v| v.trim_start().starts_with(['}', ','])),
            _ => false,
        };
        if !closed_value {
            found.push("need exactly one \"destinationId\": destination.well_known_name()".into());
        }

        let mut variants: Vec<&str> = code
            .split_once("pub enum MoveDestination {")
            .and_then(|(_, rest)| rest.split_once('}'))
            .map(|(body, _)| body)
            .unwrap_or_default()
            .lines()
            .map(|l| l.split("//").next().unwrap_or_default().trim())
            .filter(|l| !l.starts_with("#["))
            .flat_map(|l| l.split(','))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .collect();
        variants.sort_unstable();
        if variants != ["Archive", "Inbox"] {
            found.push("MoveDestination must be exactly Archive and Inbox".into());
        }

        let bodies: Vec<&str> = code.split("fn well_known_name").skip(1).collect();
        let mut names = match bodies[..] {
            [rest] => string_literals(braced_block(rest)),
            _ => Vec::new(),
        };
        names.sort_unstable();
        if names != DESTINATIONS {
            found.push("well_known_name must name exactly archive and inbox".into());
        }
        found
    }

    /// `code` up to the brace that closes its first `{`.
    fn braced_block(code: &str) -> &str {
        let mut depth = 0usize;
        for (at, c) in code.char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth <= 1 => return &code[..at],
                '}' => depth -= 1,
                _ => {}
            }
        }
        code
    }

    #[test]
    fn graph_client_writes_to_graph_only_through_one_message_move() {
        let found = graph_write_violations(include_str!("graph_client.rs"));
        assert!(found.is_empty(), "graph_client.rs: {found:#?}");
    }

    // ── The guard itself, over fake sources ──────────────────────────────────

    const READ_AND_SIGN_IN: &str = r#"
        async fn read(&self, url: &str) {
            self.http.get(url).send().await;
        }
        async fn refresh(&self) {
            let url = format!(
                "{}/{}/oauth2/v2.0/token",
                self.login_base, self.tenant
            );
            self.http.post(&url).send().await;
        }
    "#;

    const DESTINATION_TYPE: &str = r#"
        pub enum MoveDestination {
            /// Out of the inbox.
            Archive,
            Inbox,
        }
        impl MoveDestination {
            fn well_known_name(self) -> &'static str {
                match self {
                    Self::Archive => "archive",
                    Self::Inbox => "inbox",
                }
            }
        }
    "#;

    const MOVE: &str = r#"
        async fn move_message(&self, id: &str, destination: MoveDestination) {
            let move_url = format!("{}/me/messages/{id}/move", self.graph_base);
            let body = json!({ "destinationId": destination.well_known_name() });
            self.http.post(&move_url).json(&body).send().await;
        }
    "#;

    /// A fake source file: reads and sign-in, then `extra`, then a test module.
    fn scan(extra: &[&str]) -> Vec<String> {
        let code = [READ_AND_SIGN_IN, &extra.concat()].concat();
        graph_write_violations(&format!("{code}\n#[cfg(test)]\nmod tests {{\n}}\n"))
    }

    #[track_caller]
    fn assert_rejected(found: Vec<String>, why: &str) {
        assert!(
            found.iter().any(|v| v.contains(why)),
            "expected {why:?} in {found:#?}"
        );
    }

    #[test]
    fn guard_accepts_reads_sign_in_and_one_message_move() {
        assert_eq!(scan(&[]), Vec::<String>::new());
        assert_eq!(scan(&[DESTINATION_TYPE, MOVE]), Vec::<String>::new());
    }

    #[test]
    fn guard_rejects_a_second_move() {
        assert_rejected(scan(&[DESTINATION_TYPE, MOVE, MOVE]), "only one is allowed");
    }

    #[test]
    fn guard_rejects_a_third_destination() {
        let variant = DESTINATION_TYPE.replace("Inbox,", "Inbox,\n DeletedItems,");
        assert_rejected(scan(&[&variant, MOVE]), "MoveDestination must be");

        let name = DESTINATION_TYPE.replace(
            "Self::Inbox => \"inbox\",",
            "Self::Inbox => \"inbox\",\n _ => \"deleteditems\",",
        );
        assert_rejected(scan(&[&name, MOVE]), "well_known_name must name");
    }

    #[test]
    fn guard_rejects_a_free_form_destination() {
        let free = MOVE.replace("destination.well_known_name()", "folder_id");
        assert_rejected(scan(&[DESTINATION_TYPE, &free]), "destinationId");

        let extended = MOVE.replace("well_known_name()", "well_known_name().to_owned() + x");
        assert_rejected(scan(&[DESTINATION_TYPE, &extended]), "destinationId");
    }

    #[test]
    fn guard_rejects_a_destination_without_a_move() {
        let body = r#"let body = json!({ "destinationId": folder });"#;
        assert_rejected(scan(&[body]), "without a message move");
    }

    #[test]
    fn guard_rejects_a_post_to_any_other_graph_path() {
        // Right after the OAuth POST, under its own name and reusing `url`.
        for name in ["send_url", "url"] {
            let send = format!(
                r#"async fn send(&self) {{
                    let {name} = format!("{{}}/me/sendMail", self.graph_base);
                    self.http.post(&{name}).send().await;
                }}"#
            );
            assert_rejected(scan(&[&send]), "neither OAuth nor a message move");
        }
        // A parameter must not borrow an earlier function's OAuth binding.
        let param = "async fn send(&self, url: String) { self.http.post(&url); }";
        assert_rejected(scan(&[param]), "neither OAuth nor a message move");

        let batch = r#"async fn batch(&self) {
            let batch_url = format!("{}/$batch", self.graph_base);
            self.http.post(&batch_url).send().await;
        }"#;
        assert_rejected(scan(&[batch]), "neither OAuth nor a message move");

        let copy = MOVE.replace("{id}/move", "{id}/copy");
        assert_rejected(
            scan(&[DESTINATION_TYPE, &copy]),
            "neither OAuth nor a message move",
        );
    }

    #[test]
    fn guard_rejects_other_verbs() {
        for (call, why) in [
            ("self.http.delete(url);", ".delete("),
            ("self.http.patch(url);", ".patch("),
            ("self.http.put(url);", ".put("),
            ("self.http.request(verb, url);", ".request("),
            ("self.http.execute(req);", ".execute("),
            ("let verb = reqwest::Method::DELETE;", "reqwest::Method"),
            ("reqwest::Client::post(&self.http, url);", "::post("),
        ] {
            assert_rejected(scan(&[call]), why);
        }
    }

    #[test]
    fn guard_rejects_code_outside_the_scan() {
        let block = "#[cfg(test)]\nmod tests {\n}\n";
        let hidden = "fn f(&self) { self.http.delete(url); }\n";
        for (source, why) in [
            (READ_AND_SIGN_IN.to_owned(), "found 0"),
            (format!("{READ_AND_SIGN_IN}\n{block}{block}"), "found 2"),
            (
                format!("{READ_AND_SIGN_IN}\n{block}{hidden}"),
                "end the file",
            ),
        ] {
            assert_rejected(graph_write_violations(&source), why);
        }
    }

    // ── QA daemon write guard ────────────────────────────────────────────────
    // The production URL goes to the pure function only, never to a client.

    use super::{may_move_mail, GraphClient, GraphOptions, MoveDestination, MoveError, WriteToken};

    #[test]
    fn a_qa_daemon_may_not_move_mail_unless_the_graph_host_is_loopback() {
        for base in [
            "https://graph.microsoft.com/v1.0",
            "http://192.0.2.1",
            "http://0.0.0.0",
            "http://[2001:db8::1]",
            "http://127.0.0.1.example.com",
            "http://localhost.example.com",
            "http://127.0.0.1@example.com",
            "http://localhost:80@example.com/v1.0",
            "http://example.com/127.0.0.1",
            "http://example.com?host=localhost",
        ] {
            assert!(!may_move_mail(true, base), "allowed {base}");
        }
    }

    #[test]
    fn a_qa_daemon_may_not_move_mail_when_the_graph_base_does_not_parse() {
        for base in [
            "",
            "not a url",
            "127.0.0.1",
            "localhost:8080",
            "http://",
            "http://[::1",
        ] {
            assert!(!may_move_mail(true, base), "allowed {base:?}");
        }
    }

    #[test]
    fn a_qa_daemon_may_move_mail_on_a_loopback_graph() {
        for base in [
            "http://127.0.0.1",
            "http://127.0.0.1:4321/v1.0",
            "http://127.255.255.254",
            "http://[::1]",
            "http://[::1]:4321/v1.0",
            "http://localhost",
            "http://localhost:4321/v1.0",
            "http://user@127.0.0.1",
        ] {
            assert!(may_move_mail(true, base), "refused {base}");
        }
    }

    #[test]
    fn without_the_qa_flag_mail_may_be_moved_on_the_production_graph() {
        assert!(may_move_mail(false, "https://graph.microsoft.com/v1.0"));
    }

    #[tokio::test]
    async fn a_qa_daemon_refuses_a_move_to_a_remote_graph_without_sending_it() {
        // Reserved (TEST-NET-1): if the guard is broken nothing real is
        // reached, and the answer is `Unreachable` instead of `Forbidden`.
        const REMOTE: &str = "http://192.0.2.1";
        let dir = tempfile::TempDir::new().unwrap();
        let client = GraphClient::with_options(
            "test-client".into(),
            "common".into(),
            dir.path().join("graph-token.json"),
            GraphOptions {
                graph_base: REMOTE.to_owned(),
                login_base: REMOTE.to_owned(),
                use_m365_cli: false,
                ..GraphOptions::default()
            },
        )
        .await
        .expect("graph client builds");
        let token = WriteToken::from_grant("write-access-token".into(), "Mail.ReadWrite")
            .expect("a Mail.ReadWrite grant makes a write token");

        let moved = client
            .move_message_as(
                true,
                &token,
                "message-id",
                MoveDestination::Archive,
                std::time::Duration::from_millis(300),
            )
            .await;

        assert_eq!(moved, Err(MoveError::Forbidden));
    }
}
