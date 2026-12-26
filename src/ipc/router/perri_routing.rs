//! The primary's routing of a Perri review read: one request, one answer.
//!
//! An accepted Act device asks a personal satellite for one open decision's
//! drafted review (`perri_review_read`). The read is routed under an opaque
//! request id bound to the device, the connection, the host and the decision;
//! the one answer (`perri_review_text`) is checked again here, against the
//! device's standing **now**, before the requesting connection alone is sent
//! it. Nothing here keeps or logs the text: the frame is relayed as it came,
//! or dropped and counted.

use super::*;
use crate::data::perri_decisions::device::ReviewWithheld;

/// How long a review read waits for its answer.
pub const PERRI_READ_TTL: Duration = Duration::from_secs(15);

/// A review read to route: the decision and who asked.
pub struct PerriReadAsk<'a> {
    pub host: &'a str,
    pub decision_id: &'a str,
    pub device_id: &'a str,
    pub conn_key: &'a str,
}

/// The typed refusal of a read, to the connection that asked.
pub fn review_withheld(host: &str, decision_id: &str, why: ReviewWithheld) -> ServerMsg {
    ServerMsg::PerriReviewText {
        host: Some(host.to_string()),
        decision_id: if crate::data::perri_decisions::valid_id(decision_id) {
            decision_id.to_string()
        } else {
            String::new()
        },
        review: None,
        withheld: Some(why),
    }
}

impl Router {
    /// May `device_id` read again now (two a second, burst five: the status
    /// read's rate)? Spends a token only when it may.
    pub fn take_perri_read(&self, device_id: &str, now: Instant) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let never = Duration::from_secs(u32::MAX as u64);
        inner
            .perri_reads
            .entry(device_id.to_string())
            .or_insert_with(|| {
                Bucket::new(
                    crate::ipc::act::ACT_STATUS_RATE,
                    crate::ipc::act::ACT_STATUS_BURST,
                    never,
                    now,
                )
            })
            .take(now)
            == Verdict::Allow
    }

    /// Route a review read to `ask.host`. `Err` (the caller answers the
    /// device): the host is not connected, is not personal, or too many reads
    /// are outstanding.
    pub fn route_perri_review_read(
        &self,
        ask: &PerriReadAsk<'_>,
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
                verb: Verb::PerriReviewRead,
                tag: None,
                expires: Some(now + PERRI_READ_TTL),
                approval_cards: false,
                device_id: Some(ask.device_id.to_string()),
                replay_end: None,
                visual: None,
                perri_decision: Some(ask.decision_id.to_string()),
            },
        );
        let request = UplinkFrame::Request {
            id: id.clone(),
            device_id: Some(ask.device_id.to_string()),
            msg: ClientMsg::PerriReviewRead {
                host: ask.host.to_string(),
                decision_id: ask.decision_id.to_string(),
            },
            replay_end: false,
        };
        if host_tx.send(request).is_err() {
            inner.out.remove(&id);
            return Err(HostUnavailableReason::NotConnected);
        }
        Ok(())
    }

    /// A `perri_review_text` reply from `record`'s uplink to request `id`.
    ///
    /// Dropped with nothing sent: an id that is not outstanding as a review
    /// read, was issued to another host, or is past its 15 seconds. Anything
    /// else uses the entry up (one answer per read) and then either delivers
    /// the frame, unchanged, to the requesting connection alone, or drops it
    /// and tells that connection `not_accepted`: a wrong binding, a work
    /// host, or a device that no longer holds Act or is no longer accepted by
    /// the host (`device_ok`, asked before the router's lock is taken). Never
    /// retained.
    pub fn accept_perri_review_reply(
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
        if entry.verb != Verb::PerriReviewRead || entry.perri_decision.is_none() {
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
        let decision = entry.perri_decision.unwrap_or_default();
        let tell = |why| {
            let _ = entry
                .requester
                .send(review_withheld(&record.name, &decision, why));
        };
        let ServerMsg::PerriReviewText {
            host, decision_id, ..
        } = &msg
        else {
            return Err(ReplyDrop::WrongVariant);
        };
        if host.as_deref() != Some(record.name.as_str()) || *decision_id != decision {
            tell(ReviewWithheld::NotAccepted);
            return Err(ReplyDrop::PerriText("wrong_binding"));
        }
        if record.egress != Egress::Personal {
            tell(ReviewWithheld::NotAccepted);
            return Err(ReplyDrop::WorkHost);
        }
        if device_ok != Some(true) {
            tell(ReviewWithheld::NotAccepted);
            return Err(ReplyDrop::PerriText("device_not_allowed"));
        }
        if entry.requester.is_closed() {
            return Err(ReplyDrop::UnknownId);
        }
        let _ = entry.requester.send(msg);
        Ok(())
    }
}
