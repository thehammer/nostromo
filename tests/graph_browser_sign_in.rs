//! Signing in to Microsoft 365 with the browser: authorization code + PKCE with
//! a loopback redirect, for both the read sign-in and the opt-in
//! `Mail.ReadWrite` grant. Device code is only an explicit opt-in.
//!
//! Every test runs its own wiremock "Microsoft" and its own temp dir. Nothing
//! here talks to Microsoft or touches real token files. The "browser" is a plain
//! `reqwest` GET against the loopback redirect URI in the sign-in prompt,
//! exactly what Microsoft's redirect does.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use chrono::Utc;
use nostromo::config::Config;
use nostromo::data::fred_calendar_native::FredCalendarNativeSource;
use nostromo::data::fred_mailbox_native::{FredMailboxNativeSource, FredTiming};
use nostromo::data::fred_write_consent::{
    FredArchiveConsentState, FredArchiveConsentStatus as Status, FredWriteConsent,
};
use nostromo::data::graph_client::{
    DeviceFlowPrompt, GraphClient, GraphOptions, SignInMethod, WriteSignInEnd, WRITE_SCOPES,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::mpsc;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

const WAIT: Duration = Duration::from_secs(20);
const TEN_MINUTES: Duration = Duration::from_secs(600);
const READ_SCOPES: &str = "Mail.Read Calendars.Read offline_access";
const CLIENT_ID: &str = "browser-test-client";
const TOKEN: &str = "/contoso-tenant/oauth2/v2.0/token";
const DEVICE: &str = "/contoso-tenant/oauth2/v2.0/devicecode";
const AUTHORIZE: &str = "/contoso-tenant/oauth2/v2.0/authorize";
const GRANTED_SCOPE: &str = "Mail.ReadWrite Mail.Read Calendars.Read";
const CODE: &str = "auth-code-SECRET";
/// Text of Microsoft's description, which must never be passed on.
const MADE_UP: &str = "Zebra-quartz made-up description";

// ═════════════════════════════════════════════════════════════════════════════
// Harness
// ═════════════════════════════════════════════════════════════════════════════

struct Fx {
    server: MockServer,
    dir: TempDir,
}

impl Fx {
    async fn new() -> Self {
        Fx {
            server: MockServer::start().await,
            dir: TempDir::new().unwrap(),
        }
    }

    fn cache(&self) -> PathBuf {
        self.dir.path().join("graph-token.json")
    }

    fn opts(&self) -> GraphOptions {
        GraphOptions {
            login_base: self.server.uri(),
            graph_base: self.server.uri(),
            use_m365_cli: false,
            ..GraphOptions::default()
        }
    }

    async fn client_with(&self, opts: GraphOptions) -> GraphClient {
        GraphClient::with_options(
            CLIENT_ID.into(),
            "contoso-tenant".into(),
            self.cache(),
            opts,
        )
        .await
        .expect("graph client builds")
    }

    async fn client(&self) -> GraphClient {
        self.client_with(self.opts()).await
    }

    async fn client_with_ttl(&self, ttl: Duration) -> GraphClient {
        self.client_with(GraphOptions {
            loopback_ttl: ttl,
            ..self.opts()
        })
        .await
    }

    async fn token(&self, response: ResponseTemplate) {
        Mock::given(method("POST"))
            .and(path(TOKEN))
            .respond_with(response)
            .mount(&self.server)
            .await;
    }

    async fn requests_to(&self, wanted: &str) -> Vec<Request> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.url.path() == wanted)
            .collect()
    }

    async fn token_posts(&self) -> Vec<HashMap<String, String>> {
        self.requests_to(TOKEN)
            .await
            .iter()
            .map(|r| url::form_urlencoded::parse(&r.body).into_owned().collect())
            .collect()
    }
}

/// A sign-in link, taken apart.
struct Link {
    prompt: DeviceFlowPrompt,
    url: url::Url,
    query: HashMap<String, String>,
}

impl Link {
    fn new(prompt: &DeviceFlowPrompt) -> Self {
        let url = url::Url::parse(&prompt.verification_uri)
            .unwrap_or_else(|e| panic!("not a URL ({e}): {}", prompt.verification_uri));
        let query = url.query_pairs().into_owned().collect();
        Link {
            prompt: prompt.clone(),
            url,
            query,
        }
    }

    fn state(&self) -> &str {
        &self.query["state"]
    }

    fn redirect_uri(&self) -> &str {
        &self.query["redirect_uri"]
    }

    fn port(&self) -> u16 {
        url::Url::parse(self.redirect_uri())
            .unwrap()
            .port()
            .expect("the redirect URI names a port")
    }

    /// The URL Microsoft would send the browser to.
    fn callback(&self, params: &[(&str, &str)]) -> String {
        let mut url = url::Url::parse(self.redirect_uri()).unwrap();
        url.query_pairs_mut().extend_pairs(params);
        url.to_string()
    }

    fn success_url(&self) -> String {
        self.callback(&[("code", CODE), ("state", self.state())])
    }

    fn error_url(&self, error: &str, aadsts: Option<u32>) -> String {
        let description = match aadsts {
            Some(n) => format!("AADSTS{n}: {MADE_UP}"),
            None => MADE_UP.to_owned(),
        };
        self.callback(&[
            ("error", error),
            ("error_description", &description),
            ("state", self.state()),
        ])
    }
}

/// What the browser tab gets back: status and text.
async fn browse(url: &str) -> (u16, String) {
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(WAIT)
        .build()
        .unwrap()
        .get(url)
        .send()
        .await
        .unwrap_or_else(|e| panic!("the loopback listener did not answer: {e}"));
    let status = response.status().as_u16();
    let body = response.text().await.unwrap();
    (status, body)
}

fn unescape(html: &str) -> String {
    html.replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&apos;", "'")
        .replace("&#47;", "/")
        .replace("&#x2F;", "/")
        .replace("&amp;", "&")
}

async fn assert_closed(port: u16, why: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    for host in ["127.0.0.1", "::1"] {
        while tokio::net::TcpStream::connect((host, port)).await.is_ok() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "{why}: {host}:{port} still accepts connections"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn answer(scope: &str, expires_in: u64) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "access_token": "browser-access-SECRET",
        "refresh_token": "browser-refresh-SECRET",
        "expires_in": expires_in,
        "scope": scope,
    }))
}

fn granted() -> ResponseTemplate {
    answer(GRANTED_SCOPE, 3600)
}

fn refusal(error: &str, codes: &[u32]) -> ResponseTemplate {
    let prefix = codes
        .last()
        .map(|c| format!("AADSTS{c}: "))
        .unwrap_or_default();
    ResponseTemplate::new(400).set_body_json(json!({
        "error": error,
        "error_codes": codes,
        "error_description": format!("{prefix}{MADE_UP}"),
    }))
}

async fn read_prompt(client: &GraphClient) -> Link {
    let prompt = client
        .ensure_authed()
        .await
        .expect("ensure_authed does not fail")
        .expect("signed out: a prompt is offered");
    Link::new(&prompt)
}

/// The prompt of the flow started after the one with `old_state` ended.
async fn next_read_prompt(client: &GraphClient, old_state: &str) -> Link {
    tokio::time::timeout(WAIT, async {
        loop {
            // An error here means the next flow is still starting.
            if let Ok(Some(prompt)) = client.ensure_authed().await {
                let link = Link::new(&prompt);
                if link.state() != old_state {
                    return link;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("no new sign-in was offered after the old one ended")
}

/// Run a write sign-in, letting `browser` act while the client waits.
async fn write_flow<F, Fut>(client: &GraphClient, browser: F) -> (WriteSignInEnd, String)
where
    F: FnOnce(Link) -> Fut,
    Fut: std::future::Future<Output = String>,
{
    let flow = client.begin_write_sign_in().await.expect("sign-in starts");
    let link = Link::new(flow.prompt());
    tokio::time::timeout(WAIT, async { tokio::join!(flow.wait(), browser(link)) })
        .await
        .expect("write sign-in never ended")
}

// ═════════════════════════════════════════════════════════════════════════════
// The default and the config switch
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn the_browser_is_the_default_sign_in_and_the_link_lasts_ten_minutes() {
    assert_eq!(SignInMethod::default(), SignInMethod::Browser);
    let opts = GraphOptions::default();
    assert_eq!(opts.sign_in_method, SignInMethod::Browser);
    assert_eq!(opts.loopback_ttl, TEN_MINUTES);
}

#[test]
fn device_code_is_used_only_when_the_config_asks_for_it() {
    for (text, asked, expected) in [
        ("", false, SignInMethod::Browser),
        ("graph_device_code = false", false, SignInMethod::Browser),
        ("graph_device_code = true", true, SignInMethod::DeviceCode),
    ] {
        let config: Config = toml::from_str(text).expect("config parses");
        assert_eq!(config.graph_device_code, asked, "{text:?}");
        assert_eq!(config.graph_sign_in_method(), expected, "{text:?}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// The sign-in link
// ═════════════════════════════════════════════════════════════════════════════

fn assert_browser_link(fx: &Fx, link: &Link, scope: &str) {
    let prompt = &link.prompt;
    assert_eq!(prompt.kind, "browser");
    assert_eq!(prompt.provider.as_deref(), Some("microsoft"));
    assert_eq!(prompt.user_code, "");
    assert_eq!(prompt.notice, None);
    let lifetime = (prompt.expires_at - Utc::now()).num_seconds();
    assert!((570..=600).contains(&lifetime), "lifetime {lifetime}");

    assert!(
        prompt
            .verification_uri
            .starts_with(&format!("{}{AUTHORIZE}?", fx.server.uri())),
        "{}",
        prompt.verification_uri
    );
    assert_eq!(link.url.path(), AUTHORIZE);
    assert_eq!(link.query["client_id"], CLIENT_ID);
    assert_eq!(link.query["response_type"], "code");
    assert_eq!(link.query["response_mode"], "query");
    assert_eq!(link.query["scope"], scope);
    assert_eq!(link.query["code_challenge_method"], "S256");
    assert_eq!(link.query["prompt"], "select_account");
    assert!(!link.query["code_challenge"].is_empty());
    assert!(!link.state().is_empty());
    assert_eq!(
        link.redirect_uri(),
        format!("http://localhost:{}", link.port()),
        "localhost with a port and no path"
    );
    assert!(!link.query.contains_key("client_secret"));
}

#[tokio::test]
async fn the_read_sign_in_offers_a_browser_link_for_read_scopes_only() {
    let fx = Fx::new().await;
    let client = fx.client().await;

    let link = read_prompt(&client).await;

    assert_browser_link(&fx, &link, READ_SCOPES);
    assert!(fx.requests_to(DEVICE).await.is_empty());
}

#[tokio::test]
async fn the_write_sign_in_offers_a_browser_link_and_the_callback_grants() {
    let fx = Fx::new().await;
    fx.token(granted()).await;
    let client = fx.client().await;

    let flow = client.begin_write_sign_in().await.unwrap();
    let link = Link::new(flow.prompt());
    assert_browser_link(&fx, &link, WRITE_SCOPES);
    assert!(
        client.pending_prompt().await.is_none(),
        "a write link must not show up as the read sign-in prompt"
    );
    let url = link.success_url();
    let (end, (status, _)) =
        tokio::time::timeout(WAIT, async { tokio::join!(flow.wait(), browse(&url)) })
            .await
            .expect("write sign-in never ended");

    assert_eq!(status, 200);
    let WriteSignInEnd::Granted(grant) = end else {
        panic!("expected Granted, got {end:?}");
    };
    assert!(grant.write_token().is_some());
    assert!(fx.requests_to(DEVICE).await.is_empty());
    assert!(!fx.cache().exists(), "a write grant is not the read token");
}

#[tokio::test]
async fn the_code_is_exchanged_once_with_the_pkce_verifier_and_no_secret() {
    for write in [false, true] {
        let fx = Fx::new().await;
        fx.token(granted()).await;
        let client = fx.client().await;
        let scope = if write { WRITE_SCOPES } else { READ_SCOPES };

        let (redirect_uri, challenge) = if write {
            let mut seen = None;
            write_flow(&client, |link| {
                seen = Some((
                    link.redirect_uri().to_owned(),
                    link.query["code_challenge"].clone(),
                ));
                async move { browse(&link.success_url()).await.1 }
            })
            .await;
            seen.unwrap()
        } else {
            let link = read_prompt(&client).await;
            assert_eq!(browse(&link.success_url()).await.0, 200);
            (
                link.redirect_uri().to_owned(),
                link.query["code_challenge"].clone(),
            )
        };

        let posts = fx.token_posts().await;
        assert_eq!(posts.len(), 1, "write={write}");
        let form = &posts[0];
        assert_eq!(form["grant_type"], "authorization_code");
        assert_eq!(form["client_id"], CLIENT_ID);
        assert_eq!(form["code"], CODE);
        assert_eq!(form["redirect_uri"], redirect_uri);
        assert_eq!(form["scope"], scope);
        assert!(!form.contains_key("client_secret"));
        assert_eq!(
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(Sha256::digest(form["code_verifier"].as_bytes())),
            challenge,
            "the verifier matches the challenge in the link"
        );
    }
}

#[tokio::test]
async fn a_completed_read_sign_in_is_used_and_no_further_prompt_is_offered() {
    let fx = Fx::new().await;
    fx.token(granted()).await;
    Mock::given(method("GET"))
        .and(path("/me/ping"))
        .and(wiremock::matchers::header(
            "authorization",
            "Bearer browser-access-SECRET",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
        .mount(&fx.server)
        .await;
    let client = fx.client().await;
    let link = read_prompt(&client).await;

    assert_eq!(browse(&link.success_url()).await.0, 200);

    tokio::time::timeout(WAIT, async {
        while client.pending_prompt().await.is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the prompt is cleared");
    assert!(client.ensure_authed().await.unwrap().is_none());
    let got: Value = client.get_json("/me/ping").await.unwrap();
    assert_eq!(got["ok"], true);
}

// ═════════════════════════════════════════════════════════════════════════════
// The callback listener
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn stray_requests_are_refused_and_the_right_callback_still_succeeds() {
    let fx = Fx::new().await;
    fx.token(granted()).await;
    let client = fx.client().await;

    let (end, _) = write_flow(&client, |link| async move {
        let mut wrong_path = url::Url::parse(&link.success_url()).unwrap();
        wrong_path.set_path("/favicon.ico");
        let cases = [
            ("wrong path", wrong_path.to_string(), Some(404)),
            ("missing state", link.callback(&[("code", CODE)]), Some(400)),
            (
                "wrong state",
                link.callback(&[("code", CODE), ("state", "forged")]),
                Some(400),
            ),
            (
                "error with a wrong state",
                link.callback(&[("error", "access_denied"), ("state", "forged")]),
                Some(400),
            ),
            (
                "right state but neither code nor error",
                link.callback(&[("state", link.state())]),
                None,
            ),
        ];
        for (what, url, expected) in cases {
            let status = browse(&url).await.0;
            if let Some(expected) = expected {
                assert_eq!(status, expected, "{what}");
            }
        }
        browse(&link.success_url()).await.1
    })
    .await;

    assert!(matches!(end, WriteSignInEnd::Granted(_)), "{end:?}");
    assert_eq!(fx.token_posts().await.len(), 1, "no exchange for strays");
}

#[tokio::test]
async fn the_listener_is_reachable_on_ipv4_and_ipv6_loopback() {
    let fx = Fx::new().await;
    let client = fx.client().await;
    let port = read_prompt(&client).await.port();

    assert_eq!(browse(&format!("http://127.0.0.1:{port}/x")).await.0, 404);
    if std::net::TcpListener::bind("[::1]:0").is_ok() {
        assert_eq!(browse(&format!("http://[::1]:{port}/x")).await.0, 404);
    }
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_listener_binds_loopback_addresses_only() {
    let fx = Fx::new().await;
    let client = fx.client().await;
    let port = read_prompt(&client).await.port();

    let wanted = format!(":{port:04X}");
    let mut listening = Vec::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        for line in std::fs::read_to_string(table)
            .unwrap_or_default()
            .lines()
            .skip(1)
        {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // 0A is LISTEN.
            if fields[1].ends_with(&wanted) && fields[3] == "0A" {
                listening.push(fields[1].split(':').next().unwrap().to_owned());
            }
        }
    }

    assert!(!listening.is_empty(), "nothing listens on {port}");
    for address in listening {
        assert!(
            address == "0100007F" || address == "00000000000000000000000001000000",
            "not a loopback address: {address}"
        );
    }
}

#[tokio::test]
async fn the_listener_closes_after_one_matching_callback() {
    for error in [false, true] {
        let fx = Fx::new().await;
        fx.token(granted()).await;
        let client = fx.client().await;
        let mut port = 0;

        write_flow(&client, |link| {
            port = link.port();
            let url = if error {
                link.error_url("access_denied", None)
            } else {
                link.success_url()
            };
            async move { browse(&url).await.1 }
        })
        .await;

        assert_closed(port, "after the callback").await;
    }
}

#[tokio::test]
async fn an_unanswered_read_link_stops_listening_at_its_deadline() {
    let fx = Fx::new().await;
    let client = fx.client_with_ttl(Duration::from_millis(300)).await;
    let port = read_prompt(&client).await.port();

    assert_closed(port, "after the read deadline").await;
}

#[tokio::test]
async fn an_unanswered_write_link_expires_with_advice_and_stops_listening() {
    let fx = Fx::new().await;
    let client = fx.client_with_ttl(Duration::from_millis(300)).await;
    let flow = client.begin_write_sign_in().await.unwrap();
    let port = Link::new(flow.prompt()).port();

    let end = tokio::time::timeout(WAIT, flow.wait())
        .await
        .expect("the deadline passed");

    let WriteSignInEnd::Expired(Some(text)) = end else {
        panic!("expected Expired with a text, got {end:?}");
    };
    assert_expiry_text(&text);
    assert_closed(port, "after the write deadline").await;
    assert!(fx.token_posts().await.is_empty());
}

fn assert_expiry_text(text: &str) {
    assert!(text.to_lowercase().contains("expired"), "{text}");
    assert!(text.contains("AADSTS50011"), "{text}");
    assert!(text.contains("http://localhost"), "{text}");
}

#[tokio::test]
async fn a_dropped_or_aborted_write_sign_in_stops_listening() {
    let fx = Fx::new().await;
    let client = fx.client().await;

    let dropped = client.begin_write_sign_in().await.unwrap();
    let port = Link::new(dropped.prompt()).port();
    drop(dropped);
    assert_closed(port, "dropped handle").await;

    let flow = client.begin_write_sign_in().await.unwrap();
    let port = Link::new(flow.prompt()).port();
    let waiting = tokio::spawn(flow.wait());
    tokio::time::sleep(Duration::from_millis(100)).await;
    waiting.abort();
    assert_closed(port, "aborted wait").await;
}

// ═════════════════════════════════════════════════════════════════════════════
// Why it failed
// ═════════════════════════════════════════════════════════════════════════════

enum Expect {
    Admin,
    Declined,
    /// `Failed` whose text contains all of these.
    Says(&'static [&'static str]),
}

struct Row {
    what: &'static str,
    /// `error` and AADSTS number on the callback.
    callback: (&'static str, Option<u32>),
    /// `error` and `error_codes` from the token endpoint.
    token: (&'static str, &'static [u32]),
    expect: Expect,
}

fn row(
    what: &'static str,
    callback: (&'static str, Option<u32>),
    token: (&'static str, &'static [u32]),
    expect: Expect,
) -> Row {
    Row {
        what,
        callback,
        token,
        expect,
    }
}

fn rows() -> Vec<Row> {
    use Expect::{Admin, Declined, Says};
    vec![
        row(
            "90094",
            ("access_denied", Some(90094)),
            ("invalid_grant", &[90094]),
            Admin,
        ),
        row(
            "90095",
            ("access_denied", Some(90095)),
            ("access_denied", &[1, 90095]),
            Admin,
        ),
        row(
            "consent_required",
            ("consent_required", None),
            ("consent_required", &[]),
            Admin,
        ),
        row(
            "65004",
            ("server_error", Some(65004)),
            ("invalid_grant", &[65004]),
            Declined,
        ),
        row(
            "access_denied alone",
            ("access_denied", None),
            ("access_denied", &[]),
            Declined,
        ),
        row(
            "redirect URI not registered",
            ("invalid_request", Some(50011)),
            ("invalid_client", &[50011]),
            Says(&[
                "AADSTS50011",
                "http://localhost",
                "Mobile and desktop applications",
            ]),
        ),
        row(
            "blocked by sign-in policy",
            ("access_denied", Some(53003)),
            ("invalid_grant", &[53003]),
            Says(&["AADSTS53003", "sign-in policy", "admin"]),
        ),
        row(
            "another numbered error",
            ("server_error", Some(700016)),
            ("invalid_client", &[700016]),
            Says(&["Microsoft refused the sign-in (AADSTS700016)"]),
        ),
        row(
            "an error without a number",
            ("server_error", None),
            ("invalid_request", &[]),
            Says(&["Microsoft refused the sign-in"]),
        ),
    ]
}

fn assert_end(end: &WriteSignInEnd, expect: &Expect, page: &str, what: &str) {
    assert!(!page.contains(MADE_UP), "{what}: reply page: {page}");
    assert!(!format!("{end:?}").contains(MADE_UP), "{what}: {end:?}");
    match (expect, end) {
        (Expect::Admin, WriteSignInEnd::AdminApprovalRequired) => {}
        (Expect::Declined, WriteSignInEnd::Declined) => {}
        (Expect::Says(needles), WriteSignInEnd::Failed(Some(text))) => {
            for needle in *needles {
                assert!(text.contains(needle), "{what}: no {needle:?} in {text:?}");
            }
            if !needles.iter().any(|n| n.contains("AADSTS")) {
                assert!(!text.contains("AADSTS"), "{what}: {text}");
            }
            assert!(
                unescape(page).contains(text.as_str()),
                "{what}: the browser tab shows the app's text {text:?}: {page}"
            );
        }
        _ => panic!("{what}: wrong outcome {end:?}"),
    }
}

#[tokio::test]
async fn an_error_on_the_callback_is_classified_without_passing_on_microsofts_text() {
    for row in rows() {
        let fx = Fx::new().await;
        let client = fx.client().await;
        let (error, code) = row.callback;

        let (end, page) = write_flow(&client, |link| async move {
            browse(&link.error_url(error, code)).await.1
        })
        .await;

        assert_end(&end, &row.expect, &page, row.what);
        assert!(fx.token_posts().await.is_empty(), "{}", row.what);
        assert!(fx.requests_to(DEVICE).await.is_empty(), "{}", row.what);
    }
}

#[tokio::test]
async fn a_refused_code_exchange_is_classified_the_same_way_and_tried_once() {
    for row in rows() {
        let fx = Fx::new().await;
        let (error, codes) = row.token;
        fx.token(refusal(error, codes)).await;
        let client = fx.client().await;

        let (end, page) = write_flow(&client, |link| async move {
            browse(&link.success_url()).await.1
        })
        .await;

        assert_end(&end, &row.expect, &page, row.what);
        assert_eq!(fx.token_posts().await.len(), 1, "{}", row.what);
        assert!(fx.requests_to(DEVICE).await.is_empty(), "{}", row.what);
    }
}

#[tokio::test]
async fn an_unreachable_token_endpoint_asks_to_try_again_and_is_not_retried() {
    for (what, response) in [
        ("503", ResponseTemplate::new(503)),
        ("no answer", granted().set_delay(Duration::from_secs(10))),
    ] {
        let fx = Fx::new().await;
        fx.token(response).await;
        let client = fx
            .client_with(GraphOptions {
                request_timeout: Duration::from_millis(500),
                ..fx.opts()
            })
            .await;

        let (end, page) = write_flow(&client, |link| async move {
            browse(&link.success_url()).await.1
        })
        .await;

        let expect = Expect::Says(&["Could not reach Microsoft", "try again"]);
        assert_end(&end, &expect, &page, what);
        assert_eq!(fx.token_posts().await.len(), 1, "{what}");
    }
}

#[tokio::test]
async fn a_write_token_without_mail_read_write_is_not_a_grant() {
    let fx = Fx::new().await;
    fx.token(answer("Mail.Read Calendars.Read", 3600)).await;
    let client = fx.client().await;

    let (end, page) = write_flow(&client, |link| async move {
        browse(&link.success_url()).await.1
    })
    .await;

    assert_end(&end, &Expect::Says(&["not included"]), &page, "no scope");
}

#[tokio::test]
async fn the_next_read_prompt_says_why_the_last_sign_in_failed() {
    let fx = Fx::new().await;
    let client = fx.client().await;
    let mut link = read_prompt(&client).await;
    let mut notices = Vec::new();

    for (error, code) in [
        ("access_denied", None),
        ("access_denied", Some(90094)),
        ("invalid_request", Some(50011)),
    ] {
        let page = browse(&link.error_url(error, code)).await.1;
        link = next_read_prompt(&client, link.state()).await;
        let notice = link.prompt.notice.clone().expect("a reason");
        assert!(!notice.trim().is_empty(), "{error} {code:?}");
        assert!(!notice.contains(MADE_UP), "{notice}");
        assert!(!page.contains(MADE_UP), "{page}");
        notices.push(notice);
    }

    assert_ne!(notices[0], notices[1], "declined and admin approval differ");
    assert!(notices[2].contains("AADSTS50011"), "{}", notices[2]);
    assert!(fx.requests_to(DEVICE).await.is_empty());
}

#[tokio::test]
async fn an_expired_read_link_is_explained_on_the_next_prompt() {
    let fx = Fx::new().await;
    let client = fx.client_with_ttl(Duration::from_millis(300)).await;
    let first = read_prompt(&client).await;

    let next = next_read_prompt(&client, first.state()).await;

    assert_expiry_text(next.prompt.notice.as_deref().expect("a reason"));
}

#[tokio::test]
async fn a_later_successful_sign_in_clears_the_reason() {
    let fx = Fx::new().await;
    // The sign-in succeeds with a token that is already stale, and the refresh
    // is then refused, so a further prompt is needed.
    Mock::given(method("POST"))
        .and(path(TOKEN))
        .respond_with(|request: &Request| {
            if String::from_utf8_lossy(&request.body).contains("grant_type=refresh_token") {
                refusal("invalid_grant", &[])
            } else {
                answer(GRANTED_SCOPE, 0)
            }
        })
        .mount(&fx.server)
        .await;
    let client = fx.client().await;

    let first = read_prompt(&client).await;
    browse(&first.error_url("access_denied", None)).await;
    let second = next_read_prompt(&client, first.state()).await;
    assert!(second.prompt.notice.is_some());

    assert_eq!(browse(&second.success_url()).await.0, 200);
    let third = next_read_prompt(&client, second.state()).await;

    assert_eq!(third.prompt.notice, None);
}

#[tokio::test]
async fn the_mail_and_calendar_say_why_and_where_to_sign_in() {
    let fx = Fx::new().await;
    let client = fx.client().await;
    let config = Config {
        graph_client_id: Some(CLIENT_ID.into()),
        graph_token_cache: Some(fx.cache()),
        fred_state: Some(fx.dir.path().join("fred")),
        ..Default::default()
    };
    std::fs::create_dir_all(fx.dir.path().join("fred")).unwrap();

    // A source whose trigger channel closes reads nonstop, so keep them open.
    let mut triggers = Vec::new();
    for after_failure in [false, true] {
        if after_failure {
            let first = read_prompt(&client).await;
            browse(&first.error_url("invalid_request", Some(50011))).await;
            next_read_prompt(&client, first.state()).await;
        }
        let (mail_trigger, mail_dirty) = mpsc::unbounded_channel();
        let (calendar_trigger, calendar_dirty) = mpsc::unbounded_channel();
        triggers.push((mail_trigger, calendar_trigger));
        let mut mail = FredMailboxNativeSource::spawn_with_dirty(
            client.clone(),
            config.clone(),
            FredTiming::default(),
            mail_dirty,
        );
        let mut calendar = FredCalendarNativeSource::spawn_with_dirty(
            client.clone(),
            config.clone(),
            FredTiming::default(),
            calendar_dirty,
        );
        let mail = tokio::time::timeout(WAIT, mail.wait_for(Option::is_some))
            .await
            .expect("a mail snapshot")
            .unwrap()
            .clone()
            .unwrap();
        let calendar = tokio::time::timeout(WAIT, calendar.wait_for(Option::is_some))
            .await
            .expect("a calendar snapshot")
            .unwrap()
            .clone()
            .unwrap();

        for error in [mail.error, calendar.error] {
            let error = error.expect("a reason to show");
            if after_failure {
                assert!(error.contains("AADSTS50011"), "{error}");
            } else {
                assert!(
                    error.contains("from Nostromo on the Mac that runs it"),
                    "{error}"
                );
            }
        }
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// The archive consent service
// ═════════════════════════════════════════════════════════════════════════════

async fn consent_service(fx: &Fx, client: GraphClient) -> Arc<FredWriteConsent> {
    Arc::new(FredWriteConsent::with_client(
        client,
        fx.dir.path().join("graph-write-token.json"),
    ))
}

async fn settled(service: &FredWriteConsent) -> FredArchiveConsentState {
    let mut rx = service.subscribe();
    let state = tokio::time::timeout(WAIT, rx.wait_for(|s| s.prompt.is_none()))
        .await
        .expect("sign-in never ended")
        .expect("state channel open")
        .clone();
    state
}

fn waiting_link(service: &FredWriteConsent) -> Link {
    let prompt = service.subscribe().borrow().prompt.clone();
    Link::new(&prompt.expect("the sign-in link is published"))
}

#[tokio::test]
async fn the_consent_state_reports_how_the_browser_sign_in_ended() {
    type Case = (&'static str, Option<u32>, Status, Option<&'static str>);
    let cases: [Case; 3] = [
        ("access_denied", None, Status::Declined, None),
        (
            "access_denied",
            Some(90094),
            Status::AdminApprovalRequired,
            None,
        ),
        (
            "invalid_request",
            Some(50011),
            Status::NeedsConsent,
            Some("AADSTS50011"),
        ),
    ];
    for (error, code, status, message) in cases {
        let fx = Fx::new().await;
        let service = consent_service(&fx, fx.client().await).await;
        service.enable().await;

        browse(&waiting_link(&service).error_url(error, code)).await;
        let state = settled(&service).await;

        assert_eq!(state.status, status, "{error} {code:?}");
        match message {
            Some(needle) => {
                let text = state.message.expect("a message");
                assert!(text.contains(needle), "{text}");
                assert!(!text.contains(MADE_UP), "{text}");
            }
            None => assert_eq!(state.message, None, "{error} {code:?}"),
        }
    }
}

#[tokio::test]
async fn the_consent_state_carries_the_expiry_advice() {
    let fx = Fx::new().await;
    let client = fx.client_with_ttl(Duration::from_millis(300)).await;
    let service = consent_service(&fx, client).await;

    service.enable().await;
    let state = settled(&service).await;

    assert_eq!(state.status, Status::NeedsConsent);
    assert_expiry_text(&state.message.expect("a message"));
}

#[tokio::test]
async fn a_grant_without_the_permission_is_not_saved() {
    let fx = Fx::new().await;
    fx.token(answer("Mail.Read Calendars.Read", 3600)).await;
    let service = consent_service(&fx, fx.client().await).await;
    service.enable().await;

    browse(&waiting_link(&service).success_url()).await;
    let state = settled(&service).await;

    assert_eq!(state.status, Status::NeedsConsent);
    let text = state.message.expect("a message");
    assert!(text.contains("not included"), "{text}");
    assert!(!fx.dir.path().join("graph-write-token.json").exists());
}

#[tokio::test]
async fn turning_archive_off_closes_the_sign_in_listener() {
    let fx = Fx::new().await;
    let service = consent_service(&fx, fx.client().await).await;
    service.enable().await;
    let port = waiting_link(&service).port();

    service.turn_off();

    assert_closed(port, "after turn off").await;
}

// ═════════════════════════════════════════════════════════════════════════════
// Sharing one flow
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn every_caller_sharing_a_client_gets_the_same_link() {
    let fx = Fx::new().await;
    let client = fx.client().await;

    let first = read_prompt(&client).await;
    let clone = read_prompt(&client.clone()).await;
    let other_source = read_prompt(&client.with_own_progress()).await;

    assert_eq!(clone.prompt.verification_uri, first.prompt.verification_uri);
    assert_eq!(
        other_source.prompt.verification_uri,
        first.prompt.verification_uri
    );
}

#[tokio::test]
async fn a_cancelled_start_does_not_block_the_next_sign_in() {
    let fx = Fx::new().await;
    let client = fx.client().await;
    let _ = tokio::time::timeout(Duration::ZERO, client.ensure_authed()).await;

    let link = next_read_prompt(&client, "").await;

    let port = link.port();
    assert_eq!(browse(&format!("http://127.0.0.1:{port}/x")).await.0, 404);
}

// ═════════════════════════════════════════════════════════════════════════════
// Tokens saved before the browser flow
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_saved_read_token_keeps_working_and_is_refreshed_without_a_prompt() {
    for (what, expires_in, bearer) in [
        ("valid", 3600, "old-access"),
        ("expired", -3600, "browser-access-SECRET"),
    ] {
        let fx = Fx::new().await;
        let expires_at = Utc::now().timestamp() + expires_in;
        std::fs::write(
            fx.cache(),
            format!(
                r#"{{"access_token":"old-access","refresh_token":"old-refresh","expires_at":{expires_at}}}"#
            ),
        )
        .unwrap();
        fx.token(granted()).await;
        Mock::given(method("GET"))
            .and(path("/me/ping"))
            .and(wiremock::matchers::header(
                "authorization",
                format!("Bearer {bearer}").as_str(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok": true})))
            .mount(&fx.server)
            .await;
        let client = fx.client().await;

        assert!(client.ensure_authed().await.unwrap().is_none(), "{what}");
        let got: Value = client.get_json("/me/ping").await.expect(what);

        assert_eq!(got["ok"], true, "{what}");
        assert!(client.pending_prompt().await.is_none(), "{what}");
    }
}

#[tokio::test]
async fn a_saved_write_grant_keeps_working_and_is_refreshed_without_a_prompt() {
    for (what, expires_in) in [("valid", 3600), ("expired", -3600)] {
        let fx = Fx::new().await;
        let expires_at = Utc::now().timestamp() + expires_in;
        std::fs::write(
            fx.dir.path().join("graph-write-token.json"),
            format!(
                r#"{{"access_token":"old-access","refresh_token":"old-refresh","expires_at":{expires_at},"scope":"{GRANTED_SCOPE}"}}"#
            ),
        )
        .unwrap();
        fx.token(granted()).await;
        let service = consent_service(&fx, fx.client().await).await;

        assert_eq!(
            service.subscribe().borrow().status,
            Status::Granted,
            "{what}"
        );
        assert!(service.write_token().await.is_ok(), "{what}");

        assert!(service.subscribe().borrow().prompt.is_none(), "{what}");
        let refreshes = usize::from(expires_in < 0);
        assert_eq!(fx.token_posts().await.len(), refreshes, "{what}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// A refresh that gets no answer is not a sign-out
// ═════════════════════════════════════════════════════════════════════════════

fn save_read_token(fx: &Fx, expires_in: i64) {
    let token = json!({
        "access_token": "saved-access",
        "refresh_token": "saved-refresh",
        "expires_at": Utc::now().timestamp() + expires_in,
    });
    std::fs::write(fx.cache(), token.to_string()).unwrap();
}

#[tokio::test]
async fn an_unanswered_refresh_is_an_error_to_retry_and_not_a_sign_in_prompt() {
    for response in [
        ResponseTemplate::new(503),
        ResponseTemplate::new(429),
        ResponseTemplate::new(200).set_body_string("<html>captive portal</html>"),
    ] {
        let fx = Fx::new().await;
        save_read_token(&fx, -3600);
        fx.token(response).await;
        let client = fx.client().await;

        assert!(client.ensure_authed().await.is_err());
        assert!(client.pending_prompt().await.is_none());
    }
}

#[tokio::test]
async fn a_rejected_refresh_still_offers_the_browser_sign_in() {
    let fx = Fx::new().await;
    save_read_token(&fx, -3600);
    fx.token(refusal("invalid_grant", &[])).await;
    let client = fx.client().await;

    let prompt = client.ensure_authed().await.unwrap().expect("a prompt");
    assert_eq!(prompt.kind, "browser");
}

#[tokio::test]
async fn an_unanswered_refresh_after_a_401_keeps_the_token_for_the_next_try() {
    let fx = Fx::new().await;
    save_read_token(&fx, 3600);
    Mock::given(method("GET"))
        .and(path("/me/ping"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&fx.server)
        .await;
    fx.token(ResponseTemplate::new(503)).await;
    let client = fx.client().await;

    assert!(client.get_json::<Value>("/me/ping").await.is_err());
    assert!(client.ensure_authed().await.unwrap().is_none());
    assert!(client.pending_prompt().await.is_none());
}
