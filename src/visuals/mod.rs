//! Agent visuals, Mac side (V-S1, D1): a picture an agent offers to the
//! operator's devices. See `docs/agent-visuals.md`.
//!
//! * [`sniff`]: what a file is, by its bytes.
//! * [`path_policy`]: which file may be shown (one `open`, judged on the
//!   descriptor).
//! * [`encode`]: the bounded decode and re-encode, run only in the separate
//!   `nostromo-visual-encode` process.
//! * [`store`]: the re-encoded snapshot a Show later reads, for 24 hours.
//!
//! Nothing here puts a path or file name in a log, an error or a store.

pub mod encode;
pub mod path_policy;
pub mod sniff;
pub mod store;

use serde_json::{json, Map, Value};

/// The tool's three spellings, as an agent's client may present them.
pub const SHOW_PICTURE_TOOL_NAMES: [&str; 3] = [
    "nostromo.show_picture",
    "mcp__nostromo__nostromo_show_picture",
    "mcp__nostromo__nostromo.show_picture",
];

/// The tool's own name.
pub const SHOW_PICTURE_TOOL: &str = SHOW_PICTURE_TOOL_NAMES[0];

pub fn is_show_picture_tool(name: &str) -> bool {
    SHOW_PICTURE_TOOL_NAMES.contains(&name)
}

// ── caps (C4) ────────────────────────────────────────────────────────────────

pub const MAX_SOURCE_BYTES: u64 = 40 * 1024 * 1024;
pub const MAX_SOURCE_PIXELS: u64 = 100_000_000;
pub const MAX_EDGE_PX: u32 = 2048;
pub const MAX_DELIVERED_BYTES: usize = 1_048_576;
pub const MAX_PER_TURN: usize = 4;
pub const MAX_PER_HOUR: usize = 20;
pub const MAX_STORE_BYTES: u64 = 256 * 1024 * 1024;
pub const OFFER_TTL_SECS: i64 = 24 * 60 * 60;
pub const MAX_TITLE_CHARS: usize = 120;
pub const MAX_DESCRIPTION_CHARS: usize = 500;

/// A refusal: a stable code and words an agent can repeat. Never names the
/// file or its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub detail: &'static str,
}

const fn r(code: &'static str, detail: &'static str) -> Refusal {
    Refusal { code, detail }
}

pub const UNIDENTIFIED_CALLER: Refusal = r("unidentified_caller", "this session cannot be placed");
pub const NOT_YOUR_FOCUS: Refusal = r(
    "not_your_focus",
    "a session may only show pictures in its own focus",
);
pub const BUILT_IN_FOCUS: Refusal = r(
    "built_in_focus",
    "built-in conversations do not show pictures on devices",
);
pub const NETWORK_DRIVEN: Refusal = r(
    "network_driven",
    "a session a network peer is steering cannot show pictures",
);
pub const NOT_SHOWN_FROM_THIS_MAC: Refusal = r(
    "not_shown_from_this_mac",
    "pictures from sessions on this Mac aren't shown on devices yet",
);
pub const WORK_MAC: Refusal = r("work_mac", "this Mac sends only metadata to devices");
pub const PRIMARY_NOT_READY: Refusal = r(
    "primary_not_ready",
    "the paired Mac does not show pictures yet; update Nostromo on it",
);
pub const TRANSCRIPTS_OFF: Refusal = r(
    "transcripts_off",
    "this Mac does not share transcripts with devices",
);
pub const PICTURES_OFF: Refusal = r(
    "pictures_off",
    "this Mac does not share pictures with devices",
);
pub const FOCUS_KEPT: Refusal = r("focus_kept", "this focus is kept from devices");
pub const PROTECTED_FOCUS: Refusal = r(
    "protected_repository",
    "this focus is in a protected repository",
);
pub const PROTECTED_FILE: Refusal = r(
    "protected_repository",
    "the file is in a protected repository",
);
pub const DESCRIPTION_REQUIRED: Refusal = r("description_required", "a description is required");
pub const TITLE_TOO_LONG: Refusal = r("text_too_long", "the title is longer than 120 characters");
pub const DESCRIPTION_TOO_LONG: Refusal = r(
    "text_too_long",
    "the description is longer than 500 characters",
);
pub const NOT_A_PATH: Refusal = r("not_a_path", "give a file path, not a URL");
pub const PATH_NOT_ALLOWED: Refusal = r(
    "path_not_allowed",
    "the file must be inside your working tree or a temporary folder, and not in a hidden folder",
);
pub const NOT_FOUND: Refusal = r("not_found", "no such file");
pub const NOT_A_FILE: Refusal = r("not_a_file", "not a regular file");
pub const UNREADABLE: Refusal = r("unreadable", "the file could not be read");
pub const SOURCE_TOO_LARGE: Refusal = r("source_too_large", "larger than 40 MB");
pub const UNSUPPORTED_TYPE: Refusal = r("unsupported_type", "not a PNG, JPEG or HEIC file");
pub const HEIC_NEEDS_MAC: Refusal = r("unsupported_type", "HEIC pictures need a Mac");
pub const ANIMATED: Refusal = r("animated", "animated pictures are not shown");
pub const TOO_MANY_PIXELS: Refusal = r(
    "too_many_pixels",
    "the picture has more than 100 million pixels",
);
pub const CANNOT_FIT: Refusal = r(
    "cannot_fit",
    "the picture does not fit in 1 MiB at 2048 pixels",
);
pub const DECODE_FAILED: Refusal = r("decode_failed", "the picture could not be decoded");
pub const ENCODER_MISSING: Refusal = r(
    "encoder_missing",
    "nostromo-visual-encode is not installed beside nostromd; reinstall the daemon",
);
pub const TURN_LIMIT: Refusal = r("turn_limit", "4 pictures already shown in this turn");
pub const HOUR_LIMIT: Refusal = r("hour_limit", "too many pictures this hour");
pub const STORE_FULL: Refusal = r(
    "store_full",
    "this Mac is holding too many pictures for devices; try again later",
);

/// The encoder child reports a refusal as its exit code, nothing else.
const CHILD_REFUSALS: [(u8, Refusal); 7] = [
    (10, SOURCE_TOO_LARGE),
    (11, UNSUPPORTED_TYPE),
    (12, ANIMATED),
    (13, TOO_MANY_PIXELS),
    (14, CANNOT_FIT),
    (15, DECODE_FAILED),
    (16, HEIC_NEEDS_MAC),
];

impl Refusal {
    /// The `{"ok":false,...}` object the tool returns.
    pub fn to_json(self) -> Value {
        json!({ "ok": false, "error": self.code, "detail": self.detail })
    }

    /// The encoder child's exit code for this refusal (anything else: 15).
    pub fn exit_code(self) -> u8 {
        CHILD_REFUSALS
            .iter()
            .find(|(_, x)| *x == self)
            .map_or(15, |(c, _)| *c)
    }

    /// The refusal an encoder exit code stands for (unknown codes: `decode_failed`).
    pub fn from_exit_code(code: i32) -> Refusal {
        CHILD_REFUSALS
            .iter()
            .find(|(c, _)| i32::from(*c) == code)
            .map_or(DECODE_FAILED, |(_, x)| *x)
    }
}

// ── what the transcript carries of the call (C6) ─────────────────────────────

/// The only input keys the transcript keeps of a `show_picture` call.
const KEPT_INPUT_KEYS: [&str; 3] = ["title", "description", "view_id"];

/// `input_summary` for a `show_picture` call: the title, else `"Picture"`.
pub fn call_summary(input: &Value) -> String {
    input
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map_or_else(|| "Picture".to_string(), |t| t.chars().take(80).collect())
}

/// The input of a `show_picture` call without `path` (and any other key the
/// tool does not define): what `input_full` holds.
pub fn call_input_without_path(input: &Value) -> Value {
    let mut kept = Map::new();
    if let Some(obj) = input.as_object() {
        for key in KEPT_INPUT_KEYS {
            if let Some(v) = obj.get(key) {
                kept.insert(key.to_string(), v.clone());
            }
        }
    }
    Value::Object(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_round_trip() {
        for (_, refusal) in CHILD_REFUSALS {
            assert_eq!(
                Refusal::from_exit_code(i32::from(refusal.exit_code())),
                refusal
            );
        }
        assert_eq!(Refusal::from_exit_code(99), DECODE_FAILED);
    }

    #[test]
    fn the_call_keeps_no_path() {
        let input =
            json!({"path": "/tmp/CANARY.png", "description": "d", "title": "t", "x": "CANARY"});
        let kept = call_input_without_path(&input).to_string();
        assert!(!kept.contains("CANARY"));
        assert!(kept.contains("\"description\""));
        assert_eq!(call_summary(&input), "t");
        assert_eq!(call_summary(&json!({"path": "CANARY"})), "Picture");
    }
}
