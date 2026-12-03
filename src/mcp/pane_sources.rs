//! Automatic pane-source liveness: bindings recorded on `PaneRegistry`
//! (`(tag, pane_id) -> source`) are kept fresh in the background, without any
//! agent/tool-call involved.
//!
//! ## The choke point (D5)
//!
//! [`broadcast_pane_content_as`] is the *only* place a daemon-side
//! `ServerMsg::PaneContent` is sent. Every tool handler and this module's own
//! broadcaster route through it, which is what makes "mark the pane painted"
//! and "never re-send `Loading` over existing content" true everywhere at
//! once instead of four separate implementations that could drift.
//!
//! ## The broadcaster (D7) is reactive, not eagerly repainting
//!
//! [`run_pane_source_broadcaster`] only ever reacts to an actual change on
//! `perri_queue_rx`/`perri_pr_rx`, or to its own periodic staleness
//! re-evaluation of a pane it has *already* pushed content for at least once.
//! It deliberately does **not** walk every binding and push content for it at
//! startup — a pane that has never been pushed to has nothing to
//! re-evaluate, and unconditionally repainting every binding on spawn would
//! mean a pane bound to one source gets pushed as a side effect of an
//! unrelated source's very first change (there being no prior state yet to
//! dedup against). The daemon-restart repaint the PRD requires — "a
//! restarted daemon repaints every live pane immediately" — is instead the
//! caller's job: `nostromd.rs` calls [`bound_pane_contents`] once and
//! broadcasts the result *before* spawning this function, using the same
//! fetch/freshness dispatch so the two can never disagree about content. See
//! `docs/mcp/panes.md`.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use tokio::sync::watch;
use tracing::debug;

use crate::data::perri_pr::{changed_tags, no_prs, PrSnapshots};
use crate::data::perri_queue::PrQueueSnapshot;
use crate::ipc::pane_registry::PaneContentProvider;
use crate::ipc::protocol::{PaneAddress, PaneAuthor, PaneContentWire, PaneFreshness, ServerMsg};
use crate::mcp::state::{DaemonMcpBackend, McpSharedState};
use crate::mcp::tools::apply_layout::{self, FetchArgs, SOURCE_PR_QUEUE};
// Only used by this module's tests below (the broadcaster itself iterates
// `apply_layout::PR_BACKED_SOURCES` instead of naming these individually).
#[cfg(test)]
use crate::mcp::tools::apply_layout::{SOURCE_CURRENT_PR, SOURCE_PR_CONVERSATION, SOURCE_PR_DIFF};

/// How long a source can go without producing good data before a pane
/// carrying its content is marked `badly_stale` (D6). Derived from the
/// existing cadence, not picked: a relay-driven refresh lands in ~3s and the
/// poller's floor is 60s (`Config::pr_queue_poll_secs`), so a single missed
/// cycle is routine and must stay silent. Five minutes is five consecutive
/// missed cycles — no longer explicable as transient.
///
/// A function rather than a `const` so it can honor `NOSTROMO_BADLY_STALE_SECS`
/// at runtime — a testing/manual-verification aid only (see the PRD's M5),
/// never a documented user setting.
pub(crate) fn badly_stale_after() -> Duration {
    std::env::var("NOSTROMO_BADLY_STALE_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(300))
}

/// How often the broadcaster re-evaluates staleness for every pane it has
/// already pushed to, even when neither watch channel has changed — this is
/// what stops a source that has simply gone quiet from going undetected
/// forever.
const STALENESS_TICK: Duration = Duration::from_secs(30);

// ── the one choke point for every daemon-side PaneContent broadcast (D5) ────

/// Broadcast `content` for `(tag, pane_id)` and mark the pane painted. Every
/// daemon-side `PaneContent` send goes through this function, and every caller
/// must say who authored what it sends: the author's audience (T7) cannot be
/// forgotten by a new call site, because there is no wrapper without one.
///
/// `author` is the stamp [`crate::mcp::tools::pane_scope`] decided at send time
/// from the AUTHOR's focus, carried on the frame so every stored, replayed and
/// forwarded copy keeps it. `None` is content the daemon authored itself (a live
/// source's repaint, whose audience is the focus's own). `address` (W1 —
/// curated-agent-views) says where to look inside the pane.
pub(crate) fn broadcast_pane_content_as(
    daemon: &DaemonMcpBackend,
    author: Option<&PaneAuthor>,
    tag: &str,
    pane_id: &str,
    content: PaneContentWire,
    freshness: Option<PaneFreshness>,
    address: Option<PaneAddress>,
) {
    let _ = daemon.broadcast_tx.send(ServerMsg::PaneContent {
        tag: tag.to_string(),
        pane_id: pane_id.to_string(),
        content,
        freshness,
        address,
        author: author.cloned(),
    });
    daemon
        .pane_registry
        .lock()
        .unwrap()
        .mark_painted(tag, pane_id);
}

/// Fetch a bound pane's current content and address, given its persisted
/// `params` — the pair every automatic-repaint path below needs out of a
/// fetch, computed together because both must derive from the exact same
/// `params` value. Returns `None` when the fetch fails, mirroring the "skip a
/// binding whose fetch fails" rule every caller already applies.
///
/// Freshness is deliberately not part of this trio: three of the four callers
/// compute it independently right after (once, from `state`, not from the
/// fetch), and `reevaluate_staleness` needs its freshness *before* deciding
/// whether to fetch at all — folding it in here would either recompute it
/// twice or contort this signature for one caller's early-exit.
fn fetch_bound_content(
    state: &McpSharedState,
    tag: &str,
    source: &str,
    params: Option<&serde_json::Value>,
) -> Option<(PaneContentWire, Option<PaneAddress>)> {
    let args = FetchArgs::bound(tag, params);
    let content = apply_layout::fetch(source, state, args).ok()?;
    let address = apply_layout::address(source, params);
    Some((content, address))
}

/// Broadcast `PaneContentWire::Loading` only if `(tag, pane_id)` has never
/// been painted. Returns whether it actually sent. First-paint only — a
/// spinner replacing content the operator is reading is wrong regardless of
/// who triggered it.
/// `author` is the session that caused the push (see
/// [`broadcast_pane_content_as`]); `None` for the daemon's own.
pub(crate) fn broadcast_loading_if_first_paint_as(
    daemon: &DaemonMcpBackend,
    author: Option<&PaneAuthor>,
    tag: &str,
    pane_id: &str,
) -> bool {
    let already_painted = daemon
        .pane_registry
        .lock()
        .unwrap()
        .has_been_painted(tag, pane_id);
    if already_painted {
        return false;
    }
    broadcast_pane_content_as(
        daemon,
        author,
        tag,
        pane_id,
        PaneContentWire::Loading,
        None,
        None,
    );
    true
}

// ── replay / restart repaint (D3, D8) ───────────────────────────────────────

/// One `ServerMsg::PaneContent` per live binding, with current content and
/// freshness, then one per kept agent snapshot — used for attach replay ([`crate::ipc::pane_registry::PaneContentProvider`])
/// and by `nostromd.rs` to repaint every bound pane once at daemon startup,
/// before [`run_pane_source_broadcaster`]'s own reactive loop begins.
///
/// Skips a binding whose fetch fails — there is no "last good content" to
/// fall back to in this stateless snapshot; the broadcaster's own on-change
/// path will pick it up once the source recovers.
pub fn bound_pane_contents(state: &McpSharedState) -> Vec<ServerMsg> {
    bound_pane_contents_with(state, |tag, source, params| {
        fetch_bound_content(state, tag, source, params)
    })
}

/// [`bound_pane_contents`] with the fetch injected, so a test can prove which
/// sources are (not) fetched. A source a disabled agent owns is filtered out
/// *before* `fetch` is called.
fn bound_pane_contents_with(
    state: &McpSharedState,
    fetch: impl Fn(
        &str,
        &str,
        Option<&serde_json::Value>,
    ) -> Option<(PaneContentWire, Option<PaneAddress>)>,
) -> Vec<ServerMsg> {
    let Some(daemon) = &state.daemon else {
        return Vec::new();
    };
    let (bindings, kept) = {
        let registry = daemon.pane_registry.lock().unwrap();
        (registry.all_bindings(), registry.stored_agent_contents())
    };
    let mut frames: Vec<ServerMsg> = bindings
        .into_iter()
        .filter_map(|(tag, pane_id, binding)| {
            // A binding persisted before its agent was disabled must not be
            // fetched (it may run `gh` or read mail) or replayed.
            if !state.source_available(&binding.source) {
                return None;
            }
            let (content, address) = fetch(&tag, &binding.source, binding.params.as_ref())?;
            let fr = apply_layout::freshness(&binding.source, state, Some(&tag));
            Some(ServerMsg::PaneContent {
                tag,
                pane_id,
                content,
                freshness: Some(fr),
                address,
                author: binding.author,
            })
        })
        .collect();
    // Agent snapshots have no source to fetch: they are replayed as kept, with
    // their author's stamp, so the audience rule (T7) applies as to any frame.
    frames.extend(kept);
    frames
}

/// Repaint every live binding once, through the same D5 choke point as every
/// other daemon-side push (so painted-tracking stays correct — unlike
/// [`bound_pane_contents`], which builds point-to-point replay frames for a
/// single new connection rather than broadcasting). Called by `nostromd.rs`
/// once at startup, before spawning [`run_pane_source_broadcaster`], so a
/// restarted daemon brings every already-bound pane back to life immediately
/// (D3) rather than waiting for the next source change.
pub fn repaint_bound_panes(state: &McpSharedState) {
    let Some(daemon) = &state.daemon else {
        return;
    };
    let bindings = daemon.pane_registry.lock().unwrap().all_bindings();
    for (tag, pane_id, binding) in bindings {
        if !state.source_available(&binding.source) {
            continue;
        }
        let Some((content, address)) =
            fetch_bound_content(state, &tag, &binding.source, binding.params.as_ref())
        else {
            continue;
        };
        let fr = apply_layout::freshness(&binding.source, state, Some(&tag));
        broadcast_pane_content_as(
            daemon,
            binding.author.as_ref(),
            &tag,
            &pane_id,
            content,
            Some(fr),
            address,
        );
    }
}

/// Broadcast every kept agent snapshot once, with its stored author, through
/// the same D5 choke point as every other daemon-side push, so the sequence
/// ring and a satellite uplink see it under the same audience rules. Called by
/// `nostromd.rs` at startup next to [`repaint_bound_panes`], so an app that
/// connects to a restarted daemon is shown what agents had put in its panes.
pub fn repaint_stored_agent_content(state: &McpSharedState) {
    let Some(daemon) = &state.daemon else {
        return;
    };
    let frames = daemon.pane_registry.lock().unwrap().stored_agent_contents();
    for frame in frames {
        if let ServerMsg::PaneContent {
            tag,
            pane_id,
            content,
            freshness,
            address,
            author,
        } = frame
        {
            broadcast_pane_content_as(
                daemon,
                author.as_ref(),
                &tag,
                &pane_id,
                content,
                freshness,
                address,
            );
        }
    }
}

/// [`PaneContentProvider`] implementation over a cloned `McpSharedState`,
/// registered on `SessionManager` so `server.rs` can replay live pane content
/// to a newly (re)connected client without `ipc` depending on `mcp`.
pub struct McpPaneContentProvider(pub McpSharedState);

#[async_trait::async_trait]
impl PaneContentProvider for McpPaneContentProvider {
    fn bound_pane_contents(&self) -> Vec<ServerMsg> {
        bound_pane_contents(&self.0)
    }

    async fn pane_action(&self, tag: &str, pane_id: &str, action_id: &str) -> ServerMsg {
        pane_action(&self.0, tag, pane_id, action_id).await
    }

    async fn tracker_open_link(
        &self,
        tag: &str,
        item_id: &str,
        link_index: usize,
    ) -> Result<(), String> {
        crate::mcp::tools::tracker_link::open_link(&self.0, tag, item_id, link_index).await
    }

    async fn tracker_edit(
        &self,
        tag: &str,
        request_id: &str,
        client: &str,
        base_version: u64,
        base_epoch: Option<String>,
        ops: Vec<crate::ipc::protocol::TrackerPaneOp>,
    ) -> ServerMsg {
        crate::mcp::tools::tracker_edit::tracker_edit_in(
            &self.0,
            tag,
            request_id,
            client,
            base_version,
            base_epoch,
            ops,
        )
        .await
    }
}

/// Carry out a document pane's action. Only a pane bound to a Huey source of
/// an enabled Huey has any; everything else is `unknown_action`.
pub async fn pane_action(
    state: &McpSharedState,
    tag: &str,
    pane_id: &str,
    action_id: &str,
) -> ServerMsg {
    let result =
        |ok: bool, message: Option<String>, open_url: Option<String>| ServerMsg::PaneActionResult {
            tag: tag.to_string(),
            pane_id: pane_id.to_string(),
            action_id: action_id.to_string(),
            ok,
            message,
            open_url,
        };
    let unknown = || result(false, Some("unknown_action".to_string()), None);
    let (Some(daemon), Some(huey)) = (&state.daemon, &state.huey) else {
        return unknown();
    };
    let binding = daemon
        .pane_registry
        .lock()
        .unwrap()
        .binding_for(tag, pane_id)
        .cloned();
    let Some(binding) = binding else {
        return unknown();
    };
    let Some(pane) = crate::huey::HueyPane::from_source(&binding.source)
        .filter(|_| state.source_available(&binding.source))
    else {
        return unknown();
    };
    let outcome = huey
        .on_action(pane, binding.params.as_ref(), action_id)
        .await;
    if let Some(params) = outcome.rebind {
        daemon.pane_registry.lock().unwrap().bind_source_authored(
            tag,
            pane_id,
            &binding.source,
            params,
            binding.author,
        );
        // The broadcaster repaints what changed, deduplicated against what it
        // last sent.
        huey.notify_changed();
    }
    result(outcome.ok, outcome.message, outcome.open_url)
}

// ── the broadcaster (D7) ─────────────────────────────────────────────────────

/// `(tag, pane_id) -> (content, freshness, address)` last actually broadcast
/// by this process, used both to dedup an unchanged push and to know which
/// panes the staleness ticker is allowed to re-evaluate (see the module doc
/// comment). `address` (W1 — curated-agent-views) is part of the dedup key
/// so an address-only change is a real change and gets broadcast — the
/// automatic broadcaster below always fetches with `address: None` (no known
/// source produces one yet), so this only matters once a future source
/// starts attaching one.
type LastSent = HashMap<(String, String), (PaneContentWire, PaneFreshness, Option<PaneAddress>)>;

/// Watches the PR-queue and current-PR watch channels and, on every change,
/// re-fetches and re-broadcasts content for every binding pointed at that
/// source — no tool call, no agent involved. Also runs a periodic staleness
/// re-evaluation over panes it has already pushed to, so a source that has
/// simply stopped firing (no watch change at all) can't go undetected forever.
pub async fn run_pane_source_broadcaster(
    state: McpSharedState,
    mut queue_rx: watch::Receiver<Option<PrQueueSnapshot>>,
    mut pr_rx: watch::Receiver<PrSnapshots>,
) {
    let mut last_sent: LastSent = HashMap::new();
    // Deliberately *not* seeded from the channel's current value. This task is
    // spawned, so a snapshot can land between the spawn and this line; seeding
    // from the channel would make that snapshot its own baseline, `changed_tags`
    // would report nothing moved, and the tag's first paint would be dropped on
    // the floor. The honest baseline is "this broadcaster has sent nothing yet",
    // which is what `last_sent` says too. The cost of starting empty is at most
    // one redundant fetch on the first change — `push_for_source` still dedupes
    // against `last_sent`, so it cannot produce a duplicate visible push.
    let mut previous_prs: PrSnapshots = no_prs();

    let mut ticker = tokio::time::interval(STALENESS_TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Huey's state changes. When Huey is off the daemon hands over a parked
    // receiver; one whose sender is gone just stops being watched, it never
    // ends this task.
    let mut huey_rx = state.huey_rx.clone();
    let (mut queue_open, mut pr_open, mut huey_open) = (true, true, true);
    // Whatever Huey's panes show now (nothing is sent twice).
    push_huey_sources(&state, &mut last_sent);

    loop {
        tokio::select! {
            result = huey_rx.changed(), if huey_open => {
                if result.is_err() {
                    huey_open = false;
                    if !(queue_open || pr_open) { break; }
                } else {
                    // A change in Huey (a click, a run) always repaints: forget what
                    // was last sent, which a direct push or a closed pane may have
                    // left stale, so a rebind can never be swallowed as a repeat.
                    last_sent.retain(|_, (content, _, _)| {
                        !matches!(content, PaneContentWire::Document { .. })
                    });
                    push_huey_sources(&state, &mut last_sent);
                }
            }
            result = queue_rx.changed(), if queue_open => {
                if result.is_err() {
                    // Sender dropped: stop watching it. The task ends only when
                    // every channel it watches is gone.
                    queue_open = false;
                    if !(pr_open || huey_open) { break; }
                    continue;
                }
                // The queue is fleet-wide (W7 — D9): every focus's queue pane
                // repaints.
                push_for_source(&state, SOURCE_PR_QUEUE, None, &mut last_sent);
            }
            result = pr_rx.changed(), if pr_open => {
                if result.is_err() {
                    pr_open = false;
                    if !(queue_open || huey_open) { break; }
                    continue;
                }
                // W7 — D7: repaint only the focuses whose PR actually moved.
                // The channel now carries every focus's PR, so a pickup in one
                // focus would otherwise re-fetch and re-diff every focus's
                // panes — and `PrSnapshot` holds a diff of up to 500 KB, so
                // "did this tag change?" is a pointer comparison on the inner
                // `Arc`, never a deep `PartialEq`.
                let current: PrSnapshots = pr_rx.borrow_and_update().clone();
                let changed = changed_tags(&previous_prs, &current);
                previous_prs = current;
                if !changed.is_empty() {
                    // All three PR-backed sources read the same snapshot, so one
                    // watch change feeds all of them. `nostromo.get_file` is
                    // deliberately absent here: a file pane is a snapshot of a
                    // revision, and there is no channel that could tell it
                    // otherwise (W2 — D2).
                    for source in apply_layout::PR_BACKED_SOURCES {
                        push_for_source(&state, source, Some(&changed), &mut last_sent);
                    }
                }
            }
            _ = ticker.tick() => {
                reevaluate_staleness(&state, &mut last_sent);
                // Time alone changes Huey's missing-report banner.
                push_huey_sources(&state, &mut last_sent);
            }
        }
    }

    debug!("pane source broadcaster exiting — watch channels closed");
}

/// Repaint both Huey panes (an unchanged document is not sent again).
fn push_huey_sources(state: &McpSharedState, last_sent: &mut LastSent) {
    for source in [
        apply_layout::SOURCE_HUEY_REPORT,
        apply_layout::SOURCE_HUEY_CONTEXT,
    ] {
        push_for_source(state, source, None, last_sent);
    }
}

/// Re-fetch and re-broadcast content for every binding pointed at `source`,
/// skipping any pane whose `(content, freshness)` is unchanged since the last
/// push (the daemon-side half of "an idempotent push is invisible") and any
/// pane whose fetch fails (the automatic path never surfaces `Error`).
///
/// `only_tags` restricts the repaint to those focuses. `None` means every
/// focus, which is right for the fleet-wide queue and wrong for the per-focus
/// PR (W7 — D7).
fn push_for_source(
    state: &McpSharedState,
    source: &str,
    only_tags: Option<&HashSet<String>>,
    last_sent: &mut LastSent,
) {
    if !state.source_available(source) {
        return;
    }
    let Some(daemon) = &state.daemon else {
        return;
    };
    let targets: Vec<(
        String,
        String,
        Option<serde_json::Value>,
        Option<PaneAuthor>,
    )> = daemon
        .pane_registry
        .lock()
        .unwrap()
        .all_bindings()
        .into_iter()
        .filter(|(tag, _, b)| b.source == source && only_tags.is_none_or(|tags| tags.contains(tag)))
        .map(|(tag, pane_id, b)| (tag, pane_id, b.params, b.author))
        .collect();

    for (tag, pane_id, params, author) in targets {
        let Some((content, address)) = fetch_bound_content(state, &tag, source, params.as_ref())
        else {
            continue;
        };
        let fr = apply_layout::freshness(source, state, Some(&tag));
        let key = (tag.clone(), pane_id.clone());
        if last_sent.get(&key) == Some(&(content.clone(), fr.clone(), address.clone())) {
            continue;
        }
        last_sent.insert(key, (content.clone(), fr.clone(), address.clone()));
        broadcast_pane_content_as(
            daemon,
            author.as_ref(),
            &tag,
            &pane_id,
            content,
            Some(fr),
            address,
        );
    }
}

/// Re-evaluate freshness for every pane already present in `last_sent`
/// (deliberately *not* every binding — a pane that has never been pushed to
/// has nothing to re-evaluate, see the module doc comment), pushing only when
/// the `badly_stale` verdict has flipped since the last push — this is what
/// stops a source that has gone quiet from staying silently stale forever,
/// without spamming a broadcast on every tick for an unchanged verdict.
fn reevaluate_staleness(state: &McpSharedState, last_sent: &mut LastSent) {
    let Some(daemon) = &state.daemon else {
        return;
    };
    let bindings = daemon.pane_registry.lock().unwrap().all_bindings();

    for (tag, pane_id, binding) in bindings {
        let key = (tag.clone(), pane_id.clone());
        let Some((_, prev_fr, _)) = last_sent.get(&key) else {
            continue;
        };
        let source = binding.source;
        let fr = apply_layout::freshness(&source, state, Some(&tag));
        if prev_fr.badly_stale == fr.badly_stale {
            continue;
        }
        let Some((content, address)) =
            fetch_bound_content(state, &tag, &source, binding.params.as_ref())
        else {
            continue;
        };
        last_sent.insert(key, (content.clone(), fr.clone(), address.clone()));
        broadcast_pane_content_as(
            daemon,
            binding.author.as_ref(),
            &tag,
            &pane_id,
            content,
            Some(fr),
            address,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::Arc;
    use std::time::Duration;

    use chrono::{Duration as ChronoDuration, Utc};
    use serde_json::{json, Value};
    use tokio::sync::{broadcast, watch};

    use crate::data::perri_pr::{no_prs, one_pr, PrSnapshot, PrSnapshots};
    use crate::data::perri_queue::PrQueueSnapshot;
    use crate::ipc::pane_registry::{SplitPosition, REPL_PANE_ID};
    use crate::ipc::protocol::{PaneAuthor, PaneContentWire, PaneFreshness, ServerMsg};
    use crate::mcp::McpSharedState;

    // ── test helpers ─────────────────────────────────────────────────────────

    /// Return type of [`make_state`] — named so clippy's `type_complexity`
    /// lint doesn't fire on the bare tuple.
    type MakeStateResult = (
        McpSharedState,
        broadcast::Receiver<ServerMsg>,
        watch::Sender<Option<PrQueueSnapshot>>,
        watch::Sender<PrSnapshots>,
    );

    /// Build a daemon-hosted `McpSharedState` with fresh, test-owned
    /// `perri_queue_rx`/`perri_pr_rx` watch channels — a thin adapter over
    /// `test_support::daemon_test_state()` that additionally hands back the
    /// `Sender` halves so tests can push updates after the broadcaster is
    /// already running.
    fn make_state() -> MakeStateResult {
        let built = crate::mcp::test_support::daemon_test_state();
        let mut state = built.state;

        let (queue_tx, queue_rx) = watch::channel(None::<PrQueueSnapshot>);
        let (pr_tx, pr_rx) = watch::channel(no_prs());
        state.perri_queue_rx = queue_rx;
        state.perri_pr_rx = pr_rx;

        (state, built.bcast_rx, queue_tx, pr_tx)
    }

    /// Register (if needed) and bind a leaf pane split straight off "repl".
    fn bind_pane(state: &McpSharedState, tag: &str, pane_id: &str, source: &str) {
        let daemon = state.daemon.as_ref().unwrap();
        let mut reg = daemon.pane_registry.lock().unwrap();
        if !reg.contains(tag) {
            reg.init_focus(tag);
        }
        if reg.pane_ids(tag).iter().all(|p| p.as_str() != pane_id) {
            reg.create_pane(tag, pane_id, SplitPosition::Right, REPL_PANE_ID)
                .unwrap();
        }
        reg.bind_source(tag, pane_id, source);
    }

    fn queue_item(repo: &str, number: u64, title: &str) -> Value {
        json!({ "repo": repo, "number": number, "title": title, "author": "alice",
                "bucket": "requested", "ci_state": "success", "url": "https://example.com" })
    }

    fn queue_snapshot(
        items: Vec<Value>,
        stale: bool,
        generated_at: Option<chrono::DateTime<Utc>>,
    ) -> PrQueueSnapshot {
        serde_json::from_value(json!({
            "generated_at": generated_at,
            "items": items,
            "stale": stale,
            "error": null
        }))
        .unwrap()
    }

    fn pr_snapshot(repo: &str, number: u64, title: &str) -> PrSnapshot {
        serde_json::from_value(json!({
            "pr_number": number, "repo": repo, "title": title,
            "author": "alice", "url": "https://example.com", "diff": "",
            "stale": false, "error": null, "additions": 1, "deletions": 1,
            "changed_files": 1, "head_sha": "abc123", "diff_too_large": false
        }))
        .unwrap()
    }

    /// Like [`pr_snapshot`], but with explicit `stale`/`error`/`generated_at`
    /// — used to simulate a source that is failing repeatedly while pinning
    /// `generated_at` at whatever the test wants (i.e. a correct error path
    /// that does *not* re-stamp it on every failed poll).
    fn pr_snapshot_with_status(
        repo: &str,
        number: u64,
        title: &str,
        stale: bool,
        error: Option<&str>,
        generated_at: Option<chrono::DateTime<Utc>>,
    ) -> PrSnapshot {
        serde_json::from_value(json!({
            "pr_number": number, "repo": repo, "title": title,
            "author": "alice", "url": "https://example.com", "diff": "",
            "stale": stale, "error": error, "additions": 1, "deletions": 1,
            "changed_files": 1, "head_sha": "abc123", "diff_too_large": false,
            "generated_at": generated_at
        }))
        .unwrap()
    }

    // ── broadcast_pane_content ───────────────────────────────────────────────

    #[test]
    fn broadcast_pane_content_sends_the_message_and_marks_the_pane_painted() {
        let (state, mut bcast, _qtx, _ptx) = make_state();
        {
            let daemon = state.daemon.as_ref().unwrap();
            let mut reg = daemon.pane_registry.lock().unwrap();
            reg.init_focus("perri");
            reg.create_pane("perri", "queue", SplitPosition::Right, "repl")
                .unwrap();
        }
        let daemon = state.daemon.as_ref().unwrap();
        assert!(!daemon
            .pane_registry
            .lock()
            .unwrap()
            .has_been_painted("perri", "queue"));

        broadcast_pane_content_as(
            daemon,
            None,
            "perri",
            "queue",
            PaneContentWire::Text { text: "hi".into() },
            None,
            None,
        );

        assert!(
            daemon
                .pane_registry
                .lock()
                .unwrap()
                .has_been_painted("perri", "queue"),
            "broadcast_pane_content must mark the pane painted"
        );

        match bcast.try_recv().expect("a broadcast should have been sent") {
            ServerMsg::PaneContent {
                tag,
                pane_id,
                content,
                freshness,
                address,
                ..
            } => {
                assert_eq!(tag, "perri");
                assert_eq!(pane_id, "queue");
                assert!(matches!(content, PaneContentWire::Text { text } if text == "hi"));
                assert!(freshness.is_none());
                assert!(
                    address.is_none(),
                    "broadcast_pane_content must default address to None"
                );
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }
    }

    #[test]
    fn broadcast_pane_content_attaches_the_given_freshness() {
        let (state, mut bcast, _qtx, _ptx) = make_state();
        {
            let daemon = state.daemon.as_ref().unwrap();
            let mut reg = daemon.pane_registry.lock().unwrap();
            reg.init_focus("perri");
            reg.create_pane("perri", "queue", SplitPosition::Right, "repl")
                .unwrap();
        }
        let daemon = state.daemon.as_ref().unwrap();

        let freshness = PaneFreshness {
            as_of: None,
            stale: true,
            badly_stale: true,
        };
        broadcast_pane_content_as(
            daemon,
            None,
            "perri",
            "queue",
            PaneContentWire::Text { text: "hi".into() },
            Some(freshness.clone()),
            None,
        );

        match bcast.try_recv().unwrap() {
            ServerMsg::PaneContent { freshness: f, .. } => {
                assert_eq!(f, Some(freshness));
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }
    }

    // ── broadcast_pane_content_with_address (W1 — curated-agent-views) ───────

    #[test]
    fn broadcast_pane_content_with_address_attaches_the_given_address() {
        let (state, mut bcast, _qtx, _ptx) = make_state();
        {
            let daemon = state.daemon.as_ref().unwrap();
            let mut reg = daemon.pane_registry.lock().unwrap();
            reg.init_focus("perri");
            reg.create_pane("perri", "ticket", SplitPosition::Right, "repl")
                .unwrap();
        }
        let daemon = state.daemon.as_ref().unwrap();

        let address = PaneAddress {
            anchor: None,
            emphasis: vec![],
            reason: Some("opened from the queue".into()),
        };
        broadcast_pane_content_as(
            daemon,
            None,
            "perri",
            "ticket",
            PaneContentWire::Text {
                text: "CORE-1234".into(),
            },
            None,
            Some(address.clone()),
        );

        match bcast.try_recv().unwrap() {
            ServerMsg::PaneContent { address: a, .. } => assert_eq!(a, Some(address)),
            other => panic!("expected PaneContent, got {other:?}"),
        }
    }

    #[test]
    fn last_sent_dedup_tuple_treats_an_address_only_difference_as_a_real_change() {
        // Mirrors the daemon-side dedup key `push_for_source` compares against
        // (D5): `LastSent` stores `(content, freshness, address)`, so two
        // otherwise-identical entries differing only by address must NOT
        // compare equal — an address-only change is a real change and must
        // not be silently swallowed as a duplicate.
        let content = PaneContentWire::Text { text: "hi".into() };
        let freshness = PaneFreshness::default();

        let no_address: (PaneContentWire, PaneFreshness, Option<PaneAddress>) =
            (content.clone(), freshness.clone(), None);
        let with_address: (PaneContentWire, PaneFreshness, Option<PaneAddress>) = (
            content.clone(),
            freshness.clone(),
            Some(PaneAddress {
                anchor: None,
                emphasis: vec![],
                reason: Some("flagged".into()),
            }),
        );

        assert_ne!(
            no_address, with_address,
            "an address-only difference must make the dedup tuple unequal"
        );
        assert_eq!(
            no_address,
            (content, freshness, None),
            "sanity: identical tuples (including address) must still compare equal"
        );
    }

    // ── broadcast_loading_if_first_paint ─────────────────────────────────────

    #[tokio::test]
    async fn broadcast_loading_if_first_paint_sends_on_a_never_painted_pane() {
        let (state, mut bcast, _qtx, _ptx) = make_state();
        {
            let daemon = state.daemon.as_ref().unwrap();
            let mut reg = daemon.pane_registry.lock().unwrap();
            reg.init_focus("perri");
            reg.create_pane("perri", "queue", SplitPosition::Right, "repl")
                .unwrap();
        }
        let daemon = state.daemon.as_ref().unwrap();

        let sent = broadcast_loading_if_first_paint_as(daemon, None, "perri", "queue");
        assert!(sent, "a never-painted pane must get a Loading push");

        match bcast.recv().await.expect("a broadcast") {
            ServerMsg::PaneContent {
                tag,
                pane_id,
                content,
                ..
            } => {
                assert_eq!(tag, "perri");
                assert_eq!(pane_id, "queue");
                assert!(matches!(content, PaneContentWire::Loading));
            }
            other => panic!("expected PaneContent(Loading), got {other:?}"),
        }
    }

    #[tokio::test]
    async fn broadcast_loading_if_first_paint_stays_quiet_on_an_already_painted_pane() {
        let (state, mut bcast, _qtx, _ptx) = make_state();
        {
            let daemon = state.daemon.as_ref().unwrap();
            let mut reg = daemon.pane_registry.lock().unwrap();
            reg.init_focus("perri");
            reg.create_pane("perri", "queue", SplitPosition::Right, "repl")
                .unwrap();
            reg.mark_painted("perri", "queue");
        }
        let daemon = state.daemon.as_ref().unwrap();

        let sent = broadcast_loading_if_first_paint_as(daemon, None, "perri", "queue");
        assert!(!sent, "an already-painted pane must not get a Loading push");

        assert!(
            tokio::time::timeout(Duration::from_millis(50), bcast.recv())
                .await
                .is_err(),
            "no broadcast at all for an already-painted pane"
        );
    }

    // ── bound_pane_contents ───────────────────────────────────────────────────

    #[test]
    fn bound_pane_contents_skips_a_persisted_binding_for_a_disabled_agent() {
        let (mut state, _bcast, _qtx, _ptx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");
        bind_pane(&state, "perri", "diff", "perri.get_pr_diff");
        assert!(
            !bound_pane_contents(&state).is_empty(),
            "control: enabled agent replays"
        );
        state.enabled_agents = crate::agents::EnabledAgents {
            fred: true,
            huey: true,
            perri: false,
            teri: true,
        };
        assert!(
            bound_pane_contents(&state).is_empty(),
            "bindings persisted before perri was disabled must not be fetched or replayed"
        );
    }

    #[test]
    fn a_disabled_agents_binding_is_never_fetched_only_enabled_ones_are() {
        use std::cell::RefCell;
        let (mut state, _bcast, _qtx, _ptx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");
        bind_pane(&state, "perri", "diff", "perri.get_pr_diff");
        bind_pane(&state, "perri", "conv", "perri.get_pr_conversation");
        bind_pane(&state, "perri", "file", "nostromo.get_file");
        state.enabled_agents = crate::agents::EnabledAgents {
            fred: true,
            huey: true,
            perri: false,
            teri: true,
        };
        let fetched: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let msgs = bound_pane_contents_with(&state, |_tag, source, _params| {
            fetched.borrow_mut().push(source.to_string());
            Some((PaneContentWire::Loading, None))
        });
        assert_eq!(
            *fetched.borrow(),
            ["nostromo.get_file"],
            "only the enabled agent's source is fetched"
        );
        assert_eq!(msgs.len(), 1);
    }

    #[test]
    fn bound_pane_contents_returns_one_message_per_live_binding_and_skips_repl_and_unbound() {
        let (state, _bcast, _qtx, _ptx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");
        bind_pane(&state, "perri", "diff", "perri.get_current_pr");
        {
            let daemon = state.daemon.as_ref().unwrap();
            let mut reg = daemon.pane_registry.lock().unwrap();
            // "notes" exists in the tree but is never bound to a source.
            reg.create_pane("perri", "notes", SplitPosition::Below, "queue")
                .unwrap();
        }

        let msgs = bound_pane_contents(&state);
        assert_eq!(
            msgs.len(),
            2,
            "one PaneContent per live binding, none for unbound panes or repl"
        );

        let mut saw_queue = false;
        let mut saw_diff = false;
        for msg in msgs {
            match msg {
                ServerMsg::PaneContent {
                    tag,
                    pane_id,
                    content,
                    ..
                } => {
                    assert_eq!(tag, "perri");
                    match pane_id.as_str() {
                        "queue" => {
                            saw_queue = true;
                            assert!(matches!(content, PaneContentWire::PrList { .. }));
                        }
                        "diff" => {
                            saw_diff = true;
                            assert!(matches!(content, PaneContentWire::Text { .. }));
                        }
                        other => panic!("must not push content for {other}"),
                    }
                }
                other => panic!("expected PaneContent, got {other:?}"),
            }
        }
        assert!(saw_queue && saw_diff);
    }

    // ── run_pane_source_broadcaster: on-change pushes ────────────────────────

    #[tokio::test]
    async fn queue_channel_change_pushes_exactly_one_pane_content_to_the_bound_pane() {
        let (state, mut bcast, queue_tx, _pr_tx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        queue_tx
            .send(Some(queue_snapshot(
                vec![queue_item("acme/web", 42, "Add widget")],
                false,
                None,
            )))
            .unwrap();

        let msg = tokio::time::timeout(Duration::from_millis(200), bcast.recv())
            .await
            .expect("a push within 200ms")
            .unwrap();
        match msg {
            ServerMsg::PaneContent {
                tag,
                pane_id,
                content,
                ..
            } => {
                assert_eq!(tag, "perri");
                assert_eq!(pane_id, "queue");
                assert!(matches!(content, PaneContentWire::PrList { .. }));
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }

        handle.abort();
    }

    #[tokio::test]
    async fn pane_bound_to_current_pr_source_is_not_pushed_when_only_the_queue_changes() {
        let (state, mut bcast, queue_tx, _pr_tx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");
        bind_pane(&state, "perri", "diff", "perri.get_current_pr");

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        queue_tx
            .send(Some(queue_snapshot(
                vec![queue_item("acme/web", 42, "Add widget")],
                false,
                None,
            )))
            .unwrap();

        // The one push we get must be for "queue", never "diff".
        let msg = tokio::time::timeout(Duration::from_millis(200), bcast.recv())
            .await
            .expect("a push within 200ms")
            .unwrap();
        match msg {
            ServerMsg::PaneContent { pane_id, .. } => assert_eq!(pane_id, "queue"),
            other => panic!("expected PaneContent, got {other:?}"),
        }

        assert!(
            tokio::time::timeout(Duration::from_millis(100), bcast.recv())
                .await
                .is_err(),
            "a pane bound to a different source must not be pushed by this change"
        );

        handle.abort();
    }

    #[tokio::test]
    async fn two_tags_bound_to_the_queue_source_each_get_their_own_addressed_push() {
        let (state, mut bcast, queue_tx, _pr_tx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");
        bind_pane(&state, "perri-a1b2c3d4", "queue", "perri.list_pr_queue");
        {
            let daemon = state.daemon.as_ref().unwrap();
            // A third tag exists but has no binding to this source at all.
            daemon
                .pane_registry
                .lock()
                .unwrap()
                .init_focus("no-queue-binding");
        }

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        queue_tx
            .send(Some(queue_snapshot(
                vec![queue_item("acme/web", 42, "Add widget")],
                false,
                None,
            )))
            .unwrap();

        let mut seen_tags = std::collections::HashSet::new();
        for _ in 0..2 {
            match tokio::time::timeout(Duration::from_millis(200), bcast.recv())
                .await
                .expect("a push within 200ms")
                .unwrap()
            {
                ServerMsg::PaneContent {
                    tag,
                    pane_id,
                    content,
                    ..
                } => {
                    assert_eq!(pane_id, "queue");
                    assert!(matches!(content, PaneContentWire::PrList { .. }));
                    seen_tags.insert(tag);
                }
                other => panic!("expected PaneContent, got {other:?}"),
            }
        }
        assert_eq!(
            seen_tags,
            ["perri".to_string(), "perri-a1b2c3d4".to_string()]
                .into_iter()
                .collect()
        );

        assert!(
            tokio::time::timeout(Duration::from_millis(100), bcast.recv())
                .await
                .is_err(),
            "no third push — in particular nothing addressed to the unbound tag"
        );

        handle.abort();
    }

    #[tokio::test]
    async fn identical_snapshot_sent_twice_produces_no_second_broadcast() {
        let (state, mut bcast, queue_tx, _pr_tx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        let snapshot = queue_snapshot(vec![queue_item("acme/web", 42, "Add widget")], false, None);
        queue_tx.send(Some(snapshot.clone())).unwrap();
        let _ = tokio::time::timeout(Duration::from_millis(200), bcast.recv())
            .await
            .expect("first push")
            .unwrap();

        // Re-send the identical value. `watch::Sender::send` marks the
        // channel changed regardless of equality, so this exercises the
        // daemon-side content+freshness dedup, not tokio::watch's own
        // change-detection.
        queue_tx.send(Some(snapshot)).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(300), bcast.recv())
                .await
                .is_err(),
            "an identical snapshot must not produce a second broadcast"
        );

        handle.abort();
    }

    // ── staleness ─────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn stale_data_past_five_minutes_gets_flagged_badly_stale() {
        tokio::time::pause();
        let (state, mut bcast, queue_tx, _pr_tx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        let stale_since = Utc::now() - ChronoDuration::minutes(6);
        queue_tx
            .send(Some(queue_snapshot(vec![], true, Some(stale_since))))
            .unwrap();

        // Give the ~30s staleness-check tick (STALENESS_TICK) at least one
        // chance to run, whether or not the badly-stale verdict is actually
        // produced by the on-change handler or by that periodic tick.
        tokio::time::advance(Duration::from_secs(31)).await;

        let msg = tokio::time::timeout(Duration::from_millis(200), bcast.recv())
            .await
            .expect("a push carrying the badly-stale verdict")
            .unwrap();
        match msg {
            ServerMsg::PaneContent {
                tag,
                pane_id,
                freshness,
                ..
            } => {
                assert_eq!(tag, "perri");
                assert_eq!(pane_id, "queue");
                let freshness =
                    freshness.expect("freshness must be attached once data is known-stale");
                assert!(freshness.badly_stale);
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }

        // Advancing further with no state change: the verdict is unchanged,
        // so there must be no additional push (no spam).
        tokio::time::advance(Duration::from_secs(31)).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(50), bcast.recv())
                .await
                .is_err(),
            "an unchanged badly-stale verdict must not re-broadcast on every tick"
        );

        handle.abort();
    }

    #[tokio::test]
    async fn pr_source_stale_past_five_minutes_gets_flagged_badly_stale() {
        tokio::time::pause();
        let (state, mut bcast, _queue_tx, pr_tx) = make_state();
        bind_pane(&state, "perri", "diff", "perri.get_current_pr");

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        // The PR source was last genuinely fresh 6 minutes ago, and has been
        // failing on every poll since. A correct error path never re-stamps
        // `generated_at` on failure, so `as_of` stays pinned at `stale_since`
        // across every one of these retries — only simulated time moves.
        let stale_since = Utc::now() - ChronoDuration::minutes(6);
        for _ in 0..4 {
            pr_tx
                .send(crate::data::perri_pr::one_pr(
                    "perri",
                    pr_snapshot_with_status(
                        "acme/web",
                        42,
                        "Add widget",
                        true,
                        Some("boom"),
                        Some(stale_since),
                    ),
                ))
                .unwrap();
            tokio::time::advance(Duration::from_secs(30)).await;
        }

        let mut saw_badly_stale = false;
        while let Ok(Ok(msg)) = tokio::time::timeout(Duration::from_millis(200), bcast.recv()).await
        {
            match msg {
                ServerMsg::PaneContent {
                    tag,
                    pane_id,
                    content,
                    freshness,
                    ..
                } => {
                    assert_eq!(tag, "perri");
                    assert_eq!(pane_id, "diff");
                    assert!(matches!(content, PaneContentWire::Text { .. }));
                    if freshness
                        .expect("freshness must be attached once data is known-stale")
                        .badly_stale
                    {
                        saw_badly_stale = true;
                    }
                }
                other => panic!("expected PaneContent, got {other:?}"),
            }
        }

        assert!(
            saw_badly_stale,
            "a PR source stuck in a repeated-failure loop for over five minutes \
             (with `generated_at` never re-stamped by the error path) must \
             eventually be flagged badly_stale"
        );

        handle.abort();
    }

    #[tokio::test]
    async fn recovering_from_badly_stale_pushes_freshness_with_badly_stale_false() {
        tokio::time::pause();
        let (state, mut bcast, queue_tx, _pr_tx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        let stale_since = Utc::now() - ChronoDuration::minutes(6);
        queue_tx
            .send(Some(queue_snapshot(vec![], true, Some(stale_since))))
            .unwrap();
        tokio::time::advance(Duration::from_secs(31)).await;

        let msg = tokio::time::timeout(Duration::from_millis(200), bcast.recv())
            .await
            .expect("the badly-stale push")
            .unwrap();
        match msg {
            ServerMsg::PaneContent { freshness, .. } => {
                assert!(freshness.expect("freshness attached").badly_stale);
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }

        // Recovery: a fresh snapshot arrives.
        queue_tx
            .send(Some(queue_snapshot(
                vec![queue_item("acme/web", 42, "Add widget")],
                false,
                Some(Utc::now()),
            )))
            .unwrap();

        let msg = tokio::time::timeout(Duration::from_millis(200), bcast.recv())
            .await
            .expect("a recovery push")
            .unwrap();
        match msg {
            ServerMsg::PaneContent {
                content, freshness, ..
            } => {
                assert!(matches!(content, PaneContentWire::PrList { .. }));
                let freshness = freshness.expect("freshness must still be attached");
                assert!(
                    !freshness.badly_stale,
                    "recovered data must clear the badly-stale flag"
                );
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }

        handle.abort();
    }

    #[tokio::test]
    async fn source_that_never_produced_good_data_is_badly_stale_immediately() {
        tokio::time::pause();
        let (state, mut bcast, queue_tx, _pr_tx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        // stale: true, generated_at: None — the source has never produced
        // good data at all, unlike the "aged out" case above.
        queue_tx
            .send(Some(queue_snapshot(vec![], true, None)))
            .unwrap();
        tokio::time::advance(Duration::from_secs(31)).await;

        let msg = tokio::time::timeout(Duration::from_millis(200), bcast.recv())
            .await
            .expect("an immediate badly-stale push")
            .unwrap();
        match msg {
            ServerMsg::PaneContent { freshness, .. } => {
                let freshness = freshness.expect("freshness must be attached");
                assert!(
                    freshness.badly_stale,
                    "no as_of at all must read as badly stale right away, not after a delay"
                );
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }

        handle.abort();
    }

    #[tokio::test]
    async fn transient_staleness_under_five_minutes_never_flags_badly_stale() {
        tokio::time::pause();
        let (state, mut bcast, queue_tx, _pr_tx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        // A transient failure only ~30s old — nowhere near the 5-minute
        // threshold — must stay quiet through one missed staleness-check cycle.
        let recent = Utc::now() - ChronoDuration::seconds(30);
        queue_tx
            .send(Some(queue_snapshot(vec![], true, Some(recent))))
            .unwrap();
        tokio::time::advance(Duration::from_secs(31)).await;

        let mut saw_any = false;
        while let Ok(Ok(msg)) = tokio::time::timeout(Duration::from_millis(50), bcast.recv()).await
        {
            saw_any = true;
            if let ServerMsg::PaneContent {
                freshness: Some(f), ..
            } = msg
            {
                assert!(
                    !f.badly_stale,
                    "a transient ~30s-old failure must not be flagged badly stale"
                );
            }
        }
        let _ = saw_any; // whether a content push happens at all isn't the point here.

        handle.abort();
    }

    #[tokio::test]
    async fn the_staleness_repaint_of_a_pane_a_session_bound_keeps_naming_its_author() {
        let (state, mut bcast, queue_tx, _pr_tx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");
        let author = PaneAuthor {
            tag: "teri".into(),
            local_only: true,
        };
        state
            .daemon
            .as_ref()
            .unwrap()
            .pane_registry
            .lock()
            .unwrap()
            .bind_source_authored(
                "perri",
                "queue",
                "perri.list_pr_queue",
                None,
                Some(author.clone()),
            );
        queue_tx
            .send(Some(queue_snapshot(
                vec![],
                true,
                Some(Utc::now() - ChronoDuration::minutes(6)),
            )))
            .unwrap();
        // The last push said "not badly stale"; the source has since aged out.
        let mut last_sent: LastSent = HashMap::new();
        last_sent.insert(
            ("perri".to_string(), "queue".to_string()),
            (
                PaneContentWire::Text { text: "old".into() },
                PaneFreshness {
                    as_of: None,
                    stale: false,
                    badly_stale: false,
                },
                None,
            ),
        );

        reevaluate_staleness(&state, &mut last_sent);

        match bcast.try_recv().expect("the staleness repaint was sent") {
            ServerMsg::PaneContent {
                freshness,
                author: a,
                ..
            } => {
                assert!(freshness.expect("freshness").badly_stale);
                assert_eq!(
                    a,
                    Some(author),
                    "a repaint of a pane a session bound must keep that session's audience"
                );
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn automatic_broadcaster_never_sends_loading_or_error_content() {
        tokio::time::pause();
        let (state, mut bcast, queue_tx, pr_tx) = make_state();
        bind_pane(&state, "perri", "queue", "perri.list_pr_queue");
        bind_pane(&state, "perri", "diff", "perri.get_current_pr");

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        queue_tx
            .send(Some(queue_snapshot(
                vec![queue_item("acme/web", 42, "Add widget")],
                false,
                Some(Utc::now()),
            )))
            .unwrap();
        pr_tx
            .send(one_pr("perri", pr_snapshot("acme/web", 42, "Add widget")))
            .unwrap();
        tokio::time::advance(Duration::from_secs(31)).await;

        queue_tx
            .send(Some(queue_snapshot(
                vec![],
                true,
                Some(Utc::now() - ChronoDuration::minutes(10)),
            )))
            .unwrap();
        tokio::time::advance(Duration::from_secs(61)).await;

        let mut checked_any = false;
        while let Ok(Ok(msg)) = tokio::time::timeout(Duration::from_millis(50), bcast.recv()).await
        {
            if let ServerMsg::PaneContent { content, .. } = msg {
                checked_any = true;
                assert!(
                    matches!(
                        content,
                        PaneContentWire::PrList { .. } | PaneContentWire::Text { .. }
                    ),
                    "automatic broadcaster must never send Loading/Error, got {content:?}"
                );
            }
        }
        assert!(checked_any, "expected at least one push during this run");

        handle.abort();
    }

    // ── perri.get_pr_conversation (W3 — curated-agent-views) ─────────────────

    #[tokio::test]
    async fn pr_channel_change_pushes_exactly_one_pane_content_to_a_pane_bound_to_pr_conversation()
    {
        let (state, mut bcast, _qtx, pr_tx) = make_state();
        bind_pane(&state, "perri", "conversation", SOURCE_PR_CONVERSATION);

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        pr_tx
            .send(one_pr("perri", pr_snapshot("acme/web", 42, "Add widget")))
            .unwrap();

        let msg = tokio::time::timeout(Duration::from_millis(200), bcast.recv())
            .await
            .expect("a push within 200ms")
            .unwrap();
        match msg {
            ServerMsg::PaneContent {
                tag,
                pane_id,
                content,
                ..
            } => {
                assert_eq!(tag, "perri");
                assert_eq!(pane_id, "conversation");
                assert!(matches!(content, PaneContentWire::PrConversation { .. }));
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }

        handle.abort();
    }

    #[tokio::test]
    async fn a_single_pr_watch_change_pushes_all_three_pr_backed_sources_when_all_three_are_bound()
    {
        let (state, mut bcast, _qtx, pr_tx) = make_state();
        bind_pane(&state, "perri", "diff_text", SOURCE_CURRENT_PR);
        bind_pane(&state, "perri", "diff_structured", SOURCE_PR_DIFF);
        bind_pane(&state, "perri", "conversation", SOURCE_PR_CONVERSATION);

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        pr_tx
            .send(one_pr("perri", pr_snapshot("acme/web", 42, "Add widget")))
            .unwrap();

        let mut seen_panes = std::collections::HashSet::new();
        for _ in 0..3 {
            match tokio::time::timeout(Duration::from_millis(200), bcast.recv())
                .await
                .expect("a push within 200ms")
                .unwrap()
            {
                ServerMsg::PaneContent { tag, pane_id, .. } => {
                    assert_eq!(tag, "perri");
                    seen_panes.insert(pane_id);
                }
                other => panic!("expected PaneContent, got {other:?}"),
            }
        }
        assert_eq!(
            seen_panes,
            [
                "diff_text".to_string(),
                "diff_structured".to_string(),
                "conversation".to_string()
            ]
            .into_iter()
            .collect(),
            "one PR-watch change must push all three PR-backed sources, each exactly once"
        );

        assert!(
            tokio::time::timeout(Duration::from_millis(100), bcast.recv())
                .await
                .is_err(),
            "no fourth push"
        );

        handle.abort();
    }

    // ── a PR pickup in one focus repaints only that focus (W7 — D7) ──────────
    //
    // The headline efficiency property of per-focus isolation. `PrSnapshots`
    // now carries every focus's PR and a `PrSnapshot` holds a diff of up to
    // 500 KB, so a pickup in one focus must not re-fetch and re-diff every
    // other focus's panes. The whole of what makes that true is one
    // argument: `push_for_source(..., Some(&changed), ...)`. Passing `None`
    // is a silent regression to pre-W7 fleet-wide fan-out — everything still
    // works, the only symptom is the work.
    //
    // Read the sentinel pane below before assuming it is decoration.
    // `push_for_source` dedupes against `last_sent`, so a fan-out over an
    // *already-painted* pane whose snapshot `Arc` was carried forward
    // recomputes the identical content and freshness, is swallowed by that
    // dedup, and never reaches the wire. A test that watched only the
    // already-painted pane would therefore stay green with the filter
    // deleted, which is the trap this comment exists to keep the next reader
    // out of. A pane bound *after* that first paint has no `last_sent` entry
    // to be deduped against, so it is the one place the wasted fan-out
    // actually surfaces — and it is an ordinary state, not a contrivance:
    // `apply_layout` binds a pane every time an operator reshapes a focus.

    /// A published `PrSnapshots` generation from `(tag, Arc<PrSnapshot>)`
    /// pairs.
    ///
    /// Takes the `Arc`s rather than the snapshots deliberately.
    /// `changed_tags` compares inner pointers, never contents, so carrying a
    /// focus's *same* `Arc` into the next generation is the only way to say
    /// "this focus did not change" — an equal-looking rebuild reads as a
    /// change (deliberately: the conservative direction costs one redundant
    /// fetch that `last_sent` then dedups).
    fn generation(entries: Vec<(&str, Arc<PrSnapshot>)>) -> PrSnapshots {
        Arc::new(
            entries
                .into_iter()
                .map(|(tag, snap)| (tag.to_owned(), snap))
                .collect(),
        )
    }

    #[tokio::test]
    async fn a_pr_pickup_in_one_focus_repaints_that_focus_and_never_touches_another_focuss_panes() {
        let (state, mut bcast, _qtx, pr_tx) = make_state();
        bind_pane(&state, "perri", "diff", SOURCE_PR_DIFF);
        bind_pane(&state, "operations", "diff", SOURCE_PR_DIFF);

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        // Generation 1: each focus holds its own PR, and each pane takes its
        // first paint from it — which is what warms the dedup path.
        let untouched = Arc::new(pr_snapshot("acme/api", 7, "the operations PR"));
        pr_tx
            .send(generation(vec![
                ("perri", Arc::new(pr_snapshot("acme/web", 42, "Add widget"))),
                ("operations", Arc::clone(&untouched)),
            ]))
            .unwrap();

        let mut first_painted = std::collections::HashSet::new();
        for _ in 0..2 {
            match tokio::time::timeout(Duration::from_millis(200), bcast.recv())
                .await
                .expect("both focuses' panes take a first paint from generation 1")
                .unwrap()
            {
                ServerMsg::PaneContent { tag, pane_id, .. } => {
                    assert_eq!(pane_id, "diff");
                    first_painted.insert(tag);
                }
                other => panic!("expected PaneContent, got {other:?}"),
            }
        }
        assert_eq!(
            first_painted,
            ["perri".to_string(), "operations".to_string()]
                .into_iter()
                .collect(),
            "generation 1 adds a PR to both focuses, so both panes must be painted"
        );
        // Wait for silence before binding the sentinel, so this test can
        // never race the broadcaster's own walk of `PR_BACKED_SOURCES` for
        // generation 1 (`perri.get_pr_conversation` is the last of the three)
        // and mistake that pass's push for the fan-out under test.
        assert!(
            tokio::time::timeout(Duration::from_millis(150), bcast.recv())
                .await
                .is_err(),
            "generation 1 has exactly two bound panes to paint and must produce exactly two \
             pushes"
        );

        // The sentinel: a pane appears in the focus that is about to *not*
        // change. See this test's preamble for why the already-painted pane
        // above cannot carry this assertion on its own.
        bind_pane(&state, "operations", "conversation", SOURCE_PR_CONVERSATION);

        // Generation 2: only "perri" picked up a different PR. "operations"
        // carries its same `Arc` forward, which is precisely what says "this
        // focus did not change".
        pr_tx
            .send(generation(vec![
                (
                    "perri",
                    Arc::new(pr_snapshot("acme/web", 99, "A different PR")),
                ),
                ("operations", Arc::clone(&untouched)),
            ]))
            .unwrap();

        // The focus whose PR moved is repainted. Asserted in the same test as
        // the silence below on purpose: without it, a broadcaster that
        // delivered nothing at all would pass.
        match tokio::time::timeout(Duration::from_millis(200), bcast.recv())
            .await
            .expect("the focus whose PR actually moved must still be repainted")
            .unwrap()
        {
            ServerMsg::PaneContent { tag, pane_id, .. } => {
                assert_eq!(tag, "perri");
                assert_eq!(pane_id, "diff");
            }
            other => panic!("expected PaneContent, got {other:?}"),
        }

        // ...and the focus that didn't move is not touched at all: neither
        // its painted pane nor the sentinel that has never been painted.
        while let Ok(Ok(msg)) = tokio::time::timeout(Duration::from_millis(150), bcast.recv()).await
        {
            if let ServerMsg::PaneContent { tag, pane_id, .. } = msg {
                panic!(
                    "one focus's PR pickup repainted {tag}/{pane_id}, a pane belonging to a \
                     focus whose PR did not change — this is the pre-W7 fleet-wide fan-out, \
                     which re-fetches and re-diffs every focus's panes (up to 500 KB of diff \
                     each) for one focus's change"
                );
            }
        }

        handle.abort();
    }

    // ── nostromo.get_file is deliberately not watch-driven (W2 — D2) ─────────

    #[tokio::test]
    async fn pane_bound_to_get_file_source_is_never_repainted_by_the_pr_watch_channel() {
        let (state, mut bcast, _qtx, pr_tx) = make_state();
        // Binding "file" to nostromo.get_file with no params is fine here: the
        // broadcaster's on-change handlers never dispatch this source at all,
        // so there is nothing to fetch and nothing to fail.
        bind_pane(&state, "cody", "file", "nostromo.get_file");
        // A control pane on a genuinely watch-driven source, so this test also
        // proves the broadcaster is alive and reacting to this exact change —
        // silence alone wouldn't distinguish "correctly excluded" from "the
        // broadcaster never ran".
        bind_pane(&state, "cody", "diff", "perri.get_current_pr");

        let handle = tokio::spawn(run_pane_source_broadcaster(
            state.clone(),
            state.perri_queue_rx.clone(),
            state.perri_pr_rx.clone(),
        ));

        // Seeded for `cody`, the focus both panes belong to. After W7 a PR is a
        // property of a focus, so seeding some *other* focus here would leave
        // the control pane correctly unpainted and the test could no longer
        // tell "get_file was excluded" from "the broadcaster never ran".
        pr_tx
            .send(one_pr("cody", pr_snapshot("acme/web", 42, "Add widget")))
            .unwrap();

        // The control pane gets its push...
        let msg = tokio::time::timeout(Duration::from_millis(200), bcast.recv())
            .await
            .expect("a push within 200ms")
            .unwrap();
        match msg {
            ServerMsg::PaneContent { pane_id, .. } => assert_eq!(pane_id, "diff"),
            other => panic!("expected PaneContent, got {other:?}"),
        }

        // ...and nothing else follows — in particular, nothing for "file".
        assert!(
            tokio::time::timeout(Duration::from_millis(100), bcast.recv())
                .await
                .is_err(),
            "a pane bound to nostromo.get_file must never be repainted by the PR watch channel"
        );

        handle.abort();
    }
}
// ── H6-9: a disabled Huey is neither fetched, replayed nor repainted ─────────

#[cfg(test)]
mod huey_disabled_tests {
    use super::*;
    use crate::mcp::test_support::daemon_test_state;

    fn huey_off(state: &mut McpSharedState) {
        state.enabled_agents.huey = false;
    }

    /// A daemon state whose `huey` focus is bound, as the daemon seeds it.
    fn seeded() -> crate::mcp::test_support::DaemonTestState {
        let built = daemon_test_state();
        built.pane_registry.lock().unwrap().init_focus("huey");
        built
    }

    #[test]
    fn h6_9_a_disabled_hueys_persisted_bindings_are_not_replayed() {
        let mut built = seeded();
        huey_off(&mut built.state);
        assert!(!built.state.source_available("huey.report"));
        assert!(!built.state.source_available("huey.context"));
        assert!(
            bound_pane_contents(&built.state).is_empty(),
            "no PaneContent for a binding to a disabled agent's source"
        );
        // The bindings themselves are left alone, to be honoured on re-enable.
        let reg = built.pane_registry.lock().unwrap();
        assert!(reg.binding_for("huey", "report").is_some());
        assert!(reg.binding_for("huey", "context").is_some());
    }

    #[test]
    fn h6_9_a_disabled_hueys_bindings_are_not_repainted() {
        let mut built = seeded();
        huey_off(&mut built.state);
        repaint_bound_panes(&built.state);
        assert!(
            built.bcast_rx.try_recv().is_err(),
            "nothing is broadcast for a disabled agent's panes"
        );
    }

    #[test]
    fn h6_9_a_disabled_hueys_document_is_never_fetched() {
        use std::cell::RefCell;
        let mut built = seeded();
        huey_off(&mut built.state);
        let fetched: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let msgs = bound_pane_contents_with(&built.state, |_tag, source, _params| {
            fetched.borrow_mut().push(source.to_string());
            None
        });
        assert!(msgs.is_empty());
        assert!(
            fetched.borrow().is_empty(),
            "fetched {:?}",
            fetched.borrow()
        );
    }

    #[tokio::test]
    async fn h6_9_a_pane_action_on_a_disabled_huey_is_an_unknown_action() {
        let mut built = seeded();
        huey_off(&mut built.state);
        let reply = pane_action(&built.state, "huey", "report", "report.today").await;
        match reply {
            ServerMsg::PaneActionResult {
                ok,
                message,
                open_url,
                ..
            } => {
                assert!(!ok);
                assert_eq!(message.as_deref(), Some("unknown_action"));
                assert_eq!(open_url, None);
            }
            other => panic!("expected PaneActionResult, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn h6_3_a_pane_action_on_a_pane_not_bound_to_huey_is_an_unknown_action() {
        let built = daemon_test_state();
        {
            let mut reg = built.pane_registry.lock().unwrap();
            reg.init_focus("perri");
            reg.create_pane(
                "perri",
                "queue",
                crate::ipc::pane_registry::SplitPosition::Right,
                crate::ipc::pane_registry::REPL_PANE_ID,
            )
            .unwrap();
            reg.bind_source("perri", "queue", "perri.list_pr_queue");
        }
        for (tag, pane) in [("perri", "queue"), ("perri", "nope"), ("nobody", "report")] {
            let reply = pane_action(&built.state, tag, pane, "report.today").await;
            let ServerMsg::PaneActionResult {
                tag: t,
                pane_id,
                action_id,
                ok,
                message,
                ..
            } = reply
            else {
                panic!("expected PaneActionResult");
            };
            assert_eq!(
                (t.as_str(), pane_id.as_str(), action_id.as_str()),
                (tag, pane, "report.today"),
                "the answer names what was asked"
            );
            assert!(!ok, "{tag}/{pane}");
            assert_eq!(message.as_deref(), Some("unknown_action"), "{tag}/{pane}");
        }
    }
}
