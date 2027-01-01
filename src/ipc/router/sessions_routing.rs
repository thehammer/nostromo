//! The primary's routing of a new-session read: one request, one answer.
//!
//! An accepted Act iPhone or iPad asks a personal satellite what a new session
//! can be started with (`new_session_options_get`). The read is routed like a
//! Perri review read: under an opaque id bound to the device, the connection
//! and the host, answered once, and checked again against the device's
//! standing **now** before the asking connection alone is sent it. Nothing here
//! keeps or logs the lists.

use super::*;
use crate::ipc::protocol::NewSessionGate;

/// How long a read waits for its answer.
const OPTIONS_TTL: Duration = super::perri_routing::PERRI_READ_TTL;

/// A new-session read to route: where to, and who asked.
pub struct OptionsAsk<'a> {
    pub host: &'a str,
    pub request_id: &'a str,
    pub device_id: &'a str,
    pub conn_key: &'a str,
}

/// The answer that offers nothing, to the connection that asked.
pub fn closed_options(host: &str, request_id: &str, gate: NewSessionGate) -> ServerMsg {
    ServerMsg::NewSessionOptions {
        host: Some(host.to_string()),
        request_id: request_id.to_string(),
        gate,
        agents: Vec::new(),
        default_agent: None,
        models: Vec::new(),
        projects: Vec::new(),
        truncated: false,
    }
}

impl Router {
    /// Route a new-session read to `ask.host`. `Err` (the caller answers the
    /// device): the host is not connected, is not personal, or too many reads
    /// are outstanding.
    pub fn route_new_session_options(
        &self,
        ask: &OptionsAsk<'_>,
        requester: &UnboundedSender<ServerMsg>,
        now: Instant,
    ) -> Result<(), HostUnavailableReason> {
        let mut inner = self.inner.lock().unwrap();
        inner
            .out
            .retain(|_, o| o.expires.is_none_or(|due| due > now));
        let Some(uplink) = inner.hosts.get(ask.host) else {
            return Err(HostUnavailableReason::NotConnected);
        };
        if uplink.egress != Egress::Personal {
            return Err(HostUnavailableReason::EgressMetadata);
        }
        let host_tx = uplink.tx.clone();
        let by_requester = inner
            .out
            .values()
            .filter(|o| o.conn_key == ask.conn_key)
            .count();
        let by_host = inner.out.values().filter(|o| o.host == ask.host).count();
        if by_requester >= MAX_OUTSTANDING_PER_REQUESTER || by_host >= MAX_OUTSTANDING_PER_HOST {
            return Err(HostUnavailableReason::Busy);
        }
        let id = new_request_id();
        inner.out.insert(
            id.clone(),
            Outstanding {
                requester: requester.clone(),
                conn_key: ask.conn_key.to_string(),
                host: ask.host.to_string(),
                verb: Verb::NewSessionOptions,
                tag: None,
                expires: Some(now + OPTIONS_TTL),
                approval_cards: false,
                device_id: Some(ask.device_id.to_string()),
                replay_end: None,
                visual: None,
                asked: Some(ask.request_id.to_string()),
            },
        );
        let request = UplinkFrame::Request {
            id: id.clone(),
            device_id: Some(ask.device_id.to_string()),
            msg: ClientMsg::NewSessionOptionsGet {
                host: ask.host.to_string(),
                request_id: ask.request_id.to_string(),
            },
            replay_end: false,
        };
        if host_tx.send(request).is_err() {
            inner.out.remove(&id);
            return Err(HostUnavailableReason::NotConnected);
        }
        Ok(())
    }

    /// A `new_session_options` reply from `record`'s uplink to request `id`.
    ///
    /// Dropped with nothing sent: an id that is not outstanding as such a read,
    /// was issued to another host, or is past its 15 seconds. Anything else
    /// uses the entry up and then either delivers the frame to the requesting
    /// connection alone, or drops it and tells that connection `not_accepted`:
    /// a wrong binding, a work host, or a device that no longer may
    /// (`device_ok`, asked before the router's lock is taken).
    pub fn accept_new_session_options(
        &self,
        record: &SatelliteRecord,
        id: &str,
        msg: ServerMsg,
        now: Instant,
        device_ok: &dyn Fn(&str) -> bool,
    ) -> Result<(), ReplyDrop> {
        let device = self
            .inner
            .lock()
            .unwrap()
            .out
            .get(id)
            .and_then(|o| o.device_id.clone());
        let device_ok = device.as_deref().map(device_ok);

        let mut inner = self.inner.lock().unwrap();
        let Some(entry) = inner.out.get(id) else {
            return Err(ReplyDrop::UnknownId);
        };
        if entry.verb != Verb::NewSessionOptions {
            return Err(ReplyDrop::WrongVariant);
        }
        if entry.host != record.name {
            return Err(ReplyDrop::ForeignHost);
        }
        if entry.expires.is_some_and(|due| due <= now) {
            inner.out.remove(id);
            return Err(ReplyDrop::Expired);
        }
        let Some(entry) = inner.out.remove(id) else {
            return Err(ReplyDrop::UnknownId);
        };
        drop(inner);
        let asked = entry.asked.unwrap_or_default();
        let tell = || {
            let _ = entry.requester.send(closed_options(
                &record.name,
                &asked,
                NewSessionGate::NotAccepted,
            ));
        };
        let ServerMsg::NewSessionOptions {
            host, request_id, ..
        } = &msg
        else {
            return Err(ReplyDrop::WrongVariant);
        };
        if host.as_deref() != Some(record.name.as_str()) || *request_id != asked {
            tell();
            return Err(ReplyDrop::WrongHostField);
        }
        if record.egress != Egress::Personal {
            tell();
            return Err(ReplyDrop::WorkHost);
        }
        if device_ok != Some(true) {
            tell();
            return Err(ReplyDrop::NewSessionDevice);
        }
        if entry.requester.is_closed() {
            return Err(ReplyDrop::UnknownId);
        }
        let _ = entry.requester.send(msg);
        Ok(())
    }
}
