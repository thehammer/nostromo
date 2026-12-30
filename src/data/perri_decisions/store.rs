//! The decision store: `<state_root>/perri-decisions.json`, mode 0600, written
//! atomically, read leniently.
//!
//! One `Mutex`. Every transition is a method that checks the current state
//! **under the lock**, writes the file, and only then changes memory and
//! returns: a failed write changes nothing and answers `save_failed`. So an
//! answer that moves a decision to `posting` is on disk before the engine sends
//! anything to GitHub, and [`DecisionStore::answer`] / [`DecisionStore::answer_auto`]
//! are the one first-answer-wins point.
//!
//! At most [`MAX_RECORDS`] records; ended records are pruned [`PRUNE_AFTER_DAYS`]
//! days after they ended, and only ended records ever make room: at the cap
//! with nothing ended, a proposal is refused (`Full`). A record read back that
//! does not validate is dropped (one warning with the counts), except one that
//! was `posting`: it may have a POST behind it, so it is **quarantined** (kept
//! in the file as it was, never reconciled or posted). A file that does not
//! parse starts the store empty (its bytes are kept as a backup). Nothing here
//! logs a title, author, reasoning, draft or path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc::UnboundedSender, watch};

use super::post::PostEvent;
use super::{
    answers_offered, auto_answer, is_valid_record, random_id, valid_id, Answer, Answered,
    AnsweredBy, AnsweredByKind, AutoSkip, BatchLabel, Confidence, DecisionKind, DecisionPr,
    DecisionState, FindingCounts, NotPosted, PerriDecision, PerriDecisionWire, PostOutcome,
    PrResult, Recommendation, ReviewDraft, StaleReason,
};
use crate::data::perri_queue::PrQueueItem;
use crate::ipc::act::clock::ActClock;
use crate::ipc::protocol::ServerMsg;
use crate::mother::origin::{load_json_checked, write_private};

/// The file's name under the state root (beside `perri-verdicts.json`).
pub const FILE_NAME: &str = "perri-decisions.json";
/// The most records kept.
pub const MAX_RECORDS: usize = 200;
/// Ended records are pruned this long after they ended.
pub const PRUNE_AFTER_DAYS: i64 = 7;
/// Ended records stay in the operator app's list this long.
pub const LIST_ENDED_HOURS: i64 = 24;

/// The answer to `perri_decision_answer` (`perri_decision_answer_result`).
/// The posting outcome is not in it: it arrives as the decision's new state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum AnswerResult {
    /// The answer won: posting started, or Leave done.
    Accepted,
    /// Someone answered first.
    AnsweredElsewhere { by: AnsweredBy, answer: Answer },
    /// That answer is not in `answers_offered`.
    NotOffered,
    /// The decision went stale (its head moved or the PR left the queue).
    Stale,
    /// No such decision, or it has ended.
    NotOpen,
    /// Not the verified operator app (or no operator nonce).
    NotOperatorApp,
    /// The store could not be written: nothing changed.
    SaveFailed,
    /// A code this build does not know (a newer daemon's).
    #[serde(other)]
    Unknown,
}

impl AnswerResult {
    /// The wire code: closed, safe to log.
    pub fn code(&self) -> &'static str {
        match self {
            AnswerResult::Accepted => "accepted",
            AnswerResult::AnsweredElsewhere { .. } => "answered_elsewhere",
            AnswerResult::NotOffered => "not_offered",
            AnswerResult::Stale => "stale",
            AnswerResult::NotOpen => "not_open",
            AnswerResult::NotOperatorApp => "not_operator_app",
            AnswerResult::SaveFailed => "save_failed",
            AnswerResult::Unknown => "unknown",
        }
    }
}

/// The answer to [`DecisionStore::answer_auto`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AutoAnswerResult {
    /// Auto won with this (recommended) answer: the decision is `posting`.
    Accepted(Answer),
    /// `auto_answer` refused it; nothing changed (job 7a records the skip).
    Skipped(AutoSkip),
    /// A person answered first.
    AnsweredElsewhere {
        by: AnsweredBy,
        answer: Answer,
    },
    /// Not `open` (a `left` decision is never auto-posted), or unknown.
    NotOpen,
    Stale,
    SaveFailed,
}

/// A device's signed answer, as the satellite's executor hands it to
/// [`DecisionStore::answer_from_device`] after every check it could make
/// without the record.
#[derive(Debug, Clone, Copy)]
pub struct DeviceAnswer<'a> {
    pub id: &'a str,
    pub nonce: &'a str,
    pub card_digest: &'a str,
    pub review_digest: &'a str,
    pub answer: Answer,
    /// `proof.created_at_ms`: when the device signed it.
    pub signed_at_ms: u64,
    /// The device's name on this Mac.
    pub device_name: &'a str,
}

/// What [`DecisionStore::answer_from_device`] decided, from the record itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceAnswerResult {
    /// The answer won: `leave` is done, a posting answer is `posting`.
    Accepted,
    /// Someone answered first.
    AnsweredElsewhere {
        by: AnsweredBy,
        answer: Answer,
    },
    /// No such decision, or it is not open (left, ended without an answer).
    NotOpen,
    /// The PR moved or left the queue.
    Stale,
    /// Signed more than 10 s before the decision was (last) offered.
    ClockSkew,
    /// The nonce, the card digest or the review digest is not the current
    /// offer's.
    Changed,
    /// Not an answer a device may give this decision now.
    NotAnswerable,
    SaveFailed,
}

/// How far before a decision's `offered_at_ms` a device's signature may be
/// dated (the phone's clock may be behind this Mac's).
pub const DEVICE_SIGNED_BEFORE_OFFER_MS: u64 = 10_000;

/// A refused transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransitionError {
    NotFound,
    WrongState(DecisionState),
    SaveFailed,
}

/// Why a proposal was not recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposeError {
    /// Another `open`, `posting` or `left` decision covers one of its PRs at
    /// the same head: its id.
    Duplicate(String),
    /// The record does not validate.
    Invalid,
    /// The store holds [`MAX_RECORDS`] records and none of them has ended:
    /// nothing live is ever dropped to make room.
    Full,
    SaveFailed,
}

/// What a proposal carries once validated (the daemon filled the PR facts).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDecision {
    pub run_id: Option<String>,
    pub kind: DecisionKind,
    pub prs: Vec<DecisionPr>,
    pub recommendation: Recommendation,
    pub confidence: Confidence,
    pub checks_incomplete: bool,
    pub denied_commands: u32,
    pub draft_secret: bool,
    pub counts: FindingCounts,
    pub reasoning: String,
    pub reasoning_redacted: bool,
    pub draft: Option<ReviewDraft>,
    pub batch_label: Option<BatchLabel>,
}

/// How the engine ends a `posting` decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finish {
    /// Every PR got its review (or, in a batch, some had one already).
    Posted {
        review_ids: Vec<u64>,
        digests: Vec<String>,
        per_pr: Vec<(u64, PrResult)>,
    },
    /// Not posted. `github_unreachable`, `rate_limited` and `identity_changed`
    /// with nothing posted re-offer the decision (`open`, new nonce and
    /// `offered_at_ms`); every other case is terminal.
    NotPosted {
        reason: NotPosted,
        review_ids: Vec<u64>,
        digests: Vec<String>,
        per_pr: Vec<(u64, PrResult)>,
    },
    /// The operator's own review on the head was already on GitHub.
    AnsweredOnGithub {
        answer: Answer,
        per_pr: Vec<(u64, PrResult)>,
    },
    /// An auto trigger refused before any POST (`ci_not_green`, `turned_off`,
    /// `already_reviewed`): back to `open` with the skip, a new nonce and
    /// `offered_at_ms`.
    AutoRefused(AutoSkip),
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    /// Each record is validated on its own, so one bad entry costs only itself.
    #[serde(default)]
    records: Vec<serde_json::Value>,
    /// `posting` records that did not validate, kept exactly as read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    quarantined: Vec<serde_json::Value>,
}

type FollowerTx = UnboundedSender<ServerMsg>;

/// Perri's decisions. Share it behind an `Arc`.
pub struct DecisionStore {
    path: Option<PathBuf>,
    /// This host's name: `by.name` for `github` and `auto`.
    host: String,
    records: Mutex<Vec<PerriDecision>>,
    /// See [`File::quarantined`]: written back with every save.
    quarantined: Vec<serde_json::Value>,
    clock: ActClock,
    fail_writes: AtomicBool,
    changed: watch::Sender<u64>,
    events: broadcast::Sender<PostEvent>,
    followers: Mutex<HashMap<String, FollowerTx>>,
}

impl DecisionStore {
    fn build(
        path: Option<PathBuf>,
        host: String,
        records: Vec<PerriDecision>,
        quarantined: Vec<serde_json::Value>,
    ) -> Self {
        let (changed, _) = watch::channel(0);
        let (events, _) = broadcast::channel(64);
        DecisionStore {
            path,
            host,
            records: Mutex::new(records),
            quarantined,
            clock: ActClock::default(),
            fail_writes: AtomicBool::new(false),
            changed,
            events,
            followers: Mutex::new(HashMap::new()),
        }
    }

    /// A store that is never written to disk.
    pub fn in_memory(host: &str) -> Self {
        Self::build(None, host.to_string(), Vec::new(), Vec::new())
    }

    /// The store under `state_root`. A missing or corrupt file starts empty.
    pub fn open(state_root: &Path, host: &str) -> Self {
        let path = state_root.join(FILE_NAME);
        let (file, _) = load_json_checked::<File>(&path);
        let mut quarantined = file.quarantined;
        let mut records: Vec<PerriDecision> = Vec::with_capacity(file.records.len());
        let mut seen = std::collections::HashSet::new();
        let mut dropped = 0usize;
        let mut newly_quarantined = 0usize;
        for v in file.records {
            let rec = serde_json::from_value::<PerriDecision>(v.clone())
                .ok()
                .filter(is_valid_record)
                // One record per id: the first wins.
                .filter(|r| seen.insert(r.id.clone()));
            match rec {
                Some(r) => records.push(r),
                None => {
                    dropped += 1;
                    if v.get("state").and_then(|s| s.as_str()) == Some("posting") {
                        newly_quarantined += 1;
                        quarantined.push(v);
                    }
                }
            }
        }
        if dropped > 0 {
            tracing::warn!(
                dropped,
                quarantined = newly_quarantined,
                "perri decisions: records that do not validate were dropped on load"
            );
        }
        records.sort_by_key(|r| r.created_at);
        prune(&mut records, Utc::now());
        Self::build(Some(path), host.to_string(), records, quarantined)
    }

    /// How many records read back were `posting` but did not validate: kept
    /// aside in the file (never dropped), never reconciled or posted.
    pub fn quarantined_count(&self) -> usize {
        self.quarantined.len()
    }

    /// This host's name.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Make every later write fail (tests of `save_failed`).
    #[doc(hidden)]
    pub fn fail_writes_for_test(&self, fail: bool) {
        self.fail_writes.store(fail, Ordering::SeqCst);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<PerriDecision>> {
        self.records.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn persist(&self, records: &[PerriDecision]) -> std::io::Result<()> {
        if self.fail_writes.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("writes disabled"));
        }
        let Some(path) = &self.path else {
            return Ok(());
        };
        let file = File {
            records: records
                .iter()
                .filter_map(|r| serde_json::to_value(r).ok())
                .collect(),
            quarantined: self.quarantined.clone(),
        };
        write_private(path, &file)
    }

    /// Run `f` on a copy of the records under the lock. `Ok(r)`: write the copy
    /// and, if that worked, keep it and tell the followers; `Err(r)`: refused,
    /// nothing changes. A failed write keeps memory as it was and answers
    /// `save_failed()`.
    fn apply<R>(
        &self,
        f: impl FnOnce(&mut Vec<PerriDecision>) -> Result<R, R>,
        save_failed: impl FnOnce() -> R,
    ) -> R {
        let mut guard = self.lock();
        let mut next = guard.clone();
        let r = match f(&mut next) {
            Ok(r) => r,
            Err(r) => return r,
        };
        prune(&mut next, Utc::now());
        if self.persist(&next).is_err() {
            tracing::warn!("perri decisions could not be written: nothing changed");
            return save_failed();
        }
        *guard = next;
        drop(guard);
        self.notify();
        r
    }

    /// A stamp for `offered_at_ms`: the steady wall clock, and always later
    /// than `previous` (a re-offer is never stamped at or before the offer it
    /// replaces).
    fn offer_stamp(&self, previous: Option<i64>) -> i64 {
        let now = self.clock.steady_wall_ms() as i64;
        previous.map_or(now, |p| now.max(p + 1))
    }

    // ── reads ─────────────────────────────────────────────────────────────────

    /// The record, if any.
    pub fn get(&self, id: &str) -> Option<PerriDecision> {
        self.lock().iter().find(|d| d.id == id).cloned()
    }

    /// Every record, oldest first.
    pub fn list(&self) -> Vec<PerriDecision> {
        self.lock().clone()
    }

    /// The ids of the decisions in `posting`.
    pub fn posting_ids(&self) -> Vec<String> {
        self.lock()
            .iter()
            .filter(|d| d.state == DecisionState::Posting)
            .map(|d| d.id.clone())
            .collect()
    }

    /// What the operator app is sent: `open`, `posting` and `left`, and the
    /// last [`LIST_ENDED_HOURS`] hours of ended ones.
    pub fn wire_list(&self) -> Vec<PerriDecisionWire> {
        let since = Utc::now() - Duration::hours(LIST_ENDED_HOURS);
        self.lock()
            .iter()
            .filter(|d| !d.state.is_ended() || d.ended_at.unwrap_or(d.created_at) >= since)
            .map(PerriDecisionWire::from)
            .collect()
    }

    /// The `perri_decisions` frame.
    pub fn frame(&self, request_id: Option<String>) -> ServerMsg {
        ServerMsg::PerriDecisions {
            request_id,
            decisions: self.wire_list(),
        }
    }

    /// A signal that moves on every change (job 4 follows it).
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// Every engine outcome, as it happens (job 7a's audit and rate limit).
    pub fn subscribe_events(&self) -> broadcast::Receiver<PostEvent> {
        self.events.subscribe()
    }

    pub(super) fn emit(&self, event: PostEvent) {
        let _ = self.events.send(event);
    }

    /// An operator-app connection follows the list from now on.
    pub fn follow(&self, conn_key: &str, tx: &FollowerTx) {
        self.followers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(conn_key.to_string(), tx.clone());
    }

    fn notify(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
        let mut followers = self.followers.lock().unwrap_or_else(|e| e.into_inner());
        if followers.is_empty() {
            return;
        }
        let frame = self.frame(None);
        followers.retain(|_, tx| tx.send(frame.clone()).is_ok());
    }

    // ── transitions ───────────────────────────────────────────────────────────

    /// Record a validated proposal: `open`, or `left` for `skip`, with a new
    /// id, nonce and `offered_at_ms`.
    // `apply`'s closure hands the whole outcome back on both arms.
    #[allow(clippy::result_large_err)]
    pub fn propose(&self, new: NewDecision) -> Result<PerriDecision, ProposeError> {
        let offered_at_ms = self.offer_stamp(None);
        self.apply(
            |records| {
                if let Some(existing) = records.iter().find(|d| {
                    matches!(
                        d.state,
                        DecisionState::Open | DecisionState::Posting | DecisionState::Left
                    ) && d
                        .prs
                        .iter()
                        .any(|p| new.prs.iter().any(|q| same_head(p, q)))
                }) {
                    return Err(Err(ProposeError::Duplicate(existing.id.clone())));
                }
                // A quarantined `posting` record may have a POST behind it.
                if let Some(q) = self
                    .quarantined
                    .iter()
                    .find(|q| quarantined_covers(q, &new.prs))
                {
                    let id = q.get("id").and_then(|v| v.as_str()).filter(|s| valid_id(s));
                    return Err(Err(ProposeError::Duplicate(
                        id.unwrap_or_default().to_string(),
                    )));
                }
                if records.len() >= MAX_RECORDS && !records.iter().any(|d| d.state.is_ended()) {
                    return Err(Err(ProposeError::Full));
                }
                let mut id = random_id();
                while records.iter().any(|d| d.id == id) {
                    id = random_id();
                }
                let state = if new.recommendation == Recommendation::Skip {
                    DecisionState::Left
                } else {
                    DecisionState::Open
                };
                let rec = PerriDecision {
                    id,
                    nonce: random_id(),
                    offered_at_ms,
                    created_at: Utc::now(),
                    run_id: new.run_id.clone(),
                    kind: new.kind,
                    prs: new.prs.clone(),
                    recommendation: new.recommendation,
                    confidence: new.confidence,
                    checks_incomplete: new.checks_incomplete,
                    denied_commands: new.denied_commands,
                    draft_secret: new.draft_secret,
                    auto_skip: None,
                    counts: new.counts,
                    reasoning: new.reasoning.clone(),
                    reasoning_redacted: new.reasoning_redacted,
                    draft: new.draft.clone(),
                    batch_label: new.batch_label,
                    state,
                    stale_reason: None,
                    answered: None,
                    outcome: None,
                    ended_at: None,
                };
                if !is_valid_record(&rec) {
                    return Err(Err(ProposeError::Invalid));
                }
                records.push(rec.clone());
                Ok(Ok(rec))
            },
            || Err(ProposeError::SaveFailed),
        )
    }

    /// A person's answer: the one first-answer-wins point (with
    /// [`Self::answer_auto`]). Allowed from `open` (any surface) and `left`
    /// (the Mac only). `leave` moves to `left`; `approve` / `request_changes`
    /// move to `posting` with `answered`, written before any GitHub request.
    pub fn answer(&self, id: &str, answer: Answer, by: AnsweredBy) -> AnswerResult {
        self.apply(
            |records| {
                let Some(d) = records.iter_mut().find(|d| d.id == id) else {
                    return Err(AnswerResult::NotOpen);
                };
                if let Some(refusal) = closed_to_answers(d) {
                    return Err(refusal);
                }
                if d.state == DecisionState::Left && by.kind != AnsweredByKind::Mac {
                    return Err(AnswerResult::NotOpen);
                }
                if !answers_offered(d).contains(&answer) {
                    return Err(AnswerResult::NotOffered);
                }
                if answer == Answer::Leave {
                    d.state = DecisionState::Left;
                    return Ok(AnswerResult::Accepted);
                }
                d.state = DecisionState::Posting;
                d.answered = Some(Answered {
                    by: by.clone(),
                    answer,
                    at: Utc::now(),
                    grant_id: None,
                });
                d.outcome = None;
                Ok(AnswerResult::Accepted)
            },
            || AnswerResult::SaveFailed,
        )
    }

    /// A device's signed answer: the same lock and first-answer-wins point as
    /// [`Self::answer`], deciding everything that depends on the record from the
    /// record as it is held now, in this order: not open (answered by someone
    /// else, stale, or not open), signed before the offer (`clock_skew`), the
    /// nonce and both digests against the card this Mac would send now and the
    /// review `answer` would post (`changed`), an answer a device may not give
    /// (`not_answerable`); then the transition, with `by = device`.
    pub fn answer_from_device(
        &self,
        req: &DeviceAnswer<'_>,
        proj: &super::device::Projection<'_>,
    ) -> DeviceAnswerResult {
        use super::device::{device_answers, device_card, review_digest_for};
        self.apply(
            |records| {
                let Some(d) = records.iter_mut().find(|d| d.id == req.id) else {
                    return Err(DeviceAnswerResult::NotOpen);
                };
                match d.state {
                    DecisionState::Open => {}
                    DecisionState::Stale => return Err(DeviceAnswerResult::Stale),
                    _ => {
                        return Err(match &d.answered {
                            Some(a) if d.state != DecisionState::Left => {
                                DeviceAnswerResult::AnsweredElsewhere {
                                    by: a.by.clone(),
                                    answer: a.answer,
                                }
                            }
                            _ => DeviceAnswerResult::NotOpen,
                        })
                    }
                }
                let offered = u64::try_from(d.offered_at_ms).unwrap_or(0);
                if req
                    .signed_at_ms
                    .saturating_add(DEVICE_SIGNED_BEFORE_OFFER_MS)
                    < offered
                {
                    return Err(DeviceAnswerResult::ClockSkew);
                }
                let card = device_card(d, proj);
                if req.nonce != d.nonce || req.card_digest != card.card_digest {
                    return Err(DeviceAnswerResult::Changed);
                }
                // An answer the table does not offer posts nothing a digest could
                // name: it is judged by the answer rule below.
                if let Some(expected) = review_digest_for(d, req.answer) {
                    if req.review_digest != expected {
                        return Err(DeviceAnswerResult::Changed);
                    }
                }
                if !device_answers(d, proj).contains(&req.answer) {
                    return Err(DeviceAnswerResult::NotAnswerable);
                }
                if req.answer == Answer::Leave {
                    d.state = DecisionState::Left;
                    return Ok(DeviceAnswerResult::Accepted);
                }
                d.state = DecisionState::Posting;
                d.answered = Some(Answered {
                    by: AnsweredBy {
                        kind: AnsweredByKind::Device,
                        name: req.device_name.to_string(),
                    },
                    answer: req.answer,
                    at: Utc::now(),
                    grant_id: None,
                });
                d.outcome = None;
                Ok(DeviceAnswerResult::Accepted)
            },
            || DeviceAnswerResult::SaveFailed,
        )
    }

    /// Auto mode's answer: the same lock and first-answer-wins point as
    /// [`Self::answer`], from `open` only (never `left`). The answer is
    /// `auto_answer`'s; a refusal changes nothing. Refused (`already_reviewed`)
    /// when another record says one of its PRs has its review at that head: the
    /// list GitHub gives the engine may lag behind a post.
    pub fn answer_auto(&self, id: &str, grant_id: &str) -> AutoAnswerResult {
        let host = self.host.clone();
        self.apply(
            |records| {
                let Some(at) = records.iter().position(|d| d.id == id) else {
                    return Err(AutoAnswerResult::NotOpen);
                };
                let reviewed = records[at].prs.iter().any(|pr| {
                    records
                        .iter()
                        .any(|d| d.id != id && may_have_reviewed(d, pr))
                });
                let d = &mut records[at];
                match closed_to_answers(d) {
                    Some(AnswerResult::Stale) => return Err(AutoAnswerResult::Stale),
                    Some(AnswerResult::AnsweredElsewhere { by, answer }) => {
                        return Err(AutoAnswerResult::AnsweredElsewhere { by, answer })
                    }
                    Some(_) => return Err(AutoAnswerResult::NotOpen),
                    None => {}
                }
                if d.state != DecisionState::Open {
                    return Err(AutoAnswerResult::NotOpen);
                }
                let answer = match auto_answer(d) {
                    Ok(a) => a,
                    Err(skip) => return Err(AutoAnswerResult::Skipped(skip)),
                };
                if reviewed {
                    return Err(AutoAnswerResult::Skipped(AutoSkip::AlreadyReviewed));
                }
                d.state = DecisionState::Posting;
                d.answered = Some(Answered {
                    by: AnsweredBy {
                        kind: AnsweredByKind::Auto,
                        name: host,
                    },
                    answer,
                    at: Utc::now(),
                    grant_id: Some(grant_id.to_string()),
                });
                d.outcome = None;
                Ok(AutoAnswerResult::Accepted(answer))
            },
            || AutoAnswerResult::SaveFailed,
        )
    }

    /// Why auto mode did not post it, from `open` only. The state and nonce
    /// stay; a person can still answer. Overwrites an earlier reason.
    pub fn set_auto_skip(&self, id: &str, reason: AutoSkip) -> Result<(), TransitionError> {
        self.apply(
            |records| {
                let d = find(records, id)?;
                if d.state != DecisionState::Open {
                    return Err(Err(TransitionError::WrongState(d.state)));
                }
                d.auto_skip = Some(reason);
                Ok(Ok(()))
            },
            || Err(TransitionError::SaveFailed),
        )
    }

    /// The engine ends a `posting` decision (from `posting` only).
    // `apply`'s closure hands the whole outcome back on both arms.
    #[allow(clippy::result_large_err)]
    pub fn finish(&self, id: &str, how: Finish) -> Result<PerriDecision, TransitionError> {
        let host = self.host.clone();
        let previous = self.get(id).map(|d| d.offered_at_ms);
        let stamp = self.offer_stamp(previous);
        self.apply(
            |records| {
                let d = find(records, id)?;
                if d.state != DecisionState::Posting {
                    return Err(Err(TransitionError::WrongState(d.state)));
                }
                let now = Utc::now();
                match how {
                    Finish::Posted {
                        review_ids,
                        digests,
                        per_pr,
                    } => {
                        d.state = DecisionState::Posted;
                        d.outcome = Some(PostOutcome {
                            reason: None,
                            review_ids,
                            posted_digests: digests,
                            per_pr,
                        });
                        d.ended_at = Some(now);
                    }
                    Finish::NotPosted {
                        reason,
                        review_ids,
                        digests,
                        per_pr,
                    } => {
                        let outcome = PostOutcome {
                            reason: Some(reason),
                            review_ids,
                            posted_digests: digests,
                            per_pr,
                        };
                        let transient = matches!(
                            reason,
                            NotPosted::GithubUnreachable
                                | NotPosted::RateLimited
                                | NotPosted::IdentityChanged
                        );
                        if transient && outcome.review_ids.is_empty() {
                            reoffer(d, stamp);
                        } else {
                            d.state = DecisionState::NotPosted;
                            d.ended_at = Some(now);
                        }
                        d.outcome = Some(outcome);
                    }
                    Finish::AnsweredOnGithub { answer, per_pr } => {
                        end_on_github(d, &host, answer, now);
                        if !per_pr.is_empty() {
                            d.outcome = Some(PostOutcome {
                                per_pr,
                                ..PostOutcome::default()
                            });
                        }
                    }
                    Finish::AutoRefused(skip) => {
                        reoffer(d, stamp);
                        d.auto_skip = Some(skip);
                    }
                }
                Ok(Ok(d.clone()))
            },
            || Err(TransitionError::SaveFailed),
        )
    }

    /// The engine could not tell whether a POST reached GitHub: the decision
    /// stays `posting` (never re-offered blindly) with `outcome` (its reason
    /// and the reviews already posted) recorded until a reconcile read ends
    /// it. From `posting` only.
    pub fn hold_posting(&self, id: &str, outcome: PostOutcome) -> Result<(), TransitionError> {
        self.apply(
            |records| {
                let d = find(records, id)?;
                if d.state != DecisionState::Posting {
                    return Err(Err(TransitionError::WrongState(d.state)));
                }
                d.outcome = Some(outcome);
                Ok(Ok(()))
            },
            || Err(TransitionError::SaveFailed),
        )
    }

    /// The queue observer: from `open` or `left` only.
    pub fn stale(&self, id: &str, reason: StaleReason) -> Result<(), TransitionError> {
        self.apply(
            |records| {
                let d = find(records, id)?;
                if !matches!(d.state, DecisionState::Open | DecisionState::Left) {
                    return Err(Err(TransitionError::WrongState(d.state)));
                }
                mark_stale(d, reason, Utc::now());
                Ok(Ok(()))
            },
            || Err(TransitionError::SaveFailed),
        )
    }

    /// The operator's own review on the head is on GitHub: from `open`, `left`
    /// or `posting` (the engine's reconcile).
    pub fn answered_on_github(&self, id: &str, answer: Answer) -> Result<(), TransitionError> {
        let host = self.host.clone();
        self.apply(
            |records| {
                let d = find(records, id)?;
                if !matches!(
                    d.state,
                    DecisionState::Open | DecisionState::Left | DecisionState::Posting
                ) {
                    return Err(Err(TransitionError::WrongState(d.state)));
                }
                end_on_github(d, &host, answer, Utc::now());
                Ok(Ok(()))
            },
            || Err(TransitionError::SaveFailed),
        )
    }

    /// A queue snapshot was published: a decision whose PR's head moved, or
    /// whose PR left the queue, goes stale (a batch when any member does).
    /// Call it only for a snapshot that fetched. Returns how many went stale.
    pub fn observe_queue(&self, items: &[PrQueueItem]) -> usize {
        let reasons: Vec<(String, StaleReason)> = self
            .lock()
            .iter()
            .filter(|d| matches!(d.state, DecisionState::Open | DecisionState::Left))
            .filter_map(|d| {
                d.prs
                    .iter()
                    .find_map(|p| stale_reason(p, items))
                    .map(|r| (d.id.clone(), r))
            })
            .collect();
        if reasons.is_empty() {
            return 0;
        }
        self.apply(
            |records| {
                let now = Utc::now();
                let mut n = 0;
                for (id, reason) in &reasons {
                    if let Some(d) = records
                        .iter_mut()
                        .find(|d| d.id == *id)
                        .filter(|d| matches!(d.state, DecisionState::Open | DecisionState::Left))
                    {
                        mark_stale(d, *reason, now);
                        n += 1;
                    }
                }
                if n == 0 {
                    Err(0)
                } else {
                    Ok(n)
                }
            },
            || 0,
        )
    }
}

/// The record `id`, or the `NotFound` refusal in the shape `apply` takes.
fn find<'a, T>(
    records: &'a mut [PerriDecision],
    id: &str,
) -> Result<&'a mut PerriDecision, Result<T, TransitionError>> {
    records
        .iter_mut()
        .find(|d| d.id == id)
        .ok_or(Err(TransitionError::NotFound))
}

/// The refusal for an answer to a decision in a state no answer may change;
/// `None` for `open` and `left`.
fn closed_to_answers(d: &PerriDecision) -> Option<AnswerResult> {
    match d.state {
        DecisionState::Open | DecisionState::Left => None,
        DecisionState::Stale => Some(AnswerResult::Stale),
        _ => Some(match &d.answered {
            Some(a) => AnswerResult::AnsweredElsewhere {
                by: a.by.clone(),
                answer: a.answer,
            },
            None => AnswerResult::NotOpen,
        }),
    }
}

/// Back to `open`, answerable again: a new nonce and `offered_at_ms`, so a
/// signature made for the earlier offer cannot be replayed.
fn reoffer(d: &mut PerriDecision, stamp: i64) {
    d.state = DecisionState::Open;
    d.answered = None;
    d.nonce = random_id();
    d.offered_at_ms = stamp;
}

fn mark_stale(d: &mut PerriDecision, reason: StaleReason, now: DateTime<Utc>) {
    d.state = DecisionState::Stale;
    d.stale_reason = Some(reason);
    d.ended_at = Some(now);
}

fn end_on_github(d: &mut PerriDecision, host: &str, answer: Answer, now: DateTime<Utc>) {
    d.state = DecisionState::AnsweredOnGithub;
    d.answered = Some(Answered {
        by: AnsweredBy {
            kind: AnsweredByKind::Github,
            name: host.to_string(),
        },
        answer,
        at: now,
        grant_id: None,
    });
    d.ended_at = Some(now);
}

/// The same PR at the same head?
fn same_head(p: &DecisionPr, q: &DecisionPr) -> bool {
    p.number == q.number && p.head_sha == q.head_sha && p.repo.eq_ignore_ascii_case(&q.repo)
}

/// Does `d` say `pr` has, or may have, a review of the operator's at its head:
/// one this daemon posted (whoever answered), one it cannot tell the fate of, or
/// one it found on GitHub?
fn may_have_reviewed(d: &PerriDecision, pr: &DecisionPr) -> bool {
    let Some(i) = d.prs.iter().position(|p| same_head(p, pr)) else {
        return false;
    };
    match d.state {
        DecisionState::Posting | DecisionState::Posted | DecisionState::AnsweredOnGithub => true,
        DecisionState::NotPosted => d.outcome.as_ref().is_some_and(|o| {
            // A batch says it per PR, in order; a single by its reason.
            let result = match o.per_pr.get(i) {
                Some((_, r)) => Some(*r),
                None => o.reason.map(PrResult::from),
            };
            matches!(
                result,
                Some(PrResult::Posted | PrResult::AnsweredOnGithub | PrResult::OutcomeUnknown)
            )
        }),
        _ => false,
    }
}

/// Does a quarantined record (raw JSON, read as far as it goes) cover one of
/// `prs` at the same head?
fn quarantined_covers(q: &serde_json::Value, prs: &[DecisionPr]) -> bool {
    let Some(members) = q.get("prs").and_then(|v| v.as_array()) else {
        return false;
    };
    members.iter().any(|m| {
        let field = |k: &str| m.get(k).and_then(|v| v.as_str());
        prs.iter().any(|p| {
            m.get("number").and_then(|v| v.as_u64()) == Some(p.number)
                && field("head_sha").is_some_and(|h| h.eq_ignore_ascii_case(&p.head_sha))
                && field("repo").is_some_and(|r| r.eq_ignore_ascii_case(&p.repo))
        })
    })
}

/// Is this PR stale against the queue's actionable rows?
fn stale_reason(p: &DecisionPr, items: &[PrQueueItem]) -> Option<StaleReason> {
    match items
        .iter()
        .find(|i| i.number == p.number && i.repo.eq_ignore_ascii_case(&p.repo))
    {
        None => Some(StaleReason::LeftQueue),
        // An item whose head the queue could not resolve says nothing.
        Some(i) if !i.head_sha.is_empty() && !i.head_sha.eq_ignore_ascii_case(&p.head_sha) => {
            Some(StaleReason::HeadMoved)
        }
        Some(_) => None,
    }
}

/// Drop ended records [`PRUNE_AFTER_DAYS`] after they ended, then the oldest
/// ended ones beyond [`MAX_RECORDS`]. A record that has not ended (`open`,
/// `posting`, `left`) is never dropped; `propose` refuses at the cap instead.
fn prune(records: &mut Vec<PerriDecision>, now: DateTime<Utc>) {
    let cutoff = now - Duration::days(PRUNE_AFTER_DAYS);
    records.retain(|d| !d.state.is_ended() || d.ended_at.unwrap_or(d.created_at) >= cutoff);
    while records.len() > MAX_RECORDS {
        let Some(at) = records.iter().position(|d| d.state.is_ended()) else {
            break;
        };
        records.remove(at);
    }
}
