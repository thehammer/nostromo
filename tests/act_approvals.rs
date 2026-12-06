//! The device **Act tier, approvals**: an accepted Act phone sees a held
//! tool-permission prompt in full and answers it with a signed **Allow once** or
//! **Deny**, from outside the daemon (`docs/device-approvals.md`).
//!
//! The rig is `tests/support/act_world.rs` (a real primary, a paired phone on Act
//! accepted on a real personal satellite, that satellite's operator app, and a
//! hermetic fake `claude` behind a focus). Each case below is adversarial: the
//! request stays held unless the case says otherwise, nothing reaches the CLI,
//! and the device is told the closed code the case names.
//!
//! The device's side is written out here independently of the daemon: the signed
//! bytes are the Act contract's with kind `approve` and the body
//! `"{card_id}\n{card_digest}\n{answer}\n{nonce}"`, and the card digest is
//! recomputed from the card as the phone rendered it.

#![recursion_limit = "512"]
#![allow(
    dead_code,
    unused_imports,
    clippy::type_complexity,
    clippy::result_large_err,
    clippy::too_many_arguments
)]

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;

include!("support/act_world.rs");

include!("support/approvals_helpers.rs");

// ═════════════════════════════════════════════════════════════════════════════
// the happy path (case 19)
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_allow_writes_exactly_one_allow_and_is_attributed_to_the_device() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("ok_ls", "ls -la").await;
    let card = w.next_card().await;
    assert_eq!(
        card.card_id,
        URL_SAFE_NO_PAD.encode(Sha256::digest(wire.request_id.as_bytes()))
    );
    assert_eq!(card.deny_only, None);
    assert_eq!(card.tool_name, "Bash");
    assert_eq!(card_text(&card), "ls -la");
    assert_eq!(card.card_digest, digest_from_render(&card));

    let msg = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&msg).await,
        vec![received(), answered(PHONE, "allow_once")]
    );
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
    let answers = cli_answers(&w.fake);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["behavior"], "allow");

    // The Mac is told who answered, and how.
    let resolved = app_within(&mut w.app, TWO_SECONDS, "approval_resolved", |m| {
        matches!(m, ServerMsg::ApprovalResolved { .. })
    })
    .await;
    let ServerMsg::ApprovalResolved {
        outcome,
        by_window,
        by_device,
        ..
    } = resolved
    else {
        unreachable!()
    };
    assert_eq!(outcome, "allowed_once");
    assert_eq!(by_device.as_deref(), Some(PHONE));
    assert_eq!(by_window, None);

    // The approvals audit names the device the way a question's answer does.
    let entries = w
        .sat
        .broker
        .audit()
        .read(
            chrono::Utc::now() - chrono::Duration::days(1)
                ..chrono::Utc::now() + chrono::Duration::days(1),
            &nostromo::approvals::audit::AuditFilter::default(),
        )
        .unwrap();
    let outcomes: Vec<_> = entries
        .iter()
        .filter_map(|e| match &e.event {
            nostromo::approvals::audit::Event::Outcome {
                outcome, by_window, ..
            } if e.request_id.as_deref() == Some(wire.request_id.as_str()) => {
                Some((outcome.clone(), by_window.clone()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        outcomes,
        vec![("allowed_once".to_string(), Some(format!("device:{PHONE}")))]
    );

    // Device activity: one approved_request line that holds a result, no text.
    let log = entries_of(&sat_log(&w.sat));
    let done: Vec<_> = log
        .iter()
        .filter(|e| {
            e.kind == nostromo::ipc::act::ActivityKind::ApprovedRequest
                && e.result == Some(ActState::Answered)
        })
        .collect();
    assert_eq!(done.len(), 1, "{log:#?}");
    let raw = raw_log(&sat_log(&w.sat));
    assert!(!raw.contains("ls -la"), "{raw}");
    // And the tracing logs: the request was held and answered; none of it quotes the command.
    assert!(!captured_logs().contains("ls -la"));
}

#[tokio::test]
async fn a_deny_writes_a_deny_and_is_attributed_too() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("deny_ls", "ls -la").await;
    let card = w.next_card().await;
    let msg = w.approve_msg(&card, "deny");
    assert_eq!(w.run(&msg).await, vec![received(), answered(PHONE, "deny")]);
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
    assert_eq!(cli_answers(&w.fake)[0]["behavior"], "deny");
    let resolved = app_within(&mut w.app, TWO_SECONDS, "approval_resolved", |m| {
        matches!(m, ServerMsg::ApprovalResolved { .. })
    })
    .await;
    let ServerMsg::ApprovalResolved {
        request_id,
        outcome,
        by_device,
        ..
    } = resolved
    else {
        unreachable!()
    };
    assert_eq!(request_id, wire.request_id);
    assert_eq!(outcome, "denied");
    assert_eq!(by_device.as_deref(), Some(PHONE));
    let log = entries_of(&sat_log(&w.sat));
    assert!(log.iter().any(|e| {
        e.kind == nostromo::ipc::act::ActivityKind::DeniedRequest
            && e.result == Some(ActState::Answered)
    }));
}

// ═════════════════════════════════════════════════════════════════════════════
// forgeries and stale answers (cases 1-4, 7)
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_forged_stale_or_altered_answer_is_refused_and_the_request_stays_held() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("forge", "ls -la").await;
    let card = w.next_card().await;
    let digest = digest_from_render(&card);
    let now = w.now_ms();

    // 1. A signature of random bytes.
    let mut msg = w.approve_msg(&card, "allow_once");
    if let ClientMsg::DeviceActApprove { proof, .. } = &mut msg {
        proof.sig = URL_SAFE_NO_PAD.encode([7u8; 70]);
    }
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::BadProof)]);

    // 2. A valid signature by a different key.
    let other = DeviceKey::new();
    let msg = Signer::new(&other, &w.phone.id).approve(HOST, TAG, &card, "allow_once", now);
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::BadProof)]);

    // 3. Signed for host `sendai`, sent to this one.
    let id = fresh_action_id();
    let body = approve_body(&card.card_id, &digest, "allow_once", &card.nonce);
    let msg = ClientMsg::DeviceActApprove {
        host: HOST.into(),
        tag: TAG.into(),
        card_id: card.card_id.clone(),
        card_digest: digest.clone(),
        nonce: card.nonce.clone(),
        answer: DeviceApproveAnswer::AllowOnce,
        proof: w
            .signer()
            .proof("approve", "sendai", TAG, body.as_bytes(), &id, now),
    };
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::BadProof)]);

    // 4. 61 s old, and 11 s in the future.
    let msg = w
        .signer()
        .approve(HOST, TAG, &card, "allow_once", now - 61_000);
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::Expired)]);
    let msg = w
        .signer()
        .approve(HOST, TAG, &card, "allow_once", now + 11_000);
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::ClockSkew)]);

    // 7. A nonce that is not the request's, and a digest that is not its text's:
    // each signed correctly, each refused by the satellite.
    let msg = w.signer().approve_raw(
        HOST,
        TAG,
        &card.card_id,
        &digest,
        "AAAAAAAAAAAAAAAAAAAAAA",
        "allow_once",
        now,
    );
    assert_eq!(
        w.run(&msg).await,
        vec![received(), refused(ActRefusal::RequestChanged)]
    );
    let msg = w.signer().approve_raw(
        HOST,
        TAG,
        &card.card_id,
        &"A".repeat(43),
        &card.nonce,
        "allow_once",
        now,
    );
    assert_eq!(
        w.run(&msg).await,
        vec![received(), refused(ActRefusal::RequestChanged)]
    );
    // A text changed after display: the digest of a card with another command.
    let mut altered = card.clone();
    altered.display = ApprovalDisplay::build(
        nostromo::approvals::request::ToolKind::Bash,
        &json!({"command": "rm -rf ~"}),
    );
    let msg = w.signer().approve_raw(
        HOST,
        TAG,
        &card.card_id,
        &digest_from_render(&altered),
        &card.nonce,
        "allow_once",
        now,
    );
    assert_eq!(
        w.run(&msg).await,
        vec![received(), refused(ActRefusal::RequestChanged)]
    );
    // A signature made before the request existed.
    let msg = w.signer().approve(
        HOST,
        TAG,
        &card,
        "allow_once",
        card.created_at_ms.saturating_sub(5_000),
    );
    assert_eq!(
        w.run(&msg).await,
        vec![received(), refused(ActRefusal::RequestChanged)]
    );

    // Through all of it nothing reached the CLI and the request is still held.
    assert!(w.cli_untouched());
    assert!(w.is_held(&wire.tool_use_id));

    // A genuine answer takes. (59 s old is fresh and 60.001 s is not: see the
    // unit test of `check_fresh_for`; an answer cannot be older than its
    // request, so a live card cannot show it end to end.)
    let msg = w.signer().approve(HOST, TAG, &card, "deny", w.now_ms());
    assert_eq!(w.run(&msg).await, vec![received(), answered(PHONE, "deny")]);
    // The refusals are in the approvals audit (closed facts) and in the Device activity.
    let audit = w
        .sat
        .broker
        .audit()
        .read(
            chrono::Utc::now() - chrono::Duration::days(1)
                ..chrono::Utc::now() + chrono::Duration::days(1),
            &nostromo::approvals::audit::AuditFilter::default(),
        )
        .unwrap();
    let refused_events = audit
        .iter()
        .filter(|e| {
            matches!(
                e.event,
                nostromo::approvals::audit::Event::DeviceApprovalRefused { .. }
            )
        })
        .count();
    assert!(refused_events >= 4, "{refused_events}");
}

#[tokio::test]
async fn an_answer_with_a_rule_or_a_note_is_malformed() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    w.hold_bash("malformed", "ls").await;
    let card = w.next_card().await;
    // On the wire, an answer that is not one of the two values decodes as
    // unknown and is refused `malformed` by the primary.
    for answer in [
        "allow_session",
        "allow_always",
        "deny_with_note",
        "deny_and_stop",
    ] {
        let id = fresh_action_id();
        let body = approve_body(
            &card.card_id,
            &digest_from_render(&card),
            answer,
            &card.nonce,
        );
        let proof = w
            .signer()
            .proof("approve", HOST, TAG, body.as_bytes(), &id, w.now_ms());
        let frame = json!({
            "type": "device_act_approve",
            "host": HOST, "tag": TAG,
            "card_id": card.card_id, "card_digest": digest_from_render(&card),
            "nonce": card.nonce, "answer": answer,
            "proof": { "action_id": proof.action_id, "created_at_ms": proof.created_at_ms, "sig": proof.sig },
        });
        w.phone.conn.send_text(frame.to_string()).await;
        assert_eq!(
            w.phone.story(&id).await,
            vec![refused(ActRefusal::Malformed)],
            "{answer}"
        );
    }
    assert!(w.cli_untouched());
    // The verb has no field that could carry a rule or a note: this literal
    // lists every field, so a new one would not compile here.
    let _ = |c: &DeviceApprovalCardWire| ClientMsg::DeviceActApprove {
        host: String::new(),
        tag: String::new(),
        card_id: c.card_id.clone(),
        card_digest: String::new(),
        nonce: String::new(),
        answer: DeviceApproveAnswer::Deny,
        proof: ActProof {
            action_id: String::new(),
            created_at_ms: 0,
            sig: String::new(),
        },
    };
}

// ═════════════════════════════════════════════════════════════════════════════
// who may see and answer (cases 8-12)
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_watch_tier_device_gets_no_card_and_its_approve_is_not_act() {
    let mut w = World::new().await;
    w.enable_approvals();
    let mut watch = Phone::new(&w.primary, "Watch iPad").await;
    watch
        .conn
        .send(&ClientMsg::FocusList {
            host: Some(HOST.into()),
        })
        .await;
    watch
        .conn
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    watch
        .conn
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: Some(HOST.into()),
            approval_cards: true,
        })
        .await;
    watch
        .conn
        .next_matching("the transcript snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await;
    let wire = w.hold_bash("watch", "ls").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    watch.conn.sync().await;
    let frames = watch.conn.take_all();
    assert!(
        !frames
            .iter()
            .any(|m| card_of(m).is_some() || approvals_gate_of(m).is_some()),
        "{frames:#?}"
    );
    let signer = Signer::new(&w.key, &watch.id);
    let fake_card = fake_card(&wire);
    let msg = signer.approve(HOST, TAG, &fake_card, "allow_once", w.now_ms());
    let id = approve_id(&msg);
    watch.conn.send(&msg).await;
    assert_eq!(watch.story(&id).await, vec![refused(ActRefusal::NotAct)]);
    assert!(w.cli_untouched());
}

#[tokio::test]
async fn an_unaccepted_device_gets_no_card_and_is_not_accepted() {
    let mut w = World::new().await;
    w.enable_approvals();
    // A second phone holds Act but this Mac has not accepted it.
    let mut other = Phone::new(&w.primary, "Unaccepted iPhone").await;
    let other_key = DeviceKey::new();
    grant_act(&mut w.admin, &mut other, &other_key).await;
    other
        .conn
        .send(&ClientMsg::FocusList {
            host: Some(HOST.into()),
        })
        .await;
    other
        .conn
        .next_matching("the focus list", |m| {
            matches!(m, ServerMsg::FocusListResp { .. })
        })
        .await;
    other
        .conn
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: Some(HOST.into()),
            approval_cards: true,
        })
        .await;
    other
        .conn
        .next_matching("the transcript snapshot", |m| {
            matches!(m, ServerMsg::SessionTurns { .. })
        })
        .await;
    let wire = w.hold_bash("unaccepted", "ls").await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    other.conn.sync().await;
    let frames = other.conn.take_all();
    assert!(
        !frames
            .iter()
            .any(|m| card_of(m).is_some() || approvals_gate_of(m).is_some()),
        "{frames:#?}"
    );
    let fake_card = fake_card(&wire);
    let msg =
        Signer::new(&other_key, &other.id).approve(HOST, TAG, &fake_card, "allow_once", w.now_ms());
    let id = approve_id(&msg);
    other.conn.send(&msg).await;
    assert_eq!(
        other.story(&id).await,
        vec![refused(ActRefusal::NotAccepted)]
    );
    assert!(w.cli_untouched());
}

#[tokio::test]
async fn a_network_steered_session_is_closed_to_cards_and_answers() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    w.sat
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_network_driven(TAG);
    let wire = w.hold_bash("steered", "ls").await;
    let m = w
        .phone_sees(Duration::from_secs(10), "the closed approvals gate", |m| {
            approvals_gate_of(m) == Some(ApprovalsGate::FocusClosed)
        })
        .await;
    assert_eq!(approvals_gate_of(&m), Some(ApprovalsGate::FocusClosed));
    w.no_card_arrives(Duration::from_millis(1000)).await;
    let fake_card = fake_card(&wire);
    let msg = w.approve_msg(&fake_card, "allow_once");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.cli_untouched());
}

#[tokio::test]
async fn the_per_focus_switch_closes_the_focus_to_cards_and_answers() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("perfocus", "ls").await;
    let card = w.next_card().await;
    w.app.set_gate(TAG, false).await;
    let msg = w.approve_msg(&card, "allow_once");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.cli_untouched());
    assert!(w.is_held(&wire.tool_use_id));
}

#[tokio::test]
async fn a_protected_repository_is_never_answerable() {
    // Protected on this Mac: the attach itself is refused, and so is an approve.
    let mut w = World::new_with(Opts {
        phi_repos: Some(vec!["blog".into()]),
        ..Opts::default()
    })
    .await;
    w.enable_approvals();
    w.phone
        .conn
        .send(&ClientMsg::FocusList {
            host: Some(HOST.into()),
        })
        .await;
    w.phone
        .conn
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: Some(HOST.into()),
            approval_cards: true,
        })
        .await;
    let wire = w.hold_bash("protected", "ls").await;
    w.no_card_arrives(Duration::from_millis(1500)).await;
    let fake_card = fake_card(&wire);
    let msg = w.approve_msg(&fake_card, "allow_once");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.cli_untouched());
}

#[tokio::test]
async fn a_protected_repository_left_off_the_effective_list_is_answerable() {
    // `phi_repos_exempt` takes a built-in name off the list this Mac enforces.
    let mut w = World::new_with(Opts {
        phi_repos: Some(vec![]),
        ..Opts::default()
    })
    .await;
    w.enable_approvals();
    w.attach_cards().await;
    w.hold_bash("exempt", "ls").await;
    let card = w.next_card().await;
    let msg = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&msg).await,
        vec![received(), answered(PHONE, "allow_once")]
    );
}

#[tokio::test]
async fn a_mac_that_shares_no_transcripts_is_closed() {
    let mut w = World::new_with(Opts {
        no_transcripts: true,
        ..Opts::default()
    })
    .await;
    w.enable_approvals();
    w.phone
        .conn
        .send(&ClientMsg::FocusList {
            host: Some(HOST.into()),
        })
        .await;
    w.phone
        .conn
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: Some(HOST.into()),
            approval_cards: true,
        })
        .await;
    let wire = w.hold_bash("notranscripts", "ls").await;
    w.no_card_arrives(Duration::from_millis(1500)).await;
    let fake_card = fake_card(&wire);
    let msg = w.approve_msg(&fake_card, "allow_once");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::FocusClosed)]);
    assert!(w.cli_untouched());
}

#[tokio::test]
async fn the_switch_gates_cards_and_answers_live() {
    let mut w = World::new().await;
    w.attach_cards().await;
    // Off (the default): the gate says so, no card, and an approve is refused.
    let m = w
        .phone_sees(Duration::from_secs(10), "the switched-off gate", |m| {
            approvals_gate_of(m) == Some(ApprovalsGate::SwitchedOff)
        })
        .await;
    assert_eq!(approvals_gate_of(&m), Some(ApprovalsGate::SwitchedOff));
    let wire = w.hold_bash("switch", "ls").await;
    w.no_card_arrives(Duration::from_millis(1000)).await;
    let fake_card = fake_card(&wire);
    let msg = w.approve_msg(&fake_card, "allow_once");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::ApprovalsOff)]);
    assert!(w.cli_untouched());

    // The Mac's app turns it on: the card arrives.
    let nonce = w.app.nonce.clone();
    w.app
        .send(&ClientMsg::DeviceApprovalsSet {
            request_id: request_id(),
            enabled: true,
            operator_nonce: Some(nonce),
        })
        .await;
    let state = app_within(&mut w.app, TWO_SECONDS, "the switch's state", |m| {
        matches!(m, ServerMsg::DeviceApprovalsState { .. })
    })
    .await;
    assert!(matches!(
        state,
        ServerMsg::DeviceApprovalsState {
            enabled: Some(true),
            error: None,
            ..
        }
    ));
    let card = w.next_card().await;

    // Off again while the card is shown: the next answer is refused.
    w.disable_approvals();
    let msg = w.approve_msg(&card, "allow_once");
    assert_eq!(w.run(&msg).await, vec![refused(ActRefusal::ApprovalsOff)]);
    assert!(w.cli_untouched());
}

// ═════════════════════════════════════════════════════════════════════════════
// Deny-only kinds (case 13)
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_allow_for_a_deny_only_card_is_refused_and_a_deny_of_it_succeeds() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let long_chars = format!("echo {}", "a".repeat(4_001 - 5));
    let long_lines = vec!["echo a"; 81].join("\n");
    let secret =
        "curl -H 'Authorization: Bearer ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8' https://x";
    let rows: Vec<(&str, String, DenyOnly)> = vec![
        ("ssh", "ssh host ls".into(), DenyOnly::RemoteCommand),
        // (The production-shell guard holds back `aws ecs execute-command` and
        // `tmux send-keys` before any card: the unit tests of the classifier
        // cover those spellings.)
        ("aws", "aws s3 ls".into(), DenyOnly::RemoteCommand),
        ("split", "aws s3 \\\nls".into(), DenyOnly::RemoteCommand),
        ("tmux", "tmux ls".into(), DenyOnly::RemoteCommand),
        ("nested", "echo $(ssh h id)".into(), DenyOnly::RemoteCommand),
        ("rlo", "echo a\u{202E}b".into(), DenyOnly::HiddenCharacters),
        ("zwsp", "echo a\u{200B}b".into(), DenyOnly::HiddenCharacters),
        ("nbsp", "echo a\u{00A0}b".into(), DenyOnly::HiddenCharacters),
        ("bell", "echo a\u{0007}b".into(), DenyOnly::HiddenCharacters),
        ("chars", long_chars, DenyOnly::TooLong),
        ("lines", long_lines, DenyOnly::TooLong),
        ("secret", secret.into(), DenyOnly::Secret),
    ];
    for (name, command, why) in rows {
        let wire = w.hold_bash(&format!("deny_only_{name}"), &command).await;
        let card = w.next_card().await;
        assert_eq!(card.deny_only, Some(why), "{name}");
        if why == DenyOnly::TooLong {
            assert!(card.text_omitted && card.display.lines.is_empty(), "{name}");
        }
        if why == DenyOnly::Secret {
            assert!(
                !card_text(&card).contains("ghp_a1B2"),
                "{}",
                card_text(&card)
            );
            assert!(!serde_json::to_string(&card).unwrap().contains("ghp_a1B2"));
        }
        let allow = w.approve_msg(&card, "allow_once");
        assert_eq!(
            w.run(&allow).await,
            vec![received(), refused(ActRefusal::DenyOnly)],
            "{name}"
        );
        assert!(w.is_held(&wire.tool_use_id), "{name}: still held");
        // The CLI has only ever been written denies (this row's Allow wrote nothing).
        assert!(
            cli_answers(&w.fake).iter().all(|a| a["behavior"] == "deny") && !stdin_allows(&w.fake),
            "{name}"
        );
        let deny = w.approve_msg(&card, "deny");
        assert_eq!(
            w.run(&deny).await,
            vec![received(), answered(PHONE, "deny")],
            "{name}"
        );
        Rig::wait_until("the CLI to hear the deny", || {
            cli_answers(&w.fake)
                .last()
                .is_some_and(|a| a["behavior"] == "deny")
        })
        .await;
        let before = cli_answers(&w.fake).len();
        assert!(before >= 1);
    }

    // A guard-held (safety check) request and a settings write: Deny-only.
    let wire = w
        .hold(
            "safety",
            "Bash",
            json!({ "command": "echo 127.0.0.1 evil >> /etc/hosts", "description": "d" }),
            Some(("safetyCheck", Some("/etc/hosts"))),
        )
        .await;
    let card = w.next_card().await;
    assert_eq!(card.deny_only, Some(DenyOnly::StaysOnHost));
    let allow = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&allow).await,
        vec![received(), refused(ActRefusal::DenyOnly)]
    );
    assert!(w.is_held(&wire.tool_use_id));
    let deny = w.approve_msg(&card, "deny");
    assert_eq!(
        w.run(&deny).await,
        vec![received(), answered(PHONE, "deny")]
    );

    // Exactly 4,000 scalars and exactly 80 lines are allowed.
    for (name, command) in [
        ("at_chars", format!("echo {}", "a".repeat(4_000 - 5))),
        ("at_lines", vec!["echo a"; 80].join("\n")),
    ] {
        w.hold_bash(name, &command).await;
        let card = w.next_card().await;
        assert_eq!(card.deny_only, None, "{name}");
        let deny = w.approve_msg(&card, "deny");
        assert_eq!(
            w.run(&deny).await,
            vec![received(), answered(PHONE, "deny")],
            "{name}"
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// first answer wins (cases 14-16)
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn the_mac_answers_first_and_a_late_allow_is_told_who_won() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("mac_first", "ls").await;
    let card = w.next_card().await;
    w.app.deny(&wire.request_id).await;
    Rig::wait_until("the Mac's deny to land", || !w.is_held(&wire.tool_use_id)).await;
    let msg = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&msg).await,
        vec![received(), answered_elsewhere(HOST, Some("deny"))]
    );
    // Nothing was allowed.
    assert!(!stdin_allows(&w.fake));
}

#[tokio::test]
async fn the_device_answers_first_and_the_mac_is_told_already_resolved() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("device_first", "ls").await;
    let card = w.next_card().await;
    let msg = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&msg).await,
        vec![received(), answered(PHONE, "allow_once")]
    );
    // The Mac saw who answered (by_device), then its own late answer is refused.
    let resolved = app_within(&mut w.app, TWO_SECONDS, "approval_resolved", |m| {
        matches!(m, ServerMsg::ApprovalResolved { .. })
    })
    .await;
    assert!(matches!(
        resolved,
        ServerMsg::ApprovalResolved { by_device: Some(ref d), ref outcome, .. }
            if d == PHONE && outcome == "allowed_once"
    ));
    w.app.deny(&wire.request_id).await;
    let refusal = app_within(
        &mut w.app,
        TWO_SECONDS,
        "the Mac's late answer refused",
        |m| matches!(m, ServerMsg::ApprovalAnswerRefused { .. }),
    )
    .await;
    let ServerMsg::ApprovalAnswerRefused { code, outcome, .. } = refusal else {
        unreachable!()
    };
    assert_eq!(code, AnswerRefusal::AlreadyResolved);
    assert_eq!(outcome.as_deref(), Some("allowed_once"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        cli_answers(&w.fake).len(),
        1,
        "the CLI heard exactly one answer"
    );
}

#[tokio::test]
async fn a_replayed_answer_is_told_its_state_and_a_new_one_who_won() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    w.hold_bash("replay", "ls").await;
    let card = w.next_card().await;
    let msg = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&msg).await,
        vec![received(), answered(PHONE, "allow_once")]
    );
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
    // The same action id again: its recorded state, nothing more.
    let id = approve_id(&msg);
    w.phone.conn.send(&msg).await;
    let again = w.phone.until(&id, ActState::Answered).await;
    assert_eq!(again.last(), Some(&answered(PHONE, "allow_once")));
    // A new action id with the same card after it was answered.
    let second = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&second).await,
        vec![received(), answered_elsewhere(PHONE, Some("allow_once"))]
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(cli_answers(&w.fake).len(), 1);
}

#[tokio::test]
async fn two_devices_race_and_exactly_one_answer_takes_effect() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    // A second accepted Act phone.
    let mut other = Phone::new(&w.primary, "Second iPad").await;
    let other_key = DeviceKey::new();
    grant_act(&mut w.admin, &mut other, &other_key).await;
    w.app.accept_and_check(&other.id, &other_key, true).await;
    other
        .state("the host accepting", |s| s.hosts == [HOST])
        .await;
    w.hold_bash("race", "ls").await;
    let card = w.next_card().await;
    let first = w.approve_msg(&card, "allow_once");
    let second =
        Signer::new(&other_key, &other.id).approve(HOST, TAG, &card, "allow_once", w.now_ms());
    let (id1, id2) = (approve_id(&first), approve_id(&second));
    w.phone.conn.send(&first).await;
    other.conn.send(&second).await;
    let a = w.phone.story(&id1).await;
    let b = other.story(&id2).await;
    let outcomes = [a.last().unwrap().clone(), b.last().unwrap().clone()];
    let won = outcomes
        .iter()
        .filter(|o| o.0 == ActState::Answered)
        .count();
    let lost = outcomes
        .iter()
        .filter(|o| o.0 == ActState::AnsweredElsewhere)
        .count();
    assert_eq!((won, lost), (1, 1), "{outcomes:?}");
    let loser = outcomes
        .iter()
        .find(|o| o.0 == ActState::AnsweredElsewhere)
        .unwrap();
    let winner_name = if a.last().unwrap().0 == ActState::Answered {
        PHONE
    } else {
        "Second iPad"
    };
    assert_eq!(loser.2.as_deref(), Some(winner_name));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(cli_answers(&w.fake).len(), 1);
}

// ═════════════════════════════════════════════════════════════════════════════
// timeout (case 17), the question verb (case 20)
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_allow_after_the_macs_timeout_is_told_timed_out() {
    let mut w = World::new_with(Opts {
        timeout: Some(Duration::from_secs(5)),
        ..Opts::default()
    })
    .await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("timeout", "ls").await;
    let card = w.next_card().await;
    Rig::wait_until("the request to time out", || !w.is_held(&wire.tool_use_id)).await;
    let msg = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&msg).await,
        vec![received(), refused(ActRefusal::TimedOut)]
    );
    assert!(!stdin_allows(&w.fake));
}

#[tokio::test]
async fn the_question_verb_still_refuses_a_tool_prompt() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("qverb", "ls").await;
    w.next_card().await;
    let msg = w.answer_msg(Some(&wire.tool_use_id), "t1", 0, 0, "Yes");
    let story = w.run(&msg).await;
    assert_eq!(
        story.last().map(|o| (o.0, o.1)),
        Some((ActState::Refused, Some(ActRefusal::NotAnswerable))),
        "{story:?}"
    );
    assert!(w.is_held(&wire.tool_use_id));
    assert!(w.cli_untouched());
}

// ═════════════════════════════════════════════════════════════════════════════
// the switch (the Mac's "Approvals from devices")
// ═════════════════════════════════════════════════════════════════════════════

impl App {
    /// `DeviceApprovalsSet`, answered with the state frame for its request id.
    async fn set_approvals(&mut self, enabled: bool, nonce: Option<String>) -> ServerMsg {
        let rid = request_id();
        self.send(&ClientMsg::DeviceApprovalsSet {
            request_id: rid.clone(),
            enabled,
            operator_nonce: nonce,
        })
        .await;
        self.next_matching("the switch's state", move |m| {
            matches!(m, ServerMsg::DeviceApprovalsState { request_id: Some(r), .. } if *r == rid)
        })
        .await
    }
}

fn state_of(
    m: &ServerMsg,
) -> (
    Option<bool>,
    Option<nostromo::ipc::protocol::DeviceApprovalsError>,
) {
    match m {
        ServerMsg::DeviceApprovalsState { enabled, error, .. } => (*enabled, *error),
        other => panic!("not a state: {other:?}"),
    }
}

#[tokio::test]
async fn only_the_verified_app_with_its_nonce_changes_the_switch_and_it_is_audited() {
    use nostromo::ipc::protocol::DeviceApprovalsError as E;
    let mut w = World::new().await;
    let switch = Arc::clone(w.sat.server.device_approvals());
    assert!(!switch.enabled(), "off by default");

    // Without the connection's nonce: refused, nothing changes.
    let reply = w.app.set_approvals(true, None).await;
    assert_eq!(state_of(&reply), (None, Some(E::NotOperatorApp)));
    let reply = w
        .app
        .set_approvals(true, Some("a-nonce-that-is-not-its-own".into()))
        .await;
    assert_eq!(state_of(&reply), (None, Some(E::NotOperatorApp)));
    assert!(!switch.enabled());

    // A plain local process, even with the right-looking verb: refused.
    let mut plain = Rig::unix_at(&w.sat.socket, vec![]).await;
    plain
        .send(&ClientMsg::DeviceApprovalsSet {
            request_id: "plain".into(),
            enabled: true,
            operator_nonce: Some(w.app.nonce.clone()),
        })
        .await;
    let reply = plain
        .next_matching("the refusal", |m| {
            matches!(m, ServerMsg::DeviceApprovalsState { .. })
        })
        .await;
    assert_eq!(state_of(&reply), (None, Some(E::NotOperatorApp)));
    assert!(!switch.enabled());

    // A TCP peer of the primary: the network policy refuses the verb.
    let mut tcp = w.primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    tcp.send(&ClientMsg::DeviceApprovalsSet {
        request_id: "tcp".into(),
        enabled: true,
        operator_nonce: None,
    })
    .await;
    tcp.sync().await;
    let frames = tcp.take_all();
    assert!(
        !frames
            .iter()
            .any(|m| matches!(m, ServerMsg::DeviceApprovalsState { .. })),
        "{frames:?}"
    );
    assert!(!w.primary.server.device_approvals().enabled());

    // The app with its nonce: applied, answered, audited.
    let nonce = w.app.nonce.clone();
    let reply = w.app.set_approvals(true, Some(nonce.clone())).await;
    assert_eq!(state_of(&reply), (Some(true), None));
    assert!(switch.enabled());
    let audit = w
        .sat
        .broker
        .audit()
        .read(
            chrono::Utc::now() - chrono::Duration::days(1)
                ..chrono::Utc::now() + chrono::Duration::days(1),
            &nostromo::approvals::audit::AuditFilter::default(),
        )
        .unwrap();
    assert!(audit.iter().any(|e| matches!(
        &e.event,
        nostromo::approvals::audit::Event::DeviceApprovalsSwitched { enabled: true, by }
            if by == "operator_app"
    )));
    // It can be read back, and turned off again.
    let rid = request_id();
    w.app
        .send(&ClientMsg::DeviceApprovalsGet {
            request_id: rid.clone(),
        })
        .await;
    let got = w
        .app
        .next_matching("the state", move |m| {
            matches!(m, ServerMsg::DeviceApprovalsState { request_id: Some(r), .. } if *r == rid)
        })
        .await;
    assert_eq!(state_of(&got), (Some(true), None));
    let reply = w.app.set_approvals(false, Some(nonce)).await;
    assert_eq!(state_of(&reply), (Some(false), None));
    assert!(!switch.enabled());
}

#[tokio::test]
async fn a_switch_that_cannot_be_saved_applies_nothing() {
    use nostromo::ipc::protocol::DeviceApprovalsError as E;
    let mut w = World::new().await;
    let switch = Arc::clone(w.sat.server.device_approvals());
    // A config path that cannot be written: a directory sits where the file goes.
    let bad = w.sat.tmp.path().join("config-is-a-dir");
    std::fs::create_dir_all(bad.join("config.toml")).unwrap();
    switch.configure(false, Some(bad.join("config.toml")));
    let nonce = w.app.nonce.clone();
    let reply = w.app.set_approvals(true, Some(nonce)).await;
    assert_eq!(state_of(&reply), (Some(false), Some(E::SaveFailed)));
    assert!(!switch.enabled(), "nothing was applied");
}

#[tokio::test]
async fn a_refused_switch_read_does_not_reveal_the_switch() {
    use nostromo::ipc::protocol::DeviceApprovalsError as E;
    let w = World::new().await;
    let switch = Arc::clone(w.sat.server.device_approvals());
    switch.configure(true, None);
    assert!(switch.enabled());
    let mut plain = Rig::unix_at(&w.sat.socket, vec![]).await;
    plain
        .send(&ClientMsg::DeviceApprovalsGet {
            request_id: "plain-get".into(),
        })
        .await;
    let reply = plain
        .next_matching("the refusal", |m| {
            matches!(m, ServerMsg::DeviceApprovalsState { .. })
        })
        .await;
    assert_eq!(state_of(&reply), (None, Some(E::NotOperatorApp)));
    let wire = serde_json::to_value(&reply).unwrap();
    assert!(wire.get("enabled").is_none(), "{wire}");
}

// ═════════════════════════════════════════════════════════════════════════════
// a satellite cannot push a card past the primary's checks
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_card_a_satellite_sends_anyway_is_dropped_unless_the_requester_may_have_it() {
    let primary = Rig::new().await;
    let mut kobe = raw_sat(&primary, "kobe", Egress::Personal).await;
    // The raw satellite publishes the focus so an attach is routed to it.
    let meta: nostromo::ipc::protocol::FocusMeta = serde_json::from_value(json!({
        "tag": TAG, "display_name": "d", "agent_name": "cody", "is_built_in": false,
    }))
    .unwrap();
    kobe.send(&UplinkFrame::Publish {
        msg: ServerMsg::FocusCreated {
            meta,
            host: Some("kobe".into()),
        },
    })
    .await;
    // A watch-tier phone asks for cards on that focus.
    let minted = primary.mint_device("Watch phone");
    let mut phone = primary.device(&minted.token, &[], vec![]).await;
    Rig::wait_until("the focus to be published", || {
        primary.hub.router().is_connected("kobe")
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    phone
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: Some("kobe".into()),
            approval_cards: true,
        })
        .await;
    let request = kobe
        .next("the routed attach", |f| f["uplink"] == "request")
        .await;
    let id = request["id"].as_str().unwrap().to_string();
    // The satellite answers with a card and an approvals gate regardless.
    let card = nostromo::approvals::device::card_for(
        DeviceKind::Iphone,
        &serde_json::from_value::<ApprovalRequestWire>(json!({
            "request_id": "r1", "tag": TAG, "tool_use_id": "t1", "agent": {"name": "Cody"},
            "tool_name": "Bash", "display_name": "Bash", "tool_kind": "bash",
            "input": {"command": "ls"},
            "display": nostromo::approvals::display::ApprovalDisplay::build(
                nostromo::approvals::request::ToolKind::Bash, &json!({"command": "ls"})),
            "reason": {"kind": "other", "text": "r"},
            "flags": {"default_to_no": false, "suppress_always_allow_rule": false,
                      "requires_user_interaction": false, "classifier_approvable": false},
            "options": ["allow_once", "deny"], "created_at_ms": 1, "deadline_at_ms": 2
        }))
        .unwrap(),
    );
    let before = primary.hub.router().drops.reply.load(Ordering::Relaxed);
    kobe.send(&UplinkFrame::Reply {
        id: id.clone(),
        msg: ServerMsg::SessionApprovalCard {
            tag: TAG.into(),
            host: Some("kobe".into()),
            card,
        },
    })
    .await;
    kobe.send(&UplinkFrame::Reply {
        id: id.clone(),
        msg: ServerMsg::SessionDeviceGate {
            tag: TAG.into(),
            host: Some("kobe".into()),
            open: true,
            approvals: Some(ApprovalsGate::Open),
        },
    })
    .await;
    // A plain gate (what an attach without the flag gets) goes through: the path is open.
    kobe.send(&UplinkFrame::Reply {
        id,
        msg: ServerMsg::SessionDeviceGate {
            tag: TAG.into(),
            host: Some("kobe".into()),
            open: true,
            approvals: None,
        },
    })
    .await;
    let plain = phone
        .next_matching("the plain gate", |m| {
            matches!(m, ServerMsg::SessionDeviceGate { .. })
        })
        .await;
    assert!(matches!(
        plain,
        ServerMsg::SessionDeviceGate {
            approvals: None,
            ..
        }
    ));
    phone.sync().await;
    let frames = phone.take_all();
    assert!(
        !frames
            .iter()
            .any(|m| card_of(m).is_some() || approvals_gate_of(m).is_some()),
        "{frames:#?}"
    );
    let dropped = primary.hub.router().drops.reply.load(Ordering::Relaxed) - before;
    assert_eq!(dropped, 2, "the card and the approvals gate were counted");
}
