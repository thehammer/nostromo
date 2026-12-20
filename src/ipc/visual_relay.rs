//! The primary's side of Show (agent visuals): who may ask, what it asks
//! about, and who is sent a visual frame. The routing and the re-check of the
//! answer are the router's (`router::visual_routing`); this file decides the
//! request and keeps visual frames from every device that is not an iPhone or
//! an iPad.
//!
//! Every Show gets exactly one answer on the asking connection's targeted
//! queue, or is routed and answered (or not at all, after 15 seconds) by the
//! satellite. Nothing here keeps or logs a picture, a file name or a path.

use std::time::Instant;

use tokio::sync::mpsc::UnboundedSender;

use crate::ipc::act::images::kind_may_send_pictures;
use crate::ipc::act::ActTier;
use crate::ipc::device_hub::DeviceHub;
use crate::ipc::devices::{DeviceKind, Egress};
use crate::ipc::peer::PeerTrust;
use crate::ipc::protocol::{ClientMsg, ServerMsg};
use crate::ipc::router::{ShowAsk, ShowRoute};
use crate::ipc::stream_json::{Turn, TurnBlock, TurnDelta};
use crate::ipc::visual_wire::{
    is_well_formed_show_id, is_well_formed_visual_id, VisualUnavailableReason,
};
use crate::model::notes::NoteKind;

/// The longest focus tag a Show names.
const MAX_TAG_BYTES: usize = 256;

/// What the connection that asked is, as the server knows it.
pub struct Asker<'a> {
    pub trust: PeerTrust,
    pub device_id: Option<&'a str>,
    pub conn_key: &'a str,
}

/// Answer a [`ClientMsg::VisualShow`]: route it, or send exactly one
/// `visual_unavailable` on `targeted_tx`. `hub` is `None` on a daemon with no
/// device hub. `primary_may_read(tag)` is the conversation gate of a session
/// this daemon hosts itself (an attach's own decision).
pub fn handle(
    msg: &ClientMsg,
    asker: &Asker<'_>,
    hub: Option<&DeviceHub>,
    primary_may_read: &dyn Fn(&str) -> bool,
    targeted_tx: &UnboundedSender<ServerMsg>,
    now: Instant,
) {
    let ClientMsg::VisualShow {
        host,
        tag,
        visual_id,
        show_id,
    } = msg
    else {
        return;
    };
    let answer = |reason: VisualUnavailableReason| {
        // Only well-formed ids and a short tag are echoed back.
        let _ = targeted_tx.send(ServerMsg::VisualUnavailable {
            host: host.clone(),
            tag: if tag.len() <= MAX_TAG_BYTES {
                tag.clone()
            } else {
                String::new()
            },
            visual_id: if is_well_formed_visual_id(visual_id) {
                visual_id.clone()
            } else {
                String::new()
            },
            show_id: if is_well_formed_show_id(show_id) {
                show_id.clone()
            } else {
                String::new()
            },
            reason,
        });
    };
    use VisualUnavailableReason as Why;

    // 1. Who is asking: a paired, active iPhone or iPad, and a request in shape.
    let (PeerTrust::Paired, Some(device_id), Some(hub)) = (asker.trust, asker.device_id, hub)
    else {
        return answer(Why::NotAllowed);
    };
    let registry = hub.registry();
    let kind_ok = registry
        .kind_of(device_id)
        .is_some_and(kind_may_send_pictures);
    let active = matches!(
        registry.standing(device_id),
        Some(crate::ipc::devices::DeviceStanding::Active)
    );
    if !(kind_ok && active)
        || registry.act_tier(device_id, now).0 == ActTier::Unknown
        || !is_well_formed_visual_id(visual_id)
        || !is_well_formed_show_id(show_id)
        || tag.len() > MAX_TAG_BYTES
    {
        return answer(Why::NotAllowed);
    }

    // 2. No host: a session on this Mac. V-S1 shows none; a kept focus is
    // never confirmed.
    let Some(host) = host.as_deref() else {
        return answer(if primary_may_read(tag) {
            Why::NotOnThisMac
        } else {
            Why::Kept
        });
    };

    // 3, 4, 5. The host, the focus, the allowance, the route.
    let router = hub.router();
    match router.host_egress(host) {
        None => return answer(Why::HostUnreachable),
        Some(egress) if egress != Egress::Personal => return answer(Why::NotAllowed),
        Some(_) => {}
    }
    if !router.publishes(host, tag) {
        return answer(Why::Kept);
    }
    let ask = ShowAsk {
        host,
        tag,
        visual_id,
        show_id,
        device_id,
        conn_key: asker.conn_key,
    };
    if let ShowRoute::Unavailable(reason) = router.route_visual_show(&ask, targeted_tx, now) {
        answer(reason);
    }
}

/// `msg` as a connection whose paired device is of `kind` may be written it
/// (`None`: no such record). An iPhone or an iPad is sent everything. Any
/// other kind never gets a visual note, a `visual_data`, or a
/// `visual_unavailable` other than `not_allowed` (the answer to its own Show,
/// which says nothing about any picture). `None`: not sent.
pub fn for_device_kind(msg: ServerMsg, kind: Option<DeviceKind>) -> Option<ServerMsg> {
    if kind.is_some_and(kind_may_send_pictures) {
        Some(msg)
    } else {
        without_visuals(msg)
    }
}

fn is_visual_note(block: &TurnBlock) -> bool {
    matches!(
        block,
        TurnBlock::Note {
            note_kind: NoteKind::Visual,
            ..
        }
    )
}

/// `msg` with every visual removed: the visual notes of a transcript frame,
/// a `visual_data`, and any `visual_unavailable` that is not `not_allowed`.
/// `None` when nothing is left of the frame.
pub fn without_visuals(msg: ServerMsg) -> Option<ServerMsg> {
    let strip = |turn: &mut Turn| turn.blocks.retain(|b| !is_visual_note(b));
    match msg {
        ServerMsg::SessionTurns {
            tag,
            mut turns,
            host,
        } => {
            turns.iter_mut().for_each(strip);
            Some(ServerMsg::SessionTurns { tag, turns, host })
        }
        ServerMsg::SessionTurnDelta {
            delta: TurnDelta::Note { block, .. } | TurnDelta::BlockAppended { block, .. },
            ..
        } if is_visual_note(&block) => None,
        ServerMsg::SessionTurnDelta {
            tag,
            delta: TurnDelta::TurnStarted { mut turn },
            host,
        } => {
            strip(&mut turn);
            Some(ServerMsg::SessionTurnDelta {
                tag,
                delta: TurnDelta::TurnStarted { turn },
                host,
            })
        }
        ServerMsg::VisualData { .. } => None,
        ServerMsg::VisualUnavailable { reason, .. }
            if reason != VisualUnavailableReason::NotAllowed =>
        {
            None
        }
        other => Some(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::devices::{DeviceRegistry, RevokedBy};
    use crate::ipc::visual_wire::{VisualKind, VisualOffer};
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::mpsc::unbounded_channel;

    const VID: &str = "v_3q2LxV0dQ6m8f1Zt4bKc9A";
    const SHOW: &str = "s_3q2LxV0dQ6m8f1Zt4bKc9A";
    const TAG: &str = "coordinator";

    struct World {
        _dir: tempfile::TempDir,
        hub: Arc<DeviceHub>,
    }

    fn world() -> World {
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(DeviceRegistry::load(dir.path().join("devices.json")).unwrap());
        let hub = DeviceHub::new(registry, Duration::from_secs(300), "127.0.0.1".into(), 1);
        World { _dir: dir, hub }
    }

    fn pair(w: &World, name: &str, kind: DeviceKind) -> String {
        w.hub
            .registry()
            .redeem(name, kind, None, None)
            .unwrap()
            .device_id
    }

    fn show(host: Option<&str>, show_id: &str) -> ClientMsg {
        ClientMsg::VisualShow {
            host: host.map(str::to_owned),
            tag: TAG.into(),
            visual_id: VID.into(),
            show_id: show_id.into(),
        }
    }

    /// Ask as `trust`/`device`; the one answer on the targeted queue, if any.
    fn ask(
        w: &World,
        trust: PeerTrust,
        device: Option<&str>,
        msg: ClientMsg,
        may_read: bool,
    ) -> Option<VisualUnavailableReason> {
        let (tx, mut rx) = unbounded_channel();
        handle(
            &msg,
            &Asker {
                trust,
                device_id: device,
                conn_key: "conn",
            },
            Some(&w.hub),
            &|_| may_read,
            &tx,
            Instant::now(),
        );
        match rx.try_recv() {
            Ok(ServerMsg::VisualUnavailable { reason, .. }) => Some(reason),
            Ok(other) => panic!("{other:?}"),
            Err(_) => None,
        }
    }

    fn connect_kobe(
        w: &World,
        egress: Egress,
        published: bool,
    ) -> tokio::sync::mpsc::UnboundedReceiver<crate::ipc::uplink_wire::UplinkFrame> {
        let (host_tx, host_rx) = unbounded_channel();
        w.hub.router().register("kobe", egress, host_tx);
        if published {
            let meta: crate::ipc::protocol::FocusMeta = serde_json::from_value(serde_json::json!({
                "tag": TAG, "display_name": "d", "agent_name": "cody", "is_built_in": false,
            }))
            .unwrap();
            w.hub.router().observe_published(
                "kobe",
                &ServerMsg::FocusRegistryUpdated {
                    focuses: vec![meta],
                    host: Some("kobe".into()),
                },
            );
        }
        host_rx
    }

    use VisualUnavailableReason as Why;

    #[test]
    fn only_a_paired_active_iphone_or_ipad_may_ask() {
        let w = world();
        let phone = pair(&w, "Phone", DeviceKind::Iphone);
        let pad = pair(&w, "Pad", DeviceKind::Ipad);
        let watch = pair(&w, "Watch", DeviceKind::Watch);
        let gone = pair(&w, "Old phone", DeviceKind::Iphone);
        w.hub.registry().revoke(&gone, RevokedBy::Operator).unwrap();
        let ask_as = |trust, dev: Option<&str>| ask(&w, trust, dev, show(Some("kobe"), SHOW), true);
        // No host connected: the iPhone and iPad get as far as `host_unreachable`.
        assert_eq!(
            ask_as(PeerTrust::Paired, Some(&phone)),
            Some(Why::HostUnreachable)
        );
        assert_eq!(
            ask_as(PeerTrust::Paired, Some(&pad)),
            Some(Why::HostUnreachable)
        );
        // Everyone else is `not_allowed`.
        assert_eq!(
            ask_as(PeerTrust::Paired, Some(&watch)),
            Some(Why::NotAllowed)
        );
        assert_eq!(
            ask_as(PeerTrust::Paired, Some(&gone)),
            Some(Why::NotAllowed)
        );
        assert_eq!(
            ask_as(PeerTrust::Paired, Some("dev_unknown")),
            Some(Why::NotAllowed)
        );
        assert_eq!(ask_as(PeerTrust::Paired, None), Some(Why::NotAllowed));
        for trust in [
            PeerTrust::Tcp,
            PeerTrust::OperatorApp,
            PeerTrust::LocalOther,
            PeerTrust::Routed,
        ] {
            assert_eq!(
                ask_as(trust, Some(&phone)),
                Some(Why::NotAllowed),
                "{trust:?}"
            );
        }
    }

    #[test]
    fn a_request_out_of_shape_is_not_allowed() {
        let w = world();
        let phone = pair(&w, "Phone", DeviceKind::Iphone);
        for bad in [
            ClientMsg::VisualShow {
                host: Some("kobe".into()),
                tag: TAG.into(),
                visual_id: "v_x".into(),
                show_id: SHOW.into(),
            },
            ClientMsg::VisualShow {
                host: Some("kobe".into()),
                tag: TAG.into(),
                visual_id: VID.into(),
                show_id: "s_x".into(),
            },
            ClientMsg::VisualShow {
                host: Some("kobe".into()),
                tag: "t".repeat(257),
                visual_id: VID.into(),
                show_id: SHOW.into(),
            },
        ] {
            assert_eq!(
                ask(&w, PeerTrust::Paired, Some(&phone), bad, true),
                Some(Why::NotAllowed)
            );
        }
    }

    #[test]
    fn no_host_is_not_on_this_mac_and_a_kept_focus_is_never_confirmed() {
        let w = world();
        let phone = pair(&w, "Phone", DeviceKind::Iphone);
        assert_eq!(
            ask(&w, PeerTrust::Paired, Some(&phone), show(None, SHOW), true),
            Some(Why::NotOnThisMac)
        );
        assert_eq!(
            ask(&w, PeerTrust::Paired, Some(&phone), show(None, SHOW), false),
            Some(Why::Kept)
        );
    }

    #[test]
    fn a_connected_personal_host_is_asked_and_the_phone_hears_nothing_yet() {
        let w = world();
        let phone = pair(&w, "Phone", DeviceKind::Iphone);
        let mut host_rx = connect_kobe(&w, Egress::Personal, true);
        // A fresh phone is on the View tier, and may Show.
        assert_eq!(
            ask(
                &w,
                PeerTrust::Paired,
                Some(&phone),
                show(Some("kobe"), SHOW),
                true
            ),
            None
        );
        match host_rx.try_recv().unwrap() {
            crate::ipc::uplink_wire::UplinkFrame::Request { msg, device_id, .. } => {
                assert_eq!(device_id.as_deref(), Some(phone.as_str()));
                assert!(matches!(msg, ClientMsg::VisualShow { host: None, .. }));
            }
            other => panic!("{other:?}"),
        }
        // The same tap again is `not_allowed`.
        assert_eq!(
            ask(
                &w,
                PeerTrust::Paired,
                Some(&phone),
                show(Some("kobe"), SHOW),
                true
            ),
            Some(Why::NotAllowed)
        );
        assert!(host_rx.try_recv().is_err());
    }

    #[test]
    fn a_focus_not_published_is_kept_and_a_work_host_is_not_allowed() {
        let w = world();
        let phone = pair(&w, "Phone", DeviceKind::Iphone);
        let _rx = connect_kobe(&w, Egress::Personal, false);
        assert_eq!(
            ask(
                &w,
                PeerTrust::Paired,
                Some(&phone),
                show(Some("kobe"), SHOW),
                true
            ),
            Some(Why::Kept)
        );
        let w = world();
        let phone = pair(&w, "Phone", DeviceKind::Iphone);
        let mut work_rx = connect_kobe(&w, Egress::Work, true);
        assert_eq!(
            ask(
                &w,
                PeerTrust::Paired,
                Some(&phone),
                show(Some("kobe"), SHOW),
                true
            ),
            Some(Why::NotAllowed)
        );
        assert!(work_rx.try_recv().is_err());
    }

    fn offer_note() -> TurnBlock {
        TurnBlock::Note {
            note_kind: NoteKind::Visual,
            text: "Picture shown to devices: Sheet".into(),
            ts: chrono::Utc::now(),
            visual: Some(VisualOffer {
                visual_id: VID.into(),
                visual_kind: VisualKind::Picture,
                title: Some("Sheet".into()),
                description: "d".into(),
                media_type: crate::ipc::act::images::ImageMediaType::Png,
                width: 2,
                height: 2,
                bytes: 10,
                expires_at: chrono::Utc::now(),
            }),
        }
    }

    fn turn_with(blocks: Vec<TurnBlock>) -> Turn {
        Turn {
            id: "t0".into(),
            user_input: "hi".into(),
            timestamp: None,
            blocks,
            is_complete: true,
            user_parts: Vec::new(),
            sent_from: None,
            origin: None,
            image_count: 0,
        }
    }

    #[test]
    fn a_device_that_is_not_a_phone_or_ipad_is_sent_no_visual_in_any_frame() {
        let text = || TurnBlock::text("hello");
        let turns = ServerMsg::SessionTurns {
            tag: TAG.into(),
            turns: vec![turn_with(vec![text(), offer_note(), text()])],
            host: Some("kobe".into()),
        };
        let started = ServerMsg::SessionTurnDelta {
            tag: TAG.into(),
            delta: TurnDelta::TurnStarted {
                turn: turn_with(vec![offer_note(), text()]),
            },
            host: None,
        };
        let appended = ServerMsg::SessionTurnDelta {
            tag: TAG.into(),
            delta: TurnDelta::BlockAppended {
                turn_id: "t0".into(),
                block: offer_note(),
            },
            host: None,
        };
        let noted = ServerMsg::SessionTurnDelta {
            tag: TAG.into(),
            delta: TurnDelta::Note {
                turn_id: None,
                block: offer_note(),
            },
            host: None,
        };
        let data = ServerMsg::VisualData {
            host: Some("kobe".into()),
            tag: TAG.into(),
            visual_id: VID.into(),
            show_id: SHOW.into(),
            media_type: crate::ipc::act::images::ImageMediaType::Png,
            width: 2,
            height: 2,
            data: "AAAA".into(),
        };
        let unavailable = |reason| ServerMsg::VisualUnavailable {
            host: Some("kobe".into()),
            tag: TAG.into(),
            visual_id: VID.into(),
            show_id: SHOW.into(),
            reason,
        };
        for kind in [
            None,
            Some(DeviceKind::Watch),
            Some(DeviceKind::Satellite),
            Some(DeviceKind::Unknown),
        ] {
            match for_device_kind(turns.clone(), kind) {
                Some(ServerMsg::SessionTurns { turns, .. }) => {
                    assert_eq!(turns[0].blocks, vec![text(), text()], "{kind:?}");
                }
                other => panic!("{other:?}"),
            }
            match for_device_kind(started.clone(), kind) {
                Some(ServerMsg::SessionTurnDelta {
                    delta: TurnDelta::TurnStarted { turn },
                    ..
                }) => {
                    assert_eq!(turn.blocks, vec![text()], "{kind:?}");
                }
                other => panic!("{other:?}"),
            }
            assert!(for_device_kind(appended.clone(), kind).is_none());
            assert!(for_device_kind(noted.clone(), kind).is_none());
            assert!(for_device_kind(data.clone(), kind).is_none());
            assert!(for_device_kind(unavailable(Why::Expired), kind).is_none());
            // The answer to its own Show says nothing about any picture.
            assert!(for_device_kind(unavailable(Why::NotAllowed), kind).is_some());
        }
        for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
            for msg in [
                turns.clone(),
                started.clone(),
                appended.clone(),
                noted.clone(),
                data.clone(),
                unavailable(Why::Expired),
            ] {
                let sent = for_device_kind(msg.clone(), Some(kind)).unwrap();
                assert_eq!(
                    serde_json::to_value(&sent).unwrap(),
                    serde_json::to_value(&msg).unwrap()
                );
            }
        }
    }
}
