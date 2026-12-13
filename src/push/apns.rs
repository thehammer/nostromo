//! The direct call to Apple: one HTTP/2 `POST /3/device/<token>` per
//! notification, signed with the operator's APNs key.
//!
//! What a notification carries is fixed by `docs/prds/push-relay.md` ([`payload`]
//! below builds it). This module logs the
//! result class, the HTTP status, Apple's closed `reason`, the environment and
//! counters, never a token, a JWT, key material or a payload.
//!
//! Nothing here retries on a timer. The only repeats are the single re-send
//! after a re-minted provider token and the single environment probe; a send
//! that fails is the next change of state's problem.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tracing::{debug, warn};
use url::Url;

use crate::push::apns_jwt::{Clock, ProviderToken};
use crate::push::apns_key::ApnsSigningKey;
use crate::push::devices::valid_apns_token;
use crate::push::publisher::{Delivery, RelayRequest};
use crate::push::wire::{PushEnvironment, PushResultClass};

pub const PRODUCTION_HOST: &str = "https://api.push.apple.com";
pub const SANDBOX_HOST: &str = "https://api.sandbox.push.apple.com";

/// Largest body Apple accepts for a regular push.
const MAX_PAYLOAD_BYTES: usize = 4096;
const MAX_COLLAPSE_ID_BYTES: usize = 64;
/// Sends per token and in total per window, from the relay.
pub const RATE_LIMIT: u32 = 60;
pub const RATE_LIMIT_ALL: u32 = 600;
pub const RATE_WINDOW_SECS: i64 = 600;
/// How long a refused key is left alone.
pub const CREDENTIALS_WINDOW_SECS: i64 = 3600;
const COOLDOWN_START_SECS: i64 = 30;
const COOLDOWN_CAP_SECS: i64 = 900;

/// A DER certificate (a test server's, trusted in addition to the roots).
#[derive(Clone)]
pub struct CertDer(pub Vec<u8>);

/// Apple's two hosts, and nothing else. No configuration reaches this type.
#[derive(Clone)]
pub struct ApnsEndpoints {
    production: Url,
    sandbox: Url,
    extra_root: Option<CertDer>,
    request_timeout: Duration,
}

/// How long one request to Apple may take (connect included).
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// The most requests one send can make: the first, a retry with a re-minted
/// provider token, and the same two again for the other environment's probe.
pub const MAX_REQUESTS_PER_SEND_WITH_PROBE: u32 = 4;

/// The longest a send with the environment probe can take.
pub const SEND_WITH_PROBE_WORST_CASE: Duration =
    Duration::from_secs(REQUEST_TIMEOUT.as_secs() * MAX_REQUESTS_PER_SEND_WITH_PROBE as u64);

impl ApnsEndpoints {
    /// `api.push.apple.com` and `api.sandbox.push.apple.com`.
    pub fn apple() -> Self {
        Self {
            production: Url::parse(PRODUCTION_HOST).expect("constant"),
            sandbox: Url::parse(SANDBOX_HOST).expect("constant"),
            extra_root: None,
            request_timeout: REQUEST_TIMEOUT,
        }
    }

    /// Both environments at a loopback test server, whose certificate is trusted.
    #[cfg(feature = "test-support")]
    pub fn for_tests(base: Url, root: CertDer) -> Self {
        Self {
            production: base.clone(),
            sandbox: base,
            extra_root: Some(root),
            request_timeout: REQUEST_TIMEOUT,
        }
    }

    /// Both environments at their own loopback servers (tests).
    #[cfg(feature = "test-support")]
    pub fn for_tests_split(production: Url, sandbox: Url, root: CertDer) -> Self {
        Self {
            production,
            sandbox,
            extra_root: Some(root),
            request_timeout: REQUEST_TIMEOUT,
        }
    }

    #[cfg(feature = "test-support")]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    pub fn production(&self) -> &Url {
        &self.production
    }

    pub fn sandbox(&self) -> &Url {
        &self.sandbox
    }

    fn base(&self, env: PushEnvironment) -> &Url {
        match env {
            PushEnvironment::Production => &self.production,
            PushEnvironment::Sandbox => &self.sandbox,
        }
    }
}

/// Apple's `reason` words that matter here. Anything else is `Other`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApnsReason {
    BadCertificate,
    BadCertificateEnvironment,
    BadCollapseId,
    BadDeviceToken,
    BadExpirationDate,
    BadPriority,
    BadTopic,
    DeviceTokenNotForTopic,
    ExpiredProviderToken,
    ExpiredToken,
    Forbidden,
    InternalServerError,
    InvalidProviderToken,
    MissingProviderToken,
    MissingTopic,
    PayloadEmpty,
    PayloadTooLarge,
    ServiceUnavailable,
    TooManyProviderTokenUpdates,
    TooManyRequests,
    TopicDisallowed,
    Unregistered,
    Other,
}

impl ApnsReason {
    pub fn from_word(word: &str) -> Self {
        match word {
            "BadCertificate" => Self::BadCertificate,
            "BadCertificateEnvironment" => Self::BadCertificateEnvironment,
            "BadCollapseId" => Self::BadCollapseId,
            "BadDeviceToken" => Self::BadDeviceToken,
            "BadExpirationDate" => Self::BadExpirationDate,
            "BadPriority" => Self::BadPriority,
            "BadTopic" => Self::BadTopic,
            "DeviceTokenNotForTopic" => Self::DeviceTokenNotForTopic,
            "ExpiredProviderToken" => Self::ExpiredProviderToken,
            "ExpiredToken" => Self::ExpiredToken,
            "Forbidden" => Self::Forbidden,
            "InternalServerError" => Self::InternalServerError,
            "InvalidProviderToken" => Self::InvalidProviderToken,
            "MissingProviderToken" => Self::MissingProviderToken,
            "MissingTopic" => Self::MissingTopic,
            "PayloadEmpty" => Self::PayloadEmpty,
            "PayloadTooLarge" => Self::PayloadTooLarge,
            "ServiceUnavailable" => Self::ServiceUnavailable,
            "TooManyProviderTokenUpdates" => Self::TooManyProviderTokenUpdates,
            "TooManyRequests" => Self::TooManyRequests,
            "TopicDisallowed" => Self::TopicDisallowed,
            "Unregistered" => Self::Unregistered,
            _ => Self::Other,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::BadCertificate => "BadCertificate",
            Self::BadCertificateEnvironment => "BadCertificateEnvironment",
            Self::BadCollapseId => "BadCollapseId",
            Self::BadDeviceToken => "BadDeviceToken",
            Self::BadExpirationDate => "BadExpirationDate",
            Self::BadPriority => "BadPriority",
            Self::BadTopic => "BadTopic",
            Self::DeviceTokenNotForTopic => "DeviceTokenNotForTopic",
            Self::ExpiredProviderToken => "ExpiredProviderToken",
            Self::ExpiredToken => "ExpiredToken",
            Self::Forbidden => "Forbidden",
            Self::InternalServerError => "InternalServerError",
            Self::InvalidProviderToken => "InvalidProviderToken",
            Self::MissingProviderToken => "MissingProviderToken",
            Self::MissingTopic => "MissingTopic",
            Self::PayloadEmpty => "PayloadEmpty",
            Self::PayloadTooLarge => "PayloadTooLarge",
            Self::ServiceUnavailable => "ServiceUnavailable",
            Self::TooManyProviderTokenUpdates => "TooManyProviderTokenUpdates",
            Self::TooManyRequests => "TooManyRequests",
            Self::TopicDisallowed => "TopicDisallowed",
            Self::Unregistered => "Unregistered",
            Self::Other => "Other",
        }
    }
}

/// What came of one send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendResult {
    pub class: PushResultClass,
    pub status: Option<u16>,
    pub reason: Option<ApnsReason>,
    pub env_used: PushEnvironment,
    /// Set by [`ApnsSender::send_with_probe`] when the probe proved the token
    /// belongs to the other environment: the caller persists it.
    pub env_confirmed: Option<PushEnvironment>,
}

impl SendResult {
    fn new(
        class: PushResultClass,
        status: Option<u16>,
        reason: Option<ApnsReason>,
        env_used: PushEnvironment,
    ) -> Self {
        Self {
            class,
            status,
            reason,
            env_used,
            env_confirmed: None,
        }
    }
}

impl From<SendResult> for Delivery {
    fn from(r: SendResult) -> Self {
        match r.class {
            PushResultClass::Delivered => Delivery::Delivered,
            PushResultClass::Rejected | PushResultClass::DeadToken => Delivery::Rejected {
                status: r.status.unwrap_or(0),
                reason: r.reason.map(|x| x.as_str().to_string()),
            },
            _ => Delivery::Unreachable,
        }
    }
}

/// What the sender can say about itself without a token, a key or a JWT:
/// the figures `nostromo push status` shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SenderStatus {
    /// Seconds since the provider token was minted; `None` before the first.
    pub jwt_age_secs: Option<i64>,
    /// Seconds left of each environment's cooldown (0: none).
    pub sandbox_cooldown_secs: u32,
    pub production_cooldown_secs: u32,
    /// Apple refused the credentials and sends are paused.
    pub credentials_refused: bool,
}

/// Where the cooldown's ±20 % comes from; injected so tests are exact.
pub trait Jitter: Send + Sync {
    /// A number in `[0, 1)`.
    fn unit(&self) -> f64;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct RandomJitter;

impl Jitter for RandomJitter {
    fn unit(&self) -> f64 {
        rand::random::<f64>()
    }
}

#[derive(Default)]
struct Cooldown {
    until: i64,
    backoff: i64,
}

#[derive(Default)]
struct State {
    token: ProviderToken,
    credentials_refused_until: Option<i64>,
    sandbox: Cooldown,
    production: Cooldown,
    window: i64,
    per_token: HashMap<String, u32>,
    total: u32,
}

impl State {
    fn cooldown(&mut self, env: PushEnvironment) -> &mut Cooldown {
        match env {
            PushEnvironment::Sandbox => &mut self.sandbox,
            PushEnvironment::Production => &mut self.production,
        }
    }

    /// Count one send against the window; `false` when the fuse is blown.
    fn spend(&mut self, token_hash: &str, now: i64) -> bool {
        let window = now / RATE_WINDOW_SECS;
        if window != self.window {
            self.window = window;
            self.per_token.clear();
            self.total = 0;
        }
        let used = self.per_token.get(token_hash).copied().unwrap_or(0);
        if used >= RATE_LIMIT || self.total >= RATE_LIMIT_ALL {
            return false;
        }
        self.per_token.insert(token_hash.to_string(), used + 1);
        self.total += 1;
        true
    }
}

pub struct ApnsSender {
    client: reqwest::Client,
    endpoints: ApnsEndpoints,
    topic: String,
    key: ApnsSigningKey,
    clock: Arc<dyn Clock>,
    jitter: Arc<dyn Jitter>,
    state: Mutex<State>,
}

// Nothing secret prints: not the key, a token or the provider token.
impl std::fmt::Debug for ApnsSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApnsSender")
            .field("topic", &self.topic)
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

/// What Apple's answer means, before side effects.
enum Verdict {
    Delivered,
    Dead,
    Rejected,
    ExpiredProvider,
    CredentialsRefused,
    Unreachable,
}

fn classify(status: u16, reason: Option<ApnsReason>) -> Verdict {
    use ApnsReason as R;
    match (status, reason) {
        (200, _) => Verdict::Delivered,
        (400, Some(R::BadDeviceToken | R::DeviceTokenNotForTopic)) | (410, _) => Verdict::Dead,
        (403, Some(R::ExpiredProviderToken)) => Verdict::ExpiredProvider,
        (
            403,
            Some(
                R::InvalidProviderToken
                | R::MissingProviderToken
                | R::BadCertificate
                | R::BadCertificateEnvironment,
            ),
        ) => Verdict::CredentialsRefused,
        (429, Some(R::TooManyProviderTokenUpdates)) | (500 | 503, _) => Verdict::Unreachable,
        _ => Verdict::Rejected,
    }
}

/// Why a request produced no HTTP answer.
enum PostError {
    /// reqwest refused to build it (a bad header value): nothing was sent and
    /// the environment is not at fault.
    Local,
    Network {
        timed_out: bool,
    },
}

#[derive(Deserialize)]
struct Refusal {
    reason: Option<String>,
}

fn other_env(env: PushEnvironment) -> PushEnvironment {
    match env {
        PushEnvironment::Sandbox => PushEnvironment::Production,
        PushEnvironment::Production => PushEnvironment::Sandbox,
    }
}

/// A SHA-256 of the token: what the rate fuse is keyed on.
fn token_hash(token: &str) -> String {
    let digest = Sha256::digest(token.to_ascii_lowercase().as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

impl ApnsSender {
    pub fn new(
        key: ApnsSigningKey,
        topic: String,
        endpoints: ApnsEndpoints,
        clock: Arc<dyn Clock>,
        jitter: Arc<dyn Jitter>,
    ) -> Result<Self> {
        if key.key_id().is_empty() || key.team_id().is_empty() {
            anyhow::bail!("the APNs key has no key id or team id; call with_ids");
        }
        let mut builder = reqwest::Client::builder()
            .use_rustls_tls()
            .redirect(reqwest::redirect::Policy::none())
            .http2_prior_knowledge()
            .timeout(endpoints.request_timeout)
            .connect_timeout(Duration::from_secs(5))
            .pool_idle_timeout(Duration::from_secs(55 * 60))
            .http2_keep_alive_interval(Duration::from_secs(60));
        if let Some(root) = &endpoints.extra_root {
            let cert = reqwest::Certificate::from_der(&root.0)
                .context("the extra root certificate is not DER")?;
            builder = builder.add_root_certificate(cert);
        }
        Ok(Self {
            client: builder.build().context("building the APNs client")?,
            endpoints,
            topic,
            key,
            clock,
            jitter,
            state: Mutex::new(State::default()),
        })
    }

    /// The sender's own figures, read now.
    pub fn status(&self) -> SenderStatus {
        let now = self.clock.now_unix();
        let st = self.state.lock().expect("apns state");
        let left = |c: &Cooldown| (c.until - now).clamp(0, u32::MAX as i64) as u32;
        SenderStatus {
            jwt_age_secs: st.token.age_secs(self.clock.as_ref()),
            sandbox_cooldown_secs: left(&st.sandbox),
            production_cooldown_secs: left(&st.production),
            credentials_refused: st
                .credentials_refused_until
                .is_some_and(|until| now < until),
        }
    }

    /// Send to the environment `confirmed` names, else `reported`; when Apple
    /// says `BadDeviceToken` and nothing is confirmed, try the other one once.
    pub async fn send_with_probe(
        &self,
        req: &RelayRequest,
        reported: PushEnvironment,
        confirmed: Option<PushEnvironment>,
    ) -> SendResult {
        let env = confirmed.unwrap_or(reported);
        let first = self.send(req, env).await;
        let bad_token = first.class == PushResultClass::DeadToken
            && first.reason == Some(ApnsReason::BadDeviceToken);
        if !bad_token || confirmed.is_some() {
            return first;
        }
        let other = other_env(env);
        let mut second = self.send(req, other).await;
        match second.class {
            PushResultClass::Delivered => {
                second.env_confirmed = Some(other);
                second
            }
            // Dead only when the probe itself says so.
            PushResultClass::DeadToken => first,
            // Unreachable, cooling down, fused, paused...: say so, keep the token.
            _ => second,
        }
    }

    /// Send one notification to `env`. Refuses, without a request, inside a
    /// credentials window, an environment cooldown or a blown rate fuse.
    pub async fn send(&self, req: &RelayRequest, env: PushEnvironment) -> SendResult {
        let refuse = |class, reason| SendResult::new(class, None, reason, env);

        if !valid_apns_token(&req.apns_token) {
            return refuse(PushResultClass::DeadToken, Some(ApnsReason::BadDeviceToken));
        }
        if req.collapse_id.len() > MAX_COLLAPSE_ID_BYTES {
            debug_assert!(false, "collapse id longer than Apple allows");
            return refuse(PushResultClass::Rejected, Some(ApnsReason::BadCollapseId));
        }
        let body = payload(req).to_string();
        if body.len() > MAX_PAYLOAD_BYTES {
            return refuse(PushResultClass::Rejected, Some(ApnsReason::PayloadTooLarge));
        }

        let now = self.clock.now_unix();
        {
            let mut st = self.state.lock().expect("apns state");
            if st
                .credentials_refused_until
                .is_some_and(|until| now < until)
            {
                return refuse(PushResultClass::CredentialsRefused, None);
            }
            if st.cooldown(env).until > now {
                return refuse(PushResultClass::CoolingDown, None);
            }
            if !st.spend(&token_hash(&req.apns_token), now) {
                warn!(env = env.as_str(), "push: rate fuse blown; not sending");
                return refuse(PushResultClass::RateFused, None);
            }
        }

        let mut retried = false;
        loop {
            let (jwt, minted_now) = match self.provider_token() {
                Ok(t) => t,
                Err(()) => return refuse(PushResultClass::Rejected, None),
            };
            let (status, reason) = match self.post(req, env, &jwt, &body).await {
                Ok(answer) => answer,
                Err(PostError::Local) => {
                    warn!(
                        env = env.as_str(),
                        "push: a request header was refused locally"
                    );
                    return refuse(PushResultClass::Rejected, None);
                }
                Err(PostError::Network { timed_out }) => {
                    self.enter_cooldown(env);
                    warn!(
                        env = env.as_str(),
                        timed_out,
                        class = "unreachable",
                        "push: APNs request failed"
                    );
                    return refuse(PushResultClass::Unreachable, None);
                }
            };
            let class = match classify(status, reason) {
                Verdict::Delivered => {
                    let mut st = self.state.lock().expect("apns state");
                    *st.cooldown(env) = Cooldown::default();
                    st.credentials_refused_until = None;
                    PushResultClass::Delivered
                }
                Verdict::Dead => PushResultClass::DeadToken,
                Verdict::Rejected => PushResultClass::Rejected,
                Verdict::ExpiredProvider => {
                    let fresh = minted_now || retried;
                    if fresh {
                        self.enter_credentials_refused(now);
                        PushResultClass::CredentialsRefused
                    } else if self.refresh_token() {
                        retried = true;
                        continue;
                    } else {
                        PushResultClass::Rejected
                    }
                }
                Verdict::CredentialsRefused => {
                    self.enter_credentials_refused(now);
                    PushResultClass::CredentialsRefused
                }
                Verdict::Unreachable => {
                    self.enter_cooldown(env);
                    PushResultClass::Unreachable
                }
            };
            debug!(
                env = env.as_str(),
                status,
                reason = reason.map(ApnsReason::as_str),
                class = ?class,
                "push: APNs answered"
            );
            return SendResult::new(class, Some(status), reason, env);
        }
    }

    /// The current provider token, and whether this call minted it.
    fn provider_token(&self) -> Result<(String, bool), ()> {
        let mut st = self.state.lock().expect("apns state");
        let before = st.token.age_secs(self.clock.as_ref());
        let jwt = st
            .token
            .current(&self.key, self.clock.as_ref())
            .map(str::to_string)
            .map_err(|_| warn!("push: could not sign the APNs provider token"))?;
        let after = st.token.age_secs(self.clock.as_ref());
        // A first token, or one that came back younger than it was, is new.
        let minted = before.is_none() || after < before;
        Ok((jwt, minted))
    }

    fn refresh_token(&self) -> bool {
        let mut st = self.state.lock().expect("apns state");
        st.token.force_refresh(&self.key, self.clock.as_ref())
    }

    fn enter_credentials_refused(&self, now: i64) {
        let mut st = self.state.lock().expect("apns state");
        let first = st
            .credentials_refused_until
            .is_none_or(|until| now >= until);
        st.credentials_refused_until = Some(now + CREDENTIALS_WINDOW_SECS);
        if first {
            warn!(
                window_secs = CREDENTIALS_WINDOW_SECS,
                "push: Apple refused the APNs credentials; pausing sends"
            );
        }
    }

    fn enter_cooldown(&self, env: PushEnvironment) {
        let now = self.clock.now_unix();
        let unit = self.jitter.unit().clamp(0.0, 1.0);
        let mut st = self.state.lock().expect("apns state");
        let cd = st.cooldown(env);
        cd.backoff = if cd.backoff == 0 {
            COOLDOWN_START_SECS
        } else {
            (cd.backoff * 2).min(COOLDOWN_CAP_SECS)
        };
        let secs = (cd.backoff as f64 * (0.8 + 0.4 * unit)).round() as i64;
        cd.until = now + secs.max(1);
    }

    /// One request. `Err` for anything short of an HTTP answer.
    async fn post(
        &self,
        req: &RelayRequest,
        env: PushEnvironment,
        jwt: &str,
        body: &str,
    ) -> Result<(u16, Option<ApnsReason>), PostError> {
        let url = format!(
            "{}/3/device/{}",
            self.endpoints.base(env).as_str().trim_end_matches('/'),
            req.apns_token
        );
        let response = self
            .client
            .post(url)
            .header("authorization", format!("bearer {jwt}"))
            .header("apns-topic", &self.topic)
            .header("apns-push-type", "alert")
            .header("apns-priority", req.priority.to_string())
            .header("apns-expiration", req.expiration_unix.max(0).to_string())
            .header("apns-collapse-id", &req.collapse_id)
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| {
                if e.is_builder() {
                    PostError::Local
                } else {
                    PostError::Network {
                        timed_out: e.is_timeout(),
                    }
                }
            })?;
        let status = response.status().as_u16();
        if status == 200 {
            return Ok((status, None));
        }
        let reason = response
            .bytes()
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<Refusal>(&b).ok())
            .and_then(|r| r.reason)
            .map(|word| ApnsReason::from_word(&word))
            .or(Some(ApnsReason::Other));
        Ok((status, reason))
    }
}

/// The JSON body Apple receives: the `aps` dictionary and the routing keys.
/// The relay's builder, taking the daemon's [`RelayRequest`].
pub fn payload(req: &RelayRequest) -> serde_json::Value {
    let mut aps = serde_json::Map::new();
    if let (Some(title), Some(body)) = (&req.title, &req.body) {
        aps.insert(
            "alert".into(),
            serde_json::json!({ "title": title, "body": body }),
        );
        let level = serde_json::to_value(req.interruption_level)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "active".to_string());
        aps.insert("interruption-level".into(), level.clone().into());
        aps.insert("thread-id".into(), req.thread_id.clone().into());
        // One category id per kind, derived from the kind; no actions are attached.
        aps.insert(
            "category".into(),
            format!("nostromo.{}", req.data.kind).into(),
        );
        // A passive replacement makes no sound; an alert does.
        if level != "passive" {
            aps.insert("sound".into(), "default".into());
        }
    }
    // The notification service extension (W16) runs only for pushes that say so.
    if req.mutable_content {
        aps.insert("mutable-content".into(), 1.into());
    }
    aps.insert("badge".into(), req.badge.into());
    let mut out = serde_json::Map::new();
    out.insert("aps".into(), aps.into());
    out.insert("item".into(), req.data.item.clone().into());
    out.insert("kind".into(), req.data.kind.clone().into());
    out.insert("host".into(), req.data.host.clone().into());
    if let Some(r) = &req.data.ref_ {
        out.insert("ref".into(), r.clone().into());
    }
    if let Some(resolved) = req.data.resolved {
        out.insert("resolved".into(), resolved.into());
    }
    out.into()
}
