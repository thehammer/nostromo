//! Central time (`America/Chicago`) for the Stand-up tab.
//!
//! The meeting is at 10:00 am Central whatever the process or the Mac's time
//! zone is, so every date and time the tab shows is formatted here. Nothing in
//! this module reads `TZ` or the local zone.

use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Timelike, Utc, Weekday};
use chrono_tz::America::Chicago;

/// The Central calendar date of `at`.
pub fn central_date<Tz: TimeZone>(at: &DateTime<Tz>) -> NaiveDate {
    at.with_timezone(&Chicago).date_naive()
}

/// The first instant of `date` in Central time (midnight), in UTC. Used to
/// wake at the next Central midnight.
pub fn central_midnight_utc(date: NaiveDate) -> DateTime<Utc> {
    let naive = date.and_hms_opt(0, 0, 0).expect("midnight exists");
    match Chicago.from_local_datetime(&naive) {
        chrono::LocalResult::Single(t) => t.with_timezone(&Utc),
        chrono::LocalResult::Ambiguous(earliest, _) => earliest.with_timezone(&Utc),
        // Midnight skipped by a DST jump (not in Chicago, but stay total).
        chrono::LocalResult::None => Utc.from_utc_datetime(&naive),
    }
}

fn weekday_name(w: Weekday) -> &'static str {
    match w {
        Weekday::Mon => "Mon",
        Weekday::Tue => "Tue",
        Weekday::Wed => "Wed",
        Weekday::Thu => "Thu",
        Weekday::Fri => "Fri",
        Weekday::Sat => "Sat",
        Weekday::Sun => "Sun",
    }
}

/// `Fri 3-12`: weekday, month and day without leading zeros.
pub fn date_line(date: NaiveDate) -> String {
    format!(
        "{} {}-{}",
        weekday_name(date.weekday()),
        date.month(),
        date.day()
    )
}

/// `10:00 am CT` / `9:45 pm CT`: 12-hour clock, no leading zero on the hour,
/// lowercase am/pm.
pub fn time_line<Tz: TimeZone>(at: &DateTime<Tz>) -> String {
    let local = at.with_timezone(&Chicago);
    let (hour, minute) = (local.hour(), local.minute());
    let suffix = if hour < 12 { "am" } else { "pm" };
    let hour12 = match hour % 12 {
        0 => 12,
        h => h,
    };
    format!("{hour12}:{minute:02} {suffix} CT")
}

/// `Fri 3-12 10:00 am CT`, or with the year (`Fri 3-12-2027 10:00 am CT`)
/// when `with_year`.
pub fn stamp<Tz: TimeZone>(at: &DateTime<Tz>, with_year: bool) -> String {
    let local = at.with_timezone(&Chicago);
    let date = local.date_naive();
    let day = if with_year {
        format!(
            "{} {}-{}-{}",
            weekday_name(date.weekday()),
            date.month(),
            date.day(),
            date.year()
        )
    } else {
        date_line(date)
    };
    format!("{day} {}", time_line(&local))
}

/// `start → end`, the year added to both ends when they fall in different
/// Central years.
pub fn window_line<Tz: TimeZone>(start: &DateTime<Tz>, end: &DateTime<Tz>) -> String {
    let with_year = central_date(start).year() != central_date(end).year();
    format!("{} → {}", stamp(start, with_year), stamp(end, with_year))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;

    fn at(s: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(s).unwrap()
    }

    #[test]
    fn formats_without_leading_zeros() {
        assert_eq!(
            stamp(&at("2027-03-12T10:00:00-06:00"), false),
            "Fri 3-12 10:00 am CT"
        );
        assert_eq!(
            stamp(&at("2027-11-05T10:00:00-05:00"), false),
            "Fri 11-5 10:00 am CT"
        );
        assert_eq!(time_line(&at("2026-12-02T09:45:00-06:00")), "9:45 am CT");
        assert_eq!(time_line(&at("2026-12-03T03:45:00Z")), "9:45 pm CT");
        assert_eq!(time_line(&at("2026-12-02T12:05:00-06:00")), "12:05 pm CT");
        assert_eq!(time_line(&at("2026-12-02T00:05:00-06:00")), "12:05 am CT");
    }

    #[test]
    fn dst_window_uses_the_zone_not_the_stored_offset() {
        // Spring: 10:00-06:00 and 10:00-05:00 are both 10:00 am Central.
        assert_eq!(
            window_line(
                &at("2027-03-12T10:00:00-06:00"),
                &at("2027-03-15T10:00:00-05:00")
            ),
            "Fri 3-12 10:00 am CT → Mon 3-15 10:00 am CT"
        );
        assert_eq!(
            window_line(
                &at("2027-11-05T10:00:00-05:00"),
                &at("2027-11-08T10:00:00-06:00")
            ),
            "Fri 11-5 10:00 am CT → Mon 11-8 10:00 am CT"
        );
        // An offset that is not Central is converted.
        assert_eq!(time_line(&at("2026-12-02T16:00:00Z")), "10:00 am CT");
        assert_eq!(time_line(&at("2027-07-02T15:00:00Z")), "10:00 am CT");
    }

    #[test]
    fn year_is_added_to_both_ends_across_years() {
        assert_eq!(
            window_line(
                &at("2026-12-29T10:00:00-06:00"),
                &at("2027-01-04T10:00:00-06:00")
            ),
            "Tue 12-29-2026 10:00 am CT → Mon 1-4-2027 10:00 am CT"
        );
    }

    #[test]
    fn date_is_the_central_date() {
        assert_eq!(
            central_date(&at("2026-12-03T04:30:00Z")),
            NaiveDate::from_ymd_opt(2026, 12, 2).unwrap()
        );
        assert_eq!(
            date_line(NaiveDate::from_ymd_opt(2026, 12, 2).unwrap()),
            "Wed 12-2"
        );
    }

    #[test]
    fn midnight_follows_dst() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        assert_eq!(
            central_midnight_utc(d).to_rfc3339(),
            "2026-12-03T06:00:00+00:00"
        );
        let d = NaiveDate::from_ymd_opt(2027, 7, 3).unwrap();
        assert_eq!(
            central_midnight_utc(d).to_rfc3339(),
            "2027-07-03T05:00:00+00:00"
        );
    }
}
