//! Fred mailbox native data source — uses Microsoft Graph `$delta` directly.
//!
//! Replaces the bash `fred-mailbox-pane --json` poller with a native Rust client
//! that calls Graph every 5 s using delta tokens for low-latency incremental
//! updates.  The public snapshot type (`MailboxSnapshot`) is identical to the
//! bash source's; downstream view code is unchanged.
//!
//! Auth flow: on first run (or after token expiry) `ensure_authed` returns a
//! `DeviceFlowPrompt` that is embedded in the snapshot so the Fred view can
//! render the sign-in prompt inline.
//!
//! Truthfulness: `unread_count` is the Inbox folder's `unreadItemCount` (what
//! Outlook shows), never the number of unread items in the fetched window, and
//! every snapshot carries a `state` so a failed fetch can never read as
//! "0 unread".

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use tokio::sync::{mpsc, watch, Mutex};
use tracing::{debug, info, warn};

use crate::{
    config::Config,
    data::{
        dirty_file,
        fred_archive_overlay::{ArchiveOverlay, RECONCILE_AFTER},
        fred_calendar::CalendarSnapshot,
        fred_detail::GraphFredDetail,
        fred_mailbox::{MailboxItem, MailboxSnapshot},
        fred_supervisor::{self, Heartbeat, LogEvery, Supervision},
        graph_client::{
            failure_class, failure_reason, io_kind, GraphClient, GraphOptions, ThrottleBackoff,
        },
        http_backoff::BACKOFF_BASE,
        work::model::SourceState,
        work::service::install_fred_detail_service,
    },
};

// ── Timing ────────────────────────────────────────────────────────────────────

/// Poll cadence of the Fred Graph sources. `Default` is production; tests
/// shorten it.
#[derive(Debug, Clone)]
pub struct FredTiming {
    /// Mailbox delta poll (also woken early by the dirty file).
    pub mailbox_poll: Duration,
    /// Calendar poll (also woken early by the dirty file; [`CALENDAR_POLL`]).
    pub calendar_poll: Duration,
    /// How long a fetched Inbox `unreadItemCount` is trusted. A delta that
    /// changed read state forces an immediate re-fetch regardless.
    pub unread_count_ttl: Duration,
    /// The zone that defines "today" for the calendar. `None` = the Mac's
    /// local zone; tests pin one.
    pub day_offset: Option<chrono::FixedOffset>,
    /// The first step of the exponential wait after a throttle without
    /// `Retry-After` (2 s in production, then 4 s, 8 s ...). Tests shorten it.
    pub backoff_base: Duration,
    /// Deadlines, watchdog and success-log timing of the poll loops.
    pub supervision: Supervision,
}

impl Default for FredTiming {
    fn default() -> Self {
        Self {
            mailbox_poll: Duration::from_secs(5),
            calendar_poll: CALENDAR_POLL,
            unread_count_ttl: Duration::from_secs(30),
            day_offset: None,
            backoff_base: BACKOFF_BASE,
            supervision: Supervision::default(),
        }
    }
}

/// How often the calendar is read: one `calendarView` per two minutes (about
/// 30 requests an hour per Microsoft account), plus immediate reads when Fred
/// is opened, on Retry and on wake.
pub const CALENDAR_POLL: Duration = Duration::from_secs(120);

/// Most items a snapshot carries (unread first, then newest). The count in
/// `unread_count` is the folder's, not this window's.
pub const MAX_SNAPSHOT_ITEMS: usize = 100;

// ── Graph message shape ───────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphMessage {
    id: String,
    subject: Option<String>,
    is_read: Option<bool>,
    received_date_time: Option<DateTime<Utc>>,
    web_link: Option<String>,
    from: Option<GraphEmailAddress>,
    #[serde(rename = "@removed")]
    removed: Option<serde_json::Value>,
}

/// A sender as a row shows it: `Name <address>`, or the address alone.
fn sender_line(from: Option<&GraphEmailAddress>) -> String {
    let part = |value: Option<&String>| value.cloned().unwrap_or_default();
    let name = part(from.and_then(|f| f.email_address.name.as_ref()));
    let address = part(from.and_then(|f| f.email_address.address.as_ref()));
    if name.is_empty() {
        address
    } else {
        format!("{name} <{address}>")
    }
}

/// An Inbox message, read only to tell whether it is one that was moved there.
/// Deliberately not `Debug`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InboxCandidate {
    id: String,
    subject: Option<String>,
    received_date_time: Option<DateTime<Utc>>,
    from: Option<GraphEmailAddress>,
}

impl InboxCandidate {
    /// The parts a row is told apart by, as [`MailboxItem`] carries them.
    pub(crate) fn into_item(self) -> MailboxItem {
        MailboxItem {
            from: sender_line(self.from.as_ref()),
            subject: self.subject.unwrap_or_default(),
            received_at: self.received_date_time,
            id: self.id,
            ..MailboxItem::default()
        }
    }
}

#[derive(Debug, Deserialize)]
struct GraphEmailAddress {
    #[serde(rename = "emailAddress")]
    email_address: GraphEmail,
}

#[derive(Debug, Deserialize)]
struct GraphEmail {
    name: Option<String>,
    address: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphMailFolder {
    unread_item_count: Option<i64>,
}

const MAILBOX_DELTA_PATH: &str =
    "/me/mailFolders/inbox/messages/delta?$top=25&$select=id,webLink,from,subject,receivedDateTime,isRead";

/// The Inbox folder itself: the only place Outlook's unread count lives.
const INBOX_FOLDER_PATH: &str = "/me/mailFolders/inbox?$select=unreadItemCount";

// ── Source ────────────────────────────────────────────────────────────────────

pub struct FredMailboxNativeSource {
    config: Config,
    timing: FredTiming,
    overlay: ArchiveOverlay,
}

/// What the poll loop itself publishes: the snapshot as Graph gave it, and when
/// the read of its unread count began.
#[derive(Clone)]
struct RawMailbox {
    snapshot: MailboxSnapshot,
    counted_at: Instant,
}

impl From<MailboxSnapshot> for RawMailbox {
    fn from(snapshot: MailboxSnapshot) -> Self {
        Self {
            snapshot,
            counted_at: Instant::now(),
        }
    }
}

/// The poller's raw channel, and the receiver that carries its snapshots as
/// `overlay` shows them. Republishes when either of the two changes.
fn overlaid(
    overlay: &ArchiveOverlay,
) -> (
    watch::Sender<Option<RawMailbox>>,
    watch::Receiver<Option<MailboxSnapshot>>,
) {
    let (raw_tx, mut raw_rx) = watch::channel::<Option<RawMailbox>>(None);
    let (tx, rx) = watch::channel(None);
    let overlay = overlay.clone();
    let mut changes = overlay.subscribe();
    tokio::spawn(async move {
        let mut open = true;
        loop {
            changes.borrow_and_update();
            let latest = raw_rx.borrow_and_update().clone();
            if let Some(raw) = latest {
                let _ = tx.send(Some(overlay.apply(&raw.snapshot, raw.counted_at)));
            }
            if !open {
                return;
            }
            tokio::select! {
                // Once the poller is gone, publish its last word and stop.
                changed = raw_rx.changed() => open = changed.is_ok(),
                Ok(()) = changes.changed() => {}
                _ = tx.closed() => return,
            }
        }
    });
    (raw_tx, rx)
}

/// The Inbox unread count and when it was last read from Graph.
#[derive(Default)]
pub(crate) struct UnreadCount {
    pub(crate) value: Option<usize>,
    /// When the last successful read began.
    pub(crate) fetched_at: Option<Instant>,
    /// Read state changed since the last successful fetch.
    pub(crate) dirty: bool,
}

impl UnreadCount {
    pub(crate) fn needs_fetch(&self, ttl: Duration) -> bool {
        self.dirty || self.value.is_none() || self.fetched_at.is_none_or(|t| t.elapsed() >= ttl)
    }
}

impl FredMailboxNativeSource {
    /// Production entry point: builds (or reuses) the process-wide Graph
    /// client from `config`, then polls.
    pub fn spawn(config: Config) -> watch::Receiver<Option<MailboxSnapshot>> {
        let overlay = ArchiveOverlay::shared();
        let (tx, rx) = overlaid(&overlay);
        let (dirty_tx, dirty_rx) = mpsc::unbounded_channel::<()>();

        let dirty_path = config.fred_state_dir().join("mailbox.dirty");
        dirty_file::spawn_watcher(dirty_path, dirty_tx);

        tokio::spawn(async move {
            let graph = match shared_graph_client_retrying(&config, "mailbox", |u| {
                let _ = tx.send(Some(MailboxSnapshot::from(u).into()));
            })
            .await
            {
                Ok(g) => g,
                Err(unavailable) => {
                    warn!(fetcher = "mailbox", "graph is not configured");
                    let _ = tx.send(Some(MailboxSnapshot::from(unavailable).into()));
                    return;
                }
            };
            // The same client serves message/event detail requests.
            install_fred_detail_service(Arc::new(GraphFredDetail::new(graph.clone())));
            let source = FredMailboxNativeSource {
                config,
                timing: FredTiming::default(),
                overlay,
            };
            source.start(graph, tx, dirty_rx);
        });

        rx
    }

    /// Poll with an explicit (usually shared) Graph client and timing.
    pub fn spawn_with(
        graph: GraphClient,
        config: Config,
        timing: FredTiming,
    ) -> watch::Receiver<Option<MailboxSnapshot>> {
        Self::spawn_with_overlay(graph, config, timing, ArchiveOverlay::shared())
    }

    /// [`spawn_with`](Self::spawn_with) with its own overlay, for tests.
    pub fn spawn_with_overlay(
        graph: GraphClient,
        config: Config,
        timing: FredTiming,
        overlay: ArchiveOverlay,
    ) -> watch::Receiver<Option<MailboxSnapshot>> {
        let (dirty_tx, dirty_rx) = mpsc::unbounded_channel::<()>();
        let dirty_path = config.fred_state_dir().join("mailbox.dirty");
        dirty_file::spawn_watcher(dirty_path, dirty_tx);
        Self::spawn_polling(graph, config, timing, overlay, dirty_rx)
    }

    /// Like [`spawn_with`](Self::spawn_with) but wakes on a caller-owned dirty
    /// channel. Merged mode needs this: the sentinel watcher deletes the file,
    /// so two watchers on one path would race.
    pub fn spawn_with_dirty(
        graph: GraphClient,
        config: Config,
        timing: FredTiming,
        dirty_rx: mpsc::UnboundedReceiver<()>,
    ) -> watch::Receiver<Option<MailboxSnapshot>> {
        Self::spawn_polling(graph, config, timing, ArchiveOverlay::shared(), dirty_rx)
    }

    /// Start polling with a ready client, publishing through `overlay`.
    fn spawn_polling(
        graph: GraphClient,
        config: Config,
        timing: FredTiming,
        overlay: ArchiveOverlay,
        dirty_rx: mpsc::UnboundedReceiver<()>,
    ) -> watch::Receiver<Option<MailboxSnapshot>> {
        let (tx, rx) = overlaid(&overlay);
        FredMailboxNativeSource {
            config,
            timing,
            overlay,
        }
        .start(graph, tx, dirty_rx);
        rx
    }

    /// Run the poll loop under the watchdog (see `fred_supervisor`). The dirty
    /// receiver and the publisher outlive a restart of the loop.
    fn start(
        self,
        graph: GraphClient,
        tx: watch::Sender<Option<RawMailbox>>,
        dirty_rx: mpsc::UnboundedReceiver<()>,
    ) {
        let poll = self.timing.mailbox_poll;
        let supervision = self.timing.supervision.clone();
        let source = Arc::new(self);
        let tx = Arc::new(tx);
        let dirty_rx = Arc::new(Mutex::new(dirty_rx));
        // Its own progress counter: the other Fred source shares this client.
        let graph = graph.with_own_progress();
        let progress = graph.progress();
        fred_supervisor::supervise_with_progress(
            "mailbox",
            poll,
            supervision,
            progress,
            move |heartbeat| {
                let (source, graph) = (source.clone(), graph.clone());
                let (tx, dirty_rx) = (tx.clone(), dirty_rx.clone());
                async move { source.run(graph, tx, dirty_rx, heartbeat).await }
            },
        );
    }

    async fn run(
        &self,
        graph: GraphClient,
        tx: Arc<watch::Sender<Option<RawMailbox>>>,
        dirty_rx: Arc<Mutex<mpsc::UnboundedReceiver<()>>>,
        heartbeat: Heartbeat,
    ) {
        let delta_file = self.delta_cache_dir().join("mailbox.delta");

        // Always start with a fresh full sync — the in-memory store is empty on
        // every launch (and on every restart of this loop), so reusing a stale
        // delta token would return 0 items. A half-done first sync cannot be
        // resumed either: its page cursor (`@odata.nextLink`) lives only in
        // `GraphClient::delta`, and the messages of the pages already read die
        // with this task, so resuming would build a store missing them. The
        // watchdog counts pages as progress, so a sync that is moving is never
        // restarted in the first place.
        let _ = std::fs::remove_file(&delta_file);

        // In-memory message store: id -> item.
        let mut store: HashMap<String, GraphMessage> = HashMap::new();
        let mut unread = UnreadCount::default();
        let mut backoff = ThrottleBackoff::with_base(self.timing.backoff_base);
        let mut success_log = LogEvery::new(self.timing.supervision.success_log_every);
        let progress = graph.progress();
        // A confirmed move asks for the unread count again. Only a read that
        // begins `RECONCILE_AFTER` later is sure to include it.
        let mut rereads = self.overlay.subscribe_rereads();
        let mut reread_until: Option<Instant> = None;

        loop {
            if rereads.has_changed().unwrap_or(false) {
                rereads.borrow_and_update();
                unread.dirty = true;
                reread_until = Some(Instant::now() + RECONCILE_AFTER);
            }
            let (previous, previous_counted_at) = tx
                .borrow()
                .clone()
                .map(|raw| (raw.snapshot, raw.counted_at))
                .unzip();
            let outcome = fred_supervisor::within_deadline(
                self.timing.supervision.iteration_timeout,
                &progress,
                self.refresh(
                    &graph,
                    &delta_file,
                    &mut store,
                    &mut unread,
                    &mut backoff,
                    previous.as_ref(),
                ),
            )
            .await;
            let (next, throttled_for) = outcome.unwrap_or_else(|_| {
                warn!(fetcher = "mailbox", "fetch iteration exceeded its deadline");
                (
                    MailboxSnapshot::failed(
                        previous.as_ref(),
                        "Mail fetch timed out: could not reach Microsoft Graph".to_owned(),
                    ),
                    None,
                )
            });
            if matches!(next.state, SourceState::Fresh | SourceState::Empty) && success_log.due() {
                info!(fetcher = "mailbox", "fred mailbox fetch ok");
            }
            // A failed fetch keeps the previous count, so also its read time.
            let fetched = matches!(next.state, SourceState::Fresh | SourceState::Empty);
            let counted_at = if fetched {
                unread.fetched_at
            } else {
                previous_counted_at
            }
            .unwrap_or_else(Instant::now);
            if let Some(until) = reread_until {
                if unread.fetched_at.is_some_and(|at| at >= until) {
                    reread_until = None;
                } else {
                    unread.dirty = true;
                }
            }
            let _ = tx.send(Some(RawMailbox {
                snapshot: next,
                counted_at,
            }));

            if let Some(quiet) = throttled_for {
                // Graph is throttling us: stay silent for the whole wait, dirty
                // signals included, and forget the ones that piled up meanwhile.
                heartbeat.beat(quiet);
                tokio::time::sleep(quiet).await;
                while dirty_rx.lock().await.try_recv().is_ok() {}
                continue;
            }

            // Poll every few seconds, or immediately on dirty signal.
            heartbeat.beat(self.timing.mailbox_poll);
            let mut dirty = dirty_rx.lock().await;
            tokio::select! {
                _ = tokio::time::sleep(self.timing.mailbox_poll) => {}
                _ = dirty.recv() => {
                    debug!("mailbox dirty signal received");
                    // N queued signals are one read, not N.
                    while dirty.try_recv().is_ok() {}
                }
                Ok(()) = rereads.changed() => {
                    // `changed` marked it seen; the top of the loop must see it.
                    rereads.mark_changed();
                }
            }
        }
    }

    /// One poll cycle. Always yields the snapshot to publish: fresh data, the
    /// sign-in prompt, or the previous data marked stale / an error / rate
    /// limited. The second value is how long to stay silent when Graph
    /// throttled us (never shorter than the normal poll interval).
    async fn refresh(
        &self,
        graph: &GraphClient,
        delta_file: &std::path::Path,
        store: &mut HashMap<String, GraphMessage>,
        unread: &mut UnreadCount,
        backoff: &mut ThrottleBackoff,
        previous: Option<&MailboxSnapshot>,
    ) -> (MailboxSnapshot, Option<Duration>) {
        let poll = self.timing.mailbox_poll;
        let failure = |backoff: &mut ThrottleBackoff, what: &str, e: &anyhow::Error| {
            let reason = failure_reason(what, e);
            match backoff.throttled(e) {
                Some(wait) => {
                    let wait = wait.max(poll);
                    let retry_at =
                        Utc::now() + chrono::Duration::from_std(wait).unwrap_or_default();
                    (
                        MailboxSnapshot::rate_limited(previous, reason, retry_at),
                        Some(wait),
                    )
                }
                None => (MailboxSnapshot::failed(previous, reason), None),
            }
        };

        match graph.ensure_authed().await {
            Ok(Some(prompt)) => return (MailboxSnapshot::unauthenticated(prompt), None),
            Ok(None) => {}
            Err(e) => {
                warn!(
                    fetcher = "mailbox",
                    class = failure_class(&e),
                    io_kind = ?io_kind(&e),
                    "graph ensure_authed error"
                );
                return failure(backoff, "Mail sign-in failed", &e);
            }
        }

        match graph
            .delta::<GraphMessage>(MAILBOX_DELTA_PATH, delta_file)
            .await
        {
            Ok((msgs, _dl)) => {
                debug!(count = msgs.len(), "mailbox delta received");
                if apply_delta(store, msgs) {
                    unread.dirty = true;
                }
            }
            Err(e) => {
                warn!(
                    fetcher = "mailbox",
                    class = failure_class(&e),
                    "mailbox delta failed"
                );
                return failure(backoff, "Mail fetch failed", &e);
            }
        }

        if unread.needs_fetch(self.timing.unread_count_ttl) {
            // A folder answer without `unreadItemCount` is a failure, never zero.
            let started = Instant::now();
            let count = graph
                .get_json::<GraphMailFolder>(INBOX_FOLDER_PATH)
                .await
                .and_then(|f| {
                    f.unread_item_count
                        .context("inbox folder response has no unreadItemCount")
                });
            match count {
                Ok(n) => {
                    unread.value = Some(n.max(0) as usize);
                    unread.fetched_at = Some(started);
                    unread.dirty = false;
                }
                Err(e) => {
                    warn!(
                        fetcher = "mailbox",
                        class = failure_class(&e),
                        "inbox unread count failed"
                    );
                    return failure(backoff, "Mail unread count failed", &e);
                }
            }
        }

        backoff.succeeded();
        (
            build_snapshot(store, unread.value.unwrap_or(0), &self.config),
            None,
        )
    }

    fn delta_cache_dir(&self) -> PathBuf {
        self.config
            .graph_token_cache_path()
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".cache").join("nostromo"))
    }
}

/// The Graph client both Fred sources share, or the snapshot explaining why
/// there is none (`not_configured` when no Azure app id is set).
pub(crate) async fn shared_graph_client(config: &Config) -> Result<GraphClient, UnavailableGraph> {
    let client_id = config.graph_client_id.clone().unwrap_or_default();
    if client_id.trim().is_empty() {
        return Err(UnavailableGraph::NotConfigured);
    }
    let tenant = config
        .graph_tenant
        .clone()
        .unwrap_or_else(|| "common".to_owned());
    let cache_path = config.graph_token_cache_path();
    if let Some(parent) = cache_path.parent() {
        let _ = tokio::fs::create_dir_all(parent).await;
    }
    let opts = GraphOptions {
        sign_in_method: config.graph_sign_in_method(),
        ..GraphOptions::default()
    };
    GraphClient::shared(client_id, tenant, cache_path, opts)
        .await
        .map_err(|e| UnavailableGraph::Failed(format!("{e:#}")))
}

/// [`shared_graph_client`], tried again every `fred_supervisor::RESTART_GAP`
/// (the watchdog's restart spacing) while building it fails, so a failure at
/// startup does not end the source for good. `on_failure` publishes each
/// failure. Returns `Err` only for `NotConfigured`, which no retry can fix.
pub(crate) async fn shared_graph_client_retrying(
    config: &Config,
    fetcher: &'static str,
    mut on_failure: impl FnMut(UnavailableGraph),
) -> Result<GraphClient, UnavailableGraph> {
    loop {
        match shared_graph_client(config).await {
            Err(failed @ UnavailableGraph::Failed(_)) => {
                warn!(fetcher, "graph client could not be built; retrying");
                on_failure(failed);
                tokio::time::sleep(fred_supervisor::RESTART_GAP).await;
            }
            other => return other,
        }
    }
}

/// Why no Graph client could be built.
#[derive(Clone)]
pub(crate) enum UnavailableGraph {
    NotConfigured,
    Failed(String),
}

const NOT_CONFIGURED_REASON: &str =
    "Microsoft Graph is not set up: add graph_client_id to ~/.config/nostromo/config.toml";

impl From<UnavailableGraph> for MailboxSnapshot {
    fn from(u: UnavailableGraph) -> Self {
        match u {
            UnavailableGraph::NotConfigured => MailboxSnapshot {
                generated_at: Some(Utc::now()),
                state: SourceState::NotConfigured,
                error: Some(NOT_CONFIGURED_REASON.to_owned()),
                ..Default::default()
            },
            UnavailableGraph::Failed(reason) => {
                MailboxSnapshot::failed(None, format!("Graph client init failed: {reason}"))
            }
        }
    }
}

impl From<UnavailableGraph> for CalendarSnapshot {
    fn from(u: UnavailableGraph) -> Self {
        match u {
            UnavailableGraph::NotConfigured => Self {
                generated_at: Some(Utc::now()),
                sweater: "sage".to_owned(),
                state: SourceState::NotConfigured,
                error: Some(NOT_CONFIGURED_REASON.to_owned()),
                ..Default::default()
            },
            UnavailableGraph::Failed(reason) => {
                Self::failed(None, format!("Graph client init failed: {reason}"))
            }
        }
    }
}

/// Apply one delta batch to the store. Returns true when the read state of any
/// message changed (so the folder's unread count must be re-read).
fn apply_delta(store: &mut HashMap<String, GraphMessage>, msgs: Vec<GraphMessage>) -> bool {
    let mut read_state_changed = false;
    for msg in msgs {
        let was_unread = store.get(&msg.id).map(|m| !m.is_read.unwrap_or(false));
        if msg.removed.is_some() {
            read_state_changed |= was_unread == Some(true);
            store.remove(&msg.id);
        } else {
            let now_unread = !msg.is_read.unwrap_or(false);
            read_state_changed |= was_unread.unwrap_or(false) != now_unread;
            store.insert(msg.id.clone(), msg);
        }
    }
    read_state_changed
}

// ── Snapshot builder ──────────────────────────────────────────────────────────

fn build_snapshot(
    store: &HashMap<String, GraphMessage>,
    unread_count: usize,
    config: &Config,
) -> MailboxSnapshot {
    let vip_set: std::collections::HashSet<String> = config
        .vip_senders
        .iter()
        .map(|s| s.to_lowercase())
        .collect();

    let mut items: Vec<MailboxItem> = store
        .values()
        .map(|msg| {
            let from_addr = msg
                .from
                .as_ref()
                .and_then(|f| f.email_address.address.clone())
                .unwrap_or_default();
            let from = sender_line(msg.from.as_ref());
            let subject = msg.subject.clone().unwrap_or_default();
            let is_read = msg.is_read.unwrap_or(false);
            let is_invite = subject.starts_with("Invitation:");
            let vip = vip_set.contains(&from_addr.to_lowercase());

            MailboxItem {
                id: msg.id.clone(),
                web_link: msg.web_link.clone(),
                from,
                subject,
                received_at: msg.received_date_time,
                vip,
                is_invite,
                is_read,
                account: None,
            }
        })
        .collect();

    // Sort: unread first (`false < true`), then by received_at descending.
    items.sort_by(|a, b| {
        a.is_read
            .cmp(&b.is_read)
            .then_with(|| b.received_at.cmp(&a.received_at))
    });
    items.truncate(MAX_SNAPSHOT_ITEMS);

    let now = Utc::now();
    let state = if items.is_empty() && unread_count == 0 {
        SourceState::Empty
    } else {
        SourceState::Fresh
    };

    MailboxSnapshot {
        generated_at: Some(now),
        unread_count,
        items,
        state,
        updated_at: Some(now),
        ..Default::default()
    }
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

#[cfg(test)]
mod timing_tests {
    use super::*;

    /// Production keeps the user-approved 2 s first backoff step; only tests
    /// inject a shorter one.
    #[test]
    fn the_default_timing_keeps_the_two_second_backoff_base() {
        assert_eq!(FredTiming::default().backoff_base, Duration::from_secs(2));
    }
}
