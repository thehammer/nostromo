//! The direct APNs sender logs no secret (P1a, criterion P1a-5). Its own test
//! binary: a thread-local tracing subscriber shares callsite interest with every
//! other test in a binary, so this one runs alone.

#[path = "support/fake_apns.rs"]
mod fake_apns;

use std::sync::{Arc, Mutex};

use fake_apns::*;
use nostromo::push::apns::{payload, ApnsEndpoints, ApnsSender, Jitter};
use nostromo::push::apns_jwt::ManualClock;
use nostromo::push::publisher::{InterruptionLevel, PushType, RelayData, RelayRequest};
use nostromo::push::wire::PushEnvironment::Sandbox;

struct HalfJitter;

impl Jitter for HalfJitter {
    fn unit(&self) -> f64 {
        0.5
    }
}

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

struct LogWriter(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogWriter;

    fn make_writer(&'a self) -> LogWriter {
        LogWriter(self.0.clone())
    }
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

#[tokio::test]
async fn a_full_scripted_session_logs_no_token_jwt_key_payload_title_or_body() {
    let logs = LogBuf::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new("nostromo=trace"))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let key = TestKey::new();
    let identity = Identity::new();
    let sandbox = FakeApns::start(&identity, key.public.clone()).await;
    let production = FakeApns::start(&identity, key.public.clone()).await;
    let clock = ManualClock::new(1_700_000_400);
    let sender = ApnsSender::new(
        key.load(),
        TOPIC.to_string(),
        ApnsEndpoints::for_tests_split(production.url(), sandbox.url(), identity.root()),
        Arc::new(clock.clone()),
        Arc::new(HalfJitter),
    )
    .unwrap();

    let tok = "05".repeat(32);
    let req = request(&tok);
    sandbox.script(vec![
        ok(),
        refuse(400, "BadDeviceToken"),
        refuse(403, "InvalidProviderToken"),
    ]);
    sender.send(&req, Sandbox).await;
    sender.send_with_probe(&req, Sandbox, None).await;
    sender.send(&req, Sandbox).await;
    sender.send(&req, Sandbox).await; // refused: credentials window
    clock.advance(3600);
    sandbox.script(vec![refuse(503, "ServiceUnavailable")]);
    sender.send(&req, Sandbox).await;
    sender.send(&req, Sandbox).await; // cooling down
    sandbox.script(vec![Answer::Drop]);
    clock.advance(3600);
    sender.send(&req, Sandbox).await;

    let log = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(
        log.contains("push: APNs answered"),
        "the session logs something: {log}"
    );
    assert!(log.contains("InvalidProviderToken") && log.contains("status"));

    let pem = std::fs::read_to_string(&key.path).unwrap();
    let mut secrets: Vec<String> = vec![
        tok.clone(),
        "BEGIN".into(),
        pem.lines().nth(1).unwrap().to_string(),
        "Job finished".into(),
        "Mother finished the job".into(),
        "job-42".into(),
        "item-1".into(),
        "thread-1".into(),
        payload(&req).to_string(),
        "bearer".into(),
    ];
    for r in sandbox
        .requests()
        .iter()
        .chain(production.requests().iter())
    {
        secrets.push(r.jwt());
    }
    for s in secrets {
        assert!(!log.contains(&s), "the log leaks {s:?}:\n{log}");
    }
}
