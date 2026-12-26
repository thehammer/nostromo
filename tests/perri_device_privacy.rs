//! The privacy proof of **Perri from devices** (`docs/perri-from-devices.md`):
//! a drafted review's text reaches one eligible Act device's read and nothing
//! else; a decision's reasoning reaches only its own card; nothing of a
//! protected PR or of the run's transcript leaves the Mac.
//!
//! A personal satellite `sat` holds two open decisions and a running review:
//! one decision whose reasoning, draft body, an inline comment's body and that
//! comment's path each carry a unique canary, one on a protected repository
//! with canaries of its own, and the run's transcript with another (all
//! assembled at run time, so no literal is in this source). With all of these
//! attached at once:
//!
//! 1. an eligible Act device's `perri_review_read` reply: **the only network
//!    receiver of the draft canaries**, and never of the protected ones;
//! 2. every device's `perri_device_state`: the reasoning canary only on the
//!    unprotected decision's card; never a draft, comment, path, protected or
//!    transcript canary;
//! 3. a View-tier device (it reads too, and is refused);
//! 4. an Act device this host has not accepted (likewise);
//! 5. the eligible device with the switch off (its own scenario);
//! 6. a TCP peer of the primary;
//! 7. a plain local peer, on the primary and on the satellite;
//! 8. a subscriber on each daemon's broadcast channel;
//! 9. every frame the primary admitted from a satellite's uplink;
//! 10. a **work**-egress satellite holding the same decisions;
//! 11. the push engine's input;
//! 12. a TRACE-level capture of every log line;
//! 13. the Device activity logs (the device also starts and answers);
//! 14. the primary's retained frames, and what a reconnecting device is replayed.
//!
//! Each `#[test]` re-runs the scenario and asserts one channel, so a failure
//! names the leak.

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
#[path = "support/perri_run_fakes.rs"]
mod perri_fakes;

include!("support/act_world.rs");
include!("support/perri_privacy_world.rs");

use nostromo::ipc::peer::{classify_server_msg, may_receive, outbound, PeerTrust, SensitiveTags};

/// What one scenario left behind, channel by channel (raw JSON frames).
struct Observed {
    c: Canaries,
    switch_on: bool,
    open_id: String,
    protected_id: String,
    /// (1), (2) the eligible device's whole wire, and its two read answers.
    eligible: Vec<String>,
    eligible_read: Option<ServerMsg>,
    eligible_protected_read: Option<ServerMsg>,
    /// The cards the eligible device was last shown.
    cards: Vec<PerriDecisionCard>,
    /// (3) the View-tier device's wire and its read's answer.
    view: Vec<String>,
    view_read: Option<ServerMsg>,
    /// (4) the unaccepted Act device's wire and its read's answer.
    unaccepted: Vec<String>,
    unaccepted_read: Option<ServerMsg>,
    /// (6) a TCP peer of the primary.
    tcp: Vec<String>,
    /// (7) plain local peers.
    plain_primary: Vec<String>,
    plain_sat: Vec<String>,
    /// (8) each daemon's broadcast channel; (10) the work satellite's.
    sat_broadcast: Vec<String>,
    primary_broadcast: Vec<String>,
    work_broadcast: Vec<String>,
    /// (12) every log line of the process.
    logs: String,
    /// (13) Device activity: the satellite's, the work satellite's, the primary's.
    sat_activity: String,
    work_activity: String,
    primary_activity: String,
    /// What the device's start and answer came to.
    start: Outcome,
    decide: Option<Outcome>,
    /// (14) the primary's retained frames; a second connection's replay.
    retained: Vec<String>,
    replay: Vec<String>,
}

async fn scenario(switch_on: bool) -> Observed {
    install_log_capture();
    let c = Canaries::new();
    let primary = Rig::new().await;
    let mut admin = primary.unix(vec![Topic::Devices], false).await;
    let mut primary_rx = primary.server.tx.subscribe();
    let s = join_perri(&primary, HOST, Egress::Personal, switch_on).await;
    let mut sat_rx = s.sat.server.tx.subscribe();
    let mut app = App::connect(&s.sat.socket).await;

    // The eligible phone: Act, accepted here under its key.
    let mut phone = Phone::new(&primary, PHONE).await;
    let key = DeviceKey::new();
    grant_act(&mut admin, &mut phone, &key).await;
    app.accept_and_check(&phone.id, &key, true).await;
    phone
        .state("the host accepting", |st| st.hosts == [HOST])
        .await;
    // A View-tier device; an Act device this host never accepted.
    let mut view = Phone::new(&primary, "View iPad").await;
    let mut unaccepted = Phone::new(&primary, "Unaccepted iPhone").await;
    let other_key = DeviceKey::new();
    grant_act(&mut admin, &mut unaccepted, &other_key).await;
    let mut tcp = primary.tcp_raw().await;
    tcp.handshake(&[], vec![], false).await;
    let mut plain_primary = primary.unix(vec![], false).await;
    let mut plain_sat = Rig::unix_at(&s.sat.socket, vec![]).await;

    // A work satellite with the same decisions, switch on.
    let wk = join_perri(&primary, "wk", Egress::Work, true).await;
    let mut work_rx = wk.sat.server.tx.subscribe();
    propose_both(&wk.engine, &c);

    // The run, its transcript, and the two decisions.
    start_run_with_transcript(&s, &c.transcript).await;
    let (open_id, protected_id) = propose_both(&s.engine, &c);

    // Every device is shown the projection (with the switch off: that it is off).
    let shown = |m: &ServerMsg| match m {
        ServerMsg::PerriDeviceState { decisions, .. } => {
            if switch_on {
                decisions.len() == 2
            } else {
                decisions.is_empty()
            }
        }
        _ => false,
    };
    let state = device_state_from(&mut phone.conn, HOST, shown).await;
    let cards = as_device_state(&state).unwrap().1.to_vec();
    device_state_from(&mut view.conn, HOST, shown).await;
    device_state_from(&mut unaccepted.conn, HOST, shown).await;

    // (1) the eligible device reads both drafts, and a work host's.
    phone.conn.send(&read_msg(HOST, &open_id)).await;
    let eligible_read = answer_to_read(&mut phone.conn, &open_id).await;
    phone.conn.send(&read_msg(HOST, &protected_id)).await;
    let eligible_protected_read = answer_to_read(&mut phone.conn, &protected_id).await;
    phone.conn.send(&read_msg("wk", &open_id)).await;
    within(
        &mut phone.conn,
        Duration::from_secs(10),
        "the work host's refusal",
        |m| matches!(m, ServerMsg::HostUnavailable { host, .. } if host == "wk"),
    )
    .await;
    // (3), (4) the others try.
    view.conn.send(&read_msg(HOST, &open_id)).await;
    let view_read = answer_to_read(&mut view.conn, &open_id).await;
    unaccepted.conn.send(&read_msg(HOST, &open_id)).await;
    let unaccepted_read = answer_to_read(&mut unaccepted.conn, &open_id).await;
    // (6), (7) so do the TCP and plain local peers.
    for conn in [&mut tcp, &mut plain_primary, &mut plain_sat] {
        conn.send(&read_msg(HOST, &open_id)).await;
    }

    // (13) the eligible device starts a review (one is running) and leaves the
    // protected decision for the Mac, so their paths log too.
    let (start_id, start_msg) = perri_start(&key, &phone.id);
    phone.conn.send(&start_msg).await;
    let start = last_word(&mut phone, &start_id).await;
    let decide = match cards.iter().find(|card| card.id == protected_id) {
        Some(card) => {
            let leave = nostromo::data::perri_decisions::digest::leave_digest();
            let (id, msg) = perri_decide(&key, &phone.id, card, &leave, Answer::Leave);
            phone.conn.send(&msg).await;
            Some(last_word(&mut phone, &id).await)
        }
        None => None,
    };

    // Everything else gets a moment to (wrongly) arrive.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    for conn in [
        &mut phone.conn,
        &mut view.conn,
        &mut unaccepted.conn,
        &mut tcp,
        &mut plain_primary,
        &mut plain_sat,
    ] {
        conn.sync().await;
    }

    // (14) the device connects again: what the primary replays to it.
    let mut again = phone.second_connection(&primary).await;
    if switch_on {
        device_state_from(&mut again.conn, HOST, |_| true).await;
    }
    again.conn.sync().await;

    let retained = json_of(primary.server.retained_frames());
    Observed {
        c: c.clone(),
        switch_on,
        open_id,
        protected_id,
        eligible: phone.conn.raw.clone(),
        eligible_read,
        eligible_protected_read,
        cards,
        view: view.conn.raw.clone(),
        view_read,
        unaccepted: unaccepted.conn.raw.clone(),
        unaccepted_read,
        tcp: tcp.raw.clone(),
        plain_primary: plain_primary.raw.clone(),
        plain_sat: plain_sat.raw.clone(),
        sat_broadcast: drain(&mut sat_rx),
        primary_broadcast: drain(&mut primary_rx),
        work_broadcast: drain(&mut work_rx),
        logs: captured_logs(),
        sat_activity: raw_log(&sat_log(&s.sat)),
        work_activity: raw_log(&sat_log(&wk.sat)),
        primary_activity: raw_log(&primary_log(&primary)),
        start,
        decide,
        retained,
        replay: again.conn.raw.clone(),
    }
}

impl Observed {
    fn card(&self, id: &str) -> &PerriDecisionCard {
        self.cards
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("no card {id}: {:#?}", self.cards))
    }

    /// Every network receiver's frames but the eligible device's own wire.
    fn other_network(&self) -> Vec<(&'static str, &[String])> {
        vec![
            ("the View-tier device", &self.view),
            ("the unaccepted Act device", &self.unaccepted),
            ("the TCP peer", &self.tcp),
            ("the reconnecting device's replay", &self.replay),
        ]
    }
}

/// The `perri_review_text` answering a read of `decision_id`, if one comes
/// within 4 s (inside the rig's own read timeout, so the scenario goes on and
/// every channel is still measured when a read goes unanswered).
async fn answer_to_read(conn: &mut Conn, decision_id: &str) -> Option<ServerMsg> {
    let id = decision_id.to_string();
    tokio::time::timeout(
        Duration::from_secs(4),
        conn.next_matching("the read's answer", move |m| is_text_for(m, &id)),
    )
    .await
    .ok()
}

/// The eligible device's frames that carry the draft, apart from its read.
fn draft_outside_the_read(o: &Observed) -> Vec<String> {
    o.eligible
        .iter()
        .filter(|f| type_of(f) != "perri_review_text")
        .filter(|f| o.c.draft().iter().any(|n| f.contains(n)))
        .map(|f| f.chars().take(300).collect())
        .collect()
}

// ── (1) the one receiver ──────────────────────────────────────────────────────

#[tokio::test]
async fn the_eligible_act_device_reads_the_draft_byte_for_byte_and_only_in_its_read() {
    let o = scenario(true).await;
    let review = review_of(&o.eligible_read)
        .unwrap_or_else(|| panic!("no review in the read: {:?}", o.eligible_read));
    assert_eq!(withheld_of(&o.eligible_read), None);
    assert_eq!(review.body, format!("Please add a backoff. {}", o.c.body));
    assert_eq!(review.comments.len(), 1);
    assert_eq!(review.comments[0].path, format!("src/{}.rs", o.c.path));
    assert_eq!(
        review.comments[0].body,
        format!("This loops forever: {}", o.c.comment)
    );
    // The draft is in exactly one frame of the eligible device's wire: that read.
    let with_draft = leaks(&o.eligible, &o.c.draft());
    assert_eq!(with_draft.len(), 1, "{with_draft:#?}");
    assert!(draft_outside_the_read(&o).is_empty());
}

#[tokio::test]
async fn the_eligible_act_device_never_reads_a_protected_draft() {
    let o = scenario(true).await;
    assert_eq!(
        withheld_of(&o.eligible_protected_read),
        Some(ReviewWithheld::Protected)
    );
    assert!(review_of(&o.eligible_protected_read).is_none());
    assert!(
        leaks(&o.eligible, &o.c.protected()).is_empty(),
        "{:#?}",
        leaks(&o.eligible, &o.c.protected())
    );
    assert!(leaks(&o.eligible, &[&o.c.transcript]).is_empty());
}

#[tokio::test]
async fn no_other_network_receiver_is_ever_sent_the_draft() {
    let o = scenario(true).await;
    for (who, frames) in o.other_network() {
        assert!(
            leaks(frames, &o.c.never_on_a_card()).is_empty(),
            "{who}: {:#?}",
            leaks(frames, &o.c.never_on_a_card())
        );
        assert!(
            of_type(frames, "perri_review_text")
                .iter()
                .all(|f| f.contains("\"review\":null")),
            "{who} was sent a review text"
        );
    }
}

// ── (2) every device's projection ─────────────────────────────────────────────

#[tokio::test]
async fn every_devices_projection_carries_the_unprotected_reasoning_and_nothing_else() {
    let o = scenario(true).await;
    // The cards as the device was shown them.
    let open = o.card(&o.open_id);
    assert!(open.reasoning.contains(&o.c.reasoning), "{open:?}");
    assert!(!open.reasoning_withheld);
    let protected = o.card(&o.protected_id);
    assert_eq!(protected.reasoning, "");
    assert!(protected.reasoning_withheld);
    assert_eq!(protected.answers, vec![Answer::Leave]);
    for (who, frames) in [
        ("the eligible device", &o.eligible),
        ("the View-tier device", &o.view),
        ("the unaccepted Act device", &o.unaccepted),
    ] {
        let states = of_type(frames, "perri_device_state");
        assert!(!states.is_empty(), "{who} was shown no projection");
        for f in &states {
            for n in o.c.never_on_a_card() {
                assert!(!f.contains(n), "{who}: a projection quotes {n}: {f}");
            }
        }
        // The reasoning canary is on a projection and nowhere else of this wire.
        assert!(states.iter().any(|f| f.contains(&o.c.reasoning)), "{who}");
        for f in leaks(frames, &[&o.c.reasoning]) {
            assert!(
                f.starts_with("{\"type\":\"perri_device_state\""),
                "{who}: the reasoning outside a card: {f}"
            );
        }
    }
}

// ── (3), (4) devices that may not read ────────────────────────────────────────

#[tokio::test]
async fn a_view_tier_device_is_refused_the_read_and_sent_no_draft() {
    let o = scenario(true).await;
    assert_eq!(withheld_of(&o.view_read), Some(ReviewWithheld::NotAccepted));
    assert!(review_of(&o.view_read).is_none());
    assert!(leaks(&o.view, &o.c.never_on_a_card()).is_empty());
}

#[tokio::test]
async fn an_unaccepted_act_device_is_refused_the_read_and_sent_no_draft() {
    let o = scenario(true).await;
    assert_eq!(
        withheld_of(&o.unaccepted_read),
        Some(ReviewWithheld::NotAccepted)
    );
    assert!(review_of(&o.unaccepted_read).is_none());
    assert!(leaks(&o.unaccepted, &o.c.never_on_a_card()).is_empty());
}

// ── (5) the switch off ────────────────────────────────────────────────────────

#[tokio::test]
async fn with_the_switch_off_the_projection_says_so_and_nothing_of_perri_leaves_the_mac() {
    let o = scenario(false).await;
    let states = of_type(&o.eligible, "perri_device_state");
    assert!(!states.is_empty());
    for f in &states {
        let v: Value = serde_json::from_str(f).unwrap();
        assert_eq!(v["gate"], "switched_off", "{f}");
        assert_eq!(v["decisions"], json!([]), "{f}");
        assert_eq!(v["run"], Value::Null, "{f}");
        assert_eq!(v["queue_count"], 0, "{f}");
    }
    assert_eq!(
        withheld_of(&o.eligible_read),
        Some(ReviewWithheld::PerriOff)
    );
    assert_eq!(
        o.start,
        refused(ActRefusal::PerriOff),
        "a start with the switch off"
    );
    for (who, frames) in [
        ("the eligible device", &o.eligible),
        ("the View-tier device", &o.view),
        ("the unaccepted Act device", &o.unaccepted),
        ("the TCP peer", &o.tcp),
        ("a plain local peer on the primary", &o.plain_primary),
        ("a plain local peer on the satellite", &o.plain_sat),
        ("the satellite's broadcast", &o.sat_broadcast),
        ("the primary's broadcast", &o.primary_broadcast),
        ("the primary's retained frames", &o.retained),
        ("the replay", &o.replay),
    ] {
        assert!(
            leaks(frames, &o.c.all()).is_empty(),
            "{who}: {:#?}",
            leaks(frames, &o.c.all())
        );
    }
}

// ── (6) a TCP peer ────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_tcp_peer_is_sent_no_projection_no_text_and_no_canary() {
    let o = scenario(true).await;
    assert!(of_type(&o.tcp, "perri_device_state").is_empty());
    assert!(of_type(&o.tcp, "perri_review_text").is_empty());
    assert!(
        leaks(&o.tcp, &o.c.all()).is_empty(),
        "{:#?}",
        leaks(&o.tcp, &o.c.all())
    );
}

// ── (7) plain local peers ─────────────────────────────────────────────────────

#[tokio::test]
async fn a_plain_local_peer_may_see_the_cards_but_never_the_draft() {
    let o = scenario(true).await;
    for (what, frames) in [
        ("on the primary", &o.plain_primary),
        ("on the satellite", &o.plain_sat),
    ] {
        assert!(of_type(frames, "perri_review_text").is_empty(), "{what}");
        assert!(
            leaks(frames, &o.c.never_on_a_card()).is_empty(),
            "{what}: {:#?}",
            leaks(frames, &o.c.never_on_a_card())
        );
        for f in leaks(frames, &[&o.c.reasoning]) {
            assert!(
                f.starts_with("{\"type\":\"perri_device_state\""),
                "{what}: {f}"
            );
        }
    }
}

// ── (8) the broadcast channels, (9) every uplink publish ──────────────────────

#[tokio::test]
async fn no_broadcast_channel_carries_a_review_text_or_the_draft() {
    let o = scenario(true).await;
    for (what, frames) in [
        ("the satellite's", &o.sat_broadcast),
        ("the primary's", &o.primary_broadcast),
    ] {
        assert!(
            of_type(frames, "perri_review_text").is_empty(),
            "{what} broadcast channel carries a review text"
        );
        assert!(
            leaks(frames, &o.c.never_on_a_card()).is_empty(),
            "{what}: {:#?}",
            leaks(frames, &o.c.never_on_a_card())
        );
        // The projection carries the reasoning; no other frame does.
        assert!(!of_type(frames, "perri_device_state").is_empty(), "{what}");
        for f in leaks(frames, &[&o.c.reasoning]) {
            assert!(
                f.starts_with("{\"type\":\"perri_device_state\""),
                "{what}: {f}"
            );
        }
    }
}

#[tokio::test]
async fn every_frame_the_primary_admitted_from_the_satellite_is_its_projection_without_the_draft() {
    let o = scenario(true).await;
    // Everything the primary admitted from a satellite's uplink is published
    // on its own channel, stamped with the host.
    let from_sat: Vec<String> = o
        .primary_broadcast
        .iter()
        .filter(|f| host_of(f).as_deref() == Some(HOST))
        .cloned()
        .collect();
    assert!(
        !of_type(&from_sat, "perri_device_state").is_empty(),
        "the satellite published its projection"
    );
    assert!(of_type(&from_sat, "perri_review_text").is_empty());
    assert!(leaks(&from_sat, &o.c.never_on_a_card()).is_empty());
}

// ── (10) a work-egress satellite ──────────────────────────────────────────────

#[tokio::test]
async fn a_work_egress_satellite_publishes_no_projection_and_its_decisions_never_leave() {
    let o = scenario(true).await;
    assert!(
        of_type(&o.work_broadcast, "perri_device_state").is_empty(),
        "the work host built a projection"
    );
    let from_work: Vec<&String> = o
        .primary_broadcast
        .iter()
        .chain(&o.retained)
        .filter(|f| host_of(f).as_deref() == Some("wk"))
        .collect();
    for f in &from_work {
        assert_ne!(type_of(f), "perri_device_state", "{f}");
        assert_ne!(type_of(f), "perri_review_text", "{f}");
    }
    for frames in [&o.eligible, &o.view, &o.unaccepted, &o.replay] {
        for f in of_type(frames, "perri_device_state") {
            assert_eq!(host_of(f).as_deref(), Some(HOST), "{f}");
        }
    }
    // The device's read of the work host was refused on the primary.
    let refusal = o
        .eligible
        .iter()
        .find(|f| type_of(f) == "host_unavailable" && host_of(f).as_deref() == Some("wk"))
        .expect("the work host's read was answered");
    assert!(refusal.contains("egress_metadata"), "{refusal}");
}

// ── (11) the push engine ──────────────────────────────────────────────────────

#[test]
fn no_perri_device_frame_is_ingested_or_dispatched_by_the_push_engine() {
    use nostromo::data::perri_decisions::device::{device_card, PerriDeviceGate, Projection};
    use nostromo::push::{Dispatched, PushEngine};
    let dir = tempfile::tempdir().unwrap();
    let cfg = nostromo::config::PushConfig {
        state_dir: Some(dir.path().join("push")),
        ..Default::default()
    };
    let engine = PushEngine::with_sender(
        Arc::new(move || cfg.clone()),
        "local".into(),
        None,
        Arc::new(nostromo::push::transport::RecordingTransport::new()),
        nostromo::push::SenderInfo::default(),
    )
    .expect("engine");
    let frames = [
        ServerMsg::PerriDeviceState {
            host: Some("sat".into()),
            gate: PerriDeviceGate::Open,
            queue_count: 3,
            run: None,
            decisions: vec![],
            updated_at_ms: 1,
        },
        ServerMsg::PerriReviewText {
            host: Some("sat".into()),
            decision_id: "d".repeat(22),
            review: Some(ReviewDraft {
                event: ReviewEvent::Approve,
                body: "b".into(),
                comments: vec![],
            }),
            withheld: None,
        },
        ServerMsg::DevicePerriState {
            request_id: None,
            enabled: Some(true),
            error: None,
        },
    ];
    for frame in frames {
        assert!(!engine.ingest(frame, chrono::Utc::now()));
    }
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    for msg in [
        ClientMsg::PerriReviewRead {
            host: "sat".into(),
            decision_id: "d".repeat(22),
        },
        ClientMsg::DevicePerriGet {
            request_id: "r".into(),
        },
        ClientMsg::DevicePerriSet {
            request_id: "r".into(),
            enabled: true,
            operator_nonce: None,
        },
    ] {
        assert_eq!(
            engine.dispatch(&msg, PeerTrust::Paired, Some("d1"), &tx),
            Dispatched::NotHandled
        );
    }
}

// ── (12) the logs, (13) Device activity ───────────────────────────────────────

#[tokio::test]
async fn no_log_line_carries_a_canary_a_nonce_or_a_card_digest() {
    let o = scenario(true).await;
    for n in o.c.all() {
        assert!(!o.logs.contains(n), "a log line quotes {n}");
    }
    assert!(!o.cards.is_empty());
    for card in &o.cards {
        assert!(!o.logs.contains(&card.nonce), "a log line quotes a nonce");
        assert!(
            !o.logs.contains(&card.card_digest),
            "a log line quotes a card digest"
        );
    }
}

#[tokio::test]
async fn the_device_activity_logs_hold_closed_facts_and_no_canary() {
    let o = scenario(true).await;
    // The device's start and answer were logged...
    assert_eq!(o.start.0, ActState::RunInProgress, "{:?}", o.start);
    assert_eq!(
        o.decide,
        Some(answered(PHONE, "leave")),
        "the device left the protected decision"
    );
    assert!(
        o.sat_activity.contains("\"started_review\""),
        "{}",
        o.sat_activity
    );
    assert!(
        o.sat_activity.contains("\"left_review\""),
        "{}",
        o.sat_activity
    );
    // ...with nothing of what they were about.
    for (who, log) in [
        ("the satellite's", &o.sat_activity),
        ("the work satellite's", &o.work_activity),
        ("the primary's", &o.primary_activity),
    ] {
        for n in o.c.all() {
            assert!(!log.contains(n), "{who} Device activity quotes {n}");
        }
        for card in &o.cards {
            assert!(!log.contains(&card.nonce), "{who}: a nonce");
            assert!(!log.contains(&card.card_digest), "{who}: a digest");
            for pr in &card.prs {
                assert!(!log.contains(&pr.title), "{who}: a title");
            }
        }
    }
}

// ── (14) retained and replayed ────────────────────────────────────────────────

#[tokio::test]
async fn the_primary_retains_the_projection_never_the_text_and_replays_no_draft() {
    let o = scenario(true).await;
    let kept = of_type(&o.retained, "perri_device_state");
    assert_eq!(kept.len(), 1, "one projection per host: {kept:#?}");
    assert_eq!(host_of(kept[0]).as_deref(), Some(HOST));
    assert!(of_type(&o.retained, "perri_review_text").is_empty());
    assert!(
        leaks(&o.retained, &o.c.never_on_a_card()).is_empty(),
        "{:#?}",
        leaks(&o.retained, &o.c.never_on_a_card())
    );
    // A device that connects again is replayed the projection, never a text.
    assert!(!of_type(&o.replay, "perri_device_state").is_empty());
    assert!(of_type(&o.replay, "perri_review_text").is_empty());
    assert!(leaks(&o.replay, &o.c.never_on_a_card()).is_empty());
}

// ── every text frame is withheld from every network trust ────────────────────

fn every_trust() -> Vec<PeerTrust> {
    use nostromo::ipc::devices::SatelliteAdmin;
    vec![
        PeerTrust::OperatorApp,
        PeerTrust::LocalOther,
        PeerTrust::Routed,
        PeerTrust::Paired,
        PeerTrust::Tcp,
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Off,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::ReadOnly,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::RevokeOnly,
        },
        PeerTrust::Satellite {
            admin: SatelliteAdmin::Full,
        },
    ]
}

#[test]
fn every_perri_text_frame_is_withheld_from_every_network_trust() {
    let tags = SensitiveTags::default();
    let text = ServerMsg::PerriReviewText {
        host: Some("sat".into()),
        decision_id: "d".repeat(22),
        review: Some(ReviewDraft {
            event: ReviewEvent::RequestChanges,
            body: "the draft".into(),
            comments: vec![InlineComment {
                path: "src/a.rs".into(),
                line: 1,
                side: Side::Right,
                body: "a comment".into(),
            }],
        }),
        withheld: None,
    };
    let refusal = ServerMsg::PerriReviewText {
        host: Some("sat".into()),
        decision_id: "d".repeat(22),
        review: None,
        withheld: Some(ReviewWithheld::NotAccepted),
    };
    for msg in [&text, &refusal] {
        assert!(matches!(
            classify_server_msg(msg),
            nostromo::ipc::peer::ServerClass::ActText
        ));
        // No broadcast, subscription, replay or snapshot carries it, to any trust,
        // local included: its one way out is the router's targeted reply.
        for trust in every_trust() {
            assert!(!may_receive(trust, msg, &tags), "{trust:?}");
            assert!(outbound(trust, msg.clone(), &tags).is_none(), "{trust:?}");
        }
        // A work host never publishes it.
        assert!(
            nostromo::ipc::peer::redact_for_uplink_metadata(msg.clone(), &[7u8; 32], &tags)
                .is_none()
        );
    }
}

#[test]
fn the_projection_goes_to_paired_devices_and_local_peers_only_and_the_switch_to_local_peers_only() {
    use nostromo::data::perri_decisions::device::PerriDeviceGate;
    let tags = SensitiveTags::default();
    let state = ServerMsg::PerriDeviceState {
        host: Some("sat".into()),
        gate: PerriDeviceGate::Open,
        queue_count: 1,
        run: None,
        decisions: vec![],
        updated_at_ms: 1,
    };
    assert!(matches!(
        classify_server_msg(&state),
        nostromo::ipc::peer::ServerClass::PerriDevice
    ));
    for trust in every_trust() {
        let want = match trust {
            PeerTrust::OperatorApp | PeerTrust::LocalOther | PeerTrust::Paired => Some(true),
            PeerTrust::Tcp | PeerTrust::Satellite { .. } => Some(false),
            _ => None,
        };
        if let Some(want) = want {
            assert_eq!(may_receive(trust, &state, &tags), want, "{trust:?}");
        }
    }
    let switch = ServerMsg::DevicePerriState {
        request_id: None,
        enabled: Some(true),
        error: None,
    };
    for trust in every_trust() {
        assert_eq!(
            may_receive(trust, &switch, &tags),
            !trust.is_network(),
            "{trust:?}"
        );
    }
    // A work host publishes neither.
    for frame in [&state, &switch] {
        assert!(
            nostromo::ipc::peer::redact_for_uplink_metadata(frame.clone(), &[7u8; 32], &tags)
                .is_none(),
            "{frame:?}"
        );
    }
}
