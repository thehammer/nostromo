//! A read-only Slack Web API client. It can call exactly the methods in
//! [`SlackMethod`]; every failure is a [`SlackError`] class, and nothing it
//! logs or returns carries a token, a parameter value, a response body or a
//! Slack error string.

use std::collections::BTreeSet;
use std::time::Duration;

use futures::StreamExt;
use serde::de::DeserializeOwned;
use serde::Deserialize;

use super::credentials::{SlackCredentials, SlackSecret};
use super::error::{AuthFailure, SlackError};
use super::limiter::{retry_after_or_default, Clock, Limiter};

pub const DEFAULT_BASE_URL: &str = "https://slack.com/api/";
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest a call waits for per-minute budget before `SlackError::Budget`.
pub const MAX_BUDGET_WAIT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Verb {
    Get,
    Post,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenKind {
    User,
    App,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    One,
    Two,
    Three,
    Four,
}

impl Tier {
    /// Our budget per method per minute: below Slack's published floor.
    pub fn budget_per_minute(self) -> usize {
        match self {
            Tier::One => 1,
            Tier::Two => 18,
            Tier::Three => 45,
            Tier::Four => 90,
        }
    }
}

/// The closed list of Slack methods this client may call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SlackMethod {
    AuthTest,
    AuthRevoke,
    UsersConversations,
    ConversationsInfo,
    ConversationsHistory,
    ConversationsReplies,
    ConversationsMark,
    UsersInfo,
    UsergroupsList,
    TeamInfo,
    EmojiList,
    AppsConnectionsOpen,
}

impl SlackMethod {
    pub const ALL: [SlackMethod; 12] = [
        Self::AuthTest,
        Self::AuthRevoke,
        Self::UsersConversations,
        Self::ConversationsInfo,
        Self::ConversationsHistory,
        Self::ConversationsReplies,
        Self::ConversationsMark,
        Self::UsersInfo,
        Self::UsergroupsList,
        Self::TeamInfo,
        Self::EmojiList,
        Self::AppsConnectionsOpen,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::AuthTest => "auth.test",
            Self::AuthRevoke => "auth.revoke",
            Self::UsersConversations => "users.conversations",
            Self::ConversationsInfo => "conversations.info",
            Self::ConversationsHistory => "conversations.history",
            Self::ConversationsReplies => "conversations.replies",
            Self::ConversationsMark => "conversations.mark",
            Self::UsersInfo => "users.info",
            Self::UsergroupsList => "usergroups.list",
            Self::TeamInfo => "team.info",
            Self::EmojiList => "emoji.list",
            Self::AppsConnectionsOpen => "apps.connections.open",
        }
    }

    pub fn verb(self) -> Verb {
        match self {
            Self::AuthRevoke | Self::ConversationsMark | Self::AppsConnectionsOpen => Verb::Post,
            _ => Verb::Get,
        }
    }

    pub fn token_kind(self) -> TokenKind {
        match self {
            Self::AppsConnectionsOpen => TokenKind::App,
            _ => TokenKind::User,
        }
    }

    /// `auth.test` has a special tier on Slack's side; we budget it as Tier 3.
    pub fn tier(self) -> Tier {
        match self {
            Self::AppsConnectionsOpen => Tier::One,
            Self::UsergroupsList | Self::EmojiList => Tier::Two,
            Self::UsersInfo => Tier::Four,
            _ => Tier::Three,
        }
    }

    pub fn budget_per_minute(self) -> usize {
        self.tier().budget_per_minute()
    }
}

/// Why a test base URL was refused.
#[cfg(any(test, feature = "test-support"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BaseUrlRefused;

/// Largest response body the client reads. `emoji.list` on a big workspace is
/// the largest honest answer (a few MiB).
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// How the client reaches Slack. The base URL is not a field anyone can set:
/// production is pinned to [`DEFAULT_BASE_URL`], and the only other base is a
/// loopback one, from the `test-support` constructor [`SlackOptions::for_tests`].
/// A free base would let a caller point the bearer token at any host or turn
/// an allowed call into a different method (a base ending in a method name and `?x=`).
#[derive(Clone)]
pub struct SlackOptions {
    base_url: String,
    /// True for a loopback test base: plain `http` is then allowed. Production
    /// is `https` only.
    plain_http_for_tests: bool,
    connect_timeout: Duration,
    request_timeout: Duration,
    clock: Clock,
    max_budget_wait: Duration,
    max_response_bytes: usize,
}

impl Default for SlackOptions {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            plain_http_for_tests: false,
            connect_timeout: CONNECT_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
            clock: Clock::system(),
            max_budget_wait: MAX_BUDGET_WAIT,
            max_response_bytes: MAX_RESPONSE_BYTES,
        }
    }
}

impl SlackOptions {
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn with_clock(mut self, clock: Clock) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    pub fn with_max_budget_wait(mut self, wait: Duration) -> Self {
        self.max_budget_wait = wait;
        self
    }

    /// A loopback test server as the base. Anything else (another host, a
    /// query, a fragment, credentials, a path) is refused.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_tests(base: &str) -> Result<Self, BaseUrlRefused> {
        use url::{Host, Url};
        let url = Url::parse(base).map_err(|_| BaseUrlRefused)?;
        let loopback = match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            Some(Host::Domain(d)) => d == "localhost",
            None => false,
        };
        if !matches!(url.scheme(), "http" | "https")
            || !loopback
            || url.query().is_some()
            || url.fragment().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
        {
            return Err(BaseUrlRefused);
        }
        Ok(Self {
            base_url: url.to_string(),
            plain_http_for_tests: true,
            ..Self::default()
        })
    }

    /// Enforce `https` even on a loopback base (to test that it is).
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_https_enforced(mut self) -> Self {
        self.plain_http_for_tests = false;
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn with_max_response_bytes(mut self, max: usize) -> Self {
        self.max_response_bytes = max;
        self
    }
}

/// What `auth.test` tells us about the sign-in.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthTestInfo {
    pub team_id: String,
    pub user_id: String,
    /// From the `X-OAuth-Scopes` response header.
    pub scopes: BTreeSet<String>,
}

/// Prints no ids: only how many scopes came back.
impl std::fmt::Debug for AuthTestInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthTestInfo")
            .field("scopes", &self.scopes.len())
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
struct AuthTestBody {
    team_id: String,
    user_id: String,
}

const S1_READ_SCOPES: [&str; 12] = [
    "channels:history",
    "channels:read",
    "groups:history",
    "groups:read",
    "im:history",
    "im:read",
    "mpim:history",
    "mpim:read",
    "users:read",
    "usergroups:read",
    "team:read",
    "emoji:read",
];
const S1_WRITE_SCOPES: [&str; 4] = ["channels:write", "groups:write", "im:write", "mpim:write"];
/// Read-only scopes Slack attaches to a user token on its own: the app's configured scopes never list them, so
/// the operator cannot remove them. `identify` lets the token say whose it is (no content, no write). They are
/// accepted but neither required nor counted toward `mark_read_available`. Anything else outside the read and
/// mark-read sets, including the legacy `client`, `post` and `admin`, is still refused.
const S1_IMPLICIT_READ_SCOPES: [&str; 1] = ["identify"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeCheck {
    /// Read scopes the sign-in lacks. S1 refuses a sign-in with any missing.
    pub missing: Vec<&'static str>,
    /// Scopes outside the S1 set (the read scopes, the four optional write
    /// scopes and Slack's implicit read-only `identify`). This includes legacy scopes that grant write access without
    /// the word "write" (`client`, `post`, `admin`). S1 refuses such a sign-in.
    pub unexpected: Vec<String>,
    /// True only when all four write scopes are granted. The real app may be
    /// read-only, so they are optional; without them `conversations.mark` is
    /// unavailable. `SlackMethod::ConversationsMark` stays in the allow-list
    /// but the CALLER MUST CHECK THIS FLAG first (S1b and S1d must: Mark read
    /// is offered only when it is true).
    pub mark_read_available: bool,
}

pub fn check_s1_scopes(granted: &BTreeSet<String>) -> ScopeCheck {
    let missing = S1_READ_SCOPES
        .iter()
        .copied()
        .filter(|s| !granted.contains(*s))
        .collect();
    let unexpected = granted
        .iter()
        .filter(|s| {
            !S1_READ_SCOPES.contains(&s.as_str())
                && !S1_WRITE_SCOPES.contains(&s.as_str())
                && !S1_IMPLICIT_READ_SCOPES.contains(&s.as_str())
        })
        .cloned()
        .collect();
    let mark_read_available = S1_WRITE_SCOPES.iter().all(|s| granted.contains(*s));
    ScopeCheck {
        missing,
        unexpected,
        mark_read_available,
    }
}

pub fn parse_scopes_header(value: &str) -> BTreeSet<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub struct SlackClient {
    http: reqwest::Client,
    base_url: String,
    max_response_bytes: usize,
    creds: SlackCredentials,
    limiter: Limiter,
}

impl std::fmt::Debug for SlackClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackClient").finish_non_exhaustive()
    }
}

impl SlackClient {
    pub fn new(opts: SlackOptions, creds: SlackCredentials) -> Self {
        // The token must never follow a redirect, and never travel in clear
        // text: no redirects, and `https` only (but for a loopback test base).
        let http = reqwest::Client::builder()
            .connect_timeout(opts.connect_timeout)
            .timeout(opts.request_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .https_only(!opts.plain_http_for_tests)
            .build()
            .expect("reqwest client builds with static options");
        Self {
            http,
            base_url: opts.base_url,
            max_response_bytes: opts.max_response_bytes,
            creds,
            limiter: Limiter::new(opts.clock, opts.max_budget_wait),
        }
    }

    pub fn limiter(&self) -> &Limiter {
        &self.limiter
    }

    /// Call one allowed method and decode the answer.
    pub async fn call<T: DeserializeOwned>(
        &self,
        m: SlackMethod,
        params: &[(&str, String)],
    ) -> Result<T, SlackError> {
        let (body, _headers) = self.send(m, params).await?;
        serde_json::from_value(body).map_err(|_| SlackError::Decode)
    }

    /// `auth.test`, with the granted scopes from its response header.
    pub async fn auth_test(&self) -> Result<AuthTestInfo, SlackError> {
        let (body, headers) = self.send(SlackMethod::AuthTest, &[]).await?;
        let parsed: AuthTestBody = serde_json::from_value(body).map_err(|_| SlackError::Decode)?;
        let scopes = headers
            .get("x-oauth-scopes")
            .and_then(|v| v.to_str().ok())
            .map(parse_scopes_header)
            .unwrap_or_default();
        Ok(AuthTestInfo {
            team_id: parsed.team_id,
            user_id: parsed.user_id,
            scopes,
        })
    }

    async fn send(
        &self,
        m: SlackMethod,
        params: &[(&str, String)],
    ) -> Result<(serde_json::Value, reqwest::header::HeaderMap), SlackError> {
        let token: &SlackSecret = match m.token_kind() {
            TokenKind::User => &self.creds.user_token,
            TokenKind::App => self
                .creds
                .app_token
                .as_ref()
                .ok_or(SlackError::Auth(AuthFailure::NotAuthed))?,
        };
        self.limiter.acquire(m).await?;
        tracing::trace!(method = m.name(), "slack request");

        let url = format!("{}{}", self.base_url, m.name());
        let req = match m.verb() {
            Verb::Get => self.http.get(url).query(params),
            Verb::Post => self.http.post(url).form(params),
        };
        let resp = req
            .bearer_auth(token.expose())
            .send()
            .await
            .map_err(map_transport_error)?;

        let status = resp.status();
        let headers = resp.headers().clone();
        let retry_after = headers
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok());
        if status.as_u16() == 429 {
            return Err(self.rate_limited(m, retry_after));
        }
        if !status.is_success() {
            tracing::trace!(
                method = m.name(),
                status = status.as_u16(),
                "slack http error"
            );
            return Err(SlackError::Http(status.as_u16()));
        }
        let bytes = self.read_capped(resp).await?;
        let body: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| SlackError::Decode)?;
        match body.get("ok").and_then(|v| v.as_bool()) {
            Some(true) => Ok((body, headers)),
            Some(false) => {
                let code = body.get("error").and_then(|v| v.as_str()).unwrap_or("");
                if code == "ratelimited" {
                    return Err(self.rate_limited(m, retry_after));
                }
                let err = SlackError::from_slack_code(code);
                tracing::trace!(method = m.name(), class = ?err, "slack call failed");
                Err(err)
            }
            None => Err(SlackError::Decode),
        }
    }

    /// Read the body in chunks, stopping at the cap.
    async fn read_capped(&self, resp: reqwest::Response) -> Result<Vec<u8>, SlackError> {
        let max = self.max_response_bytes;
        if resp.content_length().is_some_and(|n| n > max as u64) {
            return Err(SlackError::TooLarge);
        }
        let mut buf = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(map_transport_error)?;
            if buf.len() + chunk.len() > max {
                return Err(SlackError::TooLarge);
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(buf)
    }

    fn rate_limited(&self, m: SlackMethod, retry_after: Option<&str>) -> SlackError {
        let retry_in = retry_after_or_default(retry_after);
        let until = self.limiter.block(m, retry_in);
        tracing::trace!(method = m.name(), "slack rate limited");
        SlackError::RateLimited { until, retry_in }
    }
}

/// Classify a transport failure. The error's own text (it can hold the URL)
/// is dropped.
fn map_transport_error(e: reqwest::Error) -> SlackError {
    if e.is_timeout() {
        return SlackError::Timeout;
    }
    let mut source = std::error::Error::source(&e);
    while let Some(err) = source {
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            return SlackError::Network(io.kind());
        }
        source = err.source();
    }
    SlackError::Network(std::io::ErrorKind::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn full() -> BTreeSet<String> {
        S1_READ_SCOPES
            .iter()
            .chain(S1_WRITE_SCOPES.iter())
            .map(|s| s.to_string())
            .collect()
    }

    #[test]
    fn method_table() {
        use SlackMethod::*;
        let table = [
            (AuthTest, "auth.test", Verb::Get, TokenKind::User, 45),
            (AuthRevoke, "auth.revoke", Verb::Post, TokenKind::User, 45),
            (
                UsersConversations,
                "users.conversations",
                Verb::Get,
                TokenKind::User,
                45,
            ),
            (
                ConversationsInfo,
                "conversations.info",
                Verb::Get,
                TokenKind::User,
                45,
            ),
            (
                ConversationsHistory,
                "conversations.history",
                Verb::Get,
                TokenKind::User,
                45,
            ),
            (
                ConversationsReplies,
                "conversations.replies",
                Verb::Get,
                TokenKind::User,
                45,
            ),
            (
                ConversationsMark,
                "conversations.mark",
                Verb::Post,
                TokenKind::User,
                45,
            ),
            (UsersInfo, "users.info", Verb::Get, TokenKind::User, 90),
            (
                UsergroupsList,
                "usergroups.list",
                Verb::Get,
                TokenKind::User,
                18,
            ),
            (TeamInfo, "team.info", Verb::Get, TokenKind::User, 45),
            (EmojiList, "emoji.list", Verb::Get, TokenKind::User, 18),
            (
                AppsConnectionsOpen,
                "apps.connections.open",
                Verb::Post,
                TokenKind::App,
                1,
            ),
        ];
        assert_eq!(table.len(), SlackMethod::ALL.len());
        for (m, name, verb, token, budget) in table {
            assert_eq!(m.name(), name);
            assert_eq!(m.verb(), verb, "{name}");
            assert_eq!(m.token_kind(), token, "{name}");
            assert_eq!(m.budget_per_minute(), budget, "{name}");
        }
    }

    fn read_only() -> BTreeSet<String> {
        S1_READ_SCOPES.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn full_s1_scopes_pass_and_allow_mark_read() {
        let c = check_s1_scopes(&full());
        assert!(c.missing.is_empty());
        assert!(c.unexpected.is_empty());
        assert!(c.mark_read_available);
    }

    #[test]
    fn a_read_only_token_is_accepted_without_mark_read() {
        let c = check_s1_scopes(&read_only());
        assert!(c.missing.is_empty());
        assert!(c.unexpected.is_empty());
        assert!(!c.mark_read_available);
    }

    #[test]
    fn mark_read_needs_all_four_write_scopes() {
        for dropped in S1_WRITE_SCOPES {
            let mut g = full();
            g.remove(dropped);
            let c = check_s1_scopes(&g);
            assert!(!c.mark_read_available, "without {dropped}");
            assert!(c.missing.is_empty(), "write scopes are never 'missing'");
        }
    }

    #[test]
    fn missing_read_scope_is_reported() {
        let mut g = full();
        g.remove("im:history");
        assert_eq!(check_s1_scopes(&g).missing, vec!["im:history"]);
    }

    #[test]
    fn slacks_implicit_identify_scope_is_accepted_and_changes_nothing_else() {
        // Slack adds `identify` to a user token whatever the app configures.
        let mut g = read_only();
        g.insert("identify".into());
        let c = check_s1_scopes(&g);
        assert!(c.unexpected.is_empty(), "{:?}", c.unexpected);
        assert!(c.missing.is_empty());
        assert!(!c.mark_read_available);
        // With the four mark-read scopes too, Mark read is available as before.
        let mut full_g = full();
        full_g.insert("identify".into());
        let c = check_s1_scopes(&full_g);
        assert!(c.unexpected.is_empty());
        assert!(c.mark_read_available);
        // `identify` is never REQUIRED.
        assert!(check_s1_scopes(&read_only()).missing.is_empty());
    }

    #[test]
    fn identify_does_not_hide_a_write_scope_beside_it() {
        let mut g = read_only();
        g.insert("identify".into());
        g.insert("chat:write".into());
        g.insert("client".into());
        let c = check_s1_scopes(&g);
        assert_eq!(c.unexpected, vec!["chat:write", "client"]);
    }

    #[test]
    fn anything_outside_the_s1_set_is_unexpected() {
        let mut g = full();
        for extra in [
            "chat:write",
            "reactions:write",
            // legacy scopes that grant write access without saying "write"
            "client",
            "post",
            "admin",
            // not a write scope, but not in the S1 set either
            "reactions:read",
        ] {
            g.insert(extra.into());
        }
        let c = check_s1_scopes(&g);
        assert_eq!(
            c.unexpected,
            vec![
                "admin",
                "chat:write",
                "client",
                "post",
                "reactions:read",
                "reactions:write"
            ]
        );
        assert!(c.missing.is_empty());
    }

    #[test]
    fn production_options_are_pinned_and_a_test_base_must_be_loopback() {
        assert_eq!(SlackOptions::default().base_url(), "https://slack.com/api/");
        for refused in [
            "https://slack.com/api/team.info?x=",
            "https://slack.com/api/",
            "http://slack.com/api/",
            "http://example.com/",
            "http://127.0.0.1.example.com/",
            "http://localhost@example.com/",
            "http://127.0.0.1:9/?x=",
            "http://127.0.0.1:9/#f",
            "http://127.0.0.1:9/api/",
            "http://user:pw@127.0.0.1:9/",
            "ftp://127.0.0.1/",
            "not a url",
        ] {
            assert_eq!(
                SlackOptions::for_tests(refused).err(),
                Some(BaseUrlRefused),
                "{refused}"
            );
        }
        for ok in [
            "http://127.0.0.1:9",
            "http://127.0.0.1:9/",
            "http://localhost:9/",
            "http://[::1]:9/",
        ] {
            let o = SlackOptions::for_tests(ok).unwrap();
            assert!(o.base_url().ends_with('/'), "{ok}");
        }
    }

    #[test]
    fn debug_prints_no_ids() {
        let info = AuthTestInfo {
            team_id: "T-SECRET".into(),
            user_id: "U-SECRET".into(),
            scopes: set(&["a"]),
        };
        assert!(!format!("{info:?} {info:#?}").contains("SECRET"));
    }

    #[test]
    fn scopes_header_parses() {
        assert_eq!(
            parse_scopes_header("a:read, b:write,,"),
            set(&["a:read", "b:write"])
        );
    }
}
