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
//! `%Y-%m-%dT%H:%M:%SZ`), `lead_minutes` and `announced_at` (the instant the
//! announcement was made, in the same form as `start`: the `now` the due rule
//! used; a re-announcement carries its own). **No title**: it is never read.
//!
//! The rule, per instance and evaluation (`now` is the engine clock): all-day,
//! cancelled and declined instances are skipped; so is every instance of an
//! account whose last read is older than [`FRESH_READ_MS`] (or taken after
//! `now`: a clock that went backwards); one that has started stays silent; one
//! inside its lead whose key is not in the announced set is announced now, and
//! the key is recorded. The set is kept in the store (hashed keys only), so a
//! restart announces nothing twice. It holds at most [`ANNOUNCED_MAX`]
//! entries: only started ones are evicted, and a full set of future entries
//! announces nothing new (one count-only warning) rather than forgetting one.
//!
//! **Take-backs.** [`CalendarSource::read`] returns a [`ReadOutcome`]:
//! *withdrawn* are announced, not yet started instances now cancelled,
//! declined, or gone from a complete read (`skipped == 0`) that covers their
//! old start; *moved* are announced, not yet started instances now present,
//! not cancelled or declined, at a different start. The two are disjoint.
//! An entry taken back is kept in the set marked `retracted`: it is not
//! reported again, and when the same `(instance, start, lead)` is due again it
//! is announced once more (`round + 1`, event id suffix `/r<round>`).
//!
//! **Order contract.** Within one `calendar_read` call the take-back set
//! (`withdrawn` and `moved`) is computed **before** anything is announced. A
//! consumer that routes announcements must apply the take-backs of a call
//! strictly before routing that call's announcements, so for a move it ends up
//! holding exactly one announcement, for the new time.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use jonesy_core::{Event, Facts};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tracing::warn;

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
/// At most this many series are watched (and read) per account.
pub const MAX_WATCHED_SERIES: usize = 32;
/// The series read looks back this many days from the read.
pub const SERIES_LOOK_BACK_DAYS: i64 = 31;
/// The series read looks ahead this many days: far enough that a daily, weekly,
/// biweekly, four-weekly or monthly series always shows its next occurrence
/// (the quiet warning reads it; a series sparser than monthly may warn between
/// occurrences).
pub const SERIES_LOOK_AHEAD_DAYS: i64 = 35;
/// An announced entry whose start is further in the past than this is pruned.
pub const ANNOUNCED_KEEP_MS: i64 = 24 * 60 * 60 * 1000;

pub const F_ACCOUNT: &str = "account";
pub const F_SERIES_ID: &str = "series_id";
pub const F_INSTANCE_ID: &str = "instance_id";
pub const F_START: &str = "start";
pub const F_END: &str = "end";
pub const F_LEAD_MINUTES: &str = "lead_minutes";
pub const F_ANNOUNCED_AT: &str = "announced_at";

/// The fact names of a `calendar.starting_soon` event.
pub const FACT_NAMES: [&str; 7] = [
    F_ACCOUNT,
    F_SERIES_ID,
    F_INSTANCE_ID,
    F_START,
    F_END,
    F_LEAD_MINUTES,
    F_ANNOUNCED_AT,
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
    /// How many items of the read were left out because they could not be
    /// understood. 0: the read is complete.
    pub skipped: usize,
}

/// What one complete series read showed about one series.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeriesActivity {
    /// A fresh, complete read: instances in the last [`SERIES_LOOK_BACK_DAYS`]
    /// days (`past`, cancelled or not) and those ahead the source would
    /// announce (`ahead`: not cancelled, declined or all-day).
    Known { past: usize, ahead: usize },
    /// Graph said the id names no event (deleted, or mistyped).
    NotFound,
}

/// What the series read of one pass showed, per raw series id. A series that
/// could not be read completely (incomplete, failing, throttled, over the
/// limit) is absent: no answer. In-process only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeriesActivityRead {
    pub account: String,
    pub series: BTreeMap<String, SeriesActivity>,
}

/// What a read took back: subjects of announced, not yet started instances.
/// The two lists are disjoint (see the module doc).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadOutcome {
    /// Now cancelled, declined, or gone from a complete read.
    pub withdrawn: Vec<String>,
    /// Present, not cancelled or declined, at a different start.
    pub moved: Vec<String>,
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
    /// Taken back (withdrawn or moved) and not announced again since.
    #[serde(default, skip_serializing_if = "is_false")]
    pub retracted: bool,
    /// How many times it was announced again after a take-back.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub round: u32,
}

fn is_false(b: &bool) -> bool {
    !*b
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

impl Announced {
    fn is(&self, account: &str, instance: &str, start_ms: i64, lead: u32) -> bool {
        self.account == account
            && self.instance == instance
            && self.start_ms == start_ms
            && self.lead_minutes == lead
    }
}

/// The source's memory: the last read of each account and the announced set.
pub struct CalendarSource {
    lead_minutes: u32,
    reads: BTreeMap<String, CalendarRead>,
    announced: Vec<Announced>,
    /// The subject of each announced `(account, instance key)` as this
    /// process announced it (not stored).
    subjects: HashMap<(String, String), String>,
    /// Whether the full-set warning was logged (re-armed below the cap).
    warned_full: bool,
    dirty: bool,
}

impl CalendarSource {
    pub fn new(lead_minutes: u32, announced: Vec<Announced>) -> Self {
        let mut source = Self {
            lead_minutes,
            reads: BTreeMap::new(),
            announced,
            subjects: HashMap::new(),
            warned_full: false,
            dirty: false,
        };
        source.announced.retain(|a| valid_account(&a.account));
        source
    }

    /// Take a fresh read. Returns what it takes back: the subjects of
    /// announced, not yet started instances that are now cancelled, declined
    /// or gone (`withdrawn`, "gone" only from a complete read) and those now
    /// at another start (`moved`). Call [`CalendarSource::due`] after it.
    pub fn read(&mut self, read: CalendarRead) -> ReadOutcome {
        let now = read.read_at_ms;
        let by_key: HashMap<String, &CalendarInstance> = read
            .instances
            .iter()
            .map(|i| (key_of(&i.instance_id), i))
            .collect();
        let mut out = ReadOutcome::default();
        let mut changed = false;
        for a in self.announced.iter_mut().filter(|a| {
            !a.retracted && a.account == read.account && a.lead_minutes == self.lead_minutes
        }) {
            if a.start_ms <= now {
                continue;
            }
            let subject_key = (a.account.clone(), a.instance.clone());
            // A take-back names the subject the instance was announced on,
            // which a consumer's item sits under. An instance may have changed
            // series since, so its present subject is only the fallback (after
            // a restart, when the announced subject is not remembered).
            let announced_on = self.subjects.get(&subject_key).cloned();
            let (list, subject) = match by_key.get(&a.instance) {
                Some(i) if i.cancelled || i.declined => (
                    &mut out.withdrawn,
                    announced_on.or_else(|| {
                        instance_subject(&read.account, i.series_id.as_deref(), &i.instance_id)
                    }),
                ),
                Some(i) if i.start_ms != a.start_ms => (
                    &mut out.moved,
                    announced_on.or_else(|| {
                        instance_subject(&read.account, i.series_id.as_deref(), &i.instance_id)
                    }),
                ),
                Some(_) => continue,
                None if read.skipped == 0
                    && a.start_ms >= read.covers.0
                    && a.start_ms < read.covers.1 =>
                {
                    (&mut out.withdrawn, announced_on)
                }
                None => continue,
            };
            if let Some(subject) = subject {
                a.retracted = true;
                changed = true;
                if !list.contains(&subject) {
                    list.push(subject);
                }
            }
        }
        out.moved.retain(|m| !out.withdrawn.contains(m));
        self.dirty |= changed;
        self.reads.insert(read.account.clone(), read);
        out
    }

    /// The announcements due at `now`; each is recorded as announced.
    pub fn due(&mut self, now: i64) -> Vec<Event> {
        let lead = self.lead_minutes;
        let mut events = Vec::new();
        for read in self.reads.values() {
            let age = now - read.read_at_ms;
            if !(0..=FRESH_READ_MS).contains(&age) {
                continue;
            }
            for inst in &read.instances {
                if inst.all_day || inst.cancelled || inst.declined || now >= inst.start_ms {
                    continue;
                }
                if now < inst.start_ms - i64::from(lead) * MINUTE_MS {
                    continue;
                }
                let instance = key_of(&inst.instance_id);
                let known = self
                    .announced
                    .iter()
                    .position(|a| a.is(&read.account, &instance, inst.start_ms, lead));
                let round = match known {
                    Some(at) if !self.announced[at].retracted => continue,
                    Some(at) => self.announced[at].round + 1,
                    None => 0,
                };
                if known.is_none() && !room_for_one(&mut self.announced, now) {
                    if !self.warned_full {
                        self.warned_full = true;
                        warn!(
                            limit = ANNOUNCED_MAX,
                            "calendar source: announced set full; not announcing"
                        );
                    }
                    continue;
                }
                let Some(event) = event_of(&read.account, inst, lead, now, round) else {
                    continue;
                };
                self.subjects.insert(
                    (read.account.clone(), instance.clone()),
                    event.subject.clone(),
                );
                match known {
                    Some(at) => {
                        self.announced[at].retracted = false;
                        self.announced[at].round = round;
                    }
                    None => self.announced.push(Announced {
                        account: read.account.clone(),
                        instance,
                        start_ms: inst.start_ms,
                        lead_minutes: lead,
                        retracted: false,
                        round: 0,
                    }),
                }
                self.dirty = true;
                events.push(event);
            }
        }
        if self.announced.len() < ANNOUNCED_MAX {
            self.warned_full = false;
        }
        events
    }

    /// Forget entries that started over a day ago and keep the set bounded.
    /// Returns whether anything changed.
    pub fn prune(&mut self, now: i64) -> bool {
        let before = self.announced.len();
        self.announced
            .retain(|a| now - a.start_ms <= ANNOUNCED_KEEP_MS);
        trim(&mut self.announced, now, ANNOUNCED_MAX);
        let announced = &self.announced;
        self.subjects.retain(|(account, instance), _| {
            announced
                .iter()
                .any(|a| a.account == *account && a.instance == *instance)
        });
        let changed = self.announced.len() != before;
        self.dirty |= changed;
        changed
    }

    /// How long before a start an instance is announced.
    pub fn lead_minutes(&self) -> u32 {
        self.lead_minutes
    }

    pub fn announced(&self) -> &[Announced] {
        &self.announced
    }

    /// Did the announced set change since the last call? Clears the flag.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }
}

/// Evict the oldest entries that have started (`start_ms <= now`) until at most
/// `keep` remain, or none that started are left. A future entry is never
/// evicted: it would be due again.
fn trim(announced: &mut Vec<Announced>, now: i64, keep: usize) {
    let Some(excess) = announced.len().checked_sub(keep).filter(|n| *n > 0) else {
        return;
    };
    let mut started: Vec<(i64, usize)> = announced
        .iter()
        .enumerate()
        .filter(|(_, a)| a.start_ms <= now)
        .map(|(i, a)| (a.start_ms, i))
        .collect();
    started.sort();
    let mut drop: Vec<usize> = started.into_iter().take(excess).map(|(_, i)| i).collect();
    drop.sort_unstable();
    for i in drop.into_iter().rev() {
        announced.remove(i);
    }
}

/// Make room for one more entry if the set is at the cap; false when it
/// cannot (every entry is still to come).
fn room_for_one(announced: &mut Vec<Announced>, now: i64) -> bool {
    trim(announced, now, ANNOUNCED_MAX - 1);
    announced.len() < ANNOUNCED_MAX
}

fn instant(ms: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp_millis(ms).map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// The facts of the event announcing `inst`; `None` when an id is invalid or an
/// instant cannot be drawn. The one place they are built: a consumer that
/// re-derives an announcement from a read gets exactly the source's facts.
/// `announced_at_ms` is the announcement's instant (`None` leaves the fact out).
pub fn facts_of(
    account: &str,
    inst: &CalendarInstance,
    lead: u32,
    announced_at_ms: Option<i64>,
) -> Option<Facts> {
    instance_subject(account, inst.series_id.as_deref(), &inst.instance_id)?;
    let mut facts = Facts::new();
    facts.insert(F_ACCOUNT.to_owned(), account.into());
    if let Some(series) = &inst.series_id {
        facts.insert(F_SERIES_ID.to_owned(), series.as_str().into());
    }
    facts.insert(F_INSTANCE_ID.to_owned(), inst.instance_id.as_str().into());
    facts.insert(F_START.to_owned(), instant(inst.start_ms)?.into());
    facts.insert(F_END.to_owned(), instant(inst.end_ms)?.into());
    facts.insert(F_LEAD_MINUTES.to_owned(), lead.into());
    if let Some(ms) = announced_at_ms {
        facts.insert(F_ANNOUNCED_AT.to_owned(), instant(ms)?.into());
    }
    Some(facts)
}

/// The event announcing `inst`, at `now`; `None` when an id is invalid.
fn event_of(
    account: &str,
    inst: &CalendarInstance,
    lead: u32,
    now: i64,
    round: u32,
) -> Option<Event> {
    let subject = instance_subject(account, inst.series_id.as_deref(), &inst.instance_id)?;
    let facts = facts_of(account, inst, lead, Some(now))?;
    let mut id = format!(
        "{account}/{}/{}/{lead}",
        key_of(&inst.instance_id),
        inst.start_ms
    );
    if round > 0 {
        id.push_str(&format!("/r{round}"));
    }
    Some(Event {
        source: SOURCE.to_owned(),
        id: Some(id),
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
                    retracted: false,
                    round: 0,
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
            skipped: 0,
        });
        assert_eq!(s.due(start - 10 * MINUTE_MS).len(), 1);
        assert!(s.due(start - 9 * MINUTE_MS).is_empty());
        assert_eq!(s.announced().len(), 1);
    }

    fn entry(n: i64, start_ms: i64) -> Announced {
        Announced {
            account: "work".into(),
            instance: key_of(&n.to_string()),
            start_ms,
            lead_minutes: 15,
            retracted: false,
            round: 0,
        }
    }

    #[test]
    fn trim_only_evicts_started_entries() {
        let now = 1_000_000_000;
        // 300 started (oldest first by number) and 300 still to come: 600 > cap.
        let started = |n: i64| entry(n, now - 10_000 + n);
        let future = |n: i64| entry(1_000 + n, now + 10_000 + n);
        let mut s = CalendarSource::new(
            15,
            (0..300).map(started).chain((0..300).map(future)).collect(),
        );
        s.prune(now);
        assert_eq!(s.announced().len(), ANNOUNCED_MAX);
        let kept: Vec<_> = s.announced().iter().map(|a| a.instance.clone()).collect();
        for n in 0..300 {
            assert!(kept.contains(&future(n).instance), "future {n} was evicted");
        }
        // 88 had to go: the 88 oldest of the started ones.
        for n in 0..88 {
            assert!(!kept.contains(&started(n).instance), "started {n} stayed");
        }
        for n in 88..300 {
            assert!(kept.contains(&started(n).instance), "started {n} went");
        }

        // Nothing started: nothing is evicted, however many there are.
        let mut s = CalendarSource::new(15, (0..600).map(|n| entry(n, now + 10_000 + n)).collect());
        s.prune(now);
        let kept: Vec<_> = s.announced().iter().map(|a| a.instance.clone()).collect();
        for n in 0..600 {
            assert!(
                kept.contains(&entry(n, 0).instance),
                "future {n} was evicted"
            );
        }
    }

    #[test]
    fn a_full_set_of_future_entries_refuses_a_new_announcement_without_recording() {
        let now = 1_000_000_000;
        let mut s = CalendarSource::new(
            15,
            (0..ANNOUNCED_MAX as i64)
                .map(|n| entry(n, now + 10 * MINUTE_MS + n))
                .collect(),
        );
        let mut instances: Vec<_> = (0..ANNOUNCED_MAX as i64)
            .map(|n| inst(&n.to_string(), now + 10 * MINUTE_MS + n))
            .collect();
        instances.push(inst("New", now + 5 * MINUTE_MS));
        s.read(CalendarRead {
            account: "work".into(),
            read_at_ms: now,
            covers: (0, i64::MAX),
            instances,
            skipped: 0,
        });
        s.take_dirty();
        for k in 0..5 {
            assert!(s.due(now + k).is_empty());
        }
        assert!(!s.take_dirty());
        assert_eq!(s.announced().len(), ANNOUNCED_MAX);
        assert!(s.announced().iter().all(|a| a.instance != key_of("New")));
    }

    #[test]
    fn a_never_retracted_entry_serialises_without_retracted_or_round() {
        let json = serde_json::to_value(entry(7, 123)).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "account": "work",
                "instance": key_of("7"),
                "start_ms": 123,
                "lead_minutes": 15,
            })
        );
        // A store written before retraction existed still reads.
        let back: Announced = serde_json::from_value(json).unwrap();
        assert_eq!(back, entry(7, 123));
    }

    #[test]
    fn a_retracted_entry_round_trips_with_its_round() {
        let a = Announced {
            retracted: true,
            round: 1,
            ..entry(7, 123)
        };
        let json = serde_json::to_value(&a).unwrap();
        assert_eq!(json["retracted"], serde_json::json!(true));
        assert_eq!(json["round"], serde_json::json!(1));
        let back: Announced = serde_json::from_value(json).unwrap();
        assert_eq!(back, a);
        // Announced again after a retraction: not retracted, but the round stays.
        let again = Announced {
            retracted: false,
            round: 2,
            ..entry(7, 123)
        };
        let json = serde_json::to_value(&again).unwrap();
        assert!(json.get("retracted").is_none());
        assert_eq!(json["round"], serde_json::json!(2));
        assert_eq!(serde_json::from_value::<Announced>(json).unwrap(), again);
    }
}
