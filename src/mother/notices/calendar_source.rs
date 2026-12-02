//! Fred's calendar monitor as a source on the event plane: each upcoming
//! calendar instance is announced once, a lead time before it starts, as a
//! `calendar.starting_soon` event on a `calendar://` subject.
//!
//! The source is agnostic: it knows nothing of stand-ups or any consumer, and
//! writes nothing into any consumer's folder. In this slice nobody claims
//! `calendar://` subjects, so an announcement reaches observers only.
//!
//! Subject: `calendar://<account>/<series_key>/<instance_key>`, or
//! `calendar://<account>/single/<instance_key>` for a non-recurring entry.
//! `<account>` is the Fred account label (`default` in legacy mode); the keys
//! are the first 32 lowercase hex characters of SHA-256 over the raw Graph id.
//! Hex never holds `/` or `*` and never equals `single`, so the prefix claims
//! `calendar://work/*`, `calendar://work/<series_key>/*`,
//! `calendar://work/single/*` and the exact subject all mean what they say.
//!
//! Facts (exactly these names, see [`FACT_NAMES`]): `account`, `series_id`
//! (absent for a single entry), `instance_id`, `start`, `end` (RFC 3339 UTC,
//! `%Y-%m-%dT%H:%M:%SZ`) and `lead_minutes`. **No title**: it is never read.
//!
//! The rule, per instance and evaluation (`now` is the engine clock): all-day,
//! cancelled and declined instances are skipped; so is every instance of an
//! account whose last read is older than [`FRESH_READ_MS`]; one that has
//! started stays silent; one inside its lead whose key is not in the announced
//! set is announced now, and the key is recorded. The set is kept in the store
//! (hashed keys only), so a restart announces nothing twice.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use jonesy_core::{Event, Facts};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The event's source.
pub const SOURCE: &str = "calendar";
/// The event's kind.
pub const STARTING_SOON: &str = "calendar.starting_soon";
/// Every subject starts with this.
pub const SUBJECT_PREFIX: &str = "calendar://";
/// The series segment of a non-recurring entry.
pub const SINGLE: &str = "single";
/// A read older than this is not trusted (after a sleep or an outage).
pub const FRESH_READ_MS: i64 = 150_000;
/// The announced set never holds more than this many entries.
pub const ANNOUNCED_MAX: usize = 512;
/// An announced entry whose start is further in the past than this is pruned.
pub const ANNOUNCED_KEEP_MS: i64 = 24 * 60 * 60 * 1000;

pub const F_ACCOUNT: &str = "account";
pub const F_SERIES_ID: &str = "series_id";
pub const F_INSTANCE_ID: &str = "instance_id";
pub const F_START: &str = "start";
pub const F_END: &str = "end";
pub const F_LEAD_MINUTES: &str = "lead_minutes";

/// The fact names of a `calendar.starting_soon` event.
pub const FACT_NAMES: [&str; 6] = [
    F_ACCOUNT,
    F_SERIES_ID,
    F_INSTANCE_ID,
    F_START,
    F_END,
    F_LEAD_MINUTES,
];

const MINUTE_MS: i64 = 60_000;

/// Is `s` a Graph id this source will carry (`^[A-Za-z0-9+/=_-]{1,512}$`)?
pub fn valid_graph_id(s: &str) -> bool {
    (1..=512).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'_' | b'-'))
}

/// Is `s` an account label (`^[a-z0-9][a-z0-9_-]{0,31}$`, as in the config)?
pub fn valid_account(s: &str) -> bool {
    let b = s.as_bytes();
    (1..=32).contains(&b.len())
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b[1..]
            .iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'-'))
}

/// The first 32 lowercase hex characters of SHA-256 over `raw_id`'s bytes.
pub fn key_of(raw_id: &str) -> String {
    let digest = Sha256::digest(raw_id.as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// The subject of an instance; `None` when an id or the account is invalid.
pub fn instance_subject(
    account: &str,
    series_id: Option<&str>,
    instance_id: &str,
) -> Option<String> {
    if !valid_account(account) || !valid_graph_id(instance_id) {
        return None;
    }
    let series = match series_id {
        Some(s) if valid_graph_id(s) => key_of(s),
        Some(_) => return None,
        None => SINGLE.to_owned(),
    };
    Some(format!(
        "{SUBJECT_PREFIX}{account}/{series}/{}",
        key_of(instance_id)
    ))
}

/// The claim that covers every instance of a series; `None` when invalid.
pub fn series_claim(account: &str, series_id: &str) -> Option<String> {
    if !valid_account(account) || !valid_graph_id(series_id) {
        return None;
    }
    Some(format!("{SUBJECT_PREFIX}{account}/{}/*", key_of(series_id)))
}

/// The claim that covers every entry of an account; `None` when invalid.
pub fn account_claim(account: &str) -> Option<String> {
    valid_account(account).then(|| format!("{SUBJECT_PREFIX}{account}/*"))
}

/// One calendar instance, as read: ids, instants and flags only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarInstance {
    pub series_id: Option<String>,
    pub instance_id: String,
    pub start_ms: i64,
    pub end_ms: i64,
    pub cancelled: bool,
    pub declined: bool,
    pub all_day: bool,
}

/// One successful read of an account's calendar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CalendarRead {
    pub account: String,
    pub read_at_ms: i64,
    /// The window the read covered, `[from, to)` in epoch ms.
    pub covers: (i64, i64),
    pub instances: Vec<CalendarInstance>,
}

/// A series the monitor is asked to keep history of.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SeriesRef {
    pub account: String,
    /// The raw Graph `seriesMasterId`.
    pub series_id: String,
}

impl SeriesRef {
    /// `None` when the account or the id is invalid.
    pub fn new(account: &str, series_id: &str) -> Option<Self> {
        (valid_account(account) && valid_graph_id(series_id)).then(|| Self {
            account: account.to_owned(),
            series_id: series_id.to_owned(),
        })
    }
}

/// One announcement, as kept in the store: hashed instance key only.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Announced {
    pub account: String,
    /// [`key_of`] the raw instance id.
    pub instance: String,
    pub start_ms: i64,
    pub lead_minutes: u32,
}

/// The source's memory: the last read of each account and the announced set.
pub struct CalendarSource {
    lead_minutes: u32,
    reads: BTreeMap<String, CalendarRead>,
    announced: Vec<Announced>,
    /// Withdrawals already reported (not stored).
    withdrawn: BTreeSet<(String, String, i64)>,
    dirty: bool,
}

impl CalendarSource {
    pub fn new(lead_minutes: u32, announced: Vec<Announced>) -> Self {
        let mut source = Self {
            lead_minutes,
            reads: BTreeMap::new(),
            announced,
            withdrawn: BTreeSet::new(),
            dirty: false,
        };
        source.announced.retain(|a| valid_account(&a.account));
        source
    }

    /// Take a fresh read. Returns the subjects of announced, not yet started
    /// instances that are now cancelled, declined or gone from it.
    pub fn read(&mut self, read: CalendarRead) -> Vec<String> {
        let now = read.read_at_ms;
        let mut out = Vec::new();
        for a in self
            .announced
            .iter()
            .filter(|a| a.account == read.account && a.lead_minutes == self.lead_minutes)
        {
            if a.start_ms <= now || a.start_ms < read.covers.0 || a.start_ms >= read.covers.1 {
                continue;
            }
            let matching = |i: &&CalendarInstance| {
                key_of(&i.instance_id) == a.instance && i.start_ms == a.start_ms
            };
            let current = read.instances.iter().find(matching);
            if current.is_some_and(|i| !i.cancelled && !i.declined) {
                continue;
            }
            let id = (a.account.clone(), a.instance.clone(), a.start_ms);
            if self.withdrawn.contains(&id) {
                continue;
            }
            let known = current.or_else(|| {
                self.reads
                    .get(&read.account)
                    .and_then(|old| old.instances.iter().find(matching))
            });
            if let Some(subject) = known.and_then(|i| {
                instance_subject(&read.account, i.series_id.as_deref(), &i.instance_id)
            }) {
                self.withdrawn.insert(id);
                out.push(subject);
            }
        }
        self.reads.insert(read.account.clone(), read);
        out
    }

    /// The announcements due at `now`; each is recorded as announced.
    pub fn due(&mut self, now: i64) -> Vec<Event> {
        let lead = self.lead_minutes;
        let mut events = Vec::new();
        let mut fresh = Vec::new();
        for read in self.reads.values() {
            if now - read.read_at_ms > FRESH_READ_MS {
                continue;
            }
            for inst in &read.instances {
                if inst.all_day || inst.cancelled || inst.declined || now >= inst.start_ms {
                    continue;
                }
                if now < inst.start_ms - i64::from(lead) * MINUTE_MS {
                    continue;
                }
                let key = Announced {
                    account: read.account.clone(),
                    instance: key_of(&inst.instance_id),
                    start_ms: inst.start_ms,
                    lead_minutes: lead,
                };
                if self.announced.contains(&key) || fresh.contains(&key) {
                    continue;
                }
                if let Some(event) = event_of(&read.account, inst, lead, now) {
                    events.push(event);
                    fresh.push(key);
                }
            }
        }
        if !fresh.is_empty() {
            self.announced.extend(fresh);
            self.trim();
            self.dirty = true;
        }
        events
    }

    /// Forget entries that started over a day ago and keep the set bounded.
    /// Returns whether anything changed.
    pub fn prune(&mut self, now: i64) -> bool {
        let before = self.announced.len();
        self.announced
            .retain(|a| now - a.start_ms <= ANNOUNCED_KEEP_MS);
        self.withdrawn
            .retain(|(_, _, start)| now - start <= ANNOUNCED_KEEP_MS);
        self.trim();
        let changed = self.announced.len() != before;
        self.dirty |= changed;
        changed
    }

    pub fn announced(&self) -> &[Announced] {
        &self.announced
    }

    /// Did the announced set change since the last call? Clears the flag.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    fn trim(&mut self) {
        if self.announced.len() > ANNOUNCED_MAX {
            self.announced.sort_by_key(|a| a.start_ms);
            let excess = self.announced.len() - ANNOUNCED_MAX;
            self.announced.drain(..excess);
        }
    }
}

fn instant(ms: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp_millis(ms).map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// The event announcing `inst`, at `now`; `None` when an id is invalid.
fn event_of(account: &str, inst: &CalendarInstance, lead: u32, now: i64) -> Option<Event> {
    let subject = instance_subject(account, inst.series_id.as_deref(), &inst.instance_id)?;
    let mut facts = Facts::new();
    facts.insert(F_ACCOUNT.to_owned(), account.into());
    if let Some(series) = &inst.series_id {
        facts.insert(F_SERIES_ID.to_owned(), series.as_str().into());
    }
    facts.insert(F_INSTANCE_ID.to_owned(), inst.instance_id.as_str().into());
    facts.insert(F_START.to_owned(), instant(inst.start_ms)?.into());
    facts.insert(F_END.to_owned(), instant(inst.end_ms)?.into());
    facts.insert(F_LEAD_MINUTES.to_owned(), lead.into());
    Some(Event {
        source: SOURCE.to_owned(),
        id: Some(format!(
            "{account}/{}/{}/{lead}",
            key_of(&inst.instance_id),
            inst.start_ms
        )),
        kind: STARTING_SOON.to_owned(),
        subject,
        time_ms: now,
        facts,
        content: None,
        waking: true,
        stage: None,
        append: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jonesy_core::Claim;

    #[test]
    fn key_of_is_the_sha256_prefix() {
        // sha256("abc") = ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad
        assert_eq!(key_of("abc"), "ba7816bf8f01cfea414140de5dae2223");
    }

    #[test]
    fn subjects_and_claims_have_exact_bytes() {
        let (s, i) = (key_of("AAMkSeries+/=_-"), key_of("AAMkInst1="));
        assert_eq!(
            instance_subject("work", Some("AAMkSeries+/=_-"), "AAMkInst1="),
            Some(format!("calendar://work/{s}/{i}"))
        );
        assert_eq!(
            instance_subject("work", None, "AAMkInst1="),
            Some(format!("calendar://work/single/{i}"))
        );
        assert_eq!(
            series_claim("work", "AAMkSeries+/=_-"),
            Some(format!("calendar://work/{s}/*"))
        );
        assert_eq!(account_claim("work").as_deref(), Some("calendar://work/*"));
    }

    #[test]
    fn invalid_input_gives_none() {
        assert_eq!(instance_subject("Work", None, "a"), None);
        assert_eq!(instance_subject("work", None, "a b"), None);
        assert_eq!(instance_subject("work", Some("a\"b"), "a"), None);
        assert_eq!(instance_subject("work", None, ""), None);
        assert_eq!(series_claim("work", "x y"), None);
        assert_eq!(series_claim("", "x"), None);
        assert_eq!(account_claim("a/b"), None);
        assert!(SeriesRef::new("work", "S1").is_some());
        assert!(SeriesRef::new("work", "S 1").is_none());
        assert!(!valid_graph_id(&"a".repeat(513)));
        assert!(valid_graph_id(&"a".repeat(512)));
    }

    #[test]
    fn claims_match_their_own_series_only() {
        let claim = Claim::new("t", series_claim("work", "SeriesA").unwrap());
        let in_series = instance_subject("work", Some("SeriesA"), "I1").unwrap();
        let other = instance_subject("work", Some("SeriesB"), "I1").unwrap();
        let single = instance_subject("work", None, "I1").unwrap();
        assert!(claim.matches(&in_series));
        assert!(!claim.matches(&other));
        assert!(!claim.matches(&single));
        let all = Claim::new("t", account_claim("work").unwrap());
        assert!(all.matches(&other) && all.matches(&single));
    }

    fn inst(id: &str, start: i64) -> CalendarInstance {
        CalendarInstance {
            series_id: None,
            instance_id: id.to_owned(),
            start_ms: start,
            end_ms: start + 30 * MINUTE_MS,
            cancelled: false,
            declined: false,
            all_day: false,
        }
    }

    #[test]
    fn prune_drops_old_entries_and_trims_oldest_first() {
        let mut s = CalendarSource::new(
            15,
            (0..ANNOUNCED_MAX as i64 + 1)
                .map(|n| Announced {
                    account: "work".into(),
                    instance: key_of(&n.to_string()),
                    start_ms: 1_000_000_000 + n,
                    lead_minutes: 15,
                })
                .collect(),
        );
        assert!(s.prune(1_000_000_000));
        assert_eq!(s.announced().len(), ANNOUNCED_MAX);
        assert_eq!(s.announced()[0].start_ms, 1_000_000_001);
        assert!(s.prune(1_000_000_000 + ANNOUNCED_KEEP_MS + 1_000));
        assert!(s.announced().is_empty());
    }

    #[test]
    fn due_records_each_key_once() {
        let mut s = CalendarSource::new(15, vec![]);
        let start = 10 * 60 * MINUTE_MS;
        s.read(CalendarRead {
            account: "work".into(),
            read_at_ms: start - 10 * MINUTE_MS,
            covers: (0, i64::MAX),
            instances: vec![inst("I1", start)],
        });
        assert_eq!(s.due(start - 10 * MINUTE_MS).len(), 1);
        assert!(s.due(start - 9 * MINUTE_MS).is_empty());
        assert_eq!(s.announced().len(), 1);
    }
}
