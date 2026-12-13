//! The direct APNs sender (P1a): key checks, provider JWT, request shape,
//! every row of the result table, cooldown, rate fuse and the environment
//! probe, against a loopback HTTP/2 fake (`tests/support/fake_apns.rs`).
//! Time is an injected clock and jitter is an injected number; nothing here
//! sleeps or reads the wall clock.

#[path = "support/fake_apns.rs"]
mod fake_apns;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use fake_apns::*;
use nostromo::config::ApnsConfig;
use nostromo::push::apns::{
    payload, ApnsEndpoints, ApnsReason, ApnsSender, Jitter, SendResult, PRODUCTION_HOST,
    SANDBOX_HOST,
};
use nostromo::push::apns_jwt::{ManualClock, ProviderToken};
use nostromo::push::apns_key::{current_euid, key_id_fingerprint, load_key, KeyProblem};
use nostromo::push::devices::{DeviceStore, PushDevice};
use nostromo::push::publisher::{Delivery, InterruptionLevel, PushType, RelayData, RelayRequest};
use nostromo::push::wire::{PushCapabilities, PushEnvironment, PushResultClass};

use PushEnvironment::{Production, Sandbox};
use PushResultClass as C;

/// A multiple of 600 s, so the rate window starts at its edge.
const T0: i64 = 1_700_000_400;

struct FixedJitter(AtomicU64);

impl FixedJitter {
    fn new(unit: f64) -> Arc<Self> {
        Arc::new(Self(AtomicU64::new(unit.to_bits())))
    }

    fn set(&self, unit: f64) {
        self.0.store(unit.to_bits(), Ordering::SeqCst);
    }
}

impl Jitter for FixedJitter {
    fn unit(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::SeqCst))
    }
}

fn token(n: usize) -> String {
    format!("{n:02x}").repeat(32)
}

fn request(token: &str) -> RelayRequest {
    RelayRequest {
        push_id: "push-1".into(),
        apns_token: token.to_string(),
        environment: Sandbox,
        push_type: PushType::Alert,
        priority: 10,
        expiration_unix: 1_700_003_600,
        collapse_id: "item-1".into(),
        thread_id: "thread-1".into(),
        interruption_level: InterruptionLevel::TimeSensitive,
        title: Some("Job finished".into()),
        body: Some("Mother finished the job".into()),
        badge: 2,
        mutable_content: false,
        data: RelayData {
            item: "item-1".into(),
            kind: "mother".into(),
            host: "sendai".into(),
            ref_: Some("job-42".into()),
            resolved: Some(false),
        },
    }
}

struct Rig {
    sandbox: FakeApns,
    production: FakeApns,
    key: TestKey,
    clock: ManualClock,
    jitter: Arc<FixedJitter>,
    sender: ApnsSender,
}

impl Rig {
    async fn new() -> Self {
        Self::with_timeout(None).await
    }

    async fn with_timeout(timeout: Option<Duration>) -> Self {
        let key = TestKey::new();
        let identity = Identity::new();
        let sandbox = FakeApns::start(&identity, key.public.clone()).await;
        let production = FakeApns::start(&identity, key.public.clone()).await;
        let clock = ManualClock::new(T0);
        let jitter = FixedJitter::new(0.5);
        let mut endpoints =
            ApnsEndpoints::for_tests_split(production.url(), sandbox.url(), identity.root());
        if let Some(t) = timeout {
            endpoints = endpoints.with_request_timeout(t);
        }
        let sender = ApnsSender::new(
            key.load(),
            TOPIC.to_string(),
            endpoints,
            Arc::new(clock.clone()),
            jitter.clone(),
        )
        .unwrap();
        Self {
            sandbox,
            production,
            key,
            clock,
            jitter,
            sender,
        }
    }

    fn total_requests(&self) -> usize {
        self.sandbox.request_count() + self.production.request_count()
    }
}

// ── 1. the request ────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_request_has_the_exact_path_headers_and_the_relays_body() {
    let rig = Rig::new().await;
    let req = request(&token(1));
    let result = rig.sender.send(&req, Sandbox).await;
    assert_eq!(result.class, C::Delivered);
    assert_eq!(result.status, Some(200));

    let seen = rig.sandbox.requests();
    assert_eq!(seen.len(), 1);
    let r = &seen[0];
    assert_eq!(r.method, "POST");
    assert_eq!(r.path, format!("/3/device/{}", token(1)));
    assert!(r.header("authorization").starts_with("bearer "));
    assert_eq!(r.header("apns-topic"), TOPIC);
    assert_eq!(r.header("apns-push-type"), "alert");
    assert_eq!(r.header("apns-priority"), "10");
    assert_eq!(r.header("apns-expiration"), "1700003600");
    assert_eq!(r.header("apns-collapse-id"), "item-1");
    assert_eq!(r.body, payload(&req));
    assert!(
        r.jwt_signature_ok,
        "the JWT verifies against the key's public half"
    );
    assert_eq!(
        r.jwt_header,
        serde_json::json!({"alg": "ES256", "kid": KEY_ID})
    );
    assert_eq!(r.jwt_claims, serde_json::json!({"iss": TEAM_ID, "iat": T0}));
}

#[test]
fn the_payload_is_byte_identical_to_the_relays_for_the_same_request() {
    // Copied from infra/push-relay/tests/handler.rs
    // (`an_alert_carries_title_body_level_thread_sound_badge_and_the_routing_keys`).
    let expected = r#"{"aps":{"alert":{"body":"Mother finished the job","title":"Job finished"},"badge":2,"category":"nostromo.mother","interruption-level":"time-sensitive","sound":"default","thread-id":"thread-1"},"host":"sendai","item":"item-1","kind":"mother","ref":"job-42","resolved":false}"#;
    assert_eq!(payload(&request(&token(1))).to_string(), expected);

    let mut passive = request(&token(1));
    passive.interruption_level = InterruptionLevel::Passive;
    passive.mutable_content = true;
    let v = payload(&passive);
    assert!(v["aps"].get("sound").is_none());
    assert_eq!(v["aps"]["mutable-content"], 1);

    let mut badge_only = request(&token(1));
    badge_only.title = None;
    badge_only.body = None;
    badge_only.badge = 7;
    assert_eq!(payload(&badge_only)["aps"], serde_json::json!({"badge": 7}));
}

#[tokio::test]
async fn a_body_over_4096_bytes_is_rejected_without_a_request() {
    let rig = Rig::new().await;
    let mut req = request(&token(1));
    req.title = Some("x".repeat(5000));
    let result = rig.sender.send(&req, Sandbox).await;
    assert_eq!(result.class, C::Rejected);
    assert_eq!(result.reason, Some(ApnsReason::PayloadTooLarge));
    assert_eq!(rig.total_requests(), 0);
}

// ── 2. environments, and the endpoints ───────────────────────────────────────

#[tokio::test]
async fn sandbox_and_production_devices_go_to_the_matching_endpoint() {
    let rig = Rig::new().await;
    let req = request(&token(1));
    assert_eq!(rig.sender.send(&req, Sandbox).await.env_used, Sandbox);
    assert_eq!(
        (rig.sandbox.request_count(), rig.production.request_count()),
        (1, 0)
    );
    assert_eq!(rig.sender.send(&req, Production).await.env_used, Production);
    assert_eq!(
        (rig.sandbox.request_count(), rig.production.request_count()),
        (1, 1)
    );
}

#[test]
fn the_only_production_endpoints_are_apples_two_hosts() {
    let e = ApnsEndpoints::apple();
    assert_eq!(e.production().as_str(), format!("{PRODUCTION_HOST}/"));
    assert_eq!(e.sandbox().as_str(), format!("{SANDBOX_HOST}/"));
    assert_eq!(e.production().host_str(), Some("api.push.apple.com"));
    assert_eq!(e.sandbox().host_str(), Some("api.sandbox.push.apple.com"));
}

// ── 3. the provider JWT ──────────────────────────────────────────────────────

#[test]
fn the_jwt_is_reused_for_50_minutes_then_minted_again() {
    let key = TestKey::new().load();
    let clock = ManualClock::new(T0);
    let mut tok = ProviderToken::new();
    assert_eq!(tok.age_secs(&clock), None);
    tok.current(&key, &clock).unwrap();
    clock.advance(2999);
    tok.current(&key, &clock).unwrap();
    assert_eq!(tok.age_secs(&clock), Some(2999), "reused at 49:59");
    clock.advance(1);
    tok.current(&key, &clock).unwrap();
    assert_eq!(tok.age_secs(&clock), Some(0), "re-minted at 50:00");
}

#[test]
fn a_forced_refresh_waits_for_a_token_20_minutes_old() {
    let key = TestKey::new().load();
    let clock = ManualClock::new(T0);
    let mut tok = ProviderToken::new();
    assert!(
        !tok.force_refresh(&key, &clock),
        "nothing minted yet: nothing to refresh"
    );
    tok.current(&key, &clock).unwrap();
    clock.advance(1199);
    assert!(!tok.force_refresh(&key, &clock));
    assert_eq!(tok.age_secs(&clock), Some(1199));
    clock.advance(1);
    assert!(tok.force_refresh(&key, &clock));
    assert_eq!(tok.age_secs(&clock), Some(0));
    clock.advance(1199);
    assert!(
        !tok.force_refresh(&key, &clock),
        "and never twice in 20 minutes"
    );
}

// ── 4. ExpiredProviderToken ──────────────────────────────────────────────────

#[tokio::test]
async fn an_expired_provider_token_25_minutes_old_is_re_minted_and_sent_once_more() {
    let rig = Rig::new().await;
    let req = request(&token(1));
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::Delivered);
    rig.clock.advance(25 * 60);
    rig.sandbox
        .script(vec![refuse(403, "ExpiredProviderToken"), ok()]);
    let result = rig.sender.send(&req, Sandbox).await;
    assert_eq!(result.class, C::Delivered);
    let seen = rig.sandbox.requests();
    assert_eq!(seen.len(), 3, "one send, one refused, one retry");
    assert_eq!(seen[1].iat(), T0, "the refused request used the old token");
    assert_eq!(seen[2].iat(), T0 + 25 * 60, "the retry used a fresh one");
    assert!(seen[2].jwt_signature_ok);
}

#[tokio::test]
async fn an_expired_provider_token_5_minutes_old_is_not_re_minted() {
    let rig = Rig::new().await;
    let req = request(&token(1));
    rig.sender.send(&req, Sandbox).await;
    rig.clock.advance(5 * 60);
    rig.sandbox
        .script(vec![refuse(403, "ExpiredProviderToken")]);
    let result = rig.sender.send(&req, Sandbox).await;
    assert_eq!(result.class, C::Rejected);
    assert_eq!(result.reason, Some(ApnsReason::ExpiredProviderToken));
    assert_eq!(rig.sandbox.request_count(), 2, "no retry");
}

#[tokio::test]
async fn an_expired_provider_token_right_after_a_fresh_mint_is_refused_credentials() {
    let rig = Rig::new().await;
    rig.sandbox
        .script(vec![refuse(403, "ExpiredProviderToken")]);
    let result = rig.sender.send(&request(&token(1)), Sandbox).await;
    assert_eq!(result.class, C::CredentialsRefused);
    assert_eq!(rig.sandbox.request_count(), 1, "no re-mint loop");
}

#[tokio::test]
async fn a_retry_that_is_expired_again_does_not_loop() {
    let rig = Rig::new().await;
    let req = request(&token(1));
    rig.sender.send(&req, Sandbox).await;
    rig.clock.advance(25 * 60);
    rig.sandbox.script(vec![
        refuse(403, "ExpiredProviderToken"),
        refuse(403, "ExpiredProviderToken"),
    ]);
    let result = rig.sender.send(&req, Sandbox).await;
    assert_eq!(result.class, C::CredentialsRefused);
    assert_eq!(rig.sandbox.request_count(), 3);
}

// ── 5. credentials refused ───────────────────────────────────────────────────

#[tokio::test]
async fn refused_credentials_pause_sends_for_60_minutes_then_try_once() {
    let rig = Rig::new().await;
    let req = request(&token(1));
    for reason in [
        "InvalidProviderToken",
        "MissingProviderToken",
        "BadCertificate",
    ] {
        let rig = Rig::new().await;
        rig.sandbox.script(vec![refuse(403, reason)]);
        let r = rig.sender.send(&req, Sandbox).await;
        assert_eq!(r.class, C::CredentialsRefused, "{reason}");
    }
    rig.sandbox
        .script(vec![refuse(403, "InvalidProviderToken")]);
    assert_eq!(
        rig.sender.send(&req, Sandbox).await.class,
        C::CredentialsRefused
    );
    assert_eq!(rig.sandbox.request_count(), 1);

    rig.clock.advance(3599);
    assert_eq!(
        rig.sender.send(&req, Sandbox).await.class,
        C::CredentialsRefused
    );
    assert_eq!(
        rig.sender.send(&req, Production).await.class,
        C::CredentialsRefused
    );
    assert_eq!(rig.total_requests(), 1, "no request inside the window");

    rig.clock.advance(1);
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::Delivered);
    assert_eq!(rig.total_requests(), 2, "one try after the window");
    assert_eq!(
        rig.sender.send(&req, Sandbox).await.class,
        C::Delivered,
        "success cleared it"
    );
}

// ── 6. dead tokens and the environment probe ─────────────────────────────────

#[tokio::test]
async fn gone_and_wrong_topic_tokens_are_dead() {
    for (status, reason) in [
        (410, "Unregistered"),
        (410, "ExpiredToken"),
        (400, "DeviceTokenNotForTopic"),
    ] {
        let rig = Rig::new().await;
        rig.sandbox.script(vec![refuse(status, reason)]);
        let r = rig
            .sender
            .send_with_probe(&request(&token(1)), Sandbox, None)
            .await;
        assert_eq!(r.class, C::DeadToken, "{status} {reason}");
        assert_eq!(rig.total_requests(), 1, "no probe for {reason}");
    }
}

#[tokio::test]
async fn a_bad_device_token_is_probed_once_in_the_other_environment() {
    let rig = Rig::new().await;
    rig.sandbox.script(vec![refuse(400, "BadDeviceToken")]);
    let r = rig
        .sender
        .send_with_probe(&request(&token(1)), Sandbox, None)
        .await;
    assert_eq!(r.class, C::Delivered);
    assert_eq!(r.env_used, Production);
    assert_eq!(r.env_confirmed, Some(Production));
    assert_eq!(
        (rig.sandbox.request_count(), rig.production.request_count()),
        (1, 1)
    );
}

#[tokio::test]
async fn a_token_bad_in_both_environments_is_dead_after_one_probe() {
    let rig = Rig::new().await;
    rig.sandbox.set_default(refuse(400, "BadDeviceToken"));
    rig.production.set_default(refuse(400, "BadDeviceToken"));
    let r = rig
        .sender
        .send_with_probe(&request(&token(1)), Sandbox, None)
        .await;
    assert_eq!(r.class, C::DeadToken);
    assert_eq!(r.env_confirmed, None);
    assert_eq!(rig.total_requests(), 2, "at most one probe");
}

#[tokio::test]
async fn a_confirmed_environment_is_never_probed() {
    let rig = Rig::new().await;
    rig.production.set_default(refuse(400, "BadDeviceToken"));
    let r = rig
        .sender
        .send_with_probe(&request(&token(1)), Sandbox, Some(Production))
        .await;
    assert_eq!(r.class, C::DeadToken);
    assert_eq!(r.env_used, Production);
    assert_eq!(
        (rig.sandbox.request_count(), rig.production.request_count()),
        (0, 1)
    );
}

// ── 6b. a probe that fails is not a dead token ───────────────────────────────

#[tokio::test]
async fn a_probe_that_is_unreachable_keeps_the_token_and_remembers_nothing() {
    let rig = Rig::new().await;
    rig.sandbox.script(vec![refuse(400, "BadDeviceToken")]);
    rig.production.script(vec![Answer::Drop]);
    let r = rig
        .sender
        .send_with_probe(&request(&token(1)), Sandbox, None)
        .await;
    assert_eq!(r.class, C::Unreachable);
    assert_eq!(r.env_confirmed, None);
}

#[tokio::test]
async fn a_probe_in_cooldown_keeps_the_token_and_remembers_nothing() {
    let rig = Rig::new().await;
    rig.production.script(vec![Answer::Drop]);
    let other = rig.sender.send(&request(&token(2)), Production).await;
    assert_eq!(other.class, C::Unreachable);
    rig.sandbox.script(vec![refuse(400, "BadDeviceToken")]);
    let r = rig
        .sender
        .send_with_probe(&request(&token(1)), Sandbox, None)
        .await;
    assert_eq!(r.class, C::CoolingDown);
    assert_eq!(r.env_confirmed, None);
}

#[tokio::test]
async fn a_probe_that_is_rate_fused_keeps_the_token_and_remembers_nothing() {
    let rig = Rig::new().await;
    let req = request(&token(1));
    for _ in 0..59 {
        assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::Delivered);
    }
    rig.sandbox.set_default(refuse(400, "BadDeviceToken"));
    let r = rig.sender.send_with_probe(&req, Sandbox, None).await;
    assert_eq!(r.class, C::RateFused);
    assert_eq!(r.env_confirmed, None);
}

#[tokio::test]
async fn a_probe_refused_for_credentials_keeps_the_token_and_remembers_nothing() {
    let rig = Rig::new().await;
    rig.sandbox.script(vec![refuse(400, "BadDeviceToken")]);
    rig.production
        .script(vec![refuse(403, "InvalidProviderToken")]);
    let r = rig
        .sender
        .send_with_probe(&request(&token(1)), Sandbox, None)
        .await;
    assert_eq!(r.class, C::CredentialsRefused);
    assert_eq!(r.env_confirmed, None);
}

#[tokio::test]
async fn a_probe_that_says_the_token_is_dead_makes_it_dead() {
    for reason in ["Unregistered", "DeviceTokenNotForTopic", "BadDeviceToken"] {
        let rig = Rig::new().await;
        rig.sandbox.script(vec![refuse(400, "BadDeviceToken")]);
        let status = if reason == "Unregistered" { 410 } else { 400 };
        rig.production.script(vec![refuse(status, reason)]);
        let r = rig
            .sender
            .send_with_probe(&request(&token(1)), Sandbox, None)
            .await;
        assert_eq!(r.class, C::DeadToken, "{reason}");
        assert_eq!(r.env_confirmed, None, "{reason}");
    }
}

// ── 7. unreachable and the cooldown ──────────────────────────────────────────

async fn cooldown_secs(rig: &Rig, req: &RelayRequest) -> i64 {
    // How long, in whole seconds, until a request goes out again.
    let before = rig.total_requests();
    let mut waited = 0;
    loop {
        let r = rig.sender.send(req, Sandbox).await;
        if rig.total_requests() > before {
            return waited;
        }
        assert_eq!(r.class, C::CoolingDown);
        rig.clock.advance(1);
        waited += 1;
        assert!(waited < 2000, "the cooldown never ends");
    }
}

#[tokio::test]
async fn a_503_starts_a_cooldown_with_bounded_jitter_and_no_request_meanwhile() {
    let req = request(&token(1));
    for (unit, expect) in [(0.0, 24), (0.5, 30), (0.999, 36)] {
        let rig = Rig::new().await;
        rig.jitter.set(unit);
        rig.sandbox.script(vec![refuse(503, "ServiceUnavailable")]);
        let r = rig.sender.send(&req, Sandbox).await;
        assert_eq!(r.class, C::Unreachable);
        assert_eq!(r.status, Some(503));
        assert_eq!(rig.sandbox.request_count(), 1);
        let waited = cooldown_secs(&rig, &req).await;
        assert!(
            (waited - expect).abs() <= 1,
            "unit {unit}: waited {waited}, want {expect}"
        );
        assert_eq!(
            rig.sandbox.request_count(),
            2,
            "the first request after the cooldown"
        );
    }
}

#[tokio::test]
async fn the_cooldown_doubles_to_a_cap_of_900_seconds_and_clears_on_success() {
    let rig = Rig::new().await;
    rig.jitter.set(0.5);
    let req = request(&token(1));
    rig.sandbox.set_default(refuse(500, "InternalServerError"));
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::Unreachable);
    let mut waits = Vec::new();
    for _ in 0..8 {
        // Each wait ends with a request that fails and starts the next cooldown.
        waits.push(cooldown_secs(&rig, &req).await);
    }
    assert_eq!(waits, vec![30, 60, 120, 240, 480, 900, 900, 900]);

    // Success clears it: the next failure starts from 30 again.
    rig.sandbox.set_default(ok());
    rig.clock.advance(2000);
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::Delivered);
    rig.sandbox.set_default(refuse(503, "ServiceUnavailable"));
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::Unreachable);
    assert_eq!(cooldown_secs(&rig, &req).await, 30);
}

#[tokio::test]
async fn a_cooldown_in_one_environment_does_not_stop_the_other() {
    let rig = Rig::new().await;
    rig.sandbox.script(vec![refuse(503, "ServiceUnavailable")]);
    let req = request(&token(1));
    rig.sender.send(&req, Sandbox).await;
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::CoolingDown);
    assert_eq!(rig.sender.send(&req, Production).await.class, C::Delivered);
}

#[tokio::test]
async fn too_many_provider_token_updates_is_a_cooldown_but_too_many_requests_is_not() {
    let rig = Rig::new().await;
    let req = request(&token(1));
    rig.sandbox.script(vec![refuse(429, "TooManyRequests")]);
    let r = rig.sender.send(&req, Sandbox).await;
    assert_eq!(r.class, C::Rejected);
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::Delivered);
    rig.sandbox
        .script(vec![refuse(429, "TooManyProviderTokenUpdates")]);
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::Unreachable);
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::CoolingDown);
}

#[tokio::test]
async fn other_refusals_are_rejected_with_a_closed_reason() {
    let rig = Rig::new().await;
    rig.sandbox.script(vec![
        refuse(400, "BadTopic"),
        refuse(400, "SomethingNew"),
        refuse(404, "NoSuchThing"),
    ]);
    let req = request(&token(1));
    let a = rig.sender.send(&req, Sandbox).await;
    assert_eq!(
        (a.class, a.reason),
        (C::Rejected, Some(ApnsReason::BadTopic))
    );
    let b = rig.sender.send(&req, Sandbox).await;
    assert_eq!((b.class, b.reason), (C::Rejected, Some(ApnsReason::Other)));
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::Rejected);
}

#[tokio::test]
async fn a_dropped_connection_is_unreachable() {
    let rig = Rig::new().await;
    rig.sandbox.script(vec![Answer::Drop]);
    let r = rig.sender.send(&request(&token(1)), Sandbox).await;
    assert_eq!(r.class, C::Unreachable);
    assert_eq!(r.status, None);
    assert_eq!(
        rig.sender.send(&request(&token(1)), Sandbox).await.class,
        C::CoolingDown
    );
}

#[tokio::test(start_paused = true)]
async fn a_request_that_never_answers_times_out_as_unreachable() {
    let rig = Rig::new().await;
    rig.sandbox.script(vec![Answer::Hang]);
    let r = rig.sender.send(&request(&token(1)), Sandbox).await;
    assert_eq!(r.class, C::Unreachable);
    assert_eq!(rig.sandbox.request_count(), 1);
    assert_eq!(
        rig.sender.send(&request(&token(1)), Sandbox).await.class,
        C::CoolingDown
    );
}

#[tokio::test]
async fn a_delivery_maps_for_the_publisher() {
    let r = |class, status, reason| SendResult {
        class,
        status,
        reason,
        env_used: Sandbox,
        env_confirmed: None,
    };
    assert_eq!(
        Delivery::from(r(C::Delivered, Some(200), None)),
        Delivery::Delivered
    );
    assert_eq!(
        Delivery::from(r(C::DeadToken, Some(410), Some(ApnsReason::Unregistered))),
        Delivery::Rejected {
            status: 410,
            reason: Some("Unregistered".into())
        }
    );
    assert_eq!(
        Delivery::from(r(C::Rejected, Some(400), None)),
        Delivery::Rejected {
            status: 400,
            reason: None
        }
    );
    for class in [
        C::Unreachable,
        C::CoolingDown,
        C::CredentialsRefused,
        C::RateFused,
    ] {
        assert_eq!(Delivery::from(r(class, None, None)), Delivery::Unreachable);
    }
}

// ── 8. the rate fuse ─────────────────────────────────────────────────────────

#[tokio::test]
async fn the_61st_send_to_one_token_in_a_window_is_fused() {
    let rig = Rig::new().await;
    let req = request(&token(1));
    for i in 0..60 {
        assert_eq!(
            rig.sender.send(&req, Sandbox).await.class,
            C::Delivered,
            "send {i}"
        );
    }
    assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::RateFused);
    assert_eq!(rig.total_requests(), 60);
    assert_eq!(
        rig.sender.send(&request(&token(2)), Sandbox).await.class,
        C::Delivered,
        "another token is not fused"
    );
    rig.clock.advance(600);
    assert_eq!(
        rig.sender.send(&req, Sandbox).await.class,
        C::Delivered,
        "a new window"
    );
}

#[tokio::test]
async fn the_601st_send_in_a_window_is_fused_whatever_the_token() {
    let rig = Rig::new().await;
    for t in 0..10 {
        let req = request(&token(t));
        for _ in 0..60 {
            assert_eq!(rig.sender.send(&req, Sandbox).await.class, C::Delivered);
        }
    }
    assert_eq!(rig.total_requests(), 600);
    assert_eq!(
        rig.sender.send(&request(&token(99)), Sandbox).await.class,
        C::RateFused
    );
    assert_eq!(rig.total_requests(), 600);
}

// ── 9. the key checks ────────────────────────────────────────────────────────

fn assert_key_problem(path: &Path, euid: u32, want: KeyProblem) {
    let got = load_key(path, euid).err();
    assert_eq!(got, Some(want), "{path:?}");
}

fn good_pem() -> String {
    let rng = ring::rand::SystemRandom::new();
    let der = ring::signature::EcdsaKeyPair::generate_pkcs8(
        &ring::signature::ECDSA_P256_SHA256_FIXED_SIGNING,
        &rng,
    )
    .unwrap();
    pem_of(der.as_ref(), "PRIVATE KEY")
}

fn key_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    dir
}

#[test]
fn a_valid_key_loads_and_nothing_is_written() {
    let k = TestKey::new();
    let listing = |p: &Path| {
        let mut v: Vec<_> = std::fs::read_dir(p)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                (e.file_name(), e.metadata().unwrap().modified().unwrap())
            })
            .collect();
        v.sort();
        v
    };
    let before = (
        listing(k.dir.path()),
        std::fs::metadata(k.dir.path()).unwrap().modified().unwrap(),
    );
    let loaded = load_key(&k.path, current_euid());
    assert!(loaded.is_ok());
    let after = (
        listing(k.dir.path()),
        std::fs::metadata(k.dir.path()).unwrap().modified().unwrap(),
    );
    assert_eq!(
        before, after,
        "the loader wrote, renamed or created something"
    );
    let mode = std::fs::metadata(&k.path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "and chmodded nothing");
}

#[test]
fn every_way_a_key_can_be_refused_is_its_own_class() {
    let euid = current_euid();
    let dir = key_dir();
    let path = dir.path().join("k.p8");

    // missing
    assert_key_problem(&path, euid, KeyProblem::Missing);
    // empty
    write_private(&path, "", 0o600);
    assert_key_problem(&path, euid, KeyProblem::NotP256Pkcs8);
    // group/other readable
    write_private(&path, &good_pem(), 0o644);
    assert_key_problem(&path, euid, KeyProblem::Permissions);
    write_private(&path, &good_pem(), 0o640);
    assert_key_problem(&path, euid, KeyProblem::Permissions);
    // owned by someone else (the daemon's euid is injected)
    write_private(&path, &good_pem(), 0o600);
    assert_key_problem(&path, euid + 1, KeyProblem::Owner);
    // too large
    write_private(&path, &"A".repeat(5 * 1024), 0o600);
    assert_key_problem(&path, euid, KeyProblem::TooLarge);
    // an RSA PKCS#8 wrapper (rsaEncryption OID), not a P-256 key
    let rsa = [
        0x30, 0x1d, 0x02, 0x01, 0x00, 0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d,
        0x01, 0x01, 0x01, 0x05, 0x00, 0x04, 0x03, 0x30, 0x01, 0x00,
    ];
    write_private(&path, &pem_of(&rsa, "PRIVATE KEY"), 0o600);
    assert_key_problem(&path, euid, KeyProblem::NotP256Pkcs8);
    // a P-384 PKCS#8
    let rng = ring::rand::SystemRandom::new();
    let p384 = ring::signature::EcdsaKeyPair::generate_pkcs8(
        &ring::signature::ECDSA_P384_SHA384_FIXED_SIGNING,
        &rng,
    )
    .unwrap();
    write_private(&path, &pem_of(p384.as_ref(), "PRIVATE KEY"), 0o600);
    assert_key_problem(&path, euid, KeyProblem::NotP256Pkcs8);
    // a SEC1 "EC PRIVATE KEY"
    write_private(
        &path,
        &pem_of(&[0x30, 0x03, 0x02, 0x01, 0x01], "EC PRIVATE KEY"),
        0o600,
    );
    assert_key_problem(&path, euid, KeyProblem::NotP256Pkcs8);
    // two blocks
    let one = good_pem();
    write_private(&path, &format!("{one}{one}"), 0o600);
    assert_key_problem(&path, euid, KeyProblem::NotP256Pkcs8);
    // a directory where the file should be
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    assert_key_problem(&sub, euid, KeyProblem::NotRegular);
    // a symlink to a good key
    let target = dir.path().join("target.p8");
    write_private(&target, &good_pem(), 0o600);
    let link = dir.path().join("link.p8");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert_key_problem(&link, euid, KeyProblem::NotRegular);
    // a good key in an open folder
    write_private(&path, &good_pem(), 0o600);
    assert!(load_key(&path, euid).is_ok());
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_key_problem(&path, euid, KeyProblem::DirPermissions);
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
    assert_key_problem(&path, euid, KeyProblem::DirPermissions);
}

#[test]
fn a_key_problem_line_is_fixed_and_names_no_path() {
    let k = TestKey::new();
    let dir = k.dir.path().to_string_lossy().to_string();
    let all = [
        KeyProblem::Missing,
        KeyProblem::NotRegular,
        KeyProblem::Owner,
        KeyProblem::Permissions,
        KeyProblem::DirPermissions,
        KeyProblem::TooLarge,
        KeyProblem::NotP256Pkcs8,
        KeyProblem::ConfigIncomplete,
        KeyProblem::Unreadable,
    ];
    let lines: std::collections::BTreeSet<_> = all.iter().map(|p| p.line()).collect();
    assert_eq!(lines.len(), all.len(), "one distinct line per class");
    for p in all {
        let line = p.line();
        assert!(
            line.starts_with("push: ") && line.ends_with("push is off"),
            "{line}"
        );
        assert!(!line.contains(&dir) && !line.contains(KEY_ID) && !line.contains('/'));
    }
    assert_eq!(
        KeyProblem::Permissions.line(),
        "push: the APNs key file is readable by others (want mode 0600); push is off"
    );
    assert_eq!(
        serde_json::to_string(&KeyProblem::NotP256Pkcs8).unwrap(),
        "\"not_p256_pkcs8\""
    );
}

// ── 10. Debug prints no secret ───────────────────────────────────────────────

#[tokio::test]
async fn debug_output_of_the_key_the_token_the_sender_and_a_device_holds_no_secret() {
    let rig = Rig::new().await;
    let tok = token(7);
    let pem = std::fs::read_to_string(&rig.key.path).unwrap();
    let body_line = pem.lines().nth(1).unwrap().to_string();

    let key = rig.key.load();
    assert_eq!(
        format!("{key:?}"),
        format!(
            "ApnsSigningKey {{ key_id_fp: {:?} }}",
            key_id_fingerprint(KEY_ID)
        )
    );
    assert!(key_id_fingerprint(KEY_ID).starts_with("sha256:"));
    assert_eq!(key_id_fingerprint(KEY_ID).len(), "sha256:".len() + 8);

    let mut jwt = ProviderToken::new();
    jwt.current(&key, &rig.clock).unwrap();
    let minted = jwt.current(&key, &rig.clock).unwrap().to_string();
    rig.sender.send(&request(&tok), Sandbox).await;
    let sent_jwt = rig.sandbox.requests()[0].jwt();

    let device = PushDevice {
        device_id: "dev-1".into(),
        apns_token: tok.clone(),
        environment: Sandbox,
        push_id: "pid".into(),
        capabilities: PushCapabilities::default(),
        prefs: Default::default(),
        env_confirmed: Some(Production),
        last_result: Some(C::Delivered),
    };
    for text in [
        format!("{key:?}"),
        format!("{jwt:?}"),
        format!("{:?}", rig.sender),
        format!("{device:?}"),
        format!("{:?}", rig.sender.send(&request(&tok), Sandbox).await),
    ] {
        for secret in [&tok, &minted, &sent_jwt, &body_line, &"BEGIN".to_string()] {
            assert!(!text.contains(secret.as_str()), "{text} leaks {secret}");
        }
    }
}

// ── 12. the device record ────────────────────────────────────────────────────

#[test]
fn a_device_file_from_before_the_new_fields_loads_and_round_trips() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("push").join("devices.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        r#"{"devices":{"d1":{"device_id":"d1","apns_token":"abcd","environment":"sandbox","push_id":"p1"}}}"#,
    )
    .unwrap();
    let mut store = DeviceStore::load(&path);
    assert!(store.unreadable_file().is_none());
    let d = store.get("d1").unwrap();
    assert_eq!((d.env_confirmed, d.last_result), (None, None));

    assert!(store.set_env_confirmed("p1", "abcd", Production).unwrap());
    assert!(store.set_last_result("p1", "abcd", C::DeadToken).unwrap());
    let again = DeviceStore::load(&path);
    let d = again.get("d1").unwrap();
    assert_eq!(d.env_confirmed, Some(Production));
    assert_eq!(d.last_result, Some(C::DeadToken));
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(on_disk["devices"]["d1"]["env_confirmed"], "production");
    assert_eq!(on_disk["devices"]["d1"]["last_result"], "dead_token");
}

#[test]
fn a_changed_token_forgets_the_confirmed_environment_and_the_same_token_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = DeviceStore::load(dir.path().join("push").join("devices.json"));
    let reg = |s: &mut DeviceStore, tok: &str| {
        s.register("d1", tok, Sandbox, "UTC", PushCapabilities::default())
            .unwrap()
    };
    reg(&mut store, "abcd");
    let push_id = store.get("d1").unwrap().push_id.clone();
    store
        .set_env_confirmed(&push_id, "abcd", Production)
        .unwrap();
    assert!(store.set_env_confirmed(&push_id, "ffff", Sandbox).is_ok());
    assert_eq!(
        store.get("d1").unwrap().env_confirmed,
        Some(Production),
        "a stale token changes nothing"
    );

    reg(&mut store, "abcd");
    assert_eq!(
        store.get("d1").unwrap().env_confirmed,
        Some(Production),
        "same token keeps it"
    );
    reg(&mut store, "beef");
    assert_eq!(
        store.get("d1").unwrap().env_confirmed,
        None,
        "new token clears it"
    );
}

// ── 13. [push.apns] ──────────────────────────────────────────────────────────

fn apns_cfg(key_id: &str, team_id: &str, topic: &str, key_path: Option<&str>) -> ApnsConfig {
    ApnsConfig {
        key_id: key_id.into(),
        team_id: team_id.into(),
        topic: topic.into(),
        key_path: key_path.map(Into::into),
    }
}

#[test]
fn apns_config_resolves_or_is_config_incomplete() {
    let home = Path::new("/home/op");
    let good = apns_cfg("ABC123DEFG", "TEAM123456", "com.example.app", None);
    let r = good.resolve_in(None, home).unwrap();
    assert_eq!(
        r.key_path,
        Path::new("/home/op/.nostromo/push/AuthKey_ABC123DEFG.p8"),
        "default path derives from key_id"
    );
    let r = good.resolve_in(Some(Path::new("/var/push")), home).unwrap();
    assert_eq!(r.key_path, Path::new("/var/push/AuthKey_ABC123DEFG.p8"));
    let tilde = apns_cfg(
        "ABC123DEFG",
        "TEAM123456",
        "com.example.app",
        Some("~/keys/k.p8"),
    );
    assert_eq!(
        tilde.resolve_in(None, home).unwrap().key_path,
        Path::new("/home/op/keys/k.p8")
    );

    let bad = [
        apns_cfg("abc123defg", "TEAM123456", "com.example.app", None),
        apns_cfg("ABC123DEF", "TEAM123456", "com.example.app", None),
        apns_cfg("ABC123DEFGH", "TEAM123456", "com.example.app", None),
        apns_cfg("ABC123DEFG", "TEAM12345!", "com.example.app", None),
        apns_cfg("ABC123DEFG", "", "com.example.app", None),
        apns_cfg("ABC123DEFG", "TEAM123456", "nodots", None),
        apns_cfg("ABC123DEFG", "TEAM123456", "com..app", None),
        apns_cfg("ABC123DEFG", "TEAM123456", "com.exa mple", None),
        apns_cfg(
            "ABC123DEFG",
            "TEAM123456",
            &format!("com.{}", "a".repeat(160)),
            None,
        ),
        apns_cfg(
            "ABC123DEFG",
            "TEAM123456",
            "com.example.app",
            Some("relative/k.p8"),
        ),
        apns_cfg(
            "ABC123DEFG",
            "TEAM123456",
            "com.example.app",
            Some("~user/k.p8"),
        ),
        ApnsConfig::default(),
    ];
    for cfg in bad {
        assert_eq!(
            cfg.resolve_in(None, home),
            Err(KeyProblem::ConfigIncomplete),
            "{cfg:?}"
        );
    }
}

#[test]
fn an_invalid_apns_table_does_not_break_the_rest_of_the_config() {
    let cfg: nostromo::config::PushConfig =
        toml::from_str("enabled = true\n[apns]\nkey_id = \"x\"\n").unwrap();
    assert_eq!(
        cfg.resolved_apns().unwrap().err(),
        Some(KeyProblem::ConfigIncomplete)
    );
    let none: nostromo::config::PushConfig = toml::from_str("enabled = true\n").unwrap();
    assert!(none.resolved_apns().is_none());
}

// ── Perri round 1 ────────────────────────────────────────────────────────────

#[test]
fn a_named_pipe_at_the_key_path_is_refused_and_does_not_hang() {
    let dir = key_dir();
    let path = dir.path().join("k.p8");
    let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
    // SAFETY: a valid NUL-terminated path in a temp dir.
    assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
    let (tx, rx) = std::sync::mpsc::channel();
    let euid = current_euid();
    std::thread::spawn(move || {
        let _ = tx.send(load_key(&path, euid).err());
    });
    let got = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("load_key hung on a named pipe");
    assert_eq!(got, Some(KeyProblem::NotRegular));
}

#[test]
fn the_folder_rule_wants_the_daemons_own_private_folder() {
    use nostromo::push::apns_key::check_folder;
    assert_eq!(check_folder(501, 0o40700, 501), Ok(()));
    assert_eq!(check_folder(0, 0o40700, 501), Err(KeyProblem::Owner));
    assert_eq!(check_folder(502, 0o40700, 501), Err(KeyProblem::Owner));
    assert_eq!(
        check_folder(501, 0o40750, 501),
        Err(KeyProblem::DirPermissions)
    );
    assert_eq!(
        check_folder(501, 0o40707, 501),
        Err(KeyProblem::DirPermissions)
    );
}

#[test]
fn the_folder_checked_is_the_keys_own() {
    // The key sits in an open folder; there is no other folder to point at.
    let k = TestKey::new();
    std::fs::set_permissions(k.dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_key_problem(&k.path, current_euid(), KeyProblem::DirPermissions);
}

#[test]
fn the_apple_client_does_not_follow_redirects() {
    let src = include_str!("../src/push/apns.rs");
    assert!(src.contains(".redirect(reqwest::redirect::Policy::none())"));
}

#[test]
fn a_sender_without_key_and_team_ids_is_refused() {
    let k = TestKey::new();
    for ids in [None, Some(("", TEAM_ID)), Some((KEY_ID, ""))] {
        let mut key = load_key(&k.path, current_euid()).unwrap();
        if let Some((kid, tid)) = ids {
            key = key.with_ids(kid, tid);
        }
        let made = ApnsSender::new(
            key,
            TOPIC.to_string(),
            ApnsEndpoints::apple(),
            Arc::new(ManualClock::new(T0)),
            FixedJitter::new(0.5),
        );
        assert!(made.is_err(), "{ids:?}");
    }
}

#[tokio::test]
async fn a_header_value_reqwest_rejects_is_a_local_error_not_an_unreachable_host() {
    let rig = Rig::new().await;
    let mut req = request(&token(1));
    req.collapse_id = "bad\nid".into();
    let r = rig.sender.send(&req, Sandbox).await;
    assert_eq!(r.class, C::Rejected);
    assert_eq!(rig.total_requests(), 0);
    // No cooldown was entered: a good send goes straight out.
    let ok = rig.sender.send(&request(&token(1)), Sandbox).await;
    assert_eq!(ok.class, C::Delivered);
}

#[test]
fn a_late_result_for_an_old_token_does_not_label_the_re_registered_device() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("push").join("devices.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        r#"{"devices":{"d1":{"device_id":"d1","apns_token":"ef01","environment":"sandbox","push_id":"p1"}}}"#,
    )
    .unwrap();
    let mut store = DeviceStore::load(&path);
    assert!(!store.set_last_result("p1", "abcd", C::DeadToken).unwrap());
    assert_eq!(store.get("d1").unwrap().last_result, None);
    assert!(store.set_last_result("p1", "ef01", C::Delivered).unwrap());
}
