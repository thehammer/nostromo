//! The APNs provider token: an ES256 JWT, minted lazily and cached.
//!
//! Apple refuses a token older than an hour and refuses a provider that mints
//! one more often than every 20 minutes (`TooManyProviderTokenUpdates`), so:
//! reuse while younger than 50 minutes, re-mint at 50, and let a refresh
//! forced by `ExpiredProviderToken` happen only when the token is at least
//! 20 minutes old. Nothing here loops.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Arc;

use anyhow::{anyhow, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

use crate::push::apns_key::ApnsSigningKey;

/// A token is reused while it is younger than this.
pub const REUSE_SECS: i64 = 3000;
/// A forced refresh waits until the token is at least this old.
pub const REFRESH_FLOOR_SECS: i64 = 1200;

pub trait Clock: Send + Sync {
    fn now_unix(&self) -> i64;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_unix(&self) -> i64 {
        chrono::Utc::now().timestamp()
    }
}

/// A clock a test moves by hand. Clones share the time.
#[derive(Debug, Clone)]
pub struct ManualClock(Arc<AtomicI64>);

impl ManualClock {
    pub fn new(now: i64) -> Self {
        Self(Arc::new(AtomicI64::new(now)))
    }

    pub fn advance(&self, secs: i64) {
        self.0.fetch_add(secs, Ordering::SeqCst);
    }

    pub fn set(&self, now: i64) {
        self.0.store(now, Ordering::SeqCst);
    }
}

impl Clock for ManualClock {
    fn now_unix(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
pub struct ProviderToken {
    token: Option<String>,
    minted_at: i64,
}

// The token is a credential: it never prints.
impl std::fmt::Debug for ProviderToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderToken")
            .field("minted", &self.token.is_some())
            .finish_non_exhaustive()
    }
}

impl ProviderToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// The cached token, minted first if there is none or it is 50 minutes old.
    pub fn current(&mut self, key: &ApnsSigningKey, clock: &dyn Clock) -> Result<&str> {
        let now = clock.now_unix();
        let fresh = self.token.is_some() && now - self.minted_at < REUSE_SECS;
        if !fresh {
            self.mint(key, now)?;
        }
        Ok(self.token.as_deref().expect("minted above"))
    }

    /// Mint a new token now if the current one is at least 20 minutes old.
    /// `true` when it did. With no token yet there is nothing to refresh.
    pub fn force_refresh(&mut self, key: &ApnsSigningKey, clock: &dyn Clock) -> bool {
        let now = clock.now_unix();
        if self.token.is_none() || now - self.minted_at < REFRESH_FLOOR_SECS {
            return false;
        }
        self.mint(key, now).is_ok()
    }

    /// Seconds since the token was minted; `None` before the first.
    pub fn age_secs(&self, clock: &dyn Clock) -> Option<i64> {
        self.token
            .as_ref()
            .map(|_| clock.now_unix() - self.minted_at)
    }

    fn mint(&mut self, key: &ApnsSigningKey, now: i64) -> Result<()> {
        let header = serde_json::json!({"alg": "ES256", "kid": key.key_id()});
        let claims = serde_json::json!({"iss": key.team_id(), "iat": now});
        let signing_input = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = key
            .sign(signing_input.as_bytes())
            .ok_or_else(|| anyhow!("signing the provider token failed"))?;
        self.token = Some(format!(
            "{signing_input}.{}",
            URL_SAFE_NO_PAD.encode(signature)
        ));
        self.minted_at = now;
        Ok(())
    }
}
