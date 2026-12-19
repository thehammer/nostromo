//! MCP tool handler for `nostromo.show_picture` (agent visuals, V-S1 D1).
//!
//! An agent offers a picture file from this Mac to the operator's devices.
//! The call stores a re-encoded snapshot and returns at once; nothing reaches
//! a device here (until D2's wire sets the C1 flag, every call is refused
//! `primary_not_ready`). Refusals are checked in the order of
//! `docs/agent-visuals.md`; a refusal stores nothing and spends no cap, and
//! none ever names the file or its path.
//!
//! Own focus only, and never relaxable by `[qa] allow_cross_focus_pane_writes`:
//! this tool is deliberately not in `FOCUS_SCOPED_TOOLS`.

use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{DateTime, Local, SecondsFormat};
use serde_json::{json, Value};
use tokio::sync::Semaphore;
use tracing::{info, warn};

use crate::ipc::peer::is_builtin_focus;
use crate::ipc::uplink::PhiScope;
use crate::mcp::state::{DaemonMcpBackend, McpSharedState};
use crate::visuals::encode::run_encoder;
use crate::visuals::path_policy::{open_for_show, PathContext};
use crate::visuals::{
    self, Refusal, DECODE_FAILED, DESCRIPTION_REQUIRED, DESCRIPTION_TOO_LONG,
    MAX_DESCRIPTION_CHARS, MAX_TITLE_CHARS, TITLE_TOO_LONG,
};

/// The whole call is bounded.
const CALL_BOUND: Duration = Duration::from_secs(20);
/// At most this many encoder processes at once, per daemon.
const ENCODER_SLOTS: usize = 2;

fn encoder_slots() -> &'static Semaphore {
    static SLOTS: OnceLock<Semaphore> = OnceLock::new();
    SLOTS.get_or_init(|| Semaphore::new(ENCODER_SLOTS))
}

/// The tool descriptor (C5).
pub fn descriptor() -> Value {
    json!({
        "name": "nostromo.show_picture",
        "description": "Show the operator a picture file from this Mac, in the conversation on his iPhone or iPad. Use it when he needs to see something (an image you made, a screenshot, a rendered chart); never for decoration. The file must be a PNG, JPEG or HEIC inside your working tree or a temporary folder. The description is required: it is what VoiceOver reads and what he sees before he taps Show. Plain text only, no markdown or links. Nothing reaches his phone until he taps Show; the call returns at once and does not tell you whether he looked.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Path of a PNG, JPEG or HEIC file inside your working tree or a temporary folder (not a URL, not in a hidden folder)" },
                "description": { "type": "string", "description": "What the picture shows, in plain text (1 to 500 characters). Required." },
                "title": { "type": "string", "description": "Optional short title, plain text (at most 120 characters)" },
                "view_id": { "type": "string", "description": "Your own focus; omit it. Another focus is refused with not_your_focus." }
            },
            "required": ["path", "description"]
        }
    })
}

/// Handle `nostromo.show_picture`.
pub async fn show_picture(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
    let Some(daemon) = &state.daemon else {
        return json!({
            "ok": false,
            "error": "not_supported",
            "detail": "nostromo.show_picture requires the daemon-hosted MCP server",
        });
    };
    let tag = pty_id.unwrap_or("");
    match tokio::time::timeout(CALL_BOUND, run(daemon, args, pty_id)).await {
        Ok(Ok(offered)) => offered,
        Ok(Err(refusal)) => refused(tag, refusal),
        Err(_) => refused(tag, DECODE_FAILED),
    }
}

fn refused(tag: &str, refusal: Refusal) -> Value {
    warn!(tag, code = refusal.code, "show_picture refused");
    refusal.to_json()
}

async fn run(
    daemon: &DaemonMcpBackend,
    args: &Value,
    pty_id: Option<&str>,
) -> Result<Value, Refusal> {
    let tag = pty_id
        .filter(|t| !t.is_empty())
        .ok_or(visuals::UNIDENTIFIED_CALLER)?;
    if args
        .get("view_id")
        .and_then(Value::as_str)
        .is_some_and(|v| v != tag)
    {
        return Err(visuals::NOT_YOUR_FOCUS);
    }

    let focus = gather_focus(daemon, tag);
    if is_builtin_focus(tag, &focus.agent) || focus.meta.as_ref().is_some_and(|m| m.is_built_in) {
        return Err(visuals::BUILT_IN_FOCUS);
    }
    if focus.network_driven {
        return Err(visuals::NETWORK_DRIVEN);
    }

    let policy = &daemon.visuals;
    if !policy.linked {
        return Err(visuals::NOT_SHOWN_FROM_THIS_MAC);
    }
    if policy.egress == crate::ipc::devices::Egress::Work {
        return Err(visuals::WORK_MAC);
    }
    if !policy.primary_shows_visuals.load(Ordering::SeqCst) {
        return Err(visuals::PRIMARY_NOT_READY);
    }
    if !policy.share_transcripts {
        return Err(visuals::TRANSCRIPTS_OFF);
    }
    if !policy.share_pictures {
        return Err(visuals::PICTURES_OFF);
    }
    // A focus the registry does not hold cannot be classified: kept.
    if focus.meta.is_none() || focus.withheld {
        return Err(visuals::FOCUS_KEPT);
    }
    if focus.phi {
        return Err(visuals::PROTECTED_FOCUS);
    }

    let title = clean_title(args.get("title").and_then(Value::as_str))?;
    let description = clean_description(args.get("description").and_then(Value::as_str))?;

    // The path: one open, judged on the descriptor.
    let raw = args
        .get("path")
        .and_then(Value::as_str)
        .ok_or(visuals::NOT_A_PATH)?
        .to_string();
    let ctx = PathContext::new(
        focus.cwd,
        focus
            .meta
            .as_ref()
            .and_then(|m| m.project_path.clone())
            .map(Into::into),
        policy.phi_repos.clone(),
    );
    let opened = tokio::task::spawn_blocking(move || open_for_show(&raw, &ctx))
        .await
        .map_err(|_| visuals::UNREADABLE)??;

    // The bounded encoder, two at a time.
    let _slot = encoder_slots().acquire().await.map_err(|_| DECODE_FAILED)?;
    let encoded = run_encoder(opened.file).await?;
    drop(_slot);

    let store = std::sync::Arc::clone(&policy.store);
    let tag_owned = tag.to_string();
    let turn_key = focus.turn_key;
    let (meta, encoded) = tokio::task::spawn_blocking(move || {
        store
            .offer(&tag_owned, turn_key, &encoded)
            .map(|m| (m, encoded))
    })
    .await
    .map_err(|_| visuals::STORE_FULL)??;

    info!(
        tag,
        visual_id = %meta.visual_id,
        bytes = meta.bytes,
        width = meta.width,
        height = meta.height,
        "show_picture offered"
    );
    let mut out = json!({
        "ok": true,
        "visual_id": meta.visual_id,
        "width": meta.width,
        "height": meta.height,
        "bytes": encoded.bytes.len(),
        "media_type": meta.media_type,
        "expires_at": meta.expires_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        "message": message(&meta, Local::now()),
        "description": description,
    });
    if let Some(title) = title {
        out["title"] = Value::String(title);
    }
    Ok(out)
}

/// What the daemon knows of the caller's focus, read once under the lock.
struct FocusFacts {
    meta: Option<crate::ipc::protocol::FocusMeta>,
    agent: String,
    cwd: Option<std::path::PathBuf>,
    turn_key: u64,
    network_driven: bool,
    withheld: bool,
    phi: bool,
}

fn gather_focus(daemon: &DaemonMcpBackend, tag: &str) -> FocusFacts {
    let mgr = daemon.session_mgr.lock().unwrap_or_else(|e| e.into_inner());
    let registry = mgr.focus_registry();
    let meta = registry.iter().find(|f| f.tag == tag).cloned();
    let agent = meta
        .as_ref()
        .map(|m| m.agent_name.clone())
        .unwrap_or_default();
    let tags = mgr.sensitive_tags();
    let phi = {
        let phi_repos = daemon.visuals.phi_repos.clone();
        let mut scope = PhiScope::new(phi_repos);
        scope.refresh(&registry);
        scope.tag_is_phi(tag)
    };
    FocusFacts {
        cwd: mgr
            .cwd_for(tag)
            .or_else(|| meta.as_ref().and_then(|m| m.cwd.clone()).map(Into::into)),
        turn_key: mgr.transcript_prompt_count(tag).unwrap_or(0),
        network_driven: tags.is_network_driven(tag),
        withheld: tags.device_access(tag, &agent).withheld,
        phi,
        meta,
        agent,
    }
}

/// "Offered to the operator's devices: 1600 × 1000, 410 KB, until 2:41 pm tomorrow."
fn message(meta: &visuals::store::VisualMeta, now: DateTime<Local>) -> String {
    let until = meta.expires_at.with_timezone(&Local);
    let day = if until.date_naive() > now.date_naive() {
        "tomorrow"
    } else {
        "today"
    };
    format!(
        "Offered to the operator's devices: {} × {}, {} KB, until {} {day}.",
        meta.width,
        meta.height,
        (meta.bytes + 512) / 1024,
        until.format("%-I:%M %P"),
    )
}

// ── plain-text strings (C2) ──────────────────────────────────────────────────

fn clip(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

/// A title: newlines and tabs become spaces, other control characters go,
/// secrets are scrubbed; `None` when nothing is left.
fn clean_title(raw: Option<&str>) -> Result<Option<String>, Refusal> {
    let Some(raw) = raw else { return Ok(None) };
    let flat: String = raw
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    let flat = flat.trim();
    if flat.chars().count() > MAX_TITLE_CHARS {
        return Err(TITLE_TOO_LONG);
    }
    let title = clip(crate::activity::redact::scrub(flat).trim(), MAX_TITLE_CHARS);
    Ok((!title.is_empty()).then_some(title))
}

/// A description: newlines kept, other control characters removed, secrets
/// scrubbed; required.
fn clean_description(raw: Option<&str>) -> Result<String, Refusal> {
    let kept: String = raw
        .unwrap_or("")
        .replace("\r\n", "\n")
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    let kept = kept.trim();
    if kept.is_empty() {
        return Err(DESCRIPTION_REQUIRED);
    }
    if kept.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(DESCRIPTION_TOO_LONG);
    }
    // Redaction can lengthen a short secret: the cap holds after it too.
    let text = clip(
        crate::activity::redact::scrub(kept).trim(),
        MAX_DESCRIPTION_CHARS,
    );
    if text.is_empty() {
        return Err(DESCRIPTION_REQUIRED);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_flattened_and_capped() {
        assert_eq!(
            clean_title(Some(" a\tb\nc\u{7}d ")).unwrap().as_deref(),
            Some("a b cd")
        );
        assert_eq!(clean_title(Some("  ")).unwrap(), None);
        assert_eq!(clean_title(None).unwrap(), None);
        assert_eq!(clean_title(Some(&"x".repeat(121))), Err(TITLE_TOO_LONG));
        assert!(clean_title(Some(&"x".repeat(120))).is_ok());
    }

    #[test]
    fn descriptions_keep_newlines_and_are_required() {
        assert_eq!(clean_description(Some("a\r\nb\u{0}\tc")).unwrap(), "a\nbc");
        assert_eq!(clean_description(Some(" \n ")), Err(DESCRIPTION_REQUIRED));
        assert_eq!(clean_description(None), Err(DESCRIPTION_REQUIRED));
        assert_eq!(
            clean_description(Some(&"x".repeat(501))),
            Err(DESCRIPTION_TOO_LONG)
        );
    }

    #[test]
    fn the_descriptor_matches_c5() {
        let d = descriptor();
        assert_eq!(d["name"], "nostromo.show_picture");
        assert_eq!(d["inputSchema"]["required"], json!(["path", "description"]));
    }
}
