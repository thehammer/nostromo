//! Microsoft Graph API client with OAuth2 device-flow auth.
//!
//! # Auth lifecycle
//! On first use (or after token expiry + failed refresh) `ensure_authed` first
//! tries shelling out to `m365 util accesstoken get` (cli-microsoft365) if that
//! binary is on PATH — this reuses an existing browser-authenticated session and
//! avoids Conditional Access restrictions on the device-code flow.  If `m365`
//! is unavailable or fails, the classic device-code flow is started instead and
//! a `DeviceFlowPrompt` is returned for the TUI to render.
//!
//! The resulting token is cached to `~/.cache/nostromo/graph-token.json`
//! (mode 0600, parent dir 0700).
//!
//! # Delta queries
//! `delta()` fetches changes since the last call by persisting the
//! `@odata.deltaLink` returned by Graph to a per-query file.  On the first
//! call (or if the file is missing) it uses the supplied `initial_path`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

const GRAPH_BASE: &str = "https://graph.microsoft.com/v1.0";
const LOGIN_BASE: &str = "https://login.microsoftonline.com";
/// Graph's minimum device-code polling interval.
const MIN_DEVICE_POLL: std::time::Duration = std::time::Duration::from_secs(5);
const SCOPES: &str = "Mail.Read Calendars.Read offline_access";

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
}

fn device_code_kind() -> String {
    "device_code".to_owned()
}

/// Where the client talks to and how it signs in. `Default` is production;
/// tests point the bases at a mock server and switch the `m365` CLI off.
#[derive(Debug, Clone)]
pub struct GraphOptions {
    /// Base for Graph API paths (replaces `https://graph.microsoft.com/v1.0`).
    pub graph_base: String,
    /// Base for the OAuth endpoints (replaces `https://login.microsoftonline.com`).
    pub login_base: String,
    /// Borrow a token from the `m365` CLI before starting the device flow.
    pub use_m365_cli: bool,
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
        Utc::now() >= self.expires_at - ChronoDuration::seconds(60)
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
    opts: GraphOptions,
}

impl GraphClient {
    /// Create a new client, loading any cached token from `cache_path`.
    pub async fn new(client_id: String, tenant: String, cache_path: PathBuf) -> Result<Self> {
        Self::with_options(client_id, tenant, cache_path, GraphOptions::default()).await
    }

    /// The process-wide client for `(client_id, tenant, cache_path)`. The Fred
    /// mailbox and calendar sources both call this so they share one token and
    /// one device flow (two clients would issue two sign-in codes).
    pub async fn shared(client_id: String, tenant: String, cache_path: PathBuf) -> Result<Self> {
        type Key = (String, String, PathBuf);
        static REGISTRY: std::sync::OnceLock<
            std::sync::Mutex<std::collections::HashMap<Key, GraphClient>>,
        > = std::sync::OnceLock::new();
        let registry = REGISTRY.get_or_init(Default::default);
        let key = (client_id.clone(), tenant.clone(), cache_path.clone());
        if let Some(existing) = registry.lock().expect("graph registry").get(&key) {
            return Ok(existing.clone());
        }
        let client = Self::new(client_id, tenant, cache_path).await?;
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

        if let Some(tok) = current {
            if !tok.is_expired() {
                return Ok(None);
            }
            // Try refreshing.
            if let Some(rt) = tok.refresh_token.as_deref() {
                match self.do_refresh(rt).await {
                    Ok(new_tok) => {
                        persist_token(&self.cache_path, &new_tok)?;
                        *self.token.lock().await = Some(new_tok);
                        return Ok(None);
                    }
                    Err(e) => {
                        // Another caller may have refreshed while we waited.
                        if self.has_valid_token().await {
                            return Ok(None);
                        }
                        warn!(
                            class = failure_class(&e),
                            "token refresh failed, falling through to device flow"
                        );
                    }
                }
            }
        }

        // No valid token — try m365 CLI first, fall back to device flow.
        if self.opts.use_m365_cli {
            if let Some(tok) = try_m365_token(&self.opts.m365_program, self.opts.m365_timeout).await
            {
                info!("graph token acquired via m365 CLI");
                self.progress.fetch_add(1, Ordering::Relaxed);
                persist_token(&self.cache_path, &tok)?;
                *self.token.lock().await = Some(tok);
                return Ok(None);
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
        let prompt = self.start_device_flow().await?;
        // The poll task now owns the flag and clears it when the flow ends.
        claim.hand_to_poll_task();
        Ok(Some(prompt))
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
                *self.token.lock().await = None;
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
                .ok_or_else(|| anyhow::anyhow!("no refresh token available"))?
        };

        let new_tok = self.do_refresh(&refresh_token).await?;
        persist_token(&self.cache_path, &new_tok)?;
        *self.token.lock().await = Some(new_tok);
        self.progress.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    async fn do_refresh(&self, refresh_token: &str) -> Result<TokenState> {
        let url = format!("{}/{}/oauth2/v2.0/token", self.opts.login_base, self.tenant);
        let params = [
            ("client_id", self.client_id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("scope", SCOPES),
        ];

        let resp: TokenResponse = self
            .http
            .post(&url)
            .form(&params)
            .send()
            .await
            .context("refresh token request")?
            .json()
            .await
            .context("parsing refresh response")?;

        if let Some(err) = resp.error {
            bail!("token refresh error: {err}");
        }

        let access_token = resp
            .access_token
            .ok_or_else(|| anyhow::anyhow!("no access_token in refresh response"))?;
        let expires_in = resp.expires_in.unwrap_or(3600);
        let expires_at = Utc::now() + ChronoDuration::seconds(expires_in as i64);

        Ok(TokenState {
            access_token,
            refresh_token: resp.refresh_token,
            expires_at,
        })
    }

    async fn start_device_flow(&self) -> Result<DeviceFlowPrompt> {
        let url = format!(
            "{}/{}/oauth2/v2.0/devicecode",
            self.opts.login_base, self.tenant
        );
        let params = [("client_id", self.client_id.as_str()), ("scope", SCOPES)];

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
        };

        *self.pending_prompt.lock().await = Some(prompt.clone());

        // No await from here to the return: once the prompt is published the
        // poll task is always spawned, and the caller hands it the claim.
        // Spawn background poll task.
        let client = self.clone();
        let device_code = dc.device_code.clone();
        let poll_interval =
            std::time::Duration::from_secs(dc.interval).max(self.opts.min_device_poll);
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
        let url = format!("{}/{}/oauth2/v2.0/token", self.opts.login_base, self.tenant);
        let params = [
            ("client_id", self.client_id.as_str()),
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("device_code", device_code),
        ];

        loop {
            tokio::time::sleep(interval).await;
            if Utc::now() > deadline {
                warn!("device flow expired before sign-in completed");
                break;
            }

            let resp: TokenResponse = match self.http.post(&url).form(&params).send().await {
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
                let expires_in = resp.expires_in.unwrap_or(3600);
                let tok = TokenState {
                    access_token,
                    refresh_token: resp.refresh_token,
                    expires_at: Utc::now() + ChronoDuration::seconds(expires_in as i64),
                };

                match persist_token(&self.cache_path, &tok) {
                    Ok(_) => info!("graph token persisted to {}", self.cache_path.display()),
                    Err(e) => warn!(
                        class = failure_class(&e),
                        io_kind = ?io_kind(&e),
                        "could not persist graph token"
                    ),
                }
                *self.token.lock().await = Some(tok);
                break;
            }
        }
        // The token (on success) is already stored: clear the prompt only now.
        *self.pending_prompt.lock().await = None;
        self.device_flow_active.store(false, Ordering::Release);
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

/// Pass a successful response through; turn anything else into a typed
/// `GraphHttpError` carrying the server's `Retry-After`.
async fn ensure_success(resp: reqwest::Response, url: &str) -> Result<reqwest::Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, Utc::now()));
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
    /// Contract §9 (least privilege): the daemon only ever reads from Graph.
    /// The only non-GET requests in this file are the OAuth token / device-code
    /// POSTs; nothing here may PUT, PATCH or DELETE, and every `.post(` must be
    /// aimed at an `oauth2/v2.0` endpoint.
    #[test]
    fn graph_client_only_issues_get_requests_to_graph_and_posts_only_to_oauth() {
        let src = include_str!("graph_client.rs");
        let code = src
            .split("#[cfg(test)]")
            .next()
            .expect("source before tests");
        for verb in [".put(", ".patch(", ".delete(", ".request("] {
            assert!(!code.contains(verb), "graph_client.rs must not use {verb}");
        }
        let lines: Vec<&str> = code.lines().collect();
        let mut posts = 0;
        for (i, line) in lines.iter().enumerate() {
            if line.contains(".post(") {
                posts += 1;
                let context = lines[i.saturating_sub(20)..i].join("\n");
                assert!(
                    context.contains("oauth2/v2.0"),
                    "POST at line {} is not aimed at an OAuth endpoint",
                    i + 1
                );
            }
        }
        assert!(posts >= 1, "expected the OAuth POSTs to be found");
        assert!(code.contains(".get(url)"), "Graph reads must use GET");
    }
}
