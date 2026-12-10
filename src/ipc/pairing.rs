//! The primary daemon's in-memory table of open pairings.
//!
//! A pairing lives only in daemon memory. It is owned by the connection that
//! started it and reported back to that connection when it ends. Nothing here
//! touches a clock or a socket: every operation takes `now`, and outcomes go
//! to the issuer's targeted channel.

use std::time::{Duration, Instant};

use rand::Rng;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::UnboundedSender;

use super::devices::{
    ct_eq, random_token, DeviceKind, Egress, PairOutcomeKind, PairRefusedReason, SatelliteAdmin,
};
use super::protocol::ServerMsg;

/// How long a code works.
pub const PAIRING_TTL: Duration = Duration::from_secs(5 * 60);
/// How long an expired code is remembered, so a late attempt hears `expired`.
const TOMBSTONE_TTL: Duration = Duration::from_secs(60 * 60);
/// Wrong attempts a pairing survives.
pub const MAX_WRONG_ATTEMPTS: u32 = 5;

struct Open {
    id: String,
    code_hash: [u8; 32],
    name_hint: Option<String>,
    kind: DeviceKind,
    admin: Option<SatelliteAdmin>,
    egress: Option<Egress>,
    expires_at: Instant,
    /// The issuing connection's key.
    issuer: String,
    /// For one relayed by a satellite (W10): the satellite's own key.
    origin: Option<String>,
    outcome_tx: UnboundedSender<ServerMsg>,
    challenge: String,
    proof_answered: bool,
    matched_device: Option<String>,
    /// The socket that answered the proof: only it may use the match to replace
    /// a device, so someone else holding the code cannot pre-empt it.
    proof_socket: Option<u64>,
    wrong: u32,
    /// A code a phone asked for to pair a watch: redeemable by the HTTP watch
    /// path only, never over a WebSocket `Pair`. Single use like any code.
    watch_for: Option<String>,
    /// Started by a secure issuer: a local admin connection on the primary,
    /// or a satellite whose uplink was TLS and whose token was secured. Only
    /// such a code may secure (rotate the token of) a paired device.
    issuer_secure: bool,
}

impl Open {
    fn finish(&self, outcome: PairOutcomeKind, paired: Option<(&str, DeviceKind, bool)>) {
        let (name, kind, replaced) = match paired {
            Some((n, k, r)) => (Some(n.to_string()), Some(k), r),
            None => (None, None, false),
        };
        let _ = self.outcome_tx.send(ServerMsg::DevicePairOutcome {
            pairing_id: self.id.clone(),
            outcome,
            name,
            kind,
            replaced,
        });
    }
}

/// What a `PairCheck` answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckAnswer {
    Offer {
        name_hint: Option<String>,
        challenge: String,
        /// Present only in the answer to the first proof on a code.
        knows_device: Option<bool>,
    },
    Refused(PairRefusedReason),
}

/// A pairing taken by a successful `Pair`; it has already left the table.
pub struct Taken {
    pairing: Open,
    pub kind: DeviceKind,
    pub admin: Option<SatelliteAdmin>,
    pub egress: Option<Egress>,
    pub name_hint: Option<String>,
    /// The active record the phone proved it holds, for `replace: true`.
    pub matched_device: Option<String>,
}

impl Taken {
    /// The phone that asked for this code, when it is a watch pairing one asked for.
    pub fn watch_for(&self) -> Option<&str> {
        self.pairing.watch_for.as_deref()
    }

    /// Tell the issuer the device paired.
    pub fn notify_paired(&self, final_name: &str, replaced: bool) {
        self.pairing.finish(
            PairOutcomeKind::Paired,
            Some((final_name, self.kind, replaced)),
        );
    }
}

impl Taken {
    /// Tell the issuer the code secured the paired device `name` (its token
    /// was replaced over TLS; the record is kept).
    pub fn notify_secured(&self, name: &str, kind: DeviceKind) {
        self.pairing
            .finish(PairOutcomeKind::Secured, Some((name, kind, false)));
    }

    /// Tell the issuer the code was redeemed but the device could not be saved.
    pub fn notify_failed(&self) {
        self.pairing.finish(PairOutcomeKind::Failed, None);
    }
}

/// Which codes may secure a paired record (token rotation).
#[derive(Debug, Clone, Copy)]
pub enum RotationClass<'a> {
    /// A phone or iPad: a phone code (never a watch's or a satellite's).
    Phone,
    /// A satellite: a satellite code whose name hint is this name
    /// (case-insensitive).
    Satellite { name: &'a str },
}

/// Why a code did not secure a paired record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationRefused {
    /// No open pairing of the right class matches (a wrong try).
    Invalid,
    /// The code expired (a wrong try, like any code that matches no open one).
    Expired,
    /// The code matches but its issuer is not secure: not used up, no wrong try.
    IssuerNotSecure,
}

/// An open pairing's identity, for the reply to `DevicePairStart`.
#[derive(Debug, Clone)]
pub struct Started {
    pub pairing_id: String,
    /// Digits only (`123456`).
    pub code: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

pub struct PairingTable {
    ttl: Duration,
    open: Vec<Open>,
    tombstones: Vec<([u8; 32], Instant)>,
}

impl Default for PairingTable {
    fn default() -> Self {
        Self::new(PAIRING_TTL)
    }
}

fn hash_code(code: &str) -> [u8; 32] {
    Sha256::digest(normalize_code(code).as_bytes()).into()
}

/// Digits only: `123 456` is `123456`.
pub fn normalize_code(code: &str) -> String {
    code.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// Open pairings one satellite connection may hold, and per local client behind it.
pub const MAX_OPEN_PER_ISSUER: usize = 16;
pub const MAX_OPEN_PER_ORIGIN: usize = 4;

impl PairingTable {
    pub fn new(ttl: Duration) -> Self {
        Self {
            ttl,
            open: Vec::new(),
            tombstones: Vec::new(),
        }
    }

    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    pub fn open_count(&self) -> usize {
        self.open.len()
    }

    /// [`Self::start`] for a pairing a *satellite* relays, capped so a network
    /// peer cannot pile up pairings (each new code is checked against every
    /// open one): `None` when `issuer` already has [`MAX_OPEN_PER_ISSUER`]
    /// open, or `(issuer, origin)` has [`MAX_OPEN_PER_ORIGIN`].
    #[allow(clippy::too_many_arguments)]
    pub fn start_capped(
        &mut self,
        issuer: &str,
        origin: Option<String>,
        outcome_tx: UnboundedSender<ServerMsg>,
        name_hint: Option<String>,
        kind: DeviceKind,
        admin: Option<SatelliteAdmin>,
        egress: Option<Egress>,
        issuer_secure: bool,
        now: Instant,
    ) -> Option<Started> {
        self.sweep(now);
        let by_issuer = self.open.iter().filter(|o| o.issuer == issuer).count();
        let by_origin = self
            .open
            .iter()
            .filter(|o| o.issuer == issuer && o.origin == origin)
            .count();
        if by_issuer >= MAX_OPEN_PER_ISSUER || by_origin >= MAX_OPEN_PER_ORIGIN {
            return None;
        }
        Some(self.start(
            issuer,
            origin,
            outcome_tx,
            name_hint,
            kind,
            admin,
            egress,
            issuer_secure,
            now,
        ))
    }

    /// Open a pairing owned by `issuer`. The code is six digits, distinct from
    /// every code open or remembered. `issuer_secure`: see [`Open`].
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        issuer: &str,
        origin: Option<String>,
        outcome_tx: UnboundedSender<ServerMsg>,
        name_hint: Option<String>,
        kind: DeviceKind,
        admin: Option<SatelliteAdmin>,
        egress: Option<Egress>,
        issuer_secure: bool,
        now: Instant,
    ) -> Started {
        self.start_inner(
            issuer,
            origin,
            outcome_tx,
            name_hint,
            kind,
            admin,
            egress,
            None,
            issuer_secure,
            now,
        )
    }

    /// Open a pairing a phone asked for, for a **watch**: locked to the watch
    /// HTTP redeem, owned by the phone's connection `issuer`. At most one is
    /// open per phone: a new one cancels the phone's previous one (its issuer
    /// is told `cancelled`).
    pub fn start_watch(
        &mut self,
        issuer: &str,
        phone_device: &str,
        outcome_tx: UnboundedSender<ServerMsg>,
        now: Instant,
    ) -> Started {
        self.sweep(now);
        let (previous, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|o| o.watch_for.as_deref() == Some(phone_device));
        self.open = kept;
        for o in previous {
            o.finish(PairOutcomeKind::Cancelled, None);
        }
        self.start_inner(
            issuer,
            None,
            outcome_tx,
            None,
            DeviceKind::Watch,
            None,
            None,
            Some(phone_device.to_string()),
            false,
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start_inner(
        &mut self,
        issuer: &str,
        origin: Option<String>,
        outcome_tx: UnboundedSender<ServerMsg>,
        name_hint: Option<String>,
        kind: DeviceKind,
        admin: Option<SatelliteAdmin>,
        egress: Option<Egress>,
        watch_for: Option<String>,
        issuer_secure: bool,
        now: Instant,
    ) -> Started {
        self.prune(now);
        let mut rng = rand::thread_rng();
        let (code, code_hash) = loop {
            let code = format!("{:06}", rng.gen_range(0..1_000_000u32));
            let hash = hash_code(&code);
            let clash = self.open.iter().any(|o| ct_eq(&o.code_hash, &hash))
                || self.tombstones.iter().any(|(h, _)| ct_eq(h, &hash));
            if !clash {
                break (code, hash);
            }
        };
        let id = format!("pair_{}", &random_token()[..10]);
        self.open.push(Open {
            id: id.clone(),
            code_hash,
            name_hint,
            kind,
            admin,
            egress,
            expires_at: now + self.ttl,
            issuer: issuer.to_string(),
            origin,
            outcome_tx,
            challenge: random_token(),
            proof_answered: false,
            matched_device: None,
            proof_socket: None,
            wrong: 0,
            watch_for,
            issuer_secure,
        });
        Started {
            pairing_id: id,
            code,
            expires_at: chrono::Utc::now()
                + chrono::Duration::from_std(self.ttl).unwrap_or(chrono::Duration::minutes(5)),
        }
    }

    /// Cancel a pairing; honoured only for the connection that owns it and,
    /// for a pairing a satellite relayed, the local client (`origin`) that
    /// started it.
    pub fn cancel(&mut self, pairing_id: &str, caller: &str, origin: Option<&str>) -> bool {
        let Some(i) = self.open.iter().position(|o| {
            o.id == pairing_id && o.issuer == caller && o.origin.as_deref() == origin
        }) else {
            return false;
        };
        let gone = self.open.remove(i);
        gone.finish(PairOutcomeKind::Cancelled, None);
        true
    }

    /// The connection `key` went away: cancel every pairing it owns, or that a
    /// satellite relayed with it as origin.
    pub fn drop_connection(&mut self, key: &str) {
        let (gone, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|o| o.issuer == key || o.origin.as_deref() == Some(key));
        self.open = kept;
        for o in gone {
            o.finish(PairOutcomeKind::ConnectionLost, None);
        }
    }

    /// Expire what is due; forget old tombstones.
    pub fn sweep(&mut self, now: Instant) {
        let (due, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|o| o.expires_at <= now);
        self.open = kept;
        for o in due {
            self.tombstones.push((o.code_hash, now));
            o.finish(PairOutcomeKind::Expired, None);
        }
        self.prune(now);
    }

    fn prune(&mut self, now: Instant) {
        self.tombstones
            .retain(|(_, at)| now.duration_since(*at) < TOMBSTONE_TTL);
    }

    /// A `PairCheck`. A correct code never uses the pairing up; a wrong one
    /// counts toward the lockout. `proof_matcher(challenge, code)` is asked at
    /// most once per pairing, and only when a proof arrived.
    pub fn check(
        &mut self,
        code: &str,
        proof: Option<&str>,
        proof_matcher: impl FnOnce(&str, &str, &str) -> Option<String>,
        now: Instant,
    ) -> CheckAnswer {
        self.check_from(0, code, proof, proof_matcher, now)
    }

    /// [`PairingTable::check`] from the socket `socket`.
    pub fn check_from(
        &mut self,
        socket: u64,
        code: &str,
        proof: Option<&str>,
        proof_matcher: impl FnOnce(&str, &str, &str) -> Option<String>,
        now: Instant,
    ) -> CheckAnswer {
        self.sweep(now);
        let Some(i) = self.find(code) else {
            return self.wrong_code(code);
        };
        let o = &mut self.open[i];
        let mut knows_device = None;
        if let Some(proof) = proof {
            if !o.proof_answered {
                o.proof_answered = true;
                o.proof_socket = Some(socket);
                o.matched_device = proof_matcher(&o.challenge, &normalize_code(code), proof);
                knows_device = Some(o.matched_device.is_some());
            }
        }
        CheckAnswer::Offer {
            name_hint: o.name_hint.clone(),
            challenge: o.challenge.clone(),
            knows_device,
        }
    }

    /// A `Pair`: take the pairing out of the table. The caller redeems it in
    /// the registry and then calls [`Taken::notify_paired`].
    pub fn take(
        &mut self,
        code: &str,
        kind: DeviceKind,
        replace: bool,
        now: Instant,
    ) -> Result<Taken, PairRefusedReason> {
        self.take_from(0, code, kind, replace, now)
    }

    /// [`PairingTable::take`] from the socket `socket`: a proof answered on
    /// another socket does not count for `replace`.
    pub fn take_from(
        &mut self,
        socket: u64,
        code: &str,
        kind: DeviceKind,
        replace: bool,
        now: Instant,
    ) -> Result<Taken, PairRefusedReason> {
        self.sweep(now);
        let Some(i) = self.find(code) else {
            return Err(match self.wrong_code(code) {
                CheckAnswer::Refused(r) => r,
                CheckAnswer::Offer { .. } => PairRefusedReason::Invalid,
            });
        };
        // A phone cannot redeem a satellite's code, nor the reverse: that is a
        // wrong code as far as the redeemer can tell. A WebSocket `Pair` makes
        // a phone, an iPad or a satellite only: a watch is made by the HTTP
        // path (`take_watch`), so a code locked to a watch, a `Pair` that says
        // `watch` and one that says a kind this daemon does not know are all
        // wrong codes too.
        if self.open[i].kind.is_satellite() != kind.is_satellite()
            || self.open[i].watch_for.is_some()
            || !(kind.is_satellite() || kind.is_phone_or_ipad())
        {
            self.count_wrong();
            return Err(PairRefusedReason::Invalid);
        }
        let o = self.open.remove(i);
        let matched = if replace && o.proof_socket == Some(socket) {
            o.matched_device.clone()
        } else {
            None
        };
        Ok(Taken {
            kind,
            admin: o.admin,
            egress: o.egress,
            name_hint: o.name_hint.clone(),
            matched_device: matched,
            pairing: o,
        })
    }

    /// A token rotation's code: take the open pairing of `class` that `code`
    /// opens, from a secure issuer. A code that matches nothing, or matches a
    /// pairing of another class (or a satellite code naming another host), is
    /// a wrong try against every open pairing, as for a `Pair`. A match whose
    /// issuer is not secure is refused without using it up or counting a try.
    pub fn take_for_rotation(
        &mut self,
        code: &str,
        class: RotationClass<'_>,
        now: Instant,
    ) -> Result<Taken, RotationRefused> {
        self.sweep(now);
        let Some(i) = self.find(code) else {
            return Err(match self.wrong_code(code) {
                CheckAnswer::Refused(PairRefusedReason::Expired) => RotationRefused::Expired,
                _ => RotationRefused::Invalid,
            });
        };
        let o = &self.open[i];
        let fits = o.watch_for.is_none()
            && match class {
                RotationClass::Phone => !o.kind.is_satellite(),
                RotationClass::Satellite { name } => {
                    o.kind.is_satellite()
                        && o.name_hint
                            .as_deref()
                            .is_some_and(|hint| hint.eq_ignore_ascii_case(name))
                }
            };
        if !fits {
            self.count_wrong();
            return Err(RotationRefused::Invalid);
        }
        if !o.issuer_secure {
            return Err(RotationRefused::IssuerNotSecure);
        }
        let o = self.open.remove(i);
        Ok(Taken {
            kind: o.kind,
            admin: o.admin,
            egress: o.egress,
            name_hint: o.name_hint.clone(),
            matched_device: None,
            pairing: o,
        })
    }

    /// A redeem over the HTTP watch path: the device is **always** a watch,
    /// whatever the client said. Redeems a code locked to a watch, or a Mac's
    /// (unlocked) phone code; a satellite's enrolment code is a wrong code.
    pub fn take_watch(&mut self, code: &str, now: Instant) -> Result<Taken, PairRefusedReason> {
        self.sweep(now);
        let Some(i) = self.find(code) else {
            return Err(match self.wrong_code(code) {
                CheckAnswer::Refused(r) => r,
                CheckAnswer::Offer { .. } => PairRefusedReason::Invalid,
            });
        };
        if self.open[i].kind.is_satellite() {
            self.count_wrong();
            return Err(PairRefusedReason::Invalid);
        }
        let o = self.open.remove(i);
        Ok(Taken {
            kind: DeviceKind::Watch,
            admin: None,
            egress: None,
            name_hint: None,
            matched_device: None,
            pairing: o,
        })
    }

    fn find(&self, code: &str) -> Option<usize> {
        let hash = hash_code(code);
        let mut found = None;
        for (i, o) in self.open.iter().enumerate() {
            if ct_eq(&o.code_hash, &hash) {
                found = Some(i);
            }
        }
        found
    }

    /// A code that matches no open pairing: `expired` when a tombstone matches,
    /// otherwise `invalid`, and it counts against every open pairing.
    fn wrong_code(&mut self, code: &str) -> CheckAnswer {
        let hash = hash_code(code);
        let expired = self.tombstones.iter().any(|(h, _)| ct_eq(h, &hash));
        self.count_wrong();
        CheckAnswer::Refused(if expired {
            PairRefusedReason::Expired
        } else {
            PairRefusedReason::Invalid
        })
    }

    /// A wrong code cannot be pinned on one pairing, so it counts against every
    /// pairing open now; the ones that reach the limit are removed.
    fn count_wrong(&mut self) {
        for o in &mut self.open {
            o.wrong += 1;
        }
        let (locked, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|o| o.wrong >= MAX_WRONG_ATTEMPTS);
        self.open = kept;
        for o in locked {
            o.finish(PairOutcomeKind::LockedOut, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    fn never(_: &str, _: &str, _: &str) -> Option<String> {
        None
    }

    struct Fixture {
        table: PairingTable,
        rx: mpsc::UnboundedReceiver<ServerMsg>,
        now: Instant,
        started: Started,
    }

    fn fixture() -> Fixture {
        let mut table = PairingTable::new(Duration::from_secs(300));
        let (tx, rx) = mpsc::unbounded_channel();
        let now = Instant::now();
        let started = table.start(
            "conn-a",
            None,
            tx,
            Some("Kitchen".into()),
            DeviceKind::Iphone,
            None,
            None,
            true,
            now,
        );
        Fixture {
            table,
            rx,
            now,
            started,
        }
    }

    fn outcome(rx: &mut mpsc::UnboundedReceiver<ServerMsg>) -> PairOutcomeKind {
        match rx.try_recv() {
            Ok(ServerMsg::DevicePairOutcome { outcome, .. }) => outcome,
            other => panic!("expected an outcome, got {other:?}"),
        }
    }

    #[test]
    fn a_code_is_six_digits_and_accepts_a_spaced_form() {
        let f = fixture();
        assert_eq!(f.started.code.len(), 6);
        assert!(f.started.code.chars().all(|c| c.is_ascii_digit()));
        let spaced = format!("{} {}", &f.started.code[..3], &f.started.code[3..]);
        let mut f = f;
        let a = f.table.check(&spaced, None, never, f.now);
        assert!(matches!(a, CheckAnswer::Offer { .. }));
    }

    #[test]
    fn a_correct_check_never_uses_the_code_up() {
        let mut f = fixture();
        for _ in 0..3 {
            let a = f.table.check(&f.started.code.clone(), None, never, f.now);
            assert!(
                matches!(a, CheckAnswer::Offer { name_hint: Some(ref n), .. } if n == "Kitchen")
            );
        }
        assert!(f
            .table
            .take(&f.started.code.clone(), DeviceKind::Iphone, false, f.now)
            .is_ok());
    }

    #[test]
    fn a_code_is_single_use() {
        let mut f = fixture();
        let code = f.started.code.clone();
        let taken = f
            .table
            .take(&code, DeviceKind::Iphone, false, f.now)
            .expect("first redemption");
        taken.notify_paired("Kitchen", false);
        assert_eq!(outcome(&mut f.rx), PairOutcomeKind::Paired);
        assert_eq!(
            f.table.take(&code, DeviceKind::Iphone, false, f.now).err(),
            Some(PairRefusedReason::Invalid)
        );
    }

    #[test]
    fn expiry_reports_to_the_issuer_and_leaves_a_tombstone() {
        let mut f = fixture();
        let code = f.started.code.clone();
        f.table.sweep(f.now + Duration::from_secs(301));
        assert_eq!(outcome(&mut f.rx), PairOutcomeKind::Expired);
        let late = f.now + Duration::from_secs(400);
        assert_eq!(
            f.table.check(&code, None, never, late),
            CheckAnswer::Refused(PairRefusedReason::Expired)
        );
        // The tombstone goes after an hour.
        let much_later = f.now + Duration::from_secs(301 + 3601);
        assert_eq!(
            f.table.check(&code, None, never, much_later),
            CheckAnswer::Refused(PairRefusedReason::Invalid)
        );
    }

    #[test]
    fn cancel_is_for_the_owner_only_and_leaves_no_tombstone() {
        let mut f = fixture();
        let id = f.started.pairing_id.clone();
        let code = f.started.code.clone();
        assert!(!f.table.cancel(&id, "someone-else", None));
        assert_eq!(f.table.open_count(), 1);
        assert!(f.table.cancel(&id, "conn-a", None));
        assert_eq!(outcome(&mut f.rx), PairOutcomeKind::Cancelled);
        assert_eq!(
            f.table.take(&code, DeviceKind::Iphone, false, f.now).err(),
            Some(PairRefusedReason::Invalid)
        );
    }

    #[test]
    fn losing_the_issuing_connection_cancels_its_pairings() {
        let mut f = fixture();
        f.table.drop_connection("conn-a");
        assert_eq!(outcome(&mut f.rx), PairOutcomeKind::ConnectionLost);
        assert_eq!(f.table.open_count(), 0);
    }

    #[test]
    fn five_wrong_codes_lock_out_and_the_right_code_is_then_invalid() {
        let mut f = fixture();
        let code = f.started.code.clone();
        let wrong = if code == "000000" { "000001" } else { "000000" };
        for _ in 0..4 {
            f.table.check(wrong, None, never, f.now);
        }
        assert_eq!(f.table.open_count(), 1);
        // The fifth is a wrong `Pair`: wrong checks and wrong pairs count alike.
        assert_eq!(
            f.table.take(wrong, DeviceKind::Iphone, false, f.now).err(),
            Some(PairRefusedReason::Invalid)
        );
        assert_eq!(outcome(&mut f.rx), PairOutcomeKind::LockedOut);
        assert_eq!(
            f.table.take(&code, DeviceKind::Iphone, false, f.now).err(),
            Some(PairRefusedReason::Invalid)
        );
    }

    #[test]
    fn a_wrong_code_counts_against_every_open_pairing() {
        let mut f = fixture();
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        f.table.start(
            "conn-b",
            None,
            tx2,
            None,
            DeviceKind::Ipad,
            None,
            None,
            true,
            f.now,
        );
        for _ in 0..5 {
            f.table.check("not-a-code", None, never, f.now);
        }
        assert_eq!(outcome(&mut f.rx), PairOutcomeKind::LockedOut);
        assert_eq!(outcome(&mut rx2), PairOutcomeKind::LockedOut);
    }

    #[test]
    fn a_phone_cannot_redeem_a_satellite_code() {
        let mut f = fixture();
        let (tx, _rx) = mpsc::unbounded_channel();
        let s = f.table.start(
            "conn-a",
            None,
            tx,
            Some("Tokyo".into()),
            DeviceKind::Satellite,
            Some(SatelliteAdmin::Full),
            None,
            true,
            f.now,
        );
        assert_eq!(
            f.table
                .take(&s.code, DeviceKind::Iphone, false, f.now)
                .err(),
            Some(PairRefusedReason::Invalid)
        );
        let t = f
            .table
            .take(&s.code, DeviceKind::Satellite, false, f.now)
            .unwrap();
        assert_eq!(t.admin, Some(SatelliteAdmin::Full));
    }

    #[test]
    fn a_proof_is_answered_once_per_code() {
        let mut f = fixture();
        let code = f.started.code.clone();
        let first = f
            .table
            .check(&code, Some("p"), |_, _, _| Some("dev_1".to_string()), f.now);
        assert!(matches!(
            first,
            CheckAnswer::Offer {
                knows_device: Some(true),
                ..
            }
        ));
        let second = f.table.check(
            &code,
            Some("p2"),
            |_, _, _| panic!("a second proof is never evaluated"),
            f.now,
        );
        assert!(matches!(
            second,
            CheckAnswer::Offer {
                knows_device: None,
                ..
            }
        ));
        let taken = f
            .table
            .take(&code, DeviceKind::Iphone, true, f.now)
            .unwrap();
        assert_eq!(taken.matched_device.as_deref(), Some("dev_1"));
    }

    #[test]
    fn only_the_socket_that_proved_a_device_may_replace_it() {
        let mut f = fixture();
        let code = f.started.code.clone();
        f.table.check_from(
            1,
            &code,
            Some("p"),
            |_, _, _| Some("dev_1".to_string()),
            f.now,
        );
        let other = f
            .table
            .take_from(2, &code, DeviceKind::Iphone, true, f.now)
            .unwrap();
        assert_eq!(other.matched_device, None, "another socket holds the code");

        let mut f = fixture();
        let code = f.started.code.clone();
        f.table.check_from(
            1,
            &code,
            Some("p"),
            |_, _, _| Some("dev_1".to_string()),
            f.now,
        );
        let same = f
            .table
            .take_from(1, &code, DeviceKind::Iphone, true, f.now)
            .unwrap();
        assert_eq!(same.matched_device.as_deref(), Some("dev_1"));
    }

    #[test]
    fn replace_without_a_match_matches_nothing() {
        let mut f = fixture();
        let code = f.started.code.clone();
        f.table.check(&code, Some("p"), never, f.now);
        let taken = f
            .table
            .take(&code, DeviceKind::Iphone, true, f.now)
            .unwrap();
        assert_eq!(taken.matched_device, None);
    }

    #[test]
    fn the_challenge_differs_per_code() {
        let mut f = fixture();
        let (tx, _rx) = mpsc::unbounded_channel();
        let other = f.table.start(
            "c",
            None,
            tx,
            None,
            DeviceKind::Iphone,
            None,
            None,
            true,
            f.now,
        );
        let ch = |t: &mut PairingTable, code: &str, now| match t.check(code, None, never, now) {
            CheckAnswer::Offer { challenge, .. } => challenge,
            other => panic!("{other:?}"),
        };
        let a = ch(&mut f.table, &f.started.code.clone(), f.now);
        let b = ch(&mut f.table, &other.code, f.now);
        assert_ne!(a, b);
    }

    // ── codes that secure a paired record (token rotation) ─────────────────

    fn opened(
        table: &mut PairingTable,
        kind: DeviceKind,
        hint: Option<&str>,
        issuer_secure: bool,
        now: Instant,
    ) -> (Started, mpsc::UnboundedReceiver<ServerMsg>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let started = table.start(
            "conn-x",
            None,
            tx,
            hint.map(String::from),
            kind,
            None,
            None,
            issuer_secure,
            now,
        );
        (started, rx)
    }

    #[test]
    fn a_code_from_an_issuer_that_is_not_secure_is_refused_without_using_it_or_a_try() {
        let mut t = PairingTable::new(Duration::from_secs(300));
        let now = Instant::now();
        let (s, _rx) = opened(&mut t, DeviceKind::Iphone, None, false, now);
        for _ in 0..MAX_WRONG_ATTEMPTS + 1 {
            assert_eq!(
                t.take_for_rotation(&s.code, RotationClass::Phone, now)
                    .err(),
                Some(RotationRefused::IssuerNotSecure)
            );
        }
        assert_eq!(t.open_count(), 1, "neither used up nor locked out");
    }

    #[test]
    fn a_rotation_takes_only_a_code_of_the_record_s_class() {
        let now = Instant::now();
        let mut t = PairingTable::new(Duration::from_secs(300));
        let (sat, _a) = opened(&mut t, DeviceKind::Satellite, Some("Kobe"), true, now);
        assert_eq!(
            t.take_for_rotation(&sat.code, RotationClass::Phone, now)
                .err(),
            Some(RotationRefused::Invalid),
            "a phone cannot use a satellite code"
        );
        assert_eq!(
            t.take_for_rotation(&sat.code, RotationClass::Satellite { name: "sendai" }, now)
                .err(),
            Some(RotationRefused::Invalid),
            "a satellite code names its host"
        );
        let taken = t
            .take_for_rotation(&sat.code, RotationClass::Satellite { name: "kobe" }, now)
            .expect("the host's own code, any case");
        assert_eq!(taken.kind, DeviceKind::Satellite);
        assert_eq!(t.open_count(), 0, "used up");

        let mut t = PairingTable::new(Duration::from_secs(300));
        let (phone, _b) = opened(&mut t, DeviceKind::Iphone, None, true, now);
        assert_eq!(
            t.take_for_rotation(&phone.code, RotationClass::Satellite { name: "kobe" }, now)
                .err(),
            Some(RotationRefused::Invalid)
        );
        assert!(t
            .take_for_rotation(&phone.code, RotationClass::Phone, now)
            .is_ok());
    }

    #[test]
    fn a_watch_code_never_secures_a_phone_and_a_wrong_class_counts_a_try() {
        let now = Instant::now();
        let mut t = PairingTable::new(Duration::from_secs(300));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let watch = t.start_watch("conn-p", "dev_p", tx, now);
        for _ in 0..MAX_WRONG_ATTEMPTS {
            assert_eq!(
                t.take_for_rotation(&watch.code, RotationClass::Phone, now)
                    .err(),
                Some(RotationRefused::Invalid)
            );
        }
        assert_eq!(outcome(&mut rx), PairOutcomeKind::LockedOut);
    }

    #[test]
    fn an_expired_code_is_expired_for_a_rotation_and_the_issuer_hears_secured_on_success() {
        let now = Instant::now();
        let mut t = PairingTable::new(Duration::from_secs(300));
        let (old, mut rx_old) = opened(&mut t, DeviceKind::Iphone, None, true, now);
        let later = now + Duration::from_secs(301);
        assert_eq!(
            t.take_for_rotation(&old.code, RotationClass::Phone, later)
                .err(),
            Some(RotationRefused::Expired)
        );
        assert_eq!(outcome(&mut rx_old), PairOutcomeKind::Expired);

        let (fresh, mut rx) = opened(&mut t, DeviceKind::Iphone, None, true, later);
        let taken = t
            .take_for_rotation(&fresh.code, RotationClass::Phone, later)
            .unwrap();
        taken.notify_secured("Hammer's iPhone", DeviceKind::Iphone);
        match rx.try_recv().unwrap() {
            ServerMsg::DevicePairOutcome {
                outcome,
                name,
                kind,
                replaced,
                ..
            } => {
                assert_eq!(outcome, PairOutcomeKind::Secured);
                assert_eq!(name.as_deref(), Some("Hammer's iPhone"));
                assert_eq!(kind, Some(DeviceKind::Iphone));
                assert!(!replaced);
            }
            other => panic!("{other:?}"),
        }
    }

    // ── the caps on pairings a satellite relays ───────────────────────────

    /// A capped start for `issuer`/`origin`, its outcome channel dropped.
    fn capped(
        table: &mut PairingTable,
        issuer: &str,
        origin: Option<&str>,
        now: Instant,
    ) -> Option<Started> {
        let (tx, _rx) = mpsc::unbounded_channel();
        table.start_capped(
            issuer,
            origin.map(String::from),
            tx,
            None,
            DeviceKind::Iphone,
            None,
            None,
            false,
            now,
        )
    }

    #[test]
    fn one_local_client_behind_a_satellite_holds_at_most_four_open_pairings() {
        let now = Instant::now();
        for origin in [Some("client-a"), None] {
            let mut table = PairingTable::new(Duration::from_secs(300));
            for i in 0..MAX_OPEN_PER_ORIGIN {
                assert!(
                    capped(&mut table, "sat", origin, now).is_some(),
                    "{origin:?} #{i}"
                );
            }
            assert!(
                capped(&mut table, "sat", origin, now).is_none(),
                "{origin:?}: a fifth"
            );
            assert_eq!(table.open_count(), MAX_OPEN_PER_ORIGIN);
        }
    }

    #[test]
    fn one_satellite_connection_holds_at_most_sixteen_open_pairings_however_many_clients_it_has() {
        let now = Instant::now();
        let mut table = PairingTable::new(Duration::from_secs(300));
        for i in 0..MAX_OPEN_PER_ISSUER {
            assert!(
                capped(&mut table, "sat", Some(&format!("client-{i}")), now).is_some(),
                "client {i}"
            );
        }
        assert!(
            capped(&mut table, "sat", Some("a-new-client"), now).is_none(),
            "a seventeenth, from a client with none open"
        );
        assert!(capped(&mut table, "sat", None, now).is_none());
        assert_eq!(table.open_count(), MAX_OPEN_PER_ISSUER);
    }

    #[test]
    fn a_full_issuer_or_origin_does_not_block_another() {
        let now = Instant::now();
        let mut table = PairingTable::new(Duration::from_secs(300));
        for _ in 0..MAX_OPEN_PER_ORIGIN {
            capped(&mut table, "sat-a", Some("client-1"), now).unwrap();
        }
        assert!(capped(&mut table, "sat-a", Some("client-1"), now).is_none());
        assert!(
            capped(&mut table, "sat-a", Some("client-2"), now).is_some(),
            "another client of the same satellite"
        );
        assert!(
            capped(&mut table, "sat-b", Some("client-1"), now).is_some(),
            "the same client name behind another satellite"
        );
        // A satellite at its issuer cap leaves another satellite alone.
        for i in 0..MAX_OPEN_PER_ISSUER {
            let _ = capped(&mut table, "sat-c", Some(&format!("c{i}")), now);
        }
        assert!(capped(&mut table, "sat-c", Some("one-more"), now).is_none());
        assert!(capped(&mut table, "sat-d", Some("one-more"), now).is_some());
    }

    #[test]
    fn a_cancelled_or_expired_pairing_frees_its_slot() {
        let now = Instant::now();
        let mut table = PairingTable::new(Duration::from_secs(300));
        let first = capped(&mut table, "sat", Some("client-a"), now).unwrap();
        for _ in 1..MAX_OPEN_PER_ORIGIN {
            capped(&mut table, "sat", Some("client-a"), now).unwrap();
        }
        assert!(capped(&mut table, "sat", Some("client-a"), now).is_none());
        assert!(table.cancel(&first.pairing_id, "sat", Some("client-a")));
        assert!(
            capped(&mut table, "sat", Some("client-a"), now).is_some(),
            "a cancelled pairing's slot"
        );
        assert!(capped(&mut table, "sat", Some("client-a"), now).is_none());
        // Past the lifetime they all expire; the next start finds room.
        let later = now + Duration::from_secs(301);
        assert!(
            capped(&mut table, "sat", Some("client-a"), later).is_some(),
            "expired pairings' slots"
        );
        assert_eq!(table.open_count(), 1);
    }
}
