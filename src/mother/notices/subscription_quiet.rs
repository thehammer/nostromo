//! The quiet rule: has a subscribed series gone quiet?
//!
//! A subscription to a series fires only for an occurrence the calendar source
//! announces. When the organiser re-creates a meeting series, the old series
//! id ends and a new one begins, and a subscription keyed to the old id
//! silently matches nothing. The calendar monitor's series read (see
//! `data::calendar_monitor`) summarises what it saw of each watched series;
//! [`assess`] decides, from that summary alone, whether a subscription has gone
//! quiet. Pure: no clock, no state, no output. Titles are never read.

use super::calendar_source::{SeriesActivity, SeriesActivityRead};
use super::subscription::Subscription;

/// Why a subscription is quiet. The names are what the audit and the log carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuietCase {
    /// Its series had instances in the last 31 days and has none ahead (the
    /// re-created-series case).
    PastOnly,
    /// No instance in either window, or an id names no series (probably
    /// mistyped or deleted).
    None,
}

impl QuietCase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PastOnly => "past_only",
            Self::None => "none",
        }
    }
}

/// What a read says about one subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Quiet {
        case: QuietCase,
        /// How many series ids the subscription names.
        series: usize,
        /// Instances in the last 31 days, summed over the ids.
        past: usize,
    },
    NotQuiet,
    /// No evidence either way: never causes or clears a warning.
    Unknown,
}

/// Is `sub` quiet according to `read`?
///
/// - Only series-form subscriptions are assessed, and only on the read's account.
/// - Any id with an announceable instance ahead: `NotQuiet` (even if the other
///   ids are absent), so keeping an old id beside a working new one is never noisy.
/// - Quiet only if every id has an answer (`Known` with nothing ahead, or
///   `NotFound`); an id with no answer makes the rest `Unknown`.
pub fn assess(sub: &Subscription, read: &SeriesActivityRead) -> Verdict {
    let series = sub.series_all();
    if !sub.is_series_form()
        || series.is_empty()
        || series.iter().any(|s| s.account != read.account)
    {
        return Verdict::Unknown;
    }
    let answers: Vec<Option<&SeriesActivity>> = series
        .iter()
        .map(|s| read.series.get(&s.series_id))
        .collect();
    if answers
        .iter()
        .any(|a| matches!(a, Some(SeriesActivity::Known { ahead, .. }) if *ahead > 0))
    {
        return Verdict::NotQuiet;
    }
    if answers.iter().any(Option::is_none) {
        return Verdict::Unknown;
    }
    let past: usize = answers
        .iter()
        .flatten()
        .map(|a| match a {
            SeriesActivity::Known { past, .. } => *past,
            SeriesActivity::NotFound => 0,
        })
        .sum();
    Verdict::Quiet {
        case: if past > 0 {
            QuietCase::PastOnly
        } else {
            QuietCase::None
        },
        series: series.len(),
        past,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::mother::notices::subscription::resolve;

    const A: &str = "SeriesA=";
    const B: &str = "SeriesB=";

    fn sub_with(calendar: &str) -> Subscription {
        let text = format!(
            "[[subscriptions]]\nname = \"standup\"\nfocus = \"teri\"\ncalendar = {calendar}\naction = \"/x\"\n"
        );
        let value: toml::Value = toml::from_str(&text).unwrap();
        let (set, warnings) = resolve(value.get("subscriptions"));
        assert!(warnings.is_empty(), "{warnings:?}");
        set.subscriptions()[0].clone()
    }

    fn two_ids() -> Subscription {
        sub_with(&format!(
            "{{ account = \"work\", series_ids = [\"{A}\", \"{B}\"] }}"
        ))
    }

    fn one_id() -> Subscription {
        sub_with(&format!("{{ account = \"work\", series_id = \"{A}\" }}"))
    }

    fn read(account: &str, pairs: &[(&str, SeriesActivity)]) -> SeriesActivityRead {
        SeriesActivityRead {
            account: account.to_owned(),
            series: pairs
                .iter()
                .map(|(id, a)| ((*id).to_owned(), *a))
                .collect::<BTreeMap<_, _>>(),
        }
    }

    fn known(past: usize, ahead: usize) -> SeriesActivity {
        SeriesActivity::Known { past, ahead }
    }

    #[test]
    fn past_instances_and_nothing_ahead_is_past_only() {
        assert_eq!(
            assess(&one_id(), &read("work", &[(A, known(22, 0))])),
            Verdict::Quiet {
                case: QuietCase::PastOnly,
                series: 1,
                past: 22
            }
        );
    }

    #[test]
    fn nothing_in_either_window_or_not_found_is_none() {
        assert_eq!(
            assess(&one_id(), &read("work", &[(A, known(0, 0))])),
            Verdict::Quiet {
                case: QuietCase::None,
                series: 1,
                past: 0
            }
        );
        assert_eq!(
            assess(
                &two_ids(),
                &read(
                    "work",
                    &[(A, SeriesActivity::NotFound), (B, SeriesActivity::NotFound)]
                )
            ),
            Verdict::Quiet {
                case: QuietCase::None,
                series: 2,
                past: 0
            }
        );
    }

    #[test]
    fn past_counts_sum_over_ids_and_not_found_counts_zero() {
        assert_eq!(
            assess(
                &two_ids(),
                &read("work", &[(A, known(3, 0)), (B, SeriesActivity::NotFound)])
            ),
            Verdict::Quiet {
                case: QuietCase::PastOnly,
                series: 2,
                past: 3
            }
        );
    }

    #[test]
    fn any_id_with_something_ahead_is_not_quiet() {
        let sub = two_ids();
        assert_eq!(
            assess(&sub, &read("work", &[(A, known(20, 0)), (B, known(0, 5))])),
            Verdict::NotQuiet
        );
        // Even when the other id has no answer.
        assert_eq!(
            assess(&sub, &read("work", &[(B, known(0, 1))])),
            Verdict::NotQuiet
        );
    }

    #[test]
    fn weekly_biweekly_and_monthly_series_between_occurrences_are_not_quiet() {
        // The read only counts what is ahead; one instance of any cadence is enough.
        for ahead in [1, 1, 1] {
            assert_eq!(
                assess(&one_id(), &read("work", &[(A, known(4, ahead))])),
                Verdict::NotQuiet
            );
        }
    }

    #[test]
    fn an_id_with_no_answer_is_unknown() {
        assert_eq!(
            assess(&two_ids(), &read("work", &[(B, known(0, 0))])),
            Verdict::Unknown
        );
    }

    #[test]
    fn another_account_or_an_exact_instance_is_unknown() {
        assert_eq!(
            assess(&one_id(), &read("home", &[(A, known(5, 0))])),
            Verdict::Unknown
        );
        let exact = sub_with("{ account = \"work\", instance_id = \"Inst1=\" }");
        assert_eq!(
            assess(&exact, &read("work", &[("Inst1=", known(5, 0))])),
            Verdict::Unknown
        );
        let occurrence = sub_with(&format!(
            "{{ account = \"work\", series_id = \"{A}\", instance_id = \"Inst1=\" }}"
        ));
        assert_eq!(
            assess(&occurrence, &read("work", &[(A, known(5, 0))])),
            Verdict::Unknown
        );
    }
}
