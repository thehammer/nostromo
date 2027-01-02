//! The device registry: which phones, iPads and satellite Macs may connect over
//! the WebSocket listener, kept in `~/.nostromo/devices.json`.
//!
//! A device's bearer token exists in plaintext only in the `Paired` reply that
//! hands it over. The registry keeps its SHA-256 hash, never the token. Revoked
//! records are kept (the list shows them), and every revoke or admin change
//! bumps a watch **epoch** so live connections re-read their own record.
//!
//! The registry is one small JSON file written atomically (a `.tmp` beside it,
//! then a rename) with mode 0600.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use anyhow::{Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Utc};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use super::act::proof::{self, PublicKey};
use super::act::{ActRosterEntry, ActTier, ACT_RAISE_TTL};

/// Environment variable that overrides the registry's path (tests).
pub const DEVICES_PATH_ENV: &str = "NOSTROMO_DEVICES_PATH";

// ── wire types ────────────────────────────────────────────────────────────────

/// What kind of client a device is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Iphone,
    Ipad,
    /// An Apple Watch, paired through the phone. It may hold Act like a phone
    /// (its own Secure Enclave key), and it speaks HTTP only (see `watch_http`).
    Watch,
    /// A managed Mac that dials out to this daemon (W10).
    Satellite,
    /// An Apple TV showing the dashboard. Reserved: it can be listed and
    /// revoked and nothing else until its own slices turn on a transport. Its
    /// tier is fixed at View and every state-changing verb is refused (a rule,
    /// not a missing button).
    #[serde(rename = "appletv")]
    AppleTv,
    /// A kind a newer daemon adds. It may be listed and revoked and nothing
    /// else: never a phone, never sent a card, never able to hold Act or to be
    /// replaced by a pairing.
    #[serde(other)]
    Unknown,
}

/// How a kind reaches the daemon. Admission on the WebSocket listener and on
/// `/v1/watch/*` reads this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindTransport {
    /// The paired WebSocket listener (a phone, an iPad).
    WebSocket,
    /// The watch's HTTP surface, `/v1/watch/*`.
    WatchHttp,
    /// The satellite's uplink.
    Uplink,
    /// The Apple TV's HTTP surface, `/v1/tv/*` (`docs/device-tv.md`).
    TvHttp,
    /// No transport: the kind is admitted nowhere.
    None,
}

/// Everything the daemon decides from a device's kind, in one place. No kind is
/// decided anywhere else: add a kind by adding a row to [`DeviceKind::rules`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KindRules {
    /// Shown in device lists, revocable, last-seen, and shown a tier.
    pub listed: bool,
    /// May be raised to Act.
    pub may_hold_act: bool,
    /// Which door the kind comes in by.
    pub transport: KindTransport,
    /// May mint a watch pairing code.
    pub may_mint_watch_pairing: bool,
    /// May be sent approval cards.
    pub may_receive_approval_cards: bool,
    /// Refused every state-changing verb whatever its tier (see
    /// `peer::kind_allows`).
    pub read_only: bool,
    /// A wrist: narrower approval limits, never answers a decision, no queue edits.
    pub wrist_limits: bool,
    /// May send messages (and pictures) to a session, and is named as the sender.
    pub may_send_messages: bool,
    /// May answer an open decision.
    pub may_answer_decisions: bool,
    /// May turn Perri's auto mode on or keep it on (signed, with Act).
    pub may_arm_standing_permission: bool,
    /// May ask what a new session can be started with, and start one (with
    /// Act, on a personal satellite that accepted it).
    pub may_start_sessions: bool,
    /// May turn it off (unsigned, any tier).
    pub may_stop_standing_permission: bool,
    /// May report numbers-only performance snapshots (`ipc::client_diag`).
    pub may_report_diagnostics: bool,
    /// Is sent each Mac's open PRs and may say it is looking at them
    /// (`ipc::changes_device`), at either tier.
    pub may_see_changes: bool,
    /// The word the CLI and the Mac use for the kind.
    pub label: &'static str,
}

impl DeviceKind {
    /// The one table of what each kind may do. Exhaustive: a new kind does not
    /// compile until it has a row.
    pub const fn rules(self) -> KindRules {
        const BASE: KindRules = KindRules {
            listed: false,
            may_hold_act: false,
            transport: KindTransport::None,
            may_mint_watch_pairing: false,
            may_receive_approval_cards: false,
            read_only: false,
            wrist_limits: false,
            may_send_messages: false,
            may_answer_decisions: false,
            may_arm_standing_permission: false,
            may_start_sessions: false,
            may_stop_standing_permission: false,
            may_report_diagnostics: false,
            may_see_changes: false,
            label: "Device",
        };
        match self {
            DeviceKind::Iphone => KindRules {
                listed: true,
                may_hold_act: true,
                transport: KindTransport::WebSocket,
                may_mint_watch_pairing: true,
                may_receive_approval_cards: true,
                may_send_messages: true,
                may_answer_decisions: true,
                may_arm_standing_permission: true,
                may_start_sessions: true,
                may_stop_standing_permission: true,
                may_report_diagnostics: true,
                may_see_changes: true,
                label: "iPhone",
                ..BASE
            },
            DeviceKind::Ipad => KindRules {
                listed: true,
                may_hold_act: true,
                transport: KindTransport::WebSocket,
                may_mint_watch_pairing: true,
                may_receive_approval_cards: true,
                may_send_messages: true,
                may_answer_decisions: true,
                may_arm_standing_permission: true,
                may_start_sessions: true,
                may_stop_standing_permission: true,
                may_report_diagnostics: true,
                may_see_changes: true,
                label: "iPad",
                ..BASE
            },
            DeviceKind::Watch => KindRules {
                listed: true,
                may_hold_act: true,
                transport: KindTransport::WatchHttp,
                may_receive_approval_cards: true,
                wrist_limits: true,
                label: "Apple Watch",
                ..BASE
            },
            DeviceKind::Satellite => KindRules {
                transport: KindTransport::Uplink,
                label: "Mac",
                ..BASE
            },
            DeviceKind::AppleTv => KindRules {
                listed: true,
                transport: KindTransport::TvHttp,
                read_only: true,
                label: "Apple TV",
                ..BASE
            },
            DeviceKind::Unknown => KindRules {
                read_only: true,
                ..BASE
            },
        }
    }

    pub fn is_satellite(self) -> bool {
        matches!(self.rules().transport, KindTransport::Uplink)
    }

    /// Listed, revocable and last-seen (a phone, an iPad, a watch, an Apple TV).
    /// Never a satellite and never an unknown kind.
    pub fn is_device(self) -> bool {
        self.rules().listed
    }

    /// May a device of this kind be raised to Act?
    pub fn can_hold_act(self) -> bool {
        self.rules().may_hold_act
    }

    /// A kind that holds a WebSocket session (a phone, an iPad).
    pub fn is_phone_or_ipad(self) -> bool {
        matches!(self.rules().transport, KindTransport::WebSocket)
    }

    /// A kind the WebSocket listener admits: a phone, an iPad or a satellite.
    fn holds_session(self) -> bool {
        matches!(
            self.rules().transport,
            KindTransport::WebSocket | KindTransport::Uplink
        )
    }
}

/// How much device administration a satellite may relay to the primary (Q1).
/// Stored and printed here; enforced by W10.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SatelliteAdmin {
    Full,
    #[default]
    RevokeOnly,
    ReadOnly,
    Off,
}

impl SatelliteAdmin {
    pub fn as_str(self) -> &'static str {
        match self {
            SatelliteAdmin::Full => "full",
            SatelliteAdmin::RevokeOnly => "revoke_only",
            SatelliteAdmin::ReadOnly => "read_only",
            SatelliteAdmin::Off => "off",
        }
    }

    /// Parse either spelling (`revoke-only` on the command line).
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "full" => Some(Self::Full),
            "revoke_only" => Some(Self::RevokeOnly),
            "read_only" => Some(Self::ReadOnly),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

impl SatelliteAdmin {
    /// How much a level allows: `Off` 0, `ReadOnly` 1, `RevokeOnly` 2, `Full` 3.
    /// Not a derived `Ord`: the declaration order is the reverse.
    pub fn rank(self) -> u8 {
        match self {
            SatelliteAdmin::Off => 0,
            SatelliteAdmin::ReadOnly => 1,
            SatelliteAdmin::RevokeOnly => 2,
            SatelliteAdmin::Full => 3,
        }
    }

    /// The lower of two levels (a local narrowing never widens a grant).
    pub fn min_with(self, other: Self) -> Self {
        if other.rank() < self.rank() {
            other
        } else {
            self
        }
    }
}

/// What a satellite may publish upstream. `Work` (the default, and what a
/// record without one reads as) sends fixed-vocabulary metadata only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Egress {
    #[default]
    Work,
    Personal,
}

impl Egress {
    pub fn as_str(self) -> &'static str {
        match self {
            Egress::Work => "work",
            Egress::Personal => "personal",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "work" => Some(Egress::Work),
            "personal" => Some(Egress::Personal),
            _ => None,
        }
    }
}

/// An active satellite record as the uplink admission needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SatelliteInfo {
    pub name: String,
    pub admin: SatelliteAdmin,
    pub egress: Egress,
}

/// Who revoked a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevokedBy {
    Operator,
    Device,
    /// The same phone paired again (D6).
    Replaced,
    /// The daemon itself ended the record (an Apple TV approval nobody collected).
    System,
}

/// One device as listed to an admin client. Never a token or a hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSummary {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub paired_at: DateTime<Utc>,
    #[serde(default)]
    pub last_seen_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub connected: bool,
    #[serde(default)]
    pub revoked_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub revoked_by: Option<RevokedBy>,
    /// Satellites only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admin: Option<SatelliteAdmin>,
    /// Satellites only; absent on the wire means `work`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub egress: Option<Egress>,
    /// Phones and iPads only: what the device may do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<ActTier>,
    /// Phones and iPads on Act only: the fingerprint of the key the device
    /// confirmed with (`4F2A 91C3 7B10 E5D2`). Never the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub act_key_fingerprint: Option<String>,
    /// How the device last connected: over TLS or plaintext (diagnostic only;
    /// "Secure" is `token_secured`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_transport: Option<LastTransport>,
    /// The current token was minted or replaced over TLS and has never been
    /// presented over plaintext: what "Secure" means.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub token_secured: bool,
    /// When a token this device replaced was last presented (refused). The
    /// operator decides: nothing to do if the device still works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_token_seen_at: Option<DateTime<Utc>>,
    /// Connected phones and iPads: the build the device reported in its
    /// `Hello` (validated; absent when it reported none). Not persisted.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "crate::ipc::client_build::lenient_client_build"
    )]
    pub client_build: Option<crate::ipc::client_build::ClientBuild>,
}

/// How a device's last connection reached the listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LastTransport {
    Tls,
    Plain,
    /// A value a newer daemon wrote.
    #[serde(other)]
    Unknown,
}

impl LastTransport {
    pub fn of(secure: bool) -> Self {
        if secure {
            LastTransport::Tls
        } else {
            LastTransport::Plain
        }
    }
}

/// How long a rotated token waits for its first use before it is dropped (the
/// old token stays valid).
pub const PENDING_TOKEN_TTL: chrono::Duration = chrono::Duration::hours(24);

/// A replaced token's sighting is written (and broadcast) at most this often
/// per device.
pub const OLD_TOKEN_FLAG_EVERY: chrono::Duration = chrono::Duration::minutes(1);

/// Why a pairing code was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairRefusedReason {
    Expired,
    Invalid,
}

/// How a pairing the admin client started ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairOutcomeKind {
    Paired,
    Expired,
    Cancelled,
    LockedOut,
    ConnectionLost,
    /// The code was redeemed but the device could not be saved.
    Failed,
    /// The code was used to replace a paired device's token over TLS (token
    /// rotation); the device keeps its record.
    Secured,
}

/// What the daemon calls every watch (made unique like any name).
pub const WATCH_NAME: &str = "Apple Watch";

// ── the TV's disclosure profile ───────────────────────────────────────────────

/// How much of a host or a focus the Apple TV wall may tell one TV
/// (`docs/device-tv.md` T6). Ordered: `hidden < counts < names < details`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Hidden,
    Counts,
    Names,
    Details,
}

/// What an Apple TV's operator chose to show on it: a level per host and per
/// focus (`host/tag`). Absent means the default of T6. Written by TP3.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvProfile {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub hosts: BTreeMap<String, Level>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub focuses: BTreeMap<String, Level>,
}

impl TvProfile {
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty() && self.focuses.is_empty()
    }

    /// The one setter: `host` (no `tag`) or the focus `host/tag`. `None` removes
    /// the override, which restores the default of T6.
    pub fn set_level(&mut self, host: &str, tag: Option<&str>, level: Option<Level>) {
        let (map, key) = match tag {
            Some(tag) => (&mut self.focuses, format!("{host}/{tag}")),
            None => (&mut self.hosts, host.to_string()),
        };
        match level {
            Some(level) => {
                map.insert(key, level);
            }
            None => {
                map.remove(&key);
            }
        }
    }
}

/// Why an Apple TV's profile could not be read or changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TvProfileError {
    /// No such device, or it is revoked.
    NotFound,
    Ambiguous,
    /// The device is not an Apple TV.
    NotATv,
    /// In effect in memory, but not written to disk.
    NotSaved,
}

/// What the wall needs of one TV record: its tile-id key and its profile.
#[derive(Debug, Clone)]
pub struct TvWallKey {
    pub salt: Vec<u8>,
    pub profile: TvProfile,
    /// [`DeviceRegistry::tv_profile_version`] when this was read.
    pub version: u64,
}

// ── records ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(from = "RecordWire", into = "RecordWire")]
struct DeviceRecord {
    id: String,
    name: String,
    kind: DeviceKind,
    /// The kind as written in `devices.json` when this daemon does not know it
    /// (a newer daemon's): written back as it was, never as `"unknown"`.
    unknown_kind: Option<String>,
    /// base64url of SHA-256(token).
    token_hash: String,
    admin: Option<SatelliteAdmin>,
    egress: Option<Egress>,
    paired_at: DateTime<Utc>,
    last_seen_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
    revoked_by: Option<RevokedBy>,
    /// Phones and iPads only: set when the device confirmed an Act grant.
    act: Option<ActGrantRecord>,
    /// A rotated token not used yet: its hash and when it was issued. The
    /// first use makes it the token and the old one invalid.
    pending: Option<PendingToken>,
    last_transport: Option<LastTransport>,
    /// See [`DeviceSummary::token_secured`].
    token_secured: bool,
    /// Hashes of tokens this record replaced (an old current at a promotion,
    /// a replaced pending), most recent last, at most
    /// [`MAX_SUPERSEDED_TOKENS`]. Presented, they are refused like unknown
    /// tokens and flagged (`old_token_seen_at`), never auto-revoked.
    superseded: Vec<String>,
    old_token_seen_at: Option<DateTime<Utc>>,
    /// A watch only: the phone whose code paired it (`None` for a Mac code).
    /// Its push settings are the watch's "Waiting on you" settings. Never
    /// cleared by revoking that phone: a revoked or missing companion reads as
    /// "use defaults". An older daemon rewriting `devices.json` drops it.
    companion: Option<String>,
    /// An Apple TV only: 32 random bytes (base64url) that key the opaque tile
    /// ids the wall sends this TV. An older daemon rewriting `devices.json`
    /// drops it, which only re-keys the ids.
    tile_salt: Option<String>,
    /// An Apple TV only: what the wall may tell this TV (`docs/device-tv.md` T6).
    tv_profile: TvProfile,
}

/// How many replaced token hashes a record remembers.
pub const MAX_SUPERSEDED_TOKENS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingToken {
    hash: String,
    issued_at: DateTime<Utc>,
}

/// A [`DeviceRecord`] as `devices.json` holds it. The kind is read as text so a
/// kind this daemon does not know survives a read and a rewrite.
#[derive(Serialize, Deserialize)]
struct RecordWire {
    id: String,
    name: String,
    kind: String,
    token_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    admin: Option<SatelliteAdmin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    egress: Option<Egress>,
    paired_at: DateTime<Utc>,
    #[serde(default)]
    last_seen_at: Option<DateTime<Utc>>,
    #[serde(default)]
    revoked_at: Option<DateTime<Utc>>,
    #[serde(default)]
    revoked_by: Option<RevokedBy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    act: Option<ActGrantRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_token_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_issued_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    last_transport: Option<LastTransport>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    token_secured: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    superseded_token_hashes: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    old_token_seen_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    companion: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tile_salt: Option<String>,
    #[serde(default, skip_serializing_if = "TvProfile::is_empty")]
    tv_profile: TvProfile,
}

impl From<RecordWire> for DeviceRecord {
    fn from(w: RecordWire) -> Self {
        let kind: DeviceKind = serde_json::from_value(serde_json::Value::String(w.kind.clone()))
            .unwrap_or(DeviceKind::Unknown);
        let unknown_kind = (kind == DeviceKind::Unknown && w.kind != "unknown").then_some(w.kind);
        Self {
            id: w.id,
            name: w.name,
            kind,
            unknown_kind,
            token_hash: w.token_hash,
            admin: w.admin,
            egress: w.egress,
            paired_at: w.paired_at,
            last_seen_at: w.last_seen_at,
            revoked_at: w.revoked_at,
            revoked_by: w.revoked_by,
            act: w.act,
            pending: match (w.pending_token_hash, w.pending_issued_at) {
                (Some(hash), Some(issued_at)) => Some(PendingToken { hash, issued_at }),
                _ => None,
            },
            last_transport: w.last_transport,
            token_secured: w.token_secured,
            superseded: w.superseded_token_hashes,
            old_token_seen_at: w.old_token_seen_at,
            companion: w.companion,
            tile_salt: w.tile_salt,
            tv_profile: w.tv_profile,
        }
    }
}

impl From<DeviceRecord> for RecordWire {
    fn from(r: DeviceRecord) -> Self {
        let kind = r.unknown_kind.unwrap_or_else(|| {
            serde_json::to_value(r.kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "unknown".to_owned())
        });
        Self {
            id: r.id,
            name: r.name,
            kind,
            token_hash: r.token_hash,
            admin: r.admin,
            egress: r.egress,
            paired_at: r.paired_at,
            last_seen_at: r.last_seen_at,
            revoked_at: r.revoked_at,
            revoked_by: r.revoked_by,
            act: r.act,
            pending_token_hash: r.pending.as_ref().map(|p| p.hash.clone()),
            pending_issued_at: r.pending.as_ref().map(|p| p.issued_at),
            last_transport: r.last_transport,
            token_secured: r.token_secured,
            superseded_token_hashes: r.superseded,
            old_token_seen_at: r.old_token_seen_at,
            companion: r.companion,
            tile_salt: r.tile_salt,
            tv_profile: r.tv_profile,
        }
    }
}

/// The device-held key a human confirmed for Act (never a satellite record).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ActGrantRecord {
    /// base64url X9.63 point.
    public_key: String,
    key_id: String,
    granted_at: DateTime<Utc>,
}

impl DeviceRecord {
    fn active(&self) -> bool {
        self.revoked_at.is_none()
    }

    /// An Act grant counts only for a kind that may hold one: a hand-edited
    /// record for a kind fixed at View stays at View.
    fn holds_act(&self) -> bool {
        self.act.is_some() && self.kind.can_hold_act()
    }

    fn summary(&self, connected: bool, pending: bool) -> DeviceSummary {
        let phone = self.kind.is_device();
        DeviceSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: self.kind,
            paired_at: self.paired_at,
            last_seen_at: self.last_seen_at,
            connected,
            revoked_at: self.revoked_at,
            revoked_by: self.revoked_by,
            admin: self.admin,
            egress: self
                .kind
                .is_satellite()
                .then(|| self.egress.unwrap_or_default()),
            tier: phone.then_some(match (self.holds_act(), pending) {
                (true, _) => ActTier::Act,
                (false, true) => ActTier::Pending,
                (false, false) => ActTier::Watch,
            }),
            act_key_fingerprint: self
                .act
                .as_ref()
                .and_then(|a| PublicKey::parse(&a.public_key))
                .map(|k| proof::fingerprint(&k)),
            last_transport: self.last_transport,
            token_secured: self.token_secured,
            old_token_seen_at: self.old_token_seen_at,
            client_build: None,
        }
    }

    /// Remember a token hash this record no longer accepts.
    fn supersede(&mut self, hash: String) {
        self.superseded.push(hash);
        if self.superseded.len() > MAX_SUPERSEDED_TOKENS {
            self.superseded.remove(0);
        }
    }

    /// Forget every token but the current one (a revoke).
    fn clear_rotation(&mut self) {
        self.pending = None;
        self.superseded.clear();
        self.old_token_seen_at = None;
    }
}

/// An open Act raise: in memory only, so a daemon restart drops it and the
/// device is back on View (a raise lapses; nothing about it is on disk).
///
/// A raise is over when **either** clock says so: the monotonic `deadline`
/// (a wall-clock step back cannot extend it) or the wall-clock `expires_at`
/// shown to the device and the CLI (the monotonic clock does not advance while
/// a Mac sleeps, so a raise spanning a sleep would otherwise outlive the time
/// it displayed). A clock change can cut a raise short, never stretch it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActRaise {
    pub grant_id: String,
    pub challenge: String,
    pub expires_at: DateTime<Utc>,
    deadline: Instant,
    /// The key id of the first good confirm.
    pub confirmed_key: Option<String>,
    bad_proofs: u8,
}

impl ActRaise {
    /// Is the raise still open at `now`? Both clocks must agree (see the type).
    fn open_at(&self, now: Instant) -> bool {
        self.deadline > now && self.expires_at > Utc::now()
    }
}

/// Why an Act verb on the registry failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActGrantError {
    Unknown,
    Ambiguous,
    /// Satellites and revoked devices take no Act grant.
    NotADevice,
    AlreadyAct,
    /// No open raise for this grant (never raised, lapsed, voided or replaced).
    Lapsed,
    BadProof,
    /// A second device answered the raise: it is void and Act is cleared.
    Contested,
    /// The third bad proof: the raise is void.
    BadProofsVoided,
    NotSaved,
}

impl ActGrantError {
    pub fn reason(&self) -> &'static str {
        match self {
            ActGrantError::Unknown => "unknown_device",
            ActGrantError::Ambiguous => "ambiguous_name",
            ActGrantError::NotADevice => "not_a_device",
            ActGrantError::AlreadyAct => "already_act",
            ActGrantError::Lapsed => "lapsed",
            ActGrantError::BadProof => "bad_proof",
            ActGrantError::Contested => "contested",
            ActGrantError::BadProofsVoided => "bad_proofs_voided",
            ActGrantError::NotSaved => "not_saved",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmOutcome {
    Confirmed { key_id: String },
    AlreadyConfirmed,
}

/// Three bad proofs void a raise.
const MAX_BAD_PROOFS: u8 = 3;

#[derive(Debug, Default, Serialize, Deserialize)]
struct RegistryFile {
    #[serde(default)]
    server_id: String,
    #[serde(default)]
    devices: Vec<DeviceRecord>,
}

/// What a bearer token resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenCheck {
    Active { id: String },
    Revoked,
    Unknown,
}

/// What presenting a token did ([`DeviceRegistry::present`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presented {
    pub check: TokenCheck,
    /// Something the devices list shows changed (`token_secured`,
    /// `old_token_seen_at`): broadcast it.
    pub changed: bool,
}

/// An active record, as a token rotation needs it.
#[derive(Debug, Clone)]
pub struct RotationSubject {
    pub name: String,
    pub kind: DeviceKind,
    /// `Some` when the record holds an Act grant: the key, or `None` inside
    /// when the stored key does not parse (no proof can then verify).
    pub act_key: Option<Option<PublicKey>>,
    pub token_secured: bool,
}

/// A device's current standing, by id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceStanding {
    Active,
    Revoked(RevokedBy),
}

/// A secret that never prints: its `Debug` is redacted, so a stray `{:?}` of a
/// message or struct holding a token cannot leak it. Serialises as the bare string.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// The result of redeeming a pairing.
#[derive(Clone)]
pub struct Redeemed {
    pub device_id: String,
    /// The token's only plaintext. Goes into the `Paired` reply and nowhere else.
    pub token: String,
    pub name: String,
    pub replaced: bool,
}

impl std::fmt::Debug for Redeemed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redeemed")
            .field("device_id", &self.device_id)
            .field("token", &"<redacted>")
            .field("name", &self.name)
            .field("replaced", &self.replaced)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RevokeError {
    Unknown,
    Ambiguous,
    /// The change is in effect in memory (live sockets are closed) but could
    /// not be written to disk, so it would be undone by a restart.
    NotSaved,
}

/// Why a rename was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameError {
    Unknown,
    Ambiguous,
    /// A satellite's name is its host name: routing, TV levels and acceptance
    /// reports are keyed by it.
    Satellite,
    Empty,
    /// Another active device has it.
    Taken,
    /// In effect now, but not on disk.
    NotSaved,
}

/// A device that was renamed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Renamed {
    pub id: String,
    pub old_name: String,
    pub name: String,
}

/// The device a revoke hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revoked {
    pub id: String,
    pub name: String,
}

// ── registry ──────────────────────────────────────────────────────────────────

pub struct DeviceRegistry {
    path: PathBuf,
    state: Mutex<RegistryFile>,
    epoch: watch::Sender<u64>,
    /// When `last_seen_at` was last written to disk, and how often it may be.
    touch_saved: Mutex<Option<std::time::Instant>>,
    touch_save_every: std::time::Duration,
    /// Open Act raises by device id. Lock order: `state`, then this.
    act_raises: Mutex<HashMap<String, ActRaise>>,
    /// Milliseconds an Act raise waits for the device; tests shorten it.
    act_raise_ttl_ms: std::sync::atomic::AtomicU64,
    /// Moves on every change to any TV's profile, so the wall's short cache
    /// can tell a build made before the change from one made after it.
    tv_profile_version: std::sync::atomic::AtomicU64,
}

/// `last_seen_at` is kept in memory on every connect and disconnect but written
/// to disk at most this often, so a client cannot make the daemon hammer the disk.
const TOUCH_SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// `~/.nostromo/devices.json`, or `NOSTROMO_DEVICES_PATH`.
pub fn default_devices_path() -> PathBuf {
    if let Some(p) = std::env::var_os(DEVICES_PATH_ENV) {
        return PathBuf::from(p);
    }
    dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".nostromo")
        .join("devices.json")
}

/// The names of the active records in the registry file at `path` whose
/// token is not secured, in file order. Reads only (works with the daemon
/// down); a missing file has none.
pub fn not_secure_names(path: &Path) -> Result<Vec<String>> {
    let file: RegistryFile = match std::fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => RegistryFile::default(),
        Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
    };
    Ok(file
        .devices
        .into_iter()
        .filter(|d| d.active() && !d.token_secured)
        .map(|d| d.name)
        .collect())
}

impl DeviceRegistry {
    /// Load the registry at `path`, minting its `server_id` on first load.
    pub fn load(path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let mut file: RegistryFile = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("parse {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => RegistryFile::default(),
            Err(e) => return Err(e).with_context(|| format!("read {}", path.display())),
        };
        let minted = file.server_id.is_empty();
        if minted {
            file.server_id = random_token();
        }
        let (epoch, _) = watch::channel(0);
        let registry = Self {
            path,
            state: Mutex::new(file),
            epoch,
            touch_saved: Mutex::new(None),
            touch_save_every: TOUCH_SAVE_EVERY,
            act_raises: Mutex::new(HashMap::new()),
            act_raise_ttl_ms: std::sync::atomic::AtomicU64::new(ACT_RAISE_TTL.as_millis() as u64),
            tv_profile_version: std::sync::atomic::AtomicU64::new(0),
        };
        if minted {
            registry.save(&registry.state.lock().unwrap())?;
        }
        Ok(registry)
    }

    /// How often `last_seen_at` may be written to disk (tests shorten it).
    pub fn with_touch_save_every(mut self, every: std::time::Duration) -> Self {
        self.touch_save_every = every;
        self
    }

    /// How long an Act raise waits for the device before it lapses. The
    /// default is `ACT_RAISE_TTL` (10 minutes); tests shorten it.
    pub fn set_act_raise_ttl(&self, ttl: std::time::Duration) {
        self.act_raise_ttl_ms
            .store(ttl.as_millis() as u64, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn act_raise_ttl(&self) -> std::time::Duration {
        std::time::Duration::from_millis(
            self.act_raise_ttl_ms
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    pub fn server_id(&self) -> String {
        self.state.lock().unwrap().server_id.clone()
    }

    /// A receiver that changes on every revoke and admin change.
    pub fn subscribe_epoch(&self) -> watch::Receiver<u64> {
        self.epoch.subscribe()
    }

    /// Is there at least one record that is not revoked (a phone, an iPad or
    /// a satellite)?
    pub fn has_active_device(&self) -> bool {
        // Called from the keep-awake service every tick: a lock another task
        // poisoned must not take the service down. Read the data as it stands.
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .devices
            .iter()
            .any(|d| d.active())
    }

    /// Look a bearer token up: what it is now, with no side effects (no
    /// promotion, nothing flagged). Compares against every record's current
    /// hash. The listener uses [`Self::present`].
    pub fn validate(&self, token: &str) -> TokenCheck {
        let hash = hash_token(token);
        let state = self.state.lock().unwrap();
        let mut found = None;
        for rec in &state.devices {
            if ct_eq(rec.token_hash.as_bytes(), hash.as_bytes()) {
                found = Some(rec);
            }
        }
        match found {
            Some(rec) if rec.active() => TokenCheck::Active { id: rec.id.clone() },
            Some(_) => TokenCheck::Revoked,
            None => TokenCheck::Unknown,
        }
    }

    /// [`Self::present`] without a peer address.
    pub fn validate_at(&self, token: &str, now: DateTime<Utc>, secure: bool) -> TokenCheck {
        self.present(token, now, secure, None).check
    }

    /// A token presented to the listener at `now`, over TLS when `secure`:
    ///
    /// * the current token: `Active`; a secured one over plaintext stops
    ///   being secured (`warn!`);
    /// * a pending (rotated) token within [`PENDING_TOKEN_TTL`] of its issue,
    ///   **over TLS**: it becomes current, the old one is superseded, the
    ///   record is secured and the epoch moves (connections on the old token
    ///   close); **over plaintext**: it is dropped (it crossed the network in
    ///   the clear) and answered `Unknown`;
    /// * a superseded token: `Unknown`, exactly like one never issued, and the
    ///   record is flagged (`old_token_seen_at`, `warn!`); never revoked;
    /// * a pending token past its time is dropped silently (not superseded).
    ///
    /// No token or hash is ever logged.
    pub fn present(
        &self,
        token: &str,
        now: DateTime<Utc>,
        secure: bool,
        peer: Option<std::net::IpAddr>,
    ) -> Presented {
        let hash = hash_token(token);
        let mut state = self.state.lock().unwrap();
        let (mut found, mut pending, mut superseded) = (None, None, None);
        let mut dirty = false;
        for (i, rec) in state.devices.iter_mut().enumerate() {
            if ct_eq(rec.token_hash.as_bytes(), hash.as_bytes()) {
                found = Some(i);
            }
            if rec
                .pending
                .as_ref()
                .is_some_and(|p| now - p.issued_at >= PENDING_TOKEN_TTL)
            {
                rec.pending = None;
                dirty = true;
            }
            if rec
                .pending
                .as_ref()
                .is_some_and(|p| ct_eq(p.hash.as_bytes(), hash.as_bytes()))
            {
                pending = Some(i);
            }
            if rec
                .superseded
                .iter()
                .any(|h| ct_eq(h.as_bytes(), hash.as_bytes()))
            {
                superseded = Some(i);
            }
        }
        let transport = if secure { "tls" } else { "plain" };
        let peer = peer.map_or_else(|| "-".to_string(), |p| p.to_string());
        let (check, changed, promoted) = if let Some(i) = found {
            let rec = &mut state.devices[i];
            if !rec.active() {
                (TokenCheck::Revoked, false, false)
            } else {
                let lost = !secure && rec.token_secured;
                if lost {
                    rec.token_secured = false;
                    dirty = true;
                    tracing::warn!(
                        device = %rec.id,
                        peer = %peer,
                        "a secured device token arrived over plaintext; the device is no longer secure"
                    );
                }
                (TokenCheck::Active { id: rec.id.clone() }, lost, false)
            }
        } else if let Some(i) = pending.filter(|i| state.devices[*i].active()) {
            let rec = &mut state.devices[i];
            let p = rec.pending.take().expect("matched a pending token");
            dirty = true;
            if secure {
                let old = std::mem::replace(&mut rec.token_hash, p.hash);
                rec.supersede(old);
                rec.token_secured = true;
                tracing::info!(device = %rec.id, "rotated device token in use; the old one no longer works");
                (TokenCheck::Active { id: rec.id.clone() }, true, true)
            } else {
                tracing::warn!(
                    device = %rec.id,
                    "a rotated token arrived over plaintext and was discarded"
                );
                (TokenCheck::Unknown, false, false)
            }
        } else if let Some(i) = superseded.filter(|i| state.devices[*i].active()) {
            let rec = &mut state.devices[i];
            // At most once a minute per device: whoever holds the old token
            // cannot make the daemon write and broadcast on every attempt.
            let recent = rec.old_token_seen_at.is_some_and(|at| {
                (chrono::Duration::zero()..OLD_TOKEN_FLAG_EVERY).contains(&(now - at))
            });
            if recent {
                (TokenCheck::Unknown, false, false)
            } else {
                rec.old_token_seen_at = Some(now);
                dirty = true;
                tracing::warn!(
                    device = %rec.id,
                    transport,
                    peer = %peer,
                    "a token this device replaced was presented and refused; if the device stopped working, remove it and pair it again"
                );
                (TokenCheck::Unknown, true, false)
            }
        } else {
            (TokenCheck::Unknown, false, false)
        };
        if dirty {
            if let Err(e) = self.save(&state) {
                // In effect in memory; a restart may bring the old state back.
                tracing::warn!("could not save the device registry after a token check: {e:#}");
            }
        }
        drop(state);
        if promoted {
            self.bump();
        }
        Presented { check, changed }
    }

    /// Is `token_hash` the current token of the active record `id`? A
    /// connection admitted with a token that was since replaced is not.
    pub fn is_current_token(&self, id: &str, token_hash: &str) -> bool {
        let state = self.state.lock().unwrap();
        state.devices.iter().any(|d| {
            d.id == id && d.active() && ct_eq(d.token_hash.as_bytes(), token_hash.as_bytes())
        })
    }

    /// The active record `id` as a rotation needs it: name, kind, the Act key
    /// when it holds a grant, and whether its token is secured.
    pub fn rotation_subject(&self, id: &str) -> Option<RotationSubject> {
        let state = self.state.lock().unwrap();
        let d = state.devices.iter().find(|d| d.id == id && d.active())?;
        Some(RotationSubject {
            name: d.name.clone(),
            kind: d.kind,
            act_key: d.act.as_ref().map(|a| PublicKey::parse(&a.public_key)),
            token_secured: d.token_secured,
        })
    }

    /// Issue a new token for the active phone, iPad or satellite `id`, kept as
    /// its **pending** token (replacing any earlier one) until first used. The
    /// current token keeps working. Returns the new token's only plaintext.
    pub fn rotate_token_at(&self, id: &str, now: DateTime<Utc>) -> Result<String> {
        let token = random_token();
        let mut state = self.state.lock().unwrap();
        let rec = state
            .devices
            .iter_mut()
            .find(|d| d.id == id && d.active())
            .ok_or_else(|| anyhow::anyhow!("no active device"))?;
        if !rec.kind.holds_session() {
            anyhow::bail!("this kind of device cannot rotate its token");
        }
        let replaced = rec.pending.replace(PendingToken {
            hash: hash_token(&token),
            issued_at: now,
        });
        if let Some(old) = replaced {
            rec.supersede(old.hash);
        }
        rec.old_token_seen_at = None;
        self.save(&state)?;
        Ok(token)
    }

    /// Record how `id` is connected now (kept in memory; written with the
    /// next [`Self::touch`] that saves).
    pub fn note_transport(&self, id: &str, transport: LastTransport) {
        let mut state = self.state.lock().unwrap();
        if let Some(rec) = state.devices.iter_mut().find(|d| d.id == id) {
            rec.last_transport = Some(transport);
        }
    }

    pub fn standing(&self, id: &str) -> Option<DeviceStanding> {
        let state = self.state.lock().unwrap();
        state.devices.iter().find(|d| d.id == id).map(|d| {
            if d.active() {
                DeviceStanding::Active
            } else {
                DeviceStanding::Revoked(d.revoked_by.unwrap_or(RevokedBy::Operator))
            }
        })
    }

    /// Redeem a pairing: mint a token and record the device. When
    /// `replace_device` names an active record it is revoked first
    /// (`revoked_by: replaced`) so the new record can keep its name, all in one
    /// save. Names are de-duplicated case-insensitively among *active* devices.
    pub fn redeem(
        &self,
        name: &str,
        kind: DeviceKind,
        admin: Option<SatelliteAdmin>,
        replace_device: Option<&str>,
    ) -> Result<Redeemed> {
        self.redeem_with_egress(name, kind, admin, None, replace_device)
    }

    /// [`Self::redeem`] with the egress a satellite is enrolled with (`None`
    /// reads as `work`). Ignored for a phone or iPad.
    pub fn redeem_with_egress(
        &self,
        name: &str,
        kind: DeviceKind,
        admin: Option<SatelliteAdmin>,
        egress: Option<Egress>,
        replace_device: Option<&str>,
    ) -> Result<Redeemed> {
        self.redeem_with_transport(name, kind, admin, egress, replace_device, false)
    }

    /// [`Self::redeem_with_egress`], minted over TLS when `secure` (the new
    /// token is then `token_secured`).
    pub fn redeem_with_transport(
        &self,
        name: &str,
        kind: DeviceKind,
        admin: Option<SatelliteAdmin>,
        egress: Option<Egress>,
        replace_device: Option<&str>,
        secure: bool,
    ) -> Result<Redeemed> {
        self.redeem_record(name, kind, admin, egress, replace_device, secure, None)
    }

    /// A watch paired from a phone's code (`companion` = that phone's device
    /// id) or a Mac's (`None`).
    pub fn redeem_watch(&self, companion: Option<&str>, secure: bool) -> Result<Redeemed> {
        self.redeem_record(
            WATCH_NAME,
            DeviceKind::Watch,
            None,
            None,
            None,
            secure,
            companion,
        )
    }

    /// Record whether the token of `id` went out over TLS (an Apple TV's token
    /// is minted at approval and handed over by its next poll, so only the poll
    /// knows).
    pub fn set_token_secured(&self, id: &str, secured: bool) {
        let mut state = self.state.lock().unwrap();
        if let Some(rec) = state.devices.iter_mut().find(|d| d.id == id && d.active()) {
            rec.token_secured = secured;
            if let Err(e) = self.save(&state) {
                tracing::warn!("could not save the device registry: {e:#}");
            }
        }
    }

    /// An Apple TV approved on the primary: always kind `appletv`, named as the
    /// TV asked (de-duplicated like any device name).
    pub fn redeem_tv(&self, name: &str, secure: bool) -> Result<Redeemed> {
        self.redeem_record(name, DeviceKind::AppleTv, None, None, None, secure, None)
    }

    /// The phone a watch was paired through, while that phone is still active.
    /// The one lookup: a revoked, missing or non-phone companion is `None`.
    pub fn companion_of(&self, watch_id: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        let watch = state
            .devices
            .iter()
            .find(|d| d.id == watch_id && d.kind == DeviceKind::Watch)?;
        let phone = watch.companion.as_deref()?;
        state
            .devices
            .iter()
            .any(|d| d.id == phone && d.active() && d.kind.rules().may_mint_watch_pairing)
            .then(|| phone.to_string())
    }

    /// The raw `companion` field of a record, revoked or not (diagnostics, tests).
    pub fn companion_recorded(&self, device_id: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        state
            .devices
            .iter()
            .find(|d| d.id == device_id)?
            .companion
            .clone()
    }

    #[allow(clippy::too_many_arguments)]
    fn redeem_record(
        &self,
        name: &str,
        kind: DeviceKind,
        admin: Option<SatelliteAdmin>,
        egress: Option<Egress>,
        replace_device: Option<&str>,
        secure: bool,
        companion: Option<&str>,
    ) -> Result<Redeemed> {
        let token = random_token();
        let now = Utc::now();
        // A watch's name is the daemon's, whatever the client sent.
        let name = if kind == DeviceKind::Watch {
            WATCH_NAME
        } else {
            name
        };
        let (device_id, final_name, replaced) = {
            let mut state = self.state.lock().unwrap();
            let mut replaced = false;
            if let Some(old) = replace_device {
                if let Some(rec) = state
                    .devices
                    .iter_mut()
                    .find(|d| d.id == old && d.active() && kind.is_device() && d.kind == kind)
                {
                    rec.revoked_at = Some(now);
                    rec.revoked_by = Some(RevokedBy::Replaced);
                    rec.act = None;
                    rec.clear_rotation();
                    self.act_raises.lock().unwrap().remove(&rec.id);
                    replaced = true;
                }
            }
            let final_name = unique_name(&state.devices, name);
            let device_id = format!("dev_{}", &random_token()[..12]);
            state.devices.push(DeviceRecord {
                id: device_id.clone(),
                name: final_name.clone(),
                kind,
                unknown_kind: None,
                token_hash: hash_token(&token),
                admin: kind
                    .is_satellite()
                    .then(|| admin.unwrap_or(SatelliteAdmin::RevokeOnly)),
                egress: kind.is_satellite().then(|| egress.unwrap_or_default()),
                paired_at: now,
                last_seen_at: None,
                revoked_at: None,
                revoked_by: None,
                act: None,
                pending: None,
                last_transport: None,
                token_secured: secure,
                superseded: Vec::new(),
                old_token_seen_at: None,
                companion: (kind == DeviceKind::Watch)
                    .then(|| companion.map(str::to_string))
                    .flatten(),
                tile_salt: (kind == DeviceKind::AppleTv).then(random_token),
                tv_profile: TvProfile::default(),
            });
            if let Err(e) = self.save(&state) {
                // Not saved is not paired: the record must not linger in memory
                // (and reach the disk with the next save) with a token nobody holds.
                state.devices.retain(|d| d.id != device_id);
                return Err(e);
            }
            (device_id, final_name, replaced)
        };
        if replaced {
            self.bump();
        }
        Ok(Redeemed {
            device_id,
            token,
            name: final_name,
            replaced,
        })
    }

    /// Admit a socket in one look at the registry: `None` when the device is
    /// unknown or no longer active, `Some(None)` for an active phone or iPad,
    /// `Some(Some(info))` for an active satellite. One lock, so a revoke
    /// cannot land between "active" and "which kind" and turn a satellite
    /// into a phone.
    pub fn admit(&self, device_id: &str) -> Option<Option<SatelliteInfo>> {
        let state = self.state.lock().unwrap();
        let d = state
            .devices
            .iter()
            .find(|d| d.id == device_id && d.active())?;
        // Only a phone, an iPad or a satellite holds a WebSocket session. A
        // watch speaks HTTP only (`watch_http`), and a kind this daemon does
        // not know is never admitted as a phone.
        if !d.kind.holds_session() {
            return None;
        }
        Some(d.kind.is_satellite().then(|| SatelliteInfo {
            name: d.name.clone(),
            admin: d.admin.unwrap_or_default(),
            egress: d.egress.unwrap_or_default(),
        }))
    }

    /// The record behind `device_id` when it is an active satellite.
    pub fn satellite_info(&self, device_id: &str) -> Option<SatelliteInfo> {
        let state = self.state.lock().unwrap();
        state
            .devices
            .iter()
            .find(|d| d.id == device_id && d.active() && d.kind.is_satellite())
            .map(|d| SatelliteInfo {
                name: d.name.clone(),
                admin: d.admin.unwrap_or_default(),
                egress: d.egress.unwrap_or_default(),
            })
    }

    /// Every active satellite, with when it was last seen and whether its
    /// egress is `work`: what a voice summary's `stale_hosts` is checked against
    /// the connected hosts from.
    pub fn satellite_last_seen(&self) -> Vec<super::voice_summary::RegistrySatellite> {
        let state = self.state.lock().unwrap();
        state
            .devices
            .iter()
            .filter(|d| d.active() && d.kind.is_satellite())
            .map(|d| super::voice_summary::RegistrySatellite {
                host: d.name.clone(),
                last_seen: d.last_seen_at,
                work: d.egress.unwrap_or_default() == Egress::Work,
            })
            .collect()
    }

    /// An active Apple TV's tile-id key and profile. A record without a salt (an
    /// older daemon rewrote it) is keyed by its token hash, which is as secret.
    pub fn tv_wall_key(&self, device_id: &str) -> Option<TvWallKey> {
        let state = self.state.lock().unwrap();
        let d = state
            .devices
            .iter()
            .find(|d| d.id == device_id && d.active() && d.kind == DeviceKind::AppleTv)?;
        let salt = d.tile_salt.as_deref().unwrap_or(&d.token_hash);
        Some(TvWallKey {
            salt: salt.as_bytes().to_vec(),
            profile: d.tv_profile.clone(),
            version: self.tv_profile_version(),
        })
    }

    /// Moves whenever any TV's profile changes.
    pub fn tv_profile_version(&self) -> u64 {
        self.tv_profile_version
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// An active Apple TV's id and profile, by id or exact name.
    pub fn tv_profile_of(&self, selector: &str) -> Result<(String, TvProfile), TvProfileError> {
        let state = self.state.lock().unwrap();
        let rec = Self::active_tv(&state, selector)?;
        Ok((rec.id.clone(), rec.tv_profile.clone()))
    }

    /// Change an active Apple TV's profile in place (by id or exact name) and
    /// write it. The change is in effect even when it could not be saved
    /// (`NotSaved`). A revoked TV's profile is never touched.
    pub fn edit_tv_profile(
        &self,
        selector: &str,
        edit: impl FnOnce(&mut TvProfile),
    ) -> Result<(String, TvProfile), TvProfileError> {
        let mut state = self.state.lock().unwrap();
        let idx = Self::active_tv_index(&state, selector)?;
        let rec = &mut state.devices[idx];
        edit(&mut rec.tv_profile);
        let done = (rec.id.clone(), rec.tv_profile.clone());
        self.tv_profile_version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.save(&state).map_err(|_| TvProfileError::NotSaved)?;
        Ok(done)
    }

    fn active_tv_index(state: &RegistryFile, selector: &str) -> Result<usize, TvProfileError> {
        let idx = Self::index_of(state, selector).map_err(|e| match e {
            RevokeError::Ambiguous => TvProfileError::Ambiguous,
            _ => TvProfileError::NotFound,
        })?;
        let rec = &state.devices[idx];
        if !rec.active() {
            return Err(TvProfileError::NotFound);
        }
        if rec.kind != DeviceKind::AppleTv {
            return Err(TvProfileError::NotATv);
        }
        Ok(idx)
    }

    fn active_tv<'a>(
        state: &'a RegistryFile,
        selector: &str,
    ) -> Result<&'a DeviceRecord, TvProfileError> {
        Self::active_tv_index(state, selector).map(|i| &state.devices[i])
    }

    /// Replace an active Apple TV's profile (what TP3's admin verbs write). A
    /// device that is not an active TV is refused (`false`).
    pub fn set_tv_profile(&self, device_id: &str, profile: TvProfile) -> Result<bool> {
        let mut state = self.state.lock().unwrap();
        let Some(rec) = state
            .devices
            .iter_mut()
            .find(|d| d.id == device_id && d.active() && d.kind == DeviceKind::AppleTv)
        else {
            return Ok(false);
        };
        rec.tv_profile = profile;
        self.tv_profile_version
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.save(&state)?;
        Ok(true)
    }

    /// [`Self::kind_of`] for a record that has not been revoked.
    pub fn active_kind_of(&self, device_id: &str) -> Option<DeviceKind> {
        let state = self.state.lock().unwrap();
        state
            .devices
            .iter()
            .find(|d| d.id == device_id && d.active())
            .map(|d| d.kind)
    }

    /// The kind of any record (active or not), for the admin arm that must
    /// tell a phone from a satellite before it revokes.
    pub fn kind_of(&self, device_id: &str) -> Option<DeviceKind> {
        let state = self.state.lock().unwrap();
        state
            .devices
            .iter()
            .find(|d| d.id == device_id)
            .map(|d| d.kind)
    }

    /// The name of any record (active or not), for logs.
    pub fn name_of(&self, device_id: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        state
            .devices
            .iter()
            .find(|d| d.id == device_id)
            .map(|d| d.name.clone())
    }

    /// Names of the active satellites whose level is `full`.
    pub fn full_hosts(&self) -> Vec<String> {
        let state = self.state.lock().unwrap();
        let mut v: Vec<String> = state
            .devices
            .iter()
            .filter(|d| {
                d.active()
                    && d.kind.is_satellite()
                    && d.admin.unwrap_or_default() == SatelliteAdmin::Full
            })
            .map(|d| d.name.clone())
            .collect();
        v.sort();
        v
    }

    /// Which record `selector` names: an id, or the exact (case-insensitive)
    /// name of an *active* device.
    pub fn resolve(&self, selector: &str) -> Result<Revoked, RevokeError> {
        let state = self.state.lock().unwrap();
        let idx = Self::index_of(&state, selector)?;
        Ok(Revoked {
            id: state.devices[idx].id.clone(),
            name: state.devices[idx].name.clone(),
        })
    }

    fn index_of(state: &RegistryFile, selector: &str) -> Result<usize, RevokeError> {
        if let Some(i) = state.devices.iter().position(|d| d.id == selector) {
            return Ok(i);
        }
        let named: Vec<usize> = state
            .devices
            .iter()
            .enumerate()
            .filter(|(_, d)| d.active() && d.name.eq_ignore_ascii_case(selector))
            .map(|(i, _)| i)
            .collect();
        match named.as_slice() {
            [] => Err(RevokeError::Unknown),
            [i] => Ok(*i),
            _ => Err(RevokeError::Ambiguous),
        }
    }

    /// Revoke by id, or by the exact (case-insensitive) name of an *active*
    /// device.
    pub fn revoke(&self, selector: &str, by: RevokedBy) -> Result<Revoked, RevokeError> {
        let revoked = {
            let mut state = self.state.lock().unwrap();
            let idx = Self::index_of(&state, selector)?;
            let rec = &mut state.devices[idx];
            if rec.active() {
                rec.revoked_at = Some(Utc::now());
                rec.revoked_by = Some(by);
            }
            rec.act = None;
            rec.clear_rotation();
            self.act_raises.lock().unwrap().remove(&rec.id);
            let revoked = Revoked {
                id: rec.id.clone(),
                name: rec.name.clone(),
            };
            let saved = self.save(&state);
            (revoked, saved)
        };
        // The revoke is in effect either way: live sockets close now.
        self.bump();
        match revoked {
            (revoked, Ok(())) => Ok(revoked),
            (_, Err(e)) => {
                tracing::error!(
                    "could not save the device registry; a revoke is not durable: {e:#}"
                );
                Err(RevokeError::NotSaved)
            }
        }
    }

    /// Rename an active phone, iPad, watch or TV, by id or active name. The new
    /// name is cleaned as a pairing's is; only the name changes.
    pub fn rename(&self, selector: &str, new_name: &str) -> Result<Renamed, RenameError> {
        let mut state = self.state.lock().unwrap();
        let idx = Self::index_of(&state, selector).map_err(|e| match e {
            RevokeError::Ambiguous => RenameError::Ambiguous,
            _ => RenameError::Unknown,
        })?;
        let rec = &state.devices[idx];
        if !rec.active() {
            return Err(RenameError::Unknown);
        }
        if rec.kind.is_satellite() {
            return Err(RenameError::Satellite);
        }
        let name = clean_device_name(new_name);
        if name.is_empty() {
            return Err(RenameError::Empty);
        }
        if state
            .devices
            .iter()
            .enumerate()
            .any(|(i, d)| i != idx && d.active() && d.name.eq_ignore_ascii_case(&name))
        {
            return Err(RenameError::Taken);
        }
        let rec = &mut state.devices[idx];
        let done = Renamed {
            id: rec.id.clone(),
            old_name: std::mem::replace(&mut rec.name, name.clone()),
            name,
        };
        if let Err(e) = self.save(&state) {
            tracing::error!("could not save the device registry; a rename is not durable: {e:#}");
            return Err(RenameError::NotSaved);
        }
        Ok(done)
    }

    /// Set a satellite's device-admin level, by id or active name.
    pub fn set_admin(&self, selector: &str, level: SatelliteAdmin) -> Result<Revoked, RevokeError> {
        let done = {
            let mut state = self.state.lock().unwrap();
            let matches: Vec<usize> = state
                .devices
                .iter()
                .enumerate()
                .filter(|(_, d)| {
                    d.active()
                        && d.kind.is_satellite()
                        && (d.id == selector || d.name.eq_ignore_ascii_case(selector))
                })
                .map(|(i, _)| i)
                .collect();
            let idx = match matches.as_slice() {
                [] => return Err(RevokeError::Unknown),
                [i] => *i,
                _ => return Err(RevokeError::Ambiguous),
            };
            let rec = &mut state.devices[idx];
            rec.admin = Some(level);
            let done = Revoked {
                id: rec.id.clone(),
                name: rec.name.clone(),
            };
            let saved = self.save(&state);
            (done, saved)
        };
        self.bump();
        match done {
            (done, Ok(())) => Ok(done),
            (_, Err(e)) => {
                tracing::error!(
                    "could not save the device registry; a change is not durable: {e:#}"
                );
                Err(RevokeError::NotSaved)
            }
        }
    }

    /// Record that a device was just seen. The time is kept in memory at once
    /// and written to disk at most once per `touch_save_every`.
    pub fn touch(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        let Some(rec) = state.devices.iter_mut().find(|d| d.id == id) else {
            return;
        };
        rec.last_seen_at = Some(Utc::now());
        let mut saved = self.touch_saved.lock().unwrap();
        let now = std::time::Instant::now();
        if saved.is_some_and(|t| now.duration_since(t) < self.touch_save_every) {
            return;
        }
        *saved = Some(now);
        if let Err(e) = self.save(&state) {
            tracing::warn!("could not save the device registry: {e:#}");
        }
    }

    /// The id of the active phone or iPad whose stored hash proves knowledge of
    /// `challenge` and `code` (D6). Compares against every active record with
    /// no early exit.
    pub fn match_proof(&self, challenge: &str, code: &str, proof: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        let mut matched = None;
        for rec in state.devices.iter().filter(|d| {
            // An Apple TV never proves a re-pair: a phone's pairing may not
            // replace (and so revoke) a TV.
            d.active()
                && d.kind.is_device()
                && !matches!(
                    d.kind.rules().transport,
                    KindTransport::None | KindTransport::TvHttp
                )
        }) {
            let Ok(key) = URL_SAFE_NO_PAD.decode(&rec.token_hash) else {
                continue;
            };
            let expected = pairing_proof(&key, challenge, code);
            if ct_eq(expected.as_bytes(), proof.as_bytes()) {
                matched = Some(rec.id.clone());
            }
        }
        matched
    }

    /// Phones and iPads, then satellites (`hosts`), each in pairing order.
    pub fn summaries(
        &self,
        connected: impl Fn(&str) -> bool,
    ) -> (Vec<DeviceSummary>, Vec<DeviceSummary>) {
        let state = self.state.lock().unwrap();
        let raises = self.act_raises.lock().unwrap();
        let now = Instant::now();
        let (hosts, devices): (Vec<_>, Vec<_>) = state
            .devices
            .iter()
            .map(|d| {
                let pending = d.active()
                    && raises
                        .get(&d.id)
                        .is_some_and(|r| r.confirmed_key.is_none() && r.open_at(now));
                d.summary(connected(&d.id) && d.active(), pending)
            })
            .partition(|d| d.kind.is_satellite());
        (devices, hosts)
    }

    // ── Act grant ─────────────────────────────────────────────────────────────

    /// Step 1: raise Act on an active phone or iPad that is on View. Changes
    /// nothing about what the device may do; it opens a raise the device must
    /// confirm before `expires_at`. A repeat raise replaces the open one.
    pub fn raise_act(
        &self,
        selector: &str,
        now: Instant,
    ) -> Result<(String, ActRaise), ActGrantError> {
        let state = self.state.lock().unwrap();
        let idx = Self::index_of(&state, selector).map_err(|e| match e {
            RevokeError::Ambiguous => ActGrantError::Ambiguous,
            _ => ActGrantError::Unknown,
        })?;
        let rec = &state.devices[idx];
        if !rec.active() || !rec.kind.can_hold_act() {
            return Err(ActGrantError::NotADevice);
        }
        if rec.act.is_some() {
            return Err(ActGrantError::AlreadyAct);
        }
        let ttl = self.act_raise_ttl();
        let raise = ActRaise {
            grant_id: random_token()[..22].to_string(),
            challenge: random_token(),
            expires_at: Utc::now()
                + chrono::Duration::from_std(ttl).unwrap_or(chrono::Duration::MAX),
            deadline: now + ttl,
            confirmed_key: None,
            bad_proofs: 0,
        };
        self.act_raises
            .lock()
            .unwrap()
            .insert(rec.id.clone(), raise.clone());
        let id = rec.id.clone();
        drop(state);
        self.bump();
        Ok((id, raise))
    }

    /// Step 2: the device proves it holds `public_key` by signing the grant.
    /// The first good proof stores the key (Act); the same key again is
    /// idempotent; a different key voids the raise and clears Act.
    pub fn confirm_act(
        &self,
        device_id: &str,
        grant_id: &str,
        public_key: &str,
        signature: &str,
        now: Instant,
    ) -> Result<ConfirmOutcome, ActGrantError> {
        let mut state = self.state.lock().unwrap();
        let mut raises = self.act_raises.lock().unwrap();
        let idx = state
            .devices
            .iter()
            .position(|d| d.id == device_id && d.active() && d.kind.can_hold_act())
            .ok_or(ActGrantError::NotADevice)?;
        let raise = match raises.get_mut(device_id) {
            Some(r) if r.grant_id == grant_id && r.open_at(now) => r,
            _ => return Err(ActGrantError::Lapsed),
        };
        // Proof of possession: the signature covers this grant and this key.
        let key = PublicKey::parse(public_key);
        let proved = key.as_ref().is_some_and(|key| {
            let kid = proof::key_id(key);
            proof::grant_bytes(device_id, &raise.grant_id, &raise.challenge, &kid)
                .is_ok_and(|msg| proof::verify(key, &msg, signature))
        });
        let Some(key) = key.filter(|_| proved) else {
            raise.bad_proofs += 1;
            if raise.bad_proofs >= MAX_BAD_PROOFS {
                raises.remove(device_id);
                drop(raises);
                drop(state);
                self.bump();
                return Err(ActGrantError::BadProofsVoided);
            }
            return Err(ActGrantError::BadProof);
        };
        let key_id = proof::key_id(&key);
        match raise.confirmed_key.clone() {
            Some(first) if first == key_id => return Ok(ConfirmOutcome::AlreadyConfirmed),
            Some(_) => {
                // Two devices answered one raise: void it and drop to View.
                raises.remove(device_id);
                state.devices[idx].act = None;
                let saved = self.save(&state);
                drop(raises);
                drop(state);
                self.bump();
                if let Err(e) = saved {
                    tracing::error!("could not save the device registry: {e:#}");
                }
                return Err(ActGrantError::Contested);
            }
            None => {}
        }
        let previous = state.devices[idx].act.replace(ActGrantRecord {
            public_key: key.to_b64(),
            key_id: key_id.clone(),
            granted_at: Utc::now(),
        });
        if let Err(e) = self.save(&state) {
            tracing::error!("could not save the device registry; Act is not granted: {e:#}");
            state.devices[idx].act = previous;
            return Err(ActGrantError::NotSaved);
        }
        raise.confirmed_key = Some(key_id.clone());
        drop(raises);
        drop(state);
        self.bump();
        Ok(ConfirmOutcome::Confirmed { key_id })
    }

    /// Withdraw Act (and any open raise). Allowed on a revoked record too.
    pub fn withdraw_act(&self, selector: &str) -> Result<String, ActGrantError> {
        let mut state = self.state.lock().unwrap();
        let idx = Self::index_of(&state, selector).map_err(|e| match e {
            RevokeError::Ambiguous => ActGrantError::Ambiguous,
            _ => ActGrantError::Unknown,
        })?;
        if !state.devices[idx].kind.can_hold_act() {
            return Err(ActGrantError::NotADevice);
        }
        let id = state.devices[idx].id.clone();
        state.devices[idx].act = None;
        self.act_raises.lock().unwrap().remove(&id);
        let saved = self.save(&state);
        drop(state);
        self.bump();
        saved.map_err(|e| {
            tracing::error!("could not save the device registry; a withdraw is not durable: {e:#}");
            ActGrantError::NotSaved
        })?;
        Ok(id)
    }

    /// Where the registry file lives.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// The key an active device holds Act with.
    pub fn act_key(&self, device_id: &str) -> Option<PublicKey> {
        let state = self.state.lock().unwrap();
        state
            .devices
            .iter()
            .find(|d| d.id == device_id && d.active())
            .and_then(|d| d.act.as_ref())
            .and_then(|a| PublicKey::parse(&a.public_key))
    }

    /// The offer a device that connects now should still be given: the open,
    /// unexpired raise (the same grant id and challenge), if any, **even after
    /// a confirm**. A token holder who confirmed first must not keep the real
    /// phone from seeing the offer: the phone's confirm with its own key then
    /// voids the grant (`Contested`), and a repeat confirm with the confirmed
    /// key stays `AlreadyConfirmed`.
    pub fn open_offer(&self, device_id: &str, now: Instant) -> Option<ActRaise> {
        let state = self.state.lock().unwrap();
        let raises = self.act_raises.lock().unwrap();
        let rec = state
            .devices
            .iter()
            .find(|d| d.id == device_id && d.active() && d.kind.can_hold_act())?;
        raises.get(&rec.id).filter(|r| r.open_at(now)).cloned()
    }

    /// The tier of a device now, and its key id on Act.
    pub fn act_tier(&self, device_id: &str, now: Instant) -> (ActTier, Option<String>) {
        let state = self.state.lock().unwrap();
        let raises = self.act_raises.lock().unwrap();
        let Some(rec) = state
            .devices
            .iter()
            .find(|d| d.id == device_id && d.active())
        else {
            return (ActTier::Watch, None);
        };
        if let Some(act) = rec.act.as_ref().filter(|_| rec.holds_act()) {
            return (ActTier::Act, Some(act.key_id.clone()));
        }
        let open = raises
            .get(device_id)
            .is_some_and(|r| r.confirmed_key.is_none() && r.open_at(now));
        (
            if open {
                ActTier::Pending
            } else {
                ActTier::Watch
            },
            None,
        )
    }

    /// Active phones and iPads holding Act, for the roster sent to personal satellites.
    pub fn act_roster(&self) -> Vec<ActRosterEntry> {
        let state = self.state.lock().unwrap();
        state
            .devices
            .iter()
            .filter(|d| d.active() && d.kind.can_hold_act())
            .filter_map(|d| {
                let a = d.act.as_ref()?;
                Some(ActRosterEntry {
                    device_id: d.id.clone(),
                    name: d.name.clone(),
                    kind: d.kind,
                    public_key: a.public_key.clone(),
                    key_id: a.key_id.clone(),
                })
            })
            .collect()
    }

    /// Drop raises that are past their time. Returns the devices whose
    /// *unconfirmed* raise lapsed (they are told).
    pub fn sweep_raises(&self, now: Instant) -> Vec<String> {
        let lapsed: Vec<String> = {
            let mut raises = self.act_raises.lock().unwrap();
            let due: Vec<(String, bool)> = raises
                .iter()
                .filter(|(_, r)| !r.open_at(now))
                .map(|(id, r)| (id.clone(), r.confirmed_key.is_none()))
                .collect();
            for (id, _) in &due {
                raises.remove(id);
            }
            due.into_iter()
                .filter(|(_, un)| *un)
                .map(|(id, _)| id)
                .collect()
        };
        if !lapsed.is_empty() {
            self.bump();
        }
        lapsed
    }

    fn bump(&self) {
        self.epoch.send_modify(|e| *e += 1);
    }

    fn save(&self, state: &RegistryFile) -> Result<()> {
        write_atomic(&self.path, &serde_json::to_vec_pretty(state)?)
    }
}

pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // A leftover `.tmp` from a crashed write is simply replaced.
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .with_context(|| format!("create {}", tmp.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path).with_context(|| format!("rename onto {}", path.display()))?;
    Ok(())
}

/// Invisible format characters that can hide or reorder text in a terminal:
/// soft hyphen, Arabic letter mark, Mongolian vowel separator, zero-width and
/// directional marks and overrides, word joiner and invisible operators, the
/// BOM, interlinear annotation, and the tag characters.
fn is_invisible_format(c: char) -> bool {
    matches!(c,
        '\u{00ad}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}'
        | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
        | '\u{fff9}'..='\u{fffb}' | '\u{e0000}'..='\u{e007f}')
}

/// A device-supplied name made safe to print in a terminal: control characters
/// (ESC, bidi overrides) dropped, at most 64 characters, trimmed. May be empty.
pub fn clean_device_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control() && !is_invisible_format(*c))
        .take(64)
        .collect();
    cleaned.trim().to_string()
}

/// `name`, or `name 2`, `name 3`, … the first free among active devices.
fn unique_name(devices: &[DeviceRecord], name: &str) -> String {
    let cleaned = clean_device_name(name);
    let name = if cleaned.is_empty() {
        "Device"
    } else {
        &cleaned
    };
    let taken = |candidate: &str| {
        devices
            .iter()
            .any(|d| d.active() && d.name.eq_ignore_ascii_case(candidate))
    };
    if !taken(name) {
        return name.to_string();
    }
    (2..)
        .map(|n| format!("{name} {n}"))
        .find(|c| !taken(c))
        .expect("an unbounded range has a free name")
}

// ── token and proof primitives ────────────────────────────────────────────────

/// 32 random bytes from the OS CSPRNG, base64url. A `uuid` is not a token source.
pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// base64url of SHA-256(token): what the registry stores.
pub fn hash_token(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

/// Constant-time equality.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// HMAC-SHA256 (RFC 2104).
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(k.map(|b| b ^ 0x36));
    inner.update(msg);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(inner);
    outer.finalize().into()
}

/// The D6 proof a device sends: base64url of
/// HMAC-SHA256(key = SHA-256(token), msg = challenge ‖ code). `key` is the raw
/// 32-byte SHA-256 of the token.
pub fn pairing_proof(key: &[u8], challenge: &str, code: &str) -> String {
    let mut msg = Vec::with_capacity(challenge.len() + code.len());
    msg.extend_from_slice(challenge.as_bytes());
    msg.extend_from_slice(code.as_bytes());
    URL_SAFE_NO_PAD.encode(hmac_sha256(key, &msg))
}

/// The proof for a device holding `token`; what a phone computes.
pub fn proof_for_token(token: &str, challenge: &str, code: &str) -> String {
    pairing_proof(&Sha256::digest(token.as_bytes()), challenge, code)
}

#[cfg(test)]
mod tests {
    #[test]
    fn rank_orders_most_power_last_and_min_with_never_widens() {
        use SatelliteAdmin::*;
        assert!(Off.rank() < ReadOnly.rank());
        assert!(ReadOnly.rank() < RevokeOnly.rank());
        assert!(RevokeOnly.rank() < Full.rank());
        assert_eq!(Full.min_with(ReadOnly), ReadOnly);
        assert_eq!(ReadOnly.min_with(Full), ReadOnly);
        assert_eq!(RevokeOnly.min_with(Off), Off);
        assert_eq!(Full.min_with(Full), Full);
    }

    #[test]
    fn a_satellite_enrolled_without_egress_reads_as_work_and_personal_sticks() {
        let dir = tempfile::tempdir().unwrap();
        let reg = DeviceRegistry::load(dir.path().join("devices.json")).unwrap();
        let a = reg
            .redeem("kobe", DeviceKind::Satellite, None, None)
            .unwrap();
        let b = reg
            .redeem_with_egress(
                "sendai",
                DeviceKind::Satellite,
                Some(SatelliteAdmin::Full),
                Some(Egress::Personal),
                None,
            )
            .unwrap();
        let ka = reg.satellite_info(&a.device_id).unwrap();
        assert_eq!(ka.egress, Egress::Work);
        assert_eq!(ka.admin, SatelliteAdmin::RevokeOnly);
        let kb = reg.satellite_info(&b.device_id).unwrap();
        assert_eq!(
            (kb.egress, kb.admin),
            (Egress::Personal, SatelliteAdmin::Full)
        );
        assert_eq!(reg.full_hosts(), vec!["sendai".to_string()]);
        let phone = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        assert!(reg.satellite_info(&phone.device_id).is_none());
        assert_eq!(reg.kind_of(&phone.device_id), Some(DeviceKind::Iphone));
    }

    use super::*;

    fn registry() -> (tempfile::TempDir, DeviceRegistry) {
        let dir = tempfile::tempdir().unwrap();
        let reg = DeviceRegistry::load(dir.path().join("devices.json")).unwrap();
        (dir, reg)
    }

    #[test]
    fn hmac_matches_the_rfc_4231_vector() {
        let key = [0x0bu8; 20];
        let mac = hmac_sha256(&key, b"Hi There");
        let hex: String = mac.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
    }

    #[test]
    fn has_active_device_ignores_revoked_records() {
        let (_d, reg) = registry();
        assert!(!reg.has_active_device());
        let r = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        assert!(reg.has_active_device());
        reg.revoke(&r.device_id, RevokedBy::Operator).unwrap();
        assert!(!reg.has_active_device());
    }

    #[test]
    fn redeem_then_validate_round_trips_and_revoke_fails_validation() {
        let (_d, reg) = registry();
        let r = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        assert_eq!(
            reg.validate(&r.token),
            TokenCheck::Active {
                id: r.device_id.clone()
            }
        );
        assert_eq!(reg.validate("nope"), TokenCheck::Unknown);
        reg.revoke(&r.device_id, RevokedBy::Operator).unwrap();
        assert_eq!(reg.validate(&r.token), TokenCheck::Revoked);
        assert_eq!(
            reg.standing(&r.device_id),
            Some(DeviceStanding::Revoked(RevokedBy::Operator))
        );
    }

    #[test]
    fn the_file_holds_a_hash_and_never_the_token() {
        let (d, reg) = registry();
        let r = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        let text = std::fs::read_to_string(d.path().join("devices.json")).unwrap();
        assert!(!text.contains(&r.token));
        assert!(text.contains(&hash_token(&r.token)));
    }

    #[test]
    fn names_are_unique_among_active_devices_only() {
        let (_d, reg) = registry();
        let a = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        let b = reg
            .redeem("iphone", DeviceKind::Iphone, None, None)
            .unwrap();
        let c = reg
            .redeem("IPHONE", DeviceKind::Iphone, None, None)
            .unwrap();
        assert_eq!((b.name.as_str(), c.name.as_str()), ("iphone 2", "IPHONE 3"));
        reg.revoke(&a.device_id, RevokedBy::Operator).unwrap();
        let d = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        assert_eq!(d.name, "iPhone");
    }

    #[test]
    fn revoked_records_are_kept_and_server_id_is_stable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let first = DeviceRegistry::load(&path).unwrap();
        let id = first.server_id();
        let r = first.redeem("iPad", DeviceKind::Ipad, None, None).unwrap();
        first.revoke("iPad", RevokedBy::Operator).unwrap();
        let again = DeviceRegistry::load(&path).unwrap();
        assert_eq!(again.server_id(), id);
        let (devices, hosts) = again.summaries(|_| false);
        assert!(hosts.is_empty());
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id, r.device_id);
        assert!(devices[0].revoked_at.is_some());
    }

    #[test]
    fn a_leftover_tmp_file_does_not_break_saving() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        std::fs::write(dir.path().join("devices.json.tmp"), b"garbage").unwrap();
        let reg = DeviceRegistry::load(&path).unwrap();
        reg.redeem("iPad", DeviceKind::Ipad, None, None).unwrap();
        assert!(DeviceRegistry::load(&path).is_ok());
    }

    #[test]
    fn the_file_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let (d, reg) = registry();
        reg.redeem("iPad", DeviceKind::Ipad, None, None).unwrap();
        let mode = std::fs::metadata(d.path().join("devices.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn revoking_by_an_ambiguous_or_unknown_name_fails() {
        let (_d, reg) = registry();
        reg.redeem("iPad", DeviceKind::Ipad, None, None).unwrap();
        assert_eq!(
            reg.revoke("ghost", RevokedBy::Operator),
            Err(RevokeError::Unknown)
        );
    }

    #[test]
    fn replacing_revokes_the_old_record_and_keeps_the_name() {
        let (_d, reg) = registry();
        let old = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        let epoch = reg.subscribe_epoch();
        let new = reg
            .redeem("iPhone", DeviceKind::Iphone, None, Some(&old.device_id))
            .unwrap();
        assert!(new.replaced);
        assert_eq!(new.name, "iPhone");
        assert_eq!(
            reg.standing(&old.device_id),
            Some(DeviceStanding::Revoked(RevokedBy::Replaced))
        );
        assert!(epoch.has_changed().unwrap());
    }

    #[test]
    fn proofs_match_only_the_right_token_challenge_and_code() {
        let (_d, reg) = registry();
        let r = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        let proof = proof_for_token(&r.token, "chal", "123456");
        assert_eq!(
            reg.match_proof("chal", "123456", &proof),
            Some(r.device_id.clone())
        );
        assert_eq!(reg.match_proof("other", "123456", &proof), None);
        assert_eq!(reg.match_proof("chal", "654321", &proof), None);
        let wrong = proof_for_token("not-the-token", "chal", "123456");
        assert_eq!(reg.match_proof("chal", "123456", &wrong), None);
        reg.revoke(&r.device_id, RevokedBy::Operator).unwrap();
        assert_eq!(reg.match_proof("chal", "123456", &proof), None);
    }

    #[test]
    fn a_satellite_defaults_to_revoke_only_and_never_matches_a_proof() {
        let (_d, reg) = registry();
        let s = reg
            .redeem("Tokyo", DeviceKind::Satellite, None, None)
            .unwrap();
        let (_, hosts) = reg.summaries(|_| false);
        assert_eq!(hosts[0].admin, Some(SatelliteAdmin::RevokeOnly));
        let proof = proof_for_token(&s.token, "c", "1");
        assert_eq!(reg.match_proof("c", "1", &proof), None);
        reg.set_admin("Tokyo", SatelliteAdmin::Full).unwrap();
        let (_, hosts) = reg.summaries(|_| false);
        assert_eq!(hosts[0].admin, Some(SatelliteAdmin::Full));
    }

    #[test]
    fn admin_levels_parse_both_spellings() {
        assert_eq!(
            SatelliteAdmin::parse("revoke-only"),
            Some(SatelliteAdmin::RevokeOnly)
        );
        assert_eq!(
            SatelliteAdmin::parse("read_only"),
            Some(SatelliteAdmin::ReadOnly)
        );
        assert_eq!(SatelliteAdmin::parse("bogus"), None);
    }

    #[test]
    fn the_proof_encoding_is_pinned_by_a_fixed_vector() {
        // Copy this vector into the Kit side (W11); see docs/plans/backplane/W9-ws-transport.md.
        let token = "dG9rZW4tZm9yLXRoZS1maXhlZC12ZWN0b3ItMDAwMDAwMDA";
        let challenge = "Y2hhbGxlbmdlLWZvci10aGUtZml4ZWQtdmVjdG9yLTAwMDA";
        // The key is the raw SHA-256 of the token's base64url text.
        let key = Sha256::digest(token.as_bytes());
        assert_eq!(
            key.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "6ea97a4459aa83bb2f9776d280a02605de0d9614bb35991db08c6173e40fc47c"
        );
        // The message is the challenge's base64url text, then the code as digits.
        // base64url, no padding.
        assert_eq!(
            proof_for_token(token, challenge, "123456"),
            "ONMjmbNsnby-4Laxp33owC99gferbRJQsDdW6Ofz4cA"
        );
        assert_eq!(
            pairing_proof(&key, challenge, "123456"),
            "ONMjmbNsnby-4Laxp33owC99gferbRJQsDdW6Ofz4cA"
        );
    }

    #[test]
    fn the_proof_uses_the_code_as_digits_whatever_its_spacing() {
        let (_d, reg) = registry();
        let r = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        let proof = proof_for_token(&r.token, "chal", "123456");
        assert_eq!(
            reg.match_proof("chal", "123456", &proof).as_deref(),
            Some(r.device_id.as_str())
        );
    }

    #[test]
    fn last_seen_is_written_to_disk_at_most_once_per_interval() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let reg = DeviceRegistry::load(&path)
            .unwrap()
            .with_touch_save_every(std::time::Duration::from_secs(3600));
        let r = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        reg.touch(&r.device_id);
        let after_first = std::fs::read(&path).unwrap();
        reg.touch(&r.device_id);
        reg.touch(&r.device_id);
        assert_eq!(
            std::fs::read(&path).unwrap(),
            after_first,
            "a later touch rewrote the file"
        );
        // The listing still sees the newest time.
        let (devices, _) = reg.summaries(|_| false);
        assert!(devices[0].last_seen_at.is_some());

        // With no interval every touch is written.
        let eager = DeviceRegistry::load(dir.path().join("eager.json"))
            .unwrap()
            .with_touch_save_every(std::time::Duration::ZERO);
        let e = eager.redeem("iPad", DeviceKind::Ipad, None, None).unwrap();
        eager.touch(&e.device_id);
        let first = std::fs::read(dir.path().join("eager.json")).unwrap();
        eager.touch(&e.device_id);
        assert_ne!(std::fs::read(dir.path().join("eager.json")).unwrap(), first);
    }

    #[test]
    fn invisible_format_characters_are_dropped_from_names() {
        let (_d, reg) = registry();
        let evil =
            "A\u{200b}B\u{200f}C\u{061c}D\u{feff}E\u{202e}F\u{2060}G\u{e0041}H\u{00ad}I\u{1b}J";
        let r = reg.redeem(evil, DeviceKind::Iphone, None, None).unwrap();
        assert_eq!(r.name, "ABCDEFGHIJ");
    }

    #[test]
    fn a_token_never_prints_in_debug_output() {
        let (_d, reg) = registry();
        let r = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        assert!(!format!("{r:?}").contains(&r.token));
        let msg = crate::ipc::protocol::ServerMsg::Paired {
            device_id: r.device_id.clone(),
            token: Secret(r.token.clone()),
            name: r.name.clone(),
            server_id: "s".into(),
            replaced: false,
        };
        assert!(!format!("{msg:?}").contains(&r.token));
        // The wire form still carries it.
        assert!(serde_json::to_string(&msg).unwrap().contains(&r.token));
    }

    #[test]
    fn a_revoke_that_cannot_be_saved_is_reported_but_stays_in_effect() {
        let (dir, reg) = registry();
        let r = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        std::fs::create_dir(dir.path().join("devices.json.tmp")).unwrap();
        assert_eq!(
            reg.revoke(&r.device_id, RevokedBy::Operator),
            Err(RevokeError::NotSaved)
        );
        assert_eq!(reg.validate(&r.token), TokenCheck::Revoked);
    }

    // ── admission looks at standing and kind in one read ──────────────────

    #[test]
    fn admit_tells_an_active_phone_from_an_active_satellite_and_admits_nothing_else() {
        let (_d, reg) = registry();
        let phone = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        let revoked_phone = reg.redeem("Old", DeviceKind::Ipad, None, None).unwrap();
        let sat = reg
            .redeem_with_egress(
                "sendai",
                DeviceKind::Satellite,
                Some(SatelliteAdmin::Full),
                Some(Egress::Personal),
                None,
            )
            .unwrap();
        let revoked_sat = reg
            .redeem_with_egress(
                "kobe",
                DeviceKind::Satellite,
                Some(SatelliteAdmin::Full),
                Some(Egress::Work),
                None,
            )
            .unwrap();
        reg.revoke(&revoked_phone.device_id, RevokedBy::Operator)
            .unwrap();
        reg.revoke(&revoked_sat.device_id, RevokedBy::Operator)
            .unwrap();

        assert!(reg.admit("dev_no_such_device").is_none(), "unknown id");
        assert!(
            matches!(reg.admit(&phone.device_id), Some(None)),
            "an active phone is admitted as a phone"
        );
        match reg.admit(&sat.device_id) {
            Some(Some(info)) => {
                assert_eq!(info.name, "sendai");
                assert_eq!(info.admin, SatelliteAdmin::Full);
                assert_eq!(info.egress, Egress::Personal);
            }
            other => panic!("an active satellite is admitted as one: {other:?}"),
        }
        assert!(
            reg.admit(&revoked_sat.device_id).is_none(),
            "a revoked satellite is not admitted, and not as a phone"
        );
        assert!(
            reg.admit(&revoked_phone.device_id).is_none(),
            "a revoked phone"
        );
    }

    #[test]
    fn admit_follows_a_satellites_level_and_a_revoke_as_they_happen() {
        let (_d, reg) = registry();
        let sat = reg
            .redeem_with_egress(
                "sendai",
                DeviceKind::Satellite,
                Some(SatelliteAdmin::Full),
                Some(Egress::Personal),
                None,
            )
            .unwrap();
        reg.set_admin("sendai", SatelliteAdmin::ReadOnly).unwrap();
        match reg.admit(&sat.device_id) {
            Some(Some(info)) => assert_eq!(info.admin, SatelliteAdmin::ReadOnly),
            other => panic!("{other:?}"),
        }
        reg.revoke(&sat.device_id, RevokedBy::Operator).unwrap();
        assert!(reg.admit(&sat.device_id).is_none());
    }

    // ── Act grant ─────────────────────────────────────────────────────────────

    use crate::ipc::act::proof::testing::TestKey;

    fn phone(reg: &DeviceRegistry) -> String {
        reg.redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap()
            .device_id
    }

    /// The device's confirm for `raise` signed by `key`.
    fn signed(id: &str, raise: &ActRaise, key: &TestKey) -> (String, String) {
        let public = key.public();
        let msg = proof::grant_bytes(
            id,
            &raise.grant_id,
            &raise.challenge,
            &proof::key_id(&public),
        )
        .unwrap();
        (public.to_b64(), key.sign(&msg))
    }

    #[test]
    fn a_raise_alone_leaves_the_device_on_watch_in_the_record_and_lapses() {
        let (dir, reg) = registry();
        let id = phone(&reg);
        let t0 = Instant::now();
        let (_, raise) = reg.raise_act(&id, t0).unwrap();
        let shown = raise.expires_at - Utc::now();
        assert!(
            shown > chrono::Duration::minutes(9) && shown <= chrono::Duration::minutes(10),
            "{shown}"
        );
        assert_eq!(reg.act_tier(&id, t0).0, ActTier::Pending);
        assert!(reg.act_roster().is_empty());
        assert!(reg.act_key(&id).is_none());
        // In memory only: nothing about it is on disk.
        let on_disk = std::fs::read_to_string(dir.path().join("devices.json")).unwrap();
        assert!(!on_disk.contains(&raise.grant_id) && !on_disk.contains("\"act\""));
        let later = t0 + std::time::Duration::from_secs(10 * 60);
        assert_eq!(reg.act_tier(&id, later).0, ActTier::Watch);
        assert_eq!(reg.sweep_raises(later), vec![id.clone()]);
        let key = TestKey::new();
        let (pk, sig) = signed(&id, &raise, &key);
        assert_eq!(
            reg.confirm_act(&id, &raise.grant_id, &pk, &sig, later),
            Err(ActGrantError::Lapsed)
        );
    }

    #[test]
    fn a_good_proof_stores_the_key_and_it_survives_a_reload() {
        let (dir, reg) = registry();
        let id = phone(&reg);
        let now = Instant::now();
        let (_, raise) = reg.raise_act("iPhone", now).unwrap();
        let key = TestKey::new();
        let (pk, sig) = signed(&id, &raise, &key);
        let kid = proof::key_id(&key.public());
        assert_eq!(
            reg.confirm_act(&id, &raise.grant_id, &pk, &sig, now),
            Ok(ConfirmOutcome::Confirmed {
                key_id: kid.clone()
            })
        );
        assert_eq!(reg.act_tier(&id, now), (ActTier::Act, Some(kid.clone())));
        assert_eq!(reg.act_roster().len(), 1);
        // The same key again is idempotent.
        assert_eq!(
            reg.confirm_act(&id, &raise.grant_id, &pk, &sig, now),
            Ok(ConfirmOutcome::AlreadyConfirmed)
        );
        // Already on Act: no second raise.
        assert_eq!(
            reg.raise_act(&id, now).map(|_| ()),
            Err(ActGrantError::AlreadyAct)
        );
        let again = DeviceRegistry::load(dir.path().join("devices.json")).unwrap();
        assert_eq!(again.act_tier(&id, now), (ActTier::Act, Some(kid)));
    }

    #[test]
    fn a_bad_proof_is_refused_and_three_void_the_raise() {
        let (_d, reg) = registry();
        let id = phone(&reg);
        let now = Instant::now();
        let (_, raise) = reg.raise_act(&id, now).unwrap();
        let (pk, _) = signed(&id, &raise, &TestKey::new());
        let wrong = TestKey::new().sign(b"nope");
        for _ in 0..2 {
            assert_eq!(
                reg.confirm_act(&id, &raise.grant_id, &pk, &wrong, now),
                Err(ActGrantError::BadProof)
            );
        }
        assert_eq!(reg.act_tier(&id, now).0, ActTier::Pending);
        assert_eq!(
            reg.confirm_act(&id, &raise.grant_id, &pk, &wrong, now),
            Err(ActGrantError::BadProofsVoided)
        );
        assert_eq!(reg.act_tier(&id, now).0, ActTier::Watch, "three voided it");
        // Even a good proof now finds no raise.
        let key = TestKey::new();
        let (pk, sig) = signed(&id, &raise, &key);
        assert_eq!(
            reg.confirm_act(&id, &raise.grant_id, &pk, &sig, now),
            Err(ActGrantError::Lapsed)
        );
    }

    #[test]
    fn a_proof_for_another_device_or_grant_is_not_a_proof() {
        let (_d, reg) = registry();
        let id = phone(&reg);
        let other = reg
            .redeem("iPad", DeviceKind::Ipad, None, None)
            .unwrap()
            .device_id;
        let now = Instant::now();
        let (_, raise) = reg.raise_act(&id, now).unwrap();
        let key = TestKey::new();
        let (pk, sig) = signed(&id, &raise, &key);
        assert_eq!(
            reg.confirm_act(&other, &raise.grant_id, &pk, &sig, now),
            Err(ActGrantError::Lapsed),
            "the other device has no raise"
        );
        assert_eq!(
            reg.confirm_act(&id, "stale-grant", &pk, &sig, now),
            Err(ActGrantError::Lapsed)
        );
        assert_eq!(reg.act_tier(&other, now).0, ActTier::Watch);
    }

    #[test]
    fn a_second_key_voids_the_raise_and_clears_act() {
        let (_d, reg) = registry();
        let id = phone(&reg);
        let now = Instant::now();
        let (_, raise) = reg.raise_act(&id, now).unwrap();
        let (a, b) = (TestKey::new(), TestKey::new());
        let (pk_a, sig_a) = signed(&id, &raise, &a);
        let (pk_b, sig_b) = signed(&id, &raise, &b);
        reg.confirm_act(&id, &raise.grant_id, &pk_a, &sig_a, now)
            .unwrap();
        assert_eq!(
            reg.confirm_act(&id, &raise.grant_id, &pk_b, &sig_b, now),
            Err(ActGrantError::Contested)
        );
        assert_eq!(reg.act_tier(&id, now).0, ActTier::Watch);
        assert!(reg.act_roster().is_empty());
        assert!(reg.act_key(&id).is_none());
    }

    #[test]
    fn revoke_and_withdraw_clear_act_and_the_epoch_moves() {
        let (_d, reg) = registry();
        let id = phone(&reg);
        let now = Instant::now();
        let grant = |reg: &DeviceRegistry| {
            let (_, raise) = reg.raise_act(&id, now).unwrap();
            let (pk, sig) = signed(&id, &raise, &TestKey::new());
            reg.confirm_act(&id, &raise.grant_id, &pk, &sig, now)
                .unwrap();
        };
        let epoch = reg.subscribe_epoch();
        grant(&reg);
        assert!(*epoch.borrow() > 0, "a grant bumps the epoch");
        let before = *epoch.borrow();
        reg.withdraw_act("iPhone").unwrap();
        assert!(*epoch.borrow() > before);
        assert_eq!(reg.act_tier(&id, now).0, ActTier::Watch);
        grant(&reg);
        reg.revoke(&id, RevokedBy::Operator).unwrap();
        assert!(reg.act_roster().is_empty());
        assert!(reg.act_key(&id).is_none());
        // Withdraw is still allowed on a revoked record, and a revoked device cannot be raised.
        reg.withdraw_act(&id).unwrap();
        assert_eq!(
            reg.raise_act(&id, now).map(|_| ()),
            Err(ActGrantError::NotADevice)
        );
    }

    #[test]
    fn a_satellite_cannot_be_raised_and_the_list_never_carries_a_key() {
        let (_d, reg) = registry();
        reg.redeem("kobe", DeviceKind::Satellite, None, None)
            .unwrap();
        assert_eq!(
            reg.raise_act("kobe", Instant::now()).map(|_| ()),
            Err(ActGrantError::NotADevice)
        );
        let id = phone(&reg);
        let now = Instant::now();
        let (_, raise) = reg.raise_act(&id, now).unwrap();
        let key = TestKey::new();
        let (pk, sig) = signed(&id, &raise, &key);
        reg.confirm_act(&id, &raise.grant_id, &pk, &sig, now)
            .unwrap();
        let (devices, hosts) = reg.summaries(|_| false);
        assert_eq!(devices[0].tier, Some(ActTier::Act));
        assert_eq!(
            devices[0].act_key_fingerprint,
            Some(proof::fingerprint(&key.public()))
        );
        assert!(hosts[0].tier.is_none() && hosts[0].act_key_fingerprint.is_none());
        let json = serde_json::to_string(&(devices, hosts)).unwrap();
        assert!(!json.contains(&pk) && !json.contains("token_hash"));
    }

    // ── the offer a device that connects later is still given ───────────────

    #[test]
    fn an_open_raise_is_offered_again_with_the_same_grant_until_its_deadline() {
        let (_d, reg) = registry();
        let id = phone(&reg);
        let t0 = Instant::now();
        let (_, raise) = reg.raise_act(&id, t0).unwrap();
        let ttl = reg.act_raise_ttl();

        let again = reg.open_offer(&id, t0).expect("the raise is open");
        assert_eq!(
            (&again.grant_id, &again.challenge, again.expires_at),
            (&raise.grant_id, &raise.challenge, raise.expires_at)
        );
        assert!(
            reg.open_offer(&id, t0 + ttl - std::time::Duration::from_millis(1))
                .is_some(),
            "still open a moment before the deadline"
        );
        assert!(
            reg.open_offer(&id, t0 + ttl).is_none(),
            "at the deadline it is over, whether or not the sweep has run"
        );
        assert!(reg.open_offer(&id, t0 + ttl * 2).is_none());
    }

    #[test]
    fn the_offer_is_still_made_after_a_confirm_until_the_deadline() {
        let (_d, reg) = registry();
        let id = phone(&reg);
        let now = Instant::now();
        let (_, raise) = reg.raise_act(&id, now).unwrap();
        let (pk, sig) = signed(&id, &raise, &TestKey::new());
        reg.confirm_act(&id, &raise.grant_id, &pk, &sig, now)
            .unwrap();
        let again = reg
            .open_offer(&id, now)
            .expect("offered again after the confirm");
        assert_eq!(
            (&again.grant_id, &again.challenge),
            (&raise.grant_id, &raise.challenge)
        );
        assert!(
            reg.open_offer(&id, now + reg.act_raise_ttl()).is_none(),
            "not past the deadline"
        );
    }

    #[test]
    fn a_raise_whose_wall_clock_time_is_up_is_over_though_the_monotonic_clock_lags() {
        // A Mac that slept: `Instant` stood still, the wall clock did not.
        let (_d, reg) = registry();
        let id = phone(&reg);
        let now = Instant::now();
        let (_, raise) = reg.raise_act(&id, now).unwrap();
        reg.act_raises
            .lock()
            .unwrap()
            .get_mut(&id)
            .unwrap()
            .expires_at = Utc::now() - chrono::Duration::seconds(1);

        assert!(reg.open_offer(&id, now).is_none(), "no offer");
        assert_eq!(reg.act_tier(&id, now).0, ActTier::Watch, "not pending");
        let (pk, sig) = signed(&id, &raise, &TestKey::new());
        assert_eq!(
            reg.confirm_act(&id, &raise.grant_id, &pk, &sig, now),
            Err(ActGrantError::Lapsed),
            "a confirm is too late"
        );
        assert_eq!(
            reg.sweep_raises(now),
            vec![id.clone()],
            "the sweep lapses it"
        );
    }

    #[test]
    fn no_offer_after_a_withdraw_or_three_bad_proofs_or_a_revoke() {
        let (_d, reg) = registry();
        let (a, b, c) = (
            phone(&reg),
            reg.redeem("iPad", DeviceKind::Ipad, None, None)
                .unwrap()
                .device_id,
            reg.redeem("Old", DeviceKind::Iphone, None, None)
                .unwrap()
                .device_id,
        );
        let now = Instant::now();
        let (_, raise_a) = reg.raise_act(&a, now).unwrap();
        let (_, raise_b) = reg.raise_act(&b, now).unwrap();
        reg.raise_act(&c, now).unwrap();

        reg.withdraw_act(&a).unwrap();
        assert!(reg.open_offer(&a, now).is_none(), "withdrawn");

        let (pk, _) = signed(&b, &raise_b, &TestKey::new());
        let wrong = TestKey::new().sign(b"nope");
        for _ in 0..3 {
            let _ = reg.confirm_act(&b, &raise_b.grant_id, &pk, &wrong, now);
        }
        assert!(reg.open_offer(&b, now).is_none(), "three bad proofs");

        reg.revoke(&c, RevokedBy::Operator).unwrap();
        assert!(reg.open_offer(&c, now).is_none(), "revoked");
        let _ = raise_a;
    }

    #[test]
    fn an_offer_is_only_ever_for_the_device_that_was_raised() {
        let (_d, reg) = registry();
        let raised = phone(&reg);
        let other = reg
            .redeem("iPad", DeviceKind::Ipad, None, None)
            .unwrap()
            .device_id;
        let sat = reg
            .redeem("kobe", DeviceKind::Satellite, None, None)
            .unwrap()
            .device_id;
        let now = Instant::now();
        reg.raise_act(&raised, now).unwrap();
        assert!(reg.open_offer(&raised, now).is_some());
        assert!(reg.open_offer(&other, now).is_none());
        assert!(reg.open_offer(&sat, now).is_none());
        assert!(reg.open_offer("dev_nobody", now).is_none());
    }

    #[test]
    fn a_tier_a_newer_daemon_sends_reads_as_unknown_never_as_act() {
        let tier: ActTier = serde_json::from_str("\"supervised\"").unwrap();
        assert_eq!(tier, ActTier::Unknown);
        assert_ne!(tier, ActTier::Act);
    }

    // ── the watch kind, and a kind this daemon does not know ──────────────────

    /// A registry file written by hand, so it can hold a record of a kind (or an
    /// Act grant on a kind) that no code path of this daemon makes. Each record
    /// is `(id, kind word, token, grants Act)`.
    fn registry_from(records: &[(&str, &str, &str, bool)]) -> (tempfile::TempDir, DeviceRegistry) {
        let dir = tempfile::tempdir().unwrap();
        let key = TestKey::new().public();
        let devices: Vec<serde_json::Value> = records
            .iter()
            .map(|(id, kind, token, act)| {
                let mut rec = serde_json::json!({
                    "id": id,
                    "name": format!("name of {id}"),
                    "kind": kind,
                    "token_hash": hash_token(token),
                    "paired_at": "2026-01-01T00:00:00Z",
                });
                if *act {
                    rec["act"] = serde_json::json!({
                        "public_key": key.to_b64(),
                        "key_id": proof::key_id(&key),
                        "granted_at": "2026-01-01T00:00:00Z",
                    });
                }
                rec
            })
            .collect();
        std::fs::write(
            dir.path().join("devices.json"),
            serde_json::to_vec(&serde_json::json!({"server_id": "s", "devices": devices})).unwrap(),
        )
        .unwrap();
        let reg = DeviceRegistry::load(dir.path().join("devices.json")).unwrap();
        (dir, reg)
    }

    #[test]
    fn the_watch_kind_is_the_word_watch_on_the_wire_and_a_newer_kind_reads_unknown() {
        assert_eq!(
            serde_json::to_string(&DeviceKind::Watch).unwrap(),
            "\"watch\""
        );
        assert_eq!(
            serde_json::from_str::<DeviceKind>("\"watch\"").unwrap(),
            DeviceKind::Watch
        );
        for word in ["iphone", "ipad", "satellite", "appletv"] {
            let kind: DeviceKind = serde_json::from_str(&format!("\"{word}\"")).unwrap();
            assert_ne!(kind, DeviceKind::Unknown, "{word}");
            assert_eq!(serde_json::to_string(&kind).unwrap(), format!("\"{word}\""));
        }
        assert_eq!(
            serde_json::from_str::<DeviceKind>("\"appletv\"").unwrap(),
            DeviceKind::AppleTv
        );
        // Only the exact wire word is an Apple TV: near misses stay unknown.
        for future in ["vision_pro", "toaster", "", "apple_tv", "AppleTV", "tvos"] {
            assert_eq!(
                serde_json::from_str::<DeviceKind>(&format!("\"{future}\"")).unwrap(),
                DeviceKind::Unknown,
                "{future:?}"
            );
        }
        assert_eq!(
            serde_json::to_string(&DeviceKind::Unknown).unwrap(),
            "\"unknown\""
        );
        // It also reads back: the registry file and a device summary survive it.
        assert_eq!(
            serde_json::from_str::<DeviceKind>("\"unknown\"").unwrap(),
            DeviceKind::Unknown
        );
    }

    /// The table, written down independently of `rules()`: every cell of every
    /// kind (`docs/device-kinds.md`). The `match` has no wildcard, so a new kind
    /// does not compile until its row is written here too.
    fn expected_rules(kind: DeviceKind) -> KindRules {
        let none = KindRules {
            listed: false,
            may_hold_act: false,
            transport: KindTransport::None,
            may_mint_watch_pairing: false,
            may_receive_approval_cards: false,
            read_only: false,
            wrist_limits: false,
            may_send_messages: false,
            may_answer_decisions: false,
            may_arm_standing_permission: false,
            may_start_sessions: false,
            may_stop_standing_permission: false,
            may_report_diagnostics: false,
            may_see_changes: false,
            label: "Device",
        };
        match kind {
            DeviceKind::Iphone => KindRules {
                listed: true,
                may_hold_act: true,
                transport: KindTransport::WebSocket,
                may_mint_watch_pairing: true,
                may_receive_approval_cards: true,
                read_only: false,
                wrist_limits: false,
                may_send_messages: true,
                may_answer_decisions: true,
                may_arm_standing_permission: true,
                may_start_sessions: true,
                may_stop_standing_permission: true,
                may_report_diagnostics: true,
                may_see_changes: true,
                label: "iPhone",
            },
            DeviceKind::Ipad => KindRules {
                listed: true,
                may_hold_act: true,
                transport: KindTransport::WebSocket,
                may_mint_watch_pairing: true,
                may_receive_approval_cards: true,
                read_only: false,
                wrist_limits: false,
                may_send_messages: true,
                may_answer_decisions: true,
                may_arm_standing_permission: true,
                may_start_sessions: true,
                may_stop_standing_permission: true,
                may_report_diagnostics: true,
                may_see_changes: true,
                label: "iPad",
            },
            DeviceKind::Watch => KindRules {
                listed: true,
                may_hold_act: true,
                transport: KindTransport::WatchHttp,
                may_mint_watch_pairing: false,
                may_receive_approval_cards: true,
                read_only: false,
                wrist_limits: true,
                may_send_messages: false,
                may_answer_decisions: false,
                may_arm_standing_permission: false,
                may_start_sessions: false,
                may_stop_standing_permission: false,
                may_report_diagnostics: false,
                may_see_changes: false,
                label: "Apple Watch",
            },
            DeviceKind::Satellite => KindRules {
                transport: KindTransport::Uplink,
                label: "Mac",
                ..none
            },
            DeviceKind::AppleTv => KindRules {
                listed: true,
                transport: KindTransport::TvHttp,
                read_only: true,
                label: "Apple TV",
                ..none
            },
            DeviceKind::Unknown => KindRules {
                read_only: true,
                ..none
            },
        }
    }

    #[test]
    fn every_kind_has_the_row_the_device_kinds_doc_gives_it() {
        for kind in [
            DeviceKind::Iphone,
            DeviceKind::Ipad,
            DeviceKind::Watch,
            DeviceKind::Satellite,
            DeviceKind::AppleTv,
            DeviceKind::Unknown,
        ] {
            assert_eq!(kind.rules(), expected_rules(kind), "{kind:?}");
        }
    }

    #[test]
    fn only_a_phone_an_ipad_or_a_satellite_is_admitted_to_the_websocket_listener() {
        let (_d, reg) = registry_from(&[
            ("dev_phone", "iphone", "t-phone", false),
            ("dev_ipad", "ipad", "t-ipad", false),
            ("dev_sat", "satellite", "t-sat", false),
            ("dev_watch", "watch", "t-watch", false),
            ("dev_tv", "appletv", "t-tv", false),
            ("dev_new", "vision_pro", "t-new", false),
        ]);
        assert!(matches!(reg.admit("dev_phone"), Some(None)));
        assert!(matches!(reg.admit("dev_ipad"), Some(None)));
        assert!(matches!(reg.admit("dev_sat"), Some(Some(_))));
        for id in ["dev_watch", "dev_tv", "dev_new"] {
            assert!(reg.admit(id).is_none(), "{id} is not admitted");
        }
    }

    #[test]
    fn an_apple_tv_record_loads_as_an_apple_tv_and_is_written_back_as_appletv() {
        let (dir, reg) = registry_from(&[
            ("dev_tv", "appletv", "t-tv", false),
            ("dev_phone", "iphone", "t-phone", false),
        ]);
        assert_eq!(reg.kind_of("dev_tv"), Some(DeviceKind::AppleTv));
        let reg = reg.with_touch_save_every(std::time::Duration::ZERO);
        reg.touch("dev_phone");
        let file: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.path().join("devices.json")).unwrap())
                .unwrap();
        let word = file["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == "dev_tv")
            .map(|d| d["kind"].as_str().unwrap().to_string());
        assert_eq!(word.as_deref(), Some("appletv"));
        let again = DeviceRegistry::load(dir.path().join("devices.json")).unwrap();
        assert_eq!(again.kind_of("dev_tv"), Some(DeviceKind::AppleTv));
    }

    #[test]
    fn an_apple_tv_is_listed_on_the_view_tier_revocable_and_nothing_else() {
        let (_d, reg) = registry_from(&[
            ("dev_tv", "appletv", "t-tv", false),
            ("dev_phone", "iphone", "t-phone", false),
        ]);
        let now = Instant::now();

        // Listed as a device (not a host), on the View tier.
        let (devices, hosts) = reg.summaries(|_| false);
        assert!(hosts.is_empty());
        let listed = devices.iter().find(|d| d.id == "dev_tv").expect("listed");
        assert_eq!(listed.kind, DeviceKind::AppleTv);
        assert_eq!(listed.tier, Some(ActTier::Watch));
        let wire = serde_json::to_value(listed).unwrap();
        assert_eq!(wire["kind"].as_str(), Some("appletv"));

        // Never admitted to a session, never raised, never on the roster,
        // never able to prove a re-pair, never given a new token.
        assert!(reg.admit("dev_tv").is_none());
        assert!(
            matches!(reg.admit("dev_phone"), Some(None)),
            "control: a phone is admitted"
        );
        assert_eq!(
            reg.raise_act("dev_tv", now).map(|_| ()),
            Err(ActGrantError::NotADevice)
        );
        assert_eq!(
            reg.raise_act("name of dev_tv", now).map(|_| ()),
            Err(ActGrantError::NotADevice),
            "by name too"
        );
        assert!(reg.open_offer("dev_tv", now).is_none());
        assert_eq!(
            reg.withdraw_act("dev_tv"),
            Err(ActGrantError::NotADevice),
            "it holds nothing to withdraw"
        );
        let proof_for =
            |token: &str| pairing_proof(&Sha256::digest(token.as_bytes()), "chal", "123456");
        assert_eq!(reg.match_proof("chal", "123456", &proof_for("t-tv")), None);
        assert_eq!(
            reg.match_proof("chal", "123456", &proof_for("t-phone")),
            Some("dev_phone".to_string()),
            "control: the phone's proof matches"
        );
        assert!(reg.rotate_token_at("dev_tv", Utc::now()).is_err());
        assert!(
            reg.rotate_token_at("dev_phone", Utc::now()).is_ok(),
            "control: a phone can rotate"
        );
        assert!(reg.satellite_info("dev_tv").is_none());

        // A pairing of another kind never replaces it.
        for kind in [DeviceKind::Iphone, DeviceKind::Ipad, DeviceKind::Watch] {
            let r = reg.redeem("Fresh", kind, None, Some("dev_tv")).unwrap();
            assert!(!r.replaced, "{kind:?} replaced an Apple TV record");
        }
        assert_eq!(reg.standing("dev_tv"), Some(DeviceStanding::Active));

        // Revoking is what it can do.
        reg.revoke("dev_tv", RevokedBy::Operator).unwrap();
        assert!(matches!(
            reg.standing("dev_tv"),
            Some(DeviceStanding::Revoked(_))
        ));
        assert_eq!(reg.validate("t-tv"), TokenCheck::Revoked);
    }

    #[test]
    fn an_apple_tv_record_that_somehow_holds_an_act_grant_is_not_on_the_roster() {
        let (_d, reg) = registry_from(&[
            ("dev_tv", "appletv", "t-tv", true),
            ("dev_phone", "iphone", "t-phone", true),
        ]);
        let roster: Vec<String> = reg.act_roster().into_iter().map(|e| e.device_id).collect();
        assert_eq!(roster, vec!["dev_phone".to_string()]);
    }

    #[test]
    fn an_apple_tv_is_on_the_view_tier_even_if_the_file_says_it_holds_act() {
        let (_d, reg) = registry_from(&[("dev_tv", "appletv", "t-tv", true)]);
        let (devices, _) = reg.summaries(|_| false);
        assert_eq!(
            devices[0].tier,
            Some(ActTier::Watch),
            "its tier is fixed at View"
        );
        assert_eq!(reg.act_tier("dev_tv", Instant::now()).0, ActTier::Watch);
    }

    #[test]
    fn the_kind_questions_are_answered_from_the_table() {
        use DeviceKind::*;
        // (kind, is_device, can_hold_act, is_phone_or_ipad, is_satellite)
        let table = [
            (Iphone, true, true, true, false),
            (Ipad, true, true, true, false),
            (Watch, true, true, false, false),
            (Satellite, false, false, false, true),
            (AppleTv, true, false, false, false),
            (Unknown, false, false, false, false),
        ];
        for (kind, device, act, phone, satellite) in table {
            assert_eq!(kind.is_device(), device, "is_device of {kind:?}");
            assert_eq!(kind.can_hold_act(), act, "can_hold_act of {kind:?}");
            assert_eq!(
                kind.is_phone_or_ipad(),
                phone,
                "is_phone_or_ipad of {kind:?}"
            );
            assert_eq!(kind.is_satellite(), satellite, "is_satellite of {kind:?}");
        }
    }

    #[test]
    fn a_watch_is_listed_with_the_view_tier_until_raised_and_its_grant_is_a_phone_s() {
        let (_d, reg) = registry();
        let watch = reg.redeem("Watch", DeviceKind::Watch, None, None).unwrap();
        let (devices, hosts) = reg.summaries(|_| false);
        assert!(hosts.is_empty());
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].kind, DeviceKind::Watch);
        // "watch" the tier is the read-only View tier's wire word, unrelated to the kind.
        assert_eq!(devices[0].tier, Some(ActTier::Watch));
        let wire = serde_json::to_value(&devices[0]).unwrap();
        assert_eq!(
            (wire["kind"].as_str(), wire["tier"].as_str()),
            (Some("watch"), Some("watch"))
        );
        // Never admitted to a WebSocket session: a watch speaks HTTP only.
        assert!(reg.admit(&watch.device_id).is_none());

        let now = Instant::now();
        let (id, raise) = reg
            .raise_act("Apple Watch", now)
            .expect("a watch can be raised");
        assert_eq!(id, watch.device_id);
        assert_eq!(reg.act_tier(&watch.device_id, now).0, ActTier::Pending);
        assert!(reg.open_offer(&watch.device_id, now).is_some());
        let key = TestKey::new();
        let public = key.public();
        let msg = proof::grant_bytes(
            &watch.device_id,
            &raise.grant_id,
            &raise.challenge,
            &proof::key_id(&public),
        )
        .unwrap();
        assert!(matches!(
            reg.confirm_act(
                &watch.device_id,
                &raise.grant_id,
                &public.to_b64(),
                &key.sign(&msg),
                now
            ),
            Ok(ConfirmOutcome::Confirmed { .. })
        ));
        assert_eq!(reg.act_tier(&watch.device_id, now).0, ActTier::Act);
        let roster = reg.act_roster();
        assert_eq!(roster.len(), 1);
        assert_eq!(roster[0].device_id, watch.device_id);
        assert_eq!(roster[0].kind, DeviceKind::Watch);
        // It is still a device: revocable, and its token is checked like any other.
        assert_eq!(
            reg.validate(&watch.token),
            TokenCheck::Active {
                id: watch.device_id.clone()
            }
        );
        reg.revoke(&watch.device_id, RevokedBy::Operator).unwrap();
        assert_eq!(reg.validate(&watch.token), TokenCheck::Revoked);
        assert!(reg.act_roster().is_empty());
    }

    #[test]
    fn a_watch_that_holds_an_act_grant_is_on_the_act_roster_as_a_watch() {
        let (_d, reg) = registry_from(&[
            ("dev_phone", "iphone", "t-phone", true),
            ("dev_watch", "watch", "t-watch", true),
        ]);
        let roster: Vec<(String, DeviceKind)> = reg
            .act_roster()
            .into_iter()
            .map(|e| (e.device_id, e.kind))
            .collect();
        assert_eq!(
            roster,
            vec![
                ("dev_phone".to_string(), DeviceKind::Iphone),
                ("dev_watch".to_string(), DeviceKind::Watch)
            ]
        );
    }

    #[test]
    fn a_kind_this_daemon_does_not_know_is_listed_and_revoked_and_never_anything_else() {
        let (_d, reg) = registry_from(&[
            ("dev_new", "vision_pro", "t-new", true),
            ("dev_phone", "iphone", "t-phone", true),
        ]);
        let now = Instant::now();
        assert_eq!(reg.kind_of("dev_new"), Some(DeviceKind::Unknown));

        // Listed, as a device record without a tier (it is not a phone).
        let (devices, hosts) = reg.summaries(|_| false);
        assert!(hosts.is_empty());
        let listed = devices.iter().find(|d| d.id == "dev_new").expect("listed");
        assert_eq!(listed.kind, DeviceKind::Unknown);
        assert_eq!(listed.tier, None);

        // Never admitted to a session (as a phone or a satellite), never raised,
        // never confirmed, never on the roster, never able to prove a re-pair.
        assert!(reg.admit("dev_new").is_none());
        assert!(
            matches!(reg.admit("dev_phone"), Some(None)),
            "control: a phone is admitted"
        );
        assert_eq!(
            reg.raise_act("dev_new", now).map(|_| ()),
            Err(ActGrantError::NotADevice)
        );
        let key = TestKey::new();
        let public = key.public();
        let msg = proof::grant_bytes("dev_new", "g", "c", &proof::key_id(&public)).unwrap();
        assert_eq!(
            reg.confirm_act("dev_new", "g", &public.to_b64(), &key.sign(&msg), now),
            Err(ActGrantError::NotADevice)
        );
        assert!(reg.open_offer("dev_new", now).is_none());
        let roster: Vec<String> = reg.act_roster().into_iter().map(|e| e.device_id).collect();
        assert_eq!(roster, vec!["dev_phone".to_string()]);
        assert!(reg.satellite_info("dev_new").is_none());
        let proof_for =
            |token: &str| pairing_proof(&Sha256::digest(token.as_bytes()), "chal", "123456");
        assert_eq!(reg.match_proof("chal", "123456", &proof_for("t-new")), None);
        assert_eq!(
            reg.match_proof("chal", "123456", &proof_for("t-phone")),
            Some("dev_phone".to_string()),
            "control: the phone's proof matches"
        );
        assert_eq!(
            reg.withdraw_act("dev_new"),
            Err(ActGrantError::NotADevice),
            "it holds nothing to withdraw"
        );

        // A pairing never replaces it, whatever kind it says.
        for kind in [
            DeviceKind::Iphone,
            DeviceKind::Ipad,
            DeviceKind::Watch,
            DeviceKind::Unknown,
        ] {
            let r = reg.redeem("Fresh", kind, None, Some("dev_new")).unwrap();
            assert!(!r.replaced, "{kind:?} replaced an unknown record");
            assert_eq!(reg.standing("dev_new"), Some(DeviceStanding::Active));
        }

        // Revoking is what it can do.
        reg.revoke("dev_new", RevokedBy::Operator).unwrap();
        assert!(matches!(
            reg.standing("dev_new"),
            Some(DeviceStanding::Revoked(_))
        ));
    }

    #[test]
    fn a_pairing_replaces_a_record_of_the_same_kind_only() {
        let (_d, reg) = registry();
        let phone = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        let ipad = reg.redeem("iPad", DeviceKind::Ipad, None, None).unwrap();
        let watch = reg.redeem("Watch", DeviceKind::Watch, None, None).unwrap();
        let sat = reg
            .redeem("kobe", DeviceKind::Satellite, None, None)
            .unwrap();
        let active = |id: &str| reg.standing(id) == Some(DeviceStanding::Active);

        // Another kind never takes a record's place.
        for (kind, old) in [
            (DeviceKind::Ipad, &phone),
            (DeviceKind::Watch, &phone),
            (DeviceKind::Iphone, &ipad),
            (DeviceKind::Iphone, &watch),
            (DeviceKind::Ipad, &watch),
            (DeviceKind::Iphone, &sat),
            (DeviceKind::Watch, &sat),
        ] {
            let r = reg
                .redeem("Other", kind, None, Some(&old.device_id))
                .unwrap();
            assert!(!r.replaced, "{kind:?} replaced {}", old.name);
            assert!(active(&old.device_id), "{} was revoked", old.name);
        }

        // The same kind does.
        let again = reg
            .redeem("iPhone", DeviceKind::Iphone, None, Some(&phone.device_id))
            .unwrap();
        assert!(again.replaced);
        assert_eq!(
            reg.standing(&phone.device_id),
            Some(DeviceStanding::Revoked(RevokedBy::Replaced))
        );
        let again = reg
            .redeem("iPad", DeviceKind::Ipad, None, Some(&ipad.device_id))
            .unwrap();
        assert!(again.replaced);
    }

    #[test]
    fn a_watch_is_named_apple_watch_by_the_registry_whatever_it_is_given() {
        let (dir, reg) = registry();
        let names: Vec<String> = ["Hammer's Evil Watch", "\u{1b}\u{202e}", "", "Apple Watch 2"]
            .iter()
            .map(|given| {
                reg.redeem(given, DeviceKind::Watch, None, None)
                    .unwrap()
                    .name
            })
            .collect();
        assert_eq!(
            names,
            [
                "Apple Watch",
                "Apple Watch 2",
                "Apple Watch 3",
                "Apple Watch 4"
            ]
        );
        let other_door = reg
            .redeem_with_egress("Another Evil Watch", DeviceKind::Watch, None, None, None)
            .unwrap();
        assert_eq!(other_door.name, "Apple Watch 5");
        let file = std::fs::read_to_string(dir.path().join("devices.json")).unwrap();
        assert!(!file.contains("Evil"), "a client's words are in the file");

        // Control: only a watch is named so; a phone keeps the name it was given.
        let phone = reg
            .redeem("Rivera iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        assert_eq!(phone.name, "Rivera iPhone");
    }

    #[test]
    fn a_record_of_a_kind_this_daemon_does_not_know_keeps_its_word_when_the_file_is_rewritten() {
        let (dir, reg) = registry_from(&[
            ("dev_new", "toaster", "t-new", false),
            ("dev_phone", "iphone", "t-phone", false),
            ("dev_lit", "unknown", "t-lit", false),
        ]);
        let reg = reg.with_touch_save_every(std::time::Duration::ZERO);
        let path = dir.path().join("devices.json");
        let kinds = || -> std::collections::BTreeMap<String, String> {
            let file: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            file["devices"]
                .as_array()
                .unwrap()
                .iter()
                .map(|d| {
                    (
                        d["id"].as_str().unwrap().to_string(),
                        d["kind"].as_str().unwrap().to_string(),
                    )
                })
                .collect()
        };
        let want = |new: &str| -> std::collections::BTreeMap<String, String> {
            [
                ("dev_new", new),
                ("dev_phone", "iphone"),
                ("dev_lit", "unknown"),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
        };

        // A touch of the phone rewrites the file.
        let before = std::fs::read(&path).unwrap();
        reg.touch("dev_phone");
        assert_ne!(
            std::fs::read(&path).unwrap(),
            before,
            "control: it was rewritten"
        );
        assert_eq!(kinds(), want("toaster"));

        // Revoking the phone, then the unknown record itself, rewrite it again.
        reg.revoke("dev_phone", RevokedBy::Operator).unwrap();
        assert_eq!(kinds(), want("toaster"));
        reg.revoke("dev_new", RevokedBy::Operator).unwrap();
        assert_eq!(kinds(), want("toaster"));

        // A daemon started on the rewritten file reads it the same way.
        let again = DeviceRegistry::load(&path).unwrap();
        assert_eq!(again.kind_of("dev_new"), Some(DeviceKind::Unknown));
        assert_eq!(again.kind_of("dev_lit"), Some(DeviceKind::Unknown));
        again.touch("dev_lit");
        assert_eq!(kinds(), want("toaster"));
    }

    #[test]
    fn a_record_of_a_kind_this_daemon_does_not_know_is_treated_as_unknown_after_a_rewrite() {
        let (_d, reg) = registry_from(&[
            ("dev_new", "toaster", "t-new", true),
            ("dev_phone", "iphone", "t-phone", true),
        ]);
        let reg = reg.with_touch_save_every(std::time::Duration::ZERO);
        reg.touch("dev_phone");
        let (devices, _) = reg.summaries(|_| false);
        let listed = devices.iter().find(|d| d.id == "dev_new").expect("listed");
        assert_eq!(listed.kind, DeviceKind::Unknown);
        assert_eq!(listed.tier, None);
        assert!(reg.admit("dev_new").is_none(), "never admitted as a phone");
        assert!(matches!(reg.admit("dev_phone"), Some(None)), "control");
        let roster: Vec<String> = reg.act_roster().into_iter().map(|e| e.device_id).collect();
        assert_eq!(roster, vec!["dev_phone".to_string()], "no Act");
        reg.revoke("dev_new", RevokedBy::Operator).unwrap();
        assert!(matches!(
            reg.standing("dev_new"),
            Some(DeviceStanding::Revoked(_))
        ));
    }

    // ── renaming ─────────────────────────────────────────────────────────────

    /// The id and name a successful rename reports, or why it was refused.
    fn renamed(
        reg: &DeviceRegistry,
        selector: &str,
        new_name: &str,
    ) -> Result<(String, String, String), RenameError> {
        reg.rename(selector, new_name)
            .map(|r| (r.id, r.old_name, r.name))
    }

    fn done(id: &str, old: &str, new: &str) -> Result<(String, String, String), RenameError> {
        Ok((id.to_string(), old.to_string(), new.to_string()))
    }

    fn saved_json(dir: &tempfile::TempDir) -> serde_json::Value {
        serde_json::from_slice(&std::fs::read(dir.path().join("devices.json")).unwrap()).unwrap()
    }

    fn saved_bytes(dir: &tempfile::TempDir) -> Vec<u8> {
        std::fs::read(dir.path().join("devices.json")).unwrap()
    }

    fn name_of(reg: &DeviceRegistry, id: &str) -> String {
        let (devices, hosts) = reg.summaries(|_| false);
        devices
            .into_iter()
            .chain(hosts)
            .find(|d| d.id == id)
            .expect("the record is listed")
            .name
    }

    #[test]
    fn a_device_is_renamed_by_id_or_by_name_in_any_case_and_the_name_survives_a_reload() {
        let (dir, reg) = registry();
        let id = phone(&reg);
        assert_eq!(
            renamed(&reg, &id, "Work phone"),
            done(&id, "iPhone", "Work phone")
        );
        assert_eq!(
            renamed(&reg, "wORK PHONE", "Den phone"),
            done(&id, "Work phone", "Den phone")
        );
        let again = DeviceRegistry::load(dir.path().join("devices.json")).unwrap();
        assert_eq!(name_of(&again, &id), "Den phone");
        // The new name is now how the device is selected; the old one is gone.
        assert_eq!(again.resolve("den phone").map(|r| r.id), Ok(id));
        assert!(again.resolve("iPhone").is_err());
    }

    #[test]
    fn a_rename_changes_the_name_in_the_saved_record_and_nothing_else() {
        let (dir, reg) = registry();
        let id = phone(&reg);
        let now = Instant::now();
        let (_, raise) = reg.raise_act(&id, now).unwrap();
        let (pk, sig) = signed(&id, &raise, &TestKey::new());
        reg.confirm_act(&id, &raise.grant_id, &pk, &sig, now)
            .unwrap();
        let tv = reg.redeem_tv("Lobby TV", false).unwrap();
        let mut profile = TvProfile::default();
        profile.hosts.insert("kobe".into(), Level::Hidden);
        reg.set_tv_profile(&tv.device_id, profile).unwrap();
        reg.redeem("kobe", DeviceKind::Satellite, None, None)
            .unwrap();

        for (target, old, new) in [
            (id.as_str(), "iPhone", "Work phone"),
            (tv.device_id.as_str(), "Lobby TV", "Kitchen TV"),
        ] {
            let mut expected = saved_json(&dir);
            let record = expected["devices"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|d| d["id"] == target)
                .unwrap();
            assert_eq!(record["name"], old, "set-up");
            record["name"] = new.into();
            assert_eq!(renamed(&reg, target, new), done(target, old, new));
            assert_eq!(saved_json(&dir), expected);
        }
    }

    #[test]
    fn a_new_name_is_cleaned_the_way_a_pairing_name_is() {
        let (_d, reg) = registry();
        let id = phone(&reg);
        assert_eq!(
            renamed(&reg, &id, "  Den\u{202e} Pad\u{7}  "),
            done(&id, "iPhone", "Den Pad")
        );
        let long = "x".repeat(200);
        assert_eq!(
            renamed(&reg, &id, &long),
            done(&id, "Den Pad", &"x".repeat(64))
        );
    }

    #[test]
    fn a_device_may_change_only_the_case_of_its_own_name() {
        let (_d, reg) = registry();
        let id = phone(&reg);
        assert_eq!(
            renamed(&reg, "iphone", "IPHONE"),
            done(&id, "iPhone", "IPHONE")
        );
        assert_eq!(name_of(&reg, &id), "IPHONE");
    }

    #[test]
    fn a_name_left_behind_by_a_revoked_device_is_free_to_take() {
        let (_d, reg) = registry();
        let id = phone(&reg);
        let old = reg
            .redeem("Old iPad", DeviceKind::Ipad, None, None)
            .unwrap();
        reg.revoke(&old.device_id, RevokedBy::Operator).unwrap();
        assert_eq!(
            renamed(&reg, &id, "Old iPad"),
            done(&id, "iPhone", "Old iPad")
        );
    }

    #[test]
    fn a_refused_rename_leaves_the_devices_file_unchanged() {
        let (dir, reg) = registry();
        let id = phone(&reg);
        reg.redeem("iPad", DeviceKind::Ipad, None, None).unwrap();
        let sat = reg
            .redeem("kobe", DeviceKind::Satellite, None, None)
            .unwrap();
        let gone = reg
            .redeem("Old iPad", DeviceKind::Ipad, None, None)
            .unwrap();
        reg.revoke(&gone.device_id, RevokedBy::Operator).unwrap();
        let before = saved_bytes(&dir);

        for (selector, new_name, why) in [
            ("nobody", "Den", RenameError::Unknown),
            ("Old iPad", "Den", RenameError::Unknown),
            (gone.device_id.as_str(), "Den", RenameError::Unknown),
            (id.as_str(), "", RenameError::Empty),
            (id.as_str(), "  \u{1b}\u{202e}  ", RenameError::Empty),
            (id.as_str(), "IPAD", RenameError::Taken),
            (id.as_str(), " iPad\u{7} ", RenameError::Taken),
            (id.as_str(), "Kobe", RenameError::Taken),
            ("kobe", "sendai", RenameError::Satellite),
            (sat.device_id.as_str(), "sendai", RenameError::Satellite),
        ] {
            assert_eq!(
                renamed(&reg, selector, new_name),
                Err(why),
                "rename {selector:?} to {new_name:?}"
            );
            assert_eq!(saved_bytes(&dir), before, "{selector:?} to {new_name:?}");
        }
        assert_eq!(name_of(&reg, &id), "iPhone");
        assert_eq!(name_of(&reg, &sat.device_id), "kobe");
    }

    #[test]
    fn a_name_held_by_two_active_devices_is_ambiguous_until_one_is_picked_by_id() {
        // Pairing never makes this; a hand-edited file can.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("devices.json");
        let record = |id: &str| {
            serde_json::json!({
                "id": id,
                "name": "iPad",
                "kind": "ipad",
                "token_hash": hash_token(id),
                "paired_at": "2026-01-01T00:00:00Z",
            })
        };
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "server_id": "s",
                "devices": [record("dev_a"), record("dev_b")],
            }))
            .unwrap(),
        )
        .unwrap();
        let reg = DeviceRegistry::load(&path).unwrap();
        let before = saved_bytes(&dir);
        assert_eq!(renamed(&reg, "ipad", "Den"), Err(RenameError::Ambiguous));
        assert_eq!(saved_bytes(&dir), before);
        assert_eq!(renamed(&reg, "dev_b", "Den"), done("dev_b", "iPad", "Den"));
        assert_eq!(name_of(&reg, "dev_a"), "iPad");
    }

    #[test]
    fn a_rename_that_cannot_be_saved_is_reported_but_stays_in_effect() {
        let (dir, reg) = registry();
        let id = phone(&reg);
        std::fs::create_dir(dir.path().join("devices.json.tmp")).unwrap();
        assert_eq!(renamed(&reg, &id, "Den"), Err(RenameError::NotSaved));
        assert_eq!(name_of(&reg, &id), "Den");
    }
}
