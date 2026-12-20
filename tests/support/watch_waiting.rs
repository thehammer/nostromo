//! Shared by `tests/watch_snapshot.rs` and `tests/watch_privacy.rs`: a primary
//! that runs the push engine (a recording transport, nothing reaches Apple), a
//! personal satellite that holds an approval a device may answer, and the
//! devices that look at it: a phone (the yardstick: what its own "Waiting on
//! you" list says) and a watch (what `POST /v1/watch/snapshot` says).
//!
//! Included as `#[path = "support/watch_waiting.rs"] mod waiting;` after the
//! `rig` and `watch` modules (`use super::rig::*; use super::watch::*;`).

#![allow(dead_code)]

use std::sync::Arc;

use nostromo::config::PushConfig;
use nostromo::ipc::act::AcceptedDevice;
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use nostromo::ipc::uplink_wire::UplinkFrame;
use nostromo::push::transport::RecordingTransport;
use nostromo::push::wire::{
    AgentClass, HostClass, PushCapabilities, PushEnvironment, PushPrefs, PushWaitingItem,
};
use nostromo::push::{ConfigSource, PushEngine};
use serde_json::Value;

use super::rig::*;
use super::watch::*;

/// The personal satellite, and the session on it that holds an approval.
pub const SAT: &str = "kobe";
pub const TAG: &str = "cody-1";
/// A work satellite.
pub const WORK_SAT: &str = "wk";

/// Start the push engine on `rig`'s primary: `SAT` is a personal host and
/// `WORK_SAT` a work one. Call before any satellite joins.
pub fn start_engine(rig: &Rig) -> Arc<PushEngine> {
    let mut cfg = PushConfig {
        state_dir: Some(rig.tmp.path().join("push")),
        ..Default::default()
    };
    cfg.hosts.insert(SAT.into(), HostClass::Personal);
    cfg.hosts.insert(WORK_SAT.into(), HostClass::Work);
    let source: ConfigSource = Arc::new(move || cfg.clone());
    assert!(rig.server.start_push_with_sender(
        source,
        "tokyo".into(),
        Arc::new(RecordingTransport::new())
    ));
    Arc::clone(
        rig.server
            .hub_slot()
            .push()
            .expect("the engine is wired to the hub"),
    )
}

/// What a phone's own `register_push` does, and says it shows approvals.
pub fn register_for_push(engine: &PushEngine, device_id: &str) {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let handled = engine.dispatch(
        &ClientMsg::RegisterPush {
            apns_token: format!("{:02x}", device_id.len() as u8).repeat(32),
            environment: PushEnvironment::Sandbox,
            tz: "UTC".into(),
            capabilities: PushCapabilities {
                approvals: true,
                ..Default::default()
            },
        },
        PeerTrust::Paired,
        Some(device_id),
        &tx,
    );
    assert_eq!(handled, nostromo::push::Dispatched::Handled);
}

/// What a phone's own `set_push_prefs` does.
pub fn set_prefs(engine: &PushEngine, device_id: &str, prefs: PushPrefs) {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let handled = engine.dispatch(
        &ClientMsg::SetPushPrefs { prefs },
        PeerTrust::Paired,
        Some(device_id),
        &tx,
    );
    assert_eq!(handled, nostromo::push::Dispatched::Handled);
}

/// A device's current key id (it holds Act).
pub fn key_id_of(rig: &Rig, device_id: &str) -> String {
    rig.registry
        .act_tier(device_id, std::time::Instant::now())
        .1
        .unwrap_or_else(|| panic!("{device_id} holds no Act key"))
}

/// Take `device_id` to Act in the registry.
pub fn take_to_act(rig: &Rig, device_id: &str) {
    grant_act_in_registry(rig, device_id, &DeviceKey::new());
}

/// The satellite reports the devices it accepts, and the primary has taken it in.
pub async fn accepts(rig: &Rig, sat: &mut RawSat, device_ids: &[&str]) {
    let accepted: Vec<AcceptedDevice> = device_ids
        .iter()
        .map(|id| AcceptedDevice {
            device_id: id.to_string(),
            key_id: key_id_of(rig, id),
        })
        .collect();
    sat.send(&UplinkFrame::Client {
        msg: ClientMsg::DeviceAcceptancesReport { accepted },
    })
    .await;
    let host = sat.name.clone();
    let ids: Vec<String> = device_ids.iter().map(|s| s.to_string()).collect();
    Rig::wait_until("the primary to take in the acceptance report", || {
        ids.iter().all(|id| rig.hub.host_accepts(&host, id))
    })
    .await;
}

/// The satellite publishes its session list (so the primary shares `tag`).
pub async fn publishes_sessions(sat: &mut RawSat, tags: &[&str]) {
    let focuses = tags.iter().map(|t| focus(t, None, None)).collect();
    sat.publish(ServerMsg::FocusRegistryUpdated {
        focuses,
        host: Some(sat.name.clone()),
    })
    .await;
}

/// The satellite holds one approval for `tag` that devices may answer.
pub async fn holds_approval(sat: &mut RawSat, tag: &str, count: u32) {
    sat.publish(ServerMsg::ApprovalPending {
        tag: tag.into(),
        count,
        host: Some(sat.name.clone()),
        devices_may_answer: count > 0,
        agent_class: (count > 0).then_some(AgentClass::Claudia),
        repo: None,
        repo_owner: None,
    })
    .await;
}

/// `device`'s own "Waiting on you" list now: `(badge, items)`.
pub fn waiting_of(engine: &PushEngine, device_id: &str) -> (u32, Vec<PushWaitingItem>) {
    match engine.waiting_at(device_id, chrono::Utc::now()) {
        ServerMsg::PushWaiting { items, badge } => (badge, items),
        other => panic!("expected push_waiting, got {other:?}"),
    }
}

/// Wait until the engine lists at least `n` items for `device_id`.
pub async fn wait_for_items(engine: &PushEngine, device_id: &str, n: usize) {
    Rig::wait_until("the engine to list the held approval", || {
        waiting_of(engine, device_id).1.len() >= n
    })
    .await;
}

/// The `push_waiting` frames of a snapshot.
pub fn push_waiting_frames(frames: &[Value]) -> Vec<&Value> {
    frames
        .iter()
        .filter(|f| f["type"] == "push_waiting")
        .collect()
}

/// The sorted item refs of a `push_waiting` frame (as JSON).
pub fn refs_of(frame: &Value) -> Vec<String> {
    let mut refs: Vec<String> = frame["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|i| i["item_ref"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default();
    refs.sort();
    refs
}

pub fn kinds_of(frame: &Value) -> Vec<String> {
    let mut kinds: Vec<String> = frame["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .map(|i| i["kind"].as_str().unwrap().to_string())
                .collect()
        })
        .unwrap_or_default();
    kinds.sort();
    kinds
}

/// A paired watch that is its `companion`'s watch (or a Mac-paired one for `None`).
pub fn paired_watch(rig: &Rig, companion: Option<&str>) -> Minted {
    let r = rig
        .registry
        .redeem_watch(companion, false)
        .expect("a watch record");
    Minted {
        device_id: r.device_id,
        token: r.token,
        name: r.name,
    }
}

/// A decision the primary itself holds (every device that may be told about
/// decisions is told; no eligibility applies).
pub fn primary_decision(request_id: &str) -> ServerMsg {
    serde_json::from_value(serde_json::json!({
        "type": "decision_request", "tag": "claudia", "request_id": request_id,
        "prompt": "Which one?", "choices": [
            {"id": "a", "label": "A", "is_default": true},
            {"id": "b", "label": "B", "is_default": false},
        ],
    }))
    .expect("a decision_request")
}
