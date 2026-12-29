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
    // A signature made more than 10 s before the request existed is a clock
    // that is behind, which is not a request that changed. (Within 10 s it is
    // taken: the boundary is in tests/approvals_device_answer.rs.)
    let msg = w.signer().approve(
        HOST,
        TAG,
        &card,
        "allow_once",
        card.created_at_ms.saturating_sub(11_000),
    );
    assert_eq!(
        w.run(&msg).await,
        vec![received(), refused(ActRefusal::ClockSkew)]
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
        (
            "protected",
            "git check-ignore -v .claude/plans/x.md".into(),
            DenyOnly::ProtectedTarget,
        ),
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
    // The second phone is attached for cards too: an Allow counts only for a
    // card the device was offered.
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
    w.hold_bash("race", "ls").await;
    let card = w.next_card().await;
    // Both phones hold the card before either answers, as real ones do.
    other
        .conn
        .next_matching("the card on the second phone", |m| card_of(m).is_some())
        .await;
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

/// A card counts as offered to the device whose attach holds it, and only to
/// that one: another accepted Act phone that never attached for cards cannot
/// Allow it, though its signature, key and digest are all correct.
#[tokio::test]
async fn an_allow_from_a_phone_that_was_never_offered_the_card_is_refused_and_the_request_is_not_allowed(
) {
    let mut w = World::new().await;
    w.enable_approvals();
    // Phone A (the world's phone) attaches for cards and is offered the card.
    w.attach_cards().await;
    // Phone B holds Act and is accepted on the host, but never attaches.
    let mut other = Phone::new(&w.primary, "Second iPhone").await;
    let other_key = DeviceKey::new();
    grant_act(&mut w.admin, &mut other, &other_key).await;
    w.app.accept_and_check(&other.id, &other_key, true).await;
    other
        .state("the host accepting", |s| s.hosts == [HOST])
        .await;

    let wire = w.hold_bash("never_offered", "ls").await;
    let card = w.next_card().await;

    // B signs a correct Allow of A's card: its own key, the card's id, nonce
    // and digest, now.
    let stolen =
        Signer::new(&other_key, &other.id).approve(HOST, TAG, &card, "allow_once", w.now_ms());
    let id = approve_id(&stolen);
    other.conn.send(&stolen).await;
    let told = other.story(&id).await;
    let last = told.last().expect("B is told something").clone();
    assert_eq!(last.0, ActState::Refused, "{told:?}");
    assert!(last.1.is_some(), "a refusal names its reason: {told:?}");
    assert!(w.is_held(&wire.tool_use_id), "the request is not held");
    assert!(w.cli_untouched(), "something reached the CLI");

    // The same refusal on a re-send, and the request is still A's to answer.
    other.conn.send(&stolen).await;
    let again = other.story(&id).await;
    assert_eq!(again.last().map(|o| o.0), Some(ActState::Refused));
    assert!(w.cli_untouched());
    let mine = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&mine).await,
        vec![received(), answered(PHONE, "allow_once")]
    );
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let answers = cli_answers(&w.fake);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["behavior"], "allow");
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
            images: None,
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
            images: None,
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

// ═════════════════════════════════════════════════════════════════════════════
// the satellite's own acceptance step, with a primary that vouches for everyone
// ═════════════════════════════════════════════════════════════════════════════
//
// A real primary only hands a device a card, and only forwards its approve, when
// the satellite's last report accepted it. The satellite checks again, itself,
// at the gate and in the executor. These cases take the primary out of the way:
// a hand-written primary forwards every attach and every approve it is given, so
// the only thing between the device and the held prompt is the satellite's own
// "is this device accepted here, now, under its current key".

/// A bare WebSocket server standing in for a primary: it records what the
/// satellite sends and can send anything down.
struct VouchingPrimary {
    port: u16,
    frames: Arc<Mutex<Vec<Value>>>,
    to_sat: tokio::sync::mpsc::UnboundedSender<String>,
}

async fn vouching_primary() -> VouchingPrimary {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let frames = Arc::new(Mutex::new(Vec::new()));
    let (to_sat, mut down) = tokio::sync::mpsc::unbounded_channel::<String>();
    let seen = Arc::clone(&frames);
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(sock).await.unwrap();
            let welcome = json!({"uplink": "server", "msg": {
                "type": "welcome", "protocol_version": PROTOCOL_VERSION,
                "daemon_pid": 1, "features": ["uplink"],
            }});
            let mut welcomed = false;
            loop {
                tokio::select! {
                    frame = ws.next() => match frame {
                        Some(Ok(Message::Text(t))) => {
                            let v: Value = serde_json::from_str(&t).unwrap();
                            let is_hello = v["msg"]["type"] == "hello";
                            seen.lock().unwrap().push(v);
                            if is_hello && !welcomed {
                                welcomed = true;
                                ws.send(Message::Text(welcome.to_string())).await.unwrap();
                            }
                        }
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                    Some(down_frame) = down.recv() => {
                        ws.send(Message::Text(down_frame)).await.unwrap();
                    }
                }
            }
        }
    });
    VouchingPrimary {
        port,
        frames,
        to_sat,
    }
}

impl VouchingPrimary {
    fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    fn frames(&self) -> Vec<Value> {
        self.frames.lock().unwrap().clone()
    }

    fn send(&self, frame: &UplinkFrame) {
        self.to_sat
            .send(serde_json::to_string(frame).unwrap())
            .unwrap();
    }

    /// A roster from one primary boot whose sequence rises on every call.
    fn send_roster(&self, devices: Vec<ActRosterEntry>) {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        self.send(&UplinkFrame::Server {
            msg: ServerMsg::DeviceActRoster {
                boot: "test-boot".to_string(),
                seq: SEQ.fetch_add(1, Ordering::Relaxed),
                devices,
            },
        });
    }

    /// The satellite's replies to routed read `id`, as JSON, in order.
    fn replies_to(&self, id: &str) -> Vec<Value> {
        self.frames()
            .into_iter()
            .filter(|f| f["uplink"] == "reply" && f["id"] == id)
            .map(|f| f["msg"].clone())
            .collect()
    }

    async fn wait_for_reply(&self, what: &str, id: &str, kind: &str) -> Value {
        let (id, kind) = (id.to_string(), kind.to_string());
        let mut found = None;
        Rig::wait_until(what, || {
            found = self
                .replies_to(&id)
                .into_iter()
                .find(|m| m["type"] == kind.as_str());
            found.is_some()
        })
        .await;
        found.unwrap()
    }

    /// The satellite's answers to the forwarded action `action_id`.
    fn answers_to(&self, action_id: &str) -> Vec<(ActState, Option<ActRefusal>)> {
        self.frames()
            .iter()
            .filter(|f| {
                f["uplink"] == "act_reply"
                    && f["msg"]["type"] == "device_act_result"
                    && f["msg"]["action_id"] == action_id
            })
            .map(|f| {
                (
                    serde_json::from_value(f["msg"]["state"].clone()).expect("a state"),
                    serde_json::from_value(f["msg"]["reason"].clone()).expect("a reason"),
                )
            })
            .collect()
    }
}

/// A real personal satellite behind a [`VouchingPrimary`], with a prompt held
/// under `cody-1` and a device that the primary lists but that nobody accepted.
struct Vouched {
    // Declared in the order they must end: the sessions first, with the
    // environment lock the sessions rig holds still held.
    _sessions: SatelliteSessions,
    app: App,
    key: DeviceKey,
    device: String,
    primary: VouchingPrimary,
    sat: Sat,
    cli: PathBuf,
    wire: ApprovalRequestWire,
    _env: Rig,
}

impl Vouched {
    async fn new() -> Vouched {
        // The environment is this test's own (the fake CLI); the rig's primary is not used.
        let env = Rig::with_sessions().await;
        let primary = vouching_primary().await;
        let sat = start(primary.url(), "tok", HOST, Egress::Personal, true);
        let sessions = SatelliteSessions(Arc::clone(&sat.session_mgr));
        Rig::wait_until("the satellite to subscribe", || {
            primary
                .frames()
                .iter()
                .any(|f| f["msg"]["type"] == "subscribe")
        })
        .await;
        let cli = spawn_fake_session(&sat, TAG);
        open_registry(&sat, &[(TAG, "/code/blog")]);
        sat.server.device_approvals().configure(true, None);
        let mut app = App::connect(&sat.socket).await;
        let key = DeviceKey::new();
        let device = "dev_vouched".to_string();
        primary.send_roster(vec![roster_entry(&device, "Vouched Phone", &key)]);
        let id = device.clone();
        app.wait_view("the device pending", |v| v.lists_pending(&id))
            .await;
        write_fixture(
            &cli,
            "vouched",
            "Bash",
            json!({ "command": "ls", "description": "d" }),
            None,
        );
        say(&sat, TAG, "please FIXTURE:vouched");
        let wire = app.next_request().await;
        Vouched {
            _sessions: sessions,
            app,
            key,
            device,
            primary,
            sat,
            cli,
            wire,
            _env: env,
        }
    }

    /// The primary routes the device's attach, asking for cards, as read `id`.
    fn attach(&self, id: &str) {
        self.primary.send(&UplinkFrame::Request {
            id: id.into(),
            msg: ClientMsg::SessionAttach {
                tag: TAG.into(),
                host: None,
                approval_cards: true,
            },
            device_id: Some(self.device.clone()),
            replay_end: false,
        });
    }

    /// The primary forwards the device's signed approve of `card`; the
    /// satellite's last word on it.
    async fn forward_approve(
        &self,
        card: &DeviceApprovalCardWire,
        answer: &str,
    ) -> Vec<(ActState, Option<ActRefusal>)> {
        let msg =
            Signer::new(&self.key, &self.device).approve(HOST, TAG, card, answer, real_now_ms());
        let id = action_id_of(&msg);
        self.primary.send(&UplinkFrame::Act {
            id: "forwarded".into(),
            device_id: self.device.clone(),
            msg,
            client_build: None,
        });
        Rig::wait_until("the satellite's last word on the approve", || {
            self.primary.answers_to(&id).iter().any(|o| is_final(o.0))
        })
        .await;
        self.primary.answers_to(&id)
    }

    fn held(&self) -> bool {
        self.sat
            .broker
            .held_for_tag(TAG)
            .iter()
            .any(|w| w.tool_use_id == self.wire.tool_use_id)
    }
}

#[tokio::test]
async fn a_device_this_satellite_has_not_accepted_gets_no_card_and_its_approve_is_refused_though_the_primary_vouches_for_it(
) {
    let v = Vouched::new().await;
    v.attach("attach-1");

    // The satellite says why, and sends no card.
    let gate = v
        .primary
        .wait_for_reply("the approvals gate", "attach-1", "session_device_gate")
        .await;
    assert_eq!(gate["approvals"], "not_accepted", "{gate}");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let replies = v.primary.replies_to("attach-1");
    assert!(
        replies.iter().all(|m| m["type"] != "session_approval_card"),
        "a card was sent to a device this Mac has not accepted: {replies:#?}"
    );
    assert!(
        replies
            .iter()
            .filter(|m| m["type"] == "session_device_gate")
            .all(|m| m["approvals"] != "open"),
        "{replies:#?}"
    );

    // Its approve, forwarded as if the primary had checked it, is refused here,
    // and the prompt is left as it was.
    let card = fake_card(&v.wire);
    for answer in ["allow_once", "deny"] {
        assert_eq!(
            v.forward_approve(&card, answer).await,
            vec![(ActState::Refused, Some(ActRefusal::NotAccepted))],
            "{answer}"
        );
    }
    assert!(v.held(), "the prompt is still held for the Mac");
    assert!(
        cli_answers(&v.cli).is_empty() && !stdin_allows(&v.cli),
        "nothing reached the CLI"
    );
}

#[tokio::test]
async fn accepting_the_device_on_the_satellite_is_what_opens_the_gate() {
    // The same rig, once this Mac's human accepts the device: a card is sent
    // and an approve is taken. (The test above would pass vacuously if this
    // rig could never show a card.)
    let mut v = Vouched::new().await;
    v.app.accept(&v.device, &v.key.key_id(), true).await;
    let id = v.device.clone();
    Rig::wait_until("the satellite to accept the device", || {
        v.sat.server.device_accepted(&id).is_some()
    })
    .await;
    v.attach("attach-2");
    let frame = v
        .primary
        .wait_for_reply("a card", "attach-2", "session_approval_card")
        .await;
    let card: DeviceApprovalCardWire = serde_json::from_value(frame["card"].clone()).unwrap();
    assert_eq!(card.deny_only, None);
    let gate = v
        .primary
        .wait_for_reply("the approvals gate", "attach-2", "session_device_gate")
        .await;
    assert_eq!(gate["approvals"], "open", "{gate}");

    let told = v.forward_approve(&card, "deny").await;
    assert_eq!(told.last(), Some(&(ActState::Answered, None)), "{told:?}");
    assert!(!v.held());
}

// ═════════════════════════════════════════════════════════════════════════════
// a refused signed answer stays refused (device-approvals-refused-replay-and-report-order)
// ═════════════════════════════════════════════════════════════════════════════
//
// The rule: a device's Allow counts only if it was signed for a card the device
// was entitled to hold AT THE TIME IT SIGNED, and is delivered while that is
// still true; anything refused is refused for good. A signed frame is valid for
// 60 s; the daemon remembers an action id for 10 minutes. So a frame that was
// refused and is sent again (same action id, same proof) while the gate has
// opened in between must be told what it was told the first time, and the held
// request must stay pending.

use nostromo::ipc::act::AcceptedDevice;
use nostromo::ipc::device_sharing::SharingSetting;
use nostromo::ipc::peer::SensitiveTags;

/// The switch goes off while a card is on the phone: the gate frame says so.
async fn switch_off(w: &mut World) {
    w.disable_approvals();
    w.phone
        .conn
        .next_matching("the gate closing", |m| {
            approvals_gate_of(m) == Some(ApprovalsGate::SwitchedOff)
        })
        .await;
}

/// The switch comes back on: the card is sent again (same id, nonce and digest).
async fn switch_on(w: &mut World, first: &DeviceApprovalCardWire) -> DeviceApprovalCardWire {
    w.enable_approvals();
    let again = w.next_card().await;
    assert_eq!(again.card_id, first.card_id);
    assert_eq!(again.nonce, first.nonce, "one live nonce per stall");
    again
}

/// The held request is still pending and nothing reached the CLI.
async fn assert_still_pending(w: &World, wire: &ApprovalRequestWire) {
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        w.is_held(&wire.tool_use_id),
        "the request is no longer held"
    );
    assert!(
        w.cli_untouched(),
        "the CLI was answered: {:?}",
        cli_answers(&w.fake)
    );
}

/// What the satellite's activity log and the tracing logs hold must not carry the
/// held request's text.
fn assert_no_text_logged(w: &World, text: &str) {
    let raw = raw_log(&sat_log(&w.sat));
    assert!(
        !raw.contains(text),
        "the activity log holds the command: {raw}"
    );
    assert!(
        !captured_logs().contains(text),
        "a log line holds the command"
    );
}

#[tokio::test]
async fn an_allow_refused_while_the_switch_was_off_is_refused_again_when_the_switch_is_back_on() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("replay_off", "echo replay-off-text").await;
    let card = w.next_card().await;

    switch_off(&mut w).await;
    let allow = w.approve_msg(&card, "allow_once");
    assert_eq!(w.run(&allow).await, vec![refused(ActRefusal::ApprovalsOff)]);

    switch_on(&mut w, &card).await;
    // The SAME frame (same action id, same proof, inside its 60 s) again: the
    // recorded refusal, the same reason as the first time. The tool does not run.
    assert_eq!(
        w.run(&allow).await,
        vec![refused(ActRefusal::ApprovalsOff)],
        "a replay is told the recorded refusal: approvals_off"
    );
    assert_still_pending(&w, &wire).await;
    assert_no_text_logged(&w, "replay-off-text");
}

#[tokio::test]
async fn a_deny_refused_while_the_switch_was_off_stays_refused_and_never_becomes_an_allow() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("replay_deny", "echo replay-deny-text").await;
    let card = w.next_card().await;

    switch_off(&mut w).await;
    let deny = w.approve_msg(&card, "deny");
    assert_eq!(w.run(&deny).await, vec![refused(ActRefusal::ApprovalsOff)]);

    switch_on(&mut w, &card).await;
    assert_eq!(
        w.run(&deny).await,
        vec![refused(ActRefusal::ApprovalsOff)],
        "a refused Deny is refused on replay too"
    );
    // Neither a Deny nor, above all, an Allow reached the CLI: still pending.
    assert_still_pending(&w, &wire).await;
}

#[tokio::test]
async fn a_replayed_deny_that_was_answered_is_told_so_and_the_cli_hears_one_deny_and_no_allow() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    w.hold_bash("replay_deny_answered", "echo replay-deny-answered")
        .await;
    let card = w.next_card().await;
    let deny = w.approve_msg(&card, "deny");
    assert_eq!(
        w.run(&deny).await,
        vec![received(), answered(PHONE, "deny")]
    );
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
    assert_eq!(w.run(&deny).await, vec![answered(PHONE, "deny")]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let answers = cli_answers(&w.fake);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0]["behavior"], "deny", "{answers:?}");
}

#[tokio::test]
async fn an_allow_refused_while_the_focus_was_kept_is_refused_again_when_it_is_shared() {
    let mut w = World::new().await;
    w.enable_approvals();
    let audit = w.sat.tmp.path().join("audit").join("sharing.jsonl");
    replay_tags(&w.sat).configure_sharing(
        SharingSetting {
            share_sessions_with_devices: true,
            ..SharingSetting::default()
        },
        w.sat.tmp.path().join("session-sharing.json"),
        Arc::new(nostromo::terminal::audit::AuditLog::open(&audit).unwrap()),
    );
    w.attach_cards().await;
    let wire = w.hold_bash("replay_kept", "echo replay-kept-text").await;
    let card = w.next_card().await;

    // "Keep on This Mac": the attach ends, the answer is closed.
    replay_tags(&w.sat).keep_session(TAG).unwrap();
    w.phone
        .conn
        .next_matching("the withdrawal", |m| {
            matches!(m, ServerMsg::SessionAttachRefused { .. })
        })
        .await;
    let allow = w.approve_msg(&card, "allow_once");
    assert_eq!(w.run(&allow).await, vec![refused(ActRefusal::FocusClosed)]);

    // "Share": the session is listed again, the phone looks again and is sent
    // the card (the premise: the gate really is open).
    replay_tags(&w.sat).share_session(TAG, "cody").unwrap();
    wait_until_listed(&mut w).await;
    w.attach_cards().await;
    let again = w.next_card().await;
    assert_eq!(again.card_id, card.card_id);

    assert_eq!(
        w.run(&allow).await,
        vec![refused(ActRefusal::FocusClosed)],
        "a replay is told the recorded refusal: focus_closed"
    );
    assert_still_pending(&w, &wire).await;
    assert_no_text_logged(&w, "replay-kept-text");
}

fn replay_tags(sat: &Sat) -> SensitiveTags {
    sat.session_mgr.lock().unwrap().sensitive_tags()
}

/// Wait until the primary lists the focus under its real tag (a shared one).
async fn wait_until_listed(w: &mut World) {
    let listed = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            w.phone
                .conn
                .send(&ClientMsg::FocusList {
                    host: Some(HOST.into()),
                })
                .await;
            let m = w
                .phone
                .conn
                .next_matching("the focus list", |m| {
                    matches!(m, ServerMsg::FocusListResp { .. })
                })
                .await;
            if let ServerMsg::FocusListResp { focuses, .. } = m {
                if focuses.iter().any(|f| f.tag == TAG) {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await;
    assert!(listed.is_ok(), "the shared focus was never listed again");
}

/// The Mac stops accepting the device and accepts it again; the satellite's own
/// executor is what judges the frame (a primary that vouches for everyone).
#[tokio::test]
async fn an_allow_refused_as_not_accepted_on_the_satellite_is_refused_again_once_it_is_accepted_again(
) {
    let mut v = Vouched::new().await;
    v.app.accept(&v.device, &v.key.key_id(), true).await;
    let id = v.device.clone();
    Rig::wait_until("the satellite to accept the device", || {
        v.sat.server.device_accepted(&id).is_some()
    })
    .await;
    v.attach("attach-replay");
    let frame = v
        .primary
        .wait_for_reply("a card", "attach-replay", "session_approval_card")
        .await;
    let card: DeviceApprovalCardWire = serde_json::from_value(frame["card"].clone()).unwrap();
    let allow =
        Signer::new(&v.key, &v.device).approve(HOST, TAG, &card, "allow_once", real_now_ms());

    // The acceptance is withdrawn on this Mac: refused.
    v.app.accept(&v.device, &v.key.key_id(), false).await;
    Rig::wait_until("the satellite to stop accepting the device", || {
        v.sat.server.device_accepted(&id).is_none()
    })
    .await;
    assert_eq!(
        v.forward(&allow, 1).await,
        vec![(ActState::Refused, Some(ActRefusal::NotAccepted))]
    );

    // Accepted again: the same frame is told the recorded refusal.
    v.app.accept(&v.device, &v.key.key_id(), true).await;
    Rig::wait_until("the satellite to accept the device again", || {
        v.sat.server.device_accepted(&id).is_some()
    })
    .await;
    assert_eq!(
        v.forward(&allow, 2).await.last(),
        Some(&(ActState::Refused, Some(ActRefusal::NotAccepted))),
        "a replay is told the recorded refusal: not_accepted"
    );
    assert!(v.held(), "the prompt is still held for the Mac");
    assert!(
        cli_answers(&v.cli).is_empty() && !stdin_allows(&v.cli),
        "nothing reached the CLI"
    );
}

impl Vouched {
    /// The primary forwards the already-signed `msg`; the satellite's answers to
    /// it once `finals` of them are last words.
    async fn forward(&self, msg: &ClientMsg, finals: usize) -> Vec<(ActState, Option<ActRefusal>)> {
        let id = action_id_of(msg);
        self.primary.send(&UplinkFrame::Act {
            id: "forwarded".into(),
            device_id: self.device.clone(),
            msg: msg.clone(),
            client_build: None,
        });
        Rig::wait_until("the satellite's last word on the approve", || {
            self.primary
                .answers_to(&id)
                .iter()
                .filter(|o| is_final(o.0))
                .count()
                >= finals
        })
        .await;
        self.primary.answers_to(&id)
    }
}

/// The same withdrawal seen by the real primary: once it has applied the
/// satellite's report it refuses the frame itself, and a refusal is final there
/// too. (Fails today at the primary, not the executor: `primary.rs` forgets a
/// frame it refused, so after the report accepting the device again the replay
/// is forwarded and the satellite takes it.)
#[tokio::test]
async fn an_allow_refused_as_not_accepted_by_the_primary_is_refused_again_once_it_is_accepted_again(
) {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w
        .hold_bash("replay_acceptance", "echo replay-acceptance")
        .await;
    let card = w.next_card().await;
    let (device, key_id) = (w.phone.id.clone(), w.key.key_id());

    w.app.accept(&device, &key_id, false).await;
    Rig::wait_until("the primary to apply the report", || {
        !w.primary.hub.host_accepts(HOST, &device)
    })
    .await;
    let allow = w.approve_msg(&card, "allow_once");
    assert_eq!(w.run(&allow).await, vec![refused(ActRefusal::NotAccepted)]);

    w.app.accept(&device, &key_id, true).await;
    Rig::wait_until("the primary to apply the report again", || {
        w.primary.hub.host_accepts(HOST, &device)
    })
    .await;
    assert_eq!(
        w.run(&allow).await,
        vec![refused(ActRefusal::NotAccepted)],
        "a replay is told the recorded refusal: not_accepted"
    );
    assert_still_pending(&w, &wire).await;
}

#[tokio::test]
async fn an_allow_signed_before_a_close_and_delivered_after_the_re_open_is_refused_request_changed()
{
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("replay_straddle", "echo replay-straddle").await;
    let card = w.next_card().await;

    // Signed while the card is on the screen and the gate is open.
    let allow = w.approve_msg(&card, "allow_once");
    tokio::time::sleep(Duration::from_millis(50)).await;
    // The gate closes and opens again before the frame is delivered.
    switch_off(&mut w).await;
    switch_on(&mut w, &card).await;

    let told = w.run(&allow).await;
    assert_eq!(
        told.last(),
        Some(&refused(ActRefusal::RequestChanged)),
        "{told:?}"
    );
    assert!(told.iter().all(|o| o.0 != ActState::Answered), "{told:?}");
    assert_still_pending(&w, &wire).await;
    // And it is final: the same frame again is told the same.
    let again = w.run(&allow).await;
    assert_eq!(
        again.last(),
        Some(&refused(ActRefusal::RequestChanged)),
        "{again:?}"
    );
    assert_still_pending(&w, &wire).await;
}

#[tokio::test]
async fn an_allow_signed_while_the_card_was_withdrawn_and_delivered_after_the_re_open_is_refused_request_changed(
) {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w
        .hold_bash("replay_withdrawn", "echo replay-withdrawn")
        .await;
    let card = w.next_card().await;

    switch_off(&mut w).await;
    // The phone signs while the gate is closed (its own re-check is not a
    // guarantee), and the frame is held back until the gate has re-opened.
    let allow = w.approve_msg(&card, "allow_once");
    tokio::time::sleep(Duration::from_millis(50)).await;
    switch_on(&mut w, &card).await;

    let told = w.run(&allow).await;
    assert_eq!(
        told.last(),
        Some(&refused(ActRefusal::RequestChanged)),
        "{told:?}"
    );
    assert!(told.iter().all(|o| o.0 != ActState::Answered), "{told:?}");
    assert_still_pending(&w, &wire).await;
}

#[tokio::test]
async fn a_legitimate_allow_signed_after_the_re_open_is_taken_though_an_earlier_one_was_refused() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("replay_fresh", "echo replay-fresh").await;
    let card = w.next_card().await;

    switch_off(&mut w).await;
    let stale = w.approve_msg(&card, "allow_once");
    assert_eq!(w.run(&stale).await, vec![refused(ActRefusal::ApprovalsOff)]);
    let again = switch_on(&mut w, &card).await;

    // Signed after the card was sent again, as a new action: answered.
    let fresh = w.approve_msg(&again, "allow_once");
    assert_eq!(
        w.run(&fresh).await,
        vec![received(), answered(PHONE, "allow_once")]
    );
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
    assert_eq!(cli_answers(&w.fake)[0]["behavior"], "allow");
    assert!(!w.is_held(&wire.tool_use_id));
}

#[tokio::test]
async fn a_refused_frame_is_told_the_recorded_reason_at_59_seconds_and_at_61() {
    // The proof is valid for 60 s; the satellite remembers the action for 10 min.
    // Only the satellite's clock moves: the primary still sees the frame fresh, so
    // what answers at 61 s is the satellite's record, not an expiry.
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("replay_window", "echo replay-window").await;
    let card = w.next_card().await;

    switch_off(&mut w).await;
    let allow = w.approve_msg(&card, "allow_once");
    assert_eq!(w.run(&allow).await, vec![refused(ActRefusal::ApprovalsOff)]);
    switch_on(&mut w, &card).await;

    // The proof is 59 s old on the satellite's clock (the test's own elapsed time
    // since it was signed is part of that), then 61 s old.
    let signed_at = match &allow {
        ClientMsg::DeviceActApprove { proof, .. } => proof.created_at_ms,
        other => panic!("not an approve: {other:?}"),
    };
    let elapsed = real_now_ms().saturating_sub(signed_at);
    assert!(elapsed < 20_000, "the test itself took {elapsed} ms");
    w.sat
        .server
        .advance_act_clock(Duration::from_millis(59_000 - elapsed));
    assert_eq!(
        w.run(&allow).await,
        vec![refused(ActRefusal::ApprovalsOff)],
        "at 59 s: the recorded reason"
    );
    w.sat.server.advance_act_clock(Duration::from_secs(2));
    assert_eq!(
        w.run(&allow).await,
        vec![refused(ActRefusal::ApprovalsOff)],
        "at 61 s: the RECORDED reason (approvals_off), not expired"
    );
    assert_still_pending(&w, &wire).await;
}

#[tokio::test]
async fn a_replay_of_an_answered_allow_still_reports_it_answered_after_the_proof_window() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    w.hold_bash("replay_answered", "echo replay-answered").await;
    let card = w.next_card().await;
    let allow = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&allow).await,
        vec![received(), answered(PHONE, "allow_once")]
    );
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
    w.sat.server.advance_act_clock(Duration::from_secs(61));
    assert_eq!(w.run(&allow).await, vec![answered(PHONE, "allow_once")]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(cli_answers(&w.fake).len(), 1, "the CLI heard one answer");
}

// ═════════════════════════════════════════════════════════════════════════════
// a person who reads the card again and signs again must be able to answer
// ═════════════════════════════════════════════════════════════════════════════
//
// The satellite keeps what each attach was offered per attach: a card counts if
// ANY live attach of the device holds it, and a record the executor side wiped
// (a refusal that saw the gate closed) is rebuilt by sending the card again.

/// Open a second attach for the phone's device on a new connection (the old
/// one stays open: the caller drops it when it wants the overlap to end), and
/// read its snapshot. The new connection becomes the phone's.
async fn second_attach(w: &mut World) -> Conn {
    let conn = w.primary.device(&w.phone.token, &[], vec![]).await;
    let old = std::mem::replace(&mut w.phone.conn, conn);
    w.attach_cards().await;
    old
}

/// A fresh signature on `card`, answered: the CLI heard exactly one Allow.
async fn assert_answered_afresh(
    w: &mut World,
    card: &DeviceApprovalCardWire,
    wire: &ApprovalRequestWire,
) {
    let fresh = w.approve_msg(card, "allow_once");
    assert_eq!(
        w.run(&fresh).await,
        vec![received(), answered(PHONE, "allow_once")],
        "the first fresh signature after the card is back is taken"
    );
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
    assert_eq!(cli_answers(&w.fake)[0]["behavior"], "allow");
    assert!(!w.is_held(&wire.tool_use_id));
}

#[tokio::test]
async fn e1_two_live_card_attaches_of_one_device_still_take_a_fresh_allow() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("offers_e1", "echo offers-e1").await;
    let _first = w.next_card().await;
    let _old = second_attach(&mut w).await;
    let card = w.next_card().await;
    // Both attaches look a few times (each look once replaced the other's
    // record); a card is not sent again for it.
    w.no_card_arrives(Duration::from_millis(2_500)).await;

    assert_answered_afresh(&mut w, &card, &wire).await;
}

#[tokio::test]
async fn e2_an_overlapping_re_attach_takes_a_fresh_allow_after_the_old_connection_drops() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("offers_e2", "echo offers-e2").await;
    let _first = w.next_card().await;
    // The new attach starts before the old connection drops.
    let old = second_attach(&mut w).await;
    let card = w.next_card().await;
    tokio::time::sleep(Duration::from_millis(1_200)).await;
    drop(old);
    w.no_card_arrives(Duration::from_millis(2_500)).await;

    assert_answered_afresh(&mut w, &card, &wire).await;
}

#[tokio::test]
async fn e6_a_quick_switch_off_and_on_brings_the_card_back_and_a_new_signature_is_taken() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("offers_e6", "echo offers-e6").await;
    let card = w.next_card().await;

    // Off, the phone's Allow is refused, on again, all inside the attach's look.
    w.disable_approvals();
    let refused_allow = w.approve_msg(&card, "allow_once");
    assert_eq!(
        w.run(&refused_allow).await,
        vec![refused(ActRefusal::ApprovalsOff)]
    );
    w.enable_approvals();

    // The card comes back (same id and nonce), and nothing ran from the tap.
    let again = w.next_card().await;
    assert_eq!(again.card_id, card.card_id);
    assert_eq!(again.nonce, card.nonce);
    assert_still_pending(&w, &wire).await;

    // The refused tap stays refused; a new signature is taken at once.
    assert_eq!(
        w.run(&refused_allow).await.last(),
        Some(&refused(ActRefusal::ApprovalsOff))
    );
    assert_answered_afresh(&mut w, &again, &wire).await;
}

#[tokio::test]
async fn e5b_a_sequential_re_attach_costs_one_request_changed_and_then_the_fresh_answer_is_taken() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("offers_e5b", "echo offers-e5b").await;
    let card = w.next_card().await;
    let before = w.approve_msg(&card, "allow_once");
    tokio::time::sleep(Duration::from_millis(100)).await;

    // The old connection drops, then the phone attaches again.
    let old = second_attach(&mut w).await;
    drop(old);
    let card = w.next_card().await;
    tokio::time::sleep(Duration::from_millis(1_500)).await;

    // Exactly one `request_changed`, for the answer signed before the re-attach.
    let told = w.run(&before).await;
    assert_eq!(
        told.last(),
        Some(&refused(ActRefusal::RequestChanged)),
        "{told:?}"
    );
    assert_still_pending(&w, &wire).await;
    assert_answered_afresh(&mut w, &card, &wire).await;
}

#[tokio::test]
async fn a_flapping_attach_never_needs_more_than_one_look_again() {
    let mut w = World::new().await;
    w.enable_approvals();
    w.attach_cards().await;
    let wire = w.hold_bash("offers_flap", "echo offers-flap").await;
    let card = w.next_card().await;
    let before = w.approve_msg(&card, "allow_once");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut card = card;
    for _ in 0..10 {
        let old = second_attach(&mut w).await;
        drop(old);
        card = w.next_card().await;
    }
    tokio::time::sleep(Duration::from_millis(1_500)).await;

    // The answer signed before the flapping: at most the one refusal.
    let told = w.run(&before).await;
    assert_eq!(
        told.last(),
        Some(&refused(ActRefusal::RequestChanged)),
        "{told:?}"
    );
    assert_still_pending(&w, &wire).await;
    // The first signature after it is taken: one "look again", never more.
    assert_answered_afresh(&mut w, &card, &wire).await;
}

// ═════════════════════════════════════════════════════════════════════════════
// the primary applies a satellite's frames in the order it sent them
// ═════════════════════════════════════════════════════════════════════════════
//
// A satellite's `DeviceAcceptancesReport` is a `client` frame, handled
// elsewhere; a card is a `reply` frame checked at once. "The report came first
// on the same uplink" must mean the primary applied it first. A hand-written
// satellite sends the report and the card back to back, and the other way round.

struct Uplinked {
    primary: Rig,
    kobe: RawSat,
    phone: Phone,
    key: DeviceKey,
    _admin: Conn,
}

async fn uplinked() -> Uplinked {
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut kobe = raw_sat(&primary, "kobe", Egress::Personal).await;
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
    let mut phone = Phone::new(&primary, "Rivera iPhone").await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut phone, &key).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    Uplinked {
        primary,
        kobe,
        phone,
        key,
        _admin: admin,
    }
}

impl RawSat {
    /// Several frames in ONE write: the primary has the second in hand the
    /// instant it has read the first, so nothing but its own ordering can make
    /// the first take effect before the second is looked at.
    async fn send_together(&mut self, frames: &[UplinkFrame]) {
        for frame in frames {
            self.ws
                .feed(Message::Text(serde_json::to_string(frame).unwrap()))
                .await
                .expect("feed an uplink frame");
        }
        self.ws.flush().await.expect("flush the uplink frames");
    }
}

impl Uplinked {
    /// The satellite's report: it accepts the device, or accepts nobody.
    fn report(&self, accepts: bool) -> UplinkFrame {
        UplinkFrame::Client {
            msg: ClientMsg::DeviceAcceptancesReport {
                accepted: if accepts {
                    vec![AcceptedDevice {
                        device_id: self.phone.id.clone(),
                        key_id: self.key.key_id(),
                    }]
                } else {
                    vec![]
                },
            },
        }
    }

    /// The phone attaches asking for cards; the id the primary routed it under.
    async fn attach(&mut self) -> String {
        self.phone
            .conn
            .send(&ClientMsg::SessionAttach {
                tag: TAG.into(),
                host: Some("kobe".into()),
                approval_cards: true,
            })
            .await;
        let request = self
            .kobe
            .next("the routed attach", |f| {
                f["uplink"] == "request" && f["msg"]["type"] == "session_attach"
            })
            .await;
        request["id"].as_str().unwrap().to_string()
    }

    /// An approval card for the focus, as that satellite would answer the attach.
    fn card_reply(&self, id: &str) -> UplinkFrame {
        let wire: ApprovalRequestWire = serde_json::from_value(json!({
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
        .unwrap();
        UplinkFrame::Reply {
            id: id.to_string(),
            msg: ServerMsg::SessionApprovalCard {
                tag: TAG.into(),
                host: Some("kobe".into()),
                card: nostromo::approvals::device::card_for(DeviceKind::Iphone, &wire),
            },
        }
    }

    fn reply_drops(&self) -> u64 {
        self.primary
            .hub
            .router()
            .drops
            .reply
            .load(Ordering::Relaxed)
    }

    fn accepted_by_primary(&self) -> bool {
        self.primary.hub.host_accepts("kobe", &self.phone.id)
    }
}

#[tokio::test]
async fn a_card_sent_right_after_the_report_that_accepts_the_device_reaches_the_device() {
    let mut u = uplinked().await;
    let id = u.attach().await;
    let drops_before = u.reply_drops();
    // Repeated, each time starting from "the primary does not accept it": the
    // card must not be able to win the race against the report in front of it.
    for round in 0..12 {
        if round > 0 {
            u.kobe.send(&u.report(false)).await;
            Rig::wait_until("the primary to apply the withdrawal", || {
                !u.accepted_by_primary()
            })
            .await;
        }
        // Back to back on the one uplink: the report, then the card.
        let (report, card) = (u.report(true), u.card_reply(&id));
        u.kobe.send_together(&[report, card]).await;
        within(
            &mut u.phone.conn,
            Duration::from_secs(5),
            &format!("round {round}: the card the satellite sent right after its report"),
            |m| card_of(m).is_some(),
        )
        .await;
    }
    assert_eq!(
        u.reply_drops(),
        drops_before,
        "a card the device may have was counted as dropped"
    );
}

#[tokio::test]
async fn a_card_sent_right_after_the_report_that_withdraws_the_device_is_dropped_and_counted() {
    let mut u = uplinked().await;
    let id = u.attach().await;
    u.kobe.send(&u.report(true)).await;
    Rig::wait_until("the primary to accept the device", || {
        u.accepted_by_primary()
    })
    .await;
    for round in 0..8 {
        let before = u.reply_drops();
        // The report that withdraws the device, then the card: in that order.
        let (report, card) = (u.report(false), u.card_reply(&id));
        u.kobe.send_together(&[report, card]).await;
        u.kobe.settle().await;
        assert!(
            !u.accepted_by_primary(),
            "round {round}: the report was applied"
        );
        u.phone.conn.sync().await;
        let frames = u.phone.conn.take_all();
        assert!(
            !frames.iter().any(|m| card_of(m).is_some()),
            "round {round}: a card reached a device the satellite had just withdrawn: {frames:#?}"
        );
        assert_eq!(
            u.reply_drops() - before,
            1,
            "round {round}: the card was counted as a real drop"
        );
        // Accept it again for the next round.
        u.kobe.send(&u.report(true)).await;
        Rig::wait_until("the primary to accept the device again", || {
            u.accepted_by_primary()
        })
        .await;
    }
}

#[tokio::test]
async fn a_card_for_a_device_the_satellite_never_accepted_is_dropped_and_counted() {
    let mut u = uplinked().await;
    let id = u.attach().await;
    let before = u.reply_drops();
    u.kobe.send(&u.card_reply(&id)).await;
    u.kobe.settle().await;
    u.phone.conn.sync().await;
    let frames = u.phone.conn.take_all();
    assert!(
        !frames.iter().any(|m| card_of(m).is_some()),
        "a card reached a device the satellite never accepted: {frames:#?}"
    );
    assert_eq!(u.reply_drops() - before, 1, "counted as a real drop");
}
