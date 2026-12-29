//! Perri from devices: what a paired device is told of one decision, and what
//! it may answer (`docs/perri-from-devices.md`, THE DEVICE WIRE, section 1).
//!
//! These are the pure rules, read through the crate's public functions only:
//! `device_card` (the only place a card is made), `device_answers`,
//! `text_withheld`, `review_text`, `review_digest_for`, the card digest, and
//! the list a frame carries (`device_cards`, `fit_cards`). Every expectation
//! is written from the contract, not read back from the code: the digest's
//! bytes are spelled out here by hand.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use chrono::{Duration, Utc};
use sha2::{Digest, Sha256};

use nostromo::data::perri_decisions::device::{
    card_digest, card_digest_bytes, device_answers, device_card, device_cards, fit_cards,
    review_digest_for, review_text, text_withheld, PerriDecisionCard, PerriDeviceGate, Projection,
    ReviewWithheld, TextWithheld, MAX_CARDS, MAX_DEVICE_REVIEW_BYTES, MAX_ENDED_CARDS,
    MAX_FRAME_BYTES,
};
use nostromo::data::perri_decisions::digest::{leave_digest, review_digest};
use nostromo::data::perri_decisions::{
    Answer, Answered, AnsweredBy, AnsweredByKind, AutoSkip, BatchLabel, Confidence, DecisionKind,
    DecisionPr, DecisionState, FindingCounts, InlineComment, NotPosted, PerriDecision, PostOutcome,
    PostedReview, Recommendation, ReviewDraft, ReviewEvent, Side, StaleReason,
};
use nostromo::data::perri_queue::CiState;
use nostromo::ipc::protocol::ServerMsg;

/// A token the chat redactor replaces (checked in `the_redactor_changes_the_secret`).
const SECRET: &str = "ghp_Zk3Qx8Lm2Vb7Nc4Rd9Tw6Yh1Jp5Ua0Es8Xf";
const REPO: &str = "acme/web";
/// A repo this Mac's rule protects in [`phi_rule`].
const PHI_REPO: &str = "acme/admin-portal";

/// One change to a decision, for the tables of what a digest covers.
type Change = Box<dyn Fn(&mut PerriDecision)>;

// ── builders ──────────────────────────────────────────────────────────────────

fn no_rule(_: &str) -> bool {
    false
}

fn phi_rule(repo: &str) -> bool {
    repo.rsplit('/').next() == Some("admin-portal")
}

fn proj() -> Projection<'static> {
    Projection {
        is_protected: &no_rule,
    }
}

fn phi_proj() -> Projection<'static> {
    Projection {
        is_protected: &phi_rule,
    }
}

fn pr(repo: &str, n: u64) -> DecisionPr {
    DecisionPr {
        repo: repo.into(),
        number: n,
        head_sha: "a".repeat(40),
        title: format!("Fix the thing #{n}"),
        author: "kim".into(),
        changed_lines: Some(12),
        ci: CiState::Success,
        protected: false,
    }
}

fn comment(path: &str, body: &str) -> InlineComment {
    InlineComment {
        path: path.into(),
        line: 3,
        side: Side::Right,
        body: body.into(),
    }
}

fn draft(event: ReviewEvent, body: &str, comments: Vec<InlineComment>) -> ReviewDraft {
    ReviewDraft {
        event,
        body: body.into(),
        comments,
    }
}

fn approve_draft() -> ReviewDraft {
    draft(
        ReviewEvent::Approve,
        "Looks good.",
        vec![comment("src/a.rs", "nit: rename")],
    )
}

fn rc_draft() -> ReviewDraft {
    draft(
        ReviewEvent::RequestChanges,
        "Please add a backoff.",
        vec![comment("src/retry.rs", "this loops forever")],
    )
}

fn id(c: char) -> String {
    c.to_string().repeat(22)
}

/// An open single decision on `REPO#7` with `rec` and `draft`.
fn single(rec: Recommendation, draft: Option<ReviewDraft>) -> PerriDecision {
    PerriDecision {
        id: id('A'),
        nonce: id('B'),
        offered_at_ms: 1_000,
        created_at: Utc::now(),
        run_id: None,
        kind: DecisionKind::Single,
        prs: vec![pr(REPO, 7)],
        recommendation: rec,
        confidence: Confidence::High,
        checks_incomplete: false,
        denied_commands: 0,
        draft_secret: false,
        auto_skip: None,
        counts: FindingCounts {
            blocking: 2,
            minor: 1,
            nit: 0,
        },
        reasoning: "The retry has no backoff.".into(),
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

fn approve() -> PerriDecision {
    single(Recommendation::Approve, Some(approve_draft()))
}

fn request_changes() -> PerriDecision {
    single(Recommendation::RequestChanges, Some(rc_draft()))
}

fn batch(members: &[u64]) -> PerriDecision {
    let mut d = single(Recommendation::Approve, None);
    d.kind = DecisionKind::Batch;
    d.prs = members.iter().map(|n| pr(REPO, *n)).collect();
    d.batch_label = Some(BatchLabel::DependencyBumps);
    d.reasoning = "Patch bumps with green CI.".into();
    d
}

fn protected(mut d: PerriDecision) -> PerriDecision {
    d.prs[0].protected = true;
    d
}

// ── the answers a device may give ────────────────────────────────────────────

#[test]
fn the_redactor_changes_the_secret() {
    // Every `secret` case below depends on this.
    assert_ne!(nostromo::ipc::chat_safe::redact_text(SECRET), SECRET);
    assert_eq!(
        nostromo::ipc::chat_safe::redact_text("Looks good."),
        "Looks good."
    );
}

#[test]
fn an_open_decision_offers_the_table_answers_with_the_recommended_one_first() {
    use Answer::*;
    let cases: Vec<(&str, PerriDecision, Vec<Answer>)> = vec![
        ("approve", approve(), vec![Approve, Leave]),
        (
            "comment",
            single(Recommendation::Comment, Some(approve_draft())),
            vec![Approve, Leave],
        ),
        (
            "request_changes",
            request_changes(),
            vec![RequestChanges, Approve, Leave],
        ),
        (
            "discuss",
            single(Recommendation::Discuss, None),
            vec![Leave],
        ),
        ("skip", single(Recommendation::Skip, None), vec![]),
        ("batch", batch(&[1, 2, 3]), vec![Approve, Leave]),
    ];
    for (name, d, want) in cases {
        assert_eq!(device_answers(&d, &proj()), want, "{name}");
        assert_eq!(device_card(&d, &proj()).answers, want, "{name}: the card");
    }
}

#[test]
fn a_decision_that_is_not_open_offers_a_device_nothing() {
    for state in [
        DecisionState::Posting,
        DecisionState::Posted,
        DecisionState::NotPosted,
        DecisionState::Left,
        DecisionState::Stale,
        DecisionState::AnsweredOnGithub,
    ] {
        let mut d = request_changes();
        d.state = state;
        assert!(device_answers(&d, &proj()).is_empty(), "{state:?}");
        assert!(device_card(&d, &proj()).answers.is_empty(), "{state:?}");
    }
}

#[test]
fn a_left_decision_still_answerable_at_the_mac_offers_a_device_nothing() {
    let mut d = request_changes();
    d.state = DecisionState::Left;
    // The Mac may still post it ...
    assert!(!nostromo::data::perri_decisions::answers_offered(&d).is_empty());
    // ... a device may not.
    assert!(device_answers(&d, &proj()).is_empty());
}

#[test]
fn a_protected_pr_offers_a_device_only_leave_whichever_says_it_is_protected() {
    let by_record = protected(request_changes());
    let mut by_rule = request_changes();
    by_rule.prs[0].repo = PHI_REPO.into();
    let mut batch_member = batch(&[1, 2, 3]);
    batch_member.prs[1].repo = PHI_REPO.into();
    for (name, d, p) in [
        ("the record", by_record.clone(), proj()),
        ("this Mac's rule", by_rule.clone(), phi_proj()),
        ("one batch member", batch_member, phi_proj()),
        ("an approve", protected(approve()), proj()),
    ] {
        assert_eq!(device_answers(&d, &p), vec![Answer::Leave], "{name}");
        assert_eq!(
            text_withheld(&d, &p),
            Some(TextWithheld::Protected),
            "{name}"
        );
    }
    // The rule decides on this Mac now: the same record without it is open.
    assert_eq!(
        device_answers(&by_rule, &proj()),
        vec![Answer::RequestChanges, Answer::Approve, Answer::Leave]
    );
}

#[test]
fn a_secret_in_the_body_a_comment_or_a_path_withholds_the_text_and_every_answer_that_posts_it() {
    let body = draft(ReviewEvent::Approve, &format!("token {SECRET}"), vec![]);
    let comment_body = draft(
        ReviewEvent::Approve,
        "Looks good.",
        vec![comment("src/a.rs", &format!("use {SECRET}"))],
    );
    let path = draft(
        ReviewEvent::Approve,
        "Looks good.",
        vec![comment(&format!("src/{SECRET}.rs"), "nit")],
    );
    for (name, dr) in [
        ("the body", body),
        ("a comment", comment_body),
        ("a path", path),
    ] {
        let d = single(Recommendation::Approve, Some(dr));
        assert_eq!(
            text_withheld(&d, &proj()),
            Some(TextWithheld::Secret),
            "{name}"
        );
        // Approve would post that text: not offered to a device.
        assert_eq!(device_answers(&d, &proj()), vec![Answer::Leave], "{name}");
        assert_eq!(
            review_text(&d, &proj()),
            Err(ReviewWithheld::Secret),
            "{name}: nothing of it is sent"
        );
    }
}

#[test]
fn a_draft_perri_marked_secret_is_withheld_even_when_its_text_reads_clean() {
    let mut d = approve();
    d.draft_secret = true;
    assert_eq!(text_withheld(&d, &proj()), Some(TextWithheld::Secret));
    assert_eq!(device_answers(&d, &proj()), vec![Answer::Leave]);
}

#[test]
fn a_withheld_request_changes_draft_still_offers_the_bare_approval() {
    let mut d = request_changes();
    d.draft.as_mut().unwrap().comments[0].body = format!("leaked {SECRET}");
    assert_eq!(text_withheld(&d, &proj()), Some(TextWithheld::Secret));
    // A bare approval posts no text, so it stays; request changes would post it.
    assert_eq!(
        device_answers(&d, &proj()),
        vec![Answer::Approve, Answer::Leave]
    );
}

fn sized_draft(event: ReviewEvent, total: usize) -> ReviewDraft {
    // Body, comment bodies and paths together are exactly `total` bytes.
    let path = "src/a.rs";
    let comment_body = "c".repeat(4000);
    let each = path.len() + comment_body.len();
    let mut comments = Vec::new();
    while (comments.len() + 1) * each < total {
        comments.push(comment(path, &comment_body));
    }
    let body = "b".repeat(total - comments.len() * each);
    ReviewDraft {
        event,
        body,
        comments,
    }
}

#[test]
fn a_draft_over_32_kib_is_too_long_and_one_of_exactly_32_kib_is_not() {
    let at = single(
        Recommendation::RequestChanges,
        Some(sized_draft(
            ReviewEvent::RequestChanges,
            MAX_DEVICE_REVIEW_BYTES,
        )),
    );
    assert_eq!(text_withheld(&at, &proj()), None, "exactly 32 KiB is sent");
    assert!(review_text(&at, &proj()).unwrap().is_some());

    let over = single(
        Recommendation::RequestChanges,
        Some(sized_draft(
            ReviewEvent::RequestChanges,
            MAX_DEVICE_REVIEW_BYTES + 1,
        )),
    );
    assert_eq!(text_withheld(&over, &proj()), Some(TextWithheld::TooLong));
    assert_eq!(review_text(&over, &proj()), Err(ReviewWithheld::TooLong));
    assert_eq!(
        device_answers(&over, &proj()),
        vec![Answer::Approve, Answer::Leave],
        "the request for changes would post the long text; the bare approval would not"
    );
}

#[test]
fn bytes_not_characters_count_toward_the_32_kib() {
    // 11 000 three-byte characters: 33 000 bytes, 11 000 characters.
    let d = single(
        Recommendation::Approve,
        Some(draft(ReviewEvent::Approve, &"€".repeat(11_000), vec![])),
    );
    assert_eq!(text_withheld(&d, &proj()), Some(TextWithheld::TooLong));
}

// ── the review text ──────────────────────────────────────────────────────────

#[test]
fn the_review_text_is_the_stored_draft_byte_for_byte_and_only_while_open() {
    let mut dr = rc_draft();
    // Text the card would cap or clean is sent exactly as stored.
    dr.body = format!("{}\n\twith a tab and «quotes»", "x".repeat(300));
    let d = single(Recommendation::RequestChanges, Some(dr.clone()));
    assert_eq!(review_text(&d, &proj()), Ok(Some(dr)));

    for state in [
        DecisionState::Posting,
        DecisionState::Posted,
        DecisionState::Left,
        DecisionState::Stale,
    ] {
        let mut d = request_changes();
        d.state = state;
        assert_eq!(
            review_text(&d, &proj()),
            Err(ReviewWithheld::NotOpen),
            "{state:?}"
        );
    }
    assert_eq!(
        review_text(&protected(request_changes()), &proj()),
        Err(ReviewWithheld::Protected)
    );
    // A decision with nothing drafted has nothing to read.
    assert_eq!(
        review_text(&single(Recommendation::Discuss, None), &proj()),
        Ok(None)
    );
    assert_eq!(review_text(&batch(&[1, 2]), &proj()), Ok(None));
}

// ── what a card says ─────────────────────────────────────────────────────────

#[test]
fn a_card_says_what_the_draft_is_but_never_carries_its_text() {
    let mut d = request_changes();
    d.draft = Some(draft(
        ReviewEvent::RequestChanges,
        "BODY-MARKER please add a backoff",
        vec![
            comment("src/PATH-MARKER.rs", "COMMENT-MARKER loops"),
            comment("src/b.rs", "second"),
        ],
    ));
    d.answered = Some(Answered {
        by: AnsweredBy {
            kind: AnsweredByKind::Auto,
            name: "kobe".into(),
        },
        answer: Answer::RequestChanges,
        at: Utc::now(),
        grant_id: Some("GRANT-MARKER".into()),
    });
    d.outcome = Some(PostOutcome {
        reason: None,
        review_ids: vec![987_654_321],
        posted_digests: vec!["DIGEST-MARKER".into()],
        per_pr: vec![],
    });
    let card = device_card(&d, &proj());
    assert_eq!(card.review.event, Some(ReviewEvent::RequestChanges));
    assert!(card.review.has_text);
    assert_eq!(card.review.comment_count, 2);
    assert_eq!(card.review.text_withheld, None);
    assert_eq!(card.reasoning, "The retry has no backoff.");
    assert!(!card.reasoning_withheld);
    assert_eq!(
        (card.counts.blocking, card.counts.minor, card.counts.nit),
        (2, 1, 0)
    );
    let json = serde_json::to_string(&card).unwrap();
    for absent in [
        "BODY-MARKER",
        "PATH-MARKER",
        "COMMENT-MARKER",
        "GRANT-MARKER",
        "DIGEST-MARKER",
        "987654321",
        "grant_id",
        "confidence",
        "review_ids",
        "\"body\"",
        "\"path\"",
        "stop_detail",
    ] {
        assert!(!json.contains(absent), "the card carries {absent}: {json}");
    }
    assert_eq!(
        card.answered.as_ref().map(|a| a.by.kind),
        Some(AnsweredByKind::Auto)
    );
}

#[test]
fn a_protected_card_has_no_reasoning_and_says_why() {
    let mut d = protected(request_changes());
    d.reasoning = "PHI-REASONING about the patient table".into();
    let card = device_card(&d, &proj());
    assert_eq!(card.reasoning, "");
    assert!(card.reasoning_withheld);
    assert_eq!(card.review.text_withheld, Some(TextWithheld::Protected));
    assert!(card.prs[0].protected);
    assert!(!serde_json::to_string(&card)
        .unwrap()
        .contains("PHI-REASONING"));

    // By this Mac's rule alone, the card's PR says protected too.
    let mut by_rule = request_changes();
    by_rule.prs[0].repo = PHI_REPO.into();
    by_rule.reasoning = "PHI-REASONING".into();
    let card = device_card(&by_rule, &phi_proj());
    assert!(card.prs[0].protected && card.reasoning_withheld);
    assert_eq!(card.reasoning, "");
}

#[test]
fn a_card_caps_and_redacts_titles_authors_and_reasoning() {
    let mut d = approve();
    d.prs[0].title = format!("{}\u{7}\u{202e}{}", "t".repeat(150), "é".repeat(100));
    d.prs[0].author = "a".repeat(100);
    d.reasoning = "r".repeat(300);
    let card = device_card(&d, &proj());
    assert_eq!(card.prs[0].title.chars().count(), 200);
    assert!(!card.prs[0].title.contains('\u{7}'), "a control character");
    assert!(!card.prs[0].title.contains('\u{202e}'), "an invisible one");
    assert_eq!(card.prs[0].author.chars().count(), 64);
    assert_eq!(card.reasoning.chars().count(), 280);

    let mut d = approve();
    d.prs[0].title = format!("Rotate {SECRET}");
    d.prs[0].author = format!("bot-{SECRET}");
    d.reasoning = format!("The token {SECRET} is hard-coded.");
    let card = device_card(&d, &proj());
    let json = serde_json::to_string(&card).unwrap();
    assert!(!json.contains(SECRET), "{json}");
    assert!(card.reasoning.starts_with("The token "));
    assert!(card.prs[0].title.starts_with("Rotate "));
}

#[test]
fn a_card_carries_the_state_it_is_in() {
    let mut d = request_changes();
    d.state = DecisionState::NotPosted;
    d.outcome = Some(PostOutcome {
        reason: Some(NotPosted::HeadMoved),
        ..PostOutcome::default()
    });
    d.auto_skip = Some(AutoSkip::LowConfidence);
    let card = device_card(&d, &proj());
    assert_eq!(card.state, DecisionState::NotPosted);
    assert_eq!(card.not_posted, Some(NotPosted::HeadMoved));
    assert_eq!(card.auto_skip, Some(AutoSkip::LowConfidence));

    let mut d = request_changes();
    d.state = DecisionState::Stale;
    d.stale_reason = Some(StaleReason::LeftQueue);
    assert_eq!(
        device_card(&d, &proj()).stale_reason,
        Some(StaleReason::LeftQueue)
    );
}

// ── the card digest ──────────────────────────────────────────────────────────

/// The digest's bytes, written out from the contract for `card`.
fn contract_bytes(c: &PerriDecisionCard) -> String {
    let mut s = format!(
        "nostromo-perri-decision/1\n{}\n{}\n{}\n{}\n{}\n{}\n",
        c.id,
        c.nonce,
        c.offered_at_ms,
        serde_json::to_value(c.kind).unwrap().as_str().unwrap(),
        serde_json::to_value(c.recommendation)
            .unwrap()
            .as_str()
            .unwrap(),
        c.prs.len()
    );
    for p in &c.prs {
        s.push_str(&format!(
            "{}:{}\t{}\t{}\t{}:{}\t{}:{}\t{}\t{}\t{}\n",
            p.repo.len(),
            p.repo,
            p.number,
            p.head_sha,
            p.title.len(),
            p.title,
            p.author.len(),
            p.author,
            p.changed_lines.map_or("-".to_string(), |n| n.to_string()),
            serde_json::to_value(p.ci).unwrap().as_str().unwrap(),
            if p.protected { 1 } else { 0 }
        ));
    }
    let word = |v: serde_json::Value| v.as_str().map_or("-".to_string(), str::to_string);
    s.push_str(&format!(
        "{}\t{}\t{}\n{}:{}\n{}\t{}\t{}\t{}\n{}\n",
        c.counts.blocking,
        c.counts.minor,
        c.counts.nit,
        c.reasoning.len(),
        c.reasoning,
        word(serde_json::to_value(c.review.event).unwrap()),
        if c.review.has_text { 1 } else { 0 },
        c.review.comment_count,
        word(serde_json::to_value(c.review.text_withheld).unwrap()),
        word(serde_json::to_value(c.batch_label).unwrap()),
    ));
    s
}

fn sha_b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

#[test]
fn the_card_digest_is_sha256_of_the_contracts_bytes_over_the_projected_values() {
    let mut non_ascii = request_changes();
    non_ascii.prs[0].title = "Café «menu» — naïve".into();
    non_ascii.prs[0].changed_lines = None;
    let mut redacted = approve();
    redacted.reasoning = format!("The token {SECRET} is hard-coded.");
    for (name, d) in [
        ("approve", approve()),
        ("non-ascii", non_ascii),
        ("redacted", redacted),
        ("protected", protected(request_changes())),
        ("batch", batch(&[1, 2, 3])),
        ("discuss", single(Recommendation::Discuss, None)),
    ] {
        let card = device_card(&d, &proj());
        let want = contract_bytes(&card);
        assert_eq!(
            String::from_utf8(card_digest_bytes(&card)).unwrap(),
            want,
            "{name}"
        );
        assert_eq!(card.card_digest, sha_b64(want.as_bytes()), "{name}");
        assert_eq!(card.card_digest, card_digest(&card), "{name}");
        assert_eq!(card.card_digest.len(), 43, "{name}");
    }
}

#[test]
fn the_card_digest_is_not_moved_by_state_answered_auto_skip_not_posted_or_answers() {
    let d = request_changes();
    let before = device_card(&d, &proj()).card_digest;
    let changes: Vec<(&str, Change)> = vec![
        (
            "auto_skip",
            Box::new(|d| d.auto_skip = Some(AutoSkip::LowConfidence)),
        ),
        (
            "another auto_skip",
            Box::new(|d| d.auto_skip = Some(AutoSkip::CiNotGreen)),
        ),
        (
            "an auto answer",
            Box::new(|d| {
                d.state = DecisionState::Posted;
                d.answered = Some(Answered {
                    by: AnsweredBy {
                        kind: AnsweredByKind::Auto,
                        name: "kobe".into(),
                    },
                    answer: Answer::RequestChanges,
                    at: Utc::now(),
                    grant_id: Some("g".into()),
                });
            }),
        ),
        ("posting", Box::new(|d| d.state = DecisionState::Posting)),
        (
            "not posted",
            Box::new(|d| {
                d.state = DecisionState::NotPosted;
                d.outcome = Some(PostOutcome {
                    reason: Some(NotPosted::GithubRefused),
                    ..PostOutcome::default()
                });
            }),
        ),
    ];
    for (name, change) in changes {
        let mut d = d.clone();
        change(&mut d);
        let card = device_card(&d, &proj());
        assert_eq!(card.card_digest, before, "{name} moved the digest");
    }
}

#[test]
fn the_card_digest_moves_with_anything_a_signature_covers() {
    let d = request_changes();
    let before = device_card(&d, &proj()).card_digest;
    let changes: Vec<(&str, Change)> = vec![
        ("nonce", Box::new(|d| d.nonce = id('C'))),
        ("offered_at_ms", Box::new(|d| d.offered_at_ms += 1)),
        ("title", Box::new(|d| d.prs[0].title.push('!'))),
        ("head", Box::new(|d| d.prs[0].head_sha = "b".repeat(40))),
        ("ci", Box::new(|d| d.prs[0].ci = CiState::Failure)),
        ("reasoning", Box::new(|d| d.reasoning.push('.'))),
        ("counts", Box::new(|d| d.counts.nit = 9)),
        (
            "a comment more",
            Box::new(|d| {
                d.draft
                    .as_mut()
                    .unwrap()
                    .comments
                    .push(comment("src/c.rs", "x"))
            }),
        ),
        ("text withheld", Box::new(|d| d.draft_secret = true)),
        ("protected", Box::new(|d| d.prs[0].protected = true)),
    ];
    for (name, change) in changes {
        let mut d = d.clone();
        change(&mut d);
        assert_ne!(
            device_card(&d, &proj()).card_digest,
            before,
            "{name} did not move the digest"
        );
    }
}

// ── the review digest a device signs ─────────────────────────────────────────

#[test]
fn the_review_digest_for_an_answer_is_job_ones_digest_of_what_it_would_post() {
    let d = request_changes();
    let dr = rc_draft();
    assert_eq!(
        review_digest_for(&d, Answer::RequestChanges),
        Some(review_digest(&PostedReview {
            event: dr.event,
            body: dr.body,
            comments: dr.comments,
        }))
    );
    assert_eq!(
        review_digest_for(&d, Answer::Approve),
        Some(review_digest(&PostedReview::bare_approval())),
        "approve on a request for changes is a bare approval"
    );
    assert_eq!(review_digest_for(&d, Answer::Leave), Some(leave_digest()));
    // An answer the table does not offer has none.
    assert_eq!(review_digest_for(&approve(), Answer::RequestChanges), None);
    assert_eq!(
        review_digest_for(&batch(&[1, 2]), Answer::Approve),
        Some(review_digest(&PostedReview::bare_approval()))
    );
}

// ── the list a frame carries ─────────────────────────────────────────────────

fn with(state: DecisionState, offered: i64, ended_hours_ago: Option<i64>) -> PerriDecision {
    let mut d = request_changes();
    d.id = format!("{:0>22}", offered);
    d.state = state;
    d.offered_at_ms = offered;
    d.ended_at = ended_hours_ago.map(|h| Utc::now() - Duration::hours(h));
    d
}

#[test]
fn the_list_is_open_oldest_first_then_posting_then_ended_newest_first() {
    let list = vec![
        with(DecisionState::Posted, 1, Some(5)),
        with(DecisionState::Open, 30, None),
        with(DecisionState::Posting, 20, None),
        with(DecisionState::Open, 10, None),
        with(DecisionState::NotPosted, 2, Some(1)),
        with(DecisionState::Stale, 3, Some(30)),
        with(DecisionState::Posting, 15, None),
        with(DecisionState::AnsweredOnGithub, 4, Some(23)),
    ];
    let cards = device_cards(&list, &proj(), Utc::now());
    let order: Vec<i64> = cards.iter().map(|c| c.offered_at_ms).collect();
    // open 10, 30; posting 15, 20; ended within 24 h, newest first: 2 (1 h),
    // 1 (5 h), 4 (23 h); the stale one ended 30 h ago is gone.
    assert_eq!(order, vec![10, 30, 15, 20, 2, 1, 4]);
}

#[test]
fn the_list_keeps_at_most_20_ended_cards_and_50_in_all() {
    let mut list: Vec<PerriDecision> = (0..30)
        .map(|i| with(DecisionState::Posted, 1_000 + i, Some(1 + i % 20)))
        .collect();
    list.extend((0..5).map(|i| with(DecisionState::Open, i, None)));
    let cards = device_cards(&list, &proj(), Utc::now());
    assert_eq!(cards.len(), 5 + MAX_ENDED_CARDS);
    assert_eq!(MAX_ENDED_CARDS, 20);

    let many_open: Vec<PerriDecision> = (0..70)
        .map(|i| with(DecisionState::Open, i, None))
        .collect();
    let cards = device_cards(&many_open, &proj(), Utc::now());
    assert_eq!(cards.len(), MAX_CARDS);
    assert_eq!(MAX_CARDS, 50);
    assert!(cards
        .windows(2)
        .all(|w| w[0].offered_at_ms < w[1].offered_at_ms));
    assert_eq!(cards[0].offered_at_ms, 0, "the oldest open ones are kept");
}

fn frame_len(cards: &[PerriDecisionCard]) -> usize {
    serde_json::to_vec(&ServerMsg::PerriDeviceState {
        host: Some("kobe".into()),
        gate: PerriDeviceGate::Open,
        queue_count: 27,
        run: None,
        decisions: cards.to_vec(),
        updated_at_ms: 1_795_000_000_000,
    })
    .unwrap()
    .len()
}

#[test]
fn a_frame_over_256_kib_drops_the_oldest_ended_cards_first_and_keeps_every_open_one() {
    let big = |state, offered, ended| {
        let mut d = with(state, offered, ended);
        d.kind = DecisionKind::Batch;
        d.recommendation = Recommendation::Approve;
        d.draft = None;
        d.batch_label = Some(BatchLabel::CleanPrs);
        d.prs = (0..10)
            .map(|n| {
                let mut p = pr(REPO, n);
                // 200 four-byte characters: 800 bytes a title.
                p.title = "𝄞".repeat(200);
                p
            })
            .collect();
        d
    };
    let mut list: Vec<PerriDecision> = (0..15).map(|i| big(DecisionState::Open, i, None)).collect();
    list.extend((0..20).map(|i| big(DecisionState::Posted, 100 + i, Some(1 + i))));
    let mut cards = device_cards(&list, &proj(), Utc::now());
    assert_eq!(cards.len(), 35);
    assert!(
        frame_len(&cards) > MAX_FRAME_BYTES,
        "the case is big enough"
    );
    let ended_before: Vec<i64> = cards[15..].iter().map(|c| c.offered_at_ms).collect();

    fit_cards(&mut cards, |c| frame_len(c) <= MAX_FRAME_BYTES);

    assert!(frame_len(&cards) <= MAX_FRAME_BYTES);
    let open: Vec<i64> = cards
        .iter()
        .filter(|c| c.state == DecisionState::Open)
        .map(|c| c.offered_at_ms)
        .collect();
    assert_eq!(open, (0..15).collect::<Vec<_>>(), "every open card stays");
    let ended: Vec<i64> = cards[15..].iter().map(|c| c.offered_at_ms).collect();
    assert!(ended.len() < 20, "some ended cards went");
    assert_eq!(
        ended,
        &ended_before[..ended.len()],
        "the newest ended cards stay; the oldest went first"
    );
    // Removing nothing more than needed: one more ended card would not fit.
    let mut one_more = cards.clone();
    one_more.push(device_card(
        &big(DecisionState::Posted, 999, Some(1)),
        &proj(),
    ));
    assert!(frame_len(&one_more) > MAX_FRAME_BYTES);
}

#[test]
fn a_frame_that_fits_is_left_as_it_is() {
    let list: Vec<PerriDecision> = (0..3)
        .map(|i| with(DecisionState::Posted, i, Some(1)))
        .collect();
    let mut cards = device_cards(&list, &proj(), Utc::now());
    let before = cards.clone();
    fit_cards(&mut cards, |c| frame_len(c) <= MAX_FRAME_BYTES);
    assert_eq!(cards, before);
}
