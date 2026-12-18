//! The decision gate a personal satellite judges device answers by, and the
//! `devices_may_answer` it stamps on its uplink copy of `decision_request`
//! (`docs/device-decisions.md`).
//!
//! The gate is `decision_gate` (steps 1 to 4, with the device), the facts are
//! `focus_decisions_gate` (the same without the device): one function split, not
//! two. Every case starts open and closes **one** step.

use super::*;

use std::sync::atomic::{AtomicU64, Ordering as Seq};

use crate::ipc::act::acceptances::AcceptanceStore;
use crate::ipc::act::proof::testing::TestKey;
use crate::ipc::act::proof::{key_id, PublicKey};
use crate::ipc::act::ActRosterEntry;
use crate::ipc::device_decisions::DeviceDecisionsSwitch;
use crate::ipc::devices::DeviceKind;
use crate::ipc::protocol::{DecisionStay, FocusMeta};

const TAG: &str = "cody-b";
const DEVICE: &str = "dev-1";
const HOST: &str = "studio";

fn focus(tag: &str, path: &str) -> FocusMeta {
    serde_json::from_value(serde_json::json!({
        "tag": tag, "display_name": "x", "agent_name": "cody",
        "is_built_in": false, "project_path": path,
    }))
    .unwrap()
}

struct Rig {
    relay: Arc<UplinkRelay>,
    tags: SensitiveTags,
    switch: Arc<DeviceDecisionsSwitch>,
    key: PublicKey,
    seq: AtomicU64,
    _dir: tempfile::TempDir,
}

impl Rig {
    fn open() -> (Self, Forwarder) {
        let dir = tempfile::tempdir().unwrap();
        let switch = Arc::new(DeviceDecisionsSwitch::default());
        switch.configure(true, None);
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        relay.use_decisions_switch(Arc::clone(&switch));
        relay.enable_acceptances(AcceptanceStore::load(dir.path().join("acc.json")).unwrap());
        let key = TestKey::new().public();
        let rig = Self {
            relay,
            tags: SensitiveTags::in_memory(),
            switch,
            key,
            seq: AtomicU64::new(1),
            _dir: dir,
        };
        rig.roster(true);
        rig.relay
            .accept_device(DEVICE, &key_id(&rig.key), true)
            .unwrap();
        let f = Self::forwarder(Egress::Personal, &["admin-portal"], &rig.tags);
        (rig, f)
    }

    fn forwarder(egress: Egress, phi: &[&str], tags: &SensitiveTags) -> Forwarder {
        let mut f = Forwarder::new(
            HOST.into(),
            egress,
            [7u8; 32],
            Forwarder::registry_for(egress, tags),
            phi.iter().map(|p| (*p).to_string()).collect(),
            None,
        );
        f.refresh_registry(&[focus(TAG, "/code/blog")]);
        f
    }

    /// The primary's latest roster: the device, or nobody.
    fn roster(&self, listed: bool) {
        let devices = if listed {
            vec![ActRosterEntry {
                device_id: DEVICE.into(),
                name: "Sample iPhone".into(),
                kind: DeviceKind::Iphone,
                public_key: self.key.to_b64(),
                key_id: key_id(&self.key),
            }]
        } else {
            vec![]
        };
        self.relay.from_primary(ServerMsg::DeviceActRoster {
            boot: "boot".into(),
            seq: self.seq.fetch_add(1, Seq::SeqCst),
            devices,
        });
    }
}

fn request(stays: Option<DecisionStay>, stale_may_answer: bool) -> ServerMsg {
    ServerMsg::DecisionRequest {
        tag: TAG.into(),
        request_id: "req-1".into(),
        prompt: "p".into(),
        detail: None,
        choices: vec![],
        context_pane_id: None,
        host: Some(HOST.into()),
        deadline: None,
        agent_class: None,
        operator_presence: None,
        repo: None,
        repo_owner: None,
        devices_may_answer: stale_may_answer,
        stays_on_host: stays,
        you_may_answer: stale_may_answer,
    }
}

fn facts_of(m: &ServerMsg) -> (bool, Option<DecisionStay>, bool) {
    match m {
        ServerMsg::DecisionRequest {
            devices_may_answer,
            stays_on_host,
            you_may_answer,
            ..
        } => (*devices_may_answer, *stays_on_host, *you_may_answer),
        other => panic!("not a decision request: {other:?}"),
    }
}

#[test]
fn the_gate_is_the_focus_gate_with_the_device_step_in_its_place() {
    use DecisionsGate::{FocusClosed, NotAccepted, Open, SwitchedOff};
    struct Case {
        name: &'static str,
        rig: Rig,
        forwarder: Forwarder,
        focus: DecisionsGate,
        device: DecisionsGate,
    }
    let mut cases = Vec::new();
    let mut add = |name, rig: Rig, forwarder, focus, device| {
        cases.push(Case {
            name,
            rig,
            forwarder,
            focus,
            device,
        });
    };

    let (rig, f) = Rig::open();
    add("all open", rig, f, Open, Open);

    // A work satellite is held to the same gate: nothing about the egress is a step.
    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &rig.tags);
    add("work, all open", rig, f, Open, Open);

    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &rig.tags);
    rig.switch.configure(false, None);
    add("work, switch off", rig, f, SwitchedOff, SwitchedOff);

    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &rig.tags);
    rig.roster(false);
    add("work, device not accepted", rig, f, Open, NotAccepted);

    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &rig.tags);
    rig.tags.mark_tag(TAG);
    add("work, sensitive focus", rig, f, FocusClosed, FocusClosed);

    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["blog"], &rig.tags);
    add(
        "work, protected repository",
        rig,
        f,
        FocusClosed,
        FocusClosed,
    );

    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &rig.tags);
    rig.tags.mark_network_driven(TAG);
    add(
        "work, network-driven focus",
        rig,
        f,
        FocusClosed,
        FocusClosed,
    );

    // The switch comes first for a work host too.
    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &rig.tags);
    rig.switch.configure(false, None);
    rig.tags.mark_tag(TAG);
    add("work, off and sensitive", rig, f, SwitchedOff, SwitchedOff);

    let (rig, f) = Rig::open();
    rig.switch.configure(false, None);
    add("switch off", rig, f, SwitchedOff, SwitchedOff);

    let (rig, f) = Rig::open();
    rig.roster(false);
    add("device not accepted", rig, f, Open, NotAccepted);

    let (rig, f) = Rig::open();
    rig.tags.mark_tag(TAG);
    add("sensitive focus", rig, f, FocusClosed, FocusClosed);

    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Personal, &["blog"], &rig.tags);
    add("protected repository", rig, f, FocusClosed, FocusClosed);

    // The switch comes first: off and a sensitive focus is `decisions_off`.
    let (rig, f) = Rig::open();
    rig.switch.configure(false, None);
    rig.tags.mark_tag(TAG);
    add("off and sensitive", rig, f, SwitchedOff, SwitchedOff);

    // The device comes before the focus.
    let (rig, f) = Rig::open();
    rig.roster(false);
    rig.tags.mark_tag(TAG);
    add(
        "not accepted and sensitive",
        rig,
        f,
        FocusClosed,
        NotAccepted,
    );

    for c in cases {
        assert_eq!(
            focus_decisions_gate(&c.rig.relay, &c.forwarder, TAG),
            c.focus,
            "{}: the focus gate",
            c.name
        );
        assert_eq!(
            decision_gate(&c.rig.relay, &c.forwarder, TAG, DEVICE),
            c.device,
            "{}: the device gate",
            c.name
        );
    }
}

#[test]
fn an_unknown_focus_is_closed() {
    let (rig, f) = Rig::open();
    assert_eq!(
        decision_gate(&rig.relay, &f, "cody-unknown", DEVICE),
        DecisionsGate::FocusClosed
    );
}

#[test]
fn the_stamp_says_devices_may_answer_only_for_an_open_gate_and_a_card_that_fits() {
    let (rig, f) = Rig::open();
    let (may, stays, you) = facts_of(&stamp_decision_request(
        &rig.relay,
        &f,
        request(None, false),
        None,
    ));
    assert!(may && stays.is_none() && !you);

    // A card that stays on the Mac is never answerable, and the reason is kept.
    let (may, stays, _) = facts_of(&stamp_decision_request(
        &rig.relay,
        &f,
        request(Some(DecisionStay::TooLong), false),
        None,
    ));
    assert!(!may);
    assert_eq!(stays, Some(DecisionStay::TooLong));

    // A stale or forged claim is cleared when the gate is closed, and
    // `you_may_answer` is never the host's to say.
    rig.switch.configure(false, None);
    let (may, _, you) = facts_of(&stamp_decision_request(
        &rig.relay,
        &f,
        request(None, true),
        None,
    ));
    assert!(!may && !you);
    rig.switch.configure(true, None);
    let (may, _, you) = facts_of(&stamp_decision_request(
        &rig.relay,
        &f,
        request(None, true),
        None,
    ));
    assert!(may && !you, "a claimed you_may_answer is not kept");

    rig.tags.mark_tag(TAG);
    assert!(
        !facts_of(&stamp_decision_request(
            &rig.relay,
            &f,
            request(None, false),
            None
        ))
        .0
    );
}

/// A decision as the daemon broadcasts it on a satellite: its real tag and its
/// text, with `n` choices.
fn raw_decision(n: usize, stays: Option<DecisionStay>) -> ServerMsg {
    let mut msg = request(stays, false);
    if let ServerMsg::DecisionRequest {
        choices,
        detail,
        deadline,
        agent_class,
        ..
    } = &mut msg
    {
        *choices = (0..n)
            .map(|i| crate::ipc::protocol::DecisionChoice {
                id: format!("opt{i}"),
                label: format!("Label {i}"),
                detail: None,
                is_default: false,
            })
            .collect();
        *detail = Some("It is irreversible.".into());
        *deadline = chrono::DateTime::from_timestamp_millis(4_102_444_800_000);
        *agent_class = Some(AgentClass::Perri);
    }
    msg
}

fn work_shared(rig: &Rig, phi: &[&str]) -> Shared {
    let f = Rig::forwarder(Egress::Work, phi, &rig.tags);
    Shared::new(f, Arc::downgrade(&rig.relay))
}

#[test]
fn a_work_satellite_stamps_the_two_facts_as_a_personal_one_does() {
    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &rig.tags);
    let (may, stays, you) = facts_of(&stamp_decision_request(
        &rig.relay,
        &f,
        request(None, true),
        None,
    ));
    assert!(may && stays.is_none() && !you, "an open gate: may answer");

    // The raw `stays_on_host` is the daemon's own stamp (the metadata shaping
    // blanks the shell's): it is read from there and keeps the decision home.
    let (may, stays, _) = facts_of(&stamp_decision_request(
        &rig.relay,
        &f,
        request(None, false),
        Some(DecisionStay::TooLong),
    ));
    assert!(!may);
    assert_eq!(stays, Some(DecisionStay::TooLong));

    // `you_may_answer` is never the host's to say.
    let (_, _, you) = facts_of(&stamp_decision_request(
        &rig.relay,
        &f,
        request(None, true),
        None,
    ));
    assert!(!you);

    rig.switch.configure(false, None);
    let (may, _, _) = facts_of(&stamp_decision_request(
        &rig.relay,
        &f,
        request(None, true),
        None,
    ));
    assert!(!may, "switch off");
    rig.switch.configure(true, None);
    rig.tags.mark_tag(TAG);
    let (may, _, _) = facts_of(&stamp_decision_request(
        &rig.relay,
        &f,
        request(None, false),
        None,
    ));
    assert!(!may, "sensitive focus");
}

#[test]
fn a_work_satellites_published_shell_says_devices_may_answer_for_an_open_gate() {
    // The whole path a shell takes: the daemon's broadcast, the metadata
    // shaping (which blanks the text, the tag becomes the pseudonymous one),
    // then the stamp.
    let (rig, _) = Rig::open();
    let mut sh = work_shared(&rig, &["admin-portal"]);
    let out = sh
        .on_broadcast(raw_decision(2, None))
        .expect("the shell is published");
    let (may, stays, you) = facts_of(&out);
    assert!(
        may && stays.is_none() && !you,
        "an open gate: the work host's shell says devices may answer ({out:?})"
    );
    let ServerMsg::DecisionRequest {
        tag,
        prompt,
        choices,
        ..
    } = &out
    else {
        unreachable!()
    };
    assert_eq!(tag, &pseudonymous_tag(&[7u8; 32], TAG));
    assert!(prompt.is_empty() && choices.iter().all(|c| c.label.is_empty()));
}

#[test]
fn a_work_satellites_shell_keeps_the_stays_on_host_reason_and_never_says_may_answer_with_it() {
    let (rig, _) = Rig::open();
    let mut sh = work_shared(&rig, &["admin-portal"]);
    let out = sh
        .on_broadcast(raw_decision(5, Some(DecisionStay::TooManyChoices)))
        .expect("the shell is published");
    assert_eq!(
        facts_of(&out),
        (false, Some(DecisionStay::TooManyChoices), false)
    );
}

#[test]
fn a_work_satellites_shell_says_no_when_the_switch_is_off_or_the_repo_protected() {
    let (rig, _) = Rig::open();
    rig.switch.configure(false, None);
    let mut sh = work_shared(&rig, &["admin-portal"]);
    let out = sh.on_broadcast(raw_decision(2, None)).expect("published");
    assert_eq!(facts_of(&out), (false, None, false), "switch off");

    let (rig, _) = Rig::open();
    let mut sh = work_shared(&rig, &["blog"]);
    let out = sh.on_broadcast(raw_decision(2, None)).expect("published");
    assert_eq!(facts_of(&out), (false, None, false), "protected repository");
}

// ── the card a work satellite sends for the primary to hold ────────────────

#[test]
fn a_work_satellite_builds_the_card_for_an_open_gate_with_the_pseudonymous_tag_and_the_real_text() {
    let (rig, _) = Rig::open();
    let sh = work_shared(&rig, &["admin-portal"]);
    let raw = raw_decision(3, None);
    let card = sh.decision_card(&raw).expect("an open gate sends a card");
    let ServerMsg::DeviceDecisionCard {
        tag,
        request_id,
        prompt,
        detail,
        choices,
        host,
        deadline,
        agent_class,
        stays_on_host,
    } = card
    else {
        panic!("not a card");
    };
    assert_eq!(tag, pseudonymous_tag(&[7u8; 32], TAG));
    assert_ne!(tag, TAG, "never the real tag");
    assert_eq!(request_id, "req-1");
    assert_eq!(prompt, "p");
    assert_eq!(detail.as_deref(), Some("It is irreversible."));
    assert_eq!(
        choices.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["opt0", "opt1", "opt2"],
        "the real choice ids, which the device signs"
    );
    assert_eq!(choices[1].label, "Label 1");
    assert_eq!(host.as_deref(), Some(HOST));
    assert_eq!(
        deadline,
        chrono::DateTime::from_timestamp_millis(4_102_444_800_000)
    );
    assert_eq!(agent_class, Some(AgentClass::Perri));
    assert_eq!(stays_on_host, None);
}

#[test]
fn a_work_satellite_sends_no_card_when_any_step_of_the_gate_is_closed() {
    type Close = fn(&Rig);
    let cases: Vec<(&str, Close, &[&str])> = vec![
        (
            "switch off",
            |r| r.switch.configure(false, None),
            &["admin-portal"],
        ),
        (
            "sensitive focus",
            |r| r.tags.mark_tag(TAG),
            &["admin-portal"],
        ),
        (
            "network-driven focus",
            |r| r.tags.mark_network_driven(TAG),
            &["admin-portal"],
        ),
        ("protected repository", |_| {}, &["blog"]),
    ];
    for (what, close, phi) in cases {
        let (rig, _) = Rig::open();
        close(&rig);
        let sh = work_shared(&rig, phi);
        assert!(
            sh.decision_card(&raw_decision(2, None)).is_none(),
            "{what}: a card was built"
        );
    }
}

#[test]
fn a_work_satellite_sends_no_card_for_content_that_stays_on_the_mac_or_a_frame_that_is_no_decision()
{
    let (rig, _) = Rig::open();
    let sh = work_shared(&rig, &["admin-portal"]);
    assert!(
        sh.decision_card(&raw_decision(5, None)).is_none(),
        "five choices"
    );
    let mut hidden = raw_decision(2, None);
    if let ServerMsg::DecisionRequest { prompt, .. } = &mut hidden {
        prompt.push('\u{200b}');
    }
    assert!(sh.decision_card(&hidden).is_none(), "a hidden character");
    let mut long = raw_decision(2, None);
    if let ServerMsg::DecisionRequest { prompt, .. } = &mut long {
        *prompt = "p".repeat(4_001);
    }
    assert!(sh.decision_card(&long).is_none(), "too long");
    // A request id the primary would not hold.
    let mut odd = raw_decision(2, None);
    if let ServerMsg::DecisionRequest { request_id, .. } = &mut odd {
        *request_id = "has spaces and text".into();
    }
    assert!(sh.decision_card(&odd).is_none(), "a request id with text");
    assert!(sh
        .decision_card(&ServerMsg::Error {
            message: "x".into()
        })
        .is_none());
}

#[test]
fn a_personal_satellite_sends_no_card_its_decisions_travel_whole() {
    let (rig, f) = Rig::open();
    let sh = Shared::new(f, Arc::downgrade(&rig.relay));
    assert!(sh.decision_card(&raw_decision(2, None)).is_none());
}

#[test]
fn a_work_satellite_with_no_live_relay_sends_no_card() {
    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &rig.tags);
    let orphan = Shared::new(f, std::sync::Weak::new());
    assert!(orphan.decision_card(&raw_decision(2, None)).is_none());
}

// ── mapping the signed tag back ──────────────────────────────────────────────

#[test]
fn a_work_satellite_maps_the_pseudonymous_tag_a_device_signed_back_to_the_live_tag() {
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &SensitiveTags::in_memory());
    let signed = pseudonymous_tag(&[7u8; 32], TAG);
    let live = ["cody-a", TAG, "cody-c"];
    assert_eq!(
        f.real_tag_of(&signed, live.iter().copied()).as_deref(),
        Some(TAG)
    );
    // No live tag hashes to it: the focus is closed.
    assert_eq!(
        f.real_tag_of(&signed, ["cody-a", "cody-c"].into_iter()),
        None
    );
    assert_eq!(f.real_tag_of(&signed, std::iter::empty()), None);
    // The real tag is not what a work host's device signs.
    assert_eq!(f.real_tag_of(TAG, live.iter().copied()), None);
    // Another host's pseudonym of the same tag is not this host's.
    let other_host = pseudonymous_tag(&[9u8; 32], TAG);
    assert_eq!(f.real_tag_of(&other_host, live.iter().copied()), None);
    assert_eq!(f.real_tag_of("", live.iter().copied()), None);
}

#[test]
fn a_personal_satellite_signs_and_maps_the_tag_as_it_is() {
    let (_rig, f) = Rig::open();
    assert_eq!(
        f.real_tag_of(TAG, std::iter::empty()).as_deref(),
        Some(TAG),
        "a personal host publishes its tags as they are"
    );
}

#[test]
fn another_frame_is_returned_as_it_is() {
    let (rig, f) = Rig::open();
    let other = ServerMsg::Error {
        message: "x".into(),
    };
    assert_eq!(
        serde_json::to_value(stamp_decision_request(&rig.relay, &f, other.clone(), None)).unwrap(),
        serde_json::to_value(other).unwrap()
    );
}

#[test]
fn the_shared_state_stamps_after_shaping_and_never_without_a_relay() {
    let (rig, f) = Rig::open();
    let mut sh = Shared::new(f, Arc::downgrade(&rig.relay));
    let out = sh.on_broadcast(request(None, false)).expect("published");
    assert!(facts_of(&out).0, "the personal uplink copy is stamped");
    // The shaping itself cleared every claim: a frame that arrives claiming one,
    // with the switch off, leaves without it.
    rig.switch.configure(false, None);
    let out = sh.on_broadcast(request(None, true)).expect("published");
    assert_eq!(facts_of(&out), (false, None, false));
    // No live relay: nothing is stamped.
    let (rig2, f2) = Rig::open();
    let mut orphan = Shared::new(f2, std::sync::Weak::new());
    drop(rig2);
    let out = orphan.on_broadcast(request(None, true)).expect("published");
    assert_eq!(facts_of(&out), (false, None, false));
}

// ── no card without an accepted device; the replay after a reconnect ───────

#[test]
fn a_work_satellite_sends_no_card_while_no_device_is_accepted_here() {
    let (rig, _) = Rig::open();
    let sh = work_shared(&rig, &["admin-portal"]);
    assert!(
        sh.decision_card(&raw_decision(2, None)).is_some(),
        "a device is accepted: the card is built"
    );
    rig.relay
        .accept_device(DEVICE, &key_id(&rig.key), false)
        .unwrap();
    assert!(!rig.relay.any_device_accepted());
    assert!(
        sh.decision_card(&raw_decision(2, None)).is_none(),
        "nobody accepted: the text stays on this Mac"
    );
}

/// The frames of a reconnect: each shell with the card sent ahead of it.
fn reconnect(sh: &mut Shared) -> Vec<(Option<ServerMsg>, ServerMsg)> {
    sh.replay_with_cards(false)
}

#[test]
fn a_work_satellites_open_decision_is_answerable_again_after_a_reconnect() {
    let (rig, _) = Rig::open();
    let mut sh = work_shared(&rig, &["admin-portal"]);
    let first = sh.on_broadcast(raw_decision(2, None)).expect("published");
    let again = reconnect(&mut sh);
    assert_eq!(again.len(), 1, "the open decision is sent again");
    let (card, shell) = &again[0];
    // The shell is judged by the tag as the daemon broadcast it, not by the
    // pseudonymous one the shaping left on it, and says what it said before.
    assert_eq!(facts_of(shell), facts_of(&first));
    assert_eq!(facts_of(shell), (true, None, false));
    let Some(ServerMsg::DeviceDecisionCard { tag, prompt, .. }) = card else {
        panic!("the card goes with it: {card:?}");
    };
    assert_eq!(tag, &pseudonymous_tag(&[7u8; 32], TAG));
    assert_eq!(prompt, "p");
}

#[test]
fn a_replayed_decision_keeps_why_it_stays_on_the_mac() {
    let (rig, _) = Rig::open();
    let mut sh = work_shared(&rig, &["admin-portal"]);
    sh.on_broadcast(raw_decision(5, Some(DecisionStay::TooManyChoices)))
        .expect("published");
    let again = reconnect(&mut sh);
    assert_eq!(again.len(), 1);
    assert_eq!(
        facts_of(&again[0].1),
        (false, Some(DecisionStay::TooManyChoices), false)
    );
    assert!(again[0].0.is_none(), "no card for a decision that stays");
}

#[test]
fn a_sensitive_or_resolved_or_expired_decision_is_not_sent_again() {
    let (rig, _) = Rig::open();
    let mut sh = work_shared(&rig, &["admin-portal"]);
    sh.on_broadcast(raw_decision(2, None)).expect("published");
    rig.tags.mark_tag(TAG);
    assert!(reconnect(&mut sh).is_empty(), "sensitive: nothing, no card");
    assert!(reconnect(&mut sh).is_empty(), "and it was forgotten");

    let (rig, _) = Rig::open();
    let mut sh = work_shared(&rig, &["admin-portal"]);
    sh.on_broadcast(raw_decision(2, None)).expect("published");
    let _ = sh.on_broadcast(ServerMsg::DecisionResolved {
        tag: TAG.into(),
        request_id: "req-1".into(),
        resolution: crate::ipc::protocol::DecisionResolution::Answered,
        choice_id: None,
        host: Some(HOST.into()),
        by_device: None,
    });
    assert!(reconnect(&mut sh).is_empty(), "resolved");

    let (rig, _) = Rig::open();
    let mut sh = work_shared(&rig, &["admin-portal"]);
    let mut late = raw_decision(2, None);
    if let ServerMsg::DecisionRequest { deadline, .. } = &mut late {
        *deadline = Some(chrono::Utc::now() - chrono::Duration::seconds(1));
    }
    sh.on_broadcast(late);
    assert!(reconnect(&mut sh).is_empty(), "past its deadline");
}

#[test]
fn a_registry_change_judges_the_open_decisions_again_and_withdraws_a_closed_one() {
    // The repository turns protected: the same decision, judged again, is told
    // to the primary as closed and with no card (which takes the held one back).
    let (rig, _) = Rig::open();
    let mut sh = work_shared(&rig, &["admin-portal"]);
    sh.on_broadcast(raw_decision(2, None)).expect("published");
    sh.forwarder
        .refresh_registry(&[focus(TAG, "/code/admin-portal")]);
    sh.on_broadcast(ServerMsg::FocusRegistryUpdated {
        focuses: vec![focus(TAG, "/code/admin-portal")],
        host: Some(HOST.into()),
    });
    let again = sh.replay_with_cards(true);
    assert_eq!(again.len(), 1);
    assert_eq!(facts_of(&again[0].1), (false, None, false));
    assert!(again[0].0.is_none());
}
