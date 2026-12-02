//! The read-only view of calendar instances other daemon components read.
//!
//! It is Fred calendar data: class `ServerClass::Sensitive`
//! (`src/ipc/peer.rs`). These types derive no `Serialize`, so nothing can put
//! them on a wire by accident; any future `ServerMsg` built from them must be
//! listed with `FredState` in `classify_server_msg`. Ids, UTC instants and
//! flags only: no title, location, attendee or body field exists.
//!
//! The source deals in instants; the **reader** turns a local date into a UTC
//! range.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Duration, Utc};

/// How old the upcoming read may be and still answer.
const UPCOMING_FRESH: Duration = Duration::seconds(180);
/// How old a series read may be and still answer.
const SERIES_FRESH: Duration = Duration::hours(2);

#[derive(Clone, Debug, PartialEq)]
pub struct CalendarView {
    pub state: MonitorState,
    pub accounts: Vec<AccountView>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorState {
    NotSetUp(NotSetUpWhy),
    Running,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotSetUpWhy {
    MonitorOff,
    FredOff,
    NoMicrosoftAccount,
    GraphNotConfigured,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountView {
    pub account: String,
    pub upcoming: ReadState,
    /// By raw series id.
    pub series: BTreeMap<String, ReadState>,
    /// Raw ids of the watched series beyond the monitor's watch limit: they
    /// are not read.
    pub over_limit: BTreeSet<String>,
}

/// The last **successful** read of a source, and how the latest try went.
#[derive(Clone, Debug, PartialEq)]
pub struct ReadState {
    pub status: ReadStatus,
    pub covers: Option<(DateTime<Utc>, DateTime<Utc>)>,
    pub instances: Vec<InstanceFacts>,
    /// How many items of that read were skipped (left out because they could
    /// not be understood). 0: the read is complete. A read with skipped items
    /// never answers for its range: an instance may be missing.
    pub skipped: usize,
}

impl ReadState {
    pub fn never_read() -> Self {
        Self {
            status: ReadStatus::NeverRead,
            covers: None,
            instances: Vec::new(),
            skipped: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReadStatus {
    NeverRead,
    Fresh {
        read_at: DateTime<Utc>,
    },
    Failing {
        last_good: Option<DateTime<Utc>>,
        why: UnavailableWhy,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnavailableWhy {
    SignedOut,
    Throttled { until: DateTime<Utc> },
    Error,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InstanceFacts {
    pub series_id: Option<String>,
    pub instance_id: String,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub cancelled: bool,
    pub declined: bool,
    pub all_day: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Upcoming,
    Started,
    Ended,
}

impl InstanceFacts {
    pub fn phase(&self, now: DateTime<Utc>) -> Phase {
        if now < self.start {
            Phase::Upcoming
        } else if now < self.end {
            Phase::Started
        } else {
            Phase::Ended
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Lookup {
    /// Read; these are the instances (empty: there is none).
    Known(Vec<InstanceFacts>),
    Unknown(UnknownWhy),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnknownWhy {
    NotSetUp(NotSetUpWhy),
    UnknownAccount,
    NeverRead,
    Unavailable(UnavailableWhy),
    Stale {
        since: DateTime<Utc>,
    },
    /// The read covers the range but skipped items, so it cannot say the
    /// range holds nothing.
    Incomplete {
        skipped: usize,
    },
    /// The series is watched beyond the monitor's limit, so it is not read.
    OverWatchLimit,
    OutOfRange,
}

impl CalendarView {
    pub fn not_set_up(why: NotSetUpWhy) -> Self {
        Self {
            state: MonitorState::NotSetUp(why),
            accounts: Vec::new(),
        }
    }

    /// The instances of `series_id` on `account` whose start is in
    /// `[from, to)`, as of `now`.
    pub fn series_instances(
        &self,
        account: &str,
        series_id: &str,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Lookup {
        if let MonitorState::NotSetUp(why) = self.state {
            return Lookup::Unknown(UnknownWhy::NotSetUp(why));
        }
        let Some(acct) = self.accounts.iter().find(|a| a.account == account) else {
            return Lookup::Unknown(UnknownWhy::UnknownAccount);
        };
        let sources = [
            (Some(&acct.upcoming), UPCOMING_FRESH),
            (acct.series.get(series_id), SERIES_FRESH),
        ];
        let mut stale: Option<DateTime<Utc>> = None;
        let mut incomplete: Option<usize> = None;
        let mut failing: Option<UnavailableWhy> = None;
        let mut read_something = false;
        for (state, max_age) in sources {
            let Some(state) = state else { continue };
            let last_good = match &state.status {
                ReadStatus::NeverRead => None,
                ReadStatus::Fresh { read_at } => Some(*read_at),
                ReadStatus::Failing { last_good, .. } => *last_good,
            };
            let usable =
                last_good.filter(|_| state.covers.is_some_and(|(a, b)| a <= from && to <= b));
            match (usable, &state.status) {
                (Some(at), _) if now - at <= max_age && state.skipped == 0 => {
                    return Lookup::Known(pick(state, series_id, from, to));
                }
                (Some(at), _) if now - at <= max_age => {
                    incomplete = incomplete.max(Some(state.skipped));
                }
                (Some(at), _) => stale = stale.max(Some(at)),
                (None, ReadStatus::Failing { why, .. }) => {
                    failing.get_or_insert(*why);
                }
                (None, _) => {}
            }
            read_something |= last_good.is_some();
        }
        if let Some(since) = stale {
            return Lookup::Unknown(UnknownWhy::Stale { since });
        }
        if let Some(skipped) = incomplete {
            return Lookup::Unknown(UnknownWhy::Incomplete { skipped });
        }
        if let Some(why) = failing {
            return Lookup::Unknown(UnknownWhy::Unavailable(why));
        }
        if acct.over_limit.contains(series_id) {
            return Lookup::Unknown(UnknownWhy::OverWatchLimit);
        }
        if read_something {
            return Lookup::Unknown(UnknownWhy::OutOfRange);
        }
        Lookup::Unknown(UnknownWhy::NeverRead)
    }
}

fn pick(
    state: &ReadState,
    series_id: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<InstanceFacts> {
    let mut out: Vec<InstanceFacts> = state
        .instances
        .iter()
        .filter(|i| i.series_id.as_deref() == Some(series_id) && i.start >= from && i.start < to)
        .cloned()
        .collect();
    out.sort_by_key(|i| i.start);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn t(h: u32, m: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 20, h, m, 0).unwrap()
    }

    fn inst(series: Option<&str>, id: &str, start: DateTime<Utc>) -> InstanceFacts {
        InstanceFacts {
            series_id: series.map(str::to_owned),
            instance_id: id.to_owned(),
            start,
            end: start + Duration::minutes(30),
            cancelled: false,
            declined: false,
            all_day: false,
        }
    }

    fn fresh(
        at: DateTime<Utc>,
        covers: (DateTime<Utc>, DateTime<Utc>),
        i: Vec<InstanceFacts>,
    ) -> ReadState {
        ReadState {
            status: ReadStatus::Fresh { read_at: at },
            covers: Some(covers),
            instances: i,
            skipped: 0,
        }
    }

    fn view(upcoming: ReadState, series: Vec<(&str, ReadState)>) -> CalendarView {
        CalendarView {
            state: MonitorState::Running,
            accounts: vec![AccountView {
                account: "work".into(),
                upcoming,
                series: series.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
                over_limit: BTreeSet::new(),
            }],
        }
    }

    const NOW: (u32, u32) = (10, 0);

    fn ask(v: &CalendarView, acct: &str) -> Lookup {
        v.series_instances(acct, "S", t(9, 0), t(18, 0), t(NOW.0, NOW.1))
    }

    #[test]
    fn answers_from_a_fresh_covering_upcoming_read_with_the_asked_series_only() {
        let v = view(
            fresh(
                t(9, 59),
                (t(0, 0), t(23, 0)),
                vec![
                    inst(Some("S"), "i1", t(10, 30)),
                    inst(Some("S"), "i0", t(8, 0)),
                    inst(Some("O"), "i2", t(11, 0)),
                    inst(None, "i3", t(12, 0)),
                ],
            ),
            vec![],
        );
        let Lookup::Known(got) = ask(&v, "work") else {
            panic!("known")
        };
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].instance_id, "i1");
        assert_eq!(got[0].phase(t(10, 0)), Phase::Upcoming);
        assert_eq!(got[0].phase(t(10, 30)), Phase::Started);
        assert_eq!(got[0].phase(t(11, 0)), Phase::Ended);
    }

    #[test]
    fn a_fresh_read_with_no_instance_is_known_and_empty() {
        let v = view(fresh(t(9, 59), (t(0, 0), t(23, 0)), vec![]), vec![]);
        assert_eq!(ask(&v, "work"), Lookup::Known(vec![]));
    }

    #[test]
    fn falls_back_to_the_series_read_for_a_past_range() {
        let v = view(
            fresh(t(9, 59), (t(9, 30), t(23, 0)), vec![]),
            vec![(
                "S",
                fresh(
                    t(9, 0),
                    (t(0, 0), t(23, 0)),
                    vec![inst(Some("S"), "i1", t(9, 30))],
                ),
            )],
        );
        let Lookup::Known(got) = ask(&v, "work") else {
            panic!("known")
        };
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn every_reason_it_cannot_answer() {
        let ok = fresh(t(9, 59), (t(0, 0), t(23, 0)), vec![]);
        let not_set = CalendarView::not_set_up(NotSetUpWhy::FredOff);
        assert_eq!(
            ask(&not_set, "work"),
            Lookup::Unknown(UnknownWhy::NotSetUp(NotSetUpWhy::FredOff))
        );
        assert_eq!(
            ask(&view(ok.clone(), vec![]), "home"),
            Lookup::Unknown(UnknownWhy::UnknownAccount)
        );
        assert_eq!(
            ask(&view(ReadState::never_read(), vec![]), "work"),
            Lookup::Unknown(UnknownWhy::NeverRead)
        );
        let failing = ReadState {
            status: ReadStatus::Failing {
                last_good: None,
                why: UnavailableWhy::SignedOut,
            },
            covers: None,
            instances: vec![],
            skipped: 0,
        };
        assert_eq!(
            ask(&view(failing, vec![]), "work"),
            Lookup::Unknown(UnknownWhy::Unavailable(UnavailableWhy::SignedOut))
        );
        let old = fresh(t(9, 0), (t(0, 0), t(23, 0)), vec![]);
        assert_eq!(
            ask(&view(old, vec![]), "work"),
            Lookup::Unknown(UnknownWhy::Stale { since: t(9, 0) })
        );
        let narrow = fresh(t(9, 59), (t(9, 30), t(12, 0)), vec![]);
        assert_eq!(
            ask(&view(narrow, vec![]), "work"),
            Lookup::Unknown(UnknownWhy::OutOfRange)
        );
    }

    #[test]
    fn a_failing_source_with_a_recent_good_read_still_answers() {
        let mut r = fresh(
            t(9, 59),
            (t(0, 0), t(23, 0)),
            vec![inst(Some("S"), "i1", t(10, 30))],
        );
        r.status = ReadStatus::Failing {
            last_good: Some(t(9, 59)),
            why: UnavailableWhy::Error,
        };
        assert!(matches!(ask(&view(r, vec![]), "work"), Lookup::Known(v) if v.len() == 1));
    }

    #[test]
    fn a_read_with_skipped_items_is_not_known_for_its_range() {
        let mut r = fresh(t(9, 59), (t(0, 0), t(23, 0)), vec![]);
        r.skipped = 2;
        assert_eq!(
            ask(&view(r.clone(), vec![]), "work"),
            Lookup::Unknown(UnknownWhy::Incomplete { skipped: 2 })
        );
        // Another complete source still answers.
        let series = fresh(t(9, 0), (t(0, 0), t(23, 0)), vec![]);
        assert_eq!(
            ask(&view(r.clone(), vec![("S", series)]), "work"),
            Lookup::Known(vec![])
        );
        // It ranks after Stale and before Unavailable.
        let old = fresh(t(7, 0), (t(0, 0), t(23, 0)), vec![]);
        assert_eq!(
            ask(&view(r.clone(), vec![("S", old)]), "work"),
            Lookup::Unknown(UnknownWhy::Stale { since: t(7, 0) })
        );
        let failing = ReadState {
            status: ReadStatus::Failing {
                last_good: None,
                why: UnavailableWhy::Error,
            },
            ..ReadState::never_read()
        };
        assert_eq!(
            ask(&view(r, vec![("S", failing)]), "work"),
            Lookup::Unknown(UnknownWhy::Incomplete { skipped: 2 })
        );
    }

    #[test]
    fn a_series_beyond_the_watch_limit_is_unknown_for_that_reason() {
        let narrow = fresh(t(9, 59), (t(9, 30), t(12, 0)), vec![]);
        let mut v = view(narrow, vec![]);
        v.accounts[0].over_limit.insert("S".into());
        assert_eq!(ask(&v, "work"), Lookup::Unknown(UnknownWhy::OverWatchLimit));
        // Another series is only out of range.
        assert_eq!(
            v.series_instances("work", "O", t(9, 0), t(18, 0), t(10, 0)),
            Lookup::Unknown(UnknownWhy::OutOfRange)
        );
        // The upcoming read still answers for it when it covers.
        v.accounts[0].upcoming = fresh(t(9, 59), (t(0, 0), t(23, 0)), vec![]);
        assert_eq!(ask(&v, "work"), Lookup::Known(vec![]));
    }
}
