//! Who may turn archive permission on or off over the daemon's sockets (AC39).
//!
//! The rig is the real daemon front end (`tests/support/ws_rig.rs`); the write
//! consent service is the real one, talking to a fake Microsoft login server on
//! loopback with its grant file in a temp dir. No real account, no
//! `~/.nostromo`. What a client is told is read off the wire; what happened is
//! read from the service's `subscribe()` and from what the login server saw.

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::Utc;
use nostromo::data::fred_write_consent::{
    fred_write_consent_service, install_fred_write_consent, FredArchiveConsentAction as Action,
    FredArchiveConsentState, FredArchiveConsentStatus as Status, FredWriteConsent,
};
use nostromo::data::graph_client::{GraphClient, GraphOptions, SignInMethod};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::{Mutex, MutexGuard};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[path = "support/ws_rig.rs"]
mod ws_rig;

use ws_rig::{Conn, Rig};

const DEVICE: &str = "/contoso-tenant/oauth2/v2.0/devicecode";
const TOKEN: &str = "/contoso-tenant/oauth2/v2.0/token";
const WRITE_SCOPE: &str = "Mail.ReadWrite Mail.Read Calendars.Read";

// ── harness ──────────────────────────────────────────────────────────────────

/// The service slot is process-wide: one test at a time. Also keeps anything the
/// daemon might log to disk out of the real home directory.
async fn exclusive() -> MutexGuard<'static, ()> {
    static SLOT: Mutex<()> = Mutex::const_new(());
    static HOME: OnceLock<TempDir> = OnceLock::new();
    let guard = SLOT.lock().await;
    HOME.get_or_init(|| {
        let dir = TempDir::new().expect("tempdir");
        std::env::set_var("HOME", dir.path());
        std::env::set_var("NOSTROMO_ACTIVITY_PATH", dir.path().join("activity.jsonl"));
        dir
    });
    guard
}

/// A fake Microsoft login and a directory for the token files.
struct Fx {
    login: MockServer,
    dir: TempDir,
}

impl Fx {
    /// A sign-in that is granted a little after it is asked for, so the prompt
    /// can be seen while it waits.
    async fn new() -> Self {
        let login = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path(DEVICE))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "device_code": "device-code-SECRET",
                "user_code": "ABCD-1234",
                "verification_uri": "https://microsoft.com/devicelogin",
                "expires_in": 900,
                "interval": 0,
            })))
            .mount(&login)
            .await;
        Mock::given(method("POST"))
            .and(path(TOKEN))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({
                        "access_token": "new-access-SECRET",
                        "refresh_token": "new-refresh-SECRET",
                        "expires_in": 3600,
                        "scope": WRITE_SCOPE,
                    }))
                    .set_delay(Duration::from_millis(500)),
            )
            .mount(&login)
            .await;
        Fx {
            login,
            dir: TempDir::new().expect("tempdir"),
        }
    }

    fn grant_path(&self) -> PathBuf {
        self.dir.path().join("graph-write-token.json")
    }

    fn store_grant(&self) {
        let grant = json!({
            "access_token": "stored-access-SECRET",
            "refresh_token": "stored-refresh-SECRET",
            "expires_at": Utc::now().timestamp() + 3600,
            "scope": WRITE_SCOPE,
        });
        std::fs::write(self.grant_path(), grant.to_string()).unwrap();
    }

    /// A fresh service over this directory, installed as the daemon's, signing
    /// in with a device code.
    async fn install(&self) -> Arc<FredWriteConsent> {
        self.install_with(SignInMethod::DeviceCode).await
    }

    async fn install_with(&self, sign_in_method: SignInMethod) -> Arc<FredWriteConsent> {
        let client = GraphClient::with_options(
            "consent-wire-client".into(),
            "contoso-tenant".into(),
            self.dir.path().join("graph-token.json"),
            GraphOptions {
                use_m365_cli: false,
                sign_in_method,
                login_base: self.login.uri(),
                min_device_poll: Duration::from_millis(10),
                ..Default::default()
            },
        )
        .await
        .expect("a graph client");
        let service = Arc::new(FredWriteConsent::with_client(client, self.grant_path()));
        install_fred_write_consent(service.clone());
        assert!(fred_write_consent_service().is_some());
        service
    }

    async fn requests(&self) -> Vec<String> {
        self.login
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| r.url.path().to_string())
            .collect()
    }
}

fn state(service: &FredWriteConsent) -> FredArchiveConsentState {
    service.subscribe().borrow().clone()
}

async fn wait_for(
    service: &FredWriteConsent,
    what: &str,
    pred: impl FnMut(&FredArchiveConsentState) -> bool,
) -> FredArchiveConsentState {
    let mut rx = service.subscribe();
    let seen = tokio::time::timeout(Duration::from_secs(5), rx.wait_for(pred))
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}; now {:?}", state(service)))
        .expect("state channel open")
        .clone();
    seen
}

fn consent(action: Action, nonce: Option<String>) -> ClientMsg {
    ClientMsg::FredArchiveConsent {
        action,
        operator_nonce: nonce,
    }
}

/// Send `msg` and require an `Error` that says only the Nostromo app may do
/// this.
async fn assert_refused(conn: &mut Conn, msg: ClientMsg, says: &str) {
    conn.send_verbatim(&msg).await;
    conn.sync().await;
    let errors: Vec<String> = conn
        .take_all()
        .into_iter()
        .filter_map(|m| match m {
            ServerMsg::Error { message } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(errors.len(), 1, "one Error for {msg:?}: {errors:?}");
    assert!(
        errors[0].contains(says),
        "the refusal of {msg:?} must say {says:?}: {:?}",
        errors[0]
    );
}

/// The sender is refused both actions: `enable` against a service that needs
/// consent (no sign-in starts), `turn_off` against a granted one (the grant
/// stays). `nonce` is what the sender puts in its frames.
async fn assert_sender_is_refused(conn: &mut Conn, nonce: Option<String>, says: &str) {
    for (action, granted) in [(Action::Enable, false), (Action::TurnOff, true)] {
        let fx = Fx::new().await;
        if granted {
            fx.store_grant();
        }
        let service = fx.install().await;
        let before = state(&service).status;
        assert_eq!(
            before,
            if granted {
                Status::Granted
            } else {
                Status::NeedsConsent
            }
        );

        assert_refused(conn, consent(action, nonce.clone()), says).await;

        // Long enough for a wrongly spawned task to reach the login server.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            fx.requests().await,
            Vec::<String>::new(),
            "{action:?} reached the login server"
        );
        let after = state(&service);
        assert_eq!(after.status, before, "{action:?} changed the state");
        assert!(after.prompt.is_none(), "{action:?} published a prompt");
        assert_eq!(
            fx.grant_path().exists(),
            granted,
            "{action:?} changed the grant"
        );
    }
}

// ── refusals ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_raw_tcp_client_cannot_change_archive_permission() {
    let _slot = exclusive().await;
    let rig = Rig::new().await;
    // It knows the app's real nonce and claims to be the app; neither lifts it.
    let app = rig.unix(vec![], true).await;
    let nonce = app.operator_nonce();
    assert!(nonce.is_some());
    let mut tcp = rig.tcp_raw().await;
    tcp.handshake(&[], vec![], true).await;
    tcp.take_all();

    // Network peers are turned away before the verb's own check.
    assert_sender_is_refused(&mut tcp, nonce, "requires_secure_connection").await;
}

#[tokio::test]
async fn a_local_process_that_is_not_the_app_cannot_change_archive_permission() {
    let _slot = exclusive().await;
    let rig = Rig::new().await;
    let app = rig.unix(vec![], true).await;
    let stolen = app.operator_nonce();
    assert!(stolen.is_some());
    let mut other = rig.unix(vec![], false).await;
    other.take_all();

    assert_sender_is_refused(&mut other, None, "Nostromo app").await;
    assert_sender_is_refused(&mut other, stolen, "Nostromo app").await;
}

#[tokio::test]
async fn the_app_with_a_wrong_or_missing_nonce_cannot_change_archive_permission() {
    let _slot = exclusive().await;
    let rig = Rig::new().await;
    let mut app = rig.unix(vec![], true).await;
    app.take_all();

    let wrong = Some("not-the-nonce".into());
    assert_sender_is_refused(&mut app, wrong, "Nostromo app").await;
    assert_sender_is_refused(&mut app, None, "Nostromo app").await;
}

// ── the operator app ─────────────────────────────────────────────────────────

#[tokio::test]
async fn the_app_can_grant_archive_permission_and_turn_it_off_again() {
    let _slot = exclusive().await;
    let rig = Rig::new().await;
    let mut app = rig.unix(vec![], true).await;
    app.take_all();
    let nonce = app.operator_nonce();
    let fx = Fx::new().await;
    let service = fx.install().await;

    app.send_verbatim(&consent(Action::Enable, nonce.clone()))
        .await;

    let waiting = wait_for(&service, "the sign-in prompt", |s| s.prompt.is_some()).await;
    assert_eq!(waiting.status, Status::NeedsConsent);
    assert_eq!(waiting.prompt.unwrap().user_code, "ABCD-1234");
    assert!(fx.requests().await.iter().any(|p| p == DEVICE));
    wait_for(&service, "the grant", |s| s.status == Status::Granted).await;
    assert!(fx.grant_path().exists());

    app.send_verbatim(&consent(Action::TurnOff, nonce)).await;

    wait_for(&service, "archive turned off", |s| {
        s.status == Status::NeedsConsent
    })
    .await;
    assert!(!fx.grant_path().exists());

    // Success has no reply of its own.
    app.sync().await;
    let extra = app.take_all();
    assert!(
        !extra.iter().any(|m| matches!(m, ServerMsg::Error { .. })),
        "{extra:?}"
    );
}

#[tokio::test]
async fn the_app_can_grant_archive_permission_through_the_browser() {
    let _slot = exclusive().await;
    let rig = Rig::new().await;
    let mut app = rig.unix(vec![], true).await;
    app.take_all();
    let nonce = app.operator_nonce();
    let fx = Fx::new().await;
    let service = fx.install_with(SignInMethod::Browser).await;

    app.send_verbatim(&consent(Action::Enable, nonce)).await;
    let waiting = wait_for(&service, "the sign-in prompt", |s| s.prompt.is_some()).await;
    let prompt = waiting.prompt.unwrap();
    assert_eq!(prompt.kind, "browser");

    // Microsoft sends the browser back to the loopback listener.
    let link = url::Url::parse(&prompt.verification_uri).expect("a URL");
    let query: std::collections::HashMap<_, _> = link.query_pairs().into_owned().collect();
    let mut callback = url::Url::parse(&query["redirect_uri"]).expect("a redirect URI");
    callback
        .query_pairs_mut()
        .append_pair("code", "auth-code")
        .append_pair("state", &query["state"]);
    let page = reqwest::get(callback).await.expect("the listener answers");
    assert!(page.status().is_success());

    wait_for(&service, "the grant", |s| s.status == Status::Granted).await;
    assert!(fx.grant_path().exists());
    assert!(!fx.requests().await.iter().any(|p| p == DEVICE));
}

#[tokio::test]
async fn the_sign_in_does_not_hold_up_the_apps_connection() {
    let _slot = exclusive().await;
    let rig = Rig::new().await;
    let mut app = rig.unix(vec![], true).await;
    app.take_all();
    let nonce = app.operator_nonce();
    let fx = Fx::new().await;
    let service = fx.install().await;

    app.send_verbatim(&consent(Action::Enable, nonce)).await;
    app.sync().await;

    // The Pong came back while the sign-in was still unfinished.
    assert_ne!(state(&service).status, Status::Granted);
    wait_for(&service, "the grant", |s| s.status == Status::Granted).await;
}

// ── no service ───────────────────────────────────────────────────────────────

/// The installed service cannot be removed again, so this runs in a process of
/// its own, where none was ever installed.
#[test]
fn the_app_is_told_when_there_is_no_consent_service() {
    const CHILD: &str = "FRED_CONSENT_NO_SERVICE_CHILD";
    const NAME: &str = "the_app_is_told_when_there_is_no_consent_service";
    if std::env::var_os(CHILD).is_none() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .output()
            .expect("run the child test");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return;
    }
    tokio::runtime::Runtime::new()
        .expect("runtime")
        .block_on(async {
            let _slot = exclusive().await;
            assert!(fred_write_consent_service().is_none());
            let rig = Rig::new().await;
            let mut app = rig.unix(vec![], true).await;
            app.take_all();
            let nonce = app.operator_nonce();

            for action in [Action::Enable, Action::TurnOff] {
                app.send_verbatim(&consent(action, nonce.clone())).await;
                let reply = app
                    .next_matching("an Error", |m| matches!(m, ServerMsg::Error { .. }))
                    .await;
                let ServerMsg::Error { message } = reply else {
                    unreachable!()
                };
                // Not the placeholder of a daemon that cannot handle the verb.
                assert!(!message.contains("not supported"), "{message:?}");
            }
        });
}
