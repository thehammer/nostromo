// Shared by tests/act_approvals.rs and tests/approval_cards_privacy.rs through
// `include!` after `support/act_world.rs`: the phone's side of an approval card.

use nostromo::approvals::device::{ApprovalsGate, DenyOnly, DeviceApprovalCardWire};

use nostromo::approvals::display::{ApprovalDisplay, SegmentKind};
use nostromo::ipc::protocol::DeviceApproveAnswer;

// ── the phone's side of a card ────────────────────────────────────────────────

/// The card digest as a phone computes it from what it rendered: the contract's
/// bytes, written out here and not asked of the daemon.
fn digest_from_render(card: &DeviceApprovalCardWire) -> String {
    let cwd = card.cwd.clone().unwrap_or_default();
    let mut bytes = String::new();
    bytes.push_str("nostromo-approval-card/1\n");
    bytes.push_str(&format!(
        "{}\n{}\n{}\n{}\n",
        card.card_id, card.nonce, card.created_at_ms, card.tool_name
    ));
    bytes.push_str(&format!("{}:{}\n", cwd.len(), cwd));
    bytes.push_str(if card.text_omitted { "1\n" } else { "0\n" });
    bytes.push_str(&format!("{}\n", card.display.lines.len()));
    for line in &card.display.lines {
        let orig: String = line
            .segments
            .iter()
            .map(|s| match (s.kind, s.cp.and_then(char::from_u32)) {
                (SegmentKind::Invisible, Some(c)) => c.to_string(),
                _ => s.text.clone(),
            })
            .collect();
        let kind = serde_json::to_value(line.kind).unwrap();
        bytes.push_str(&format!(
            "{}\t{}\t{}:{}\n",
            kind.as_str().unwrap(),
            u8::from(line.cont),
            orig.len(),
            orig
        ));
    }
    // Bash's fields other than `command`: their count, then each as
    // `{len(name)}:{name}\t{len(value)}:{value}`.
    bytes.push_str(&format!("{}\n", card.extras.len()));
    for e in &card.extras {
        bytes.push_str(&format!(
            "{}:{}\t{}:{}\n",
            e.name.len(),
            e.name,
            e.value.len(),
            e.value
        ));
    }
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes.as_bytes()))
}

fn approve_body(card_id: &str, digest: &str, answer: &str, nonce: &str) -> String {
    format!("{card_id}\n{digest}\n{answer}\n{nonce}")
}

impl<'k> Signer<'k> {
    /// A signed approve of the card exactly as it was rendered.
    fn approve(
        &self,
        host: &str,
        tag: &str,
        card: &DeviceApprovalCardWire,
        answer: &str,
        at_ms: u64,
    ) -> ClientMsg {
        self.approve_raw(
            host,
            tag,
            &card.card_id,
            &digest_from_render(card),
            &card.nonce,
            answer,
            at_ms,
        )
    }

    fn approve_raw(
        &self,
        host: &str,
        tag: &str,
        card_id: &str,
        digest: &str,
        nonce: &str,
        answer: &str,
        at_ms: u64,
    ) -> ClientMsg {
        let id = fresh_action_id();
        let body = approve_body(card_id, digest, answer, nonce);
        ClientMsg::DeviceActApprove {
            host: host.into(),
            tag: tag.into(),
            card_id: card_id.into(),
            card_digest: digest.into(),
            nonce: nonce.into(),
            answer: if answer == "deny" {
                DeviceApproveAnswer::Deny
            } else {
                DeviceApproveAnswer::AllowOnce
            },
            proof: self.proof("approve", host, tag, body.as_bytes(), &id, at_ms),
        }
    }
}

fn approve_id(msg: &ClientMsg) -> String {
    match msg {
        ClientMsg::DeviceActApprove { proof, .. } => proof.action_id.clone(),
        other => panic!("not an approve: {other:?}"),
    }
}

fn card_of(m: &ServerMsg) -> Option<DeviceApprovalCardWire> {
    match m {
        ServerMsg::SessionApprovalCard { card, .. } => Some(card.clone()),
        _ => None,
    }
}

fn approvals_gate_of(m: &ServerMsg) -> Option<ApprovalsGate> {
    match m {
        ServerMsg::SessionDeviceGate { approvals, .. } => *approvals,
        _ => None,
    }
}

/// The text of a card, as it is shown (invisible characters put back).
/// A card for `wire` as a device that never saw the real one would make it: the
/// Mac's own frame carries no nonce, so a made-up one stands in.
fn fake_card(wire: &ApprovalRequestWire) -> DeviceApprovalCardWire {
    let mut wire = wire.clone();
    wire.device_nonce = nostromo::approvals::wire::DeviceNonce::new("AAAAAAAAAAAAAAAAAAAAAA");
    nostromo::approvals::device::card_for(DeviceKind::Iphone, &wire)
}

fn card_text(card: &DeviceApprovalCardWire) -> String {
    card.display
        .lines
        .iter()
        .flat_map(|l| l.segments.iter())
        .map(|s| match (s.kind, s.cp.and_then(char::from_u32)) {
            (SegmentKind::Invisible, Some(c)) => c.to_string(),
            _ => s.text.clone(),
        })
        .collect()
}

fn unix_ms_now() -> u64 {
    real_now_ms()
}

/// Write a fixture the fake CLI replays: one held tool-permission request.
fn write_fixture(
    fake_dir: &Path,
    name: &str,
    tool: &str,
    input: Value,
    reason: Option<(&str, Option<&str>)>,
) {
    let tool_use_id = format!("toolu_{name}");
    let mut request = json!({
        "subtype": "can_use_tool",
        "tool_name": tool,
        "display_name": tool,
        "input": input,
        "description": "d",
        "decision_reason_type": "rule",
        "tool_use_id": tool_use_id,
    });
    if let Some((kind, blocked)) = reason {
        request["decision_reason_type"] = json!(kind);
        request["decision_reason"] = json!("Command targets a protected path");
        if let Some(b) = blocked {
            request["blocked_path"] = json!(b);
        }
        request["classifier_approvable"] = json!(false);
    }
    let fixture = json!({
        "description": "approvals test",
        "tool_uses": [{ "id": tool_use_id, "name": tool, "input": input }],
        "requests": [{ "request": request }],
    });
    std::fs::write(
        fake_dir.join("fixtures").join(format!("{name}.json")),
        serde_json::to_string(&fixture).unwrap(),
    )
    .unwrap();
}

impl World {
    fn enable_approvals(&self) {
        self.sat.server.device_approvals().configure(true, None);
    }

    fn disable_approvals(&self) {
        self.sat.server.device_approvals().configure(false, None);
    }

    /// The phone attaches to the focus asking for approval cards.
    async fn attach_cards(&mut self) {
        self.phone
            .conn
            .send(&ClientMsg::FocusList {
                host: Some(HOST.into()),
            })
            .await;
        self.phone
            .conn
            .next_matching("the focus list", |m| {
                matches!(m, ServerMsg::FocusListResp { .. })
            })
            .await;
        self.phone
            .conn
            .send(&ClientMsg::SessionAttach {
                tag: TAG.into(),
                host: Some(HOST.into()),
                approval_cards: true,
            })
            .await;
        self.phone
            .conn
            .next_matching("the transcript snapshot", |m| {
                matches!(m, ServerMsg::SessionTurns { .. })
            })
            .await;
    }

    /// Hold `tool` with `input` as fixture `name`: the CLI asks, the Mac is shown it.
    async fn hold(
        &mut self,
        name: &str,
        tool: &str,
        input: Value,
        reason: Option<(&str, Option<&str>)>,
    ) -> ApprovalRequestWire {
        write_fixture(&self.fake, name, tool, input, reason);
        say(&self.sat, TAG, &format!("please FIXTURE:{name}"));
        self.app.next_request().await
    }

    async fn hold_bash(&mut self, name: &str, command: &str) -> ApprovalRequestWire {
        self.hold(
            name,
            "Bash",
            json!({ "command": command, "description": "d" }),
            None,
        )
        .await
    }

    /// The next card the phone is sent.
    async fn next_card(&mut self) -> DeviceApprovalCardWire {
        let m = self
            .phone_sees(Duration::from_secs(10), "an approval card", |m| {
                card_of(m).is_some()
            })
            .await;
        card_of(&m).unwrap()
    }

    /// Is no card (or approvals gate) sent to the phone in the next `quiet`?
    async fn no_card_arrives(&mut self, quiet: Duration) {
        tokio::time::sleep(quiet).await;
        self.phone.conn.sync().await;
        let frames = self.phone.conn.take_all();
        assert!(
            !frames.iter().any(|m| card_of(m).is_some()),
            "a card was sent: {frames:#?}"
        );
    }

    fn approve_msg(&self, card: &DeviceApprovalCardWire, answer: &str) -> ClientMsg {
        self.signer()
            .approve(HOST, TAG, card, answer, self.now_ms())
    }

    /// Is the CLI still waiting (nothing was written to it)?
    fn cli_untouched(&self) -> bool {
        cli_answers(&self.fake).is_empty() && !stdin_allows(&self.fake)
    }
}

