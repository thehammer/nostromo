//! What a held tool-permission prompt is to an accepted Act device: the one
//! place a **card** is made, its **digest**, the **Deny-only classifier** and
//! the closed gate vocabulary (`docs/device-approvals.md`).
//!
//! Everything here is pure. A card carries the exact text of the request a
//! human at the device is asked about; the digest is what the device signs, so
//! an Allow can only ever approve the text that was shown. Never in a card:
//! the raw `input`, the options, the session-rule candidates, the repository
//! root, environment values, the reason's rule text or the persisted rules.
//!
//! The one case where a card's text differs from the request is `secret`: a
//! prompt the chat redactor would change is sent redacted and Deny-only.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::device_rules::ProtectedName;
use super::device_rules::{self as rules, CardExtra, MAX_EXTRA_CHARS};
use super::display::{
    invisible_token, is_unusual_space, original_text, ApprovalDisplay, DisplayLine, LineKind,
    Segment, SegmentKind,
};
use super::request::{McpTool, ReasonKind, ToolKind};
use super::wire::{ApprovalPreviewWire, ApprovalRequestWire};
use crate::data::work::is_invisible;
use crate::ipc::chat_safe;
use crate::ipc::devices::DeviceKind;

/// The first line of the digest's bytes: the format's version.
pub const DIGEST_PREFIX: &str = "nostromo-approval-card/1";
/// A phone or iPad is shown at most this many Unicode scalars of a prompt...
pub const PHONE_MAX_SCALARS: usize = 4_000;
/// ...and at most this many display lines.
pub const PHONE_MAX_LINES: usize = 80;
/// A watch may Allow a Bash command only when it is one line of at most this
/// many Unicode scalars (for any other tool: every string in its input). The
/// Apple Watch PRD, decision 3: what a person can read whole on a wrist.
pub const WATCH_MAX_LINE_SCALARS: usize = 120;
/// ...and only when everything the signature covers that a person reads (the
/// display's text, the working folder and every extra's name and value) is at
/// most this many Unicode scalars together (the Apple Watch PRD, decision 3).
pub const WATCH_MAX_SIGNED_SCALARS: usize = 280;
/// The only tools a watch may Allow, by exact name: an allow-list, not a
/// block-list. A request of any other tool (a file write, an MCP tool, a tool
/// added later, a misspelled or differently cased name) is `wrist_limit` on a
/// watch, however short. `Bash` is the one tool whose whole act the one-line
/// rule can show: its command.
pub const WATCH_ALLOWABLE_TOOLS: &[&str] = &["Bash"];

/// Why a card offers Deny only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DenyOnly {
    /// A remote or production command.
    RemoteCommand,
    /// Nothing shows a remote command, but part of what it runs cannot be
    /// checked (inline code, a command word from a variable, a pipe into a
    /// shell, ...).
    UncheckedCommand,
    /// A guard prompt, a sandbox escape, or a prompt that needs Claude Code's
    /// own interface.
    StaysOnHost,
    /// A write to Claude's own settings, hooks, agents, commands, skills,
    /// memory files or MCP config, or to Nostromo's own config and state:
    /// classified by the target, whatever reason Claude Code gave. Such a
    /// write can change what future prompts are needed, which never leaves
    /// the Mac.
    SettingsWrite,
    /// A command, or a tool that is not a file tool, that names one of those
    /// targets: it may only read it, which the check cannot tell. The card's
    /// `protected_name` says which.
    ProtectedTarget,
    /// The text holds hidden characters.
    HiddenCharacters,
    /// Too long to show whole, or not shown whole for any reason (a command
    /// the tokenizer cannot read, a display that is not the request).
    TooLong,
    /// The text looks like it holds a secret; the card carries it redacted.
    Secret,
    /// A watch only: the request does not fit a wrist (a tool not on
    /// [`WATCH_ALLOWABLE_TOOLS`], a command over one line or
    /// [`WATCH_MAX_LINE_SCALARS`], more than [`WATCH_MAX_SIGNED_SCALARS`]
    /// signed text, or a preview).
    /// The watch app's words are "Too long for your watch".
    WristLimit,
    #[serde(other)]
    Unknown,
}

/// Whether the focus's approvals are open to a device, as an attach is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalsGate {
    Open,
    /// The Mac's "Approvals from devices" switch is off.
    SwitchedOff,
    /// The device is not accepted on this Mac under its current key.
    NotAccepted,
    /// The focus is closed to devices (sharing, sensitive, protected, the
    /// per-focus switch, or steered over the network).
    FocusClosed,
    #[serde(other)]
    Unknown,
}

/// Why Claude Code asked, without the rule text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardReasonKind {
    AskRule,
    SafetyCheck,
    SettingsWrite,
    Other,
    #[serde(other)]
    Unknown,
}

impl From<ReasonKind> for CardReasonKind {
    fn from(kind: ReasonKind) -> Self {
        match kind {
            ReasonKind::AskRule => Self::AskRule,
            ReasonKind::SafetyCheck => Self::SafetyCheck,
            ReasonKind::SettingsWrite => Self::SettingsWrite,
            ReasonKind::Other => Self::Other,
        }
    }
}

/// The card's agent: its name, never a sub-agent id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardAgent {
    pub name: String,
}

/// A held tool-permission prompt as an accepted Act device is shown it
/// (`session_approval_card.card`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceApprovalCardWire {
    pub card_id: String,
    pub stall_id: String,
    pub nonce: String,
    pub card_digest: String,
    pub agent: CardAgent,
    pub tool_name: String,
    pub display_name: String,
    pub tool_kind: ToolKind,
    pub mcp: Option<McpTool>,
    pub display: ApprovalDisplay,
    pub text_omitted: bool,
    /// Bash's fields other than `command` (`timeout`, `run_in_background`...),
    /// by name; in the digest. Empty for every other tool.
    #[serde(default)]
    pub extras: Vec<CardExtra>,
    pub cwd: Option<String>,
    pub reason_kind: CardReasonKind,
    pub description: Option<String>,
    pub preview: Option<ApprovalPreviewWire>,
    pub created_at_ms: u64,
    pub deadline_at_ms: u64,
    pub deny_only: Option<DenyOnly>,
    /// Which protected item a `protected_target` card names, when it can be
    /// read off. Words only, and not in the digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protected_name: Option<ProtectedName>,
}

/// `base64url(SHA-256(request_id))`, 43 characters. The request id itself
/// never leaves the Mac; the existing stall id is this id's first 16.
pub fn card_id(request_id: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(request_id.as_bytes()))
}

/// 16 random bytes, base64url (22 characters).
pub fn new_nonce() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Is `s` exactly `len` base64url (no padding) characters?
pub fn is_b64url(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The wire name of a line kind (`command`, `file_header`, ...).
fn line_kind_name(kind: LineKind) -> &'static str {
    match kind {
        LineKind::Command => "command",
        LineKind::HeredocBody => "heredoc_body",
        LineKind::HeredocEnd => "heredoc_end",
        LineKind::FileHeader => "file_header",
        LineKind::DiffAdd => "diff_add",
        LineKind::DiffDel => "diff_del",
        LineKind::DiffCtx => "diff_ctx",
        LineKind::Json => "json",
    }
}

/// A line's text as it was in the original: every `invisible` segment put
/// back as its code point.
pub fn line_orig(line: &DisplayLine) -> String {
    line.segments.iter().map(original_text).collect()
}

/// The bytes the card digest hashes (see `docs/device-approvals.md`). The
/// preview is not in them: its counts legitimately change while counting.
#[allow(clippy::too_many_arguments)]
pub fn digest_bytes(
    card_id: &str,
    nonce: &str,
    created_at_ms: u64,
    tool_name: &str,
    cwd: Option<&str>,
    text_omitted: bool,
    display: &ApprovalDisplay,
    extras: &[CardExtra],
) -> Vec<u8> {
    let cwd = cwd.unwrap_or_default();
    let mut out = String::new();
    out.push_str(DIGEST_PREFIX);
    out.push('\n');
    out.push_str(&format!(
        "{card_id}\n{nonce}\n{created_at_ms}\n{tool_name}\n"
    ));
    out.push_str(&format!("{}:{cwd}\n", cwd.len()));
    out.push_str(if text_omitted { "1\n" } else { "0\n" });
    out.push_str(&format!("{}\n", display.lines.len()));
    for line in &display.lines {
        let orig = line_orig(line);
        out.push_str(&format!(
            "{}\t{}\t{}:{orig}\n",
            line_kind_name(line.kind),
            u8::from(line.cont),
            orig.len()
        ));
    }
    out.push_str(&format!("{}\n", extras.len()));
    for e in extras {
        out.push_str(&format!(
            "{}:{}\t{}:{}\n",
            e.name.len(),
            e.name,
            e.value.len(),
            e.value
        ));
    }
    out.into_bytes()
}

/// `base64url(SHA-256(bytes))` of [`digest_bytes`].
pub fn digest_of(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

/// The digest of a card's own fields (the phone computes the same from what it
/// rendered).
pub fn card_digest(card: &DeviceApprovalCardWire) -> String {
    digest_of(&digest_bytes(
        &card.card_id,
        &card.nonce,
        card.created_at_ms,
        &card.tool_name,
        card.cwd.as_deref(),
        card.text_omitted,
        &card.display,
        &card.extras,
    ))
}

/// The digest of the **currently held** request: what an Allow is checked
/// against, computed from the request and never from what a device sent.
pub fn digest_of_request(kind: DeviceKind, req: &ApprovalRequestWire) -> String {
    card_for(kind, req).card_digest
}

/// The text of all lines, joined with `\n`.
fn joined_orig(display: &ApprovalDisplay) -> String {
    display
        .lines
        .iter()
        .map(line_orig)
        .collect::<Vec<_>>()
        .join("\n")
}

fn scalar_count(display: &ApprovalDisplay) -> usize {
    display
        .lines
        .iter()
        .map(|l| line_orig(l).chars().count())
        .sum()
}

/// Is `c` a character a person cannot see for what it is, in a prompt's text?
/// Control characters except `\n` and `\t`, direction controls, zero-width and
/// other format characters, and unusual spaces.
pub fn is_hidden_char(c: char) -> bool {
    (is_invisible(c) && c != '\n' && c != '\t') || is_unusual_space(c)
}

fn has_hidden(req: &ApprovalRequestWire) -> bool {
    // The display counts a tab among its invisible tokens; a tab and a newline
    // are ordinary in a command, so the segments are looked at one by one.
    req.display.lines.iter().any(|l| {
        l.segments.iter().any(|s| {
            s.kind == SegmentKind::Invisible
                && s.cp.and_then(char::from_u32).is_none_or(is_hidden_char)
        }) || line_orig(l).chars().any(is_hidden_char)
    })
}

/// Would the chat redactor change the prompt's text or working folder?
fn redactor_changes(req: &ApprovalRequestWire) -> bool {
    let text = joined_orig(&req.display);
    chat_safe::redact_text(&text) != text
        || req
            .cwd
            .as_deref()
            .is_some_and(|c| chat_safe::redact_text(c) != c)
}

/// Would the chat redactor change any extra?
fn extras_redacted(extras: &[CardExtra]) -> Vec<CardExtra> {
    extras
        .iter()
        .map(|e| CardExtra {
            name: e.name.clone(),
            value: chat_safe::redact_text(&e.value),
        })
        .collect()
}

/// Why `req` is Deny-only from a device of `kind` (`None`: Allow once is
/// offered too). Precedence: `too_long`, `hidden_characters`, `secret`,
/// `settings_write` or `protected_target` (one check), `stays_on_host`, `remote_command` or `unchecked_command`, then, for a watch only,
/// `wrist_limit`. A request the phone would mark keeps that reason on a watch.
///
/// **The one invariant.** `None` only when the digest covers the exact bytes
/// the tool will act on and every one of those bytes is sent for display:
/// the display is the exact rebuild of the request's input (and not the
/// placeholder for a command too big to show), what the request acts on is
/// within the limits (measured on the request, not on the display; a watch's
/// limits are narrower), and every field outside the display is on the card as
/// an extra or makes the card Deny-only. Every other path that offers an Allow
/// goes through here.
pub fn deny_only_for(kind: DeviceKind, req: &ApprovalRequestWire) -> Option<DenyOnly> {
    // A kind that may not be sent cards is never offered an Allow.
    if !kind.rules().may_receive_approval_cards {
        return Some(DenyOnly::StaysOnHost);
    }
    let extras = rules::bash_extras(req);
    if let Some(why) = phone_deny_only(req, &extras) {
        return Some(why);
    }
    if kind.rules().wrist_limits
        && over_wrist_limit(&WristView {
            tool_name: &req.tool_name,
            has_preview: req.preview.is_some(),
            display: &req.display,
            cwd: req.cwd.as_deref(),
            extras: &extras,
        })
    {
        return Some(DenyOnly::WristLimit);
    }
    None
}

/// The reasons a phone or iPad is shown a request Deny-only, in precedence.
fn phone_deny_only(req: &ApprovalRequestWire, extras: &[CardExtra]) -> Option<DenyOnly> {
    let (scalars, lines) = rules::request_size(req);
    if scalar_count(&req.display) > PHONE_MAX_SCALARS
        || req.display.lines.len() > PHONE_MAX_LINES
        || scalars > PHONE_MAX_SCALARS
        || lines > PHONE_MAX_LINES
        || rules::display_is_not_the_request(req)
        || extras
            .iter()
            .any(|e| e.value.chars().count() > MAX_EXTRA_CHARS)
    {
        return Some(DenyOnly::TooLong);
    }
    if has_hidden(req)
        || extras
            .iter()
            .any(|e| e.name.chars().chain(e.value.chars()).any(is_hidden_char))
    {
        return Some(DenyOnly::HiddenCharacters);
    }
    if redactor_changes(req) || extras_redacted(extras) != extras {
        return Some(DenyOnly::Secret);
    }
    if req.reason.kind == ReasonKind::SettingsWrite {
        return Some(DenyOnly::SettingsWrite);
    }
    if rules::touches_protected_target(req) {
        return Some(protected_kind(req));
    }
    if req.reason.kind == ReasonKind::SafetyCheck
        || matches!(req.tool_name.as_str(), "ExitPlanMode" | "AskUserQuestion")
        || rules::sandbox_disabled(req)
    {
        return Some(DenyOnly::StaysOnHost);
    }
    rules::remote_rule(req).map(|found| match found {
        rules::RemoteRule::Remote => DenyOnly::RemoteCommand,
        rules::RemoteRule::Unchecked => DenyOnly::UncheckedCommand,
    })
}

/// How a request that [`rules::touches_protected_target`] holds back is
/// described: a write (a file tool, or a command that cannot be read) or a
/// mention. Either way it is Deny-only.
fn protected_kind(req: &ApprovalRequestWire) -> DenyOnly {
    match req.tool_name.as_str() {
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => DenyOnly::SettingsWrite,
        "Bash" if req.input.get("command").and_then(|c| c.as_str()).is_none() => {
            DenyOnly::SettingsWrite
        }
        _ => DenyOnly::ProtectedTarget,
    }
}

/// What the wrist rule reads: what a person reads and signs on a card. Built
/// from the held request on the host ([`deny_only_for`], after every phone
/// reason passed, so the display is the exact rebuild of the input) and from
/// the card itself on the primary ([`card_fits_a_wrist`]): one rule for both,
/// so a primary holds a watch to the wrist limit whatever its satellite runs.
struct WristView<'a> {
    tool_name: &'a str,
    has_preview: bool,
    display: &'a ApprovalDisplay,
    cwd: Option<&'a str>,
    extras: &'a [CardExtra],
}

/// Does it not fit a wrist? A tool not on [`WATCH_ALLOWABLE_TOOLS`], a preview
/// (`rm`, `rmdir`, `mv`), a command (the display reassembled) of more than one
/// line or over [`WATCH_MAX_LINE_SCALARS`], or a signed text (the display's
/// text, the cwd and every extra's name and value) over
/// [`WATCH_MAX_SIGNED_SCALARS`]. Counted in Unicode scalars (`chars`).
fn over_wrist_limit(v: &WristView<'_>) -> bool {
    if !WATCH_ALLOWABLE_TOOLS.contains(&v.tool_name) || v.has_preview {
        return true;
    }
    let command = v.display.reassemble();
    if command.contains(['\n', '\r']) || command.chars().count() > WATCH_MAX_LINE_SCALARS {
        return true;
    }
    let signed = scalar_count(v.display)
        + v.cwd.map_or(0, |c| c.chars().count())
        + v.extras
            .iter()
            .map(|e| e.name.chars().count() + e.value.chars().count())
            .sum::<usize>();
    signed > WATCH_MAX_SIGNED_SCALARS
}

/// Would a watch be shown `card` with Allow? Only when the card offers Allow
/// and its own content passes the same wrist rule the host ran
/// ([`over_wrist_limit`]). The primary runs it on every card before a watch is
/// given it, because a satellite on an older daemon applies a phone's limits.
pub fn card_fits_a_wrist(card: &DeviceApprovalCardWire) -> bool {
    card.deny_only.is_none()
        && !card.text_omitted
        && !over_wrist_limit(&WristView {
            tool_name: &card.tool_name,
            has_preview: card.preview.is_some(),
            display: &card.display,
            cwd: card.cwd.as_deref(),
            extras: &card.extras,
        })
}

/// `display` with the chat redactor applied to its text: lines of plain text
/// (invisible characters kept as tokens), each of the line kind it had.
fn redacted_display(display: &ApprovalDisplay) -> ApprovalDisplay {
    let whole = joined_orig(display);
    let redacted = chat_safe::redact_text(&whole);
    if redacted == whole {
        return display.clone();
    }
    let parts: Vec<&str> = redacted.split('\n').collect();
    let same_shape = parts.len() == display.lines.len();
    let lines = parts
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let mut segments = Vec::new();
            let mut plain = String::new();
            for c in text.chars() {
                if is_hidden_char(c) {
                    if !plain.is_empty() {
                        segments.push(plain_segment(std::mem::take(&mut plain)));
                    }
                    segments.push(Segment {
                        text: invisible_token(c),
                        kind: SegmentKind::Invisible,
                        cp: Some(c as u32),
                    });
                } else {
                    plain.push(c);
                }
            }
            if !plain.is_empty() {
                segments.push(plain_segment(plain));
            }
            DisplayLine {
                number: i as u32 + 1,
                kind: if same_shape {
                    display.lines[i].kind
                } else {
                    LineKind::Command
                },
                cont: false,
                segments,
            }
        })
        .collect();
    ApprovalDisplay {
        lines,
        command_count: display.command_count,
        invisible_count: display.invisible_count,
        non_ascii_count: display.non_ascii_count,
        unparsed: display.unparsed,
    }
}

fn plain_segment(text: String) -> Segment {
    Segment {
        text,
        kind: SegmentKind::Plain,
        cp: None,
    }
}

/// The empty display a `too_long` card carries.
fn empty_display() -> ApprovalDisplay {
    ApprovalDisplay {
        lines: Vec::new(),
        command_count: None,
        invisible_count: 0,
        non_ascii_count: 0,
        unparsed: false,
    }
}

/// The card for a held request, for a device of `kind`. The only place a card
/// is made. Text over the limit is not sent at all (`text_omitted`); a prompt
/// the redactor would change is sent redacted.
pub fn card_for(kind: DeviceKind, req: &ApprovalRequestWire) -> DeviceApprovalCardWire {
    let deny_only = deny_only_for(kind, req);
    let text_omitted = deny_only == Some(DenyOnly::TooLong);
    let (display, extras) = if text_omitted {
        (empty_display(), Vec::new())
    } else {
        (
            redacted_display(&req.display),
            extras_redacted(&rules::bash_extras(req)),
        )
    };
    let card_id = card_id(&req.request_id);
    let mut card = DeviceApprovalCardWire {
        stall_id: card_id[..16].to_string(),
        card_id,
        nonce: req.device_nonce.as_str().to_string(),
        card_digest: String::new(),
        agent: CardAgent {
            name: req.agent.name.clone(),
        },
        tool_name: req.tool_name.clone(),
        display_name: req.display_name.clone(),
        tool_kind: req.tool_kind,
        mcp: req.mcp.clone(),
        display,
        text_omitted,
        extras,
        cwd: req.cwd.as_deref().map(chat_safe::redact_text),
        reason_kind: req.reason.kind.into(),
        description: req.description.as_deref().map(chat_safe::redact_text),
        preview: req.preview.clone(),
        created_at_ms: req.created_at_ms,
        deadline_at_ms: req.deadline_at_ms,
        deny_only,
        protected_name: (deny_only == Some(DenyOnly::ProtectedTarget))
            .then(|| rules::protected_name(req))
            .flatten(),
    };
    card.card_digest = card_digest(&card);
    card
}

/// Would a card pass to a phone as it is? When `deny_only` is not `secret`,
/// the chat redactor must change nothing in the display's text or the cwd;
/// when it is, the text is already redacted, which the same test shows
/// (redaction is a fixed point). So the test is one: nothing left to redact.
/// The agent's name, the description and the tool names are checked too.
pub fn card_safe(card: &DeviceApprovalCardWire) -> bool {
    let clean = |s: &str| chat_safe::redact_text(s) == s;
    clean(&joined_orig(&card.display))
        && card
            .extras
            .iter()
            .all(|e| clean(&e.name) && clean(&e.value))
        && card.cwd.as_deref().is_none_or(clean)
        && card.description.as_deref().is_none_or(clean)
        && clean(&card.agent.name)
        && clean(&card.tool_name)
        && clean(&card.display_name)
        && card.text_omitted == (card.deny_only == Some(DenyOnly::TooLong))
        && card.card_digest == card_digest(card)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::approvals::wire::DeviceNonce;
    use serde_json::{json, Value};

    pub(crate) fn bash(command: &str) -> ApprovalRequestWire {
        request("Bash", json!({ "command": command }))
    }

    pub(crate) fn request(tool: &str, input: Value) -> ApprovalRequestWire {
        let kind = ToolKind::of(tool);
        serde_json::from_value(json!({
            "request_id": "req-1",
            "tag": "t",
            "tool_use_id": "tu-1",
            "agent": { "name": "Cody" },
            "tool_name": tool,
            "display_name": tool,
            "tool_kind": kind,
            "input": input,
            "display": ApprovalDisplay::build(kind, &input),
            "cwd": "/Users/x/repo",
            "reason": { "kind": "ask_rule", "text": "r" },
            "flags": {
                "default_to_no": false,
                "suppress_always_allow_rule": false,
                "requires_user_interaction": false,
                "classifier_approvable": false
            },
            "options": ["allow_once", "deny", "deny_and_stop", "deny_with_note"],
            "created_at_ms": 1_733_400_000_000u64,
            "deadline_at_ms": 1_733_400_900_000u64
        }))
        .unwrap()
    }

    fn only(req: &ApprovalRequestWire) -> Option<DenyOnly> {
        deny_only_for(DeviceKind::Iphone, req)
    }

    #[test]
    fn a_card_id_is_43_characters_and_the_stall_id_is_its_first_16() {
        let id = card_id("req-1");
        assert!(is_b64url(&id, 43));
        assert_eq!(id[..16], crate::ipc::act::attach_view::stall_id("req-1"));
        assert!(is_b64url(&new_nonce(), 22));
        assert_ne!(new_nonce(), new_nonce());
    }

    #[test]
    fn a_plain_command_is_allowable() {
        assert_eq!(only(&bash("cargo test --lib")), None);
        assert_eq!(only(&bash("git status && ls -la")), None);
    }

    #[test]
    fn a_command_that_mentions_a_marker_is_still_deny_only() {
        // The guard lets the first through (one read-only command, the narrow exemption), but a
        // paired device must not approve a command that mentions a production-shell marker.
        for cmd in [
            "command -v session-manager-plugin",
            "echo ecs_connect; date",
            r#"git commit -m "ecs_connect" && git push"#,
        ] {
            assert_eq!(only(&bash(cmd)), Some(DenyOnly::RemoteCommand), "{cmd}");
        }
    }

    #[test]
    fn remote_programs_are_deny_only_even_nested_or_continued() {
        for cmd in [
            "ssh host ls",
            "aws ecs execute-command --cluster c",
            "aws ecs \\\nexecute-command --cluster c",
            "tmux send-keys -t x 'ls' Enter",
            "echo $(ssh h id)",
            "kubectl get pods",
            "gcloud compute ssh x",
            "/usr/bin/scp a b:c",
            "sudo ssh host",
        ] {
            assert_eq!(only(&bash(cmd)), Some(DenyOnly::RemoteCommand), "{cmd}");
        }
    }

    #[test]
    fn a_marker_that_spans_a_line_continuation_is_seen_after_the_join() {
        // `ecs_connect` is no program name the list knows: only the guard's marker
        // sees it, and only once the continuation is joined.
        assert_eq!(
            only(&bash("ecs_con\\\nnect --cluster c")),
            Some(DenyOnly::RemoteCommand)
        );
        assert_eq!(
            only(&bash("aws ecs \\\n  execute-command --cluster c")),
            Some(DenyOnly::RemoteCommand)
        );
    }

    #[test]
    fn hidden_characters_are_deny_only() {
        for c in ['\u{202E}', '\u{200B}', '\u{00A0}', '\u{0007}', '\u{3000}'] {
            let req = bash(&format!("echo a{c}b"));
            assert_eq!(
                only(&req),
                Some(DenyOnly::HiddenCharacters),
                "U+{:04X}",
                c as u32
            );
        }
        // A newline and a tab are ordinary.
        assert_eq!(only(&bash("echo a\n\techo b")), None);
    }

    #[test]
    fn the_length_limits_are_4000_scalars_and_80_lines() {
        let at = format!("echo {}", "a".repeat(4_000 - 5));
        assert_eq!(only(&bash(&at)), None);
        let over = format!("echo {}", "a".repeat(4_000 - 4));
        assert_eq!(only(&bash(&over)), Some(DenyOnly::TooLong));
        let lines_80 = vec!["echo a"; 80].join("\n");
        assert_eq!(only(&bash(&lines_80)), None);
        let lines_81 = vec!["echo a"; 81].join("\n");
        assert_eq!(only(&bash(&lines_81)), Some(DenyOnly::TooLong));
    }

    #[test]
    fn a_guard_or_settings_prompt_stays_on_the_host() {
        let mut req = bash("ls");
        req.reason.kind = ReasonKind::SafetyCheck;
        assert_eq!(only(&req), Some(DenyOnly::StaysOnHost));
        req.reason.kind = ReasonKind::SettingsWrite;
        assert_eq!(only(&req), Some(DenyOnly::SettingsWrite));
        assert_eq!(
            only(&request("ExitPlanMode", json!({ "plan": "x" }))),
            Some(DenyOnly::StaysOnHost)
        );
    }

    #[test]
    fn precedence_is_too_long_hidden_secret_stays_remote() {
        let big = format!("ssh h {}\u{200B}", "a".repeat(5_000));
        assert_eq!(only(&bash(&big)), Some(DenyOnly::TooLong));
        assert_eq!(
            only(&bash("ssh h \u{200B}")),
            Some(DenyOnly::HiddenCharacters)
        );
        let mut req = bash("ssh h AKIAIOSFODNN7EXAMPLE");
        req.reason.kind = ReasonKind::SafetyCheck;
        assert_eq!(only(&req), Some(DenyOnly::Secret));
        assert_eq!(
            only(&{
                let mut r = bash("ssh h");
                r.reason.kind = ReasonKind::SafetyCheck;
                r
            }),
            Some(DenyOnly::StaysOnHost)
        );
    }

    #[test]
    fn a_secret_card_carries_the_redacted_text_and_is_safe() {
        let req =
            bash("curl -H 'Authorization: Bearer ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8' x");
        assert_eq!(only(&req), Some(DenyOnly::Secret));
        let card = card_for(DeviceKind::Iphone, &req);
        let text = joined_orig(&card.display);
        assert!(!text.contains("ghp_a1B2"), "{text}");
        assert!(card_safe(&card));
        // The raw display is not safe.
        let mut raw = card.clone();
        raw.display = req.display.clone();
        assert!(!card_safe(&raw));
    }

    #[test]
    fn too_long_text_is_not_sent() {
        let req = bash(&format!("echo {}", "a".repeat(5_000)));
        let card = card_for(DeviceKind::Iphone, &req);
        assert!(card.text_omitted);
        assert!(card.display.lines.is_empty());
        assert_eq!(card.deny_only, Some(DenyOnly::TooLong));
        assert!(card_safe(&card));
    }

    #[test]
    fn the_digest_covers_text_nonce_and_creation_but_not_the_preview() {
        let mut req = bash("ls");
        req.device_nonce = DeviceNonce::new(new_nonce());
        let a = card_for(DeviceKind::Iphone, &req);
        assert_eq!(a.card_digest, card_digest(&a));
        let mut other = req.clone();
        other.device_nonce = DeviceNonce::new(new_nonce());
        assert_ne!(
            card_for(DeviceKind::Iphone, &other).card_digest,
            a.card_digest
        );
        let mut other = req.clone();
        other.created_at_ms += 1;
        assert_ne!(
            card_for(DeviceKind::Iphone, &other).card_digest,
            a.card_digest
        );
        let mut other = bash("ls -l");
        other.device_nonce = req.device_nonce.clone();
        assert_ne!(
            card_for(DeviceKind::Iphone, &other).card_digest,
            a.card_digest
        );
        let mut with_preview = a.clone();
        with_preview.preview = Some(ApprovalPreviewWire {
            state: super::super::wire::PreviewState::Complete,
            targets: Vec::new(),
            more: 0,
        });
        assert_eq!(card_digest(&with_preview), a.card_digest);
    }

    #[test]
    fn the_card_never_carries_what_it_must_not() {
        let mut req = bash("ls");
        req.repo_root = Some("/Users/x/secret-root".into());
        req.session_rule_candidates = Vec::new();
        let json = serde_json::to_string(&card_for(DeviceKind::Iphone, &req)).unwrap();
        for forbidden in [
            "\"input\"",
            "\"options\"",
            "session_rule_candidates",
            "repo_root",
            "secret-root",
        ] {
            assert!(!json.contains(forbidden), "{forbidden}");
        }
        assert!(json.contains("\"mcp\":null") && json.contains("\"deny_only\":null"));
    }
}
