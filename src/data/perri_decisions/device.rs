//! What a paired device is told of Perri's decisions, and the two digests its
//! signed answer binds (`docs/perri-from-devices.md`, THE DEVICE WIRE).
//!
//! [`device_card`] is the **only** place a device card is made, and
//! [`device_answers`] the only list of what a device may answer. Both read the
//! record alone (plus this Mac's protected-repository rule), so the satellite's
//! decide check recomputes exactly the card it would send now and compares the
//! phone's digest with it: the phone hashes what it rendered, never the
//! frame's own `card_digest`.
//!
//! A card never carries the draft body, an inline comment, a path, the
//! outcome's review ids, a grant id, a confidence, the run's stop detail or
//! anything of the run's transcript. A protected PR's reasoning never leaves
//! the Mac either. The draft itself goes only to one accepted Act device that
//! asks for it ([`review_text`]), and only when nothing in it would be redacted
//! and it is at most 32 KiB.
//!
//! Nothing here logs.

use base64::Engine as _;
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    answers_offered, review_for, Answer, AnsweredByKind, AutoSkip, BatchLabel, DecisionKind,
    DecisionState, NotPosted, PerriDecision, Recommendation, ReviewDraft, ReviewEvent, StaleReason,
    MAX_AUTHOR, MAX_REASONING, MAX_TITLE,
};
use crate::data::authored_prs::verdicts::plain_text;
use crate::data::perri_queue::CiState;
use crate::perri_run::{PerriRunWire, RunFailure, RunState, StarterKind};

/// The most text (body, comment bodies and paths together, UTF-8 bytes) a
/// device may be sent; a longer draft is `too_long`.
pub const MAX_DEVICE_REVIEW_BYTES: usize = 32 * 1024;
/// The most cards one frame lists.
pub const MAX_CARDS: usize = 50;
/// The most ended (and left) cards one frame lists.
pub const MAX_ENDED_CARDS: usize = 20;
/// How long an ended decision stays on a device's list.
pub const ENDED_WINDOW_HOURS: i64 = 24;
/// The largest `perri_device_state` frame, in bytes of JSON.
pub const MAX_FRAME_BYTES: usize = 256 * 1024;
/// The longest device or Mac name a card or run names, in characters.
const MAX_NAME: usize = 64;

/// The magic first line of the card digest's bytes.
const CARD_MAGIC: &str = "nostromo-perri-decision/1\n";

macro_rules! device_enum {
    ($(#[$m:meta])* $name:ident { $($(#[$vm:meta])* $var:ident => $s:literal),+ $(,)? }) => {
        $(#[$m])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$vm])* $var,)+
            /// A value this build does not know (a newer daemon's).
            #[serde(other)]
            Unknown,
        }

        impl $name {
            /// Every known value (not `Unknown`).
            pub const ALL: &'static [$name] = &[$($name::$var),+];

            /// The wire word: a closed code, safe to log.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$var => $s,)+
                    $name::Unknown => "unknown",
                }
            }
        }
    };
}

device_enum!(
    /// Why a device is not sent a decision's review text (and is not offered
    /// the answers that would post it).
    TextWithheld {
        /// A PR of the decision is protected on this Mac.
        Protected => "protected",
        /// The chat redactor would change the body, a comment or a path.
        Secret => "secret",
        /// The body, comments and paths together are over 32 KiB.
        TooLong => "too_long",
    }
);

device_enum!(
    /// Why `perri_review_text` carries no review.
    ReviewWithheld {
        Protected => "protected",
        Secret => "secret",
        TooLong => "too_long",
        /// No such decision, or it is not `open`.
        NotOpen => "not_open",
        /// The Mac's "Perri from devices" switch is off, or Perri is not set
        /// up here.
        PerriOff => "perri_off",
        /// The device is not accepted here under its current key (or does not
        /// hold Act).
        NotAccepted => "not_accepted",
    }
);

impl From<TextWithheld> for ReviewWithheld {
    fn from(t: TextWithheld) -> Self {
        match t {
            TextWithheld::Protected => ReviewWithheld::Protected,
            TextWithheld::Secret => ReviewWithheld::Secret,
            TextWithheld::TooLong => ReviewWithheld::TooLong,
            TextWithheld::Unknown => ReviewWithheld::Unknown,
        }
    }
}

device_enum!(
    /// What the frame says of this Mac, whichever device reads it.
    PerriDeviceGate {
        Open => "open",
        /// The Mac's "Perri from devices" switch is off.
        SwitchedOff => "switched_off",
        /// Perri is not enabled on this Mac.
        PerriOff => "perri_off",
    }
);

/// One PR of a card: the daemon's own queue facts, capped and redacted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardPr {
    pub repo: String,
    pub number: u64,
    pub head_sha: String,
    pub title: String,
    pub author: String,
    #[serde(default)]
    pub changed_lines: Option<u64>,
    pub ci: CiState,
    pub protected: bool,
}

/// The finding counts of a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CardCounts {
    pub blocking: u8,
    pub minor: u8,
    pub nit: u8,
}

/// What a card says of the drafted review, never its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardReview {
    #[serde(default)]
    pub event: Option<ReviewEvent>,
    pub has_text: bool,
    pub comment_count: u32,
    #[serde(default)]
    pub text_withheld: Option<TextWithheld>,
}

/// Who answered, as a card says it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardAnsweredBy {
    pub kind: AnsweredByKind,
    pub name: String,
}

/// Who answered a decision, with what, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardAnswered {
    pub by: CardAnsweredBy,
    pub answer: Answer,
    pub at_ms: i64,
}

/// A decision as a paired device is sent it (`PerriDecisionCard`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerriDecisionCard {
    pub id: String,
    pub nonce: String,
    pub offered_at_ms: i64,
    pub kind: DecisionKind,
    pub recommendation: Recommendation,
    pub prs: Vec<CardPr>,
    pub counts: CardCounts,
    pub reasoning: String,
    pub reasoning_withheld: bool,
    pub review: CardReview,
    #[serde(default)]
    pub batch_label: Option<BatchLabel>,
    pub state: DecisionState,
    #[serde(default)]
    pub answered: Option<CardAnswered>,
    #[serde(default)]
    pub auto_skip: Option<AutoSkip>,
    #[serde(default)]
    pub not_posted: Option<NotPosted>,
    #[serde(default)]
    pub stale_reason: Option<StaleReason>,
    #[serde(default)]
    pub answers: Vec<Answer>,
    pub card_digest: String,
}

/// Who started a run, as a device is told.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceRunStarter {
    pub kind: StarterKind,
    pub name: String,
}

/// The run as a device is told it: the Mac's run wire without its stop
/// detail (every `perri_stopped` detail stays on the Mac).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PerriDeviceRun {
    pub run_id: String,
    pub state: RunState,
    #[serde(default)]
    pub failure: Option<RunFailure>,
    pub started_by: DeviceRunStarter,
    pub started_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default)]
    pub ended_at_ms: Option<i64>,
    pub total: u32,
    pub reviewed: u32,
    pub decided: u32,
    pub left_for_host: u32,
    pub waiting: u32,
}

impl PerriDeviceRun {
    /// The device's run card of `run`.
    pub fn of(run: &PerriRunWire) -> Self {
        PerriDeviceRun {
            run_id: run.run_id.clone(),
            state: run.state,
            failure: run.failure,
            started_by: DeviceRunStarter {
                kind: run.started_by.kind,
                name: name_text(&run.started_by.name),
            },
            started_at_ms: run.started_at_ms,
            updated_at_ms: run.updated_at_ms,
            ended_at_ms: run.ended_at_ms,
            total: run.total,
            reviewed: run.reviewed,
            decided: run.decided,
            left_for_host: run.left_for_host,
            waiting: run.waiting,
        }
    }
}

/// What the card builder needs of this Mac beyond the record.
pub struct Projection<'a> {
    /// Is `repo` (`owner/name`) protected on this Mac, after `phi_repos_exempt`?
    pub is_protected: &'a dyn Fn(&str) -> bool,
}

impl Projection<'_> {
    /// A PR of `d` is protected: by the record (judged when it was proposed)
    /// or by this Mac's rule now.
    pub fn any_protected(&self, d: &PerriDecision) -> bool {
        d.prs
            .iter()
            .any(|p| p.protected || (self.is_protected)(&p.repo))
    }
}

/// `s` as a card names something: plain text, redacted, then at most `max`
/// characters.
fn card_text(s: &str, max: usize) -> String {
    let plain = plain_text(s, usize::MAX);
    let redacted = crate::ipc::chat_safe::redact_text(&plain);
    plain_text(&redacted, max)
}

/// A person's, a device's or a Mac's name as a card or a run names it.
fn name_text(s: &str) -> String {
    card_text(s, MAX_NAME)
}

/// The draft's text, in the bytes [`MAX_DEVICE_REVIEW_BYTES`] counts.
fn draft_bytes(d: &ReviewDraft) -> usize {
    d.body.len()
        + d.comments
            .iter()
            .map(|c| c.body.len() + c.path.len())
            .sum::<usize>()
}

/// Does the draft hold any text (a body or a comment)?
fn has_text(d: &ReviewDraft) -> bool {
    !d.body.is_empty() || !d.comments.is_empty()
}

/// Would the chat redactor change any of the draft's text?
fn draft_is_secret(d: &ReviewDraft) -> bool {
    let changes = |s: &str| crate::ipc::chat_safe::redact_text(s) != s;
    changes(&d.body)
        || d.comments
            .iter()
            .any(|c| changes(&c.body) || changes(&c.path))
}

/// Why a device is not sent `d`'s review text, if it is not: `protected`
/// (any PR), `secret` (the redactor would change the body, a comment or a
/// path), `too_long` (over 32 KiB); else `None`.
pub fn text_withheld(d: &PerriDecision, proj: &Projection<'_>) -> Option<TextWithheld> {
    if proj.any_protected(d) {
        return Some(TextWithheld::Protected);
    }
    let draft = d.draft.as_ref()?;
    if d.draft_secret || draft_is_secret(draft) {
        return Some(TextWithheld::Secret);
    }
    if draft_bytes(draft) > MAX_DEVICE_REVIEW_BYTES {
        return Some(TextWithheld::TooLong);
    }
    None
}

/// The answers a device may give `d` now, the recommended one first: none
/// unless it is `open`; only `leave` when a PR is protected; otherwise
/// `answers_offered` without any answer that would post text the device may
/// not read (a bare approval stays). `discuss` is `leave` only, `skip` nothing.
pub fn device_answers(d: &PerriDecision, proj: &Projection<'_>) -> Vec<Answer> {
    if d.state != DecisionState::Open {
        return Vec::new();
    }
    let offered = answers_offered(d);
    if proj.any_protected(d) {
        return offered
            .into_iter()
            .filter(|a| *a == Answer::Leave)
            .collect();
    }
    let withheld = text_withheld(d, proj).is_some();
    offered
        .into_iter()
        .filter(|a| {
            !withheld
                || review_for(d, *a).is_none_or(|r| r.body.is_empty() && r.comments.is_empty())
        })
        .collect()
}

/// The device card of `d`: the only place one is made.
pub fn device_card(d: &PerriDecision, proj: &Projection<'_>) -> PerriDecisionCard {
    let protected = proj.any_protected(d);
    let prs = d
        .prs
        .iter()
        .map(|p| CardPr {
            repo: p.repo.clone(),
            number: p.number,
            head_sha: p.head_sha.clone(),
            title: card_text(&p.title, MAX_TITLE),
            author: card_text(&p.author, MAX_AUTHOR),
            changed_lines: p.changed_lines,
            ci: p.ci,
            protected: p.protected || (proj.is_protected)(&p.repo),
        })
        .collect();
    let review = CardReview {
        event: d.draft.as_ref().map(|dr| dr.event),
        has_text: d.draft.as_ref().is_some_and(has_text),
        comment_count: d.draft.as_ref().map_or(0, |dr| dr.comments.len() as u32),
        text_withheld: text_withheld(d, proj),
    };
    let mut card = PerriDecisionCard {
        id: d.id.clone(),
        nonce: d.nonce.clone(),
        offered_at_ms: d.offered_at_ms,
        kind: d.kind,
        recommendation: d.recommendation,
        prs,
        counts: CardCounts {
            blocking: d.counts.blocking,
            minor: d.counts.minor,
            nit: d.counts.nit,
        },
        reasoning: if protected {
            String::new()
        } else {
            card_text(&d.reasoning, MAX_REASONING)
        },
        reasoning_withheld: protected,
        review,
        batch_label: d.batch_label,
        state: d.state,
        answered: d.answered.as_ref().map(|a| CardAnswered {
            by: CardAnsweredBy {
                kind: a.by.kind,
                name: name_text(&a.by.name),
            },
            answer: a.answer,
            at_ms: a.at.timestamp_millis(),
        }),
        auto_skip: d.auto_skip,
        not_posted: d.outcome.as_ref().and_then(|o| o.reason),
        stale_reason: d.stale_reason,
        answers: device_answers(d, proj),
        card_digest: String::new(),
    };
    card.card_digest = card_digest(&card);
    card
}

fn ci_word(ci: CiState) -> &'static str {
    match ci {
        CiState::Success => "success",
        CiState::Pending => "pending",
        CiState::Failure => "failure",
        CiState::Unknown => "unknown",
    }
}

/// The bytes the card digest is taken over: the projected values exactly as
/// sent. State (`state`, `answered`, `auto_skip`, `not_posted`, `answers`) is
/// not in it: a skip or a post never changes what a signature covers.
pub fn card_digest_bytes(c: &PerriDecisionCard) -> Vec<u8> {
    use std::fmt::Write as _;
    let mut out = String::from(CARD_MAGIC);
    let _ = write!(
        out,
        "{}\n{}\n{}\n{}\n{}\n{}\n",
        c.id,
        c.nonce,
        c.offered_at_ms,
        c.kind.as_str(),
        c.recommendation.as_str(),
        c.prs.len()
    );
    for p in &c.prs {
        let _ = writeln!(
            out,
            "{}:{}\t{}\t{}\t{}:{}\t{}:{}\t{}\t{}\t{}",
            p.repo.len(),
            p.repo,
            p.number,
            p.head_sha,
            p.title.len(),
            p.title,
            p.author.len(),
            p.author,
            p.changed_lines
                .map_or_else(|| "-".to_string(), |n| n.to_string()),
            ci_word(p.ci),
            u8::from(p.protected)
        );
    }
    let _ = writeln!(
        out,
        "{}\t{}\t{}",
        c.counts.blocking, c.counts.minor, c.counts.nit
    );
    let _ = writeln!(out, "{}:{}", c.reasoning.len(), c.reasoning);
    let _ = writeln!(
        out,
        "{}\t{}\t{}\t{}",
        c.review.event.map_or("-", ReviewEvent::as_str),
        u8::from(c.review.has_text),
        c.review.comment_count,
        c.review.text_withheld.map_or("-", TextWithheld::as_str)
    );
    let _ = writeln!(out, "{}", c.batch_label.map_or("-", BatchLabel::as_str));
    out.into_bytes()
}

fn encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

/// `card_digest`: base64url (no padding) of SHA-256 over [`card_digest_bytes`].
pub fn card_digest(c: &PerriDecisionCard) -> String {
    encode(&card_digest_bytes(c))
}

/// The review digest a device signs for `answer` on `d`: job 1's
/// [`super::digest::review_digest`] of `review_for(d, answer)`, the leave
/// digest for `leave`, and `None` for an answer that posts nothing the table
/// offers.
pub fn review_digest_for(d: &PerriDecision, answer: Answer) -> Option<String> {
    if answer == Answer::Leave {
        return Some(super::digest::leave_digest());
    }
    review_for(d, answer).map(|r| super::digest::review_digest(&r))
}

/// The draft a device may read, byte for byte, or why not. Only for an
/// `open` decision whose text is not withheld; a decision with no draft (a
/// batch, `discuss`) has nothing to read and is `Ok(None)`.
pub fn review_text(
    d: &PerriDecision,
    proj: &Projection<'_>,
) -> Result<Option<ReviewDraft>, ReviewWithheld> {
    if d.state != DecisionState::Open {
        return Err(ReviewWithheld::NotOpen);
    }
    if let Some(w) = text_withheld(d, proj) {
        return Err(w.into());
    }
    Ok(d.draft.clone())
}

/// The order a device lists cards in, and which: open (oldest offered
/// first), then posting, then those ended or left in the last 24 hours (the
/// newest first, at most 20); at most 50.
pub fn device_cards(
    decisions: &[PerriDecision],
    proj: &Projection<'_>,
    now: DateTime<Utc>,
) -> Vec<PerriDecisionCard> {
    let since = now - Duration::hours(ENDED_WINDOW_HOURS);
    let mut open: Vec<&PerriDecision> = decisions
        .iter()
        .filter(|d| d.state == DecisionState::Open)
        .collect();
    open.sort_by_key(|d| d.offered_at_ms);
    let mut posting: Vec<&PerriDecision> = decisions
        .iter()
        .filter(|d| d.state == DecisionState::Posting)
        .collect();
    posting.sort_by_key(|d| d.offered_at_ms);
    let ended_at = |d: &PerriDecision| d.ended_at.unwrap_or(d.created_at);
    let mut ended: Vec<&PerriDecision> = decisions
        .iter()
        .filter(|d| d.state.is_ended() || d.state == DecisionState::Left)
        .filter(|d| ended_at(d) >= since)
        .collect();
    ended.sort_by_key(|d| std::cmp::Reverse(ended_at(d)));
    ended.truncate(MAX_ENDED_CARDS);
    open.into_iter()
        .chain(posting)
        .chain(ended)
        .take(MAX_CARDS)
        .map(|d| device_card(d, proj))
        .collect()
}

/// Drop the oldest ended cards (from the end of the list) until `fits` says
/// the frame is small enough; open and posting cards are kept.
pub fn fit_cards(cards: &mut Vec<PerriDecisionCard>, fits: impl Fn(&[PerriDecisionCard]) -> bool) {
    while !fits(cards) {
        match cards
            .iter()
            .rposition(|c| !matches!(c.state, DecisionState::Open | DecisionState::Posting))
        {
            Some(i) => {
                cards.remove(i);
            }
            None => {
                cards.pop();
            }
        }
        if cards.is_empty() {
            return;
        }
    }
}

/// A Device activity line's focus label for a decision: `"<repo name> #<n>"`
/// for one PR, `"<k> <batch label words>"` for a batch; at most 80
/// characters, never a title.
pub fn focus_label(d: &PerriDecision) -> String {
    let label = match d.kind {
        DecisionKind::Batch => {
            let words = match d.batch_label {
                Some(BatchLabel::DependencyBumps) => "dependency bumps",
                Some(BatchLabel::TrivialChanges) => "trivial changes",
                Some(BatchLabel::CleanPrs) => "clean PRs",
                _ => "PRs",
            };
            format!("{} {words}", d.prs.len())
        }
        _ => match d.prs.first() {
            Some(p) => {
                let name = p.repo.rsplit('/').next().unwrap_or(&p.repo);
                format!("{name} #{}", p.number)
            }
            None => String::new(),
        },
    };
    label.chars().take(80).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::perri_decisions::{
        Confidence, DecisionPr, FindingCounts, InlineComment, Side,
    };

    fn never(_: &str) -> bool {
        false
    }

    fn pr(repo: &str, n: u64) -> DecisionPr {
        DecisionPr {
            repo: repo.into(),
            number: n,
            head_sha: "a".repeat(40),
            title: "Fix the thing".into(),
            author: "kim".into(),
            changed_lines: Some(12),
            ci: CiState::Success,
            protected: false,
        }
    }

    fn decision(rec: Recommendation, draft: Option<ReviewDraft>) -> PerriDecision {
        PerriDecision {
            id: "A".repeat(22),
            nonce: "B".repeat(22),
            offered_at_ms: 1_000,
            created_at: Utc::now(),
            run_id: None,
            kind: DecisionKind::Single,
            prs: vec![pr("acme/web", 7)],
            recommendation: rec,
            confidence: Confidence::High,
            checks_incomplete: false,
            denied_commands: 0,
            draft_secret: false,
            auto_skip: None,
            counts: FindingCounts::default(),
            reasoning: "Looks fine.".into(),
            reasoning_redacted: false,
            draft,
            batch_label: None,
            state: DecisionState::Open,
            stale_reason: None,
            answered: None,
            outcome: None,
            ended_at: None,
        }
    }

    fn draft(event: ReviewEvent, body: &str) -> ReviewDraft {
        ReviewDraft {
            event,
            body: body.into(),
            comments: vec![InlineComment {
                path: "src/a.rs".into(),
                line: 3,
                side: Side::Right,
                body: "nit".into(),
            }],
        }
    }

    #[test]
    fn the_card_digest_is_not_moved_by_state_auto_skip_or_answers() {
        let proj = Projection {
            is_protected: &never,
        };
        let mut d = decision(
            Recommendation::Approve,
            Some(draft(ReviewEvent::Approve, "ok")),
        );
        let before = device_card(&d, &proj).card_digest;
        d.auto_skip = Some(AutoSkip::LowConfidence);
        d.state = DecisionState::Posting;
        let after = device_card(&d, &proj);
        assert_eq!(after.card_digest, before);
        assert!(after.answers.is_empty());
    }
}
