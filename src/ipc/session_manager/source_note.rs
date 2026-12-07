//! The line in a turn's `<nostromo-note>` that says a message came from a
//! paired device (`docs/act.md`, "What the agent is told").
//!
//! The line is built from the queued message's own [`EntryKind::Device`] (the
//! daemon's record of who sent it, set when the message was accepted), so a
//! queued, re-sent or answered-card message carries it exactly as an idle one
//! does. It is information only: nothing reads it back.

use super::queue::EntryKind;
use crate::data::authored_prs::notice::defang;
use crate::ipc::devices::DeviceKind;
use crate::tracker::render::quote_untrusted;

/// Most characters of a device name shown to the agent.
pub(super) const NAME_MAX_CHARS: usize = 64;

/// The fixed second sentence.
const REMINDER: &str = "This is the operator; a device has a small screen and cannot run Mac-only actions.";

/// A device's name as the agent may read it: control, bidi and invisible
/// characters removed or made visible, wrapper tags neutralised, angle
/// brackets, backticks and double quotes defanged, at most [`NAME_MAX_CHARS`]
/// characters. Empty when nothing is left.
pub(super) fn clean_name(name: &str) -> String {
    let defanged = defang(quote_untrusted(name).trim());
    let mut chars = defanged.chars();
    let head: String = chars.by_ref().take(NAME_MAX_CHARS).collect();
    let cut = chars.next().is_some();
    let head = head.trim_end();
    if cut {
        format!("{head}…")
    } else {
        head.to_owned()
    }
}

fn kind_label(kind: DeviceKind) -> Option<&'static str> {
    match kind {
        DeviceKind::Iphone => Some("iPhone"),
        DeviceKind::Ipad => Some("iPad"),
        DeviceKind::Satellite => None,
    }
}

/// The source line for a message of `kind`; `None` unless a paired device sent it.
pub(super) fn source_line(kind: &EntryKind) -> Option<String> {
    let EntryKind::Device {
        device_name,
        device_kind,
        ..
    } = kind
    else {
        return None;
    };
    let name = clean_name(device_name);
    let who = match (kind_label(*device_kind), name.is_empty()) {
        (Some(k), false) => format!("{k} \"{name}\" (a paired device)"),
        (None, false) => format!("\"{name}\" (a paired device)"),
        (Some(k), true) => format!("{k} (a paired device)"),
        (None, true) => "a paired device".to_owned(),
    };
    Some(format!("Sent from {who}. {REMINDER}"))
}
