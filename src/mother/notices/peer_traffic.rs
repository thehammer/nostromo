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
//! loop is audited and logged; no session is told anything. A user turn in one
//! focus clears that focus only: a partner it was exchanging with stays
//! flagged until its own window passes.
//!
//! No I/O and no clock but the `now` passed in.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use jonesy_core::{Event, Facts};

use crate::ipc::session_manager::{PeerReceipt, TurnAuthor, TurnEvent};
use crate::mother::audit::MotherAuditEvent;
use crate::mother::origin::is_tag_like;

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
/// Message ids remembered for repeat detection (the oldest are dropped).
pub const MAX_SEEN: usize = MAX_RECEIPTS;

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

/// A focus tag that can be part of a subject: the codebase's own tag rule
/// ([`is_tag_like`]: non-empty, bounded, alphanumerics and `: . _ -`). Every
/// character it allows is safe in `peer://<to>/<from>`: the subject's
/// separator is `/`, which the rule rejects, and [`OUTSIDE`] starts with `~`,
/// which it rejects too, so a tag can never collide with it.
pub fn valid_tag(tag: &str) -> bool {
    is_tag_like(tag)
}

/// The event announcing `receipt` for the session `to`; `None` when a tag
/// cannot be part of a subject. `sender_turn` is left out when the sender is
/// outside. The event carries no id: repeats are the ledger's to drop, and an
/// id would spend the hub's shared repeat memory.
pub fn event_of(to: &str, receipt: &PeerReceipt, sender_turn: TurnKind, now: i64) -> Option<Event> {
    if !valid_tag(to) || receipt.from.as_deref().is_some_and(|f| !valid_tag(f)) {
        return None;
    }
    let from_part = receipt.from.as_deref().unwrap_or(OUTSIDE);
    let mut facts = Facts::new();
    facts.insert("to".to_owned(), to.into());
    if let Some(from) = &receipt.from {
        facts.insert("from".to_owned(), from.as_str().into());
    }
    facts.insert("outside".to_owned(), receipt.from.is_none().into());
    facts.insert("bytes".to_owned(), receipt.bytes.into());
    facts.insert("hops".to_owned(), receipt.hops.into());
    facts.insert("began_turn".to_owned(), receipt.began_turn.into());
    if receipt.from.is_some() {
        facts.insert("sender_turn".to_owned(), sender_turn.as_str().into());
    }
    Some(Event {
        source: SOURCE.to_owned(),
        id: None,
        kind: KIND.to_owned(),
        subject: format!("{SUBJECT_PREFIX}{to}/{from_part}"),
        time_ms: now,
        facts,
        content: None,
        waking: false,
        stage: None,
        append: false,
    })
}

/// One hosted message: `from` sent it to `to`.
#[derive(Debug)]
struct Rec {
    at: i64,
    seq: u64,
    from: String,
    to: String,
}

/// What the loop rule remembers. In memory only.
#[derive(Debug, Default)]
pub struct PeerLedger {
    /// Hosted messages (sender a focus, not the receiver), oldest first.
    receipts: VecDeque<Rec>,
    /// Receipts seen, hosted or not: orders a message against a user turn
    /// even when they share a millisecond.
    seq: u64,
    /// Where each focus's last user turn fell: (time, receipts seen by then).
    last_user: BTreeMap<String, (i64, u64)>,
    kind: BTreeMap<String, TurnKind>,
    /// A peer message that began a turn is waiting for that turn's `Started`.
    armed: BTreeSet<String>,
    outside: BTreeMap<String, u64>,
    flagged: BTreeSet<String>,
    /// When each focus last sent, received or had a user turn: what lets a
    /// quiet focus's state be dropped (it is recreated on its next message).
    touched: BTreeMap<String, i64>,
    /// `(to, msg_id)` already observed, oldest first. A repeat is not counted.
    seen: VecDeque<(String, String)>,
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
        match event {
            TurnEvent::Started { author } => {
                let armed = self.armed.remove(tag);
                let kind = if armed && matches!(author, TurnAuthor::Cli) {
                    TurnKind::Peer
                } else {
                    hint
                };
                self.kind.insert(tag.to_owned(), kind);
                if kind == TurnKind::User {
                    self.touched.insert(tag.to_owned(), now);
                    self.last_user.insert(tag.to_owned(), (now, self.seq));
                    return self.evaluate(now, Some(tag));
                }
            }
            TurnEvent::Completed | TurnEvent::Discarded => {
                self.armed.remove(tag);
                self.kind.insert(tag.to_owned(), TurnKind::None);
            }
            TurnEvent::Exited => {
                self.armed.remove(tag);
                self.kind.remove(tag);
            }
            TurnEvent::Peer(_) | TurnEvent::SessionStarted => {}
        }
        Vec::new()
    }

    /// Whether this is the first time the message `msg_id` to `to` is seen.
    /// A message with no id is never a repeat. Remembered in memory only,
    /// the oldest forgotten past [`MAX_SEEN`].
    pub fn first_seen(&mut self, to: &str, msg_id: Option<&str>) -> bool {
        let Some(id) = msg_id else {
            return true;
        };
        if self.seen.iter().any(|(t, i)| t == to && i == id) {
            return false;
        }
        self.seen.push_back((to.to_owned(), id.to_owned()));
        while self.seen.len() > MAX_SEEN {
            self.seen.pop_front();
        }
        true
    }

    /// A peer message reached `to`. Returns the audit lines it causes. Every
    /// message is counted and audited; a tag that cannot be part of a subject
    /// is kept out of the audit line (and out of the loop rule, whose audit
    /// lines name tags).
    pub fn on_receipt(&mut self, to: &str, receipt: &PeerReceipt, now: i64) -> Vec<PeerAudit> {
        self.seq += 1;
        self.touched.insert(to.to_owned(), now);
        if let Some(from) = &receipt.from {
            self.touched.insert(from.clone(), now);
        }
        if receipt.began_turn {
            self.armed.insert(to.to_owned());
        }
        let sender_turn = receipt
            .from
            .as_deref()
            .map(|f| self.sender_turn(f).as_str());
        let from_ok = receipt.from.as_deref().is_none_or(valid_tag);
        let to_ok = valid_tag(to);
        let sender = match (&receipt.from, receipt.unverified) {
            (Some(_), _) => "focus",
            (None, true) => "unverified",
            (None, false) => "outside",
        };
        let mut audits = vec![MotherAuditEvent::PeerMessageObserved {
            focus: to_ok.then(|| to.to_owned()),
            from_focus: receipt.from.clone().filter(|f| valid_tag(f)),
            sender,
            unpublishable: !(to_ok && from_ok),
            began_turn: receipt.began_turn,
            sender_turn,
            bytes: receipt.bytes,
            hops: receipt.hops,
        }];
        match receipt.from.as_deref() {
            Some(from) if from != to && from_ok && to_ok => {
                self.receipts.push_back(Rec {
                    at: now,
                    seq: self.seq,
                    from: from.to_owned(),
                    to: to.to_owned(),
                });
                self.prune(now);
            }
            Some(_) => {}
            None => *self.outside.entry(to.to_owned()).or_default() += 1,
        }
        audits.extend(self.evaluate(now, None));
        audits
    }

    /// Prune, and clear what went quiet.
    pub fn tick(&mut self, now: i64) -> Vec<PeerAudit> {
        self.prune(now);
        self.evaluate(now, None)
    }

    /// `tag` is gone for good.
    pub fn forget(&mut self, tag: &str) {
        self.receipts.retain(|r| r.from != tag && r.to != tag);
        self.last_user.remove(tag);
        self.kind.remove(tag);
        self.armed.remove(tag);
        self.outside.remove(tag);
        self.flagged.remove(tag);
        self.touched.remove(tag);
    }

    /// Whether the ledger holds any state for `tag`.
    pub fn holds(&self, tag: &str) -> bool {
        self.touched.contains_key(tag)
            || self.last_user.contains_key(tag)
            || self.armed.contains(tag)
            || self.outside.contains_key(tag)
            || self.flagged.contains(tag)
            || self.kind.contains_key(tag)
            || self.receipts.iter().any(|r| r.from == tag || r.to == tag)
    }

    /// The kind of turn `tag` was last heard in.
    pub fn sender_turn(&self, tag: &str) -> TurnKind {
        self.kind.get(tag).copied().unwrap_or_default()
    }

    /// How many messages from outside `tag` has received.
    pub fn outside_count(&self, tag: &str) -> u64 {
        self.outside.get(tag).copied().unwrap_or(0)
    }

    /// Whether `tag` is flagged as in a suspected loop.
    pub fn is_flagged(&self, tag: &str) -> bool {
        self.flagged.contains(tag)
    }

    fn prune(&mut self, now: i64) {
        while self
            .receipts
            .front()
            .is_some_and(|r| r.at < now - LOOP_WINDOW_MS)
        {
            self.receipts.pop_front();
        }
        while self.receipts.len() > MAX_RECEIPTS {
            self.receipts.pop_front();
        }
        // A focus with nothing inside the window keeps no state (a flagged
        // one is cleared by `evaluate`, which also needs `flagged`).
        let idle: Vec<String> = self
            .touched
            .iter()
            .filter(|&(_, &at)| at < now - LOOP_WINDOW_MS)
            .map(|(tag, _)| tag.clone())
            .collect();
        for tag in idle {
            self.touched.remove(&tag);
            self.last_user.remove(&tag);
            self.armed.remove(&tag);
            self.outside.remove(&tag);
            if self.kind.get(&tag) == Some(&TurnKind::None) {
                self.kind.remove(&tag);
            }
        }
    }

    /// Whether `r` lies inside `tag`'s unattended span.
    fn in_span(&self, tag: &str, r: &Rec, now: i64) -> bool {
        if r.at < now - LOOP_WINDOW_MS {
            return false;
        }
        self.last_user.get(tag).is_none_or(|&(_, seq)| r.seq > seq)
    }

    /// Both ends' spans hold `r`.
    fn in_both_spans(&self, r: &Rec, now: i64) -> bool {
        self.in_span(&r.from, r, now) && self.in_span(&r.to, r, now)
    }

    /// Trip new loops and clear flagged focuses that are no longer engaged.
    /// `user_turn_in` names the focus a user turn just began in.
    fn evaluate(&mut self, now: i64, user_turn_in: Option<&str>) -> Vec<PeerAudit> {
        let mut received: BTreeMap<&str, usize> = BTreeMap::new();
        let mut sent: BTreeMap<&str, usize> = BTreeMap::new();
        for r in &self.receipts {
            if self.in_span(&r.to, r, now) {
                *received.entry(r.to.as_str()).or_default() += 1;
            }
            if self.in_span(&r.from, r, now) {
                *sent.entry(r.from.as_str()).or_default() += 1;
            }
        }
        let engaged: BTreeSet<String> = received
            .iter()
            .filter(|&(tag, &n)| {
                n >= LOOP_MIN_EACH_WAY && sent.get(tag).is_some_and(|&m| m >= LOOP_MIN_EACH_WAY)
            })
            .map(|(tag, _)| (*tag).to_owned())
            .collect();

        // Connected groups of engaged focuses linked by a hosted message.
        let mut group_of: BTreeMap<&str, &str> =
            engaged.iter().map(|t| (t.as_str(), t.as_str())).collect();
        fn root<'a>(map: &BTreeMap<&'a str, &'a str>, mut t: &'a str) -> &'a str {
            while map[t] != t {
                t = map[t];
            }
            t
        }
        let mut linked: BTreeSet<&str> = BTreeSet::new();
        for r in &self.receipts {
            if engaged.contains(&r.from) && engaged.contains(&r.to) && self.in_both_spans(r, now) {
                let (a, b) = (root(&group_of, &r.from), root(&group_of, &r.to));
                if a != b {
                    group_of.insert(a, b);
                }
                linked.insert(r.from.as_str());
                linked.insert(r.to.as_str());
            }
        }
        let mut groups: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
        for tag in &linked {
            groups
                .entry(root(&group_of, tag))
                .or_default()
                .insert((*tag).to_owned());
        }

        let mut audits = Vec::new();
        let mut trips = Vec::new();
        for members in groups.into_values().filter(|m| m.len() >= 2) {
            if members.iter().any(|m| !self.flagged.contains(m)) {
                let messages = self
                    .receipts
                    .iter()
                    .filter(|r| {
                        members.contains(&r.from)
                            && members.contains(&r.to)
                            && self.in_both_spans(r, now)
                    })
                    .count();
                trips.push((members, messages));
            }
        }
        for (members, messages) in trips {
            self.flagged.extend(members.iter().cloned());
            audits.push(MotherAuditEvent::PeerLoopSuspected {
                focuses: members.into_iter().collect(),
                messages,
                window_s: (LOOP_WINDOW_MS / 1000) as u64,
            });
        }
        let cleared: Vec<String> = self
            .flagged
            .iter()
            .filter(|t| !engaged.contains(*t))
            .cloned()
            .collect();
        for tag in cleared {
            self.flagged.remove(&tag);
            let reason = if user_turn_in == Some(tag.as_str()) {
                "user_turn"
            } else {
                "quiet"
            };
            audits.push(MotherAuditEvent::PeerLoopCleared { focus: tag, reason });
        }
        audits
    }
}
