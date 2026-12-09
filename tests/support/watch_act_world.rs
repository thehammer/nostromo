// Shared by tests/watch_act.rs and tests/approval_cards_privacy.rs through
// `include!`, after `support/act_world.rs` and `support/approvals_helpers.rs`: an
// Apple Watch that holds Act, over the two HTTP endpoints a watch has instead of a
// WebSocket (`POST /v1/watch/attach` and `POST /v1/watch/act`), on the world of
// `act_world.rs` (a real primary, a real personal satellite and its operator
// app, a fake `claude` behind `cody-1`, and the Act phone).
//
// The including file declares `#[path = "support/watch_rig.rs"] mod watch;`.
// Everything here is the watch's side, written from the contract: its own
// P-256 key signs the grant and every action exactly as the phone's does (the
// signer of `act_world.rs`), and the offer to sign is read from
// `/v1/watch/snapshot`, since a watch has no connection to be sent it on.

const WRIST: &str = "Apple Watch";
const ATTACH: &str = "/v1/watch/attach";
const ACT: &str = "/v1/watch/act";

/// A paired watch: its record, its token, and the key it will confirm.
struct Wrist {
    id: String,
    name: String,
    token: String,
    key: DeviceKey,
}

fn new_wrist(rig: &Rig, name: &str) -> Wrist {
    let m = watch::mint_watch(rig, name);
    Wrist {
        id: m.device_id,
        name: m.name,
        token: m.token,
        key: DeviceKey::new(),
    }
}

// ── the two endpoints ─────────────────────────────────────────────────────────

/// What `POST /v1/watch/act` answered, 200 and well formed.
struct Acted {
    http: watch::Http,
    frames: Vec<Value>,
    pending: bool,
}

impl Acted {
    /// Every `device_act_result` for `id`, in order.
    fn story(&self, id: &str) -> Vec<Outcome> {
        outcomes_in(&self.frames, id)
    }

    /// The last result for `id`.
    fn last_for(&self, id: &str) -> Option<Outcome> {
        self.story(id).last().cloned()
    }

    /// Every `device_act_state` in the answer.
    fn states(&self) -> Vec<ServerMsg> {
        self.frames
            .iter()
            .filter(|f| f["type"] == "device_act_state")
            .map(|f| serde_json::from_value(f.clone()).expect("a device_act_state"))
            .collect()
    }
}

fn outcomes_in(frames: &[Value], id: &str) -> Vec<Outcome> {
    frames
        .iter()
        .filter(|f| f["type"] == "device_act_result")
        .filter_map(|f| serde_json::from_value::<ServerMsg>(f.clone()).ok())
        .filter_map(|m| result_of(&m, id))
        .collect()
}

fn alert_of(m: &ServerMsg) -> Option<nostromo::ipc::act::ActAlert> {
    match m {
        ServerMsg::DeviceActState { alert, .. } => *alert,
        _ => None,
    }
}

async fn post_json(port: u16, path: &str, token: &str, body: &Value) -> watch::Http {
    watch::exchange(port, &watch::post(path, Some(token), &body.to_string())).await
}

/// `msg` to `POST /v1/watch/act`, whatever the daemon answers.
async fn wrist_act(port: u16, token: &str, msg: &ClientMsg) -> watch::Http {
    let body = serde_json::to_string(msg).expect("a ClientMsg");
    watch::exchange(port, &watch::post(ACT, Some(token), &body)).await
}

/// An answer that must have been served: only the frames an act may be answered
/// with, and a `pending` flag.
fn acted(resp: watch::Http) -> Acted {
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body["v"], 1, "{body}");
    assert!(body["as_of_ms"].as_u64().is_some(), "{body}");
    let frames = body["frames"]
        .as_array()
        .unwrap_or_else(|| panic!("frames: {body}"))
        .clone();
    let pending = body["pending"]
        .as_bool()
        .unwrap_or_else(|| panic!("pending: {body}"));
    for f in &frames {
        assert!(
            matches!(
                f["type"].as_str(),
                Some("device_act_state" | "device_act_result" | "error")
            ),
            "a frame an act is never answered with: {f}"
        );
    }
    Acted {
        http: resp,
        frames,
        pending,
    }
}

/// `POST /v1/watch/attach`, whatever the daemon answers.
async fn wrist_attach_raw(port: u16, token: &str, host: &str, tag: &str) -> watch::Http {
    post_json(port, ATTACH, token, &json!({"host": host, "tag": tag})).await
}

/// What `POST /v1/watch/attach` answered, 200 and well formed.
struct Attached {
    http: watch::Http,
    frames: Vec<Value>,
    complete: bool,
}

impl Attached {
    fn of(&self, ty: &str) -> Vec<&Value> {
        self.frames.iter().filter(|f| f["type"] == ty).collect()
    }

    fn card_frame(&self) -> Option<&Value> {
        self.of("session_approval_card").into_iter().next()
    }

    fn card(&self) -> Option<DeviceApprovalCardWire> {
        self.card_frame()
            .map(|f| serde_json::from_value(f["card"].clone()).expect("a card"))
    }

    /// The approvals word of the attach's gate frame, if it has one.
    fn gate_approvals(&self) -> Option<String> {
        self.of("session_device_gate")
            .iter()
            .rev()
            .find_map(|f| f["approvals"].as_str())
            .map(str::to_string)
    }
}

/// An answer that must have been served: only the frame types a watch's attach
/// may carry, whatever the focus holds.
fn attached(resp: watch::Http) -> Attached {
    assert_eq!(resp.status, 200, "{}", resp.text());
    let body = resp.json();
    assert_eq!(body["v"], 1, "{body}");
    assert!(body["as_of_ms"].as_u64().is_some(), "{body}");
    let complete = body["complete"]
        .as_bool()
        .unwrap_or_else(|| panic!("complete: {body}"));
    let frames = body["frames"]
        .as_array()
        .unwrap_or_else(|| panic!("frames: {body}"))
        .clone();
    for f in &frames {
        let ty = f["type"].as_str().unwrap_or("?");
        assert!(
            nostromo::ipc::watch_http::WATCH_ATTACH_FRAMES.contains(&ty),
            "a {ty} frame is not one a watch's attach carries: {f}"
        );
    }
    Attached {
        http: resp,
        frames,
        complete,
    }
}

// ── the grant ─────────────────────────────────────────────────────────────────

/// A human raises Act on `wrist` (the operator app's `DeviceSetTier`) and the
/// watch reads the offer from its snapshot.
async fn raise_wrist(rig: &Rig, admin: &mut Conn, wrist: &Wrist) -> Offer {
    let rid = request_id();
    admin
        .send(&ClientMsg::DeviceSetTier {
            request_id: rid.clone(),
            device: wrist.id.clone(),
            tier: ActTierChange::Act,
        })
        .await;
    // The connection handles its frames in order: once it has answered a Ping,
    // the raise is made (or refused, and then it says so).
    admin.sync().await;
    assert!(
        !admin.inbox.iter().any(|m| matches!(
            m,
            ServerMsg::DeviceAdminError { request_id: r, .. } if *r == rid
        )),
        "the raise on the watch was refused: {:#?}",
        admin.inbox
    );
    let started = Instant::now();
    loop {
        let frames = watch::snapshot_frames(rig.ws_port, &wrist.token).await;
        if let Some(f) = frames.iter().find(|f| f["type"] == "device_act_offer") {
            return Offer {
                grant_id: f["grant_id"].as_str().expect("a grant id").to_string(),
                challenge: f["challenge"].as_str().expect("a challenge").to_string(),
            };
        }
        assert!(
            started.elapsed() < READ_TIMEOUT,
            "no device_act_offer in the watch's snapshot: {frames:#?}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The watch confirms the grant with `key`, over `/v1/watch/act`.
async fn confirm_wrist(rig: &Rig, wrist: &Wrist, key: &DeviceKey, offer: &Offer) -> Acted {
    let msg = ClientMsg::DeviceActConfirm {
        grant_id: offer.grant_id.clone(),
        public_key: key.public_b64(),
        signature: key.grant_proof(&wrist.id, &offer.grant_id, &offer.challenge),
    };
    acted(wrist_act(rig.ws_port, &wrist.token, &msg).await)
}

impl World {
    fn wrist(&self, name: &str) -> Wrist {
        new_wrist(&self.primary, name)
    }

    /// A world whose primary has these WebSocket limits (a watch's attach and
    /// act ceilings among them): `World::new`, otherwise.
    async fn new_limited(limits: nostromo::ipc::ws::WsLimits) -> World {
        let opts = Opts::default();
        let primary = Rig::with_sessions_limits(limits).await;
        let mut admin = primary.unix(vec![Topic::Devices], false).await;
        let sat = join_with(&primary, HOST, Egress::Personal, true, &opts).await;
        let mut app = App::connect(&sat.socket).await;
        let mut phone = Phone::new(&primary, PHONE).await;
        let key = DeviceKey::new();
        grant_act(&mut admin, &mut phone, &key).await;
        app.accept_and_check(&phone.id, &key, true).await;
        phone
            .state("the host accepting", |s| s.hosts == [HOST])
            .await;
        let guard = SatelliteSessions(Arc::clone(&sat.session_mgr));
        let fake = spawn_fake_session(&sat, TAG);
        open_registry(&sat, &[(TAG, "/code/blog")]);
        World {
            _sessions: guard,
            phone,
            key,
            app,
            admin,
            sat,
            primary,
            fake,
            phone_log: Vec::new(),
            ahead: Duration::ZERO,
        }
    }

    /// Raise Act on `wrist`, and confirm it with the watch's own key over HTTP:
    /// not yet accepted on the satellite.
    async fn confirm_wrist_act(&mut self, wrist: &Wrist) -> Acted {
        let offer = raise_wrist(&self.primary, &mut self.admin, wrist).await;
        let done = confirm_wrist(&self.primary, wrist, &wrist.key, &offer).await;
        let on_act = done.states().iter().filter_map(as_state).any(|s| {
            s.tier == ActTier::Act && s.key_id.as_deref() == Some(wrist.key.key_id().as_str())
        });
        assert!(
            on_act,
            "the confirm was not answered with the device on Act: {:#?}",
            done.frames
        );
        done
    }

    /// The whole grant: raise, confirm, accepted on the satellite and known to
    /// the primary.
    async fn grant_wrist(&mut self, wrist: &Wrist) {
        self.confirm_wrist_act(wrist).await;
        self.app
            .accept_and_check(&wrist.id, &wrist.key, true)
            .await;
        let (primary, id) = (&self.primary, wrist.id.clone());
        Rig::wait_until("the primary to apply the satellite's report", || {
            primary.hub.host_accepts(HOST, &id)
        })
        .await;
    }

    async fn wrist_attach(&self, wrist: &Wrist) -> Attached {
        attached(wrist_attach_raw(self.primary.ws_port, &wrist.token, HOST, TAG).await)
    }

    /// The watch attaches and is sent the card of the one held request.
    async fn wrist_card(&self, wrist: &Wrist) -> (Attached, DeviceApprovalCardWire) {
        let a = self.wrist_attach(wrist).await;
        let card = a
            .card()
            .unwrap_or_else(|| panic!("no card in the watch's attach: {:#?}", a.frames));
        (a, card)
    }

    /// The watch's signed answer to `card`, made now.
    fn wrist_approve(
        &self,
        wrist: &Wrist,
        card: &DeviceApprovalCardWire,
        answer: &str,
    ) -> ClientMsg {
        Signer::new(&wrist.key, &wrist.id).approve(HOST, TAG, card, answer, self.now_ms())
    }

    async fn wrist_run(&self, wrist: &Wrist, msg: &ClientMsg) -> Acted {
        acted(wrist_act(self.primary.ws_port, &wrist.token, msg).await)
    }

    /// Nothing reached the CLI and the request is still held for the Mac.
    fn assert_still_held(&self, wire: &ApprovalRequestWire) {
        assert!(self.is_held(&wire.tool_use_id), "the request is not held");
        assert!(self.cli_untouched(), "something reached the CLI");
    }
}
