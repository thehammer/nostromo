//! The operator's two push verbs (`nostromo push status` and `push test`).
//!
//! Served for the verified operator app and any other local peer. The server
//! calls [`handle`] before its network refusal, so the trust check here is the
//! only gate for a TCP, paired or routed peer: it answers them with the same
//! `requires_secure_connection` refusal and nothing else. Nothing here puts a
//! token, a `push_id`, a key or a JWT on the wire.

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use tokio::sync::mpsc;
use tracing::debug;

use super::publisher::{InterruptionLevel, RelayData};
use super::wire::{PushAdminBody, PushAdminCooldown, PushAdminDevice};
use super::{
    new_item_ref, request, vocab, Outgoing, PushEngine, PushOff, ServerMsg, DEFAULT_EXPIRY,
};
use crate::ipc::device_hub::HubCell;
use crate::ipc::peer::PeerTrust;
use crate::ipc::protocol::ClientMsg;
use crate::push::wire::PushOutcome;

/// The off word for a host that has no push engine to configure.
pub const NOT_HERE: &str = "not_here";

/// A device is sent at most one test in this long.
pub const TEST_INTERVAL: ChronoDuration = ChronoDuration::seconds(60);

/// Answer a push admin verb. `true` when `msg` is one (answered or refused),
/// so the caller stops; `false` for any other message.
pub fn handle(
    hub: &HubCell,
    msg: &ClientMsg,
    trust: PeerTrust,
    reply: &mpsc::UnboundedSender<ServerMsg>,
) -> bool {
    let (ClientMsg::PushAdminStatus { .. } | ClientMsg::PushAdminTest { .. }) = msg else {
        return false;
    };
    // The only gate: the server's network refusal comes after this hook.
    if !matches!(trust, PeerTrust::OperatorApp | PeerTrust::LocalOther) {
        debug!(?trust, "push admin verb refused: not a local peer");
        // The frame the server's network refusal uses: the outbound gate
        // lets it through to every peer, and it says nothing new.
        let refusal = crate::data::work::model::WorkError::requires_secure_connection();
        let _ = reply.send(ServerMsg::Error {
            message: format!("{}: {}", refusal.code, refusal.message),
        });
        return true;
    }
    let engine = hub.push().cloned();
    // Never set on a satellite or a primary without a device registry.
    let off = hub.push_off().map_or(NOT_HERE.to_string(), PushOff::word);
    match msg.clone() {
        ClientMsg::PushAdminStatus { request_id } => {
            let body = match &engine {
                Some(engine) => engine.admin_status(),
                None => off_body(off.clone()),
            };
            let _ = reply.send(ServerMsg::PushAdmin { request_id, body });
        }
        ClientMsg::PushAdminTest { request_id, device } => {
            let reply = reply.clone();
            // A send waits on Apple: not on this connection's read loop.
            tokio::spawn(async move {
                let msg = match engine {
                    Some(engine) => engine.admin_test(&request_id, &device, Utc::now()).await,
                    None => refusal(&request_id, format!("off:{off}")),
                };
                let _ = reply.send(msg);
            });
        }
        _ => {}
    }
    true
}

fn off_body(off: String) -> PushAdminBody {
    PushAdminBody {
        mode: "off".to_string(),
        off_reason: Some(off),
        key_id_fp: None,
        team_id: None,
        topic: None,
        jwt_age_min: None,
        cooldown: PushAdminCooldown::default(),
        credentials_refused: false,
        devices: Vec::new(),
    }
}

fn refusal(request_id: &str, refused: String) -> ServerMsg {
    ServerMsg::PushAdminTestResult {
        request_id: request_id.to_string(),
        class: None,
        status: None,
        reason: None,
        environment: None,
        refused: Some(refused),
    }
}

impl PushEngine {
    /// The direct sender's state. No token, no `push_id`.
    pub fn admin_status(&self) -> PushAdminBody {
        let sender = self.transport.status();
        let st = self.state.lock().unwrap();
        let devices = st
            .devices
            .iter()
            .map(|d| {
                let status = st.sent.status(&d.push_id);
                PushAdminDevice {
                    device_id: d.device_id.clone(),
                    reported_env: d.environment,
                    confirmed_env: d.env_confirmed,
                    last_result: d.last_result,
                    last_ok_at: status.last_ok_at,
                    failing_since: status.failing_since,
                }
            })
            .collect();
        PushAdminBody {
            mode: "apns".to_string(),
            off_reason: None,
            key_id_fp: Some(self.info.key_id_fp.clone()),
            team_id: Some(self.info.team_id.clone()),
            topic: Some(self.info.topic.clone()),
            jwt_age_min: sender.jwt_age_secs.map(|s| (s.max(0) / 60) as u32),
            cooldown: PushAdminCooldown {
                sandbox_secs: sender.sandbox_cooldown_secs,
                production_secs: sender.production_cooldown_secs,
            },
            credentials_refused: sender.credentials_refused,
            devices,
        }
    }

    /// Send the one fixed test notification to `device_id` and report what came
    /// of it. An unknown device and a second test inside [`TEST_INTERVAL`] are
    /// refused without a request.
    pub async fn admin_test(
        &self,
        request_id: &str,
        device_id: &str,
        now: DateTime<Utc>,
    ) -> ServerMsg {
        let device = self.state.lock().unwrap().devices.get(device_id).cloned();
        let Some(device) = device else {
            return refusal(request_id, "unknown_device".to_string());
        };
        {
            let mut last = self.last_test.lock().unwrap();
            if last
                .get(device_id)
                .is_some_and(|at| now - *at < TEST_INTERVAL)
            {
                return refusal(request_id, "rate_limited".to_string());
            }
            last.insert(device_id.to_string(), now);
        }
        let badge = match self.waiting_for(device_id, now) {
            ServerMsg::PushWaiting { badge, .. } => badge,
            _ => 0,
        };
        let host = vocab::host_label(&self.local_host).to_string();
        let item_ref = new_item_ref();
        let text = vocab::render_test(&host);
        let mut send = Outgoing {
            push_id: device.push_id.clone(),
            request: request(
                &device,
                &item_ref,
                &host,
                InterruptionLevel::Active,
                10,
                now + DEFAULT_EXPIRY,
                Some(&text),
                badge,
                RelayData {
                    item: item_ref.clone(),
                    kind: "summary".to_string(),
                    host: host.clone(),
                    ref_: None,
                    resolved: None,
                },
            ),
            log: Some((
                "summary".to_string(),
                host,
                text.title,
                text.body,
                PushOutcome::DeliveredToApple,
            )),
        };
        // A test is never enriched on the phone.
        send.request.mutable_content = false;
        let result = {
            // Queues behind a delivery holding the gate, so in a rare slow-Apple
            // case the 50 s ceiling can be exceeded.
            let _gate = self.gate.lock().await;
            self.deliver_one(send, now).await
        };
        let Some(result) = result else {
            return refusal(request_id, "unknown_device".to_string());
        };
        ServerMsg::PushAdminTestResult {
            request_id: request_id.to_string(),
            class: Some(result.class),
            status: result.status,
            reason: result.reason.map(|r| r.as_str().to_string()),
            environment: result.status.map(|_| result.env_used),
            refused: None,
        }
    }
}
