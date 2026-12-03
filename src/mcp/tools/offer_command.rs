//! `nostromo.offer_command`: the agent offers one local command the user can run
//! with a single click on this Mac, in this focus's directory.
//!
//! Nothing runs from here. The offer appears as a card at this tool call in the
//! agent's own conversation; only a person's gesture in the verified Nostromo app
//! runs it, and only when the conversation that shows the call is the focus the
//! offer was made for (`docs/terminal.md`, "Offered commands"). The reply is
//! `{ok, offer_id, expires_at}` or an error and tells the agent nothing of whether
//! or how the command ran: there is no tool for that, by design.

use serde_json::{json, Map, Value};

use crate::mcp::state::McpSharedState;
use crate::terminal::offers::{OfferArgs, OfferRefusal};

/// The tool's name.
pub const OFFER_COMMAND_NAME: &str = "nostromo.offer_command";

/// The keys a call may carry.
const KEYS: [&str; 3] = ["command", "note", "replaces"];

/// What the agent is told the tool is.
pub const DESCRIPTION: &str = "Offer ONE local command for the user to run with a single click on this Mac, in this focus's working directory. It appears as a card in this conversation; a person clicks it (nothing runs until they do) and it runs exactly the text you offered, in a fresh login shell. You never see whether it ran, when, or its output: if you need a result, run it yourself or ask the user. \
Never remote or production (nostromo.request_remote_shell is the way), never secrets or personal data, nothing you can run yourself: offer a command only when it is the user's to run. Plain text only: lines joined by \\n (at most 40 lines and 4000 characters; at most 4 leading spaces per line), no tab, \\r or invisible character, no blank first or last line. \
{command, note?, replaces?}: note is one line (at most 120 characters) shown with the card; replaces is the offer_id of your own live offer this one supersedes (it then shows as replaced). Offers are immutable: to change one, offer again. Offers last until your session ends or 12 hours. At most 30 offers an hour and 20 live per focus. \
Returns { ok, offer_id, expires_at }. Errors (nothing was offered): invalid_args, unknown_argument (a key besides command, note, replaces), unknown_view, no_operator (the Nostromo app is not open to show it), offers_disabled (the user turned offers off), rate_limited (retry_after seconds), invalid_text, too_long, looks_like_secret, remote_shell_command (ask with nostromo.request_remote_shell instead), types_into_another_terminal.";

/// The descriptor registered in `tool_descriptors()`.
pub fn descriptor() -> Value {
    json!({
        "name": OFFER_COMMAND_NAME,
        "description": DESCRIPTION,
        "inputSchema": {
            "type": "object",
            "properties": {
                "command": { "type": "string", "maxLength": 4000, "description": "The command: printable text, lines joined by \\n (at most 40 lines, 4000 characters). Runs exactly as written, in this focus's directory, only when the user clicks." },
                "note": { "type": "string", "maxLength": 120, "description": "One short plain line shown beside the card (at most 120 characters)" },
                "replaces": { "type": "string", "description": "The offer_id of your own live offer this one replaces" }
            },
            "required": ["command"],
            "additionalProperties": false
        }
    })
}

/// Handle `nostromo.offer_command`.
pub async fn handle(
    state: &McpSharedState,
    arguments: Option<&Value>,
    pty_id: Option<&str>,
) -> Value {
    let Some(daemon) = &state.daemon else {
        return json!({ "error": "not_supported", "detail": "terminal tools require the daemon-hosted MCP server" });
    };
    let args = match parse(arguments) {
        Ok(args) => args,
        Err(refusal) => return refusal,
    };
    let Some(tag) = pty_id.filter(|t| !t.is_empty()) else {
        return json!({ "error": "unknown_view" });
    };
    if !super::terminal::focus_exists(state, tag) {
        return json!({ "error": "unknown_view" });
    }
    let agent = super::remote_shell::agent_name(daemon, tag);
    match daemon
        .terminals
        .offer_command(state.caller, tag, agent.as_deref(), args)
    {
        Ok(ack) => json!({ "ok": true, "offer_id": ack.offer_id, "expires_at": ack.expires_at }),
        Err(refusal) => refusal_json(refusal),
    }
}

/// The arguments, after refusing any key outside the closed set (before anything
/// else is looked at).
fn parse(arguments: Option<&Value>) -> Result<OfferArgs, Value> {
    let args: Map<String, Value> = match arguments {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(o)) => o.clone(),
        Some(_) => return Err(invalid("arguments must be an object")),
    };
    if let Some(key) = args.keys().find(|k| !KEYS.contains(&k.as_str())) {
        return Err(json!({ "error": "unknown_argument", "detail": key }));
    }
    let string = |key: &str| -> Result<Option<String>, Value> {
        match args.get(key) {
            None => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(_) => Err(invalid(&format!("{key} must be a string"))),
        }
    };
    Ok(OfferArgs {
        command: string("command")?.ok_or_else(|| invalid("command is required (a string)"))?,
        note: string("note")?,
        replaces: string("replaces")?,
    })
}

fn invalid(detail: &str) -> Value {
    json!({ "error": "invalid_args", "detail": detail })
}

fn refusal_json(refusal: OfferRefusal) -> Value {
    let mut out = json!({ "error": refusal.code });
    if let Some(detail) = refusal.detail {
        out["detail"] = json!(detail);
    }
    if let Some(seconds) = refusal.retry_after {
        out["retry_after"] = json!(seconds);
    }
    out
}
