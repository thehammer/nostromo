//! The gate a personal satellite judges every Perri device verb by
//! (`device_perri_gate`, `docs/perri-from-devices.md`): personal host → the
//! "Perri from devices" switch → Perri enabled here → Perri's focus not
//! sensitive in the raw registry → the device accepted now. Every case starts
//! open and closes **one** step, then two at once to show which one speaks.

use super::*;

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as Seq};

use crate::data::perri_current_pr::BUILTIN_PERRI_TAG;
use crate::data::perri_decisions::post::EngineConfig;
use crate::data::perri_decisions::{DecisionStore, Engine};
use crate::ipc::act::acceptances::AcceptanceStore;
use crate::ipc::act::perri::PerriGate;
use crate::ipc::act::proof::testing::TestKey;
use crate::ipc::act::proof::{key_id, PublicKey};
use crate::ipc::act::{ActRefusal, ActRosterEntry};
use crate::ipc::device_perri::DevicePerriSwitch;
use crate::ipc::devices::DeviceKind;
use crate::ipc::session_manager::SessionRestrictions;
use crate::perri_run::{
    DenyCounter, PerriRunConfig, PerriRunHost, PerriRunner, Preflight, RunnerDeps, SessionSignal,
};

const DEVICE: &str = "dev-1";
const OTHER_DEVICE: &str = "dev-2";

/// A run host no case starts a run on.
struct NoHost;

impl PerriRunHost for NoHost {
    fn spawn(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &Path,
        _: &SessionRestrictions,
    ) -> Result<(), String> {
        Err("no runs here".into())
    }
    fn signals(&self, _: &str) -> Option<tokio::sync::mpsc::UnboundedReceiver<SessionSignal>> {
        None
    }
    fn send(&self, _: &str, _: &str) -> Result<(), String> {
        Err("no runs here".into())
    }
    fn stop(&self, _: &str) {}
}

/// `[agents.perri]` on or off.
struct Enabled(AtomicBool);

#[async_trait::async_trait]
impl Preflight for Enabled {
    fn perri_enabled(&self) -> bool {
        self.0.load(Seq::SeqCst)
    }
    fn posture_critical(&self) -> bool {
        false
    }
    async fn github_reachable(&self) -> bool {
        true
    }
}

/// One way the satellite can stand; `open()` is every step open.
#[derive(Clone, Copy)]
struct Setup {
    egress: Option<Egress>,
    switch_on: bool,
    perri_wired: bool,
    perri_enabled: bool,
    tags_given: bool,
    perri_sensitive: bool,
    accepted: bool,
    listed: bool,
}

impl Setup {
    fn open() -> Self {
        Self {
            egress: Some(Egress::Personal),
            switch_on: true,
            perri_wired: true,
            perri_enabled: true,
            tags_given: true,
            perri_sensitive: false,
            accepted: true,
            listed: true,
        }
    }
}

struct Built {
    relay: Arc<UplinkRelay>,
    _dir: tempfile::TempDir,
}

fn build(s: Setup) -> Built {
    let dir = tempfile::tempdir().unwrap();
    let relay = UplinkRelay::new(SatelliteAdmin::Full);
    if let Some(egress) = s.egress {
        relay.set_uplink_facts(UplinkFacts::new(egress, false, vec![]));
    }
    let switch = Arc::new(DevicePerriSwitch::default());
    switch.configure(s.switch_on, None);
    relay.use_perri_switch(switch);
    if s.perri_wired {
        let engine = Engine::new(
            Arc::new(DecisionStore::in_memory("studio")),
            EngineConfig::new("http://127.0.0.1:9".into(), Arc::new(|| None), None),
        );
        let (_tx, queue) = tokio::sync::watch::channel(None);
        relay.use_perri_runner(PerriRunner::open(RunnerDeps {
            host: Arc::new(NoHost),
            preflight: Arc::new(Enabled(AtomicBool::new(s.perri_enabled))),
            engine,
            queue,
            state_root: dir.path().join("state"),
            scratch_root: Some(dir.path().join("scratch")),
            projects_dir: None,
            config: PerriRunConfig::default(),
            denials: Arc::new(DenyCounter::default()),
        }));
    }
    if s.tags_given {
        let tags = SensitiveTags::in_memory();
        if s.perri_sensitive {
            tags.mark_tag(BUILTIN_PERRI_TAG);
        }
        relay.use_perri_tags(tags);
    }
    relay.enable_acceptances(AcceptanceStore::load(dir.path().join("acc.json")).unwrap());
    let key: PublicKey = TestKey::new().public();
    let seq = AtomicU64::new(1);
    let roster = |listed: bool| {
        let devices = if listed {
            vec![ActRosterEntry {
                device_id: DEVICE.into(),
                name: "Sample iPhone".into(),
                kind: DeviceKind::Iphone,
                public_key: key.to_b64(),
                key_id: key_id(&key),
            }]
        } else {
            vec![]
        };
        relay.from_primary(ServerMsg::DeviceActRoster {
            boot: "boot".into(),
            seq: seq.fetch_add(1, Seq::SeqCst),
            devices,
        });
    };
    roster(true);
    if s.accepted {
        relay.accept_device(DEVICE, &key_id(&key), true).unwrap();
    }
    if !s.listed {
        // The primary's latest roster no longer lists it.
        roster(false);
    }
    Built { relay, _dir: dir }
}

fn gate(s: Setup) -> PerriGate {
    let b = build(s);
    device_perri_gate(&b.relay, DEVICE)
}

#[tokio::test]
async fn every_step_open_lets_the_device_in() {
    assert_eq!(gate(Setup::open()), PerriGate::Open);
    assert_eq!(PerriGate::Open.refusal(), None);
}

#[tokio::test]
async fn each_step_closed_alone_gives_its_own_refusal() {
    let cases: Vec<(&str, Setup, PerriGate, ActRefusal)> = vec![
        (
            "a work host",
            Setup {
                egress: Some(Egress::Work),
                ..Setup::open()
            },
            PerriGate::NotPersonal,
            ActRefusal::EgressMetadata,
        ),
        (
            "no uplink facts yet",
            Setup {
                egress: None,
                ..Setup::open()
            },
            PerriGate::NotPersonal,
            ActRefusal::EgressMetadata,
        ),
        (
            "the switch off",
            Setup {
                switch_on: false,
                ..Setup::open()
            },
            PerriGate::SwitchedOff,
            ActRefusal::PerriOff,
        ),
        (
            "Perri not wired here",
            Setup {
                perri_wired: false,
                ..Setup::open()
            },
            PerriGate::Unavailable,
            ActRefusal::PerriUnavailable,
        ),
        (
            "[agents.perri] off",
            Setup {
                perri_enabled: false,
                ..Setup::open()
            },
            PerriGate::Unavailable,
            ActRefusal::PerriUnavailable,
        ),
        (
            "Perri's focus sensitive",
            Setup {
                perri_sensitive: true,
                ..Setup::open()
            },
            PerriGate::FocusClosed,
            ActRefusal::FocusClosed,
        ),
        (
            "no raw registry to ask",
            Setup {
                tags_given: false,
                ..Setup::open()
            },
            PerriGate::FocusClosed,
            ActRefusal::FocusClosed,
        ),
        (
            "the device never accepted",
            Setup {
                accepted: false,
                ..Setup::open()
            },
            PerriGate::NotAccepted,
            ActRefusal::NotAccepted,
        ),
        (
            "the device no longer on the primary's roster",
            Setup {
                listed: false,
                ..Setup::open()
            },
            PerriGate::NotAccepted,
            ActRefusal::NotAccepted,
        ),
    ];
    for (name, setup, want, refusal) in cases {
        let got = gate(setup);
        assert_eq!(got, want, "{name}");
        assert_eq!(got.refusal(), Some(refusal), "{name}");
    }
}

#[tokio::test]
async fn an_earlier_step_speaks_before_a_later_one() {
    let all_closed = Setup {
        egress: Some(Egress::Work),
        switch_on: false,
        perri_wired: true,
        perri_enabled: false,
        tags_given: true,
        perri_sensitive: true,
        accepted: false,
        listed: true,
    };
    assert_eq!(gate(all_closed), PerriGate::NotPersonal);
    let s = Setup {
        egress: Some(Egress::Personal),
        ..all_closed
    };
    assert_eq!(gate(s), PerriGate::SwitchedOff);
    let s = Setup {
        switch_on: true,
        ..s
    };
    assert_eq!(gate(s), PerriGate::Unavailable);
    let s = Setup {
        perri_enabled: true,
        ..s
    };
    assert_eq!(gate(s), PerriGate::FocusClosed);
    let s = Setup {
        perri_sensitive: false,
        ..s
    };
    assert_eq!(gate(s), PerriGate::NotAccepted);
    let s = Setup {
        accepted: true,
        ..s
    };
    assert_eq!(gate(s), PerriGate::Open);
}

#[tokio::test]
async fn the_gate_is_per_device() {
    let b = build(Setup::open());
    assert_eq!(device_perri_gate(&b.relay, DEVICE), PerriGate::Open);
    assert_eq!(
        device_perri_gate(&b.relay, OTHER_DEVICE),
        PerriGate::NotAccepted
    );
}
