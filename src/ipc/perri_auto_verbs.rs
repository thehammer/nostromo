//! Perri's auto mode on the wires (`docs/perri-auto-mode.md`): the local verbs'
//! answers, the status card's publisher, and what a device's verbs do on the
//! Mac they name. The rules and the permission itself are [`crate::perri_auto`]'s.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc};
use tracing::{info, warn};

use super::act::perri::PERRI_TAG;
use super::act::primary::{ActRouter, LocalAutoOff};
use super::act::{ActRefusal, ActState, ActivityEntry, ActivityKind};
use super::peer::PeerTrust;
use super::protocol::{ClientMsg, ServerMsg};
use super::session_manager::SessionManager;
use crate::perri_auto::runner::ArmError;
use crate::perri_auto::{AutoCard, AutoOp, AutoSetError, By, PerriAuto};

/// The card is sent again this often with no change, so a filter that lagged
/// past one is made current.
const CARD_REFRESH: Duration = Duration::from_secs(300);
/// The most device offs of the primary's own auto mode kept for a resend.
const MAX_LOCAL_OFFS: usize = 256;

/// The answer to `PerriAutoGet` / `PerriAutoSet` / `PerriAutoLog`, or `None`
/// for any other message (and for a network peer, which the normal refusal path
/// handles).
///
/// Turning it on, or keeping it on, is the verified operator app's alone, with
/// the connection's nonce (`answer_check`). Turning it **off** is any local
/// peer's, with no nonce: the kill switch always works at the Mac. The operator
/// app that asked is told every change from then on.
pub(super) fn reply(
    msg: &ClientMsg,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    session_mgr: &Arc<Mutex<SessionManager>>,
    conn_key: &str,
    tx: &mpsc::UnboundedSender<ServerMsg>,
) -> Option<ServerMsg> {
    if trust.is_network() {
        return None;
    }
    let request_id = match msg {
        ClientMsg::PerriAutoGet { request_id }
        | ClientMsg::PerriAutoSet { request_id, .. }
        | ClientMsg::PerriAutoLog { request_id, .. } => request_id.clone(),
        _ => return None,
    };
    let operator = trust == PeerTrust::OperatorApp;
    let auto = session_mgr.lock().unwrap().perri_auto();
    if let ClientMsg::PerriAutoLog {
        since_ms, limit, ..
    } = msg
    {
        return Some(ServerMsg::PerriAutoLogRows {
            request_id,
            rows: auto.map_or_else(Vec::new, |a| a.log(*since_ms, *limit)),
        });
    }
    let arms = matches!(msg, ClientMsg::PerriAutoSet { enabled: true, .. });
    if arms && !(operator && matches!(answer_check, Some(Ok(())))) {
        warn!(
            ?trust,
            "turning Perri's auto mode on was refused: not the verified operator app"
        );
        return Some(ServerMsg::PerriAutoState {
            request_id: Some(request_id),
            auto: None,
            error: Some(AutoSetError::NotOperatorApp),
        });
    }
    let Some(auto) = auto else {
        return Some(ServerMsg::PerriAutoState {
            request_id: Some(request_id),
            auto: None,
            error: Some(AutoSetError::Unavailable),
        });
    };
    let done = match msg {
        ClientMsg::PerriAutoSet {
            enabled: true,
            reconfirm,
            scope_digest,
            ..
        } => {
            let digest = scope_digest.as_deref().unwrap_or_default();
            let by = By::mac(auto.host());
            let done = if *reconfirm {
                auto.reconfirm(by, digest)
            } else {
                auto.arm(by, digest)
            };
            info!(
                reconfirm,
                ok = done.is_ok(),
                "Perri's auto mode: turned on or kept on by the operator app"
            );
            done.map_err(ArmError::for_app)
        }
        ClientMsg::PerriAutoSet { enabled: false, .. } => {
            let by = if operator {
                By::mac(auto.host())
            } else {
                By::local(auto.host())
            };
            info!(?trust, "Perri's auto mode: turned off by a local peer");
            auto.off(by).map(|_| ())
        }
        _ => Ok(()),
    };
    if operator {
        auto.follow(conn_key, tx);
    }
    Some(auto.frame(Some(request_id), done.err()))
}

/// Broadcast this Mac's status card on every change. `host` is the primary's
/// own name; a satellite leaves it to its uplink, which stamps the host and
/// applies the egress rules to it like to every other state frame.
pub(super) async fn publish_card(
    auto: Arc<PerriAuto>,
    host: Option<String>,
    tx: broadcast::Sender<ServerMsg>,
) {
    let mut changes = auto.subscribe_changes();
    let mut last: Option<AutoCard> = None;
    let mut resend = false;
    loop {
        changes.borrow_and_update();
        // `None`: Perri is not set up on this Mac, so there is no card.
        if let Some(card) = auto.card() {
            if resend || last.as_ref() != Some(&card) {
                last = Some(card.clone());
                let _ = tx.send(ServerMsg::PerriAutoStatus {
                    host: host.clone(),
                    auto: card,
                });
            }
        }
        resend = false;
        tokio::select! {
            r = changes.changed() => if r.is_err() { return },
            () = tokio::time::sleep(CARD_REFRESH) => resend = true,
        }
    }
}

/// What a device's signed arm or keep-on, already checked by the executor,
/// comes to on this Mac.
pub(super) fn arm_from_device(
    auto: Option<&Arc<PerriAuto>>,
    op: AutoOp,
    scope_digest: &str,
    device_name: &str,
) -> Result<(), ActRefusal> {
    let auto = auto.ok_or(ActRefusal::AutoUnavailable)?;
    let by = By::device(device_name);
    match op {
        AutoOp::Arm => auto.arm(by, scope_digest),
        AutoOp::Reconfirm => auto.reconfirm(by, scope_digest),
        AutoOp::Unknown => return Err(ActRefusal::Malformed),
    }
    .map_err(|e| match e {
        ArmError::Unavailable | ArmError::SaveFailed => ActRefusal::AutoUnavailable,
        ArmError::ScopeChanged => ActRefusal::ScopeChanged,
        ArmError::NotConfiguredAtMac => ActRefusal::NotConfiguredAtMac,
        ArmError::NotArmed => ActRefusal::NotOpen,
    })
}

/// A device's off: `true` when it changed something.
pub(super) fn off_from_device(
    auto: Option<&Arc<PerriAuto>>,
    device_name: &str,
) -> Result<bool, ActRefusal> {
    auto.ok_or(ActRefusal::AutoUnavailable)?
        .off(By::device(device_name))
        .map_err(|_| ActRefusal::AutoUnavailable)
}

/// The primary's own auto mode: its card for the paired iPhones and iPads, the
/// off they may send it, and its lines in the primary's Device activity.
pub(super) fn install_on_primary(
    auto: Arc<PerriAuto>,
    host: String,
    router: &ActRouter,
    tx: broadcast::Sender<ServerMsg>,
) {
    let log = Arc::clone(router.log());
    auto.attach_activity(Arc::clone(&log));
    let done: Mutex<VecDeque<(String, String)>> = Mutex::default();
    router.install_local_auto_off(LocalAutoOff {
        host: host.clone(),
        off: Arc::new({
            let auto = Arc::clone(&auto);
            let host = host.clone();
            move |device_id: &str, name: &str, action_id: &str| {
                let key = (device_id.to_string(), action_id.to_string());
                let mut done = done.lock().unwrap();
                // A late copy cannot turn off a permission given since.
                if done.contains(&key) {
                    return Ok(());
                }
                if off_from_device(Some(&auto), name)? {
                    log.append(&ActivityEntry {
                        ts: chrono::Utc::now(),
                        device_id: device_id.to_string(),
                        device_name: name.to_string(),
                        host: host.clone(),
                        tag: PERRI_TAG.to_string(),
                        focus_label: None,
                        kind: ActivityKind::AutoModeOff,
                        action_id: action_id.to_string(),
                        result: Some(ActState::Answered),
                        reason: None,
                        suppressed: 0,
                        image_count: 0,
                        image_bytes: 0,
                        op: None,
                        agent: None,
                    });
                }
                if done.len() >= MAX_LOCAL_OFFS {
                    done.pop_front();
                }
                done.push_back(key);
                Ok(())
            }
        }),
    });
    tokio::spawn(publish_card(auto, Some(host), tx));
}
