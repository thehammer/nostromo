//! P1b: `nostromo push status` / `push test` end to end (the daemon's side),
//! and the engine's start / off matrix.
//!
//! The engine runs over the real sender against the loopback fake Apple
//! (`tests/support/fake_apns.rs`); nothing here calls Apple. The admin verbs
//! are served by `push::admin::handle`, the function the daemon's read loop
//! calls, so who may ask is exercised as it is wired.

#[path = "support/fake_apns.rs"]
mod fake_apns;

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use nostromo::config::{Config, PushConfig};
use nostromo::ipc::device_hub::HubCell;
use nostromo::ipc::devices::SatelliteAdmin;
use nostromo::ipc::peer::{may_receive, outbound, PeerTrust, SensitiveTags};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use nostromo::push::apns::{ApnsEndpoints, ApnsSender, Jitter};
use nostromo::push::apns_jwt::ManualClock;
use nostromo::push::apns_key::KeyProblem;
use nostromo::push::wire::{PushEnvironment, PushOutcome, PushResultClass};
use nostromo::push::{admin, ConfigSource, PushEngine, PushOff, SenderInfo};
use tempfile::TempDir;
use tokio::sync::mpsc;

fn token() -> String {
    "ab".repeat(32)
}

fn base() -> DateTime<Utc> {
    Utc::now()
        .date_naive()
        .and_hms_opt(10, 0, 0)
        .unwrap()
        .and_utc()
}

struct NoJitter;

impl Jitter for NoJitter {
    fn unit(&self) -> f64 {
        0.5
    }
}

struct Rig {
    fake: fake_apns::FakeApns,
    _key: fake_apns::TestKey,
    tmp: TempDir,
    clock: ManualClock,
    engine: Arc<PushEngine>,
    hub: HubCell,
    tx: mpsc::UnboundedSender<ServerMsg>,
    rx: mpsc::UnboundedReceiver<ServerMsg>,
}

impl Rig {
    /// An engine over the real sender, one fake Apple for both environments,
    /// and one registered phone (`phone`, sandbox).
    async fn new() -> Self {
        let key = fake_apns::TestKey::new();
        let identity = fake_apns::Identity::new();
        let fake = fake_apns::FakeApns::start(&identity, key.public.clone()).await;
        let clock = ManualClock::new(base().timestamp());
        let sender = ApnsSender::new(
            key.load(),
            fake_apns::TOPIC.to_string(),
            ApnsEndpoints::for_tests(fake.url(), identity.root()),
            Arc::new(clock.clone()),
            Arc::new(NoJitter),
        )
        .unwrap();
        let tmp = TempDir::new().unwrap();
        let cfg = PushConfig {
            state_dir: Some(tmp.path().join("push")),
            ..Default::default()
        };
        let source: ConfigSource = Arc::new(move || cfg.clone());
        let engine = PushEngine::with_sender(
            source,
            "tokyo".into(),
            None,
            Arc::new(sender),
            SenderInfo {
                key_id_fp: nostromo::push::apns_key::key_id_fingerprint(fake_apns::KEY_ID),
                team_id: fake_apns::TEAM_ID.into(),
                topic: fake_apns::TOPIC.into(),
            },
        )
        .unwrap();
        let hub = HubCell::default();
        assert!(hub.set_push(Arc::clone(&engine)).is_ok());
        let (tx, rx) = mpsc::unbounded_channel();
        let rig = Rig {
            fake,
            _key: key,
            tmp,
            clock,
            engine,
            hub,
            tx,
            rx,
        };
        let handled = rig.engine.dispatch(
            &ClientMsg::RegisterPush {
                apns_token: token(),
                environment: PushEnvironment::Sandbox,
                tz: "UTC".into(),
                capabilities: Default::default(),
            },
            PeerTrust::Paired,
            Some("phone"),
            &rig.tx,
        );
        assert_eq!(handled, nostromo::push::Dispatched::Handled);
        let mut rig = rig;
        while rig.rx.try_recv().is_ok() {}
        rig
    }

    /// Send `msg` as `trust` through the daemon's handler; the reply, if any.
    async fn ask(&mut self, msg: ClientMsg, trust: PeerTrust) -> Option<ServerMsg> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        assert!(admin::handle(&self.hub, &msg, trust, &tx), "{msg:?}");
        // A test send waits on the (loopback) Apple: give it its time.
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .ok()
            .flatten()
    }
}

fn status_msg() -> ClientMsg {
    ClientMsg::PushAdminStatus {
        request_id: "s".into(),
    }
}

fn test_msg(device: &str) -> ClientMsg {
    ClientMsg::PushAdminTest {
        request_id: "t".into(),
        device: device.into(),
    }
}

fn result_of(
    msg: Option<ServerMsg>,
) -> (
    Option<PushResultClass>,
    Option<u16>,
    Option<String>,
    Option<String>,
) {
    match msg {
        Some(ServerMsg::PushAdminTestResult {
            class,
            status,
            reason,
            refused,
            ..
        }) => (class, status, reason, refused),
        other => panic!("expected a test result, got {other:?}"),
    }
}

// ── status ───────────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_status_names_the_key_by_fingerprint_and_carries_no_token_push_id_or_jwt() {
    let mut rig = Rig::new().await;
    // One send, so there is a provider token to age and a result to show.
    let _ = rig.ask(test_msg("phone"), PeerTrust::LocalOther).await;
    let reply = rig.ask(status_msg(), PeerTrust::OperatorApp).await;
    let Some(ServerMsg::PushAdmin { body, .. }) = reply else {
        panic!("expected PushAdmin");
    };
    assert_eq!(body.mode, "apns");
    assert_eq!(
        body.key_id_fp.as_deref(),
        Some(nostromo::push::apns_key::key_id_fingerprint(fake_apns::KEY_ID).as_str())
    );
    assert_eq!(body.jwt_age_min, Some(0));
    assert!(!body.credentials_refused);
    assert_eq!(body.devices.len(), 1);
    assert_eq!(body.devices[0].device_id, "phone");
    assert_eq!(
        body.devices[0].last_result,
        Some(PushResultClass::Delivered)
    );
    assert_eq!(body.devices[0].reported_env, PushEnvironment::Sandbox);

    let text = serde_json::to_string(&body).unwrap();
    let push_id = std::fs::read_to_string(rig.tmp.path().join("push/devices.json"))
        .unwrap()
        .split("\"push_id\": \"")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .map(str::to_string)
        .expect("a push_id on disk");
    let jwt = rig.fake.requests()[0].jwt();
    for secret in [token(), push_id, jwt, fake_apns::KEY_ID.to_string()] {
        assert!(
            !text.contains(&secret),
            "the status leaks {secret:?}: {text}"
        );
    }
}

#[tokio::test]
async fn the_status_shows_a_cooldown_and_refused_credentials() {
    let mut rig = Rig::new().await;
    rig.fake.script(vec![fake_apns::Answer::Status(503, None)]);
    let _ = rig.ask(test_msg("phone"), PeerTrust::LocalOther).await;
    let Some(ServerMsg::PushAdmin { body, .. }) =
        rig.ask(status_msg(), PeerTrust::LocalOther).await
    else {
        panic!()
    };
    assert_eq!(
        body.cooldown.sandbox_secs, 30,
        "the first backoff, no jitter"
    );
    assert_eq!(body.cooldown.production_secs, 0);
    rig.clock.advance(31);
    let Some(ServerMsg::PushAdmin { body, .. }) =
        rig.ask(status_msg(), PeerTrust::LocalOther).await
    else {
        panic!()
    };
    assert_eq!(
        body.cooldown.sandbox_secs, 0,
        "the pause ends with the clock"
    );

    let mut refused = Rig::new().await;
    refused
        .fake
        .script(vec![fake_apns::refuse(403, "InvalidProviderToken")]);
    let _ = refused.ask(test_msg("phone"), PeerTrust::LocalOther).await;
    let Some(ServerMsg::PushAdmin { body, .. }) =
        refused.ask(status_msg(), PeerTrust::LocalOther).await
    else {
        panic!()
    };
    assert!(body.credentials_refused);
}

// ── test ─────────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_test_sends_exactly_one_fixed_notification_and_reports_the_class() {
    let mut rig = Rig::new().await;
    let reply = rig.ask(test_msg("phone"), PeerTrust::LocalOther).await;
    let (class, status, reason, refused) = result_of(reply.clone());
    assert_eq!(class, Some(PushResultClass::Delivered));
    assert_eq!((status, reason, refused), (Some(200), None, None));
    let (line, ok) = nostromo::push::cli::test_line(&reply.unwrap());
    assert_eq!(line, "delivered (sandbox)");
    assert!(ok);

    let seen = rig.fake.requests();
    assert_eq!(seen.len(), 1);
    let r = &seen[0];
    assert_eq!(r.body["aps"]["alert"]["title"], "Nostromo test");
    assert_eq!(r.body["aps"]["alert"]["body"], "tokyo", "the host's name");
    assert_eq!(r.body["aps"]["interruption-level"], "active");
    assert_eq!(r.body["aps"]["badge"], 0);
    assert!(r.body["aps"].get("mutable-content").is_none());
    assert_eq!(r.body["kind"], "summary");
    assert_eq!(r.body["host"], "tokyo");
    assert_eq!(
        r.header("apns-collapse-id"),
        r.body["item"].as_str().unwrap()
    );
    assert_eq!(r.header("apns-priority"), "10");
    let expiry: i64 = r.header("apns-expiration").parse().unwrap();
    assert!(
        (expiry - (Utc::now() + Duration::hours(4)).timestamp()).abs() < 30,
        "now + 4 h"
    );

    // It is in the phone's sent log like any notification.
    let (tx, mut rx) = mpsc::unbounded_channel();
    rig.engine.dispatch(
        &ClientMsg::PushSentLog,
        PeerTrust::Paired,
        Some("phone"),
        &tx,
    );
    let Some(ServerMsg::PushSentLog { entries }) = rx.try_recv().ok() else {
        panic!("a sent log")
    };
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].title, "Nostromo test");
    assert_eq!(entries[0].outcome, PushOutcome::DeliveredToApple);
}

#[tokio::test]
async fn a_second_test_for_the_same_device_within_a_minute_makes_no_request() {
    let rig = Rig::new().await;
    let t0 = base();
    let first = rig.engine.admin_test("a", "phone", t0).await;
    assert_eq!(result_of(Some(first)).0, Some(PushResultClass::Delivered));
    assert_eq!(rig.fake.request_count(), 1);

    let second = rig
        .engine
        .admin_test("b", "phone", t0 + Duration::seconds(59))
        .await;
    let (class, _, _, refused) = result_of(Some(second));
    assert_eq!((class, refused.as_deref()), (None, Some("rate_limited")));
    assert_eq!(rig.fake.request_count(), 1, "no network call");

    let third = rig
        .engine
        .admin_test("c", "phone", t0 + Duration::seconds(60))
        .await;
    assert_eq!(result_of(Some(third)).0, Some(PushResultClass::Delivered));
    assert_eq!(rig.fake.request_count(), 2);
}

#[tokio::test]
async fn a_test_for_an_unknown_device_makes_no_request() {
    let mut rig = Rig::new().await;
    let reply = rig.ask(test_msg("nobody"), PeerTrust::LocalOther).await;
    let (class, _, _, refused) = result_of(reply.clone());
    assert_eq!((class, refused.as_deref()), (None, Some("unknown_device")));
    assert_eq!(rig.fake.request_count(), 0);
    let (line, ok) = nostromo::push::cli::test_line(&reply.unwrap());
    assert_eq!((line.as_str(), ok), ("unknown device", false));
}

#[tokio::test]
async fn a_test_apple_refuses_prints_its_status_and_reason_and_is_not_a_success() {
    let mut rig = Rig::new().await;
    rig.fake.script(vec![
        fake_apns::refuse(400, "BadDeviceToken"),
        fake_apns::refuse(400, "BadDeviceToken"),
    ]);
    let reply = rig.ask(test_msg("phone"), PeerTrust::LocalOther).await;
    let (line, ok) = nostromo::push::cli::test_line(&reply.unwrap());
    assert!(!ok);
    assert!(line.starts_with("dead token 400 BadDeviceToken"), "{line}");
}

// ── who may ask ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn the_verbs_are_served_for_the_operator_app_and_other_local_peers_only() {
    for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
        let mut rig = Rig::new().await;
        assert!(matches!(
            rig.ask(status_msg(), trust).await,
            Some(ServerMsg::PushAdmin { .. })
        ));
        assert!(matches!(
            rig.ask(test_msg("phone"), trust).await,
            Some(ServerMsg::PushAdminTestResult { .. })
        ));
    }
    // Through the real outbound gate: the refused peer receives the refusal
    // frame the server's network refusal uses, and nothing else.
    for trust in [
        PeerTrust::Tcp,
        PeerTrust::Paired,
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Full,
        },
        PeerTrust::Routed,
    ] {
        let rig = Rig::new().await;
        let tags = SensitiveTags::default();
        for msg in [status_msg(), test_msg("phone")] {
            let (tx, mut rx) = mpsc::unbounded_channel();
            assert!(admin::handle(&rig.hub, &msg, trust, &tx));
            let frames: Vec<ServerMsg> = std::iter::from_fn(|| rx.try_recv().ok())
                .filter_map(|m| outbound(trust, m, &tags))
                .collect();
            assert!(
                matches!(frames.as_slice(), [ServerMsg::Error { message }]
                    if message.starts_with("requires_secure_connection: ")),
                "{trust:?}: the refusal and nothing else reaches the peer, got {frames:?}"
            );
        }
        assert_eq!(rig.fake.request_count(), 0, "{trust:?}: no send");
    }
}

/// The gate stays as it was: the admin-error frame with this code is for a
/// satellite only, which is why the refusal goes out as a plain `Error`.
#[test]
fn the_gate_is_not_widened_for_the_admin_error_refusal_code() {
    let frame = ServerMsg::DeviceAdminError {
        request_id: "s".to_string(),
        reason: "requires_secure_connection".to_string(),
    };
    let tags = SensitiveTags::default();
    for trust in [PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed] {
        assert!(!may_receive(trust, &frame, &tags), "{trust:?}");
    }
}

#[tokio::test]
async fn other_messages_are_not_taken_by_the_admin_handler() {
    let rig = Rig::new().await;
    let (tx, _rx) = mpsc::unbounded_channel();
    assert!(!admin::handle(
        &rig.hub,
        &ClientMsg::PushWaiting,
        PeerTrust::LocalOther,
        &tx
    ));
}

#[tokio::test]
async fn with_the_engine_off_both_verbs_answer_with_its_reason() {
    let hub = HubCell::default();
    hub.set_push_off(PushOff::Key(KeyProblem::Permissions));
    let (tx, mut rx) = mpsc::unbounded_channel();
    assert!(admin::handle(
        &hub,
        &status_msg(),
        PeerTrust::LocalOther,
        &tx
    ));
    let Some(ServerMsg::PushAdmin { body, .. }) = rx.recv().await else {
        panic!()
    };
    assert_eq!(body.mode, "off");
    assert_eq!(body.off_reason.as_deref(), Some("permissions"));
    assert!(body.key_id_fp.is_none() && body.devices.is_empty());

    assert!(admin::handle(
        &hub,
        &test_msg("phone"),
        PeerTrust::LocalOther,
        &tx
    ));
    let reply = rx.recv().await;
    let (line, ok) = nostromo::push::cli::test_line(reply.as_ref().unwrap());
    assert_eq!((line.as_str(), ok), (KeyProblem::Permissions.line(), false));

    // No table at all reads as not configured.
    let bare = HubCell::default();
    assert!(admin::handle(
        &bare,
        &status_msg(),
        PeerTrust::LocalOther,
        &tx
    ));
    let Some(ServerMsg::PushAdmin { body, .. }) = rx.recv().await else {
        panic!()
    };
    assert_eq!(body.off_reason.as_deref(), Some(admin::NOT_HERE));
}

// ── the status text ──────────────────────────────────────────────────────────

#[tokio::test]
async fn the_status_text_has_the_layout_the_operator_reads() {
    let mut rig = Rig::new().await;
    let _ = rig.ask(test_msg("phone"), PeerTrust::LocalOther).await;
    let Some(ServerMsg::PushAdmin { body, .. }) =
        rig.ask(status_msg(), PeerTrust::LocalOther).await
    else {
        panic!()
    };
    let config = Config {
        push: Some(PushConfig {
            state_dir: Some(rig.tmp.path().join("push")),
            ..Default::default()
        }),
        ..Default::default()
    };
    let mut out = Vec::new();
    nostromo::push::cli::status_with(&config, Some(&body), &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    let fp = nostromo::push::apns_key::key_id_fingerprint(fake_apns::KEY_ID);
    for line in [
        "mode: apns".to_string(),
        format!("key: loaded (key id {fp})"),
        format!("team: {}", fake_apns::TEAM_ID),
        format!("topic: {}", fake_apns::TOPIC),
        "provider token: 0 min old".to_string(),
        "cooldown: none".to_string(),
    ] {
        assert!(text.lines().any(|l| l == line), "{line:?} in:\n{text}");
    }
    let device = text
        .lines()
        .find(|l| l.starts_with("device phone: "))
        .unwrap_or_else(|| panic!("a device line in:\n{text}"));
    assert!(
        device.starts_with("device phone: reported sandbox, confirmed none, last result delivered, last delivery 20"),
        "{device}"
    );
    assert!(!text.contains(&token()), "{text}");
}

// ── the engine's start / off matrix ──────────────────────────────────────────

fn apns_table(key: &fake_apns::TestKey) -> nostromo::config::ApnsConfig {
    nostromo::config::ApnsConfig {
        key_id: fake_apns::KEY_ID.into(),
        team_id: fake_apns::TEAM_ID.into(),
        topic: fake_apns::TOPIC.into(),
        key_path: Some(key.path.clone()),
    }
}

fn start(cfg: PushConfig) -> Result<Arc<PushEngine>, PushOff> {
    let source: ConfigSource = Arc::new(move || cfg.clone());
    PushEngine::start(source, "tokyo".into(), None)
}

#[test]
fn the_engine_starts_only_from_a_usable_push_apns_and_otherwise_says_one_fixed_thing() {
    let key = fake_apns::TestKey::new();
    let state = TempDir::new().unwrap();
    let base = PushConfig {
        state_dir: Some(state.path().join("push")),
        apns: Some(apns_table(&key)),
        ..Default::default()
    };
    assert!(start(base.clone()).is_ok(), "a valid key starts the engine");

    // Switched off: no line, no engine.
    let off = start(PushConfig {
        enabled: false,
        ..base.clone()
    })
    .err()
    .unwrap();
    assert_eq!((off, off.line()), (PushOff::Disabled, None));

    // No [push.apns] and no relay: not configured, and not a problem.
    let off = start(PushConfig {
        apns: None,
        ..base.clone()
    })
    .err()
    .unwrap();
    assert_eq!((off, off.line()), (PushOff::NotConfigured, None));

    // The removed relay_url alone: off, with one line.
    let off = start(PushConfig {
        apns: None,
        relay_url: Some("https://relay.example".into()),
        ..base.clone()
    })
    .err()
    .unwrap();
    assert_eq!(off, PushOff::RelayRemoved);
    assert_eq!(
        off.line(),
        Some("push: relay mode was removed; configure [push.apns]")
    );

    // Both: it sends direct, and says relay_url is ignored.
    assert!(start(PushConfig {
        relay_url: Some("https://relay.example".into()),
        ..base.clone()
    })
    .is_ok());
    assert_eq!(
        nostromo::push::RELAY_URL_IGNORED_LINE,
        "push: relay_url is ignored; sending direct to Apple"
    );

    // Each way the key can be refused is that class's own line.
    let mut bad_id = apns_table(&key);
    bad_id.key_id = "short".into();
    let missing = {
        let mut t = apns_table(&key);
        t.key_path = Some(key.dir.path().join("AuthKey_NOPE123456.p8"));
        t
    };
    for (table, problem) in [
        (bad_id, KeyProblem::ConfigIncomplete),
        (missing, KeyProblem::Missing),
    ] {
        let off = start(PushConfig {
            apns: Some(table),
            ..base.clone()
        })
        .err()
        .unwrap();
        assert_eq!(off, PushOff::Key(problem));
        assert_eq!(off.line(), Some(problem.line()));
    }
    std::fs::set_permissions(&key.path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let off = start(base).err().unwrap();
    assert_eq!(off, PushOff::Key(KeyProblem::Permissions));
    assert_eq!(off.word(), "permissions");
    // The words docs/push.md's troubleshooting table lists.
    for (problem, word) in [
        (KeyProblem::DirPermissions, "dir_permissions"),
        (KeyProblem::NotP256Pkcs8, "not_p256_pkcs8"),
        (KeyProblem::TooLarge, "too_large"),
        (KeyProblem::ConfigIncomplete, "config_incomplete"),
        (KeyProblem::NotRegular, "not_regular"),
    ] {
        assert_eq!(PushOff::Key(problem).word(), word);
    }
}

#[test]
fn an_old_config_with_a_relay_still_loads() {
    let toml = r#"
        [push]
        relay_url = "https://relay.example"
        relay_token_path = "/nonexistent/token"
        decision_grace_secs = 30
    "#;
    let cfg: Config = toml::from_str(toml).expect("an old config.toml loads");
    let push = cfg.push.unwrap();
    assert_eq!(push.relay_url.as_deref(), Some("https://relay.example"));
    assert!(push.apns.is_none());
}

/// Nothing is ever sent to `relay_url`, even with a usable `[push.apns]`.
#[tokio::test]
async fn relay_url_is_never_contacted() {
    let relay = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    relay.set_nonblocking(true).unwrap();
    let url = format!("http://{}", relay.local_addr().unwrap());
    let mut rig = Rig::new().await;
    // The engine in the rig has no relay; start a real one beside it with one.
    let key = fake_apns::TestKey::new();
    let state = TempDir::new().unwrap();
    let engine = start(PushConfig {
        state_dir: Some(state.path().join("push")),
        apns: Some(apns_table(&key)),
        relay_url: Some(url),
        ..Default::default()
    })
    .expect("direct sending starts");
    let _ = rig.ask(test_msg("phone"), PeerTrust::LocalOther).await;
    drop(engine);
    assert!(
        relay.accept().is_err(),
        "no connection ever reached relay_url"
    );
}

#[test]
fn the_push_test_wait_exceeds_the_senders_worst_case() {
    assert!(
        nostromo::device_cli::PUSH_TEST_WAIT > nostromo::push::apns::SEND_WITH_PROBE_WORST_CASE
    );
}

#[tokio::test]
async fn a_test_for_a_device_whose_token_was_dropped_makes_no_request_and_says_no_token() {
    let rig = Rig::new().await;
    // Apple refused the token as dead: the device keeps its record, not its token.
    rig.fake
        .script(vec![fake_apns::refuse(410, "Unregistered")]);
    let t0 = base();
    rig.engine.admin_test("t", "phone", t0).await;
    let before = rig.fake.request_count();
    let reply = rig
        .engine
        .admin_test("t", "phone", t0 + Duration::seconds(120))
        .await;
    let reply = Some(reply);
    let (class, ..) = result_of(reply);
    assert_eq!(class, Some(PushResultClass::NoToken));
    assert_eq!(rig.fake.request_count(), before, "no request was made");
}
