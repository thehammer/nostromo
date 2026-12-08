//! The push facts a personal satellite stamps on its uplink copy of
//! `approval_pending` (device approvals slice 2b).
//!
//! `devices_may_answer` is the focus-level part of the approvals gate (steps 1,
//! 2, 4, 5, 6 of `device_approval_gate`) computed by the one function both use,
//! with a request held. `agent_class`, `repo` and `repo_owner` ride along only
//! when it is true. These tests hold three things:
//!
//! * the gate is split, not duplicated: `device_approval_gate` is
//!   `focus_approvals_open` with the device step in its place;
//! * the stamp is the focus-level gate, one closed step at a time, on a personal
//!   satellite only, and a device's acceptance has no say in it;
//! * the stamp **follows** the gate: the retained frame is re-sent when an
//!   input changes (without a new request), replayed as judged now, and never
//!   stamped when the satellite has no live relay.
//!
//! Every case starts from a gate that is open and closes **one** step.

use super::*;

use std::sync::atomic::{AtomicU64, Ordering as Seq};

use crate::ipc::act::acceptances::AcceptanceStore;
use crate::ipc::act::proof::testing::TestKey;
use crate::ipc::act::proof::{key_id, PublicKey};
use crate::ipc::act::ActRosterEntry;
use crate::ipc::device_approvals::DeviceApprovalsSwitch;
use crate::ipc::devices::DeviceKind;
use crate::ipc::protocol::FocusMeta;
use crate::push::wire::AgentClass;

const TAG: &str = "cody-b";
const OTHER_TAG: &str = "cody-c";
const DEVICE: &str = "dev-1";
const HOST: &str = "kobe";

/// The four fields, as they are named on the wire.
const FACT_KEYS: [&str; 4] = ["devices_may_answer", "agent_class", "repo", "repo_owner"];

fn focus(tag: &str, path: &str) -> FocusMeta {
    serde_json::from_value(serde_json::json!({
        "tag": tag, "display_name": "x", "agent_name": "cody",
        "is_built_in": false, "project_path": path,
    }))
    .unwrap()
}

fn entry(device_id: &str, key: &PublicKey) -> ActRosterEntry {
    ActRosterEntry {
        device_id: device_id.into(),
        name: "iPhone".into(),
        kind: DeviceKind::Iphone,
        public_key: key.to_b64(),
        key_id: key_id(key),
    }
}

/// Everything a satellite's gate reads except the forwarder: the relay (switch,
/// acceptances, per-focus switch) and the sensitive-tag registry.
struct Rig {
    relay: Arc<UplinkRelay>,
    tags: SensitiveTags,
    switch: Arc<DeviceApprovalsSwitch>,
    key: PublicKey,
    seq: AtomicU64,
    _dir: tempfile::TempDir,
}

impl Rig {
    /// A personal satellite whose gate is open for `DEVICE` on `TAG` and
    /// `OTHER_TAG`, and its forwarder.
    fn open() -> (Self, Forwarder) {
        Self::open_on(SensitiveTags::in_memory())
    }

    /// The same, over `tags` (a registry with session sharing configured).
    fn open_on(tags: SensitiveTags) -> (Self, Forwarder) {
        let dir = tempfile::tempdir().unwrap();
        let switch = Arc::new(DeviceApprovalsSwitch::default());
        switch.configure(true, None);
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        relay.use_approvals_switch(Arc::clone(&switch));
        relay.enable_acceptances(AcceptanceStore::load(dir.path().join("acc.json")).unwrap());
        let key = TestKey::new().public();
        let rig = Self {
            relay,
            tags,
            switch,
            key,
            seq: AtomicU64::new(1),
            _dir: dir,
        };
        rig.roster(vec![entry(DEVICE, &rig.key)]);
        rig.relay
            .accept_device(DEVICE, &key_id(&rig.key), true)
            .unwrap();
        let f = Self::forwarder(Egress::Personal, true, &["admin-portal"], &rig.tags);
        (rig, f)
    }

    fn forwarder(egress: Egress, share: bool, phi: &[&str], tags: &SensitiveTags) -> Forwarder {
        let mut f = Forwarder::new(
            HOST.into(),
            egress,
            [7u8; 32],
            Forwarder::registry_for(egress, tags),
            phi.iter().map(|p| (*p).to_string()).collect(),
            None,
        )
        .with_share_transcripts(share);
        f.refresh_registry(&[focus(TAG, "/code/blog"), focus(OTHER_TAG, "/code/blog")]);
        f
    }

    /// The primary's latest roster.
    fn roster(&self, devices: Vec<ActRosterEntry>) {
        self.relay.from_primary(ServerMsg::DeviceActRoster {
            boot: "boot".into(),
            seq: self.seq.fetch_add(1, Seq::SeqCst),
            devices,
        });
    }

    /// A `Shared` over `forwarder` and this rig's (live) relay.
    fn shared(&self, forwarder: Forwarder) -> Shared {
        Shared::new(forwarder, Arc::downgrade(&self.relay))
    }
}

// ── frames ────────────────────────────────────────────────────────────────────

fn wire(m: &ServerMsg) -> serde_json::Value {
    serde_json::to_value(m).unwrap()
}

/// An `approval_pending` as the broker broadcasts it (no host).
fn pending(tag: &str, count: u32) -> ServerMsg {
    serde_json::from_value(serde_json::json!({
        "type": "approval_pending", "tag": tag, "count": count,
    }))
    .unwrap()
}

/// An `approval_pending` as the Forwarder shapes it: host stamped, no facts.
fn shaped(tag: &str, count: u32) -> ServerMsg {
    serde_json::from_value(serde_json::json!({
        "type": "approval_pending", "tag": tag, "count": count, "host": HOST,
    }))
    .unwrap()
}

/// A frame that already carries all four fields (a stale or forged one).
fn carrying(tag: &str, count: u32) -> ServerMsg {
    serde_json::from_value(serde_json::json!({
        "type": "approval_pending", "tag": tag, "count": count, "host": HOST,
        "devices_may_answer": true, "agent_class": "fred",
        "repo": "stale", "repo_owner": "stale-owner",
    }))
    .unwrap()
}

fn facts() -> ApprovalPushFacts {
    ApprovalPushFacts {
        agent_class: AgentClass::Perri,
        repo: Some("nostromo".into()),
        repo_owner: Some("thehammer".into()),
    }
}

fn may_answer(m: &ServerMsg) -> bool {
    wire(m).get("devices_may_answer") == Some(&serde_json::json!(true))
}

fn assert_unstamped(m: &ServerMsg) {
    let v = wire(m);
    for k in FACT_KEYS {
        assert!(
            v.get(k).is_none(),
            "`{k}` on a frame that must not carry it: {v}"
        );
    }
}

fn assert_stamped(m: &ServerMsg, class: &str, repo: Option<&str>, owner: Option<&str>) {
    let v = wire(m);
    assert_eq!(v["type"], "approval_pending", "{v}");
    assert_eq!(v["devices_may_answer"], true, "{v}");
    assert_eq!(v["agent_class"], class, "{v}");
    match repo {
        Some(r) => assert_eq!(v["repo"], r, "{v}"),
        None => assert!(v.get("repo").is_none(), "{v}"),
    }
    match owner {
        Some(o) => assert_eq!(v["repo_owner"], o, "{v}"),
        None => assert!(v.get("repo_owner").is_none(), "{v}"),
    }
}

/// The frame with the four fields removed: what the satellite's shaping made it.
fn without_facts(m: &ServerMsg) -> serde_json::Value {
    let mut v = wire(m);
    for k in FACT_KEYS {
        v.as_object_mut().unwrap().remove(k);
    }
    v
}

fn the_pending_for<'a>(frames: &'a [ServerMsg], tag: &str) -> Option<&'a ServerMsg> {
    frames
        .iter()
        .find(|m| wire(m)["type"] == "approval_pending" && wire(m)["tag"] == tag)
}

// ── the gate is split, not duplicated ────────────────────────────────────────

/// One case: the gate as built, the tag asked about, whether `DEVICE` is
/// accepted in it, and what each function must say.
struct Split {
    name: &'static str,
    relay: Arc<UplinkRelay>,
    forwarder: Forwarder,
    tag: &'static str,
    device_accepted: bool,
    focus: ApprovalsGate,
    device: ApprovalsGate,
    _rig: Rig,
}

fn splits() -> Vec<Split> {
    let mut out = Vec::new();
    let mut add = |name, rig: Rig, forwarder, tag, device_accepted, focus, device| {
        out.push(Split {
            name,
            relay: Arc::clone(&rig.relay),
            forwarder,
            tag,
            device_accepted,
            focus,
            device,
            _rig: rig,
        });
    };
    use ApprovalsGate::{FocusClosed, NotAccepted, Open, SwitchedOff};

    let (rig, f) = Rig::open();
    add("all open", rig, f, TAG, true, Open, Open);

    // 1. work egress
    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Work, true, &["admin-portal"], &rig.tags);
    add("work egress", rig, f, TAG, true, FocusClosed, FocusClosed);

    // 2. the switch
    let (rig, f) = Rig::open();
    rig.switch.configure(false, None);
    add("switch off", rig, f, TAG, true, SwitchedOff, SwitchedOff);

    // 3. the device
    let (rig, f) = Rig::open();
    rig.roster(vec![]);
    add("device not accepted", rig, f, TAG, false, Open, NotAccepted);

    // 4. the focus may be attached
    let (rig, f) = Rig::open();
    rig.tags.mark_tag(TAG);
    add(
        "sensitive focus",
        rig,
        f,
        TAG,
        true,
        FocusClosed,
        FocusClosed,
    );

    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Personal, true, &["blog"], &rig.tags);
    add(
        "protected repository",
        rig,
        f,
        TAG,
        true,
        FocusClosed,
        FocusClosed,
    );

    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Personal, false, &["admin-portal"], &rig.tags);
    add(
        "no transcripts shared",
        rig,
        f,
        TAG,
        true,
        FocusClosed,
        FocusClosed,
    );

    let (rig, f) = Rig::open();
    add(
        "unknown focus",
        rig,
        f,
        "cody-unknown",
        true,
        FocusClosed,
        FocusClosed,
    );

    // 5. the per-focus switch
    let (rig, f) = Rig::open();
    rig.relay.set_focus_gate(TAG, false).unwrap();
    add(
        "per-focus switch off",
        rig,
        f,
        TAG,
        true,
        FocusClosed,
        FocusClosed,
    );

    // 6. steered over the network
    let (rig, f) = Rig::open();
    rig.tags.mark_network_driven(TAG);
    add(
        "network-steered",
        rig,
        f,
        TAG,
        true,
        FocusClosed,
        FocusClosed,
    );

    // Two steps closed: the earlier one is what is said, by both functions.
    let (rig, f) = Rig::open();
    rig.switch.configure(false, None);
    rig.roster(vec![]);
    add(
        "switch off and device not accepted",
        rig,
        f,
        TAG,
        false,
        SwitchedOff,
        SwitchedOff,
    );

    // The device step comes before the focus's own steps, but the focus-only
    // function does not know the device: it says what the focus says.
    let (rig, f) = Rig::open();
    rig.roster(vec![]);
    rig.relay.set_focus_gate(TAG, false).unwrap();
    add(
        "device not accepted and focus closed",
        rig,
        f,
        TAG,
        false,
        FocusClosed,
        NotAccepted,
    );

    out
}

#[test]
fn the_device_gate_is_the_focus_gate_plus_the_device_in_every_case() {
    for c in splits() {
        let focus = focus_approvals_open(&c.relay, &c.forwarder, c.tag);
        let device = device_approval_gate(&c.relay, &c.forwarder, c.tag, DEVICE);
        assert_eq!(focus, c.focus, "{}: the focus gate", c.name);
        assert_eq!(device, c.device, "{}: the device gate", c.name);
        // The one rule: a device may answer exactly when the focus is open and
        // the device is accepted.
        assert_eq!(
            device == ApprovalsGate::Open,
            focus == ApprovalsGate::Open && c.device_accepted,
            "{}: the two functions drifted apart",
            c.name
        );
    }
}

#[test]
fn the_focus_gate_does_not_depend_on_which_device_would_ask() {
    let (rig, f) = Rig::open();
    assert_eq!(
        focus_approvals_open(&rig.relay, &f, TAG),
        ApprovalsGate::Open
    );
    // A stranger is not accepted, yet the focus is just as open.
    assert_eq!(
        device_approval_gate(&rig.relay, &f, TAG, "dev-stranger"),
        ApprovalsGate::NotAccepted
    );
    assert_eq!(
        focus_approvals_open(&rig.relay, &f, TAG),
        ApprovalsGate::Open
    );
    // Nobody accepted at all: still open at the focus.
    rig.roster(vec![]);
    assert_eq!(
        focus_approvals_open(&rig.relay, &f, TAG),
        ApprovalsGate::Open
    );
}

#[test]
fn a_session_kept_by_you_closes_both_the_focus_gate_and_the_device_gate() {
    let h = kept_registry();
    let (rig, f) = Rig::open_on(h.sensitive.clone());
    assert_eq!(
        focus_approvals_open(&rig.relay, &f, TAG),
        ApprovalsGate::Open
    );
    h.sensitive.keep_session(TAG).unwrap();
    assert_eq!(
        focus_approvals_open(&rig.relay, &f, TAG),
        ApprovalsGate::FocusClosed
    );
    assert_eq!(
        device_approval_gate(&rig.relay, &f, TAG, DEVICE),
        ApprovalsGate::FocusClosed
    );
    assert_eq!(
        focus_approvals_open(&rig.relay, &f, OTHER_TAG),
        ApprovalsGate::Open,
        "only that session"
    );
}

/// A registry whose sharing setting shares sessions with devices.
fn kept_registry() -> crate::ipc::sharing_hub::tests::H {
    use crate::ipc::device_sharing::SharingSetting;
    crate::ipc::sharing_hub::tests::H::new(SharingSetting {
        share_sessions_with_devices: true,
        ..SharingSetting::default()
    })
}

// ── stamping: the truth table ────────────────────────────────────────────────

fn stamp(rig: &Rig, f: &Forwarder, msg: ServerMsg) -> ServerMsg {
    stamp_approval_pending(&rig.relay, f, msg, &facts())
}

#[test]
fn with_everything_open_and_a_request_held_the_frame_carries_the_facts() {
    let (rig, f) = Rig::open();
    let out = stamp(&rig, &f, shaped(TAG, 1));
    assert_stamped(&out, "perri", Some("nostromo"), Some("thehammer"));
    // Nothing else about the frame changed.
    assert_eq!(without_facts(&out), without_facts(&shaped(TAG, 1)));
    // Any count above zero.
    assert!(may_answer(&stamp(&rig, &f, shaped(TAG, 4))));
}

#[test]
fn facts_without_a_repo_stamp_the_agent_and_leave_repo_and_owner_absent() {
    let (rig, f) = Rig::open();
    let bare = ApprovalPushFacts {
        agent_class: AgentClass::Mother,
        repo: None,
        repo_owner: None,
    };
    let out = stamp_approval_pending(&rig.relay, &f, shaped(TAG, 1), &bare);
    assert_stamped(&out, "mother", None, None);
    let out = stamp_approval_pending(
        &rig.relay,
        &f,
        shaped(TAG, 1),
        &ApprovalPushFacts::default(),
    );
    assert_stamped(&out, "other", None, None);
}

#[test]
fn a_device_acceptance_has_no_say_in_the_stamp() {
    // The stamp is the focus-level gate: no accepted device anywhere, and it
    // still says a device could answer. (The primary judges the device.)
    let (rig, f) = Rig::open();
    rig.roster(vec![]);
    assert!(may_answer(&stamp(&rig, &f, shaped(TAG, 1))));
    let (rig, f) = Rig::open();
    rig.relay
        .accept_device(DEVICE, &key_id(&rig.key), false)
        .unwrap();
    assert!(may_answer(&stamp(&rig, &f, shaped(TAG, 1))));
}

#[test]
fn a_work_satellite_never_stamps_though_everything_else_is_open() {
    let (rig, _) = Rig::open();
    let work = Rig::forwarder(Egress::Work, true, &["admin-portal"], &rig.tags);
    assert_unstamped(&stamp(&rig, &work, shaped(TAG, 1)));
}

#[test]
fn the_switch_off_is_not_stamped_and_on_again_is() {
    let (rig, f) = Rig::open();
    rig.switch.configure(false, None);
    assert_unstamped(&stamp(&rig, &f, shaped(TAG, 1)));
    rig.switch.configure(true, None);
    assert!(may_answer(&stamp(&rig, &f, shaped(TAG, 1))));
}

#[test]
fn a_session_kept_by_you_is_not_stamped() {
    let h = kept_registry();
    let (rig, f) = Rig::open_on(h.sensitive.clone());
    assert!(may_answer(&stamp(&rig, &f, shaped(TAG, 1))));
    h.sensitive.keep_session(TAG).unwrap();
    assert_unstamped(&stamp(&rig, &f, shaped(TAG, 1)));
    assert!(
        may_answer(&stamp(&rig, &f, shaped(OTHER_TAG, 1))),
        "only that session"
    );
}

#[test]
fn a_sensitive_session_is_not_stamped() {
    let (rig, f) = Rig::open();
    rig.tags.mark_tag(TAG);
    assert_unstamped(&stamp(&rig, &f, shaped(TAG, 1)));
    assert!(may_answer(&stamp(&rig, &f, shaped(OTHER_TAG, 1))));
}

#[test]
fn a_protected_repository_is_not_stamped() {
    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Personal, true, &["blog"], &rig.tags);
    assert_unstamped(&stamp(&rig, &f, shaped(TAG, 1)));
}

#[test]
fn a_mac_that_shares_no_transcripts_is_not_stamped() {
    let (rig, _) = Rig::open();
    let f = Rig::forwarder(Egress::Personal, false, &["admin-portal"], &rig.tags);
    assert_unstamped(&stamp(&rig, &f, shaped(TAG, 1)));
}

#[test]
fn a_focus_the_registry_does_not_know_is_not_stamped() {
    let (rig, f) = Rig::open();
    assert_unstamped(&stamp(&rig, &f, shaped("cody-unknown", 1)));
}

#[test]
fn a_focus_switched_off_for_devices_is_not_stamped_and_follows_the_switch() {
    let (rig, f) = Rig::open();
    rig.relay.set_focus_gate(TAG, false).unwrap();
    assert_unstamped(&stamp(&rig, &f, shaped(TAG, 1)));
    assert!(
        may_answer(&stamp(&rig, &f, shaped(OTHER_TAG, 1))),
        "only that focus"
    );
    rig.relay.set_focus_gate(TAG, true).unwrap();
    assert!(may_answer(&stamp(&rig, &f, shaped(TAG, 1))));
}

#[test]
fn a_network_steered_focus_is_not_stamped() {
    let (rig, f) = Rig::open();
    rig.tags.mark_network_driven(TAG);
    assert_unstamped(&stamp(&rig, &f, shaped(TAG, 1)));
    assert!(
        may_answer(&stamp(&rig, &f, shaped(OTHER_TAG, 1))),
        "only that focus"
    );
}

#[test]
fn no_request_held_is_not_stamped_though_the_gate_is_open() {
    let (rig, f) = Rig::open();
    assert_unstamped(&stamp(&rig, &f, shaped(TAG, 0)));
}

#[test]
fn a_frame_that_arrives_carrying_the_fields_loses_them_when_the_gate_is_closed() {
    // Switch off.
    let (rig, f) = Rig::open();
    rig.switch.configure(false, None);
    let out = stamp(&rig, &f, carrying(TAG, 1));
    assert_unstamped(&out);
    assert_eq!(without_facts(&out), without_facts(&shaped(TAG, 1)));
    // Count zero.
    let (rig, f) = Rig::open();
    assert_unstamped(&stamp(&rig, &f, carrying(TAG, 0)));
    // Work egress.
    let (rig, _) = Rig::open();
    let work = Rig::forwarder(Egress::Work, true, &["admin-portal"], &rig.tags);
    assert_unstamped(&stamp(&rig, &work, carrying(TAG, 1)));
}

#[test]
fn a_frame_that_arrives_carrying_the_fields_gets_the_satellites_own_when_the_gate_is_open() {
    let (rig, f) = Rig::open();
    // The satellite's own facts, not what the frame brought: none for the repo.
    let own = ApprovalPushFacts {
        agent_class: AgentClass::Teri,
        repo: None,
        repo_owner: None,
    };
    let out = stamp_approval_pending(&rig.relay, &f, carrying(TAG, 2), &own);
    assert_stamped(&out, "teri", None, None);
}

#[test]
fn a_frame_that_is_not_an_approval_pending_passes_unchanged() {
    let (rig, f) = Rig::open();
    for m in [
        ServerMsg::Pong,
        serde_json::from_value::<ServerMsg>(serde_json::json!({
            "type": "session_bridge", "tag": TAG, "connected": true, "host": HOST,
        }))
        .unwrap(),
    ] {
        let before = wire(&m);
        assert_eq!(wire(&stamp(&rig, &f, m)), before);
    }
}

// ── Shared: what is sent, replayed and re-sent ───────────────────────────────

#[test]
fn a_broadcast_request_goes_up_stamped_when_the_gate_is_open() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    sh.set_approval_facts(TAG, facts());
    let out = sh.on_broadcast(pending(TAG, 1)).expect("published");
    assert_stamped(&out, "perri", Some("nostromo"), Some("thehammer"));
    assert_eq!(
        wire(&out)["host"],
        HOST,
        "and still shaped by the forwarder"
    );
    assert_eq!(wire(&out)["tag"], TAG);
    assert_eq!(wire(&out)["count"], 1);
}

#[test]
fn a_session_with_no_facts_recorded_is_stamped_as_another_agent_with_no_repo() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    let out = sh.on_broadcast(pending(TAG, 1)).expect("published");
    assert_stamped(&out, "other", None, None);
}

#[test]
fn a_broadcast_request_goes_up_unstamped_when_the_switch_is_off() {
    let (rig, f) = Rig::open();
    rig.switch.configure(false, None);
    let mut sh = rig.shared(f);
    let out = sh.on_broadcast(pending(TAG, 1)).expect("published");
    assert_unstamped(&out);
    assert_eq!(wire(&out)["count"], 1, "the count still goes up, as before");
}

#[test]
fn a_work_satellites_shared_state_never_stamps() {
    let (rig, _) = Rig::open();
    let work = Rig::forwarder(Egress::Work, true, &["admin-portal"], &rig.tags);
    let mut sh = rig.shared(work);
    sh.set_approval_facts(TAG, facts());
    let out = sh.on_broadcast(pending(TAG, 1)).expect("metadata goes up");
    assert_unstamped(&out);
    for m in sh.replay() {
        assert_unstamped(&m);
    }
    rig.switch.configure(false, None);
    rig.switch.configure(true, None);
    // However often it is re-checked: no tag the registry does not know is ever
    // swept into a re-send of the held request.
    for _ in 0..6 {
        assert!(sh.approval_rechecks().is_empty(), "nothing to re-send");
    }
}

#[test]
fn a_satellite_with_no_relay_never_stamps() {
    let (rig, f) = Rig::open();
    let mut sh = Shared::new(f, std::sync::Weak::new());
    sh.set_approval_facts(TAG, facts());
    let out = sh.on_broadcast(pending(TAG, 1)).expect("published");
    assert_unstamped(&out);
    for m in sh.replay() {
        assert_unstamped(&m);
    }
    rig.switch.configure(false, None);
    rig.switch.configure(true, None);
    assert!(sh.approval_rechecks().is_empty());
}

#[test]
fn a_satellite_whose_relay_is_gone_never_stamps() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    drop(rig);
    let out = sh.on_broadcast(pending(TAG, 1)).expect("published");
    assert_unstamped(&out);
    assert!(sh.replay().iter().all(|m| !may_answer(m)));
    assert!(sh.approval_rechecks().is_empty());
}

#[test]
fn a_retained_request_is_replayed_as_the_gate_judges_it_now() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    sh.set_approval_facts(TAG, facts());
    // Sent while the switch was on...
    assert!(may_answer(&sh.on_broadcast(pending(TAG, 2)).unwrap()));
    let replayed = sh.replay();
    let frame = the_pending_for(&replayed, TAG).expect("retained");
    assert_stamped(frame, "perri", Some("nostromo"), Some("thehammer"));
    assert_eq!(wire(frame)["count"], 2);

    // ...replayed after the uplink was down and the switch went off.
    rig.switch.configure(false, None);
    let replayed = sh.replay();
    let frame = the_pending_for(&replayed, TAG).expect("still retained: it is a count");
    assert_unstamped(frame);
    assert_eq!(wire(frame)["count"], 2);

    // And on again.
    rig.switch.configure(true, None);
    let replayed = sh.replay();
    assert!(may_answer(the_pending_for(&replayed, TAG).unwrap()));
}

#[test]
fn a_request_sent_while_the_switch_was_off_is_replayed_stamped_once_it_is_on() {
    let (rig, f) = Rig::open();
    rig.switch.configure(false, None);
    let mut sh = rig.shared(f);
    assert!(!may_answer(&sh.on_broadcast(pending(TAG, 1)).unwrap()));
    rig.switch.configure(true, None);
    let replayed = sh.replay();
    assert!(may_answer(the_pending_for(&replayed, TAG).unwrap()));
}

// ── Shared: the stamp follows the gate, without a new request ────────────────

#[test]
fn nothing_is_re_sent_while_nothing_changed() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    sh.on_broadcast(pending(TAG, 1)).unwrap();
    assert!(sh.approval_rechecks().is_empty());
    assert!(sh.approval_rechecks().is_empty(), "and again");
    drop(rig);
}

#[test]
fn turning_the_switch_off_and_on_re_sends_the_retained_request_flipped() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    sh.set_approval_facts(TAG, facts());
    let first = sh.on_broadcast(pending(TAG, 3)).unwrap();
    assert!(may_answer(&first));

    rig.switch.configure(false, None);
    let sent = sh.approval_rechecks();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_unstamped(&sent[0]);
    assert_eq!(
        without_facts(&sent[0]),
        without_facts(&first),
        "same request, same host"
    );
    assert!(
        sh.approval_rechecks().is_empty(),
        "sent once, not every tick"
    );

    rig.switch.configure(true, None);
    let sent = sh.approval_rechecks();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_stamped(&sent[0], "perri", Some("nostromo"), Some("thehammer"));
    assert_eq!(wire(&sent[0]), wire(&first), "the frame it was");
    assert!(sh.approval_rechecks().is_empty());
}

#[test]
fn a_request_held_while_the_switch_was_off_is_stamped_when_it_comes_on() {
    let (rig, f) = Rig::open();
    rig.switch.configure(false, None);
    let mut sh = rig.shared(f);
    sh.on_broadcast(pending(TAG, 1)).unwrap();
    assert!(sh.approval_rechecks().is_empty());
    rig.switch.configure(true, None);
    let sent = sh.approval_rechecks();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(may_answer(&sent[0]));
}

#[test]
fn switching_one_focus_off_for_devices_re_sends_only_that_focus() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    sh.on_broadcast(pending(TAG, 1)).unwrap();
    sh.on_broadcast(pending(OTHER_TAG, 1)).unwrap();

    rig.relay.set_focus_gate(TAG, false).unwrap();
    let sent = sh.approval_rechecks();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(wire(&sent[0])["tag"], TAG);
    assert_unstamped(&sent[0]);

    rig.relay.set_focus_gate(TAG, true).unwrap();
    let sent = sh.approval_rechecks();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(wire(&sent[0])["tag"], TAG);
    assert!(may_answer(&sent[0]));
}

#[test]
fn a_focus_steered_over_the_network_is_re_sent_unstamped() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    sh.on_broadcast(pending(TAG, 1)).unwrap();
    rig.tags.mark_network_driven(TAG);
    let sent = sh.approval_rechecks();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(wire(&sent[0])["tag"], TAG);
    assert_unstamped(&sent[0]);
}

#[test]
fn a_session_that_becomes_sensitive_is_never_left_stamped() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    assert!(may_answer(&sh.on_broadcast(pending(TAG, 1)).unwrap()));
    rig.tags.mark_tag(TAG);
    // Whatever the satellite does about a focus it must now keep home, it does
    // not say a device may answer it.
    let sent = sh.approval_rechecks();
    assert!(sent.iter().all(|m| !may_answer(m)), "{sent:?}");
    assert!(
        sh.replay().iter().all(|m| !may_answer(m)),
        "and a replay does not either"
    );
}

#[test]
fn a_session_you_keep_is_never_left_stamped() {
    let h = kept_registry();
    let (rig, f) = Rig::open_on(h.sensitive.clone());
    let mut sh = rig.shared(f);
    assert!(may_answer(&sh.on_broadcast(pending(TAG, 1)).unwrap()));
    h.sensitive.keep_session(TAG).unwrap();
    let sent = sh.approval_rechecks();
    assert!(sent.iter().all(|m| !may_answer(m)), "{sent:?}");
    assert!(sh.replay().iter().all(|m| !may_answer(m)));
}

#[test]
fn a_change_to_the_facts_of_a_session_re_sends_the_request() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    assert_stamped(
        &sh.on_broadcast(pending(TAG, 1)).unwrap(),
        "other",
        None,
        None,
    );
    sh.set_approval_facts(TAG, facts());
    let sent = sh.approval_rechecks();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_stamped(&sent[0], "perri", Some("nostromo"), Some("thehammer"));
    assert!(sh.approval_rechecks().is_empty());
}

#[test]
fn a_new_count_is_the_new_frame_and_is_not_re_sent_again() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    sh.on_broadcast(pending(TAG, 1)).unwrap();
    let out = sh.on_broadcast(pending(TAG, 3)).unwrap();
    assert!(may_answer(&out));
    assert_eq!(wire(&out)["count"], 3);
    assert!(sh.approval_rechecks().is_empty());
}

#[test]
fn a_session_with_no_request_held_is_never_re_sent() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    sh.on_broadcast(pending(TAG, 1)).unwrap();
    // The request is answered: the count goes to zero, unstamped.
    let zero = sh.on_broadcast(pending(TAG, 0)).unwrap();
    assert_unstamped(&zero);
    assert_eq!(wire(&zero)["count"], 0);

    rig.switch.configure(false, None);
    assert!(sh.approval_rechecks().is_empty());
    rig.switch.configure(true, None);
    assert!(sh.approval_rechecks().is_empty());
    sh.set_approval_facts(TAG, facts());
    assert!(sh.approval_rechecks().is_empty());
    rig.relay.set_focus_gate(TAG, false).unwrap();
    rig.relay.set_focus_gate(TAG, true).unwrap();
    assert!(sh.approval_rechecks().is_empty());
}

#[test]
fn a_count_only_ever_seen_at_zero_is_never_re_sent() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    assert_unstamped(&sh.on_broadcast(pending(TAG, 0)).unwrap());
    rig.switch.configure(false, None);
    rig.switch.configure(true, None);
    assert!(sh.approval_rechecks().is_empty());
}

#[test]
fn only_approval_requests_are_re_sent() {
    let (rig, f) = Rig::open();
    let mut sh = rig.shared(f);
    // Another retained state frame, then a gate change.
    let bridge: ServerMsg = serde_json::from_value(serde_json::json!({
        "type": "session_bridge", "tag": TAG, "connected": true,
    }))
    .unwrap();
    let _ = sh.on_broadcast(bridge);
    sh.on_broadcast(pending(TAG, 1)).unwrap();
    rig.switch.configure(false, None);
    let sent = sh.approval_rechecks();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(wire(&sent[0])["type"], "approval_pending");
}
