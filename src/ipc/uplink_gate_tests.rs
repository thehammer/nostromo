//! The satellite's approvals gate, `device_approval_gate`: the one function that
//! decides both whether a card is shown to a device and whether its answer is
//! taken. Six steps, in order:
//!
//! 1. this satellite is personal;
//! 2. the "Approvals from devices" switch is on;
//! 3. the device is accepted on this Mac now, under its current key;
//! 4. the focus may be attached (shares transcripts, not protected, not held
//!    from devices by session sharing: the attach path's own rule);
//! 5. the per-focus device switch is open;
//! 6. the focus is not steered over the network.
//!
//! Every case starts from a gate that is open and closes **one** step, so a test
//! fails exactly when that step stops being checked.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use super::act::acceptances::AcceptanceStore;
use super::act::proof::testing::TestKey;
use super::act::proof::{key_id, PublicKey};
use super::act::ActRosterEntry;
use super::device_approvals::DeviceApprovalsSwitch;
use super::devices::{DeviceKind, Egress, SatelliteAdmin};
use super::peer::SensitiveTags;
use super::protocol::{FocusMeta, ServerMsg};
use super::uplink::{device_approval_gate, focus_approvals_open, Forwarder, UplinkRelay};
use crate::approvals::device::ApprovalsGate;

const TAG: &str = "cody-b";
const OTHER_TAG: &str = "cody-c";
const DEVICE: &str = "dev-1";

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

/// A satellite whose gate is open for `DEVICE` on `TAG` (and on `OTHER_TAG`).
struct Gate {
    relay: Arc<UplinkRelay>,
    forwarder: Forwarder,
    tags: SensitiveTags,
    switch: Arc<DeviceApprovalsSwitch>,
    key: PublicKey,
    seq: AtomicU64,
    _dir: tempfile::TempDir,
}

impl Gate {
    fn open() -> Self {
        Self::open_on(SensitiveTags::in_memory())
    }

    /// The same, over `tags` (a registry with session sharing configured).
    fn open_on(tags: SensitiveTags) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let switch = Arc::new(DeviceApprovalsSwitch::default());
        switch.configure(true, None);
        let relay = UplinkRelay::new(SatelliteAdmin::Full);
        relay.use_approvals_switch(Arc::clone(&switch));
        relay.enable_acceptances(AcceptanceStore::load(dir.path().join("acc.json")).unwrap());
        let key = TestKey::new().public();
        let gate = Self {
            forwarder: Self::forwarder(Egress::Personal, true, &["admin-portal"], &tags),
            relay,
            tags,
            switch,
            key,
            seq: AtomicU64::new(1),
            _dir: dir,
        };
        gate.roster(vec![entry(DEVICE, &gate.key)]);
        gate.relay
            .accept_device(DEVICE, &key_id(&gate.key), true)
            .unwrap();
        gate
    }

    fn forwarder(egress: Egress, share: bool, phi: &[&str], tags: &SensitiveTags) -> Forwarder {
        let mut f = Forwarder::new(
            "kobe".into(),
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
            seq: self.seq.fetch_add(1, Ordering::SeqCst),
            devices,
        });
    }

    fn with(mut self, egress: Egress, share: bool, phi: &[&str]) -> Self {
        self.forwarder = Self::forwarder(egress, share, phi, &self.tags);
        self
    }

    fn at(&self, tag: &str) -> ApprovalsGate {
        device_approval_gate(&self.relay, &self.forwarder, tag, DEVICE)
    }

    fn gate(&self) -> ApprovalsGate {
        self.at(TAG)
    }
}

#[test]
fn with_every_step_open_the_gate_is_open() {
    let g = Gate::open();
    assert_eq!(g.gate(), ApprovalsGate::Open);
    assert_eq!(g.at(OTHER_TAG), ApprovalsGate::Open);
}

// ── 1. personal ───────────────────────────────────────────────────────────────

#[test]
fn a_work_satellite_is_closed_though_everything_else_is_open() {
    let g = Gate::open().with(Egress::Work, true, &["admin-portal"]);
    assert_eq!(g.gate(), ApprovalsGate::FocusClosed);
}

// ── 2. the switch ─────────────────────────────────────────────────────────────

#[test]
fn the_switch_off_is_switched_off_though_everything_else_is_open() {
    let g = Gate::open();
    g.switch.configure(false, None);
    assert_eq!(g.gate(), ApprovalsGate::SwitchedOff);
    g.switch.configure(true, None);
    assert_eq!(
        g.gate(),
        ApprovalsGate::Open,
        "and live: on again, open again"
    );
}

// ── 3. the device is accepted here, now, under its current key ───────────────

#[test]
fn a_device_nobody_accepted_is_not_accepted_though_everything_else_is_open() {
    let g = Gate::open();
    let stranger = device_approval_gate(&g.relay, &g.forwarder, TAG, "dev-stranger");
    assert_eq!(stranger, ApprovalsGate::NotAccepted);

    // Listed by the primary, but this Mac's human never accepted it.
    let other = TestKey::new().public();
    g.roster(vec![entry(DEVICE, &g.key), entry("dev-2", &other)]);
    assert_eq!(
        device_approval_gate(&g.relay, &g.forwarder, TAG, "dev-2"),
        ApprovalsGate::NotAccepted
    );
}

#[test]
fn a_device_this_macs_human_withdrew_is_not_accepted() {
    let g = Gate::open();
    g.relay
        .accept_device(DEVICE, &key_id(&g.key), false)
        .unwrap();
    assert_eq!(g.gate(), ApprovalsGate::NotAccepted);
}

#[test]
fn a_device_the_primary_no_longer_lists_is_not_accepted() {
    let g = Gate::open();
    g.roster(vec![]);
    assert_eq!(g.gate(), ApprovalsGate::NotAccepted);
}

#[test]
fn a_device_accepted_under_an_old_key_is_not_accepted_under_a_new_one() {
    let g = Gate::open();
    let new_key = TestKey::new().public();
    g.roster(vec![entry(DEVICE, &new_key)]);
    assert_eq!(g.gate(), ApprovalsGate::NotAccepted);
    // And it stays so until this Mac's human accepts the new key.
    g.relay
        .accept_device(DEVICE, &key_id(&new_key), true)
        .unwrap();
    assert_eq!(g.gate(), ApprovalsGate::Open);
}

#[test]
fn no_one_is_accepted_while_the_uplink_is_down() {
    let g = Gate::open();
    g.relay.set_up(None);
    assert_eq!(g.gate(), ApprovalsGate::NotAccepted);
    g.roster(vec![entry(DEVICE, &g.key)]);
    assert_eq!(g.gate(), ApprovalsGate::Open, "the next roster restores it");
}

#[test]
fn a_satellite_with_no_acceptance_store_accepts_no_one() {
    let g = Gate::open();
    let bare = UplinkRelay::new(SatelliteAdmin::Full);
    bare.use_approvals_switch(Arc::clone(&g.switch));
    assert_eq!(
        device_approval_gate(&bare, &g.forwarder, TAG, DEVICE),
        ApprovalsGate::NotAccepted
    );
}

// ── 4. the focus may be attached ──────────────────────────────────────────────

#[test]
fn a_sensitive_focus_is_closed_though_everything_else_is_open() {
    let g = Gate::open();
    g.tags.mark_tag(TAG);
    assert_eq!(g.gate(), ApprovalsGate::FocusClosed);
    assert_eq!(g.at(OTHER_TAG), ApprovalsGate::Open, "only that focus");
}

#[test]
fn a_protected_repository_is_closed_though_everything_else_is_open() {
    let g = Gate::open().with(Egress::Personal, true, &["blog"]);
    assert_eq!(g.gate(), ApprovalsGate::FocusClosed);
}

#[test]
fn a_mac_that_shares_no_transcripts_is_closed_though_everything_else_is_open() {
    let g = Gate::open().with(Egress::Personal, false, &["admin-portal"]);
    assert_eq!(g.gate(), ApprovalsGate::FocusClosed);
}

#[test]
fn a_focus_the_registry_does_not_know_is_closed() {
    let g = Gate::open();
    assert_eq!(g.at("cody-unknown"), ApprovalsGate::FocusClosed);
}

// ── 5. the per-focus switch ───────────────────────────────────────────────────

#[test]
fn a_focus_switched_off_for_devices_is_closed_though_everything_else_is_open() {
    let g = Gate::open();
    g.relay.set_focus_gate(TAG, false).unwrap();
    assert_eq!(g.gate(), ApprovalsGate::FocusClosed);
    assert_eq!(g.at(OTHER_TAG), ApprovalsGate::Open, "only that focus");
    g.relay.set_focus_gate(TAG, true).unwrap();
    assert_eq!(g.gate(), ApprovalsGate::Open);
}

// ── 6. not steered over the network ──────────────────────────────────────────

#[test]
fn a_network_steered_focus_is_closed_though_everything_else_is_open() {
    let g = Gate::open();
    g.tags.mark_network_driven(TAG);
    assert_eq!(g.gate(), ApprovalsGate::FocusClosed);
    assert_eq!(g.at(OTHER_TAG), ApprovalsGate::Open, "only that focus");
}

// ── the order ─────────────────────────────────────────────────────────────────

#[test]
fn the_steps_are_taken_in_order() {
    // Switch off and not accepted: the switch is what is said.
    let g = Gate::open();
    g.switch.configure(false, None);
    g.roster(vec![]);
    assert_eq!(g.gate(), ApprovalsGate::SwitchedOff);

    // Not accepted and the focus closed: a device that is not accepted is
    // told nothing about the focus.
    let g = Gate::open();
    g.roster(vec![]);
    g.tags.mark_tag(TAG);
    g.relay.set_focus_gate(TAG, false).unwrap();
    assert_eq!(g.gate(), ApprovalsGate::NotAccepted);

    // A work satellite is closed whatever else is said.
    let g = Gate::open().with(Egress::Work, true, &["admin-portal"]);
    g.switch.configure(false, None);
    g.roster(vec![]);
    assert_eq!(g.gate(), ApprovalsGate::FocusClosed);
}

// ── 4b. the focus is held from devices, or opened to them, by session sharing ─

mod sharing {
    use super::*;
    use crate::ipc::device_sharing::{MarkCode, MarkReason, SharingSetting};
    use crate::ipc::sharing_hub::tests::{t, H};

    fn setting(share: bool) -> SharingSetting {
        SharingSetting {
            share_sessions_with_devices: share,
            ..SharingSetting::default()
        }
    }

    /// An open gate over a registry whose sharing setting is `setting`.
    fn gate_over(h: &H) -> Gate {
        Gate::open_on(h.sensitive.clone())
    }

    fn work_item() -> MarkReason {
        MarkReason::new(MarkCode::WorkItem, t(0))
    }

    fn remote_shell() -> MarkReason {
        MarkReason::remote_shell(Some("production".into()), t(0))
    }

    #[test]
    fn sharing_off_and_a_marked_session_has_no_card() {
        let h = H::new(setting(false));
        h.sensitive.mark_tag_for(TAG, work_item());
        let g = gate_over(&h);
        assert_eq!(g.gate(), ApprovalsGate::FocusClosed);
        assert_eq!(g.at(OTHER_TAG), ApprovalsGate::Open, "only that session");
    }

    #[test]
    fn sharing_on_opens_a_session_marked_for_a_work_item() {
        let h = H::new(setting(true));
        h.sensitive.mark_tag_for(TAG, work_item());
        let g = gate_over(&h);
        assert_eq!(g.gate(), ApprovalsGate::Open);
        // Every other step still applies to it.
        g.switch.configure(false, None);
        assert_eq!(g.gate(), ApprovalsGate::SwitchedOff);
        g.switch.configure(true, None);
        assert_eq!(
            device_approval_gate(&g.relay, &g.forwarder, TAG, "dev-stranger"),
            ApprovalsGate::NotAccepted
        );
    }

    #[test]
    fn sharing_on_does_not_open_a_session_with_remote_shell_evidence() {
        let h = H::new(setting(true));
        h.sensitive.mark_tag_for(TAG, remote_shell());
        assert_eq!(gate_over(&h).gate(), ApprovalsGate::FocusClosed);
    }

    #[test]
    fn sharing_on_does_not_open_an_unexplained_mark() {
        let h = H::new(setting(true));
        h.sensitive
            .mark_tag_for(TAG, MarkReason::new(MarkCode::NoReasonRecorded, t(0)));
        assert_eq!(gate_over(&h).gate(), ApprovalsGate::FocusClosed);
    }

    #[test]
    fn a_session_kept_by_you_has_no_card_and_a_keep_closes_an_open_one() {
        let h = H::new(setting(true));
        let g = gate_over(&h);
        assert_eq!(g.gate(), ApprovalsGate::Open);
        h.sensitive.keep_session(TAG).unwrap();
        // The same gate answers a card and an answer, so a late answer is
        // refused with the card.
        assert_eq!(g.gate(), ApprovalsGate::FocusClosed);
        assert_eq!(g.at(OTHER_TAG), ApprovalsGate::Open);
    }

    #[test]
    fn a_protected_repository_has_no_card_with_sharing_on_or_off() {
        for share in [false, true] {
            let h = H::new(setting(share));
            let g = gate_over(&h).with(Egress::Personal, true, &["blog"]);
            assert_eq!(g.gate(), ApprovalsGate::FocusClosed, "sharing {share}");
        }
    }

    #[test]
    fn a_work_host_has_no_card_whatever_sharing_says() {
        let h = H::new(setting(true));
        h.sensitive.mark_tag_for(TAG, work_item());
        let g = gate_over(&h).with(Egress::Work, true, &["admin-portal"]);
        assert_eq!(g.gate(), ApprovalsGate::FocusClosed);
    }
}

// ── the focus part of the gate is the same rule, not a copy ──────────────────

impl Gate {
    fn focus_at(&self, tag: &str) -> ApprovalsGate {
        focus_approvals_open(&self.relay, &self.forwarder, tag)
    }
}

/// For one gate: the focus-only function says `focus`; the device gate says
/// `device`; and the device gate is open exactly when the focus is open and the
/// device is accepted (`accepted`).
fn assert_split(
    name: &str,
    g: &Gate,
    tag: &str,
    accepted: bool,
    focus: ApprovalsGate,
    device: ApprovalsGate,
) {
    let f = g.focus_at(tag);
    let d = g.at(tag);
    assert_eq!(f, focus, "{name}: focus gate");
    assert_eq!(d, device, "{name}: device gate");
    assert_eq!(
        d == ApprovalsGate::Open,
        f == ApprovalsGate::Open && accepted,
        "{name}: the two disagree about when a card is shown"
    );
}

#[test]
fn the_focus_gate_and_the_device_gate_agree_on_every_closed_step() {
    use ApprovalsGate::{FocusClosed, NotAccepted, Open, SwitchedOff};
    assert_split("all open", &Gate::open(), TAG, true, Open, Open);
    assert_split(
        "work",
        &Gate::open().with(Egress::Work, true, &["admin-portal"]),
        TAG,
        true,
        FocusClosed,
        FocusClosed,
    );
    let g = Gate::open();
    g.switch.configure(false, None);
    assert_split("switch off", &g, TAG, true, SwitchedOff, SwitchedOff);
    let g = Gate::open();
    g.roster(vec![]);
    assert_split("device not accepted", &g, TAG, false, Open, NotAccepted);
    let g = Gate::open();
    g.tags.mark_tag(TAG);
    assert_split("sensitive", &g, TAG, true, FocusClosed, FocusClosed);
    assert_split(
        "protected repository",
        &Gate::open().with(Egress::Personal, true, &["blog"]),
        TAG,
        true,
        FocusClosed,
        FocusClosed,
    );
    assert_split(
        "no transcripts shared",
        &Gate::open().with(Egress::Personal, false, &["admin-portal"]),
        TAG,
        true,
        FocusClosed,
        FocusClosed,
    );
    assert_split(
        "unknown focus",
        &Gate::open(),
        "cody-unknown",
        true,
        FocusClosed,
        FocusClosed,
    );
    let g = Gate::open();
    g.relay.set_focus_gate(TAG, false).unwrap();
    assert_split("per-focus switch", &g, TAG, true, FocusClosed, FocusClosed);
    assert_split("the other focus", &g, OTHER_TAG, true, Open, Open);
    let g = Gate::open();
    g.tags.mark_network_driven(TAG);
    assert_split("network-steered", &g, TAG, true, FocusClosed, FocusClosed);
}

#[test]
fn the_focus_gate_says_nothing_about_the_device_and_the_device_step_keeps_its_place() {
    use ApprovalsGate::{FocusClosed, NotAccepted, Open, SwitchedOff};
    // Switch off and nobody accepted: both say the switch.
    let g = Gate::open();
    g.switch.configure(false, None);
    g.roster(vec![]);
    assert_split(
        "switch and device",
        &g,
        TAG,
        false,
        SwitchedOff,
        SwitchedOff,
    );
    // Nobody accepted and the focus closed: the focus function says the focus,
    // the device function says the device (step 3 comes before 4).
    let g = Gate::open();
    g.roster(vec![]);
    g.relay.set_focus_gate(TAG, false).unwrap();
    assert_split("device and focus", &g, TAG, false, FocusClosed, NotAccepted);
    // A stranger: the focus is open, the stranger is not accepted.
    let g = Gate::open();
    assert_eq!(g.focus_at(TAG), Open);
    assert_eq!(
        device_approval_gate(&g.relay, &g.forwarder, TAG, "dev-stranger"),
        NotAccepted
    );
}
