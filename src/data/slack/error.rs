//! The closed set of ways a Slack call can fail.
//!
//! Nothing here carries a token, a parameter value, a response body or a
//! Slack error string: unknown strings collapse to [`SlackError::Other`] and
//! are dropped.

use std::fmt;
use std::time::Duration;

use chrono::{DateTime, Utc};

/// Why Slack refused the credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthFailure {
    InvalidAuth,
    NotAuthed,
    TokenRevoked,
    TokenExpired,
    AccountInactive,
    NoPermission,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlackError {
    Auth(AuthFailure),
    MissingScope,
    /// The method is blocked until `until` (Slack said so, or we remember it).
    RateLimited {
        until: DateTime<Utc>,
        /// How long that is from when we learned of it (for display).
        retry_in: Duration,
    },
    /// Our own per-minute budget for the method is spent and the wait is too long.
    Budget {
        retry_in: Duration,
    },
    NotInChannel,
    ChannelNotFound,
    ThreadNotFound,
    UserNotFound,
    InvalidCursor,
    /// The call needs another kind of token (user vs app) than the one used.
    NotAllowedTokenType,
    Http(u16),
    Network(std::io::ErrorKind),
    Timeout,
    Decode,
    /// The answer was bigger than the client reads.
    TooLarge,
    Other,
}

impl SlackError {
    /// Map the `error` string of an `"ok": false` body. Unknown strings
    /// become `Other` and the string is not kept. `ratelimited` is handled by
    /// the client (it needs the limiter) and also lands in `Other` here.
    pub fn from_slack_code(code: &str) -> Self {
        match code {
            "invalid_auth" => Self::Auth(AuthFailure::InvalidAuth),
            "not_authed" => Self::Auth(AuthFailure::NotAuthed),
            "token_revoked" => Self::Auth(AuthFailure::TokenRevoked),
            "token_expired" => Self::Auth(AuthFailure::TokenExpired),
            "account_inactive" => Self::Auth(AuthFailure::AccountInactive),
            "no_permission" => Self::Auth(AuthFailure::NoPermission),
            "missing_scope" => Self::MissingScope,
            "not_in_channel" => Self::NotInChannel,
            "channel_not_found" => Self::ChannelNotFound,
            "thread_not_found" => Self::ThreadNotFound,
            "user_not_found" => Self::UserNotFound,
            "invalid_cursor" => Self::InvalidCursor,
            "not_allowed_token_type" => Self::NotAllowedTokenType,
            _ => Self::Other,
        }
    }
}

impl fmt::Display for AuthFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidAuth => "Slack did not accept the sign-in",
            Self::NotAuthed => "there is no Slack sign-in to use",
            Self::TokenRevoked => "the Slack sign-in was revoked",
            Self::TokenExpired => "the Slack sign-in expired",
            Self::AccountInactive => "the Slack account is inactive",
            Self::NoPermission => "Slack says this sign-in has no permission for that",
        })
    }
}

impl fmt::Display for SlackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Auth(a) => a.fmt(f),
            Self::MissingScope => f.write_str("the Slack sign-in is missing a permission"),
            Self::RateLimited { retry_in, .. } => write!(
                f,
                "Slack asked us to wait; try again in {} seconds",
                retry_in.as_secs()
            ),
            Self::Budget { retry_in } => write!(
                f,
                "too many Slack requests for now; try again in {} seconds",
                retry_in.as_secs()
            ),
            Self::NotInChannel => f.write_str("not a member of that Slack conversation"),
            Self::ChannelNotFound => f.write_str("that Slack conversation was not found"),
            Self::ThreadNotFound => f.write_str("that Slack thread was not found"),
            Self::UserNotFound => f.write_str("that Slack user was not found"),
            Self::InvalidCursor => f.write_str("Slack did not accept the page cursor"),
            Self::NotAllowedTokenType => {
                f.write_str("that Slack call does not work with this kind of sign-in")
            }
            Self::TooLarge => f.write_str("Slack's answer was larger than we accept"),
            Self::Http(code) => write!(f, "Slack answered with HTTP {code}"),
            Self::Network(kind) => write!(f, "could not reach Slack ({kind})"),
            Self::Timeout => f.write_str("Slack did not answer in time"),
            Self::Decode => f.write_str("Slack's answer was not in the expected shape"),
            Self::Other => f.write_str("Slack reported an error"),
        }
    }
}

impl std::error::Error for SlackError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_codes_map_to_their_class() {
        use AuthFailure::*;
        let table = [
            ("invalid_auth", SlackError::Auth(InvalidAuth)),
            ("not_authed", SlackError::Auth(NotAuthed)),
            ("token_revoked", SlackError::Auth(TokenRevoked)),
            ("token_expired", SlackError::Auth(TokenExpired)),
            ("account_inactive", SlackError::Auth(AccountInactive)),
            ("no_permission", SlackError::Auth(NoPermission)),
            ("missing_scope", SlackError::MissingScope),
            ("not_in_channel", SlackError::NotInChannel),
            ("channel_not_found", SlackError::ChannelNotFound),
            ("thread_not_found", SlackError::ThreadNotFound),
            ("user_not_found", SlackError::UserNotFound),
            ("invalid_cursor", SlackError::InvalidCursor),
            ("not_allowed_token_type", SlackError::NotAllowedTokenType),
        ];
        for (code, want) in table {
            assert_eq!(SlackError::from_slack_code(code), want, "{code}");
        }
    }

    #[test]
    fn rate_limited_shows_a_relative_wait_not_a_clock_time() {
        let e = SlackError::RateLimited {
            until: Utc::now(),
            retry_in: Duration::from_secs(42),
        };
        let text = e.to_string();
        assert!(text.contains("42 seconds"), "{text}");
        assert!(!text.contains("UTC"), "{text}");
    }

    #[test]
    fn unknown_code_is_other_and_never_displayed() {
        let e = SlackError::from_slack_code("SECRET-MARKER-1");
        assert_eq!(e, SlackError::Other);
        assert!(!format!("{e} {e:?}").contains("SECRET-MARKER"));
    }
}
