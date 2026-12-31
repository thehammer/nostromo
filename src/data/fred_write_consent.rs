//! Fred's permission to change mail (archive). The only owner of the write
//! grant and the only producer of the [`WriteToken`] the archive service uses.
//!
//! It never looks at the read token or the `m365` CLI: a borrowed token that
//! allows mail writes still means `needs_consent`. `declined` and
//! `admin_approval_required` live in memory only. Logs carry statuses and
//! closed failure classes only.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tokio::sync::{oneshot, watch};
use tokio::task::AbortHandle;
use tracing::{info, warn};

use crate::config::{Config, FredAccounts, FredProvider};
use crate::data::fred_mailbox_native::{shared_graph_client, UnavailableGraph};
use crate::data::graph_client::{
    failure_class, io_kind, DeviceFlowPrompt, GraphClient, WriteGrant, WriteRefreshError,
    WriteSignInEnd, WriteToken,
};
use crate::data::token_store;

const GRANT_FILE: &str = "graph-write-token.json";

const START_FAILED: &str = "Could not start the Microsoft sign-in. Please try again.";
const SIGN_IN_EXPIRED: &str = "The sign-in code expired. Please try again.";
const SIGN_IN_FAILED: &str = "The Microsoft sign-in did not finish. Please try again.";
const REJECTED: &str = "Permission to change mail has expired. Please sign in again.";
const PERMISSION_LOST: &str = "Microsoft no longer allows mail changes. Please sign in again.";
const NOT_REMOVED: &str =
    "Archive is off, but the saved permission could not be removed from this computer.";
const NOT_SAVED: &str =
    "Permission granted, but it could not be saved. You will need to sign in again after a restart.";
const UNAVAILABLE_CLIENT: &str = "Microsoft sign-in could not be set up.";

/// Where the permission to change mail stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FredArchiveConsentStatus {
    Off,
    NeedsConsent,
    Granted,
    Declined,
    AdminApprovalRequired,
}

/// What subscribers see.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FredArchiveConsentState {
    pub status: FredArchiveConsentStatus,
    /// Set only while a sign-in waits for the user (status `needs_consent`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<DeviceFlowPrompt>,
    /// Plain English, safe to show: no URLs, response text or tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl FredArchiveConsentState {
    fn new(status: FredArchiveConsentStatus, message: Option<&str>) -> Self {
        Self {
            status,
            prompt: None,
            message: message.map(str::to_owned),
        }
    }
}

/// What the user can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FredArchiveConsentAction {
    Enable,
    TurnOff,
}

/// Why there is no [`WriteToken`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WriteTokenError {
    #[error("archive permission has not been granted")]
    NotGranted,
    #[error("the archive sign-in has expired")]
    SignInExpired,
    #[error("the archive sign-in could not be refreshed")]
    Unavailable,
}

/// A token for moving mail, and which grant issued it.
#[derive(Debug)]
pub struct IssuedToken {
    pub token: WriteToken,
    /// For [`FredWriteConsent::permission_lost`] and
    /// [`FredWriteConsent::token_rejected`]. A refresh keeps it; a new consent
    /// changes it.
    pub generation: u64,
}

#[derive(Default)]
struct Inner {
    /// `Some` exactly while the status is `granted`.
    grant: Option<WriteGrant>,
    /// The task of the sign-in that is starting or waiting.
    sign_in: Option<AbortHandle>,
    /// Bumped whenever the grant or sign-in is replaced or dropped, so work
    /// that started earlier cannot write its result back.
    generation: u64,
    /// Microsoft rejected the grant's access token: refresh it whatever its
    /// expiry says.
    token_rejected: bool,
}

struct Shared {
    /// `None` when archive is `off`.
    client: Option<GraphClient>,
    path: PathBuf,
    /// Every change to the grant, its file and the published state happens
    /// under this lock.
    inner: Mutex<Inner>,
    state: watch::Sender<FredArchiveConsentState>,
}

/// The daemon's write-consent service.
pub struct FredWriteConsent {
    shared: Arc<Shared>,
    /// Held across a refresh so concurrent callers cause only one. Keeps the
    /// last failure for the callers that were waiting on it.
    refresh: tokio::sync::Mutex<Option<(Instant, WriteTokenError)>>,
}

impl FredWriteConsent {
    pub async fn new(config: &Config) -> Self {
        let path = config.graph_token_cache_path().with_file_name(GRANT_FILE);
        let has_microsoft = match config.resolve_fred_accounts().0 {
            FredAccounts::Legacy => true,
            FredAccounts::Configured(accounts) => accounts
                .iter()
                .any(|a| a.provider == FredProvider::Microsoft),
        };
        if !has_microsoft {
            return Self::build(None, path, None);
        }
        match shared_graph_client(config).await {
            Ok(client) => Self::build(Some(client), path, None),
            Err(UnavailableGraph::NotConfigured) => Self::build(None, path, None),
            Err(UnavailableGraph::Failed(_)) => {
                warn!("write consent: graph client could not be built");
                Self::build(None, path, Some(UNAVAILABLE_CLIENT))
            }
        }
    }

    /// For tests: an explicit client and grant file.
    pub fn with_client(client: GraphClient, grant_path: PathBuf) -> Self {
        Self::build(Some(client), grant_path, None)
    }

    fn build(client: Option<GraphClient>, path: PathBuf, message: Option<&str>) -> Self {
        let grant = client
            .as_ref()
            .and_then(|_| token_store::load::<WriteGrant>(&path))
            .filter(usable_after_restart);
        let status = match (&client, &grant) {
            (None, _) => FredArchiveConsentStatus::Off,
            (_, Some(_)) => FredArchiveConsentStatus::Granted,
            _ => FredArchiveConsentStatus::NeedsConsent,
        };
        info!(?status, "write consent ready");
        let (state, _) = watch::channel(FredArchiveConsentState::new(status, message));
        Self {
            shared: Arc::new(Shared {
                client,
                path,
                inner: Mutex::new(Inner {
                    grant,
                    ..Inner::default()
                }),
                state,
            }),
            refresh: tokio::sync::Mutex::new(None),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<FredArchiveConsentState> {
        self.shared.state.subscribe()
    }

    /// Start the sign-in, returning once its prompt is published (or it failed
    /// to start). Does nothing when `off`, `granted` or already signing in.
    pub async fn enable(&self) {
        let started = {
            let mut inner = self.shared.lock();
            let Some(client) = self.shared.client.clone() else {
                return;
            };
            if inner.grant.is_some() || inner.sign_in.is_some() {
                return;
            }
            inner.generation += 1;
            let (tx, rx) = oneshot::channel();
            // A task of its own, so a cancelled caller cannot strand the sign-in.
            let task = tokio::spawn(sign_in(self.shared.clone(), client, inner.generation, tx));
            inner.sign_in = Some(task.abort_handle());
            rx
        };
        // An error means the sign-in was cancelled.
        let _ = started.await;
    }

    /// Cancel any sign-in and delete the grant.
    pub fn turn_off(&self) {
        let mut inner = self.shared.lock();
        if let Some(task) = inner.sign_in.take() {
            task.abort();
        }
        let message = self.shared.drop_grant(&mut inner).then_some(NOT_REMOVED);
        let status = if self.shared.client.is_none() {
            FredArchiveConsentStatus::Off
        } else {
            FredArchiveConsentStatus::NeedsConsent
        };
        self.shared.publish(status, message);
    }

    /// For the archive service, when Graph answers a move with 403. Does
    /// nothing unless grant `generation` is still the current one.
    pub fn permission_lost(&self, generation: u64) {
        let mut inner = self.shared.lock();
        if inner.grant.is_some() && inner.generation == generation {
            self.shared.revoke(&mut inner, PERMISSION_LOST);
        }
    }

    /// For the archive service, when Graph answers a move with 401: the next
    /// [`write_token`](Self::write_token) refreshes the grant. Does nothing
    /// unless grant `generation` is still the current one.
    pub fn token_rejected(&self, generation: u64) {
        let mut inner = self.shared.lock();
        if inner.grant.is_some() && inner.generation == generation {
            inner.token_rejected = true;
        }
    }

    /// A token for moving mail, refreshing an expired or rejected one first.
    pub async fn write_token(&self) -> Result<IssuedToken, WriteTokenError> {
        if let Some(issued) = self.current_token()? {
            return Ok(issued);
        }
        let asked = Instant::now();
        let mut last_failure = self.refresh.lock().await;
        // Whoever held the lock before us may have settled it.
        if let Some((at, error)) = *last_failure {
            if at >= asked {
                return Err(error);
            }
        }
        let (client, grant, generation) = {
            let inner = self.shared.lock();
            let (Some(client), Some(grant)) = (&self.shared.client, &inner.grant) else {
                return Err(WriteTokenError::NotGranted);
            };
            if let Some(issued) = inner.issue() {
                return Ok(issued);
            }
            (client.clone(), grant.clone(), inner.generation)
        };

        let refreshed = client.refresh_write_grant(&grant).await;

        let mut inner = self.shared.lock();
        if inner.generation != generation {
            return Err(WriteTokenError::NotGranted);
        }
        let result = match refreshed {
            Ok(new) => match new.write_token() {
                Some(token) => {
                    self.shared.save(&new);
                    inner.grant = Some(new);
                    inner.token_rejected = false;
                    Ok(IssuedToken { token, generation })
                }
                // The scope was narrowed: the user has to consent again.
                None => Err(WriteTokenError::SignInExpired),
            },
            Err(WriteRefreshError::Rejected) => Err(WriteTokenError::SignInExpired),
            Err(WriteRefreshError::Unavailable) => Err(WriteTokenError::Unavailable),
        };
        if let Err(&error) = result.as_ref() {
            if error == WriteTokenError::SignInExpired {
                self.shared.revoke(&mut inner, REJECTED);
            }
            *last_failure = Some((Instant::now(), error));
        }
        result
    }

    /// The held grant's token; `Ok(None)` when it needs a refresh.
    fn current_token(&self) -> Result<Option<IssuedToken>, WriteTokenError> {
        let inner = self.shared.lock();
        if inner.grant.is_none() {
            return Err(WriteTokenError::NotGranted);
        }
        Ok(inner.issue())
    }
}

impl Inner {
    /// The held grant's token; `None` when there is none to hand out as it is.
    fn issue(&self) -> Option<IssuedToken> {
        if self.token_rejected {
            return None;
        }
        Some(IssuedToken {
            token: self.grant.as_ref()?.write_token()?,
            generation: self.generation,
        })
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, status: FredArchiveConsentStatus, message: Option<&str>) {
        self.send(FredArchiveConsentState::new(status, message));
    }

    fn send(&self, state: FredArchiveConsentState) {
        info!(status = ?state.status, waiting = state.prompt.is_some(), "write consent changed");
        self.state.send_replace(state);
    }

    fn save(&self, grant: &WriteGrant) -> bool {
        token_store::persist(&self.path, grant)
            .inspect_err(
                |e| warn!(class = failure_class(e), kind = ?io_kind(e), "write grant not saved"),
            )
            .is_ok()
    }

    /// Forget the grant in memory and on disk. True when the file is still there.
    fn drop_grant(&self, inner: &mut Inner) -> bool {
        inner.generation += 1;
        inner.grant = None;
        inner.token_rejected = false;
        remove_grant_file(&self.path)
    }

    /// Drop a grant that no longer works and ask for consent again.
    fn revoke(&self, inner: &mut Inner, message: &str) {
        let left_behind = self.drop_grant(inner);
        let message = if left_behind { NOT_REMOVED } else { message };
        self.publish(FredArchiveConsentStatus::NeedsConsent, Some(message));
    }
}

fn remove_grant_file(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            warn!(kind = ?e.kind(), "write grant file not removed");
            true
        }
        _ => false,
    }
}

fn usable_after_restart(grant: &WriteGrant) -> bool {
    // Only the scope is asked about here, so the token text does not matter.
    WriteToken::from_grant(String::new(), grant.scope()).is_some()
        && (grant.write_token().is_some() || grant.has_refresh_token())
}

async fn sign_in(
    shared: Arc<Shared>,
    client: GraphClient,
    generation: u64,
    started: oneshot::Sender<()>,
) {
    use FredArchiveConsentStatus as Status;

    let begun = client.begin_write_sign_in().await;
    let handle = {
        let mut inner = shared.lock();
        if inner.generation != generation {
            return;
        }
        match begun {
            Ok(handle) => {
                shared.send(FredArchiveConsentState {
                    status: Status::NeedsConsent,
                    prompt: Some(handle.prompt().clone()),
                    message: None,
                });
                handle
            }
            Err(e) => {
                warn!(class = failure_class(&e), "write sign-in could not start");
                inner.sign_in = None;
                shared.publish(Status::NeedsConsent, Some(START_FAILED));
                let _ = started.send(());
                return;
            }
        }
    };
    let _ = started.send(());

    let end = handle.wait().await;

    let mut inner = shared.lock();
    if inner.generation != generation {
        return;
    }
    inner.sign_in = None;
    match end {
        WriteSignInEnd::Granted(grant) => {
            let message = (!shared.save(&grant)).then_some(NOT_SAVED);
            inner.grant = Some(grant);
            shared.publish(Status::Granted, message);
        }
        WriteSignInEnd::Declined => shared.publish(Status::Declined, None),
        WriteSignInEnd::AdminApprovalRequired => {
            shared.publish(Status::AdminApprovalRequired, None)
        }
        WriteSignInEnd::Expired(why) => shared.publish(
            Status::NeedsConsent,
            Some(why.as_deref().unwrap_or(SIGN_IN_EXPIRED)),
        ),
        WriteSignInEnd::Failed(why) => shared.publish(
            Status::NeedsConsent,
            Some(why.as_deref().unwrap_or(SIGN_IN_FAILED)),
        ),
    }
}

// ── Process-wide slot ────────────────────────────────────────────────────────

static SERVICE: RwLock<Option<Arc<FredWriteConsent>>> = RwLock::new(None);

/// Install the process-wide service, replacing any previous one.
pub fn install_fred_write_consent(service: Arc<FredWriteConsent>) {
    *SERVICE.write().unwrap_or_else(|e| e.into_inner()) = Some(service);
}

/// The installed service, if any.
pub fn fred_write_consent_service() -> Option<Arc<FredWriteConsent>> {
    SERVICE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    use chrono::Utc;
    use serde_json::{json, Value};
    use tempfile::TempDir;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;
    use crate::config::Config;
    use crate::data::graph_client::{GraphClient, GraphOptions, SignInMethod};

    const DEVICE: &str = "/contoso-tenant/oauth2/v2.0/devicecode";
    const TOKEN: &str = "/contoso-tenant/oauth2/v2.0/token";
    const WRITE_SCOPE: &str = "Mail.ReadWrite Mail.Read Calendars.Read";

    use FredArchiveConsentStatus as Status;

    // ── Harness ──────────────────────────────────────────────────────────────

    /// A mock Microsoft and a directory for the grant file.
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

        fn grant_path(&self) -> PathBuf {
            self.dir.path().join("graph-write-token.json")
        }

        /// A new service over the same files: what a restart gives.
        async fn service(&self) -> Arc<FredWriteConsent> {
            let client = GraphClient::with_options(
                "consent-test-client".into(),
                "contoso-tenant".into(),
                self.dir.path().join("graph-token.json"),
                GraphOptions {
                    use_m365_cli: false,
                    sign_in_method: SignInMethod::DeviceCode,
                    login_base: self.server.uri(),
                    min_device_poll: Duration::from_millis(10),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            Arc::new(FredWriteConsent::with_client(client, self.grant_path()))
        }

        fn store_grant(&self, expires_in: i64, refresh: Option<&str>, scope: &str) {
            let grant = json!({
                "access_token": "stored-access-SECRET",
                "refresh_token": refresh,
                "expires_at": Utc::now().timestamp() + expires_in,
                "scope": scope,
            });
            std::fs::write(self.grant_path(), grant.to_string()).unwrap();
        }

        async fn mount_device(&self, delay: Duration) {
            Mock::given(method("POST"))
                .and(path(DEVICE))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({
                            "device_code": "device-code-SECRET",
                            "user_code": "ABCD-1234",
                            "verification_uri": "https://microsoft.com/devicelogin",
                            "expires_in": 900,
                            "interval": 0,
                        }))
                        .set_delay(delay),
                )
                .mount(&self.server)
                .await;
        }

        async fn mount_token(&self, response: ResponseTemplate) {
            Mock::given(method("POST"))
                .and(path(TOKEN))
                .respond_with(response)
                .mount(&self.server)
                .await;
        }

        /// A sign-in that will be answered with `response`.
        async fn mount_sign_in(&self, response: ResponseTemplate) {
            self.mount_device(Duration::ZERO).await;
            self.mount_token(response).await;
        }

        async fn requests_to(&self, wanted: &str) -> usize {
            self.server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.url.path() == wanted)
                .count()
        }

        async fn wait_for_request(&self, wanted: &str) {
            tokio::time::timeout(Duration::from_secs(5), async {
                while self.requests_to(wanted).await == 0 {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("no request to {wanted}"));
        }
    }

    fn granted_answer() -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "new-access-SECRET",
            "refresh_token": "new-refresh-SECRET",
            "expires_in": 3600,
            "scope": WRITE_SCOPE,
        }))
    }

    fn pending_answer() -> ResponseTemplate {
        oauth_error("authorization_pending", &[])
    }

    fn oauth_error(error: &str, codes: &[i64]) -> ResponseTemplate {
        ResponseTemplate::new(400).set_body_json(json!({
            "error": error,
            "error_codes": codes,
            "error_description": "description-SECRET https://login.example/error",
        }))
    }

    fn status(svc: &FredWriteConsent) -> Status {
        svc.subscribe().borrow().status
    }

    fn message(svc: &FredWriteConsent) -> Option<String> {
        svc.subscribe().borrow().message.clone()
    }

    fn user_code(svc: &FredWriteConsent) -> Option<String> {
        let rx = svc.subscribe();
        let state = rx.borrow();
        state.prompt.as_ref().map(|p| p.user_code.clone())
    }

    /// Wait for the sign-in to end: a status, with the prompt gone.
    async fn settled(svc: &FredWriteConsent) {
        let mut rx = svc.subscribe();
        tokio::time::timeout(Duration::from_secs(5), rx.wait_for(|s| s.prompt.is_none()))
            .await
            .expect("sign-in never ended")
            .expect("state channel closed");
    }

    fn assert_message_is_safe(svc: &FredWriteConsent) {
        let msg = message(svc).expect("a message for the user");
        assert!(!msg.trim().is_empty());
        assert!(!msg.contains("://"), "URL in message: {msg}");
        assert!(!msg.contains("SECRET"), "secret in message: {msg}");
    }

    /// Which grant the token it hands out comes from.
    async fn generation(svc: &FredWriteConsent) -> u64 {
        svc.write_token().await.expect("a write token").generation
    }

    async fn write_error(svc: &FredWriteConsent) -> WriteTokenError {
        svc.write_token()
            .await
            .expect_err("expected no write token")
    }

    fn config(dir: &Path, client_id: Option<&str>, accounts: Option<&str>) -> Config {
        Config {
            graph_client_id: client_id.map(str::to_owned),
            graph_token_cache: Some(dir.join("graph-token.json")),
            fred_accounts: accounts.map(|toml_text| {
                toml::from_str::<toml::Table>(toml_text)
                    .unwrap()
                    .remove("fred_accounts")
                    .unwrap()
            }),
            ..Config::default()
        }
    }

    const GOOGLE_ONLY: &str = "[[fred_accounts]]\nlabel = \"personal\"\nprovider = \"google\"\n";
    const WITH_MICROSOFT: &str = "[[fred_accounts]]\nlabel = \"personal\"\nprovider = \"google\"\n\
                                  [[fred_accounts]]\nlabel = \"work\"\nprovider = \"microsoft\"\n";

    // ── Starting status ──────────────────────────────────────────────────────

    #[tokio::test]
    async fn it_is_off_without_a_graph_client_id() {
        let dir = TempDir::new().unwrap();
        let svc = FredWriteConsent::new(&config(dir.path(), None, None)).await;
        assert_eq!(status(&svc), Status::Off);
    }

    #[tokio::test]
    async fn it_is_off_when_the_configured_accounts_have_no_microsoft_one() {
        let dir = TempDir::new().unwrap();
        let svc = FredWriteConsent::new(&config(dir.path(), Some("id"), Some(GOOGLE_ONLY))).await;
        assert_eq!(status(&svc), Status::Off);
    }

    #[tokio::test]
    async fn it_needs_consent_for_a_microsoft_account_with_no_grant() {
        let dir = TempDir::new().unwrap();
        for accounts in [None, Some(WITH_MICROSOFT)] {
            let svc = FredWriteConsent::new(&config(dir.path(), Some("id"), accounts)).await;
            assert_eq!(status(&svc), Status::NeedsConsent, "{accounts:?}");
        }
    }

    #[tokio::test]
    async fn it_reads_the_grant_from_beside_the_read_token_cache() {
        let fx = Fx::new().await;
        fx.store_grant(3600, None, WRITE_SCOPE);
        let svc = FredWriteConsent::new(&config(fx.dir.path(), Some("id"), None)).await;
        assert_eq!(status(&svc), Status::Granted);
    }

    #[tokio::test]
    async fn enable_and_turn_off_leave_an_off_service_off() {
        let dir = TempDir::new().unwrap();
        let svc = Arc::new(FredWriteConsent::new(&config(dir.path(), None, None)).await);
        svc.enable().await;
        assert_eq!(status(&svc), Status::Off);
        assert_eq!(user_code(&svc), None);
        svc.turn_off();
        assert_eq!(status(&svc), Status::Off);
        assert_eq!(write_error(&svc).await, WriteTokenError::NotGranted);
    }

    #[tokio::test]
    async fn a_stored_unexpired_write_grant_is_granted_after_a_restart() {
        let fx = Fx::new().await;
        fx.store_grant(3600, None, WRITE_SCOPE);
        let svc = fx.service().await;
        assert_eq!(status(&svc), Status::Granted);
        assert!(svc.write_token().await.is_ok());
    }

    #[tokio::test]
    async fn an_expired_grant_with_a_refresh_token_is_still_granted() {
        let fx = Fx::new().await;
        fx.store_grant(-60, Some("stored-refresh-SECRET"), WRITE_SCOPE);
        assert_eq!(status(&*fx.service().await), Status::Granted);
    }

    #[tokio::test]
    async fn an_expired_grant_without_a_refresh_token_needs_consent() {
        let fx = Fx::new().await;
        fx.store_grant(-60, None, WRITE_SCOPE);
        assert_eq!(status(&*fx.service().await), Status::NeedsConsent);
    }

    #[tokio::test]
    async fn a_stored_grant_without_mail_read_write_needs_consent() {
        let fx = Fx::new().await;
        fx.store_grant(3600, Some("r"), "Mail.Read Calendars.Read");
        let svc = fx.service().await;
        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_eq!(write_error(&svc).await, WriteTokenError::NotGranted);
    }

    // AC33
    #[tokio::test]
    async fn a_borrowed_read_token_never_counts_as_write_consent_even_with_write_scopes() {
        let fx = Fx::new().await;
        let borrowed = json!({
            "access_token": "borrowed-SECRET",
            "refresh_token": "borrowed-refresh-SECRET",
            "expires_at": Utc::now().timestamp() + 3600,
            "scope": WRITE_SCOPE,
        });
        std::fs::write(fx.dir.path().join("graph-token.json"), borrowed.to_string()).unwrap();
        let svc = fx.service().await;
        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_eq!(write_error(&svc).await, WriteTokenError::NotGranted);
    }

    // ── Enabling ─────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn enable_returns_with_the_sign_in_prompt_published() {
        let fx = Fx::new().await;
        fx.mount_sign_in(pending_answer()).await;
        let svc = fx.service().await;
        svc.enable().await;
        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_eq!(user_code(&svc).as_deref(), Some("ABCD-1234"));
        svc.turn_off();
    }

    #[tokio::test]
    async fn enable_while_a_sign_in_is_waiting_keeps_the_prompt_and_asks_for_no_new_code() {
        let fx = Fx::new().await;
        fx.mount_sign_in(pending_answer()).await;
        let svc = fx.service().await;
        svc.enable().await;
        svc.enable().await;
        assert_eq!(user_code(&svc).as_deref(), Some("ABCD-1234"));
        assert_eq!(fx.requests_to(DEVICE).await, 1);
        svc.turn_off();
    }

    #[tokio::test]
    async fn two_enables_at_once_start_one_sign_in() {
        let fx = Fx::new().await;
        fx.mount_device(Duration::from_millis(100)).await;
        fx.mount_token(pending_answer()).await;
        let svc = fx.service().await;
        tokio::join!(svc.enable(), svc.enable());
        assert_eq!(fx.requests_to(DEVICE).await, 1);
        svc.turn_off();
    }

    #[tokio::test]
    async fn enable_does_nothing_when_already_granted() {
        let fx = Fx::new().await;
        fx.store_grant(3600, None, WRITE_SCOPE);
        let svc = fx.service().await;
        svc.enable().await;
        assert_eq!(status(&svc), Status::Granted);
        assert_eq!(user_code(&svc), None);
        assert_eq!(fx.requests_to(DEVICE).await, 0);
    }

    // AC32
    #[tokio::test]
    async fn a_new_grant_works_for_the_next_write_without_a_restart() {
        let fx = Fx::new().await;
        fx.mount_sign_in(granted_answer()).await;
        let svc = fx.service().await;
        assert_eq!(write_error(&svc).await, WriteTokenError::NotGranted);
        svc.enable().await;
        settled(&svc).await;
        assert_eq!(status(&svc), Status::Granted);
        assert!(svc.write_token().await.is_ok());
    }

    #[tokio::test]
    async fn a_completed_sign_in_is_saved_owner_only_before_it_is_announced() {
        let fx = Fx::new().await;
        fx.mount_sign_in(granted_answer()).await;
        let svc = fx.service().await;
        svc.enable().await;
        settled(&svc).await;

        let mode = std::fs::metadata(fx.grant_path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let saved: Value =
            serde_json::from_slice(&std::fs::read(fx.grant_path()).unwrap()).unwrap();
        assert_eq!(saved["access_token"], "new-access-SECRET");
        assert_eq!(saved["refresh_token"], "new-refresh-SECRET");
        assert_eq!(saved["scope"], WRITE_SCOPE);
        assert!(saved["expires_at"].as_i64().unwrap() > Utc::now().timestamp());
        assert_eq!(status(&*fx.service().await), Status::Granted);
    }

    async fn sign_in_ending_with(response: ResponseTemplate) -> (Fx, Arc<FredWriteConsent>) {
        let fx = Fx::new().await;
        fx.mount_sign_in(response).await;
        let svc = fx.service().await;
        svc.enable().await;
        settled(&svc).await;
        (fx, svc)
    }

    #[tokio::test]
    async fn a_declined_sign_in_is_reported_as_declined() {
        let (fx, svc) = sign_in_ending_with(oauth_error("authorization_declined", &[])).await;
        assert_eq!(status(&svc), Status::Declined);
        assert!(!fx.grant_path().exists());
        assert_eq!(write_error(&svc).await, WriteTokenError::NotGranted);
    }

    #[tokio::test]
    async fn an_admin_approval_requirement_is_reported_as_such() {
        let (fx, svc) = sign_in_ending_with(oauth_error("invalid_grant", &[90094])).await;
        assert_eq!(status(&svc), Status::AdminApprovalRequired);
        assert!(!fx.grant_path().exists());
    }

    #[tokio::test]
    async fn an_expired_code_returns_to_needs_consent_with_a_message() {
        let (_fx, svc) = sign_in_ending_with(oauth_error("expired_token", &[])).await;
        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_message_is_safe(&svc);
    }

    #[tokio::test]
    async fn a_failed_sign_in_returns_to_needs_consent_with_a_message() {
        let (_fx, svc) = sign_in_ending_with(oauth_error("invalid_client", &[])).await;
        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_message_is_safe(&svc);
    }

    #[tokio::test]
    async fn a_sign_in_that_cannot_start_returns_to_needs_consent_with_a_message() {
        let fx = Fx::new().await;
        Mock::given(method("POST"))
            .and(path(DEVICE))
            .respond_with(ResponseTemplate::new(500).set_body_string("oops-SECRET"))
            .mount(&fx.server)
            .await;
        let svc = fx.service().await;
        svc.enable().await;
        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_eq!(user_code(&svc), None);
        assert_message_is_safe(&svc);
    }

    #[tokio::test]
    async fn enable_tries_again_after_a_decline_or_an_admin_approval_requirement() {
        for refusal in [
            oauth_error("authorization_declined", &[]),
            oauth_error("invalid_grant", &[90094]),
        ] {
            let fx = Fx::new().await;
            fx.mount_device(Duration::ZERO).await;
            Mock::given(method("POST"))
                .and(path(TOKEN))
                .respond_with(refusal)
                .up_to_n_times(1)
                .mount(&fx.server)
                .await;
            fx.mount_token(granted_answer()).await;
            let svc = fx.service().await;
            svc.enable().await;
            settled(&svc).await;
            assert_ne!(status(&svc), Status::Granted);

            svc.enable().await;
            settled(&svc).await;
            assert_eq!(status(&svc), Status::Granted);
        }
    }

    #[tokio::test]
    async fn a_decline_is_forgotten_after_a_restart() {
        let (fx, svc) = sign_in_ending_with(oauth_error("authorization_declined", &[])).await;
        assert_eq!(status(&svc), Status::Declined);
        assert_eq!(status(&*fx.service().await), Status::NeedsConsent);
    }

    // ── Turning off ──────────────────────────────────────────────────────────

    #[tokio::test]
    async fn turn_off_deletes_the_grant_from_memory_and_disk() {
        let fx = Fx::new().await;
        fx.store_grant(3600, Some("stored-refresh-SECRET"), WRITE_SCOPE);
        let svc = fx.service().await;
        svc.turn_off();
        assert_eq!(status(&svc), Status::NeedsConsent);
        assert!(!fx.grant_path().exists());
        assert_eq!(write_error(&svc).await, WriteTokenError::NotGranted);
    }

    #[tokio::test]
    async fn turn_off_cancels_a_waiting_sign_in() {
        let fx = Fx::new().await;
        fx.mount_sign_in(pending_answer()).await;
        let svc = fx.service().await;
        svc.enable().await;
        fx.wait_for_request(TOKEN).await;

        svc.turn_off();
        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_eq!(user_code(&svc), None);

        tokio::time::sleep(Duration::from_millis(100)).await;
        let polls = fx.requests_to(TOKEN).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(fx.requests_to(TOKEN).await, polls, "still polling");
    }

    #[tokio::test]
    async fn a_sign_in_finishing_as_archive_is_turned_off_does_not_bring_the_grant_back() {
        let fx = Fx::new().await;
        fx.mount_sign_in(granted_answer().set_delay(Duration::from_millis(200)))
            .await;
        let svc = fx.service().await;
        svc.enable().await;
        fx.wait_for_request(TOKEN).await;

        svc.turn_off();
        tokio::time::sleep(Duration::from_millis(500)).await;

        assert_eq!(status(&svc), Status::NeedsConsent);
        assert!(!fx.grant_path().exists());
        assert_eq!(write_error(&svc).await, WriteTokenError::NotGranted);
    }

    #[tokio::test]
    async fn a_grant_that_cannot_be_deleted_still_turns_archive_off_and_says_so() {
        let fx = Fx::new().await;
        fx.store_grant(3600, None, WRITE_SCOPE);
        let svc = fx.service().await;
        // A non-empty directory where the file was cannot be removed as a
        // file, whoever runs the test.
        std::fs::remove_file(fx.grant_path()).unwrap();
        std::fs::create_dir_all(fx.grant_path().join("child")).unwrap();

        svc.turn_off();

        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_message_is_safe(&svc);
        assert!(message(&svc).unwrap().to_lowercase().contains("remove"));
        assert_eq!(write_error(&svc).await, WriteTokenError::NotGranted);
    }

    // ── Write tokens ─────────────────────────────────────────────────────────

    async fn expired_grant() -> Fx {
        let fx = Fx::new().await;
        fx.store_grant(-60, Some("stored-refresh-SECRET"), WRITE_SCOPE);
        fx
    }

    #[tokio::test]
    async fn an_expired_grant_is_refreshed_before_a_token_is_handed_out_and_saved() {
        let fx = expired_grant().await;
        fx.mount_token(granted_answer()).await;
        let svc = fx.service().await;

        assert!(svc.write_token().await.is_ok());

        assert_eq!(fx.requests_to(TOKEN).await, 1);
        let saved: Value =
            serde_json::from_slice(&std::fs::read(fx.grant_path()).unwrap()).unwrap();
        assert_eq!(saved["refresh_token"], "new-refresh-SECRET");
    }

    #[tokio::test]
    async fn concurrent_writes_on_an_expired_grant_refresh_it_once() {
        let fx = expired_grant().await;
        fx.mount_token(granted_answer().set_delay(Duration::from_millis(150)))
            .await;
        let svc = fx.service().await;

        let (a, b, c, d) = tokio::join!(
            svc.write_token(),
            svc.write_token(),
            svc.write_token(),
            svc.write_token()
        );

        assert!(a.is_ok() && b.is_ok() && c.is_ok() && d.is_ok());
        assert_eq!(fx.requests_to(TOKEN).await, 1);
    }

    #[tokio::test]
    async fn a_rejected_refresh_drops_the_grant_and_asks_for_consent_again() {
        let fx = expired_grant().await;
        fx.mount_token(oauth_error("invalid_grant", &[])).await;
        let svc = fx.service().await;

        assert_eq!(write_error(&svc).await, WriteTokenError::SignInExpired);

        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_message_is_safe(&svc);
        assert!(!fx.grant_path().exists());
        assert_eq!(write_error(&svc).await, WriteTokenError::NotGranted);
    }

    #[tokio::test]
    async fn an_unreachable_microsoft_keeps_the_grant_for_a_later_try() {
        let fx = expired_grant().await;
        Mock::given(method("POST"))
            .and(path(TOKEN))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .mount(&fx.server)
            .await;
        fx.mount_token(granted_answer()).await;
        let svc = fx.service().await;

        assert_eq!(write_error(&svc).await, WriteTokenError::Unavailable);
        assert_eq!(status(&svc), Status::Granted);
        assert!(fx.grant_path().exists());
        assert!(svc.write_token().await.is_ok());
    }

    // ── A rejected token ─────────────────────────────────────────────────────

    /// A service over an unexpired stored grant.
    async fn holding(refresh: Option<&str>) -> (Fx, Arc<FredWriteConsent>) {
        let fx = Fx::new().await;
        fx.store_grant(3600, refresh, WRITE_SCOPE);
        let svc = fx.service().await;
        (fx, svc)
    }

    #[tokio::test]
    async fn a_rejected_token_is_replaced_by_one_refresh_before_the_next_write() {
        let (fx, svc) = holding(Some("stored-refresh-SECRET")).await;
        fx.mount_token(granted_answer()).await;
        let current = generation(&svc).await;
        assert_eq!(fx.requests_to(TOKEN).await, 0);

        svc.token_rejected(current);

        assert_eq!(generation(&svc).await, current, "a refresh keeps it");
        assert_eq!(fx.requests_to(TOKEN).await, 1);
        let saved: Value =
            serde_json::from_slice(&std::fs::read(fx.grant_path()).unwrap()).unwrap();
        assert_eq!(saved["access_token"], "new-access-SECRET");
        assert!(svc.write_token().await.is_ok());
        assert!(svc.write_token().await.is_ok());
        assert_eq!(fx.requests_to(TOKEN).await, 1);
        assert_eq!(status(&svc), Status::Granted);
    }

    #[tokio::test]
    async fn a_rejected_token_whose_refresh_is_rejected_needs_consent() {
        let (fx, svc) = holding(Some("stored-refresh-SECRET")).await;
        fx.mount_token(oauth_error("invalid_grant", &[])).await;

        svc.token_rejected(generation(&svc).await);

        assert_eq!(write_error(&svc).await, WriteTokenError::SignInExpired);
        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_message_is_safe(&svc);
        assert!(!fx.grant_path().exists());
    }

    #[tokio::test]
    async fn a_rejected_token_that_cannot_be_refreshed_needs_consent() {
        let (fx, svc) = holding(None).await;

        svc.token_rejected(generation(&svc).await);

        write_error(&svc).await;
        assert_eq!(status(&svc), Status::NeedsConsent);
        assert_message_is_safe(&svc);
        assert!(!fx.grant_path().exists());
    }

    #[tokio::test]
    async fn an_unreachable_microsoft_after_a_rejected_token_is_tried_again() {
        let (fx, svc) = holding(Some("stored-refresh-SECRET")).await;
        Mock::given(method("POST"))
            .and(path(TOKEN))
            .respond_with(ResponseTemplate::new(503))
            .up_to_n_times(1)
            .mount(&fx.server)
            .await;
        fx.mount_token(granted_answer()).await;

        svc.token_rejected(generation(&svc).await);

        // Never the rejected token again.
        assert_eq!(write_error(&svc).await, WriteTokenError::Unavailable);
        assert_eq!(status(&svc), Status::Granted);
        assert!(fx.grant_path().exists());
        assert!(svc.write_token().await.is_ok());
        assert!(svc.write_token().await.is_ok());
        assert_eq!(fx.requests_to(TOKEN).await, 2);
    }

    /// A service whose first grant, the returned generation, has been turned off
    /// and replaced by a new consent.
    async fn consented_twice() -> (Fx, Arc<FredWriteConsent>, u64) {
        let (fx, svc) = holding(Some("stored-refresh-SECRET")).await;
        fx.mount_sign_in(granted_answer()).await;
        let first = generation(&svc).await;
        svc.turn_off();
        svc.enable().await;
        settled(&svc).await;
        assert_ne!(generation(&svc).await, first);
        (fx, svc, first)
    }

    #[tokio::test]
    async fn a_rejection_of_an_earlier_grants_token_does_nothing() {
        let (fx, svc, first) = consented_twice().await;
        let asked = fx.requests_to(TOKEN).await;

        svc.token_rejected(first);

        assert!(svc.write_token().await.is_ok());
        assert_eq!(fx.requests_to(TOKEN).await, asked);
        assert_eq!(status(&svc), Status::Granted);
    }

    // ── Permission lost ──────────────────────────────────────────────────────

    #[tokio::test]
    async fn losing_the_permission_drops_the_grant_and_asks_for_consent_again() {
        let fx = Fx::new().await;
        fx.store_grant(3600, Some("stored-refresh-SECRET"), WRITE_SCOPE);
        let svc = fx.service().await;

        svc.permission_lost(generation(&svc).await);

        assert_eq!(status(&svc), Status::NeedsConsent);
        assert!(!fx.grant_path().exists());
        assert_eq!(write_error(&svc).await, WriteTokenError::NotGranted);
    }

    #[tokio::test]
    async fn a_permission_lost_on_an_earlier_grant_leaves_the_new_one_in_place() {
        let (fx, svc, first) = consented_twice().await;

        svc.permission_lost(first);

        assert_eq!(status(&svc), Status::Granted);
        assert!(fx.grant_path().exists());

        svc.permission_lost(generation(&svc).await);

        assert_eq!(status(&svc), Status::NeedsConsent);
        assert!(!fx.grant_path().exists());
    }

    #[tokio::test]
    async fn losing_a_permission_that_was_never_granted_leaves_a_waiting_sign_in_alone() {
        let fx = Fx::new().await;
        fx.mount_sign_in(granted_answer().set_delay(Duration::from_millis(200)))
            .await;
        let svc = fx.service().await;
        svc.enable().await;

        svc.permission_lost(0);
        assert_eq!(user_code(&svc).as_deref(), Some("ABCD-1234"));

        settled(&svc).await;
        assert_eq!(status(&svc), Status::Granted);
    }

    // ── Wire shapes and the process slot ─────────────────────────────────────

    #[test]
    fn state_serialises_with_snake_case_status_and_omits_empty_fields() {
        for (status, name) in [
            (Status::Off, "off"),
            (Status::NeedsConsent, "needs_consent"),
            (Status::Granted, "granted"),
            (Status::Declined, "declined"),
            (Status::AdminApprovalRequired, "admin_approval_required"),
        ] {
            let state = FredArchiveConsentState {
                status,
                prompt: None,
                message: None,
            };
            assert_eq!(
                serde_json::to_value(&state).unwrap(),
                json!({ "status": name })
            );
        }
    }

    #[test]
    fn actions_are_read_from_snake_case() {
        let enable: FredArchiveConsentAction = serde_json::from_value(json!("enable")).unwrap();
        let off: FredArchiveConsentAction = serde_json::from_value(json!("turn_off")).unwrap();
        assert!(matches!(enable, FredArchiveConsentAction::Enable));
        assert!(matches!(off, FredArchiveConsentAction::TurnOff));
    }

    #[tokio::test]
    async fn the_installed_service_is_the_one_handed_back() {
        let fx = Fx::new().await;
        let svc = fx.service().await;
        install_fred_write_consent(svc.clone());
        let got = fred_write_consent_service().expect("installed service");
        assert!(Arc::ptr_eq(&got, &svc));
    }
}
