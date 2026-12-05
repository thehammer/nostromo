//! The keep-awake state as the Mac app sees it. Closed vocabulary only: an
//! enum reason, a power kind and a battery percentage. No names, ids or paths.
//! It goes to local peers only (never a network peer, never the uplink).

use serde::{Deserialize, Serialize};

/// Whether the daemon holds the power assertion right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Holding,
    NotHolding,
}

/// Why the daemon is or is not holding. The wire values are fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Holding,
    SwitchedOff,
    Unsupported,
    NoDevicePaired,
    LidClosed,
    BatteryLow,
    FactsUnavailable,
    AssertionFailed,
    /// The lid state could not be read (counts as closed).
    LidUnknown,
    /// The service stopped (a panic) and is restarting, or gave up.
    Stopped,
}

/// Where the Mac gets its power.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerKind {
    Mains,
    Battery,
    Unknown,
}

/// The frame body of `keep_awake_state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeepAwakeState {
    pub enabled: bool,
    pub status: Status,
    pub reason: Reason,
    pub power: PowerKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battery_percent: Option<u8>,
}
