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
//! `[now - 24 h, now + 26 h]`, and hourly it reads each watched series over
//! `[now - 31 d, now + 35 d]` (one paged request per series, as before). From
//! that read it also sends the engine a per-series activity summary (counts
//! only), from which a subscription to a series that has gone quiet is warned
//! about; announcements never come from it. One Microsoft calendar per daemon: the account is the first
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
use self::graph::{instances_of_values, series_path, upcoming_path};
use self::view::{
    AccountView, CalendarView, InstanceFacts, MonitorState, NotSetUpWhy, ReadState, ReadStatus,
    UnavailableWhy,
};
use crate::config::{Config, FredAccounts, FredProvider};
use crate::data::fred_mailbox_native::{shared_graph_client, UnavailableGraph};
use crate::data::graph_client::GraphHttpError;
use crate::data::graph_client::{GraphClient, ThrottleBackoff};
use crate::mother::notices::calendar_source::{
    CalendarInstance, CalendarRead, SeriesActivity, SeriesActivityRead, SeriesRef,
    MAX_WATCHED_SERIES, SERIES_LOOK_AHEAD_DAYS, SERIES_LOOK_BACK_DAYS,
};
use crate::mother::notices::NoticeEngine;

/// How often the upcoming window is read.
const POLL: ChronoDuration = ChronoDuration::seconds(60);
/// The longest the loop sleeps between wall-clock checks.
const STEP: Duration = Duration::from_secs(10);
/// How often each watched series is read.
const SERIES_EVERY: ChronoDuration = ChronoDuration::hours(1);

/// Is the monitor holding off Graph (a throttle's wait has not passed)?
fn quiet(now: DateTime<Utc>, quiet_until: Option<DateTime<Utc>>) -> bool {
    quiet_until.is_some_and(|until| now < until)
}

/// Is a read due, `every` after the last one? A clock that went backwards
/// (`now` before the last read) counts as due: waiting for it to catch up
/// would stall the reads.
fn read_due(now: DateTime<Utc>, last: Option<DateTime<Utc>>, every: ChronoDuration) -> bool {
    last.is_none_or(|at| now < at || now - at >= every)
}

fn upcoming_due(now: DateTime<Utc>, last: Option<DateTime<Utc>>) -> bool {
    read_due(now, last, POLL)
}

fn series_due(now: DateTime<Utc>, last: Option<DateTime<Utc>>, watched_changed: bool) -> bool {
    watched_changed || read_due(now, last, SERIES_EVERY)
}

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
            over_limit: BTreeSet::new(),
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
    /// Raw ids of the watched series beyond [`MAX_WATCHED_SERIES`].
    over_limit: BTreeSet<String>,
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
            over_limit: BTreeSet::new(),
            last_upcoming: None,
            last_series: None,
            quiet_until: None,
        }
    }

    async fn run(mut self) {
        debug!(lead_minutes = self.lead_minutes, "calendar monitor started");
        loop {
            let now = Utc::now();
            if !quiet(now, self.quiet_until) {
                if upcoming_due(now, self.last_upcoming) {
                    self.read_upcoming(now).await;
                }
                // A throttled upcoming read sets `quiet_until`: no series
                // read in this iteration.
                let watched_changed = self.watched.has_changed().unwrap_or(false);
                if !quiet(now, self.quiet_until)
                    && series_due(now, self.last_series, watched_changed)
                {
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
                let outcome = self.engine.calendar_read(CalendarRead {
                    account: self.account.clone(),
                    read_at_ms: now.timestamp_millis(),
                    covers: (covers.0.timestamp_millis(), covers.1.timestamp_millis()),
                    instances: instances.clone(),
                    skipped,
                });
                if !outcome.withdrawn.is_empty() || !outcome.moved.is_empty() {
                    debug!(
                        withdrawn = outcome.withdrawn.len(),
                        moved = outcome.moved.len(),
                        "calendar monitor took back announcements"
                    );
                }
                self.upcoming = ReadState {
                    status: ReadStatus::Fresh { read_at: now },
                    covers: Some(covers),
                    instances: facts_of(&instances),
                    skipped,
                };
            }
            Err(why) => self.upcoming = failing(&self.upcoming, why, &mut self.quiet_until, now),
        }
        self.publish();
    }

    async fn read_series(&mut self, now: DateTime<Utc>) {
        self.last_series = Some(now);
        let mut wanted: Vec<SeriesRef> = self
            .watched
            .borrow_and_update()
            .iter()
            .filter(|s| s.account == self.account)
            .cloned()
            .collect();
        let watched = wanted.len();
        let over: BTreeSet<String> = wanted
            .split_off(watched.min(MAX_WATCHED_SERIES))
            .into_iter()
            .map(|s| s.series_id)
            .collect();
        if !over.is_empty() && over != self.over_limit {
            warn!(
                watched,
                limit = MAX_WATCHED_SERIES,
                "calendar monitor: more series watched than are read"
            );
        }
        self.over_limit = over;
        self.series
            .retain(|id, _| wanted.iter().any(|s| &s.series_id == id));
        let covers = (
            now - ChronoDuration::days(SERIES_LOOK_BACK_DAYS),
            now + ChronoDuration::days(SERIES_LOOK_AHEAD_DAYS),
        );
        let mut activity = BTreeMap::new();
        for s in wanted {
            let result = self
                .fetch(&series_path(&s.series_id, covers.0, covers.1))
                .await;
            let previous = self
                .series
                .get(&s.series_id)
                .cloned()
                .unwrap_or_else(ReadState::never_read);
            // Only a complete read, or a definitive "no such series", is an
            // answer; anything else is absent from the summary.
            match &result {
                Ok((instances, 0)) => {
                    activity.insert(
                        s.series_id.clone(),
                        activity_of(instances, now.timestamp_millis()),
                    );
                }
                Err(FailKind::NotFound) => {
                    activity.insert(s.series_id.clone(), SeriesActivity::NotFound);
                }
                _ => {}
            }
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
                        skipped,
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
        if !activity.is_empty() {
            self.engine.series_activity(SeriesActivityRead {
                account: self.account.clone(),
                series: activity,
            });
        }
    }

    /// One Graph read, or why it failed.
    async fn fetch(&mut self, path: &str) -> Result<(Vec<CalendarInstance>, usize), FailKind> {
        match self.graph.ensure_authed().await {
            Ok(Some(_)) => return Err(FailKind::Plain(UnavailableWhy::SignedOut)),
            Ok(None) => {}
            Err(e) => return Err(self.fail_of(&e)),
        }
        // Raw JSON: an item that does not deserialize is counted as skipped
        // here, not dropped silently by the client.
        match self.graph.get_paged::<serde_json::Value>(path).await {
            Ok(raw) => Ok(instances_of_values(&raw)),
            Err(e) => Err(self.fail_of(&e)),
        }
    }

    fn fail_of(&mut self, e: &anyhow::Error) -> FailKind {
        match self.backoff.throttled(e) {
            Some(wait) => FailKind::Throttled(wait.max(POLL.to_std().unwrap_or(STEP))),
            None if is_not_found(e) => FailKind::NotFound,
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
                over_limit: self.over_limit.clone(),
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
    /// Graph answered 404: the id names no event (a deleted series, or a
    /// mistyped id). The view still shows it as an error; only the activity
    /// summary treats it as definitive.
    NotFound,
}

/// Is `e` a Graph 404 (through any `.context(..)`)?
fn is_not_found(e: &anyhow::Error) -> bool {
    e.downcast_ref::<GraphHttpError>()
        .is_some_and(|h| h.status == reqwest::StatusCode::NOT_FOUND)
}

/// What a complete series read, taken at `read_at_ms`, shows. `past`: starts in
/// `[read_at - 31 d, read_at)`, cancelled or not. `ahead`: starts in
/// `[read_at, read_at + 35 d)` that the source would announce (not cancelled,
/// not declined, not all-day).
fn activity_of(instances: &[CalendarInstance], read_at_ms: i64) -> SeriesActivity {
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;
    let back = read_at_ms - SERIES_LOOK_BACK_DAYS * DAY_MS;
    let end = read_at_ms + SERIES_LOOK_AHEAD_DAYS * DAY_MS;
    let past = instances
        .iter()
        .filter(|i| (back..read_at_ms).contains(&i.start_ms))
        .count();
    let ahead = instances
        .iter()
        .filter(|i| (read_at_ms..end).contains(&i.start_ms))
        .filter(|i| !i.cancelled && !i.declined && !i.all_day)
        .count();
    SeriesActivity::Known { past, ahead }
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
        FailKind::NotFound => UnavailableWhy::Error,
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
        skipped: previous.skipped,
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

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_800_000_000 + secs, 0).unwrap()
    }

    #[test]
    fn the_upcoming_read_is_due_every_60_s() {
        assert!(upcoming_due(t(0), None));
        assert!(!upcoming_due(t(59), Some(t(0))));
        assert!(upcoming_due(t(60), Some(t(0))));
    }

    #[test]
    fn a_clock_that_went_backwards_reads_again() {
        assert!(upcoming_due(t(-30), Some(t(0))));
        assert!(series_due(t(-30), Some(t(0)), false));
        assert!(!series_due(t(3599), Some(t(0)), false));
        assert!(series_due(t(3600), Some(t(0)), false));
    }

    #[test]
    fn a_change_of_the_watched_set_reads_the_series_at_once() {
        assert!(series_due(t(1), Some(t(0)), true));
        assert!(series_due(t(0), None, false));
    }

    #[test]
    fn quiet_holds_until_the_instant_and_not_after() {
        assert!(!quiet(t(0), None));
        assert!(quiet(t(59), Some(t(60))));
        assert!(!quiet(t(60), Some(t(60))));
        assert!(!quiet(t(61), Some(t(60))));
    }

    #[test]
    fn a_throttled_upcoming_read_skips_the_series_reads_of_that_iteration() {
        // `failing` sets `quiet_until` (never less than one POLL away); the
        // loop re-checks `quiet` with the same `now` before the series read.
        let now = t(0);
        let mut quiet_until = None;
        assert!(!quiet(now, quiet_until));
        let previous = ReadState::never_read();
        failing(
            &previous,
            FailKind::Throttled(Duration::from_secs(1)),
            &mut quiet_until,
            now,
        );
        assert!(quiet(now, quiet_until));
        assert!(series_due(now, None, true), "it would be due, if not quiet");
    }

    fn inst(start_ms: i64, cancelled: bool, declined: bool, all_day: bool) -> CalendarInstance {
        CalendarInstance {
            series_id: None,
            instance_id: format!("i{start_ms}"),
            start_ms,
            end_ms: start_ms + 1,
            cancelled,
            declined,
            all_day,
        }
    }

    const DAY: i64 = 24 * 60 * 60 * 1000;
    const AT: i64 = 1_800_000_000_000;

    #[test]
    fn the_window_edges_decide_what_is_ahead() {
        let plain = |ms| inst(ms, false, false, false);
        let read = |ms| activity_of(&[plain(ms)], AT);
        // The read instant counts as ahead; `read_at + 35 d` does not.
        assert_eq!(read(AT), SeriesActivity::Known { past: 0, ahead: 1 });
        assert_eq!(
            read(AT + 35 * DAY - 1),
            SeriesActivity::Known { past: 0, ahead: 1 }
        );
        assert_eq!(
            read(AT + 35 * DAY),
            SeriesActivity::Known { past: 0, ahead: 0 }
        );
        // The past is `[read_at - 31 d, read_at)`.
        assert_eq!(
            read(AT - 31 * DAY),
            SeriesActivity::Known { past: 1, ahead: 0 }
        );
        assert_eq!(
            read(AT - 31 * DAY - 1),
            SeriesActivity::Known { past: 0, ahead: 0 }
        );
        assert_eq!(read(AT - 1), SeriesActivity::Known { past: 1, ahead: 0 });
    }

    #[test]
    fn cancelled_declined_and_all_day_are_not_ahead_but_cancelled_is_past() {
        let ahead = AT + DAY;
        let instances = [
            inst(ahead, true, false, false),
            inst(ahead, false, true, false),
            inst(ahead, false, false, true),
        ];
        assert_eq!(
            activity_of(&instances, AT),
            SeriesActivity::Known { past: 0, ahead: 0 }
        );
        let past = [inst(AT - DAY, true, false, false)];
        assert_eq!(
            activity_of(&past, AT),
            SeriesActivity::Known { past: 1, ahead: 0 }
        );
    }

    #[test]
    fn a_graph_404_is_not_found_through_context_and_nothing_else_is() {
        use anyhow::Context;
        let http = |status: u16| {
            anyhow::Error::new(GraphHttpError {
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                url: String::new(),
                body: String::new(),
                retry_after: None,
            })
        };
        assert!(is_not_found(&http(404)));
        assert!(is_not_found(
            &Err::<(), _>(http(404)).context("series read").unwrap_err()
        ));
        assert!(!is_not_found(&http(500)));
        assert!(!is_not_found(&http(429)));
        assert!(!is_not_found(&anyhow::anyhow!("boom")));
    }

    #[test]
    fn a_not_found_series_still_shows_as_an_error_in_the_view() {
        let mut quiet_until = None;
        let state = failing(
            &ReadState::never_read(),
            FailKind::NotFound,
            &mut quiet_until,
            t(0),
        );
        assert!(matches!(
            state.status,
            ReadStatus::Failing {
                why: UnavailableWhy::Error,
                ..
            }
        ));
        assert!(quiet_until.is_none());
    }
}
