//! A paired Apple Watch holds **Act** like a phone and answers a held
//! tool-permission prompt, over the two HTTP endpoints a watch has instead of a
//! WebSocket (`POST /v1/watch/attach`, `POST /v1/watch/act`): from outside the
//! daemon, on the world of `tests/support/act_world.rs` (a real primary, a real
//! personal satellite with its operator app, a hermetic fake `claude` behind a
//! focus, and the Act phone).
//!
//! The watch's side is written out independently of the daemon (the signed bytes
//! are the Act contract's, `tests/support/watch_act_world.rs`): it is raised on
//! the Mac, reads its offer from the snapshot, confirms with its own key, is
//! accepted per satellite, reads a card from the attach, and signs its answer.
//! Each case is adversarial: the request stays held unless the case says
//! otherwise, nothing reaches the CLI, and the watch is told the closed code the
//! case names. The head rules and the verb list are `tests/watch_http.rs`; the
//! wire shapes are `tests/watch_wire_golden.rs`; the wrist limits per card are
//! the unit tables next to `deny_only_for`.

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
#[path = "support/watch_rig.rs"]
mod watch;

include!("support/act_world.rs");
include!("support/approvals_helpers.rs");
include!("support/watch_act_world.rs");

use nostromo::ipc::act::ActAlert;
use nostromo::ipc::devices::RevokedBy;
use nostromo::ipc::ws::WsLimits;

fn short_ceilings() -> WsLimits {
    WsLimits {
        watch_attach_limit: Duration::from_millis(300),
        watch_act_limit: Duration::from_millis(300),
        ..Default::default()
    }
}

/// A well-formed card id, digest or nonce that names nothing: shapes only.
fn made_up(len: usize) -> String {
    "A".repeat(len)
}

// ═════════════════════════════════════════════════════════════════════════════
// the grant, over HTTP
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_snapshot_carries_the_watchs_own_act_state_and_an_open_raises_offer_to_that_watch_only() {
    let mut w = World::new().await;
    let wrist = w.wrist(WRIST);
    let other = w.wrist("Apple Watch 2");
    let port = w.primary.ws_port;
    let find = |frames: &[Value], ty: &str| frames.iter().find(|f| f["type"] == ty).cloned();

    // Before anything: the watch is on Watch, with no key and no host.
    let frames = watch::snapshot_frames(port, &wrist.token).await;
    let state = find(&frames, "device_act_state").expect("the watch's own device_act_state");
    assert_eq!(state["tier"], "watch", "{state}");
    assert!(state["key_id"].is_null(), "{state}");
    assert_eq!(state["hosts_accepted"], json!([]), "{state}");
    assert!(find(&frames, "device_act_offer").is_none(), "{frames:#?}");

    // A human raises Act: the offer is the watch's, and only the watch's.
    let offer = raise_wrist(&w.primary, &mut w.admin, &wrist).await;
    let frames = watch::snapshot_frames(port, &wrist.token).await;
    let state = find(&frames, "device_act_state").expect("a device_act_state");
    assert_eq!(state["tier"], "pending", "{state}");
    let shown = find(&frames, "device_act_offer").expect("the open raise's offer");
    assert_eq!(shown["grant_id"], offer.grant_id.as_str());
    assert_eq!(shown["challenge"], offer.challenge.as_str());
    assert!(shown["expires_at"].is_string(), "{shown}");
    let others = watch::snapshot_frames(port, &other.token).await;
    assert!(
        find(&others, "device_act_offer").is_none(),
        "another watch was shown the offer: {others:#?}"
    );

    // Confirmed: the watch is on Act under its key. (The open raise is still
    // offered until it lapses, as to a phone that connects: a second key
    // confirming it voids the grant.)
    confirm_wrist(&w.primary, &wrist, &wrist.key, &offer).await;
    let frames = watch::snapshot_frames(port, &wrist.token).await;
    let state = find(&frames, "device_act_state").unwrap();
    assert_eq!(state["tier"], "act", "{state}");
    assert_eq!(state["key_id"], wrist.key.key_id().as_str(), "{state}");

    // Accepted on the satellite: the watch is told which host takes it.
    w.app.accept_and_check(&wrist.id, &wrist.key, true).await;
    Rig::wait_until("the primary to apply the report", || {
        w.primary.hub.host_accepts(HOST, &wrist.id)
    })
    .await;
    let frames = watch::snapshot_frames(port, &wrist.token).await;
    let state = find(&frames, "device_act_state").unwrap();
    assert_eq!(state["hosts_accepted"], json!([HOST]), "{state}");
}

#[tokio::test]
async fn a_watch_granted_act_sees_a_card_that_fits_and_its_allow_runs_exactly_once_as_apple_watch()
{
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    assert_eq!(wrist.name, WRIST);
    w.grant_wrist(&wrist).await;

    let wire = w.hold_bash("watch_ls", "ls -la").await;
    let (attach, card) = w.wrist_card(&wrist).await;
    assert!(attach.complete, "{:#?}", attach.frames);
    // The card is the one a phone is given, and it fits the wrist.
    let frame = attach.card_frame().unwrap();
    assert_eq!(frame["host"], HOST);
    assert_eq!(frame["tag"], TAG);
    assert!(frame["card"]["deny_only"].is_null(), "{frame}");
    assert_eq!(
        card.card_id,
        URL_SAFE_NO_PAD.encode(Sha256::digest(wire.request_id.as_bytes()))
    );
    assert_eq!(card.tool_name, "Bash");
    assert_eq!(card_text(&card), "ls -la");
    assert_eq!(card.card_digest, digest_from_render(&card));
    // The gate says approvals are open, and the stall is the card's.
    assert_eq!(attach.gate_approvals().as_deref(), Some("open"));
    assert!(attach
        .of("session_approval_stall")
        .iter()
        .any(|f| f["stall_id"] == card.stall_id.as_str() && f["host"] == HOST));

    let msg = w.wrist_approve(&wrist, &card, "allow_once");
    let id = action_id_of(&msg);
    let done = w.wrist_run(&wrist, &msg).await;
    assert!(!done.pending, "{:#?}", done.frames);
    assert_eq!(
        done.last_for(&id),
        Some(answered(WRIST, "allow_once")),
        "{:#?}",
        done.frames
    );
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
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
    assert_eq!(by_device.as_deref(), Some(WRIST));
    assert_eq!(by_window, None);

    // The approvals audit names the device the way a phone's answer does.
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
        vec![("allowed_once".to_string(), Some(format!("device:{WRIST}")))]
    );

    // Device activity names the watch, once, and holds no command text.
    let log = entries_of(&sat_log(&w.sat));
    let done_lines: Vec<_> = log
        .iter()
        .filter(|e| {
            e.kind == nostromo::ipc::act::ActivityKind::ApprovedRequest
                && e.result == Some(ActState::Answered)
        })
        .collect();
    assert_eq!(done_lines.len(), 1, "{log:#?}");
    assert_eq!(done_lines[0].device_name, WRIST);
    assert_eq!(done_lines[0].device_id, wrist.id);
    assert!(!raw_log(&sat_log(&w.sat)).contains("ls -la"));
}

/// The attach a watch read its card from stays open (its lease), and looking
/// again reads that same attach: an Allow signed before the second look is
/// still for a card the satellite counts as offered since the first.
#[tokio::test]
async fn an_allow_signed_before_the_watch_looked_again_is_still_taken() {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let _wire = w.hold_bash("watch_look_again", "ls -la").await;
    let (_, card) = w.wrist_card(&wrist).await;
    let allow = w.wrist_approve(&wrist, &card, "allow_once");
    let id = action_id_of(&allow);
    tokio::time::sleep(Duration::from_millis(50)).await;
    // The watch looks again (and again) before its answer goes out.
    for _ in 0..2 {
        let (again, same) = w.wrist_card(&wrist).await;
        assert!(again.complete, "{:#?}", again.frames);
        assert_eq!(same.card_id, card.card_id);
        assert_eq!(same.card_digest, card.card_digest);
    }
    let done = w.wrist_run(&wrist, &allow).await;
    assert_eq!(
        done.last_for(&id),
        Some(answered(WRIST, "allow_once")),
        "{:#?}",
        done.frames
    );
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;
}

#[tokio::test]
async fn a_watch_that_confirmed_but_is_not_accepted_on_that_mac_gets_no_card_and_is_refused_not_accepted(
) {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.confirm_wrist_act(&wrist).await;

    let wire = w.hold_bash("unaccepted_watch", "ls -la").await;
    let attach = w.wrist_attach(&wrist).await;
    assert!(attach.card().is_none(), "{:#?}", attach.frames);
    // As for a phone: the primary delivers no gate that carries `approvals` to
    // a device the host does not accept, so the watch is never told "open".
    assert_ne!(attach.gate_approvals().as_deref(), Some("open"));
    assert!(!attach.http.text().contains("ls -la"));

    for answer in ["allow_once", "deny"] {
        let card = fake_card(&wire);
        let msg = Signer::new(&wrist.key, &wrist.id).approve(HOST, TAG, &card, answer, w.now_ms());
        let id = action_id_of(&msg);
        let done = w.wrist_run(&wrist, &msg).await;
        assert!(!done.pending);
        assert_eq!(
            done.last_for(&id),
            Some(refused(ActRefusal::NotAccepted)),
            "{answer}: {:#?}",
            done.frames
        );
    }
    w.assert_still_held(&wire);
}

#[tokio::test]
async fn a_second_key_confirming_the_same_raise_voids_the_watchs_grant_as_contested() {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    let offer = raise_wrist(&w.primary, &mut w.admin, &wrist).await;
    confirm_wrist(&w.primary, &wrist, &wrist.key, &offer).await;
    w.app.accept_and_check(&wrist.id, &wrist.key, true).await;
    Rig::wait_until("the primary to apply the report", || {
        w.primary.hub.host_accepts(HOST, &wrist.id)
    })
    .await;

    // Another holder of the grant answers it with a key of its own.
    let intruder = DeviceKey::new();
    let voided = confirm_wrist(&w.primary, &wrist, &intruder, &offer).await;
    let states = voided.states();
    let last = states.last().expect("a device_act_state");
    assert_eq!(
        alert_of(last),
        Some(ActAlert::Contested),
        "{:#?}",
        voided.frames
    );
    let s = as_state(last).unwrap();
    assert_eq!((s.tier, s.key_id, s.hosts), (ActTier::Watch, None, vec![]));

    // The satellite stops accepting, and the watch is no longer on Act: no card,
    // and an answer is refused.
    Rig::wait_until("the primary to stop vouching for the watch", || {
        !w.primary.hub.host_accepts(HOST, &wrist.id)
    })
    .await;
    let wire = w.hold_bash("contested_watch", "ls -la").await;
    let attach = w.wrist_attach(&wrist).await;
    assert!(attach.card().is_none(), "{:#?}", attach.frames);
    let card = fake_card(&wire);
    let msg =
        Signer::new(&wrist.key, &wrist.id).approve(HOST, TAG, &card, "allow_once", w.now_ms());
    let id = action_id_of(&msg);
    let done = w.wrist_run(&wrist, &msg).await;
    let (state, reason, _, _) = done.last_for(&id).expect("a result");
    assert_eq!(state, ActState::Refused, "{:#?}", done.frames);
    assert!(
        matches!(reason, Some(ActRefusal::NotAct | ActRefusal::NotAccepted)),
        "{reason:?}"
    );
    w.assert_still_held(&wire);
}

// ═════════════════════════════════════════════════════════════════════════════
// withdrawn and revoked
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_allow_signed_before_the_mac_withdrew_its_acceptance_is_refused_when_sent_after() {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let wire = w.hold_bash("watch_withdrawn", "ls -la").await;
    let (_, card) = w.wrist_card(&wrist).await;
    // Signed while the card is on the wrist and the watch is accepted.
    let allow = w.wrist_approve(&wrist, &card, "allow_once");
    let id = action_id_of(&allow);

    w.app.accept(&wrist.id, &wrist.key.key_id(), false).await;
    Rig::wait_until("the primary to apply the withdrawal", || {
        !w.primary.hub.host_accepts(HOST, &wrist.id)
    })
    .await;

    let done = w.wrist_run(&wrist, &allow).await;
    assert_eq!(
        done.last_for(&id),
        Some(refused(ActRefusal::NotAccepted)),
        "{:#?}",
        done.frames
    );
    // And no card is offered any more.
    let attach = w.wrist_attach(&wrist).await;
    assert!(attach.card().is_none(), "{:#?}", attach.frames);
    w.assert_still_held(&wire);
}

#[tokio::test]
async fn a_revoked_watch_is_turned_away_at_the_door_even_with_an_allow_signed_before() {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let wire = w.hold_bash("watch_revoked", "ls -la").await;
    let (_, card) = w.wrist_card(&wrist).await;
    let allow = w.wrist_approve(&wrist, &card, "allow_once");

    w.primary
        .registry
        .revoke(&wrist.id, RevokedBy::Operator)
        .unwrap();

    let resp = wrist_act(w.primary.ws_port, &wrist.token, &allow).await;
    assert_eq!(resp.status, 401, "{}", resp.text());
    assert_eq!(resp.json(), json!({"error": "revoked"}));
    let resp = wrist_attach_raw(w.primary.ws_port, &wrist.token, HOST, TAG).await;
    assert_eq!(resp.status, 401, "{}", resp.text());
    w.assert_still_held(&wire);
}

// ═════════════════════════════════════════════════════════════════════════════
// answer time: the wrist limit
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn a_card_too_big_for_the_wrist_is_deny_only_there_an_allow_is_refused_and_a_deny_is_taken() {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    // The phone is attached too: the limit belongs to the wrist, not to the card.
    w.attach_cards().await;

    for (name, command) in [
        // 121 scalars: one over a wrist's line.
        (
            "wrist_121",
            format!("echo {}", "a".repeat(121 - "echo ".len())),
        ),
        // Two lines: a wrist shows one.
        ("wrist_two_lines", "echo a\necho b".to_string()),
    ] {
        assert_eq!(
            name == "wrist_121",
            command.chars().count() == 121,
            "{name}"
        );
        let wire = w.hold_bash(name, &command).await;
        let phone_card = w.next_card().await;
        assert_eq!(
            phone_card.deny_only, None,
            "{name}: a phone is never wrist limited"
        );

        let (attach, card) = w.wrist_card(&wrist).await;
        let frame = attach.card_frame().unwrap();
        assert_eq!(frame["card"]["deny_only"], "wrist_limit", "{name}: {frame}");

        // An Allow is refused at answer time and the request stays held.
        let allow = w.wrist_approve(&wrist, &card, "allow_once");
        let id = action_id_of(&allow);
        let done = w.wrist_run(&wrist, &allow).await;
        assert!(!done.pending);
        assert_eq!(
            done.last_for(&id),
            Some(refused(ActRefusal::DenyOnly)),
            "{name}: {:#?}",
            done.frames
        );
        // Still held, and no Allow ever reached the CLI (the first round's Deny did).
        assert!(
            w.is_held(&wire.tool_use_id),
            "{name}: the request is not held"
        );
        assert!(!stdin_allows(&w.fake), "{name}: an allow reached the CLI");

        // A Deny is taken.
        let deny = w.wrist_approve(&wrist, &card, "deny");
        let id = action_id_of(&deny);
        let done = w.wrist_run(&wrist, &deny).await;
        assert_eq!(
            done.last_for(&id),
            Some(answered(WRIST, "deny")),
            "{name}: {:#?}",
            done.frames
        );
        Rig::wait_until("the Mac's request to end", || !w.is_held(&wire.tool_use_id)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let answers = cli_answers(&w.fake);
    assert_eq!(answers.len(), 2, "{answers:?}");
    assert!(
        answers.iter().all(|a| a["behavior"] == "deny"),
        "{answers:?}"
    );
    assert!(!stdin_allows(&w.fake));
}

// ═════════════════════════════════════════════════════════════════════════════
// keys (criterion 37)
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_answer_signed_by_any_key_but_the_watchs_own_for_its_own_device_id_is_bad_proof() {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let wire = w.hold_bash("watch_keys", "ls -la").await;
    let (_, card) = w.wrist_card(&wrist).await;
    let now = w.now_ms();

    let mut cases: Vec<(&str, ClientMsg)> = Vec::new();
    // The accepted phone's key, claiming the watch's device id, sent with the
    // watch's token.
    cases.push((
        "the phone's key",
        Signer::new(&w.key, &wrist.id).approve(HOST, TAG, &card, "allow_once", now),
    ));
    // A key nobody accepted.
    let stranger = DeviceKey::new();
    cases.push((
        "an unknown key",
        Signer::new(&stranger, &wrist.id).approve(HOST, TAG, &card, "allow_once", now),
    ));
    // The watch's own key, but signing as another device.
    cases.push((
        "the watch's key as the phone",
        Signer::new(&wrist.key, &w.phone.id).approve(HOST, TAG, &card, "allow_once", now),
    ));
    // The watch's token with a garbage signature (criterion 37).
    let mut garbage = w.wrist_approve(&wrist, &card, "allow_once");
    if let ClientMsg::DeviceActApprove { proof, .. } = &mut garbage {
        proof.sig = URL_SAFE_NO_PAD.encode([7u8; 70]);
    }
    cases.push(("a garbage signature", garbage));

    for (what, msg) in cases {
        let id = action_id_of(&msg);
        let done = w.wrist_run(&wrist, &msg).await;
        assert!(!done.pending, "{what}");
        assert_eq!(
            done.last_for(&id),
            Some(refused(ActRefusal::BadProof)),
            "{what}: {:#?}",
            done.frames
        );
    }
    w.assert_still_held(&wire);
}

// ═════════════════════════════════════════════════════════════════════════════
// the HTTP behaviour of attach
// ═════════════════════════════════════════════════════════════════════════════

/// Mutation M12: an attach answers with the six frame types and never the
/// transcript, however much transcript the focus has.
#[tokio::test]
async fn an_attach_carries_only_the_listed_frames_never_the_transcript_and_is_complete_every_time()
{
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;

    // The focus has a transcript: a phone's attach is sent it (the control).
    let marker = format!("transcript-{}", uuid::Uuid::new_v4().simple());
    say(&w.sat, TAG, &format!("hello {marker}"));
    let started = Instant::now();
    loop {
        let turns = w.snapshot().await;
        if format!("{turns:?}").contains(&marker) {
            break;
        }
        assert!(started.elapsed() < READ_TIMEOUT, "the turn never appeared");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    w.attach_phone().await;
    let wire = w.hold_bash("watch_attach_frames", "ls -la").await;

    let mut seen: Option<Vec<String>> = None;
    for round in 0..5 {
        let began = Instant::now();
        let a = w.wrist_attach(&wrist).await;
        // Completion is the satellite's end-of-replay marker, not the ceiling.
        assert!(a.complete, "round {round}: {:#?}", a.frames);
        assert!(
            began.elapsed() < Duration::from_secs(4),
            "round {round} took {:?}",
            began.elapsed()
        );
        // A card may be sent again when its preview counts arrive: the kinds of
        // frame are what must not change from one attach to the next.
        let mut types: Vec<String> = types_of_frames(&a.frames);
        types.sort();
        types.dedup();
        for never in [
            "session_turns",
            "session_turn_delta",
            "session_turn_origin",
            "session_state",
            "pane_content",
            "welcome",
        ] {
            assert!(!types.iter().any(|t| t == never), "{never} in {types:?}");
        }
        assert!(
            !a.http.text().contains(&marker),
            "transcript text reached the wrist"
        );
        for needed in [
            "session_device_gate",
            "session_approval_card",
            "session_approval_stall",
        ] {
            assert!(
                types.iter().any(|t| t == needed),
                "no {needed} in {types:?}"
            );
        }
        // Every frame is as the phone's attach would have it, addressed to the satellite.
        for f in &a.frames {
            assert_eq!(f["host"], HOST, "{f}");
            assert_eq!(f["tag"], TAG, "{f}");
        }
        match &seen {
            None => seen = Some(types),
            Some(first) => assert_eq!(
                &types, first,
                "round {round}: the same attach, a different answer"
            ),
        }
    }
    w.assert_still_held(&wire);
}

/// `ghost` publishes the focus `TAG`, and the primary's router knows it.
async fn ghost_publishes(w: &World, ghost: &mut RawSat) {
    ghost
        .send(&UplinkFrame::Publish {
            msg: ServerMsg::FocusRegistryUpdated {
                // As a personal host publishes it: no project path.
                focuses: vec![serde_json::from_value(json!({
                    "tag": TAG, "display_name": "x", "agent_name": "cody", "is_built_in": false,
                }))
                .unwrap()],
                host: Some("ghost".into()),
            },
        })
        .await;
    Rig::wait_until("the primary to know the ghost's focus", || {
        w.primary.hub.router().publishes("ghost", TAG)
    })
    .await;
}

#[tokio::test]
async fn an_attach_that_never_hears_the_end_of_replay_marker_returns_what_arrived_incomplete_at_the_ceiling(
) {
    let w = World::new_limited(short_ceilings()).await;
    let wrist = w.wrist(WRIST);
    let mut ghost = raw_sat(&w.primary, "ghost", Egress::Personal).await;
    ghost_publishes(&w, &mut ghost).await;

    let (port, token) = (w.primary.ws_port, wrist.token.clone());
    let started = Instant::now();
    let call = tokio::spawn(async move { wrist_attach_raw(port, &token, "ghost", TAG).await });

    // The ghost is asked for the attach, with the end-of-replay marker; it
    // answers one frame and then says nothing more.
    let asked = ghost
        .next("the routed attach", |f| {
            f["uplink"] == "request" && f["msg"]["type"] == "session_attach"
        })
        .await;
    assert_eq!(asked["replay_end"], true, "{asked}");
    assert_eq!(asked["device_id"], wrist.id.as_str(), "{asked}");
    ghost
        .send(&UplinkFrame::Reply {
            id: asked["id"].as_str().unwrap().to_string(),
            msg: ServerMsg::SessionDeviceGate {
                tag: TAG.into(),
                host: Some("ghost".into()),
                open: true,
                approvals: None,
                images: None,
            },
        })
        .await;

    let resp = call.await.unwrap();
    let a = attached(resp);
    assert!(!a.complete, "{:#?}", a.frames);
    assert!(
        started.elapsed() >= Duration::from_millis(250),
        "it gave up after {:?}, before its ceiling",
        started.elapsed()
    );
    assert!(started.elapsed() < Duration::from_secs(4));
    assert_eq!(
        types_of_frames(&a.frames),
        ["session_device_gate"],
        "{:#?}",
        a.frames
    );
    assert_eq!(a.frames[0]["host"], "ghost");
}

fn types_of_frames(frames: &[Value]) -> Vec<String> {
    frames
        .iter()
        .map(|f| f["type"].as_str().unwrap_or("?").to_string())
        .collect()
}

#[tokio::test]
async fn only_a_watchs_attach_asks_the_satellite_for_the_end_of_replay_marker() {
    let mut w = World::new_limited(short_ceilings()).await;
    let wrist = w.wrist(WRIST);
    let mut ghost = raw_sat(&w.primary, "ghost", Egress::Personal).await;
    ghost_publishes(&w, &mut ghost).await;

    // A phone's attach to the ghost.
    w.phone
        .conn
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: Some("ghost".into()),
            approval_cards: false,
        })
        .await;
    let asked = ghost
        .next("the phone's routed attach", |f| {
            f["uplink"] == "request" && f["msg"]["type"] == "session_attach"
        })
        .await;
    assert!(asked.get("replay_end").is_none(), "{asked}");

    // A watch's.
    let (port, token) = (w.primary.ws_port, wrist.token.clone());
    let call = tokio::spawn(async move { wrist_attach_raw(port, &token, "ghost", TAG).await });
    let asked = ghost
        .next("the watch's routed attach", |f| {
            f["uplink"] == "request" && f["msg"]["type"] == "session_attach"
        })
        .await;
    assert_eq!(asked["replay_end"], true, "{asked}");
    let _ = call.await.unwrap();
}

// ═════════════════════════════════════════════════════════════════════════════
// the HTTP behaviour of act
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn an_answer_the_satellite_does_not_give_in_time_is_pending_and_a_later_status_resolves_it() {
    let mut w = World::new_limited(short_ceilings()).await;
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    // A second host that accepts the watch and never answers.
    let mut ghost = raw_sat(&w.primary, "ghost", Egress::Personal).await;
    ghost
        .send(&UplinkFrame::Client {
            msg: ClientMsg::DeviceAcceptancesReport {
                accepted: vec![nostromo::ipc::act::AcceptedDevice {
                    device_id: wrist.id.clone(),
                    key_id: wrist.key.key_id(),
                }],
            },
        })
        .await;
    Rig::wait_until("the primary to apply the ghost's report", || {
        w.primary.hub.host_accepts("ghost", &wrist.id)
    })
    .await;

    let (card_id, nonce) = (made_up(43), made_up(22));
    let msg = Signer::new(&wrist.key, &wrist.id).approve_raw(
        "ghost",
        TAG,
        &card_id,
        &card_id,
        &nonce,
        "deny",
        w.now_ms(),
    );
    let id = action_id_of(&msg);
    let started = Instant::now();
    let done = w.wrist_run(&wrist, &msg).await;
    assert!(done.pending, "{:#?}", done.frames);
    assert!(
        started.elapsed() >= Duration::from_millis(250),
        "it gave up after {:?}, before its ceiling",
        started.elapsed()
    );
    assert!(
        done.story(&id).iter().all(|o| !is_final(o.0)),
        "a last word without one being given: {:#?}",
        done.frames
    );
    // Control: the approve did reach the host.
    let forwarded = ghost
        .next("the forwarded approve", |f| {
            f["uplink"] == "act" && f["msg"]["type"] == "device_act_approve"
        })
        .await;
    assert_eq!(forwarded["device_id"], wrist.id.as_str());

    // The host answers late; the watch asks where its action stands, over the
    // same endpoint, and is told.
    let (port, token, id_for_status) = (w.primary.ws_port, wrist.token.clone(), id.clone());
    let status = tokio::spawn(async move {
        let msg = ClientMsg::DeviceActStatus {
            host: "ghost".into(),
            action_ids: vec![id_for_status],
        };
        wrist_act(port, &token, &msg).await
    });
    let asked = ghost
        .next("the forwarded status", |f| {
            f["uplink"] == "act" && f["msg"]["type"] == "device_act_status"
        })
        .await;
    assert_eq!(asked["device_id"], wrist.id.as_str());
    ghost
        .send(&UplinkFrame::ActReply {
            msg: ServerMsg::DeviceActResult {
                action_id: id.clone(),
                host: "ghost".into(),
                state: ActState::Answered,
                reason: None,
                at_ms: real_now_ms(),
                server_time_ms: real_now_ms(),
                by: Some(WRIST.into()),
                choice: Some("deny".into()),
            },
        })
        .await;
    let resolved = acted(status.await.unwrap());
    assert!(!resolved.pending, "{:#?}", resolved.frames);
    assert_eq!(
        resolved.last_for(&id),
        Some(answered(WRIST, "deny")),
        "{:#?}",
        resolved.frames
    );
}

#[tokio::test]
async fn resending_the_same_signed_answer_has_one_effect_and_a_status_reads_the_recorded_word() {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let wire = w.hold_bash("watch_resend", "ls -la").await;
    let (_, card) = w.wrist_card(&wrist).await;
    let allow = w.wrist_approve(&wrist, &card, "allow_once");
    let id = action_id_of(&allow);

    let first = w.wrist_run(&wrist, &allow).await;
    assert_eq!(first.last_for(&id), Some(answered(WRIST, "allow_once")));
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;

    // The same bytes again, as a watch whose answer was lost would send them.
    for round in 0..2 {
        let again = w.wrist_run(&wrist, &allow).await;
        assert!(!again.pending, "round {round}");
        assert_eq!(
            again.last_for(&id),
            Some(answered(WRIST, "allow_once")),
            "round {round}: {:#?}",
            again.frames
        );
    }

    // And a status over the same endpoint is told the same.
    let status = ClientMsg::DeviceActStatus {
        host: HOST.into(),
        action_ids: vec![id.clone()],
    };
    let told = w.wrist_run(&wrist, &status).await;
    assert!(!told.pending, "{:#?}", told.frames);
    // A status reads the recorded state (as a phone's does: no `by`/`choice`).
    assert_eq!(
        told.last_for(&id).map(|o| o.0),
        Some(ActState::Answered),
        "{:#?}",
        told.frames
    );

    tokio::time::sleep(Duration::from_millis(300)).await;
    let answers = cli_answers(&w.fake);
    assert_eq!(answers.len(), 1, "one effect at the CLI: {answers:?}");
    assert_eq!(answers[0]["behavior"], "allow");
    assert!(!w.is_held(&wire.tool_use_id));
}

// ═════════════════════════════════════════════════════════════════════════════
// first answer wins, across the Mac, the phone and the watch
// ═════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn the_watch_answers_first_then_the_phone_is_told_apple_watch_won_and_the_mac_is_told_already_resolved(
) {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    w.attach_cards().await;
    let wire = w.hold_bash("three_way", "ls -la").await;
    let phone_card = w.next_card().await;
    let (_, wrist_card) = w.wrist_card(&wrist).await;

    // The watch is first.
    let allow = w.wrist_approve(&wrist, &wrist_card, "allow_once");
    let id = action_id_of(&allow);
    let done = w.wrist_run(&wrist, &allow).await;
    assert_eq!(done.last_for(&id), Some(answered(WRIST, "allow_once")));

    // The phone's own Allow comes second: told who won.
    let late = w.approve_msg(&phone_card, "allow_once");
    let told = w.run(&late).await;
    assert_eq!(
        told.last(),
        Some(&answered_elsewhere(WRIST, Some("allow_once"))),
        "{told:?}"
    );

    // The Mac's own answer comes third: already resolved, and by what.
    app_within(&mut w.app, TWO_SECONDS, "approval_resolved", |m| {
        matches!(m, ServerMsg::ApprovalResolved { .. })
    })
    .await;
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
    let answers = cli_answers(&w.fake);
    assert_eq!(answers.len(), 1, "one effect at the CLI: {answers:?}");
    assert_eq!(answers[0]["behavior"], "allow");
}

#[tokio::test]
async fn the_mac_answers_first_and_a_late_watch_allow_is_told_who_won() {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let wire = w.hold_bash("mac_first_watch", "ls -la").await;
    let (_, card) = w.wrist_card(&wrist).await;

    w.app.deny(&wire.request_id).await;
    Rig::wait_until("the Mac's deny to land", || !w.is_held(&wire.tool_use_id)).await;

    let allow = w.wrist_approve(&wrist, &card, "allow_once");
    let id = action_id_of(&allow);
    let done = w.wrist_run(&wrist, &allow).await;
    assert!(!done.pending, "{:#?}", done.frames);
    assert_eq!(
        done.last_for(&id),
        Some(answered_elsewhere(HOST, Some("deny"))),
        "{:#?}",
        done.frames
    );
    assert!(!stdin_allows(&w.fake));
}
