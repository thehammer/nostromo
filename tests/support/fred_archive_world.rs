//! What `nostromd` assembles for archiving Fred mail, in process, against a
//! fake Graph: the real Graph client, write consent, mailbox source with its
//! archive overlay, archive service and IPC server. A [`FakePeerVerifier`]
//! makes every Unix connection the operator app, unless the test passes its own
//! in [`WorldOptions`] to [`FredArchiveWorld::build_with`].
//!
//! The one piece that is not the real thing is the Fred broadcaster, which is
//! private to the `nostromd` binary: the world forwards `FredState` itself, the
//! way `build_fred_state` builds it. `nostromd` also puts the archive service's
//! rows in `FredState.archive`; the world does so only with
//! [`WorldOptions::archive_rows`], so that other tests can search whole frames
//! for a message id.
//!
//! The archive service and `HOME` are process-wide, so every world holds a lock
//! for its lifetime. `HOME` and the activity log point into the world's temp
//! directory and are deliberately never restored: a lingering task must not see
//! the real ones.
//!
//! Include with `#[path]`, after `fake_graph.rs`:
//! `mod fake_graph; mod fred_archive_world;` in the test crate root.
#![allow(dead_code)]

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{SecondsFormat, Utc};
use nostromo::config::Config;
use nostromo::data::fred_archive::{self, ArchiveDeps, ArchiveTiming};
use nostromo::data::fred_archive_overlay::ArchiveOverlay;
use nostromo::data::fred_mailbox::MailboxSnapshot;
use nostromo::data::fred_mailbox_native::{FredMailboxNativeSource, FredTiming};
use nostromo::data::fred_needs_you::{self, Freshness, SourceInputs, WakeFlags};
use nostromo::data::fred_statusline::StatuslineRefresher;
use nostromo::data::fred_write_consent::FredWriteConsent;
use nostromo::data::graph_client::{GraphClient, GraphOptions};
use nostromo::ipc::{
    codec::{read_frame, write_frame},
    decisions::DecisionRegistry,
    fred_archive_verbs::{install_fred_archive_service, FredArchiveMessageId, FredArchiveRow},
    peer_verify::testing::FakePeerVerifier,
    protocol::{ClientMsg, ServerMsg, Topic, PROTOCOL_VERSION},
    server::Server,
    SessionManager,
};
use nostromo::model::activity::ACTIVITY_PATH_ENV;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::unix::OwnedWriteHalf;
use tokio::net::UnixStream;
use tokio::sync::{mpsc, watch};
use wiremock::matchers::{method, path};
use wiremock::{Mock, Request, ResponseTemplate};

use crate::fake_graph::{FakeGraph, FakeMail, Folder};

const DELTA: &str = "/me/mailFolders/inbox/messages/delta";
const INBOX: &str = "/me/mailFolders/inbox";
const POLL: Duration = Duration::from_millis(200);
pub const WAIT: Duration = Duration::from_secs(10);

static WORLD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// What both Inbox reads answer besides the fake's own messages.
#[derive(Default)]
struct Reads {
    /// Unread messages beyond the listed window.
    elsewhere: u64,
    /// While set, the listing and the count both reads keep answering.
    frozen: Option<(Vec<FakeMail>, u64)>,
    /// Every id ever listed, to report the ones that have left.
    listed: BTreeSet<String>,
}

fn unread(mail: &[FakeMail], elsewhere: u64) -> u64 {
    mail.iter().filter(|m| !m.is_read).count() as u64 + elsewhere
}

fn listing_item(m: &FakeMail) -> Value {
    json!({
        "id": m.id,
        "subject": m.subject,
        "isRead": m.is_read,
        "receivedDateTime": m.received.to_rfc3339_opts(SecondsFormat::Secs, true),
        "from": {"emailAddress": {"name": m.sender, "address": m.sender}},
    })
}

/// Nostromo's own write grant, as the world finds it on disk.
pub enum WriteGrant {
    /// No write grant: only the read token.
    None,
    /// A grant whose access token is good for an hour.
    Present,
    /// A grant whose access token has this many seconds left; negative for one
    /// already expired.
    ExpiresIn(i64),
}

/// What a test may change about the world.
pub struct WorldOptions {
    pub timing: ArchiveTiming,
    /// The verdict on each Unix connection.
    pub verifier: FakePeerVerifier,
    pub write_grant: WriteGrant,
    /// Carry the archive rows in `FredState.archive`, as `nostromd` does.
    pub archive_rows: bool,
}

impl Default for WorldOptions {
    fn default() -> Self {
        Self {
            timing: ArchiveTiming::default(),
            verifier: FakePeerVerifier::always_app(),
            write_grant: WriteGrant::Present,
            archive_rows: false,
        }
    }
}

pub struct FredArchiveWorld {
    pub fake: FakeGraph,
    server: Server,
    reads: Arc<Mutex<Reads>>,
    delta_reads: Arc<AtomicUsize>,
    count_reads: Arc<AtomicUsize>,
    inbox: Box<dyn Fn() -> Vec<FakeMail> + Send + Sync>,
    config: Config,
    forwarder: tokio::task::JoinHandle<()>,
    tcp_addr: SocketAddr,
    dir: TempDir,
    _lock: tokio::sync::MutexGuard<'static, ()>,
}

impl Drop for FredArchiveWorld {
    fn drop(&mut self) {
        self.forwarder.abort();
        install_fred_archive_service(None);
    }
}

impl FredArchiveWorld {
    /// Build the world on `fake` (already seeded), with `elsewhere` further
    /// unread messages beyond the ones listed.
    pub async fn build(fake: FakeGraph, elsewhere: u64) -> Self {
        Self::build_with(fake, elsewhere, WorldOptions::default()).await
    }

    /// [`build`](Self::build) with `options`.
    pub async fn build_with(fake: FakeGraph, elsewhere: u64, options: WorldOptions) -> Self {
        let lock = WORLD_LOCK.lock().await;
        let dir = TempDir::new().expect("tempdir");
        std::env::set_var("HOME", dir.path());
        std::env::set_var(ACTIVITY_PATH_ENV, dir.path().join("activity.jsonl"));

        let reads = Arc::new(Mutex::new(Reads {
            elsewhere,
            ..Reads::default()
        }));
        let delta_reads = Arc::new(AtomicUsize::new(0));
        let count_reads = Arc::new(AtomicUsize::new(0));
        let inbox = fake.inbox_reader();

        let (state, live, served) = (reads.clone(), inbox.clone(), delta_reads.clone());
        let delta_link = format!("{}{DELTA}?$deltatoken=d", fake.uri());
        Mock::given(method("GET"))
            .and(path(DELTA))
            .respond_with(move |_: &Request| {
                let mut r = state.lock().unwrap();
                let mail = r.frozen.as_ref().map_or_else(&live, |f| f.0.clone());
                let now: BTreeSet<String> = mail.iter().map(|m| m.id.clone()).collect();
                let mut value: Vec<Value> = mail.iter().map(listing_item).collect();
                value.extend(
                    r.listed
                        .difference(&now)
                        .map(|id| json!({"id": id, "@removed": {"reason": "deleted"}})),
                );
                r.listed.extend(now);
                served.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200)
                    .set_body_json(json!({"value": value, "@odata.deltaLink": delta_link}))
            })
            .mount(fake.server())
            .await;

        let (state, live, served) = (reads.clone(), inbox.clone(), count_reads.clone());
        Mock::given(method("GET"))
            .and(path(INBOX))
            .respond_with(move |_: &Request| {
                let r = state.lock().unwrap();
                let count = r
                    .frozen
                    .as_ref()
                    .map_or_else(|| unread(&live(), r.elsewhere), |f| f.1);
                served.fetch_add(1, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(json!({"unreadItemCount": count}))
            })
            .mount(fake.server())
            .await;

        let expires_at = Utc::now().timestamp() + 3600;
        let token_cache = dir.path().join("graph-token.json");
        let grant_path = dir.path().join("graph-write-token.json");
        let read_token = json!({
            "access_token": "fake-at",
            "refresh_token": "fake-rt",
            "expires_at": expires_at,
        });
        std::fs::write(&token_cache, read_token.to_string()).unwrap();
        let grant_expires_in = match options.write_grant {
            WriteGrant::None => None,
            WriteGrant::Present => Some(3600),
            WriteGrant::ExpiresIn(seconds) => Some(seconds),
        };
        if let Some(seconds) = grant_expires_in {
            let grant = json!({
                "access_token": "fake-write-at",
                "refresh_token": "fake-write-rt",
                "expires_at": Utc::now().timestamp() + seconds,
                "scope": "Mail.ReadWrite Mail.Read Calendars.Read",
            });
            std::fs::write(&grant_path, grant.to_string()).unwrap();
        }
        let fred_dir = dir.path().join("fred");
        std::fs::create_dir_all(&fred_dir).unwrap();
        let config = Config {
            graph_client_id: Some("test-client".into()),
            graph_token_cache: Some(token_cache.clone()),
            fred_state: Some(fred_dir),
            ..Default::default()
        };
        let client = GraphClient::with_options(
            "test-client".into(),
            "common".into(),
            token_cache,
            GraphOptions {
                graph_base: fake.uri(),
                login_base: fake.uri(),
                use_m365_cli: false,
                ..GraphOptions::default()
            },
        )
        .await
        .expect("graph client builds");

        let consent = Arc::new(FredWriteConsent::with_client(client.clone(), grant_path));
        let overlay = ArchiveOverlay::new();
        let mailbox = FredMailboxNativeSource::spawn_with_overlay(
            client.clone(),
            config.clone(),
            FredTiming {
                mailbox_poll: POLL,
                unread_count_ttl: POLL,
                ..FredTiming::default()
            },
            overlay.clone(),
        );
        let archive = fred_archive::install(ArchiveDeps {
            config: config.clone(),
            client: Some(client),
            tokens: consent.clone(),
            overlay,
            statusline: StatuslineRefresher::default(),
            activity_log: dir.path().join("activity.jsonl"),
            timing: options.timing,
        });

        let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            dir.path().join("sessions.json"),
        )));
        let decisions = Arc::new(Mutex::new(DecisionRegistry::new()));
        let server = Server::bind(
            &dir.path().join("s"),
            Arc::clone(&session_mgr),
            dir.path().join("perri-state"),
            Arc::clone(&decisions),
            Arc::new(options.verifier),
            false,
            nostromo::terminal::TerminalManager::in_memory(),
        )
        .expect("bind unix socket");
        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind tcp listener");
        let tcp_addr = tcp.local_addr().expect("tcp local addr");
        server.bind_tcp(tcp, session_mgr, dir.path().join("perri-state"), decisions);

        let rows = options.archive_rows.then(|| archive.subscribe());
        let forwarder = tokio::spawn(forward(server.tx.clone(), mailbox, consent, rows));

        Self {
            fake,
            server,
            reads,
            delta_reads,
            count_reads,
            inbox: Box::new(inbox),
            config,
            forwarder,
            tcp_addr,
            dir,
            _lock: lock,
        }
    }

    pub fn socket_path(&self) -> PathBuf {
        self.dir.path().join("s")
    }

    pub fn tcp_addr(&self) -> SocketAddr {
        self.tcp_addr
    }

    /// A new connection from the operator app, subscribed to Fred.
    pub async fn connect_app(&self) -> App {
        let mut stream = UnixStream::connect(self.socket_path())
            .await
            .expect("unix connect");
        send(
            &mut stream,
            &ClientMsg::Hello {
                capabilities: Vec::new(),
                client_id: "fred-archive-world".into(),
                protocol_version: PROTOCOL_VERSION,
                client_kind: Some("mac_app".into()),
                client_build: None,
                role: None,
            },
        )
        .await;
        let nonce = match recv(&mut stream).await {
            Some(ServerMsg::Welcome { operator_nonce, .. }) => {
                operator_nonce.expect("the operator app's Welcome carries a nonce")
            }
            other => panic!("expected a Welcome, got {other:?}"),
        };
        send(
            &mut stream,
            &ClientMsg::Subscribe {
                topics: vec![Topic::Fred],
                renders_decisions: false,
                renders_approvals: false,
                capabilities: vec![],
                operator_nonce: None,
                resume: Default::default(),
                seq_epoch: None,
            },
        )
        .await;

        let (mut read, write) = stream.into_split();
        let (tx, frames) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Some(msg) = recv(&mut read).await {
                if tx.send(msg).is_err() {
                    break;
                }
            }
        });
        App {
            write,
            frames,
            nonce,
            log: Vec::new(),
        }
    }

    /// Wake the mailbox source now, through its dirty file.
    pub fn trigger_poll(&self) {
        std::fs::write(self.config.fred_state_dir().join("mailbox.dirty"), "").unwrap();
    }

    /// From now on both Inbox reads keep answering what they would now.
    pub fn freeze_reads(&self) {
        let mail = (self.inbox)();
        let mut r = self.reads.lock().unwrap();
        let count = unread(&mail, r.elsewhere);
        r.frozen = Some((mail, count));
    }

    pub fn thaw_reads(&self) {
        self.reads.lock().unwrap().frozen = None;
    }

    pub fn set_elsewhere(&self, elsewhere: u64) {
        self.reads.lock().unwrap().elsewhere = elsewhere;
    }

    /// The unread count the fake itself holds (ignoring any freeze).
    pub fn fake_unread(&self) -> usize {
        let elsewhere = self.reads.lock().unwrap().elsewhere;
        unread(&(self.inbox)(), elsewhere) as usize
    }

    /// Wait until `more` further listing reads and count reads have been served.
    pub async fn wait_for_reads(&self, more: usize) {
        let delta = self.delta_reads.load(Ordering::SeqCst) + more;
        let count = self.count_reads.load(Ordering::SeqCst) + more;
        tokio::time::timeout(WAIT, async {
            while self.delta_reads.load(Ordering::SeqCst) < delta
                || self.count_reads.load(Ordering::SeqCst) < count
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the source stopped reading");
    }

    /// Every move the fake has received, as `(message id, destination)`. Panics
    /// on any other Graph write.
    pub async fn moves(&self) -> Vec<(String, String)> {
        self.fake
            .graph_writes()
            .await
            .into_iter()
            .map(|w| {
                let id = w
                    .path
                    .strip_prefix("/me/messages/")
                    .and_then(|p| p.strip_suffix("/move"))
                    .unwrap_or_else(|| panic!("a Graph write that is not a move: {w:?}"));
                let body: Value = serde_json::from_str(&w.body).expect("a JSON move body");
                let to = body["destinationId"].as_str().expect("a destination");
                (id.to_owned(), to.to_owned())
            })
            .collect()
    }

    pub fn folder_of(&self, seed_id: &str) -> Folder {
        self.fake.folder_of(seed_id)
    }
}

/// What `run_fred_broadcaster` does: a `fred_state` frame on every change of
/// the mailbox, the consent or (when given) the archive rows.
async fn forward(
    tx: tokio::sync::broadcast::Sender<ServerMsg>,
    mut mailbox: watch::Receiver<Option<MailboxSnapshot>>,
    consent: Arc<FredWriteConsent>,
    mut rows: Option<watch::Receiver<Vec<FredArchiveRow>>>,
) {
    let mut consent = consent.subscribe();
    loop {
        let snapshot = mailbox.borrow_and_update().clone();
        let archive = consent.borrow_and_update().clone();
        if let Some(mut snapshot) = snapshot {
            let (needs_you, sources) = fred_needs_you::needs_you_with_slack(
                &SourceInputs {
                    mailbox: Some(&snapshot),
                    calendar: None,
                },
                None,
                Utc::now(),
                &WakeFlags::default(),
                &Freshness::default(),
            );
            snapshot.archive = Some(archive);
            let mut frame =
                ServerMsg::fred_state(snapshot, Default::default(), Some(needs_you), sources);
            if let (ServerMsg::FredState { archive, .. }, Some(rows)) = (&mut frame, &mut rows) {
                archive.clone_from(&rows.borrow_and_update());
            }
            let _ = tx.send(frame);
        }
        tokio::select! {
            r = mailbox.changed() => if r.is_err() { return },
            r = consent.changed() => if r.is_err() { return },
            r = async {
                match rows.as_mut() {
                    Some(rows) => rows.changed().await,
                    None => std::future::pending().await,
                }
            } => if r.is_err() { return },
        }
    }
}

/// One operator-app connection. Every frame it has taken in is kept in `log`.
pub struct App {
    write: OwnedWriteHalf,
    frames: mpsc::UnboundedReceiver<ServerMsg>,
    nonce: String,
    pub log: Vec<ServerMsg>,
}

impl App {
    /// The `operator_nonce` this connection's `Welcome` carried.
    pub fn nonce(&self) -> &str {
        &self.nonce
    }

    /// Ask to archive `message_id`, committed now.
    pub async fn archive(&mut self, request_id: &str, message_id: &str) {
        let now = Utc::now().timestamp_millis();
        self.archive_at(request_id, message_id, now).await;
    }

    /// Ask to archive `message_id`, committed at `committed_at_ms`.
    pub async fn archive_at(&mut self, request_id: &str, message_id: &str, committed_at_ms: i64) {
        let msg = ClientMsg::FredArchive {
            request_id: request_id.into(),
            message_id: FredArchiveMessageId::Valid(message_id.into()),
            committed_at_ms,
            operator_nonce: Some(self.nonce.clone()),
        };
        send(&mut self.write, &msg).await;
    }

    /// Ask to undo the archive of `message_id`.
    pub async fn undo(&mut self, request_id: &str, message_id: &str) {
        let now = Utc::now().timestamp_millis();
        self.undo_at(request_id, message_id, now).await;
    }

    /// Ask to undo, as requested at `requested_at_ms`.
    pub async fn undo_at(&mut self, request_id: &str, message_id: &str, requested_at_ms: i64) {
        let msg = ClientMsg::FredUndoArchive {
            request_id: request_id.into(),
            message_id: FredArchiveMessageId::Valid(message_id.into()),
            requested_at_ms,
            operator_nonce: Some(self.nonce.clone()),
        };
        send(&mut self.write, &msg).await;
    }

    /// Take in frames that have already arrived.
    pub fn drain(&mut self) {
        while let Ok(msg) = self.frames.try_recv() {
            self.log.push(msg);
        }
    }

    /// Read on until a frame satisfies `cond`, and return it.
    pub async fn wait_for(&mut self, what: &str, cond: impl Fn(&ServerMsg) -> bool) -> ServerMsg {
        let found = tokio::time::timeout(WAIT, async {
            loop {
                let msg = self.frames.recv().await.expect("the daemon hung up");
                self.log.push(msg.clone());
                if cond(&msg) {
                    return msg;
                }
            }
        })
        .await;
        found.unwrap_or_else(|_| {
            panic!(
                "timed out waiting for {what}; last frame: {:?}",
                self.log.last()
            )
        })
    }

    /// Read on until a `FredState` satisfies `cond`.
    pub async fn wait_state(
        &mut self,
        what: &str,
        cond: impl Fn(&ServerMsg, &MailboxSnapshot) -> bool,
    ) -> ServerMsg {
        self.wait_for(what, |msg| match msg {
            ServerMsg::FredState { mailbox, .. } => cond(msg, mailbox),
            _ => false,
        })
        .await
    }
}

async fn send<W: tokio::io::AsyncWrite + Unpin>(stream: &mut W, msg: &ClientMsg) {
    write_frame(stream, &serde_json::to_vec(msg).unwrap())
        .await
        .expect("write frame");
}

/// `None` once the connection is gone.
async fn recv<R: tokio::io::AsyncRead + Unpin>(stream: &mut R) -> Option<ServerMsg> {
    let bytes = read_frame(stream).await.ok()?;
    Some(serde_json::from_slice(&bytes).expect("a server frame"))
}
