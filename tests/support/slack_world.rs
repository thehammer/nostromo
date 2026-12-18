//! A Slack service around a fake Slack, for the tests of Slack on the wire.
//!
//! One `SlackWorld` is what `nostromd` builds in `start_slack`: a credential
//! store, a client factory aimed at the fake, the Slack source spawned under its
//! supervisor on a **manual clock**, and a `SlackService` installed process-wide
//! (what the wire verbs and the Fred agent's read tools reach). Nothing here
//! touches the real Slack, the Keychain or `~/.nostromo`.
//!
//! The service is process-wide, so every world holds a lock for its lifetime:
//! tests in one binary that install a service run one at a time.
//!
//! The manual clock cannot wake a sleeping engine by itself. A test that moves
//! the clock ([`SlackWorld::advance`]) also nudges the engine with a refresh
//! command, so "within a minute" is a statement about the engine's clock and
//! never about the wall clock.
//!
//! Include with `#[path]`, after `fake_slack.rs` and `slack_source_rig.rs`:
//! `mod fake_slack; mod rig; mod world;` in the test crate root.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use nostromo::data::fred_needs_you::FredSourceState;
use nostromo::data::power_source::PowerSource;
use nostromo::data::slack::credentials::{
    MemoryStore, SlackCredentialStore, SlackCredentials, SlackSecret, StoreError,
};
use nostromo::data::slack::limiter::Clock;
use nostromo::data::slack::service::{install_slack_service, LiveSettings, SlackService};
use nostromo::data::slack::source::{
    RefreshReason, SlackCommand, SlackConfig, SlackSource, SlackView,
};
use nostromo::data::slack::wire::SlackHosting;
use nostromo::ipc::protocol::ServerMsg;
use nostromo::ipc::slack_verbs::state_frame;
use tokio::sync::{broadcast, mpsc};

use crate::fake_slack::{ConvKind, FakeMessage, FakeSlack, FakeUserGroup};
use crate::rig::{factory, msg, seed, ts};

/// Obviously fake, and each carries the marker the privacy test searches for.
pub const FAKE_USER_TOKEN: &str = "xoxp-FAKE-SECRET-MARKER-USER-TOKEN";
pub const FAKE_APP_TOKEN: &str = "xapp-FAKE-SECRET-MARKER-APP-TOKEN";

static SERVICE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A store whose `save` can be made to fail the way a refused Keychain prompt
/// does. Everything else is a `MemoryStore`.
pub struct TestStore {
    inner: MemoryStore,
    deny_save: bool,
}

impl TestStore {
    pub fn new(deny_save: bool) -> Arc<Self> {
        Arc::new(Self {
            inner: MemoryStore::new(),
            deny_save,
        })
    }

    /// What is stored right now.
    pub fn saved(&self) -> Option<SlackCredentials> {
        self.inner.load().expect("a memory store loads")
    }
}

impl SlackCredentialStore for TestStore {
    fn load(&self) -> Result<Option<SlackCredentials>, StoreError> {
        self.inner.load()
    }
    fn save(&self, creds: &SlackCredentials) -> Result<(), StoreError> {
        if self.deny_save {
            return Err(StoreError::Denied);
        }
        self.inner.save(creds)
    }
    fn delete(&self) -> Result<(), StoreError> {
        self.inner.delete()
    }
}

/// How the daemon stands on holding Slack, and what is already in the store.
pub struct Setup {
    pub hosting: SlackHosting,
    /// A sign-in is already stored (the source loads it and catches up).
    pub signed_in: bool,
    pub deny_save: bool,
    /// The service also runs the live channel (Socket Mode), on the world's
    /// manual clock with loopback `ws://` allowed (what `start_slack` does with
    /// the production clock).
    pub live: bool,
}

impl Setup {
    /// This Mac holds Slack and nobody has signed in yet.
    pub fn here() -> Self {
        Self {
            hosting: SlackHosting::Here,
            signed_in: false,
            deny_save: false,
            live: false,
        }
    }

    /// This Mac holds Slack and the person is already signed in.
    pub fn signed_in() -> Self {
        Self {
            signed_in: true,
            ..Self::here()
        }
    }

    pub fn live(mut self) -> Self {
        self.live = true;
        self
    }

    pub fn deny_save(mut self) -> Self {
        self.deny_save = true;
        self
    }

    pub fn elsewhere(host: &str) -> Self {
        Self {
            hosting: SlackHosting::Elsewhere(host.into()),
            ..Self::here()
        }
    }

    pub fn unsupported() -> Self {
        Self {
            hosting: SlackHosting::Unsupported,
            ..Self::here()
        }
    }
}

pub struct SlackWorld {
    pub fake: FakeSlack,
    pub store: Arc<TestStore>,
    pub service: Arc<SlackService>,
    pub clock: Clock,
    cmd: Option<mpsc::Sender<SlackCommand>>,
    forwarder: Option<tokio::task::JoinHandle<()>>,
    _lock: tokio::sync::MutexGuard<'static, ()>,
}

impl Drop for SlackWorld {
    fn drop(&mut self) {
        if let Some(f) = self.forwarder.take() {
            f.abort();
        }
        install_slack_service(None);
    }
}

pub fn stored_credentials() -> SlackCredentials {
    SlackCredentials {
        user_token: SlackSecret::new(FAKE_USER_TOKEN.into()),
        app_token: Some(SlackSecret::new(FAKE_APP_TOKEN.into())),
        team_id: "T0FAKE".into(),
        user_id: "U0ME".into(),
    }
}

/// A DM and a channel, each with one unread item that needs him (the same
/// shape `tests/slack_source.rs` starts from), and a second person.
pub fn seed_unread_pair(fake: &FakeSlack) {
    fake.with(|w| {
        w.users.push(("U0OTHER".into(), "Olive Other".into()));
        w.usergroups.push(FakeUserGroup {
            id: "S0GRP".into(),
            handle: "oncall".into(),
            users: vec!["U0ME".into()],
        });
    });
    seed(
        fake,
        "D1",
        ConvKind::Im,
        "",
        vec![msg(1, "U0PEER", "read"), msg(2, "U0PEER", "please look")],
        &ts(1),
    );
    seed(
        fake,
        "C1",
        ConvKind::Public,
        "general",
        vec![
            msg(1, "U0PEER", "read"),
            msg(2, "U0PEER", "hey <@U0ME> ping"),
        ],
        &ts(1),
    );
}

impl SlackWorld {
    /// Build the world on `fake` (already seeded). The fake's tokens become the
    /// `FAKE_*` ones, so a sign-in with them passes `auth.test`.
    pub async fn build(fake: FakeSlack, setup: Setup) -> SlackWorld {
        let lock = SERVICE_LOCK.lock().await;
        fake.with(|w| {
            w.user_token = FAKE_USER_TOKEN.into();
            w.app_token = FAKE_APP_TOKEN.into();
        });
        let clock = Clock::manual();
        let store = TestStore::new(setup.deny_save);
        if setup.signed_in {
            store.inner.save(&stored_credentials()).unwrap();
        }
        let dyn_store: Arc<dyn SlackCredentialStore> = store.clone();
        let make = factory(fake.base_url(), clock.clone());
        let handle = (setup.hosting == SlackHosting::Here).then(|| {
            let mut cfg = SlackConfig::new(clock.clone());
            cfg.power = PowerSource::fixed(false).0;
            SlackSource::spawn(dyn_store.clone(), make.clone(), cfg)
        });
        let cmd = handle.as_ref().map(|h| h.cmd.clone());
        let live = setup.live.then(|| {
            let mut settings = LiveSettings::new(clock.clone(), None);
            settings.timing.jitter = 0.0;
            settings.timing.allow_loopback_ws = true;
            settings
        });
        let service = SlackService::with_live(setup.hosting, dyn_store, make, handle, live);
        install_slack_service(Some(service.clone()));
        SlackWorld {
            fake,
            store,
            service,
            clock,
            cmd,
            forwarder: None,
            _lock: lock,
        }
    }

    /// What `run_fred_broadcaster` does with Slack: a `slack_state` frame at the
    /// start and on every change of the source's view, onto the server's
    /// broadcast channel (which retains the latest for late subscribers).
    pub fn forward_state_to(&mut self, tx: broadcast::Sender<ServerMsg>) {
        let service = self.service.clone();
        let mut rx = service.view_rx();
        self.forwarder = Some(tokio::spawn(async move {
            loop {
                let _ = tx.send(state_frame(service.state()));
                if rx.changed().await.is_err() {
                    return;
                }
            }
        }));
    }

    pub fn state(&self) -> FredSourceState {
        self.service.state().status.state
    }

    /// Wait (bounded, real time) until the source's view satisfies `cond`.
    pub async fn wait_view(&self, what: &str, cond: impl Fn(&SlackView) -> bool) {
        let mut rx = self.service.view_rx();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if cond(&rx.borrow_and_update()) {
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, rx.changed()).await {
                Ok(Ok(())) => {}
                _ => panic!(
                    "timed out waiting for {what}; the source is {:?}",
                    rx.borrow().input.status.state
                ),
            }
        }
    }

    /// Wait until the first full read of Slack is done.
    pub async fn settled(&self) {
        self.wait_view("the first check", |v| {
            matches!(
                v.input.status.state,
                FredSourceState::Checked | FredSourceState::Live
            )
        })
        .await;
    }

    /// Move the engine's clock forward and wake it (a tick is then due).
    pub async fn advance(&self, secs: u64) {
        self.clock.advance(Duration::from_secs(secs));
        let cmd = self.cmd.as_ref().expect("this world runs the source");
        cmd.send(SlackCommand::Refresh(RefreshReason::Opened))
            .await
            .expect("the source is alive");
    }

    /// Every request the fake has seen, summed over every method.
    pub fn requests_seen(&self) -> usize {
        crate::rig::total_requests(&self.fake)
    }

    pub fn needs_you_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .service
            .needs_you_input()
            .rows
            .iter()
            .map(|r| r.id.clone())
            .collect();
        ids.sort();
        ids
    }
}

/// A message of Slack text for the fake, from `U0PEER`, at `n` seconds.
pub fn fake_msg(n: u64, text: &str) -> FakeMessage {
    msg(n, "U0PEER", text)
}
