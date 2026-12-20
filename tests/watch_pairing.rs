//! Pairing an Apple Watch through the phone, end to end (`docs/device-watch.md`).
//!
//! A phone that holds Act signs `device_act_pair_watch` and is sent a one-use
//! code locked to a watch; the watch redeems it over HTTP (`POST
//! /v1/watch/pair`) and becomes its own device of kind `watch`. Real daemon
//! front end (`tests/support/ws_rig.rs`), a tempdir registry, loopback sockets.
//!
//! What these pin, from outside: who may ask (only a phone or iPad on Act, with
//! a fresh, unused, correctly signed request, at most six a minute); what the
//! code is (single use, five minutes, one open per phone, locked to a watch
//! over a WebSocket `Pair`, never the kind the redeemer says); who is told how
//! it ended; and that neither the code nor the token is logged.

use std::time::Duration;

use nostromo::ipc::act::{ActRefusal, ActState, ActivityEntry, ActivityKind};
use nostromo::ipc::devices::{
    DeviceKind, PairOutcomeKind, PairRefusedReason, RevokedBy, SatelliteAdmin,
};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use serde_json::{json, Value};

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/watch_rig.rs"]
mod watch;
use watch::*;

fn outcome_of(msg: &ServerMsg) -> Option<(PairOutcomeKind, Option<DeviceKind>, Option<String>)> {
    match msg {
        ServerMsg::DevicePairOutcome {
            outcome,
            kind,
            name,
            ..
        } => Some((*outcome, *kind, name.clone())),
        _ => None,
    }
}

async fn next_outcome(
    conn: &mut Conn,
    what: &str,
) -> (PairOutcomeKind, Option<DeviceKind>, Option<String>) {
    let msg = tokio::time::timeout(
        Duration::from_secs(3),
        conn.next_matching(what, |m| outcome_of(m).is_some()),
    )
    .await
    .unwrap_or_else(|_| panic!("no {what}"));
    outcome_of(&msg).unwrap()
}

fn registry_has_no_watch(rig: &Rig) -> bool {
    let (devices, _) = rig.registry.summaries(|_| false);
    devices.iter().all(|d| d.kind != DeviceKind::Watch)
}

// ── who may ask ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_phone_on_the_view_tier_is_refused_not_act_and_no_code_is_made() {
    let rig = Rig::new().await;
    let minted = rig.mint_device("iPhone");
    // It has a key of its own; the daemon has never been told it (no Act grant).
    let phone = ActPhone {
        minted,
        key: DeviceKey::new(),
    };
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let (msg, id) = phone.request();
    assert_eq!(refusal_of(&mut conn, &msg, &id).await, ActRefusal::NotAct);
    conn.sync().await;
    assert!(
        conn.take_all()
            .iter()
            .all(|m| !matches!(m, ServerMsg::DeviceWatchPairing { .. })),
        "a code was issued to a phone that does not hold Act"
    );
}

#[tokio::test]
async fn a_phone_whose_act_was_raised_but_not_confirmed_is_still_refused_not_act() {
    let rig = Rig::new().await;
    let minted = rig.mint_device("iPhone");
    rig.registry
        .raise_act(&minted.device_id, std::time::Instant::now())
        .expect("a raise");
    let phone = ActPhone {
        minted,
        key: DeviceKey::new(),
    };
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let (msg, id) = phone.request();
    assert_eq!(refusal_of(&mut conn, &msg, &id).await, ActRefusal::NotAct);
}

#[tokio::test]
async fn an_act_phone_and_an_act_ipad_are_each_given_a_code() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let ipad = {
        let r = rig
            .registry
            .redeem("iPad", DeviceKind::Ipad, None, None)
            .unwrap();
        let key = DeviceKey::new();
        grant_act_in_registry(&rig, &r.device_id, &key);
        ActPhone {
            minted: Minted {
                device_id: r.device_id,
                token: r.token,
                name: r.name,
            },
            key,
        }
    };
    for who in [&phone, &ipad] {
        let mut conn = rig.device(&who.minted.token, &[], vec![]).await;
        let code = get_code(&mut conn, who).await;
        assert_eq!(code.code.len(), 6, "{code:?}");
        assert!(code.code.chars().all(|c| c.is_ascii_digit()), "{code:?}");
    }
}

#[tokio::test]
async fn the_answer_names_the_request_the_code_the_time_the_addresses_and_the_port() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let (msg, id) = phone.request();
    let before = now_ms();
    let code = match ask(&mut conn, &msg, &id).await {
        Answer::Code(c) => c,
        Answer::Refused(r) => panic!("{r:?}"),
    };
    assert_eq!(code.request_id, id, "request_id is the proof's action id");
    assert_eq!(code.port, rig.ws_port);
    assert!(
        code.addresses.iter().any(|a| a == "127.0.0.1"),
        "the configured pair_host is on the list: {:?}",
        code.addresses
    );
    let five_minutes = 5 * 60 * 1000;
    assert!(
        code.expires_at_ms >= before + five_minutes - 2_000
            && code.expires_at_ms <= now_ms() + five_minutes + 2_000,
        "five minutes from now: {} vs {before}",
        code.expires_at_ms
    );
    // To that connection only: another connection of another device hears nothing.
    let other = act_phone(&rig, "iPad Two");
    let mut other_conn = rig.device(&other.minted.token, &[], vec![]).await;
    other_conn.sync().await;
    assert!(other_conn
        .take_all()
        .iter()
        .all(|m| !matches!(m, ServerMsg::DeviceWatchPairing { .. })));
}

#[tokio::test]
async fn the_verb_from_a_local_peer_is_refused_and_makes_no_code() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let (msg, _id) = phone.request();
    // A local process (the CLI) is not a paired device: the verb is the phone's.
    let mut local = rig.unix(vec![], false).await;
    local.send(&msg).await;
    local
        .next_matching("a refusal", |m| matches!(m, ServerMsg::Error { .. }))
        .await;
    local.sync().await;
    assert!(local
        .take_all()
        .iter()
        .all(|m| !matches!(m, ServerMsg::DeviceWatchPairing { .. })));
}

// ── what is checked on the request ────────────────────────────────────────────

#[tokio::test]
async fn a_replayed_proof_is_refused_and_the_first_code_is_untouched() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let id = fresh_action_id();
    let nonce = fresh_nonce();
    let msg = phone.msg(&nonce, phone.proof(&nonce, &id, now_ms()));
    let code = match ask(&mut conn, &msg, &id).await {
        Answer::Code(c) => c,
        Answer::Refused(r) => panic!("{r:?}"),
    };
    assert_eq!(
        refusal_of(&mut conn, &msg, &id).await,
        ActRefusal::Malformed,
        "the same action id again"
    );
    // The replay did not cancel the open code.
    let r = http_pair(rig.ws_port, &code.code, "Watch").await;
    assert_eq!(r.status, 200, "{}", r.text());
}

#[tokio::test]
async fn a_proof_older_than_sixty_seconds_is_expired_and_one_from_the_future_is_clock_skew() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;

    let (old_id, nonce) = (fresh_action_id(), fresh_nonce());
    let old = phone.msg(&nonce, phone.proof(&nonce, &old_id, now_ms() - 90_000));
    assert_eq!(
        refusal_of(&mut conn, &old, &old_id).await,
        ActRefusal::Expired
    );

    let (future_id, nonce) = (fresh_action_id(), fresh_nonce());
    let future = phone.msg(&nonce, phone.proof(&nonce, &future_id, now_ms() + 60_000));
    assert_eq!(
        refusal_of(&mut conn, &future, &future_id).await,
        ActRefusal::ClockSkew
    );

    // Control: a proof a few seconds old is fine (the window is a minute).
    let (ok_id, nonce) = (fresh_action_id(), fresh_nonce());
    let recent = phone.msg(&nonce, phone.proof(&nonce, &ok_id, now_ms() - 20_000));
    assert!(matches!(
        ask(&mut conn, &recent, &ok_id).await,
        Answer::Code(_)
    ));
    assert!(registry_has_no_watch(&rig));
}

#[tokio::test]
async fn a_bad_signature_is_a_bad_proof_whoever_signed_it_and_whatever_it_covers() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;

    // Signed by a key the daemon was never told.
    let (id, nonce) = (fresh_action_id(), fresh_nonce());
    let stranger = DeviceKey::new();
    let msg = phone.msg(
        &nonce,
        phone.proof_signed_by(&stranger, &nonce, &id, now_ms()),
    );
    assert_eq!(refusal_of(&mut conn, &msg, &id).await, ActRefusal::BadProof);

    // A good signature over a different nonce than the one sent.
    let (id, nonce) = (fresh_action_id(), fresh_nonce());
    let other_nonce = fresh_nonce();
    let msg = phone.msg(&other_nonce, phone.proof(&nonce, &id, now_ms()));
    assert_eq!(refusal_of(&mut conn, &msg, &id).await, ActRefusal::BadProof);

    // A good signature made for a different kind of action (a send, not a pairing).
    let (id, nonce) = (fresh_action_id(), fresh_nonce());
    let created = now_ms();
    let wrong_kind = nostromo::ipc::act::ActProof {
        action_id: id.clone(),
        created_at_ms: created,
        sig: phone.key.sign(&canonical(
            "send",
            &phone.minted.device_id,
            "",
            "",
            &id,
            created,
            nonce.as_bytes(),
        )),
    };
    let msg = phone.msg(&nonce, wrong_kind);
    assert_eq!(refusal_of(&mut conn, &msg, &id).await, ActRefusal::BadProof);

    // A signature made for another device id.
    let (id, nonce) = (fresh_action_id(), fresh_nonce());
    let created = now_ms();
    let other_device = nostromo::ipc::act::ActProof {
        action_id: id.clone(),
        created_at_ms: created,
        sig: phone.key.sign(&canonical(
            "pair_watch",
            "dev_someone_else",
            "",
            "",
            &id,
            created,
            nonce.as_bytes(),
        )),
    };
    let msg = phone.msg(&nonce, other_device);
    assert_eq!(refusal_of(&mut conn, &msg, &id).await, ActRefusal::BadProof);
    assert!(registry_has_no_watch(&rig));
}

#[tokio::test]
async fn a_nonce_that_is_not_sixteen_to_sixty_four_base64url_bytes_is_malformed() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    let bad = [
        URL_SAFE_NO_PAD.encode([7u8; 8]),
        URL_SAFE_NO_PAD.encode([7u8; 15]),
        URL_SAFE_NO_PAD.encode([7u8; 65]),
        "not base64 at all!!".to_string(),
        String::new(),
    ];
    for nonce in bad {
        let id = fresh_action_id();
        // Correctly signed over this very nonce: only its shape is wrong.
        let msg = phone.msg(&nonce, phone.proof(&nonce, &id, now_ms()));
        assert_eq!(
            refusal_of(&mut conn, &msg, &id).await,
            ActRefusal::Malformed,
            "nonce {nonce:?}"
        );
    }
    // Control: the two ends of the allowed range are taken.
    for len in [16usize, 64] {
        let id = fresh_action_id();
        let nonce = URL_SAFE_NO_PAD.encode(vec![9u8; len]);
        let msg = phone.msg(&nonce, phone.proof(&nonce, &id, now_ms()));
        assert!(
            matches!(ask(&mut conn, &msg, &id).await, Answer::Code(_)),
            "a {len}-byte nonce"
        );
    }
}

#[tokio::test]
async fn an_action_id_that_is_not_a_uuid_is_malformed() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let nonce = fresh_nonce();
    let id = "not-a-uuid";
    let msg = phone.msg(&nonce, phone.proof(&nonce, id, now_ms()));
    conn.send(&msg).await;
    let result = conn
        .next_matching("a refusal", |m| {
            matches!(m, ServerMsg::DeviceActResult { .. })
        })
        .await;
    assert!(matches!(
        result,
        ServerMsg::DeviceActResult {
            reason: Some(ActRefusal::Malformed),
            ..
        }
    ));
}

#[tokio::test]
async fn the_seventh_request_in_a_minute_is_rate_limited_and_the_sixth_is_not() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    for n in 1..=6 {
        let (msg, id) = phone.request();
        assert!(
            matches!(ask(&mut conn, &msg, &id).await, Answer::Code(_)),
            "request {n}"
        );
    }
    let (msg, id) = phone.request();
    assert_eq!(
        refusal_of(&mut conn, &msg, &id).await,
        ActRefusal::RateLimited
    );
    // Another phone has its own allowance.
    let other = act_phone(&rig, "iPad");
    let mut other_conn = rig.device(&other.minted.token, &[], vec![]).await;
    get_code(&mut other_conn, &other).await;
}

#[tokio::test]
async fn a_revoked_phone_is_refused_and_gets_no_code() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    rig.registry
        .revoke(&phone.minted.device_id, RevokedBy::Operator)
        .unwrap();
    let (msg, _id) = phone.request();
    // The connection is closed on a revoke, or answers `revoked`: never a code.
    let _ = conn
        .try_send_text(serde_json::to_string(&msg).unwrap())
        .await;
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.expect_close()).await;
    assert!(conn
        .take_all()
        .iter()
        .all(|m| !matches!(m, ServerMsg::DeviceWatchPairing { .. })));
    assert!(registry_has_no_watch(&rig));
}

// ── the code ──────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_watch_code_is_refused_over_a_websocket_pair_whatever_kind_it_names_and_still_redeems_over_http(
) {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;

    for kind in [DeviceKind::Iphone, DeviceKind::Ipad, DeviceKind::Watch] {
        let (reply, _) = rig.redeem(&code.code, "Not a watch", kind, false).await;
        match reply {
            ServerMsg::PairRefused { reason } => {
                assert_eq!(reason, PairRefusedReason::Invalid, "{kind:?}")
            }
            other => panic!("a {kind:?} pair redeemed a watch code: {other:?}"),
        }
    }
    assert!(
        registry_has_no_watch(&rig) && rig.registry.summaries(|_| false).0.len() == 1,
        "the refused pairs made no device"
    );

    // Still open (four wrong attempts would not yet have locked it): the watch redeems it.
    let reply = http_pair(rig.ws_port, &code.code, "Rivera Watch").await;
    assert_eq!(reply.status, 200, "{}", reply.text());
}

#[tokio::test]
async fn a_websocket_pair_naming_a_kind_this_daemon_does_not_know_is_refused() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;

    let mut sock = rig.pairing_socket().await;
    let mut pair = serde_json::to_value(ClientMsg::Pair {
        code: code.code.clone(),
        name: "Toaster".into(),
        kind: DeviceKind::Iphone,
        replace: false,
    })
    .unwrap();
    pair["kind"] = json!("toaster");
    sock.send_text(pair.to_string()).await;
    let reply = sock
        .next_matching("the reply to Pair", |m| {
            matches!(m, ServerMsg::Paired { .. } | ServerMsg::PairRefused { .. })
        })
        .await;
    assert!(
        matches!(reply, ServerMsg::PairRefused { .. }),
        "a Pair naming an unknown kind was honoured: {reply:?}"
    );
    assert_eq!(
        rig.registry.summaries(|_| false).0.len(),
        1,
        "only the phone"
    );
}

#[tokio::test]
async fn a_mac_code_for_a_phone_is_refused_over_a_websocket_pair_as_a_watch() {
    let rig = Rig::new().await;
    let mut admin = rig.unix(vec![], false).await;
    let pairing = admin.pair_start(None).await;
    let (reply, _) = rig
        .redeem(&pairing.code, "A watch", DeviceKind::Watch, false)
        .await;
    assert!(matches!(
        reply,
        ServerMsg::PairRefused {
            reason: PairRefusedReason::Invalid
        }
    ));
    assert!(registry_has_no_watch(&rig));
}

#[tokio::test]
async fn the_code_redeems_over_http_as_a_watch_and_the_phone_is_told_so() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;

    let resp = http_pair(rig.ws_port, &code.code, "Rivera Watch").await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    let device_id = body["device_id"].as_str().expect("device_id").to_string();
    let token = body["token"].as_str().expect("token").to_string();
    assert!(token.len() >= 32, "an unguessable token");
    assert_eq!(body["primary"]["port"], json!(rig.ws_port));
    assert!(body["primary"]["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a == "127.0.0.1"));
    assert!(body["primary"]["name"]
        .as_str()
        .is_some_and(|n| !n.is_empty()));

    // Its own device, kind watch, on the View tier, in the list.
    assert_eq!(rig.registry.kind_of(&device_id), Some(DeviceKind::Watch));
    let (devices, _) = rig.registry.summaries(|_| false);
    let listed = devices.iter().find(|d| d.id == device_id).expect("listed");
    assert_eq!(listed.kind, DeviceKind::Watch);
    assert_eq!(listed.name, "Apple Watch", "the daemon names every watch");
    assert_eq!(listed.tier, Some(nostromo::ipc::act::ActTier::Watch));

    // Single use: the same code again is not a code.
    let again = http_pair(rig.ws_port, &code.code, "Second Watch").await;
    assert_eq!(again.status, 400);
    assert_eq!(again.error(), "invalid");

    // The registry holds a hash of the token, never the token.
    let file = std::fs::read_to_string(&rig.registry_path).unwrap();
    assert!(!file.contains(&token));
    assert!(!contains_digit_run(&file, &code.code));
}

/// The phone that asked for the code is its issuer: it hears how the code ended.
/// (`device_pair_outcome` is the frame; the Mac's pairing uses the same one.)
#[tokio::test]
async fn the_phone_that_asked_is_told_paired_with_the_watch_kind_when_the_watch_redeems() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;
    let resp = http_pair(rig.ws_port, &code.code, "Rivera Watch").await;
    assert_eq!(resp.status, 200, "{}", resp.text());

    let (outcome, kind, name) = next_outcome(&mut conn, "the pairing outcome").await;
    assert_eq!(outcome, PairOutcomeKind::Paired);
    assert_eq!(kind, Some(DeviceKind::Watch));
    assert_eq!(
        name.as_deref(),
        Some("Apple Watch"),
        "the phone is told the daemon's name for the watch"
    );
    let wire: Vec<Value> = conn
        .raw
        .iter()
        .filter_map(|r| serde_json::from_str::<Value>(r).ok())
        .filter(|v| v["type"] == "device_pair_outcome")
        .collect();
    assert_eq!(wire.len(), 1);
    assert_eq!(wire[0]["kind"], "watch");
}

#[tokio::test]
async fn a_second_request_cancels_the_first_code() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let first = get_code(&mut conn, &phone).await;
    let second = get_code(&mut conn, &phone).await;
    assert_ne!(first.code, second.code);

    let old = http_pair(rig.ws_port, &first.code, "Watch").await;
    assert_eq!(old.status, 400, "{}", old.text());
    assert_eq!(old.error(), "invalid");
    let new = http_pair(rig.ws_port, &second.code, "Watch").await;
    assert_eq!(new.status, 200, "{}", new.text());
    // One watch was made, not two.
    let (devices, _) = rig.registry.summaries(|_| false);
    assert_eq!(
        devices
            .iter()
            .filter(|d| d.kind == DeviceKind::Watch)
            .count(),
        1
    );
}

#[tokio::test]
async fn the_issuer_of_a_replaced_code_is_told_it_was_cancelled() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    get_code(&mut conn, &phone).await;
    get_code(&mut conn, &phone).await;
    let (outcome, _, _) = next_outcome(&mut conn, "the first code's outcome").await;
    assert_eq!(outcome, PairOutcomeKind::Cancelled);
}

#[tokio::test]
async fn each_phone_has_its_own_open_code_and_both_redeem() {
    let rig = Rig::new().await;
    let a = act_phone(&rig, "Phone A");
    let b = act_phone(&rig, "Phone B");
    let mut conn_a = rig.device(&a.minted.token, &[], vec![]).await;
    let mut conn_b = rig.device(&b.minted.token, &[], vec![]).await;
    let code_a = get_code(&mut conn_a, &a).await;
    let code_b = get_code(&mut conn_b, &b).await;
    assert_ne!(code_a.code, code_b.code);

    // B's code is redeemed first; A's code is still open and still works.
    let rb = http_pair(rig.ws_port, &code_b.code, "Watch").await;
    assert_eq!(rb.status, 200, "{}", rb.text());
    let ra = http_pair(rig.ws_port, &code_a.code, "Watch").await;
    assert_eq!(ra.status, 200, "{}", ra.text());
    assert_ne!(rb.json()["device_id"], ra.json()["device_id"]);
    assert_eq!(ra.json()["primary"]["port"], json!(rig.ws_port));
}

#[tokio::test]
async fn each_issuer_hears_only_its_own_outcome_when_two_phones_each_pair_a_watch() {
    let rig = Rig::new().await;
    let a = act_phone(&rig, "Phone A");
    let b = act_phone(&rig, "Phone B");
    let mut conn_a = rig.device(&a.minted.token, &[], vec![]).await;
    let mut conn_b = rig.device(&b.minted.token, &[], vec![]).await;
    let code_a = get_code(&mut conn_a, &a).await;
    let code_b = get_code(&mut conn_b, &b).await;
    assert_eq!(
        http_pair(rig.ws_port, &code_b.code, "Watch").await.status,
        200
    );
    assert_eq!(
        http_pair(rig.ws_port, &code_a.code, "Watch").await.status,
        200
    );
    let (outcome_a, kind_a, _) = next_outcome(&mut conn_a, "A's outcome").await;
    let (outcome_b, kind_b, _) = next_outcome(&mut conn_b, "B's outcome").await;
    assert_eq!(
        (outcome_a, kind_a),
        (PairOutcomeKind::Paired, Some(DeviceKind::Watch))
    );
    assert_eq!(
        (outcome_b, kind_b),
        (PairOutcomeKind::Paired, Some(DeviceKind::Watch))
    );
    conn_a.sync().await;
    conn_b.sync().await;
    for (who, conn) in [("A", &mut conn_a), ("B", &mut conn_b)] {
        let more = conn
            .take_all()
            .into_iter()
            .filter(|m| outcome_of(m).is_some())
            .count();
        assert_eq!(more, 0, "{who} heard a second outcome");
    }
}

#[tokio::test]
async fn a_code_a_mac_started_redeems_over_http_as_a_watch_and_the_mac_is_told() {
    let rig = Rig::new().await;
    let mut admin = rig.unix(vec![], false).await;
    let pairing = admin.pair_start(Some("Kitchen")).await;

    let resp = http_pair(rig.ws_port, &pairing.code, "Mac-typed Watch").await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let id = resp.json()["device_id"].as_str().unwrap().to_string();
    assert_eq!(rig.registry.kind_of(&id), Some(DeviceKind::Watch));

    match admin.outcome_of(&pairing, Duration::from_secs(2)).await {
        ServerMsg::DevicePairOutcome {
            outcome,
            kind,
            name,
            ..
        } => {
            assert_eq!(outcome, PairOutcomeKind::Paired);
            assert_eq!(kind, Some(DeviceKind::Watch));
            assert_eq!(name.as_deref(), Some("Apple Watch"));
        }
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn a_kind_in_the_body_is_ignored_the_device_is_always_a_watch() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    for claimed in ["iphone", "ipad", "satellite", "unknown", "watch"] {
        let code = get_code(&mut conn, &phone).await;
        let body = json!({"code": code.code, "name": format!("claims {claimed}"), "kind": claimed})
            .to_string();
        let resp = exchange(rig.ws_port, &post("/v1/watch/pair", None, &body)).await;
        assert_eq!(resp.status, 200, "{claimed}: {}", resp.text());
        let id = resp.json()["device_id"].as_str().unwrap().to_string();
        assert_eq!(
            rig.registry.kind_of(&id),
            Some(DeviceKind::Watch),
            "a body that says {claimed}"
        );
        // And it holds no satellite privileges: no admin, no egress.
        let (devices, hosts) = rig.registry.summaries(|_| false);
        assert!(hosts.is_empty(), "{claimed} made a host");
        let listed = devices.iter().find(|d| d.id == id).unwrap();
        assert_eq!((listed.admin, listed.egress), (None, None));
    }
}

#[tokio::test]
async fn a_satellite_enrolment_code_is_refused_over_http_and_is_still_good_for_a_satellite() {
    let rig = Rig::new().await;
    let mut admin = rig.unix(vec![], false).await;
    let enrol = admin
        .pair_start_as(None, Some("Tokyo"), Some(SatelliteAdmin::RevokeOnly))
        .await;

    let resp = http_pair(rig.ws_port, &enrol.code, "A Watch").await;
    assert_eq!(resp.status, 400, "{}", resp.text());
    assert_eq!(resp.error(), "invalid");
    assert!(registry_has_no_watch(&rig));
    let (devices, hosts) = rig.registry.summaries(|_| false);
    assert!(
        (devices.is_empty()) && hosts.is_empty(),
        "nothing was enrolled"
    );

    // The refusal did not spend it: the Mac can still enrol with it.
    let (reply, _) = rig
        .redeem(&enrol.code, "Tokyo", DeviceKind::Satellite, false)
        .await;
    assert!(matches!(reply, ServerMsg::Paired { .. }), "{reply:?}");
}

#[tokio::test]
async fn five_wrong_codes_over_http_lock_the_pairing_out_and_the_issuer_is_told() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;
    let wrong = wrong_code(&code.code);

    for n in 1..=5 {
        let resp = http_pair(rig.ws_port, &wrong, "Watch").await;
        assert_eq!(resp.status, 400, "attempt {n}: {}", resp.text());
        assert_eq!(resp.error(), "invalid");
    }
    let right = http_pair(rig.ws_port, &code.code, "Watch").await;
    assert_eq!(
        right.status,
        400,
        "the right code after the lock-out: {}",
        right.text()
    );
    assert!(registry_has_no_watch(&rig));
}

#[tokio::test]
async fn the_issuer_is_told_when_wrong_codes_lock_its_code_out() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;
    for _ in 0..5 {
        http_pair(rig.ws_port, &wrong_code(&code.code), "Watch").await;
    }
    let (outcome, _, _) = next_outcome(&mut conn, "the lock-out").await;
    assert_eq!(outcome, PairOutcomeKind::LockedOut);
}

#[tokio::test]
async fn four_wrong_codes_leave_the_right_one_working() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;
    let wrong = wrong_code(&code.code);
    for _ in 0..4 {
        assert_eq!(http_pair(rig.ws_port, &wrong, "Watch").await.status, 400);
    }
    let right = http_pair(rig.ws_port, &code.code, "Watch").await;
    assert_eq!(right.status, 200, "{}", right.text());
}

// A code whose lifetime is nil is over the moment it is made: nothing here waits
// for a clock to pass, and nothing depends on the time of day.

#[tokio::test]
async fn a_code_that_has_lived_its_lifetime_is_expired_the_issuer_is_told_and_the_watch_hears_expired(
) {
    let rig = Rig::with_ttl(Duration::ZERO).await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;

    let resp = http_pair(rig.ws_port, &code.code, "Watch").await;
    assert_eq!(resp.status, 410, "{}", resp.text());
    assert_eq!(resp.error(), "expired");
    assert!(registry_has_no_watch(&rig));
    // Control: the same code, within its life, is good (the lifetime decides).
    let live = Rig::new().await;
    let phone = act_phone(&live, "iPhone");
    let mut conn = live.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;
    assert_eq!(
        http_pair(live.ws_port, &code.code, "Watch").await.status,
        200
    );
}

#[tokio::test]
async fn the_issuer_is_told_when_its_code_expires() {
    let rig = Rig::with_ttl(Duration::ZERO).await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    get_code(&mut conn, &phone).await;
    let (outcome, _, _) = next_outcome(&mut conn, "the expiry").await;
    assert_eq!(outcome, PairOutcomeKind::Expired);
}

#[tokio::test]
async fn a_watch_is_named_apple_watch_by_the_daemon_whatever_the_client_sends() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let sent = [
        "Hammer's Evil Watch",
        "Rivera\u{202e}Watch\u{1b}",
        "\u{200b}\u{1b}",
        "",
        "   ",
        "Apple Watch 2",
    ];
    let mut names = Vec::new();
    for claimed in sent {
        let code = get_code(&mut conn, &phone).await;
        let resp = http_pair(rig.ws_port, &code.code, claimed).await;
        assert_eq!(resp.status, 200, "{claimed:?}: {}", resp.text());
        let id = resp.json()["device_id"].as_str().unwrap().to_string();
        let (devices, _) = rig.registry.summaries(|_| false);
        names.push(devices.iter().find(|d| d.id == id).unwrap().name.clone());
        // The phone is told the same name.
        let (_, _, told) = next_outcome(&mut conn, "the outcome").await;
        assert_eq!(told.as_deref(), names.last().map(String::as_str));
    }
    // The first is "Apple Watch"; each next is made unique, in order.
    let want: Vec<String> = std::iter::once("Apple Watch".to_string())
        .chain((2..=sent.len()).map(|n| format!("Apple Watch {n}")))
        .collect();
    assert_eq!(names, want);
    assert!(
        names
            .iter()
            .all(|n| !n.contains("Evil") && !n.contains("Rivera")),
        "a client's words reached a name: {names:?}"
    );
}

#[tokio::test]
async fn a_phones_name_is_still_the_name_it_was_paired_with() {
    // Control for the watch naming rule: it is for watches only.
    let rig = Rig::new().await;
    let mut admin = rig.unix(vec![], false).await;
    let phone = rig.pair_phone(&mut admin, "Rivera iPhone").await;
    assert_eq!(phone.name, "Rivera iPhone");
}

// ── the token and the code are not logged, and a watch has no live session ───

#[tokio::test]
async fn neither_the_code_nor_the_watch_token_is_ever_logged() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;
    let resp = http_pair(rig.ws_port, &code.code, "Watch").await;
    assert_eq!(resp.status, 200);
    let token = resp.json()["token"].as_str().unwrap().to_string();
    // Use it, so the snapshot path's logging is in the capture too.
    assert_eq!(http_snapshot(rig.ws_port, &token).await.status, 200);

    let logs = captured_logs();
    assert!(
        logs.contains("a watch pairing code was issued"),
        "control: the daemon logged the request, and this test can read its log"
    );
    assert!(!logs.contains(&token), "the watch token is in the log");
    assert!(
        !logs.contains(&token_hash(&token)),
        "the token's hash is in the log"
    );
    assert!(
        !contains_digit_run(&logs, &code.code),
        "the pairing code is in the log"
    );
    for raw in &conn.raw {
        assert!(!raw.contains(&token), "the token reached the phone: {raw}");
    }
}

#[tokio::test]
async fn a_paired_watch_s_token_is_unauthorized_on_the_websocket_listener() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;
    let resp = http_pair(rig.ws_port, &code.code, "Watch").await;
    let token = resp.json()["token"].as_str().unwrap().to_string();

    let mut ws = rig.device_raw(&token).await;
    assert_eq!(ws.expect_close().await, Some(CLOSE_UNAUTHORIZED));
    let frames = ws.take_all();
    assert!(
        matches!(frames.as_slice(), [ServerMsg::Unauthorized { reason }] if reason == "not_paired"),
        "{frames:?}"
    );
}

// ── a watch may hold Act, but only a phone mints a watch ─────────────────────

#[tokio::test]
async fn a_watch_raise_is_accepted_and_offers_the_grant_to_the_watch() {
    use nostromo::ipc::act::{ActTier, ActTierChange};
    let rig = Rig::new().await;
    let watch = mint_watch(&rig, "Rivera Watch");
    assert_eq!(watch.name, "Apple Watch");
    let (tx, mut offers) = tokio::sync::mpsc::unbounded_channel();
    let _guard = rig.hub.attach_sender(&watch.device_id, tx);
    let mut admin = rig.unix(vec![], false).await;
    for device in [watch.name.clone(), watch.device_id.clone()] {
        let rid = request_id();
        admin
            .send(&ClientMsg::DeviceSetTier {
                request_id: rid.clone(),
                device: device.clone(),
                tier: ActTierChange::Act,
            })
            .await;
        // The grant is offered to the watch; no refusal is sent to the admin.
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if let Some(ServerMsg::DeviceActOffer { .. }) = offers.recv().await {
                    break;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no offer after a raise of {device}"));
        admin.sync().await;
        assert!(
            admin.take_all().iter().all(|m| !matches!(
                m,
                ServerMsg::DeviceAdminError { request_id, .. } if *request_id == rid
            )),
            "a raise of {device} was refused"
        );
    }
    let (devices, _) = admin.device_list().await;
    let listed = named(&devices, "Apple Watch");
    assert_eq!(listed.kind, DeviceKind::Watch);
    assert_eq!(
        listed.tier,
        Some(ActTier::Pending),
        "raised, not yet confirmed"
    );
    assert!(rig.registry.act_roster().is_empty(), "nothing granted yet");
}

#[tokio::test]
async fn a_watch_holding_act_cannot_mint_a_watch_pairing() {
    use nostromo::ipc::device_hub::Dispatched;
    use nostromo::ipc::peer::PeerTrust;
    let rig = Rig::new().await;
    let minted = mint_watch(&rig, "Rivera Watch");
    let key = DeviceKey::new();
    grant_act_in_registry(&rig, &minted.device_id, &key);
    assert_eq!(rig.registry.act_roster().len(), 1, "the watch holds Act");
    let watch = ActPhone { minted, key };

    let (msg, id) = watch.request();
    let (reply, mut answers) = tokio::sync::mpsc::unbounded_channel();
    let done = rig.hub.act_dispatch(
        &msg,
        PeerTrust::Paired,
        Some(&watch.minted.device_id),
        "watch-conn",
        &reply,
    );
    assert_eq!(done, Dispatched::Handled);
    let mut frames = Vec::new();
    while let Ok(m) = answers.try_recv() {
        frames.push(m);
    }
    assert!(
        frames
            .iter()
            .all(|m| !matches!(m, ServerMsg::DeviceWatchPairing { .. })),
        "a code was issued to a watch: {frames:?}"
    );
    assert!(
        frames.iter().any(|m| matches!(
            m,
            ServerMsg::DeviceActResult { action_id, state: ActState::Refused, reason: Some(ActRefusal::NotAct), .. }
                if *action_id == id
        )),
        "expected a not_act refusal: {frames:?}"
    );
    assert!(registry_has_no_watch_beyond(&rig, 1));
}

fn registry_has_no_watch_beyond(rig: &Rig, n: usize) -> bool {
    let (devices, _) = rig.registry.summaries(|_| false);
    devices
        .iter()
        .filter(|d| d.kind == DeviceKind::Watch)
        .count()
        <= n
}

// ── a request refused for rate stays refused ──────────────────────────────────

#[tokio::test]
async fn a_request_refused_for_rate_cannot_be_replayed_once_the_window_clears() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    for n in 1..=6 {
        let (msg, id) = phone.request();
        assert!(
            matches!(ask(&mut conn, &msg, &id).await, Answer::Code(_)),
            "request {n}"
        );
    }
    // The seventh in the minute is refused for rate. Its proof is dated a few
    // seconds ahead (within the allowed skew), so it is still fresh after the
    // minute that clears the allowance: only its being spent can refuse it then.
    let (id, nonce) = (fresh_action_id(), fresh_nonce());
    let msg = phone.msg(&nonce, phone.proof(&nonce, &id, now_ms() + 8_000));
    assert_eq!(
        refusal_of(&mut conn, &msg, &id).await,
        ActRefusal::RateLimited
    );

    // The minute passes on the Act clock (nothing sleeps).
    rig.server.advance_act_clock(Duration::from_secs(61));

    // Control: the allowance is back, so a new request is given a code.
    let (fresh_id, fresh_nonce) = (fresh_action_id(), fresh_nonce());
    let fresh = phone.msg(
        &fresh_nonce,
        phone.proof(&fresh_nonce, &fresh_id, now_ms() + 61_000),
    );
    assert!(
        matches!(ask(&mut conn, &fresh, &fresh_id).await, Answer::Code(_)),
        "control: the allowance should have cleared"
    );
    // The refused one, sent again, is still refused (a used proof), and makes no code.
    assert_eq!(
        refusal_of(&mut conn, &msg, &id).await,
        ActRefusal::Malformed,
        "a request refused for rate was replayed after the window and was not refused"
    );
    conn.sync().await;
    assert!(
        conn.take_all()
            .iter()
            .all(|m| !matches!(m, ServerMsg::DeviceWatchPairing { .. })),
        "a code was issued for a replayed proof"
    );
}

// ── Device activity ───────────────────────────────────────────────────────────

fn activity_of(rig: &Rig) -> Vec<ActivityEntry> {
    let path = rig
        .registry_path
        .parent()
        .unwrap()
        .join("device-activity.jsonl");
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("a bad log line ({e}): {l}")))
        .collect()
}

fn raw_activity(rig: &Rig) -> Vec<Value> {
    let path = rig
        .registry_path
        .parent()
        .unwrap()
        .join("device-activity.jsonl");
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn lines_of(rig: &Rig, kind: ActivityKind) -> Vec<ActivityEntry> {
    activity_of(rig)
        .into_iter()
        .filter(|e| e.kind == kind)
        .collect()
}

#[tokio::test]
async fn a_phone_adding_a_watch_writes_one_added_watch_line_when_the_watch_redeems_the_code() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "Rivera iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let before = chrono::Utc::now();
    let code = get_code(&mut conn, &phone).await;
    assert!(
        lines_of(&rig, ActivityKind::AddedWatch).is_empty(),
        "a watch was logged as added when only a code had been asked for"
    );
    assert_eq!(
        http_pair(rig.ws_port, &code.code, "Watch").await.status,
        200
    );
    let after = chrono::Utc::now();
    let added = lines_of(&rig, ActivityKind::AddedWatch);
    assert_eq!(added.len(), 1, "{:#?}", activity_of(&rig));
    let line = &added[0];
    assert_eq!(line.device_id, phone.minted.device_id, "which phone");
    assert_eq!(line.device_name, "Rivera iPhone");
    assert!(
        line.ts >= before - chrono::Duration::seconds(1)
            && line.ts <= after + chrono::Duration::seconds(1),
        "{} not within {before}..{after}",
        line.ts
    );
    assert_eq!((line.result, line.reason), (None, None), "no refusal on it");
    // Closed facts only: which phone, what, when. No text, no code, no token.
    let raw = raw_activity(&rig).into_iter().next().unwrap();
    assert_eq!(raw["kind"], "added_watch");
    for key in raw.as_object().unwrap().keys() {
        assert!(
            [
                "ts",
                "device_id",
                "device_name",
                "host",
                "tag",
                "kind",
                "action_id"
            ]
            .contains(&key.as_str()),
            "an unexpected field {key} in {raw}"
        );
    }
    let text = raw.to_string();
    assert!(!text.contains(&code.code), "the code is in the log");
}

#[tokio::test]
async fn a_watch_that_fails_to_redeem_writes_no_added_watch_line() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, &phone).await;
    let resp = http_pair(rig.ws_port, &wrong_code(&code.code), "Watch").await;
    assert_eq!(resp.status, 400);
    assert!(lines_of(&rig, ActivityKind::AddedWatch).is_empty());
}

#[tokio::test]
async fn a_watch_redeemed_with_a_code_a_mac_started_names_no_phone_in_the_log() {
    let rig = Rig::new().await;
    let mut admin = rig.unix(vec![], false).await;
    let pairing = admin.pair_start(Some("Kitchen")).await;
    assert_eq!(
        http_pair(rig.ws_port, &pairing.code, "Watch").await.status,
        200
    );
    assert!(
        lines_of(&rig, ActivityKind::AddedWatch).is_empty(),
        "no phone added this watch: {:#?}",
        activity_of(&rig)
    );
}

#[tokio::test]
async fn a_refused_request_writes_a_refused_action_line_with_the_closed_reason() {
    let rig = Rig::new().await;
    // A phone on the View tier: not_act.
    let view = ActPhone {
        minted: rig.mint_device("View iPhone"),
        key: DeviceKey::new(),
    };
    let mut view_conn = rig.device(&view.minted.token, &[], vec![]).await;
    let (msg, id) = view.request();
    assert_eq!(
        refusal_of(&mut view_conn, &msg, &id).await,
        ActRefusal::NotAct
    );

    // A phone on Act: a signature by another key (bad_proof), a replay
    // (malformed), a stale proof (expired), a proof from the future (clock_skew).
    let phone = act_phone(&rig, "Act iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let (id, nonce) = (fresh_action_id(), fresh_nonce());
    let forged = phone.msg(
        &nonce,
        phone.proof_signed_by(&DeviceKey::new(), &nonce, &id, now_ms()),
    );
    assert_eq!(
        refusal_of(&mut conn, &forged, &id).await,
        ActRefusal::BadProof
    );
    let (id, nonce) = (fresh_action_id(), fresh_nonce());
    let good = phone.msg(&nonce, phone.proof(&nonce, &id, now_ms()));
    assert!(matches!(ask(&mut conn, &good, &id).await, Answer::Code(_)));
    assert_eq!(
        refusal_of(&mut conn, &good, &id).await,
        ActRefusal::Malformed
    );
    let (id, nonce) = (fresh_action_id(), fresh_nonce());
    let stale = phone.msg(&nonce, phone.proof(&nonce, &id, now_ms() - 90_000));
    assert_eq!(
        refusal_of(&mut conn, &stale, &id).await,
        ActRefusal::Expired
    );
    let (id, nonce) = (fresh_action_id(), fresh_nonce());
    let future = phone.msg(&nonce, phone.proof(&nonce, &id, now_ms() + 60_000));
    assert_eq!(
        refusal_of(&mut conn, &future, &id).await,
        ActRefusal::ClockSkew
    );

    let refused = lines_of(&rig, ActivityKind::RefusedAction);
    let seen: Vec<(String, Option<ActRefusal>)> = refused
        .iter()
        .map(|e| (e.device_id.clone(), e.reason))
        .collect();
    let want = [
        (view.minted.device_id.clone(), ActRefusal::NotAct),
        (phone.minted.device_id.clone(), ActRefusal::BadProof),
        (phone.minted.device_id.clone(), ActRefusal::Malformed),
        (phone.minted.device_id.clone(), ActRefusal::Expired),
        (phone.minted.device_id.clone(), ActRefusal::ClockSkew),
    ];
    assert_eq!(
        seen,
        want.iter()
            .map(|(d, r)| (d.clone(), Some(*r)))
            .collect::<Vec<_>>(),
        "{refused:#?}"
    );
    assert!(refused.iter().all(|e| e.result == Some(ActState::Refused)));
    // Nothing of the request but its closed facts: no nonce, no signature.
    let text = std::fs::read_to_string(
        rig.registry_path
            .parent()
            .unwrap()
            .join("device-activity.jsonl"),
    )
    .unwrap();
    assert!(!text.contains(&nonce) && !text.contains("sig"), "{text}");
    // A refusal is not an addition.
    assert!(lines_of(&rig, ActivityKind::AddedWatch).is_empty());
}

#[tokio::test]
async fn at_most_six_refusals_a_minute_are_logged_per_phone_and_the_phone_is_told_every_one() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "Noisy iPhone");
    let other = act_phone(&rig, "Quiet iPhone");
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let mut other_conn = rig.device(&other.minted.token, &[], vec![]).await;
    let bad = |who: &ActPhone| {
        let (id, nonce) = (fresh_action_id(), fresh_nonce());
        let msg = who.msg(
            &nonce,
            who.proof_signed_by(&DeviceKey::new(), &nonce, &id, now_ms()),
        );
        (msg, id)
    };
    let logged = |who: &ActPhone| {
        lines_of(&rig, ActivityKind::RefusedAction)
            .into_iter()
            .filter(|e| e.device_id == who.minted.device_id)
            .count()
    };
    for n in 1..=10 {
        let (msg, id) = bad(&phone);
        assert_eq!(
            refusal_of(&mut conn, &msg, &id).await,
            ActRefusal::BadProof,
            "request {n}: the phone is told every refusal"
        );
    }
    assert_eq!(logged(&phone), 6, "a flood must not fill the log");
    // Another phone's refusals are logged on its own allowance.
    let (msg, id) = bad(&other);
    assert_eq!(
        refusal_of(&mut other_conn, &msg, &id).await,
        ActRefusal::BadProof
    );
    assert_eq!(logged(&other), 1);
    // The minute passes (the Act clock): refusals are logged again.
    rig.server.advance_act_clock(Duration::from_secs(61));
    let (msg, id) = bad(&phone);
    assert_eq!(refusal_of(&mut conn, &msg, &id).await, ActRefusal::BadProof);
    assert_eq!(logged(&phone), 7, "the allowance did not come back");
}

// ── whose watch it is: the companion ─────────────────────────────────────────
//
// A watch paired from a phone's code remembers that phone: the phone's push
// settings are the watch's "Waiting on you" settings. A watch paired from a
// Mac's code has none. The record is `devices.json`'s `companion`, written only
// for a watch.

/// The records of `devices.json` as the file holds them (not the registry's view).
fn device_records_on_disk(rig: &Rig) -> Vec<Value> {
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&rig.registry_path).unwrap())
        .expect("devices.json is JSON");
    file["devices"].as_array().expect("devices").clone()
}

fn record_on_disk(rig: &Rig, device_id: &str) -> Value {
    device_records_on_disk(rig)
        .into_iter()
        .find(|r| r["id"] == device_id)
        .unwrap_or_else(|| panic!("no record {device_id} in devices.json"))
}

/// Pair a watch with a code `phone` asked for; the watch's device id.
async fn pair_through(rig: &Rig, phone: &ActPhone) -> String {
    let mut conn = rig.device(&phone.minted.token, &[], vec![]).await;
    let code = get_code(&mut conn, phone).await;
    let resp = http_pair(rig.ws_port, &code.code, "Watch").await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    resp.json()["device_id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn a_watch_paired_with_a_phones_code_is_that_phones_companion_and_the_file_says_so() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let other = act_phone(&rig, "Other iPhone");
    let watch = pair_through(&rig, &phone).await;

    assert_eq!(
        rig.registry.companion_of(&watch).as_deref(),
        Some(phone.minted.device_id.as_str())
    );
    assert_eq!(
        rig.registry.companion_recorded(&watch).as_deref(),
        Some(phone.minted.device_id.as_str())
    );
    assert_eq!(
        record_on_disk(&rig, &watch)["companion"],
        json!(phone.minted.device_id)
    );

    // Another phone's watch is its own: the pairing did not touch the other phone's
    // records, and the second watch answers to the second phone only.
    let watch_two = pair_through(&rig, &other).await;
    assert_eq!(
        rig.registry.companion_of(&watch_two).as_deref(),
        Some(other.minted.device_id.as_str())
    );
    assert_eq!(
        rig.registry.companion_of(&watch).as_deref(),
        Some(phone.minted.device_id.as_str())
    );
}

#[tokio::test]
async fn an_ipad_that_asks_for_the_code_is_a_companion_too() {
    let rig = Rig::new().await;
    let r = rig
        .registry
        .redeem("iPad", DeviceKind::Ipad, None, None)
        .unwrap();
    let key = DeviceKey::new();
    grant_act_in_registry(&rig, &r.device_id, &key);
    let ipad = ActPhone {
        minted: Minted {
            device_id: r.device_id,
            token: r.token,
            name: r.name,
        },
        key,
    };
    let watch = pair_through(&rig, &ipad).await;
    assert_eq!(
        rig.registry.companion_of(&watch).as_deref(),
        Some(ipad.minted.device_id.as_str())
    );
}

#[tokio::test]
async fn a_watch_paired_with_a_macs_code_has_no_companion_and_the_file_has_no_field() {
    let rig = Rig::new().await;
    let mut admin = rig.unix(vec![], false).await;
    let pairing = admin.pair_start(Some("Kitchen")).await;
    let resp = http_pair(rig.ws_port, &pairing.code, "Watch").await;
    assert_eq!(resp.status, 200, "{}", resp.text());
    let watch = resp.json()["device_id"].as_str().unwrap().to_string();

    assert_eq!(rig.registry.companion_of(&watch), None);
    assert_eq!(rig.registry.companion_recorded(&watch), None);
    let record = record_on_disk(&rig, &watch);
    assert!(
        record.get("companion").is_none(),
        "a Mac-paired watch has no companion field: {record}"
    );
}

#[tokio::test]
async fn phone_and_ipad_records_never_carry_a_companion_not_even_an_empty_one() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let ipad = rig
        .registry
        .redeem("iPad", DeviceKind::Ipad, None, None)
        .unwrap();
    // A watch is paired too, so the file has a companion somewhere to find.
    let watch = pair_through(&rig, &phone).await;
    assert!(record_on_disk(&rig, &watch).get("companion").is_some());

    for id in [&phone.minted.device_id, &ipad.device_id] {
        assert_eq!(rig.registry.companion_recorded(id), None, "{id}");
        assert_eq!(rig.registry.companion_of(id), None, "{id}");
        let record = record_on_disk(&rig, id);
        assert!(
            record.get("companion").is_none(),
            "a phone or iPad record carries `companion`: {record}"
        );
    }
}

#[tokio::test]
async fn the_companion_survives_a_restart_of_the_daemon() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let watch = pair_through(&rig, &phone).await;

    let reloaded = nostromo::ipc::devices::DeviceRegistry::load(&rig.registry_path)
        .expect("the file loads again");
    assert_eq!(
        reloaded.companion_of(&watch).as_deref(),
        Some(phone.minted.device_id.as_str())
    );
}

#[tokio::test]
async fn once_the_phone_is_revoked_the_watch_has_no_companion_but_the_record_still_names_it() {
    let rig = Rig::new().await;
    let phone = act_phone(&rig, "iPhone");
    let watch = pair_through(&rig, &phone).await;
    assert!(rig.registry.companion_of(&watch).is_some(), "control");

    rig.registry
        .revoke(&phone.minted.device_id, RevokedBy::Operator)
        .unwrap();

    assert_eq!(
        rig.registry.companion_of(&watch),
        None,
        "a revoked phone's settings are not applied to the watch"
    );
    assert_eq!(
        rig.registry.companion_recorded(&watch).as_deref(),
        Some(phone.minted.device_id.as_str()),
        "revoking the phone does not rewrite the watch's record"
    );
    // And an id that is not a watch has no companion at all.
    assert_eq!(rig.registry.companion_of("not-a-device"), None);
    assert_eq!(rig.registry.companion_of(&phone.minted.device_id), None);
}
