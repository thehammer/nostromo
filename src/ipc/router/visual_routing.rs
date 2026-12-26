//! The primary's Show routing (agent visuals): one request, one answer.
//!
//! A Show is routed to the satellite that hosts the picture under an opaque
//! request id, bound to the device, the host, the focus tag, the picture and
//! the tap (`show_id`). The one answer is checked again here before the
//! requesting connection sees a byte of it. Nothing in this file keeps image
//! bytes: the base64 string is decoded to be measured and dropped, and the
//! original frame is relayed unchanged.

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use tracing::info;

use super::*;
use crate::ipc::act::images::{
    dimensions, ImageMediaType, IMAGE_BYTES_PER_HOUR, IMAGE_BYTES_PER_MINUTE,
};
use crate::ipc::visual_wire::VisualUnavailableReason;
use crate::visuals::{MAX_DELIVERED_BYTES, MAX_EDGE_PX};

/// The longest `data` a picture of [`MAX_DELIVERED_BYTES`] encodes to
/// (padded standard base64): measured before decoding.
const MAX_DATA_LEN: usize = 4 * MAX_DELIVERED_BYTES.div_ceil(3);

/// A Show to route: the tap, the picture and who tapped.
pub struct ShowAsk<'a> {
    pub host: &'a str,
    pub tag: &'a str,
    pub visual_id: &'a str,
    pub show_id: &'a str,
    pub device_id: &'a str,
    pub conn_key: &'a str,
}

/// What routing a Show came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowRoute {
    Sent,
    Unavailable(VisualUnavailableReason),
}

fn unavailable(
    host: &str,
    tag: &str,
    visual_id: &str,
    show_id: &str,
    reason: VisualUnavailableReason,
) -> ServerMsg {
    ServerMsg::VisualUnavailable {
        host: Some(host.to_string()),
        tag: tag.to_string(),
        visual_id: visual_id.to_string(),
        show_id: show_id.to_string(),
        reason,
    }
}

/// The bytes a device was delivered in the last minute and hour (older
/// entries are forgotten).
fn spent(queue: &mut VecDeque<(Instant, u64)>, now: Instant) -> (u64, u64) {
    let hour = Duration::from_secs(3600);
    let minute = Duration::from_secs(60);
    while queue
        .front()
        .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= hour)
    {
        queue.pop_front();
    }
    let total = queue.iter().map(|(_, n)| n).sum();
    let recent = queue
        .iter()
        .filter(|(at, _)| now.saturating_duration_since(*at) < minute)
        .map(|(_, n)| n)
        .sum();
    (recent, total)
}

/// Would `more` bytes keep `device` within 6 MiB a minute and 48 MiB an hour?
fn allowance_holds(inner: &mut Inner, device: &str, more: u64, now: Instant) -> bool {
    let queue = inner.visual_bytes.entry(device.to_string()).or_default();
    let (minute, hour) = spent(queue, now);
    minute + more <= IMAGE_BYTES_PER_MINUTE && hour + more <= IMAGE_BYTES_PER_HOUR
}

impl Router {
    /// Route a Show to `ask.host`. Refused here (and the caller answers the
    /// device): a host that is not connected, is not personal, does not
    /// publish the focus, a `show_id` seen before, a device whose allowance
    /// the largest possible picture would overspend, or too many requests
    /// outstanding. Nothing is spent yet: bytes are counted on delivery.
    pub fn route_visual_show(
        &self,
        ask: &ShowAsk<'_>,
        requester: &UnboundedSender<ServerMsg>,
        now: Instant,
    ) -> ShowRoute {
        use VisualUnavailableReason as Why;
        let mut inner = self.inner.lock().unwrap();
        inner
            .out
            .retain(|_, o| o.expires.is_none_or(|due| due > now));
        let Some(uplink) = inner.hosts.get(ask.host) else {
            return ShowRoute::Unavailable(Why::HostUnreachable);
        };
        if uplink.egress != Egress::Personal {
            return ShowRoute::Unavailable(Why::NotAllowed);
        }
        let host_tx = uplink.tx.clone();
        let published = !crate::ipc::peer::is_opaque_shape(ask.tag)
            && inner
                .published
                .get(ask.host)
                .is_some_and(|tags| tags.contains(ask.tag));
        if !published {
            return ShowRoute::Unavailable(Why::Kept);
        }
        // A tap is single use, from any connection, for a while.
        while inner
            .recent_shows
            .front()
            .is_some_and(|(_, at)| now.saturating_duration_since(*at) >= RECENT_SHOWS_TTL)
        {
            inner.recent_shows.pop_front();
        }
        if inner.recent_shows.iter().any(|(id, _)| id == ask.show_id) {
            return ShowRoute::Unavailable(Why::NotAllowed);
        }
        if !allowance_holds(&mut inner, ask.device_id, VISUAL_WORST_CASE_BYTES, now) {
            return ShowRoute::Unavailable(Why::RateLimited);
        }
        let by_requester = inner
            .out
            .values()
            .filter(|o| o.conn_key == ask.conn_key)
            .count();
        let by_host = inner.out.values().filter(|o| o.host == ask.host).count();
        if by_requester >= MAX_OUTSTANDING_PER_REQUESTER || by_host >= MAX_OUTSTANDING_PER_HOST {
            return ShowRoute::Unavailable(Why::RateLimited);
        }
        let id = new_request_id();
        inner.out.insert(
            id.clone(),
            Outstanding {
                requester: requester.clone(),
                conn_key: ask.conn_key.to_string(),
                host: ask.host.to_string(),
                verb: Verb::VisualShow,
                tag: Some(ask.tag.to_string()),
                expires: Some(now + VISUAL_SHOW_TTL),
                approval_cards: false,
                device_id: Some(ask.device_id.to_string()),
                replay_end: None,
                visual: Some(VisualBinding {
                    visual_id: ask.visual_id.to_string(),
                    show_id: ask.show_id.to_string(),
                }),
                perri_decision: None,
            },
        );
        inner.recent_shows.push_back((ask.show_id.to_string(), now));
        if inner.recent_shows.len() > RECENT_SHOWS_MAX {
            inner.recent_shows.pop_front();
        }
        let request = UplinkFrame::Request {
            id: id.clone(),
            device_id: Some(ask.device_id.to_string()),
            msg: ClientMsg::VisualShow {
                host: None,
                tag: ask.tag.to_string(),
                visual_id: ask.visual_id.to_string(),
                show_id: ask.show_id.to_string(),
            },
            replay_end: false,
        };
        if host_tx.send(request).is_err() {
            inner.out.remove(&id);
            return ShowRoute::Unavailable(Why::HostUnreachable);
        }
        ShowRoute::Sent
    }

    /// A `visual_data` or `visual_unavailable` reply from `record`'s uplink to
    /// request `id`.
    ///
    /// Dropped with nothing sent (the phone times out): an id that is not
    /// outstanding as a Show, was issued to another host, or is past its
    /// 15 seconds. Anything else uses the entry up first (one answer per
    /// Show, a repeat is `UnknownId`), and then either delivers the frame,
    /// unchanged, to the requesting connection alone, or tells that
    /// connection `not_allowed` (`kept` for a focus no longer published) and
    /// drops it. `device_ok(device_id)`: the device is still active and an
    /// iPhone or iPad; the hub is asked before the router's lock is taken.
    pub fn accept_visual_reply(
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
        if entry.verb != Verb::VisualShow || entry.visual.is_none() {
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
        let Some(binding) = entry.visual else {
            return Err(ReplyDrop::WrongVariant);
        };
        let tag = entry.tag.unwrap_or_default();
        let tell = |reason: VisualUnavailableReason| {
            let _ = entry.requester.send(unavailable(
                &record.name,
                &tag,
                &binding.visual_id,
                &binding.show_id,
                reason,
            ));
        };

        let (frame_host, frame_tag, frame_visual, frame_show) = match &msg {
            ServerMsg::VisualData {
                host,
                tag,
                visual_id,
                show_id,
                ..
            }
            | ServerMsg::VisualUnavailable {
                host,
                tag,
                visual_id,
                show_id,
                ..
            } => (host.as_deref(), tag, visual_id, show_id),
            _ => return Err(ReplyDrop::WrongVariant),
        };
        if frame_host != Some(record.name.as_str())
            || *frame_tag != tag
            || *frame_visual != binding.visual_id
            || *frame_show != binding.show_id
        {
            tell(VisualUnavailableReason::NotAllowed);
            return Err(ReplyDrop::Visual("wrong_binding"));
        }
        if record.egress != Egress::Personal {
            tell(VisualUnavailableReason::NotAllowed);
            return Err(ReplyDrop::WorkHost);
        }
        let published = !crate::ipc::peer::is_opaque_shape(&tag)
            && inner
                .published
                .get(&record.name)
                .is_some_and(|tags| tags.contains(&tag));
        if !published {
            tell(VisualUnavailableReason::Kept);
            return Err(ReplyDrop::Visual("not_published"));
        }
        if device_ok != Some(true) {
            tell(VisualUnavailableReason::NotAllowed);
            return Err(ReplyDrop::Visual("device_not_allowed"));
        }
        if entry.requester.is_closed() {
            return Err(ReplyDrop::UnknownId);
        }

        let ServerMsg::VisualData {
            media_type,
            width,
            height,
            data,
            ..
        } = &msg
        else {
            // A `visual_unavailable`: its reason is relayed as it is.
            let _ = entry.requester.send(msg);
            return Ok(());
        };
        let bytes_len = match checked_picture_len(*media_type, *width, *height, data) {
            Ok(n) => n,
            Err(why) => {
                tell(VisualUnavailableReason::NotAllowed);
                return Err(ReplyDrop::Visual(why));
            }
        };
        let device = device.unwrap_or_default();
        if !allowance_holds(&mut inner, &device, bytes_len, now) {
            tell(VisualUnavailableReason::RateLimited);
            return Err(ReplyDrop::Visual("over_allowance"));
        }
        inner
            .visual_bytes
            .entry(device)
            .or_default()
            .push_back((now, bytes_len));
        info!(
            host = %record.name,
            tag = %tag,
            visual_id = %binding.visual_id,
            bytes = bytes_len,
            "visual shown"
        );
        let _ = entry.requester.send(msg);
        Ok(())
    }
}

/// The decoded size of a `visual_data` that passes every check, or why not:
/// the base64 within its bound before it is decoded, standard padded base64,
/// 1 byte to 1 MiB, a PNG or JPEG signature that matches `media_type`, and
/// header dimensions equal to the frame's and within 1..=2048.
fn checked_picture_len(
    media_type: ImageMediaType,
    width: u32,
    height: u32,
    data: &str,
) -> Result<u64, &'static str> {
    if data.len() > MAX_DATA_LEN {
        return Err("data_too_long");
    }
    let bytes = STANDARD.decode(data).map_err(|_| "bad_base64")?;
    if bytes.is_empty() || bytes.len() > MAX_DELIVERED_BYTES {
        return Err("bad_size");
    }
    if !matches!(media_type, ImageMediaType::Png | ImageMediaType::Jpeg) {
        return Err("bad_media_type");
    }
    match dimensions(media_type, &bytes) {
        Some((w, h))
            if w == width
                && h == height
                && (1..=MAX_EDGE_PX).contains(&w)
                && (1..=MAX_EDGE_PX).contains(&h) =>
        {
            Ok(bytes.len() as u64)
        }
        _ => Err("bad_dimensions"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};

    const VID: &str = "v_3q2LxV0dQ6m8f1Zt4bKc9A";
    const SHOW: &str = "s_3q2LxV0dQ6m8f1Zt4bKc9A";
    const TAG: &str = "coordinator";

    fn encoded(format: image::ImageFormat, w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(w, h, image::Rgb([200, 30, 30]));
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut out, format)
            .unwrap();
        out.into_inner()
    }

    fn data_frame(host: &str, bytes: &[u8], media: ImageMediaType, w: u32, h: u32) -> ServerMsg {
        ServerMsg::VisualData {
            host: Some(host.into()),
            tag: TAG.into(),
            visual_id: VID.into(),
            show_id: SHOW.into(),
            media_type: media,
            width: w,
            height: h,
            data: STANDARD.encode(bytes),
        }
    }

    fn good_png() -> ServerMsg {
        data_frame(
            "kobe",
            &encoded(image::ImageFormat::Png, 2, 2),
            ImageMediaType::Png,
            2,
            2,
        )
    }

    struct Rig {
        router: Router,
        host_rx: UnboundedReceiver<UplinkFrame>,
        req_tx: UnboundedSender<ServerMsg>,
        req_rx: UnboundedReceiver<ServerMsg>,
        now: Instant,
    }

    impl Rig {
        fn new() -> Self {
            let router = Router::new();
            let (host_tx, host_rx) = unbounded_channel();
            router.register("kobe", Egress::Personal, host_tx);
            publish(&router, "kobe", TAG);
            let (req_tx, req_rx) = unbounded_channel();
            Self {
                router,
                host_rx,
                req_tx,
                req_rx,
                now: Instant::now(),
            }
        }

        fn ask(&self, show_id: &str, device: &str) -> ShowRoute {
            self.router.route_visual_show(
                &ShowAsk {
                    host: "kobe",
                    tag: TAG,
                    visual_id: VID,
                    show_id,
                    device_id: device,
                    conn_key: "conn-1",
                },
                &self.req_tx,
                self.now,
            )
        }

        /// Route a Show and return the request id the host was sent.
        fn routed(&mut self) -> String {
            assert_eq!(self.ask(SHOW, "dev-1"), ShowRoute::Sent);
            match self.host_rx.try_recv().unwrap() {
                UplinkFrame::Request {
                    id, msg, device_id, ..
                } => {
                    assert_eq!(device_id.as_deref(), Some("dev-1"));
                    assert!(matches!(msg, ClientMsg::VisualShow { host: None, .. }));
                    id
                }
                other => panic!("{other:?}"),
            }
        }

        fn reply(&self, id: &str, msg: ServerMsg, later: Duration) -> Result<(), ReplyDrop> {
            self.router.accept_visual_reply(
                &SatelliteRecord {
                    name: "kobe".into(),
                    egress: Egress::Personal,
                },
                id,
                msg,
                self.now + later,
                &|_| true,
            )
        }

        fn answer(&mut self) -> Option<ServerMsg> {
            self.req_rx.try_recv().ok()
        }
    }

    fn publish(router: &Router, host: &str, tag: &str) {
        let meta: crate::ipc::protocol::FocusMeta = serde_json::from_value(serde_json::json!({
            "tag": tag, "display_name": "d", "agent_name": "cody", "is_built_in": false,
        }))
        .unwrap();
        router.observe_published(
            host,
            &ServerMsg::FocusRegistryUpdated {
                focuses: vec![meta],
                host: Some(host.into()),
            },
        );
    }

    fn reason_of(msg: Option<ServerMsg>) -> VisualUnavailableReason {
        match msg {
            Some(ServerMsg::VisualUnavailable { reason, .. }) => reason,
            other => panic!("expected visual_unavailable, got {other:?}"),
        }
    }

    #[test]
    fn a_genuine_picture_is_delivered_unchanged_to_the_one_requester_and_once() {
        let mut rig = Rig::new();
        let id = rig.routed();
        let frame = good_png();
        assert_eq!(
            rig.reply(&id, frame.clone(), Duration::from_secs(1)),
            Ok(())
        );
        assert_eq!(
            serde_json::to_value(rig.answer().unwrap()).unwrap(),
            serde_json::to_value(&frame).unwrap()
        );
        // Single use: a second reply to the same id finds nothing.
        assert_eq!(
            rig.reply(&id, frame, Duration::from_secs(2)),
            Err(ReplyDrop::UnknownId)
        );
        assert!(rig.answer().is_none());
    }

    #[test]
    fn a_jpeg_is_delivered_too_and_spends_its_bytes() {
        let mut rig = Rig::new();
        let id = rig.routed();
        let jpeg = encoded(image::ImageFormat::Jpeg, 2, 2);
        let frame = data_frame("kobe", &jpeg, ImageMediaType::Jpeg, 2, 2);
        assert_eq!(rig.reply(&id, frame, Duration::ZERO), Ok(()));
        assert!(matches!(rig.answer(), Some(ServerMsg::VisualData { .. })));
        let mut inner = rig.router.inner.lock().unwrap();
        let (minute, hour) = spent(inner.visual_bytes.get_mut("dev-1").unwrap(), rig.now);
        assert_eq!((minute, hour), (jpeg.len() as u64, jpeg.len() as u64));
    }

    #[test]
    fn a_forged_reply_is_dropped_and_the_requester_is_told_not_allowed() {
        let png = encoded(image::ImageFormat::Png, 2, 2);
        let jpeg = encoded(image::ImageFormat::Jpeg, 2, 2);
        let mut cases: Vec<(&str, ServerMsg)> = Vec::new();
        let tweak = |f: &dyn Fn(&mut ServerMsg)| {
            let mut m = good_png();
            f(&mut m);
            m
        };
        cases.push((
            "wrong show_id",
            tweak(&|m| {
                if let ServerMsg::VisualData { show_id, .. } = m {
                    *show_id = "s_AAAAAAAAAAAAAAAAAAAAAA".into();
                }
            }),
        ));
        cases.push((
            "wrong visual_id",
            tweak(&|m| {
                if let ServerMsg::VisualData { visual_id, .. } = m {
                    *visual_id = "v_AAAAAAAAAAAAAAAAAAAAAA".into();
                }
            }),
        ));
        cases.push((
            "wrong tag",
            tweak(&|m| {
                if let ServerMsg::VisualData { tag, .. } = m {
                    *tag = "other".into();
                }
            }),
        ));
        cases.push((
            "wrong host",
            tweak(&|m| {
                if let ServerMsg::VisualData { host, .. } = m {
                    *host = Some("sendai".into());
                }
            }),
        ));
        cases.push((
            "no host",
            tweak(&|m| {
                if let ServerMsg::VisualData { host, .. } = m {
                    *host = None;
                }
            }),
        ));
        cases.push((
            "base64 over length",
            tweak(&|m| {
                if let ServerMsg::VisualData { data, .. } = m {
                    *data = "A".repeat(MAX_DATA_LEN + 4);
                }
            }),
        ));
        cases.push((
            "not base64",
            tweak(&|m| {
                if let ServerMsg::VisualData { data, .. } = m {
                    *data = "!!!not base64!!!".into();
                }
            }),
        ));
        cases.push((
            "empty",
            tweak(&|m| {
                if let ServerMsg::VisualData { data, .. } = m {
                    data.clear();
                }
            }),
        ));
        // Within the base64 bound but decoding over 1 MiB.
        let mut big = png.clone();
        big.resize(MAX_DELIVERED_BYTES + 1, 0);
        cases.push((
            "decoded over the cap",
            data_frame("kobe", &big, ImageMediaType::Png, 2, 2),
        ));
        cases.push((
            "jpeg labelled png",
            data_frame("kobe", &jpeg, ImageMediaType::Png, 2, 2),
        ));
        cases.push((
            "png labelled jpeg",
            data_frame("kobe", &png, ImageMediaType::Jpeg, 2, 2),
        ));
        cases.push((
            "unknown media type",
            data_frame("kobe", &png, ImageMediaType::Unknown, 2, 2),
        ));
        cases.push((
            "dimensions differ",
            data_frame("kobe", &png, ImageMediaType::Png, 3, 2),
        ));
        let wide = encoded(image::ImageFormat::Png, 2049, 1);
        cases.push((
            "over 2048 pixels",
            data_frame("kobe", &wide, ImageMediaType::Png, 2049, 1),
        ));
        for (what, frame) in cases {
            let mut rig = Rig::new();
            let id = rig.routed();
            let got = rig.reply(&id, frame, Duration::from_secs(1));
            assert!(matches!(got, Err(ReplyDrop::Visual(_))), "{what}: {got:?}");
            assert_eq!(
                reason_of(rig.answer()),
                VisualUnavailableReason::NotAllowed,
                "{what}"
            );
            assert!(rig.answer().is_none(), "{what}: exactly one answer");
            assert_eq!(rig.router.outstanding(), 0, "{what}: the entry is used up");
        }
    }

    #[test]
    fn a_reply_after_fifteen_seconds_is_dropped_and_says_nothing() {
        let mut rig = Rig::new();
        let id = rig.routed();
        assert_eq!(
            rig.reply(&id, good_png(), VISUAL_SHOW_TTL),
            Err(ReplyDrop::Expired)
        );
        assert!(rig.answer().is_none());
        assert_eq!(rig.router.outstanding(), 0);
    }

    #[test]
    fn a_reply_from_another_host_or_for_an_unknown_id_is_dropped_and_the_entry_stays() {
        let mut rig = Rig::new();
        let id = rig.routed();
        let other = SatelliteRecord {
            name: "sendai".into(),
            egress: Egress::Personal,
        };
        let got = rig
            .router
            .accept_visual_reply(&other, &id, good_png(), rig.now, &|_| true);
        assert_eq!(got, Err(ReplyDrop::ForeignHost));
        assert_eq!(
            rig.reply("nope", good_png(), Duration::ZERO),
            Err(ReplyDrop::UnknownId)
        );
        assert!(rig.answer().is_none());
        assert_eq!(rig.router.outstanding(), 1);
    }

    #[test]
    fn a_reply_for_a_dropped_requester_is_dropped() {
        let mut rig = Rig::new();
        let id = rig.routed();
        rig.router.drop_requester("conn-1");
        assert_eq!(rig.router.outstanding(), 0);
        assert_eq!(
            rig.reply(&id, good_png(), Duration::ZERO),
            Err(ReplyDrop::UnknownId)
        );
        assert!(rig.answer().is_none());
    }

    #[test]
    fn the_focus_kept_after_the_offer_answers_kept_and_a_gone_device_not_allowed() {
        let mut rig = Rig::new();
        let id = rig.routed();
        rig.router.observe_published(
            "kobe",
            &ServerMsg::FocusRegistryUpdated {
                focuses: vec![],
                host: Some("kobe".into()),
            },
        );
        assert!(rig.reply(&id, good_png(), Duration::ZERO).is_err());
        assert_eq!(reason_of(rig.answer()), VisualUnavailableReason::Kept);

        let mut rig = Rig::new();
        let id = rig.routed();
        let got = rig.router.accept_visual_reply(
            &SatelliteRecord {
                name: "kobe".into(),
                egress: Egress::Personal,
            },
            &id,
            good_png(),
            rig.now,
            &|_| false,
        );
        assert!(got.is_err());
        assert_eq!(reason_of(rig.answer()), VisualUnavailableReason::NotAllowed);
    }

    #[test]
    fn a_reason_is_relayed_and_one_this_build_does_not_know_goes_on_as_unknown() {
        let mut rig = Rig::new();
        let id = rig.routed();
        let future: ServerMsg = serde_json::from_value(serde_json::json!({
            "type": "visual_unavailable", "host": "kobe", "tag": TAG, "visual_id": VID,
            "show_id": SHOW, "reason": "something_new"
        }))
        .unwrap();
        assert_eq!(rig.reply(&id, future, Duration::ZERO), Ok(()));
        let relayed = serde_json::to_value(rig.answer().unwrap()).unwrap();
        assert_eq!(relayed["reason"], "unknown");

        let mut rig = Rig::new();
        let id = rig.routed();
        let expired = ServerMsg::VisualUnavailable {
            host: Some("kobe".into()),
            tag: TAG.into(),
            visual_id: VID.into(),
            show_id: SHOW.into(),
            reason: VisualUnavailableReason::Expired,
        };
        assert_eq!(rig.reply(&id, expired, Duration::ZERO), Ok(()));
        assert_eq!(reason_of(rig.answer()), VisualUnavailableReason::Expired);
    }

    #[test]
    fn a_tap_is_single_use_from_any_connection() {
        let mut rig = Rig::new();
        rig.routed();
        let (other_tx, _other_rx) = unbounded_channel();
        let again = rig.router.route_visual_show(
            &ShowAsk {
                host: "kobe",
                tag: TAG,
                visual_id: VID,
                show_id: SHOW,
                device_id: "dev-2",
                conn_key: "conn-2",
            },
            &other_tx,
            rig.now + Duration::from_secs(60),
        );
        assert_eq!(
            again,
            ShowRoute::Unavailable(VisualUnavailableReason::NotAllowed)
        );
        // Forgotten after fifteen minutes.
        let later = rig.router.route_visual_show(
            &ShowAsk {
                host: "kobe",
                tag: TAG,
                visual_id: VID,
                show_id: SHOW,
                device_id: "dev-2",
                conn_key: "conn-2",
            },
            &other_tx,
            rig.now + RECENT_SHOWS_TTL + Duration::from_secs(1),
        );
        assert_eq!(later, ShowRoute::Sent);
    }

    #[test]
    fn the_recent_show_ids_are_bounded() {
        let rig = Rig::new();
        for i in 0..(RECENT_SHOWS_MAX + 50) {
            let id = format!("s_{i:022}");
            let (tx, _rx) = unbounded_channel();
            // A fresh connection each time keeps the per-requester cap out of it.
            rig.router.route_visual_show(
                &ShowAsk {
                    host: "kobe",
                    tag: TAG,
                    visual_id: VID,
                    show_id: &id,
                    device_id: "dev-1",
                    conn_key: &format!("c{i}"),
                },
                &tx,
                rig.now,
            );
            rig.router.inner.lock().unwrap().out.clear();
        }
        assert_eq!(
            rig.router.inner.lock().unwrap().recent_shows.len(),
            RECENT_SHOWS_MAX
        );
    }

    #[test]
    fn what_cannot_be_routed_says_why_and_sends_no_request() {
        let mut rig = Rig::new();
        let ask = |rig: &Rig, host: &str, tag: &str, device: &str, show: &str| {
            rig.router.route_visual_show(
                &ShowAsk {
                    host,
                    tag,
                    visual_id: VID,
                    show_id: show,
                    device_id: device,
                    conn_key: "conn-9",
                },
                &rig.req_tx,
                rig.now,
            )
        };
        use VisualUnavailableReason as Why;
        assert_eq!(
            ask(&rig, "nowhere", TAG, "dev-1", "s_1AAAAAAAAAAAAAAAAAAAAA"),
            ShowRoute::Unavailable(Why::HostUnreachable)
        );
        assert_eq!(
            ask(
                &rig,
                "kobe",
                "not-published",
                "dev-1",
                "s_2AAAAAAAAAAAAAAAAAAAAA"
            ),
            ShowRoute::Unavailable(Why::Kept)
        );
        assert_eq!(
            ask(
                &rig,
                "kobe",
                "focus-abc123",
                "dev-1",
                "s_3AAAAAAAAAAAAAAAAAAAAA"
            ),
            ShowRoute::Unavailable(Why::Kept)
        );
        // A work host is never routed to.
        let (work_tx, mut work_rx) = unbounded_channel();
        rig.router.register("tokyo-work", Egress::Work, work_tx);
        publish(&rig.router, "tokyo-work", TAG);
        assert_eq!(
            ask(&rig, "tokyo-work", TAG, "dev-1", "s_4AAAAAAAAAAAAAAAAAAAAA"),
            ShowRoute::Unavailable(Why::NotAllowed)
        );
        assert!(work_rx.try_recv().is_err());
        // The allowance: the largest possible picture would overspend a minute.
        {
            let mut inner = rig.router.inner.lock().unwrap();
            inner
                .visual_bytes
                .entry("dev-1".into())
                .or_default()
                .push_back((rig.now, IMAGE_BYTES_PER_MINUTE - 1000));
        }
        assert_eq!(
            ask(&rig, "kobe", TAG, "dev-1", "s_5AAAAAAAAAAAAAAAAAAAAA"),
            ShowRoute::Unavailable(Why::RateLimited)
        );
        // Another device is not held to it.
        assert_eq!(
            ask(&rig, "kobe", TAG, "dev-2", "s_6AAAAAAAAAAAAAAAAAAAAA"),
            ShowRoute::Sent
        );
        assert!(matches!(
            rig.host_rx.try_recv(),
            Ok(UplinkFrame::Request { .. })
        ));
        assert!(
            rig.host_rx.try_recv().is_err(),
            "only the allowed Show was routed"
        );
    }

    #[test]
    fn the_hour_allowance_holds_after_the_minute_one_has_passed() {
        let rig = Rig::new();
        {
            let mut inner = rig.router.inner.lock().unwrap();
            let q = inner.visual_bytes.entry("dev-1".into()).or_default();
            q.push_back((rig.now, IMAGE_BYTES_PER_HOUR - 1000));
        }
        let later = rig.now + Duration::from_secs(120);
        let got = rig.router.route_visual_show(
            &ShowAsk {
                host: "kobe",
                tag: TAG,
                visual_id: VID,
                show_id: SHOW,
                device_id: "dev-1",
                conn_key: "c",
            },
            &rig.req_tx,
            later,
        );
        assert_eq!(
            got,
            ShowRoute::Unavailable(VisualUnavailableReason::RateLimited)
        );
    }

    #[test]
    fn a_show_is_never_a_generic_routed_read() {
        let mut rig = Rig::new();
        let show = ClientMsg::VisualShow {
            host: Some("kobe".into()),
            tag: TAG.into(),
            visual_id: VID.into(),
            show_id: SHOW.into(),
        };
        assert_eq!(crate::ipc::router::client_host(&show), None);
        let got = rig
            .router
            .route("kobe", show, &rig.req_tx, "conn-1", rig.now);
        assert_eq!(got, Routed::NotRoutable);
        assert!(
            rig.host_rx.try_recv().is_err(),
            "nothing was sent to the host"
        );
        assert_eq!(rig.router.outstanding(), 0);
    }

    #[test]
    fn a_visual_reply_never_goes_through_the_generic_path() {
        let mut rig = Rig::new();
        let id = rig.routed();
        let got = rig.router.accept_routed_reply(
            &SatelliteRecord {
                name: "kobe".into(),
                egress: Egress::Personal,
            },
            &id,
            good_png(),
            &SensitiveTags::default(),
            rig.now,
        );
        assert_eq!(got, Err(ReplyDrop::WrongVariant));
        let error = ServerMsg::Error {
            message: "x".into(),
        };
        let got = rig.router.accept_routed_reply(
            &SatelliteRecord {
                name: "kobe".into(),
                egress: Egress::Personal,
            },
            &id,
            error,
            &SensitiveTags::default(),
            rig.now,
        );
        assert_eq!(got, Err(ReplyDrop::WrongVariant));
        assert!(rig.answer().is_none());
    }
}
