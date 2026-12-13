//! The closed vocabulary of one notification (W13): the types of what may leave
//! this machine for Apple. There is no `background` push type, no free-text
//! field, and a `data` object of exactly the five keys the app reads.
//! [`crate::push::apns`] turns one into Apple's request; there is no relay.

use serde::Serialize;

use crate::push::wire::PushEnvironment;

/// Apple's push type. Only `alert` exists: a notification is never removed by a
/// background (content-available) push (S1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PushType {
    Alert,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum InterruptionLevel {
    #[serde(rename = "active")]
    Active,
    #[serde(rename = "time-sensitive")]
    TimeSensitive,
    #[serde(rename = "passive")]
    Passive,
}

/// What the app needs to route a tap; every value is from the vocabulary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelayData {
    /// The item's opaque `item_ref`.
    pub item: String,
    /// `mother`, `decision`, `review` or `summary`.
    pub kind: String,
    pub host: String,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub ref_: Option<String>,
    /// `true` on the replacement that withdraws an item.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved: Option<bool>,
}

/// One notification to one device, before it becomes Apple's request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelayRequest {
    pub push_id: String,
    pub apns_token: String,
    pub environment: PushEnvironment,
    pub push_type: PushType,
    /// 10 now, 5 considerate of power (badge-only pushes).
    pub priority: u8,
    pub expiration_unix: i64,
    pub collapse_id: String,
    pub thread_id: String,
    pub interruption_level: InterruptionLevel,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    pub badge: u32,
    /// Sets `aps.mutable-content`, for W16's extension.
    pub mutable_content: bool,
    pub data: RelayData,
}

/// What came of one send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Delivery {
    /// Apple accepted it.
    Delivered,
    /// Apple answered and refused (its status and closed `reason` word).
    Rejected { status: u16, reason: Option<String> },
    /// Apple was not reached: unreachable, cooling down, credentials refused or fused.
    Unreachable,
}
