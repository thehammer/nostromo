//! The Apple TV's HTTP surface, `/v1/tv/*` (`docs/device-tv.md`).
//!
//! Routing, parsing and budgets are `watch_http`'s; this file holds what the TV
//! routes *do*. Slice 1 is pairing: the TV asks (`pair/start`), shows the code,
//! and polls (`pair/poll`) until an approver on the primary decides; a paired
//! TV may unpair itself. Nothing here logs a code, a secret, a token or a body.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::device_hub::DeviceHub;
use super::devices::clean_device_name;
use super::pairing::TvPoll;
use super::watch_http::{primary_name, Reply};

/// The name a TV gets when it gives none.
const DEFAULT_TV_NAME: &str = "Apple TV";
/// The longest `request_id` or `poll_secret` a poll may carry, in bytes.
const MAX_FIELD_BYTES: usize = 128;

/// The answer to `POST /v1/tv/pair/start` (wire contract T2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairStartResponse {
    pub request_id: String,
    pub code: String,
    pub poll_secret: String,
    pub expires_at_ms: i64,
}

/// The primary as a TV is told of it once paired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrimaryInfo {
    pub name: String,
    pub port: u16,
    pub addresses: Vec<String>,
}

/// The `approved` answer to `POST /v1/tv/pair/poll` (wire contract T2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollApproved {
    pub state: String,
    pub device_id: String,
    pub token: String,
    pub primary: PrimaryInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

/// `POST /v1/tv/pair/start`: `{"name"}` → `{request_id, code, poll_secret,
/// expires_at_ms}`. No token.
pub(super) fn pair_start(hub: &std::sync::Arc<DeviceHub>, body: &[u8]) -> Reply {
    let parsed = match serde_json::from_slice::<Value>(body) {
        Ok(v) if v.is_object() => v,
        _ => return Reply::error(400, "malformed"),
    };
    let name = match parsed.get("name") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) if s.len() <= 1024 => clean_device_name(s.as_str()),
        Some(_) => return Reply::error(400, "malformed"),
    };
    let name = if name.is_empty() {
        DEFAULT_TV_NAME.to_string()
    } else {
        name
    };
    match hub.tv_pair_start(&name) {
        Ok(started) => Reply::ok(json!(PairStartResponse {
            request_id: started.pairing_id,
            code: started.code,
            poll_secret: started.poll_secret,
            expires_at_ms: started.expires_at.timestamp_millis(),
        })),
        Err(retry_after) => Reply::too_many(retry_after),
    }
}

/// `POST /v1/tv/pair/poll`: `{"request_id", "poll_secret"}`. No token.
pub(super) fn pair_poll(hub: &DeviceHub, body: &[u8], secure: bool) -> Reply {
    let parsed: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return Reply::error(400, "malformed"),
    };
    let (Some(id), Some(secret)) = (
        parsed.get("request_id").and_then(Value::as_str),
        parsed.get("poll_secret").and_then(Value::as_str),
    ) else {
        return Reply::error(400, "malformed");
    };
    if id.len() > MAX_FIELD_BYTES || secret.len() > MAX_FIELD_BYTES {
        return Reply::error(400, "malformed");
    }
    match hub.tv_pair_poll(id, secret, secure) {
        TvPoll::Pending => Reply::ok(json!({ "state": "pending" })),
        TvPoll::Denied => Reply::ok(json!({ "state": "denied" })),
        TvPoll::Expired => Reply::error(410, "expired"),
        TvPoll::NotFound => Reply::error(404, "not_found"),
        TvPoll::Approved { device_id, token } => {
            let revoke_id = device_id.clone();
            Reply::ok(json!(PollApproved {
                state: "approved".to_string(),
                device_id,
                token,
                primary: PrimaryInfo {
                    name: primary_name(),
                    port: hub.ws_port(),
                    addresses: hub.watch_addresses(),
                },
                // Information only: the TV took the pin on its first contact.
                pin: hub.tls_pin(),
            }))
            // The token is handed over once: if this answer is lost, the record
            // it was minted for is revoked rather than left with a token nobody has.
            .revoke_if_unsent(&revoke_id)
        }
    }
}

/// `POST /v1/tv/unpair` (the TV's own token): the record moves to Revoked.
pub(super) fn unpair(hub: &DeviceHub, device_id: &str) -> Reply {
    hub.unpair_self(device_id);
    Reply::ok(json!({}))
}
