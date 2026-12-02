//! Fred's calendar monitor as a source on the event plane
//! (`calendar_source`): what an observer of `calendar://` is shown, what the
//! store keeps, and that no focus is told anything.
//!
//! Everything runs on the rig's `ManualClock`; times are offsets from `T0`.

use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::mother::notices::calendar_source::{
    instance_subject, key_of, CalendarInstance, CalendarRead, FACT_NAMES, FRESH_READ_MS,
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
    }
}

impl Rig {
    /// A read of `account` taken now; returns the withdrawn subjects.
    fn read_now(&self, account: &str, instances: Vec<CalendarInstance>) -> Vec<String> {
        self.engine
            .calendar_read(read(account, self.now(), instances))
    }

    /// Move the clock by `ms`, read `account` as of then, let the timers run.
    fn step(&self, ms: i64, account: &str, instances: Vec<CalendarInstance>) -> Vec<String> {
        self.advance(ms);
        let withdrawn = self.read_now(account, instances);
        self.tick();
        withdrawn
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
    let withdrawn = r.read_now("work", vec![single("I1", start, start + 30 * MIN)]);
    r.after(MIN);
    assert!(withdrawn.is_empty());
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

    // Moved before it was announced: one event, for the new start.
    r.read_now("work", vec![at(s1)]);
    r.step(10 * MIN, "work", vec![at(s2)]);
    r.step(14 * MIN, "work", vec![at(s2)]);
    assert!(drain(&mut rx).is_empty(), "T0+24: s2 is due at T0+35");
    r.step(11 * MIN, "work", vec![at(s2)]);
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].facts["start"], iso(s2));

    // Moved after it was announced, to a later time: announced again.
    r.step(MIN, "work", vec![at(s3)]);
    assert!(drain(&mut rx).is_empty());
    r.step(38 * MIN, "work", vec![at(s3)]);
    r.step(MIN, "work", vec![at(s3)]);
    let got = drain(&mut rx);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].facts["start"], iso(s3));

    // Moved to a time that has already started: nothing.
    let past = r.now() - 10 * MIN;
    r.step(MIN, "work", vec![at(past)]);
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
    let withdrawn = r.read_now("work", vec![cancelled]);
    assert_eq!(
        withdrawn,
        vec![instance_subject("work", Some("S"), "I1").unwrap()]
    );
    assert!(drain(&mut rx).is_empty());
    // Reported once.
    r.advance(MIN);
    assert!(r.read_now("work", vec![]).is_empty());
    // Gone from a read that covers its start: also withdrawn, for one that was
    // not reported yet.
    let other = series("S", "I2", T0 + 30 * MIN, T0 + 60 * MIN);
    r.read_now("work", vec![other.clone()]);
    r.step(16 * MIN, "work", vec![other]);
    assert_eq!(drain(&mut rx).len(), 1);
    let withdrawn = r.read_now("work", vec![]);
    assert_eq!(
        withdrawn,
        vec![instance_subject("work", Some("S"), "I2").unwrap()]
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
    assert_eq!(drain(&mut rx).len(), 513);
    let store = store_json(&r);
    let kept = store["calendar_announced"].as_array().unwrap();
    assert_eq!(kept.len(), 512);
    let keys: Vec<_> = kept
        .iter()
        .map(|e| e["instance"].as_str().unwrap())
        .collect();
    assert!(!keys.contains(&key_of("I0").as_str()));
    assert!(keys.contains(&key_of("I1").as_str()));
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
