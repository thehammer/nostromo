//! The Mac app's side of device sharing: the three verbs, the state frame, the
//! config file the setting lives in, and the two uplink behaviours the state
//! frame has to agree with (built-ins are never published; a refusal says why).
//!
//! The rule itself is `device_sharing_tests.rs`; the registry's persistence is
//! `peer/sharing_tests.rs`. Here a real `SharingHub` runs over a real
//! `SessionManager` and registry, with an `UplinkRelay` standing in for the
//! uplink, and every assertion is on what an operator app is told or what the
//! files say.

// This whole file is test code (`sharing_hub.rs` includes it under its own
// `#[cfg(test)]`), so AP1's scan for `PeerTrust::OperatorApp` constructions
// (`peer_verify`'s tests) must read it as test code: the verbs are tried here
// as the verified operator app, which is what they are for.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{TimeZone, Utc};
use serde_json::{json, Value};
use tokio::sync::mpsc;

use crate::config::{Config, DeviceSharingConfig};
use crate::ipc::device_sharing::{
    AccessWire, ActionWire, AvailableWire, BlockerCode, DeviceSharingStateWire, HealthWire,
    MarkCode, MarkReason, SessionSharingWire, SharedKind, SharingAction, SharingGesture,
    SharingSetting,
};
use crate::ipc::devices::{DeviceKind, Egress, SatelliteAdmin};
use crate::ipc::peer::{PeerTrust, RegistryWriter, SensitiveTags};
use crate::ipc::protocol::{AttachRefusal, ClientMsg, FocusMeta, ServerMsg};
use crate::ipc::sharing_hub::{write_config_keys, SharingHub};
use crate::ipc::uplink::{Forwarder, UplinkFacts, UplinkRelay};
use crate::ipc::uplink_wire::UplinkFrame;
use crate::ipc::SessionManager;
use crate::terminal::audit::AuditLog;

// ── fixtures ─────────────────────────────────────────────────────────────────

type LocalTx = mpsc::UnboundedSender<ServerMsg>;

fn t(secs: i64) -> chrono::DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + secs, 0).unwrap()
}

fn on() -> SharingSetting {
    SharingSetting {
        share_sessions_with_devices: true,
        ..SharingSetting::default()
    }
}

fn focus(tag: &str, agent: &str, path: Option<&str>) -> FocusMeta {
    serde_json::from_value(json!({
        "tag": tag,
        "display_name": format!("Name of {tag}"),
        "agent_name": agent,
        "is_built_in": false,
        "project_path": path,
    }))
    .unwrap()
}

struct H {
    dir: tempfile::TempDir,
    mgr: Arc<Mutex<SessionManager>>,
    sensitive: SensitiveTags,
    hub: Arc<SharingHub>,
    tx: LocalTx,
    rx: mpsc::UnboundedReceiver<ServerMsg>,
}

impl H {
    /// A hub over a fresh daemon state with `setting` in effect, a config file
    /// path set, and no focuses.
    fn new(setting: SharingSetting) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            dir.path().join("ids.json"),
        )));
        let sensitive = mgr.lock().unwrap().sensitive_tags();
        let audit = AuditLog::open(&dir.path().join("audit").join("sharing.jsonl")).unwrap();
        sensitive.configure_sharing(
            setting,
            dir.path().join("session-sharing.json"),
            Arc::new(audit),
        );
        let hub = SharingHub::new(sensitive.clone(), Arc::clone(&mgr));
        hub.set_config_path(dir.path().join("config.toml"));
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            dir,
            mgr,
            sensitive,
            hub,
            tx,
            rx,
        }
    }

    fn config(&self) -> std::path::PathBuf {
        self.dir.path().join("config.toml")
    }

    fn set_focuses(&self, focuses: Vec<FocusMeta>) {
        self.mgr.lock().unwrap().set_focus_registry(focuses);
    }

    /// The verified operator app's frame, nonce checked.
    fn call(&self, msg: ClientMsg, relay: Option<&Arc<UplinkRelay>>) -> ServerMsg {
        self.call_as(msg, PeerTrust::OperatorApp, Some(Ok(())), relay)
            .expect("an answer")
    }

    fn call_as(
        &self,
        msg: ClientMsg,
        trust: PeerTrust,
        check: Option<Result<(), String>>,
        relay: Option<&Arc<UplinkRelay>>,
    ) -> Option<ServerMsg> {
        self.hub
            .reply(&msg, trust, check, relay, "conn-1", &self.tx)
    }

    fn state(&self, relay: Option<&Arc<UplinkRelay>>) -> DeviceSharingStateWire {
        self.hub.state(relay.map(|r| &**r))
    }

    fn audit(&self, name: &str) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("audit").join("sharing.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|e| e["event"] == name)
            .collect()
    }

    fn setting(&self) -> SharingSetting {
        self.sensitive.sharing_setting()
    }
}

fn set(share: bool, also: bool, gesture: Option<SharingGesture>) -> ClientMsg {
    ClientMsg::DeviceSharingSet {
        request_id: "r-set".into(),
        share_sessions_with_devices: share,
        also_share_remote_shell_sessions: also,
        gesture,
        operator_nonce: None,
    }
}

fn session(tag: &str, action: SharingAction, gesture: Option<SharingGesture>) -> ClientMsg {
    ClientMsg::SessionSharingSet {
        request_id: "r-session".into(),
        tag: tag.into(),
        action,
        gesture,
        operator_nonce: None,
    }
}

const CLICK: Option<SharingGesture> = Some(SharingGesture::Click);

fn outcome(m: &ServerMsg) -> (bool, Option<String>) {
    match m {
        ServerMsg::DeviceSharingResult { ok, code, .. } => (*ok, code.clone()),
        other => panic!("expected a device_sharing_result, got {other:?}"),
    }
}

fn refused_with(m: &ServerMsg, code: &str) {
    assert_eq!(outcome(m), (false, Some(code.to_string())), "{m:?}");
}

fn accepted(m: &ServerMsg) {
    assert_eq!(outcome(m), (true, None), "{m:?}");
}

/// A relay as a personal satellite's uplink would have it: facts set, and up.
fn relay_with(
    egress: Egress,
    share_transcripts: bool,
    phi: &[&str],
) -> (Arc<UplinkRelay>, mpsc::Receiver<UplinkFrame>) {
    let relay = UplinkRelay::new(SatelliteAdmin::Full);
    relay.set_uplink_facts(UplinkFacts {
        egress,
        share_transcripts,
        phi_repos: phi.iter().map(|s| s.to_string()).collect(),
    });
    let (up_tx, up_rx) = mpsc::channel(8);
    relay.set_up(Some(up_tx));
    (relay, up_rx)
}

fn personal() -> (Arc<UplinkRelay>, mpsc::Receiver<UplinkFrame>) {
    relay_with(
        Egress::Personal,
        true,
        &["admin-portal", "referral-monitor"],
    )
}

/// Give the relay an acceptance store with one accepted Act device.
fn accept_a_device(relay: &UplinkRelay, dir: &Path) {
    use crate::ipc::act::acceptances::AcceptanceStore;
    use crate::ipc::act::proof::{key_id, testing::TestKey};
    use crate::ipc::act::ActRosterEntry;
    let key = TestKey::new().public();
    let mut store = AcceptanceStore::load(dir.join("acceptances.json")).unwrap();
    store
        .apply_roster(
            "boot",
            1,
            &[ActRosterEntry {
                device_id: "phone-1".into(),
                name: "Phone".into(),
                kind: DeviceKind::Iphone,
                public_key: key.to_b64(),
                key_id: key_id(&key),
            }],
        )
        .unwrap();
    store
        .accept("phone-1", &key_id(&key), "me@mac", Utc::now())
        .unwrap();
    relay.enable_acceptances(store);
}

fn row<'a>(state: &'a DeviceSharingStateWire, tag: &str) -> &'a SessionSharingWire {
    state
        .sessions
        .iter()
        .find(|s| s.tag == tag)
        .unwrap_or_else(|| {
            panic!(
                "no row for {tag} in {:?}",
                state.sessions.iter().map(|s| &s.tag).collect::<Vec<_>>()
            )
        })
}

fn blocker_codes(r: &SessionSharingWire) -> Vec<BlockerCode> {
    r.blockers.iter().map(|b| b.code).collect()
}

fn failing_writer(failing: Arc<AtomicBool>) -> RegistryWriter {
    Arc::new(move |path, bytes| {
        if failing.load(Ordering::SeqCst) {
            Err(std::io::Error::other("disk full"))
        } else {
            std::fs::write(path, bytes)
        }
    })
}

// ── who may use a verb ───────────────────────────────────────────────────────

#[test]
fn a_local_process_that_is_not_the_operator_app_is_refused_every_verb_and_changes_nothing() {
    let h = H::new(SharingSetting::default());
    h.set_focuses(vec![focus("cody-1", "cody", Some("/code/blog"))]);
    let (relay, _up) = personal();
    for msg in [
        ClientMsg::DeviceSharingGet {
            operator_nonce: None,
        },
        set(true, true, CLICK),
        session("cody-1", SharingAction::Keep, None),
        session("cody-1", SharingAction::Share, CLICK),
    ] {
        let answer = h
            .call_as(msg.clone(), PeerTrust::LocalOther, None, Some(&relay))
            .expect("a local peer is answered");
        refused_with(&answer, "not_operator_app");
        // The app claim without a passing nonce check is no better.
        let answer = h
            .call_as(
                msg,
                PeerTrust::OperatorApp,
                Some(Err("bad nonce".into())),
                Some(&relay),
            )
            .expect("answered");
        refused_with(&answer, "not_operator_app");
        let answer = h
            .call_as(
                ClientMsg::DeviceSharingGet {
                    operator_nonce: None,
                },
                PeerTrust::OperatorApp,
                None,
                Some(&relay),
            )
            .expect("answered");
        refused_with(&answer, "not_operator_app");
    }
    assert_eq!(h.setting(), SharingSetting::default());
    assert!(!h.config().exists(), "no config was written");
    assert!(h.sensitive.sharing_view("cody-1", "cody").kept_at.is_none());
    assert!(
        !h.audit("share_refused").is_empty(),
        "the refusals are audited"
    );
}

#[test]
fn a_network_peer_gets_no_answer_from_the_hub_and_the_verbs_are_refused_for_the_network() {
    let h = H::new(SharingSetting::default());
    h.set_focuses(vec![focus("cody-1", "cody", None)]);
    for trust in [
        PeerTrust::Tcp,
        PeerTrust::Paired,
        PeerTrust::Routed,
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Full,
        },
    ] {
        for msg in [
            ClientMsg::DeviceSharingGet {
                operator_nonce: None,
            },
            set(true, true, CLICK),
            session("cody-1", SharingAction::Keep, None),
        ] {
            assert!(
                h.call_as(msg.clone(), trust, Some(Ok(())), None).is_none(),
                "{trust:?} {msg:?}"
            );
            assert!(
                crate::ipc::peer::refused_for_network(&msg),
                "{msg:?} must be refused for a network peer"
            );
        }
    }
    assert_eq!(h.setting(), SharingSetting::default());
}

// ── the setting ──────────────────────────────────────────────────────────────

#[test]
fn turning_the_setting_on_without_a_gesture_is_refused_and_changes_nothing() {
    let h = H::new(SharingSetting::default());
    let (relay, _up) = personal();
    refused_with(
        &h.call(set(true, false, None), Some(&relay)),
        "gesture_required",
    );
    assert_eq!(h.setting(), SharingSetting::default());
    assert!(!h.config().exists());
}

#[test]
fn turning_the_remote_shell_sub_option_on_without_a_gesture_is_refused() {
    let h = H::new(on());
    let (relay, _up) = personal();
    refused_with(
        &h.call(set(true, true, None), Some(&relay)),
        "gesture_required",
    );
    assert!(!h.setting().also_share_remote_shell_sessions);
    // Even while the main key is off: the sub-option on is a loosening.
    let h = H::new(SharingSetting::default());
    refused_with(
        &h.call(set(false, true, None), Some(&relay)),
        "gesture_required",
    );
}

#[test]
fn a_loosening_with_a_gesture_is_applied_written_to_the_config_and_audited() {
    for gesture in [
        SharingGesture::Click,
        SharingGesture::Key,
        SharingGesture::Voiceover,
    ] {
        let h = H::new(SharingSetting::default());
        let (relay, _up) = personal();
        accepted(&h.call(set(true, true, Some(gesture)), Some(&relay)));

        let now = h.setting();
        assert!(now.share_sessions_with_devices && now.also_share_remote_shell_sessions);
        let on_disk: Config =
            toml::from_str(&std::fs::read_to_string(h.config()).unwrap()).unwrap();
        assert!(on_disk.device_sharing.share_sessions_with_devices);
        assert!(on_disk.device_sharing.also_share_remote_shell_sessions);

        let events = h.audit("setting_changed");
        let ours = events
            .iter()
            .find(|e| e["via"] == "app")
            .unwrap_or_else(|| panic!("no app-made change audited: {events:?}"));
        assert_eq!(ours["share_sessions_with_devices"], true);
        assert_eq!(ours["also_share_remote_shell_sessions"], true);
        assert_eq!(
            ours["gesture"],
            serde_json::to_value(gesture).unwrap(),
            "the gesture is audited"
        );
    }
}

#[test]
fn turning_either_key_off_needs_no_gesture_and_no_uplink() {
    let h = H::new(SharingSetting {
        share_sessions_with_devices: true,
        also_share_remote_shell_sessions: true,
        also_share_unreasoned_marks: false,
    });
    accepted(&h.call(set(true, false, None), None));
    assert!(!h.setting().also_share_remote_shell_sessions);
    accepted(&h.call(set(false, false, None), None));
    assert!(!h.setting().share_sessions_with_devices);
    let on_disk: Config = toml::from_str(&std::fs::read_to_string(h.config()).unwrap()).unwrap();
    assert!(!on_disk.device_sharing.share_sessions_with_devices);
}

#[test]
fn setting_a_key_to_the_value_it_already_has_is_not_a_loosening() {
    let h = H::new(on());
    accepted(&h.call(set(true, false, None), None));
    assert!(h.setting().share_sessions_with_devices);
}

#[test]
fn a_loosening_is_refused_when_there_is_no_uplink_or_the_host_is_a_work_host() {
    let h = H::new(SharingSetting::default());
    refused_with(&h.call(set(true, false, CLICK), None), "no_uplink");

    // A relay whose uplink never published its facts is no uplink either.
    let bare = UplinkRelay::new(SatelliteAdmin::Full);
    refused_with(&h.call(set(true, false, CLICK), Some(&bare)), "no_uplink");

    let (work, _up) = relay_with(Egress::Work, true, &[]);
    refused_with(&h.call(set(true, false, CLICK), Some(&work)), "work_egress");
    assert_eq!(h.setting(), SharingSetting::default());
    assert!(!h.config().exists());
}

#[test]
fn a_loosening_whose_config_cannot_be_written_is_refused_and_not_applied() {
    let h = H::new(SharingSetting::default());
    let (relay, _up) = personal();
    // A directory where the config file should be: reading it fails.
    std::fs::create_dir_all(h.config()).unwrap();
    refused_with(&h.call(set(true, false, CLICK), Some(&relay)), "not_saved");
    assert_eq!(h.setting(), SharingSetting::default());
}

#[test]
fn a_loosening_with_no_config_path_is_refused_as_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        dir.path().join("ids.json"),
    )));
    let hub = SharingHub::new(mgr.lock().unwrap().sensitive_tags(), Arc::clone(&mgr));
    let (tx, _rx) = mpsc::unbounded_channel();
    let (relay, _up) = personal();
    let answer = hub
        .reply(
            &set(true, false, CLICK),
            PeerTrust::OperatorApp,
            Some(Ok(())),
            Some(&relay),
            "c",
            &tx,
        )
        .unwrap();
    refused_with(&answer, "sharing_unavailable");
}

#[test]
fn a_tightening_whose_config_cannot_be_written_is_applied_and_reports_not_saved() {
    let h = H::new(on());
    std::fs::create_dir_all(h.config()).unwrap();
    refused_with(&h.call(set(false, false, None), None), "not_saved");
    assert!(
        !h.setting().share_sessions_with_devices,
        "turning sharing off is never held back by a disk"
    );
}

// ── one session ──────────────────────────────────────────────────────────────

fn two_sessions(h: &H) {
    h.set_focuses(vec![
        focus("cody-open", "cody", Some("/code/blog")),
        focus("cody-held", "cody", Some("/code/blog")),
    ]);
    h.sensitive.mark_tag_for(
        "cody-held",
        MarkReason::remote_shell(Some("production".into()), t(0)),
    );
}

#[test]
fn keep_needs_no_gesture_and_no_uplink_and_withholds_the_session() {
    let h = H::new(on());
    two_sessions(&h);
    accepted(&h.call(session("cody-open", SharingAction::Keep, None), None));

    let view = h.sensitive.sharing_view("cody-open", "cody");
    assert!(view.access.withheld);
    assert!(view.kept_at.is_some());
    let events = h.audit("session_kept");
    assert_eq!(events.len(), 1);
}

#[test]
fn keep_whose_save_fails_is_applied_and_reports_not_saved() {
    let h = H::new(on());
    two_sessions(&h);
    let failing = Arc::new(AtomicBool::new(true));
    h.sensitive.set_choices_writer(failing_writer(failing));
    refused_with(
        &h.call(session("cody-open", SharingAction::Keep, None), None),
        "not_saved",
    );
    assert!(
        h.sensitive
            .sharing_view("cody-open", "cody")
            .access
            .withheld,
        "the keep is in force although it was not saved"
    );
}

#[test]
fn an_unknown_tag_is_refused_for_share_and_keep() {
    let h = H::new(on());
    two_sessions(&h);
    let (relay, _up) = personal();
    refused_with(
        &h.call(
            session("no-such-focus", SharingAction::Keep, None),
            Some(&relay),
        ),
        "unknown_focus",
    );
    refused_with(
        &h.call(
            session("no-such-focus", SharingAction::Share, CLICK),
            Some(&relay),
        ),
        "unknown_focus",
    );
    assert!(h.audit("session_kept").is_empty());
}

#[test]
fn share_without_a_gesture_is_refused() {
    let h = H::new(SharingSetting::default());
    two_sessions(&h);
    let (relay, _up) = personal();
    refused_with(
        &h.call(
            session("cody-held", SharingAction::Share, None),
            Some(&relay),
        ),
        "gesture_required",
    );
    assert!(
        h.sensitive
            .sharing_view("cody-held", "cody")
            .access
            .withheld
    );
}

#[test]
fn share_is_refused_without_an_uplink_and_on_a_work_host() {
    let h = H::new(SharingSetting::default());
    two_sessions(&h);
    refused_with(
        &h.call(session("cody-held", SharingAction::Share, CLICK), None),
        "no_uplink",
    );
    let (work, _up) = relay_with(Egress::Work, true, &[]);
    refused_with(
        &h.call(
            session("cody-held", SharingAction::Share, CLICK),
            Some(&work),
        ),
        "work_egress",
    );
    assert!(
        h.sensitive
            .sharing_view("cody-held", "cody")
            .access
            .withheld
    );
}

#[test]
fn share_opens_a_held_session_and_audits_what_it_overrode_under_the_opaque_id() {
    let h = H::new(on());
    two_sessions(&h);
    let (relay, _up) = personal();
    let before = h.state(Some(&relay));
    assert_eq!(row(&before, "cody-held").access, AccessWire::MacOnly);
    assert_eq!(row(&before, "cody-held").action, ActionWire::Share);

    accepted(&h.call(
        session("cody-held", SharingAction::Share, CLICK),
        Some(&relay),
    ));

    let after = h.state(Some(&relay));
    let shared = row(&after, "cody-held");
    assert_ne!(shared.access, AccessWire::MacOnly);
    assert_eq!(shared.shared, SharedKind::ByYou);
    assert!(shared.shared_at.is_some());
    assert_eq!(
        shared.action,
        ActionWire::Keep,
        "an open session can be kept again"
    );

    let events = h.audit("session_shared");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["overridden"], json!(["remote_shell"]));
    assert_eq!(events[0]["gesture"], "click");
    assert_ne!(
        events[0]["tag"], "cody-held",
        "a sensitive session is audited by its opaque id"
    );
    assert!(events[0]["tag"].as_str().unwrap().starts_with("focus-"));
}

#[test]
fn share_on_a_session_that_is_already_open_answers_ok_and_records_nothing() {
    let h = H::new(on());
    two_sessions(&h);
    let (relay, _up) = personal();
    accepted(&h.call(
        session("cody-open", SharingAction::Share, CLICK),
        Some(&relay),
    ));
    assert!(h.audit("session_shared").is_empty());
    assert_eq!(
        h.sensitive.sharing_view("cody-open", "cody").access.shared,
        SharedKind::None
    );
}

#[test]
fn share_is_not_overridable_for_a_protected_repo_a_built_in_or_a_host_that_shares_nothing() {
    let h = H::new(on());
    h.set_focuses(vec![
        focus("cody-phi", "cody", Some("/code/admin-portal-feat-x")),
        focus("mother", "mother", None),
        focus("cody-ok", "cody", Some("/code/blog")),
    ]);
    let (relay, _up) = personal();
    for tag in ["cody-phi", "mother"] {
        refused_with(
            &h.call(session(tag, SharingAction::Share, CLICK), Some(&relay)),
            "not_overridable",
        );
    }
    // A host that shares no transcripts: nothing can be overridden.
    h.sensitive
        .mark_tag_for("cody-ok", MarkReason::remote_shell(None, t(0)));
    let (silent, _up2) = relay_with(Egress::Personal, false, &[]);
    refused_with(
        &h.call(
            session("cody-ok", SharingAction::Share, CLICK),
            Some(&silent),
        ),
        "not_overridable",
    );
    for tag in ["cody-phi", "mother", "cody-ok"] {
        assert_eq!(
            h.sensitive.sharing_view(tag, "cody").access.shared,
            SharedKind::None,
            "{tag} must not have been shared"
        );
    }
    assert!(h.audit("session_shared").is_empty());
    let refusals = h.audit("share_refused");
    assert!(
        refusals.iter().all(|e| e["code"] == "not_overridable"),
        "{refusals:?}"
    );
    assert_eq!(refusals.len(), 3);
}

#[test]
fn share_is_not_overridable_while_the_sharing_choices_are_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("session-sharing.json"), b"corrupt").unwrap();
    let mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
        dir.path().join("ids.json"),
    )));
    let sensitive = mgr.lock().unwrap().sensitive_tags();
    sensitive.configure_sharing(
        on(),
        dir.path().join("session-sharing.json"),
        Arc::new(AuditLog::disabled()),
    );
    let hub = SharingHub::new(sensitive.clone(), Arc::clone(&mgr));
    mgr.lock()
        .unwrap()
        .set_focus_registry(vec![focus("cody-1", "cody", Some("/code/blog"))]);
    let (relay, _up) = personal();
    let (tx, _rx) = mpsc::unbounded_channel();
    let answer = hub
        .reply(
            &session("cody-1", SharingAction::Share, CLICK),
            PeerTrust::OperatorApp,
            Some(Ok(())),
            Some(&relay),
            "c",
            &tx,
        )
        .unwrap();
    refused_with(&answer, "not_overridable");
    let state = hub.state(Some(&relay));
    assert_eq!(state.health, HealthWire::SharingChoicesUnreadable);
    assert_eq!(row(&state, "cody-1").access, AccessWire::MacOnly);
}

#[test]
fn share_whose_save_fails_is_refused_as_not_saved_and_not_applied() {
    let h = H::new(SharingSetting::default());
    two_sessions(&h);
    let (relay, _up) = personal();
    let failing = Arc::new(AtomicBool::new(true));
    h.sensitive.set_choices_writer(failing_writer(failing));
    refused_with(
        &h.call(
            session("cody-held", SharingAction::Share, CLICK),
            Some(&relay),
        ),
        "not_saved",
    );
    assert!(
        h.sensitive
            .sharing_view("cody-held", "cody")
            .access
            .withheld
    );
    assert!(h.audit("session_shared").is_empty());
    assert_eq!(h.state(Some(&relay)).health, HealthWire::NotSaved);
}

// ── the state frame ──────────────────────────────────────────────────────────

fn every_kind_of_focus(h: &H) {
    h.set_focuses(vec![
        focus("cody-open", "cody", Some("/code/blog")),
        focus("cody-held", "cody", Some("/code/blog")),
        focus("cody-phi", "cody", Some("/code/admin-portal-feat-x")),
        focus("fred", "fred", None),
        focus("teri", "teri", None),
        focus("mother", "mother", None),
        focus("perri", "perri", None),
        focus("huey", "huey", None),
        focus("teri-picks", "claude", None),
        focus("review-9", "teri:teri", Some("/code/blog")),
    ]);
    h.sensitive.mark_tag_for(
        "cody-held",
        MarkReason::remote_shell(Some("production".into()), t(0)),
    );
}

#[test]
fn the_state_lists_every_session_but_the_built_ins_sorted_by_tag() {
    let h = H::new(SharingSetting::default());
    every_kind_of_focus(&h);
    let (relay, _up) = personal();
    let state = h.state(Some(&relay));
    let tags: Vec<&str> = state.sessions.iter().map(|s| s.tag.as_str()).collect();
    assert_eq!(tags, ["cody-held", "cody-open", "cody-phi"]);
}

#[test]
fn a_held_session_is_mac_only_with_its_reasons_and_can_be_shared() {
    let h = H::new(on());
    every_kind_of_focus(&h);
    let (relay, _up) = personal();
    let state = h.state(Some(&relay));
    let r = row(&state, "cody-held");
    assert_eq!(r.access, AccessWire::MacOnly);
    assert_eq!(r.action, ActionWire::Share);
    assert_eq!(blocker_codes(r), [BlockerCode::RemoteShell]);
    assert_eq!(r.blockers[0].env.as_deref(), Some("production"));
    assert_eq!(r.marks.len(), 1);
    assert_eq!(r.marks[0].code, "remote_shell");
    assert_eq!(r.marks[0].env.as_deref(), Some("production"));
    assert_eq!(r.shared, SharedKind::None);
    assert!(
        r.send_blockers.is_empty(),
        "send blockers describe an open session only"
    );
}

#[test]
fn marks_are_one_per_code_the_latest_of_each() {
    let h = H::new(on());
    every_kind_of_focus(&h);
    h.sensitive.mark_tag_for(
        "cody-held",
        MarkReason::remote_shell(Some("staging".into()), t(500)),
    );
    h.sensitive
        .mark_tag_for("cody-held", MarkReason::new(MarkCode::WorkItem, t(600)));
    let state = h.state(None);
    let r = row(&state, "cody-held");
    let codes: Vec<&str> = r.marks.iter().map(|m| m.code.as_str()).collect();
    assert_eq!(codes, ["remote_shell", "work_item"]);
    assert_eq!(r.marks[0].env.as_deref(), Some("staging"));
    assert_eq!(r.marks[0].at, t(500));
}

#[test]
fn a_protected_repo_is_mac_only_with_no_action() {
    let h = H::new(on());
    every_kind_of_focus(&h);
    let (relay, _up) = personal();
    let state = h.state(Some(&relay));
    let r = row(&state, "cody-phi");
    assert_eq!(r.access, AccessWire::MacOnly);
    assert_eq!(r.action, ActionWire::None);
    assert_eq!(blocker_codes(r), [BlockerCode::ProtectedRepo]);
    assert_eq!(r.blockers[0].repo.as_deref(), Some("admin-portal"));
}

#[test]
fn a_host_that_shares_no_transcripts_makes_every_session_mac_only_with_no_action() {
    let h = H::new(on());
    every_kind_of_focus(&h);
    let (relay, _up) = relay_with(Egress::Personal, false, &[]);
    let state = h.state(Some(&relay));
    for r in &state.sessions {
        assert_eq!(r.access, AccessWire::MacOnly, "{}", r.tag);
        assert!(
            blocker_codes(r).contains(&BlockerCode::HostNotSharing),
            "{}",
            r.tag
        );
    }
    assert_eq!(row(&state, "cody-open").action, ActionWire::None);
    // Not shareable: Share cannot override the host's own setting.
    assert_eq!(row(&state, "cody-held").action, ActionWire::None);
}

#[test]
fn a_work_host_makes_every_session_mac_only_and_says_so() {
    let h = H::new(on());
    every_kind_of_focus(&h);
    let (relay, _up) = relay_with(Egress::Work, true, &[]);
    let state = h.state(Some(&relay));
    assert_eq!(state.available, AvailableWire::WorkEgress);
    for r in &state.sessions {
        assert_eq!(r.access, AccessWire::MacOnly, "{}", r.tag);
        assert!(
            blocker_codes(r).contains(&BlockerCode::WorkEgress),
            "{}",
            r.tag
        );
        assert_eq!(r.action, ActionWire::None, "{}", r.tag);
    }
}

#[test]
fn availability_follows_the_uplink() {
    let h = H::new(on());
    every_kind_of_focus(&h);
    assert_eq!(h.state(None).available, AvailableWire::NoUplink);
    let bare = UplinkRelay::new(SatelliteAdmin::Full);
    assert_eq!(h.state(Some(&bare)).available, AvailableWire::NoUplink);
    let (relay, _up) = personal();
    let state = h.state(Some(&relay));
    assert_eq!(state.available, AvailableWire::Yes);
    assert!(state.uplink_connected);
    relay.set_up(None);
    assert!(!h.state(Some(&relay)).uplink_connected);
}

#[test]
fn an_open_session_can_be_sent_to_only_with_an_accepted_device_and_the_switch_on() {
    let h = H::new(SharingSetting::default());
    every_kind_of_focus(&h);
    let (relay, _up) = personal();

    // No store, no accepted device.
    let state = h.state(Some(&relay));
    let r = row(&state, "cody-open");
    assert_eq!(r.access, AccessWire::Read);
    assert_eq!(r.send_blockers, ["no_device_accepted"]);
    assert_eq!(r.action, ActionWire::Keep);
    assert!(r.blockers.is_empty());

    // An accepted device: Send.
    accept_a_device(&relay, h.dir.path());
    let state = h.state(Some(&relay));
    let r = row(&state, "cody-open");
    assert_eq!(r.access, AccessWire::Send);
    assert!(r.send_blockers.is_empty());

    // The Mac's switch for that focus is off: Read again, and it says why.
    relay.set_focus_gate("cody-open", false).unwrap();
    let state = h.state(Some(&relay));
    let r = row(&state, "cody-open");
    assert_eq!(r.access, AccessWire::Read);
    assert_eq!(r.send_blockers, ["focus_switch_off"]);
    // Other sessions are unaffected.
    assert_eq!(row(&state, "cody-held").access, AccessWire::MacOnly);
}

#[test]
fn both_send_blockers_are_listed_in_order() {
    use crate::ipc::act::acceptances::AcceptanceStore;
    let h = H::new(SharingSetting::default());
    every_kind_of_focus(&h);
    let (relay, _up) = personal();
    relay.enable_acceptances(AcceptanceStore::load(h.dir.path().join("acc.json")).unwrap());
    relay.set_focus_gate("cody-open", false).unwrap();
    let state = h.state(Some(&relay));
    assert_eq!(
        row(&state, "cody-open").send_blockers,
        ["no_device_accepted", "focus_switch_off"]
    );
}

#[test]
fn a_kept_session_shows_when_and_can_be_shared_again() {
    let h = H::new(on());
    every_kind_of_focus(&h);
    let (relay, _up) = personal();
    accepted(&h.call(
        session("cody-open", SharingAction::Keep, None),
        Some(&relay),
    ));
    let state = h.state(Some(&relay));
    let r = row(&state, "cody-open");
    assert_eq!(r.access, AccessWire::MacOnly);
    assert_eq!(blocker_codes(r), [BlockerCode::KeptByYou]);
    assert!(r.kept_at.is_some());
    assert_eq!(r.action, ActionWire::Share);
}

#[test]
fn a_session_open_by_default_says_so_and_can_be_kept() {
    let h = H::new(on());
    h.set_focuses(vec![focus("cody-1", "cody", Some("/code/blog"))]);
    h.sensitive
        .mark_tag_for("cody-1", MarkReason::new(MarkCode::WorkItem, t(0)));
    let (relay, _up) = personal();
    let state = h.state(Some(&relay));
    let r = row(&state, "cody-1");
    assert_ne!(r.access, AccessWire::MacOnly);
    assert_eq!(r.shared, SharedKind::ByDefault);
    assert_eq!(r.action, ActionWire::Keep);
    assert!(r.shared_at.is_none());
}

#[test]
fn a_share_is_not_reported_for_a_session_withheld_for_another_reason() {
    let h = H::new(SharingSetting::default());
    h.set_focuses(vec![focus("cody-1", "cody", Some("/code/blog"))]);
    h.sensitive
        .mark_tag_for("cody-1", MarkReason::new(MarkCode::WorkItem, t(0)));
    let (open_relay, _up) = personal();
    accepted(&h.call(
        session("cody-1", SharingAction::Share, CLICK),
        Some(&open_relay),
    ));
    assert_eq!(
        row(&h.state(Some(&open_relay)), "cody-1").shared,
        SharedKind::ByYou
    );

    // The host stops sharing transcripts: shared by you, but not open.
    let (silent, _up2) = relay_with(Egress::Personal, false, &[]);
    let state = h.state(Some(&silent));
    let r = row(&state, "cody-1");
    assert_eq!(r.access, AccessWire::MacOnly);
    assert_eq!(r.shared, SharedKind::None);
    assert!(r.shared_at.is_none());
}

#[test]
fn health_reports_a_choices_file_that_could_not_be_written() {
    let h = H::new(on());
    every_kind_of_focus(&h);
    assert_eq!(h.state(None).health, HealthWire::Ok);
    let failing = Arc::new(AtomicBool::new(true));
    h.sensitive.set_choices_writer(failing_writer(failing));
    let _ = h.call(session("cody-open", SharingAction::Keep, None), None);
    assert_eq!(h.state(None).health, HealthWire::NotSaved);
}

#[test]
fn the_state_echoes_the_setting_in_effect() {
    let h = H::new(SharingSetting {
        share_sessions_with_devices: true,
        also_share_remote_shell_sessions: false,
        also_share_unreasoned_marks: true,
    });
    let state = h.state(None);
    assert!(state.setting.share_sessions_with_devices);
    assert!(!state.setting.also_share_remote_shell_sessions);
    assert!(state.setting.also_share_unreasoned_marks);
}

#[test]
fn the_state_frame_carries_no_text_of_a_session() {
    let canary = format!("SD3CANARY-{}", uuid::Uuid::new_v4());
    let h = H::new(on());
    let mut meta = focus("cody-held", "cody", Some("/code/blog"));
    meta.label = Some(canary.clone());
    meta.session_summary = Some(canary.clone());
    meta.display_name = canary.clone();
    meta.project_name = Some(canary.clone());
    meta.project_path = Some(format!("/code/{canary}"));
    h.set_focuses(vec![meta]);
    h.sensitive.mark_tag_for(
        "cody-held",
        MarkReason::remote_shell(Some("production".into()), t(0)),
    );
    let (relay, _up) = personal();
    let frame = ServerMsg::DeviceSharingState {
        state: h.state(Some(&relay)),
    };
    let text = serde_json::to_string(&frame).unwrap();
    assert!(
        text.contains("cody-held"),
        "the frame did describe the session"
    );
    assert!(!text.contains("SD3CANARY"), "{text}");
}

#[test]
fn a_get_is_answered_with_the_state_as_a_targeted_frame() {
    let h = H::new(on());
    every_kind_of_focus(&h);
    let (relay, _up) = personal();
    match h.call(
        ClientMsg::DeviceSharingGet {
            operator_nonce: None,
        },
        Some(&relay),
    ) {
        ServerMsg::DeviceSharingState { state } => {
            assert_eq!(state, h.state(Some(&relay)));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn an_app_that_asked_for_the_state_is_sent_it_again_when_a_session_is_kept() {
    let mut h = H::new(on());
    every_kind_of_focus(&h);
    let (relay, _up) = personal();
    let relay_for_pusher = Arc::clone(&relay);
    h.hub
        .spawn_pusher(move || Some(Arc::clone(&relay_for_pusher)));
    let _ = h.call(
        ClientMsg::DeviceSharingGet {
            operator_nonce: None,
        },
        Some(&relay),
    );

    h.sensitive.keep_session("cody-open").unwrap();

    let found = tokio::time::timeout(Duration::from_secs(8), async {
        while let Some(msg) = h.rx.recv().await {
            if let ServerMsg::DeviceSharingState { state } = msg {
                if row(&state, "cody-open").kept_at.is_some() {
                    return true;
                }
            }
        }
        false
    })
    .await
    .expect("a push within 8 s");
    assert!(found);
}

// ── the config file ──────────────────────────────────────────────────────────

#[test]
fn writing_the_keys_keeps_every_other_key_and_comment() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let original = r#"# my config, hands off
mode = "primary"   # not a satellite

[uplink]
url = "wss://example.test"   # the primary

[device_sharing]
# the first one
share_sessions_with_devices = false
also_share_unreasoned_marks = true
"#;
    std::fs::write(&path, original).unwrap();

    write_config_keys(&path, true, true).unwrap();

    let after = std::fs::read_to_string(&path).unwrap();
    for kept in [
        "# my config, hands off",
        "mode = \"primary\"   # not a satellite",
        "[uplink]",
        "url = \"wss://example.test\"   # the primary",
        "# the first one",
        "also_share_unreasoned_marks = true",
    ] {
        assert!(after.contains(kept), "{kept:?} was lost:\n{after}");
    }
    let value: toml::Value = toml::from_str(&after).unwrap();
    let parsed: DeviceSharingConfig = value["device_sharing"].clone().try_into().unwrap();
    assert!(parsed.share_sessions_with_devices);
    assert!(parsed.also_share_remote_shell_sessions);
    assert!(parsed.also_share_unreasoned_marks);
}

#[test]
fn writing_the_keys_creates_the_table_and_the_file_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("config.toml");
    write_config_keys(&path, true, false).unwrap();
    let parsed: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert!(parsed.device_sharing.share_sessions_with_devices);
    assert!(!parsed.device_sharing.also_share_remote_shell_sessions);

    // A file with other tables but no [device_sharing].
    let other = dir.path().join("other.toml");
    std::fs::write(&other, "host_name = \"sendai\"\n").unwrap();
    write_config_keys(&other, false, false).unwrap();
    let text = std::fs::read_to_string(&other).unwrap();
    assert!(text.contains("host_name = \"sendai\""));
    assert!(text.contains("[device_sharing]"));
}

#[test]
fn the_config_is_written_private_whatever_it_was() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "mode = \"primary\"\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    write_config_keys(&path, true, false).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn a_config_that_is_not_valid_toml_is_left_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "this = is = not toml").unwrap();
    assert!(write_config_keys(&path, true, true).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "this = is = not toml"
    );
}

#[test]
fn a_device_sharing_key_that_is_not_a_table_is_refused_and_left_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "device_sharing = 3\n").unwrap();
    assert!(write_config_keys(&path, true, true).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "device_sharing = 3\n"
    );
}

// ── [device_sharing] ─────────────────────────────────────────────────────────

#[test]
fn every_device_sharing_key_defaults_to_false() {
    let from_default = Config::default().device_sharing;
    assert_eq!(from_default, DeviceSharingConfig::default());
    let parsed: Config = toml::from_str("").unwrap();
    assert_eq!(parsed.device_sharing, DeviceSharingConfig::default());
    let setting: SharingSetting = parsed.device_sharing.into();
    assert_eq!(setting, SharingSetting::default());
    assert!(!setting.share_sessions_with_devices);
    assert!(!setting.also_share_remote_shell_sessions);
    assert!(!setting.also_share_unreasoned_marks);
}

#[test]
fn the_three_keys_read_as_written_and_map_onto_the_setting() {
    let parsed: Config = toml::from_str(
        "[device_sharing]\nshare_sessions_with_devices = true\nalso_share_remote_shell_sessions = true\nalso_share_unreasoned_marks = true\n",
    )
    .unwrap();
    let setting: SharingSetting = parsed.device_sharing.into();
    assert_eq!(
        setting,
        SharingSetting {
            share_sessions_with_devices: true,
            also_share_remote_shell_sessions: true,
            also_share_unreasoned_marks: true,
        }
    );
    let one: Config =
        toml::from_str("[device_sharing]\nalso_share_remote_shell_sessions = true\n").unwrap();
    assert!(!one.device_sharing.share_sessions_with_devices);
    assert!(one.device_sharing.also_share_remote_shell_sessions);
}

#[test]
fn a_key_that_is_not_a_boolean_is_read_as_false_and_the_others_still_read() {
    for bad in ["\"true\"", "1", "\"yes\"", "[true]", "1.0"] {
        let text = format!(
            "[device_sharing]\nshare_sessions_with_devices = {bad}\nalso_share_remote_shell_sessions = true\nalso_share_unreasoned_marks = {bad}\n"
        );
        let parsed: Config = toml::from_str(&text).unwrap_or_else(|e| panic!("{bad}: {e}"));
        assert!(
            !parsed.device_sharing.share_sessions_with_devices,
            "{bad} must not open sessions"
        );
        assert!(!parsed.device_sharing.also_share_unreasoned_marks, "{bad}");
        assert!(
            parsed.device_sharing.also_share_remote_shell_sessions,
            "{bad}"
        );
    }
}

// ── a change made by hand in the config file ─────────────────────────────────

#[test]
fn a_setting_changed_in_the_config_file_is_audited_once_as_made_through_the_config() {
    let dir = tempfile::tempdir().unwrap();
    let choices = dir.path().join("session-sharing.json");
    let audit_path = dir.path().join("audit").join("sharing.jsonl");
    let start = |setting: SharingSetting| {
        let tags = SensitiveTags::persisted(dir.path().join("sensitive-tags.json"));
        tags.configure_sharing(
            setting,
            choices.clone(),
            Arc::new(AuditLog::open(&audit_path).unwrap()),
        );
        tags
    };
    let events = || -> Vec<Value> {
        std::fs::read_to_string(&audit_path)
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|e| e["event"] == "setting_changed")
            .collect()
    };

    // A first start with the shipped setting: nothing changed.
    drop(start(SharingSetting::default()));
    assert!(events().is_empty());

    // The owner edits config.toml and restarts.
    drop(start(on()));
    let first = events();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0]["via"], "config");
    assert_eq!(first[0]["share_sessions_with_devices"], true);
    assert!(
        first[0].get("gesture").is_none(),
        "a hand edit has no gesture"
    );

    // The same setting again: no new event.
    drop(start(on()));
    assert_eq!(events().len(), 1);

    // And back off by hand: audited again.
    drop(start(SharingSetting::default()));
    let all = events();
    assert_eq!(all.len(), 2);
    assert_eq!(all[1]["share_sessions_with_devices"], false);
}

#[test]
fn a_setting_changed_through_the_app_is_not_audited_again_as_a_config_change_after_a_restart() {
    let h = H::new(SharingSetting::default());
    let (relay, _up) = personal();
    accepted(&h.call(set(true, false, CLICK), Some(&relay)));
    let in_effect = h.setting();

    // The restart reads the config the app wrote.
    let on_disk: Config = toml::from_str(&std::fs::read_to_string(h.config()).unwrap()).unwrap();
    let again = SensitiveTags::persisted(h.dir.path().join("restart-registry.json"));
    again.configure_sharing(
        on_disk.device_sharing.into(),
        h.dir.path().join("session-sharing.json"),
        Arc::new(AuditLog::open(&h.dir.path().join("audit").join("sharing.jsonl")).unwrap()),
    );
    assert_eq!(again.sharing_setting(), in_effect);
    let via_config = h
        .audit("setting_changed")
        .into_iter()
        .filter(|e| e["via"] == "config")
        .count();
    assert_eq!(via_config, 0, "the app's own change is not a hand edit");
}

// ── the per-focus switch's save ──────────────────────────────────────────────

#[test]
fn a_per_focus_switch_that_cannot_be_saved_answers_not_saved_but_stays_in_effect() {
    use crate::ipc::act::acceptances::AcceptanceStore;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("acc.json");
    let store = AcceptanceStore::load(&path).unwrap();
    // A directory where the file belongs: the atomic rename onto it fails.
    std::fs::create_dir_all(&path).unwrap();
    let (relay, _up) = personal();
    relay.enable_acceptances(store);
    let (follower, mut seen) = mpsc::unbounded_channel();
    relay.follow_acceptances("op-app", &follower);
    while seen.try_recv().is_ok() {}

    assert_eq!(relay.set_focus_gate("cody-1", false), Err("not_saved"));

    assert!(!relay.device_gate("cody-1"), "the switch is in effect now");
    let told = std::iter::from_fn(|| seen.try_recv().ok())
        .any(|m| matches!(m, ServerMsg::FocusDeviceGates { closed } if closed == ["cody-1"]));
    assert!(told, "the operator app was still told the switch is off");
}

#[test]
fn a_per_focus_switch_that_is_saved_answers_the_focuses_now_off() {
    use crate::ipc::act::acceptances::AcceptanceStore;
    let dir = tempfile::tempdir().unwrap();
    let (relay, _up) = personal();
    relay.enable_acceptances(AcceptanceStore::load(dir.path().join("acc.json")).unwrap());
    assert_eq!(
        relay.set_focus_gate("cody-1", false),
        Ok(vec!["cody-1".to_string()])
    );
    assert_eq!(
        relay.set_focus_gate("cody-1", true),
        Ok(Vec::<String>::new())
    );
    // Without a store there is nothing to save to.
    let (none, _up2) = personal();
    assert_eq!(none.set_focus_gate("cody-1", false), Err("not_available"));
}

// ── the uplink's half: what is published, and what a refusal says ────────────

fn forwarder(tags: &SensitiveTags, share_transcripts: bool) -> Forwarder {
    Forwarder::new(
        "sat".into(),
        Egress::Personal,
        [7u8; 32],
        tags.for_devices(),
        vec!["admin-portal".into()],
        None,
    )
    .with_share_transcripts(share_transcripts)
}

fn listed(msg: Option<ServerMsg>) -> Vec<FocusMeta> {
    match msg.expect("the frame is published") {
        ServerMsg::FocusListResp { focuses, .. }
        | ServerMsg::FocusRegistryUpdated { focuses, .. } => focuses,
        other => panic!("{other:?}"),
    }
}

fn the_builtins() -> Vec<FocusMeta> {
    vec![
        focus("fred", "fred", None),
        focus("teri", "teri", None),
        focus("mother", "mother", None),
        focus("perri", "perri", None),
        focus("huey", "huey", None),
        focus("huey-run", "claude", None),
        focus("teri-picks", "claude", None),
        focus("some-tag", "teri:teri", None),
    ]
}

#[test]
fn built_in_focuses_are_not_published_in_a_focus_list_or_a_registry_update() {
    let h = H::new(on());
    let mut f = forwarder(&h.sensitive, true);
    let mut all = the_builtins();
    all.push(focus("cody-1", "cody", Some("/code/blog")));
    for frame in [
        ServerMsg::FocusListResp {
            focuses: all.clone(),
            host: None,
        },
        ServerMsg::FocusRegistryUpdated {
            focuses: all.clone(),
            host: None,
        },
    ] {
        let tags: Vec<String> = listed(f.publish(frame))
            .into_iter()
            .map(|m| m.tag)
            .collect();
        assert_eq!(tags, ["cody-1"]);
    }
}

#[test]
fn a_focus_created_that_is_a_built_in_is_not_published() {
    let h = H::new(on());
    let mut f = forwarder(&h.sensitive, true);
    for meta in the_builtins() {
        let tag = meta.tag.clone();
        assert!(
            f.publish(ServerMsg::FocusCreated { meta, host: None })
                .is_none(),
            "{tag}"
        );
    }
    assert!(f
        .publish(ServerMsg::FocusCreated {
            meta: focus("cody-1", "cody", Some("/code/blog")),
            host: None
        })
        .is_some());
}

#[test]
fn a_routed_focus_list_reply_has_no_built_ins_either() {
    let h = H::new(on());
    let f = forwarder(&h.sensitive, true);
    let mut all = the_builtins();
    all.push(focus("cody-1", "cody", Some("/code/blog")));
    let tags: Vec<String> = listed(f.reply(ServerMsg::FocusListResp {
        focuses: all,
        host: None,
    }))
    .into_iter()
    .map(|m| m.tag)
    .collect();
    assert_eq!(tags, ["cody-1"]);
}

#[test]
fn an_open_session_is_published_under_its_real_tag_and_a_held_one_under_an_opaque_id() {
    let h = H::new(SharingSetting::default());
    let mut f = forwarder(&h.sensitive, true);
    let mut open = focus("cody-open", "cody", Some("/code/blog"));
    open.label = Some("A readable label".into());
    let held = focus("cody-held", "cody", Some("/code/blog"));
    let shared = focus("cody-shared", "cody", Some("/code/blog"));
    h.sensitive
        .mark_tag_for("cody-held", MarkReason::new(MarkCode::WorkItem, t(0)));
    h.sensitive
        .mark_tag_for("cody-shared", MarkReason::new(MarkCode::WorkItem, t(0)));
    h.sensitive.share_session("cody-shared", "cody").unwrap();

    let out = listed(f.publish(ServerMsg::FocusRegistryUpdated {
        focuses: vec![open, held, shared],
        host: None,
    }));
    let tags: Vec<&str> = out.iter().map(|m| m.tag.as_str()).collect();
    assert!(tags.contains(&"cody-open"), "{tags:?}");
    assert!(
        tags.contains(&"cody-shared"),
        "an operator-shared session shows its real tag: {tags:?}"
    );
    assert!(
        !tags.contains(&"cody-held"),
        "a held session is never published under its tag: {tags:?}"
    );
    let opaque = out
        .iter()
        .find(|m| m.tag.starts_with("focus-"))
        .expect("the held session is still listed, under an opaque id");
    assert_eq!(opaque.label, None);
    assert_eq!(opaque.session_summary, None);
    assert_eq!(
        opaque.display_name, "cody",
        "its name is the agent's, not the session's"
    );
    assert_eq!(opaque.project_path, None);
    let open_row = out.iter().find(|m| m.tag == "cody-open").unwrap();
    assert_eq!(open_row.label.as_deref(), Some("A readable label"));
}

#[test]
fn a_kept_session_is_republished_under_an_opaque_id() {
    let h = H::new(on());
    let mut f = forwarder(&h.sensitive, true);
    let metas = vec![focus("cody-1", "cody", Some("/code/blog"))];
    let before = listed(f.publish(ServerMsg::FocusRegistryUpdated {
        focuses: metas.clone(),
        host: None,
    }));
    assert_eq!(before[0].tag, "cody-1");

    h.sensitive.keep_session("cody-1").unwrap();
    let after = listed(f.republish(ServerMsg::FocusRegistryUpdated {
        focuses: metas,
        host: None,
    }));
    assert_eq!(after.len(), 1);
    assert_ne!(after[0].tag, "cody-1");
    assert!(after[0].tag.starts_with("focus-"));
}

#[test]
fn a_routed_attach_is_allowed_for_open_and_shared_sessions_and_not_for_held_or_kept_ones() {
    let h = H::new(SharingSetting::default());
    let mut f = forwarder(&h.sensitive, true);
    f.refresh_registry(&[
        focus("cody-open", "cody", Some("/code/blog")),
        focus("cody-held", "cody", Some("/code/blog")),
        focus("cody-shared", "cody", Some("/code/blog")),
        focus("cody-kept", "cody", Some("/code/blog")),
    ]);
    h.sensitive
        .mark_tag_for("cody-held", MarkReason::remote_shell(None, t(0)));
    h.sensitive
        .mark_tag_for("cody-shared", MarkReason::remote_shell(None, t(0)));
    h.sensitive.share_session("cody-shared", "cody").unwrap();
    h.sensitive.keep_session("cody-kept").unwrap();

    assert!(f.attach_allowed("cody-open"));
    assert!(f.attach_allowed("cody-shared"));
    assert!(!f.attach_allowed("cody-held"));
    assert!(!f.attach_allowed("cody-kept"));
    assert!(!f.attach_allowed("never-heard-of"));
}

fn kept_of(m: Option<ServerMsg>) -> Option<(String, bool)> {
    match m.expect("a personal host answers") {
        ServerMsg::SessionAttachRefused {
            reason: AttachRefusal::StaysOnHost,
            kept,
            host,
            ..
        } => {
            assert_eq!(host.as_deref(), Some("sat"));
            kept.map(|k| (k.reason, k.shareable))
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_refusal_says_why_a_session_is_held_when_a_device_may_be_told() {
    let h = H::new(on());
    let mut f = forwarder(&h.sensitive, true);
    f.refresh_registry(&[
        focus("cody-kept", "cody", Some("/code/blog")),
        focus("cody-remote", "cody", Some("/code/blog")),
        focus("cody-work", "cody", Some("/code/blog")),
        focus("cody-phi", "cody", Some("/code/admin-portal-feat-x")),
    ]);
    h.sensitive.keep_session("cody-kept").unwrap();
    h.sensitive
        .mark_tag_for("cody-remote", MarkReason::remote_shell(None, t(0)));
    h.sensitive
        .mark_tag_for("cody-work", MarkReason::new(MarkCode::WorkItem, t(0)));
    h.sensitive.keep_session("cody-work").unwrap();

    assert_eq!(
        kept_of(f.stays_on_host_refusal("cody-kept")),
        Some(("kept_by_you".to_string(), true))
    );
    assert_eq!(
        kept_of(f.stays_on_host_refusal("cody-work")),
        Some(("kept_by_you".to_string(), true)),
        "a keep is what a device is told, not the mark underneath it"
    );
    assert_eq!(
        kept_of(f.stays_on_host_refusal("cody-remote")),
        Some(("remote_shell".to_string(), true))
    );
    // A protected repo and an unknown tag are told nothing.
    assert_eq!(kept_of(f.stays_on_host_refusal("cody-phi")), None);
    assert_eq!(kept_of(f.stays_on_host_refusal("never-heard-of")), None);
}

#[test]
fn a_refusal_from_a_host_that_shares_no_transcripts_says_so_and_cannot_be_overridden() {
    let h = H::new(on());
    let mut f = forwarder(&h.sensitive, false);
    f.refresh_registry(&[focus("cody-1", "cody", Some("/code/blog"))]);
    assert_eq!(
        kept_of(f.stays_on_host_refusal("cody-1")),
        Some(("host_not_sharing".to_string(), false))
    );
}

#[test]
fn a_refusal_while_the_choices_are_unreadable_says_so() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("session-sharing.json"), b"corrupt").unwrap();
    let tags = SensitiveTags::persisted(dir.path().join("sensitive-tags.json"));
    tags.configure_sharing(
        on(),
        dir.path().join("session-sharing.json"),
        Arc::new(AuditLog::disabled()),
    );
    let mut f = forwarder(&tags, true);
    f.refresh_registry(&[focus("cody-1", "cody", Some("/code/blog"))]);
    assert_eq!(
        kept_of(f.stays_on_host_refusal("cody-1")),
        Some(("sharing_choices_unreadable".to_string(), false))
    );
    assert!(!f.attach_allowed("cody-1"));
}

#[test]
fn a_refusal_carries_no_text_beyond_the_tag_the_device_asked_for() {
    let h = H::new(on());
    let mut f = forwarder(&h.sensitive, true);
    f.refresh_registry(&[focus("cody-1", "cody", Some("/code/blog"))]);
    h.sensitive.keep_session("cody-1").unwrap();
    let frame = f.stays_on_host_refusal("cody-1").unwrap();
    assert_eq!(
        serde_json::to_value(&frame).unwrap(),
        json!({
            "type": "session_attach_refused", "tag": "cody-1", "host": "sat",
            "reason": "stays_on_host",
            "kept": {"reason": "kept_by_you", "shareable": true},
        })
    );
}
