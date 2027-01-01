//! The checks the primary and the satellite both apply to a signed action:
//! what it is, the text rules, freshness and the signature. Each answers the
//! [`ActRefusal`] the device is told.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use std::borrow::Cow;
use std::collections::VecDeque;
use std::time::Instant;

use super::images::{
    images_body, CheckedImage, DeviceActImage, IMAGE_BYTES_PER_HOUR, IMAGE_BYTES_PER_MINUTE,
};
use super::perri::{
    perri_auto_body, perri_auto_shape_ok, perri_decide_body, perri_decide_shape_ok, PerriAutoBody,
    PerriDecideBody, PERRI_START_BODY, PERRI_TAG,
};
use super::perri_queue::{perri_queue_body, shape_ok, PerriQueueBody, PERRI_QUEUE_TAG};
use super::proof::{self, PublicKey};
use super::session::{
    session_create_body, session_create_shape_ok, SessionCreateBody, SESSION_CREATE_TAG,
};
use super::{ActKind, ActProof, ActRefusal};
use super::{
    ACT_APPROVAL_EXPIRY, ACT_EXPIRY, ACT_FORWARD_SKEW, ACT_MAX_TEXT_BYTES, ACT_MAX_TEXT_SCALARS,
};
use crate::ipc::protocol::{ClientMsg, DeviceApproveAnswer, DeviceDecisionAnswer};
use crate::ipc::router::{Bucket, Verdict};

/// A signed action as both sides read it.
#[derive(Debug, Clone, Copy)]
pub struct Action<'a> {
    pub kind: ActKind,
    pub host: &'a str,
    pub tag: &'a str,
    /// The text of a send; `None` for a stop.
    pub text: Option<&'a str>,
    /// The turn a stop names, if any.
    pub turn_id: Option<&'a str>,
    /// The question an answer names; `None` for a send or a stop.
    pub answer: Option<AnswerBody<'a>>,
    /// The held tool-permission prompt an approve names; `None` for any other verb.
    pub approve: Option<ApproveBody<'a>>,
    /// The open decision a decide names; `None` for any other verb.
    pub decide: Option<DecideBody<'a>>,
    /// The change to the Perri queue a `perri_queue` names; `None` for any other verb.
    pub perri_queue: Option<PerriQueueBody<'a>>,
    /// The Perri decision a `perri_decide` answers; `None` for any other verb.
    pub perri_decide: Option<PerriDecideBody<'a>>,
    /// What a `perri_auto` asks of auto mode; `None` for any other verb.
    pub perri_auto: Option<PerriAutoBody<'a>>,
    /// The session a `session_create` asks for; `None` for any other verb.
    pub session: Option<SessionCreateBody<'a>>,
    /// The pictures a send carries, as sent (empty for a text-only send and
    /// every other verb).
    pub images: &'a [DeviceActImage],
    /// The same pictures after [`super::images::check`]: what the signature's
    /// body is computed from. `None` until checked; a send with pictures that
    /// is not checked never verifies.
    pub checked: Option<&'a [CheckedImage]>,
    pub proof: &'a ActProof,
}

/// What a `DeviceActApprove` names: the card, its digest, the nonce and the answer.
#[derive(Debug, Clone, Copy)]
pub struct ApproveBody<'a> {
    pub card_id: &'a str,
    pub card_digest: &'a str,
    pub nonce: &'a str,
    pub answer: DeviceApproveAnswer,
}

/// What a `DeviceActDecide` names: the request, the card digest and the answer.
#[derive(Debug, Clone, Copy)]
pub struct DecideBody<'a> {
    pub request_id: &'a str,
    pub card_digest: &'a str,
    pub answer: &'a DeviceDecisionAnswer,
}

/// What a `DeviceActAnswer` names.
#[derive(Debug, Clone, Copy)]
pub struct AnswerBody<'a> {
    pub tool_use_id: Option<&'a str>,
    pub block_index: u32,
    pub option_index: u32,
    pub option_label: &'a str,
}

impl<'a> Action<'a> {
    /// The signed action `msg` carries, if it is one.
    pub fn of(msg: &'a ClientMsg) -> Option<Self> {
        match msg {
            ClientMsg::DeviceActSend {
                host,
                tag,
                text,
                images,
                proof,
            } => Some(Self {
                kind: ActKind::Send,
                host,
                tag,
                text: Some(text),
                turn_id: None,
                answer: None,
                approve: None,
                decide: None,
                perri_queue: None,
                perri_decide: None,
                perri_auto: None,
                session: None,
                images,
                checked: None,
                proof,
            }),
            ClientMsg::DeviceActStop {
                host,
                tag,
                turn_id,
                proof,
            } => Some(Self {
                kind: ActKind::Stop,
                host,
                tag,
                text: None,
                turn_id: turn_id.as_deref(),
                answer: None,
                approve: None,
                decide: None,
                perri_queue: None,
                perri_decide: None,
                perri_auto: None,
                session: None,
                images: &[],
                checked: None,
                proof,
            }),
            ClientMsg::DeviceActAnswer {
                host,
                tag,
                tool_use_id,
                turn_id,
                block_index,
                option_index,
                option_label,
                proof,
            } => Some(Self {
                kind: ActKind::Answer,
                host,
                tag,
                text: None,
                turn_id: Some(turn_id),
                answer: Some(AnswerBody {
                    tool_use_id: tool_use_id.as_deref(),
                    block_index: *block_index,
                    option_index: *option_index,
                    option_label,
                }),
                approve: None,
                decide: None,
                perri_queue: None,
                perri_decide: None,
                perri_auto: None,
                session: None,
                images: &[],
                checked: None,
                proof,
            }),
            ClientMsg::DeviceActApprove {
                host,
                tag,
                card_id,
                card_digest,
                nonce,
                answer,
                proof,
            } => Some(Self {
                kind: ActKind::Approve,
                host,
                tag,
                text: None,
                turn_id: None,
                answer: None,
                approve: Some(ApproveBody {
                    card_id,
                    card_digest,
                    nonce,
                    answer: *answer,
                }),
                decide: None,
                perri_queue: None,
                perri_decide: None,
                perri_auto: None,
                session: None,
                images: &[],
                checked: None,
                proof,
            }),
            ClientMsg::DeviceActDecide {
                host,
                tag,
                request_id,
                card_digest,
                answer,
                proof,
            } => Some(Self {
                kind: ActKind::Decide,
                host,
                tag,
                text: None,
                turn_id: None,
                answer: None,
                approve: None,
                decide: Some(DecideBody {
                    request_id,
                    card_digest,
                    answer,
                }),
                perri_queue: None,
                perri_decide: None,
                perri_auto: None,
                session: None,
                images: &[],
                checked: None,
                proof,
            }),
            ClientMsg::DeviceActPerriQueue {
                host,
                op,
                repo,
                number,
                reason,
                deferred_to,
                until,
                resurface_on_new_head,
                until_head_changes,
                proof,
            } => Some(Self {
                kind: ActKind::PerriQueue,
                host,
                tag: PERRI_QUEUE_TAG,
                text: None,
                turn_id: None,
                answer: None,
                approve: None,
                decide: None,
                perri_queue: Some(PerriQueueBody {
                    op: *op,
                    repo,
                    number: *number,
                    reason: reason.as_deref(),
                    deferred_to: deferred_to.as_deref(),
                    until: until.as_deref(),
                    resurface_on_new_head: *resurface_on_new_head,
                    until_head_changes: *until_head_changes,
                }),
                perri_decide: None,
                perri_auto: None,
                session: None,
                images: &[],
                checked: None,
                proof,
            }),
            ClientMsg::DeviceActPerriStart { host, proof } => Some(Self {
                kind: ActKind::PerriStart,
                host,
                tag: PERRI_TAG,
                text: None,
                turn_id: None,
                answer: None,
                approve: None,
                decide: None,
                perri_queue: None,
                perri_decide: None,
                perri_auto: None,
                session: None,
                images: &[],
                checked: None,
                proof,
            }),
            ClientMsg::DeviceActPerriDecide {
                host,
                decision_id,
                card_digest,
                review_digest,
                nonce,
                answer,
                proof,
            } => Some(Self {
                kind: ActKind::PerriDecide,
                host,
                tag: PERRI_TAG,
                text: None,
                turn_id: None,
                answer: None,
                approve: None,
                decide: None,
                perri_queue: None,
                perri_decide: Some(PerriDecideBody {
                    decision_id,
                    card_digest,
                    review_digest,
                    nonce,
                    answer: *answer,
                }),
                perri_auto: None,
                session: None,
                images: &[],
                checked: None,
                proof,
            }),
            ClientMsg::DeviceActPerriAuto {
                host,
                op,
                scope_digest,
                proof,
                extra,
            } => Some(Self {
                kind: ActKind::PerriAuto,
                host,
                tag: PERRI_TAG,
                text: None,
                turn_id: None,
                answer: None,
                approve: None,
                decide: None,
                perri_queue: None,
                perri_decide: None,
                perri_auto: Some(PerriAutoBody {
                    op: *op,
                    scope_digest,
                    has_extra: !extra.is_empty(),
                }),
                session: None,
                images: &[],
                checked: None,
                proof,
            }),
            ClientMsg::DeviceActSessionCreate {
                host,
                agent,
                project,
                model,
                effort,
                label,
                proof,
                extra,
            } => Some(Self {
                kind: ActKind::SessionCreate,
                host,
                tag: SESSION_CREATE_TAG,
                text: None,
                turn_id: None,
                answer: None,
                approve: None,
                decide: None,
                perri_queue: None,
                perri_decide: None,
                perri_auto: None,
                session: Some(SessionCreateBody {
                    agent,
                    project: project.as_deref(),
                    model: model.as_deref(),
                    effort: effort.as_deref(),
                    label: label.as_deref(),
                    has_extra: !extra.is_empty(),
                }),
                images: &[],
                checked: None,
                proof,
            }),
            _ => None,
        }
    }

    /// This action with its pictures checked: the signature is then judged
    /// against the digests of the decoded bytes.
    pub fn with_checked(self, checked: &'a [CheckedImage]) -> Self {
        Self {
            checked: Some(checked),
            ..self
        }
    }

    /// The kind as it is signed: `send_images` for a send with pictures (so a
    /// text-only signature can never be replayed as a picture send, or the
    /// reverse), else the kind's own name.
    pub fn signed_kind(&self) -> &'static str {
        if self.kind == ActKind::Send && !self.images.is_empty() {
            "send_images"
        } else {
            self.kind.as_str()
        }
    }

    /// The bytes the body hash covers: a send's text, a stop's `turn_id` (or
    /// nothing), an answer's `"{tool_use_id or ''}\n{turn_id}\n{block_index}\n{option_index}\n{option_label}"`.
    pub fn body(&self) -> Cow<'a, [u8]> {
        if let (ActKind::Send, Some(checked), false) =
            (self.kind, self.checked, self.images.is_empty())
        {
            return Cow::Owned(images_body(self.text.unwrap_or_default(), checked));
        }
        if let (ActKind::Approve, Some(a)) = (self.kind, &self.approve) {
            return Cow::Owned(
                format!(
                    "{}\n{}\n{}\n{}",
                    a.card_id,
                    a.card_digest,
                    a.answer.as_str(),
                    a.nonce
                )
                .into_bytes(),
            );
        }
        if let (ActKind::Decide, Some(d)) = (self.kind, &self.decide) {
            return Cow::Owned(
                super::decide::decide_body(d.request_id, d.card_digest, d.answer)
                    .unwrap_or_default()
                    .into_bytes(),
            );
        }
        if let (ActKind::PerriQueue, Some(q)) = (self.kind, &self.perri_queue) {
            return Cow::Owned(perri_queue_body(q).unwrap_or_default().into_bytes());
        }
        if let (ActKind::PerriDecide, Some(d)) = (self.kind, &self.perri_decide) {
            return Cow::Owned(perri_decide_body(d).unwrap_or_default().into_bytes());
        }
        if let (ActKind::PerriAuto, Some(a)) = (self.kind, &self.perri_auto) {
            return Cow::Owned(perri_auto_body(a).unwrap_or_default().into_bytes());
        }
        if let (ActKind::SessionCreate, Some(c)) = (self.kind, &self.session) {
            return Cow::Owned(session_create_body(c).into_bytes());
        }
        match (self.kind, &self.answer) {
            (ActKind::PerriStart, _) => Cow::Borrowed(PERRI_START_BODY.as_bytes()),
            (
                ActKind::Approve
                | ActKind::Decide
                | ActKind::PerriQueue
                | ActKind::PerriDecide
                | ActKind::PerriAuto
                | ActKind::SessionCreate,
                _,
            ) => Cow::Borrowed(&[]),
            (ActKind::Send, _) => Cow::Borrowed(self.text.unwrap_or_default().as_bytes()),
            (ActKind::Stop, _) => Cow::Borrowed(self.turn_id.unwrap_or_default().as_bytes()),
            (ActKind::Answer, Some(a)) => Cow::Owned(
                format!(
                    "{}\n{}\n{}\n{}\n{}",
                    a.tool_use_id.unwrap_or_default(),
                    self.turn_id.unwrap_or_default(),
                    a.block_index,
                    a.option_index,
                    a.option_label
                )
                .into_bytes(),
            ),
            (ActKind::Answer, None) => Cow::Borrowed(&[]),
        }
    }

    /// Does the proof sign this action for `device_id`, as addressed to
    /// `host` (the verifier's own idea of the host: a satellite passes its own
    /// name, so an action signed for another host fails)?
    pub fn verify(&self, key: &PublicKey, device_id: &str, host: &str) -> bool {
        signed_bytes(self, device_id, host)
            .is_some_and(|msg| proof::verify(key, &msg, &self.proof.sig))
    }

    /// The shape checks every side makes before the signature: the id, then
    /// a send's text.
    pub fn check_shape(&self) -> Result<(), ActRefusal> {
        if !proof::is_action_id(&self.proof.action_id) {
            return Err(ActRefusal::Malformed);
        }
        if self.tag.is_empty() || self.tag.len() > 256 {
            return Err(ActRefusal::Malformed);
        }
        // `turn_id` and `tool_use_id` sit before the last field of an answer's
        // signed body, which splits on `\n`: neither may hold a line break or
        // any other control character, so the body can be split one way only.
        if self
            .turn_id
            .is_some_and(|t| t.is_empty() || t.len() > 128 || t.chars().any(char::is_control))
        {
            return Err(ActRefusal::Malformed);
        }
        if self.kind == ActKind::Approve {
            let ok = self.approve.is_some_and(|a| {
                is_b64url(a.card_id, 43)
                    && is_b64url(a.card_digest, 43)
                    && is_b64url(a.nonce, 22)
                    && a.answer != DeviceApproveAnswer::Unknown
            });
            if !ok {
                return Err(ActRefusal::Malformed);
            }
        }
        if self.kind == ActKind::Decide {
            let ok = self
                .decide
                .is_some_and(|d| super::decide::decide_shape_ok(&d));
            if !ok {
                return Err(ActRefusal::Malformed);
            }
        }
        if self.kind == ActKind::PerriQueue && !self.perri_queue.is_some_and(|q| shape_ok(&q)) {
            return Err(ActRefusal::Malformed);
        }
        if self.kind == ActKind::PerriDecide
            && !self.perri_decide.is_some_and(|d| perri_decide_shape_ok(&d))
        {
            return Err(ActRefusal::Malformed);
        }
        if self.kind == ActKind::PerriAuto
            && !self.perri_auto.is_some_and(|a| perri_auto_shape_ok(&a))
        {
            return Err(ActRefusal::Malformed);
        }
        if self.kind == ActKind::SessionCreate
            && !self.session.is_some_and(|c| session_create_shape_ok(&c))
        {
            return Err(ActRefusal::Malformed);
        }
        if let Some(a) = &self.answer {
            // Bounded: the label is one option's own text, never a message.
            if a.tool_use_id
                .is_some_and(|t| t.is_empty() || t.len() > 128 || t.chars().any(char::is_control))
                || a.option_label.is_empty()
                || a.option_label.chars().count() > 200
                || a.option_label.contains('\0')
            {
                return Err(ActRefusal::Malformed);
            }
        }
        match self.text {
            Some(text) => check_text(text),
            None => Ok(()),
        }
    }
}

use crate::approvals::device::is_b64url;

/// base64url(SHA-256(body)).
pub fn body_sha256(body: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(body))
}

/// The canonical bytes of `action` by `device_id` for `host`; `None` when a
/// field holds a control character (never signed).
pub fn signed_bytes(action: &Action<'_>, device_id: &str, host: &str) -> Option<Vec<u8>> {
    // Pictures not checked yet have no digests to sign over.
    if !action.images.is_empty()
        && action
            .checked
            .is_none_or(|c| c.len() != action.images.len())
    {
        return None;
    }
    proof::action_bytes(
        action.signed_kind(),
        device_id,
        host,
        action.tag,
        &action.proof.action_id,
        action.proof.created_at_ms,
        &body_sha256(&action.body()),
    )
    .ok()
}

/// A message's text: at most 8,000 Unicode scalars and 32 KiB, no NUL, not
/// blank (`too_long` / `malformed`); not a slash command (`slash_command`:
/// those stay on the host); and holding no `@` mention the Claude CLI would
/// expand into a file or directory read (`file_mention`: those stay on the
/// host, where tool permissions are decided).
pub fn check_text(text: &str) -> Result<(), ActRefusal> {
    if text.len() > ACT_MAX_TEXT_BYTES || text.chars().count() > ACT_MAX_TEXT_SCALARS {
        return Err(ActRefusal::TooLong);
    }
    if text.contains('\0') || text.trim().is_empty() {
        return Err(ActRefusal::Malformed);
    }
    if text
        .chars()
        .find(|c| !is_skipped_before_command(*c))
        .is_some_and(|c| c == '/')
    {
        return Err(ActRefusal::SlashCommand);
    }
    if has_file_mention(text) {
        return Err(ActRefusal::FileMention);
    }
    Ok(())
}

/// Does the CLI skip `c` before it decides a message is a slash command? It
/// tests `text.trim().startsWith("/")`, and JavaScript's `trim` strips
/// exactly [`is_js_whitespace`]. Beyond that, anything invisible is skipped
/// here too (control, zero-width and other format characters), so no spelling
/// of an invisible prefix can slip a command past this check.
fn is_skipped_before_command(c: char) -> bool {
    is_js_whitespace(c) || c.is_control() || is_invisible(c)
}

/// What JavaScript's `String.prototype.trim` strips: WhiteSpace and
/// LineTerminator of ECMA-262.
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

/// Format (Cf) and default-ignorable code points: zero-width spaces and
/// joiners, word joiner, bidi marks, soft hyphen, variation selectors, tags.
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// Does `text` hold an `@` the CLI may expand into a file, directory or
/// resource read? The CLI expands `@path`, `@"path with spaces"`,
/// `@server:resource` and `@agent` when the `@` starts the message or follows
/// whitespace, and the CLI's own rule can change, so this is wider on purpose:
/// any `@` followed by a non-blank character that does not follow a character
/// of an email address (`a@b.example` is left alone). The fullwidth `＠` is not
/// an `@`.
fn has_file_mention(text: &str) -> bool {
    let mut prev: Option<char> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '@' {
            let follows_address = prev.is_some_and(is_address_char);
            let names_something = chars.peek().is_some_and(|n| !is_skipped_before_command(*n));
            if names_something && !follows_address {
                return true;
            }
        }
        prev = Some(c);
    }
    false
}

/// A character an email address's local part may end in.
fn is_address_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '%' | '+' | '-')
}

/// Is an action made at `created_at_ms` fresh at `now_ms`? Older than 120 s is
/// `expired`, more than 10 s ahead is `clock_skew`.
pub fn check_fresh(created_at_ms: u64, now_ms: u64) -> Result<(), ActRefusal> {
    check_fresh_within(created_at_ms, now_ms, ACT_EXPIRY)
}

/// [`check_fresh`] with the expiry of `kind`: 60 s for an approve, a decide, a
/// queue change, a Perri decide and an auto-mode arm; 120 s for the rest (a Perri start included).
pub fn check_fresh_for(kind: ActKind, created_at_ms: u64, now_ms: u64) -> Result<(), ActRefusal> {
    let expiry = match kind {
        ActKind::Approve
        | ActKind::Decide
        | ActKind::PerriQueue
        | ActKind::PerriDecide
        | ActKind::PerriAuto
        | ActKind::SessionCreate => ACT_APPROVAL_EXPIRY,
        _ => ACT_EXPIRY,
    };
    check_fresh_within(created_at_ms, now_ms, expiry)
}

/// [`check_fresh_for`] for a watch pairing request: 60 s, like an approve.
pub fn check_fresh_pair_watch(created_at_ms: u64, now_ms: u64) -> Result<(), ActRefusal> {
    check_fresh_within(created_at_ms, now_ms, ACT_APPROVAL_EXPIRY)
}

fn check_fresh_within(
    created_at_ms: u64,
    now_ms: u64,
    expiry: std::time::Duration,
) -> Result<(), ActRefusal> {
    if now_ms.saturating_sub(created_at_ms) > expiry.as_millis() as u64 {
        return Err(ActRefusal::Expired);
    }
    if created_at_ms.saturating_sub(now_ms) > ACT_FORWARD_SKEW.as_millis() as u64 {
        return Err(ActRefusal::ClockSkew);
    }
    Ok(())
}

/// One device's rate limits, across every host (the primary keeps one per
/// device; each satellite keeps its own with the same numbers): a message
/// every 2 s and 120 actions in any rolling hour. A refused action spends
/// nothing.
#[derive(Debug)]
pub struct DeviceLimits {
    messages: Bucket,
    hour: VecDeque<Instant>,
    status: Bucket,
    /// Decoded picture bytes sent, with when: for the rolling minute and hour.
    image_bytes: VecDeque<(Instant, u64)>,
}

impl DeviceLimits {
    pub fn new(now: Instant) -> Self {
        // A sustain window no sender reaches: a device is refused, never closed.
        let never = std::time::Duration::from_secs(u32::MAX as u64);
        Self {
            messages: Bucket::new(
                super::ACT_MESSAGE_RATE,
                super::ACT_MESSAGE_BURST,
                never,
                now,
            ),
            hour: VecDeque::new(),
            status: Bucket::new(super::ACT_STATUS_RATE, super::ACT_STATUS_BURST, never, now),
            image_bytes: VecDeque::new(),
        }
    }

    /// May a send of `bytes` decoded picture bytes go ahead at `now` (6 MiB in
    /// any rolling minute, 48 MiB in any rolling hour)? Spends only when it may.
    pub fn take_image_bytes(&mut self, bytes: u64, now: Instant) -> bool {
        if !self.image_bytes_allowed(bytes, now) {
            return false;
        }
        self.record_image_bytes(bytes, now);
        true
    }

    /// May a send of `kind` carrying `image_bytes` go ahead at `now`? The
    /// message allowance and the byte allowance both hold, or nothing is spent.
    pub fn take_send(&mut self, kind: ActKind, image_bytes: u64, now: Instant) -> bool {
        if !self.image_bytes_allowed(image_bytes, now) || !self.take_action(kind, now) {
            return false;
        }
        self.record_image_bytes(image_bytes, now);
        true
    }

    fn image_bytes_allowed(&mut self, bytes: u64, now: Instant) -> bool {
        if bytes == 0 {
            return true;
        }
        while self
            .image_bytes
            .front()
            .is_some_and(|(t, _)| now.saturating_duration_since(*t) >= super::ACT_HOUR)
        {
            self.image_bytes.pop_front();
        }
        let hour: u64 = self.image_bytes.iter().map(|(_, n)| *n).sum();
        let minute: u64 = self
            .image_bytes
            .iter()
            .filter(|(t, _)| now.saturating_duration_since(*t) < std::time::Duration::from_secs(60))
            .map(|(_, n)| *n)
            .sum();
        minute.saturating_add(bytes) <= IMAGE_BYTES_PER_MINUTE
            && hour.saturating_add(bytes) <= IMAGE_BYTES_PER_HOUR
    }

    fn record_image_bytes(&mut self, bytes: u64, now: Instant) {
        if bytes > 0 {
            self.image_bytes.push_back((now, bytes));
        }
    }

    /// May an action of `kind` go ahead at `now`? Spends a token only when it may.
    pub fn take_action(&mut self, kind: ActKind, now: Instant) -> bool {
        while self
            .hour
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) >= super::ACT_HOUR)
        {
            self.hour.pop_front();
        }
        if self.hour.len() >= super::ACT_HOURLY_ACTIONS {
            return false;
        }
        // An answer sent as a message spends the same allowance as a send.
        if !matches!(
            kind,
            ActKind::Stop
                | ActKind::Approve
                | ActKind::Decide
                | ActKind::PerriQueue
                | ActKind::PerriStart
                | ActKind::PerriDecide
                | ActKind::PerriAuto
                | ActKind::SessionCreate
        ) && self.messages.take(now) != Verdict::Allow
        {
            return false;
        }
        self.hour.push_back(now);
        true
    }

    /// May a status read go ahead at `now`?
    pub fn take_status(&mut self, now: Instant) -> bool {
        self.status.take(now) == Verdict::Allow
    }

    /// Nothing left to remember: the limits would allow anything now.
    pub fn is_idle(&self, now: Instant) -> bool {
        self.hour
            .back()
            .is_none_or(|t| now.saturating_duration_since(*t) >= super::ACT_HOUR)
            && self
                .image_bytes
                .back()
                .is_none_or(|(t, _)| now.saturating_duration_since(*t) >= super::ACT_HOUR)
    }
}

/// Sessions one device may start in any rolling minute.
pub const SESSION_STARTS_PER_MINUTE: usize = 3;
/// And in any rolling hour.
pub const SESSION_STARTS_PER_HOUR: usize = 20;

/// When a device last started sessions: a limit of its own, counted by the
/// satellite.
#[derive(Debug, Default)]
pub struct SessionStarts(VecDeque<Instant>);

impl SessionStarts {
    /// May one more start at `now`? Counts it only when it may.
    pub fn take(&mut self, now: Instant) -> bool {
        let age = |t: &Instant| now.saturating_duration_since(*t);
        self.0.retain(|t| age(t) < super::ACT_HOUR);
        let last_minute = self
            .0
            .iter()
            .filter(|t| age(t) < std::time::Duration::from_secs(60))
            .count();
        if self.0.len() >= SESSION_STARTS_PER_HOUR || last_minute >= SESSION_STARTS_PER_MINUTE {
            return false;
        }
        self.0.push_back(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_limited_to_8000_scalars_32_kib_no_nul_and_no_slash_command() {
        assert_eq!(check_text("hello"), Ok(()));
        assert_eq!(check_text(&"é".repeat(8_000)), Ok(()));
        assert_eq!(check_text(&"a".repeat(8_001)), Err(ActRefusal::TooLong));
        // The widest scalars: 8,000 of them are 32,000 bytes, inside 32 KiB.
        assert_eq!(check_text(&"😀".repeat(8_000)), Ok(()));
        assert_eq!(check_text(&"😀".repeat(8_001)), Err(ActRefusal::TooLong));
        assert_eq!(check_text("a\0b"), Err(ActRefusal::Malformed));
        assert_eq!(check_text("   "), Err(ActRefusal::Malformed));
        assert_eq!(check_text("/clear"), Err(ActRefusal::SlashCommand));
        assert_eq!(check_text("  /model x"), Err(ActRefusal::SlashCommand));
        assert_eq!(check_text("\n\t/compact"), Err(ActRefusal::SlashCommand));
        assert_eq!(check_text("use /tmp please"), Ok(()));
    }

    /// Everything JavaScript's `String.prototype.trim` strips (ECMA-262
    /// WhiteSpace and LineTerminator), written out here independently of the
    /// daemon's own list: the Claude CLI treats a message as a slash command
    /// when `text.trim().startsWith("/")`.
    fn js_trim_set() -> Vec<char> {
        let mut set: Vec<char> = Vec::new();
        for (lo, hi) in [
            (0x0009u32, 0x000D),
            (0x0020, 0x0020),
            (0x00A0, 0x00A0),
            (0x1680, 0x1680),
            (0x2000, 0x200A),
            (0x2028, 0x2029),
            (0x202F, 0x202F),
            (0x205F, 0x205F),
            (0x3000, 0x3000),
            (0xFEFF, 0xFEFF),
        ] {
            set.extend((lo..=hi).map(|c| char::from_u32(c).unwrap()));
        }
        assert_eq!(set.len(), 25, "the trim set is 25 code points");
        set
    }

    #[test]
    fn a_slash_command_behind_any_run_of_javascript_whitespace_is_refused() {
        let set = js_trim_set();
        for &c in &set {
            for n in 0..=3 {
                let text = format!("{}/x", c.to_string().repeat(n));
                assert_eq!(
                    check_text(&text),
                    Err(ActRefusal::SlashCommand),
                    "{n} x U+{:04X} before a slash",
                    c as u32
                );
            }
        }
        // Mixed runs: every ordered pair of them, one or two of each.
        for &a in &set {
            for &b in &set {
                for (na, nb) in [(1, 1), (2, 1), (1, 2)] {
                    let text =
                        format!("{}{}/x", a.to_string().repeat(na), b.to_string().repeat(nb));
                    assert_eq!(
                        check_text(&text),
                        Err(ActRefusal::SlashCommand),
                        "U+{:04X} U+{:04X}",
                        a as u32,
                        b as u32
                    );
                }
            }
        }
        // The whole set at once, in order and reversed, and a long run.
        let all: String = set.iter().collect();
        let reversed: String = set.iter().rev().collect();
        for text in [
            format!("{all}/x"),
            format!("{reversed}/x"),
            format!("{}/x", "\u{FEFF}".repeat(1_000)),
        ] {
            assert_eq!(check_text(&text), Err(ActRefusal::SlashCommand));
        }
    }

    #[test]
    fn a_slash_command_behind_invisible_format_or_control_characters_is_refused() {
        for c in [
            '\u{200B}', // zero width space
            '\u{200C}', // zero width non-joiner
            '\u{200D}', // zero width joiner
            '\u{200E}', // left-to-right mark
            '\u{200F}', // right-to-left mark
            '\u{202A}', // bidi embedding
            '\u{202E}', // right-to-left override
            '\u{2060}', // word joiner
            '\u{2061}', // invisible operators
            '\u{2064}',
            '\u{2066}', // bidi isolates
            '\u{2069}',
            '\u{206F}',
            '\u{00AD}', // soft hyphen
            '\u{034F}', // combining grapheme joiner
            '\u{061C}', // arabic letter mark
            '\u{180E}', // mongolian vowel separator
            '\u{FE00}', // variation selectors
            '\u{FE0F}',
            '\u{E0001}', // language tag
            '\u{E0020}', // tag space
            '\u{E007F}', // cancel tag
            '\u{0001}',  // control characters
            '\u{0007}',
            '\u{001B}',
            '\u{007F}',
        ] {
            for n in 1..=3 {
                let text = format!("{}/x", c.to_string().repeat(n));
                assert_eq!(
                    check_text(&text),
                    Err(ActRefusal::SlashCommand),
                    "{n} x U+{:04X} before a slash",
                    c as u32
                );
            }
            // Mixed with real whitespace on either side of it.
            for text in [
                format!(" {c} /x"),
                format!("\u{FEFF}{c}\u{00A0}/x"),
                format!("\n{c}\t{c}/x"),
            ] {
                assert_eq!(check_text(&text), Err(ActRefusal::SlashCommand), "{text:?}");
            }
        }
    }

    #[test]
    fn the_exact_examples_of_a_hidden_slash_command_are_refused() {
        for text in [
            "\u{FEFF}/clear",
            "\u{FEFF}\u{FEFF} /model opus",
            "\u{FEFF}   /compact",
            "\u{200B}/clear",
            "\u{200D}/clear",
            "\u{2060}/clear",
            "\u{00A0}/clear",
            "\u{2028}/clear",
            "\u{2029}/clear",
            "\u{3000}/clear",
            "\u{200B}\u{FEFF}\u{00A0}\u{2028}  \u{2060}/model x",
        ] {
            assert_eq!(check_text(text), Err(ActRefusal::SlashCommand), "{text:?}");
        }
    }

    #[test]
    fn text_that_only_looks_like_a_command_or_has_the_slash_later_is_allowed() {
        for text in [
            "use /tmp please",
            "hello /clear",
            "hello\n/clear", // a later line is not the start of the message
            "\u{FEFF}hello\n/clear",
            "\u{FF0F}clear", // the fullwidth solidus is not a slash
            "!ls",
            "x/",
            "\u{2018}/clear", // a quote in front is real text
        ] {
            assert_eq!(check_text(text), Ok(()), "{text:?}");
        }
    }

    #[test]
    fn a_blank_message_is_malformed_and_an_invisible_prefix_before_ordinary_text_is_allowed() {
        assert_eq!(check_text(" \n\t"), Err(ActRefusal::Malformed));
        assert_eq!(check_text("\u{200B}x"), Ok(()));
    }

    #[test]
    fn a_text_that_names_a_file_or_directory_with_an_at_sign_is_refused_file_mention() {
        for text in [
            "@note.txt",
            "look at @./note.txt please",
            "read @\"my file.txt\"",
            "see @sub",
            "@server:resource",
            "line one\n@notes",
            "tab\t@x",
            "(@x)",
            "\u{200B}@x",
            "\u{FEFF}@x",
            "@@x",
            "@note.txt,",
            "mail bob@example.com and read @note.txt",
        ] {
            assert_eq!(check_text(text), Err(ActRefusal::FileMention), "{text:?}");
        }
    }

    #[test]
    fn an_at_sign_that_names_nothing_or_is_part_of_an_address_is_allowed() {
        for text in [
            "mail me at bob@example.com",
            "a@b",
            "price @ 5",
            "@",
            "trailing @",
            "trailing @\n",
            "fullwidth \u{FF20}note.txt",
            "\u{FF20}note.txt",
            "first.last+tag@example.co.uk",
        ] {
            assert_eq!(check_text(text), Ok(()), "{text:?}");
        }
    }

    #[test]
    fn a_slash_command_is_reported_before_a_file_mention_and_a_mention_otherwise() {
        assert_eq!(
            check_text("/clear @note.txt"),
            Err(ActRefusal::SlashCommand)
        );
        assert_eq!(
            check_text("\u{FEFF}/read @note.txt"),
            Err(ActRefusal::SlashCommand)
        );
        assert_eq!(check_text("@note.txt /clear"), Err(ActRefusal::FileMention));
    }

    #[test]
    fn length_and_nul_are_judged_before_a_slash_or_a_mention() {
        assert_eq!(
            check_text(&format!("/{}", "a".repeat(8_000))),
            Err(ActRefusal::TooLong)
        );
        assert_eq!(check_text("@a\0"), Err(ActRefusal::Malformed));
    }

    #[test]
    fn a_device_may_send_one_message_per_2_s_and_120_actions_an_hour() {
        let t0 = Instant::now();
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::Send, t0));
        assert!(!l.take_action(ActKind::Send, t0 + std::time::Duration::from_millis(1_900)));
        assert!(l.take_action(ActKind::Send, t0 + std::time::Duration::from_secs(2)));
        // Stops are not messages: only the hour counts them.
        let mut l = DeviceLimits::new(t0);
        for i in 0..120 {
            assert!(
                l.take_action(ActKind::Stop, t0 + std::time::Duration::from_millis(i)),
                "{i}"
            );
        }
        assert!(!l.take_action(ActKind::Stop, t0 + std::time::Duration::from_secs(10)));
        assert!(!l.take_action(ActKind::Send, t0 + std::time::Duration::from_secs(3599)));
        // An hour after the first, one slot is free again.
        assert!(l.take_action(ActKind::Stop, t0 + super::super::ACT_HOUR));
        assert!(!l.take_action(ActKind::Stop, t0 + super::super::ACT_HOUR));
    }

    #[test]
    fn a_refused_send_spends_no_hourly_slot() {
        let t0 = Instant::now();
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::Send, t0));
        for _ in 0..500 {
            assert!(!l.take_action(ActKind::Send, t0));
        }
        assert_eq!(l.hour.len(), 1);
    }

    #[test]
    fn an_answer_spends_the_message_allowance_a_stop_does_not() {
        let t0 = Instant::now();
        let soon = t0 + std::time::Duration::from_millis(500);
        let two_s = t0 + std::time::Duration::from_secs(2);
        // Answer, then a send, inside 2 s.
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::Answer, t0));
        assert!(!l.take_action(ActKind::Send, soon), "the send is held back");
        assert!(l.take_action(ActKind::Send, two_s));
        // Send, then an answer.
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::Send, t0));
        assert!(!l.take_action(ActKind::Answer, soon));
        // Two answers.
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::Answer, t0));
        assert!(!l.take_action(ActKind::Answer, soon));
        assert!(l.take_action(ActKind::Answer, two_s));
        // A stop is not charged, before or after an answer.
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::Answer, t0));
        assert!(l.take_action(ActKind::Stop, soon));
        assert!(!l.take_action(ActKind::Answer, soon));
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::Stop, t0));
        assert!(l.take_action(ActKind::Answer, t0));
    }

    #[test]
    fn arming_auto_mode_spends_no_message_token_but_does_spend_an_hourly_slot() {
        let t0 = Instant::now();
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::PerriAuto, t0));
        assert_eq!(l.hour.len(), 1, "it is still counted against the hour");
        assert!(
            l.take_action(ActKind::Send, t0),
            "the message allowance is untouched"
        );
        assert!(
            l.take_action(ActKind::PerriAuto, t0),
            "a spent message allowance does not hold it back"
        );
    }

    #[test]
    fn a_refused_answer_spends_no_hourly_slot() {
        let t0 = Instant::now();
        let mut l = DeviceLimits::new(t0);
        assert!(l.take_action(ActKind::Answer, t0));
        for _ in 0..500 {
            assert!(!l.take_action(ActKind::Answer, t0));
        }
        assert_eq!(l.hour.len(), 1);
    }

    // ── an answer's signed body ───────────────────────────────────────────────

    const A_ID: &str = "7b829304-b5c6-4de1-9f30-6e7f8091a213";

    fn answer(tool_use_id: Option<&str>, turn_id: &str) -> ClientMsg {
        ClientMsg::DeviceActAnswer {
            host: "mac-a".into(),
            tag: "focus-a".into(),
            tool_use_id: tool_use_id.map(str::to_string),
            turn_id: turn_id.into(),
            block_index: 0,
            option_index: 1,
            option_label: "SQLite".into(),
            proof: ActProof {
                action_id: A_ID.into(),
                created_at_ms: 1_795_000_000_000,
                sig: String::new(),
            },
        }
    }

    fn body_of(msg: &ClientMsg) -> Vec<u8> {
        Action::of(msg).unwrap().body().into_owned()
    }

    #[test]
    fn an_answers_signed_body_is_tool_use_id_turn_block_option_label_one_per_line() {
        assert_eq!(
            body_of(&answer(Some("toolu_q1"), "t4")),
            b"toolu_q1\nt4\n0\n1\nSQLite"
        );
        assert_eq!(
            body_of(&answer(None, "t4")),
            b"\nt4\n0\n1\nSQLite",
            "no tool-use id: an empty first line"
        );
    }

    /// The exact bytes a device signs for the two answers above, written out
    /// from the contract with the body hashes worked out independently
    /// (SHA-256, base64url, no padding).
    #[test]
    fn an_answers_canonical_bytes_are_the_contracts_known_answer() {
        for (tool_use_id, body_hash) in [
            (
                Some("toolu_q1"),
                "9Z0Nl7NbkCTo8igembUntmyimP_NrS3m9p1zT5JbGPg",
            ),
            (None, "vbpe68AUk7G2XvDEhVQ0Bd-6smlGi7NUeBfyf2aoMPM"),
        ] {
            let msg = answer(tool_use_id, "t4");
            let action = Action::of(&msg).unwrap();
            let want = format!(
                "nostromo-act/1\nanswer\ndev-1\nmac-a\nfocus-a\n{A_ID}\n1795000000000\n{body_hash}"
            );
            assert_eq!(
                signed_bytes(&action, "dev-1", "mac-a").unwrap(),
                want.as_bytes(),
                "{tool_use_id:?}"
            );
        }
    }

    #[test]
    fn a_line_break_in_the_tool_use_id_or_turn_id_would_make_the_body_ambiguous_so_it_is_refused() {
        // The ambiguity: two different answers with the very same signed bytes.
        let one = answer(Some("a\nb"), "c");
        let other = answer(Some("a"), "b\nc");
        assert_eq!(body_of(&one), body_of(&other), "the same bytes");
        // Neither is accepted for signing or verifying.
        for msg in [&one, &other] {
            assert_eq!(
                Action::of(msg).unwrap().check_shape(),
                Err(ActRefusal::Malformed)
            );
        }
    }

    #[test]
    fn a_control_character_in_the_tool_use_id_or_turn_id_of_an_answer_is_malformed() {
        assert_eq!(
            Action::of(&answer(Some("toolu_q1"), "t4"))
                .unwrap()
                .check_shape(),
            Ok(())
        );
        assert_eq!(
            Action::of(&answer(None, "t4")).unwrap().check_shape(),
            Ok(())
        );
        for control in ["\n", "\r", "\t", "\u{7}", "\u{1b}", "\u{7f}", "\u{85}"] {
            let bad_tool = format!("toolu{control}q1");
            let bad_turn = format!("t{control}4");
            assert_eq!(
                Action::of(&answer(Some(&bad_tool), "t4"))
                    .unwrap()
                    .check_shape(),
                Err(ActRefusal::Malformed),
                "tool_use_id with {control:?}"
            );
            assert_eq!(
                Action::of(&answer(Some("toolu_q1"), &bad_turn))
                    .unwrap()
                    .check_shape(),
                Err(ActRefusal::Malformed),
                "turn_id with {control:?}"
            );
            assert_eq!(
                Action::of(&answer(None, &bad_turn)).unwrap().check_shape(),
                Err(ActRefusal::Malformed),
                "turn_id with {control:?}, no tool_use_id"
            );
        }
    }

    #[test]
    fn a_stops_turn_id_with_a_control_character_is_malformed_too() {
        let stop = |turn: &str| ClientMsg::DeviceActStop {
            host: "mac-a".into(),
            tag: "focus-a".into(),
            turn_id: Some(turn.into()),
            proof: ActProof {
                action_id: A_ID.into(),
                created_at_ms: 1,
                sig: String::new(),
            },
        };
        assert_eq!(Action::of(&stop("t4")).unwrap().check_shape(), Ok(()));
        assert_eq!(
            Action::of(&stop("t\n4")).unwrap().check_shape(),
            Err(ActRefusal::Malformed)
        );
    }

    #[test]
    fn an_action_is_fresh_for_120_s_and_may_be_up_to_10_s_ahead() {
        let now = 1_700_000_000_000;
        assert_eq!(check_fresh(now - 119_000, now), Ok(()));
        assert_eq!(check_fresh(now - 120_000, now), Ok(()));
        assert_eq!(check_fresh(now - 120_001, now), Err(ActRefusal::Expired));
        assert_eq!(check_fresh(now - 121_000, now), Err(ActRefusal::Expired));
        assert_eq!(check_fresh(now + 10_000, now), Ok(()));
        assert_eq!(check_fresh(now + 11_000, now), Err(ActRefusal::ClockSkew));
        // An approve is fresh for 60 s, not 120; the other verbs keep 120.
        for (kind, age, want) in [
            (ActKind::Approve, 59_000u64, Ok(())),
            (ActKind::Approve, 60_000, Ok(())),
            (ActKind::Approve, 60_001, Err(ActRefusal::Expired)),
            (ActKind::Approve, 61_000, Err(ActRefusal::Expired)),
            (ActKind::Send, 61_000, Ok(())),
            (ActKind::Answer, 120_000, Ok(())),
            (ActKind::Stop, 120_001, Err(ActRefusal::Expired)),
        ] {
            assert_eq!(
                check_fresh_for(kind, now - age, now),
                want,
                "{kind:?} {age}"
            );
        }
        assert_eq!(
            check_fresh_for(ActKind::Approve, now + 11_000, now),
            Err(ActRefusal::ClockSkew)
        );
    }

    // ── pictures: the signed kind and the body ───────────────────────────────

    /// A 1 x 1 PNG header (signature, IHDR, IEND).
    fn png_1x1() -> Vec<u8> {
        let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
        let crc = crate::ipc::act::images::crc32(&v[12..]);
        v.extend_from_slice(&crc.to_be_bytes());
        v.extend_from_slice(&[0, 0, 0, 0]); // the IEND chunk's length
        v.extend_from_slice(b"IEND");
        v.extend_from_slice(&[0xAE, 0x42, 0x60, 0x82]);
        v
    }

    fn picture_send(images: Vec<DeviceActImage>) -> ClientMsg {
        ClientMsg::DeviceActSend {
            host: "mac-a".into(),
            tag: "focus-a".into(),
            text: "look".into(),
            images,
            proof: ActProof {
                action_id: A_ID.into(),
                created_at_ms: 1_795_000_000_000,
                sig: String::new(),
            },
        }
    }

    fn one_png() -> Vec<DeviceActImage> {
        use base64::engine::general_purpose::STANDARD;
        vec![DeviceActImage {
            media_type: super::super::images::ImageMediaType::Png,
            source: super::super::images::ImageSource::AppScreen,
            data: STANDARD.encode(png_1x1()),
        }]
    }

    #[test]
    fn the_signed_kind_is_send_images_only_for_a_send_that_carries_pictures() {
        let with = picture_send(one_png());
        let without = picture_send(vec![]);
        assert_eq!(Action::of(&with).unwrap().signed_kind(), "send_images");
        assert_eq!(Action::of(&without).unwrap().signed_kind(), "send");
        assert_eq!(Action::of(&with).unwrap().kind, ActKind::Send);
        let stop = ClientMsg::DeviceActStop {
            host: "mac-a".into(),
            tag: "focus-a".into(),
            turn_id: None,
            proof: ActProof {
                action_id: A_ID.into(),
                created_at_ms: 1,
                sig: String::new(),
            },
        };
        assert_eq!(Action::of(&stop).unwrap().signed_kind(), "stop");
        assert_eq!(
            Action::of(&answer(None, "t4")).unwrap().signed_kind(),
            "answer"
        );
    }

    #[test]
    fn a_send_with_pictures_has_no_signed_bytes_until_they_are_checked() {
        let msg = picture_send(one_png());
        let action = Action::of(&msg).unwrap();
        assert_eq!(signed_bytes(&action, "dev-1", "mac-a"), None);
        // Checked as some other list (a different count): still nothing.
        assert_eq!(
            signed_bytes(&action.with_checked(&[]), "dev-1", "mac-a"),
            None
        );
        let checked = super::super::images::check(action.images).unwrap();
        let action = action.with_checked(&checked);
        let body = format!(
            "nostromo-act-send-images/1\n1\nimage/png\tapp_screen\t45\t{}\nlook",
            URL_SAFE_NO_PAD.encode(Sha256::digest(png_1x1()))
        );
        assert_eq!(action.body().as_ref(), body.as_bytes());
        let want = format!(
            "nostromo-act/1\nsend_images\ndev-1\nmac-a\nfocus-a\n{A_ID}\n1795000000000\n{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()))
        );
        assert_eq!(
            signed_bytes(&action, "dev-1", "mac-a").unwrap(),
            want.as_bytes()
        );
        // A text-only send's body is its text, as before pictures.
        let plain = picture_send(vec![]);
        assert_eq!(Action::of(&plain).unwrap().body().as_ref(), b"look");
    }
}
