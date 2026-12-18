//! The bounds on what a person or Perri may write into a manual state.
//!
//! One set of rules, shared by every write path (the Mac verb, MCP and the
//! device Act): a refusal is always [`QueueOpError::InvalidArgs`] with a closed
//! detail word, never the offending text.

use chrono::{DateTime, Duration, NaiveDate, TimeZone, Utc};

use super::clock::QueueClock;
use super::handle::QueueOpError;
use crate::approvals::device::is_hidden_char;

/// A reason is at most this many Unicode scalars, after trimming.
pub const MAX_REASON_SCALARS: usize = 140;
/// The person a PR is deferred to: a GitHub login's length.
pub const MAX_DEFERRED_TO: usize = 39;
/// `until` is at most this far ahead.
pub const MAX_UNTIL_DAYS: i64 = 30;
/// A defer with no `until` comes back after this long.
pub const DEFAULT_DEFER_DAYS: i64 = 7;
/// The longest a zone's clocks skip (a DST gap), in minutes.
const MAX_GAP_MINUTES: i64 = 180;

/// A reason: required, one line, 1–140 scalars after trimming, and no
/// character a person cannot see for what it is.  Every control character
/// (line breaks and tabs included), every format character (bidi overrides,
/// zero-width) and the line and paragraph separators are refused, by the rule
/// the approvals use for `hidden_characters`.  Returns the trimmed reason.
pub fn reason(raw: &str) -> Result<String, QueueOpError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(QueueOpError::InvalidArgs("reason_empty"));
    }
    if trimmed.chars().any(|c| c.is_control() || is_hidden_char(c)) {
        return Err(QueueOpError::InvalidArgs("reason_characters"));
    }
    if trimmed.chars().count() > MAX_REASON_SCALARS {
        return Err(QueueOpError::InvalidArgs("reason_too_long"));
    }
    Ok(trimmed.to_owned())
}

/// The person a PR is deferred to: 1–39 characters of `[A-Za-z0-9-]`, with a
/// leading `@` dropped.  Kept as typed (case included).
pub fn deferred_to(raw: &str) -> Result<String, QueueOpError> {
    let name = raw.strip_prefix('@').unwrap_or(raw);
    let ok = !name.is_empty()
        && name.chars().count() <= MAX_DEFERRED_TO
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if ok {
        Ok(name.to_owned())
    } else {
        Err(QueueOpError::InvalidArgs("deferred_to"))
    }
}

/// When a state comes back: an RFC 3339 instant, or `YYYY-MM-DD` meaning
/// 00:00 of that day in the clock's zone (the first valid instant after it
/// when that midnight does not exist).  Strictly in the future, and at most
/// [`MAX_UNTIL_DAYS`] ahead.
pub fn until(raw: &str, clock: &dyn QueueClock) -> Result<DateTime<Utc>, QueueOpError> {
    let raw = raw.trim();
    let at = if let Ok(t) = DateTime::parse_from_rfc3339(raw) {
        t.with_timezone(&Utc)
    } else if let Ok(day) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        let midnight = day
            .and_hms_opt(0, 0, 0)
            .ok_or(QueueOpError::InvalidArgs("until_format"))?;
        // Where the clocks skip midnight (a DST change at 00:00), the day
        // starts at the first minute that exists.
        let zone = clock.zone();
        (0..=MAX_GAP_MINUTES)
            .find_map(|m| {
                zone.from_local_datetime(&(midnight + Duration::minutes(m)))
                    .earliest()
            })
            .ok_or(QueueOpError::InvalidArgs("until_format"))?
            .with_timezone(&Utc)
    } else {
        return Err(QueueOpError::InvalidArgs("until_format"));
    };
    let now = clock.now();
    if at <= now {
        return Err(QueueOpError::InvalidArgs("until_past"));
    }
    if at > now + Duration::days(MAX_UNTIL_DAYS) {
        return Err(QueueOpError::InvalidArgs("until_too_far"));
    }
    Ok(at)
}

/// The default `until` of a defer.
pub fn default_defer_until(clock: &dyn QueueClock) -> DateTime<Utc> {
    clock.now() + Duration::days(DEFAULT_DEFER_DAYS)
}

/// `owner/name` and a PR number above zero.
pub fn pr(repo: &str, number: u64) -> Result<(), QueueOpError> {
    if !crate::data::authored_prs::snapshot::valid_repo(repo) {
        return Err(QueueOpError::InvalidArgs("repo"));
    }
    if number == 0 {
        return Err(QueueOpError::InvalidArgs("number"));
    }
    Ok(())
}

/// Refuse an argument the verb does not take.  `given` are the argument names
/// the caller received; `allowed` the verb's.
pub fn known_arguments(given: &[&str], allowed: &[&str]) -> Result<(), QueueOpError> {
    if given.iter().all(|g| allowed.contains(g)) {
        Ok(())
    } else {
        Err(QueueOpError::InvalidArgs("unknown_argument"))
    }
}
