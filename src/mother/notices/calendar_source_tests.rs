//! Fred's calendar monitor as a source on the event plane
//! (`calendar_source`): what an observer of `calendar://` is shown, what the
//! store keeps, and that no focus is told anything.
//!
//! Everything runs on the rig's `ManualClock`; times are offsets from `T0`.

use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::mother::notices::calendar_source::{
    instance_subject, key_of, CalendarInstance, CalendarRead, ReadOutcome, FACT_NAMES,
    FRESH_READ_MS,
};
use crate::mother::notices::NoticeScope;
use jonesy_core::Event;

const LEAD: u32 = 15;
const WIDE: (i64, i64) = (T0 - DAY, T0 + 2 * DAY);

fn inst(series: Option<&str>, id: &str, start: i64, end: i64) -> CalendarInstance {
    CalendarInstance {
        series_id: series.map(str::to_owned),
        instance_id: id.to_owned(),
        start_ms: start,
        end_ms: end,
        cancelled: false,
        declined: false,
        all_day: false,
    }
}

fn series(series_id: &str, id: &str, start: i64, end: i64) -> CalendarInstance {
    inst(Some(series_id), id, start, end)
}

fn single(id: &str, start: i64, end: i64) -> CalendarInstance {
    inst(None, id, start, end)
}

fn read(account: &str, at_ms: i64, instances: Vec<CalendarInstance>) -> CalendarRead {
    CalendarRead {
        account: account.to_owned(),
        read_at_ms: at_ms,
        covers: WIDE,
        instances,
        skipped: 0,
    }
}

/// A read that left `skipped` entries out (it is not complete).
fn incomplete_read(
    account: &str,
    at_ms: i64,
    instances: Vec<CalendarInstance>,
    skipped: usize,
) -> CalendarRead {
    CalendarRead {
        skipped,
        ..read(account, at_ms, instances)
    }
}

/// The outcome naming exactly these subjects as withdrawn (none moved).
fn withdrawn_of(subjects: &[String]) -> ReadOutcome {
    ReadOutcome {
        withdrawn: subjects.to_vec(),
        moved: Vec::new(),
    }
}

/// The outcome naming exactly these subjects as moved (none withdrawn).
fn moved_of(subjects: &[String]) -> ReadOutcome {
    ReadOutcome {
        withdrawn: Vec::new(),
        moved: subjects.to_vec(),
    }
}

fn subject_of(series_id: Option<&str>, id: &str) -> String {
    instance_subject("work", series_id, id).unwrap()
}

/// The id of an announcement of `id` (account `work`, lead 15) for `start`;
/// `round` 0 is the bare id, later rounds carry `/r<round>`.
fn event_id(id: &str, start: i64, round: u32) -> String {
    let bare = format!("work/{}/{start}/15", key_of(id));
    if round == 0 {
        bare
    } else {
        format!("{bare}/r{round}")
    }
}

impl Rig {
    /// A read of `account` taken now; returns what it takes back.
    fn read_now(&self, account: &str, instances: Vec<CalendarInstance>) -> ReadOutcome {
        self.engine
            .calendar_read(read(account, self.now(), instances))
    }

    /// Move the clock by `ms`, read `account` as of then, let the timers run.
    fn step(&self, ms: i64, account: &str, instances: Vec<CalendarInstance>) -> ReadOutcome {
        self.advance(ms);
        let outcome = self.read_now(account, instances);
        self.tick();
        outcome
    }
}

fn drain(rx: &mut UnboundedReceiver<Event>) -> Vec<Event> {
    let mut out = Vec::new();
    while let Ok(e) = rx.try_recv() {
        out.push(e);
    }
    out
}

fn store_json(r: &Rig) -> serde_json::Value {
    serde_json::from_slice(&std::fs::read(r.store_file()).unwrap()).unwrap()
}

fn iso(ms: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(ms)
        .unwrap()
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

#[test]
fn with_the_monitor_off_a_read_announces_nothing_and_the_store_has_no_calendar_key() {
    let r = Rig::with_store();
    let mut rx = r.engine.calendar_events();
    let start = r.now() + 5 * MIN;
    let outcome = r.read_now("work", vec![single("I1", start, start + 30 * MIN)]);
    r.after(MIN);
    assert_eq!(outcome, ReadOutcome::default());
    assert!(drain(&mut rx).is_empty());
    // Something else makes the store write.
    r.engine
        .apply_settings(NoticeScope::Global, None, None, Some(true))
        .unwrap();
    let text = std::fs::read_to_string(r.store_file()).unwrap_or_default();
    assert!(!text.contains("calendar_announced"), "{text}");
}

#[test]
fn an_instance_is_announced_once_at_its_lead_with_exactly_these_facts() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 20 * MIN;
    let end = start + 45 * MIN;
    let i = series("AAMkSeries+/=_-", "AAMkInst1=", start, end);

    r.read_now("work", vec![i.clone()]);
    // A second before the lead: nothing.
    r.step(5 * MIN - SEC, "work", vec![i.clone()]);
    assert!(drain(&mut rx).is_empty());
    // At start - 15 min: one event.
    r.step(SEC, "work", vec![i.clone()]);
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1, "{got:?}");
    let e = &got[0];
    assert_eq!(e.source, "calendar");
    assert_eq!(e.kind, "calendar.starting_soon");
    assert_eq!(
        e.subject,
        format!(
            "calendar://work/{}/{}",
            key_of("AAMkSeries+/=_-"),
            key_of("AAMkInst1=")
        )
    );
    assert_eq!(
        e.id.as_deref(),
        Some(format!("work/{}/{start}/15", key_of("AAMkInst1=")).as_str())
    );
    assert!(e.waking);
    assert_eq!(e.content, None);
    assert_eq!(e.time_ms, r.now());
    let facts = json!({
        "account": "work",
        "series_id": "AAMkSeries+/=_-",
        "instance_id": "AAMkInst1=",
        "start": iso(start),
        "end": iso(end),
        "lead_minutes": 15,
        "announced_at": iso(r.now()),
    });
    assert_eq!(serde_json::Value::Object(e.facts.clone()), facts);
    assert_eq!(e.facts.len(), FACT_NAMES.len());
    assert_eq!(iso(start), "2026-10-20T12:20:00Z");
    // Later ticks and reads add nothing.
    r.step(MIN, "work", vec![i.clone()]);
    r.step(MIN, "work", vec![i]);
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn a_single_entry_uses_the_single_segment_and_has_no_series_id() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    r.read_now("work", vec![single("OnlyOne", start, start + 30 * MIN)]);
    r.tick();
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0].subject,
        format!("calendar://work/single/{}", key_of("OnlyOne"))
    );
    assert!(!got[0].facts.contains_key("series_id"));
    assert_eq!(got[0].facts["instance_id"], "OnlyOne");
}

#[test]
fn cancelled_declined_and_all_day_instances_are_never_announced() {
    let r = Rig::with_calendar_and_store(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    let mut cancelled = single("C", start, start + MIN);
    cancelled.cancelled = true;
    let mut declined = single("D", start, start + MIN);
    declined.declined = true;
    let mut all_day = single("A", start, start + DAY);
    all_day.all_day = true;
    r.read_now("work", vec![cancelled, declined, all_day]);
    r.step(MIN, "work", vec![]);
    assert!(drain(&mut rx).is_empty());
    let text = std::fs::read_to_string(r.store_file()).unwrap_or_default();
    assert!(!text.contains("calendar_announced"));
}

#[test]
fn a_restart_does_not_announce_again() {
    let r = Rig::with_calendar_and_store(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    let i = series("SeriesRaw+/=", "InstRaw=", start, start + 30 * MIN);
    r.read_now("work", vec![i.clone()]);
    assert_eq!(drain(&mut rx).len(), 1);
    let store = store_json(&r);
    assert_eq!(
        store["calendar_announced"],
        json!([{
            "account": "work",
            "instance": key_of("InstRaw="),
            "start_ms": start,
            "lead_minutes": 15,
        }])
    );
    let text = std::fs::read_to_string(r.store_file()).unwrap();
    assert!(!text.contains("InstRaw") && !text.contains("SeriesRaw"));

    let r = r.restart();
    let mut rx = r.engine.calendar_events();
    r.read_now("work", vec![i]);
    r.step(MIN, "work", vec![]);
    assert!(drain(&mut rx).is_empty());
    assert_eq!(
        store_json(&r)["calendar_announced"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn lead_passed_while_down_but_not_started_announces_at_once() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 3 * MIN;
    r.read_now("work", vec![single("I1", start, start + 30 * MIN)]);
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].time_ms, T0);
}

#[test]
fn a_meeting_that_already_started_stays_silent() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 - 5 * MIN;
    r.read_now("work", vec![single("I1", start, start + 30 * MIN)]);
    r.step(MIN, "work", vec![single("I1", start, start + 30 * MIN)]);
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn a_stale_read_announces_nothing_until_a_fresh_one_arrives() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 16 * MIN;
    let i = single("I1", start, start + 30 * MIN);
    r.read_now("work", vec![i.clone()]);
    // The lead (T0 + 1 min) passes while the read ages past the limit.
    r.after(FRESH_READ_MS + SEC);
    assert!(drain(&mut rx).is_empty());
    r.read_now("work", vec![i]);
    assert_eq!(drain(&mut rx).len(), 1);
}

#[test]
fn a_moved_meeting_is_announced_for_its_new_time_once() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let (s1, s2, s3) = (T0 + 40 * MIN, T0 + 50 * MIN, T0 + 90 * MIN);
    let at = |s: i64| series("S", "I1", s, s + 30 * MIN);

    let quiet = ReadOutcome::default();
    let subject = subject_of(Some("S"), "I1");

    // Moved before it was announced: nothing to take back, one event, for the
    // new start.
    assert_eq!(r.read_now("work", vec![at(s1)]), quiet);
    assert_eq!(r.step(10 * MIN, "work", vec![at(s2)]), quiet);
    assert_eq!(r.step(14 * MIN, "work", vec![at(s2)]), quiet);
    assert!(drain(&mut rx).is_empty(), "T0+24: s2 is due at T0+35");
    assert_eq!(r.step(11 * MIN, "work", vec![at(s2)]), quiet);
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].facts["start"], iso(s2));

    // Moved after it was announced, to a later time: reported as moved (not
    // withdrawn), and announced again for the new time once that is due.
    assert_eq!(
        r.step(MIN, "work", vec![at(s3)]),
        moved_of(std::slice::from_ref(&subject))
    );
    assert!(drain(&mut rx).is_empty());
    assert_eq!(r.step(38 * MIN, "work", vec![at(s3)]), quiet);
    assert_eq!(r.step(MIN, "work", vec![at(s3)]), quiet);
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].facts["start"], iso(s3));

    // Moved to a time that has already started: moved, and nothing new.
    let past = r.now() - 10 * MIN;
    assert_eq!(r.step(MIN, "work", vec![at(past)]), moved_of(&[subject]));
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn two_accounts_are_announced_independently() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    let i = series("S", "I1", start, start + 30 * MIN);
    r.read_now("work", vec![i.clone()]);
    r.read_now("home", vec![i]);
    let got = drain(&mut rx);
    assert_eq!(got.len(), 2);
    assert_ne!(got[0].subject, got[1].subject);
    assert_ne!(got[0].id, got[1].id);
    let accounts: Vec<_> = got.iter().map(|e| e.facts["account"].clone()).collect();
    assert!(accounts.contains(&json!("work")) && accounts.contains(&json!("home")));
    assert_eq!(
        got[0].subject,
        instance_subject(got[0].facts["account"].as_str().unwrap(), Some("S"), "I1").unwrap()
    );
}

#[test]
fn an_announced_instance_cancelled_before_it_starts_is_withdrawn() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    let i = series("S", "I1", start, start + 30 * MIN);
    r.read_now("work", vec![i.clone()]);
    assert_eq!(drain(&mut rx).len(), 1);
    let mut cancelled = i.clone();
    cancelled.cancelled = true;
    r.advance(MIN);
    let outcome = r.read_now("work", vec![cancelled]);
    assert_eq!(
        outcome,
        withdrawn_of(&[instance_subject("work", Some("S"), "I1").unwrap()])
    );
    assert!(drain(&mut rx).is_empty());
    // Reported once.
    r.advance(MIN);
    assert_eq!(r.read_now("work", vec![]), ReadOutcome::default());
    // Gone from a read that covers its start: also withdrawn, for one that was
    // not reported yet.
    let other = series("S", "I2", T0 + 30 * MIN, T0 + 60 * MIN);
    r.read_now("work", vec![other.clone()]);
    r.step(16 * MIN, "work", vec![other]);
    assert_eq!(drain(&mut rx).len(), 1);
    let outcome = r.read_now("work", vec![]);
    assert_eq!(
        outcome,
        withdrawn_of(&[instance_subject("work", Some("S"), "I2").unwrap()])
    );
}

#[test]
fn the_announced_set_is_pruned_after_a_day_and_bounded() {
    let r = Rig::with_calendar_and_store(LEAD);
    let mut rx = r.engine.calendar_events();
    let base = T0 + 5 * MIN;
    let many: Vec<_> = (0..513)
        .map(|n| single(&format!("I{n}"), base + n * SEC, base + 30 * MIN))
        .collect();
    r.read_now("work", many);
    // The set holds 512 and nothing in it has started: the 513th is refused.
    assert_eq!(drain(&mut rx).len(), 512);
    let store = store_json(&r);
    let kept = store["calendar_announced"].as_array().unwrap();
    assert_eq!(kept.len(), 512);
    let keys: Vec<_> = kept
        .iter()
        .map(|e| e["instance"].as_str().unwrap())
        .collect();
    assert!(keys.contains(&key_of("I0").as_str()));
    assert!(keys.contains(&key_of("I511").as_str()));
    assert!(!keys.contains(&key_of("I512").as_str()));
    // A day and a bit later they are all forgotten.
    r.after(DAY + 15 * MIN);
    let text = std::fs::read_to_string(r.store_file()).unwrap();
    assert!(!text.contains("calendar_announced"), "{text}");
}

#[test]
fn a_hostile_or_malformed_id_is_skipped() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    let long = "a".repeat(513);
    let bad = ["a\"b", "a\nb", "a<b", "a{b", "a b", long.as_str(), ""];
    let mut all: Vec<_> = bad
        .iter()
        .map(|id| single(id, start, start + 30 * MIN))
        .collect();
    all.push(series("bad series", "OkId", start, start + 30 * MIN));
    r.read_now("work", all);
    r.tick();
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn nobody_is_told_anything() {
    let r = Rig::with_calendar(LEAD);
    r.engine.on_registry(&[F.to_owned()], &[]);
    r.engine
        .apply_settings(NoticeScope::Focus, Some(F), Some(NotifyLevel::Wake), None)
        .unwrap();
    let audit_before = std::fs::read_to_string(r.audit_path()).unwrap_or_default();
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    r.read_now("work", vec![series("S", "I1", start, start + 30 * MIN)]);
    r.step(MIN, "work", vec![]);
    assert_eq!(drain(&mut rx).len(), 1);
    assert!(r.deliveries().is_empty());
    assert!(r.port.withdrawn.lock().unwrap().is_empty());
    let audit_after = std::fs::read_to_string(r.audit_path()).unwrap_or_default();
    assert_eq!(audit_before, audit_after);
}

// ── retraction: moves, withdrawals and coming back ──

#[test]
fn a_move_is_reported_as_moved_not_withdrawn_and_the_new_time_is_announced_after_it() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let (s1, s2) = (T0 + 10 * MIN, T0 + 14 * MIN);
    let at = |s: i64| series("S", "I1", s, s + 30 * MIN);

    r.read_now("work", vec![at(s1)]);
    assert_eq!(drain(&mut rx).len(), 1);

    r.advance(MIN);
    // The call that reports the move is the one whose observers are shown the
    // announcement for the new start.
    let outcome = r.read_now("work", vec![at(s2)]);
    let got = drain(&mut rx);
    assert_eq!(outcome.moved, vec![subject_of(Some("S"), "I1")]);
    assert!(outcome.withdrawn.is_empty(), "{outcome:?}");
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].facts["start"], iso(s2));
    assert_eq!(got[0].subject, subject_of(Some("S"), "I1"));

    // Nothing more, whatever happens next.
    r.tick();
    assert_eq!(r.step(MIN, "work", vec![at(s2)]), ReadOutcome::default());
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn a_move_to_a_time_already_started_is_moved_and_announces_nothing() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let s1 = T0 + 10 * MIN;
    let at = |s: i64| single("I1", s, s + 30 * MIN);

    r.read_now("work", vec![at(s1)]);
    assert_eq!(drain(&mut rx).len(), 1);

    r.advance(MIN);
    let past = r.now() - 10 * MIN;
    let outcome = r.read_now("work", vec![at(past)]);
    assert_eq!(outcome, moved_of(&[subject_of(None, "I1")]));
    r.tick();
    assert!(drain(&mut rx).is_empty());
    // Nor does it come back later.
    assert_eq!(r.step(MIN, "work", vec![at(past)]), ReadOutcome::default());
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn moved_away_and_back_before_it_starts_is_announced_again_once() {
    let r = Rig::with_calendar_and_store(LEAD);
    let mut rx = r.engine.calendar_events();
    let (s1, s2) = (T0 + 10 * MIN, T0 + 14 * MIN);
    let at = |s: i64| single("I1", s, s + 30 * MIN);
    let subject = subject_of(None, "I1");
    let mut all = Vec::new();

    r.read_now("work", vec![at(s1)]);
    all.extend(drain(&mut rx));

    r.advance(MIN);
    assert_eq!(
        r.read_now("work", vec![at(s2)]),
        moved_of(std::slice::from_ref(&subject))
    );
    all.extend(drain(&mut rx));

    r.advance(MIN);
    assert_eq!(r.read_now("work", vec![at(s1)]), moved_of(&[subject]));
    all.extend(drain(&mut rx));

    // Later ticks and identical reads add nothing.
    r.tick();
    assert_eq!(r.step(MIN, "work", vec![at(s1)]), ReadOutcome::default());
    assert_eq!(r.step(MIN, "work", vec![at(s1)]), ReadOutcome::default());
    all.extend(drain(&mut rx));

    let ids: Vec<_> = all.iter().map(|e| e.id.clone().unwrap()).collect();
    assert_eq!(
        ids,
        vec![
            event_id("I1", s1, 0),
            event_id("I1", s2, 0),
            event_id("I1", s1, 1)
        ]
    );
    assert!(ids[2].ends_with("/r1"));
    assert_eq!(all[2].facts["start"], iso(s1));

    // A restart changes nothing.
    let r = r.restart();
    let mut rx = r.engine.calendar_events();
    assert_eq!(r.read_now("work", vec![at(s1)]), ReadOutcome::default());
    r.tick();
    assert_eq!(r.step(MIN, "work", vec![at(s1)]), ReadOutcome::default());
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn a_retraction_survives_a_restart_so_a_return_is_announced_again() {
    let r = Rig::with_calendar_and_store(LEAD);
    let mut rx = r.engine.calendar_events();
    let (s1, s2) = (T0 + 10 * MIN, T0 + 14 * MIN);
    let at = |s: i64| single("I1", s, s + 30 * MIN);

    r.read_now("work", vec![at(s1)]);
    r.advance(MIN);
    r.read_now("work", vec![at(s2)]);
    assert_eq!(drain(&mut rx).len(), 2);

    let r = r.restart();
    let mut rx = r.engine.calendar_events();
    r.advance(MIN);
    let outcome = r.read_now("work", vec![at(s1)]);
    assert_eq!(outcome, moved_of(&[subject_of(None, "I1")]));
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].id.as_deref(), Some(event_id("I1", s1, 1).as_str()));
    r.tick();
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn declined_then_reaccepted_after_an_announcement_is_announced_again_once() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    let i = single("I1", start, start + 30 * MIN);
    let mut declined = i.clone();
    declined.declined = true;

    r.read_now("work", vec![i.clone()]);
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1);
    assert_eq!(
        got[0].id.as_deref(),
        Some(event_id("I1", start, 0).as_str())
    );

    r.advance(MIN);
    assert_eq!(
        r.read_now("work", vec![declined]),
        withdrawn_of(&[subject_of(None, "I1")])
    );
    assert!(drain(&mut rx).is_empty());

    r.advance(MIN);
    assert_eq!(r.read_now("work", vec![i.clone()]), ReadOutcome::default());
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(
        got[0].id.as_deref(),
        Some(event_id("I1", start, 1).as_str())
    );
    assert!(got[0].id.as_deref().unwrap().ends_with("/r1"));

    // Then nothing.
    r.tick();
    assert_eq!(r.step(MIN, "work", vec![i.clone()]), ReadOutcome::default());
    assert_eq!(r.step(MIN, "work", vec![i]), ReadOutcome::default());
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn cancelled_after_an_announcement_is_withdrawn_once() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    let i = series("S", "I1", start, start + 30 * MIN);
    let mut cancelled = i.clone();
    cancelled.cancelled = true;

    r.read_now("work", vec![i]);
    assert_eq!(drain(&mut rx).len(), 1);

    r.advance(MIN);
    assert_eq!(
        r.read_now("work", vec![cancelled.clone()]),
        withdrawn_of(&[subject_of(Some("S"), "I1")])
    );
    // The same read again, and a tick: nothing in either list, nothing shown.
    assert_eq!(
        r.read_now("work", vec![cancelled.clone()]),
        ReadOutcome::default()
    );
    r.tick();
    assert_eq!(r.step(MIN, "work", vec![cancelled]), ReadOutcome::default());
    assert!(drain(&mut rx).is_empty());
}

// ── incomplete reads ──

#[test]
fn an_incomplete_read_reports_no_gone_withdrawals_but_announces_what_it_parsed() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let (a_start, b_start, c_start) = (T0 + 10 * MIN, T0 + 13 * MIN, T0 + 12 * MIN);
    let a = single("A", a_start, a_start + 30 * MIN);
    let b = single("B", b_start, b_start + 30 * MIN);
    let c = single("C", c_start, c_start + 30 * MIN);
    let mut c_cancelled = c.clone();
    c_cancelled.cancelled = true;

    // A and C are announced; B is not yet in the calendar.
    r.read_now("work", vec![a.clone(), c.clone()]);
    assert_eq!(drain(&mut rx).len(), 2);

    // One entry could not be read: A is missing, but that proves nothing. C is
    // there and cancelled; B is new and due.
    r.advance(MIN);
    let outcome = r.engine.calendar_read(incomplete_read(
        "work",
        r.now(),
        vec![b.clone(), c_cancelled.clone()],
        1,
    ));
    assert_eq!(outcome, withdrawn_of(&[subject_of(None, "C")]));
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].facts["instance_id"], "B");
    r.tick();
    assert!(drain(&mut rx).is_empty());

    // A complete read without A: now it is gone.
    r.advance(MIN);
    let outcome = r.read_now("work", vec![b, c_cancelled]);
    assert_eq!(outcome, withdrawn_of(&[subject_of(None, "A")]));
    assert!(drain(&mut rx).is_empty());
}

// ── the cap ──

#[test]
fn at_the_cap_ticks_between_reads_never_reannounce_or_rewrite_the_store() {
    let r = Rig::with_calendar_and_store(LEAD);
    let mut rx = r.engine.calendar_events();
    let base = T0 + 5 * MIN;
    let full: Vec<_> = (0..512)
        .map(|n| single(&format!("I{n}"), base + n * SEC, base + 30 * MIN))
        .collect();
    r.read_now("work", full.clone());
    assert_eq!(drain(&mut rx).len(), 512);
    let before = std::fs::read(r.store_file()).unwrap();

    // One more is due, and nothing in the full set has started.
    let mut with_extra = full;
    with_extra.push(single("Extra", T0 + 14 * MIN, T0 + 40 * MIN));
    assert_eq!(
        r.read_now("work", with_extra.clone()),
        ReadOutcome::default()
    );
    for _ in 0..10 {
        r.after(SEC);
        assert!(drain(&mut rx).is_empty());
        assert_eq!(std::fs::read(r.store_file()).unwrap(), before);
    }
    let kept = store_json(&r);
    let kept = kept["calendar_announced"].as_array().unwrap();
    assert_eq!(kept.len(), 512);
    assert!(kept
        .iter()
        .all(|e| e["instance"].as_str().unwrap() != key_of("Extra")));

    // Not even a rewrite of the same bytes: take the file away; no read or
    // tick puts it back.
    std::fs::remove_file(r.store_file()).unwrap();
    r.read_now("work", with_extra);
    for _ in 0..10 {
        r.after(SEC);
    }
    assert!(drain(&mut rx).is_empty());
    assert!(
        !r.store_file().exists(),
        "the store was rewritten with nothing changed"
    );
}

// ── the clock ──

#[test]
fn a_read_from_the_future_is_stale() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    let i = single("I1", start, start + 30 * MIN);

    // Stamped ten minutes ahead of the clock: not to be trusted.
    r.engine
        .calendar_read(read("work", r.now() + 10 * MIN, vec![i.clone()]));
    assert!(drain(&mut rx).is_empty());
    r.after(MIN);
    r.after(MIN);
    assert!(drain(&mut rx).is_empty());

    // A normal read is.
    r.read_now("work", vec![i]);
    assert_eq!(drain(&mut rx).len(), 1);
}

#[test]
fn an_announcement_carries_the_time_it_was_made() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 20 * MIN;
    let i = series("S1", "I1", start, start + 30 * MIN);
    r.read_now("work", vec![i.clone()]);
    // Due at start - 15 min = T0 + 5 min, evaluated 1 s later.
    r.step(5 * MIN + SEC, "work", vec![i]);
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].facts.len(), 7);
    assert_eq!(FACT_NAMES.last(), Some(&"announced_at"));
    assert_eq!(got[0].facts["announced_at"], iso(r.now()));
    assert_eq!(got[0].facts["announced_at"], iso(T0 + 5 * MIN + SEC));
    assert_eq!(got[0].time_ms, r.now());
}

#[test]
fn a_reannouncement_carries_its_own_time() {
    let r = Rig::with_calendar(LEAD);
    let mut rx = r.engine.calendar_events();
    let start = T0 + 10 * MIN;
    let i = single("I1", start, start + 30 * MIN);
    let mut declined = i.clone();
    declined.declined = true;

    r.read_now("work", vec![i.clone()]);
    let first = drain(&mut rx);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].facts["announced_at"], iso(T0));

    r.advance(MIN);
    r.read_now("work", vec![declined]);
    r.advance(MIN);
    r.read_now("work", vec![i]);
    let again = drain(&mut rx);
    assert_eq!(again.len(), 1, "{again:?}");
    assert!(again[0].id.as_deref().unwrap().ends_with("/r1"));
    assert_eq!(again[0].facts["announced_at"], iso(T0 + 2 * MIN));
}
