//! P1: the facts a device is given about what waits on it, so a phone can show
//! a decision card and answer it (the answer verb is `docs/device-decisions.md`;
//! this is the "push facts" half of that page).
//!
//! A real `PushEngine` over a recording transport and a real device registry
//! (`tests/support/push_facts_rig.rs`), on an injected clock. Nothing touches
//! Apple. What a device reads is what `dispatch` of `PushWaiting` / `PushDetail`
//! returns, here as `waiting_at(device, now)` / `detail_at(device, item_ref, now)`.
//!
//! * the list and the badge always agree (`items.len() == badge`);
//! * `may_answer` is true exactly when the device may answer the item: a decision
//!   by the one rule (`device_may_answer_decision`), an approval by the router's
//!   eligibility, never a Mother job or a review;
//! * a waiting item says which agent asked, since when, until when, which request,
//!   and (an approval, to a device that may answer it) which session;
//! * an item that ended in the last ten minutes says how, in closed facts;
//! * a connected device is sent its new list when it changes (`set_device_sink`),
//!   at most once a second, and never when nothing changed.
//!
//! Privacy of all of this is in `tests/push_approval_privacy.rs`; the wire shapes
//! are in `tests/push_wire.rs`; the golden files in `tests/push_approval_fixtures.rs`.
//! Withdrawal on resolution is in `tests/push_engine.rs`.

#![allow(clippy::too_many_arguments)]

use std::collections::BTreeMap;
use std::time::Duration as StdDuration;

use chrono::{DateTime, Utc};
use nostromo::ipc::devices::DeviceKind;
use nostromo::ipc::protocol::{DecisionResolution, DecisionStay, ServerMsg};
use nostromo::push::wire::{
    AgentClass, PushCapabilities, PushEndedHow, PushKinds, PushPrefs, PushWaitingItem,
};
use serde_json::Value;

#[path = "support/push_facts_rig.rs"]
mod facts_rig;
use facts_rig::*;

fn json_of(item: &PushWaitingItem) -> Value {
    serde_json::to_value(item).unwrap()
}

/// `device`'s list at `now`, with every item's `item_ref` made known.
fn refs_by_request(rig: &FactsRig, device: &str, now: DateTime<Utc>) -> BTreeMap<String, String> {
    rig.waiting(device, now)
        .0
        .into_iter()
        .filter_map(|i| i.request_id.map(|r| (r, i.item_ref)))
        .collect()
}

// ── P1-1: the list and the badge agree ───────────────────────────────────────

const PRIMARY_DECISIONS: u8 = 1;
const SATELLITE_DECISIONS: u8 = 2;
const APPROVALS: u8 = 4;
const MOTHER: u8 = 8;
const REVIEW: u8 = 16;
const EXPIRED_DECISION: u8 = 32;

fn populate(rig: &FactsRig, parts: u8, t: DateTime<Utc>) {
    let e = &rig.engine;
    if parts & PRIMARY_DECISIONS != 0 {
        e.ingest(Ask::new(None, &req(1)).frame(), t);
        e.ingest(Ask::new(None, &req(2)).frame(), t);
    }
    if parts & SATELLITE_DECISIONS != 0 {
        e.ingest(
            Ask::new(Some(PERSONAL), &req(3))
                .agent(AgentClass::Perri)
                .frame(),
            t,
        );
        e.ingest(Ask::new(Some(WORK), &req(4)).may_answer(false).frame(), t);
    }
    if parts & APPROVALS != 0 {
        e.ingest(
            approval_frame(PERSONAL, "claudia-a", 1, AgentClass::Claudia),
            t,
        );
        e.ingest(
            approval_frame(PERSONAL, "claudia-b", 2, AgentClass::Fred),
            t,
        );
    }
    if parts & MOTHER != 0 {
        e.ingest(
            jobs_frame(Some(PERSONAL), vec![awaiting_job("aaaa0001", t)]),
            t,
        );
    }
    if parts & REVIEW != 0 {
        e.ingest(
            queue_frame(Some(WORK), vec![requested_pr("someone/repo", 7)]),
            t,
        );
    }
    if parts & EXPIRED_DECISION != 0 {
        e.ingest(Ask::new(None, &req(9)).deadline(t + secs(60)).frame(), t);
    }
}

fn kinds(edit: impl FnOnce(&mut PushKinds)) -> PushPrefs {
    let mut prefs = PushPrefs::default();
    edit(&mut prefs.kinds);
    prefs
}

/// Which kinds every device in a scenario has switched off.
#[derive(Clone, Copy)]
enum Off {
    Nothing,
    Decisions,
    Approvals,
    MotherAndReviews,
    Everything,
}

fn prefs_with(off: Off) -> PushPrefs {
    kinds(|k| match off {
        Off::Nothing => {}
        Off::Decisions => k.decision = false,
        Off::Approvals => k.approval = false,
        Off::MotherAndReviews => {
            k.mother = false;
            k.review = false;
        }
        Off::Everything => {
            k.mother = false;
            k.review = false;
            k.decision = false;
            k.approval = false;
        }
    })
}

#[tokio::test]
async fn every_device_is_listed_exactly_what_its_badge_counts_in_every_mix() {
    // Ada's iPhone (Act, approvals build, accepted by the personal Mac), Bob's iPhone
    // (no Act, approvals build, not accepted), a watch, an iPad with Act and no approvals build.
    // Expected list length per device: [ada, bob, watch, ipad].
    let all = PRIMARY_DECISIONS | SATELLITE_DECISIONS | APPROVALS | MOTHER | REVIEW;
    let table: Vec<(&str, u8, Off, [usize; 4])> = vec![
        (
            "the primary's decisions only",
            PRIMARY_DECISIONS,
            Off::Nothing,
            [2, 2, 2, 2],
        ),
        (
            "decisions on the primary and on satellites",
            PRIMARY_DECISIONS | SATELLITE_DECISIONS,
            Off::Nothing,
            [4, 4, 4, 4],
        ),
        (
            "plus approvals only a device that may answer is told",
            PRIMARY_DECISIONS | SATELLITE_DECISIONS | APPROVALS,
            Off::Nothing,
            [6, 4, 4, 4],
        ),
        (
            "Mother and a review only",
            MOTHER | REVIEW,
            Off::Nothing,
            [2, 2, 2, 2],
        ),
        ("everything", all, Off::Nothing, [8, 6, 6, 6]),
        (
            "everything, decisions switched off",
            all,
            Off::Decisions,
            [4, 2, 2, 2],
        ),
        (
            "everything, approvals switched off",
            all,
            Off::Approvals,
            [6, 6, 6, 6],
        ),
        (
            "everything, Mother and reviews switched off",
            all,
            Off::MotherAndReviews,
            [6, 4, 4, 4],
        ),
        (
            "everything, every kind switched off",
            all,
            Off::Everything,
            [0, 0, 0, 0],
        ),
        (
            "everything and a decision whose asker has already given up",
            all | EXPIRED_DECISION,
            Off::Nothing,
            [8, 6, 6, 6],
        ),
    ];

    for (name, parts, off, expected) in table {
        let mut rig = FactsRig::new();
        let ada = rig.iphone("Ada's iPhone", true);
        let bob = rig.iphone("Bob's iPhone", false);
        let watch = rig.phone(
            "Watch",
            DeviceKind::Watch,
            false,
            PushCapabilities::default(),
        );
        let ipad = rig.phone("iPad", DeviceKind::Ipad, true, PushCapabilities::default());
        rig.elig.allow(PERSONAL, &ada);
        rig.elig.allow(PERSONAL, &ipad);
        let devices = [&ada, &bob, &watch, &ipad];
        for d in devices {
            rig.set_prefs(d, prefs_with(off));
        }
        let t0 = base();
        rig.start(t0).await;
        populate(&rig, parts, t0 + secs(1));
        rig.engine.step_at(t0 + secs(1)).await;

        let now = t0 + secs(120);
        for (device, want) in devices.iter().zip(expected) {
            let (items, badge) = rig.waiting(device, now);
            assert_eq!(
                items.len(),
                badge as usize,
                "{name}: the list and the badge disagree: {items:?}"
            );
            assert_eq!(items.len(), want, "{name}: wrong list: {items:?}");
        }
    }
}

// ── P1-2: may_answer ─────────────────────────────────────────────────────────

struct Row {
    name: &'static str,
    host: Option<&'static str>,
    host_says_yes: bool,
    stays: Option<DecisionStay>,
    kind: DeviceKind,
    act: bool,
    accepted_by_host: bool,
    expect: bool,
}

fn row(
    name: &'static str,
    host: Option<&'static str>,
    kind: DeviceKind,
    act: bool,
    accepted_by_host: bool,
    expect: bool,
) -> Row {
    Row {
        name,
        host,
        host_says_yes: true,
        stays: None,
        kind,
        act,
        accepted_by_host,
        expect,
    }
}

#[tokio::test]
async fn a_decision_may_be_answered_exactly_when_the_one_rule_says_the_device_may() {
    use DeviceKind::{Ipad, Iphone, Watch};
    let rows = vec![
        // On the primary: holding an Act key is both "holds Act" and "accepted".
        row("primary, iPhone with Act", None, Iphone, true, false, true),
        row("primary, iPad with Act", None, Ipad, true, false, true),
        row(
            "primary, iPhone without Act",
            None,
            Iphone,
            false,
            false,
            false,
        ),
        row(
            "primary, iPhone without Act, though a satellite host would accept it",
            None,
            Iphone,
            false,
            true,
            false,
        ),
        row(
            "primary, a watch holding Act",
            None,
            Watch,
            true,
            false,
            false,
        ),
        Row {
            host_says_yes: false,
            ..row(
                "primary, the host says devices may not answer",
                None,
                Iphone,
                true,
                false,
                false,
            )
        },
        Row {
            stays: Some(DecisionStay::TooLong),
            ..row(
                "primary, the card is too long for a phone",
                None,
                Iphone,
                true,
                false,
                false,
            )
        },
        Row {
            stays: Some(DecisionStay::TooManyChoices),
            ..row(
                "primary, too many choices",
                None,
                Iphone,
                true,
                false,
                false,
            )
        },
        Row {
            stays: Some(DecisionStay::HiddenCharacters),
            ..row(
                "primary, hidden characters",
                None,
                Iphone,
                true,
                false,
                false,
            )
        },
        Row {
            stays: Some(DecisionStay::Unknown),
            ..row(
                "primary, a reason a newer daemon sent",
                None,
                Iphone,
                true,
                false,
                false,
            )
        },
        // On a personal satellite: the host's acceptance is the router's rule, not the registry's.
        row(
            "satellite, accepted iPhone",
            Some(PERSONAL),
            Iphone,
            false,
            true,
            true,
        ),
        row(
            "satellite, accepted iPad with Act",
            Some(PERSONAL),
            Ipad,
            true,
            true,
            true,
        ),
        row(
            "satellite, iPhone it does not accept",
            Some(PERSONAL),
            Iphone,
            false,
            false,
            false,
        ),
        row(
            "satellite, iPhone with Act the host does not accept",
            Some(PERSONAL),
            Iphone,
            true,
            false,
            false,
        ),
        row(
            "satellite, an accepted watch",
            Some(PERSONAL),
            Watch,
            false,
            true,
            false,
        ),
        Row {
            host_says_yes: false,
            ..row(
                "satellite, accepted but the host says no",
                Some(PERSONAL),
                Iphone,
                false,
                true,
                false,
            )
        },
        Row {
            stays: Some(DecisionStay::TooLong),
            ..row(
                "satellite, accepted but the card stays on the Mac",
                Some(PERSONAL),
                Iphone,
                false,
                true,
                false,
            )
        },
        Row {
            host_says_yes: false,
            ..row(
                "work satellite, accepted",
                Some(WORK),
                Iphone,
                false,
                true,
                false,
            )
        },
    ];

    for r in rows {
        let mut rig = FactsRig::new();
        let device = rig.phone(r.name, r.kind, r.act, approvals());
        let label = r.host.unwrap_or(LOCAL);
        if r.accepted_by_host {
            rig.elig.allow(label, &device);
        }
        let t0 = base();
        rig.start(t0).await;
        let mut ask = Ask::new(r.host, &req(1)).may_answer(r.host_says_yes);
        if let Some(why) = r.stays {
            ask = ask.stays(why);
        }
        rig.engine.ingest(ask.frame(), t0 + secs(1));
        let now = t0 + secs(2);

        let item = rig
            .item_for(&device, &req(1), now)
            .unwrap_or_else(|| panic!("{}: the decision is listed", r.name));
        assert_eq!(item.may_answer, r.expect, "{}: waiting item", r.name);
        assert_eq!(
            json_of(&item).get("may_answer").is_some(),
            r.expect,
            "{}: the key is written only when true",
            r.name
        );
        let detail = rig.detail(&device, &item.item_ref, now);
        assert!(detail.waiting, "{}", r.name);
        assert_eq!(detail.may_answer, r.expect, "{}: push_detail", r.name);
        assert_eq!(
            detail.json.get("may_answer").is_some(),
            r.expect,
            "{}: push_detail key",
            r.name
        );
    }
}

#[tokio::test]
async fn an_approval_may_be_answered_by_the_device_its_host_accepts_and_is_never_listed_to_another()
{
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    let bob = rig.iphone("Bob's iPhone", true);
    rig.elig.allow(PERSONAL, &ada);
    let t0 = base();
    rig.start(t0).await;
    rig.engine.ingest(
        approval_frame(PERSONAL, "claudia-a", 2, AgentClass::Perri),
        t0 + secs(1),
    );
    let now = t0 + secs(2);

    let item = rig.approval_item(&ada, now).expect("Ada is told");
    assert!(item.may_answer);
    assert_eq!(item.tag.as_deref(), Some("claudia-a"), "{item:?}");
    let detail = rig.detail(&ada, &item.item_ref, now);
    assert!(detail.may_answer, "push_detail agrees");
    assert_eq!(detail.tag, item.tag, "the item's tag is the detail's tag");

    assert!(
        rig.approval_item(&bob, now).is_none(),
        "a device that may not answer is not told the session at all"
    );
}

#[tokio::test]
async fn an_approval_the_host_can_no_longer_be_answered_for_loses_may_answer_and_its_tag_together()
{
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    rig.elig.allow(PERSONAL, &ada);
    let t0 = base();
    rig.start(t0).await;
    rig.engine.ingest(
        approval_frame(PERSONAL, "claudia-a", 1, AgentClass::Perri),
        t0 + secs(15),
    );
    rig.engine.step_at(t0 + secs(15)).await;
    rig.engine.step_at(t0 + secs(46)).await;
    let before = rig.approval_item(&ada, t0 + secs(46)).expect("told");
    assert!(before.may_answer && before.tag.is_some());

    // The satellite's uplink goes down: the item is held as it is, but nothing can be answered.
    rig.elig.uplink_drops(PERSONAL);
    let item = rig
        .approval_item(&ada, t0 + secs(50))
        .expect("an item already told stays listed while its host is away");
    assert!(!item.may_answer, "{item:?}");
    assert_eq!(item.tag, None, "{item:?}");
    let detail = rig.detail(&ada, &item.item_ref, t0 + secs(50));
    assert!(
        detail.waiting && !detail.may_answer && detail.tag.is_none(),
        "{detail:?}"
    );
}

#[tokio::test]
async fn a_mother_job_and_a_review_are_never_answerable_and_carry_no_decision_facts() {
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    rig.elig.allow(PERSONAL, &ada);
    rig.elig.allow(WORK, &ada);
    let t0 = base();
    rig.start(t0).await;
    rig.engine.ingest(
        jobs_frame(Some(PERSONAL), vec![awaiting_job("aaaa0001", t0 + secs(1))]),
        t0 + secs(1),
    );
    rig.engine.ingest(
        queue_frame(Some(WORK), vec![requested_pr("someone/repo", 7)]),
        t0 + secs(1),
    );
    let now = t0 + secs(2);

    let (items, badge) = rig.waiting(&ada, now);
    assert_eq!((items.len(), badge), (2, 2), "{items:?}");
    for item in &items {
        let v = json_of(item);
        for key in ["may_answer", "agent_class", "deadline", "request_id", "tag"] {
            assert!(
                v.get(key).is_none(),
                "{:?} must not carry {key}: {v}",
                item.kind
            );
        }
        let detail = rig.detail(&ada, &item.item_ref, now);
        assert!(detail.waiting);
        assert!(!detail.may_answer, "{:?}", item.kind);
        assert!(detail.json.get("may_answer").is_none(), "{}", detail.json);
        assert!(
            detail.request_id.is_none() && detail.ended.is_none(),
            "{}",
            detail.json
        );
    }
}

// ── P1-2: what a waiting item says ───────────────────────────────────────────

#[tokio::test]
async fn a_waiting_decision_names_its_agent_its_start_its_deadline_and_its_request() {
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    let t0 = base();
    rig.start(t0).await;
    let raised = t0 + secs(5);
    let deadline = t0 + secs(300);
    rig.engine.ingest(
        Ask::new(None, &req(1))
            .agent(AgentClass::Fred)
            .deadline(deadline)
            .frame(),
        raised,
    );
    rig.engine.ingest(Ask::new(None, &req(2)).frame(), raised);

    let now = t0 + secs(20);
    let with_deadline = rig.item_for(&ada, &req(1), now).expect("listed");
    assert_eq!(with_deadline.agent_class, Some(AgentClass::Fred));
    assert_eq!(with_deadline.since, Some(raised));
    assert_eq!(with_deadline.deadline, Some(deadline));
    assert_eq!(with_deadline.request_id.as_deref(), Some(req(1).as_str()));
    assert_eq!(
        with_deadline.tag, None,
        "a decision has no session tag here"
    );

    let without = rig.item_for(&ada, &req(2), now).expect("listed");
    assert_eq!(without.agent_class, Some(AgentClass::Claudia));
    assert_eq!(without.deadline, None);
    assert!(
        json_of(&without).get("deadline").is_none(),
        "no timeout: no deadline key"
    );

    let detail = rig.detail(&ada, &with_deadline.item_ref, now);
    assert_eq!(detail.request_id.as_deref(), Some(req(1).as_str()));
}

#[tokio::test]
async fn a_decision_asked_again_under_the_same_request_keeps_its_start() {
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    let t0 = base();
    rig.start(t0).await;
    rig.engine
        .ingest(Ask::new(None, &req(1)).frame(), t0 + secs(5));
    // The Mac stamps the open decision again (a switch changed): same request.
    rig.engine
        .ingest(Ask::new(None, &req(1)).frame(), t0 + secs(40));
    let item = rig.item_for(&ada, &req(1), t0 + secs(41)).expect("listed");
    assert_eq!(item.since, Some(t0 + secs(5)));
}

#[tokio::test]
async fn a_waiting_approval_names_its_agent_its_start_and_its_session_but_no_request() {
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    rig.elig.allow(PERSONAL, &ada);
    let t0 = base();
    rig.start(t0).await;
    rig.engine.ingest(
        approval_frame(PERSONAL, "claudia-a", 1, AgentClass::Teri),
        t0 + secs(30),
    );
    let item = rig.approval_item(&ada, t0 + secs(40)).expect("listed");
    assert_eq!(item.agent_class, Some(AgentClass::Teri));
    assert_eq!(item.since, Some(t0 + secs(30)));
    assert_eq!(item.tag.as_deref(), Some("claudia-a"));
    assert_eq!(item.request_id, None);
    assert_eq!(item.deadline, None);
}

// ── P1-2: how an item ended ──────────────────────────────────────────────────

#[tokio::test]
async fn a_decision_that_ended_says_how_and_who_for_ten_minutes_and_is_no_longer_waiting() {
    use DecisionResolution::{Answered, Cancelled, Dismissed, Timeout};
    let table = [
        (
            "answered on a device",
            Some(PERSONAL),
            Answered,
            Some("Ada's iPad"),
            PushEndedHow::Answered,
            Some("Ada's iPad"),
            None,
        ),
        (
            "answered at the primary's own Mac",
            None,
            Answered,
            None,
            PushEndedHow::Answered,
            None,
            Some(LOCAL),
        ),
        (
            "answered at a satellite's Mac",
            Some(PERSONAL),
            Answered,
            None,
            PushEndedHow::Answered,
            None,
            Some(PERSONAL),
        ),
        (
            "dismissed at a satellite's Mac",
            Some(PERSONAL),
            Dismissed,
            None,
            PushEndedHow::Dismissed,
            None,
            Some(PERSONAL),
        ),
        (
            "dismissed on a device",
            Some(PERSONAL),
            Dismissed,
            Some("Ada's iPad"),
            PushEndedHow::Dismissed,
            Some("Ada's iPad"),
            None,
        ),
        (
            "timed out",
            Some(PERSONAL),
            Timeout,
            None,
            PushEndedHow::TimedOut,
            None,
            None,
        ),
        (
            "timed out on the primary",
            None,
            Timeout,
            None,
            PushEndedHow::TimedOut,
            None,
            None,
        ),
        (
            "cancelled, its session went away",
            Some(WORK),
            Cancelled,
            None,
            PushEndedHow::Cancelled,
            None,
            None,
        ),
    ];
    for (name, host, resolution, by_device, how, want_device, want_host) in table {
        let mut rig = FactsRig::new();
        let ada = rig.iphone("Ada's iPhone", true);
        rig.elig.allow(PERSONAL, &ada);
        let t0 = base();
        rig.start(t0).await;
        rig.engine
            .ingest(Ask::new(host, &req(1)).frame(), t0 + secs(1));
        // The device has been told about it (the item reference is known).
        let item_ref = refs_by_request(&rig, &ada, t0 + secs(2))[&req(1)].clone();

        let ended_at = t0 + secs(30);
        rig.engine
            .ingest(resolved(host, &req(1), resolution, by_device), ended_at);

        let detail = rig.detail(&ada, &item_ref, t0 + secs(31));
        assert!(!detail.waiting, "{name}: an ended item is not waiting");
        assert_eq!(detail.text, None, "{name}");
        let ended = detail
            .ended
            .unwrap_or_else(|| panic!("{name}: no ending: {}", detail.json));
        assert_eq!(ended.how, how, "{name}");
        assert_eq!(ended.by_device.as_deref(), want_device, "{name}");
        assert_eq!(ended.by_host.as_deref(), want_host, "{name}");
        assert_eq!(ended.at, ended_at, "{name}");
        let keys: Vec<&String> = detail.json["ended"].as_object().unwrap().keys().collect();
        assert!(
            keys.iter()
                .all(|k| ["how", "by_device", "by_host", "at"].contains(&k.as_str())),
            "{name}: closed facts only: {}",
            detail.json
        );

        let (items, badge) = rig.waiting(&ada, t0 + secs(31));
        assert!(items.is_empty() && badge == 0, "{name}: {items:?}");
    }
}

#[tokio::test]
async fn a_decision_dropped_at_its_deadline_ends_as_timed_out() {
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    let t0 = base();
    rig.start(t0).await;
    let deadline = t0 + secs(60);
    rig.engine.ingest(
        Ask::new(Some(PERSONAL), &req(1)).deadline(deadline).frame(),
        t0 + secs(1),
    );
    let item_ref = refs_by_request(&rig, &ada, t0 + secs(2))[&req(1)].clone();

    rig.engine.housekeeping(None, t0 + secs(59));
    assert!(
        rig.detail(&ada, &item_ref, t0 + secs(59)).waiting,
        "still waiting at 59 s"
    );

    rig.engine.housekeeping(None, t0 + secs(61));
    let detail = rig.detail(&ada, &item_ref, t0 + secs(62));
    assert!(!detail.waiting);
    let ended = detail
        .ended
        .expect("the asker gave up: an ending is recorded");
    assert_eq!(ended.how, PushEndedHow::TimedOut);
    assert_eq!((ended.by_device, ended.by_host), (None, None));
    assert!(
        ended.at >= deadline && ended.at <= t0 + secs(61),
        "when it ended: {}",
        ended.at
    );
}

#[tokio::test]
async fn an_approval_session_whose_requests_are_all_answered_ends_as_ended_at_its_host() {
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    rig.elig.allow(PERSONAL, &ada);
    let t0 = base();
    rig.start(t0).await;
    rig.engine.ingest(
        approval_frame(PERSONAL, "claudia-a", 2, AgentClass::Perri),
        t0 + secs(15),
    );
    let item = rig.approval_item(&ada, t0 + secs(16)).expect("listed");

    let ended_at = t0 + secs(60);
    rig.engine.ingest(
        approval_frame(PERSONAL, "claudia-a", 0, AgentClass::Perri),
        ended_at,
    );
    let detail = rig.detail(&ada, &item.item_ref, t0 + secs(61));
    assert!(!detail.waiting);
    assert_eq!(
        detail.tag, None,
        "nothing waits any more, so there is no session to name"
    );
    let ended = detail.ended.expect("an ending");
    assert_eq!(ended.how, PushEndedHow::Ended);
    assert_eq!(ended.by_host.as_deref(), Some(PERSONAL));
    assert_eq!(ended.by_device, None);
    assert_eq!(ended.at, ended_at);
}

#[tokio::test]
async fn an_approval_ending_is_not_told_to_a_device_that_may_no_longer_answer_on_its_host() {
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    let bob = rig.iphone("Bob's iPhone", true);
    rig.elig.allow(PERSONAL, &ada);
    rig.elig.allow(PERSONAL, &bob);
    let t0 = base();
    rig.start(t0).await;
    rig.engine.ingest(
        approval_frame(PERSONAL, "claudia-a", 1, AgentClass::Perri),
        t0 + secs(15),
    );
    let item = rig.approval_item(&ada, t0 + secs(16)).expect("listed");
    assert!(rig.approval_item(&bob, t0 + secs(16)).is_some());

    // Bob's Act grant is withdrawn before the session ends.
    rig.elig.revoke(PERSONAL, &bob);
    rig.engine.ingest(
        approval_frame(PERSONAL, "claudia-a", 0, AgentClass::Perri),
        t0 + secs(60),
    );

    let told = rig.detail(&ada, &item.item_ref, t0 + secs(61));
    assert!(told.ended.is_some(), "a device that may answer is told");
    let refused = rig.detail(&bob, &item.item_ref, t0 + secs(61));
    assert!(!refused.waiting);
    assert_eq!(
        refused.ended, None,
        "who ended it, and where, is not told to a device that may no longer answer there: {}",
        refused.json
    );
}

#[tokio::test]
async fn by_device_is_capped_and_stripped_like_a_satellites() {
    for (name, given, want) in [
        (
            "a plain name",
            "Ada's iPhone".to_string(),
            Some("Ada's iPhone".to_string()),
        ),
        (
            "control characters go",
            "Ada\u{7}\n's phone".to_string(),
            Some("Ada's phone".to_string()),
        ),
        ("64 characters stay", "x".repeat(64), Some("x".repeat(64))),
        ("65 characters are dropped", "x".repeat(65), None),
        ("empty is dropped", String::new(), None),
    ] {
        let mut rig = FactsRig::new();
        let ada = rig.iphone("Ada's iPhone", true);
        let t0 = base();
        rig.start(t0).await;
        rig.engine
            .ingest(Ask::new(None, &req(1)).frame(), t0 + secs(1));
        let item_ref = refs_by_request(&rig, &ada, t0 + secs(2))[&req(1)].clone();
        rig.engine.ingest(
            resolved(None, &req(1), DecisionResolution::Answered, Some(&given)),
            t0 + secs(10),
        );
        let ended = rig
            .detail(&ada, &item_ref, t0 + secs(11))
            .ended
            .expect("an ending");
        assert_eq!(ended.by_device, want, "{name}");
    }
}

#[tokio::test]
async fn an_item_that_never_waited_has_no_ending_to_tell() {
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    let t0 = base();
    rig.start(t0).await;
    let detail = rig.detail(&ada, "0123456789abcdef", t0 + secs(5));
    assert!(!detail.waiting);
    assert!(detail.ended.is_none(), "{}", detail.json);
    assert!(detail.json.get("ended").is_none());
}

#[tokio::test]
async fn only_the_newest_256_endings_are_kept() {
    let mut rig = FactsRig::new();
    let ada = rig.iphone("Ada's iPhone", true);
    let t0 = base();
    rig.start(t0).await;
    // 300 open decisions over five satellites (a host may hold 64 at most).
    let hosts = ["h1", "h2", "h3", "h4", "h5"];
    let host_of = |i: u32| hosts[(i % 5) as usize];
    for i in 0..300u32 {
        rig.engine.ingest(
            Ask::new(Some(host_of(i)), &req(1000 + i)).frame(),
            t0 + secs(1),
        );
    }
    let refs = refs_by_request(&rig, &ada, t0 + secs(2));
    assert_eq!(refs.len(), 300, "every decision is listed and so known");

    for i in 0..300u32 {
        rig.engine.ingest(
            resolved(
                Some(host_of(i)),
                &req(1000 + i),
                DecisionResolution::Answered,
                Some("Ada's iPad"),
            ),
            t0 + secs(10 + i as i64),
        );
    }
    let now = t0 + secs(320);
    let kept: Vec<u32> = (0..300u32)
        .filter(|i| rig.detail(&ada, &refs[&req(1000 + i)], now).ended.is_some())
        .collect();
    assert_eq!(kept.len(), 256, "capped at 256");
    assert_eq!(*kept.last().unwrap(), 299, "the newest is kept");
    assert_eq!(kept[0], 44, "it is the oldest that make room");
}

// ── P1-3: a connected device is sent its new list ────────────────────────────

fn sent_waiting(msg: &ServerMsg) -> (Vec<PushWaitingItem>, u32) {
    match msg {
        ServerMsg::PushWaiting { items, badge } => (items.clone(), *badge),
        other => panic!("the sink only carries push_waiting, got {other:?}"),
    }
}

#[tokio::test]
async fn a_device_is_baselined_without_being_sent_anything_even_when_items_already_wait() {
    let mut rig = FactsRig::new();
    rig.record_sink();
    let ada = rig.iphone("Ada's iPhone", true);
    let t0 = base();
    rig.engine.ingest(Ask::new(None, &req(1)).frame(), t0);
    rig.engine.step_at(t0).await;
    for s in [5, 30, 90] {
        rig.engine.step_at(t0 + secs(s)).await;
    }
    assert!(
        rig.take_sink().is_empty(),
        "a device with no baseline is baselined, not sent a list it did not ask for"
    );
    let _ = ada;
}

#[tokio::test]
async fn a_connected_device_is_sent_its_list_when_an_item_starts_and_when_it_is_resolved() {
    let mut rig = FactsRig::new();
    rig.record_sink();
    let ada = rig.iphone("Ada's iPhone", true);
    let bob = rig.iphone("Bob's iPhone", false);
    let t0 = base();
    rig.start(t0).await;
    rig.engine.step_at(t0 + secs(3)).await;
    assert!(rig.take_sink().is_empty(), "nothing has changed");

    // An item starts. Within five seconds (the loop steps once a second) each device has the new list.
    let started = t0 + secs(10);
    rig.engine.ingest(Ask::new(None, &req(1)).frame(), started);
    let mut first_arrival = None;
    let mut got = Vec::new();
    for s in 0..=5 {
        rig.engine.step_at(started + secs(s)).await;
        let sent = rig.take_sink();
        if !sent.is_empty() && first_arrival.is_none() {
            first_arrival = Some(s);
        }
        got.extend(sent);
    }
    assert!(first_arrival.is_some(), "no update within 5 s");
    assert_eq!(
        got.len(),
        2,
        "one update for each device, no repeats: {got:?}"
    );
    for device in [&ada, &bob] {
        let (_, msg) = got
            .iter()
            .find(|(d, _)| d == device)
            .expect("sent to this device");
        let (items, badge) = sent_waiting(msg);
        assert_eq!((items.len(), badge), (1, 1));
        assert_eq!(items[0].request_id.as_deref(), Some(req(1).as_str()));
        // It is exactly what the device would read if it asked.
        assert_eq!(
            serde_json::to_value(msg).unwrap(),
            serde_json::to_value(rig.engine.waiting_at(device, started + secs(5))).unwrap()
        );
    }
    // Ada may answer it; Bob (no Act) may not: each is sent its own facts.
    let ada_item = sent_waiting(&got.iter().find(|(d, _)| *d == ada).unwrap().1)
        .0
        .remove(0);
    let bob_item = sent_waiting(&got.iter().find(|(d, _)| *d == bob).unwrap().1)
        .0
        .remove(0);
    assert!(ada_item.may_answer && !bob_item.may_answer);

    // The decision is answered at the Mac.
    let answered = t0 + secs(30);
    rig.engine.ingest(
        resolved(None, &req(1), DecisionResolution::Answered, None),
        answered,
    );
    for s in 0..=5 {
        rig.engine.step_at(answered + secs(s)).await;
    }
    let got = rig.take_sink();
    assert_eq!(got.len(), 2, "{got:?}");
    for (_, msg) in &got {
        let (items, badge) = sent_waiting(msg);
        assert!(items.is_empty() && badge == 0, "{msg:?}");
    }
}

#[tokio::test]
async fn updates_to_one_device_are_coalesced_to_one_a_second_and_nothing_is_lost() {
    let mut rig = FactsRig::new();
    rig.record_sink();
    let ada = rig.iphone("Ada's iPhone", true);
    let t0 = base();
    rig.start(t0).await;
    rig.engine.step_at(t0 + secs(3)).await;
    assert!(rig.take_sink().is_empty());

    let t = t0 + secs(10);
    rig.engine.ingest(Ask::new(None, &req(1)).frame(), t);
    rig.engine.step_at(t).await;
    assert_eq!(rig.take_sink().len(), 1, "the first change goes out");

    // Two more changes inside the second: nothing yet.
    rig.engine
        .ingest(Ask::new(None, &req(2)).frame(), t + millis(400));
    rig.engine.step_at(t + millis(400)).await;
    rig.engine
        .ingest(Ask::new(None, &req(3)).frame(), t + millis(700));
    rig.engine.step_at(t + millis(700)).await;
    rig.engine.step_at(t + millis(900)).await;
    assert!(rig.take_sink().is_empty(), "at most one a second");

    // A later step takes both in one list.
    rig.engine.step_at(t + millis(1200)).await;
    let got = rig.take_sink();
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].0, ada);
    let (items, badge) = sent_waiting(&got[0].1);
    assert_eq!((items.len(), badge), (3, 3));

    // And the limit holds from that send on.
    rig.engine
        .ingest(Ask::new(None, &req(4)).frame(), t + millis(1300));
    rig.engine.step_at(t + millis(1300)).await;
    assert!(rig.take_sink().is_empty());
    rig.engine.step_at(t + millis(2400)).await;
    let got = rig.take_sink();
    assert_eq!(got.len(), 1);
    assert_eq!(sent_waiting(&got[0].1).1, 4);
}

#[tokio::test]
async fn a_device_is_sent_nothing_when_nothing_changed() {
    let mut rig = FactsRig::new();
    rig.record_sink();
    let _ada = rig.iphone("Ada's iPhone", true);
    let t0 = base();
    rig.start(t0).await;
    rig.engine
        .ingest(Ask::new(None, &req(1)).frame(), t0 + secs(1));
    rig.engine.step_at(t0 + secs(1)).await;
    rig.take_sink();

    for s in 2..30 {
        rig.engine.step_at(t0 + secs(s)).await;
    }
    assert!(rig.take_sink().is_empty(), "no change, no message");

    // An item that came and went between two steps leaves the list as it was.
    let t = t0 + secs(40);
    rig.engine.ingest(Ask::new(None, &req(2)).frame(), t);
    rig.engine.ingest(
        resolved(None, &req(2), DecisionResolution::Dismissed, None),
        t,
    );
    rig.engine.step_at(t).await;
    rig.engine.step_at(t + secs(2)).await;
    assert!(rig.take_sink().is_empty(), "the list is what it was");
}

#[tokio::test]
async fn a_list_a_device_asked_for_is_the_list_it_has() {
    let mut rig = FactsRig::new();
    rig.record_sink();
    let ada = rig.iphone("Ada's iPhone", true);
    let bob = rig.iphone("Bob's iPhone", true);
    let t0 = base();
    rig.start(t0).await;
    rig.engine.step_at(t0 + secs(3)).await;
    let t = t0 + secs(10);
    rig.engine.ingest(Ask::new(None, &req(1)).frame(), t);

    // Ada opens the app and asks before the next step.
    let reply = rig.waiting(&ada, t);
    assert_eq!(reply.1, 1);
    rig.engine.step_at(t).await;
    rig.engine.step_at(t + secs(2)).await;
    let got = rig.take_sink();
    assert_eq!(
        got.len(),
        1,
        "only the device that did not ask is sent it: {got:?}"
    );
    assert_eq!(got[0].0, bob);
}

#[tokio::test]
async fn a_device_is_sent_only_changes_to_what_it_is_told_about() {
    let mut rig = FactsRig::new();
    rig.record_sink();
    let ada = rig.iphone("Ada's iPhone", true);
    let bob = rig.iphone("Bob's iPhone", true);
    let quiet = rig.iphone("Dee's iPhone", true);
    rig.elig.allow(PERSONAL, &ada);
    rig.elig.allow(PERSONAL, &quiet);
    rig.set_prefs(&quiet, kinds(|k| k.decision = false));
    let t0 = base();
    rig.start(t0).await;
    rig.engine.step_at(t0 + secs(3)).await;

    // An approval only Ada and Dee may answer.
    let t = t0 + secs(20);
    rig.engine.ingest(
        approval_frame(PERSONAL, "claudia-a", 1, AgentClass::Perri),
        t,
    );
    rig.engine.step_at(t).await;
    let got = rig.take_sink();
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().any(|(d, _)| *d == ada) && got.iter().any(|(d, _)| *d == quiet));
    assert!(
        got.iter().all(|(d, _)| *d != bob),
        "Bob is told nothing about it"
    );

    // A decision: everyone but the device that switched decisions off.
    let t = t0 + secs(30);
    rig.engine.ingest(Ask::new(None, &req(1)).frame(), t);
    rig.engine.step_at(t).await;
    let got = rig.take_sink();
    let mut to: Vec<&String> = got.iter().map(|(d, _)| d).collect();
    to.sort();
    let mut want = vec![&ada, &bob];
    want.sort();
    assert_eq!(to, want, "{got:?}");
}

#[tokio::test]
async fn a_device_is_sent_its_list_again_when_what_it_may_do_with_an_item_changes() {
    let mut rig = FactsRig::new();
    rig.record_sink();
    let ada = rig.iphone("Ada's iPhone", false);
    rig.elig.allow(PERSONAL, &ada);
    let t0 = base();
    rig.start(t0).await;
    let t = t0 + secs(10);
    rig.engine
        .ingest(Ask::new(Some(PERSONAL), &req(1)).frame(), t);
    rig.engine.step_at(t).await;
    let first = rig.take_sink();
    assert_eq!(first.len(), 1);
    assert!(sent_waiting(&first[0].1).0[0].may_answer);

    // The Mac stops accepting the device: the badge is the same, the list is not.
    rig.elig.revoke(PERSONAL, &ada);
    rig.engine.step_at(t + secs(3)).await;
    let got = rig.take_sink();
    assert_eq!(got.len(), 1, "{got:?}");
    let (items, badge) = sent_waiting(&got[0].1);
    assert_eq!(badge, 1);
    assert!(!items[0].may_answer, "{items:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_running_engine_sends_a_connected_device_its_new_list_within_five_seconds() {
    use nostromo::ipc::protocol::ServerMsg as Msg;
    let mut rig = FactsRig::new();
    rig.record_sink();
    let ada = rig.iphone("Ada's iPhone", true);
    let (tx, rx) = tokio::sync::broadcast::channel::<Msg>(16);
    let handle = rig.engine.spawn(rx, None);

    // The loop baselines the device on its first tick.
    tokio::time::sleep(StdDuration::from_millis(2500)).await;
    assert!(rig.take_sink().is_empty());

    tx.send(Ask::new(None, &req(1)).frame()).unwrap();
    let began = std::time::Instant::now();
    let mut got = Vec::new();
    while began.elapsed() < StdDuration::from_secs(5) && got.is_empty() {
        tokio::time::sleep(StdDuration::from_millis(100)).await;
        got = rig.take_sink();
    }
    handle.abort();
    assert_eq!(got.len(), 1, "an update within 5 s: {got:?}");
    assert_eq!(got[0].0, ada);
    let (items, badge) = sent_waiting(&got[0].1);
    assert_eq!((items.len(), badge), (1, 1));
}
