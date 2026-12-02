//! Fred's calendar monitor: a Graph read of its own that feeds the notice
//! engine's calendar source ([`crate::mother::notices::calendar_source`]) and
//! publishes a read-only [`CalendarView`] for other daemon components.
//!
//! **Privacy.** This is Fred calendar data (class `ServerClass::Sensitive`).
//! The Graph `$select` is ids, instants and flags: the title is never read,
//! so no type here has a title field. Logs carry counts and enums only, never
//! an id, an account label or a time. The view is never serialised.
//!
//! It runs only when `[agents.fred] starting_soon` is on and Fred is enabled.
//! Every 60 s (decided by the wall clock, in steps of at most 10 s, because
//! the monotonic clock stops while the Mac sleeps) it reads
//! `[now - 24 h, now + 26 h]`, and hourly it reads each watched series' past
//! 31 days. One Microsoft calendar per daemon: the account is the first
//! Microsoft account (legacy mode: `default`), through the Graph client Fred
//! shares. An occurrence the organizer deleted (rather than cancelled)
//! vanishes from Graph, so it reads as "no instance", not "cancelled".

pub mod config;
pub mod graph;
pub mod view;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use tokio::sync::watch;
use tracing::{debug, warn};

pub use self::config::MonitorConfig;
use self::graph::{instances_of, series_path, upcoming_path, GraphInstance};
use self::view::{
    AccountView, CalendarView, InstanceFacts, MonitorState, NotSetUpWhy, ReadState, ReadStatus,
    UnavailableWhy,
};
use crate::config::{Config, FredAccounts, FredProvider};
use crate::data::fred_mailbox_native::{shared_graph_client, UnavailableGraph};
use crate::data::graph_client::{GraphClient, ThrottleBackoff};
use crate::mother::notices::calendar_source::{CalendarInstance, CalendarRead, SeriesRef};
use crate::mother::notices::NoticeEngine;

/// How often the upcoming window is read.
const POLL: ChronoDuration = ChronoDuration::seconds(60);
/// The longest the loop sleeps between wall-clock checks.
const STEP: Duration = Duration::from_secs(10);
/// How often each watched series is read.
const SERIES_EVERY: ChronoDuration = ChronoDuration::hours(1);
/// At most this many watched series are read.
const WATCHED_MAX: usize = 16;

/// The account label of the one Microsoft calendar, or why there is none.
fn account_of(config: &Config) -> Result<String, NotSetUpWhy> {
    match config.resolve_fred_accounts().0 {
        FredAccounts::Legacy => Ok("default".to_owned()),
        FredAccounts::Configured(accounts) => accounts
            .into_iter()
            .find(|a| a.provider == FredProvider::Microsoft)
            .map(|a| a.label)
            .ok_or(NotSetUpWhy::NoMicrosoftAccount),
    }
}

/// Start the monitor. The caller has checked that it is on and Fred is
/// enabled. The returned view says why when nothing runs.
pub fn spawn(
    config: &Config,
    monitor: MonitorConfig,
    engine: Arc<NoticeEngine>,
    watched: watch::Receiver<BTreeSet<SeriesRef>>,
) -> watch::Receiver<Arc<CalendarView>> {
    let account = match (monitor.enabled, account_of(config)) {
        (false, _) => Err(NotSetUpWhy::MonitorOff),
        (true, a) => a,
    };
    let account = match account {
        Ok(a) => a,
        Err(why) => {
            let (tx, rx) = watch::channel(Arc::new(CalendarView::not_set_up(why)));
            // Keep the sender alive so readers see a parked channel.
            tokio::spawn(async move {
                tx.closed().await;
            });
            return rx;
        }
    };
    let (tx, rx) = watch::channel(Arc::new(CalendarView {
        state: MonitorState::Running,
        accounts: vec![AccountView {
            account: account.clone(),
            upcoming: ReadState::never_read(),
            series: BTreeMap::new(),
        }],
    }));
    let config = config.clone();
    tokio::spawn(async move {
        let graph = loop {
            match shared_graph_client(&config).await {
                Ok(g) => break g,
                Err(UnavailableGraph::NotConfigured) => {
                    let _ = tx.send(Arc::new(CalendarView::not_set_up(
                        NotSetUpWhy::GraphNotConfigured,
                    )));
                    tx.closed().await;
                    return;
                }
                Err(UnavailableGraph::Failed(_)) => {
                    warn!("calendar monitor: no Graph client yet");
                    tokio::time::sleep(POLL.to_std().unwrap_or(STEP)).await;
                }
            }
        };
        Monitor::new(account, monitor, engine, graph, watched, tx)
            .run()
            .await;
    });
    rx
}

struct Monitor {
    account: String,
    lead_minutes: u32,
    engine: Arc<NoticeEngine>,
    graph: GraphClient,
    watched: watch::Receiver<BTreeSet<SeriesRef>>,
    tx: watch::Sender<Arc<CalendarView>>,
    backoff: ThrottleBackoff,
    upcoming: ReadState,
    series: BTreeMap<String, ReadState>,
    last_upcoming: Option<DateTime<Utc>>,
    last_series: Option<DateTime<Utc>>,
    quiet_until: Option<DateTime<Utc>>,
}

impl Monitor {
    fn new(
        account: String,
        monitor: MonitorConfig,
        engine: Arc<NoticeEngine>,
        graph: GraphClient,
        watched: watch::Receiver<BTreeSet<SeriesRef>>,
        tx: watch::Sender<Arc<CalendarView>>,
    ) -> Self {
        Self {
            account,
            lead_minutes: monitor.lead_minutes,
            engine,
            graph,
            watched,
            tx,
            backoff: ThrottleBackoff::default(),
            upcoming: ReadState::never_read(),
            series: BTreeMap::new(),
            last_upcoming: None,
            last_series: None,
            quiet_until: None,
        }
    }

    async fn run(mut self) {
        debug!(lead_minutes = self.lead_minutes, "calendar monitor started");
        loop {
            let now = Utc::now();
            if self.quiet_until.is_none_or(|until| now >= until) {
                if self.last_upcoming.is_none_or(|at| now - at >= POLL) {
                    self.read_upcoming(now).await;
                }
                let watched_changed = self.watched.has_changed().unwrap_or(false);
                if watched_changed || self.last_series.is_none_or(|at| now - at >= SERIES_EVERY) {
                    self.read_series(now).await;
                }
            }
            tokio::time::sleep(STEP).await;
        }
    }

    async fn read_upcoming(&mut self, now: DateTime<Utc>) {
        self.last_upcoming = Some(now);
        let covers = (
            now - ChronoDuration::hours(24),
            now + ChronoDuration::hours(26),
        );
        let result = self.fetch(&upcoming_path(covers.0, covers.1)).await;
        match result {
            Ok((instances, skipped)) => {
                self.backoff.succeeded();
                debug!(count = instances.len(), skipped, "calendar monitor read");
                let withdrawn = self.engine.calendar_read(CalendarRead {
                    account: self.account.clone(),
                    read_at_ms: now.timestamp_millis(),
                    covers: (covers.0.timestamp_millis(), covers.1.timestamp_millis()),
                    instances: instances.clone(),
                });
                if !withdrawn.is_empty() {
                    debug!(count = withdrawn.len(), "calendar monitor withdrawn");
                }
                self.upcoming = ReadState {
                    status: ReadStatus::Fresh { read_at: now },
                    covers: Some(covers),
                    instances: facts_of(&instances),
                };
            }
            Err(why) => self.upcoming = failing(&self.upcoming, why, &mut self.quiet_until, now),
        }
        self.publish();
    }

    async fn read_series(&mut self, now: DateTime<Utc>) {
        self.last_series = Some(now);
        let wanted: Vec<SeriesRef> = self
            .watched
            .borrow_and_update()
            .iter()
            .filter(|s| s.account == self.account)
            .take(WATCHED_MAX)
            .cloned()
            .collect();
        self.series
            .retain(|id, _| wanted.iter().any(|s| &s.series_id == id));
        let covers = (
            now - ChronoDuration::days(31),
            now + ChronoDuration::days(1),
        );
        for s in wanted {
            let result = self
                .fetch(&series_path(&s.series_id, covers.0, covers.1))
                .await;
            let previous = self
                .series
                .get(&s.series_id)
                .cloned()
                .unwrap_or_else(ReadState::never_read);
            let next = match result {
                Ok((instances, skipped)) => {
                    debug!(
                        count = instances.len(),
                        skipped, "calendar monitor series read"
                    );
                    ReadState {
                        status: ReadStatus::Fresh { read_at: now },
                        covers: Some(covers),
                        instances: facts_of(&instances),
                    }
                }
                Err(why) => failing(&previous, why, &mut self.quiet_until, now),
            };
            self.series.insert(s.series_id, next);
            if self.quiet_until.is_some_and(|u| u > now) {
                break;
            }
        }
        self.publish();
    }

    /// One Graph read, or why it failed.
    async fn fetch(&mut self, path: &str) -> Result<(Vec<CalendarInstance>, usize), FailKind> {
        match self.graph.ensure_authed().await {
            Ok(Some(_)) => return Err(FailKind::Plain(UnavailableWhy::SignedOut)),
            Ok(None) => {}
            Err(e) => return Err(self.fail_of(&e)),
        }
        match self.graph.get_paged::<GraphInstance>(path).await {
            Ok(raw) => Ok(instances_of(&raw)),
            Err(e) => Err(self.fail_of(&e)),
        }
    }

    fn fail_of(&mut self, e: &anyhow::Error) -> FailKind {
        match self.backoff.throttled(e) {
            Some(wait) => FailKind::Throttled(wait.max(POLL.to_std().unwrap_or(STEP))),
            None => FailKind::Plain(UnavailableWhy::Error),
        }
    }

    fn publish(&self) {
        let view = Arc::new(CalendarView {
            state: MonitorState::Running,
            accounts: vec![AccountView {
                account: self.account.clone(),
                upcoming: self.upcoming.clone(),
                series: self.series.clone(),
            }],
        });
        self.tx.send_if_modified(|current| {
            let changed = **current != *view;
            if changed {
                *current = view;
            }
            changed
        });
    }
}

enum FailKind {
    Plain(UnavailableWhy),
    Throttled(Duration),
}

/// The read state after a failed try: the last good read is kept.
fn failing(
    previous: &ReadState,
    kind: FailKind,
    quiet_until: &mut Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> ReadState {
    let why = match kind {
        FailKind::Plain(why) => why,
        FailKind::Throttled(wait) => {
            let until = now + ChronoDuration::from_std(wait).unwrap_or_default();
            *quiet_until = Some(until);
            UnavailableWhy::Throttled { until }
        }
    };
    let label = match why {
        UnavailableWhy::SignedOut => "signed_out",
        UnavailableWhy::Throttled { .. } => "throttled",
        UnavailableWhy::Error => "error",
    };
    debug!(why = label, "calendar monitor read failed");
    let last_good = match previous.status {
        ReadStatus::Fresh { read_at } => Some(read_at),
        ReadStatus::Failing { last_good, .. } => last_good,
        ReadStatus::NeverRead => None,
    };
    ReadState {
        status: ReadStatus::Failing { last_good, why },
        covers: previous.covers,
        instances: previous.instances.clone(),
    }
}

fn facts_of(instances: &[CalendarInstance]) -> Vec<InstanceFacts> {
    let at = |ms| DateTime::<Utc>::from_timestamp_millis(ms);
    instances
        .iter()
        .filter_map(|i| {
            Some(InstanceFacts {
                series_id: i.series_id.clone(),
                instance_id: i.instance_id.clone(),
                start: at(i.start_ms)?,
                end: at(i.end_ms)?,
                cancelled: i.cancelled,
                declined: i.declined,
                all_day: i.all_day,
            })
        })
        .collect()
}
