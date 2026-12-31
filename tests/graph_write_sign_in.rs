//! Signing in for Graph **write** access (`Mail.ReadWrite`), kept entirely apart
//! from the read sign-in.
//!
//! What this file pins down:
//!  * only a grant that really carries `Mail.ReadWrite` and has not expired
//!    yields a `WriteToken`;
//!  * the device flow maps Microsoft's answers to closed outcomes, and polls
//!    only while the caller is waiting;
//!  * refresh tells "Microsoft said no" apart from "could not ask";
//!  * (AC31) no write outcome ever disturbs the read token, its cache file or
//!    the read sign-in prompt;
//!  * tokens, codes and response text never reach Debug output or logs.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::Utc;
use nostromo::data::graph_client::{
    GraphClient, GraphOptions, SignInMethod, WriteGrant, WriteRefreshError, WriteSignInEnd,
    WriteToken, WRITE_SCOPES,
};
use serde_json::{json, Value};
use tempfile::TempDir;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const READ_SCOPES: &str = "Mail.Read Calendars.Read offline_access";
const CLIENT_ID: &str = "write-test-client";
const TOKEN: &str = "/contoso-tenant/oauth2/v2.0/token";
const DEVICE: &str = "/contoso-tenant/oauth2/v2.0/devicecode";

const READ_AT: &str = "read-access-SECRET";
const READ_RT: &str = "read-refresh-SECRET";
const WRITE_AT: &str = "write-access-SECRET";
const WRITE_RT: &str = "write-refresh-SECRET";
const DEVICE_CODE: &str = "device-code-SECRET";
const USER_CODE: &str = "USERCODE-SECRET";
const DESCRIPTION: &str = "AADSTS-description-SECRET";

// ── Harness ──────────────────────────────────────────────────────────────────

async fn client(login_base: &str, graph_base: &str, cache: PathBuf) -> GraphClient {
    client_with_timeout(login_base, graph_base, cache, Duration::from_secs(20)).await
}

async fn client_with_timeout(
    login_base: &str,
    graph_base: &str,
    cache: PathBuf,
    request_timeout: Duration,
) -> GraphClient {
    GraphClient::with_options(
        CLIENT_ID.into(),
        "contoso-tenant".into(),
        cache,
        GraphOptions {
            login_base: login_base.to_owned(),
            graph_base: graph_base.to_owned(),
            use_m365_cli: false,
            sign_in_method: SignInMethod::DeviceCode,
            min_device_poll: Duration::from_millis(10),
            request_timeout,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

/// A mock Microsoft and a client that is already signed in for reading.
struct Fx {
    server: MockServer,
    dir: TempDir,
    client: GraphClient,
    cache_bytes: Vec<u8>,
}

impl Fx {
    async fn signed_in() -> Self {
        let server = MockServer::start().await;
        let dir = TempDir::new().unwrap();
        let cache = dir.path().join("graph-token.json");
        let cache_bytes = json!({
            "access_token": READ_AT,
            "refresh_token": READ_RT,
            "expires_at": Utc::now().timestamp() + 3600,
        })
        .to_string()
        .into_bytes();
        std::fs::write(&cache, &cache_bytes).unwrap();
        let client = client(&server.uri(), &server.uri(), cache).await;
        Mock::given(method("GET"))
            .and(path("/me/ping"))
            .and(header(
                "authorization",
                format!("Bearer {READ_AT}").as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
            .mount(&server)
            .await;
        Fx {
            server,
            dir,
            client,
            cache_bytes,
        }
    }

    async fn assert_read_sign_in_untouched(&self, after: &str) {
        let got: Value = self
            .client
            .get_json("/me/ping")
            .await
            .unwrap_or_else(|e| panic!("read token stopped working after {after}: {e}"));
        assert_eq!(got["ok"], true, "after {after}");
        assert!(
            self.client.pending_prompt().await.is_none(),
            "after {after}"
        );
        assert!(
            self.client.ensure_authed().await.unwrap().is_none(),
            "after {after}"
        );
        assert_eq!(
            std::fs::read(self.dir.path().join("graph-token.json")).unwrap(),
            self.cache_bytes,
            "read token cache changed after {after}"
        );
    }

    async fn device_code(&self, expires_in: u64) {
        mount_device_code(&self.server, expires_in).await;
    }

    async fn token(&self, response: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path(TOKEN))
            .respond_with(response)
            .mount(&self.server)
            .await;
    }

    async fn token_once(&self, response: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path(TOKEN))
            .respond_with(response)
            .up_to_n_times(1)
            .mount(&self.server)
            .await;
    }

    async fn sign_in(&self) -> WriteSignInEnd {
        let flow = self.client.begin_write_sign_in().await.unwrap();
        tokio::time::timeout(Duration::from_secs(20), flow.wait())
            .await
            .expect("write sign-in never ended")
    }

    async fn posts(&self, to: &str) -> Vec<Vec<(String, String)>> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method.as_str() == "POST" && r.url.path() == to)
            .map(|r| form(&r.body))
            .collect()
    }
}

async fn mount_device_code(server: &MockServer, expires_in: u64) {
    Mock::given(method("POST"))
        .and(path(DEVICE))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "device_code": DEVICE_CODE,
            "user_code": USER_CODE,
            "verification_uri": "https://microsoft.com/devicelogin",
            "expires_in": expires_in,
            "interval": 0,
        })))
        .mount(server)
        .await;
}

fn form(body: &[u8]) -> Vec<(String, String)> {
    let url = format!("http://x/?{}", String::from_utf8_lossy(body));
    reqwest::Url::parse(&url)
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

fn field<'a>(form: &'a [(String, String)], name: &str) -> &'a str {
    form.iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
        .unwrap_or_else(|| panic!("request has no `{name}` field"))
}

fn oauth_error(error: &str, codes: &[u32]) -> ResponseTemplate {
    ResponseTemplate::new(400).set_body_json(json!({
        "error": error,
        "error_codes": codes,
        "error_description": DESCRIPTION,
    }))
}

fn success(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

fn write_success() -> ResponseTemplate {
    success(json!({
        "access_token": WRITE_AT,
        "refresh_token": WRITE_RT,
        "expires_in": 3600,
        "scope": "Mail.ReadWrite Mail.Read Calendars.Read",
    }))
}

fn grant(expires_in: i64, scope: &str, refresh_token: Option<&str>) -> WriteGrant {
    serde_json::from_value(json!({
        "access_token": WRITE_AT,
        "refresh_token": refresh_token,
        "expires_at": Utc::now().timestamp() + expires_in,
        "scope": scope,
    }))
    .expect("a stored grant deserialises")
}

fn stored(grant: &WriteGrant) -> Value {
    serde_json::to_value(grant).unwrap()
}

fn assert_no_secrets(text: &str, what: &str) {
    for secret in [READ_AT, READ_RT, WRITE_AT, WRITE_RT, DEVICE_CODE] {
        assert!(!text.contains(secret), "{what} leaks {secret}: {text}");
    }
}

fn end_name(end: &WriteSignInEnd) -> &'static str {
    match end {
        WriteSignInEnd::Granted(_) => "Granted",
        WriteSignInEnd::Declined => "Declined",
        WriteSignInEnd::AdminApprovalRequired => "AdminApprovalRequired",
        WriteSignInEnd::Expired(None) => "Expired",
        WriteSignInEnd::Failed(None) => "Failed",
        WriteSignInEnd::Expired(Some(_)) | WriteSignInEnd::Failed(Some(_)) => {
            "a browser-flow text on the device-code path"
        }
    }
}

// ── Grants and write tokens ──────────────────────────────────────────────────

#[test]
fn write_scopes_add_mail_read_write_to_the_read_scopes() {
    assert_eq!(
        WRITE_SCOPES,
        "Mail.ReadWrite Mail.Read Calendars.Read offline_access"
    );
}

#[test]
fn only_a_scope_list_with_mail_read_write_yields_a_write_token() {
    let cases = [
        ("Mail.ReadWrite", true),
        ("Calendars.Read Mail.ReadWrite Mail.Read", true),
        ("mail.readwrite", true),
        ("https://graph.microsoft.com/Mail.ReadWrite", true),
        ("Mail.Read Calendars.Read", false),
        ("Mail.ReadWrite.Shared Mail.Read", false),
        ("", false),
    ];
    for (scope, allowed) in cases {
        assert_eq!(
            grant(3600, scope, None).write_token().is_some(),
            allowed,
            "stored grant with scope {scope:?}"
        );
        assert_eq!(
            WriteToken::from_grant(WRITE_AT.to_owned(), scope).is_some(),
            allowed,
            "from_grant with scope {scope:?}"
        );
    }
}

#[test]
fn a_grant_within_a_minute_of_expiry_yields_no_write_token() {
    for (expires_in, usable) in [(-10, false), (30, false), (300, true)] {
        assert_eq!(
            grant(expires_in, "Mail.ReadWrite", Some(WRITE_RT))
                .write_token()
                .is_some(),
            usable,
            "expires in {expires_in}s"
        );
    }
}

#[test]
fn a_stored_grant_round_trips_and_never_prints_its_tokens() {
    let original = grant(3600, "Mail.ReadWrite Mail.Read", Some(WRITE_RT));
    let json = stored(&original);
    assert_eq!(json["access_token"], WRITE_AT);
    assert_eq!(json["refresh_token"], WRITE_RT);
    assert_eq!(json["scope"], "Mail.ReadWrite Mail.Read");
    assert_eq!(json["expires_at"], original.expires_at().timestamp());
    assert_eq!(original.scope(), "Mail.ReadWrite Mail.Read");

    let reloaded: WriteGrant = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(stored(&reloaded.clone()), json);
    assert!(stored(&grant(3600, "Mail.ReadWrite", None))["refresh_token"].is_null());

    assert_no_secrets(&format!("{original:?} {original:#?}"), "WriteGrant Debug");
    let token = original.write_token().unwrap();
    assert_no_secrets(&format!("{token:?} {token:#?}"), "WriteToken Debug");
}

// ── Device flow ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn write_sign_in_asks_for_write_scopes_and_returns_the_grant() {
    let fx = Fx::signed_in().await;
    fx.device_code(900).await;
    fx.token(write_success()).await;

    let flow = fx.client.begin_write_sign_in().await.unwrap();
    assert_eq!(flow.prompt().user_code, USER_CODE);
    assert_eq!(
        flow.prompt().verification_uri,
        "https://microsoft.com/devicelogin"
    );
    assert!(flow.prompt().expires_at > Utc::now() + chrono::Duration::seconds(800));
    assert!(!format!("{flow:?}").contains(DEVICE_CODE));

    let end = flow.wait().await;
    assert_no_secrets(&format!("{end:?} {end:#?}"), "WriteSignInEnd Debug");
    let WriteSignInEnd::Granted(grant) = end else {
        panic!("expected Granted, got {end:?}");
    };
    let json = stored(&grant);
    assert_eq!(json["access_token"], WRITE_AT);
    assert_eq!(json["refresh_token"], WRITE_RT);
    let lifetime = grant.expires_at().timestamp() - Utc::now().timestamp();
    assert!((3500..=3600).contains(&lifetime), "lifetime {lifetime}");
    assert!(grant.write_token().is_some());

    let device = fx.posts(DEVICE).await;
    assert_eq!(device.len(), 1);
    assert_eq!(field(&device[0], "client_id"), CLIENT_ID);
    assert_eq!(field(&device[0], "scope"), WRITE_SCOPES);
    let polls = fx.posts(TOKEN).await;
    assert_eq!(field(&polls[0], "client_id"), CLIENT_ID);
    assert_eq!(field(&polls[0], "device_code"), DEVICE_CODE);
}

#[tokio::test]
async fn polling_continues_through_pending_server_errors_and_slow_down() {
    let fx = Fx::signed_in().await;
    fx.device_code(900).await;
    fx.token_once(oauth_error("authorization_pending", &[70016]))
        .await;
    fx.token_once(ResponseTemplate::new(503).set_body_string("<html>unavailable</html>"))
        .await;
    fx.token_once(oauth_error("slow_down", &[])).await;
    fx.token(write_success()).await;

    let started = std::time::Instant::now();
    let end = fx.sign_in().await;

    assert_eq!(end_name(&end), "Granted");
    assert_eq!(fx.posts(TOKEN).await.len(), 4);
    assert!(
        started.elapsed() >= Duration::from_secs(5),
        "slow_down must add 5 s to the wait"
    );
}

#[tokio::test]
async fn each_terminal_answer_maps_to_its_outcome_without_touching_the_read_sign_in() {
    let lacking = |scope: Value| {
        let mut body = json!({
            "access_token": WRITE_AT,
            "refresh_token": WRITE_RT,
            "expires_in": 3600,
        });
        if !scope.is_null() {
            body["scope"] = scope;
        }
        success(body)
    };
    let cases: Vec<(&str, ResponseTemplate, &str)> = vec![
        (
            "access_denied with 90094",
            oauth_error("access_denied", &[90094]),
            "AdminApprovalRequired",
        ),
        (
            "invalid_grant with 90095",
            oauth_error("invalid_grant", &[1, 90095]),
            "AdminApprovalRequired",
        ),
        (
            "consent_required",
            oauth_error("consent_required", &[]),
            "AdminApprovalRequired",
        ),
        (
            "authorization_declined",
            oauth_error("authorization_declined", &[]),
            "Declined",
        ),
        (
            "access_denied",
            oauth_error("access_denied", &[]),
            "Declined",
        ),
        (
            "code 65004",
            oauth_error("invalid_grant", &[65004]),
            "Declined",
        ),
        (
            "expired_token",
            oauth_error("expired_token", &[70020]),
            "Expired",
        ),
        (
            "invalid_client",
            oauth_error("invalid_client", &[7000218]),
            "Failed",
        ),
        (
            "success without Mail.ReadWrite",
            lacking(json!("Mail.Read Calendars.Read")),
            "Failed",
        ),
        ("success with no scope", lacking(Value::Null), "Failed"),
    ];

    for (what, response, expected) in cases {
        let fx = Fx::signed_in().await;
        fx.device_code(900).await;
        fx.token(response).await;

        let end = fx.sign_in().await;

        assert_eq!(end_name(&end), expected, "{what}");
        assert_no_secrets(&format!("{end:?}"), what);
        fx.assert_read_sign_in_untouched(what).await;
    }
}

#[tokio::test]
async fn an_unanswered_code_expires_at_its_deadline() {
    let fx = Fx::signed_in().await;
    fx.device_code(1).await;
    fx.token(oauth_error("authorization_pending", &[])).await;

    let end = fx.sign_in().await;

    assert_eq!(end_name(&end), "Expired");
    fx.assert_read_sign_in_untouched("deadline").await;
}

#[tokio::test]
async fn polling_happens_only_while_the_caller_waits() {
    let fx = Fx::signed_in().await;
    fx.device_code(900).await;
    fx.token(oauth_error("authorization_pending", &[])).await;

    let flow = fx.client.begin_write_sign_in().await.unwrap();
    assert!(
        fx.client.pending_prompt().await.is_none(),
        "a write code must not show up as the read sign-in prompt"
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fx.posts(TOKEN).await.len(), 0, "polled before wait()");

    // Cancelling the wait drops the future.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), flow.wait())
            .await
            .is_err()
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    let after_cancel = fx.posts(TOKEN).await.len();
    assert!(after_cancel > 0);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fx.posts(TOKEN).await.len(), after_cancel);
    fx.assert_read_sign_in_untouched("cancel").await;
}

#[tokio::test]
async fn a_refused_device_code_request_is_an_error_and_leaves_reading_alone() {
    let fx = Fx::signed_in().await;
    Mock::given(method("POST"))
        .and(path(DEVICE))
        .respond_with(oauth_error("invalid_client", &[700016]))
        .mount(&fx.server)
        .await;

    assert!(fx.client.begin_write_sign_in().await.is_err());
    fx.assert_read_sign_in_untouched("refused device code")
        .await;
}

#[tokio::test]
async fn signing_in_for_write_never_creates_the_read_token_cache() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let cache = dir.path().join("graph-token.json");
    let client = client(&server.uri(), &server.uri(), cache.clone()).await;
    mount_device_code(&server, 900).await;
    Mock::given(method("POST"))
        .and(path(TOKEN))
        .respond_with(write_success())
        .mount(&server)
        .await;

    let end = client.begin_write_sign_in().await.unwrap().wait().await;
    let WriteSignInEnd::Granted(grant) = end else {
        panic!("expected Granted, got {end:?}");
    };
    client.refresh_write_grant(&grant).await.unwrap();

    assert!(!cache.exists());
    assert!(client.pending_prompt().await.is_none());
}

// ── Refresh ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn refresh_sends_write_scopes_and_returns_the_new_tokens() {
    let fx = Fx::signed_in().await;
    fx.token(success(json!({
        "access_token": "new-write-access",
        "refresh_token": "new-write-refresh",
        "expires_in": 3600,
        "scope": "Mail.ReadWrite Mail.Read",
    })))
    .await;

    let new = fx
        .client
        .refresh_write_grant(&grant(-10, "Mail.ReadWrite", Some(WRITE_RT)))
        .await
        .unwrap();

    let json = stored(&new);
    assert_eq!(json["access_token"], "new-write-access");
    assert_eq!(json["refresh_token"], "new-write-refresh");
    assert_eq!(json["scope"], "Mail.ReadWrite Mail.Read");
    assert!(new.write_token().is_some());

    let sent = fx.posts(TOKEN).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(field(&sent[0], "client_id"), CLIENT_ID);
    assert_eq!(field(&sent[0], "grant_type"), "refresh_token");
    assert_eq!(field(&sent[0], "refresh_token"), WRITE_RT);
    assert_eq!(field(&sent[0], "scope"), WRITE_SCOPES);
    fx.assert_read_sign_in_untouched("write refresh").await;
}

#[tokio::test]
async fn refresh_keeps_the_old_refresh_token_and_scope_when_the_answer_omits_them() {
    let fx = Fx::signed_in().await;
    fx.token(success(
        json!({"access_token": "new-write-access", "expires_in": 3600}),
    ))
    .await;

    let new = fx
        .client
        .refresh_write_grant(&grant(-10, "Mail.ReadWrite Mail.Read", Some(WRITE_RT)))
        .await
        .unwrap();

    let json = stored(&new);
    assert_eq!(json["access_token"], "new-write-access");
    assert_eq!(json["refresh_token"], WRITE_RT);
    assert_eq!(json["scope"], "Mail.ReadWrite Mail.Read");
}

#[tokio::test]
async fn refresh_tells_a_refusal_apart_from_an_unreachable_microsoft() {
    use WriteRefreshError::{Rejected, Unavailable};
    let cases: Vec<(&str, ResponseTemplate, WriteRefreshError)> = vec![
        (
            "invalid_grant",
            oauth_error("invalid_grant", &[70008]),
            Rejected,
        ),
        (
            "interaction_required",
            oauth_error("interaction_required", &[50076]),
            Rejected,
        ),
        (
            "503",
            ResponseTemplate::new(503).set_body_json(json!({"error": "temporarily_unavailable"})),
            Unavailable,
        ),
        ("500 with no body", ResponseTemplate::new(500), Unavailable),
        (
            "429",
            ResponseTemplate::new(429).set_body_json(json!({"error": "throttled"})),
            Unavailable,
        ),
        (
            "unreadable body",
            ResponseTemplate::new(200).set_body_string("<html>captive portal</html>"),
            Unavailable,
        ),
    ];

    for (what, response, expected) in cases {
        let fx = Fx::signed_in().await;
        fx.token(response).await;

        let err = fx
            .client
            .refresh_write_grant(&grant(-10, "Mail.ReadWrite", Some(WRITE_RT)))
            .await
            .expect_err(what);

        assert_eq!(err, expected, "{what}");
        let printed = format!("{err} {err:?}");
        assert_no_secrets(&printed, what);
        assert!(!printed.contains(DESCRIPTION), "{what}: {printed}");
        fx.assert_read_sign_in_untouched(what).await;
    }
}

#[tokio::test]
async fn refresh_is_unavailable_when_the_network_fails_or_times_out() {
    let fx = Fx::signed_in().await;
    fx.token(write_success().set_delay(Duration::from_secs(10)))
        .await;
    let old = grant(-10, "Mail.ReadWrite", Some(WRITE_RT));

    for (what, login_base) in [
        ("connection refused", "http://127.0.0.1:1".to_owned()),
        ("timeout", fx.server.uri()),
    ] {
        let client = client_with_timeout(
            &login_base,
            &fx.server.uri(),
            fx.dir.path().join("graph-token.json"),
            Duration::from_millis(300),
        )
        .await;
        let err = client.refresh_write_grant(&old).await.expect_err(what);
        assert_eq!(err, WriteRefreshError::Unavailable, "{what}");
    }
    fx.assert_read_sign_in_untouched("network failures").await;
}

#[tokio::test]
async fn refresh_without_a_refresh_token_is_rejected_without_asking() {
    let fx = Fx::signed_in().await;

    let err: Box<dyn std::error::Error> = Box::new(
        fx.client
            .refresh_write_grant(&grant(-10, "Mail.ReadWrite", None))
            .await
            .unwrap_err(),
    );

    assert_eq!(
        err.downcast_ref::<WriteRefreshError>(),
        Some(&WriteRefreshError::Rejected)
    );
    assert!(fx.server.received_requests().await.unwrap().is_empty());
}

// ── The read flow keeps its own scopes ───────────────────────────────────────

#[tokio::test]
async fn the_read_sign_in_still_asks_only_for_read_scopes() {
    let server = MockServer::start().await;
    let dir = TempDir::new().unwrap();
    let cache = dir.path().join("graph-token.json");
    std::fs::write(
        &cache,
        json!({"access_token": READ_AT, "refresh_token": READ_RT, "expires_at": 0}).to_string(),
    )
    .unwrap();
    mount_device_code(&server, 900).await;
    Mock::given(method("POST"))
        .and(path(TOKEN))
        .respond_with(oauth_error("invalid_grant", &[]))
        .mount(&server)
        .await;
    let client = client(&server.uri(), &server.uri(), cache).await;

    // The refresh is refused, so the read device flow starts.
    assert!(client.ensure_authed().await.unwrap().is_some());

    let requests = server.received_requests().await.unwrap();
    let scope_of = |to: &str| {
        let request = requests
            .iter()
            .find(|r| r.url.path() == to)
            .unwrap_or_else(|| panic!("no request to {to}"));
        field(&form(&request.body), "scope").to_owned()
    };
    assert_eq!(scope_of(TOKEN), READ_SCOPES, "read refresh");
    assert_eq!(scope_of(DEVICE), READ_SCOPES, "read device flow");
}

// ── Logs ─────────────────────────────────────────────────────────────────────

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

impl LogBuf {
    /// Captures this thread's events (current-thread test runtime).
    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        // Keeps a second dispatcher alive so parallel tests cannot disable
        // this one's callsites (see tests/fred_fetch_deadlines.rs).
        static KEEP_MULTI_DISPATCH: std::sync::OnceLock<tracing::Dispatch> =
            std::sync::OnceLock::new();
        KEEP_MULTI_DISPATCH
            .get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(self.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish();
        tracing::subscriber::set_default(subscriber)
    }
}

#[tokio::test]
async fn write_sign_in_and_refresh_log_no_tokens_codes_or_response_text() {
    let log = LogBuf::default();
    let _guard = log.capture();

    let answers = [
        write_success(),
        oauth_error("access_denied", &[]),
        oauth_error("invalid_client", &[]),
        ResponseTemplate::new(200).set_body_string(format!("garbage {DESCRIPTION}")),
    ];
    for answer in answers {
        let fx = Fx::signed_in().await;
        // A one-second code bounds the unreadable-answer case.
        fx.device_code(1).await;
        fx.token(answer).await;
        fx.sign_in().await;
        let _ = fx
            .client
            .refresh_write_grant(&grant(-10, "Mail.ReadWrite", Some(WRITE_RT)))
            .await;
    }

    let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    // Only our own events: the HTTP mock's tracing echoes whole requests.
    let ours: String = text
        .lines()
        .filter(|l| l.contains("nostromo::"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_no_secrets(&ours, "log");
    assert!(!ours.contains(USER_CODE), "log shows the user code: {ours}");
    assert!(
        !ours.contains(DESCRIPTION),
        "log shows response text: {ours}"
    );
}
