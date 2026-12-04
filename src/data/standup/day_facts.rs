//! What the calendar says about a day that has no report file.
//!
//! The Stand-up tab never reads the calendar itself. A [`StandupDayFacts`]
//! provider answers for a date and [`derive_today`] turns the answer into the
//! derived day state the tab shows when today has no `.json`.
//!
//! This version ships only [`UnknownDayFacts`]: nothing here waits on a real
//! calendar source.

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

/// What the calendar says about the meeting on one date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DayFacts {
    /// The provider cannot say.
    Unknown,
    /// The calendar was read and there is no instance of the meeting that day.
    NoInstance,
    /// An instance exists.
    Instance {
        start: DateTime<Utc>,
        cancelled: bool,
        declined: bool,
    },
}

/// The derived state of a day without a report file. Never stored in a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DerivedDay {
    Unknown,
    NoMeeting,
    Cancelled,
    Declined,
    Upcoming,
    Missed,
}

/// Supplies [`DayFacts`].
///
/// **A provider that cannot answer must return [`DayFacts::Unknown`]: never
/// guess.** Calendar unavailable, stale or not set up all mean `Unknown`; the
/// tab would rather say nothing than say "no meeting" about a meeting that
/// happened.
pub trait StandupDayFacts: Send + Sync {
    fn for_date(&self, date: NaiveDate) -> DayFacts;

    /// Fires when the answers may have changed (the calendar refreshed).
    fn changed(&self) -> Option<watch::Receiver<()>>;
}

/// The provider that always answers [`DayFacts::Unknown`].
pub struct UnknownDayFacts;

impl StandupDayFacts for UnknownDayFacts {
    fn for_date(&self, _date: NaiveDate) -> DayFacts {
        DayFacts::Unknown
    }

    fn changed(&self) -> Option<watch::Receiver<()>> {
        None
    }
}

/// The derived state for a day, given what the calendar says and the time.
/// Cancelled wins over declined; an instance exactly at `now` has started.
pub fn derive_today(facts: &DayFacts, now: DateTime<Utc>) -> DerivedDay {
    match facts {
        DayFacts::Unknown => DerivedDay::Unknown,
        DayFacts::NoInstance => DerivedDay::NoMeeting,
        DayFacts::Instance {
            cancelled: true, ..
        } => DerivedDay::Cancelled,
        DayFacts::Instance { declined: true, .. } => DerivedDay::Declined,
        DayFacts::Instance { start, .. } if now < *start => DerivedDay::Upcoming,
        DayFacts::Instance { .. } => DerivedDay::Missed,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn instance(cancelled: bool, declined: bool) -> DayFacts {
        DayFacts::Instance {
            start: t("2026-12-02T16:00:00Z"),
            cancelled,
            declined,
        }
    }

    #[test]
    fn derives_every_state() {
        let before = t("2026-12-02T15:50:00Z");
        let after = t("2026-12-02T16:31:00Z");
        assert_eq!(
            derive_today(&DayFacts::Unknown, before),
            DerivedDay::Unknown
        );
        assert_eq!(
            derive_today(&DayFacts::NoInstance, before),
            DerivedDay::NoMeeting
        );
        assert_eq!(
            derive_today(&instance(true, false), before),
            DerivedDay::Cancelled
        );
        assert_eq!(
            derive_today(&instance(false, true), before),
            DerivedDay::Declined
        );
        assert_eq!(
            derive_today(&instance(false, false), before),
            DerivedDay::Upcoming
        );
        assert_eq!(
            derive_today(&instance(false, false), after),
            DerivedDay::Missed
        );
    }

    #[test]
    fn cancelled_wins_over_declined() {
        assert_eq!(
            derive_today(&instance(true, true), t("2026-12-02T15:50:00Z")),
            DerivedDay::Cancelled
        );
    }

    #[test]
    fn an_instance_exactly_at_now_has_started() {
        assert_eq!(
            derive_today(&instance(false, false), t("2026-12-02T16:00:00Z")),
            DerivedDay::Missed
        );
    }

    #[test]
    fn the_stub_never_guesses() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 2).unwrap();
        assert_eq!(UnknownDayFacts.for_date(date), DayFacts::Unknown);
        assert!(UnknownDayFacts.changed().is_none());
    }
}
