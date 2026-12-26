//! Perri from devices on a **personal** satellite (`docs/perri-from-devices.md`):
//! the one gate ([`device_perri_gate`]), the capped projection a device sees
//! (`perri_device_state`, published on the uplink), and the one targeted read
//! of a drafted review's text (`perri_review_text`).
//!
//! The projection is broadcast on the daemon's own channel, so the uplink's
//! filter shapes, retains and replays it like every other state frame: a work
//! host's shaping drops it (`redact_for_uplink_metadata`), a personal host's
//! sends it as a paired device would be sent it.

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::{broadcast, mpsc};

use super::{publish_frame_len, Env, UplinkRelay};
use crate::data::perri_current_pr::BUILTIN_PERRI_TAG;
use crate::data::perri_decisions::device::{
    self as pd, PerriDeviceGate, PerriDeviceRun, Projection, ReviewWithheld,
};
use crate::data::perri_decisions::{DeviceAnswer, DeviceAnswerResult, Engine};
use crate::ipc::act::acceptances::Standing;
use crate::ipc::act::perri::{PerriGate, PerriStartResult};
use crate::ipc::devices::Egress;
use crate::ipc::peer::SensitiveTags;
use crate::ipc::protocol::ServerMsg;
use crate::ipc::uplink_wire::UplinkFrame;
use crate::perri_run::{PerriRunner, StartOutcome, StartedBy};

/// At most one projection per this long (the publisher's debounce).
const PUBLISH_EVERY: Duration = Duration::from_secs(1);
/// The projection is built again this often with no change, so an ended card
/// leaves the list when its 24 hours are up.
const REFRESH_EVERY: Duration = Duration::from_secs(300);
/// The run's follower key for the publisher.
const RUN_FOLLOWER: &str = "perri-device-projection";

/// The part of [`device_perri_gate`] that does not depend on the device:
/// personal → the switch → Perri enabled here → Perri's focus not sensitive.
fn host_perri_gate(relay: &UplinkRelay) -> PerriGate {
    if !relay
        .uplink_facts()
        .is_some_and(|f| f.egress == Egress::Personal)
    {
        return PerriGate::NotPersonal;
    }
    if !relay.perri_switch_enabled() {
        return PerriGate::SwitchedOff;
    }
    if !relay.perri_runner().is_some_and(|r| r.perri_enabled()) {
        return PerriGate::Unavailable;
    }
    // The raw registry decides: nothing of a sensitive Perri leaves the Mac,
    // by any path (and with no registry to ask, nothing does).
    if relay
        .perri_tags()
        .is_none_or(|t| t.tag_is_sensitive(BUILTIN_PERRI_TAG))
    {
        return PerriGate::FocusClosed;
    }
    PerriGate::Open
}

/// Where `device_id` stands with this Mac's Perri, in this order: a personal
/// host → the "Perri from devices" switch on (`perri_off`) → Perri enabled
/// here (`perri_unavailable`) → Perri's focus not sensitive in the raw
/// registry (`focus_closed`) → the device accepted here now, under the key the
/// latest roster lists (`not_accepted`). The one gate the projection's `gate`,
/// the review read and both signed verbs use (and job 7a's auto-mode verb).
pub(crate) fn device_perri_gate(relay: &UplinkRelay, device_id: &str) -> PerriGate {
    match host_perri_gate(relay) {
        PerriGate::Open => {}
        closed => return closed,
    }
    if matches!(relay.standing(device_id), Standing::Accepted { .. }) {
        PerriGate::Open
    } else {
        PerriGate::NotAccepted
    }
}

/// The engine's own protected-repo answer, as a [`Projection`].
fn with_projection<T>(engine: &Engine, f: impl FnOnce(&Projection<'_>) -> T) -> T {
    let is_protected = |repo: &str| engine.is_protected(repo);
    f(&Projection {
        is_protected: &is_protected,
    })
}

/// The `perri_device_state` this Mac would publish now, or `None` on a work
/// host (which publishes none). While the gate is not `open` the frame says
/// only that: no run, no cards and no queue count leave the Mac. A sensitive
/// Perri focus is `perri_off` and empty, so the frame the primary keeps is
/// replaced by one that holds nothing.
fn projection(relay: &UplinkRelay, now: DateTime<Utc>) -> Option<ServerMsg> {
    let gate = match host_perri_gate(relay) {
        PerriGate::NotPersonal => return None,
        PerriGate::SwitchedOff => PerriDeviceGate::SwitchedOff,
        PerriGate::Unavailable | PerriGate::FocusClosed => PerriDeviceGate::PerriOff,
        PerriGate::Open | PerriGate::NotAccepted => PerriDeviceGate::Open,
    };
    let runner = relay
        .perri_runner()
        .filter(|_| gate == PerriDeviceGate::Open);
    let (queue_count, run, mut decisions) = match &runner {
        Some(r) => {
            let engine = r.engine();
            let list = engine.store().list();
            let cards = with_projection(engine, |p| pd::device_cards(&list, p, now));
            (
                r.queue_count(),
                r.current().as_ref().map(PerriDeviceRun::of),
                cards,
            )
        }
        None => (0, None, Vec::new()),
    };
    let frame = |decisions: Vec<pd::PerriDecisionCard>| ServerMsg::PerriDeviceState {
        host: None,
        gate,
        queue_count,
        run: run.clone(),
        decisions,
        updated_at_ms: now.timestamp_millis(),
    };
    pd::fit_cards(&mut decisions, |cards| {
        publish_frame_len(&frame(cards.to_vec())) <= pd::MAX_FRAME_BYTES
    });
    Some(frame(decisions))
}

/// The frame's bytes without its time, to tell a change from a repeat.
fn without_time(msg: &ServerMsg) -> Vec<u8> {
    let mut m = msg.clone();
    if let ServerMsg::PerriDeviceState { updated_at_ms, .. } = &mut m {
        *updated_at_ms = 0;
    }
    serde_json::to_vec(&m).unwrap_or_default()
}

/// Publish the projection whenever the run, the decisions, the queue, the
/// switch or the sensitive tags change (at most once per second), and every
/// [`REFRESH_EVERY`] whether or not it changed. The uplink's filter retains
/// the last one and sends it again on (re)connect.
pub(super) async fn publisher_task(relay: Arc<UplinkRelay>, tx: broadcast::Sender<ServerMsg>) {
    let mut switch = relay.perri_switch().subscribe();
    let mut tags = relay.perri_tags().map(SensitiveTags::subscribe_changes);
    let runner = relay.perri_runner();
    let mut store = runner
        .as_ref()
        .map(|r| r.engine().store().subscribe_changes());
    let mut queue = runner.as_ref().map(|r| r.subscribe_queue());
    let (run_tx, mut run_rx) = mpsc::unbounded_channel();
    if let Some(r) = &runner {
        r.follow(RUN_FOLLOWER, &run_tx);
    }
    let mut last: Option<Vec<u8>> = None;
    let mut resend = false;
    loop {
        if let Some(frame) = projection(&relay, Utc::now()) {
            let bare = without_time(&frame);
            if resend || last.as_ref() != Some(&bare) {
                last = Some(bare);
                let _ = tx.send(frame);
            }
        }
        // The periodic tick sends even an unchanged frame: a filter that lagged
        // past a change (a closing one included) is made current again.
        resend = false;
        tokio::select! {
            r = switch.changed() => if r.is_err() { return },
            Some(r) = async { Some(tags.as_mut()?.changed().await) } => if r.is_err() { tags = None },
            Some(r) = async { Some(store.as_mut()?.changed().await) } => if r.is_err() { store = None },
            Some(r) = async { Some(queue.as_mut()?.changed().await) } => if r.is_err() { queue = None },
            Some(_) = run_rx.recv() => {}
            () = tokio::time::sleep(REFRESH_EVERY) => resend = true,
        }
        tokio::time::sleep(PUBLISH_EVERY).await;
        while run_rx.try_recv().is_ok() {}
    }
}

/// Answer a device's `perri_review_read` for `decision_id`, routed by the
/// primary under `id` for `device_id`: the stored draft, byte for byte, only
/// when the device's gate is open, the decision is `open` and its text is not
/// withheld; otherwise why not. Never redacted in transit: a draft the
/// redactor would change is `secret`, and nothing of it is sent.
pub(super) fn answer_review_read(
    env: &Env,
    out: &mpsc::Sender<UplinkFrame>,
    id: String,
    decision_id: &str,
    device_id: Option<&str>,
) {
    let reply = |review, withheld| ServerMsg::PerriReviewText {
        host: Some(env.setup.host.clone()),
        decision_id: decision_id.to_string(),
        review,
        withheld,
    };
    let gate = device_id.map_or(PerriGate::NotAccepted, |d| device_perri_gate(&env.relay, d));
    let answer = match gate {
        PerriGate::NotPersonal => {
            super::note_dropped("a review read on a host that is not personal");
            return;
        }
        PerriGate::SwitchedOff | PerriGate::Unavailable => {
            reply(None, Some(ReviewWithheld::PerriOff))
        }
        PerriGate::NotAccepted => reply(None, Some(ReviewWithheld::NotAccepted)),
        PerriGate::FocusClosed => reply(None, Some(ReviewWithheld::Protected)),
        PerriGate::Open => {
            let found = env.relay.perri_runner().and_then(|r| {
                let engine = r.engine();
                let d = engine.store().get(decision_id)?;
                Some(with_projection(engine, |p| pd::review_text(&d, p)))
            });
            match found {
                None => reply(None, Some(ReviewWithheld::NotOpen)),
                Some(Ok(review)) => reply(review, None),
                Some(Err(why)) => reply(None, Some(why)),
            }
        }
    };
    if out
        .try_send(UplinkFrame::Reply { id, msg: answer })
        .is_err()
    {
        super::note_dropped("a review text (the uplink's queue is full)");
    }
}

/// Start Perri's review as `device_name`'s, without waiting for its preflight.
pub(super) fn start(relay: &UplinkRelay, device_name: &str) -> PerriStartResult {
    let Some(runner) = relay.perri_runner() else {
        return PerriStartResult::Unavailable;
    };
    match runner.start_detached(StartedBy::device(device_name)) {
        StartOutcome::Started { run_id } => PerriStartResult::Started { run_id },
        StartOutcome::AlreadyRunning { run_id } => PerriStartResult::InProgress { run_id },
        StartOutcome::Failed { .. } | StartOutcome::SaveFailed => PerriStartResult::Unavailable,
    }
}

/// The store's verdict on a device's signed answer, and the post when it won.
pub(super) fn decide(relay: &UplinkRelay, req: &DeviceAnswer<'_>) -> DeviceAnswerResult {
    match relay.perri_runner() {
        Some(runner) => runner.engine().answer_from_device(req),
        None => DeviceAnswerResult::SaveFailed,
    }
}

/// A Device activity label for `decision_id`, if this Mac holds it.
pub(super) fn focus_label(relay: &UplinkRelay, decision_id: &str) -> Option<String> {
    let runner: Arc<PerriRunner> = relay.perri_runner()?;
    let d = runner.engine().store().get(decision_id)?;
    Some(pd::focus_label(&d))
}
