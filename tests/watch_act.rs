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
                revision: None,
                run_id: None,
                tag: None,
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

// ═════════════════════════════════════════════════════════════════════════════
// the wrist limit does not depend on the host: a satellite on an older daemon
// ═════════════════════════════════════════════════════════════════════════════
//
// A satellite on main applies a phone's limits to every card (it does not know
// the wrist). The primary of this daemon holds a watch to the wrist itself: it
// gives a watch cards only from a host that has sent an end of replay (only a
// daemon that knows the wrist sends one), re-checks every card it does give,
// and forwards a watch's Allow only for a card it gave as Allow-able.

/// A watch's attach with a longer ceiling than `short_ceilings`, so "answered
/// at once" can be told from "waited for the ceiling".
const OLD_ATTACH_CEILING: Duration = Duration::from_millis(1_000);

fn old_satellite_ceilings() -> WsLimits {
    WsLimits {
        watch_attach_limit: OLD_ATTACH_CEILING,
        watch_act_limit: Duration::from_millis(300),
        ..Default::default()
    }
}

/// The card a satellite on main sends for a held `Bash` of `command`: made with
/// a phone's limits, as its host does for every device.
fn phone_limits_card(request_id: &str, command: &str) -> DeviceApprovalCardWire {
    let input = json!({ "command": command, "description": "d" });
    let kind = nostromo::approvals::request::ToolKind::of("Bash");
    let mut req: ApprovalRequestWire = serde_json::from_value(json!({
        "request_id": request_id,
        "tag": TAG,
        "tool_use_id": format!("tu-{request_id}"),
        "agent": { "name": "Cody" },
        "tool_name": "Bash",
        "display_name": "Bash",
        "tool_kind": kind,
        "input": input,
        "display": ApprovalDisplay::build(kind, &input),
        "cwd": "/code/blog",
        "reason": { "kind": "ask_rule", "text": "r" },
        "flags": {
            "default_to_no": false,
            "suppress_always_allow_rule": false,
            "requires_user_interaction": false,
            "classifier_approvable": false
        },
        "options": ["allow_once", "deny", "deny_and_stop", "deny_with_note"],
        "created_at_ms": 1_733_400_000_000u64,
        "deadline_at_ms": 4_733_400_900_000u64
    }))
    .unwrap();
    req.device_nonce = nostromo::approvals::wire::DeviceNonce::new("AAAAAAAAAAAAAAAAAAAAAA");
    nostromo::approvals::device::card_for(DeviceKind::Iphone, &req)
}

/// A one-line command of exactly `n` scalars.
fn one_line_of(n: usize) -> String {
    format!("echo {}", "a".repeat(n - "echo ".len()))
}

/// The cards an old satellite holds: allowable to a phone, too big for a wrist.
struct OldCards {
    /// A one-line command of 4,000 scalars (the phone's limit).
    long_line: DeviceApprovalCardWire,
    /// A command with a line break.
    two_lines: DeviceApprovalCardWire,
    /// A short one-line command: fits a wrist.
    short: DeviceApprovalCardWire,
}

fn old_cards() -> OldCards {
    let cards = OldCards {
        long_line: phone_limits_card("req-old-long-line", &one_line_of(4_000)),
        two_lines: phone_limits_card("req-old-two-lines", "echo a\necho b"),
        short: phone_limits_card("req-old-short", "ls -la"),
    };
    for (name, card) in [
        ("long line", &cards.long_line),
        ("two lines", &cards.two_lines),
        ("short", &cards.short),
    ] {
        assert_eq!(card.deny_only, None, "{name}: allowable to a phone");
    }
    cards
}

fn accepted_device(id: &str, key: &DeviceKey) -> nostromo::ipc::act::AcceptedDevice {
    nostromo::ipc::act::AcceptedDevice {
        device_id: id.to_string(),
        key_id: key.key_id(),
    }
}

/// A fake satellite named `ghost` that publishes the focus and accepts `devices`
/// (the watch and, when given, the phone), as a satellite on main would.
async fn old_satellite(w: &World, devices: Vec<nostromo::ipc::act::AcceptedDevice>) -> RawSat {
    let mut ghost = raw_sat(&w.primary, "ghost", Egress::Personal).await;
    ghost_publishes(w, &mut ghost).await;
    let ids: Vec<String> = devices.iter().map(|d| d.device_id.clone()).collect();
    ghost
        .send(&UplinkFrame::Client {
            msg: ClientMsg::DeviceAcceptancesReport { accepted: devices },
        })
        .await;
    Rig::wait_until("the primary to apply the ghost's report", || {
        ids.iter().all(|id| w.primary.hub.host_accepts("ghost", id))
    })
    .await;
    ghost
}

/// The old satellite's answer to the routed attach `asked`: an approvals-open
/// gate and `cards`; with `end`, the end-of-replay envelope after them (main's
/// satellite never sends it).
async fn old_satellite_answers(
    ghost: &mut RawSat,
    asked: &Value,
    cards: &[&DeviceApprovalCardWire],
    end: bool,
) {
    let id = asked["id"].as_str().expect("a request id").to_string();
    ghost
        .send(&UplinkFrame::Reply {
            id: id.clone(),
            msg: ServerMsg::SessionDeviceGate {
                tag: TAG.into(),
                host: Some("ghost".into()),
                open: true,
                approvals: Some(ApprovalsGate::Open),
                images: None,
            },
        })
        .await;
    for card in cards {
        ghost
            .send(&UplinkFrame::Reply {
                id: id.clone(),
                msg: ServerMsg::SessionApprovalCard {
                    tag: TAG.into(),
                    host: Some("ghost".into()),
                    card: (*card).clone(),
                },
            })
            .await;
    }
    if end {
        ghost.send(&UplinkFrame::ReplayEnd { id }).await;
    }
}

/// The watch attaches to the ghost's focus; the ghost answers with `cards`
/// (and an end of replay when `end`). Returns what the watch was answered.
async fn wrist_attach_to_old_satellite(
    w: &World,
    wrist: &Wrist,
    ghost: &mut RawSat,
    cards: &[&DeviceApprovalCardWire],
    end: bool,
) -> Attached {
    let (port, token) = (w.primary.ws_port, wrist.token.clone());
    let call = tokio::spawn(async move { wrist_attach_raw(port, &token, "ghost", TAG).await });
    let asked = ghost
        .next("the watch's routed attach", |f| {
            f["uplink"] == "request" && f["msg"]["type"] == "session_attach"
        })
        .await;
    assert_eq!(asked["replay_end"], true, "{asked}");
    old_satellite_answers(ghost, &asked, cards, end).await;
    attached(call.await.unwrap())
}

/// The watch's signed answer to `card` on the ghost.
fn wrist_answers_ghost(
    w: &World,
    wrist: &Wrist,
    card: &DeviceApprovalCardWire,
    answer: &str,
) -> ClientMsg {
    Signer::new(&wrist.key, &wrist.id).approve("ghost", TAG, card, answer, w.now_ms())
}

/// `msg` was refused `deny_only` by the primary, and the ghost heard nothing.
async fn assert_refused_deny_only_and_not_forwarded(
    w: &World,
    wrist: &Wrist,
    ghost: &mut RawSat,
    msg: &ClientMsg,
    what: &str,
) {
    let id = action_id_of(msg);
    let done = w.wrist_run(wrist, msg).await;
    assert!(!done.pending, "{what}: {:#?}", done.frames);
    assert_eq!(
        done.last_for(&id),
        Some(refused(ActRefusal::DenyOnly)),
        "{what}: {:#?}",
        done.frames
    );
    ghost.settle().await;
    assert!(
        !ghost.was_sent_an_act(),
        "{what}: the old satellite was sent the action"
    );
}

/// `msg` reached the ghost as an `act` frame, for this watch.
async fn assert_forwarded_to_ghost(
    w: &World,
    wrist: &Wrist,
    ghost: &mut RawSat,
    msg: &ClientMsg,
    what: &str,
) {
    let id = action_id_of(msg);
    let done = w.wrist_run(wrist, msg).await;
    assert!(
        done.story(&id).iter().all(|o| o.0 != ActState::Refused),
        "{what}: refused: {:#?}",
        done.frames
    );
    let sent = ghost
        .next(what, |f| {
            f["uplink"] == "act"
                && f["msg"]["type"] == "device_act_approve"
                && f["msg"]["proof"]["action_id"] == id.as_str()
        })
        .await;
    assert_eq!(sent["device_id"], wrist.id.as_str(), "{what}");
}

fn served_card<'a>(a: &'a Attached, card: &DeviceApprovalCardWire) -> Option<&'a Value> {
    a.of("session_approval_card")
        .into_iter()
        .find(|f| f["card"]["card_id"] == card.card_id.as_str())
}

/// Variant 1: a host that accepts the watch, holds Allow-able phone cards and
/// never sends an end of replay (as main's satellite does).
#[tokio::test]
async fn a_host_that_never_sends_an_end_of_replay_gives_a_watch_no_card_and_no_allow() {
    let mut w = World::new_limited(old_satellite_ceilings()).await;
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let mut ghost = old_satellite(&w, vec![accepted_device(&wrist.id, &wrist.key)]).await;
    let cards = old_cards();

    let started = Instant::now();
    let first = wrist_attach_to_old_satellite(
        &w,
        &wrist,
        &mut ghost,
        &[&cards.long_line, &cards.two_lines],
        false,
    )
    .await;
    assert!(
        started.elapsed() >= OLD_ATTACH_CEILING - Duration::from_millis(100),
        "the first read gave up after {:?}, before its ceiling",
        started.elapsed()
    );
    assert!(!first.complete, "{:#?}", first.frames);
    assert!(
        first.of("session_approval_card").is_empty(),
        "a card from a host that sent no end of replay: {:#?}",
        first.frames
    );
    assert!(
        !first.http.text().contains("echo aaaa"),
        "the command text reached the wrist"
    );

    // A second read of the same focus does not wait the ceiling out again.
    let second_started = Instant::now();
    let second = attached(wrist_attach_raw(w.primary.ws_port, &wrist.token, "ghost", TAG).await);
    assert!(
        second_started.elapsed() < OLD_ATTACH_CEILING / 2,
        "the second read took {:?}",
        second_started.elapsed()
    );
    assert!(!second.complete, "{:#?}", second.frames);
    assert!(
        second.of("session_approval_card").is_empty(),
        "{:#?}",
        second.frames
    );

    // So the watch has nothing to sign; if it signs anyway, an Allow is refused
    // by this primary and the host is never sent it.
    for (what, card) in [
        ("an Allow for the 4,000-scalar line", &cards.long_line),
        ("an Allow for the two-line command", &cards.two_lines),
    ] {
        let allow = wrist_answers_ghost(&w, &wrist, card, "allow_once");
        assert_refused_deny_only_and_not_forwarded(&w, &wrist, &mut ghost, &allow, what).await;
    }
    // A Deny is always taken: it is forwarded to the host.
    for (what, card) in [
        ("a Deny for the 4,000-scalar line", &cards.long_line),
        ("a Deny for the two-line command", &cards.two_lines),
    ] {
        let deny = wrist_answers_ghost(&w, &wrist, card, "deny");
        assert_forwarded_to_ghost(&w, &wrist, &mut ghost, &deny, what).await;
    }
}

/// A host that sent no end of replay by the first read's ceiling may send one
/// later: reads are then as for any host.
#[tokio::test]
async fn a_host_that_sends_its_end_of_replay_late_is_read_normally_from_then_on() {
    let mut w = World::new_limited(old_satellite_ceilings()).await;
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let mut ghost = old_satellite(&w, vec![accepted_device(&wrist.id, &wrist.key)]).await;
    let cards = old_cards();

    let (port, token) = (w.primary.ws_port, wrist.token.clone());
    let call = tokio::spawn(async move { wrist_attach_raw(port, &token, "ghost", TAG).await });
    let asked = ghost
        .next("the routed attach", |f| {
            f["uplink"] == "request" && f["msg"]["type"] == "session_attach"
        })
        .await;
    old_satellite_answers(&mut ghost, &asked, &[&cards.short], false).await;
    let first = attached(call.await.unwrap());
    assert!(!first.complete);
    assert!(first.of("session_approval_card").is_empty());

    // The host sends its end of replay after all.
    ghost
        .send(&UplinkFrame::ReplayEnd {
            id: asked["id"].as_str().unwrap().to_string(),
        })
        .await;
    // (The primary has handled it once it has answered a later frame.)
    ghost.settle().await;
    // The next read asks the host to look again, and is complete on its answer.
    let token = wrist.token.clone();
    let call = tokio::spawn(async move { wrist_attach_raw(port, &token, "ghost", TAG).await });
    let look = ghost
        .next("the look at the open attach", |f| f["uplink"] == "look")
        .await;
    ghost
        .send(&UplinkFrame::ReplayEnd {
            id: look["id"].as_str().unwrap().to_string(),
        })
        .await;
    let later = attached(call.await.unwrap());
    assert!(later.complete, "{:#?}", later.frames);
    let short = served_card(&later, &cards.short)
        .unwrap_or_else(|| panic!("no card once the host sent its end: {:#?}", later.frames));
    assert!(short["card"]["deny_only"].is_null(), "{short}");
}

/// Variant 2: a host that sends an end of replay but applies a phone's limits.
#[tokio::test]
async fn a_card_a_host_made_with_a_phones_limits_is_given_to_a_watch_as_wrist_limited() {
    let mut w = World::new_limited(old_satellite_ceilings()).await;
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let mut ghost = old_satellite(&w, vec![accepted_device(&wrist.id, &wrist.key)]).await;
    let cards = old_cards();

    let a = wrist_attach_to_old_satellite(
        &w,
        &wrist,
        &mut ghost,
        &[&cards.long_line, &cards.two_lines, &cards.short],
        true,
    )
    .await;
    assert!(a.complete, "{:#?}", a.frames);

    // The two big cards are Deny-only for the wrist, and nothing else changed.
    for (what, sent) in [
        ("the 4,000-scalar line", &cards.long_line),
        ("the two-line command", &cards.two_lines),
    ] {
        let frame = served_card(&a, sent).unwrap_or_else(|| panic!("{what}: {:#?}", a.frames));
        assert_eq!(frame["card"]["deny_only"], "wrist_limit", "{what}");
        assert_eq!(frame["card"]["card_digest"], sent.card_digest.as_str());
        let mut served = frame["card"].clone();
        served.as_object_mut().unwrap().remove("deny_only");
        let mut original = serde_json::to_value(sent).unwrap();
        original.as_object_mut().unwrap().remove("deny_only");
        assert_eq!(served, original, "{what}: every other field as sent");
    }
    // The short one-line command is as a phone would have it: allowable.
    let short = served_card(&a, &cards.short).expect("the short card");
    assert!(short["card"]["deny_only"].is_null(), "{short}");

    // An Allow for a big card is refused and never reaches the host.
    for (what, card) in [
        ("an Allow for the 4,000-scalar line", &cards.long_line),
        ("an Allow for the two-line command", &cards.two_lines),
    ] {
        let allow = wrist_answers_ghost(&w, &wrist, card, "allow_once");
        assert_refused_deny_only_and_not_forwarded(&w, &wrist, &mut ghost, &allow, what).await;
    }
    // An Allow for the short card is forwarded.
    let allow = wrist_answers_ghost(&w, &wrist, &cards.short, "allow_once");
    assert_forwarded_to_ghost(
        &w,
        &wrist,
        &mut ghost,
        &allow,
        "an Allow for the short card",
    )
    .await;
    // A Deny for a big card is forwarded.
    let deny = wrist_answers_ghost(&w, &wrist, &cards.long_line, "deny");
    assert_forwarded_to_ghost(&w, &wrist, &mut ghost, &deny, "a Deny for the big card").await;
}

/// The primary's gate is for a watch: a phone on the same session is given the
/// card as the host made it, and its Allow goes to the host.
#[tokio::test]
async fn a_phone_on_the_same_old_satellite_session_is_given_the_big_card_allowable_and_its_allow_is_forwarded(
) {
    let mut w = World::new_limited(old_satellite_ceilings()).await;
    let mut ghost = old_satellite(&w, vec![accepted_device(&w.phone.id, &w.key)]).await;
    let cards = old_cards();

    w.phone
        .conn
        .send(&ClientMsg::SessionAttach {
            tag: TAG.into(),
            host: Some("ghost".into()),
            approval_cards: true,
        })
        .await;
    let asked = ghost
        .next("the phone's routed attach", |f| {
            f["uplink"] == "request" && f["msg"]["type"] == "session_attach"
        })
        .await;
    assert!(asked.get("replay_end").is_none(), "{asked}");
    old_satellite_answers(
        &mut ghost,
        &asked,
        &[&cards.long_line, &cards.two_lines],
        false,
    )
    .await;

    let seen = w
        .phone_sees(Duration::from_secs(5), "the 4,000-scalar card", |m| {
            card_of(m).is_some_and(|c| c.card_id == cards.long_line.card_id)
        })
        .await;
    let card = card_of(&seen).unwrap();
    assert_eq!(card.deny_only, None, "a phone is never wrist limited");
    assert_eq!(card.card_digest, cards.long_line.card_digest);

    let allow = w
        .signer()
        .approve("ghost", TAG, &card, "allow_once", w.now_ms());
    let id = action_id_of(&allow);
    w.phone.conn.send(&allow).await;
    let sent = ghost
        .next("the phone's Allow", |f| {
            f["uplink"] == "act"
                && f["msg"]["type"] == "device_act_approve"
                && f["msg"]["proof"]["action_id"] == id.as_str()
        })
        .await;
    assert_eq!(sent["device_id"], w.phone.id.as_str());
}

// ═════════════════════════════════════════════════════════════════════════════
// end to end over HTTP, on the real world
// ═════════════════════════════════════════════════════════════════════════════

/// X7b: the Mac's "Approvals from devices" switch goes off while the watch's
/// attach is open: the watch's next read shows no card.
#[tokio::test]
async fn when_the_mac_turns_approvals_from_devices_off_the_watchs_next_read_shows_no_card() {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let wire = w.hold_bash("switch_off_watch", "ls -la").await;
    let (first, card) = w.wrist_card(&wrist).await;
    assert_eq!(first.gate_approvals().as_deref(), Some("open"));
    assert!(card.deny_only.is_none());

    w.disable_approvals();

    let next = w.wrist_attach(&wrist).await;
    assert!(next.complete, "{:#?}", next.frames);
    assert!(
        next.card().is_none(),
        "a card after the switch went off: {:#?}",
        next.frames
    );
    assert_eq!(
        next.gate_approvals().as_deref(),
        Some("switched_off"),
        "{:#?}",
        next.frames
    );
    assert!(!next.http.text().contains("ls -la"));
    // Its answer to the card it was shown is refused as well.
    let allow = w.wrist_approve(&wrist, &card, "allow_once");
    let id = action_id_of(&allow);
    let done = w.wrist_run(&wrist, &allow).await;
    assert_eq!(
        done.last_for(&id),
        Some(refused(ActRefusal::ApprovalsOff)),
        "{:#?}",
        done.frames
    );
    w.assert_still_held(&wire);
}

/// X12: what a paired device's queue would not write is not in a watch's read
/// either. A focus that becomes withheld from devices while the watch's attach
/// is open: its gate and stall, kept from before, are not in the next read.
#[tokio::test]
async fn a_focus_withheld_from_devices_after_the_attach_opened_has_no_gate_or_stall_in_the_next_read(
) {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    let _wire = w.hold_bash("withheld_after_attach", "ls -la").await;
    let (first, card) = w.wrist_card(&wrist).await;
    // Control: until then the attach carries the focus's gate and stall.
    assert_eq!(first.gate_approvals().as_deref(), Some("open"));
    assert!(
        first
            .of("session_approval_stall")
            .iter()
            .any(|f| f["stall_id"] == card.stall_id.as_str()),
        "{:#?}",
        first.frames
    );

    w.primary
        .session_mgr
        .lock()
        .unwrap()
        .sensitive_tags()
        .mark_tag(TAG);

    let next = w.wrist_attach(&wrist).await;
    for withheld in ["session_device_gate", "session_approval_stall"] {
        assert!(
            next.of(withheld).is_empty(),
            "a {withheld} of a focus withheld from devices: {:#?}",
            next.frames
        );
    }
}

/// X6: an Allow for a card this watch was never given is refused and never runs.
#[tokio::test]
async fn an_allow_for_a_card_offered_only_to_the_phone_or_another_watch_is_refused_and_never_runs()
{
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    let other = w.wrist("Apple Watch 2");
    w.grant_wrist(&wrist).await;
    w.grant_wrist(&other).await;
    w.attach_cards().await;
    let wire = w.hold_bash("offered_elsewhere", "ls -la").await;
    let phone_card = w.next_card().await;
    let (_, others_card) = w.wrist_card(&other).await;
    assert_eq!(others_card.card_id, phone_card.card_id);

    for (what, card) in [
        ("the phone's card", &phone_card),
        ("another watch's card", &others_card),
    ] {
        let allow = w.wrist_approve(&wrist, card, "allow_once");
        let id = action_id_of(&allow);
        let done = w.wrist_run(&wrist, &allow).await;
        assert!(!done.pending, "{what}");
        assert_eq!(
            done.last_for(&id),
            Some(refused(ActRefusal::DenyOnly)),
            "{what}: {:#?}",
            done.frames
        );
        w.assert_still_held(&wire);
    }
}

/// X8: a refused watch answer is final.
#[tokio::test]
async fn a_refused_watch_allow_is_still_refused_with_the_same_reason_once_the_card_has_been_read() {
    let mut w = World::new().await;
    w.enable_approvals();
    let wrist = w.wrist(WRIST);
    w.grant_wrist(&wrist).await;
    w.attach_cards().await;
    let wire = w.hold_bash("refused_is_final", "ls -la").await;
    let phone_card = w.next_card().await;

    // Signed for a card the watch has not read: refused.
    let early = w.wrist_approve(&wrist, &phone_card, "allow_once");
    let early_id = action_id_of(&early);
    let done = w.wrist_run(&wrist, &early).await;
    assert_eq!(
        done.last_for(&early_id),
        Some(refused(ActRefusal::DenyOnly))
    );
    w.assert_still_held(&wire);

    // The condition is gone: the watch reads the card.
    let (_, read) = w.wrist_card(&wrist).await;
    assert_eq!(read.card_id, phone_card.card_id);

    // The same signed answer, sent again, is refused again, for the same reason.
    let again = w.wrist_run(&wrist, &early).await;
    assert!(!again.pending);
    assert_eq!(
        again.last_for(&early_id),
        Some(refused(ActRefusal::DenyOnly)),
        "{:#?}",
        again.frames
    );
    w.assert_still_held(&wire);

    // A fresh answer is taken now (so the condition really is gone) ...
    let fresh = w.wrist_approve(&wrist, &read, "allow_once");
    let fresh_id = action_id_of(&fresh);
    let done = w.wrist_run(&wrist, &fresh).await;
    assert_eq!(
        done.last_for(&fresh_id),
        Some(answered(WRIST, "allow_once")),
        "{:#?}",
        done.frames
    );
    Rig::wait_until("the CLI to be answered", || cli_answers(&w.fake).len() == 1).await;

    // ... and the refused one is still refused, never told "answered".
    let last = w.wrist_run(&wrist, &early).await;
    assert_eq!(
        last.last_for(&early_id),
        Some(refused(ActRefusal::DenyOnly)),
        "{:#?}",
        last.frames
    );
    let answers = cli_answers(&w.fake);
    assert_eq!(answers.len(), 1, "one effect at the CLI: {answers:?}");
}
