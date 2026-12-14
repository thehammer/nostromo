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

    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &rig.tags);
    add("work egress", rig, f, FocusClosed, FocusClosed);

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

#[test]
fn a_work_satellite_stamps_nothing() {
    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, &["admin-portal"], &rig.tags);
    let (may, _, you) = facts_of(&stamp_decision_request(
        &rig.relay,
        &f,
        request(None, true),
        None,
    ));
    assert!(!may && !you);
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
