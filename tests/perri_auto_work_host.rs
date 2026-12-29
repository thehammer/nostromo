//! Perri's **auto mode** on a `work`-egress Mac (`docs/perri-auto-mode.md`,
//! design W2: "status card out, off in"), from outside the daemons: a real
//! primary, a real work-egress satellite `mac-w` and a real personal one
//! `mac-p`, each with auto mode wired as `nostromd` wires it, its operator app,
//! and a fake GitHub of its own. A tap on each uplink keeps every frame that
//! left the Mac, verbatim.
//!
//! What a work Mac does:
//!
//! 1. it is turned on at that Mac, and posts;
//! 2. it sends one thing about auto mode: a card of closed words, times to the
//!    minute and one count, with no name in it;
//! 3. the primary passes that card to paired iPhones and iPads, now and when
//!    they connect, and takes no other shape of it;
//! 4. any paired iPhone or iPad turns it off, View tier included;
//! 5. no device turns it on or keeps it on;
//! 7. an Apple TV and a watch do nothing here, and with the uplink down the
//!    Mac's own CLI still turns it off.
//!
//! (Case 6 of the plan is `tests/act_perri.rs`'s own work-host test, unchanged;
//! case 8 is in `tests/act_decide_work_host.rs`.) The last section is who is
//! sent a card at all, and what a primary makes of frames it does not know.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    unused_imports,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/perri_run_fakes.rs"]
mod perri_fakes;
#[path = "support/watch_rig.rs"]
mod watch;

include!("support/act_world.rs");
include!("support/perri_auto_world.rs");

use nostromo::ipc::act::ActivityKind;
use nostromo::ipc::client::DaemonClient;

/// How long a thing that must not happen is given to happen.
const A_WHILE: Duration = Duration::from_millis(1500);

/// The primary and the work Mac.
async fn work_world() -> (Rig, AutoSat) {
    let primary = Rig::new().await;
    let work = join_auto(&primary, WORK, Egress::Work).await;
    (primary, work)
}

/// An iPhone on Act that `mac` accepts (its person said so, at that Mac).
async fn act_phone(primary: &Rig, name: &str, macs: &mut [&mut AutoSat]) -> (Phone, DeviceKey) {
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut phone = Phone::new(primary, name).await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut phone, &key).await;
    for mac in macs {
        mac.app.accept_and_check(&phone.id, &key, true).await;
    }
    (phone, key)
}

fn answered_off(by: &str) -> Outcome {
    answered(by, "off")
}

// ── case 1: on at the Mac, and it posts ───────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_1_a_work_mac_is_turned_on_at_that_mac_with_the_apps_nonce_and_posts_her_review() {
    let (_primary, mut work) = work_world().await;

    // Not without the nonce, nor with another: it stays off and posts nothing.
    for nonce in [None, Some("not-the-nonce".to_string())] {
        let (state, error) = work.set(true, false, nonce).await;
        assert_eq!(error, Some(AutoSetError::NotOperatorApp));
        assert_eq!(state, None, "a refused arm is told nothing else");
        assert_eq!(work.status(), AutoStatus::Off);
    }
    // A decision from before is left for a person, now and after the arming.
    let before = work.propose(work.c.decision(0));
    // The rig's clock is a minute behind the one decisions are stamped by: turn
    // it on after `before`, whether or not the runner has looked at that yet.
    let proposed = work.engine.store().get(&before).unwrap().created_at;
    work.clock.set(proposed.timestamp_millis() + 1);
    tokio::time::sleep(Duration::from_millis(5)).await;
    work.arm_at_mac().await;
    assert_eq!(
        ended_by(&work.auto.state()),
        None,
        "nothing ended it: it is on"
    );

    work.post(1).await;
    let posts = work.gh.posts();
    assert_eq!(posts.len(), 1, "one review: {posts:#?}");
    let c = &work.c;
    let post = &posts[0];
    assert_eq!(post["pr"], c.number + 1);
    assert_eq!(post["event"], "APPROVE");
    assert_eq!(post["commit_id"], c.head.as_str());
    assert_eq!(post["body"], format!("Looks good. {}", c.body));
    assert_eq!(post["comments"][0]["body"], format!("A nit: {}", c.comment));
    // And it is on record at this Mac.
    let posted = work.audited(AuditEvent::Posted);
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].repo.as_deref(), Some(c.repo.as_str()));
    assert_eq!(posted[0].number, Some(c.number + 1));
    assert_eq!(posted[0].review_id, Some(c.review_id));
    assert!(
        work.engine.store().get(&before).unwrap().answered.is_none(),
        "never retroactive"
    );
    work.gh.assert_only_reviews();
}

// ── case 2: what leaves ───────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_2_a_work_macs_uplink_carries_only_the_nameless_card_and_no_canary() {
    let (primary, mut work) = work_world().await;
    let device = canary("device");
    let mut phone = device_of(&primary, &device, DeviceKind::Iphone).await;

    // One life of the permission, a card at each turn: on, posted, one PR left
    // alone (the operator's own), refused by GitHub, turned off from a phone,
    // due to be kept on, kept on, and lapsed.
    work.tap.card_says("off").await;
    work.arm_at_mac().await;
    work.tap.card_says("on").await;
    work.post(1).await;
    work.propose(work.c.decision(OWN_PR));
    Rig::wait_until("the operator's own PR to be left alone", || {
        !work.audited(AuditEvent::Skipped).is_empty()
    })
    .await;
    work.gh.refuse_next_post(403);
    work.propose(work.c.decision(3));
    work.tap.card_says("tripped").await;
    work.arm_at_mac().await;
    work.tap.card_says("on").await;
    let (off, msg) = off_msg(WORK);
    phone.conn.send(&msg).await;
    assert_eq!(last_word(&mut phone, &off).await, answered_off(&device));
    work.tap.card_says("off").await;
    work.arm_at_mac().await;
    work.post(4).await;
    work.clock.advance(7 * DAY);
    work.propose(work.c.decision(5));
    work.tap.card_says("reconfirm_due").await;
    let nonce = Some(work.app.nonce.clone());
    assert_eq!(work.set(true, true, nonce).await.1, None);
    work.tap.card_says("on").await;
    work.clock.advance(11 * DAY);
    work.propose(work.c.decision(6));
    work.tap.card_says("lapsed").await;

    let cards = work.tap.cards();
    let states: BTreeSet<&str> = cards
        .iter()
        .map(|c| c["msg"]["auto"]["state"].as_str().unwrap())
        // The first card can be from before GitHub said whose token it is.
        .filter(|s| *s != "unavailable")
        .collect();
    assert_eq!(
        states,
        BTreeSet::from(["lapsed", "off", "on", "reconfirm_due", "tripped"]),
        "a card for each state"
    );
    assert!(
        cards
            .iter()
            .any(|c| c["msg"]["auto"]["last_post_min"].is_i64()
                && c["msg"]["auto"]["posts_since_armed"] == 1),
        "a card with a post in it"
    );
    for card in &cards {
        assert_eq!(card["uplink"], "publish");
        let frame = card["msg"].as_object().unwrap();
        let keys: BTreeSet<&str> = frame.keys().map(String::as_str).collect();
        assert_eq!(keys, BTreeSet::from(["auto", "host", "type"]), "{card}");
        assert_eq!(frame["host"], WORK);
        assert_eq!(
            out_of_work_shape(&frame["auto"]),
            Vec::<String>::new(),
            "{card}"
        );
    }
    // No frame of any kind that left this Mac quotes a canary.
    let sent = work.tap.sent();
    for f in &sent {
        assert_eq!(
            work.c.found_in(f),
            Vec::<&str>::new(),
            "it left a work Mac: {f}"
        );
    }
    // The device's name goes nowhere but back to the primary that sent it, in
    // the answer to that phone's own off (`by`, which the primary redacts
    // again). It is in no published frame.
    let named: Vec<Value> = sent
        .iter()
        .filter(|f| f.contains(&device))
        .map(|f| serde_json::from_str(f).unwrap())
        .collect();
    for f in &named {
        assert_eq!(f["uplink"], "act_reply", "{f}");
        assert_eq!(f["msg"]["type"], "device_act_result", "{f}");
        assert_eq!(f["msg"]["action_id"], off.as_str(), "{f}");
        assert_eq!(f["msg"]["by"], device.as_str(), "{f}");
        assert_eq!(f["msg"]["choice"], "off", "{f}");
    }
}

// ── case 3: the primary relays the card, and only the card ────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_3_view_and_act_iphones_and_ipads_are_shown_the_work_macs_card_now_and_on_connect() {
    let (primary, mut work) = work_world().await;
    let mut view = Phone::new(&primary, "View iPhone").await;
    let mut ipad = device_of(&primary, "View iPad", DeviceKind::Ipad).await;
    let (mut act, _) = act_phone(&primary, PHONE, &mut [&mut work]).await;

    work.arm_at_mac().await;
    for phone in [&mut view, &mut ipad, &mut act] {
        let card = card_in(&mut phone.conn, WORK, AutoStatus::On).await;
        assert_eq!(
            card.armed_by,
            Some(By {
                kind: ByKind::Mac,
                name: "".into()
            })
        );
        assert_eq!(card.device_arm, DeviceArm::AtMacOnly);
        assert_eq!(card.posts_since_armed, 0);
    }
    work.post(1).await;
    for phone in [&mut view, &mut ipad, &mut act] {
        let card = card_where(&mut phone.conn, WORK, "the card with the post", |c| {
            c.posts_since_armed == 1
        })
        .await;
        assert!(card.last_post_min.is_some_and(|t| t % 60_000 == 0));
    }
    // One that connects now is told what holds now, without a change.
    for phone in [&view, &ipad, &act] {
        let mut again = phone.second_connection(&primary).await;
        again.conn.sync().await;
        let cards: Vec<AutoCard> = again
            .conn
            .take_all()
            .iter()
            .filter_map(|m| card_of(m, WORK).cloned())
            .collect();
        assert_eq!(cards.len(), 1, "{}: {cards:#?}", phone.name);
        assert_eq!(cards[0].state, AutoStatus::On);
        assert_eq!(cards[0].posts_since_armed, 1);
    }
}

/// A whole work card, every field set, written by hand.
fn good_work_card() -> Value {
    json!({
        "type": CARD,
        "host": RAW,
        "auto": {
            "state": "tripped",
            "why_unavailable": "no_login",
            "trip": "github_refused",
            "lapse": "rules_changed",
            "since_min": 1_795_000_020_000i64,
            "confirmed_min": 1_795_000_080_000i64,
            "reconfirm_due_min": 1_795_604_820_000i64,
            "lapses_min": 1_795_864_020_000i64,
            "ended_min": 1_795_000_140_000i64,
            "last_post_min": 1_795_000_200_000i64,
            "armed_by": {"kind": "mac", "name": ""},
            "ended_by": {"kind": "device", "name": ""},
            "posts_since_armed": 3,
            "rules_version": 1,
            "scope_digest": nostromo::perri_auto::scope_digest(1),
            "device_arm": "at_mac_only",
        }
    })
}

async fn publish_raw(sat: &mut RawSat, msg: &Value) {
    let frame = json!({"uplink": "publish", "msg": msg});
    sat.ws
        .send(Message::Text(frame.to_string()))
        .await
        .expect("send an uplink frame");
}

/// Frames the primary dropped and counted, whichever counter took them (one it
/// cannot decode is `junk`, one in the wrong shape a dropped `publish`).
fn dropped(primary: &Rig) -> u64 {
    let d = &primary.hub.router().drops;
    d.junk.load(Ordering::Relaxed) + d.publish.load(Ordering::Relaxed)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_3_a_work_card_in_any_other_shape_is_dropped_counted_and_shown_to_nobody() {
    let primary = Rig::new().await;
    let mut phone = Phone::new(&primary, "View iPhone").await;
    let mut raw = raw_sat(&primary, RAW, Egress::Work).await;

    let good = good_work_card();
    assert_eq!(out_of_work_shape(&good["auto"]), Vec::<String>::new());
    publish_raw(&mut raw, &good).await;
    let shown = card_in(&mut phone.conn, RAW, AutoStatus::Tripped).await;
    assert_eq!(serde_json::to_value(&shown).unwrap(), good["auto"]);

    let secret = canary("smuggled");
    let bad: Vec<(&str, &str, Value)> = vec![
        ("a name in armed_by", "/auto/armed_by/name", json!(secret)),
        ("a name in ended_by", "/auto/ended_by/name", json!(secret)),
        ("a word for state", "/auto/state", json!(secret)),
        (
            "a word for why_unavailable",
            "/auto/why_unavailable",
            json!(secret),
        ),
        ("a word for trip", "/auto/trip", json!(secret)),
        ("a word for lapse", "/auto/lapse", json!(secret)),
        (
            "a word for armed_by.kind",
            "/auto/armed_by/kind",
            json!(secret),
        ),
        (
            "a word for ended_by.kind",
            "/auto/ended_by/kind",
            json!(secret),
        ),
        ("a word for device_arm", "/auto/device_arm", json!(secret)),
        ("device_arm offered", "/auto/device_arm", json!("allowed")),
        (
            "since off its minute",
            "/auto/since_min",
            json!(1_795_000_020_001i64),
        ),
        (
            "confirmed off its minute",
            "/auto/confirmed_min",
            json!(1_795_000_080_001i64),
        ),
        (
            "due off its minute",
            "/auto/reconfirm_due_min",
            json!(1_795_604_820_001i64),
        ),
        (
            "lapses off its minute",
            "/auto/lapses_min",
            json!(1_795_864_020_001i64),
        ),
        (
            "ended off its minute",
            "/auto/ended_min",
            json!(1_795_000_140_001i64),
        ),
        (
            "last post off its minute",
            "/auto/last_post_min",
            json!(1_795_000_200_001i64),
        ),
        ("a time before 1970", "/auto/ended_min", json!(-60_000)),
        (
            "a count past the cap",
            "/auto/posts_since_armed",
            json!(10_001),
        ),
        ("a text for a digest", "/auto/scope_digest", json!(secret)),
        (
            "a digest one character long of 43",
            "/auto/scope_digest",
            json!(format!("{}=", "A".repeat(42))),
        ),
        ("a repository", "/auto/repo", json!("owner/repo")),
        ("a PR number", "/auto/number", json!(12)),
        ("an account", "/auto/account", json!(secret)),
        ("a note", "/auto/note", json!(secret)),
        (
            "a field beside a name",
            "/auto/armed_by/device_id",
            json!(secret),
        ),
    ];
    for (what, at, value) in &bad {
        let mut msg = good.clone();
        let (parent, key) = at.rsplit_once('/').unwrap();
        msg.pointer_mut(parent).unwrap()[key] = value.clone();
        // It would be a change if it were taken.
        msg["auto"]["posts_since_armed"] = match msg["auto"]["posts_since_armed"].as_u64() {
            Some(3) => json!(4),
            _ => msg["auto"]["posts_since_armed"].clone(),
        };
        let before = dropped(&primary);
        publish_raw(&mut raw, &msg).await;
        raw.settle().await;
        assert_eq!(dropped(&primary), before + 1, "{what} was not counted");
        phone.conn.sync().await;
        let shown: Vec<_> = phone
            .conn
            .take_all()
            .into_iter()
            .filter(|m| card_of(m, RAW).is_some())
            .collect();
        assert!(shown.is_empty(), "{what} was relayed: {shown:?}");
        let kept: Vec<Value> = primary
            .server
            .retained_frames()
            .iter()
            .map(|m| serde_json::to_value(m).unwrap())
            .filter(is_card)
            .collect();
        assert_eq!(kept, vec![good.clone()], "{what} replaced the kept card");
    }
    assert!(!phone.conn.raw.iter().any(|f| f.contains(&secret)));

    // A field beside `auto` is not in the frame the primary knows: whatever it
    // makes of the frame, that text goes no further.
    let mut msg = good.clone();
    msg["note"] = json!(secret);
    publish_raw(&mut raw, &msg).await;
    // A card for another Mac's name is not that Mac's card.
    let mut msg = good.clone();
    msg["host"] = json!(PERSONAL);
    publish_raw(&mut raw, &msg).await;
    raw.settle().await;
    phone.conn.sync().await;
    assert!(!phone.conn.raw.iter().any(|f| f.contains(&secret)));
    assert!(phone
        .conn
        .take_all()
        .iter()
        .all(|m| card_of(m, PERSONAL).is_none()));

    // The link is as it was: the next good card is relayed.
    let mut next = good.clone();
    next["auto"]["posts_since_armed"] = json!(10_000);
    publish_raw(&mut raw, &next).await;
    card_where(&mut phone.conn, RAW, "the next good card", |c| {
        c.posts_since_armed == 10_000
    })
    .await;
}

// ── case 4: off from a View phone ─────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_4_a_view_tier_iphone_turns_a_work_mac_off_and_nothing_is_posted_after() {
    let (primary, mut work) = work_world().await;
    let device = canary("device");
    let mut phone = device_of(&primary, &device, DeviceKind::Iphone).await;
    let mut other = Phone::new(&primary, "Another iPhone").await;
    work.arm_at_mac().await;
    card_in(&mut phone.conn, WORK, AutoStatus::On).await;

    // The phone claims to be another in the frame: its own word is not used.
    let (id, _) = off_msg(WORK);
    phone
        .conn
        .send_verbatim(&ClientMsg::DevicePerriAutoOff {
            host: WORK.into(),
            action_id: id.clone(),
            device_name: Some("Somebody else's phone".into()),
        })
        .await;
    assert_eq!(last_word(&mut phone, &id).await, answered_off(&device));

    // At the Mac: off, by that phone, by name.
    let state = work.auto.state();
    assert_eq!(state.state, AutoStatus::Off);
    assert_eq!(ended_by(&state), Some((ByKind::Device, device.clone())));
    // On the card: off, by a device, with no name.
    let card = card_where(&mut phone.conn, WORK, "the card that ended", |c| {
        c.state == AutoStatus::Off && c.ended_by.is_some()
    })
    .await;
    assert_eq!(
        card.ended_by,
        Some(By {
            kind: ByKind::Device,
            name: "".into()
        })
    );
    // On record, once each.
    let offs = work.audited(AuditEvent::TurnedOff);
    assert_eq!(offs.len(), 1, "{offs:#?}");
    assert_eq!(offs[0].by, Some(By::device(&device)));
    let lines: Vec<ActivityEntry> = work
        .activity()
        .into_iter()
        .filter(|e| e.kind == ActivityKind::AutoModeOff)
        .collect();
    assert_eq!(lines.len(), 1, "{lines:#?}");
    assert_eq!(lines[0].device_id, phone.id);
    assert_eq!(lines[0].device_name, device);
    assert_eq!(lines[0].action_id, id);
    assert_eq!(lines[0].result, Some(ActState::Answered));

    // An eligible decision now waits for a person.
    let waits = work.propose(work.c.decision(1));
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(work.gh.posts(), Vec::<Value>::new());
    assert!(work.engine.store().get(&waits).unwrap().answered.is_none());

    // The result went to the phone that asked, and to no other.
    other.conn.sync().await;
    assert!(!other
        .conn
        .take_all()
        .iter()
        .any(|m| matches!(m, ServerMsg::DeviceActResult { .. })));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_4_the_same_off_sent_again_is_told_the_same_and_turns_off_nothing_given_since() {
    let (primary, mut work) = work_world().await;
    let mut phone = Phone::new(&primary, PHONE).await;
    work.arm_at_mac().await;
    let (id, msg) = off_msg(WORK);
    phone.conn.send(&msg).await;
    assert_eq!(last_word(&mut phone, &id).await, answered_off(PHONE));

    phone.conn.send(&msg).await;
    assert_eq!(last_word(&mut phone, &id).await, answered_off(PHONE));
    assert_eq!(work.audited(AuditEvent::TurnedOff).len(), 1);

    // Turned on again at the Mac: a late copy of the old off leaves it on.
    work.arm_at_mac().await;
    phone.conn.send(&msg).await;
    assert_eq!(last_word(&mut phone, &id).await, answered_off(PHONE));
    assert_eq!(work.status(), AutoStatus::On);
    assert_eq!(work.audited(AuditEvent::TurnedOff).len(), 1);

    // A new one does turn it off; one more when it is off already is answered
    // the same and records nothing.
    for _ in 0..2 {
        let (id, msg) = off_msg(WORK);
        phone.conn.send(&msg).await;
        assert_eq!(last_word(&mut phone, &id).await, answered_off(PHONE));
        assert_eq!(work.status(), AutoStatus::Off);
        assert_eq!(work.audited(AuditEvent::TurnedOff).len(), 2);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_4_an_off_names_one_mac_and_leaves_the_other_on() {
    let (primary, mut work) = work_world().await;
    let mut personal = join_auto(&primary, PERSONAL, Egress::Personal).await;
    let mut ipad = device_of(&primary, "View iPad", DeviceKind::Ipad).await;
    work.arm_at_mac().await;
    personal.arm_at_mac().await;

    let (id, msg) = off_msg(WORK);
    ipad.conn.send(&msg).await;
    assert_eq!(last_word(&mut ipad, &id).await, answered_off("View iPad"));
    assert_eq!(work.status(), AutoStatus::Off);
    assert_eq!(personal.status(), AutoStatus::On);

    let (id, msg) = off_msg(PERSONAL);
    ipad.conn.send(&msg).await;
    assert_eq!(last_word(&mut ipad, &id).await, answered_off("View iPad"));
    assert_eq!(personal.status(), AutoStatus::Off);
    // The personal Mac's card may name the device; the work Mac's never did.
    let card = card_where(&mut ipad.conn, PERSONAL, "the card that ended", |c| {
        c.state == AutoStatus::Off && c.ended_by.is_some()
    })
    .await;
    assert_eq!(card.ended_by, Some(By::device("View iPad")));
}

// ── case 5: no device turns it on ─────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_5_an_accepted_act_phone_cannot_turn_a_work_mac_on_or_keep_it_on() {
    let (primary, mut work) = work_world().await;
    let mut personal = join_auto(&primary, PERSONAL, Egress::Personal).await;
    let (mut phone, key) = act_phone(&primary, PHONE, &mut [&mut work, &mut personal]).await;
    // Turned on once at each Mac, so only the work rule stands in the way.
    for mac in [&mut work, &mut personal] {
        mac.arm_at_mac().await;
        mac.off_at_mac().await;
    }
    phone
        .state("both Macs accepting", |s| {
            s.hosts.iter().any(|h| h == PERSONAL)
        })
        .await;

    // The same message, signed the same way, is good for the personal Mac.
    let (id, msg) = auto_msg(&key, &phone.id, PERSONAL, AutoOp::Arm);
    phone.conn.send(&msg).await;
    assert_eq!(last_word(&mut phone, &id).await, answered(PHONE, "on"));
    assert_eq!(personal.status(), AutoStatus::On);

    let executor = work.sat.server.act_executor().expect("an executor");
    let mut injected = 0;
    for on in [false, true] {
        if on {
            work.arm_at_mac().await;
        }
        let before = work.auto.state();
        let audit = work.audit();
        for op in [AutoOp::Arm, AutoOp::Reconfirm] {
            // Through the primary: refused there, and never forwarded.
            let (id, msg) = auto_msg(&key, &phone.id, WORK, op);
            phone.conn.send(&msg).await;
            assert_eq!(
                last_word(&mut phone, &id).await,
                refused(ActRefusal::EgressMetadata),
                "{op:?}, on: {on}"
            );
            // Injected at the work Mac, past the primary: dropped and counted.
            let (_, msg) = auto_msg(&key, &phone.id, WORK, op);
            assert_eq!(executor.work_drops(), injected);
            executor.run(&phone.id, &msg);
            injected += 1;
            assert_eq!(executor.work_drops(), injected, "{op:?}, on: {on}");
            assert_eq!(work.auto.state(), before, "{op:?}, on: {on}");
        }
        assert_eq!(work.audit(), audit, "on: {on}");
    }
    let acts: Vec<String> = work
        .tap
        .received()
        .into_iter()
        .filter(|f| f.contains("\"uplink\":\"act\""))
        .collect();
    assert!(acts.is_empty(), "forwarded to a work Mac: {acts:?}");
    // The very same door is open to an off.
    let (_, off) = off_msg(WORK);
    executor.run(&phone.id, &off);
    assert_eq!(work.status(), AutoStatus::Off);
    assert_eq!(executor.work_drops(), injected);

    // "Perri from devices" is on at this Mac, and still.
    assert!(*work.sat.server.device_perri().subscribe().borrow());
    assert_eq!(work.auto.state().device_arm, DeviceArm::AtMacOnly);
    for card in work.tap.cards() {
        assert_eq!(card["msg"]["auto"]["device_arm"], "at_mac_only", "{card}");
    }
    let card = card_in(&mut phone.conn, PERSONAL, AutoStatus::On).await;
    assert_eq!(card.device_arm, DeviceArm::Allowed);
}

// ── case 7: the kinds with no off, and the link down ──────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_7_a_watch_and_an_apple_tv_turn_nothing_off() {
    let (primary, mut work) = work_world().await;
    work.arm_at_mac().await;
    let off = serde_json::to_string(&off_msg(WORK).1).unwrap();

    let wrist = watch::mint_watch(&primary, "Apple Watch");
    let answer = watch::exchange(
        primary.ws_port,
        &watch::post("/v1/watch/act", Some(&wrist.token), &off),
    )
    .await;
    assert_eq!(answer.status, 400, "{}", answer.text());
    assert_eq!(answer.error(), "not_allowed");
    let tv = primary
        .registry
        .redeem("Living Room TV", DeviceKind::AppleTv, None, None)
        .expect("an Apple TV record");
    for path in ["/v1/watch/act", "/v1/tv/act", "/v1/tv/wall"] {
        let answer =
            watch::exchange(primary.ws_port, &watch::post(path, Some(&tv.token), &off)).await;
        assert!(
            !answer.text().contains("answered"),
            "{path}: {}",
            answer.text()
        );
    }
    assert!(!nostromo::ipc::peer::kind_allows(
        DeviceKind::AppleTv,
        &off_msg(WORK).1
    ));
    // A socket of theirs, should one ever open, is not heard either.
    for token in [&wrist.token, &tv.token] {
        send_on_a_socket(primary.ws_port, token, &off).await;
    }
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(work.status(), AutoStatus::On);
    assert!(work.audited(AuditEvent::TurnedOff).is_empty());
    for kind in [
        DeviceKind::AppleTv,
        DeviceKind::Watch,
        DeviceKind::Satellite,
        DeviceKind::Unknown,
    ] {
        let rules = kind.rules();
        assert!(!rules.may_stop_standing_permission, "{kind:?}");
        assert!(!rules.may_arm_standing_permission, "{kind:?}");
    }
}

/// Offer `text` on a WebSocket opened with `token`, if one opens.
async fn send_on_a_socket(port: u16, token: &str, text: &str) {
    let mut req = format!("ws://127.0.0.1:{port}/")
        .into_client_request()
        .unwrap();
    req.headers_mut().insert(
        "Authorization",
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    let Ok((mut ws, _)) = tokio_tungstenite::connect_async(req).await else {
        return;
    };
    for t in [
        serde_json::to_string(&Conn::hello(&[], false)).unwrap(),
        serde_json::to_string(&Conn::subscribe(vec![])).unwrap(),
        text.to_string(),
    ] {
        let _ = ws.send(Message::Text(t)).await;
    }
    while let Ok(Some(Ok(_))) = tokio::time::timeout(Duration::from_millis(500), ws.next()).await {}
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn case_7_with_the_uplink_down_a_phone_is_told_so_and_the_macs_own_cli_still_turns_it_off() {
    let (primary, mut work) = work_world().await;
    let mut phone = Phone::new(&primary, PHONE).await;
    work.arm_at_mac().await;
    card_in(&mut phone.conn, WORK, AutoStatus::On).await;
    work.tap.cut();
    Rig::wait_until("the uplink to end", || {
        !primary.hub.router().is_connected(WORK)
    })
    .await;

    let (id, msg) = off_msg(WORK);
    phone.conn.send(&msg).await;
    assert_eq!(
        last_word(&mut phone, &id).await,
        refused(ActRefusal::HostUnreachable)
    );
    assert_eq!(work.status(), AutoStatus::On, "it never got there");
    // A Mac nobody has heard of is as unreachable.
    let (id, msg) = off_msg("mac-x");
    phone.conn.send(&msg).await;
    assert_eq!(
        last_word(&mut phone, &id).await,
        refused(ActRefusal::HostUnreachable)
    );

    let cli = DaemonClient::connect(&work.sat.socket).await.unwrap();
    let mut out = Vec::new();
    let code = nostromo::perri_auto::cli::off(&cli, &mut out)
        .await
        .unwrap();
    assert_eq!(code, 0, "{}", String::from_utf8_lossy(&out));
    let state = work.auto.state();
    assert_eq!(state.state, AutoStatus::Off);
    assert_eq!(ended_by(&state), Some((ByKind::Local, work.c.mac.clone())));
    work.propose(work.c.decision(1));
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(work.gh.posts(), Vec::<Value>::new());

    // The refused off is not kept and played later: back up, turned on again,
    // it stays on, and the phone is told so.
    work.arm_at_mac().await;
    work.tap.mend();
    let card = card_where(
        &mut phone.conn,
        WORK,
        "the card after the link is back",
        |c| c.state == AutoStatus::On && c.ended_by.is_none(),
    )
    .await;
    assert_eq!(card.device_arm, DeviceArm::AtMacOnly);
    tokio::time::sleep(A_WHILE).await;
    assert_eq!(work.status(), AutoStatus::On);
}

// ── who is sent a card ────────────────────────────────────────────────────────

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_card_goes_to_paired_iphones_and_ipads_and_to_no_other_network_peer() {
    let (primary, mut work) = work_world().await;
    let mut personal = join_auto(&primary, PERSONAL, Egress::Personal).await;
    work.arm_at_mac().await;
    personal.arm_at_mac().await;
    let mut waiting = Phone::new(&primary, "The first iPhone").await;
    card_in(&mut waiting.conn, WORK, AutoStatus::On).await;
    card_in(&mut waiting.conn, PERSONAL, AutoStatus::On).await;

    // Everyone connects while the primary holds both cards (a replay), then
    // both change (a broadcast).
    let mint = |name: &str, kind| {
        primary
            .registry
            .redeem(name, kind, None, None)
            .map(|r| r.token)
            .ok()
    };
    let port = primary.ws_port;
    let serve = |token: Option<String>| {
        tokio::spawn(async move {
            match token {
                Some(t) => all_frames_served(port, t, Duration::from_secs(4)).await,
                None => Vec::new(),
            }
        })
    };
    let iphone = serve(mint("An iPhone", DeviceKind::Iphone));
    let ipad = serve(mint("An iPad", DeviceKind::Ipad));
    let tv_token = mint("Living Room TV", DeviceKind::AppleTv);
    assert!(tv_token.is_some());
    let tv = serve(tv_token.clone());
    let wrist = watch::mint_watch(&primary, "Apple Watch");
    let watch_socket = serve(Some(wrist.token.clone()));
    let unknown = serve(mint("Something new", DeviceKind::Unknown));
    let mut raw = raw_sat(&primary, RAW, Egress::Personal).await;
    let mut tcp = primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let wrist_before = watch::snapshot_frames(port, &wrist.token).await;

    work.off_at_mac().await;
    personal.off_at_mac().await;
    card_in(&mut waiting.conn, WORK, AutoStatus::Off).await;
    card_in(&mut waiting.conn, PERSONAL, AutoStatus::Off).await;
    let wrist_after = watch::snapshot_frames(port, &wrist.token).await;
    let wall = watch::exchange(port, &watch::post("/v1/tv/wall", tv_token.as_deref(), "{}")).await;
    raw.settle().await;
    tcp.sync().await;

    for (who, served) in [("an iPhone", iphone), ("an iPad", ipad)] {
        let cards: Vec<(String, String)> = served
            .await
            .unwrap()
            .iter()
            .filter(|f| is_card(f))
            .map(|f| {
                let s = |v: &Value| v.as_str().unwrap().to_string();
                (s(&f["host"]), s(&f["auto"]["state"]))
            })
            .collect();
        for host in [WORK, PERSONAL] {
            for state in ["on", "off"] {
                assert!(
                    cards.contains(&(host.into(), state.into())),
                    "{who} was not shown {host} {state}: {cards:?}"
                );
            }
        }
    }
    for (who, served) in [
        ("an Apple TV", tv),
        ("a watch's socket", watch_socket),
        ("an unknown kind", unknown),
    ] {
        let frames = served.await.unwrap();
        assert!(!frames.iter().any(is_card), "{who}: {frames:#?}");
    }
    for (who, frames) in [("before", wrist_before), ("after", wrist_after)] {
        assert!(!frames.iter().any(is_card), "a watch, {who}: {frames:#?}");
    }
    let digest = work.auto.state().scope_digest;
    assert!(!wall.text().contains(CARD) && !wall.text().contains(&digest));
    assert_eq!(wall.status, 200, "{}", wall.text());
    // The frame's type, not the feature word of the same stem in a Welcome.
    let quoted = format!("\"{CARD}\"");
    let to_a_mac: Vec<&Value> = raw
        .seen
        .iter()
        .filter(|f| f.to_string().contains(&quoted))
        .collect();
    assert!(to_a_mac.is_empty(), "another Mac was sent {to_a_mac:#?}");
    for mac in [&work, &personal] {
        assert!(
            !mac.tap.received().iter().any(|f| f.contains(&quoted)),
            "{} was sent a card",
            mac.name
        );
    }
    assert!(!tcp.raw.iter().any(|f| f.contains(&quoted)), "a TCP peer");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_card_goes_with_the_link_and_comes_back_with_it() {
    let (primary, mut work) = work_world().await;
    let mut phone = Phone::new(&primary, PHONE).await;
    work.arm_at_mac().await;
    card_in(&mut phone.conn, WORK, AutoStatus::On).await;
    let kept = |primary: &Rig| {
        primary
            .server
            .retained_frames()
            .iter()
            .filter(|m| card_of(m, WORK).is_some())
            .count()
    };
    Rig::wait_until("the primary to keep the card", || kept(&primary) == 1).await;

    work.tap.cut();
    Rig::wait_until("the primary to forget the card", || kept(&primary) == 0).await;
    let mut late = phone.second_connection(&primary).await;
    late.conn.sync().await;
    assert!(
        !late.conn.inbox.iter().any(|m| card_of(m, WORK).is_some()),
        "a phone was replayed the card of a Mac that is away"
    );

    // Nothing changes at the Mac meanwhile: it says so again all the same.
    let sent = work.tap.cards().len();
    phone.conn.sync().await;
    phone.conn.take_all();
    work.tap.mend();
    for conn in [&mut phone.conn, &mut late.conn] {
        card_in(conn, WORK, AutoStatus::On).await;
    }
    assert!(work.tap.cards().len() > sent);
    // Written and kept by two receivers of the same frame, in either order.
    Rig::wait_until("the primary to keep the card", || kept(&primary) == 1).await;
}

/// What an older primary makes of a newer satellite: frames it does not know
/// are dropped one by one, and the link and everything else on it live on. (The
/// new frames of this build stand to an older one as these do to this one.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_frame_the_primary_does_not_know_is_dropped_and_does_not_end_the_link() {
    let primary = Rig::new().await;
    let mut phone = Phone::new(&primary, PHONE).await;
    for (host, egress) in [("mac-1", Egress::Work), ("mac-2", Egress::Personal)] {
        let mut raw = raw_sat(&primary, host, egress).await;
        let mut card = good_work_card();
        card["host"] = json!(host);
        let mut newer = card.clone();
        newer["type"] = json!("perri_auto_status_2");
        let before = dropped(&primary);
        for frame in [
            json!({"uplink": "publish", "msg": newer}),
            json!({"uplink": "act_reply", "msg": {"type": "perri_auto_answer", "host": host}}),
            json!({"uplink": "perri_auto", "msg": card}),
        ] {
            raw.ws.send(Message::Text(frame.to_string())).await.unwrap();
        }
        raw.settle().await;
        assert_eq!(dropped(&primary), before + 3, "{host}");
        assert!(primary.hub.router().is_connected(host));
        publish_raw(&mut raw, &card).await;
        card_in(&mut phone.conn, host, AutoStatus::Tripped).await;
        assert!(!phone
            .conn
            .raw
            .iter()
            .any(|f| f.contains("perri_auto_status_2")));
    }
}
