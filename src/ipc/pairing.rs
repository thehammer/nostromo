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
/// Apple TV requests that may be open (waiting for an approver) at once.
pub const MAX_OPEN_TV_REQUESTS: usize = 3;
/// The issuer key of a TV request: no connection issues it.
const TV_ISSUER: &str = "\0tv";

/// Where an Apple TV request stands.
enum TvState {
    /// Waiting for the operator to approve or deny the code.
    Pending,
    /// Approved on the primary: the record exists, the TV has not fetched its
    /// token yet (it is handed over once).
    Approved { device_id: String, token: String },
    /// Denied, or closed by too many wrong codes.
    Denied,
}

/// What makes an [`Open`] an Apple TV request: started over HTTP by the TV
/// itself, redeemed only by an approver on the primary, collected by the TV's
/// poll with its secret.
struct TvRequest {
    name: String,
    poll_secret_hash: [u8; 32],
    state: TvState,
}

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
    /// Absent for an Apple TV request: no connection issued it.
    outcome_tx: Option<UnboundedSender<ServerMsg>>,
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
    /// An Apple TV request: redeemable by [`PairingTable::approve_tv`] only,
    /// never by a `Pair`, a watch redeem or a token rotation.
    tv: Option<TvRequest>,
}

impl Open {
    /// An Apple TV request still waiting for an approver.
    fn tv_pending(&self) -> bool {
        matches!(
            self.tv,
            Some(TvRequest {
                state: TvState::Pending,
                ..
            })
        )
    }

    fn finish(&self, outcome: PairOutcomeKind, paired: Option<(&str, DeviceKind, bool)>) {
        let (name, kind, replaced) = match paired {
            Some((n, k, r)) => (Some(n.to_string()), Some(k), r),
            None => (None, None, false),
        };
        let Some(tx) = &self.outcome_tx else { return };
        let _ = tx.send(ServerMsg::DevicePairOutcome {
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

/// An Apple TV request as the TV sees it when it starts one.
#[derive(Debug, Clone)]
pub struct TvStarted {
    pub pairing_id: String,
    /// Digits only (`123456`), shown on the TV.
    pub code: String,
    /// What the TV polls with (base64url of 32 random bytes).
    pub poll_secret: String,
    pub expires_at: chrono::DateTime<chrono::Utc>,
}

/// An open Apple TV request, for the approver's list (never the code).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TvPending {
    pub pairing_id: String,
    pub name: String,
    pub expires_at_ms: i64,
}

/// Why an approval or a denial did not apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TvDecisionError {
    /// No Apple TV request is open and the code is not one that expired.
    NotFound,
    /// The code belonged to a request that has expired.
    Expired,
    /// Requests are open and none has this code (a wrong try).
    WrongCode,
    /// The code was right but the new device's record could not be saved: the
    /// request stays open, nothing was approved.
    SaveFailed,
}

impl TvDecisionError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::Expired => "expired",
            Self::WrongCode => "wrong_code",
            Self::SaveFailed => "save_failed",
        }
    }
}

/// What a TV's poll hears.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TvPoll {
    Pending,
    /// Delivered once; the request is closed.
    Approved {
        device_id: String,
        token: String,
    },
    Denied,
    Expired,
    /// An unknown id or a wrong secret (indistinguishable).
    NotFound,
}

pub struct PairingTable {
    ttl: Duration,
    open: Vec<Open>,
    tombstones: Vec<([u8; 32], Instant)>,
    /// Expired Apple TV requests: `(id, poll secret hash, when)`, so a late
    /// poll hears `expired` rather than `not found`.
    tv_gone: Vec<(String, [u8; 32], Instant)>,
    /// Set whenever an Apple TV request opens, closes or expires; the hub
    /// reads and clears it ([`Self::take_tv_changed`]) to tell the approvers.
    tv_changed: bool,
    /// Devices an approval minted whose request then expired before the TV
    /// collected its token: the hub revokes them ([`Self::take_tv_orphans`]).
    tv_orphans: Vec<String>,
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
            tv_gone: Vec::new(),
            tv_changed: false,
            tv_orphans: Vec::new(),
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
            Some(outcome_tx),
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
            Some(outcome_tx),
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
        outcome_tx: Option<UnboundedSender<ServerMsg>>,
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
            tv: None,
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
            if let Some(tv) = &o.tv {
                self.tv_gone.push((o.id.clone(), tv.poll_secret_hash, now));
                self.tv_changed = true;
                if let TvState::Approved { device_id, .. } = &tv.state {
                    self.tv_orphans.push(device_id.clone());
                }
            }
            o.finish(PairOutcomeKind::Expired, None);
        }
        self.prune(now);
    }

    fn prune(&mut self, now: Instant) {
        self.tombstones
            .retain(|(_, at)| now.duration_since(*at) < TOMBSTONE_TTL);
        self.tv_gone
            .retain(|(_, _, at)| now.duration_since(*at) < TOMBSTONE_TTL);
    }

    // ── Apple TV requests ─────────────────────────────────────────────────────

    /// Open an Apple TV request: a code the TV shows, a secret only the TV
    /// holds for polling, no issuing connection. Locked to the Apple TV kind:
    /// only [`Self::approve_tv`] redeems it. `Err(secs)`: [`MAX_OPEN_TV_REQUESTS`]
    /// are already waiting; retry when the oldest expires.
    pub fn start_tv(&mut self, name: &str, now: Instant) -> Result<TvStarted, u64> {
        self.sweep(now);
        let waiting: Vec<&Open> = self.open.iter().filter(|o| o.tv_pending()).collect();
        if waiting.len() >= MAX_OPEN_TV_REQUESTS {
            let oldest = waiting.iter().map(|o| o.expires_at).min().unwrap_or(now);
            return Err(oldest.saturating_duration_since(now).as_secs().max(1));
        }
        let poll_secret = random_token();
        let started = self.start_inner(
            TV_ISSUER,
            None,
            None,
            None,
            DeviceKind::AppleTv,
            None,
            None,
            None,
            false,
            now,
        );
        let o = self
            .open
            .iter_mut()
            .find(|o| o.id == started.pairing_id)
            .expect("the request was just opened");
        o.tv = Some(TvRequest {
            name: name.to_string(),
            poll_secret_hash: Sha256::digest(poll_secret.as_bytes()).into(),
            state: TvState::Pending,
        });
        self.tv_changed = true;
        Ok(TvStarted {
            pairing_id: started.pairing_id,
            code: started.code,
            poll_secret,
            expires_at: started.expires_at,
        })
    }

    /// The Apple TV requests waiting for an approver, oldest first.
    pub fn tv_requests(&mut self, now: Instant) -> Vec<TvPending> {
        self.sweep(now);
        let mut waiting: Vec<(Instant, TvPending)> = self
            .open
            .iter()
            .filter_map(|o| {
                let tv = o.tv.as_ref().filter(|_| o.tv_pending())?;
                let left = o.expires_at.saturating_duration_since(now);
                Some((
                    o.expires_at,
                    TvPending {
                        pairing_id: o.id.clone(),
                        name: tv.name.clone(),
                        expires_at_ms: (chrono::Utc::now()
                            + chrono::Duration::from_std(left).unwrap_or_default())
                        .timestamp_millis(),
                    },
                ))
            })
            .collect();
        waiting.sort_by_key(|(at, _)| *at);
        waiting.into_iter().map(|(_, p)| p).collect()
    }

    /// Approve the Apple TV request `code` opens. `mint(name)` makes the device
    /// record and returns `(device_id, token)`; it is called at most once, with
    /// the table locked, and `None` (the record could not be saved) leaves the
    /// request open. On success the TV's next poll receives the token.
    pub fn approve_tv(
        &mut self,
        code: &str,
        now: Instant,
        mint: impl FnOnce(&str) -> Option<(String, String)>,
    ) -> Result<(String, String), TvDecisionError> {
        let i = self.find_tv(code, now)?;
        let o = &mut self.open[i];
        let Some(tv) = o.tv.as_mut() else {
            return Err(TvDecisionError::NotFound);
        };
        let name = tv.name.clone();
        let (device_id, token) = mint(&name).ok_or(TvDecisionError::SaveFailed)?;
        tv.state = TvState::Approved {
            device_id: device_id.clone(),
            token,
        };
        self.tv_changed = true;
        Ok((device_id, name))
    }

    /// Deny the Apple TV request `code` opens; the TV's poll answers `denied`.
    /// Returns the name the TV asked to be called.
    pub fn deny_tv(&mut self, code: &str, now: Instant) -> Result<String, TvDecisionError> {
        let i = self.find_tv(code, now)?;
        let tv = self.open[i].tv.as_mut().ok_or(TvDecisionError::NotFound)?;
        tv.state = TvState::Denied;
        self.tv_changed = true;
        Ok(tv.name.clone())
    }

    /// The TV's poll. A decided request is handed over once and closes.
    pub fn poll_tv(&mut self, id: &str, secret: &str, now: Instant) -> TvPoll {
        self.sweep(now);
        let hash: [u8; 32] = Sha256::digest(secret.as_bytes()).into();
        if self
            .tv_gone
            .iter()
            .any(|(gone, h, _)| gone == id && ct_eq(h, &hash))
        {
            return TvPoll::Expired;
        }
        let Some(i) = self.open.iter().position(|o| {
            o.id == id
                && o.tv
                    .as_ref()
                    .is_some_and(|tv| ct_eq(&tv.poll_secret_hash, &hash))
        }) else {
            return TvPoll::NotFound;
        };
        let decided = match self.open[i].tv.as_ref().map(|tv| &tv.state) {
            Some(TvState::Pending) | None => return TvPoll::Pending,
            Some(TvState::Approved { device_id, token }) => TvPoll::Approved {
                device_id: device_id.clone(),
                token: token.clone(),
            },
            Some(TvState::Denied) => TvPoll::Denied,
        };
        self.open.remove(i);
        decided
    }

    /// The devices of approved requests that expired uncollected since the last
    /// call: their records exist with a token nobody holds.
    pub fn take_tv_orphans(&mut self) -> Vec<String> {
        std::mem::take(&mut self.tv_orphans)
    }

    /// Did an Apple TV request open, close or expire since the last call?
    pub fn take_tv_changed(&mut self) -> bool {
        std::mem::take(&mut self.tv_changed)
    }

    /// The pending request `code` opens. A code that opens none is a wrong try
    /// against the pending requests only (a network peer's wrong phone codes
    /// never touch them); the fifth closes them all.
    fn find_tv(&mut self, code: &str, now: Instant) -> Result<usize, TvDecisionError> {
        self.sweep(now);
        let hash = hash_code(code);
        let hit = self
            .open
            .iter()
            .position(|o| o.tv_pending() && ct_eq(&o.code_hash, &hash));
        if let Some(i) = hit {
            return Ok(i);
        }
        if self.tombstones.iter().any(|(h, _)| ct_eq(h, &hash)) {
            return Err(TvDecisionError::Expired);
        }
        if !self.open.iter().any(Open::tv_pending) {
            return Err(TvDecisionError::NotFound);
        }
        for o in self.open.iter_mut().filter(|o| o.tv_pending()) {
            o.wrong += 1;
        }
        let locked = self
            .open
            .iter_mut()
            .filter(|o| o.tv_pending() && o.wrong >= MAX_WRONG_ATTEMPTS);
        for o in locked {
            if let Some(tv) = o.tv.as_mut() {
                tv.state = TvState::Denied;
            }
            self.tv_changed = true;
        }
        Err(TvDecisionError::WrongCode)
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
            // An Apple TV request is redeemed by its approver alone
            // ([`Self::approve_tv`]): to every other door its code is wrong.
            if o.tv.is_none() && ct_eq(&o.code_hash, &hash) {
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
        for o in self.open.iter_mut().filter(|o| o.tv.is_none()) {
            o.wrong += 1;
        }
        let (locked, kept): (Vec<_>, Vec<_>) = std::mem::take(&mut self.open)
            .into_iter()
            .partition(|o| o.tv.is_none() && o.wrong >= MAX_WRONG_ATTEMPTS);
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

    // ── Apple TV requests ─────────────────────────────────────────────────────

    fn mint_ok(name: &str) -> Option<(String, String)> {
        Some((format!("dev_for_{name}"), "token-for-the-tv".to_string()))
    }

    fn mint_never(_: &str) -> Option<(String, String)> {
        panic!("a device record was made")
    }

    fn other_code(avoid: &[&str]) -> String {
        (0..1_000_000u32)
            .map(|n| format!("{n:06}"))
            .find(|c| !avoid.contains(&c.as_str()))
            .unwrap()
    }

    fn tv_table() -> (PairingTable, Instant) {
        (PairingTable::new(Duration::from_secs(300)), Instant::now())
    }

    // Bites: a code that is not six digits, a secret that is not 32 random bytes, a lifetime
    // that is not the table's.
    #[test]
    fn a_tv_request_has_a_six_digit_code_a_32_byte_poll_secret_and_the_tables_lifetime() {
        let (mut table, now) = tv_table();
        let a = table.start_tv("Living Room", now).unwrap();
        let b = table.start_tv("Den", now).unwrap();
        assert_eq!(a.code.len(), 6);
        assert!(a.code.chars().all(|c| c.is_ascii_digit()));
        assert_ne!(a.code, b.code, "codes are distinct while both are open");
        assert_eq!(a.poll_secret.len(), 43);
        assert_ne!(a.poll_secret, b.poll_secret);
        assert_ne!(a.pairing_id, b.pairing_id);
        let left = a.expires_at - chrono::Utc::now();
        assert!(
            (298..=301).contains(&left.num_seconds()),
            "five minutes: {left}"
        );
    }

    // Bites: no cap, a cap other than three, or a retry-after that is not the time to the
    // oldest request's expiry.
    #[test]
    fn a_fourth_tv_request_is_refused_with_the_seconds_until_the_oldest_expires() {
        let (mut table, now) = tv_table();
        table.start_tv("One", now).unwrap();
        table
            .start_tv("Two", now + Duration::from_secs(10))
            .unwrap();
        table
            .start_tv("Three", now + Duration::from_secs(20))
            .unwrap();
        // One expires at 300 s; asked at 60 s, so 240 s.
        assert_eq!(
            table.start_tv("Four", now + Duration::from_secs(60)).err(),
            Some(240)
        );
        // Under a second to go still says wait a second, never zero.
        assert_eq!(
            table
                .start_tv("Four", now + Duration::from_millis(299_500))
                .err(),
            Some(1)
        );
        // Once the oldest has expired there is room, and only for one.
        let later = now + Duration::from_secs(301);
        assert!(table.start_tv("Four", later).is_ok());
        assert_eq!(table.tv_requests(later).len(), 3);
    }

    // Bites: a decided request still holding one of the three places.
    #[test]
    fn a_request_the_approver_has_decided_makes_room_for_another() {
        let (mut table, now) = tv_table();
        let a = table.start_tv("One", now).unwrap();
        let b = table.start_tv("Two", now).unwrap();
        table.start_tv("Three", now).unwrap();
        assert!(table.start_tv("Four", now).is_err());
        table.approve_tv(&a.code, now, mint_ok).unwrap();
        assert!(table.start_tv("Four", now).is_ok());
        assert!(table.start_tv("Five", now).is_err());
        table.deny_tv(&b.code, now).unwrap();
        assert!(table.start_tv("Five", now).is_ok());
    }

    // Bites: an expired request that can still be approved, or that is told as not found.
    #[test]
    fn an_expired_tv_request_is_expired_to_the_poll_and_to_the_approver_and_makes_no_device() {
        let (mut table, now) = tv_table();
        let ask = table.start_tv("Living Room", now).unwrap();
        let _ = table.take_tv_changed();
        let later = now + Duration::from_secs(301);
        assert_eq!(
            table.poll_tv(&ask.pairing_id, &ask.poll_secret, later),
            TvPoll::Expired
        );
        assert!(table.take_tv_changed(), "the expiry is a change");
        assert_eq!(
            table.approve_tv(&ask.code, later, mint_never),
            Err(TvDecisionError::Expired),
            "the tombstone remembers the code"
        );
        assert_eq!(
            table.deny_tv(&ask.code, later),
            Err(TvDecisionError::Expired)
        );
        assert!(table.tv_requests(later).is_empty());
        // A stranger with the id but not the secret is not told it expired.
        assert_eq!(
            table.poll_tv(&ask.pairing_id, "not-the-secret", later),
            TvPoll::NotFound
        );
    }

    // Bites: a request that is approved at its last moment being refused, or one a moment late
    // being allowed (the boundary is the lifetime, not a second either side).
    #[test]
    fn a_tv_request_can_be_approved_just_before_its_lifetime_ends_and_not_at_it() {
        let (mut table, now) = tv_table();
        let ask = table.start_tv("Living Room", now).unwrap();
        let before = now + Duration::from_millis(299_900);
        assert!(table.approve_tv(&ask.code, before, mint_ok).is_ok());
        let ask = table.start_tv("Den", now).unwrap();
        let at = now + Duration::from_secs(300);
        assert_eq!(
            table.approve_tv(&ask.code, at, mint_never),
            Err(TvDecisionError::Expired)
        );
    }

    // Bites: the token handed over twice, or never, or the request left open after delivery.
    #[test]
    fn an_approved_tv_is_handed_its_token_once_and_the_request_then_closes() {
        let (mut table, now) = tv_table();
        let ask = table.start_tv("Living Room", now).unwrap();
        assert_eq!(
            table.poll_tv(&ask.pairing_id, &ask.poll_secret, now),
            TvPoll::Pending
        );
        let (id, name) = table.approve_tv(&ask.code, now, mint_ok).unwrap();
        assert_eq!(
            (id.as_str(), name.as_str()),
            ("dev_for_Living Room", "Living Room")
        );
        assert_eq!(
            table.poll_tv(&ask.pairing_id, &ask.poll_secret, now),
            TvPoll::Approved {
                device_id: "dev_for_Living Room".into(),
                token: "token-for-the-tv".into()
            }
        );
        assert_eq!(
            table.poll_tv(&ask.pairing_id, &ask.poll_secret, now),
            TvPoll::NotFound
        );
        assert_eq!(table.open_count(), 0, "nothing is left open");
        assert_eq!(
            table.approve_tv(&ask.code, now, mint_never),
            Err(TvDecisionError::NotFound)
        );
    }

    // Bites: the record being made before the code is known to be right, or the code
    // working for a second record.
    #[test]
    fn approving_makes_the_record_once_and_only_for_a_code_that_opens_a_request() {
        let (mut table, now) = tv_table();
        let ask = table.start_tv("Living Room", now).unwrap();
        let wrong = other_code(&[&ask.code]);
        assert_eq!(
            table.approve_tv(&wrong, now, mint_never),
            Err(TvDecisionError::WrongCode)
        );
        let mut made = 0;
        let ok = table.approve_tv(&ask.code, now, |name| {
            made += 1;
            assert_eq!(
                name, "Living Room",
                "the record is made under the TV's name"
            );
            mint_ok(name)
        });
        assert!(ok.is_ok());
        assert_eq!(made, 1);
        assert_eq!(
            table.approve_tv(&ask.code, now, mint_never),
            Err(TvDecisionError::NotFound)
        );
    }

    // Bites: a record that could not be saved being reported to the TV as approved.
    #[test]
    fn an_approval_whose_record_could_not_be_saved_leaves_the_request_open_and_the_tv_unpaired() {
        let (mut table, now) = tv_table();
        let ask = table.start_tv("Living Room", now).unwrap();
        assert_eq!(
            table.approve_tv(&ask.code, now, |_| None),
            Err(TvDecisionError::SaveFailed),
            "the refusal says the record was not saved, not that no request is open"
        );
        assert_eq!(
            table.poll_tv(&ask.pairing_id, &ask.poll_secret, now),
            TvPoll::Pending
        );
        assert!(
            table.approve_tv(&ask.code, now, mint_ok).is_ok(),
            "it can be tried again"
        );
    }

    // Bites: a failed save being reported under another name (the approver would be told
    // "no Apple TV is asking to pair" when the disk is the trouble), or the name changing.
    #[test]
    fn a_failed_save_has_its_own_wire_name_distinct_from_every_other_refusal() {
        let names: Vec<&str> = [
            TvDecisionError::NotFound,
            TvDecisionError::Expired,
            TvDecisionError::WrongCode,
            TvDecisionError::SaveFailed,
        ]
        .into_iter()
        .map(TvDecisionError::as_str)
        .collect();
        assert_eq!(names, ["not_found", "expired", "wrong_code", "save_failed"]);
    }

    // Bites: an approved request that expires uncollected leaving no trace for the hub to
    // revoke (a device record whose token nobody holds stays active forever).
    #[test]
    fn an_approved_request_that_expires_uncollected_hands_its_device_to_the_hub_once() {
        let (mut table, now) = tv_table();
        let ask = table.start_tv("Living Room", now).unwrap();
        let (device_id, _) = table.approve_tv(&ask.code, now, mint_ok).unwrap();
        assert!(
            table.take_tv_orphans().is_empty(),
            "an approval waiting for its TV is not an orphan yet"
        );
        table.sweep(now + Duration::from_secs(299));
        assert!(
            table.take_tv_orphans().is_empty(),
            "still within its lifetime"
        );

        table.sweep(now + Duration::from_secs(301));
        assert_eq!(table.take_tv_orphans(), [device_id]);
        assert!(table.take_tv_orphans().is_empty(), "handed over once");
        // The TV, late, hears expired and never gets the token.
        assert_eq!(
            table.poll_tv(
                &ask.pairing_id,
                &ask.poll_secret,
                now + Duration::from_secs(302)
            ),
            TvPoll::Expired
        );
    }

    // Bites: only an explicit sweep noticing the orphan (a poll or an approver's question
    // that happens to expire the request must hand the device over as well).
    #[test]
    fn an_orphan_is_handed_over_when_the_late_poll_is_what_expires_the_request() {
        let (mut table, now) = tv_table();
        let ask = table.start_tv("Living Room", now).unwrap();
        let (device_id, _) = table.approve_tv(&ask.code, now, mint_ok).unwrap();
        let later = now + Duration::from_secs(301);
        assert_eq!(
            table.poll_tv(&ask.pairing_id, &ask.poll_secret, later),
            TvPoll::Expired
        );
        assert_eq!(table.take_tv_orphans(), [device_id]);
    }

    // Bites: revoking a device whose TV did collect its token (the TV would be unpaired a
    // moment after it was paired).
    #[test]
    fn a_collected_approval_is_never_an_orphan() {
        let (mut table, now) = tv_table();
        let ask = table.start_tv("Living Room", now).unwrap();
        let (device_id, _) = table.approve_tv(&ask.code, now, mint_ok).unwrap();
        match table.poll_tv(&ask.pairing_id, &ask.poll_secret, now) {
            TvPoll::Approved { device_id: got, .. } => assert_eq!(got, device_id),
            other => panic!("{other:?}"),
        }
        table.sweep(now + Duration::from_secs(600));
        assert!(table.take_tv_orphans().is_empty());
    }

    // Bites: a request that never produced a device (pending, denied, or whose save failed)
    // naming one to revoke.
    #[test]
    fn a_request_that_expires_pending_or_denied_or_unsaved_has_no_orphan() {
        let (mut table, now) = tv_table();
        let _pending = table.start_tv("Pending", now).unwrap();
        let denied = table.start_tv("Denied", now).unwrap();
        table.deny_tv(&denied.code, now).unwrap();
        let unsaved = table.start_tv("Unsaved", now).unwrap();
        assert_eq!(
            table.approve_tv(&unsaved.code, now, |_| None),
            Err(TvDecisionError::SaveFailed)
        );
        table.sweep(now + Duration::from_secs(301));
        assert!(table.take_tv_orphans().is_empty());
    }

    // Bites: orphans being attributed to the wrong request (a collected neighbour revoked,
    // or the uncollected one missed).
    #[test]
    fn only_the_uncollected_approval_among_several_is_an_orphan() {
        let (mut table, now) = tv_table();
        let a = table.start_tv("Living Room", now).unwrap();
        let b = table.start_tv("Den", now).unwrap();
        let _still_pending = table.start_tv("Kitchen", now).unwrap();
        let (id_a, _) = table.approve_tv(&a.code, now, mint_ok).unwrap();
        let (id_b, _) = table.approve_tv(&b.code, now, mint_ok).unwrap();
        assert_ne!(id_a, id_b, "the control needs two different devices");
        assert!(matches!(
            table.poll_tv(&a.pairing_id, &a.poll_secret, now),
            TvPoll::Approved { .. }
        ));
        table.sweep(now + Duration::from_secs(301));
        assert_eq!(table.take_tv_orphans(), [id_b]);
    }

    // Bites: a poll that answers for the id alone, or whose wrong try spends the answer.
    #[test]
    fn a_poll_with_a_wrong_secret_or_an_unknown_id_is_not_found_and_spends_nothing() {
        let (mut table, now) = tv_table();
        let ask = table.start_tv("Living Room", now).unwrap();
        let other = table.start_tv("Den", now).unwrap();
        table.approve_tv(&ask.code, now, mint_ok).unwrap();
        for (id, secret) in [
            (ask.pairing_id.as_str(), "wrong"),
            (ask.pairing_id.as_str(), other.poll_secret.as_str()),
            ("pair_unknown", ask.poll_secret.as_str()),
            (ask.pairing_id.as_str(), ""),
        ] {
            assert_eq!(
                table.poll_tv(id, secret, now),
                TvPoll::NotFound,
                "{id} {secret}"
            );
        }
        assert!(matches!(
            table.poll_tv(&ask.pairing_id, &ask.poll_secret, now),
            TvPoll::Approved { .. }
        ));
        assert_eq!(
            table.poll_tv(&other.pairing_id, &other.poll_secret, now),
            TvPoll::Pending
        );
    }

    // Bites: deny leaving the request pending, or telling the TV more than once.
    #[test]
    fn a_denied_tv_request_is_told_denied_once() {
        let (mut table, now) = tv_table();
        let ask = table.start_tv("Living Room", now).unwrap();
        assert_eq!(table.deny_tv(&ask.code, now).as_deref(), Ok("Living Room"));
        assert_eq!(
            table.poll_tv(&ask.pairing_id, &ask.poll_secret, now),
            TvPoll::Denied
        );
        assert_eq!(
            table.poll_tv(&ask.pairing_id, &ask.poll_secret, now),
            TvPoll::NotFound
        );
        assert_eq!(
            table.approve_tv(&ask.code, now, mint_never),
            Err(TvDecisionError::NotFound)
        );
    }

    // Bites: a lock-out at four, or at six, or one that leaves some request open.
    #[test]
    fn the_fifth_wrong_approve_code_closes_every_open_tv_request_and_the_fourth_does_not() {
        let (mut table, now) = tv_table();
        let a = table.start_tv("One", now).unwrap();
        let b = table.start_tv("Two", now).unwrap();
        let wrong = other_code(&[&a.code, &b.code]);
        for n in 1..=4 {
            assert_eq!(
                table.approve_tv(&wrong, now, mint_never),
                Err(TvDecisionError::WrongCode),
                "try {n}"
            );
            assert_eq!(table.tv_requests(now).len(), 2, "still open after {n}");
        }
        assert_eq!(
            table.approve_tv(&wrong, now, mint_never),
            Err(TvDecisionError::WrongCode)
        );
        assert!(table.tv_requests(now).is_empty(), "closed by the fifth");
        assert_eq!(
            table.poll_tv(&a.pairing_id, &a.poll_secret, now),
            TvPoll::Denied
        );
        assert_eq!(
            table.poll_tv(&b.pairing_id, &b.poll_secret, now),
            TvPoll::Denied
        );
        assert_eq!(
            table.approve_tv(&a.code, now, mint_never),
            Err(TvDecisionError::NotFound),
            "the right code no longer opens anything"
        );
    }

    // Bites: a request that opens after the wrong tries inheriting their count.
    #[test]
    fn a_request_opened_after_a_lock_out_starts_with_a_clean_count() {
        let (mut table, now) = tv_table();
        let a = table.start_tv("One", now).unwrap();
        let wrong = other_code(&[&a.code]);
        for _ in 0..5 {
            let _ = table.approve_tv(&wrong, now, mint_never);
        }
        let b = table.start_tv("Two", now).unwrap();
        for _ in 0..4 {
            let _ = table.approve_tv(&other_code(&[&b.code]), now, mint_never);
        }
        assert!(table.approve_tv(&b.code, now, mint_ok).is_ok());
    }

    // Bites: the two lock-outs sharing a count (a wrong phone code closing TV requests, or the
    // reverse), or a wrong phone code being a TV code's problem.
    #[test]
    fn wrong_phone_codes_do_not_count_against_tv_requests_nor_wrong_tv_codes_against_phone_pairings(
    ) {
        let (mut table, now) = tv_table();
        let tv = table.start_tv("Living Room", now).unwrap();
        let wrong = other_code(&[&tv.code]);
        for _ in 0..6 {
            assert!(matches!(
                table.take(&wrong, DeviceKind::Iphone, false, now),
                Err(PairRefusedReason::Invalid)
            ));
        }
        assert!(
            table.approve_tv(&tv.code, now, mint_ok).is_ok(),
            "six wrong phone codes did not lock the TV request"
        );

        let (tx, mut rx) = mpsc::unbounded_channel();
        let phone = table.start(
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
        let tv = table.start_tv("Den", now).unwrap();
        let wrong = other_code(&[&phone.code, &tv.code]);
        for _ in 0..5 {
            let _ = table.approve_tv(&wrong, now, mint_never);
        }
        assert!(
            rx.try_recv().is_err(),
            "the phone's issuer heard of no lock-out"
        );
        assert!(
            table
                .take(&phone.code, DeviceKind::Iphone, false, now)
                .is_ok(),
            "five wrong TV codes did not lock the phone pairing"
        );
    }

    // Bites: any other door finding a TV code (the code opening a phone, an iPad, a watch, a
    // satellite or a rotation), or a probe of it leaving an offer.
    #[test]
    fn a_tv_code_is_wrong_for_every_door_but_the_approver() {
        let (mut table, now) = tv_table();
        let tv = table.start_tv("Living Room", now).unwrap();
        for kind in [
            DeviceKind::Iphone,
            DeviceKind::Ipad,
            DeviceKind::Watch,
            DeviceKind::Satellite,
            DeviceKind::AppleTv,
        ] {
            assert!(
                matches!(
                    table.take(&tv.code, kind, false, now),
                    Err(PairRefusedReason::Invalid)
                ),
                "{kind:?}"
            );
        }
        assert!(matches!(
            table.take_watch(&tv.code, now),
            Err(PairRefusedReason::Invalid)
        ));
        assert!(matches!(
            table.check(&tv.code, None, never, now),
            CheckAnswer::Refused(PairRefusedReason::Invalid)
        ));
        assert!(matches!(
            table.take_for_rotation(&tv.code, RotationClass::Phone, now),
            Err(RotationRefused::Invalid)
        ));
        assert_eq!(table.tv_requests(now).len(), 1, "still open");
        assert!(table.approve_tv(&tv.code, now, mint_ok).is_ok());
    }

    // Bites: the approver redeeming another kind's pairing as a TV.
    #[test]
    fn a_phone_watch_or_satellite_code_is_not_an_approvable_tv_code_and_is_not_spent_by_trying() {
        let now = Instant::now();
        let mut table = PairingTable::new(Duration::from_secs(300));
        let (tx, _rx) = mpsc::unbounded_channel();
        let phone = table.start(
            "conn-a",
            None,
            tx.clone(),
            None,
            DeviceKind::Iphone,
            None,
            None,
            true,
            now,
        );
        let watch = table.start_watch("conn-b", "dev_phone", tx.clone(), now);
        let sat = table.start(
            "conn-c",
            None,
            tx,
            Some("tokyo".into()),
            DeviceKind::Satellite,
            Some(SatelliteAdmin::RevokeOnly),
            None,
            true,
            now,
        );
        // No TV request open: nothing to approve.
        for code in [&phone.code, &watch.code, &sat.code] {
            assert_eq!(
                table.approve_tv(code, now, mint_never),
                Err(TvDecisionError::NotFound)
            );
        }
        // A TV request open: wrong tries, and no more than that.
        let tv = table.start_tv("Living Room", now).unwrap();
        for code in [&phone.code, &watch.code, &sat.code] {
            assert_eq!(
                table.approve_tv(code, now, mint_never),
                Err(TvDecisionError::WrongCode)
            );
        }
        // Denying is no different (four wrong tries so far, short of the lock-out).
        assert_eq!(
            table.deny_tv(&phone.code, now),
            Err(TvDecisionError::WrongCode)
        );
        assert_eq!(table.tv_requests(now).len(), 1);
        assert!(table.take_watch(&watch.code, now).is_ok());
        assert!(table
            .take(&phone.code, DeviceKind::Iphone, false, now)
            .is_ok());
        assert!(table
            .take(&sat.code, DeviceKind::Satellite, false, now)
            .is_ok());
        assert!(table.approve_tv(&tv.code, now, mint_ok).is_ok());
    }

    // Bites: the hub missing an open, a decision, a lock-out or an expiry (the approver's list
    // would go stale), or a change that is never cleared (a broadcast on every poll).
    #[test]
    fn a_tv_request_opening_deciding_locking_or_expiring_is_a_change_read_once() {
        let (mut table, now) = tv_table();
        assert!(!table.take_tv_changed(), "nothing has happened");
        let a = table.start_tv("One", now).unwrap();
        assert!(table.take_tv_changed(), "an open");
        assert!(!table.take_tv_changed(), "read once");
        table.tv_requests(now);
        table.poll_tv(&a.pairing_id, &a.poll_secret, now);
        assert!(!table.take_tv_changed(), "looking is not a change");

        table.approve_tv(&a.code, now, mint_ok).unwrap();
        assert!(table.take_tv_changed(), "an approval");
        table.poll_tv(&a.pairing_id, &a.poll_secret, now);

        let b = table.start_tv("Two", now).unwrap();
        let _ = table.take_tv_changed();
        table.deny_tv(&b.code, now).unwrap();
        assert!(table.take_tv_changed(), "a denial");
        table.poll_tv(&b.pairing_id, &b.poll_secret, now);

        let c = table.start_tv("Three", now).unwrap();
        let _ = table.take_tv_changed();
        let wrong = other_code(&[&c.code]);
        for _ in 0..5 {
            let _ = table.approve_tv(&wrong, now, mint_never);
        }
        assert!(table.take_tv_changed(), "a lock-out");
        table.poll_tv(&c.pairing_id, &c.poll_secret, now);

        let _d = table.start_tv("Four", now).unwrap();
        let _ = table.take_tv_changed();
        table.sweep(now + Duration::from_secs(301));
        assert!(table.take_tv_changed(), "an expiry");
    }

    // Bites: the listing carrying the code, listing decided requests, or listing out of order.
    #[test]
    fn the_approvers_list_has_the_open_requests_oldest_first_and_never_a_code() {
        let (mut table, now) = tv_table();
        let a = table.start_tv("One", now).unwrap();
        let b = table.start_tv("Two", now + Duration::from_secs(5)).unwrap();
        let c = table
            .start_tv("Three", now + Duration::from_secs(9))
            .unwrap();
        let at = now + Duration::from_secs(10);
        let listed = table.tv_requests(at);
        assert_eq!(
            listed.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["One", "Two", "Three"]
        );
        assert_eq!(listed[0].pairing_id, a.pairing_id);
        let text = format!("{listed:?}");
        for ask in [&a, &b, &c] {
            assert!(!text.contains(&ask.code), "{text}");
            assert!(!text.contains(&ask.poll_secret), "{text}");
        }
        table.approve_tv(&b.code, at, mint_ok).unwrap();
        table.deny_tv(&c.code, at).unwrap();
        let listed = table.tv_requests(at);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "One");
        // The time left is on the wall clock the TV was told (the test's own clock ran 10 s on).
        let told = a.expires_at.timestamp_millis();
        assert!(
            (listed[0].expires_at_ms - told).abs() < 15_000,
            "{listed:?}"
        );
    }
}
