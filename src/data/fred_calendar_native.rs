//! Fred calendar native data source — uses Microsoft Graph `calendarView`.
//!
//! Replaces `fred-calendar-pane --json` with a native Rust poller.
//!
//! Sweater thresholds (minutes-to-next-event):
//!   red   = < 5 min
//!   amber = 5–15 min
//!   sage  = > 15 min, or no upcoming event

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, NaiveDate, TimeZone, Utc};
use serde::Deserialize;
use tokio::sync::{mpsc, watch, Mutex};
use tracing::{debug, info, warn};

use crate::{
    config::Config,
    data::{
        dirty_file,
        fred_calendar::{next_and_sweater, CalendarEvent, CalendarSnapshot},
        fred_mailbox_native::{shared_graph_client_retrying, FredTiming},
        fred_supervisor::{self, Heartbeat, LogEvery},
        graph_client::{failure_class, failure_reason, io_kind, GraphClient, ThrottleBackoff},
        work::model::SourceState,
    },
};

// ── Graph event shape ─────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphEvent {
    id: Option<String>,
    subject: Option<String>,
    start: Option<GraphDateTimeTimeZone>,
    end: Option<GraphDateTimeTimeZone>,
    response_status: Option<GraphResponseStatus>,
    is_cancelled: Option<bool>,
    is_all_day: Option<bool>,
    web_link: Option<String>,
    location: Option<GraphLocation>,
    online_meeting: Option<GraphOnlineMeeting>,
    organizer: Option<GraphOrganizer>,
    is_organizer: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphDateTimeTimeZone {
    date_time: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GraphResponseStatus {
    response: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphLocation {
    display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphOnlineMeeting {
    join_url: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GraphOrganizer {
    email_address: Option<GraphOrganizerAddress>,
}

#[derive(Debug, Deserialize)]
struct GraphOrganizerAddress {
    name: Option<String>,
}

/// While there is nothing to show (signed out, errored) look again this soon,
/// so data appears within seconds of sign-in rather than a full poll later.
const RETRY_WHILE_EMPTY: Duration = Duration::from_secs(5);

// ── Source ────────────────────────────────────────────────────────────────────

pub struct FredCalendarNativeSource {
    timing: FredTiming,
    /// Set once Graph has refused [`CALENDAR_PAGE_SIZE`] with a 400 and the
    /// read succeeded at [`FALLBACK_PAGE_SIZE`]: later reads start there.
    small_pages: std::sync::atomic::AtomicBool,
}

impl FredCalendarNativeSource {
    /// Production entry point: reuses the process-wide Graph client (the same
    /// one the mailbox source uses), so sign-in happens once.
    pub fn spawn(config: Config) -> watch::Receiver<Option<CalendarSnapshot>> {
        let (tx, rx) = watch::channel(None);
        let (dirty_tx, dirty_rx) = mpsc::unbounded_channel::<()>();

        let dirty_path = config.fred_state_dir().join("calendar.dirty");
        dirty_file::spawn_watcher(dirty_path, dirty_tx);

        tokio::spawn(async move {
            let graph = match shared_graph_client_retrying(&config, "calendar", |u| {
                let _ = tx.send(Some(CalendarSnapshot::from(u)));
            })
            .await
            {
                Ok(g) => g,
                Err(unavailable) => {
                    warn!(fetcher = "calendar", "graph is not configured");
                    let _ = tx.send(Some(CalendarSnapshot::from(unavailable)));
                    return;
                }
            };
            let source = FredCalendarNativeSource {
                timing: FredTiming::default(),
                small_pages: Default::default(),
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
    ) -> watch::Receiver<Option<CalendarSnapshot>> {
        let (dirty_tx, dirty_rx) = mpsc::unbounded_channel::<()>();
        let dirty_path = config.fred_state_dir().join("calendar.dirty");
        dirty_file::spawn_watcher(dirty_path, dirty_tx);
        Self::spawn_with_dirty(graph, config, timing, dirty_rx)
    }

    /// Like [`spawn_with`](Self::spawn_with) but wakes on a caller-owned dirty
    /// channel (see the mailbox source for why).
    pub fn spawn_with_dirty(
        graph: GraphClient,
        _config: Config,
        timing: FredTiming,
        dirty_rx: mpsc::UnboundedReceiver<()>,
    ) -> watch::Receiver<Option<CalendarSnapshot>> {
        let (tx, rx) = watch::channel(None);
        FredCalendarNativeSource {
            timing,
            small_pages: Default::default(),
        }
        .start(graph, tx, dirty_rx);
        rx
    }

    /// Run the poll loop under the watchdog (see `fred_supervisor`). The dirty
    /// receiver and the publisher outlive a restart of the loop.
    fn start(
        self,
        graph: GraphClient,
        tx: watch::Sender<Option<CalendarSnapshot>>,
        dirty_rx: mpsc::UnboundedReceiver<()>,
    ) {
        let poll = self.timing.calendar_poll;
        let supervision = self.timing.supervision.clone();
        let source = Arc::new(self);
        let tx = Arc::new(tx);
        let dirty_rx = Arc::new(Mutex::new(dirty_rx));
        // Its own progress counter: the other Fred source shares this client.
        let graph = graph.with_own_progress();
        let progress = graph.progress();
        fred_supervisor::supervise_with_progress(
            "calendar",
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
        tx: Arc<watch::Sender<Option<CalendarSnapshot>>>,
        dirty_rx: Arc<Mutex<mpsc::UnboundedReceiver<()>>>,
        heartbeat: Heartbeat,
    ) {
        let mut backoff = ThrottleBackoff::with_base(self.timing.backoff_base);
        let mut success_log = LogEvery::new(self.timing.supervision.success_log_every);
        let progress = graph.progress();
        loop {
            let previous = tx.borrow().clone();
            let outcome = fred_supervisor::within_deadline(
                self.timing.supervision.iteration_timeout,
                &progress,
                self.refresh(&graph, &mut backoff, previous.as_ref()),
            )
            .await;
            let (next, throttled_for) = outcome.unwrap_or_else(|_| {
                warn!(
                    fetcher = "calendar",
                    "fetch iteration exceeded its deadline"
                );
                (
                    CalendarSnapshot::failed(
                        previous.as_ref(),
                        "Calendar fetch timed out: could not reach Microsoft Graph".to_owned(),
                    ),
                    None,
                )
            });
            let nothing_to_show = matches!(
                next.state,
                SourceState::Unauthenticated | SourceState::Error | SourceState::Loading
            );
            if matches!(next.state, SourceState::Fresh | SourceState::Empty) && success_log.due() {
                info!(fetcher = "calendar", "fred calendar fetch ok");
            }
            let _ = tx.send(Some(next));

            if let Some(quiet) = throttled_for {
                // Graph is throttling us: stay silent for the whole wait, dirty
                // signals included, and forget the ones that piled up meanwhile.
                heartbeat.beat(quiet);
                tokio::time::sleep(quiet).await;
                while dirty_rx.lock().await.try_recv().is_ok() {}
                continue;
            }

            let wait = if nothing_to_show {
                self.timing.calendar_poll.min(RETRY_WHILE_EMPTY)
            } else {
                self.timing.calendar_poll
            };
            heartbeat.beat(wait);
            let mut dirty = dirty_rx.lock().await;
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = dirty.recv() => {
                    debug!("calendar dirty signal received");
                    // N queued signals are one read, not N.
                    while dirty.try_recv().is_ok() {}
                }
            }
        }
    }

    /// One poll cycle. Always yields the snapshot to publish: fresh events,
    /// the sign-in prompt, or the previous events marked stale / an error /
    /// rate limited. The second value is how long to stay silent when Graph
    /// throttled us (never shorter than the normal poll interval).
    async fn refresh(
        &self,
        graph: &GraphClient,
        backoff: &mut ThrottleBackoff,
        previous: Option<&CalendarSnapshot>,
    ) -> (CalendarSnapshot, Option<Duration>) {
        let poll = self.timing.calendar_poll;
        let failure = |backoff: &mut ThrottleBackoff, what: &str, e: &anyhow::Error| {
            let reason = failure_reason(what, e);
            match backoff.throttled(e) {
                Some(wait) => {
                    let wait = wait.max(poll);
                    let retry_at = Utc::now() + ChronoDuration::from_std(wait).unwrap_or_default();
                    (
                        CalendarSnapshot::rate_limited(previous, reason, retry_at),
                        Some(wait),
                    )
                }
                None => (CalendarSnapshot::failed(previous, reason), None),
            }
        };

        // The mailbox and calendar share one client, so a pending sign-in is
        // the same prompt for both.
        match graph.ensure_authed().await {
            Ok(Some(prompt)) => return (CalendarSnapshot::unauthenticated(prompt), None),
            Ok(None) => {}
            Err(e) => {
                warn!(
                    fetcher = "calendar",
                    class = failure_class(&e),
                    io_kind = ?io_kind(&e),
                    "graph ensure_authed error"
                );
                return failure(backoff, "Calendar sign-in failed", &e);
            }
        }

        let window = self.read_window_now();
        let used_small = self.small_pages.load(std::sync::atomic::Ordering::Relaxed);
        let size = if used_small {
            FALLBACK_PAGE_SIZE
        } else {
            CALENDAR_PAGE_SIZE
        };
        let path = calendar_view_path(window.start, window.end, size);
        let mut result = graph
            .get_paged_capped::<GraphEvent>(&path, MAX_CALENDAR_PAGES)
            .await;
        // The documented maximum page size is unverified against the live
        // API: if Graph refuses it with a 400, read at the old size, and keep
        // it for the rest of the process once that works.
        if !used_small && is_bad_request(&result) {
            warn!(
                fetcher = "calendar",
                class = "http_4xx",
                "calendar page size refused; retrying with the smaller page"
            );
            let retry_path = calendar_view_path(window.start, window.end, FALLBACK_PAGE_SIZE);
            result = graph
                .get_paged_capped::<GraphEvent>(&retry_path, MAX_CALENDAR_PAGES)
                .await;
            if result.is_ok() {
                self.small_pages
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
        }
        match result {
            Ok((events, more)) => {
                debug!(count = events.len(), "calendar fetch received");
                backoff.succeeded();
                let mut snapshot = build_snapshot(events, Utc::now(), window);
                if more {
                    warn!(fetcher = "calendar", "calendar read hit the page cap");
                    snapshot.state = SourceState::Stale;
                    snapshot.stale = true;
                    snapshot.error = Some(INCOMPLETE_REASON.to_owned());
                }
                (snapshot, None)
            }
            Err(e) => {
                warn!(
                    fetcher = "calendar",
                    class = failure_class(&e),
                    "calendar fetch failed"
                );
                failure(backoff, "Calendar fetch failed", &e)
            }
        }
    }

    fn read_window_now(&self) -> ReadWindow {
        let now = Utc::now();
        match self.timing.day_offset {
            Some(offset) => read_window(now, &offset),
            None => read_window(now, &chrono::Local),
        }
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// `[start, end)` of the calendar day containing `now` in `tz`, as UTC instants
/// (local midnight to the next local midnight — 23 or 25 hours on DST days).
pub fn today_window<Tz: TimeZone>(now: DateTime<Utc>, tz: &Tz) -> (DateTime<Utc>, DateTime<Utc>) {
    let today = now.with_timezone(tz).date_naive();
    let tomorrow = today.succ_opt().unwrap_or(today);
    (
        local_midnight(today, tz, now),
        local_midnight(tomorrow, tz, now + ChronoDuration::hours(24)),
    )
}

/// Events per `calendarView` page: Microsoft Graph's documented maximum for
/// `$top` is 1000 (to verify against the live API), so eight days of expanded
/// instances are normally one request.
pub const CALENDAR_PAGE_SIZE: usize = 1000;

/// The page size used when Graph answers 400 to [`CALENDAR_PAGE_SIZE`].
pub const FALLBACK_PAGE_SIZE: usize = 100;

/// Pages one calendar read may follow before it stops and says the list may be
/// incomplete.
pub const MAX_CALENDAR_PAGES: usize = 5;

/// The reason shown when a read stopped at [`MAX_CALENDAR_PAGES`].
pub const INCOMPLETE_REASON: &str =
    "Calendar has more events than one read covers; the list may be incomplete";

/// Days of invites one calendar read covers, from local midnight today.
pub const INVITE_HORIZON_DAYS: i64 = 8;

/// The one window a calendar read covers: today (what `events` shows) and the
/// next days (what `pending_invites` looks at).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadWindow {
    /// Local midnight today.
    pub start: DateTime<Utc>,
    /// The next local midnight: today's events end here.
    pub today_end: DateTime<Utc>,
    /// Local midnight [`INVITE_HORIZON_DAYS`] days after today's.
    pub end: DateTime<Utc>,
    /// Today's local date.
    pub today: NaiveDate,
    /// The first local date after the window.
    pub last: NaiveDate,
}

/// `[midnight today, +8 days)` in `tz`, with the end of today marked.
pub fn read_window<Tz: TimeZone>(now: DateTime<Utc>, tz: &Tz) -> ReadWindow {
    let (start, today_end) = today_window(now, tz);
    let today = now.with_timezone(tz).date_naive();
    let last = today
        .checked_add_signed(ChronoDuration::days(INVITE_HORIZON_DAYS))
        .unwrap_or(today);
    ReadWindow {
        start,
        today_end,
        end: local_midnight(last, tz, now + ChronoDuration::days(INVITE_HORIZON_DAYS)),
        today,
        last,
    }
}

impl ReadWindow {
    /// Does the event belong to today's list? A timed event overlaps today's
    /// local day; an all-day event (midnight-to-midnight dates, no zone) covers
    /// today's date.
    pub fn shows_today(&self, ev: &CalendarEvent) -> bool {
        let Some(start) = ev.start else { return false };
        if ev.is_all_day {
            let first = start.date_naive();
            let after = ev
                .end
                .map(|e| e.date_naive())
                .filter(|e| *e > first)
                .unwrap_or_else(|| first.succ_opt().unwrap_or(first));
            return first <= self.today && self.today < after;
        }
        let end = ev.end.unwrap_or(start);
        end > self.start && start < self.today_end
    }

    /// Cut one eight-day read into today's list and the pending invites, each
    /// sorted by start (then end, for a stable order).
    pub fn split(&self, all: Vec<CalendarEvent>) -> (Vec<CalendarEvent>, Vec<CalendarEvent>) {
        let mut pending_invites: Vec<CalendarEvent> = all
            .iter()
            .filter(|ev| self.is_pending_invite(ev))
            .cloned()
            .collect();
        pending_invites.sort_by_key(|ev| (ev.start, ev.end));
        let mut events: Vec<CalendarEvent> =
            all.into_iter().filter(|ev| self.shows_today(ev)).collect();
        events.sort_by_key(|ev| (ev.start, ev.end));
        (events, pending_invites)
    }

    /// R2 for one event as a source sees it: it starts inside the window (an all-day one: overlaps today or later), the
    /// operator did not organize it, it is not cancelled, and he has not
    /// answered. Both calendar sources use this one rule for `pending_invites`.
    pub fn is_pending_invite(&self, ev: &CalendarEvent) -> bool {
        let Some(start) = ev.start else { return false };
        let inside = if ev.is_all_day {
            // Overlaps today or later within the window. The end date is
            // exclusive (the next day's midnight) in both Graph and Google; a
            // missing or non-later end counts as one day.
            let first = start.date_naive();
            let after = ev
                .end
                .map(|e| e.date_naive())
                .filter(|e| *e > first)
                .unwrap_or_else(|| first.succ_opt().unwrap_or(first));
            first < self.last && after > self.today
        } else {
            start >= self.start && start < self.end
        };
        inside
            && !ev.is_organizer
            && !ev.is_cancelled
            && ev.status != "cancelled"
            && matches!(ev.response_status.as_str(), "notResponded" | "none")
    }
}

/// Midnight starting `date` in `tz`. A zone where midnight does not exist (a
/// DST jump at 00:00) starts the day at the first valid instant after it.
fn local_midnight<Tz: TimeZone>(
    date: NaiveDate,
    tz: &Tz,
    fallback: DateTime<Utc>,
) -> DateTime<Utc> {
    for hour in 0..4 {
        let Some(naive) = date.and_hms_opt(hour, 0, 0) else {
            continue;
        };
        if let Some(local) = tz.from_local_datetime(&naive).earliest() {
            return local.with_timezone(&Utc);
        }
    }
    fallback
}

fn is_bad_request<T>(result: &Result<T, anyhow::Error>) -> bool {
    result.as_ref().err().is_some_and(|e| {
        e.downcast_ref::<crate::data::graph_client::GraphHttpError>()
            .is_some_and(|h| h.status == reqwest::StatusCode::BAD_REQUEST)
    })
}

fn calendar_view_path(start: DateTime<Utc>, end: DateTime<Utc>, page_size: usize) -> String {
    // Plain calendarView (not delta) returns expanded instances with correct dates.
    format!(
        "/me/calendarView?startDateTime={}&endDateTime={}&$select=id,subject,start,end,responseStatus,isCancelled,webLink,location,onlineMeeting,organizer,isAllDay,isOrganizer&$top={page_size}",
        start.format("%Y-%m-%dT%H:%M:%SZ"),
        end.format("%Y-%m-%dT%H:%M:%SZ"),
    )
}

fn parse_graph_dt(s: &str) -> Option<DateTime<Utc>> {
    // Graph returns ISO 8601; strip trailing fractional seconds and ensure UTC suffix.
    let clean = s.trim_end_matches('Z').split('.').next().unwrap_or(s);
    let with_z = format!("{clean}Z");
    DateTime::parse_from_rfc3339(&with_z)
        .ok()
        .map(|dt| dt.with_timezone(&Utc))
}

fn non_empty(s: Option<String>) -> Option<String> {
    s.filter(|v| !v.trim().is_empty())
}

fn build_snapshot(
    raw_events: Vec<GraphEvent>,
    now: DateTime<Utc>,
    window: ReadWindow,
) -> CalendarSnapshot {
    let all: Vec<CalendarEvent> = raw_events
        .into_iter()
        .filter_map(|ev| {
            let start = ev
                .start
                .as_ref()
                .and_then(|d| d.date_time.as_deref())
                .and_then(parse_graph_dt);
            let end = ev
                .end
                .as_ref()
                .and_then(|d| d.date_time.as_deref())
                .and_then(parse_graph_dt);

            // Skip events with no parseable start time.
            let start_at = start?;
            let is_all_day = ev.is_all_day == Some(true);

            // calendarView returns expanded instances; subjects are always present.
            // Use "(no title)" as a safe fallback for the rare null case.
            let raw_title = ev.subject.clone().unwrap_or_default();
            let raw_title = if raw_title.trim().is_empty() {
                "(no title)".to_owned()
            } else {
                raw_title
            };

            // Normalize Graph's "Canceled: Foo" title prefix → strip prefix, force status.
            let (title, forced_cancelled) = match raw_title.strip_prefix("Canceled: ") {
                Some(rest) => (rest.to_owned(), true),
                None => (raw_title, false),
            };

            let response = ev
                .response_status
                .as_ref()
                .and_then(|r| r.response.clone())
                .unwrap_or_default();

            let is_cancelled = forced_cancelled || ev.is_cancelled == Some(true);
            let status = if is_cancelled {
                "cancelled".to_owned()
            } else {
                response.clone()
            };

            let is_now = !is_all_day
                && status != "cancelled"
                && status != "declined"
                && start_at <= now
                && end.is_some_and(|e| e > now);

            Some(CalendarEvent {
                id: ev.id.unwrap_or_default(),
                start,
                end,
                title,
                status,
                is_now,
                web_link: non_empty(ev.web_link),
                location: non_empty(ev.location.and_then(|l| l.display_name)),
                online_meeting_url: non_empty(ev.online_meeting.and_then(|m| m.join_url)),
                organizer: non_empty(
                    ev.organizer
                        .and_then(|o| o.email_address)
                        .and_then(|a| a.name),
                ),
                is_cancelled,
                response_status: response,
                is_all_day,
                is_organizer: ev.is_organizer == Some(true),
                account: None,
                dedupe_key: None,
            })
        })
        .collect();

    let (events, pending_invites) = window.split(all);

    let (next_event, sweater) = next_and_sweater(&events, now);

    let state = if events.is_empty() {
        SourceState::Empty
    } else {
        SourceState::Fresh
    };
    CalendarSnapshot {
        events,
        pending_invites,
        next: next_event,
        sweater,
        stale: false,
        error: None,
        generated_at: Some(now),
        state,
        updated_at: Some(now),
        auth_prompt: None,
        retry_at: None,
        accounts: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    /// A three-day all-day invite, 12-10 to 12-12: Graph's end is the
    /// exclusive next-day midnight.
    fn trip() -> GraphEvent {
        serde_json::from_value(serde_json::json!({
            "id": "trip",
            "subject": "Offsite",
            "isAllDay": true,
            "isOrganizer": false,
            "responseStatus": {"response": "notResponded"},
            "start": {"dateTime": "2026-12-10T00:00:00.0000000"},
            "end": {"dateTime": "2026-12-13T00:00:00.0000000"},
        }))
        .unwrap()
    }

    fn kept(tz: FixedOffset, y: i32, m: u32, d: u32, h: u32) -> bool {
        let now = tz
            .with_ymd_and_hms(y, m, d, h, 0, 0)
            .unwrap()
            .with_timezone(&Utc);
        !build_snapshot(vec![trip()], now, read_window(now, &tz))
            .pending_invites
            .is_empty()
    }

    #[test]
    fn a_multi_day_all_day_invite_stays_through_its_last_local_date() {
        for tz in [
            FixedOffset::west_opt(6 * 3600).unwrap(),
            FixedOffset::east_opt(9 * 3600).unwrap(),
        ] {
            assert!(kept(tz, 2026, 12, 10, 12), "first day");
            assert!(kept(tz, 2026, 12, 11, 12), "middle day");
            assert!(kept(tz, 2026, 12, 12, 23), "last day, 23:00");
            assert!(!kept(tz, 2026, 12, 13, 0), "gone once the 13th starts");
        }
    }
}
