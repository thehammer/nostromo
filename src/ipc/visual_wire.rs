//! The wire types of agent visuals (V-S1): the offer a `note` block carries
//! and the reasons a Show can be refused. See `docs/agent-visuals.md`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};

use crate::ipc::act::images::ImageMediaType;
use crate::visuals::{MAX_DELIVERED_BYTES, MAX_EDGE_PX};

/// What kind of content a visual is. A kind this build does not know decodes
/// to `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualKind {
    Picture,
    #[serde(other)]
    Unknown,
}

/// Why a Show was not answered with a picture. A reason a newer daemon sends
/// decodes to `Unknown` (and is relayed as `"unknown"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualUnavailableReason {
    Expired,
    PicturesOff,
    Kept,
    HostUnreachable,
    RateLimited,
    NotOnThisMac,
    NotAllowed,
    #[serde(other)]
    Unknown,
}

/// The `visual` object of a `note_kind: "visual"` note.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VisualOffer {
    pub visual_id: String,
    pub visual_kind: VisualKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub description: String,
    pub media_type: ImageMediaType,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
    #[serde(with = "expires_secs")]
    pub expires_at: DateTime<Utc>,
}

impl VisualOffer {
    /// The fallback line of the note that carries this offer.
    pub fn note_text(&self) -> String {
        note_text(self.title.as_deref())
    }

    /// Are the numbers and the id inside the contract (W2)? A kind this build
    /// does not know keeps its common fields to the same rules.
    pub fn in_contract(&self) -> bool {
        is_well_formed_visual_id(&self.visual_id)
            && (1..=MAX_EDGE_PX).contains(&self.width)
            && (1..=MAX_EDGE_PX).contains(&self.height)
            && (1..=MAX_DELIVERED_BYTES as u64).contains(&self.bytes)
            && matches!(self.media_type, ImageMediaType::Png | ImageMediaType::Jpeg)
    }
}

/// `"Picture shown to devices: " + (title or "Picture")`.
pub fn note_text(title: Option<&str>) -> String {
    format!("Picture shown to devices: {}", title.unwrap_or("Picture"))
}

/// The offer a successful `show_picture` result stands for, or `None` for
/// anything else (a refusal, other JSON, garbage, a field out of range).
pub fn offer_from_tool_result(content: &str) -> Option<VisualOffer> {
    let v: serde_json::Value = serde_json::from_str(content).ok()?;
    let obj = v.as_object()?;
    if obj.get("ok") != Some(&serde_json::Value::Bool(true)) {
        return None;
    }
    let description = obj.get("description")?.as_str()?;
    if description.is_empty() {
        return None;
    }
    let title = obj
        .get("title")
        .and_then(|t| t.as_str())
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    let offer = VisualOffer {
        visual_id: obj.get("visual_id")?.as_str()?.to_string(),
        visual_kind: VisualKind::Picture,
        title,
        description: description.to_string(),
        media_type: serde_json::from_value(obj.get("media_type")?.clone()).ok()?,
        width: u32::try_from(obj.get("width")?.as_u64()?).ok()?,
        height: u32::try_from(obj.get("height")?.as_u64()?).ok()?,
        bytes: obj.get("bytes")?.as_u64()?,
        expires_at: DateTime::parse_from_rfc3339(obj.get("expires_at")?.as_str()?)
            .ok()?
            .with_timezone(&Utc),
    };
    offer.in_contract().then_some(offer)
}

/// `expires_at` on the wire: UTC, whole seconds, `Z`.
mod expires_secs {
    use chrono::{DateTime, SecondsFormat, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(t: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&t.to_rfc3339_opts(SecondsFormat::Secs, true))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        let text = String::deserialize(d)?;
        DateTime::parse_from_rfc3339(&text)
            .map(|t| t.with_timezone(&Utc))
            .map_err(serde::de::Error::custom)
    }
}

/// For `#[serde(deserialize_with)]` on `TurnBlock::Note.visual`: a `visual`
/// that does not decode is `None`, so it never costs the frame it rides on.
pub fn lenient_visual<'de, D: Deserializer<'de>>(d: D) -> Result<Option<VisualOffer>, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(serde_json::from_value::<VisualOffer>(v).ok())
}

/// A Show request is bounded: `"s_"` + 22 base64url characters.
pub fn is_well_formed_show_id(id: &str) -> bool {
    is_prefixed_token(id, "s_")
}

pub use crate::visuals::store::is_well_formed_id as is_well_formed_visual_id;

fn is_prefixed_token(id: &str, prefix: &str) -> bool {
    id.strip_prefix(prefix).is_some_and(|rest| {
        rest.len() == 22
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_shape_checked() {
        assert!(is_well_formed_visual_id("v_3q2LxV0dQ6m8f1Zt4bKc9A"));
        assert!(!is_well_formed_visual_id("s_3q2LxV0dQ6m8f1Zt4bKc9A"));
        assert!(is_well_formed_show_id("s_3q2LxV0dQ6m8f1Zt4bKc9A"));
        assert!(!is_well_formed_show_id("s_short"));
        assert!(!is_well_formed_show_id("s_3q2LxV0dQ6m8f1Zt4bKc9+"));
    }

    #[test]
    fn expires_at_is_whole_seconds() {
        let offer = VisualOffer {
            visual_id: "v_3q2LxV0dQ6m8f1Zt4bKc9A".into(),
            visual_kind: VisualKind::Picture,
            title: None,
            description: "d".into(),
            media_type: ImageMediaType::Png,
            width: 1,
            height: 1,
            bytes: 1,
            expires_at: "2026-12-20T20:41:07.5Z".parse().unwrap(),
        };
        let json = serde_json::to_value(&offer).unwrap();
        assert_eq!(json["expires_at"], "2026-12-20T20:41:07Z");
        assert!(json.get("title").is_none());
    }
}
