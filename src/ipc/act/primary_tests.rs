//! The primary's router of device actions (`ActRouter`), through its public
//! surface: a device's frame goes in (`handle`), refusals come out to the
//! device, accepted actions come out as uplink `act` frames to one host, and
//! a satellite's answers come back through `accept_act_reply`.
//!
//! Contract under test (Act slice 2, the primary's first layer of checks):
//!
//! * every refusal is told to the device at once as `refused` with its
//!   reason, in the documented order, and **no** `act` frame is sent to any
//!   host;
//! * an accepted action is forwarded to the one host it names, as it is;
//! * an id the primary already forwarded is forwarded again (a bounded number
//!   of times) without spending the device's message budget;
//! * a refusal that names a connected personal host is also told to that host
//!   for its Device activity log, never to a work host, and is logged on the
//!   primary; a flood of refusals is counted, not written line by line;
//! * a satellite's answer reaches the device only when it is a result, from a
//!   personal host, for that host's own outstanding action; every other
//!   answer is dropped and counted by why;
//! * a status read is forwarded to the host, and only answers to ids it asked
//!   about are delivered.
//!
//! The hub is a fake; the host table is the real `Router`, with channels
//! standing in for each host's uplink.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use super::activity_log::ActivityLog;
use super::clock::ActClock;
use super::primary::{ActHub, ActReplyDrop, ActRouter};
use super::proof::testing::TestKey;
use super::proof::PublicKey;
use super::{ActKind, ActProof, ActRefusal, ActState, ActivityKind};
use crate::ipc::devices::Egress;
use crate::ipc::protocol::{
    ClientMsg, DeviceApproveAnswer, DeviceDecisionAnswer, HostUnavailableReason, ServerMsg,
};
use crate::ipc::router::{Router, SatelliteRecord};
use crate::ipc::uplink_wire::UplinkFrame;

const DEVICE: &str = "dev-1";
const DEVICE_NAME: &str = "Hammer's iPhone";
const TAG: &str = "focus-a";
const MAC_A: &str = "mac-a";
const MAC_B: &str = "mac-b";
const WORK: &str = "work-1";

fn id(n: u32) -> String {
    format!("{n:08x}-2222-4222-8222-222222222222")
}

/// The bytes a device signs, from the wire contract:
/// `"nostromo-act/1\n{kind}\n{device_id}\n{host}\n{tag}\n{action_id}\n{created_at_ms}\n{b64url_nopad(sha256(body))}"`.
fn canonical(
    kind: &str,
    device: &str,
    host: &str,
    tag: &str,
    action_id: &str,
    created_ms: u64,
    body: &str,
) -> Vec<u8> {
    format!(
        "nostromo-act/1\n{kind}\n{device}\n{host}\n{tag}\n{action_id}\n{created_ms}\n{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(body.as_bytes()))
    )
    .into_bytes()
}

// ── the fake hub ──────────────────────────────────────────────────────────────

struct Hub {
    router: Router,
    keys: Mutex<HashMap<String, PublicKey>>,
    names: Mutex<HashMap<String, String>>,
    accepts: Mutex<HashSet<(String, String)>>,
    sent: Mutex<Vec<(String, ServerMsg)>>,
    /// The kind of every device (an iPhone unless a test says otherwise).
    kind: Mutex<Option<crate::ipc::devices::DeviceKind>>,
    /// `(device, host, card id, digest)` a watch was served as Allow-able.
    wrist_passes: Mutex<HashSet<(String, String, String, String)>>,
}

impl ActHub for Hub {
    fn act_key(&self, device_id: &str) -> Option<PublicKey> {
        self.keys.lock().unwrap().get(device_id).cloned()
    }

    fn device_name(&self, device_id: &str) -> Option<String> {
        self.names.lock().unwrap().get(device_id).cloned()
    }

    fn device_kind(&self, _device_id: &str) -> Option<crate::ipc::devices::DeviceKind> {
        *self.kind.lock().unwrap()
    }

    fn host_accepts(&self, host: &str, device_id: &str) -> bool {
        self.accepts
            .lock()
            .unwrap()
            .contains(&(host.to_string(), device_id.to_string()))
    }

    fn router(&self) -> &Router {
        &self.router
    }

    fn send_to_device(&self, device_id: &str, msg: ServerMsg) {
        self.sent.lock().unwrap().push((device_id.to_string(), msg));
    }

    fn wrist_passed(&self, device_id: &str, host: &str, card_id: &str, card_digest: &str) -> bool {
        self.wrist_passes.lock().unwrap().contains(&(
            device_id.to_string(),
            host.to_string(),
            card_id.to_string(),
            card_digest.to_string(),
        ))
    }
}

/// What was sent down one host's uplink.
#[derive(Default)]
struct Drained {
    /// `act` frames: (device id, the device's message).
    acts: Vec<(String, ClientMsg)>,
    /// `server` frames.
    servers: Vec<ServerMsg>,
    /// Anything else.
    other: usize,
}

fn drain(rx: &mut UnboundedReceiver<UplinkFrame>) -> Drained {
    let mut out = Drained::default();
    while let Ok(frame) = rx.try_recv() {
        match frame {
            UplinkFrame::Act { device_id, msg, .. } => out.acts.push((device_id, msg)),
            UplinkFrame::Server { msg } => out.servers.push(msg),
            _ => out.other += 1,
        }
    }
    out
}

type Answer = (String, ActState, Option<ActRefusal>);

struct Rig {
    router: ActRouter,
    hub: Hub,
    clock: Arc<ActClock>,
    log: Arc<ActivityLog>,
    key: TestKey,
    mac_a: UnboundedReceiver<UplinkFrame>,
    mac_b: UnboundedReceiver<UplinkFrame>,
    work: UnboundedReceiver<UplinkFrame>,
    _dir: tempfile::TempDir,
}

fn rig() -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ActClock::default());
    let log = Arc::new(ActivityLog::open(dir.path().join("device-activity.jsonl")));
    let key = TestKey::new();
    let hub = Hub {
        router: Router::new(),
        keys: Mutex::new(HashMap::from([(DEVICE.to_string(), key.public())])),
        names: Mutex::new(HashMap::from([(
            DEVICE.to_string(),
            DEVICE_NAME.to_string(),
        )])),
        accepts: Mutex::new(HashSet::from([
            (MAC_A.to_string(), DEVICE.to_string()),
            (MAC_B.to_string(), DEVICE.to_string()),
            (WORK.to_string(), DEVICE.to_string()),
        ])),
        sent: Mutex::new(Vec::new()),
        kind: Mutex::new(Some(crate::ipc::devices::DeviceKind::Iphone)),
        wrist_passes: Mutex::new(HashSet::new()),
    };
    let (tx_a, mac_a) = mpsc::unbounded_channel();
    let (tx_b, mac_b) = mpsc::unbounded_channel();
    let (tx_w, work) = mpsc::unbounded_channel();
    hub.router.register(MAC_A, Egress::Personal, tx_a);
    hub.router.register(MAC_B, Egress::Personal, tx_b);
    hub.router.register(WORK, Egress::Work, tx_w);
    Rig {
        router: ActRouter::new(Arc::clone(&clock), Arc::clone(&log)),
        hub,
        clock,
        log,
        key,
        mac_a,
        mac_b,
        work,
        _dir: dir,
    }
}

impl Rig {
    fn go(&self, d: &Draft) {
        self.router.handle(&self.hub, &d.device, &d.sign(&self.key));
    }

    fn go_signed_by(&self, d: &Draft, key: &TestKey) {
        self.router.handle(&self.hub, &d.device, &d.sign(key));
    }

    fn send(&self, n: u32, text: &str) -> Draft {
        Draft::send(self.clock.wall_ms(), n, text)
    }

    fn stop(&self, n: u32) -> Draft {
        Draft::stop(self.clock.wall_ms(), n)
    }

    fn answer(&self, n: u32, tool_use_id: Option<&str>, turn_id: &str) -> Draft {
        Draft::answer(self.clock.wall_ms(), n, tool_use_id, turn_id)
    }

    /// What the primary told `device` so far, as results.
    fn results_to(&self, device: &str) -> Vec<Answer> {
        self.hub
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(d, _)| d == device)
            .filter_map(|(_, m)| match m {
                ServerMsg::DeviceActResult {
                    action_id,
                    state,
                    reason,
                    ..
                } => Some((action_id.clone(), *state, *reason)),
                _ => None,
            })
            .collect()
    }

    fn results(&self) -> Vec<Answer> {
        self.results_to(DEVICE)
    }

    /// Everything sent down any host's uplink, drained.
    fn drain_all(&mut self) -> [Drained; 3] {
        [
            drain(&mut self.mac_a),
            drain(&mut self.mac_b),
            drain(&mut self.work),
        ]
    }

    /// How many `act` frames went to any host (drains them).
    fn acts_forwarded(&mut self) -> usize {
        self.drain_all().iter().map(|d| d.acts.len()).sum()
    }

    /// Ask the primary where `ids` stand on `host`.
    fn status(&self, host: &str, ids: Vec<String>) {
        self.router.handle(
            &self.hub,
            DEVICE,
            &ClientMsg::DeviceActStatus {
                host: host.into(),
                action_ids: ids,
            },
        );
    }

    /// A satellite's answer.
    fn reply(&self, from: &str, egress: Egress, msg: ServerMsg) -> Result<(), ActReplyDrop> {
        self.router.accept_act_reply(
            &self.hub,
            &SatelliteRecord {
                name: from.into(),
                egress,
            },
            msg,
        )
    }
}

fn result_msg(host: &str, action_id: &str, state: ActState) -> ServerMsg {
    ServerMsg::DeviceActResult {
        action_id: action_id.into(),
        host: host.into(),
        state,
        reason: None,
        at_ms: 1,
        server_time_ms: 2,
        by: None,
        choice: None,
        revision: None,
        run_id: None,
        tag: None,
    }
}

#[derive(Clone)]
struct Draft {
    device: String,
    kind: ActKind,
    frame_host: String,
    frame_tag: String,
    text: String,
    id: String,
    created_ms: u64,
    signed_host: String,
    /// For an answer: (tool_use_id, turn_id, label); block 0, option 1.
    answer: Option<(Option<String>, String, String)>,
    /// For an approve: (card id, card digest, nonce, answer).
    approve: Option<(String, String, String, DeviceApproveAnswer)>,
    /// For a decide: (request id, card digest, answer).
    decide: Option<(String, String, DeviceDecisionAnswer)>,
}

impl Draft {
    fn send(created_ms: u64, n: u32, text: &str) -> Self {
        Self {
            device: DEVICE.into(),
            kind: ActKind::Send,
            frame_host: MAC_A.into(),
            frame_tag: TAG.into(),
            text: text.into(),
            id: id(n),
            created_ms,
            signed_host: MAC_A.into(),
            answer: None,
            approve: None,
            decide: None,
        }
    }

    /// A decide of the open request `request_id` (card `card_digest`) with `answer`.
    fn decide(
        created_ms: u64,
        n: u32,
        request_id: &str,
        card_digest: &str,
        answer: DeviceDecisionAnswer,
    ) -> Self {
        Self {
            kind: ActKind::Decide,
            decide: Some((request_id.to_string(), card_digest.to_string(), answer)),
            ..Self::send(created_ms, n, "")
        }
    }

    /// An approve of the card `card_id` (digest `card_digest`) with `answer`.
    fn approve(
        created_ms: u64,
        n: u32,
        card_id: &str,
        card_digest: &str,
        answer: DeviceApproveAnswer,
    ) -> Self {
        Self {
            kind: ActKind::Approve,
            approve: Some((
                card_id.to_string(),
                card_digest.to_string(),
                "n".repeat(22),
                answer,
            )),
            ..Self::send(created_ms, n, "")
        }
    }

    /// An answer to option 1 ("SQLite") of block 0 of turn `turn_id`.
    fn answer(created_ms: u64, n: u32, tool_use_id: Option<&str>, turn_id: &str) -> Self {
        Self {
            kind: ActKind::Answer,
            answer: Some((
                tool_use_id.map(str::to_string),
                turn_id.to_string(),
                "SQLite".to_string(),
            )),
            ..Self::send(created_ms, n, "")
        }
    }

    /// What the body hash covers: a send's text, a stop's nothing, an answer's
    /// `"{tool_use_id or ''}\n{turn_id}\n{block_index}\n{option_index}\n{option_label}"`.
    fn body(&self) -> String {
        if let Some((request_id, digest, answer)) = &self.decide {
            let said = match answer {
                DeviceDecisionAnswer::Choice { choice_id } => format!("choice:{choice_id}"),
                _ => "dismiss".to_string(),
            };
            return format!("{request_id}\n{digest}\n{said}");
        }
        if let Some((card, digest, nonce, answer)) = &self.approve {
            return format!("{card}\n{digest}\n{}\n{nonce}", answer.as_str());
        }
        match &self.answer {
            Some((tool, turn, label)) => format!(
                "{}\n{turn}\n0\n1\n{label}",
                tool.clone().unwrap_or_default()
            ),
            None => self.text.clone(),
        }
    }

    fn stop(created_ms: u64, n: u32) -> Self {
        Self {
            kind: ActKind::Stop,
            ..Self::send(created_ms, n, "")
        }
    }

    /// The same action addressed (and signed) for another host.
    fn addressed_to(mut self, host: &str) -> Self {
        self.frame_host = host.into();
        self.signed_host = host.into();
        self
    }

    fn sign(&self, key: &TestKey) -> ClientMsg {
        let kind = match self.kind {
            ActKind::Send => "send",
            ActKind::Stop => "stop",
            ActKind::Answer => "answer",
            ActKind::Approve => "approve",
            ActKind::Decide => "decide",
            ActKind::PerriQueue
            | ActKind::PerriStart
            | ActKind::PerriDecide
            | ActKind::PerriAuto
            | ActKind::SessionCreate => {
                unreachable!("the Perri verbs are drafted in their own tests")
            }
        };
        let bytes = canonical(
            kind,
            &self.device,
            &self.signed_host,
            &self.frame_tag,
            &self.id,
            self.created_ms,
            &self.body(),
        );
        let proof = ActProof {
            action_id: self.id.clone(),
            created_at_ms: self.created_ms,
            sig: key.sign(&bytes),
        };
        match self.kind {
            ActKind::Send => ClientMsg::DeviceActSend {
                host: self.frame_host.clone(),
                tag: self.frame_tag.clone(),
                text: self.text.clone(),
                proof,
                images: vec![],
            },
            ActKind::Stop => ClientMsg::DeviceActStop {
                host: self.frame_host.clone(),
                tag: self.frame_tag.clone(),
                turn_id: None,
                proof,
            },
            ActKind::Answer => {
                let (tool_use_id, turn_id, label) = self.answer.clone().expect("an answer draft");
                ClientMsg::DeviceActAnswer {
                    host: self.frame_host.clone(),
                    tag: self.frame_tag.clone(),
                    tool_use_id,
                    turn_id,
                    block_index: 0,
                    option_index: 1,
                    option_label: label,
                    proof,
                }
            }
            ActKind::Approve => {
                let (card_id, card_digest, nonce, answer) =
                    self.approve.clone().expect("an approve draft");
                ClientMsg::DeviceActApprove {
                    host: self.frame_host.clone(),
                    tag: self.frame_tag.clone(),
                    card_id,
                    card_digest,
                    nonce,
                    answer,
                    proof,
                }
            }
            ActKind::Decide => {
                let (request_id, card_digest, answer) =
                    self.decide.clone().expect("a decide draft");
                ClientMsg::DeviceActDecide {
                    host: self.frame_host.clone(),
                    tag: self.frame_tag.clone(),
                    request_id,
                    card_digest,
                    answer,
                    proof,
                }
            }
            ActKind::PerriQueue
            | ActKind::PerriStart
            | ActKind::PerriDecide
            | ActKind::PerriAuto
            | ActKind::SessionCreate => {
                unreachable!("the Perri verbs are drafted in their own tests")
            }
        }
    }
}

fn refused(d: &Draft, reason: ActRefusal) -> Answer {
    (d.id.clone(), ActState::Refused, Some(reason))
}

/// `d` was refused with `reason`, and no host was sent an `act` frame.
fn assert_refused(r: &mut Rig, d: &Draft, reason: ActRefusal) {
    assert_eq!(
        r.results(),
        vec![refused(d, reason)],
        "the device is told refused, with the reason"
    );
    assert_eq!(r.acts_forwarded(), 0, "no act frame was sent to any host");
}

// ── the refusals, in the documented order ────────────────────────────────────

#[test]
fn a_device_without_act_is_refused_not_act() {
    let mut r = rig();
    r.hub.keys.lock().unwrap().clear();
    let d = r.send(1, "hello");

    r.go(&d);

    assert_refused(&mut r, &d, ActRefusal::NotAct);
}

#[test]
fn an_action_for_a_host_that_is_not_connected_is_refused_host_unreachable() {
    let mut r = rig();
    let d = r.send(1, "hello").addressed_to("mac-nowhere");

    r.go(&d);

    assert_refused(&mut r, &d, ActRefusal::HostUnreachable);
}

#[test]
fn an_action_for_a_work_host_is_refused_egress_metadata_and_the_host_hears_nothing() {
    let mut r = rig();
    let d = r.send(1, "hello").addressed_to(WORK);

    r.go(&d);

    assert_eq!(r.results(), vec![refused(&d, ActRefusal::EgressMetadata)]);
    let [_, _, work] = r.drain_all();
    assert!(work.acts.is_empty(), "no action");
    assert!(work.servers.is_empty(), "no audit notice either");
    assert_eq!(work.other, 0);
}

#[test]
fn an_action_for_a_host_that_has_not_accepted_the_device_is_refused_not_accepted() {
    let mut r = rig();
    r.hub
        .accepts
        .lock()
        .unwrap()
        .remove(&(MAC_A.to_string(), DEVICE.to_string()));
    let d = r.send(1, "hello");

    r.go(&d);

    assert_refused(&mut r, &d, ActRefusal::NotAccepted);
}

#[test]
fn a_message_of_8001_scalars_is_refused_too_long() {
    let mut r = rig();
    let d = r.send(1, &"a".repeat(8_001));

    r.go(&d);

    assert_refused(&mut r, &d, ActRefusal::TooLong);
}

#[test]
fn a_message_with_a_nul_is_refused_malformed() {
    let mut r = rig();
    let d = r.send(1, "a\0b");

    r.go(&d);

    assert_refused(&mut r, &d, ActRefusal::Malformed);
}

#[test]
fn an_action_id_that_is_not_a_lowercase_uuid_v4_is_refused_malformed() {
    let mut r = rig();
    for bad in ["", "not-a-uuid", "0000000A-2222-4222-8222-222222222222"] {
        let mut d = r.send(1, "hello");
        d.id = bad.to_string();

        r.go(&d);

        assert_eq!(
            r.results().last(),
            Some(&(
                bad.to_string(),
                ActState::Refused,
                Some(ActRefusal::Malformed)
            )),
            "id {bad:?}"
        );
    }
    assert_eq!(r.acts_forwarded(), 0);
}

#[test]
fn a_slash_command_is_refused_slash_command() {
    let mut r = rig();
    let d = r.send(1, "/clear");

    r.go(&d);

    assert_refused(&mut r, &d, ActRefusal::SlashCommand);
}

#[test]
fn an_action_signed_by_another_key_is_refused_bad_proof() {
    let mut r = rig();
    let d = r.send(1, "hello");

    r.go_signed_by(&d, &TestKey::new());

    assert_refused(&mut r, &d, ActRefusal::BadProof);
}

#[test]
fn an_action_signed_for_another_host_than_the_frame_names_is_refused_bad_proof() {
    let mut r = rig();
    let mut d = r.send(1, "hello");
    d.signed_host = MAC_B.into();

    r.go(&d);

    assert_refused(&mut r, &d, ActRefusal::BadProof);
}

#[test]
fn an_action_older_than_120_s_is_refused_expired() {
    let mut r = rig();
    let d = r.send(1, "hello");
    r.clock.advance(Duration::from_secs(121));

    r.go(&d);

    assert_refused(&mut r, &d, ActRefusal::Expired);
}

#[test]
fn an_action_dated_more_than_10_s_ahead_is_refused_clock_skew() {
    let mut r = rig();
    let mut d = r.send(1, "hello");
    d.created_ms = r.clock.wall_ms() + 11_000;

    r.go(&d);

    assert_refused(&mut r, &d, ActRefusal::ClockSkew);
}

#[test]
fn a_second_message_within_2_s_is_refused_rate_limited() {
    let mut r = rig();
    let first = r.send(1, "one");
    let second = r.send(2, "two");

    r.go(&first);
    r.go(&second);

    assert_eq!(r.results(), vec![refused(&second, ActRefusal::RateLimited)]);
    assert_eq!(r.acts_forwarded(), 1, "only the first was forwarded");
}

#[test]
fn a_message_2_s_after_the_last_is_forwarded() {
    let mut r = rig();
    r.go(&r.send(1, "one"));
    r.clock.advance(Duration::from_millis(2_100));

    r.go(&r.send(2, "two"));

    assert!(r.results().is_empty());
    assert_eq!(r.acts_forwarded(), 2);
}

#[test]
fn the_message_rate_is_one_budget_across_every_host() {
    let mut r = rig();
    let to_a = r.send(1, "one");
    let to_b = r.send(2, "two").addressed_to(MAC_B);

    r.go(&to_a);
    r.go(&to_b);

    assert_eq!(r.results(), vec![refused(&to_b, ActRefusal::RateLimited)]);
    let [a, b, _] = r.drain_all();
    assert_eq!((a.acts.len(), b.acts.len()), (1, 0));
}

#[test]
fn another_devices_messages_do_not_spend_this_devices_budget() {
    let mut r = rig();
    let other = TestKey::new();
    r.hub
        .keys
        .lock()
        .unwrap()
        .insert("dev-2".into(), other.public());
    r.hub
        .accepts
        .lock()
        .unwrap()
        .insert((MAC_A.to_string(), "dev-2".to_string()));
    let mut theirs = r.send(1, "from the iPad");
    theirs.device = "dev-2".into();
    r.go_signed_by(&theirs, &other);

    r.go(&r.send(2, "from the iPhone"));

    assert!(r.results().is_empty());
    assert_eq!(r.acts_forwarded(), 2);
}

#[test]
fn a_stop_is_not_held_back_by_the_message_rate() {
    let mut r = rig();
    r.go(&r.send(1, "one"));

    r.go(&r.stop(2));

    assert!(r.results().is_empty());
    assert_eq!(r.acts_forwarded(), 2);
}

#[test]
fn the_121st_action_in_an_hour_is_refused_rate_limited() {
    let mut r = rig();
    for n in 0..120u32 {
        r.clock.advance(Duration::from_millis(2_100));
        r.go(&r.send(n, "hello"));
    }
    assert!(r.results().is_empty());
    assert_eq!(r.acts_forwarded(), 120);
    r.clock.advance(Duration::from_millis(2_100));
    let over = r.send(1_000, "one too many");

    r.go(&over);

    assert_refused(&mut r, &over, ActRefusal::RateLimited);
}

#[test]
fn the_hourly_limit_counts_actions_across_hosts() {
    let r = rig();
    for n in 0..120u32 {
        r.clock.advance(Duration::from_millis(2_100));
        let host = if n % 2 == 0 { MAC_A } else { MAC_B };
        r.go(&r.send(n, "hello").addressed_to(host));
    }
    assert!(r.results().is_empty());
    r.clock.advance(Duration::from_millis(2_100));
    let over = r.send(1_000, "one too many").addressed_to(MAC_B);

    r.go(&over);

    assert_eq!(r.results(), vec![refused(&over, ActRefusal::RateLimited)]);
}

// ── forwarding ────────────────────────────────────────────────────────────────

#[test]
fn a_valid_send_is_forwarded_once_to_the_host_it_names_and_to_no_other() {
    let mut r = rig();
    let d = r.send(1, "build the thing");
    let msg = d.sign(&r.key);

    r.router.handle(&r.hub, DEVICE, &msg);

    assert!(
        r.results().is_empty(),
        "no answer yet: the satellite gives it"
    );
    let [a, b, work] = r.drain_all();
    assert_eq!(a.acts.len(), 1);
    assert!(b.acts.is_empty() && b.servers.is_empty());
    assert!(work.acts.is_empty() && work.servers.is_empty());
    let (device, forwarded) = &a.acts[0];
    assert_eq!(device, DEVICE);
    // As it was sent, signature and all: the satellite checks it again.
    assert_eq!(
        serde_json::to_value(forwarded).unwrap(),
        serde_json::to_value(&msg).unwrap(),
        "forwarded unchanged"
    );
}

#[test]
fn a_valid_stop_is_forwarded_once_to_the_host_it_names() {
    let mut r = rig();
    let d = r.stop(1);

    r.go(&d);

    let [a, _, _] = r.drain_all();
    assert_eq!(a.acts.len(), 1);
    assert!(matches!(a.acts[0].1, ClientMsg::DeviceActStop { .. }));
}

#[test]
fn a_re_sent_action_is_forwarded_again_without_spending_the_message_budget() {
    let mut r = rig();
    let d = r.send(1, "hello");
    r.go(&d);

    // Within the 2 s window a new message would be rate limited; the re-send
    // of a known id is not.
    r.go(&d);

    assert!(r.results().is_empty(), "the re-send is not refused");
    assert_eq!(r.acts_forwarded(), 2);
}

#[test]
fn re_sends_do_not_count_against_the_hourly_limit() {
    let mut r = rig();
    for n in 0..118u32 {
        r.clock.advance(Duration::from_millis(2_100));
        r.go(&r.send(n, "hello"));
    }
    r.clock.advance(Duration::from_millis(2_100));
    let last = r.send(118, "hello");
    r.go(&last);
    for _ in 0..10 {
        r.go(&last);
    }
    r.clock.advance(Duration::from_millis(2_100));
    let hundred_and_twentieth = r.send(500, "the 120th new action");

    r.go(&hundred_and_twentieth);

    assert!(r.results().is_empty(), "{:?}", r.results());
    assert_eq!(r.acts_forwarded(), 119 + 10 + 1);
}

#[test]
fn an_id_is_forwarded_again_at_most_10_times_then_refused_rate_limited() {
    let mut r = rig();
    let d = r.send(1, "hello");
    r.go(&d);
    for _ in 0..10 {
        r.go(&d);
    }
    assert!(r.results().is_empty());
    assert_eq!(r.acts_forwarded(), 11, "the send and ten re-sends");

    r.go(&d);

    assert_refused(&mut r, &d, ActRefusal::RateLimited);
}

#[test]
fn an_id_reused_for_another_host_is_refused_malformed_and_not_forwarded() {
    let mut r = rig();
    let d = r.send(1, "hello");
    r.go(&d);
    r.clock.advance(Duration::from_millis(2_100));
    let reused = r.send(1, "hello").addressed_to(MAC_B);

    r.go(&reused);

    assert_eq!(r.results(), vec![refused(&reused, ActRefusal::Malformed)]);
    let [a, b, _] = r.drain_all();
    assert_eq!((a.acts.len(), b.acts.len()), (1, 0));
}

// ── the echo of a refusal to the host, and the primary's own log ─────────────

#[test]
fn a_refusal_that_names_a_connected_personal_host_is_told_to_that_host_once() {
    let mut r = rig();
    r.hub.keys.lock().unwrap().clear();
    let d = r.send(7, "hello");

    r.go(&d);

    let [a, b, work] = r.drain_all();
    assert_eq!(a.servers.len(), 1, "{:?}", a.servers);
    match &a.servers[0] {
        ServerMsg::DeviceActAudit {
            device_id,
            tag,
            kind,
            action_id,
            reason,
            ..
        } => {
            assert_eq!(device_id, DEVICE);
            assert_eq!(tag, TAG);
            assert_eq!(*kind, ActKind::Send);
            assert_eq!(action_id, &d.id);
            assert_eq!(*reason, ActRefusal::NotAct);
        }
        other => panic!("not an audit notice: {other:?}"),
    }
    assert!(a.acts.is_empty());
    assert!(
        b.servers.is_empty() && b.acts.is_empty(),
        "another host hears nothing"
    );
    assert!(work.servers.is_empty() && work.acts.is_empty());
}

#[test]
fn a_refusal_that_names_a_host_that_is_not_connected_is_told_to_nobody_but_the_device() {
    let mut r = rig();
    let d = r.send(1, "hello").addressed_to("mac-nowhere");

    r.go(&d);

    for drained in r.drain_all() {
        assert!(drained.servers.is_empty() && drained.acts.is_empty());
    }
    assert_eq!(r.results(), vec![refused(&d, ActRefusal::HostUnreachable)]);
}

#[test]
fn a_refusal_that_names_a_work_host_is_never_told_to_it() {
    let mut r = rig();
    r.hub.keys.lock().unwrap().clear();
    let d = r.send(1, "hello").addressed_to(WORK);

    r.go(&d);

    let [_, _, work] = r.drain_all();
    assert!(work.servers.is_empty() && work.acts.is_empty() && work.other == 0);
    assert_eq!(r.results(), vec![refused(&d, ActRefusal::NotAct)]);
}

#[test]
fn every_refusal_is_logged_on_the_primary_as_a_refused_action() {
    let r = rig();
    let d = r.send(1, "hello");

    r.go_signed_by(&d, &TestKey::new());

    let lines = r.log.load();
    assert_eq!(lines.len(), 1, "{lines:?}");
    let line = &lines[0];
    assert_eq!(line.kind, ActivityKind::RefusedAction);
    assert_eq!(line.result, Some(ActState::Refused));
    assert_eq!(line.reason, Some(ActRefusal::BadProof));
    assert_eq!(line.device_id, DEVICE);
    assert_eq!(line.device_name, DEVICE_NAME);
    assert_eq!(line.host, MAC_A);
    assert_eq!(line.tag, TAG);
    assert_eq!(line.action_id, d.id);
}

#[test]
fn a_refusal_log_line_never_holds_the_message_text() {
    let r = rig();
    let d = r.send(1, "/CANARY-text");

    r.go(&d);

    let raw = std::fs::read_to_string(r.log.path()).unwrap();
    assert!(!raw.is_empty());
    assert!(!raw.contains("CANARY"), "{raw}");
}

#[test]
fn a_flood_of_refusals_is_counted_in_the_next_logged_line_not_logged_one_by_one() {
    let mut r = rig();
    r.hub.keys.lock().unwrap().clear();

    for n in 0..25u32 {
        r.go(&r.send(n, "hello"));
    }

    // The device is told every time; the log and the host hear the first 20.
    assert_eq!(r.results().len(), 25);
    assert!(r.results().iter().all(|a| a.1 == ActState::Refused));
    assert_eq!(r.log.load().len(), 20, "a flood does not fill the log");
    let [a, _, _] = r.drain_all();
    assert_eq!(a.servers.len(), 20, "nor the host");

    // Once the flood subsides, the next line says how many were left out.
    r.clock.advance(Duration::from_secs(2));
    r.go(&r.send(100, "hello"));

    let lines = r.log.load();
    assert_eq!(lines.len(), 21);
    assert_eq!(lines[20].suppressed, 5);
    assert!(lines[..20].iter().all(|l| l.suppressed == 0));
    assert_eq!(r.results().len(), 26);
    let [a, _, _] = r.drain_all();
    assert_eq!(a.servers.len(), 1);
}

// ── a satellite's answers ────────────────────────────────────────────────────

/// An action forwarded to `MAC_A` and not yet answered.
fn forwarded(r: &mut Rig, n: u32) -> Draft {
    r.clock.advance(Duration::from_millis(2_100));
    let d = r.send(n, "hello");
    r.go(&d);
    r.drain_all();
    d
}

#[test]
fn an_answer_for_an_outstanding_action_from_its_personal_host_reaches_the_device() {
    let mut r = rig();
    let d = forwarded(&mut r, 1);

    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &d.id, ActState::Delivered),
    );

    assert_eq!(got, Ok(()));
    assert_eq!(r.results(), vec![(d.id.clone(), ActState::Delivered, None)]);
    let sent = r.hub.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, DEVICE, "to the device that sent the action");
    match &sent[0].1 {
        ServerMsg::DeviceActResult { host, .. } => assert_eq!(host, MAC_A),
        other => panic!("{other:?}"),
    }
}

#[test]
fn several_answers_to_one_action_all_reach_the_device() {
    let mut r = rig();
    let d = forwarded(&mut r, 1);

    for state in [ActState::Received, ActState::Queued, ActState::Delivered] {
        assert_eq!(
            r.reply(MAC_A, Egress::Personal, result_msg(MAC_A, &d.id, state)),
            Ok(())
        );
    }

    assert_eq!(
        r.results().into_iter().map(|a| a.1).collect::<Vec<_>>(),
        [ActState::Received, ActState::Queued, ActState::Delivered]
    );
}

#[test]
fn an_answer_from_a_work_satellite_is_dropped_as_work_host() {
    let mut r = rig();
    let d = forwarded(&mut r, 1);

    let got = r.reply(
        WORK,
        Egress::Work,
        result_msg(WORK, &d.id, ActState::Delivered),
    );

    assert_eq!(got, Err(ActReplyDrop::WorkHost));
    assert!(r.results().is_empty());
    assert_eq!(r.router.drops.get(ActReplyDrop::WorkHost), 1);
}

#[test]
fn an_answer_that_is_not_a_result_is_dropped_as_wrong_variant() {
    let mut r = rig();
    forwarded(&mut r, 1);
    let not_a_result = ServerMsg::DeviceActAudit {
        device_id: DEVICE.into(),
        tag: TAG.into(),
        kind: ActKind::Send,
        action_id: id(1),
        reason: ActRefusal::NotAct,
        at_ms: 1,
    };

    let got = r.reply(MAC_A, Egress::Personal, not_a_result);

    assert_eq!(got, Err(ActReplyDrop::WrongVariant));
    assert!(r.results().is_empty());
    assert_eq!(r.router.drops.get(ActReplyDrop::WrongVariant), 1);
}

#[test]
fn an_answer_whose_host_field_is_not_the_senders_name_is_dropped_as_wrong_host_field() {
    let mut r = rig();
    let d = forwarded(&mut r, 1);

    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_B, &d.id, ActState::Delivered),
    );

    assert_eq!(got, Err(ActReplyDrop::WrongHostField));
    assert!(r.results().is_empty());
    assert_eq!(r.router.drops.get(ActReplyDrop::WrongHostField), 1);
}

#[test]
fn another_hosts_answer_to_an_action_is_dropped_as_foreign_host() {
    let mut r = rig();
    let d = forwarded(&mut r, 1); // forwarded to mac-a

    let got = r.reply(
        MAC_B,
        Egress::Personal,
        result_msg(MAC_B, &d.id, ActState::Delivered),
    );

    assert_eq!(got, Err(ActReplyDrop::ForeignHost));
    assert!(r.results().is_empty());
    assert_eq!(r.router.drops.get(ActReplyDrop::ForeignHost), 1);
}

#[test]
fn the_right_hosts_unknown_for_an_action_nobody_asked_about_is_dropped_as_unknown_not_foreign() {
    let mut r = rig();
    let d = forwarded(&mut r, 1); // forwarded to mac-a

    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &d.id, ActState::Unknown),
    );

    assert_eq!(got, Err(ActReplyDrop::Unknown));
    assert!(r.results().is_empty());
    assert_eq!(r.router.drops.get(ActReplyDrop::ForeignHost), 0);
}

#[test]
fn an_answer_for_an_id_that_was_never_forwarded_is_dropped_as_unknown() {
    let r = rig();

    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &id(55), ActState::Delivered),
    );

    assert_eq!(got, Err(ActReplyDrop::Unknown));
    assert!(r.results().is_empty());
    assert_eq!(r.router.drops.get(ActReplyDrop::Unknown), 1);
}

#[test]
fn an_answer_for_an_action_forgotten_after_15_minutes_is_dropped_as_unknown() {
    let mut r = rig();
    let d = forwarded(&mut r, 1);
    r.clock.advance(Duration::from_secs(15 * 60 + 1));

    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &d.id, ActState::Delivered),
    );

    assert_eq!(got, Err(ActReplyDrop::Unknown));
    assert!(r.results().is_empty());
}

#[test]
fn each_dropped_answer_is_counted_under_its_own_reason_only() {
    let mut r = rig();
    let d = forwarded(&mut r, 1);
    let _ = r.reply(
        WORK,
        Egress::Work,
        result_msg(WORK, &d.id, ActState::Delivered),
    );
    let _ = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_B, &d.id, ActState::Delivered),
    );
    let _ = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &id(9), ActState::Delivered),
    );
    let _ = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &id(9), ActState::Delivered),
    );

    let drops = &r.router.drops;

    assert_eq!(drops.get(ActReplyDrop::WorkHost), 1);
    assert_eq!(drops.get(ActReplyDrop::WrongHostField), 1);
    assert_eq!(drops.get(ActReplyDrop::Unknown), 2);
    assert_eq!(drops.get(ActReplyDrop::ForeignHost), 0);
    assert_eq!(drops.get(ActReplyDrop::WrongVariant), 0);
}

// ── status ────────────────────────────────────────────────────────────────────

#[test]
fn a_status_read_is_forwarded_to_the_host_as_an_act_frame() {
    let mut r = rig();

    r.status(MAC_A, vec![id(1), id(2)]);

    let [a, b, work] = r.drain_all();
    assert_eq!(a.acts.len(), 1);
    assert!(b.acts.is_empty() && work.acts.is_empty());
    let (device, msg) = &a.acts[0];
    assert_eq!(device, DEVICE);
    match msg {
        ClientMsg::DeviceActStatus { host, action_ids } => {
            assert_eq!(host, MAC_A);
            assert_eq!(action_ids, &[id(1), id(2)]);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_status_read_asks_about_at_most_20_ids() {
    let mut r = rig();

    r.status(MAC_A, (0..25).map(id).collect());

    let [a, _, _] = r.drain_all();
    match &a.acts[0].1 {
        ClientMsg::DeviceActStatus { action_ids, .. } => {
            assert_eq!(action_ids, &(0..20).map(id).collect::<Vec<_>>());
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_device_without_act_gets_no_status_forwarded() {
    let mut r = rig();
    r.hub.keys.lock().unwrap().clear();

    r.status(MAC_A, vec![id(1)]);

    assert_eq!(r.acts_forwarded(), 0);
}

#[test]
fn status_reads_are_limited_to_a_burst_of_five() {
    let mut r = rig();

    for _ in 0..8 {
        r.status(MAC_A, vec![id(1)]);
    }

    assert_eq!(r.acts_forwarded(), 5);
}

#[test]
fn an_unknown_answer_for_an_id_the_device_asked_about_is_delivered() {
    let mut r = rig();
    r.status(MAC_A, vec![id(1)]);
    r.drain_all();

    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &id(1), ActState::Unknown),
    );

    assert_eq!(got, Ok(()));
    assert_eq!(r.results(), vec![(id(1), ActState::Unknown, None)]);
}

#[test]
fn an_unknown_answer_for_an_id_nobody_asked_about_is_dropped() {
    let mut r = rig();
    r.status(MAC_A, vec![id(1)]);
    r.drain_all();

    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &id(2), ActState::Unknown),
    );

    assert_eq!(got, Err(ActReplyDrop::Unknown));
    assert!(r.results().is_empty());
}

#[test]
fn an_answer_to_a_status_read_from_a_host_that_was_not_asked_is_dropped() {
    let mut r = rig();
    r.status(MAC_A, vec![id(1)]);
    r.drain_all();

    let got = r.reply(
        MAC_B,
        Egress::Personal,
        result_msg(MAC_B, &id(1), ActState::Unknown),
    );

    assert!(got.is_err());
    assert!(r.results().is_empty());
}

#[test]
fn a_status_answer_with_a_state_reaches_the_device_for_an_asked_id() {
    let mut r = rig();
    r.status(MAC_A, vec![id(1)]);
    r.drain_all();

    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &id(1), ActState::Lost),
    );

    assert_eq!(got, Ok(()));
    assert_eq!(r.results(), vec![(id(1), ActState::Lost, None)]);
}

// ── hidden slash commands and `@` mentions stay on the host ──────────────────

#[test]
fn a_slash_command_behind_invisible_characters_is_refused_slash_command_and_forwarded_nowhere() {
    let mut r = rig();
    for (i, text) in [
        "\u{FEFF}/clear",
        "\u{FEFF}\u{FEFF} /model opus",
        "\u{200B}/compact",
        "\u{00A0}/clear",
        "\u{2028}/clear",
    ]
    .into_iter()
    .enumerate()
    {
        let d = r.send(i as u32, text);

        r.go(&d);

        assert_eq!(
            r.results().last(),
            Some(&refused(&d, ActRefusal::SlashCommand)),
            "{text:?}"
        );
    }
    assert_eq!(r.acts_forwarded(), 0, "no act frame was sent to any host");
}

#[test]
fn a_message_that_names_a_file_with_an_at_sign_is_refused_file_mention_and_forwarded_nowhere() {
    let mut r = rig();
    for (i, text) in [
        "@note.txt",
        "look at @./note.txt please",
        "see @sub",
        "\u{200B}@x",
    ]
    .into_iter()
    .enumerate()
    {
        let d = r.send(i as u32, text);

        r.go(&d);

        assert_eq!(
            r.results().last(),
            Some(&refused(&d, ActRefusal::FileMention)),
            "{text:?}"
        );
    }
    assert_eq!(r.acts_forwarded(), 0, "no act frame was sent to any host");
}

#[test]
fn a_mail_address_is_not_a_file_mention_and_is_forwarded() {
    let mut r = rig();
    let d = r.send(1, "mail me at bob@example.com");

    r.go(&d);

    assert!(r.results().is_empty(), "{:?}", r.results());
    assert_eq!(r.acts_forwarded(), 1);
}

// ── an action stays outstanding while it has no last word ────────────────────

#[test]
fn an_answer_to_an_action_the_satellite_queued_still_reaches_the_device_after_20_minutes() {
    for last in [ActState::Delivered, ActState::TakenBack] {
        let mut r = rig();
        let d = forwarded(&mut r, 1);
        for state in [ActState::Received, ActState::Queued] {
            assert_eq!(
                r.reply(MAC_A, Egress::Personal, result_msg(MAC_A, &d.id, state)),
                Ok(())
            );
        }
        r.clock.advance(Duration::from_secs(20 * 60));

        let got = r.reply(MAC_A, Egress::Personal, result_msg(MAC_A, &d.id, last));

        assert_eq!(got, Ok(()), "{last:?}");
        assert_eq!(r.results().last(), Some(&(d.id.clone(), last, None)));
        assert_eq!(r.router.drops.get(ActReplyDrop::Unknown), 0);
    }
}

#[test]
fn an_action_the_satellite_only_acknowledged_is_still_answered_hours_later() {
    let mut r = rig();
    let d = forwarded(&mut r, 1);
    assert_eq!(
        r.reply(
            MAC_A,
            Egress::Personal,
            result_msg(MAC_A, &d.id, ActState::Received)
        ),
        Ok(())
    );
    r.clock.advance(Duration::from_secs(3 * 3600));

    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &d.id, ActState::Delivered),
    );

    assert_eq!(got, Ok(()));
}

#[test]
fn an_action_forwarded_and_never_answered_is_forgotten_after_15_minutes() {
    let mut r = rig();
    let d = forwarded(&mut r, 1);
    r.clock.advance(Duration::from_secs(14 * 60));
    let early = forwarded(&mut r, 2);
    assert_eq!(r.router.outstanding(), 2);
    r.clock.advance(Duration::from_secs(2 * 60));

    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &d.id, ActState::Delivered),
    );

    assert_eq!(got, Err(ActReplyDrop::Unknown), "16 minutes, no answer");
    assert_eq!(
        r.reply(
            MAC_A,
            Egress::Personal,
            result_msg(MAC_A, &early.id, ActState::Delivered)
        ),
        Ok(()),
        "2 minutes, no answer yet: still outstanding"
    );
}

#[test]
fn an_action_with_its_last_word_is_forgotten_ten_minutes_after_it() {
    let mut r = rig();
    let d = forwarded(&mut r, 1);
    assert_eq!(
        r.reply(
            MAC_A,
            Egress::Personal,
            result_msg(MAC_A, &d.id, ActState::Delivered)
        ),
        Ok(())
    );
    r.clock.advance(Duration::from_secs(9 * 60));
    assert_eq!(
        r.reply(
            MAC_A,
            Egress::Personal,
            result_msg(MAC_A, &d.id, ActState::Delivered)
        ),
        Ok(()),
        "9 minutes after its last word, still remembered"
    );

    r.clock.advance(Duration::from_secs(11 * 60));
    let got = r.reply(
        MAC_A,
        Egress::Personal,
        result_msg(MAC_A, &d.id, ActState::Delivered),
    );

    assert_eq!(got, Err(ActReplyDrop::Unknown));
}

// ── a work host is never asked ───────────────────────────────────────────────

fn unavailable_to_device(r: &Rig) -> Vec<(String, HostUnavailableReason)> {
    r.hub
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|(d, _)| d == DEVICE)
        .filter_map(|(_, m)| match m {
            ServerMsg::HostUnavailable { host, reason } => Some((host.clone(), *reason)),
            _ => None,
        })
        .collect()
}

#[test]
fn the_router_sends_an_action_to_a_personal_host_and_never_to_a_work_or_absent_one() {
    let mut r = rig();
    let msg = r.send(1, "hello").sign(&r.key);

    assert_eq!(
        r.hub
            .router()
            .send_act(WORK, "r1".into(), DEVICE, msg.clone()),
        Err(HostUnavailableReason::EgressMetadata)
    );
    assert_eq!(
        r.hub
            .router()
            .send_act("mac-nowhere", "r2".into(), DEVICE, msg.clone()),
        Err(HostUnavailableReason::NotConnected)
    );
    let [a, b, work] = r.drain_all();
    assert!(a.acts.is_empty() && b.acts.is_empty());
    assert!(
        work.acts.is_empty() && work.servers.is_empty() && work.other == 0,
        "nothing reached the work host's channel"
    );

    assert_eq!(
        r.hub.router().send_act(MAC_A, "r3".into(), DEVICE, msg),
        Ok(())
    );
    let [a, _, _] = r.drain_all();
    assert_eq!(a.acts.len(), 1);
}

#[test]
fn a_status_read_for_a_work_host_is_told_egress_metadata_asks_nobody_and_spends_no_budget() {
    let mut r = rig();

    for _ in 0..6 {
        r.status(WORK, vec![id(1)]);
    }

    assert_eq!(
        unavailable_to_device(&r),
        vec![(WORK.to_string(), HostUnavailableReason::EgressMetadata); 6],
        "every read is told, even past the status burst of five (none spent it)"
    );
    let [a, b, work] = r.drain_all();
    assert!(a.acts.is_empty() && b.acts.is_empty());
    assert!(work.acts.is_empty() && work.servers.is_empty() && work.other == 0);
    // The status budget is whole: five reads of a personal host still go.
    for _ in 0..5 {
        r.status(MAC_A, vec![id(2)]);
    }
    assert_eq!(r.acts_forwarded(), 5);
}

#[test]
fn a_status_read_for_a_host_that_is_not_connected_is_told_not_connected_and_leaves_nothing_behind()
{
    let mut r = rig();

    for _ in 0..6 {
        r.status("mac-nowhere", vec![id(1)]);
    }

    assert_eq!(
        unavailable_to_device(&r),
        vec![
            (
                "mac-nowhere".to_string(),
                HostUnavailableReason::NotConnected
            );
            6
        ]
    );
    assert_eq!(r.acts_forwarded(), 0);
    for _ in 0..5 {
        r.status(MAC_A, vec![id(2)]);
    }
    assert_eq!(r.acts_forwarded(), 5, "no budget was spent");

    // A satellite of that name connects later and says `unknown`: nobody was
    // asked, so nothing is owed to the device.
    let got = r.reply(
        "mac-nowhere",
        Egress::Personal,
        result_msg("mac-nowhere", &id(1), ActState::Unknown),
    );
    assert_eq!(got, Err(ActReplyDrop::Unknown));
    assert!(r.results().is_empty());
}

// ── answers ───────────────────────────────────────────────────────────────────

#[test]
fn a_well_formed_answer_is_forwarded_once_to_the_host_it_names() {
    let mut r = rig();
    let d = r.answer(1, Some("toolu_q1"), "t4");

    r.go(&d);

    assert!(r.results().is_empty(), "nothing refused");
    let [a, b, w] = r.drain_all();
    assert_eq!(a.acts.len(), 1);
    assert!(matches!(a.acts[0].1, ClientMsg::DeviceActAnswer { .. }));
    assert_eq!((b.acts.len(), w.acts.len()), (0, 0));
}

#[test]
fn an_answer_whose_tool_use_id_or_turn_id_holds_a_control_character_is_refused_malformed_and_forwarded_nowhere(
) {
    for control in ["\n", "\r", "\t", "\u{7}", "\u{1b}", "\u{7f}"] {
        let mut r = rig();
        let bad_tool = r.answer(1, Some(&format!("toolu{control}q1")), "t4");
        r.clock.advance(Duration::from_secs(3));
        let bad_turn = r.answer(2, Some("toolu_q1"), &format!("t{control}4"));
        r.clock.advance(Duration::from_secs(3));
        let bad_turn_no_tool = r.answer(3, None, &format!("{control}t4"));

        for d in [&bad_tool, &bad_turn, &bad_turn_no_tool] {
            r.go(d);
        }

        assert_eq!(
            r.results(),
            vec![
                refused(&bad_tool, ActRefusal::Malformed),
                refused(&bad_turn, ActRefusal::Malformed),
                refused(&bad_turn_no_tool, ActRefusal::Malformed),
            ],
            "{control:?}: refused though the signatures are good"
        );
        assert_eq!(r.acts_forwarded(), 0, "{control:?}");
    }
}

#[test]
fn an_answer_spends_the_message_allowance_and_a_stop_does_not() {
    // Answer, then a send within 2 s.
    let mut r = rig();
    r.go(&r.answer(1, Some("toolu_q1"), "t4"));
    let send = r.send(2, "hello");
    r.go(&send);
    assert_eq!(r.results(), vec![refused(&send, ActRefusal::RateLimited)]);
    assert_eq!(r.acts_forwarded(), 1);

    // Send, then an answer within 2 s.
    let mut r = rig();
    r.go(&r.send(1, "hello"));
    let answer = r.answer(2, Some("toolu_q1"), "t4");
    r.go(&answer);
    assert_eq!(r.results(), vec![refused(&answer, ActRefusal::RateLimited)]);
    assert_eq!(r.acts_forwarded(), 1);

    // A stop is not charged: it goes right after an answer, and an answer
    // right after a stop.
    let mut r = rig();
    r.go(&r.answer(1, Some("toolu_q1"), "t4"));
    r.go(&r.stop(2));
    assert!(r.results().is_empty());
    assert_eq!(r.acts_forwarded(), 2, "the answer and the stop went");
    let mut r = rig();
    r.go(&r.stop(1));
    r.go(&r.answer(2, Some("toolu_q1"), "t4"));
    assert!(r.results().is_empty());
    assert_eq!(r.acts_forwarded(), 2, "the stop and the answer went");
}

// ── what the primary tells the device of an answer's who and what ───────────

const GH: &str = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";

fn answer_result(
    host: &str,
    action_id: &str,
    state: ActState,
    by: &str,
    choice: &str,
) -> ServerMsg {
    ServerMsg::DeviceActResult {
        action_id: action_id.into(),
        host: host.into(),
        state,
        reason: None,
        at_ms: 1,
        server_time_ms: 2,
        by: Some(by.into()),
        choice: Some(choice.into()),
        revision: None,
        run_id: None,
        tag: None,
    }
}

fn who_and_what(r: &Rig) -> Vec<(Option<String>, Option<String>)> {
    r.hub
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(_, m)| match m {
            ServerMsg::DeviceActResult { by, choice, .. } => Some((by.clone(), choice.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_satellites_who_and_what_reach_the_device_with_secrets_removed_and_capped_by_the_primary() {
    for state in [ActState::Answered, ActState::AnsweredElsewhere] {
        let mut r = rig();
        r.clock.advance(Duration::from_millis(2_100));
        let d = r.answer(1, Some("toolu_q1"), "t4");
        r.go(&d);
        r.drain_all();

        let got = r.reply(
            MAC_A,
            Egress::Personal,
            answer_result(
                MAC_A,
                &d.id,
                state,
                &format!("Phone {GH}"),
                &format!("{GH} {}", "x".repeat(600)),
            ),
        );

        assert_eq!(got, Ok(()));
        let told = who_and_what(&r);
        let (by, choice) = told[0].clone();
        let (by, choice) = (by.unwrap(), choice.unwrap());
        assert!(!by.contains(GH), "{state:?}: {by}");
        assert!(!choice.contains(GH), "{state:?}: {choice}");
        assert!(by.starts_with("Phone "), "the rest of the name stays: {by}");
        assert!(choice.len() <= 200, "{state:?}: capped, {}", choice.len());
    }
}

#[test]
fn a_who_and_what_on_any_other_state_is_not_passed_on() {
    let mut r = rig();
    let d = forwarded(&mut r, 1);

    r.reply(
        MAC_A,
        Egress::Personal,
        answer_result(MAC_A, &d.id, ActState::Queued, "Rivera iPhone", "SQLite"),
    )
    .unwrap();

    assert_eq!(who_and_what(&r), vec![(None, None)]);
}

#[test]
fn an_ordinary_who_and_what_reach_the_device_as_they_are() {
    let mut r = rig();
    r.clock.advance(Duration::from_millis(2_100));
    let d = r.answer(1, Some("toolu_q1"), "t4");
    r.go(&d);
    r.drain_all();

    r.reply(
        MAC_A,
        Egress::Personal,
        answer_result(MAC_A, &d.id, ActState::Answered, "Rivera iPhone", "SQLite"),
    )
    .unwrap();

    assert_eq!(
        who_and_what(&r),
        vec![(Some("Rivera iPhone".into()), Some("SQLite".into()))]
    );
}

// ── pictures: decoded to be checked, forwarded as they came, never kept ─────

mod pictures {
    use super::*;
    use crate::ipc::act::images::{DeviceActImage, ImageMediaType, ImageSource};
    use base64::engine::general_purpose::STANDARD;

    /// A 1 x 1 PNG header padded to `len` bytes.
    fn png(len: usize) -> Vec<u8> {
        let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13];
        v.extend_from_slice(b"IHDR");
        v.extend_from_slice(&[0, 0, 0, 1, 0, 0, 0, 1, 8, 2, 0, 0, 0]);
        let crc = crate::ipc::act::images::crc32(&v[12..]);
        v.extend_from_slice(&crc.to_be_bytes());
        v.resize(len, 0x5A);
        v
    }

    /// A send of `bytes` as one PNG, signed as `send_images` from the contract.
    fn picture_send(r: &Rig, n: u32, bytes: &[u8]) -> ClientMsg {
        let text = "look";
        let body = format!(
            "nostromo-act-send-images/1\n1\nimage/png\tphoto\t{}\t{}\n{text}",
            bytes.len(),
            URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
        );
        let created = r.clock.wall_ms();
        let signed = canonical("send_images", DEVICE, MAC_A, TAG, &id(n), created, &body);
        ClientMsg::DeviceActSend {
            host: MAC_A.into(),
            tag: TAG.into(),
            text: text.into(),
            images: vec![DeviceActImage {
                media_type: ImageMediaType::Png,
                source: ImageSource::Photo,
                data: STANDARD.encode(bytes),
            }],
            proof: ActProof {
                action_id: id(n),
                created_at_ms: created,
                sig: r.key.sign(&signed),
            },
        }
    }

    #[test]
    fn a_picture_send_is_forwarded_once_as_it_came_and_nothing_of_it_is_kept() {
        let mut r = rig();
        let bytes = png(300_000);
        let msg = picture_send(&r, 1, &bytes);

        r.router.handle(&r.hub, DEVICE, &msg);

        assert_eq!(r.results(), vec![], "forwarded, not refused");
        let [a, b, w] = r.drain_all();
        assert_eq!(a.acts.len(), 1);
        assert_eq!(a.acts[0].0, DEVICE);
        assert_eq!(
            serde_json::to_value(&a.acts[0].1).unwrap(),
            serde_json::to_value(&msg).unwrap(),
            "the frame goes on exactly as the phone sent it"
        );
        assert!(b.acts.is_empty() && w.acts.is_empty());
        assert_eq!(r.router.outstanding(), 1);

        // Sent again: forwarded again as it is, and still one outstanding id.
        r.router.handle(&r.hub, DEVICE, &msg);
        let [a, _, _] = r.drain_all();
        assert_eq!(a.acts.len(), 1);
        assert_eq!(r.router.outstanding(), 1);

        // Nothing the primary wrote holds the picture.
        let b64 = STANDARD.encode(&bytes);
        let window = &b64[b64.len() / 2..b64.len() / 2 + 40];
        let log = std::fs::read_to_string(r._dir.path().join("device-activity.jsonl"))
            .unwrap_or_default();
        assert!(!log.contains(window));
    }

    #[test]
    fn a_refused_picture_send_is_told_its_code_and_forwarded_nowhere() {
        let mut r = rig();
        let mut msg = picture_send(&r, 2, &png(100));
        if let ClientMsg::DeviceActSend { images, .. } = &mut msg {
            let one = images[0].clone();
            images.extend([one.clone(), one.clone(), one]);
        }
        r.router.handle(&r.hub, DEVICE, &msg);
        assert_eq!(
            r.results(),
            vec![(id(2), ActState::Refused, Some(ActRefusal::TooManyImages))]
        );
        assert_eq!(r.acts_forwarded(), 0);
        assert_eq!(r.router.outstanding(), 0);
    }

    // ── a resend carries the pictures again: it is bounded and it spends ────

    /// A picture of about 1 MB (under the 1 MiB limit for one picture).
    const ONE_MB: usize = 1_000_000;

    /// Let the message allowance refill (one new send every 2 seconds).
    fn refill(r: &Rig) {
        r.clock.advance(Duration::from_secs(3));
    }

    fn refused_rate_limited(n: u32) -> Vec<Answer> {
        vec![(id(n), ActState::Refused, Some(ActRefusal::RateLimited))]
    }

    #[test]
    fn a_picture_send_is_forwarded_again_twice_and_the_third_resend_is_refused_rate_limited() {
        let mut r = rig();
        let msg = picture_send(&r, 1, &png(ONE_MB));
        r.router.handle(&r.hub, DEVICE, &msg);
        assert_eq!(r.acts_forwarded(), 1, "the send itself");

        for resend in 1..=2 {
            r.router.handle(&r.hub, DEVICE, &msg);
            assert_eq!(r.acts_forwarded(), 1, "resend {resend} is forwarded");
            assert_eq!(r.results(), vec![], "resend {resend} is not refused");
        }

        r.router.handle(&r.hub, DEVICE, &msg);
        assert_eq!(r.acts_forwarded(), 0, "the third resend is not forwarded");
        assert_eq!(r.results(), refused_rate_limited(1));
    }

    #[test]
    fn one_picture_send_is_forwarded_at_most_three_times_however_often_it_is_sent() {
        let mut r = rig();
        let msg = picture_send(&r, 1, &png(ONE_MB));
        let mut forwarded = 0;
        for _ in 0..8 {
            r.router.handle(&r.hub, DEVICE, &msg);
            forwarded += r.acts_forwarded();
        }
        assert_eq!(forwarded, 3, "the send and two resends, never more");
    }

    #[test]
    fn each_forwarded_resend_of_a_picture_spends_its_bytes() {
        // 6 MiB a minute. One 1 MB picture sent and resent twice spends 3 MB;
        // three more of 1 MB fit (6 MB), the fourth (7 MB) does not. If a
        // resend were free, five more would fit.
        let mut r = rig();
        let first = picture_send(&r, 1, &png(ONE_MB));
        r.router.handle(&r.hub, DEVICE, &first);
        r.router.handle(&r.hub, DEVICE, &first);
        r.router.handle(&r.hub, DEVICE, &first);
        assert_eq!(r.acts_forwarded(), 3);

        for n in 2..=4 {
            refill(&r);
            r.router
                .handle(&r.hub, DEVICE, &picture_send(&r, n, &png(ONE_MB)));
            assert_eq!(r.results(), vec![], "picture {n} still fits");
            assert_eq!(r.acts_forwarded(), 1);
        }
        refill(&r);
        r.router
            .handle(&r.hub, DEVICE, &picture_send(&r, 5, &png(ONE_MB)));
        assert_eq!(r.results(), refused_rate_limited(5));
        assert_eq!(r.acts_forwarded(), 0);
    }

    /// Six 1 MB pictures from the device (6 MB of the 6 MiB a minute spent);
    /// the n-th has action id `id(n)`.
    fn spend_the_minute(r: &mut Rig) -> Vec<ClientMsg> {
        let mut sent = Vec::new();
        for n in 1..=6 {
            refill(r);
            let msg = picture_send(r, n, &png(ONE_MB));
            r.router.handle(&r.hub, DEVICE, &msg);
            sent.push(msg);
        }
        assert_eq!(r.results(), vec![], "all six fit");
        assert_eq!(r.acts_forwarded(), 6);
        sent
    }

    #[test]
    fn past_the_byte_allowance_a_resend_answers_the_state_the_host_reported_and_is_not_forwarded() {
        let mut r = rig();
        let sent = spend_the_minute(&mut r);
        r.reply(
            MAC_A,
            Egress::Personal,
            result_msg(MAC_A, &id(1), ActState::Queued),
        )
        .unwrap();
        let told = r.results().len();

        r.router.handle(&r.hub, DEVICE, &sent[0]);

        assert_eq!(r.acts_forwarded(), 0, "not forwarded: it would spend bytes");
        let results = r.results();
        assert_eq!(results.len(), told + 1, "the device is answered");
        assert_eq!(
            results.last(),
            Some(&(id(1), ActState::Queued, None)),
            "with the state the host reported"
        );
    }

    #[test]
    fn past_the_byte_allowance_a_resend_the_host_never_answered_is_refused_rate_limited() {
        let mut r = rig();
        let sent = spend_the_minute(&mut r);

        r.router.handle(&r.hub, DEVICE, &sent[1]);

        assert_eq!(r.acts_forwarded(), 0);
        assert_eq!(r.results(), refused_rate_limited(2));
    }

    #[test]
    fn a_text_send_may_still_be_sent_again_up_to_the_text_limit() {
        use crate::ipc::act::ACT_MAX_RESENDS;
        let mut r = rig();
        let d = r.send(1, "hello");
        r.go(&d);
        assert_eq!(r.acts_forwarded(), 1);
        for resend in 1..=ACT_MAX_RESENDS {
            r.go(&d);
            assert_eq!(r.acts_forwarded(), 1, "resend {resend} is forwarded");
        }
        r.go(&d);
        assert_eq!(r.acts_forwarded(), 0, "past the limit it is not");
        assert_eq!(r.results(), refused_rate_limited(1));
    }

    // ── pictures come from an iPhone or an iPad ─────────────────────────────

    fn set_kind(r: &Rig, kind: Option<crate::ipc::devices::DeviceKind>) {
        *r.hub.kind.lock().unwrap() = kind;
    }

    #[test]
    fn a_device_that_is_not_a_phone_is_refused_not_act_for_a_picture_and_forwarded_nowhere() {
        let mut r = rig();
        set_kind(&r, Some(crate::ipc::devices::DeviceKind::Satellite));
        r.router
            .handle(&r.hub, DEVICE, &picture_send(&r, 1, &png(300)));
        assert_eq!(
            r.results(),
            vec![(id(1), ActState::Refused, Some(ActRefusal::NotAct))]
        );
        assert_eq!(r.acts_forwarded(), 0);
        assert_eq!(r.router.outstanding(), 0);
    }

    #[test]
    fn a_device_of_unknown_kind_is_refused_not_act_for_a_picture() {
        let mut r = rig();
        set_kind(&r, None);
        r.router
            .handle(&r.hub, DEVICE, &picture_send(&r, 1, &png(300)));
        assert_eq!(
            r.results(),
            vec![(id(1), ActState::Refused, Some(ActRefusal::NotAct))]
        );
        assert_eq!(r.acts_forwarded(), 0);
    }

    #[test]
    fn a_device_that_is_not_a_phone_may_still_send_text() {
        let mut r = rig();
        set_kind(&r, Some(crate::ipc::devices::DeviceKind::Satellite));
        let d = r.send(1, "just words");
        r.go(&d);
        assert_eq!(r.results(), vec![]);
        assert_eq!(r.acts_forwarded(), 1);
    }

    #[test]
    fn an_ipad_may_send_a_picture() {
        let mut r = rig();
        set_kind(&r, Some(crate::ipc::devices::DeviceKind::Ipad));
        r.router
            .handle(&r.hub, DEVICE, &picture_send(&r, 1, &png(300)));
        assert_eq!(r.results(), vec![]);
        assert_eq!(r.acts_forwarded(), 1);
    }
}

// ── a watch's Allow only for a card this primary passed through the wrist rule ──

mod wrist_gate {
    use super::*;
    use crate::ipc::devices::DeviceKind;

    const CARD: &str = "cccccccccccccccccccccccccccccccccccccccccc0";
    const DIGEST: &str = "ddddddddddddddddddddddddddddddddddddddddddd";

    fn as_a(r: &Rig, kind: DeviceKind) {
        *r.hub.kind.lock().unwrap() = Some(kind);
    }

    fn note_pass(r: &Rig, host: &str, card: &str, digest: &str) {
        r.hub.wrist_passes.lock().unwrap().insert((
            DEVICE.to_string(),
            host.to_string(),
            card.to_string(),
            digest.to_string(),
        ));
    }

    fn forget_passes(r: &Rig) {
        r.hub.wrist_passes.lock().unwrap().clear();
    }

    fn allow(r: &Rig, n: u32) -> Draft {
        Draft::approve(
            r.clock.wall_ms(),
            n,
            CARD,
            DIGEST,
            DeviceApproveAnswer::AllowOnce,
        )
    }

    fn deny(r: &Rig, n: u32) -> Draft {
        Draft::approve(
            r.clock.wall_ms(),
            n,
            CARD,
            DIGEST,
            DeviceApproveAnswer::Deny,
        )
    }

    #[test]
    fn a_watchs_allow_for_a_card_it_was_not_passed_is_refused_deny_only_and_the_host_hears_nothing()
    {
        let mut r = rig();
        as_a(&r, DeviceKind::Watch);
        let d = allow(&r, 1);
        r.go(&d);
        assert_refused(&mut r, &d, ActRefusal::DenyOnly);
        assert_eq!(r.router.outstanding(), 0, "nothing is outstanding");
    }

    #[test]
    fn a_watchs_allow_for_a_card_it_was_passed_is_forwarded_to_the_host_it_names() {
        let mut r = rig();
        as_a(&r, DeviceKind::Watch);
        note_pass(&r, MAC_A, CARD, DIGEST);
        let d = allow(&r, 1);
        r.go(&d);
        assert_eq!(r.results(), vec![]);
        let [a, b, work] = r.drain_all();
        assert_eq!(a.acts.len(), 1, "forwarded to the host it names");
        assert_eq!(b.acts.len() + work.acts.len(), 0);
    }

    #[test]
    fn a_pass_for_another_digest_card_host_or_device_does_not_open_the_allow() {
        let (other_digest, other_card) = ("e".repeat(43), "f".repeat(43));
        for (name, device, host, card, digest) in [
            ("another digest", DEVICE, MAC_A, CARD, other_digest.as_str()),
            ("another card", DEVICE, MAC_A, other_card.as_str(), DIGEST),
            ("another host", DEVICE, MAC_B, CARD, DIGEST),
            ("another device", "dev-2", MAC_A, CARD, DIGEST),
        ] {
            let mut r = rig();
            as_a(&r, DeviceKind::Watch);
            r.hub.wrist_passes.lock().unwrap().insert((
                device.to_string(),
                host.to_string(),
                card.to_string(),
                digest.to_string(),
            ));
            let d = allow(&r, 1);
            r.go(&d);
            assert_eq!(
                r.results(),
                vec![refused(&d, ActRefusal::DenyOnly)],
                "{name}"
            );
            assert_eq!(r.acts_forwarded(), 0, "{name}");
        }
    }

    #[test]
    fn a_watchs_deny_needs_no_pass_and_is_forwarded() {
        let mut r = rig();
        as_a(&r, DeviceKind::Watch);
        let d = deny(&r, 1);
        r.go(&d);
        assert_eq!(r.results(), vec![]);
        assert_eq!(r.acts_forwarded(), 1);
    }

    #[test]
    fn a_phones_allow_needs_no_pass_and_is_forwarded() {
        for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
            let mut r = rig();
            as_a(&r, kind);
            let d = allow(&r, 1);
            r.go(&d);
            assert_eq!(r.results(), vec![], "{kind:?}");
            assert_eq!(r.acts_forwarded(), 1, "{kind:?}");
        }
    }

    #[test]
    fn a_refused_watch_allow_stays_refused_with_the_same_reason_when_sent_again_after_the_pass() {
        let mut r = rig();
        as_a(&r, DeviceKind::Watch);
        let d = allow(&r, 1);
        r.go(&d);
        assert_refused(&mut r, &d, ActRefusal::DenyOnly);
        note_pass(&r, MAC_A, CARD, DIGEST);
        r.go(&d);
        assert_eq!(
            r.results(),
            vec![refused(&d, ActRefusal::DenyOnly); 2],
            "told refused, for the same reason, again"
        );
        assert_eq!(r.acts_forwarded(), 0, "never forwarded");
        // A fresh signed answer for the same card is a new action: taken now.
        let again = allow(&r, 2);
        r.go(&again);
        assert_eq!(r.acts_forwarded(), 1);
    }

    #[test]
    fn a_watch_allow_that_was_forwarded_is_forwarded_again_when_re_sent_whatever_the_pass() {
        let mut r = rig();
        as_a(&r, DeviceKind::Watch);
        note_pass(&r, MAC_A, CARD, DIGEST);
        let d = allow(&r, 1);
        r.go(&d);
        assert_eq!(r.acts_forwarded(), 1);
        forget_passes(&r);
        r.go(&d);
        assert_eq!(r.results(), vec![]);
        assert_eq!(r.acts_forwarded(), 1, "a re-send is forwarded as before");
    }

    #[test]
    fn a_watch_allow_with_a_bad_signature_is_bad_proof_not_deny_only() {
        let mut r = rig();
        as_a(&r, DeviceKind::Watch);
        let d = allow(&r, 1);
        let other = TestKey::new();
        r.go_signed_by(&d, &other);
        assert_refused(&mut r, &d, ActRefusal::BadProof);
    }
}

mod decide_tests {
    use super::*;

    const REQUEST: &str = "11111111-1111-4111-8111-111111111111";
    const DIGEST: &str = "ddddddddddddddddddddddddddddddddddddddddddd";

    fn decide(r: &Rig, n: u32) -> Draft {
        Draft::decide(
            r.clock.wall_ms(),
            n,
            REQUEST,
            DIGEST,
            DeviceDecisionAnswer::Choice {
                choice_id: "a".into(),
            },
        )
    }

    #[test]
    fn a_decide_for_a_personal_host_is_forwarded_as_it_came() {
        let mut r = rig();
        let d = decide(&r, 1);
        r.go(&d);
        assert_eq!(r.results(), vec![]);
        let [a, b, work] = r.drain_all();
        assert_eq!(a.acts.len(), 1, "forwarded to the host it names");
        assert!(matches!(a.acts[0].1, ClientMsg::DeviceActDecide { .. }));
        assert_eq!(b.acts.len() + work.acts.len(), 0);
    }

    /// The primary's own sessions are not a host in its table: a decide for one
    /// is refused `host_unreachable` here (answering them is a later slice).
    #[test]
    fn a_decide_for_the_primarys_own_session_is_refused_host_unreachable() {
        let mut r = rig();
        let d = decide(&r, 1).addressed_to("mac-primary");
        r.go(&d);
        assert_refused(&mut r, &d, ActRefusal::HostUnreachable);
    }

    #[test]
    fn a_decide_for_a_work_host_is_forwarded_to_it_as_it_came() {
        let mut r = rig();
        let d = decide(&r, 1).addressed_to(WORK);
        r.go(&d);
        assert_eq!(r.results(), vec![], "the device is told nothing yet");
        let [a, b, work] = r.drain_all();
        assert_eq!(work.acts.len(), 1, "forwarded to the work host it names");
        assert_eq!(work.acts[0].0, DEVICE);
        assert!(matches!(work.acts[0].1, ClientMsg::DeviceActDecide { .. }));
        assert_eq!(a.acts.len() + b.acts.len(), 0, "and to nobody else");
        assert!(work.servers.is_empty() && work.other == 0);
    }

    #[test]
    fn a_decide_for_a_work_host_that_has_not_accepted_the_device_is_refused_not_accepted() {
        let mut r = rig();
        r.hub
            .accepts
            .lock()
            .unwrap()
            .remove(&(WORK.to_string(), DEVICE.to_string()));
        let d = decide(&r, 1).addressed_to(WORK);
        r.go(&d);
        assert_eq!(r.results(), vec![refused(&d, ActRefusal::NotAccepted)]);
        let [_, _, work] = r.drain_all();
        assert!(work.acts.is_empty() && work.servers.is_empty() && work.other == 0);
    }

    #[test]
    fn a_decide_for_an_absent_host_is_still_refused_host_unreachable() {
        let mut r = rig();
        let d = decide(&r, 1).addressed_to("mac-nowhere");
        r.go(&d);
        assert_refused(&mut r, &d, ActRefusal::HostUnreachable);
    }

    /// A decide for the work host, forwarded and drained: its id is outstanding.
    fn forwarded_to_work(r: &mut Rig, n: u32) -> Draft {
        let d = decide(r, n).addressed_to(WORK);
        r.go(&d);
        r.drain_all();
        d
    }

    fn told_of(r: &Rig) -> Vec<(ActState, Option<String>, Option<String>)> {
        r.hub
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(_, m)| match m {
                ServerMsg::DeviceActResult {
                    state, by, choice, ..
                } => Some((*state, by.clone(), choice.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_work_hosts_result_for_its_outstanding_decide_reaches_the_device_with_by_and_choice_redacted(
    ) {
        let mut r = rig();
        let d = forwarded_to_work(&mut r, 1);

        let got = r.reply(
            WORK,
            Egress::Work,
            answer_result(
                WORK,
                &d.id,
                ActState::Answered,
                &format!("Phone {GH}"),
                &format!("{GH} {}", "x".repeat(600)),
            ),
        );

        assert_eq!(got, Ok(()));
        let told = told_of(&r);
        assert_eq!(told.len(), 1);
        let (state, by, choice) = told[0].clone();
        assert_eq!(state, ActState::Answered);
        let (by, choice) = (by.unwrap(), choice.unwrap());
        assert!(!by.contains(GH), "{by}");
        assert!(!choice.contains(GH), "{choice}");
        assert!(by.starts_with("Phone "), "the rest of the name stays: {by}");
        assert!(choice.len() <= 200, "capped, {}", choice.len());
        assert_eq!(r.router.drops.get(ActReplyDrop::WorkHost), 0);
    }

    #[test]
    fn a_work_hosts_progress_and_refusals_for_its_decide_reach_the_device_without_who_or_what() {
        let mut r = rig();
        let d = forwarded_to_work(&mut r, 1);
        for state in [ActState::Received, ActState::Refused] {
            let got = r.reply(
                WORK,
                Egress::Work,
                answer_result(WORK, &d.id, state, "Rivera iPhone", "a"),
            );
            assert_eq!(got, Ok(()), "{state:?}");
        }
        assert_eq!(
            told_of(&r),
            vec![
                (ActState::Received, None, None),
                (ActState::Refused, None, None)
            ]
        );
    }

    #[test]
    fn a_work_hosts_word_on_anything_but_its_own_outstanding_decide_is_dropped() {
        let mut r = rig();
        // A send forwarded to a personal host, a status read asked of one, and a
        // decide forwarded to another personal host: none is the work host's.
        r.clock.advance(Duration::from_millis(2_100));
        let sent = r.send(1, "hello");
        r.go(&sent);
        r.status(MAC_B, vec![id(9)]);
        let decided = decide(&r, 2);
        r.go(&decided);
        r.drain_all();

        for (what, ask) in [
            ("a send's id", sent.id.clone()),
            ("a status read's id", id(9)),
            ("a decide forwarded to another host", decided.id.clone()),
            ("an id nobody asked about", id(77)),
        ] {
            let got = r.reply(
                WORK,
                Egress::Work,
                answer_result(WORK, &ask, ActState::Answered, "Rivera iPhone", "a"),
            );
            assert_eq!(got, Err(ActReplyDrop::WorkHost), "{what}");
        }
        assert!(told_of(&r).is_empty(), "nothing reached the device");
        assert_eq!(r.router.drops.get(ActReplyDrop::WorkHost), 4);

        // The personal hosts' own outstanding actions were left as they were.
        assert_eq!(
            r.reply(
                MAC_A,
                Egress::Personal,
                result_msg(MAC_A, &sent.id, ActState::Delivered)
            ),
            Ok(())
        );
        assert_eq!(
            r.reply(
                MAC_B,
                Egress::Personal,
                result_msg(MAC_B, &id(9), ActState::Unknown)
            ),
            Ok(()),
            "the status read is still answered by the host it was asked of"
        );
        assert_eq!(
            r.reply(
                MAC_A,
                Egress::Personal,
                result_msg(MAC_A, &decided.id, ActState::Received)
            ),
            Ok(())
        );
    }

    #[test]
    fn a_work_hosts_non_result_and_unknown_state_and_wrong_host_field_are_dropped() {
        let mut r = rig();
        let d = forwarded_to_work(&mut r, 1);

        let audit = ServerMsg::DeviceActAudit {
            device_id: DEVICE.into(),
            tag: TAG.into(),
            kind: ActKind::Decide,
            action_id: d.id.clone(),
            reason: ActRefusal::DecisionsOff,
            at_ms: 1,
        };
        assert_eq!(
            r.reply(WORK, Egress::Work, audit),
            Err(ActReplyDrop::WorkHost)
        );
        assert_eq!(
            r.reply(WORK, Egress::Work, ServerMsg::Pong),
            Err(ActReplyDrop::WorkHost)
        );
        assert_eq!(
            r.reply(
                WORK,
                Egress::Work,
                result_msg(WORK, &d.id, ActState::Unknown)
            ),
            Err(ActReplyDrop::WorkHost),
            "a work host is never asked where an action stands"
        );
        assert_eq!(
            r.reply(
                WORK,
                Egress::Work,
                result_msg(MAC_A, &d.id, ActState::Answered)
            ),
            Err(ActReplyDrop::WrongHostField)
        );
        assert!(told_of(&r).is_empty());
        // The real word still gets through afterwards.
        assert_eq!(
            r.reply(
                WORK,
                Egress::Work,
                result_msg(WORK, &d.id, ActState::Received)
            ),
            Ok(())
        );
    }

    #[test]
    fn a_work_hosts_result_goes_only_to_the_device_that_asked() {
        let mut r = rig();
        let d = forwarded_to_work(&mut r, 1);
        r.reply(
            WORK,
            Egress::Work,
            result_msg(WORK, &d.id, ActState::Received),
        )
        .unwrap();
        let sent = r.hub.sent.lock().unwrap();
        assert!(sent.iter().all(|(dev, _)| dev == DEVICE));
        assert_eq!(sent.len(), 1);
    }

    /// The other kinds, for a work host: refused `egress_metadata` (the same
    /// reason as before, so the phone's story for them is unchanged) and the
    /// host is sent nothing.
    #[test]
    fn every_other_kind_for_a_work_host_is_still_refused_egress_metadata_and_the_host_hears_nothing(
    ) {
        for name in ["send", "stop", "answer", "approve"] {
            let mut r = rig();
            let now = r.clock.wall_ms();
            let d = match name {
                "send" => r.send(1, "hello"),
                "stop" => r.stop(2),
                "answer" => r.answer(3, Some("toolu_1"), "turn-1"),
                _ => Draft::approve(now, 4, "card-1", DIGEST, DeviceApproveAnswer::AllowOnce),
            }
            .addressed_to(WORK);
            r.go(&d);
            assert_eq!(
                r.results(),
                vec![refused(&d, ActRefusal::EgressMetadata)],
                "{name}"
            );
            let [a, b, work] = r.drain_all();
            assert!(
                a.acts.is_empty() && b.acts.is_empty(),
                "{name}: nobody else was asked"
            );
            assert!(
                work.acts.is_empty() && work.servers.is_empty() && work.other == 0,
                "{name}: no action and no audit notice reached the work host"
            );
        }
    }

    #[test]
    fn the_router_sends_a_work_host_a_decide_and_nothing_else() {
        let mut r = rig();
        let build = crate::ipc::client_build::ClientBuild {
            commit: "abc1234".into(),
            date: "2026-12-10".into(),
            dirty: false,
        };
        let now = r.clock.wall_ms();
        let for_work = |r: &Rig, d: Draft| d.addressed_to(WORK).sign(&r.key);
        let others = [
            ("send", for_work(&r, r.send(1, "hello"))),
            ("stop", for_work(&r, r.stop(2))),
            (
                "answer",
                for_work(&r, r.answer(3, Some("toolu_1"), "turn-1")),
            ),
            (
                "approve",
                for_work(
                    &r,
                    Draft::approve(now, 4, "card-1", DIGEST, DeviceApproveAnswer::AllowOnce),
                ),
            ),
            (
                "status",
                ClientMsg::DeviceActStatus {
                    host: WORK.into(),
                    action_ids: vec![id(5)],
                },
            ),
        ];
        let decide_msg = for_work(&r, decide(&r, 6));
        for (name, msg) in others {
            assert_eq!(
                r.hub.router().send_act_with_build(
                    WORK,
                    "r".into(),
                    DEVICE,
                    msg,
                    Some(build.clone())
                ),
                Err(HostUnavailableReason::EgressMetadata),
                "{name}"
            );
        }
        let [_, _, work] = r.drain_all();
        assert!(
            work.acts.is_empty() && work.servers.is_empty() && work.other == 0,
            "nothing reached the work host's channel"
        );

        assert_eq!(
            r.hub.router().send_act_with_build(
                WORK,
                "r".into(),
                DEVICE,
                decide_msg,
                Some(build.clone())
            ),
            Ok(())
        );
        let [_, _, work] = r.drain_all();
        assert_eq!(work.acts.len(), 1, "a decide is sent");
        assert!(matches!(work.acts[0].1, ClientMsg::DeviceActDecide { .. }));
    }

    #[test]
    fn a_status_read_for_a_work_host_is_still_refused_with_the_host_unasked() {
        let mut r = rig();
        for _ in 0..3 {
            r.status(WORK, vec![id(1)]);
        }
        assert_eq!(
            unavailable_to_device(&r),
            vec![(WORK.to_string(), HostUnavailableReason::EgressMetadata); 3]
        );
        let [_, _, work] = r.drain_all();
        assert!(work.acts.is_empty() && work.servers.is_empty() && work.other == 0);
    }

    #[test]
    fn a_decide_for_a_host_that_has_not_accepted_the_device_is_refused_not_accepted() {
        let mut r = rig();
        r.hub
            .accepts
            .lock()
            .unwrap()
            .remove(&(MAC_A.to_string(), DEVICE.to_string()));
        let d = decide(&r, 1);
        r.go(&d);
        assert_refused(&mut r, &d, ActRefusal::NotAccepted);
    }

    #[test]
    fn a_refused_decide_stays_refused_with_the_same_reason_when_sent_again() {
        let mut r = rig();
        r.hub
            .accepts
            .lock()
            .unwrap()
            .remove(&(MAC_A.to_string(), DEVICE.to_string()));
        let d = decide(&r, 1);
        r.go(&d);
        assert_refused(&mut r, &d, ActRefusal::NotAccepted);
        // The device is accepted afterwards; the same signed answer is not taken.
        r.hub
            .accepts
            .lock()
            .unwrap()
            .insert((MAC_A.to_string(), DEVICE.to_string()));
        r.go(&d);
        assert_eq!(
            r.results(),
            vec![refused(&d, ActRefusal::NotAccepted); 2],
            "told refused, for the same reason, again"
        );
        assert_eq!(r.acts_forwarded(), 0, "never forwarded");
        // A fresh signed answer is a new action: taken now.
        let again = decide(&r, 2);
        r.go(&again);
        assert_eq!(r.acts_forwarded(), 1);
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// A decide for the primary's own session (`docs/device-decisions.md`, D2)
// ═════════════════════════════════════════════════════════════════════════════

/// A paired Act device answers a decision one of the primary's own sessions is
/// asking, with a signed `device_act_decide` addressed to the primary's own host
/// name (`Welcome.host`). The primary runs it itself, in the one gate order a
/// satellite runs; every other verb for its own name stays `host_unreachable`.
mod primary_decide_tests {
    use super::*;
    use crate::ipc::act::acceptances::Standing;
    use crate::ipc::act::decide::{
        decision_card_digest, DecisionsGate, DeviceDecide, DeviceDecideResult,
    };
    use crate::ipc::act::executor::{ActExecutor, ActTarget, CardView, HeldQuestion, StopResult};
    use crate::ipc::act::primary::LocalDecisions;
    use crate::ipc::decisions::{DecisionOutcome, DecisionRegistry};
    use crate::ipc::devices::DeviceKind;
    use crate::ipc::protocol::{DecisionChoice, DecisionResolution};
    use tokio::sync::{broadcast, oneshot};

    /// What the primary calls itself on the wire.
    const PRIMARY: &str = "mac-primary";
    /// Text that must never reach a log line.
    const PROMPT: &str = "CANARY-prompt-8841: deploy the thing?";
    const PICK: &str = "canary-choice-5512";
    const OTHER_PICK: &str = "canary-choice-7790";

    fn choices() -> Vec<DecisionChoice> {
        vec![
            DecisionChoice {
                id: PICK.into(),
                label: "CANARY-label-yes".into(),
                detail: None,
                is_default: false,
            },
            DecisionChoice {
                id: OTHER_PICK.into(),
                label: "CANARY-label-no".into(),
                detail: None,
                is_default: false,
            },
        ]
    }

    fn pick(id: &str) -> DeviceDecisionAnswer {
        DeviceDecisionAnswer::Choice {
            choice_id: id.to_string(),
        }
    }

    /// A decision one session of the primary is waiting on.
    struct Open {
        id: String,
        digest: String,
        rx: oneshot::Receiver<DecisionOutcome>,
    }

    fn open_in(registry: &Mutex<DecisionRegistry>, prompt: &str, c: Vec<DecisionChoice>) -> Open {
        let digest_of = |id: &str| decision_card_digest(id, None, prompt, None, &c);
        let (id, rx, _shown) = registry.lock().unwrap().submit(
            TAG.to_string(),
            prompt.to_string(),
            None,
            c.clone(),
            None,
        );
        Open {
            digest: digest_of(&id),
            id,
            rx,
        }
    }

    type Reply = (ActState, Option<ActRefusal>, Option<String>, Option<String>);

    fn replies_to(r: &Rig) -> Vec<Reply> {
        r.hub
            .sent
            .lock()
            .unwrap()
            .iter()
            .filter(|(d, _)| d == DEVICE)
            .filter_map(|(_, m)| match m {
                ServerMsg::DeviceActResult {
                    state,
                    reason,
                    by,
                    choice,
                    ..
                } => Some((*state, *reason, by.clone(), choice.clone())),
                _ => None,
            })
            .collect()
    }

    fn refused_with(reason: ActRefusal) -> Reply {
        (ActState::Refused, Some(reason), None, None)
    }

    fn received() -> Reply {
        (ActState::Received, None, None, None)
    }

    fn answered(choice: Option<&str>) -> Reply {
        (
            ActState::Answered,
            None,
            Some(DEVICE_NAME.into()),
            choice.map(str::to_string),
        )
    }

    /// A rig whose primary answers decisions of its own sessions.
    struct Local {
        r: Rig,
        registry: Arc<Mutex<DecisionRegistry>>,
        gate: Arc<Mutex<DecisionsGate>>,
        events: broadcast::Receiver<ServerMsg>,
    }

    fn local() -> Local {
        let r = rig();
        let registry = Arc::new(Mutex::new(DecisionRegistry::new()));
        let (tx, events) = broadcast::channel(64);
        registry.lock().unwrap().configure_broadcast(tx);
        let gate = Arc::new(Mutex::new(DecisionsGate::Open));
        let g = Arc::clone(&gate);
        r.router.install_local_decisions(LocalDecisions {
            host: PRIMARY.into(),
            registry: Arc::clone(&registry),
            gate: Arc::new(move |_tag: &str| *g.lock().unwrap()),
            perri_queue: None,
        });
        Local {
            r,
            registry,
            gate,
            events,
        }
    }

    impl Local {
        fn open(&self) -> Open {
            open_in(&self.registry, PROMPT, choices())
        }

        fn set_gate(&self, g: DecisionsGate) {
            *self.gate.lock().unwrap() = g;
        }

        /// A signed decide of `open` for the primary, `created_ms` as given.
        fn decide_at(
            &self,
            n: u32,
            open: &Open,
            answer: DeviceDecisionAnswer,
            created_ms: u64,
        ) -> Draft {
            Draft::decide(created_ms, n, &open.id, &open.digest, answer).addressed_to(PRIMARY)
        }

        fn decide(&self, n: u32, open: &Open, answer: DeviceDecisionAnswer) -> Draft {
            self.decide_at(n, open, answer, self.r.clock.wall_ms())
        }

        fn replies(&self) -> Vec<Reply> {
            replies_to(&self.r)
        }

        fn resolved(&mut self) -> Vec<ServerMsg> {
            let mut out = vec![];
            while let Ok(m) = self.events.try_recv() {
                if matches!(m, ServerMsg::DecisionResolved { .. }) {
                    out.push(m);
                }
            }
            out
        }
    }

    fn still_open(open: &mut Open) -> bool {
        matches!(open.rx.try_recv(), Err(oneshot::error::TryRecvError::Empty))
    }

    // ── answered ─────────────────────────────────────────────────────────────

    #[test]
    fn an_act_device_answers_a_decision_of_the_primarys_own_session_with_its_choice() {
        let mut l = local();
        let mut open = l.open();
        let d = l.decide(1, &open, pick(PICK));
        l.r.go(&d);

        assert_eq!(l.replies(), vec![received(), answered(Some(PICK))]);
        // The session that asked is handed the device's choice.
        assert!(matches!(
            open.rx.try_recv(),
            Ok(DecisionOutcome::Answered(ref c)) if c == PICK
        ));
        // Everyone who renders decisions is told who answered.
        let resolved = l.resolved();
        assert_eq!(resolved.len(), 1, "{resolved:?}");
        match &resolved[0] {
            ServerMsg::DecisionResolved {
                request_id,
                resolution,
                choice_id,
                by_device,
                ..
            } => {
                assert_eq!(request_id, &open.id);
                assert_eq!(*resolution, DecisionResolution::Answered);
                assert_eq!(choice_id.as_deref(), Some(PICK));
                assert_eq!(by_device.as_deref(), Some(DEVICE_NAME));
            }
            other => panic!("{other:?}"),
        }
        // Nothing was forwarded to a host.
        assert_eq!(l.r.acts_forwarded(), 0);
    }

    #[test]
    fn the_result_names_the_primary_as_the_host() {
        let l = local();
        let open = l.open();
        l.r.go(&l.decide(1, &open, pick(PICK)));
        let hosts: Vec<String> =
            l.r.hub
                .sent
                .lock()
                .unwrap()
                .iter()
                .filter_map(|(_, m)| match m {
                    ServerMsg::DeviceActResult { host, .. } => Some(host.clone()),
                    _ => None,
                })
                .collect();
        assert!(!hosts.is_empty());
        assert!(hosts.iter().all(|h| h == PRIMARY), "{hosts:?}");
    }

    #[test]
    fn a_dismiss_resolves_the_decision_as_dismissed_by_the_device() {
        let mut l = local();
        let mut open = l.open();
        l.r.go(&l.decide(1, &open, DeviceDecisionAnswer::Dismiss));
        assert_eq!(l.replies(), vec![received(), answered(None)]);
        assert!(matches!(open.rx.try_recv(), Ok(DecisionOutcome::Dismissed)));
        match &l.resolved()[0] {
            ServerMsg::DecisionResolved {
                resolution,
                by_device,
                ..
            } => {
                assert_eq!(*resolution, DecisionResolution::Dismissed);
                assert_eq!(by_device.as_deref(), Some(DEVICE_NAME));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn an_ipad_answers_like_an_iphone() {
        let l = local();
        *l.r.hub.kind.lock().unwrap() = Some(DeviceKind::Ipad);
        let open = l.open();
        l.r.go(&l.decide(1, &open, pick(PICK)));
        assert_eq!(l.replies(), vec![received(), answered(Some(PICK))]);
    }

    #[test]
    fn a_decision_the_mac_answered_first_is_told_answered_elsewhere_naming_the_primary() {
        let l = local();
        let open = l.open();
        l.registry
            .lock()
            .unwrap()
            .answer(&open.id, Some(OTHER_PICK.to_string()));
        l.r.go(&l.decide(1, &open, pick(PICK)));
        assert_eq!(
            l.replies(),
            vec![
                received(),
                (
                    ActState::AnsweredElsewhere,
                    None,
                    Some(PRIMARY.to_string()),
                    Some(OTHER_PICK.to_string())
                )
            ]
        );
    }

    #[test]
    fn a_second_device_is_told_the_first_devices_name_and_choice() {
        let l = local();
        let open = l.open();
        l.r.go(&l.decide(1, &open, pick(PICK)));
        l.r.go(&l.decide(2, &open, pick(OTHER_PICK)));
        let replies = l.replies();
        assert_eq!(replies.len(), 4, "{replies:?}");
        assert_eq!(
            replies[3],
            (
                ActState::AnsweredElsewhere,
                None,
                Some(DEVICE_NAME.to_string()),
                Some(PICK.to_string())
            )
        );
    }

    // ── refusals ─────────────────────────────────────────────────────────────

    /// The refusal was told to the device, and the decision is still open.
    fn assert_refused_and_open(l: &mut Local, open: &mut Open, steps: Vec<Reply>) {
        assert_eq!(l.replies(), steps);
        assert!(still_open(open), "the decision must still be open");
        assert!(l.resolved().is_empty(), "nothing was announced as resolved");
        assert_eq!(l.r.acts_forwarded(), 0);
    }

    #[test]
    fn a_device_without_act_is_refused_not_act() {
        let mut l = local();
        let mut open = l.open();
        l.r.hub.keys.lock().unwrap().clear();
        l.r.go(&l.decide(1, &open, pick(PICK)));
        assert_refused_and_open(&mut l, &mut open, vec![refused_with(ActRefusal::NotAct)]);
    }

    #[test]
    fn a_signature_by_another_key_is_refused_bad_proof() {
        let mut l = local();
        let mut open = l.open();
        let d = l.decide(1, &open, pick(PICK));
        l.r.go_signed_by(&d, &TestKey::new());
        assert_refused_and_open(&mut l, &mut open, vec![refused_with(ActRefusal::BadProof)]);
    }

    #[test]
    fn a_signature_for_another_host_name_is_refused_bad_proof() {
        // Signed for a satellite's name but addressed to the primary.
        let mut l = local();
        let mut open = l.open();
        let mut d = l.decide(1, &open, pick(PICK));
        d.signed_host = MAC_A.into();
        l.r.go(&d);
        assert_refused_and_open(&mut l, &mut open, vec![refused_with(ActRefusal::BadProof)]);
    }

    #[test]
    fn an_answer_signed_over_61_s_ago_is_refused_expired() {
        let mut l = local();
        let mut open = l.open();
        let at = l.r.clock.wall_ms() - 61_000;
        l.r.go(&l.decide_at(1, &open, pick(PICK), at));
        assert_refused_and_open(&mut l, &mut open, vec![refused_with(ActRefusal::Expired)]);
    }

    #[test]
    fn an_answer_signed_more_than_10_s_ahead_is_refused_clock_skew() {
        let mut l = local();
        let mut open = l.open();
        let at = l.r.clock.wall_ms() + 11_000;
        l.r.go(&l.decide_at(1, &open, pick(PICK), at));
        assert_refused_and_open(&mut l, &mut open, vec![refused_with(ActRefusal::ClockSkew)]);
    }

    #[test]
    fn an_answer_signed_well_before_the_decision_was_shown_is_refused_clock_skew() {
        let mut l = local();
        let mut open = l.open();
        let at = l.r.clock.wall_ms() - 20_000;
        l.r.go(&l.decide_at(1, &open, pick(PICK), at));
        assert_refused_and_open(
            &mut l,
            &mut open,
            vec![received(), refused_with(ActRefusal::ClockSkew)],
        );
    }

    #[test]
    fn with_the_switch_off_a_decide_is_refused_decisions_off() {
        let mut l = local();
        let mut open = l.open();
        l.set_gate(DecisionsGate::SwitchedOff);
        l.r.go(&l.decide(1, &open, pick(PICK)));
        assert_refused_and_open(
            &mut l,
            &mut open,
            vec![refused_with(ActRefusal::DecisionsOff)],
        );
    }

    #[test]
    fn a_closed_focus_refuses_a_decide_focus_closed() {
        let mut l = local();
        let mut open = l.open();
        l.set_gate(DecisionsGate::FocusClosed);
        l.r.go(&l.decide(1, &open, pick(PICK)));
        assert_refused_and_open(
            &mut l,
            &mut open,
            vec![refused_with(ActRefusal::FocusClosed)],
        );
    }

    #[test]
    fn a_watch_is_refused_not_answerable_and_the_decision_stays_open() {
        let mut l = local();
        let mut open = l.open();
        *l.r.hub.kind.lock().unwrap() = Some(DeviceKind::Watch);
        l.r.go(&l.decide(1, &open, pick(PICK)));
        assert_refused_and_open(
            &mut l,
            &mut open,
            vec![refused_with(ActRefusal::NotAnswerable)],
        );
    }

    #[test]
    fn a_decision_whose_content_stays_on_the_mac_is_refused_not_answerable() {
        let mut l = local();
        let five: Vec<DecisionChoice> = (0..5)
            .map(|i| DecisionChoice {
                id: format!("c{i}"),
                label: format!("Choice {i}"),
                detail: None,
                is_default: false,
            })
            .collect();
        let mut open = open_in(&l.registry, "Which one?", five);
        l.r.go(&l.decide(1, &open, pick("c1")));
        assert_refused_and_open(
            &mut l,
            &mut open,
            vec![received(), refused_with(ActRefusal::NotAnswerable)],
        );
    }

    #[test]
    fn a_digest_of_another_card_is_refused_request_changed() {
        let mut l = local();
        let mut open = l.open();
        open.digest = decision_card_digest(&open.id, None, "a different prompt", None, &choices());
        l.r.go(&l.decide(1, &open, pick(PICK)));
        assert_refused_and_open(
            &mut l,
            &mut open,
            vec![received(), refused_with(ActRefusal::RequestChanged)],
        );
    }

    #[test]
    fn a_request_that_is_not_open_is_refused_not_pending() {
        let mut l = local();
        let mut open = l.open();
        let ghost = Open {
            id: "99999999-9999-4999-8999-999999999999".into(),
            digest: open.digest.clone(),
            rx: oneshot::channel().1,
        };
        l.r.go(&l.decide(1, &ghost, pick(PICK)));
        assert_refused_and_open(
            &mut l,
            &mut open,
            vec![received(), refused_with(ActRefusal::NotPending)],
        );
    }

    #[test]
    fn a_choice_the_request_did_not_offer_is_refused_malformed_and_leaves_it_open() {
        let mut l = local();
        let mut open = l.open();
        l.r.go(&l.decide(1, &open, pick("not-offered")));
        assert_refused_and_open(
            &mut l,
            &mut open,
            vec![received(), refused_with(ActRefusal::Malformed)],
        );
        // A real answer afterwards is taken.
        l.r.go(&l.decide(2, &open, pick(PICK)));
        assert_eq!(
            l.replies().last(),
            Some(&answered(Some(PICK))),
            "{:?}",
            l.replies()
        );
        assert!(matches!(
            open.rx.try_recv(),
            Ok(DecisionOutcome::Answered(_))
        ));
    }

    #[test]
    fn a_choice_id_with_a_control_character_is_refused_malformed_before_anything_else() {
        let mut l = local();
        let mut open = l.open();
        l.r.go(&l.decide(1, &open, pick("bad\u{0}id")));
        assert_refused_and_open(&mut l, &mut open, vec![refused_with(ActRefusal::Malformed)]);
    }

    #[test]
    fn the_121st_decide_in_an_hour_is_refused_rate_limited_and_decides_nothing() {
        let l = local();
        let first = l.open();
        for n in 0..120u32 {
            l.r.go(&l.decide(1_000 + n, &first, pick(PICK)));
        }
        let mut second = l.open();
        l.r.go(&l.decide(2_000, &second, pick(PICK)));
        assert_eq!(
            l.replies().last(),
            Some(&refused_with(ActRefusal::RateLimited))
        );
        assert!(still_open(&mut second), "the 121st decided nothing");
    }

    // ── a refusal is final ───────────────────────────────────────────────────

    #[test]
    fn a_decide_refused_by_the_gate_is_refused_again_after_it_opens_and_never_decided() {
        let l = local();
        let mut open = l.open();
        l.set_gate(DecisionsGate::SwitchedOff);
        let d = l.decide(1, &open, pick(PICK));
        l.r.go(&d);
        l.set_gate(DecisionsGate::Open);
        l.r.go(&d);
        assert_eq!(
            l.replies(),
            vec![
                refused_with(ActRefusal::DecisionsOff),
                refused_with(ActRefusal::DecisionsOff)
            ]
        );
        assert!(still_open(&mut open), "the old frame decided nothing");
        // A fresh signed answer is a new action and is taken.
        l.r.go(&l.decide(2, &open, pick(PICK)));
        assert_eq!(l.replies().last(), Some(&answered(Some(PICK))));
    }

    #[test]
    fn a_decide_refused_not_act_is_refused_again_once_the_device_holds_act() {
        let l = local();
        let mut open = l.open();
        let key = l.r.hub.keys.lock().unwrap().remove(DEVICE).unwrap();
        let d = l.decide(1, &open, pick(PICK));
        l.r.go(&d);
        l.r.hub.keys.lock().unwrap().insert(DEVICE.into(), key);
        l.r.go(&d);
        assert_eq!(
            l.replies(),
            vec![
                refused_with(ActRefusal::NotAct),
                refused_with(ActRefusal::NotAct)
            ]
        );
        assert!(still_open(&mut open));
    }

    #[test]
    fn a_decide_the_registry_refused_is_refused_again_and_never_decided() {
        let l = local();
        let mut open = l.open();
        let d = l.decide(1, &open, pick("not-offered"));
        l.r.go(&d);
        l.r.go(&d);
        assert_eq!(
            l.replies(),
            vec![
                received(),
                refused_with(ActRefusal::Malformed),
                refused_with(ActRefusal::Malformed)
            ]
        );
        assert!(still_open(&mut open));
    }

    #[test]
    fn an_answered_frame_sent_again_is_told_its_answer_and_decides_nothing_more() {
        let mut l = local();
        let open = l.open();
        let d = l.decide(1, &open, pick(PICK));
        l.r.go(&d);
        l.r.go(&d);
        assert_eq!(
            l.replies(),
            vec![received(), answered(Some(PICK)), answered(Some(PICK))]
        );
        assert_eq!(l.resolved().len(), 1, "resolved once");
    }

    // ── Device activity ──────────────────────────────────────────────────────

    #[test]
    fn the_device_activity_log_holds_answered_decision_with_the_devices_name_and_no_text() {
        let l = local();
        let open = l.open();
        let d = l.decide(1, &open, pick(PICK));
        l.r.go(&d);

        let lines = l.r.log.load();
        let answered_line = lines
            .iter()
            .find(|e| {
                e.kind == ActivityKind::AnsweredDecision && e.result == Some(ActState::Answered)
            })
            .unwrap_or_else(|| panic!("no answered_decision line: {lines:?}"));
        assert_eq!(answered_line.device_name, DEVICE_NAME);
        assert_eq!(answered_line.device_id, DEVICE);
        assert_eq!(answered_line.tag, TAG);
        assert_eq!(answered_line.action_id, d.id);

        let raw = std::fs::read_to_string(l.r.log.path()).unwrap();
        assert!(raw.contains("answered_decision"), "{raw}");
        let lower = raw.to_lowercase();
        assert!(
            !lower.contains("canary"),
            "prompt, label or choice id in the log: {raw}"
        );
        assert!(!raw.contains(&open.digest), "{raw}");
    }

    #[test]
    fn a_refused_decide_is_logged_with_its_reason_and_no_text() {
        let l = local();
        let open = l.open();
        l.set_gate(DecisionsGate::SwitchedOff);
        let d = l.decide(1, &open, pick(PICK));
        l.r.go(&d);
        let lines = l.r.log.load();
        assert!(
            lines.iter().any(|e| e.action_id == d.id
                && e.result == Some(ActState::Refused)
                && e.reason == Some(ActRefusal::DecisionsOff)
                && matches!(
                    e.kind,
                    ActivityKind::AnsweredDecision | ActivityKind::RefusedAction
                )),
            "{lines:?}"
        );
        let raw = std::fs::read_to_string(l.r.log.path())
            .unwrap()
            .to_lowercase();
        assert!(!raw.contains("canary"), "{raw}");
    }

    // ── every other verb for the primary's own name stays host_unreachable ───

    #[test]
    fn a_send_stop_answer_or_approve_for_the_primarys_own_name_is_refused_host_unreachable() {
        for name in ["send", "stop", "answer", "approve"] {
            let mut l = local();
            let mut open = l.open();
            let now = l.r.clock.wall_ms();
            let d = match name {
                "send" => l.r.send(1, "hello"),
                "stop" => l.r.stop(2),
                "answer" => l.r.answer(3, Some("toolu_1"), "turn-1"),
                _ => Draft::approve(
                    now,
                    4,
                    "card-1",
                    "ddddddddddddddddddddddddddddddddddddddddddd",
                    DeviceApproveAnswer::AllowOnce,
                ),
            }
            .addressed_to(PRIMARY);
            l.r.go(&d);
            assert_eq!(
                l.replies(),
                vec![refused_with(ActRefusal::HostUnreachable)],
                "{name}"
            );
            assert_eq!(l.r.acts_forwarded(), 0, "{name}");
            assert!(still_open(&mut open), "{name}");
        }
    }

    #[test]
    fn a_decide_for_the_primarys_name_is_host_unreachable_when_it_was_never_installed() {
        let mut r = rig();
        assert_eq!(r.router.local_host(), None);
        let d = Draft::decide(
            r.clock.wall_ms(),
            1,
            "11111111-1111-4111-8111-111111111111",
            "ddddddddddddddddddddddddddddddddddddddddddd",
            pick(PICK),
        )
        .addressed_to(PRIMARY);
        r.go(&d);
        assert_refused(&mut r, &d, ActRefusal::HostUnreachable);
    }

    #[test]
    fn installing_names_the_host_the_primary_answers_to() {
        let l = local();
        assert_eq!(l.r.router.local_host(), Some(PRIMARY));
    }

    #[test]
    fn a_decide_for_a_personal_satellite_or_a_work_host_is_forwarded_and_another_kind_for_a_work_host_refused(
    ) {
        let mut l = local();
        let open = l.open();
        let d = Draft::decide(l.r.clock.wall_ms(), 1, &open.id, &open.digest, pick(PICK));
        l.r.go(&d);
        let [a, _, _] = l.r.drain_all();
        assert_eq!(a.acts.len(), 1, "forwarded to the satellite it names");
        assert!(l.replies().is_empty());

        // A work host is forwarded a decide too (and no other kind).
        let w = Draft::decide(l.r.clock.wall_ms(), 2, &open.id, &open.digest, pick(PICK))
            .addressed_to(WORK);
        l.r.go(&w);
        assert!(
            l.replies().is_empty(),
            "nothing is refused or answered here"
        );
        let [_, _, work] = l.r.drain_all();
        assert_eq!(work.acts.len(), 1, "forwarded to the work host it names");
        let s = l.r.send(3, "hello").addressed_to(WORK);
        l.r.go(&s);
        assert_eq!(l.replies(), vec![refused_with(ActRefusal::EgressMetadata)]);
        let mut open = open;
        assert!(
            still_open(&mut open),
            "the primary's own decision untouched"
        );
        assert!(l.resolved().is_empty());
    }

    // ── one gate order, the primary's and a satellite's ──────────────────────

    /// What goes wrong with a frame or the world it lands in.
    #[derive(Clone, Copy, Debug)]
    enum Flaw {
        None,
        ForeignSignature,
        Old,
        Future,
        SignedBeforeShown,
        UnknownChoice,
        ChangedCard,
        NoSuchRequest,
    }

    #[derive(Clone, Copy, Debug)]
    struct Case {
        flaw: Flaw,
        gate: DecisionsGate,
        kind: DeviceKind,
        /// The refusal both must give, or none when it is answered.
        want: Option<ActRefusal>,
    }

    fn cases() -> Vec<Case> {
        use DecisionsGate::*;
        let c = |flaw, gate, kind, want| Case {
            flaw,
            gate,
            kind,
            want,
        };
        let phone = DeviceKind::Iphone;
        vec![
            c(Flaw::None, Open, phone, None),
            c(Flaw::None, Open, DeviceKind::Ipad, None),
            c(
                Flaw::None,
                SwitchedOff,
                phone,
                Some(ActRefusal::DecisionsOff),
            ),
            c(
                Flaw::None,
                FocusClosed,
                phone,
                Some(ActRefusal::FocusClosed),
            ),
            c(
                Flaw::None,
                Open,
                DeviceKind::Watch,
                Some(ActRefusal::NotAnswerable),
            ),
            c(
                Flaw::ForeignSignature,
                Open,
                phone,
                Some(ActRefusal::BadProof),
            ),
            c(Flaw::Old, Open, phone, Some(ActRefusal::Expired)),
            c(Flaw::Future, Open, phone, Some(ActRefusal::ClockSkew)),
            c(
                Flaw::SignedBeforeShown,
                Open,
                phone,
                Some(ActRefusal::ClockSkew),
            ),
            c(
                Flaw::UnknownChoice,
                Open,
                phone,
                Some(ActRefusal::Malformed),
            ),
            c(
                Flaw::ChangedCard,
                Open,
                phone,
                Some(ActRefusal::RequestChanged),
            ),
            c(
                Flaw::NoSuchRequest,
                Open,
                phone,
                Some(ActRefusal::NotPending),
            ),
            // The order: the watch is told before a bad signature; the gate comes
            // before the registry sees a card that has changed; the signature
            // and freshness come before the gate.
            c(
                Flaw::ForeignSignature,
                SwitchedOff,
                DeviceKind::Watch,
                Some(ActRefusal::NotAnswerable),
            ),
            c(
                Flaw::ForeignSignature,
                SwitchedOff,
                phone,
                Some(ActRefusal::BadProof),
            ),
            c(Flaw::Old, SwitchedOff, phone, Some(ActRefusal::Expired)),
            c(
                Flaw::Future,
                FocusClosed,
                phone,
                Some(ActRefusal::ClockSkew),
            ),
            c(
                Flaw::ChangedCard,
                SwitchedOff,
                phone,
                Some(ActRefusal::DecisionsOff),
            ),
            c(
                Flaw::UnknownChoice,
                FocusClosed,
                phone,
                Some(ActRefusal::FocusClosed),
            ),
            c(
                Flaw::NoSuchRequest,
                SwitchedOff,
                phone,
                Some(ActRefusal::DecisionsOff),
            ),
        ]
    }

    /// The frame for `case`, addressed and signed for `host`.
    fn frame_for(
        case: Case,
        host: &str,
        key: &TestKey,
        now_ms: u64,
        open: &Open,
        card_of_another: &str,
    ) -> ClientMsg {
        let (created, digest, request_id, answer) = match case.flaw {
            Flaw::Old => (now_ms - 61_000, &open.digest, &open.id, pick(PICK)),
            Flaw::Future => (now_ms + 11_000, &open.digest, &open.id, pick(PICK)),
            Flaw::SignedBeforeShown => (now_ms - 20_000, &open.digest, &open.id, pick(PICK)),
            Flaw::UnknownChoice => (now_ms, &open.digest, &open.id, pick("not-offered")),
            Flaw::ChangedCard => (now_ms, &card_of_another.to_string(), &open.id, pick(PICK)),
            Flaw::NoSuchRequest => (
                now_ms,
                &open.digest,
                &"99999999-9999-4999-8999-999999999999".to_string(),
                pick(PICK),
            ),
            Flaw::None | Flaw::ForeignSignature => (now_ms, &open.digest, &open.id, pick(PICK)),
        };
        let d = Draft::decide(created, 1, request_id, digest, answer).addressed_to(host);
        match case.flaw {
            Flaw::ForeignSignature => d.sign(&TestKey::new()),
            _ => d.sign(key),
        }
    }

    /// Run `case` on the primary: the frame twice, what the device was told.
    fn via_primary(case: Case) -> Vec<Reply> {
        let l = local();
        *l.r.hub.kind.lock().unwrap() = Some(case.kind);
        l.set_gate(case.gate);
        let open = l.open();
        let other = decision_card_digest(&open.id, None, "another card", None, &choices());
        let msg = frame_for(case, PRIMARY, &l.r.key, l.r.clock.wall_ms(), &open, &other);
        l.r.router.handle(&l.r.hub, DEVICE, &msg);
        l.r.router.handle(&l.r.hub, DEVICE, &msg);
        l.replies()
    }

    /// The executor a satellite runs, over the same kind of registry.
    struct SatTarget {
        key: PublicKey,
        kind: DeviceKind,
        gate: DecisionsGate,
        registry: Arc<Mutex<DecisionRegistry>>,
    }

    impl ActTarget for SatTarget {
        fn standing(&self, _device_id: &str) -> Standing {
            Standing::Accepted {
                key: self.key.clone(),
                name: DEVICE_NAME.into(),
                kind: self.kind,
            }
        }
        fn device_name(&self, _device_id: &str) -> Option<String> {
            Some(DEVICE_NAME.into())
        }
        fn focus_open(&self, _tag: &str) -> bool {
            true
        }
        fn device_gate(&self, _tag: &str) -> bool {
            true
        }
        fn held_question(&self, _tag: &str, _tool_use_id: &str) -> Option<HeldQuestion> {
            None
        }
        fn answer_held(
            &self,
            _tag: &str,
            _tool_use_id: &str,
            _answers: Vec<crate::approvals::wire::QuestionAnswer>,
            _device_name: &str,
        ) -> crate::approvals::broker::DeviceAnswerResult {
            crate::approvals::broker::DeviceAnswerResult::NotFound
        }
        fn card(&self, _tag: &str, _turn_id: &str, _block_index: u32) -> Option<CardView> {
            None
        }
        fn focus_label(&self, _tag: &str) -> Option<String> {
            None
        }
        fn decision_gate(&self, _tag: &str, _device_id: &str) -> DecisionsGate {
            self.gate
        }
        fn decide(&self, req: &DeviceDecide<'_>, _device_id: &str) -> DeviceDecideResult {
            self.registry.lock().unwrap().answer_from_device(req)
        }
        fn send(
            &self,
            _tag: &str,
            _text: &str,
            _images: &[crate::ipc::act::images::CheckedImage],
            _sender: crate::ipc::session_manager::DeviceSender,
            _on_outcome: crate::ipc::session_manager::OutcomeHook,
        ) -> anyhow::Result<()> {
            anyhow::bail!("no send")
        }
        fn stop(
            &self,
            _tag: &str,
            _device_name: &str,
            _turn_id: Option<&str>,
        ) -> anyhow::Result<StopResult> {
            anyhow::bail!("no stop")
        }
    }

    /// Run `case` on a satellite's own executor, the frame twice.
    fn via_satellite(case: Case) -> Vec<Reply> {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ActClock::default());
        let log = Arc::new(ActivityLog::open(dir.path().join("device-activity.jsonl")));
        let key = TestKey::new();
        let registry = Arc::new(Mutex::new(DecisionRegistry::new()));
        let target = Arc::new(SatTarget {
            key: key.public(),
            kind: case.kind,
            gate: case.gate,
            registry: Arc::clone(&registry),
        });
        let (exec, _rx) = ActExecutor::new(
            MAC_A.into(),
            Egress::Personal,
            Arc::clone(&clock),
            Arc::clone(&log),
            target as Arc<dyn ActTarget>,
        );
        let sink: Arc<Mutex<Vec<ServerMsg>>> = Arc::default();
        let s = Arc::clone(&sink);
        exec.set_reply(Some(Arc::new(move |m| s.lock().unwrap().push(m))));
        let open = open_in(&registry, PROMPT, choices());
        let other = decision_card_digest(&open.id, None, "another card", None, &choices());
        let msg = frame_for(case, MAC_A, &key, clock.wall_ms(), &open, &other);
        exec.run(DEVICE, &msg);
        exec.run(DEVICE, &msg);
        let told = sink.lock().unwrap();
        told.iter()
            .filter_map(|m| match m {
                ServerMsg::DeviceActResult {
                    state,
                    reason,
                    by,
                    choice,
                    ..
                } => Some((*state, *reason, by.clone(), choice.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn the_primary_and_a_satellite_run_one_gate_order_with_the_same_refusal_words() {
        for case in cases() {
            let primary = via_primary(case);
            let satellite = via_satellite(case);
            assert_eq!(
                primary, satellite,
                "the primary and a satellite told the device different things for {case:?}"
            );
            // And what they both said is the documented word for the case.
            let last = primary.last().cloned();
            match case.want {
                Some(reason) => assert_eq!(
                    last.map(|r| (r.0, r.1)),
                    Some((ActState::Refused, Some(reason))),
                    "{case:?}: {primary:?}"
                ),
                None => assert_eq!(last, Some(answered(Some(PICK))), "{case:?}: {primary:?}"),
            }
        }
    }
}

#[test]
fn a_late_resend_of_a_forwarded_create_is_passed_on_and_a_late_new_one_is_expired() {
    let mut r = rig();
    *r.hub.kind.lock().unwrap() = Some(crate::ipc::devices::DeviceKind::Iphone);
    let signed_at = r.clock.wall_ms();
    let create = |r: &Rig, n: u32| {
        let bytes = canonical(
            "session_create",
            DEVICE,
            MAC_A,
            "new_session",
            &id(n),
            signed_at,
            "4:cody\n-\n-\n-\n-\n",
        );
        ClientMsg::DeviceActSessionCreate {
            host: MAC_A.into(),
            agent: "cody".into(),
            project: None,
            model: None,
            effort: None,
            label: None,
            proof: ActProof {
                action_id: id(n),
                created_at_ms: signed_at,
                sig: r.key.sign(&bytes),
            },
            extra: Default::default(),
        }
    };

    let first = create(&r, 1);
    r.router.handle(&r.hub, DEVICE, &first);
    assert_eq!(r.acts_forwarded(), 1);

    r.clock.advance(Duration::from_secs(90));
    r.router.handle(&r.hub, DEVICE, &first);
    assert_eq!(
        r.acts_forwarded(),
        1,
        "the host holds the record to answer from"
    );

    let never_forwarded = create(&r, 2);
    r.router.handle(&r.hub, DEVICE, &never_forwarded);
    assert_eq!(r.acts_forwarded(), 0, "a new create that old is expired");
}
