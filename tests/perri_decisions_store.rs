//! Perri's review decisions, the store and the pure rules (no network):
//! the transition table, persistence (`perri-decisions.json`: 0600, lenient
//! load, pruning, the 200 cap), `save_failed`, the mapping table
//! (`answers_offered` / `review_for`, decision P2), auto mode's
//! decision-level rules (`auto_answer`), the queue observer, the operator
//! wire, and the `review_digest` golden vectors.
//!
//! The digest goldens are `tests/fixtures/act/perri-review-digest-*.json`.
//! Each digest is checked here against bytes written out by hand from the
//! contract (`src/data/perri_decisions/digest.rs`), independently of the
//! daemon. Regenerate with
//! `UPDATE_GOLDEN=1 cargo test --test perri_decisions_store`.

use std::collections::HashSet;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{Duration, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use nostromo::data::perri_decisions::digest::{digest_bytes, leave_digest, review_digest};
use nostromo::data::perri_decisions::post::mac;
use nostromo::data::perri_decisions::store::{
    AnswerResult, AutoAnswerResult, DecisionStore, Finish, NewDecision, ProposeError,
    TransitionError, FILE_NAME, MAX_RECORDS,
};
use nostromo::data::perri_decisions::{
    answers_offered, auto_answer, random_id, review_for, Answer, AnsweredBy, AnsweredByKind,
    AutoSkip, BatchLabel, Confidence, DecisionKind, DecisionPr, DecisionState, FindingCounts,
    InlineComment, NotPosted, PerriDecision, PerriDecisionWire, PostedReview, PrResult,
    Recommendation, ReviewDraft, ReviewEvent, Side, StaleReason,
};
use nostromo::data::perri_queue::{CiState, PrQueueItem};

const HOST: &str = "nostromo-host";
const REPO: &str = "acme/web";

// ── builders ──────────────────────────────────────────────────────────────────

fn head(c: char) -> String {
    std::iter::repeat_n(c, 40).collect()
}

fn pr(repo: &str, number: u64, head_sha: &str) -> DecisionPr {
    DecisionPr {
        repo: repo.to_string(),
        number,
        head_sha: head_sha.to_string(),
        title: format!("Fix the thing #{number}"),
        author: "alice".to_string(),
        changed_lines: Some(12),
        ci: CiState::Success,
        protected: false,
    }
}

fn approve_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::Approve,
        body: "Looks good — two nits.".into(),
        comments: vec![
            InlineComment {
                path: "src/lib.rs".into(),
                line: 12,
                side: Side::Right,
                body: "Prefer `?` here.".into(),
            },
            InlineComment {
                path: "docs/café.md".into(),
                line: 3,
                side: Side::Left,
                body: "Typo: «recieve» → «receive».".into(),
            },
        ],
    }
}

fn comment_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::Approve,
        body: "One thought for later, not blocking.".into(),
        comments: vec![],
    }
}

fn rc_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::RequestChanges,
        body: "Please add a test for the empty list.\nIt panics today.".into(),
        comments: vec![InlineComment {
            path: "src/queue.rs".into(),
            line: 40,
            side: Side::Right,
            body: "This unwraps None.".into(),
        }],
    }
}

/// The draft the mapping table wants for a single decision's recommendation.
fn draft_for(rec: Recommendation) -> Option<ReviewDraft> {
    match rec {
        Recommendation::Approve => Some(approve_draft()),
        Recommendation::Comment => Some(comment_draft()),
        Recommendation::RequestChanges => Some(rc_draft()),
        _ => None,
    }
}

fn single(rec: Recommendation, p: DecisionPr) -> NewDecision {
    NewDecision {
        run_id: Some("run-1".into()),
        kind: DecisionKind::Single,
        prs: vec![p],
        recommendation: rec,
        confidence: Confidence::High,
        checks_incomplete: false,
        denied_commands: 0,
        draft_secret: false,
        counts: FindingCounts::default(),
        reasoning: "Small change with tests.".into(),
        reasoning_redacted: false,
        draft: draft_for(rec),
        batch_label: None,
    }
}

fn batch(prs: Vec<DecisionPr>) -> NewDecision {
    NewDecision {
        run_id: Some("run-1".into()),
        kind: DecisionKind::Batch,
        prs,
        recommendation: Recommendation::Approve,
        confidence: Confidence::High,
        checks_incomplete: false,
        denied_commands: 0,
        draft_secret: false,
        counts: FindingCounts::default(),
        reasoning: "Dependency bumps, CI green.".into(),
        reasoning_redacted: false,
        draft: None,
        batch_label: Some(BatchLabel::DependencyBumps),
    }
}

fn device() -> AnsweredBy {
    AnsweredBy {
        kind: AnsweredByKind::Device,
        name: "Rivera's iPhone".into(),
    }
}

fn by(kind: AnsweredByKind) -> AnsweredBy {
    match kind {
        AnsweredByKind::Mac => mac("desk-mac"),
        AnsweredByKind::Device => device(),
        other => panic!("no test answerer for {other:?}"),
    }
}

fn posted() -> Finish {
    Finish::Posted {
        review_ids: vec![501],
        digests: vec![review_digest(&PostedReview::bare_approval())],
        per_pr: vec![],
    }
}

fn not_posted(reason: NotPosted) -> Finish {
    Finish::NotPosted {
        reason,
        review_ids: vec![],
        digests: vec![],
        per_pr: vec![],
    }
}

fn item(repo: &str, number: u64, head_sha: &str) -> PrQueueItem {
    PrQueueItem {
        repo: repo.to_string(),
        number,
        head_sha: head_sha.to_string(),
        ..Default::default()
    }
}

fn file_of(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

fn read_file(dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(file_of(dir)).expect("the decisions file"))
        .expect("the decisions file is JSON")
}

fn write_file(dir: &Path, v: &Value) {
    std::fs::write(file_of(dir), serde_json::to_vec_pretty(v).unwrap()).unwrap();
}

/// A full record, built directly (the pure rules take one).
fn record(kind: DecisionKind, rec: Recommendation, state: DecisionState) -> PerriDecision {
    let (prs, draft, batch_label) = match kind {
        DecisionKind::Batch => (
            vec![pr(REPO, 1, &head('a')), pr(REPO, 2, &head('b'))],
            None,
            Some(BatchLabel::TrivialChanges),
        ),
        _ => (vec![pr(REPO, 7, &head('a'))], draft_for(rec), None),
    };
    PerriDecision {
        id: random_id(),
        nonce: random_id(),
        offered_at_ms: 1_766_000_000_000,
        created_at: Utc::now(),
        run_id: None,
        kind,
        prs,
        recommendation: rec,
        confidence: Confidence::High,
        checks_incomplete: false,
        denied_commands: 0,
        draft_secret: false,
        auto_skip: None,
        counts: FindingCounts::default(),
        reasoning: String::new(),
        reasoning_redacted: false,
        draft,
        batch_label,
        state,
        stale_reason: None,
        answered: None,
        outcome: None,
        ended_at: None,
    }
}

fn as_set(v: &[Answer]) -> HashSet<Answer> {
    v.iter().copied().collect()
}

// ── the transition table ──────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq)]
enum Ev {
    ProposeDuplicate,
    Answer(Answer, AnsweredByKind),
    AnswerAuto,
    SetAutoSkip,
    FinishPosted,
    FinishNotPostedTerminal,
    FinishUnreachable,
    FinishRateLimited,
    FinishRateLimitedAfterAPartialPost,
    FinishAnsweredOnGithub,
    FinishAutoRefused,
    Stale,
    AnsweredOnGithub,
}

const EVENTS: &[Ev] = &[
    Ev::ProposeDuplicate,
    Ev::Answer(Answer::Approve, AnsweredByKind::Mac),
    Ev::Answer(Answer::RequestChanges, AnsweredByKind::Mac),
    Ev::Answer(Answer::Leave, AnsweredByKind::Mac),
    Ev::Answer(Answer::Approve, AnsweredByKind::Device),
    Ev::Answer(Answer::RequestChanges, AnsweredByKind::Device),
    Ev::Answer(Answer::Leave, AnsweredByKind::Device),
    Ev::AnswerAuto,
    Ev::SetAutoSkip,
    Ev::FinishPosted,
    Ev::FinishNotPostedTerminal,
    Ev::FinishUnreachable,
    Ev::FinishRateLimited,
    Ev::FinishRateLimitedAfterAPartialPost,
    Ev::FinishAnsweredOnGithub,
    Ev::FinishAutoRefused,
    Ev::Stale,
    Ev::AnsweredOnGithub,
];

#[derive(Debug, Clone, PartialEq)]
enum Want {
    /// Allowed: the decision is now in this state.
    To(DecisionState),
    /// Allowed (propose): a second, new record.
    NewRecord,
    /// Refused with this code; the record is unchanged.
    Refused(&'static str),
}

/// The contract, written out independently: what each event does in each
/// state, for a single `request_changes` decision (it offers every answer).
fn want(s: DecisionState, ev: Ev) -> Want {
    use DecisionState::*;
    let wrong = Want::Refused("wrong_state");
    match ev {
        Ev::ProposeDuplicate => match s {
            Open | Posting | Left => Want::Refused("duplicate"),
            _ => Want::NewRecord,
        },
        Ev::Answer(a, kind) => match s {
            Open if a == Answer::Leave => Want::To(Left),
            Open => Want::To(Posting),
            Left if kind != AnsweredByKind::Mac => Want::Refused("not_open"),
            Left if a == Answer::Leave => Want::Refused("not_offered"),
            Left => Want::To(Posting),
            Stale => Want::Refused("stale"),
            // posting / posted / not_posted / answered_on_github: all answered.
            _ => Want::Refused("answered_elsewhere"),
        },
        Ev::AnswerAuto => match s {
            Open => Want::To(Posting),
            Left => Want::Refused("not_open"),
            Stale => Want::Refused("stale"),
            _ => Want::Refused("answered_elsewhere"),
        },
        Ev::SetAutoSkip => match s {
            Open => Want::To(Open),
            _ => wrong,
        },
        Ev::FinishPosted => match s {
            Posting => Want::To(Posted),
            _ => wrong,
        },
        Ev::FinishNotPostedTerminal | Ev::FinishRateLimitedAfterAPartialPost => match s {
            Posting => Want::To(NotPosted),
            _ => wrong,
        },
        Ev::FinishUnreachable | Ev::FinishRateLimited | Ev::FinishAutoRefused => match s {
            Posting => Want::To(Open),
            _ => wrong,
        },
        Ev::FinishAnsweredOnGithub => match s {
            Posting => Want::To(AnsweredOnGithub),
            _ => wrong,
        },
        Ev::Stale => match s {
            Open | Left => Want::To(Stale),
            _ => wrong,
        },
        Ev::AnsweredOnGithub => match s {
            Open | Left | Posting => Want::To(AnsweredOnGithub),
            _ => wrong,
        },
    }
}

fn template() -> NewDecision {
    single(Recommendation::RequestChanges, pr(REPO, 7, &head('a')))
}

/// A fresh store holding one decision in `state`; its id.
fn reach(state: DecisionState) -> (DecisionStore, String) {
    let store = DecisionStore::in_memory(HOST);
    let id = store.propose(template()).expect("propose").id;
    let ok = |r: AnswerResult| assert_eq!(r, AnswerResult::Accepted, "reaching {state:?}");
    match state {
        DecisionState::Open => {}
        DecisionState::Left => ok(store.answer(&id, Answer::Leave, mac("desk-mac"))),
        DecisionState::Posting => ok(store.answer(&id, Answer::Approve, mac("desk-mac"))),
        DecisionState::Posted => {
            ok(store.answer(&id, Answer::Approve, mac("desk-mac")));
            store.finish(&id, posted()).expect("finish posted");
        }
        DecisionState::NotPosted => {
            ok(store.answer(&id, Answer::Approve, mac("desk-mac")));
            store
                .finish(&id, not_posted(NotPosted::HeadMoved))
                .expect("finish not posted");
        }
        DecisionState::Stale => store.stale(&id, StaleReason::LeftQueue).expect("stale"),
        DecisionState::AnsweredOnGithub => store
            .answered_on_github(&id, Answer::Approve)
            .expect("answered on github"),
        other => panic!("cannot reach {other:?}"),
    }
    assert_eq!(store.get(&id).unwrap().state, state);
    (store, id)
}

fn transition_code(
    r: Result<impl Sized, TransitionError>,
    from: DecisionState,
) -> Option<&'static str> {
    match r {
        Ok(_) => None,
        Err(TransitionError::WrongState(s)) => {
            assert_eq!(s, from, "WrongState names the state it was in");
            Some("wrong_state")
        }
        Err(TransitionError::NotFound) => Some("not_found"),
        Err(TransitionError::SaveFailed) => Some("save_failed"),
    }
}

/// Run `ev` on the decision; `Some(code)` when refused.
fn run(store: &DecisionStore, id: &str, ev: Ev, from: DecisionState) -> Result<bool, &'static str> {
    let before = store.get(id).unwrap();
    let answered_elsewhere_names_the_winner = |by: &AnsweredBy, answer: Answer| {
        let a = before
            .answered
            .as_ref()
            .expect("answered_elsewhere only for an answered decision");
        assert_eq!(by, &a.by, "answered_elsewhere names who answered");
        assert_eq!(answer, a.answer, "answered_elsewhere names the answer");
    };
    let refused = |code: Option<&'static str>| match code {
        None => Ok(false),
        Some(c) => Err(c),
    };
    match ev {
        Ev::ProposeDuplicate => match store.propose(template()) {
            Ok(new) => {
                assert_ne!(new.id, id);
                Ok(true)
            }
            Err(ProposeError::Duplicate(existing)) => {
                assert_eq!(existing, id, "Duplicate names the existing decision");
                Err("duplicate")
            }
            Err(e) => panic!("{e:?}"),
        },
        Ev::Answer(a, kind) => match store.answer(id, a, by(kind)) {
            AnswerResult::Accepted => Ok(false),
            AnswerResult::AnsweredElsewhere { by, answer } => {
                answered_elsewhere_names_the_winner(&by, answer);
                Err("answered_elsewhere")
            }
            AnswerResult::NotOffered => Err("not_offered"),
            AnswerResult::Stale => Err("stale"),
            AnswerResult::NotOpen => Err("not_open"),
            other => panic!("{other:?}"),
        },
        Ev::AnswerAuto => match store.answer_auto(id, "grant-7") {
            AutoAnswerResult::Accepted(a) => {
                assert_eq!(a, Answer::RequestChanges, "auto answers the recommendation");
                Ok(false)
            }
            AutoAnswerResult::AnsweredElsewhere { by, answer } => {
                answered_elsewhere_names_the_winner(&by, answer);
                Err("answered_elsewhere")
            }
            AutoAnswerResult::NotOpen => Err("not_open"),
            AutoAnswerResult::Stale => Err("stale"),
            other => panic!("{other:?}"),
        },
        Ev::SetAutoSkip => refused(transition_code(
            store.set_auto_skip(id, AutoSkip::LowConfidence),
            from,
        )),
        Ev::FinishPosted => refused(transition_code(store.finish(id, posted()), from)),
        Ev::FinishNotPostedTerminal => refused(transition_code(
            store.finish(id, not_posted(NotPosted::HeadMoved)),
            from,
        )),
        Ev::FinishUnreachable => refused(transition_code(
            store.finish(id, not_posted(NotPosted::GithubUnreachable)),
            from,
        )),
        Ev::FinishRateLimited => refused(transition_code(
            store.finish(id, not_posted(NotPosted::RateLimited)),
            from,
        )),
        Ev::FinishRateLimitedAfterAPartialPost => refused(transition_code(
            store.finish(
                id,
                Finish::NotPosted {
                    reason: NotPosted::RateLimited,
                    review_ids: vec![501],
                    digests: vec![review_digest(&PostedReview::bare_approval())],
                    per_pr: vec![(7, PrResult::Posted)],
                },
            ),
            from,
        )),
        Ev::FinishAnsweredOnGithub => refused(transition_code(
            store.finish(
                id,
                Finish::AnsweredOnGithub {
                    answer: Answer::Approve,
                    per_pr: vec![],
                },
            ),
            from,
        )),
        Ev::FinishAutoRefused => refused(transition_code(
            store.finish(id, Finish::AutoRefused(AutoSkip::CiNotGreen)),
            from,
        )),
        Ev::Stale => refused(transition_code(
            store.stale(id, StaleReason::HeadMoved),
            from,
        )),
        Ev::AnsweredOnGithub => refused(transition_code(
            store.answered_on_github(id, Answer::RequestChanges),
            from,
        )),
    }
}

/// What an allowed transition must also have done to the record.
fn check_allowed(ev: Ev, before: &PerriDecision, after: &PerriDecision) {
    let ctx = format!("{:?} from {:?}", ev, before.state);
    if after.state.is_ended() {
        assert!(
            after.ended_at.is_some(),
            "{ctx}: an ended decision says when"
        );
    }
    match ev {
        Ev::Answer(a, kind) if a != Answer::Leave => {
            let ans = after.answered.as_ref().expect("answered recorded");
            assert_eq!(ans.answer, a, "{ctx}");
            assert_eq!(ans.by, by(kind), "{ctx}");
            assert_eq!(ans.grant_id, None, "{ctx}: a person's answer has no grant");
        }
        Ev::AnswerAuto => {
            let ans = after.answered.as_ref().expect("answered recorded");
            assert_eq!(
                ans.by,
                AnsweredBy {
                    kind: AnsweredByKind::Auto,
                    name: HOST.into()
                },
                "{ctx}: auto answers as this host"
            );
            assert_eq!(ans.answer, Answer::RequestChanges);
            assert_eq!(ans.grant_id.as_deref(), Some("grant-7"), "{ctx}");
        }
        Ev::SetAutoSkip => {
            assert_eq!(after.auto_skip, Some(AutoSkip::LowConfidence), "{ctx}");
            assert_eq!(after.nonce, before.nonce, "{ctx}: the nonce stays");
            assert_eq!(after.offered_at_ms, before.offered_at_ms, "{ctx}");
        }
        Ev::FinishPosted => {
            let o = after.outcome.as_ref().expect("outcome");
            assert_eq!(o.review_ids, vec![501]);
            assert_eq!(o.reason, None);
        }
        Ev::FinishNotPostedTerminal => {
            assert_eq!(
                after.outcome.as_ref().unwrap().reason,
                Some(NotPosted::HeadMoved)
            );
        }
        Ev::FinishRateLimitedAfterAPartialPost => {
            let o = after.outcome.as_ref().unwrap();
            assert_eq!(o.reason, Some(NotPosted::RateLimited));
            assert_eq!(
                o.review_ids,
                vec![501],
                "{ctx}: what was posted stays posted"
            );
        }
        Ev::FinishUnreachable | Ev::FinishRateLimited | Ev::FinishAutoRefused => {
            assert_ne!(
                after.nonce, before.nonce,
                "{ctx}: a re-offer has a new nonce"
            );
            assert!(
                after.offered_at_ms > before.offered_at_ms,
                "{ctx}: a re-offer is stamped strictly later"
            );
            assert_eq!(after.answered, None, "{ctx}: the answer is cleared");
            match ev {
                Ev::FinishUnreachable => assert_eq!(
                    after.outcome.as_ref().and_then(|o| o.reason),
                    Some(NotPosted::GithubUnreachable),
                    "{ctx}: the reason is kept"
                ),
                Ev::FinishRateLimited => assert_eq!(
                    after.outcome.as_ref().and_then(|o| o.reason),
                    Some(NotPosted::RateLimited),
                    "{ctx}: the reason is kept"
                ),
                _ => assert_eq!(after.auto_skip, Some(AutoSkip::CiNotGreen), "{ctx}"),
            }
        }
        Ev::FinishAnsweredOnGithub | Ev::AnsweredOnGithub => {
            let ans = after.answered.as_ref().unwrap();
            assert_eq!(
                ans.by,
                AnsweredBy {
                    kind: AnsweredByKind::Github,
                    name: HOST.into()
                },
                "{ctx}"
            );
        }
        Ev::Stale => assert_eq!(after.stale_reason, Some(StaleReason::HeadMoved), "{ctx}"),
        _ => {}
    }
}

#[test]
fn every_event_in_every_state_is_allowed_or_refused_as_the_table_says() {
    let mut failures = Vec::new();
    for &state in DecisionState::ALL {
        for &ev in EVENTS {
            let (store, id) = reach(state);
            let before = store.get(&id).unwrap();
            let got = run(&store, &id, ev, state);
            let after = store.get(&id).unwrap();
            let have = match got {
                Ok(true) => Want::NewRecord,
                Ok(false) => Want::To(after.state),
                Err(code) => Want::Refused(code),
            };
            let expected = want(state, ev);
            if have != expected {
                failures.push(format!(
                    "{state:?} + {ev:?}: want {expected:?}, have {have:?}"
                ));
                continue;
            }
            match expected {
                Want::Refused(_) | Want::NewRecord => {
                    assert_eq!(
                        after, before,
                        "{state:?} + {ev:?} must leave the record unchanged"
                    )
                }
                Want::To(_) => check_allowed(ev, &before, &after),
            }
        }
    }
    assert!(
        failures.is_empty(),
        "transition table mismatches:\n{}",
        failures.join("\n")
    );
}

#[test]
fn only_transient_reasons_with_nothing_posted_reoffer_every_other_reason_is_terminal() {
    for &reason in NotPosted::ALL {
        let (store, id) = reach(DecisionState::Posting);
        let before = store.get(&id).unwrap();
        store.finish(&id, not_posted(reason)).expect("finish");
        let after = store.get(&id).unwrap();
        // identity_changed refuses that attempt only: the decision is answerable again.
        let transient = matches!(
            reason,
            NotPosted::GithubUnreachable | NotPosted::RateLimited | NotPosted::IdentityChanged
        );
        if transient {
            assert_eq!(after.state, DecisionState::Open, "{reason:?} re-offers");
            assert_ne!(after.nonce, before.nonce);
            assert!(after.offered_at_ms > before.offered_at_ms);
            assert_eq!(
                after.outcome.unwrap().reason,
                Some(reason),
                "the reason is kept"
            );
        } else {
            assert_eq!(
                after.state,
                DecisionState::NotPosted,
                "{reason:?} is terminal"
            );
            assert_eq!(after.outcome.unwrap().reason, Some(reason));
            assert!(after.ended_at.is_some());
        }
    }
}

#[test]
fn a_proposal_is_open_with_a_fresh_id_and_nonce_and_skip_is_recorded_left() {
    let store = DecisionStore::in_memory(HOST);
    let a = store
        .propose(single(Recommendation::Approve, pr(REPO, 1, &head('a'))))
        .unwrap();
    let b = store
        .propose(single(Recommendation::Discuss, pr(REPO, 2, &head('b'))))
        .unwrap();
    let s = store
        .propose(single(Recommendation::Skip, pr(REPO, 3, &head('c'))))
        .unwrap();
    assert_eq!(a.state, DecisionState::Open);
    assert_eq!(b.state, DecisionState::Open);
    assert_eq!(
        s.state,
        DecisionState::Left,
        "skip is recorded left at once"
    );
    assert!(answers_offered(&s).is_empty(), "a skip offers nothing");
    let ids: HashSet<_> = [&a.id, &b.id, &s.id].into_iter().collect();
    let nonces: HashSet<_> = [&a.nonce, &b.nonce, &s.nonce].into_iter().collect();
    assert_eq!(ids.len(), 3);
    assert_eq!(nonces.len(), 3);
    for d in [&a, &b, &s] {
        assert_eq!(d.id.len(), 22);
        assert_eq!(d.nonce.len(), 22);
        assert!(d.offered_at_ms > 0);
        assert!(d.answered.is_none() && d.outcome.is_none() && d.ended_at.is_none());
    }
}

#[test]
fn a_duplicate_is_any_live_decision_covering_the_same_pr_at_the_same_head() {
    let store = DecisionStore::in_memory(HOST);
    let b = store
        .propose(batch(vec![
            pr(REPO, 1, &head('a')),
            pr(REPO, 2, &head('b')),
        ]))
        .unwrap();
    // A single for a batch member at the same head is a duplicate of the batch.
    assert_eq!(
        store.propose(single(Recommendation::Approve, pr(REPO, 2, &head('b')))),
        Err(ProposeError::Duplicate(b.id.clone()))
    );
    // The same PR at a new head is a new decision.
    assert!(store
        .propose(single(Recommendation::Approve, pr(REPO, 2, &head('c'))))
        .is_ok());
    // The same number in another repo is a new decision.
    assert!(store
        .propose(single(
            Recommendation::Approve,
            pr("acme/api", 1, &head('a'))
        ))
        .is_ok());
}

#[test]
fn a_proposal_that_breaks_the_mapping_table_is_refused_as_invalid() {
    let store = DecisionStore::in_memory(HOST);
    let p = || pr(REPO, 9, &head('9'));
    let mut cases: Vec<(&str, NewDecision)> = Vec::new();
    let mut n = single(Recommendation::Approve, p());
    n.draft = None;
    cases.push(("approve without a review", n));
    let mut n = single(Recommendation::Approve, p());
    n.draft = Some(rc_draft());
    cases.push(("approve with a request_changes event", n));
    let mut n = single(Recommendation::Comment, p());
    n.draft = Some(ReviewDraft {
        event: ReviewEvent::Approve,
        body: "   ".into(),
        comments: vec![],
    });
    cases.push(("comment with a blank body and no comments", n));
    let mut n = single(Recommendation::RequestChanges, p());
    n.draft = Some(ReviewDraft {
        event: ReviewEvent::RequestChanges,
        body: " \n".into(),
        comments: rc_draft().comments,
    });
    cases.push(("request_changes with a blank body", n));
    let mut n = single(Recommendation::Discuss, p());
    n.draft = Some(approve_draft());
    cases.push(("discuss with a review", n));
    let mut n = batch(vec![pr(REPO, 1, &head('a')), pr(REPO, 2, &head('b'))]);
    n.draft = Some(approve_draft());
    cases.push(("a batch with a review", n));
    let mut n = batch(vec![pr(REPO, 1, &head('a')), pr(REPO, 2, &head('b'))]);
    n.recommendation = Recommendation::RequestChanges;
    cases.push(("a batch that is not approve", n));
    for (what, n) in cases {
        assert_eq!(store.propose(n), Err(ProposeError::Invalid), "{what}");
    }
    assert!(store.list().is_empty());
}

#[test]
fn set_auto_skip_overwrites_the_reason_and_keeps_the_decision_answerable() {
    let store = DecisionStore::in_memory(HOST);
    let d = store
        .propose(single(Recommendation::Approve, pr(REPO, 1, &head('a'))))
        .unwrap();
    store.set_auto_skip(&d.id, AutoSkip::LowConfidence).unwrap();
    store
        .set_auto_skip(&d.id, AutoSkip::RepoNotAllowed)
        .unwrap();
    let after = store.get(&d.id).unwrap();
    assert_eq!(after.auto_skip, Some(AutoSkip::RepoNotAllowed));
    assert_eq!(after.state, DecisionState::Open);
    assert_eq!(after.nonce, d.nonce);
    assert_eq!(
        store.answer(&d.id, Answer::Approve, mac("desk-mac")),
        AnswerResult::Accepted
    );
}

#[test]
fn answer_auto_refuses_what_auto_answer_refuses_and_changes_nothing() {
    let store = DecisionStore::in_memory(HOST);
    let mut n = single(Recommendation::Approve, pr(REPO, 1, &head('a')));
    n.confidence = Confidence::Medium;
    let d = store.propose(n).unwrap();
    assert_eq!(
        store.answer_auto(&d.id, "grant-7"),
        AutoAnswerResult::Skipped(AutoSkip::LowConfidence)
    );
    assert_eq!(store.get(&d.id).unwrap(), d);
    let discuss = store
        .propose(single(Recommendation::Discuss, pr(REPO, 2, &head('b'))))
        .unwrap();
    assert_eq!(
        store.answer_auto(&discuss.id, "grant-7"),
        AutoAnswerResult::Skipped(AutoSkip::Recommendation)
    );
    assert_eq!(
        store.answer_auto("no-such-decision-id-00", "grant-7"),
        AutoAnswerResult::NotOpen
    );
}

#[test]
fn an_unknown_id_is_not_open() {
    let store = DecisionStore::in_memory(HOST);
    assert_eq!(
        store.answer(&random_id(), Answer::Approve, mac("desk-mac")),
        AnswerResult::NotOpen
    );
}

// ── persistence ───────────────────────────────────────────────────────────────

#[test]
fn every_record_survives_a_reopen_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let store = DecisionStore::open(dir.path(), HOST);
    let open = store
        .propose(single(Recommendation::Approve, pr(REPO, 1, &head('a'))))
        .unwrap();
    let posting = store
        .propose(single(
            Recommendation::RequestChanges,
            pr(REPO, 2, &head('b')),
        ))
        .unwrap();
    let left = store
        .propose(single(Recommendation::Discuss, pr(REPO, 3, &head('c'))))
        .unwrap();
    let done = store
        .propose(batch(vec![
            pr(REPO, 4, &head('d')),
            pr(REPO, 5, &head('e')),
        ]))
        .unwrap();
    store
        .set_auto_skip(&open.id, AutoSkip::ChecksIncomplete)
        .unwrap();
    assert_eq!(
        store.answer(&posting.id, Answer::RequestChanges, device()),
        AnswerResult::Accepted
    );
    assert_eq!(
        store.answer(&left.id, Answer::Leave, mac("desk-mac")),
        AnswerResult::Accepted
    );
    assert_eq!(
        store.answer_auto(&done.id, "grant-7"),
        AutoAnswerResult::Accepted(Answer::Approve)
    );
    store
        .finish(
            &done.id,
            Finish::NotPosted {
                reason: NotPosted::HeadMoved,
                review_ids: vec![77],
                digests: vec![review_digest(&PostedReview::bare_approval())],
                per_pr: vec![(4, PrResult::Posted), (5, PrResult::HeadMoved)],
            },
        )
        .unwrap();
    let before = store.list();
    assert_eq!(before.len(), 4);
    drop(store);

    let again = DecisionStore::open(dir.path(), HOST);
    assert_eq!(again.list(), before);
    // A `posting` answer was on disk: the restart sees who answered.
    let p = again.get(&posting.id).unwrap();
    assert_eq!(p.state, DecisionState::Posting);
    assert_eq!(p.answered.unwrap().by, device());
    assert_eq!(again.posting_ids(), vec![posting.id.clone()]);
}

#[test]
fn an_answer_is_on_disk_when_answer_returns() {
    let dir = tempfile::tempdir().unwrap();
    let store = DecisionStore::open(dir.path(), HOST);
    let d = store
        .propose(single(Recommendation::Approve, pr(REPO, 1, &head('a'))))
        .unwrap();
    assert_eq!(
        store.answer(&d.id, Answer::Approve, mac("desk-mac")),
        AnswerResult::Accepted
    );
    // Read the file without going through this store.
    let other = DecisionStore::open(dir.path(), HOST);
    let seen = other.get(&d.id).unwrap();
    assert_eq!(seen.state, DecisionState::Posting);
    assert_eq!(seen.answered.unwrap().answer, Answer::Approve);
}

#[test]
fn the_file_is_private_to_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let store = DecisionStore::open(dir.path(), HOST);
    store
        .propose(single(Recommendation::Approve, pr(REPO, 1, &head('a'))))
        .unwrap();
    let mode = std::fs::metadata(file_of(dir.path()))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        mode, 0o600,
        "perri-decisions.json must be 0600, is {mode:o}"
    );
}

#[test]
fn a_record_that_does_not_validate_is_dropped_on_load_and_the_rest_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    let store = DecisionStore::open(dir.path(), HOST);
    let a = store
        .propose(single(Recommendation::Approve, pr(REPO, 1, &head('a'))))
        .unwrap();
    let b = store
        .propose(single(
            Recommendation::RequestChanges,
            pr(REPO, 2, &head('b')),
        ))
        .unwrap();
    drop(store);

    let mut file = read_file(dir.path());
    let good = file["records"].as_array().unwrap().clone();
    assert_eq!(good.len(), 2);
    let mut bad_id = good[0].clone();
    bad_id["id"] = json!("short");
    bad_id["prs"][0]["number"] = json!(11);
    let mut bad_head = good[0].clone();
    bad_head["id"] = json!(random_id());
    bad_head["prs"][0]["number"] = json!(12);
    bad_head["prs"][0]["head_sha"] = json!("not-a-sha");
    let mut bad_mapping = good[1].clone();
    bad_mapping["id"] = json!(random_id());
    bad_mapping["prs"][0]["number"] = json!(13);
    bad_mapping["draft"] = Value::Null; // request_changes needs a draft
    let mut upper_repo = good[0].clone();
    upper_repo["id"] = json!(random_id());
    upper_repo["prs"][0]["number"] = json!(14);
    upper_repo["prs"][0]["repo"] = json!("Acme/Web");
    let records = vec![
        bad_id,
        good[0].clone(),
        json!({"nonsense": true}),
        bad_head,
        json!(42),
        good[1].clone(),
        bad_mapping,
        upper_repo,
    ];
    file["records"] = Value::Array(records);
    write_file(dir.path(), &file);

    let again = DecisionStore::open(dir.path(), HOST);
    let ids: Vec<String> = again.list().into_iter().map(|d| d.id).collect();
    assert_eq!(ids.len(), 2, "only the two valid records load: {ids:?}");
    assert!(ids.contains(&a.id) && ids.contains(&b.id));
}

#[test]
fn an_unparseable_file_starts_the_store_empty_and_is_kept_as_a_backup() {
    let dir = tempfile::tempdir().unwrap();
    let garbage = b"{\"records\": [ this is not json";
    std::fs::write(file_of(dir.path()), garbage).unwrap();
    let store = DecisionStore::open(dir.path(), HOST);
    assert!(store.list().is_empty());
    let backups: Vec<PathBuf> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&format!("{FILE_NAME}.bak"))
        })
        .collect();
    assert_eq!(backups.len(), 1, "one backup beside the file: {backups:?}");
    assert_eq!(std::fs::read(&backups[0]).unwrap(), garbage);
    // The store works, and its first write does not touch the backup.
    store
        .propose(single(Recommendation::Approve, pr(REPO, 1, &head('a'))))
        .unwrap();
    assert_eq!(std::fs::read(&backups[0]).unwrap(), garbage);
    assert_eq!(DecisionStore::open(dir.path(), HOST).list().len(), 1);
}

/// A file of records made by a real store, for hand edits.
fn seeded_records(dir: &Path) -> (Value, Value) {
    let store = DecisionStore::open(dir, HOST);
    let open = store
        .propose(single(Recommendation::Approve, pr(REPO, 1, &head('a'))))
        .unwrap();
    let done = store
        .propose(single(Recommendation::Approve, pr(REPO, 2, &head('b'))))
        .unwrap();
    store.answer(&done.id, Answer::Approve, mac("desk-mac"));
    store.finish(&done.id, posted()).unwrap();
    drop(store);
    let file = read_file(dir);
    let recs = file["records"].as_array().unwrap();
    let find = |id: &str| recs.iter().find(|r| r["id"] == json!(id)).unwrap().clone();
    (find(&open.id), find(&done.id))
}

#[test]
fn ended_records_are_pruned_seven_days_after_they_ended_and_live_ones_never_by_age() {
    let dir = tempfile::tempdir().unwrap();
    let (open_t, ended_t) = seeded_records(dir.path());
    let now = Utc::now();
    let ended = |n: u64, days: i64| {
        let mut r = ended_t.clone();
        r["id"] = json!(random_id());
        r["prs"][0]["number"] = json!(n);
        r["created_at"] = json!((now - Duration::days(days) - Duration::hours(1)).to_rfc3339());
        r["ended_at"] = json!((now - Duration::days(days)).to_rfc3339());
        r
    };
    let eight = ended(10, 8);
    let six = ended(11, 6);
    let mut old_open = open_t.clone();
    old_open["id"] = json!(random_id());
    old_open["prs"][0]["number"] = json!(12);
    old_open["created_at"] = json!((now - Duration::days(30)).to_rfc3339());
    let (eight_id, six_id, old_open_id) = (
        eight["id"].as_str().unwrap().to_string(),
        six["id"].as_str().unwrap().to_string(),
        old_open["id"].as_str().unwrap().to_string(),
    );
    write_file(dir.path(), &json!({"records": [eight, six, old_open]}));

    let store = DecisionStore::open(dir.path(), HOST);
    assert!(store.get(&eight_id).is_none(), "ended 8 days ago: pruned");
    assert!(store.get(&six_id).is_some(), "ended 6 days ago: kept");
    assert!(
        store.get(&old_open_id).is_some(),
        "an open decision is never pruned by age"
    );
}

#[test]
fn at_most_200_records_are_kept_and_ended_ones_go_before_live_ones() {
    assert_eq!(MAX_RECORDS, 200);
    let dir = tempfile::tempdir().unwrap();
    let (open_t, ended_t) = seeded_records(dir.path());
    let now = Utc::now();
    let mut records = Vec::new();
    for i in 0..10u64 {
        let mut r = ended_t.clone();
        r["id"] = json!(random_id());
        r["prs"][0]["number"] = json!(1000 + i);
        r["created_at"] =
            json!((now - Duration::days(2) + Duration::minutes(i as i64)).to_rfc3339());
        r["ended_at"] = json!((now - Duration::days(1)).to_rfc3339());
        records.push(r);
    }
    for i in 0..195u64 {
        let mut r = open_t.clone();
        r["id"] = json!(random_id());
        r["prs"][0]["number"] = json!(1 + i);
        r["created_at"] =
            json!((now - Duration::days(3) + Duration::minutes(i as i64)).to_rfc3339());
        records.push(r);
    }
    write_file(dir.path(), &json!({ "records": records }));

    let store = DecisionStore::open(dir.path(), HOST);
    let list = store.list();
    assert_eq!(list.len(), MAX_RECORDS);
    assert_eq!(
        list.iter()
            .filter(|d| d.state == DecisionState::Open)
            .count(),
        195,
        "every open decision is kept; ended ones are dropped first"
    );
    // A new proposal still fits under the cap.
    store
        .propose(single(Recommendation::Approve, pr(REPO, 5000, &head('f'))))
        .unwrap();
    assert!(store.list().len() <= MAX_RECORDS);
}

#[test]
fn a_failed_write_changes_nothing_and_answers_save_failed() {
    let dir = tempfile::tempdir().unwrap();
    let store = DecisionStore::open(dir.path(), HOST);
    let open = store
        .propose(single(Recommendation::Approve, pr(REPO, 1, &head('a'))))
        .unwrap();
    let posting = store
        .propose(single(Recommendation::Approve, pr(REPO, 2, &head('b'))))
        .unwrap();
    store.answer(&posting.id, Answer::Approve, mac("desk-mac"));
    let list_before = store.list();
    let bytes_before = std::fs::read(file_of(dir.path())).unwrap();

    store.fail_writes_for_test(true);
    assert_eq!(
        store.answer(&open.id, Answer::Approve, mac("desk-mac")),
        AnswerResult::SaveFailed
    );
    assert_eq!(
        store.answer(&open.id, Answer::Leave, mac("desk-mac")),
        AnswerResult::SaveFailed
    );
    assert_eq!(
        store.answer_auto(&open.id, "grant-7"),
        AutoAnswerResult::SaveFailed
    );
    assert_eq!(
        store.propose(single(Recommendation::Approve, pr(REPO, 3, &head('c')))),
        Err(ProposeError::SaveFailed)
    );
    assert_eq!(
        store.finish(&posting.id, posted()),
        Err(TransitionError::SaveFailed)
    );
    assert_eq!(
        store.stale(&open.id, StaleReason::LeftQueue),
        Err(TransitionError::SaveFailed)
    );
    assert_eq!(
        store.observe_queue(&[]),
        0,
        "nothing went stale: the write failed"
    );
    assert_eq!(store.list(), list_before, "memory unchanged");
    assert_eq!(
        std::fs::read(file_of(dir.path())).unwrap(),
        bytes_before,
        "file unchanged"
    );

    store.fail_writes_for_test(false);
    assert_eq!(
        store.answer(&open.id, Answer::Approve, mac("desk-mac")),
        AnswerResult::Accepted
    );
}

// ── the mapping table (decision P2) ───────────────────────────────────────────

/// The table's answers for a kind and recommendation, from the plan.
fn table(kind: DecisionKind, rec: Recommendation) -> Vec<Answer> {
    use Answer::*;
    match (kind, rec) {
        (DecisionKind::Single, Recommendation::Approve | Recommendation::Comment) => {
            vec![Approve, Leave]
        }
        (DecisionKind::Single, Recommendation::RequestChanges) => {
            vec![RequestChanges, Approve, Leave]
        }
        (DecisionKind::Single, Recommendation::Discuss) => vec![Leave],
        (DecisionKind::Batch, Recommendation::Approve) => vec![Approve, Leave],
        _ => vec![],
    }
}

fn draft_as_is(d: &PerriDecision) -> Option<PostedReview> {
    d.draft.as_ref().map(|dr| PostedReview {
        event: dr.event,
        body: dr.body.clone(),
        comments: dr.comments.clone(),
    })
}

/// The review an answer posts, from the plan.
fn want_review(d: &PerriDecision, a: Answer) -> Option<PostedReview> {
    match (d.kind, d.recommendation, a) {
        (
            DecisionKind::Single,
            Recommendation::Approve | Recommendation::Comment,
            Answer::Approve,
        ) => draft_as_is(d),
        (DecisionKind::Single, Recommendation::RequestChanges, Answer::Approve) => {
            Some(PostedReview::bare_approval())
        }
        (DecisionKind::Single, Recommendation::RequestChanges, Answer::RequestChanges) => {
            draft_as_is(d)
        }
        (DecisionKind::Batch, Recommendation::Approve, Answer::Approve) => {
            Some(PostedReview::bare_approval())
        }
        _ => None,
    }
}

#[test]
fn answers_offered_and_review_for_follow_the_mapping_table_in_every_state() {
    let mut failures = Vec::new();
    for &kind in DecisionKind::ALL {
        for &rec in Recommendation::ALL {
            for &state in DecisionState::ALL {
                let d = record(kind, rec, state);
                let offered = match state {
                    DecisionState::Open => table(kind, rec),
                    DecisionState::Left => table(kind, rec)
                        .into_iter()
                        .filter(|a| *a != Answer::Leave)
                        .collect(),
                    _ => vec![],
                };
                let have = answers_offered(&d);
                if as_set(&have) != as_set(&offered) || have.len() != offered.len() {
                    failures.push(format!(
                        "answers_offered {kind:?}/{rec:?}/{state:?}: want {offered:?}, have {have:?}"
                    ));
                }
                for &a in Answer::ALL {
                    let want = want_review(&d, a);
                    let have = review_for(&d, a);
                    if have != want {
                        failures.push(format!(
                            "review_for {kind:?}/{rec:?}/{state:?}/{a:?}: want {want:?}, have {have:?}"
                        ));
                    }
                }
            }
        }
    }
    assert!(
        failures.is_empty(),
        "mapping mismatches:\n{}",
        failures.join("\n")
    );
}

#[test]
fn approve_on_a_request_changes_recommendation_drops_the_drafts_body_and_comments() {
    let d = record(
        DecisionKind::Single,
        Recommendation::RequestChanges,
        DecisionState::Open,
    );
    assert!(!d.draft.as_ref().unwrap().body.is_empty());
    let r = review_for(&d, Answer::Approve).unwrap();
    assert_eq!(r.event, ReviewEvent::Approve);
    assert_eq!(r.body, "");
    assert!(r.comments.is_empty());
    assert_eq!(
        review_for(&d, Answer::RequestChanges).unwrap().body,
        d.draft.unwrap().body
    );
}

#[test]
fn leave_and_unoffered_answers_post_nothing() {
    for &rec in Recommendation::ALL {
        let d = record(DecisionKind::Single, rec, DecisionState::Open);
        assert_eq!(review_for(&d, Answer::Leave), None, "{rec:?}");
    }
    let approve = record(
        DecisionKind::Single,
        Recommendation::Approve,
        DecisionState::Open,
    );
    assert_eq!(review_for(&approve, Answer::RequestChanges), None);
    let b = record(
        DecisionKind::Batch,
        Recommendation::Approve,
        DecisionState::Open,
    );
    assert_eq!(review_for(&b, Answer::RequestChanges), None);
}

// ── auto mode's decision-level rules ──────────────────────────────────────────

/// The plan's rules, in order; the first failure is the reason.
fn want_auto(d: &PerriDecision) -> Result<Answer, AutoSkip> {
    if d.state != DecisionState::Open {
        return Err(AutoSkip::Recommendation);
    }
    let answer = match (d.kind, d.recommendation) {
        (DecisionKind::Single, Recommendation::Approve | Recommendation::Comment) => {
            Answer::Approve
        }
        (DecisionKind::Single, Recommendation::RequestChanges) => Answer::RequestChanges,
        (DecisionKind::Batch, Recommendation::Approve) => Answer::Approve,
        _ => return Err(AutoSkip::Recommendation),
    };
    if d.confidence != Confidence::High {
        return Err(AutoSkip::LowConfidence);
    }
    if d.checks_incomplete {
        return Err(AutoSkip::ChecksIncomplete);
    }
    if d.denied_commands != 0 {
        return Err(AutoSkip::CommandsDenied);
    }
    if d.draft_secret {
        return Err(AutoSkip::SecretInDraft);
    }
    Ok(answer)
}

#[test]
fn auto_answer_applies_the_rules_in_order_and_names_the_first_failure() {
    let combos: Vec<(DecisionKind, Recommendation)> = Recommendation::ALL
        .iter()
        .map(|r| (DecisionKind::Single, *r))
        .chain([(DecisionKind::Batch, Recommendation::Approve)])
        .collect();
    let mut cases = 0;
    let mut failures = Vec::new();
    for (kind, rec) in combos {
        for &confidence in Confidence::ALL {
            for checks_incomplete in [false, true] {
                for denied_commands in [0u32, 1, 7] {
                    for draft_secret in [false, true] {
                        let mut d = record(kind, rec, DecisionState::Open);
                        d.confidence = confidence;
                        d.checks_incomplete = checks_incomplete;
                        d.denied_commands = denied_commands;
                        d.draft_secret = draft_secret;
                        cases += 1;
                        let (want, have) = (want_auto(&d), auto_answer(&d));
                        if want != have {
                            failures.push(format!(
                                "{kind:?}/{rec:?} conf={confidence:?} ci_incomplete={checks_incomplete} \
                                 denied={denied_commands} secret={draft_secret}: want {want:?}, have {have:?}"
                            ));
                        }
                    }
                }
            }
        }
    }
    assert!(cases >= 6 * 3 * 2 * 3 * 2);
    assert!(
        failures.is_empty(),
        "auto_answer mismatches:\n{}",
        failures.join("\n")
    );
}

#[test]
fn auto_answer_never_considers_a_decision_that_is_not_open() {
    for &state in DecisionState::ALL {
        if state == DecisionState::Open {
            continue;
        }
        let d = record(DecisionKind::Single, Recommendation::Approve, state);
        assert_eq!(auto_answer(&d), Err(AutoSkip::Recommendation), "{state:?}");
    }
}

// ── the queue observer ────────────────────────────────────────────────────────

#[test]
fn a_decision_whose_head_moved_in_the_queue_goes_stale_and_cannot_be_answered() {
    let store = DecisionStore::in_memory(HOST);
    let d = store
        .propose(single(Recommendation::Approve, pr(REPO, 7, &head('a'))))
        .unwrap();
    assert_eq!(store.observe_queue(&[item(REPO, 7, &head('b'))]), 1);
    let after = store.get(&d.id).unwrap();
    assert_eq!(after.state, DecisionState::Stale);
    assert_eq!(after.stale_reason, Some(StaleReason::HeadMoved));
    assert!(after.ended_at.is_some());
    assert_eq!(
        store.answer(&d.id, Answer::Approve, mac("desk-mac")),
        AnswerResult::Stale
    );
    assert_eq!(store.answer_auto(&d.id, "grant-7"), AutoAnswerResult::Stale);
}

#[test]
fn a_decision_whose_pr_left_the_queue_goes_stale() {
    let store = DecisionStore::in_memory(HOST);
    let d = store
        .propose(single(Recommendation::Approve, pr(REPO, 7, &head('a'))))
        .unwrap();
    assert_eq!(store.observe_queue(&[item(REPO, 8, &head('a'))]), 1);
    let after = store.get(&d.id).unwrap();
    assert_eq!(after.state, DecisionState::Stale);
    assert_eq!(after.stale_reason, Some(StaleReason::LeftQueue));
}

#[test]
fn a_queue_item_with_an_unresolved_head_or_the_same_head_marks_nothing() {
    let store = DecisionStore::in_memory(HOST);
    let a = store
        .propose(single(Recommendation::Approve, pr(REPO, 7, &head('a'))))
        .unwrap();
    let b = store
        .propose(single(Recommendation::Approve, pr(REPO, 8, &head('b'))))
        .unwrap();
    let items = [
        item(REPO, 7, ""),
        // The queue may spell the repo and head in another case.
        item("Acme/Web", 8, &head('B')),
    ];
    assert_eq!(store.observe_queue(&items), 0);
    assert_eq!(store.get(&a.id).unwrap().state, DecisionState::Open);
    assert_eq!(store.get(&b.id).unwrap().state, DecisionState::Open);
}

#[test]
fn a_batch_goes_stale_when_any_member_does() {
    let store = DecisionStore::in_memory(HOST);
    let b = store
        .propose(batch(vec![
            pr(REPO, 1, &head('a')),
            pr(REPO, 2, &head('b')),
            pr(REPO, 3, &head('c')),
        ]))
        .unwrap();
    let items = [
        item(REPO, 1, &head('a')),
        item(REPO, 2, &head('d')),
        item(REPO, 3, &head('c')),
    ];
    assert_eq!(store.observe_queue(&items), 1);
    let after = store.get(&b.id).unwrap();
    assert_eq!(after.state, DecisionState::Stale);
    assert_eq!(after.stale_reason, Some(StaleReason::HeadMoved));
}

#[test]
fn the_observer_stales_open_and_left_decisions_only() {
    let store = DecisionStore::in_memory(HOST);
    let left = store
        .propose(single(Recommendation::Discuss, pr(REPO, 10, &head('a'))))
        .unwrap();
    store.answer(&left.id, Answer::Leave, mac("desk-mac"));
    let posting = store
        .propose(single(Recommendation::Approve, pr(REPO, 11, &head('b'))))
        .unwrap();
    store.answer(&posting.id, Answer::Approve, mac("desk-mac"));
    let open = store
        .propose(single(Recommendation::Approve, pr(REPO, 12, &head('c'))))
        .unwrap();
    // Only #12 is still in the queue.
    assert_eq!(store.observe_queue(&[item(REPO, 12, &head('c'))]), 1);
    assert_eq!(store.get(&left.id).unwrap().state, DecisionState::Stale);
    assert_eq!(
        store.get(&posting.id).unwrap().state,
        DecisionState::Posting
    );
    assert_eq!(store.get(&open.id).unwrap().state, DecisionState::Open);
}

// ── the operator wire ─────────────────────────────────────────────────────────

#[test]
fn the_operator_wire_omits_the_nonce_and_carries_the_answers_offered() {
    let store = DecisionStore::in_memory(HOST);
    let d = store
        .propose(single(
            Recommendation::RequestChanges,
            pr(REPO, 7, &head('a')),
        ))
        .unwrap();
    let v = serde_json::to_value(PerriDecisionWire::from(&d)).unwrap();
    let obj = v.as_object().unwrap();
    assert!(
        !obj.contains_key("nonce"),
        "the operator wire carries no nonce: {v}"
    );
    assert!(
        !v.to_string().contains(&d.nonce),
        "the nonce value appears nowhere"
    );
    let answers: HashSet<String> = obj["answers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        answers,
        ["request_changes", "approve", "leave"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    );
    // The record itself keeps the nonce (the file needs it).
    assert_eq!(serde_json::to_value(&d).unwrap()["nonce"], json!(d.nonce));

    store.answer(&d.id, Answer::Leave, mac("desk-mac"));
    let listed = store.wire_list();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        as_set(&listed[0].answers),
        as_set(&[Answer::RequestChanges, Answer::Approve])
    );
    assert!(!serde_json::to_value(&listed[0])
        .unwrap()
        .as_object()
        .unwrap()
        .contains_key("nonce"));
}

// ── review_digest golden vectors ──────────────────────────────────────────────

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/act")
}

fn updating() -> bool {
    std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1")
}

fn check_golden<T: serde::Serialize>(name: &str, value: &T) {
    let mut want = serde_json::to_string_pretty(value).expect("serialise");
    want.push('\n');
    if updating() {
        std::fs::create_dir_all(golden_dir()).unwrap();
        std::fs::write(golden_dir().join(name), &want)
            .unwrap_or_else(|e| panic!("write {name}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(golden_dir().join(name)).unwrap_or_else(|e| {
        panic!(
            "{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test perri_decisions_store"
        )
    });
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces. If the digest change is intended, \
         regenerate with UPDATE_GOLDEN=1 and check the device fixture tests still pass.\n\
         --- committed:\n{have}\n--- produced:\n{want}"
    );
}

/// `expected` is the contract's bytes, written out by hand (lengths counted
/// in bytes, not characters).
fn golden(name: &str, review: Option<PostedReview>, expected: &str) {
    let bytes = digest_bytes(review.as_ref());
    assert_eq!(
        String::from_utf8(bytes.clone()).expect("utf-8"),
        expected,
        "{name}: digest_bytes differ from the contract's bytes"
    );
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(expected.as_bytes()));
    assert_eq!(digest.len(), 43, "base64url without padding of 32 bytes");
    match &review {
        Some(r) => assert_eq!(review_digest(r), digest, "{name}"),
        None => assert_eq!(leave_digest(), digest, "{name}"),
    }
    check_golden(
        &format!("perri-review-digest-{name}.json"),
        &json!({
            "review": review,
            "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
            "digest": digest,
        }),
    );
}

#[test]
fn the_digest_of_a_bare_approval_matches_its_golden() {
    golden(
        "bare-approval",
        Some(PostedReview::bare_approval()),
        "nostromo-perri-review/1\napprove\n0:\n0\n",
    );
}

#[test]
fn the_digest_of_a_draft_with_two_comments_counts_bytes_not_characters() {
    let d = approve_draft();
    // The non-ASCII characters make bytes and characters differ.
    assert_ne!(d.body.len(), d.body.chars().count());
    assert_ne!(d.comments[1].path.len(), d.comments[1].path.chars().count());
    assert_ne!(d.comments[1].body.len(), d.comments[1].body.chars().count());
    golden(
        "two-comments",
        Some(PostedReview {
            event: d.event,
            body: d.body,
            comments: d.comments,
        }),
        "nostromo-perri-review/1\napprove\n24:Looks good — two nits.\n2\n\
         10:src/lib.rs\t12\tright\t16:Prefer `?` here.\n\
         13:docs/café.md\t3\tleft\t34:Typo: «recieve» → «receive».\n",
    );
}

#[test]
fn the_digest_of_a_request_changes_review_matches_its_golden() {
    let d = rc_draft();
    golden(
        "request-changes",
        Some(PostedReview {
            event: d.event,
            body: d.body,
            comments: d.comments,
        }),
        "nostromo-perri-review/1\nrequest_changes\n54:Please add a test for the empty list.\nIt panics today.\n1\n\
         12:src/queue.rs\t40\tright\t18:This unwraps None.\n",
    );
}

#[test]
fn the_digest_of_leave_matches_its_golden() {
    golden("leave", None, "nostromo-perri-review/1\nnone\n");
}

#[test]
fn every_field_of_a_review_changes_its_digest() {
    let base = PostedReview {
        event: ReviewEvent::Approve,
        body: "ab".into(),
        comments: vec![
            InlineComment {
                path: "a.rs".into(),
                line: 1,
                side: Side::Right,
                body: "x".into(),
            },
            InlineComment {
                path: "b.rs".into(),
                line: 2,
                side: Side::Left,
                body: "y".into(),
            },
        ],
    };
    let mut variants = vec![base.clone()];
    let mut v = base.clone();
    v.event = ReviewEvent::RequestChanges;
    variants.push(v);
    let mut v = base.clone();
    v.body = "a".into();
    variants.push(v);
    let mut v = base.clone();
    v.comments[0].path = "c.rs".into();
    variants.push(v);
    let mut v = base.clone();
    v.comments[0].line = 3;
    variants.push(v);
    let mut v = base.clone();
    v.comments[0].side = Side::Left;
    variants.push(v);
    let mut v = base.clone();
    v.comments[0].body = "z".into();
    variants.push(v);
    let mut v = base.clone();
    v.comments.swap(0, 1);
    variants.push(v);
    let mut v = base.clone();
    v.comments.pop();
    variants.push(v);
    // Moving a byte across the body/comment boundary must not collide.
    let mut v = base.clone();
    v.body = "ab\n2\n4:a.rs".into();
    v.comments.clear();
    variants.push(v);
    let digests: HashSet<String> = variants.iter().map(review_digest).collect();
    assert_eq!(
        digests.len(),
        variants.len(),
        "every variant has its own digest"
    );
    assert!(!digests.contains(&leave_digest()));
    assert_ne!(
        review_digest(&PostedReview::bare_approval()),
        leave_digest(),
        "a bare approval is not leave"
    );
}

// ── hardening: the cap and the prune never drop a live decision ──────────────
//
// A live decision (`open`, `posting`, `left`) is never pruned by age or by the
// 200-record cap. A full store of live records refuses the next proposal.

fn propose_open(store: &DecisionStore, number: u64) -> Result<PerriDecision, ProposeError> {
    store.propose(single(
        Recommendation::Approve,
        pr(REPO, number, &head('a')),
    ))
}

/// Propose and end one decision (posted), a stand-in for any ended record.
fn propose_ended(store: &DecisionStore, number: u64) -> String {
    let id = propose_open(store, number).expect("propose").id;
    assert_eq!(
        store.answer(&id, Answer::Approve, mac("desk-mac")),
        AnswerResult::Accepted
    );
    store.finish(&id, posted()).expect("finish");
    id
}

// Merged: at 200 records the 201st proposal dropped the oldest decision, open
// or not, to make room.
#[test]
fn a_store_full_of_open_decisions_refuses_the_next_proposal_and_drops_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let store = DecisionStore::open(dir.path(), HOST);
    let ids: Vec<String> = (1..=MAX_RECORDS as u64)
        .map(|n| propose_open(&store, n).expect("room for 200").id)
        .collect();

    assert_eq!(
        propose_open(&store, 1000),
        Err(ProposeError::Full),
        "the 201st proposal is refused"
    );
    let kept: Vec<String> = store.list().into_iter().map(|d| d.id).collect();
    assert_eq!(kept, ids, "all 200 are still there, oldest first");

    // Nothing was dropped on disk either.
    let again = DecisionStore::open(dir.path(), HOST);
    let on_disk: Vec<String> = again.list().into_iter().map(|d| d.id).collect();
    assert_eq!(on_disk, ids);
}

// Merged: the oldest record went first whatever its state, so a `posting` or
// `left` decision at the front was dropped (a posting one loses its outcome).
#[test]
fn an_oldest_posting_or_left_decision_is_never_dropped_to_make_room() {
    for oldest in [DecisionState::Posting, DecisionState::Left] {
        let store = DecisionStore::in_memory(HOST);
        let first = propose_open(&store, 1).expect("propose").id;
        let moved = match oldest {
            DecisionState::Posting => store.answer(&first, Answer::Approve, mac("desk-mac")),
            _ => store.answer(&first, Answer::Leave, mac("desk-mac")),
        };
        assert_eq!(moved, AnswerResult::Accepted);
        for n in 2..=MAX_RECORDS as u64 {
            propose_open(&store, n).expect("room for 200");
        }
        assert_eq!(store.list().len(), MAX_RECORDS);

        assert_eq!(
            propose_open(&store, 1000),
            Err(ProposeError::Full),
            "{oldest:?}"
        );
        let kept = store.get(&first).expect("the oldest decision is kept");
        assert_eq!(kept.state, oldest);
        assert_eq!(store.list().len(), MAX_RECORDS, "{oldest:?}");
        if oldest == DecisionState::Posting {
            assert_eq!(store.posting_ids(), vec![first.clone()]);
        }
    }
}

// Guard (the merged store passed it): with an ended record present, the OLDEST
// ended one makes room, nothing else.
#[test]
fn with_an_ended_record_present_the_oldest_ended_one_makes_room_for_the_next_proposal() {
    let store = DecisionStore::in_memory(HOST);
    let oldest_open = propose_open(&store, 1).expect("propose").id;
    let ended_first = propose_ended(&store, 2);
    let ended_second = propose_ended(&store, 3);
    let mut open_ids = vec![oldest_open];
    for n in 4..=MAX_RECORDS as u64 {
        open_ids.push(propose_open(&store, n).expect("room for 200").id);
    }
    assert_eq!(store.list().len(), MAX_RECORDS);

    let new = propose_open(&store, 1000).expect("an ended record makes room");

    assert!(
        store.get(&ended_first).is_none(),
        "the oldest ended one is gone"
    );
    assert!(
        store.get(&ended_second).is_some(),
        "the newer ended one stays"
    );
    for id in &open_ids {
        assert!(store.get(id).is_some(), "a live decision was dropped: {id}");
    }
    assert!(store.get(&new.id).is_some());
    assert_eq!(store.list().len(), MAX_RECORDS);
}

// Merged: loading a file with more than 200 records dropped the oldest live
// ones to get under the cap.
#[test]
fn a_file_with_more_than_200_live_records_loads_every_one_of_them() {
    let dir = tempfile::tempdir().unwrap();
    let (open_t, _) = seeded_records(dir.path());
    let now = Utc::now();
    let mut ids = Vec::new();
    let mut records = Vec::new();
    for i in 0..(MAX_RECORDS as u64 + 5) {
        let mut r = open_t.clone();
        let id = random_id();
        r["id"] = json!(id.clone());
        r["prs"][0]["number"] = json!(1 + i);
        r["created_at"] =
            json!((now - Duration::days(30) + Duration::minutes(i as i64)).to_rfc3339());
        ids.push(id);
        records.push(r);
    }
    write_file(dir.path(), &json!({ "records": records }));

    let store = DecisionStore::open(dir.path(), HOST);
    let kept: HashSet<String> = store.list().into_iter().map(|d| d.id).collect();
    assert_eq!(kept.len(), MAX_RECORDS + 5, "no live record is dropped");
    for id in &ids {
        assert!(kept.contains(id), "{id} was dropped");
    }
    assert_eq!(
        propose_open(&store, 9000),
        Err(ProposeError::Full),
        "and a store over the cap takes no more"
    );
}

// ── hardening: records that do not load, and `posting` ones kept aside ───────

/// What `file_with_invalid_records` wrote.
struct Invalid {
    posting_id: String,
    open_id: String,
    bad_posting: Value,
}

/// A decisions file holding one valid `posting` record, one valid `open`
/// record, and an invalid copy of each (a malformed id), the invalid ones
/// carrying marker text that must never be logged.
fn file_with_invalid_records(dir: &Path) -> Invalid {
    let store = DecisionStore::open(dir, HOST);
    let posting = propose_open(&store, 1).expect("propose");
    assert_eq!(
        store.answer(&posting.id, Answer::Approve, mac("desk-mac")),
        AnswerResult::Accepted
    );
    let open = propose_open(&store, 2).expect("propose");
    drop(store);

    let mut file = read_file(dir);
    let recs = file["records"].as_array().unwrap().clone();
    let find = |id: &str| recs.iter().find(|r| r["id"] == json!(id)).unwrap().clone();
    let mut bad_posting = find(&posting.id);
    bad_posting["id"] = json!("ZqBadPostingId");
    bad_posting["prs"][0]["number"] = json!(21);
    bad_posting["prs"][0]["title"] = json!("ZqQuarantinedTitle");
    bad_posting["reasoning"] = json!("ZqQuarantinedReasoning");
    let mut bad_open = find(&open.id);
    bad_open["id"] = json!("ZqBadOpenId");
    bad_open["prs"][0]["number"] = json!(22);
    bad_open["prs"][0]["title"] = json!("ZqDroppedTitle");
    bad_open["reasoning"] = json!("ZqDroppedReasoning");
    file["records"] = json!([
        bad_open,
        find(&posting.id),
        bad_posting.clone(),
        find(&open.id)
    ]);
    write_file(dir, &file);
    Invalid {
        posting_id: posting.id,
        open_id: open.id,
        bad_posting,
    }
}

// Merged: every invalid record was dropped, a `posting` one included, and the
// file lost it on the next write (a review that may be on GitHub, forgotten).
#[test]
fn an_invalid_posting_record_is_quarantined_not_dropped_and_survives_later_writes() {
    let dir = tempfile::tempdir().unwrap();
    let bad = file_with_invalid_records(dir.path());

    let store = DecisionStore::open(dir.path(), HOST);
    assert_eq!(store.quarantined_count(), 1, "only the posting one");
    assert_eq!(
        store.posting_ids(),
        vec![bad.posting_id.clone()],
        "the valid posting record still reconciles; the quarantined one never does"
    );
    let ids: HashSet<String> = store.list().into_iter().map(|d| d.id).collect();
    assert_eq!(
        ids,
        HashSet::from([bad.posting_id.clone(), bad.open_id.clone()]),
        "neither invalid record is listed"
    );

    // A later write keeps it, byte for byte as a JSON value.
    propose_open(&store, 3).expect("propose");
    let file = read_file(dir.path());
    assert_eq!(
        file["quarantined"],
        json!([bad.bad_posting.clone()]),
        "the raw record is kept aside"
    );
    let in_records: Vec<&str> = file["records"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert!(!in_records.contains(&"ZqBadPostingId"));
    assert!(!in_records.contains(&"ZqBadOpenId"));

    // And across a restart and another write.
    drop(store);
    let again = DecisionStore::open(dir.path(), HOST);
    propose_open(&again, 4).expect("propose");
    assert_eq!(
        read_file(dir.path())["quarantined"],
        json!([bad.bad_posting]),
        "still kept after a restart and a write"
    );
}

// Merged: a record that does not even deserialize was dropped whatever its state.
#[test]
fn a_posting_record_that_does_not_parse_is_quarantined_too_and_other_junk_is_dropped() {
    let dir = tempfile::tempdir().unwrap();
    let store = DecisionStore::open(dir.path(), HOST);
    let valid = propose_open(&store, 1).expect("propose");
    drop(store);

    let unparseable_posting = json!({"state": "posting", "id": 42, "note": "ZqRawPosting"});
    let mut file = read_file(dir.path());
    let good = file["records"][0].clone();
    file["records"] = json!([
        json!(42),
        unparseable_posting.clone(),
        json!({"state": "open", "id": 42}),
        json!({"nonsense": true}),
        good
    ]);
    write_file(dir.path(), &file);

    let store = DecisionStore::open(dir.path(), HOST);
    assert_eq!(store.quarantined_count(), 1);
    assert_eq!(
        store.list().into_iter().map(|d| d.id).collect::<Vec<_>>(),
        vec![valid.id.clone()]
    );
    assert!(store.posting_ids().is_empty(), "never reconciled or posted");
    propose_open(&store, 2).expect("propose");
    assert_eq!(
        read_file(dir.path())["quarantined"],
        json!([unparseable_posting])
    );
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// The log lines `f` produced (this thread only), at every level.
fn logs_of(f: impl FnOnce()) -> String {
    let cap = Captured::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(cap.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .finish();
    tracing::subscriber::with_default(subscriber, f);
    let bytes = cap.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

// Merged: no warning at all when records were dropped on load.
#[test]
fn dropping_records_on_load_logs_one_warning_with_counts_and_no_ids_or_text() {
    let dir = tempfile::tempdir().unwrap();
    let _bad = file_with_invalid_records(dir.path());

    let logs = logs_of(|| {
        let store = DecisionStore::open(dir.path(), HOST);
        assert_eq!(store.quarantined_count(), 1);
    });

    let lines: Vec<&str> = logs.lines().filter(|l| l.contains("dropped=")).collect();
    assert_eq!(lines.len(), 1, "exactly one counts line:\n{logs}");
    assert!(lines[0].contains("WARN"), "a warning: {}", lines[0]);
    assert!(lines[0].contains("dropped=2"), "{}", lines[0]);
    assert!(lines[0].contains("quarantined=1"), "{}", lines[0]);
    for private in [
        "ZqBadPostingId",
        "ZqBadOpenId",
        "ZqQuarantinedTitle",
        "ZqQuarantinedReasoning",
        "ZqDroppedTitle",
        "ZqDroppedReasoning",
    ] {
        assert!(
            !logs.contains(private),
            "{private} reached the logs:\n{logs}"
        );
    }
}

// A quarantined `posting` record may have a POST behind it: a new proposal for
// the same PR at the same head is refused as a duplicate (its unreadable id is
// not echoed), and a dropped `open` record blocks nothing.
#[test]
fn a_quarantined_posting_record_blocks_a_new_proposal_for_its_pr_and_head() {
    let dir = tempfile::tempdir().unwrap();
    let _bad = file_with_invalid_records(dir.path());
    let store = DecisionStore::open(dir.path(), HOST);
    assert_eq!(store.quarantined_count(), 1);

    assert_eq!(
        propose_open(&store, 21),
        Err(ProposeError::Duplicate(String::new())),
        "PR 21 at this head is behind the quarantined record"
    );
    let other_head = store.propose(single(Recommendation::Approve, pr(REPO, 21, &head('b'))));
    assert!(other_head.is_ok(), "another head is not covered");
    assert!(
        propose_open(&store, 22).is_ok(),
        "a dropped open record blocks nothing"
    );
}
