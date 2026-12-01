//! The checks the primary and the satellite both apply to a signed action:
//! what it is, the text rules, freshness and the signature. Each answers the
//! [`ActRefusal`] the device is told.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use std::collections::VecDeque;
use std::time::Instant;

use super::proof::{self, PublicKey};
use super::{ActKind, ActProof, ActRefusal};
use super::{ACT_EXPIRY, ACT_FORWARD_SKEW, ACT_MAX_TEXT_BYTES, ACT_MAX_TEXT_SCALARS};
use crate::ipc::protocol::ClientMsg;
use crate::ipc::router::{Bucket, Verdict};

/// A signed action as both sides read it.
#[derive(Debug, Clone, Copy)]
pub struct Action<'a> {
    pub kind: ActKind,
    pub host: &'a str,
    pub tag: &'a str,
    /// The text of a send; `None` for a stop.
    pub text: Option<&'a str>,
    /// The turn a stop names, if any.
    pub turn_id: Option<&'a str>,
    pub proof: &'a ActProof,
}

impl<'a> Action<'a> {
    /// The signed action `msg` carries, if it is one.
    pub fn of(msg: &'a ClientMsg) -> Option<Self> {
        match msg {
            ClientMsg::DeviceActSend {
                host,
                tag,
                text,
                proof,
            } => Some(Self {
                kind: ActKind::Send,
                host,
                tag,
                text: Some(text),
                turn_id: None,
                proof,
            }),
            ClientMsg::DeviceActStop {
                host,
                tag,
                turn_id,
                proof,
            } => Some(Self {
                kind: ActKind::Stop,
                host,
                tag,
                text: None,
                turn_id: turn_id.as_deref(),
                proof,
            }),
            _ => None,
        }
    }

    /// The bytes the body hash covers: a send's text, a stop's `turn_id` (or nothing).
    pub fn body(&self) -> &'a [u8] {
        match self.kind {
            ActKind::Send => self.text.unwrap_or_default().as_bytes(),
            ActKind::Stop => self.turn_id.unwrap_or_default().as_bytes(),
        }
    }

    /// Does the proof sign this action for `device_id`, as addressed to
    /// `host` (the verifier's own idea of the host: a satellite passes its own
    /// name, so an action signed for another host fails)?
    pub fn verify(&self, key: &PublicKey, device_id: &str, host: &str) -> bool {
        signed_bytes(self, device_id, host)
            .is_some_and(|msg| proof::verify(key, &msg, &self.proof.sig))
    }

    /// The shape checks every side makes before the signature: the id, then
    /// a send's text.
    pub fn check_shape(&self) -> Result<(), ActRefusal> {
        if !proof::is_action_id(&self.proof.action_id) {
            return Err(ActRefusal::Malformed);
        }
        if self.tag.is_empty() || self.tag.len() > 256 {
            return Err(ActRefusal::Malformed);
        }
        if self.turn_id.is_some_and(|t| t.is_empty() || t.len() > 128) {
            return Err(ActRefusal::Malformed);
        }
        match self.text {
            Some(text) => check_text(text),
            None => Ok(()),
        }
    }
}

/// base64url(SHA-256(body)).
pub fn body_sha256(body: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(body))
}

/// The canonical bytes of `action` by `device_id` for `host`; `None` when a
/// field holds a control character (never signed).
pub fn signed_bytes(action: &Action<'_>, device_id: &str, host: &str) -> Option<Vec<u8>> {
    proof::action_bytes(
        action.kind.as_str(),
        device_id,
        host,
        action.tag,
        &action.proof.action_id,
        action.proof.created_at_ms,
        &body_sha256(action.body()),
    )
    .ok()
}

/// A message's text: at most 8,000 Unicode scalars and 32 KiB, no NUL, not
/// blank (`too_long` / `malformed`); and not a slash command (`slash_command`:
/// those stay on the host).
pub fn check_text(text: &str) -> Result<(), ActRefusal> {
    if text.len() > ACT_MAX_TEXT_BYTES || text.chars().count() > ACT_MAX_TEXT_SCALARS {
        return Err(ActRefusal::TooLong);
    }
    if text.contains('\0') || text.trim().is_empty() {
        return Err(ActRefusal::Malformed);
    }
    if text.trim_start().starts_with('/') {
        return Err(ActRefusal::SlashCommand);
    }
    Ok(())
}

/// Is an action made at `created_at_ms` fresh at `now_ms`? Older than 120 s is
/// `expired`, more than 10 s ahead is `clock_skew`.
pub fn check_fresh(created_at_ms: u64, now_ms: u64) -> Result<(), ActRefusal> {
    if now_ms.saturating_sub(created_at_ms) > ACT_EXPIRY.as_millis() as u64 {
        return Err(ActRefusal::Expired);
    }
    if created_at_ms.saturating_sub(now_ms) > ACT_FORWARD_SKEW.as_millis() as u64 {
        return Err(ActRefusal::ClockSkew);
    }
    Ok(())
}

/// One device's rate limits, across every host (the primary keeps one per
/// device; each satellite keeps its own with the same numbers): a message
/// every 2 s and 120 actions in any rolling hour. A refused action spends
/// nothing.
#[derive(Debug)]
pub struct DeviceLimits {
    messages: Bucket,
    hour: VecDeque<Instant>,
    status: Bucket,
}

impl DeviceLimits {
    pub fn new(now: Instant) -> Self {
        // A sustain window no sender reaches: a device is refused, never closed.
        let never = std::time::Duration::from_secs(u32::MAX as u64);
        Self {
            messages: Bucket::new(
                super::ACT_MESSAGE_RATE,
                super::ACT_MESSAGE_BURST,
                never,
                now,
            ),
            hour: VecDeque::new(),
            status: Bucket::new(super::ACT_STATUS_RATE, super::ACT_STATUS_BURST, never, now),
        }
    }

    /// May an action of `kind` go ahead at `now`? Spends a token only when it may.
    pub fn take_action(&mut self, kind: ActKind, now: Instant) -> bool {
        while self
            .hour
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= super::ACT_HOUR)
        {
            self.hour.pop_front();
        }
        if self.hour.len() >= super::ACT_HOURLY_ACTIONS {
            return false;
        }
        if kind == ActKind::Send && self.messages.take(now) != Verdict::Allow {
            return false;
        }
        self.hour.push_back(now);
        true
    }

    /// May a status read go ahead at `now`?
    pub fn take_status(&mut self, now: Instant) -> bool {
        self.status.take(now) == Verdict::Allow
    }

    /// Nothing left to remember: the limits would allow anything now.
    pub fn is_idle(&self, now: Instant) -> bool {
        self.hour
            .back()
            .is_none_or(|t| now.saturating_duration_since(*t) >= super::ACT_HOUR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_limited_to_8000_scalars_32_kib_no_nul_and_no_slash_command() {
        assert_eq!(check_text("hello"), Ok(()));
        assert_eq!(check_text(&"é".repeat(8_000)), Ok(()));
        assert_eq!(check_text(&"a".repeat(8_001)), Err(ActRefusal::TooLong));
        // The widest scalars: 8,000 of them are 32,000 bytes, inside 32 KiB.
        assert_eq!(check_text(&"😀".repeat(8_000)), Ok(()));
        assert_eq!(check_text(&"😀".repeat(8_001)), Err(ActRefusal::TooLong));
        assert_eq!(check_text("a\0b"), Err(ActRefusal::Malformed));
        assert_eq!(check_text("   "), Err(ActRefusal::Malformed));
        assert_eq!(check_text("/clear"), Err(ActRefusal::SlashCommand));
        assert_eq!(check_text("  /model x"), Err(ActRefusal::SlashCommand));
        assert_eq!(check_text("\n\t/compact"), Err(ActRefusal::SlashCommand));
        assert_eq!(check_text("use /tmp please"), Ok(()));
    }

    #[test]
    fn a_device_may_send_one_message_per_2_s_and_120_actions_an_hour() {
        let t0 = Instant::now();
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::Send, t0));
        assert!(!l.take_action(ActKind::Send, t0 + std::time::Duration::from_millis(1_900)));
        assert!(l.take_action(ActKind::Send, t0 + std::time::Duration::from_secs(2)));
        // Stops are not messages: only the hour counts them.
        let mut l = DeviceLimits::new(t0);
        for i in 0..120 {
            assert!(
                l.take_action(ActKind::Stop, t0 + std::time::Duration::from_millis(i)),
                "{i}"
            );
        }
        assert!(!l.take_action(ActKind::Stop, t0 + std::time::Duration::from_secs(10)));
        assert!(!l.take_action(ActKind::Send, t0 + std::time::Duration::from_secs(3599)));
        // An hour after the first, one slot is free again.
        assert!(l.take_action(ActKind::Stop, t0 + super::super::ACT_HOUR));
        assert!(!l.take_action(ActKind::Stop, t0 + super::super::ACT_HOUR));
    }

    #[test]
    fn a_refused_send_spends_no_hourly_slot() {
        let t0 = Instant::now();
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::Send, t0));
        for _ in 0..500 {
            assert!(!l.take_action(ActKind::Send, t0));
        }
        assert_eq!(l.hour.len(), 1);
    }

    #[test]
    fn an_action_is_fresh_for_120_s_and_may_be_up_to_10_s_ahead() {
        let now = 1_700_000_000_000;
        assert_eq!(check_fresh(now - 119_000, now), Ok(()));
        assert_eq!(check_fresh(now - 120_000, now), Ok(()));
        assert_eq!(check_fresh(now - 120_001, now), Err(ActRefusal::Expired));
        assert_eq!(check_fresh(now - 121_000, now), Err(ActRefusal::Expired));
        assert_eq!(check_fresh(now + 10_000, now), Ok(()));
        assert_eq!(check_fresh(now + 11_000, now), Err(ActRefusal::ClockSkew));
    }
}
