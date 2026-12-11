//! The framing on a satellite's uplink socket.
//!
//! A satellite's WebSocket carries both its own verbs (`ClientMsg`) and the
//! frames it publishes (`ServerMsg`), and the primary sends back both what its
//! handler writes and the reads it routes down. Both enums are internally
//! tagged on `type` in one namespace, so a bare frame could not say which one
//! it is, and letting the satellite pick the decoder would hand it a lever. A
//! tagged envelope, on the uplink socket only, makes the direction explicit.
//! Phones and iPads never see it.
//!
//! This is transport framing, not a `ClientMsg`: it adds no ordinal.

use serde::{Deserialize, Serialize};

use super::protocol::{ClientMsg, ServerMsg};

/// One frame on an uplink socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "uplink", rename_all = "snake_case")]
pub enum UplinkFrame {
    /// Satellite to primary: the satellite's own verb (`Hello`, `Subscribe`,
    /// `Ping`, a device-admin verb).
    Client { msg: ClientMsg },
    /// Satellite to primary: a broadcast it publishes.
    Publish { msg: ServerMsg },
    /// Satellite to primary: the answer to a routed request.
    Reply { id: String, msg: ServerMsg },
    /// Primary to satellite: anything the primary's handler writes.
    Server { msg: ServerMsg },
    /// Primary to satellite: a routed read. `device_id` names the paired
    /// device that asked (display only, never authorisation).
    Request {
        id: String,
        msg: ClientMsg,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_id: Option<String>,
        /// An attach that wants [`UplinkFrame::ReplayEnd`] once its opening
        /// replay is queued (a watch's one-shot attach). Absent when false, so
        /// an older satellite reads the frame as it always did.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        replay_end: bool,
    },
    /// Primary to a **personal** satellite only: a device's signed action
    /// (`DeviceActSend`, `DeviceActStop`) or its status read, from
    /// `device_id`. The satellite checks everything again; `id` is opaque.
    Act {
        id: String,
        device_id: String,
        msg: ClientMsg,
        /// The build `device_id` reported in its `Hello` to the primary, set by
        /// the primary from its own record (never from the device's signed
        /// payload). Information only; absent from an older primary, ignored
        /// by an older satellite.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            deserialize_with = "crate::ipc::client_build::lenient_client_build"
        )]
        client_build: Option<crate::ipc::client_build::ClientBuild>,
    },
    /// Satellite to primary: where an action stands (`DeviceActResult`).
    ActReply { msg: ServerMsg },
    /// Primary to satellite: the routed attach `id`, which asked for
    /// `replay_end`, works out its Act frames now (as at a tick) and sends
    /// [`UplinkFrame::ReplayEnd`] again after them: a watch reading its open
    /// attach again is answered what holds now. Ignored for any other read.
    Look { id: String },
    /// Satellite to primary: the routed attach `id`, which asked for it
    /// (`replay_end`), has queued its whole opening replay (the snapshot and
    /// the first Act frames) ahead of this frame. Internal to the uplink: it is
    /// an envelope, never a `ServerMsg`, so no device, peer or snapshot can be
    /// sent it; the primary only completes a watch's attach with it.
    ReplayEnd { id: String },
}

impl UplinkFrame {
    /// May a satellite send this frame? `client`, `publish`, `reply` and
    /// `act_reply` only.
    pub fn is_from_satellite(&self) -> bool {
        matches!(
            self,
            UplinkFrame::Client { .. }
                | UplinkFrame::Publish { .. }
                | UplinkFrame::Reply { .. }
                | UplinkFrame::ActReply { .. }
                | UplinkFrame::ReplayEnd { .. }
        )
    }
}

/// Wrap an already-serialised `ServerMsg` as `server` without decoding it.
pub fn wrap_server_bytes(body: &str) -> String {
    format!(r#"{{"uplink":"server","msg":{body}}}"#)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_envelope_round_trips_and_names_its_direction() {
        let f = UplinkFrame::Client {
            msg: ClientMsg::Ping,
        };
        let json = serde_json::to_string(&f).unwrap();
        assert!(json.contains(r#""uplink":"client""#), "{json}");
        let back: UplinkFrame = serde_json::from_str(&json).unwrap();
        assert!(back.is_from_satellite());

        let down = UplinkFrame::Request {
            id: "x".into(),
            msg: ClientMsg::Ping,
            device_id: None,
            replay_end: false,
        };
        assert!(!down.is_from_satellite());
        let json = serde_json::to_string(&down).unwrap();
        assert!(!json.contains("device_id"), "absent when unset: {json}");
        assert!(!json.contains("replay_end"), "absent when false: {json}");
        let asked = UplinkFrame::Request {
            id: "x".into(),
            msg: ClientMsg::Ping,
            device_id: None,
            replay_end: true,
        };
        let json = serde_json::to_string(&asked).unwrap();
        assert!(json.contains(r#""replay_end":true"#), "{json}");
        let end = UplinkFrame::ReplayEnd { id: "x".into() };
        assert!(end.is_from_satellite());
        let look = UplinkFrame::Look { id: "x".into() };
        assert!(!look.is_from_satellite());
        assert_eq!(
            serde_json::to_string(&look).unwrap(),
            r#"{"uplink":"look","id":"x"}"#
        );
        let json = serde_json::to_string(&end).unwrap();
        assert_eq!(json, r#"{"uplink":"replay_end","id":"x"}"#);
        let act = UplinkFrame::Act {
            id: "x".into(),
            device_id: "dev".into(),
            msg: ClientMsg::Ping,
            client_build: None,
        };
        assert!(!act.is_from_satellite());
        let json = serde_json::to_string(&act).unwrap();
        assert!(json.contains(r#""uplink":"act""#), "{json}");
        let reply = UplinkFrame::ActReply {
            msg: ServerMsg::Pong,
        };
        assert!(reply.is_from_satellite());
        assert!(serde_json::to_string(&reply)
            .unwrap()
            .contains(r#""uplink":"act_reply""#));
        let down = UplinkFrame::Server {
            msg: ServerMsg::Pong,
        };
        assert!(!down.is_from_satellite());
    }

    #[test]
    fn a_bare_frame_is_not_an_envelope() {
        assert!(serde_json::from_str::<UplinkFrame>(r#"{"type":"pong"}"#).is_err());
        assert!(serde_json::from_str::<UplinkFrame>(r#"{"type":"ping"}"#).is_err());
    }

    #[test]
    fn wrapped_bytes_decode_as_a_server_frame() {
        let body = serde_json::to_string(&ServerMsg::Pong).unwrap();
        let wrapped = wrap_server_bytes(&body);
        match serde_json::from_str::<UplinkFrame>(&wrapped).unwrap() {
            UplinkFrame::Server {
                msg: ServerMsg::Pong,
            } => {}
            other => panic!("{other:?}"),
        }
    }
}
