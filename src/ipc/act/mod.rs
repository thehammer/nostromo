//! The device **Act** tier: a paired phone or iPad that a human has raised,
//! confirmed on the device with a device-held key, and had accepted on each
//! satellite it may send to.
//!
//! This module holds what every part shares: the limits, the wire types and
//! (in [`proof`]) the signature primitives. The satellite's acceptance store is
//! [`acceptances`].

pub mod acceptances;
pub mod proof;

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// How long a raise waits for the device's confirm before it lapses.
pub const ACT_RAISE_TTL: Duration = Duration::from_secs(10 * 60);
/// How old a signed action may be when a satellite checks it (slice 2).
pub const ACT_EXPIRY: Duration = Duration::from_secs(120);
/// How far in the future a signed action's timestamp may be (slice 2).
pub const ACT_FORWARD_SKEW: Duration = Duration::from_secs(10);
/// The longest text a device may send, in Unicode scalar values (slice 2).
pub const ACT_MAX_TEXT_SCALARS: usize = 8_000;
/// The longest text a device may send, in bytes (slice 2).
pub const ACT_MAX_TEXT_BYTES: usize = 32 * 1024;

/// A signed device action's proof (slice 2 attaches it to each verb).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActProof {
    pub action_id: String,
    pub created_at_ms: u64,
    /// ECDSA P-256/SHA-256, DER, base64url.
    pub sig: String,
}

/// What a device may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActTier {
    Watch,
    /// A raise is open: the device is still on Watch until it confirms.
    Pending,
    Act,
    /// A tier a newer daemon sends. A client that does not know it must treat
    /// the device as having no Act (never as Act).
    #[serde(other)]
    Unknown,
}

/// The tier an admin asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActTierChange {
    Act,
    Watch,
}

/// Why a device is told something changed that it did not ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActAlert {
    /// Two devices answered one raise: Act was voided.
    Contested,
    /// The raise was not confirmed in time.
    Lapsed,
    /// An alert a newer daemon sends.
    #[serde(other)]
    Unknown,
}

/// One device that holds Act, as the primary tells a personal satellite: its
/// key, which the satellite pins when its human accepts.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActRosterEntry {
    pub device_id: String,
    pub name: String,
    pub kind: crate::ipc::devices::DeviceKind,
    /// base64url X9.63 point.
    pub public_key: String,
    pub key_id: String,
}

impl std::fmt::Debug for ActRosterEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ActRosterEntry")
            .field("device_id", &self.device_id)
            .field("name", &self.name)
            .field("key_id", &self.key_id)
            .finish_non_exhaustive()
    }
}

/// A device a satellite has accepted, and the key it pinned.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AcceptedDevice {
    pub device_id: String,
    pub key_id: String,
}

/// A roster entry as the satellite's operator sees it: the fingerprint, never
/// the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActRosterEntryView {
    pub device_id: String,
    pub name: String,
    pub kind: crate::ipc::devices::DeviceKind,
    /// What the human compares (see [`proof::fingerprint`]).
    pub fingerprint: String,
    /// The id of the key the fingerprint was made from (a hash, not secret).
    /// `DeviceActAccept` carries it back, so the satellite accepts exactly the
    /// entry the human saw, and refuses it if the key changed in between.
    pub key_id: String,
}

/// An accepted device as the satellite's operator sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedDeviceView {
    pub device_id: String,
    pub name: String,
    pub kind: crate::ipc::devices::DeviceKind,
    pub fingerprint: String,
    pub key_id: String,
    pub accepted_at: chrono::DateTime<chrono::Utc>,
    /// Who accepted it: `user@host` of the Mac that did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_by: Option<String>,
}
