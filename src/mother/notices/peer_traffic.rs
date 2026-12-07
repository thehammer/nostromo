//! Peer messages between sessions, as the plane sees them (observation only).
//!
//! A message one Claude session sends another travels on the CLI's own
//! transport; the plane cannot hold or deliver it. The session manager hears
//! each one a hosted session receives and hands the engine a
//! [`PeerReceipt`] (facts, never text). This module turns a receipt into a
//! facts-only `peer.received` event on `peer://<to>/<from>`, and keeps the
//! small ledger behind the loop rule: two or more focuses that have each sent
//! and received at least [`LOOP_MIN_EACH_WAY`] messages among themselves within
//! [`LOOP_WINDOW_MS`], with no user turn, are a suspected loop. A suspected
//! loop is audited and logged; no session is told anything.
//!
//! No I/O and no clock but the `now` passed in.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use jonesy_core::{Event, Facts};

use crate::ipc::session_manager::{PeerReceipt, TurnEvent};
use crate::mother::audit::MotherAuditEvent;

pub const SUBJECT_PREFIX: &str = "peer://";
pub const SOURCE: &str = "peer";
pub const KIND: &str = "peer.received";
/// The subject's sender part for a message from no focus. Never a valid tag.
pub const OUTSIDE: &str = "~outside";
/// How far back a focus's unattended span reaches.
pub const LOOP_WINDOW_MS: i64 = 15 * 60_000;
/// Messages a focus must have received and sent, each, to be engaged.
pub const LOOP_MIN_EACH_WAY: usize = 6;
/// Receipts kept (the oldest are dropped).
pub const MAX_RECEIPTS: usize = 1024;

/// An audit line the ledger asks for.
pub type PeerAudit = MotherAuditEvent;

/// The kind of turn a focus was in, as the engine last heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TurnKind {
    User,
    Event,
    Peer,
    Other,
    #[default]
    None,
}

impl TurnKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TurnKind::User => "user",
            TurnKind::Event => "event",
            TurnKind::Peer => "peer",
            TurnKind::Other => "other",
            TurnKind::None => "none",
        }
    }
}

/// A focus tag that can be part of a subject: `[A-Za-z0-9][A-Za-z0-9._-]*`.
pub fn valid_tag(tag: &str) -> bool {
    let mut chars = tag.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// A uuid in its `8-4-4-4-12` hex form.
pub fn valid_msg_id(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// The event announcing `receipt` for the session `to`; `None` when a tag
/// cannot be part of a subject. `sender_turn` is left out when the sender is
/// outside.
pub fn event_of(
    to: &str,
    receipt: &PeerReceipt,
    sender_turn: TurnKind,
    now: i64,
) -> Option<Event> {
    let _ = (to, receipt, sender_turn, now);
    todo!()
}

/// What the loop rule remembers. In memory only.
#[derive(Debug, Default)]
pub struct PeerLedger {
    _todo: BTreeMap<String, ()>,
    _ring: VecDeque<()>,
    _flagged: BTreeSet<String>,
}

impl PeerLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// A turn event in `tag`'s session; `hint` is the kind of turn a
    /// `Started` is when it was not begun by a peer message.
    pub fn on_turn(
        &mut self,
        tag: &str,
        event: &TurnEvent,
        hint: TurnKind,
        now: i64,
    ) -> Vec<PeerAudit> {
        let _ = (tag, event, hint, now);
        todo!()
    }

    /// A peer message reached `to`. Returns the audit lines it causes.
    pub fn on_receipt(&mut self, to: &str, receipt: &PeerReceipt, now: i64) -> Vec<PeerAudit> {
        let _ = (to, receipt, now);
        todo!()
    }

    /// Prune, and clear what went quiet.
    pub fn tick(&mut self, now: i64) -> Vec<PeerAudit> {
        let _ = now;
        todo!()
    }

    /// `tag` is gone for good.
    pub fn forget(&mut self, tag: &str) {
        let _ = tag;
        todo!()
    }

    /// The kind of turn `tag` was last heard in.
    pub fn sender_turn(&self, tag: &str) -> TurnKind {
        let _ = tag;
        todo!()
    }

    /// How many messages from outside `tag` has received.
    pub fn outside_count(&self, tag: &str) -> u64 {
        let _ = tag;
        todo!()
    }

    /// Whether `tag` is flagged as in a suspected loop.
    pub fn is_flagged(&self, tag: &str) -> bool {
        let _ = tag;
        todo!()
    }
}

#[allow(dead_code)]
fn _facts(_: Facts) {}
