//! The golden frames of **Perri from devices** (`docs/perri-from-devices.md`,
//! THE DEVICE WIRE): the card digest vectors, the two signed verbs and the
//! bytes they sign, and the frames a device decodes.
//!
//! `tests/fixtures/act/perri-*.json`, `client-device-act-perri-{start,decide}.json`
//! and `server-perri-*.json` / `server-device-act-result-perri.json` are the
//! exact bytes serde produces for what is built below, through the daemon's own
//! code: every card is `device_card`'s, every run card `PerriDeviceRun::of`'s,
//! every signed envelope `rules::signed_bytes`' (and verified with the daemon's
//! own check). Each digest is also checked here against bytes written out by
//! hand from the contract. The phones (jobs 5 and 6) read the same files, so
//! they are never edited by hand: after an intended change to the wire,
//! regenerate them with
//!
//!   UPDATE_GOLDEN=1 cargo test --test act_perri_golden
//!
//! (that command writes only this file's fixtures) and review the diff.

use std::collections::BTreeMap;
use std::path::PathBuf;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use chrono::{TimeZone, Utc};
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use nostromo::data::perri_decisions::device::{
    card_digest_bytes, device_card, review_digest_for, PerriDecisionCard, PerriDeviceGate,
    PerriDeviceRun, Projection, ReviewWithheld,
};
use nostromo::data::perri_decisions::{
    Answer, BatchLabel, Confidence, DecisionKind, DecisionPr, DecisionState, FindingCounts,
    InlineComment, PerriDecision, PostedReview, Recommendation, ReviewDraft, ReviewEvent, Side,
};
use nostromo::data::perri_queue::CiState;
use nostromo::ipc::act::proof::PublicKey;
use nostromo::ipc::act::rules::{signed_bytes, Action};
use nostromo::ipc::act::{ActProof, ActRefusal, ActState};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use nostromo::perri_run::{PerriRunWire, RunState, StartedBy, StopDetail};

// ── fixed key and placeholders (the same throwaway key A as act_wire_golden) ──

const KEY_A_PKCS8: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQg3uWW+2k0yvRFEVkK+g3tNvCd/63xHo/Yl3J9DIjAe7+hRANCAASyDKt9yOgwtdQjjVC3mLz+QmTmKmIFOSHyis8sc9TyLd+saTJ2xtJEeNTn6YeHvOxak+RC0e1LOsc5X2TjKrre";

/// A signature-shaped placeholder: a real ECDSA signature differs every time.
const SIGNATURE_PLACEHOLDER: &str =
    "MEQCIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gAiAhIiMkJSYnKCkqKywtLi8wMTIzNDU2Nzg5Ojs8PT4_QA";

const HOST: &str = "mac-b";
const DEVICE: &str = "dev-golden";
const CREATED: u64 = 1_795_000_000_000;
const START_ID: &str = "3b9c1f20-7d4e-4a51-8b6c-2e0f9a1d3c45";
const DECIDE_ID: &str = "8e2d4c61-1a3b-4f5e-9c7d-6b0a2f4e8d13";
const DECISION_ID: &str = "AbCdEfGhIjKlMnOpQrStUv";
const NONCE: &str = "n0Nc3-n0Nc3_n0Nc3-n0Nc";
const OFFERED: i64 = 1_794_999_990_000;

struct Key {
    pair: EcdsaKeyPair,
    rng: SystemRandom,
}

impl Key {
    fn a() -> Self {
        let rng = SystemRandom::new();
        let der = STANDARD.decode(KEY_A_PKCS8).unwrap();
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &der, &rng).unwrap();
        Self { pair, rng }
    }

    fn public(&self) -> PublicKey {
        PublicKey::from_bytes(self.pair.public_key().as_ref()).unwrap()
    }

    fn sign(&self, bytes: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(self.pair.sign(&self.rng, bytes).unwrap().as_ref())
    }
}

fn sha_b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

// ── checking and regenerating (`act_wire_golden`'s flow) ─────────────────────

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/act")
}

fn rendered<T: serde::Serialize>(msg: &T) -> String {
    let mut text = serde_json::to_string_pretty(msg).expect("serialise");
    text.push('\n');
    text
}

fn updating() -> bool {
    std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1")
}

fn read(name: &str) -> String {
    std::fs::read_to_string(dir().join(name)).unwrap_or_else(|e| {
        panic!(
            "{name} is missing ({e}); generate it with UPDATE_GOLDEN=1 cargo test --test act_perri_golden"
        )
    })
}

fn check<T: serde::Serialize>(name: &str, msg: &T) {
    assert!(NAMES.contains(&name), "{name} is not listed in NAMES");
    let want = rendered(msg);
    if updating() {
        std::fs::write(dir().join(name), &want).unwrap_or_else(|e| panic!("write {name}: {e}"));
        return;
    }
    let have = read(name);
    assert!(
        have == want,
        "{name} no longer matches what the daemon produces. If the wire change is intended, \
         regenerate with UPDATE_GOLDEN=1 cargo test --test act_perri_golden.\n\
         --- committed:\n{have}\n--- produced:\n{want}"
    );
}

/// Every fixture this file writes (`act_wire_golden` lists the folder).
pub const NAMES: &[&str] = &[
    "perri-card-digest-single.json",
    "perri-card-digest-batch-3.json",
    "perri-card-digest-protected.json",
    "perri-card-digest-non-ascii-title.json",
    "perri-card-digest-redacted-reasoning.json",
    "perri-start-signed-bytes.json",
    "perri-decide-signed-bytes.json",
    "client-device-act-perri-start.json",
    "client-device-act-perri-decide.json",
    "server-perri-device-state.json",
    "server-perri-review-text.json",
    "server-perri-review-text-withheld.json",
    "server-device-act-result-perri.json",
];

// ── the decisions the vectors are made of ────────────────────────────────────

fn phi(repo: &str) -> bool {
    repo.rsplit('/').next() == Some("admin-portal")
}

fn proj() -> Projection<'static> {
    Projection { is_protected: &phi }
}

fn pr(repo: &str, number: u64, head: char, title: &str) -> DecisionPr {
    DecisionPr {
        repo: repo.into(),
        number,
        head_sha: head.to_string().repeat(40),
        title: title.into(),
        author: "dana-k".into(),
        changed_lines: Some(418),
        ci: CiState::Success,
        protected: false,
    }
}

fn rc_draft() -> ReviewDraft {
    ReviewDraft {
        event: ReviewEvent::RequestChanges,
        body: "The retry loop has no backoff; please add one.".into(),
        comments: vec![
            InlineComment {
                path: "src/retry.rs".into(),
                line: 42,
                side: Side::Right,
                body: "This spins when the API is down.".into(),
            },
            InlineComment {
                path: "src/retry.rs".into(),
                line: 7,
                side: Side::Left,
                body: "Nit: the old constant can go.".into(),
            },
        ],
    }
}

fn decision(
    kind: DecisionKind,
    rec: Recommendation,
    prs: Vec<DecisionPr>,
    reasoning: &str,
    draft: Option<ReviewDraft>,
    label: Option<BatchLabel>,
) -> PerriDecision {
    PerriDecision {
        id: DECISION_ID.into(),
        nonce: NONCE.into(),
        offered_at_ms: OFFERED,
        created_at: Utc.with_ymd_and_hms(2026, 11, 18, 9, 30, 0).unwrap(),
        run_id: Some("RunRunRunRunRunRunRun0".into()),
        kind,
        prs,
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
        reasoning: reasoning.into(),
        reasoning_redacted: false,
        draft,
        batch_label: label,
        state: DecisionState::Open,
        stale_reason: None,
        answered: None,
        outcome: None,
        ended_at: None,
    }
}

fn single() -> PerriDecision {
    decision(
        DecisionKind::Single,
        Recommendation::RequestChanges,
        vec![pr("carefeed/web-app", 6463, 'a', "Retry the export upload")],
        "The retry loop has no backoff, so an outage spins the worker.",
        Some(rc_draft()),
        None,
    )
}

fn batch_3() -> PerriDecision {
    let mut d = decision(
        DecisionKind::Batch,
        Recommendation::Approve,
        vec![
            pr(
                "carefeed/web-app",
                101,
                'b',
                "Bump serde from 1.0.210 to 1.0.215",
            ),
            pr(
                "carefeed/web-app",
                102,
                'c',
                "Bump tokio from 1.40.0 to 1.41.1",
            ),
            pr(
                "carefeed/api",
                77,
                'd',
                "Bump rustls from 0.23.13 to 0.23.16",
            ),
        ],
        "Patch bumps with green CI.",
        None,
        Some(BatchLabel::DependencyBumps),
    );
    d.counts = FindingCounts::default();
    d.prs[2].changed_lines = None;
    d.prs[2].ci = CiState::Pending;
    d
}

fn protected() -> PerriDecision {
    // Protected by this Mac's rule (the record's own flag is still false).
    decision(
        DecisionKind::Single,
        Recommendation::RequestChanges,
        vec![pr(
            "carefeed/admin-portal",
            912,
            'e',
            "Show the resident's room",
        )],
        "The query reads the resident table without the facility filter.",
        Some(rc_draft()),
        None,
    )
}

fn non_ascii_title() -> PerriDecision {
    decision(
        DecisionKind::Single,
        Recommendation::Approve,
        vec![pr(
            "carefeed/web-app",
            88,
            'f',
            "Café menu: «naïve» résumé — 日本語 ✓",
        )],
        "Copy only; looks right.",
        Some(ReviewDraft {
            event: ReviewEvent::Approve,
            body: String::new(),
            comments: vec![],
        }),
        None,
    )
}

/// The token the chat redactor replaces in the reasoning.
const LEAKED: &str = "ghp_Zk3Qx8Lm2Vb7Nc4Rd9Tw6Yh1Jp5Ua0Es8Xf";

fn redacted_reasoning() -> PerriDecision {
    decision(
        DecisionKind::Single,
        Recommendation::Comment,
        vec![pr(
            "carefeed/web-app",
            5,
            'a',
            "Read the token from the env",
        )],
        &format!("The old token {LEAKED} is still in the test fixture."),
        Some(ReviewDraft {
            event: ReviewEvent::Approve,
            body: "One note, not blocking.".into(),
            comments: vec![],
        }),
        None,
    )
}

/// The digest's bytes, written out by hand from the contract.
fn contract_bytes(c: &PerriDecisionCard) -> String {
    let word = |v: Value| v.as_str().map_or("-".to_string(), str::to_string);
    let mut s = format!(
        "nostromo-perri-decision/1\n{}\n{}\n{}\n{}\n{}\n{}\n",
        c.id,
        c.nonce,
        c.offered_at_ms,
        word(serde_json::to_value(c.kind).unwrap()),
        word(serde_json::to_value(c.recommendation).unwrap()),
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
            p.changed_lines.map_or("-".into(), |n| n.to_string()),
            word(serde_json::to_value(p.ci).unwrap()),
            u8::from(p.protected)
        ));
    }
    s.push_str(&format!(
        "{}\t{}\t{}\n{}:{}\n{}\t{}\t{}\t{}\n{}\n",
        c.counts.blocking,
        c.counts.minor,
        c.counts.nit,
        c.reasoning.len(),
        c.reasoning,
        word(serde_json::to_value(c.review.event).unwrap()),
        u8::from(c.review.has_text),
        c.review.comment_count,
        word(serde_json::to_value(c.review.text_withheld).unwrap()),
        word(serde_json::to_value(c.batch_label).unwrap()),
    ));
    s
}

fn vector(name: &str, d: &PerriDecision) -> Value {
    let card = device_card(d, &proj());
    let bytes = card_digest_bytes(&card);
    let want = contract_bytes(&card);
    assert_eq!(String::from_utf8(bytes.clone()).unwrap(), want, "{name}");
    assert_eq!(card.card_digest, sha_b64(want.as_bytes()), "{name}");
    json!({
        "card": card,
        "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
        "digest": card.card_digest,
    })
}

#[test]
fn the_card_digest_vectors_match_their_committed_files() {
    check(
        "perri-card-digest-single.json",
        &vector("single", &single()),
    );
    check(
        "perri-card-digest-batch-3.json",
        &vector("batch-3", &batch_3()),
    );
    check(
        "perri-card-digest-protected.json",
        &vector("protected", &protected()),
    );
    check(
        "perri-card-digest-non-ascii-title.json",
        &vector("non-ascii-title", &non_ascii_title()),
    );
    check(
        "perri-card-digest-redacted-reasoning.json",
        &vector("redacted-reasoning", &redacted_reasoning()),
    );
}

#[test]
fn the_single_vector_spells_out_the_contracts_bytes() {
    // One vector written out in full by hand, so a change in the digest's
    // layout fails here and not only in its own arithmetic above.
    let card = device_card(&single(), &proj());
    let want = format!(
        "nostromo-perri-decision/1\n{DECISION_ID}\n{NONCE}\n{OFFERED}\nsingle\nrequest_changes\n1\n\
         16:carefeed/web-app\t6463\t{}\t23:Retry the export upload\t6:dana-k\t418\tsuccess\t0\n\
         2\t1\t0\n\
         61:The retry loop has no backoff, so an outage spins the worker.\n\
         request_changes\t1\t2\t-\n\
         -\n",
        "a".repeat(40)
    );
    assert_eq!(String::from_utf8(card_digest_bytes(&card)).unwrap(), want);
}

#[test]
fn the_vectors_say_what_each_case_is_about() {
    let file = |name: &str| -> Value { serde_json::from_str(&read(name)).unwrap() };
    let protected = file("perri-card-digest-protected.json");
    assert_eq!(protected["card"]["reasoning"], "");
    assert_eq!(protected["card"]["reasoning_withheld"], true);
    assert_eq!(protected["card"]["prs"][0]["protected"], true);
    assert_eq!(protected["card"]["review"]["text_withheld"], "protected");
    assert_eq!(protected["card"]["answers"], json!(["leave"]));

    let batch = file("perri-card-digest-batch-3.json");
    assert_eq!(batch["card"]["prs"].as_array().unwrap().len(), 3);
    assert_eq!(batch["card"]["batch_label"], "dependency_bumps");
    assert_eq!(batch["card"]["answers"], json!(["approve", "leave"]));

    let non_ascii = file("perri-card-digest-non-ascii-title.json");
    let title = non_ascii["card"]["prs"][0]["title"].as_str().unwrap();
    assert_ne!(
        title.len(),
        title.chars().count(),
        "bytes and characters differ"
    );
    let bytes = URL_SAFE_NO_PAD
        .decode(non_ascii["bytes_b64"].as_str().unwrap())
        .unwrap();
    let text = String::from_utf8(bytes).unwrap();
    assert!(
        text.contains(&format!("\t{}:{title}\t", title.len())),
        "the title's length is its UTF-8 byte count: {text}"
    );

    let redacted = file("perri-card-digest-redacted-reasoning.json");
    let reasoning = redacted["card"]["reasoning"].as_str().unwrap();
    assert!(!reasoning.contains(LEAKED), "{reasoning}");
    assert!(reasoning.starts_with("The old token "));
    let bytes = URL_SAFE_NO_PAD
        .decode(redacted["bytes_b64"].as_str().unwrap())
        .unwrap();
    assert!(
        String::from_utf8(bytes)
            .unwrap()
            .contains(&format!("\n{}:{reasoning}\n", reasoning.len())),
        "the digest is over the redacted reasoning, as sent"
    );
}

// ── the review digest is job 1's ─────────────────────────────────────────────

#[test]
fn review_digest_for_matches_job_ones_review_digest_vectors() {
    let names: Vec<String> = std::fs::read_dir(dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("perri-review-digest-"))
        .collect();
    assert!(names.len() >= 4, "{names:?}");
    for name in names {
        let v: Value = serde_json::from_str(&read(&name)).unwrap();
        let want = v["digest"].as_str().unwrap();
        let review: Option<PostedReview> = serde_json::from_value(v["review"].clone()).unwrap();
        // The decision whose answer posts exactly that review.
        let (d, answer) = match &review {
            None => (single(), Answer::Leave),
            Some(r) if r == &PostedReview::bare_approval() => (single(), Answer::Approve),
            Some(r) => {
                let draft = ReviewDraft {
                    event: r.event,
                    body: r.body.clone(),
                    comments: r.comments.clone(),
                };
                let (rec, answer) = match r.event {
                    ReviewEvent::Approve => (Recommendation::Approve, Answer::Approve),
                    _ => (Recommendation::RequestChanges, Answer::RequestChanges),
                };
                let mut d = single();
                d.recommendation = rec;
                d.draft = Some(draft);
                (d, answer)
            }
        };
        assert_eq!(
            review_digest_for(&d, answer).as_deref(),
            Some(want),
            "{name}"
        );
    }
}

// ── the two signed verbs ─────────────────────────────────────────────────────

fn proof(action_id: &str, sig: &str) -> ActProof {
    ActProof {
        action_id: action_id.into(),
        created_at_ms: CREATED,
        sig: sig.into(),
    }
}

fn start_msg(sig: &str) -> ClientMsg {
    ClientMsg::DeviceActPerriStart {
        host: HOST.into(),
        proof: proof(START_ID, sig),
    }
}

/// The decide of [`single`]'s card, answered `request_changes`.
fn decide_msg(sig: &str) -> ClientMsg {
    let d = single();
    let card = device_card(&d, &proj());
    ClientMsg::DeviceActPerriDecide {
        host: HOST.into(),
        decision_id: d.id.clone(),
        card_digest: card.card_digest,
        review_digest: review_digest_for(&d, Answer::RequestChanges).unwrap(),
        nonce: d.nonce.clone(),
        answer: Answer::RequestChanges,
        proof: proof(DECIDE_ID, sig),
    }
}

/// The signed-bytes file of `msg`, whose body is `want_body` by the contract.
fn signed_file(
    kind: &str,
    msg: impl Fn(&str) -> ClientMsg,
    action_id: &str,
    want_body: &str,
) -> Value {
    let key = Key::a();
    let unsigned = msg("");
    let action = Action::of(&unsigned).unwrap();
    assert_eq!(action.body().into_owned(), want_body.as_bytes(), "{kind}");
    let want_bytes = format!(
        "nostromo-act/1\n{kind}\n{DEVICE}\n{HOST}\nperri\n{action_id}\n{CREATED}\n{}",
        sha_b64(want_body.as_bytes())
    );
    let bytes = signed_bytes(&action, DEVICE, HOST).unwrap();
    assert_eq!(bytes, want_bytes.as_bytes(), "{kind}");
    // A signature by key A over those bytes verifies with the daemon's check,
    // and not for another host or device.
    let signed = msg(&key.sign(&bytes));
    let action = Action::of(&signed).unwrap();
    assert!(action.verify(&key.public(), DEVICE, HOST), "{kind}");
    assert!(!action.verify(&key.public(), DEVICE, "sendai"), "{kind}");
    assert!(!action.verify(&key.public(), "dev-other", HOST), "{kind}");
    json!({
        "kind": kind, "device_id": DEVICE, "host": HOST, "tag": "perri",
        "action_id": action_id, "created_at_ms": CREATED,
        "body": want_body,
        "body_sha256": sha_b64(want_body.as_bytes()),
        "bytes_b64": URL_SAFE_NO_PAD.encode(&bytes),
    })
}

#[test]
fn the_signed_verbs_and_their_bytes_match_their_committed_files() {
    check(
        "perri-start-signed-bytes.json",
        &signed_file("perri_start", start_msg, START_ID, "perri_start"),
    );
    let d = single();
    let card = device_card(&d, &proj());
    let review = review_digest_for(&d, Answer::RequestChanges).unwrap();
    let body = format!(
        "{DECISION_ID}\n{}\n{review}\nrequest_changes\n{NONCE}",
        card.card_digest
    );
    check(
        "perri-decide-signed-bytes.json",
        &signed_file("perri_decide", decide_msg, DECIDE_ID, &body),
    );
    check(
        "client-device-act-perri-start.json",
        &start_msg(SIGNATURE_PLACEHOLDER),
    );
    check(
        "client-device-act-perri-decide.json",
        &decide_msg(SIGNATURE_PLACEHOLDER),
    );
}

#[test]
fn the_verb_goldens_decode_as_the_daemons_own_messages_and_name_nothing_else() {
    for name in [
        "client-device-act-perri-start.json",
        "client-device-act-perri-decide.json",
    ] {
        let text = read(name);
        let msg: ClientMsg = serde_json::from_str(&text).unwrap();
        assert_eq!(rendered(&msg), text, "{name} re-encodes identically");
    }
    // Exactly these keys: a start names no PR, agent, prompt or merge.
    let keys = |name: &str| -> Vec<String> {
        let v: Value = serde_json::from_str(&read(name)).unwrap();
        v.as_object().unwrap().keys().cloned().collect()
    };
    assert_eq!(
        keys("client-device-act-perri-start.json"),
        ["host", "proof", "type"]
    );
    assert_eq!(
        keys("client-device-act-perri-decide.json"),
        [
            "answer",
            "card_digest",
            "decision_id",
            "host",
            "nonce",
            "proof",
            "review_digest",
            "type"
        ]
    );
    // An answer no build knows (`merge`) decodes to `unknown` and is refused
    // as malformed before any signature is looked at.
    let mut v: Value = serde_json::from_str(&read("client-device-act-perri-decide.json")).unwrap();
    for word in ["merge", "approve_and_merge", "comment"] {
        v["answer"] = json!(word);
        let msg: ClientMsg = serde_json::from_value(v.clone()).unwrap();
        let action = Action::of(&msg).unwrap();
        assert_eq!(action.check_shape(), Err(ActRefusal::Malformed), "{word}");
    }
}

// ── the frames a device decodes ──────────────────────────────────────────────

fn run_wire() -> PerriRunWire {
    PerriRunWire {
        run_id: "RunRunRunRunRunRunRun0".into(),
        state: RunState::Running,
        failure: None,
        stop_detail: None,
        started_by: StartedBy::device("Rivera iPhone"),
        started_at_ms: 1_794_999_000_000,
        updated_at_ms: 1_794_999_900_000,
        ended_at_ms: None,
        total: 27,
        reviewed: 6,
        decided: 4,
        left_for_host: 2,
        waiting: 3,
    }
}

fn device_state() -> ServerMsg {
    let mut answered = single();
    answered.id = "ZyXwVuTsRqPoNmLkJiHgFe".into();
    answered.state = DecisionState::Posted;
    answered.ended_at = Some(Utc.with_ymd_and_hms(2026, 11, 18, 9, 45, 0).unwrap());
    answered.answered = Some(nostromo::data::perri_decisions::Answered {
        by: nostromo::data::perri_decisions::AnsweredBy {
            kind: nostromo::data::perri_decisions::AnsweredByKind::Device,
            name: "Rivera iPhone".into(),
        },
        answer: Answer::RequestChanges,
        at: Utc.with_ymd_and_hms(2026, 11, 18, 9, 44, 0).unwrap(),
        grant_id: None,
    });
    ServerMsg::PerriDeviceState {
        host: Some(HOST.into()),
        gate: PerriDeviceGate::Open,
        queue_count: 27,
        run: Some(PerriDeviceRun::of(&run_wire())),
        decisions: vec![
            device_card(&single(), &proj()),
            device_card(&protected(), &proj()),
            device_card(&batch_3(), &proj()),
            device_card(&answered, &proj()),
        ],
        updated_at_ms: 1_795_000_000_500,
    }
}

fn review_text() -> ServerMsg {
    ServerMsg::PerriReviewText {
        host: Some(HOST.into()),
        decision_id: DECISION_ID.into(),
        review: Some(rc_draft()),
        withheld: None,
    }
}

fn review_withheld() -> Value {
    let mut out = BTreeMap::new();
    for why in ReviewWithheld::ALL {
        out.insert(
            why.as_str().to_string(),
            ServerMsg::PerriReviewText {
                host: Some(HOST.into()),
                decision_id: DECISION_ID.into(),
                review: None,
                withheld: Some(*why),
            },
        );
    }
    serde_json::to_value(out).unwrap()
}

fn results() -> Value {
    let result = |state: ActState,
                  reason: Option<ActRefusal>,
                  by: Option<&str>,
                  choice: Option<&str>,
                  run_id: Option<&str>,
                  id: &str| ServerMsg::DeviceActResult {
        action_id: id.into(),
        host: HOST.into(),
        state,
        reason,
        at_ms: 1_795_000_001_000,
        server_time_ms: 1_795_000_001_050,
        by: by.map(str::to_owned),
        choice: choice.map(str::to_owned),
        revision: None,
        run_id: run_id.map(str::to_owned),
        tag: None,
    };
    let run = "RunRunRunRunRunRunRun0";
    let refused = |r| result(ActState::Refused, Some(r), None, None, None, DECIDE_ID);
    json!({
        "run_started": result(ActState::RunStarted, None, None, None, Some(run), START_ID),
        "run_in_progress": result(ActState::RunInProgress, None, None, None, Some(run), START_ID),
        "answered": result(ActState::Answered, None, Some("Rivera iPhone"), Some("request_changes"), None, DECIDE_ID),
        "answered_elsewhere": result(ActState::AnsweredElsewhere, None, Some("mac-b"), Some("approve"), None, DECIDE_ID),
        "perri_off": refused(ActRefusal::PerriOff),
        "perri_unavailable": refused(ActRefusal::PerriUnavailable),
        "decision_changed": refused(ActRefusal::DecisionChanged),
        "decision_stale": refused(ActRefusal::DecisionStale),
        "not_open": refused(ActRefusal::NotOpen),
        "not_answerable": refused(ActRefusal::NotAnswerable),
        "not_accepted": refused(ActRefusal::NotAccepted),
        "clock_skew": refused(ActRefusal::ClockSkew),
    })
}

#[test]
fn the_server_frames_match_their_committed_files() {
    check("server-perri-device-state.json", &device_state());
    check("server-perri-review-text.json", &review_text());
    check("server-perri-review-text-withheld.json", &review_withheld());
    check("server-device-act-result-perri.json", &results());
}

#[test]
fn the_server_goldens_decode_as_the_daemons_own_messages_and_reencode_identically() {
    for name in [
        "server-perri-device-state.json",
        "server-perri-review-text.json",
    ] {
        let text = read(name);
        let msg: ServerMsg = serde_json::from_str(&text).unwrap();
        assert_eq!(rendered(&msg), text, "{name}");
    }
    for name in [
        "server-perri-review-text-withheld.json",
        "server-device-act-result-perri.json",
    ] {
        let cases: BTreeMap<String, ServerMsg> = serde_json::from_str(&read(name)).unwrap();
        assert!(!cases.is_empty());
        for (case, msg) in cases {
            let json = serde_json::to_value(&msg).unwrap();
            match msg {
                ServerMsg::PerriReviewText {
                    review, withheld, ..
                } => {
                    assert!(review.is_none(), "{case}");
                    assert_eq!(withheld.map(|w| w.as_str()), Some(case.as_str()));
                }
                ServerMsg::DeviceActResult { state, run_id, .. } => {
                    let started = matches!(state, ActState::RunStarted | ActState::RunInProgress);
                    assert_eq!(run_id.is_some(), started, "{case}: {json}");
                    if !started {
                        assert!(json.get("run_id").is_none(), "{case}: no run_id key");
                    }
                }
                other => panic!("{case}: {other:?}"),
            }
        }
    }
    // The device's run card has no stop detail, even when the Mac's run has one.
    let state: Value = serde_json::from_str(&read("server-perri-device-state.json")).unwrap();
    assert!(state["run"].get("stop_detail").is_none());
    let mut failed = run_wire();
    failed.state = RunState::Failed;
    failed.failure = Some(nostromo::perri_run::RunFailure::PerriStopped);
    failed.stop_detail = Some(StopDetail::SpendCap);
    let card = serde_json::to_value(PerriDeviceRun::of(&failed)).unwrap();
    assert!(card.get("stop_detail").is_none(), "{card}");
    assert!(!card.to_string().contains("spend_cap"), "{card}");
    assert_eq!(card["failure"], "perri_stopped");
}

#[test]
fn an_older_reader_decodes_a_newer_daemons_values_as_unknown() {
    let mut v: Value = serde_json::from_str(&read("server-perri-device-state.json")).unwrap();
    v["gate"] = json!("paused_by_operator");
    v["decisions"][0]["review"]["text_withheld"] = json!("embargoed");
    let msg: ServerMsg = serde_json::from_value(v).unwrap();
    match msg {
        ServerMsg::PerriDeviceState {
            gate, decisions, ..
        } => {
            assert_eq!(gate, PerriDeviceGate::Unknown);
            assert_eq!(
                decisions[0].review.text_withheld,
                Some(nostromo::data::perri_decisions::device::TextWithheld::Unknown)
            );
        }
        other => panic!("{other:?}"),
    }
    let mut v: Value = serde_json::from_str(&read("server-perri-review-text.json")).unwrap();
    v["withheld"] = json!("redacted_by_policy");
    v["review"] = Value::Null;
    match serde_json::from_value::<ServerMsg>(v).unwrap() {
        ServerMsg::PerriReviewText { withheld, .. } => {
            assert_eq!(withheld, Some(ReviewWithheld::Unknown))
        }
        other => panic!("{other:?}"),
    }
}
