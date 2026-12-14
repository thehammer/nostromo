//! The decision cards a primary holds for its work satellites.
//!
//! A work host's decision reaches the primary twice: a metadata shell on the
//! broadcast channel (no text), and, only while that Mac's gate allows, the
//! text as a `device_decision_card` on the uplink's `act_reply` frame. The
//! card is held **here, in memory only** (nothing is written to disk, a log or
//! a diagnostic except a count), bounded per host, and dropped when the
//! decision resolves, its deadline passes, or the host's uplink ends. It is
//! written only to a paired Act device the host accepts
//! (`DeviceHub::deliver_work_cards`); it is never on the broadcast channel, so
//! the push engine never sees it. See `docs/device-decisions.md`, "Work hosts".

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};

use crate::ipc::protocol::ServerMsg;

/// The most cards held for one host.
pub const MAX_CARDS_PER_HOST: usize = 64;

struct Held {
    request_id: String,
    card: ServerMsg,
    deadline: Option<DateTime<Utc>>,
    /// The devices this card was written to.
    delivered: HashSet<String>,
}

/// Do two cards say the same thing (to the same decision)?
fn same_card(a: &ServerMsg, b: &ServerMsg) -> bool {
    match (serde_json::to_value(a), serde_json::to_value(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The cards of every work host, oldest first within a host.
#[derive(Default)]
pub struct WorkCards {
    by_host: HashMap<String, Vec<Held>>,
}

impl WorkCards {
    /// Hold `card` for `host`'s request `request_id`, replacing an earlier
    /// card for the same request (the latest wins). The devices it was written
    /// to are remembered only when the replacement says the same thing: a
    /// re-broadcast of an unchanged decision writes nobody again. Expired cards
    /// go first; past the cap the oldest goes.
    pub fn put(
        &mut self,
        host: &str,
        request_id: &str,
        card: ServerMsg,
        deadline: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
    ) {
        self.prune(now);
        let held = self.by_host.entry(host.to_string()).or_default();
        let delivered = held
            .iter()
            .find(|h| h.request_id == request_id && same_card(&h.card, &card))
            .map(|h| h.delivered.clone())
            .unwrap_or_default();
        held.retain(|h| h.request_id != request_id);
        while held.len() >= MAX_CARDS_PER_HOST {
            held.remove(0);
        }
        held.push(Held {
            request_id: request_id.to_string(),
            card,
            deadline,
            delivered,
        });
    }

    /// Drop `host`'s cards whose pseudonymous tag `keep` refuses (the host's
    /// published registry no longer lists it). Answers how many went.
    pub fn retain_tags(&mut self, host: &str, keep: impl Fn(&str) -> bool) -> usize {
        let Some(held) = self.by_host.get_mut(host) else {
            return 0;
        };
        let before = held.len();
        held.retain(|h| matches!(&h.card, ServerMsg::DeviceDecisionCard { tag, .. } if keep(tag)));
        let gone = before - held.len();
        if held.is_empty() {
            self.by_host.remove(host);
        }
        gone
    }

    /// Claim the write of a card to `device_id`: `true` (and the device is
    /// noted as written) only while the card is still held and, unless
    /// `again`, not yet written to that device. Judged under one lock hold, so
    /// a card forgotten meanwhile is not written.
    pub fn claim(
        &mut self,
        host: &str,
        request_id: &str,
        device_id: &str,
        again: bool,
        now: DateTime<Utc>,
    ) -> bool {
        self.prune(now);
        let Some(h) = self
            .by_host
            .get_mut(host)
            .and_then(|held| held.iter_mut().find(|h| h.request_id == request_id))
        else {
            return false;
        };
        let first = h.delivered.insert(device_id.to_string());
        first || again
    }

    /// The decision resolved: its card is gone.
    pub fn forget(&mut self, host: &str, request_id: &str) {
        if let Some(held) = self.by_host.get_mut(host) {
            held.retain(|h| h.request_id != request_id);
            if held.is_empty() {
                self.by_host.remove(host);
            }
        }
    }

    /// The host's uplink ended or was replaced: all its cards are gone.
    pub fn forget_host(&mut self, host: &str) {
        self.by_host.remove(host);
    }

    /// Drop every card whose deadline has passed.
    pub fn prune(&mut self, now: DateTime<Utc>) {
        for held in self.by_host.values_mut() {
            held.retain(|h| h.deadline.is_none_or(|d| d > now));
        }
        self.by_host.retain(|_, held| !held.is_empty());
    }

    /// The cards still held (after pruning): `(host, request id, card)`, for
    /// `host` alone when given.
    pub fn live(
        &mut self,
        host: Option<&str>,
        now: DateTime<Utc>,
    ) -> Vec<(String, String, ServerMsg)> {
        self.prune(now);
        self.by_host
            .iter()
            .filter(|(h, _)| host.is_none_or(|only| only == h.as_str()))
            .flat_map(|(h, held)| {
                held.iter()
                    .map(|c| (h.clone(), c.request_id.clone(), c.card.clone()))
            })
            .collect()
    }

    /// Note that `device_id` was written this card.
    #[cfg(test)]
    pub fn mark_delivered(&mut self, host: &str, request_id: &str, device_id: &str) {
        if let Some(h) = self
            .by_host
            .get_mut(host)
            .and_then(|held| held.iter_mut().find(|h| h.request_id == request_id))
        {
            h.delivered.insert(device_id.to_string());
        }
    }

    /// Was this card written to `device_id`, and is it still held?
    pub fn delivered(
        &mut self,
        host: &str,
        request_id: &str,
        device_id: &str,
        now: DateTime<Utc>,
    ) -> bool {
        self.prune(now);
        self.by_host.get(host).is_some_and(|held| {
            held.iter()
                .any(|h| h.request_id == request_id && h.delivered.contains(device_id))
        })
    }

    /// How many cards are held (all hosts). The only thing a diagnostic says.
    pub fn len(&self) -> usize {
        self.by_host.values().map(Vec::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn card(id: &str) -> ServerMsg {
        ServerMsg::DeviceDecisionCard {
            tag: "f-00000000".into(),
            request_id: id.into(),
            prompt: "p".into(),
            detail: None,
            choices: vec![],
            host: Some("h".into()),
            deadline: None,
            agent_class: None,
            stays_on_host: None,
        }
    }

    #[test]
    fn a_host_holds_at_most_the_cap_and_the_oldest_goes_first() {
        let now = Utc::now();
        let mut c = WorkCards::default();
        for n in 0..(MAX_CARDS_PER_HOST + 5) {
            let id = format!("r{n}");
            c.put("h", &id, card(&id), None, now);
        }
        assert_eq!(c.len(), MAX_CARDS_PER_HOST);
        let live = c.live(Some("h"), now);
        assert!(live.iter().all(|(_, id, _)| id != "r0" && id != "r4"));
        assert!(live.iter().any(|(_, id, _)| id == "r5"));
    }

    #[test]
    fn a_resolved_request_and_a_lost_uplink_drop_their_cards() {
        let now = Utc::now();
        let mut c = WorkCards::default();
        c.put("h", "a", card("a"), None, now);
        c.put("h", "b", card("b"), None, now);
        c.put("k", "c", card("c"), None, now);
        c.forget("h", "a");
        assert_eq!(c.len(), 2);
        c.forget_host("h");
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn a_card_past_its_deadline_is_gone_and_is_not_delivered() {
        let now = Utc::now();
        let mut c = WorkCards::default();
        c.put("h", "a", card("a"), Some(now + Duration::seconds(5)), now);
        c.mark_delivered("h", "a", "dev");
        assert!(c.delivered("h", "a", "dev", now));
        let later = now + Duration::seconds(6);
        assert!(!c.delivered("h", "a", "dev", later));
        assert!(c.is_empty());
    }

    #[test]
    fn a_card_that_changed_is_delivered_to_nobody_and_one_that_did_not_keeps_its_devices() {
        let now = Utc::now();
        let mut c = WorkCards::default();
        c.put("h", "a", card("a"), None, now);
        c.mark_delivered("h", "a", "dev");
        c.put("h", "a", card("a"), None, now);
        assert_eq!(c.len(), 1);
        assert!(c.delivered("h", "a", "dev", now), "the same text: kept");
        let mut changed = card("a");
        if let ServerMsg::DeviceDecisionCard { prompt, .. } = &mut changed {
            *prompt = "other".into();
        }
        c.put("h", "a", changed, None, now);
        assert!(
            !c.delivered("h", "a", "dev", now),
            "new text: written again"
        );
    }

    #[test]
    fn a_claim_is_made_once_per_device_and_never_for_a_card_that_is_gone() {
        let now = Utc::now();
        let mut c = WorkCards::default();
        c.put("h", "a", card("a"), None, now);
        assert!(c.claim("h", "a", "dev", false, now));
        assert!(!c.claim("h", "a", "dev", false, now), "once");
        assert!(c.claim("h", "a", "dev", true, now), "a reconnect: again");
        c.forget("h", "a");
        assert!(!c.claim("h", "a", "dev", true, now), "forgotten: never");
    }

    #[test]
    fn cards_of_a_tag_the_host_stopped_listing_are_dropped() {
        let now = Utc::now();
        let mut c = WorkCards::default();
        c.put("h", "a", card("a"), None, now);
        assert_eq!(c.retain_tags("h", |t| t == "f-00000000"), 0);
        assert_eq!(c.len(), 1);
        assert_eq!(c.retain_tags("h", |_| false), 1);
        assert!(c.is_empty());
    }
}
