//! What the daemon does for the Slack verbs on the wire and for the Fred
//! agent's read tools: sign in, sign out, mark read, read a conversation.
//!
//! One [`SlackService`] per daemon, installed process-wide like the other Fred
//! services. It never logs a token, a name or a text: refusals are the closed
//! [`SlackRefusal`] words, and the only extra a refusal carries is scope names
//! (not secret).

use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot, watch};

use super::client::{check_s1_scopes, SlackMethod};
use super::credentials::{
    run_blocking, SlackCredentialStore, SlackCredentials, StoreError, KEYCHAIN_TIMEOUT,
};
use super::error::SlackError;
use super::limiter::Clock;
use super::model::Ts;
use super::socket::{start_live_with, LiveChannel, SocketTiming};
use super::source::{ClientFactory, MarkError, SlackCommand, SlackHandle, SlackView, MESSAGES_MAX};
use super::wire::{
    state_body, SignInToken, SlackHosting, SlackMessageWire, SlackRefusal, SlackStateBody,
};
use crate::data::fred_needs_you::{FredSourceKind, FredSourceState, FredSourceStatus};

/// Longest a command waits for the source's answer.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(45);

/// A verb's answer: ok, or a closed reason (with scope names for the two
/// scope refusals).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackOutcome {
    pub reason: Option<SlackRefusal>,
    pub scopes: Vec<String>,
}

impl SlackOutcome {
    pub fn ok() -> Self {
        Self {
            reason: None,
            scopes: Vec::new(),
        }
    }

    pub fn refused(reason: SlackRefusal) -> Self {
        Self {
            reason: Some(reason),
            scopes: Vec::new(),
        }
    }

    pub fn is_ok(&self) -> bool {
        self.reason.is_none()
    }
}

/// A conversation read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConversationRead {
    Messages {
        messages: Vec<SlackMessageWire>,
        has_more: bool,
        newest_shown: Option<Ts>,
    },
    Refused(SlackRefusal),
}

/// What the live channel (Socket Mode) is started with: the clock it paces
/// itself by, the wake signal and its timing. Production passes
/// [`LiveSettings::new`]; tests give a manual clock and a short timing.
pub struct LiveSettings {
    pub clock: Clock,
    pub wake: Option<watch::Receiver<u64>>,
    pub timing: SocketTiming,
}

impl LiveSettings {
    pub fn new(clock: Clock, wake: Option<watch::Receiver<u64>>) -> Self {
        Self {
            clock,
            wake,
            timing: SocketTiming::default(),
        }
    }
}

pub struct SlackService {
    hosting: SlackHosting,
    store: Arc<dyn SlackCredentialStore>,
    factory: ClientFactory,
    cmd: Option<mpsc::Sender<SlackCommand>>,
    rx: watch::Receiver<SlackView>,
    /// The live channel, when one runs. Declared before `handle` so it is
    /// dropped first: the channel never outlives the source.
    live: tokio::sync::Mutex<Option<LiveChannel>>,
    live_settings: Option<LiveSettings>,
    /// Keeps the engine alive (dropping the handle stops it).
    handle: Option<SlackHandle>,
    /// A host without a source keeps its (never updated) view channel open.
    _idle: Option<watch::Sender<SlackView>>,
}

impl SlackService {
    /// `handle` is the running source on a host that holds Slack; `None` on a
    /// host that does not (its state then says why, from `hosting`).
    pub fn new(
        hosting: SlackHosting,
        store: Arc<dyn SlackCredentialStore>,
        factory: ClientFactory,
        handle: Option<SlackHandle>,
    ) -> Arc<Self> {
        Self::with_live(hosting, store, factory, handle, None)
    }

    /// [`SlackService::new`] that also runs the live channel (see
    /// [`SlackService::restart_live`]) when `live` is given.
    pub fn with_live(
        hosting: SlackHosting,
        store: Arc<dyn SlackCredentialStore>,
        factory: ClientFactory,
        handle: Option<SlackHandle>,
        live: Option<LiveSettings>,
    ) -> Arc<Self> {
        let (cmd, rx, idle) = match &handle {
            Some(h) => (Some(h.cmd.clone()), h.rx.clone(), None),
            None => {
                let (tx, rx) = watch::channel(idle_view());
                (None, rx, Some(tx))
            }
        };
        Arc::new(Self {
            hosting,
            store,
            factory,
            cmd,
            rx,
            live: tokio::sync::Mutex::new(None),
            live_settings: live,
            handle,
            _idle: idle,
        })
    }

    /// (Re)start the live channel from what the store holds now: any running
    /// channel is dropped first, then a new one starts when this host runs the
    /// source and the stored sign-in has an app token. The channel reads its
    /// app token only when it starts, so a changed sign-in needs this. Starts
    /// nothing when signed out. Calls are serialised.
    pub async fn restart_live(&self) {
        let mut slot = self.live.lock().await;
        *slot = None;
        let (Some(settings), Some(handle), SlackHosting::Here) =
            (&self.live_settings, &self.handle, &self.hosting)
        else {
            return;
        };
        let loaded = run_blocking(self.store.clone(), KEYCHAIN_TIMEOUT, |s| s.load()).await;
        let Ok(Some(creds)) = loaded else {
            return;
        };
        let client = (self.factory)(creds.clone());
        *slot = start_live_with(
            handle,
            client,
            &creds,
            settings.wake.clone(),
            settings.clock.clone(),
            settings.timing.clone(),
        );
    }

    /// Stop the live channel (no reconnect, no open connection).
    pub async fn stop_live(&self) {
        *self.live.lock().await = None;
    }

    pub fn hosting(&self) -> &SlackHosting {
        &self.hosting
    }

    /// The source's view, for the broadcaster.
    pub fn view_rx(&self) -> watch::Receiver<SlackView> {
        self.rx.clone()
    }

    /// The command channel (`None` when this host does not run Slack).
    pub fn commands(&self) -> Option<mpsc::Sender<SlackCommand>> {
        self.cmd.clone()
    }

    /// The Needs-you input right now (rows only when this host runs Slack).
    pub fn needs_you_input(&self) -> crate::data::fred_needs_you::SlackInput {
        super::wire::needs_you_input(&self.rx.borrow(), &self.hosting)
    }

    /// The `slack_state` body right now.
    pub fn state(&self) -> SlackStateBody {
        state_body(&self.rx.borrow(), &self.hosting)
    }

    fn running(&self) -> Option<&mpsc::Sender<SlackCommand>> {
        match self.hosting {
            SlackHosting::Here => self.cmd.as_ref(),
            _ => None,
        }
    }

    /// Check a token pair, save it in the Keychain and tell the source.
    pub async fn sign_in(
        &self,
        user_token: SignInToken,
        app_token: Option<SignInToken>,
    ) -> SlackOutcome {
        let Some(cmd) = self.running() else {
            return SlackOutcome::refused(SlackRefusal::UnsupportedHost);
        };
        let app_token = app_token.filter(|t| !t.expose().is_empty());
        if !user_token.expose().starts_with("xoxp-")
            || app_token
                .as_ref()
                .is_some_and(|t| !t.expose().starts_with("xapp-"))
        {
            return SlackOutcome::refused(SlackRefusal::BadTokenFormat);
        }
        let mut creds = SlackCredentials {
            user_token: user_token.into_secret(),
            app_token: app_token.map(SignInToken::into_secret),
            team_id: String::new(),
            user_id: String::new(),
        };
        let client = (self.factory)(creds.clone());
        let info = match client.auth_test().await {
            Ok(info) => info,
            Err(e) => return SlackOutcome::refused(refusal_of(&e)),
        };
        let check = check_s1_scopes(&info.scopes);
        if !check.unexpected.is_empty() {
            return SlackOutcome {
                reason: Some(SlackRefusal::UnexpectedWriteScopes),
                scopes: check.unexpected,
            };
        }
        if !check.missing.is_empty() {
            return SlackOutcome {
                reason: Some(SlackRefusal::MissingScopes),
                scopes: check.missing.iter().map(|s| (*s).to_owned()).collect(),
            };
        }
        if creds.app_token.is_some() {
            if let Err(e) = client
                .call::<serde_json::Value>(SlackMethod::AppsConnectionsOpen, &[])
                .await
            {
                return SlackOutcome::refused(refusal_of(&e));
            }
        }
        creds.team_id = info.team_id;
        creds.user_id = info.user_id;
        let saved = run_blocking(self.store.clone(), KEYCHAIN_TIMEOUT, move |s| {
            s.save(&creds)
        })
        .await;
        match saved {
            Ok(()) => {}
            Err(StoreError::Denied) => return SlackOutcome::refused(SlackRefusal::KeychainDenied),
            Err(_) => return SlackOutcome::refused(SlackRefusal::KeychainUnavailable),
        }
        match cmd.send(SlackCommand::CredentialsChanged).await {
            Ok(()) => {
                self.restart_live().await;
                SlackOutcome::ok()
            }
            Err(_) => SlackOutcome::refused(SlackRefusal::Other),
        }
    }

    /// `auth.revoke` (best effort), delete the Keychain item, forget everything.
    pub async fn sign_out(&self) -> SlackOutcome {
        let Some(cmd) = self.running() else {
            return SlackOutcome::refused(SlackRefusal::UnsupportedHost);
        };
        // Close the socket first: nothing of Slack's arrives once he asked to
        // sign out. A sign-out that fails leaves him signed in, so then the
        // channel is started again from what the store still holds.
        self.stop_live().await;
        let (tx, rx) = oneshot::channel();
        if cmd
            .send(SlackCommand::SignOut { reply: Some(tx) })
            .await
            .is_err()
        {
            self.restart_live().await;
            return SlackOutcome::refused(SlackRefusal::Other);
        }
        match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
            Ok(Ok(())) => SlackOutcome::ok(),
            _ => {
                self.restart_live().await;
                SlackOutcome::refused(SlackRefusal::Other)
            }
        }
    }

    /// Mark a conversation (or a thread) read. Only a person asks: the wire
    /// verb is the operator app's, and no tool reaches this.
    pub async fn mark_read(
        &self,
        conversation: String,
        thread_ts: Option<String>,
        up_to_ts: String,
    ) -> SlackOutcome {
        let Some(cmd) = self.running() else {
            return SlackOutcome::refused(SlackRefusal::UnsupportedHost);
        };
        let Some(up_to) = Ts::parse(&up_to_ts) else {
            return SlackOutcome::refused(SlackRefusal::Other);
        };
        let thread = match thread_ts.as_deref().map(Ts::parse) {
            Some(None) => return SlackOutcome::refused(SlackRefusal::Other),
            Some(Some(t)) => Some(t),
            None => None,
        };
        let (tx, rx) = oneshot::channel();
        let sent = cmd
            .send(SlackCommand::MarkRead {
                conversation,
                thread,
                up_to,
                reply: tx,
            })
            .await;
        if sent.is_err() {
            return SlackOutcome::refused(SlackRefusal::Other);
        }
        match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
            Ok(Ok(Ok(()))) => SlackOutcome::ok(),
            Ok(Ok(Err(e))) => SlackOutcome::refused(mark_refusal(&e)),
            _ => SlackOutcome::refused(SlackRefusal::Other),
        }
    }

    /// Messages of a conversation (or thread), oldest first, from the model.
    pub async fn read_conversation(
        &self,
        conversation: &str,
        thread_ts: Option<&str>,
        before: Option<&str>,
        limit: usize,
    ) -> ConversationRead {
        let Some(cmd) = self.running() else {
            return ConversationRead::Refused(SlackRefusal::UnsupportedHost);
        };
        let state = self.rx.borrow().input.status.state;
        if !matches!(
            state,
            FredSourceState::Live
                | FredSourceState::Checked
                | FredSourceState::CatchingUp
                | FredSourceState::LiveOff
                | FredSourceState::Stale
                | FredSourceState::RateLimited
        ) {
            return ConversationRead::Refused(SlackRefusal::NotSignedIn);
        }
        if !self
            .rx
            .borrow()
            .conversations
            .iter()
            .any(|c| c.id == conversation)
        {
            return ConversationRead::Refused(SlackRefusal::NotFound);
        }
        let parse = |s: Option<&str>| match s.map(Ts::parse) {
            Some(None) => Err(()),
            Some(Some(t)) => Ok(Some(t)),
            None => Ok(None),
        };
        let (Ok(thread), Ok(before)) = (parse(thread_ts), parse(before)) else {
            return ConversationRead::Refused(SlackRefusal::Other);
        };
        let limit = if limit == 0 { MESSAGES_MAX } else { limit }.min(MESSAGES_MAX);
        let (tx, rx) = oneshot::channel();
        let sent = cmd
            .send(SlackCommand::Conversation {
                conversation: conversation.to_owned(),
                thread,
                before,
                limit,
                reply: tx,
            })
            .await;
        if sent.is_err() {
            return ConversationRead::Refused(SlackRefusal::Other);
        }
        match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
            Ok(Ok(messages)) => ConversationRead::Messages {
                has_more: messages.len() >= limit,
                newest_shown: messages.last().map(|m| m.ts),
                messages,
            },
            _ => ConversationRead::Refused(SlackRefusal::Other),
        }
    }
}

fn refusal_of(e: &SlackError) -> SlackRefusal {
    match e {
        SlackError::Auth(_) => SlackRefusal::AuthFailed,
        SlackError::MissingScope => SlackRefusal::MissingScopes,
        SlackError::RateLimited { .. } | SlackError::Budget { .. } => SlackRefusal::RateLimited,
        SlackError::Network(_) | SlackError::Timeout | SlackError::Http(_) => SlackRefusal::Network,
        SlackError::ChannelNotFound | SlackError::ThreadNotFound | SlackError::NotInChannel => {
            SlackRefusal::NotFound
        }
        _ => SlackRefusal::Other,
    }
}

fn mark_refusal(e: &MarkError) -> SlackRefusal {
    match e {
        MarkError::Unavailable => SlackRefusal::MarkReadUnavailable,
        MarkError::NotSignedIn => SlackRefusal::NotSignedIn,
        MarkError::UnknownConversation => SlackRefusal::NotFound,
        MarkError::BeyondNewest => SlackRefusal::BeyondNewest,
        MarkError::Older => SlackRefusal::MarkReadOlder,
        MarkError::Slack(e) => refusal_of(e),
    }
}

/// What a host that does not run Slack publishes as its view.
fn idle_view() -> SlackView {
    use crate::data::fred_needs_you::SlackInput;
    SlackView {
        input: SlackInput {
            status: FredSourceStatus {
                source: FredSourceKind::Slack,
                state: FredSourceState::NotSetUp,
                checked_at: None,
                retry_at: None,
                failing_accounts: Vec::new(),
                has_data: false,
                reason: None,
            },
            rows: Vec::new(),
        },
        reason: None,
        mark_read_available: false,
        live_reason: None,
        team: None,
        me: None,
        me_user_id: None,
        conversations: Vec::new(),
    }
}

// ── the installed service ────────────────────────────────────────────────────

static SERVICE: RwLock<Option<Arc<SlackService>>> = RwLock::new(None);

/// Install (or, with `None`, remove) this daemon's Slack service.
pub fn install_slack_service(service: Option<Arc<SlackService>>) {
    *SERVICE.write().unwrap_or_else(|e| e.into_inner()) = service;
}

pub fn slack_service() -> Option<Arc<SlackService>> {
    SERVICE.read().unwrap_or_else(|e| e.into_inner()).clone()
}
