//! A read-only Slack Web API client. It can call exactly the methods in
//! [`SlackMethod`]; every failure is a [`SlackError`] class, and nothing it
//! logs or returns carries a token, a parameter value, a response body or a
//! Slack error string.

use std::collections::BTreeSet;
use std::time::Duration;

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

#[derive(Clone)]
pub struct SlackOptions {
    /// Base for method names (tests point it at the fake). Ends with `/`.
    pub base_url: String,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub clock: Clock,
    pub max_budget_wait: Duration,
}

impl Default for SlackOptions {
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            connect_timeout: CONNECT_TIMEOUT,
            request_timeout: REQUEST_TIMEOUT,
            clock: Clock::system(),
            max_budget_wait: MAX_BUDGET_WAIT,
        }
    }
}

/// What `auth.test` tells us about the sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthTestInfo {
    pub team_id: String,
    pub user_id: String,
    /// From the `X-OAuth-Scopes` response header.
    pub scopes: BTreeSet<String>,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeCheck {
    /// S1 scopes the sign-in lacks.
    pub missing: Vec<&'static str>,
    /// Write scopes beyond Mark read's four (S1 refuses such a sign-in).
    pub unexpected_write: Vec<String>,
}

pub fn check_s1_scopes(granted: &BTreeSet<String>) -> ScopeCheck {
    let missing = S1_READ_SCOPES
        .iter()
        .chain(S1_WRITE_SCOPES.iter())
        .copied()
        .filter(|s| !granted.contains(*s))
        .collect();
    let unexpected_write = granted
        .iter()
        .filter(|s| s.contains("write") && !S1_WRITE_SCOPES.contains(&s.as_str()))
        .cloned()
        .collect();
    ScopeCheck {
        missing,
        unexpected_write,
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
        let http = reqwest::Client::builder()
            .connect_timeout(opts.connect_timeout)
            .timeout(opts.request_timeout)
            .build()
            .expect("reqwest client builds with static options");
        let mut base_url = opts.base_url;
        if !base_url.ends_with('/') {
            base_url.push('/');
        }
        Self {
            http,
            base_url,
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
        let bytes = resp.bytes().await.map_err(map_transport_error)?;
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

    fn rate_limited(&self, m: SlackMethod, retry_after: Option<&str>) -> SlackError {
        let until = self.limiter.block(m, retry_after_or_default(retry_after));
        tracing::trace!(method = m.name(), "slack rate limited");
        SlackError::RateLimited { until }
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

    #[test]
    fn full_s1_scopes_pass() {
        let c = check_s1_scopes(&full());
        assert!(c.missing.is_empty());
        assert!(c.unexpected_write.is_empty());
    }

    #[test]
    fn missing_read_scope_is_reported() {
        let mut g = full();
        g.remove("im:history");
        assert_eq!(check_s1_scopes(&g).missing, vec!["im:history"]);
    }

    #[test]
    fn other_write_scopes_are_unexpected() {
        let mut g = full();
        g.insert("chat:write".into());
        g.insert("reactions:write".into());
        let c = check_s1_scopes(&g);
        assert_eq!(c.unexpected_write, vec!["chat:write", "reactions:write"]);
        assert!(c.missing.is_empty());
    }

    #[test]
    fn scopes_header_parses() {
        assert_eq!(
            parse_scopes_header("a:read, b:write,,"),
            set(&["a:read", "b:write"])
        );
    }
}
