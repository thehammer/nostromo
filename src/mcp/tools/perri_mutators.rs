//! MCP tool handlers for Perri-specific mutations.
//!
//! ## Tools
//! - `perri.load_pr({ number, repo, highlights? })`
//! - `perri.clear_current_pr()`
//! - `perri.set_selected_index({ index })`
//! - `perri.get_selected_index()`
//!
//! ## Hosting
//!
//! Each handler branches on `state.daemon`:
//!
//! - **Daemon-hosted** (`nostromd`): `load_pr`/`clear_current_pr` write
//!   through [`crate::data::perri_current_pr`], signal the native sources' refresh channels,
//!   and push `ServerMsg::PaneContent` broadcasts for the caller's live
//!   PR-content pane(s) (and, for `clear_current_pr`, its queue pane),
//!   resolved from the focus's actual pane tree rather than a fixed
//!   `diff`/`queue` vocabulary (see [`resolve_perri_targets`]), via
//!   [`super::apply_layout::fetch`], so rendering can never disagree with
//!   `apply_layout`/`refresh_pane_content`. `set_selected_index`/
//!   `get_selected_index` read/write an agent-scoped
//!   `Arc<AtomicUsize>` on `DaemonMcpBackend::perri` — it moves no GUI
//!   highlight (see `PerriDaemonState` doc comment).
//! - **Not daemon-hosted**: every handler answers
//!   `{"error": "not_supported", "detail": "requires nostromd"}`.

use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::sync::watch;
use tracing::warn;

use crate::data::{perri_current_pr, perri_pr::PrSnapshots};
use crate::ipc::pane_registry::PaneRegistry;
use crate::ipc::protocol::{PaneAuthor, PaneContentWire, PaneFreshness};
use crate::mcp::pane_sources::{broadcast_loading_if_first_paint_as, broadcast_pane_content_as};
use crate::mcp::state::DaemonMcpBackend;
use crate::mcp::state::McpSharedState;
use crate::mcp::tools::apply_layout::{self, SOURCE_CURRENT_PR, SOURCE_PR_QUEUE};
use crate::mcp::tools::pane_scope;
use crate::mcp::tools::show;

// ── handlers ─────────────────────────────────────────────────────────────────

/// Handle `perri.load_pr({ number, repo, highlights? })`.
pub async fn load_pr(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
    let number = match args.get("number").and_then(|v| v.as_u64()) {
        Some(n) if n > 0 => n,
        _ => return json!({ "error": "invalid_args", "detail": "missing or invalid number" }),
    };
    let repo = match args.get("repo").and_then(|v| v.as_str()) {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => return json!({ "error": "invalid_args", "detail": "missing repo" }),
    };
    if let Err(e) = perri_current_pr::validate_repo_slug(&repo) {
        return json!({ "error": e.code(), "detail": e.to_string() });
    }
    let highlights = args
        .get("highlights")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    // ── daemon-hosted path ──────────────────────────────────────────────────
    if let Some(daemon) = &state.daemon {
        return load_pr_daemon(
            state,
            daemon,
            args,
            pty_id,
            number,
            &repo,
            highlights.as_deref(),
        )
        .await;
    }

    json!({ "error": "not_supported", "detail": "requires nostromd" })
}

/// Handle `perri.clear_current_pr()`.
pub async fn clear_current_pr(state: &McpSharedState, args: &Value, pty_id: Option<&str>) -> Value {
    // ── daemon-hosted path ──────────────────────────────────────────────────
    if let Some(daemon) = &state.daemon {
        return clear_current_pr_daemon(state, daemon, args, pty_id).await;
    }

    json!({ "error": "not_supported", "detail": "requires nostromd" })
}

/// Handle `perri.set_selected_index({ index })`.
pub async fn set_selected_index(
    state: &McpSharedState,
    args: &Value,
    _pty_id: Option<&str>,
) -> Value {
    let index = match args.get("index").and_then(|v| v.as_u64()) {
        Some(n) => n as usize,
        None => return json!({ "error": "invalid_args", "detail": "missing or invalid index" }),
    };

    // ── daemon-hosted path ──────────────────────────────────────────────────
    // Clamp exactly as `PerriView::set_selected_pr_index` does: to `len - 1`,
    // or `0` when the queue is empty. This is an agent-scoped in-memory cell —
    // it moves no GUI highlight (see `PerriDaemonState` doc comment).
    if let Some(daemon) = &state.daemon {
        let len = state
            .perri_queue_rx
            .borrow()
            .as_ref()
            .map(|s| s.items.len() + s.hidden.len())
            .unwrap_or(0);
        let clamped = if len == 0 { 0 } else { index.min(len - 1) };
        daemon.perri.selected_index.store(clamped, Ordering::SeqCst);
        return json!({ "ok": true });
    }

    json!({ "error": "not_supported", "detail": "requires nostromd" })
}

/// Handle `perri.get_selected_index()`.
pub async fn get_selected_index(state: &McpSharedState, _pty_id: Option<&str>) -> Value {
    // ── daemon-hosted path ──────────────────────────────────────────────────
    if let Some(daemon) = &state.daemon {
        return json!({ "index": daemon.perri.selected_index.load(Ordering::SeqCst) });
    }

    json!({ "error": "not_supported", "detail": "requires nostromd" })
}

// ── daemon-hosted implementations ───────────────────────────────────────────

/// Daemon branch of `perri.load_pr`. See the module doc comment and plan
/// design decisions D1/D3/D4/D5 for the shape of this logic.
async fn load_pr_daemon(
    state: &McpSharedState,
    daemon: &DaemonMcpBackend,
    args: &Value,
    pty_id: Option<&str>,
    number: u64,
    repo: &str,
    highlights: Option<&str>,
) -> Value {
    let Some(state_dir) = daemon.perri.state_dir.clone() else {
        return json!({
            "error": "not_supported",
            "detail": "perri.load_pr requires the daemon's Perri state_dir to be configured",
        });
    };

    // W7 — D4. The tag is resolved *before* anything is written, and a caller
    // that names no focus and can't be placed in one is refused outright.
    //
    // Pre-W7 this write came first and the tag was resolved afterwards, which
    // was survivable only because the pin was machine-wide: an unattributable
    // caller still moved the one slot everybody read. Now the pin *is* the
    // focus's, so a pickup with no focus would pin nothing any surface will
    // ever show while returning a plain `ok: true` — the "reports success,
    // paints nothing" failure this project keeps rediscovering. The PRD makes
    // the honest refusal a hard criterion.
    //
    // `unidentified_caller` is the established code at every other
    // `target_tag` site; this is not a new one.
    let Some(tag) = apply_layout::target_tag(args, pty_id).map(|s| s.to_string()) else {
        return json!({
            "error": "unidentified_caller",
            "detail": "perri.load_pr pins the PR under review to a focus; pass `view_id` or connect with a pty_id",
        });
    };
    // Perri's own tools keep working across focuses (the coordinator loads a PR
    // in Perri's focus): never refused for it. What this causes to be shown is
    // still stamped with the caller as its author (T7).
    //
    // `highlights` is the exception: it is free text the caller wrote, pushed
    // as pane content into whatever focus `view_id` names, so it is agent-
    // authored pane content like `set_pane_content`'s and takes the same
    // own-focus rule (or the QA flag). Refused before anything is written,
    // unbound or sent. An unidentified caller is refused `unidentified_caller`.
    let author = if highlights.is_some() {
        match pane_scope::authorize(daemon, "perri.load_pr", pty_id, &tag) {
            Ok(author) => Some(author),
            Err(refusal) => return refusal,
        }
    } else {
        Some(pane_scope::author_of_caller(daemon, pty_id))
    };

    if let Err(e) = perri_current_pr::write_pointer(&state_dir, &tag, number, repo, highlights) {
        // A tag that isn't a safe filename is the caller's error, not an I/O
        // one — say which. `PinError::code` is the one place that mapping
        // lives; this used to be `e.starts_with("invalid_tag")` here and
        // again in `clear_current_pr`, which made the prefix inside a prose
        // message into API.
        return json!({ "error": e.code(), "detail": e.to_string() });
    }

    // Refetch exactly this focus's pin (D2) — no other focus's PR changed.
    if let Some(tx) = &daemon.perri.pr_refresh_tx {
        // A closed channel is not a nicety to ignore: it means the
        // `PerriPrNativeSource` task has exited, which `run()` does outright
        // when `build_client()` fails (no gh token, unreadable hosts.yml). No
        // refetch will happen, now or ever, and the settle wait below is
        // about to spend `settle_timeout` discovering that.
        if let Err(e) = tx.send(Some(tag.clone())) {
            warn!("perri.load_pr could not request a refetch for `{tag}`: the PR source task is gone ({e})");
        }
    }

    // R8 (W5 — curated-agent-views): the PR under review just moved, so the
    // previous review's `file`/`ticket` tabs and any other PR's
    // conversation/diff close. Done before any content push below, so the
    // operator never sees the new PR's content sitting beside the old PR's
    // evidence. A no-op for a focus with no curated regions, which is every
    // focus still driving `perri-standard` through the raw tools.
    //
    // D1 (fix-gui-pr-pickup-detail-region): that teardown can empty the
    // tabbed detail region entirely, and `reset_for_pr_change` removes an
    // emptied region rather than leave it lingering (D5) — with no
    // `nostromo.show` call to follow (the GUI's "click a PR row" path calls
    // only `load_pr`), nothing would ever rebuild it. So: rebuild it exactly
    // when the reset just made it disappear — it existed a moment ago and
    // does not now. A region that *survives* the reset (e.g. a paramless
    // `pr_diff` tab whose identity already fell back to whatever PR just
    // became current) needs no rebuild; recreating on top of it would push
    // fresh content into a pane that's already correctly tracking the new
    // PR. A focus that never had a detail region gets nothing conjured into
    // it, and `perri-standard` (no such region at all) is untouched either
    // way.
    let had_review_tabs = show::has_review_tabs(daemon, &tag);
    show::reset_for_pr_change(daemon, &tag, Some((repo, number)));
    // In a Perri focus loading a PR opens nothing: the user opens its
    // conversation, diff or ticket from the queue row.
    let perri_focus = show::is_perri_focus(daemon, &tag);
    if !perri_focus && had_review_tabs && !show::has_review_tabs(daemon, &tag) {
        show::recreate_detail_region_for_pr(daemon, author.as_ref(), &tag, repo, number);
    }

    // D1/D2: resolve which of the focus's *live* panes load_pr may push its
    // plain-text summary/highlights to, from the freshly pruned tree/bindings
    // — never a fixed template vocabulary. Must run after the reset above, so
    // resolution sees the pruned tree, not one about to be torn down. W7 — D4
    // removed the old "no resolvable tag" degrade path: an unattributable
    // caller is refused above, before anything is written, so by here the tag
    // always names a focus and `targets` is that focus's real panes (possibly
    // none, which is D2's curated-focus case and not an error).
    let targets: Vec<String> = {
        let reg = daemon.pane_registry.lock().unwrap();
        load_pr_targets(&reg, &tag)
    };

    let mut warnings = Vec::new();
    let mut pending: Option<SnapshotWait> = None;

    match highlights {
        Some(text) => {
            // D4: highlights are agent-authored final content — sever each
            // target pane's live binding, or the broadcaster would clobber
            // them with the plain rendered summary within seconds.
            {
                let mut reg = daemon.pane_registry.lock().unwrap();
                for pane in &targets {
                    reg.unbind_source(&tag, pane);
                }
            }
            // D3: highlights are the pane's final content — no fetch, no wait.
            push_content_to_all(
                daemon,
                author.as_ref(),
                &tag,
                &targets,
                PaneContentWire::Text {
                    text: text.to_string(),
                },
                None,
                &mut warnings,
            );
        }
        None => {
            // D4: no highlights — each target renders straight from
            // perri.get_current_pr, so keep (or re-establish) that binding.
            {
                let mut reg = daemon.pane_registry.lock().unwrap();
                for pane in &targets {
                    reg.bind_source_authored(&tag, pane, SOURCE_CURRENT_PR, None, author.clone());
                }
            }
            push_content_to_all(
                daemon,
                author.as_ref(),
                &tag,
                &targets,
                PaneContentWire::Loading,
                None,
                &mut warnings,
            );

            let mut pr_rx = state.perri_pr_rx.clone();
            let matched = wait_for_matching_snapshot(
                &mut pr_rx,
                &tag,
                repo,
                number,
                daemon.perri.settle_timeout,
            )
            .await;

            if matched == SnapshotWait::Matched {
                match apply_layout::fetch(
                    SOURCE_CURRENT_PR,
                    state,
                    apply_layout::FetchArgs {
                        tag: Some(&tag),
                        ..Default::default()
                    },
                ) {
                    Ok(content) => {
                        let fr = apply_layout::freshness(SOURCE_CURRENT_PR, state, Some(&tag));
                        push_content_to_all(
                            daemon,
                            author.as_ref(),
                            &tag,
                            &targets,
                            content,
                            Some(fr),
                            &mut warnings,
                        );
                    }
                    Err(e) => {
                        for pane in &targets {
                            warnings.push(json!({ "pane_id": pane, "error": e.code() }));
                        }
                        push_content_to_all(
                            daemon,
                            author.as_ref(),
                            &tag,
                            &targets,
                            PaneContentWire::Error {
                                message: format!(
                                    "perri.load_pr: perri.get_current_pr fetch failed ({})",
                                    e.code()
                                ),
                            },
                            None,
                            &mut warnings,
                        );
                    }
                }
            } else {
                pending = Some(matched);
                push_content_to_all(
                    daemon,
                    author.as_ref(),
                    &tag,
                    &targets,
                    PaneContentWire::Text {
                        text: format!("Fetching {repo}#{number}\u{2026} (still loading)"),
                    },
                    None,
                    &mut warnings,
                );
            }
        }
    }

    // D5: coherence win — if the loaded PR is in the current queue, move the
    // agent-scoped selected index to it. Leave it unchanged otherwise.
    // The pane's order: every row, in the fixed group order.
    if let Some(idx) = super::perri::all_rows(state).iter().position(|row| {
        row["repo"].as_str() == Some(repo) && row["number"].as_u64() == Some(number)
    }) {
        daemon.perri.selected_index.store(idx, Ordering::SeqCst);
    }

    // D3: report which panes were actually targeted — empty when this focus
    // has real PR-content panes but none of them a valid load_pr destination
    // (D2's curated-focus consequence, not an error). Since W7 — D4 there is
    // no unresolvable-tag case left to report emptily for; that caller was
    // already refused.
    let mut result = json!({ "ok": true, "pane_ids": &targets });
    // Where the PR stands in Perri's queue, when the ledger knows it.
    if let Some(status) = super::perri::queue_status(state, repo, number) {
        result["queue_status"] = status;
    }
    if perri_focus {
        result["views_opened"] = json!(false);
        result["note"] = json!("Perri focus: loading a PR opens no view; the user opens Conversation, Diff or Ticket from the queue row.");
    }
    if let Some(wait) = pending {
        // The machine-readable field has to carry the distinction, not just
        // the prose. `pending: true` for a `SourceGone` said "in flight,
        // retry" while the detail beside it said "nothing is in flight and
        // retrying will not help" — and an agent branching on the field
        // (which is exactly what this tool's descriptor and
        // `docs/mcp/tools.md` tell it to do) retried forever against a source
        // that would never answer.
        //
        // So `pending` keeps its documented meaning — "a fetch is in flight"
        // — and `retryable` carries the rest. The two appear together and
        // only when the refetch did *not* settle, which makes the presence of
        // `retryable` mean "this did not settle" and its value mean "could it
        // ever". A settled refetch (the normal case) has neither.
        let (in_flight, retryable, detail) = match wait {
            // Unreachable — `Matched` doesn't set `pending` — but spelled out
            // rather than `unreachable!()`, since a panic in a tool handler is
            // a worse outcome than a slightly odd string.
            SnapshotWait::Matched => (false, false, format!("refetch for {repo}#{number} settled")),
            // Nothing is in flight and nothing ever will be: the
            // `PerriPrNativeSource` task has exited. Both flags false is the
            // only honest answer, and `retryable: false` is what stops the
            // retry loop.
            SnapshotWait::SourceGone => (
                false,
                false,
                format!(
                    "refetch for {repo}#{number} was never started: the Perri PR source is not \
                     running, so nothing is in flight and retrying will not help"
                ),
            ),
            // The fetch may yet land — asking again later is reasonable.
            SnapshotWait::TimedOut => (
                true,
                true,
                format!(
                    "refetch for {repo}#{number} still in flight after {:?}",
                    daemon.perri.settle_timeout
                ),
            ),
        };
        result["pending"] = json!(in_flight);
        result["retryable"] = json!(retryable);
        result["detail"] = json!(detail);
    }
    if !warnings.is_empty() {
        result["warnings"] = json!(warnings);
    }
    result
}

/// Daemon branch of `perri.clear_current_pr`.
async fn clear_current_pr_daemon(
    state: &McpSharedState,
    daemon: &DaemonMcpBackend,
    args: &Value,
    pty_id: Option<&str>,
) -> Value {
    let Some(state_dir) = daemon.perri.state_dir.clone() else {
        return json!({
            "error": "not_supported",
            "detail": "perri.clear_current_pr requires the daemon's Perri state_dir to be configured",
        });
    };

    // W7 — D4, same as `load_pr`: resolve the focus before touching anything.
    // Clearing "the PR under review" with no focus to clear it *for* would,
    // pre-W7, have wiped whichever focus happened to hold the global slot.
    let Some(tag) = apply_layout::target_tag(args, pty_id).map(|s| s.to_string()) else {
        return json!({
            "error": "unidentified_caller",
            "detail": "perri.clear_current_pr clears one focus's PR under review; pass `view_id` or connect with a pty_id",
        });
    };
    // As in `load_pr`: not refused across focuses, but stamped with its author.
    let author = Some(pane_scope::author_of_caller(daemon, pty_id));

    if let Err(e) = perri_current_pr::clear_pointer(&state_dir, &tag) {
        return json!({ "error": e.code(), "detail": e.to_string() });
    }
    if let Err(e) = perri_current_pr::touch_queue_dirty(&state_dir) {
        return json!({ "error": e.code(), "detail": e.to_string() });
    }

    // Same channels, same failure, same reporting standard as `load_pr` above:
    // a closed channel means the source task has exited, so the refresh will
    // never happen. `load_pr` has a six-line comment explaining why that must
    // not be swallowed; discarding it nineteen lines away here was the only
    // thing that made these two look different.
    if let Some(tx) = &daemon.perri.pr_refresh_tx {
        if let Err(e) = tx.send(Some(tag.clone())) {
            warn!("perri.clear_current_pr could not request a refetch for `{tag}`: the PR source task is gone ({e})");
        }
    }
    if let Some(tx) = &daemon.perri.queue_refresh_tx {
        if let Err(e) = tx.send(()) {
            warn!("perri.clear_current_pr could not request a queue refresh: the PR queue source task is gone ({e})");
        }
    }

    // R8 (W5 — curated-agent-views): nothing is under review any more, so
    // every curated review tab closes and the detail region goes with its last
    // one. The queue is a singleton belonging to no PR and is never closed.
    // Must run *before* resolving targets below: this is what prunes closed
    // panes (and their bindings) out of the tree, so the resolver never
    // targets a pane that's about to disappear.
    let closed: Vec<String> = show::reset_for_pr_change(daemon, &tag, None);

    let mut warnings = Vec::new();

    // D1/D2: resolve which of the focus's *live* panes hold PR content and
    // which hold the queue, from the freshly pruned tree/bindings — never
    // from a fixed template vocabulary. A curated focus's surviving paramless
    // PR pane (Context 2) and `perri-standard`'s fixed `diff`/`queue` panes
    // both fall out of this for free.
    let (pr_panes, queue_panes) = {
        let reg = daemon.pane_registry.lock().unwrap();
        let targets = resolve_perri_targets(&reg, &tag);
        (targets.pr, targets.queue)
    };

    // D4: a pane already bound to a PR-backed source stays bound to it — the
    // placeholder is that source's own empty state (the same string
    // `fetch(SOURCE_CURRENT_PR, ..)` returns for a no-PR snapshot), so the
    // pane goes live again the instant a PR loads. Only an *unbound* survivor
    // (D2's legacy `perri-standard` case, left behind by
    // `perri.load_pr({highlights})`'s `unbind_source`) gets (re)bound here —
    // never repurpose a pane already bound to `perri.get_pr_diff` /
    // `perri.get_pr_conversation` onto a different source.
    {
        let mut reg = daemon.pane_registry.lock().unwrap();
        for pane in &pr_panes {
            if reg.source_for(&tag, pane).is_none() {
                reg.bind_source_authored(&tag, pane, SOURCE_CURRENT_PR, None, author.clone());
            }
        }
        for pane in &queue_panes {
            reg.bind_source_authored(&tag, pane, SOURCE_PR_QUEUE, None, author.clone());
        }
    }

    push_content_to_all(
        daemon,
        author.as_ref(),
        &tag,
        &pr_panes,
        PaneContentWire::Text {
            text: apply_layout::NO_PR_LOADED_PLACEHOLDER.to_string(),
        },
        None,
        &mut warnings,
    );

    if !queue_panes.is_empty() {
        push_content_to_all(
            daemon,
            author.as_ref(),
            &tag,
            &queue_panes,
            PaneContentWire::Loading,
            None,
            &mut warnings,
        );
        // Fetch once, push the same content to every queue pane — there is
        // only ever one queue pane per focus today, but nothing here assumes
        // that.
        match apply_layout::fetch(SOURCE_PR_QUEUE, state, apply_layout::FetchArgs::default()) {
            Ok(content) => {
                let fr = apply_layout::freshness(SOURCE_PR_QUEUE, state, Some(&tag));
                push_content_to_all(
                    daemon,
                    author.as_ref(),
                    &tag,
                    &queue_panes,
                    content,
                    Some(fr),
                    &mut warnings,
                );
            }
            Err(e) => {
                for pane in &queue_panes {
                    warnings.push(json!({ "pane_id": pane, "error": e.code() }));
                    push_pane_content(
                        daemon,
                        author.as_ref(),
                        &tag,
                        pane,
                        PaneContentWire::Error {
                            message: format!(
                                "perri.clear_current_pr: perri.list_pr_queue fetch failed ({})",
                                e.code()
                            ),
                        },
                        None,
                        &mut warnings,
                    );
                }
            }
        }
    }

    let mut result = json!({
        "ok": true,
        "cleared": pr_panes,
        "queue": queue_panes,
        "closed": closed,
    });
    if !warnings.is_empty() {
        result["warnings"] = json!(warnings);
    }
    result
}

/// Which of `tag`'s live panes currently hold PR-review content, and which
/// hold the review queue — resolved from the focus's actual tree and
/// bindings (D1), so this is correct for any layout template, including one
/// this code has never heard of: a schema-declared pane is bound by
/// `apply_layout` and therefore resolves here for free.
///
/// The two literal ids in the `None` arms are the one narrow legacy bridge
/// (D2), scoped to a pane with *no* binding at all: `perri.load_pr` with
/// `highlights` deliberately severs the `diff` pane's binding
/// (`unbind_source`, see `load_pr_daemon` above) so agent-authored highlights
/// aren't clobbered by the live broadcaster, and a `clear_current_pr` right
/// after that must still treat that pane as PR content. A curated focus never
/// has a pane literally named `diff`/`queue` with no binding, so this can't
/// fire there.
///
/// `current_pr` is the narrower subset of `pr` that `perri.load_pr` may
/// target: only a pane bound to `SOURCE_CURRENT_PR` itself (plus the same
/// unbound-legacy-`diff` bridge). A pane bound to `perri.get_pr_diff` /
/// `perri.get_pr_conversation` is real PR content — it belongs in `pr`, which
/// `clear_current_pr` uses to decide what to blank out — but it renders
/// structured Diff/Conversation content, so `load_pr`'s plain-text
/// summary/highlights must never be pushed there: that would be a
/// content-kind mismatch, and the source's own broadcaster would clobber the
/// pushed text again within seconds anyway (see `perri_pr_diff_poll_secs`).
#[derive(Debug, Default, PartialEq, Eq)]
struct PerriTargets {
    pr: Vec<String>,
    current_pr: Vec<String>,
    queue: Vec<String>,
}

fn resolve_perri_targets(reg: &PaneRegistry, tag: &str) -> PerriTargets {
    let mut out = PerriTargets::default();
    for pane_id in reg.pane_ids(tag) {
        match reg.source_for(tag, &pane_id) {
            Some(s) if s == SOURCE_CURRENT_PR => {
                out.pr.push(pane_id.clone());
                out.current_pr.push(pane_id);
            }
            Some(s) if apply_layout::PR_BACKED_SOURCES.contains(&s) => out.pr.push(pane_id),
            Some(s) if s == SOURCE_PR_QUEUE => out.queue.push(pane_id),
            Some(_) => {} // file / ticket: not PR content
            None if pane_id == "diff" => {
                out.pr.push(pane_id.clone());
                out.current_pr.push(pane_id);
            }
            None if pane_id == "queue" => out.queue.push(pane_id),
            None => {} // repl, or an unbound agent-authored pane
        }
    }
    out
}

/// Which of `tag`'s live panes `perri.load_pr` should push its plain-text
/// summary/highlights to (D2): [`PerriTargets::current_pr`] — see that
/// field's doc comment for why it's narrower than `pr`.
///
/// When `current_pr` is empty there are two different reasons, and they
/// degrade differently:
///
/// - The focus has *other* live PR-content panes (`pr` is non-empty) — a
///   genuinely curated focus whose diff/conversation tabs just aren't bound
///   to `SOURCE_CURRENT_PR`. There is honestly nowhere for the summary to go
///   (Q2, unanswered here), so the correct behavior is silence: return no
///   targets, and `load_pr_daemon` pushes nothing and warns nothing.
/// - The focus has *no* PR-content pane of any kind (`pr` is also empty) AND no
///   queue pane — a bare/pre-layout focus, not a deliberately curated one. Falling back to
///   the legacy canonical `"diff"` name here preserves the existing
///   `unknown_pane` warning for a genuinely broken caller instead of going
///   silent on it too.
fn load_pr_targets(reg: &PaneRegistry, tag: &str) -> Vec<String> {
    let targets = resolve_perri_targets(reg, tag);
    if !targets.current_pr.is_empty() {
        targets.current_pr
    } else if targets.pr.is_empty() && targets.queue.is_empty() {
        // A focus with neither PR panes NOR a queue pane is bare/pre-layout:
        // keep the legacy `"diff"` fallback so a genuinely broken caller still
        // gets its `unknown_pane` warning. A queue pane means a curated layout
        // that simply hasn't built its PR tabs yet (`load_pr` precedes
        // `nostromo.show` in the prescribed flow) — silence, not a warning.
        vec!["diff".to_string()]
    } else {
        Vec::new()
    }
}

// ── shared daemon helpers ───────────────────────────────────────────────────

/// Push `content` to `pane_id` within `tag`'s pane tree — but only when the
/// registry actually has that pane registered for `tag` (D7). A resolved tag
/// with no such pane degrades to a `warnings` entry instead of failing the
/// call or broadcasting to a pane that doesn't exist.
///
/// `tag` is a plain `&str`, not an `Option`: since W7 — D4 both entry points
/// refuse an unattributable caller before anything is written, so "no tag at
/// all" cannot reach here. This used to take an `Option` and degrade to a
/// `pane_push: unidentified_caller` warning, a branch no caller could reach —
/// the type now says so, and the compiler keeps it true.
///
/// Delegates the actual send to the D5 choke point: a `Loading` push goes
/// through [`broadcast_loading_if_first_paint`] (so a pane that's already
/// showing content never sees a spinner), everything else goes through
/// [`broadcast_pane_content_as`] with the given `freshness`.
fn push_pane_content(
    daemon: &DaemonMcpBackend,
    author: Option<&PaneAuthor>,
    tag: &str,
    pane_id: &str,
    content: PaneContentWire,
    freshness: Option<PaneFreshness>,
    warnings: &mut Vec<Value>,
) {
    let known = daemon
        .pane_registry
        .lock()
        .unwrap()
        .pane_ids(tag)
        .iter()
        .any(|p| p == pane_id);

    if known {
        if matches!(content, PaneContentWire::Loading) {
            broadcast_loading_if_first_paint_as(daemon, author, tag, pane_id);
        } else {
            broadcast_pane_content_as(daemon, author, tag, pane_id, content, freshness, None);
        }
    } else if !warnings
        .iter()
        .any(|w| w.get("pane_id").and_then(|v| v.as_str()) == Some(pane_id))
    {
        warnings.push(json!({ "pane_id": pane_id, "skipped": "unknown_pane" }));
    }
}

/// [`push_pane_content`], broadcast to every pane in `targets` — the
/// "one fetched/composed value, N destination panes" shape shared by
/// `load_pr_daemon`'s highlights/loading/fetched/pending pushes and
/// `clear_current_pr_daemon`'s placeholder/queue pushes.
fn push_content_to_all(
    daemon: &DaemonMcpBackend,
    author: Option<&PaneAuthor>,
    tag: &str,
    targets: &[String],
    content: PaneContentWire,
    freshness: Option<PaneFreshness>,
    warnings: &mut Vec<Value>,
) {
    for pane in targets {
        push_pane_content(
            daemon,
            author,
            tag,
            pane,
            content.clone(),
            freshness.clone(),
            warnings,
        );
    }
}

/// Poll `rx` (a clone of `McpSharedState::perri_pr_rx`) until it publishes a
/// snapshot whose `(repo, pr_number)` matches the request, or `timeout`
/// elapses. Checks the already-published value first, so a snapshot for the
/// right PR that's already sitting in the channel resolves immediately
/// without waiting for a change. A snapshot for the right PR that carries an
/// `error` still counts as a match — that's a real (if unhappy) answer, not
/// something to keep waiting past.
///
/// Keyed on `tag` (W7 — D3): the channel now carries every focus's PR, so
/// "some snapshot in there matches" would let focus A's `load_pr` settle the
/// instant focus B happened to be reviewing the same PR — reporting a fetch
/// complete that hadn't started.
async fn wait_for_matching_snapshot(
    rx: &mut watch::Receiver<PrSnapshots>,
    tag: &str,
    repo: &str,
    number: u64,
    timeout: Duration,
) -> SnapshotWait {
    fn matches(snaps: &PrSnapshots, tag: &str, repo: &str, number: u64) -> bool {
        matches!(snaps.get(tag), Some(s) if s.repo == repo && s.pr_number == Some(number))
    }

    if matches(&rx.borrow(), tag, repo, number) {
        return SnapshotWait::Matched;
    }

    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return SnapshotWait::TimedOut;
        }
        match tokio::time::timeout(remaining, rx.changed()).await {
            Ok(Ok(())) => {
                if matches(&rx.borrow(), tag, repo, number) {
                    return SnapshotWait::Matched;
                }
            }
            Ok(Err(_)) => return SnapshotWait::SourceGone,
            Err(_) => return SnapshotWait::TimedOut,
        }
    }
}

/// Why [`wait_for_matching_snapshot`] stopped waiting.
///
/// `SourceGone` and `TimedOut` used to collapse into one `false`, and the
/// caller reported both as "still in flight". They are opposites: a timeout
/// means the fetch may yet land and asking again is reasonable, while a
/// dropped sender means the `PerriPrNativeSource` task has exited — `run()`
/// returns outright when `build_client()` fails — so nothing is in flight and
/// nothing ever will be. Telling an agent to wait for that is telling it to
/// wait forever.
///
/// `load_pr_daemon` reports the distinction on the wire as two fields, which
/// are the machine-readable half of the same statement made in
/// `perri.load_pr`'s descriptor and in `docs/mcp/tools.md` — all three must
/// say the same thing:
///
/// | variant       | `pending` | `retryable` |
/// |---------------|-----------|-------------|
/// | `Matched`     | *absent*  | *absent*    |
/// | `TimedOut`    | `true`    | `true`      |
/// | `SourceGone`  | `false`   | `false`     |
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SnapshotWait {
    /// A snapshot for this focus and this PR was published.
    Matched,
    /// The PR source's `watch::Sender` was dropped: the task is gone.
    /// Reported as `pending: false, retryable: false` — retrying can never help.
    SourceGone,
    /// `settle_timeout` elapsed with the snapshot still unpublished.
    /// Reported as `pending: true, retryable: true` — it may yet land.
    TimedOut,
}

// ── tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::perri_pr::{no_prs, one_pr, PrSnapshot};
    use crate::data::perri_queue::PrQueueSnapshot;
    use crate::ipc::pane_registry::PaneRegistry;
    use crate::ipc::protocol::{PaneTree, ServerMsg, SplitDirection};
    use crate::ipc::SessionManager;
    use crate::mcp::{DaemonMcpBackend, PerriDaemonState};
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};
    use tempfile::TempDir;
    use tokio::sync::broadcast;

    /// The daemon-backed `McpSharedState` innards shared by every
    /// `make_*_daemon_state` variant below: a real registry and session store
    /// on a temp dir (so no test ever touches `~/.claude/state/perri`), and a
    /// broadcast sender the caller subscribes to *after* seeding a layout —
    /// otherwise the seeding call's own `FocusLayout`/`PaneContent`
    /// broadcasts would show up in every test's first `recv()`.
    fn build_daemon_state(tmp: &TempDir) -> (McpSharedState, broadcast::Sender<ServerMsg>) {
        let perri_state_dir = tmp.path().join("perri-state");
        let pane_registry = Arc::new(Mutex::new(PaneRegistry::with_store_path(
            tmp.path().join("panes.json"),
        )));
        let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            tmp.path().join("sessions.json"),
        )));
        let (broadcast_tx, _rx) = broadcast::channel(64);

        let backend = DaemonMcpBackend {
            pane_registry,
            session_mgr,
            broadcast_tx: broadcast_tx.clone(),
            perri: PerriDaemonState {
                state_dir: Some(perri_state_dir),
                pr_refresh_tx: None,
                queue_refresh_tx: None,
                selected_index: Arc::new(AtomicUsize::new(0)),
                settle_timeout: Duration::from_millis(50),
            },
            decisions: Arc::new(Mutex::new(
                crate::ipc::decisions::DecisionRegistry::default(),
            )),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: crate::terminal::TerminalAgentApi::in_memory(),
            pane_policy: Default::default(),
            visuals: Default::default(),
        };
        (McpSharedState::for_daemon(backend), broadcast_tx)
    }

    /// Build a daemon-hosted `McpSharedState`, apply `layout_name` to the
    /// "perri" focus, and subscribe to broadcasts *after* seeding — otherwise
    /// the seeding call's own `FocusLayout`/`PaneContent` broadcasts would
    /// show up in every test's first `recv()`.
    async fn make_daemon_state_with_layout(
        layout_name: &str,
    ) -> (McpSharedState, TempDir, broadcast::Receiver<ServerMsg>) {
        let tmp = TempDir::new().unwrap();
        let (state, broadcast_tx) = build_daemon_state(&tmp);

        let _ = apply_layout::apply_layout(&state, &json!({ "name": layout_name }), Some("perri"))
            .await;

        let bcast = broadcast_tx.subscribe();
        (state, tmp, bcast)
    }

    /// Build a daemon-hosted `McpSharedState` seeded with the standard
    /// queue/diff/repl layout ("perri-standard") so pane-existence checks
    /// (D7) pass by default.
    async fn make_daemon_state() -> (McpSharedState, TempDir, broadcast::Receiver<ServerMsg>) {
        make_daemon_state_with_layout("perri-standard").await
    }

    /// Like [`make_daemon_state`], but seeded with `perri-curated`'s starting
    /// layout (a bound `queue`, a `repl`, no detail region yet) — the W5
    /// curated-agent-views focus shape `resolve_perri_targets` must resolve
    /// correctly, instead of only the legacy fixed `diff`/`queue` names
    /// `perri-standard` happens to also produce.
    async fn make_curated_daemon_state() -> (McpSharedState, TempDir, broadcast::Receiver<ServerMsg>)
    {
        make_daemon_state_with_layout("perri-curated").await
    }

    /// Add a `detail` region to `tag`'s curated tree with two review tabs:
    /// `detail.0` bound *paramless* to `perri.get_pr_diff` (the survivor case
    /// — `derive::pr_identity` falls back to whatever is under review, so
    /// once a clear makes that `None` too, the tab has no PR identity at all
    /// and R8 doesn't recognise it as a stale review tab), and `detail.1`
    /// bound *with params* naming a PR that a clear's `new_pr: None` can
    /// never match (the stale case — see
    /// `placement::reset_for_pr_change`/D5's `(repo, number) == new_pr`
    /// check).
    fn seed_curated_detail_tabs(state: &McpSharedState, tag: &str) {
        let reg = state.daemon.as_ref().unwrap().pane_registry.clone();
        let mut reg = reg.lock().unwrap();
        reg.set_layout(
            tag,
            &json!({ "tree": PaneTree::Split {
                direction: SplitDirection::Vertical,
                children: vec![
                    PaneTree::Leaf { pane_id: "queue".into() },
                    PaneTree::Tabs {
                        children: vec![
                            PaneTree::Leaf { pane_id: "detail.0".into() },
                            PaneTree::Leaf { pane_id: "detail.1".into() },
                        ],
                        labels: vec!["A".into(), "B".into()],
                        active: 0,
                        region: Some("detail".into()),
                    },
                    PaneTree::Leaf { pane_id: "repl".into() },
                ],
                ratios: vec![0.3, 0.4, 0.3],
            }}),
        )
        .unwrap();
        reg.bind_source(tag, "queue", SOURCE_PR_QUEUE);
        reg.bind_source(tag, "detail.0", apply_layout::SOURCE_PR_DIFF);
        reg.bind_source_with_params(
            tag,
            "detail.1",
            apply_layout::SOURCE_PR_DIFF,
            Some(json!({ "repo": "acme/other", "number": 7 })),
        );
    }

    /// Every message currently sitting in `bcast`, without waiting.
    /// `clear_current_pr_daemon`/`load_pr_daemon` never `.await` between a
    /// broadcast send and returning, so by the time the handler's future
    /// resolves, every message it sent is already in the channel — no need
    /// to race a timeout against a background task the way `recv_pane_content`
    /// does for the app's own event loop.
    fn drain_broadcasts(bcast: &mut broadcast::Receiver<ServerMsg>) -> Vec<ServerMsg> {
        let mut out = Vec::new();
        while let Ok(msg) = bcast.try_recv() {
            out.push(msg);
        }
        out
    }

    fn seed_queue(state: &mut McpSharedState, items: Value) {
        let snapshot: PrQueueSnapshot = serde_json::from_value(json!({
            "generated_at": null, "items": items, "stale": false, "error": null
        }))
        .unwrap();
        let (_tx, rx) = watch::channel(Some(snapshot));
        state.perri_queue_rx = rx;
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

    async fn recv_pane_content(
        bcast: &mut broadcast::Receiver<ServerMsg>,
    ) -> (String, PaneContentWire) {
        match tokio::time::timeout(Duration::from_millis(500), bcast.recv())
            .await
            .expect("a PaneContent broadcast within 500ms")
            .unwrap()
        {
            ServerMsg::PaneContent {
                pane_id, content, ..
            } => (pane_id, content),
            other => panic!("expected PaneContent, got {other:?}"),
        }
    }

    // ── load_pr ──────────────────────────────────────────────────────────────

    #[tokio::test]
    async fn load_pr_with_highlights_writes_pointer_and_pushes_text_once() {
        let (state, tmp, mut bcast) = make_daemon_state().await;

        let args = json!({ "number": 42, "repo": "acme/web", "highlights": "check auth" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert!(result.get("pending").is_none());

        let content = std::fs::read_to_string(
            perri_current_pr::pin_path(&tmp.path().join("perri-state"), "perri").unwrap(),
        )
        .unwrap();
        let parsed: Value = serde_json::from_str(&content).unwrap();
        assert_eq!(parsed["number"], 42);
        assert_eq!(parsed["repo"], "acme/web");
        assert!(tmp.path().join("perri-state/current-pr.dirty").exists());

        let (pane_id, content) = recv_pane_content(&mut bcast).await;
        assert_eq!(pane_id, "diff");
        match content {
            PaneContentWire::Text { text } => assert_eq!(text, "check auth"),
            other => panic!("expected Text, got {other:?}"),
        }

        // Highlights are final content — no second broadcast follows.
        assert!(
            tokio::time::timeout(Duration::from_millis(100), bcast.recv())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn load_pr_signals_pr_refresh_exactly_once() {
        let (mut state, _tmp, _bcast) = make_daemon_state().await;
        let (refresh_tx, mut refresh_rx) = tokio::sync::mpsc::unbounded_channel::<Option<String>>();
        if let Some(daemon) = &mut state.daemon {
            daemon.perri.pr_refresh_tx = Some(refresh_tx);
        }

        let args = json!({ "number": 42, "repo": "acme/web", "highlights": "notes" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);

        assert!(refresh_rx.try_recv().is_ok(), "expected exactly one signal");
        assert!(
            refresh_rx.try_recv().is_err(),
            "expected exactly one signal, found a second"
        );
    }

    #[tokio::test]
    async fn load_pr_no_highlights_with_snapshot_already_published() {
        let (mut state, _tmp, mut bcast) = make_daemon_state().await;

        let (_tx, pr_rx) =
            watch::channel(one_pr("perri", pr_snapshot("acme/web", 42, "Add widget")));
        state.perri_pr_rx = pr_rx;

        let args = json!({ "number": 42, "repo": "acme/web" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert!(result.get("pending").is_none());
        // "absent means settled": a `Matched` wait must not carry a
        // `retryable` verdict at all — there's nothing to retry.
        assert!(result.get("retryable").is_none());

        // make_daemon_state() already painted "diff" via the perri-standard
        // apply_layout call, so D5 suppresses the Loading push here — the
        // pane goes straight to its final content.
        let (pane_id, content) = recv_pane_content(&mut bcast).await;
        assert_eq!(pane_id, "diff");
        match content {
            PaneContentWire::Text { text } => {
                assert!(text.contains("Add widget"));
                assert!(text.contains("acme/web#42"));
            }
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn load_pr_no_highlights_snapshot_arrives_during_wait() {
        let (mut state, _tmp, mut bcast) = make_daemon_state().await;

        let (tx, pr_rx) = watch::channel(no_prs());
        state.perri_pr_rx = pr_rx;
        // Increase settle_timeout for this test so the delayed send lands
        // well inside the window.
        if let Some(daemon) = &mut state.daemon {
            daemon.perri.settle_timeout = Duration::from_secs(2);
        }

        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let _ = tx.send(one_pr("perri", pr_snapshot("acme/web", 42, "Add widget")));
        });

        let args = json!({ "number": 42, "repo": "acme/web" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert!(result.get("pending").is_none());
        // "absent means settled" — see the sibling assertion in
        // `load_pr_no_highlights_with_snapshot_already_published`.
        assert!(result.get("retryable").is_none());

        // make_daemon_state() already painted "diff" via the perri-standard
        // apply_layout call, so D5 suppresses the Loading push here.
        let (_pane_id, content) = recv_pane_content(&mut bcast).await; // final
        match content {
            PaneContentWire::Text { text } => assert!(text.contains("Add widget")),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn load_pr_no_highlights_times_out_leaves_pane_on_text_not_loading() {
        let (mut state, _tmp, mut bcast) = make_daemon_state().await;
        // A *live* sender that is kept alive for the whole test (bound to
        // `_tx`, which only drops at the end of this function) but never
        // publishes a matching snapshot. This is what makes the wait a
        // genuine elapsed-settle-timeout (`SnapshotWait::TimedOut`) rather
        // than a dropped-sender one (`SnapshotWait::SourceGone`, covered by
        // `load_pr_no_highlights_source_task_gone_reports_not_retryable`
        // below).
        //
        // Under W7, `McpSharedState::for_test` keeps its `perri_pr_tx`
        // alive (`src/mcp/state.rs`), so the default `perri_pr_rx` would
        // also time out rather than report `SourceGone`. The explicit
        // override stays anyway: it makes this test's mechanics independent
        // of that harness detail, and its name and intent match what it
        // actually exercises.
        let (_tx, pr_rx) = watch::channel(crate::data::perri_pr::no_prs());
        state.perri_pr_rx = pr_rx;

        let args = json!({ "number": 99, "repo": "acme/web" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert_eq!(result["pending"], true);
        assert_eq!(
            result["retryable"], true,
            "a genuine settle-timeout (the source may still be alive and fetching) \
             must be reported as retryable, unlike a dead source"
        );

        // make_daemon_state() already painted "diff" via the perri-standard
        // apply_layout call, so D5 suppresses the Loading push here — the
        // pane goes straight to the "still loading" placeholder text.
        let (_pane_id, content) = recv_pane_content(&mut bcast).await; // final
        match content {
            PaneContentWire::Text { text } => assert!(text.contains("acme/web#99")),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    /// The counterpart to the `TimedOut` case above: the `PerriPrNativeSource`
    /// task has exited (its `watch::Sender` dropped — e.g. `build_client()`
    /// failed in `run()`), so no fetch is in flight and none ever will be
    /// without a daemon restart. An agent that only checks `pending` can't
    /// tell this apart from "still loading, ask again shortly" and would
    /// retry forever; `retryable: false` is the signal that distinguishes
    /// them. The pushed pane content is unchanged from the `TimedOut` case —
    /// only the reported fields differ.
    #[tokio::test]
    async fn load_pr_no_highlights_source_task_gone_reports_not_retryable() {
        let (mut state, _tmp, mut bcast) = make_daemon_state().await;
        let (tx, pr_rx) = watch::channel(crate::data::perri_pr::no_prs());
        drop(tx); // the source task's sender is gone before the wait even starts
        state.perri_pr_rx = pr_rx;

        let args = json!({ "number": 99, "repo": "acme/web" });
        let result = load_pr(&state, &args, Some("perri")).await;

        assert_eq!(result["ok"], true);
        assert_eq!(
            result["pending"], false,
            "a dead source is not 'still fetching' — pending must be false, not true"
        );
        assert_eq!(
            result["retryable"], false,
            "retrying can never help once the source task itself is gone"
        );

        // Same placeholder text as the TimedOut case — only pending/retryable
        // differ, the pane content path is shared.
        let (_pane_id, content) = recv_pane_content(&mut bcast).await; // final
        match content {
            PaneContentWire::Text { text } => assert!(text.contains("acme/web#99")),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn load_pr_rejects_invalid_args() {
        let (state, tmp, _bcast) = make_daemon_state().await;

        for args in [
            json!({ "repo": "acme/web" }),
            json!({ "number": 0, "repo": "acme/web" }),
            json!({ "number": 1 }),
            json!({ "number": 1, "repo": "org/repo;rm -rf /" }),
        ] {
            let result = load_pr(&state, &args, Some("perri")).await;
            assert_eq!(result["error"], "invalid_args", "args: {args}");
        }

        assert!(!tmp.path().join("perri-state/current-pr.json").exists());
    }

    /// A `view_id` that isn't a safe filename is the *caller's* error, and the
    /// answer has to say so. This classification used to be
    /// `e.starts_with("invalid_tag")` on a human-readable message, duplicated
    /// here and in `clear_current_pr` — so rewording the prose in
    /// `validate_tag` would have silently turned every rejected tag into
    /// `io_error`, telling an agent to retry a request that can never succeed
    /// and telling an operator the disk is broken when it isn't. The code is
    /// what a caller branches on; the `detail` still has to read the same as
    /// it always did, because that is what a human reads.
    #[tokio::test]
    async fn load_pr_blames_a_path_bearing_view_id_on_the_caller_and_not_on_the_disk() {
        let (state, tmp, _bcast) = make_daemon_state().await;

        for view_id in ["../escape", "a/b", "..", ".", "nested/../../escape"] {
            let args = json!({ "number": 42, "repo": "acme/web", "view_id": view_id });
            let result = load_pr(&state, &args, Some("perri")).await;

            assert_eq!(
                result["error"], "invalid_args",
                "a `view_id` of {view_id:?} is a malformed request, not an I/O failure: {result}"
            );
            let detail = result["detail"].as_str().unwrap_or_default();
            assert!(
                detail.starts_with("invalid_tag: "),
                "the operator-facing detail for a `view_id` of {view_id:?} must still name the \
                 tag as the problem, got {detail:?}"
            );
        }

        assert!(
            !perri_current_pr::pins_dir(&tmp.path().join("perri-state")).exists(),
            "a refused tag must be refused before anything is created on disk"
        );
    }

    /// The other direction, so the classification above cannot be satisfied by
    /// hard-coding `invalid_args`: when the tag is fine and the *disk* is what
    /// refuses, the caller must be told `io_error` — the only one of these
    /// failures that is worth retrying, and the only one that means the
    /// machine rather than the request is at fault. Induced by planting a
    /// regular file where the pins directory has to go, so the pin store fails
    /// for a reason that has nothing to do with what was asked for.
    #[tokio::test]
    async fn load_pr_blames_a_disk_that_refuses_the_pin_on_the_machine_and_not_on_the_caller() {
        let (state, tmp, _bcast) = make_daemon_state().await;
        let state_dir = tmp.path().join("perri-state");
        std::fs::create_dir_all(&state_dir).unwrap();
        std::fs::write(perri_current_pr::pins_dir(&state_dir), b"not a directory").unwrap();

        let args = json!({ "number": 42, "repo": "acme/web" });
        let result = load_pr(&state, &args, Some("perri")).await;

        assert_eq!(
            result["error"], "io_error",
            "a well-formed request the machine could not carry out is the machine's failure, \
             not the caller's: {result}"
        );
    }

    #[tokio::test]
    async fn load_pr_no_state_dir_returns_not_supported() {
        let dir = TempDir::new().unwrap();
        let pane_registry = Arc::new(Mutex::new(PaneRegistry::with_store_path(
            dir.path().join("panes.json"),
        )));
        let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            dir.path().join("sessions.json"),
        )));
        let (broadcast_tx, _rx2) = broadcast::channel(64);
        let backend = DaemonMcpBackend {
            pane_registry,
            session_mgr,
            broadcast_tx,
            perri: PerriDaemonState::default(),
            decisions: Arc::new(Mutex::new(
                crate::ipc::decisions::DecisionRegistry::default(),
            )),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: crate::terminal::TerminalAgentApi::in_memory(),
            pane_policy: Default::default(),
            visuals: Default::default(),
        };
        let state = McpSharedState::for_daemon(backend);

        let args = json!({ "number": 1, "repo": "acme/web" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["error"], "not_supported");
    }

    #[tokio::test]
    async fn load_pr_sets_selected_index_when_pr_is_in_queue() {
        let (mut state, _tmp, _bcast) = make_daemon_state().await;
        seed_queue(
            &mut state,
            json!([
                { "repo": "acme/web", "number": 1, "title": "a", "author": "x",
                  "bucket": "requested", "ci_state": "success", "url": "https://x" },
                { "repo": "acme/web", "number": 42, "title": "b", "author": "y",
                  "bucket": "requested", "ci_state": "success", "url": "https://y" },
            ]),
        );

        let args = json!({ "number": 42, "repo": "acme/web", "highlights": "notes" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);

        let daemon = state.daemon.as_ref().unwrap();
        assert_eq!(daemon.perri.selected_index.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn load_pr_leaves_selected_index_unchanged_when_pr_not_in_queue() {
        let (mut state, _tmp, _bcast) = make_daemon_state().await;
        {
            let daemon = state.daemon.as_ref().unwrap();
            daemon.perri.selected_index.store(3, Ordering::SeqCst);
        }
        seed_queue(&mut state, json!([]));

        let args = json!({ "number": 42, "repo": "acme/web", "highlights": "notes" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);

        let daemon = state.daemon.as_ref().unwrap();
        assert_eq!(daemon.perri.selected_index.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn load_pr_diff_text_matches_apply_layout_fetch_output() {
        let (mut state, _tmp, mut bcast) = make_daemon_state().await;
        let (_tx, pr_rx) =
            watch::channel(one_pr("perri", pr_snapshot("acme/web", 42, "Add widget")));
        state.perri_pr_rx = pr_rx;

        let expected = match apply_layout::fetch(
            "perri.get_current_pr",
            &state,
            apply_layout::FetchArgs {
                tag: Some("perri"),
                ..Default::default()
            },
        )
        .unwrap()
        {
            PaneContentWire::Text { text } => text,
            other => panic!("expected Text, got {other:?}"),
        };

        let args = json!({ "number": 42, "repo": "acme/web" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);

        // make_daemon_state() already painted "diff" via the perri-standard
        // apply_layout call, so D5 suppresses the Loading push here.
        let (_pane_id, content) = recv_pane_content(&mut bcast).await; // final
        match content {
            PaneContentWire::Text { text } => assert_eq!(text, expected),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    // ── load_pr / curated-focus pane resolution ─────────────────────────────
    //
    // These mirror the `clear_current_pr` curated tests above (D1/D2's
    // resolver-based fix), but for `load_pr`'s narrower `current_pr` target
    // set: a curated focus's structured `perri.get_pr_diff`/
    // `perri.get_pr_conversation` tabs are real PR content, but they are
    // never a valid destination for load_pr's plain-text summary/highlights.

    #[tokio::test]
    async fn load_pr_on_curated_focus_with_no_current_pr_pane_is_silent_and_still_mutates_state() {
        // The actual fix this suite targets: a genuinely curated focus with
        // real PR-content panes (detail.0/detail.1, both perri.get_pr_diff-
        // backed), but none of them bound to perri.get_current_pr. Before
        // this fix, load_pr blindly pushed to a literal "diff" pane that
        // doesn't exist here, producing a false unknown_pane warning. The
        // correct behavior is silence — there is nowhere for the summary to
        // go, and pushing into a structured diff/conversation pane would be
        // a content-kind mismatch anyway.
        let (state, tmp, mut bcast) = make_curated_daemon_state().await;
        seed_curated_detail_tabs(&state, "perri");

        let args = json!({ "number": 42, "repo": "acme/web", "highlights": "check auth" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert!(
            !has_unknown_pane_warning(&result),
            "a curated focus with real PR panes must never warn unknown_pane: {result}"
        );
        assert_eq!(
            result["pane_ids"],
            json!([]),
            "no pane is a valid load_pr target here, so none should be reported resolved"
        );

        let messages = drain_broadcasts(&mut bcast);
        for msg in &messages {
            if let ServerMsg::PaneContent { pane_id, .. } = msg {
                assert_ne!(
                    pane_id, "detail.0",
                    "detail.0 is bound to perri.get_pr_diff — load_pr's summary must never land there"
                );
                assert_ne!(
                    pane_id, "detail.1",
                    "detail.1 is bound to perri.get_pr_diff — load_pr's summary must never land there"
                );
            }
        }

        // The pin still lands — under **this focus's** tag (W7), not the old
        // machine-wide `current-pr.json`.
        let pin = crate::data::perri_current_pr::pin_path(&tmp.path().join("perri-state"), "perri")
            .unwrap();
        let content = std::fs::read_to_string(pin).unwrap();
        let parsed: Value = serde_json::from_str(&content).unwrap();
        assert_eq!(parsed["number"], 42);
        assert_eq!(parsed["repo"], "acme/web");
    }

    #[tokio::test]
    async fn load_pr_on_curated_focus_signals_pr_refresh_even_when_no_pane_is_targeted() {
        let (mut state, _tmp, _bcast) = make_curated_daemon_state().await;
        seed_curated_detail_tabs(&state, "perri");
        let (refresh_tx, mut refresh_rx) = tokio::sync::mpsc::unbounded_channel::<Option<String>>();
        if let Some(daemon) = &mut state.daemon {
            daemon.perri.pr_refresh_tx = Some(refresh_tx);
        }

        let args = json!({ "number": 42, "repo": "acme/web", "highlights": "check auth" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);

        // W7 — D2: the signal names the focus whose pin moved, so no other
        // focus's PR is refetched for a pickup that wasn't theirs.
        assert_eq!(
            refresh_rx.try_recv().ok(),
            Some(Some("perri".to_string())),
            "the PR-refresh signal must still fire for this focus even when no pane can be targeted"
        );
    }

    #[tokio::test]
    async fn load_pr_on_curated_focus_pushes_highlights_to_the_current_pr_bound_pane() {
        let (state, _tmp, mut bcast) = make_curated_daemon_state().await;
        seed_curated_detail_tabs(&state, "perri");
        // Simulate a curated layout whose detail.0 tab is bound to
        // perri.get_current_pr rather than perri.get_pr_diff — the one pane
        // shape load_pr's summary is actually allowed to target. detail.1
        // stays bound to perri.get_pr_diff (with params) and must not
        // receive anything.
        if let Some(daemon) = &state.daemon {
            daemon.pane_registry.lock().unwrap().bind_source(
                "perri",
                "detail.0",
                SOURCE_CURRENT_PR,
            );
        }

        let args = json!({ "number": 42, "repo": "acme/web", "highlights": "check auth" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert!(!has_unknown_pane_warning(&result));

        // reset_for_pr_change also closes detail.1 (its params name a PR
        // that isn't the one just loaded), which broadcasts its own
        // FocusLayout ahead of the content push below — drain everything and
        // find the PaneContent by pane id rather than assuming ordering.
        let messages = drain_broadcasts(&mut bcast);
        let got_detail_0 = messages.iter().any(|m| {
            matches!(
                m,
                ServerMsg::PaneContent { pane_id, content: PaneContentWire::Text { text }, .. }
                if pane_id == "detail.0" && text == "check auth"
            )
        });
        assert!(
            got_detail_0,
            "expected detail.0 to receive the highlights text; got {messages:?}"
        );

        // detail.1 (perri.get_pr_diff-with-params) must never receive a
        // content push.
        for msg in &messages {
            if let ServerMsg::PaneContent { pane_id, .. } = msg {
                assert_ne!(
                    pane_id, "detail.1",
                    "detail.1 is perri.get_pr_diff-bound — load_pr must never push to it"
                );
            }
        }
    }

    #[tokio::test]
    async fn load_pr_unbound_legacy_diff_pane_survives_a_second_highlights_call() {
        // The easiest place for a resolver-based rewrite to regress: the
        // unbound-legacy-"diff" arm (D2) must still resolve as a load_pr
        // target on a *second* call, not just the first.
        let (state, _tmp, mut bcast) = make_daemon_state().await;

        let first = load_pr(
            &state,
            &json!({ "number": 42, "repo": "acme/web", "highlights": "A" }),
            Some("perri"),
        )
        .await;
        assert_eq!(first["ok"], true);
        if let Some(daemon) = &state.daemon {
            assert_eq!(
                daemon
                    .pane_registry
                    .lock()
                    .unwrap()
                    .source_for("perri", "diff"),
                None,
                "sanity: the first call must sever diff's binding"
            );
        }
        let _ = drain_broadcasts(&mut bcast); // first call's own broadcast, not under test

        let second = load_pr(
            &state,
            &json!({ "number": 42, "repo": "acme/web", "highlights": "B" }),
            Some("perri"),
        )
        .await;
        assert_eq!(second["ok"], true);
        assert!(
            !has_unknown_pane_warning(&second),
            "the unbound legacy diff pane must still resolve as a load_pr target on a \
             second call: {second}"
        );

        let (pane_id, content) = recv_pane_content(&mut bcast).await;
        assert_eq!(pane_id, "diff");
        match content {
            PaneContentWire::Text { text } => assert_eq!(text, "B"),
            other => panic!("expected Text, got {other:?}"),
        }

        if let Some(daemon) = &state.daemon {
            assert_eq!(
                daemon
                    .pane_registry
                    .lock()
                    .unwrap()
                    .source_for("perri", "diff"),
                None,
                "diff must remain unbound after a second highlights call"
            );
        }
    }

    #[tokio::test]
    async fn load_pr_result_reports_the_resolved_pane_ids() {
        let (state, _tmp, _bcast) = make_daemon_state().await;

        let args = json!({ "number": 42, "repo": "acme/web", "highlights": "notes" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert_eq!(result["pane_ids"], json!(["diff"]));
    }

    #[tokio::test]
    async fn load_pr_unknown_pane_adds_warning_and_still_mutates_state() {
        let (state, tmp, _bcast) = make_daemon_state().await;
        // Register a focus with only a "repl" leaf — no "diff" pane.
        if let Some(daemon) = &state.daemon {
            let mut reg = daemon.pane_registry.lock().unwrap();
            reg.get_or_init("no-diff-here");
        }

        let args = json!({
            "number": 42, "repo": "acme/web", "highlights": "notes",
            "view_id": "no-diff-here"
        });
        // `highlights` is a pane write: the caller is in that focus itself.
        let result = load_pr(&state, &args, Some("no-diff-here")).await;
        assert_eq!(result["ok"], true);
        let warnings = result["warnings"].as_array().expect("warnings array");
        assert!(warnings
            .iter()
            .any(|w| w["pane_id"] == "diff" && w["skipped"] == "unknown_pane"));
        assert!(
            perri_current_pr::pin_path(&tmp.path().join("perri-state"), "no-diff-here")
                .unwrap()
                .exists(),
            "state mutation must still happen even when the pane is missing"
        );
    }

    /// Live QA, 2026-10-06: the prescribed curated flow is `perri.load_pr`
    /// FIRST, then `nostromo.show` for the conversation/diff tabs. At the
    /// moment of `load_pr` a curated focus has its queue pane but no PR panes
    /// yet — which used to match the "bare/pre-layout focus" fallback and
    /// warn `unknown_pane` for the legacy `"diff"` id on EVERY pickup.
    #[tokio::test]
    async fn load_pr_on_a_curated_focus_that_has_a_queue_but_no_pr_panes_yet_is_silent() {
        let (state, tmp, _bcast) = make_curated_daemon_state().await;
        // Queue + repl only: exactly the layout between `show review_queue`
        // and the first `show pr_conversation`.
        {
            let reg = state.daemon.as_ref().unwrap().pane_registry.clone();
            let mut reg = reg.lock().unwrap();
            reg.set_layout(
                "perri",
                &json!({ "tree": PaneTree::Split {
                    direction: SplitDirection::Horizontal,
                    children: vec![
                        PaneTree::Leaf { pane_id: "queue".into() },
                        PaneTree::Leaf { pane_id: "repl".into() },
                    ],
                    ratios: vec![0.6, 0.4],
                }}),
            )
            .unwrap();
        }

        let args = json!({ "number": 42, "repo": "acme/web" });
        let result = load_pr(&state, &args, Some("perri")).await;

        assert_eq!(result["ok"], true);
        assert!(
            !has_unknown_pane_warning(&result),
            "a curated focus mid-pickup (queue present, PR panes not built yet) must not warn: {result}"
        );
        assert_eq!(result["pane_ids"], json!([]));
        assert!(
            perri_current_pr::pin_path(&tmp.path().join("perri-state"), "perri")
                .unwrap()
                .exists(),
            "the pin must still be written"
        );
    }

    /// W7 — D4. Pre-W7 an unattributable `load_pr` still moved the one
    /// machine-wide slot, so returning `ok: true` was survivable. Now the pin
    /// *is* a focus's, so a caller that names no focus would pin something no
    /// surface will ever show while reporting success — "reports success,
    /// paints nothing". The PRD makes the honest refusal a hard criterion.
    #[tokio::test]
    async fn load_pr_without_a_resolvable_focus_is_refused_and_writes_nothing() {
        let (state, tmp, _bcast) = make_daemon_state().await;
        let state_dir = tmp.path().join("perri-state");

        let args = json!({ "number": 42, "repo": "acme/web" });
        let result = load_pr(&state, &args, None).await;

        assert_eq!(
            result["error"], "unidentified_caller",
            "a pickup that names no focus must be refused, not silently pinned"
        );
        assert!(
            result["ok"].as_bool() != Some(true),
            "a refused pickup must not also report ok"
        );
        assert!(
            !perri_current_pr::pins_dir(&state_dir).exists()
                || std::fs::read_dir(perri_current_pr::pins_dir(&state_dir))
                    .unwrap()
                    .next()
                    .is_none(),
            "a refused pickup must leave no pin behind"
        );
    }

    /// An empty-string `pty_id` counts as *absent*, not as a focus named "".
    /// Coercing it to a valid tag is the same "reports success, paints
    /// nothing" family (W7 — D4).
    #[tokio::test]
    async fn load_pr_with_an_empty_pty_id_is_refused_like_an_absent_one() {
        let (state, _tmp, _bcast) = make_daemon_state().await;

        let args = json!({ "number": 42, "repo": "acme/web" });
        let result = load_pr(&state, &args, Some("")).await;

        assert_eq!(result["error"], "unidentified_caller");
    }

    #[tokio::test]
    async fn load_pr_with_highlights_severs_the_diff_pane_s_live_binding() {
        let (state, _tmp, _bcast) = make_daemon_state().await;
        // make_daemon_state() applies "perri-standard", which binds "diff" to
        // perri.get_current_pr — confirm the starting point before mutating.
        let daemon = state.daemon.as_ref().unwrap();
        assert_eq!(
            daemon
                .pane_registry
                .lock()
                .unwrap()
                .source_for("perri", "diff"),
            Some("perri.get_current_pr")
        );

        let args = json!({ "number": 42, "repo": "acme/web", "highlights": "check auth" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);

        assert_eq!(
            daemon
                .pane_registry
                .lock()
                .unwrap()
                .source_for("perri", "diff"),
            None,
            "agent-authored highlights are final content — the diff pane must no \
             longer be considered live, or the broadcaster would clobber them on \
             the next queue/PR change"
        );
    }

    #[tokio::test]
    async fn load_pr_without_highlights_keeps_diff_bound_to_its_live_source() {
        let (state, _tmp, _bcast) = make_daemon_state().await;

        let args = json!({ "number": 42, "repo": "acme/web" });
        let result = load_pr(&state, &args, Some("perri")).await;
        assert_eq!(result["ok"], true);

        let daemon = state.daemon.as_ref().unwrap();
        assert_eq!(
            daemon
                .pane_registry
                .lock()
                .unwrap()
                .source_for("perri", "diff"),
            Some("perri.get_current_pr"),
            "no-highlights load_pr must keep (or re-establish) the diff pane's \
             live binding, since its rendered content came from that source"
        );
    }

    // ── clear_current_pr ─────────────────────────────────────────────────────

    #[tokio::test]
    async fn clear_current_pr_removes_file_signals_and_pushes_content() {
        let (state, tmp, mut bcast) = make_daemon_state().await;
        let state_dir = tmp.path().join("perri-state");
        perri_current_pr::write_pointer(&state_dir, "perri", 1, "acme/web", None).unwrap();
        assert!(perri_current_pr::pin_path(&state_dir, "perri")
            .unwrap()
            .exists());

        let result = clear_current_pr(&state, &json!({}), Some("perri")).await;
        assert_eq!(result["ok"], true);

        assert!(!perri_current_pr::pin_path(&state_dir, "perri")
            .unwrap()
            .exists());
        assert!(state_dir.join("current-pr.dirty").exists());
        assert!(state_dir.join("queue.dirty").exists());

        let (pane_id, content) = recv_pane_content(&mut bcast).await;
        assert_eq!(pane_id, "diff");
        match content {
            PaneContentWire::Text { text } => assert_eq!(text, "No PR loaded."),
            other => panic!("expected Text, got {other:?}"),
        }

        // make_daemon_state() already painted "queue" via the perri-standard
        // apply_layout call, so D5 suppresses the Loading push here — the
        // pane goes straight to the refetched list.
        let (pane_id, content) = recv_pane_content(&mut bcast).await;
        assert_eq!(pane_id, "queue");
        assert!(matches!(content, PaneContentWire::PrList { .. }));
    }

    #[tokio::test]
    async fn clear_current_pr_leaves_diff_and_queue_bound_to_their_live_sources() {
        let (state, _tmp, _bcast) = make_daemon_state().await;

        let result = clear_current_pr(&state, &json!({}), Some("perri")).await;
        assert_eq!(result["ok"], true);

        let daemon = state.daemon.as_ref().unwrap();
        let reg = daemon.pane_registry.lock().unwrap();
        assert_eq!(
            reg.source_for("perri", "diff"),
            Some("perri.get_current_pr"),
            "clearing the current PR must leave diff ready to go live again \
             the moment a PR is loaded"
        );
        assert_eq!(
            reg.source_for("perri", "queue"),
            Some("perri.list_pr_queue")
        );
    }

    #[tokio::test]
    async fn clear_current_pr_rebinds_and_repaints_diff_after_load_pr_severed_its_binding() {
        // perri-standard's legacy bridge: `perri.load_pr({ highlights })`
        // deliberately unbinds "diff" so agent-authored highlights aren't
        // clobbered by the live broadcaster. A `clear_current_pr` right after
        // that must still find and treat "diff" as PR content (D2), even
        // though it currently has no binding to classify by source.
        let (state, _tmp, mut bcast) = make_daemon_state().await;

        let load_args = json!({ "number": 42, "repo": "acme/web", "highlights": "check auth" });
        let load_result = load_pr(&state, &load_args, Some("perri")).await;
        assert_eq!(load_result["ok"], true);
        if let Some(daemon) = &state.daemon {
            assert_eq!(
                daemon
                    .pane_registry
                    .lock()
                    .unwrap()
                    .source_for("perri", "diff"),
                None,
                "sanity: highlights must have severed diff's binding first"
            );
        }
        let _ = drain_broadcasts(&mut bcast); // load_pr's own broadcast, not under test

        let result = clear_current_pr(&state, &json!({}), Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert_eq!(result["cleared"], json!(["diff"]));

        if let Some(daemon) = &state.daemon {
            assert_eq!(
                daemon
                    .pane_registry
                    .lock()
                    .unwrap()
                    .source_for("perri", "diff"),
                Some("perri.get_current_pr"),
                "clear_current_pr must rebind an unbound legacy diff pane so it goes live \
                 again the moment a PR loads"
            );
        }

        let messages = drain_broadcasts(&mut bcast);
        let got_placeholder = messages.iter().any(|m| {
            matches!(
                m,
                ServerMsg::PaneContent { pane_id, content: PaneContentWire::Text { text }, .. }
                if pane_id == "diff" && text == "No PR loaded."
            )
        });
        assert!(
            got_placeholder,
            "expected diff to receive the placeholder; got {messages:?}"
        );
    }

    #[tokio::test]
    async fn clear_current_pr_closes_a_stale_params_bound_pr_diff_tab_in_curated_layout() {
        let (state, _tmp, mut bcast) = make_curated_daemon_state().await;
        seed_curated_detail_tabs(&state, "perri");

        let result = clear_current_pr(&state, &json!({}), Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert!(
            result.get("warnings").is_none(),
            "unexpected warnings: {result}"
        );
        assert!(result["cleared"].is_array());
        assert!(result["queue"].is_array());

        let closed: Vec<String> = result["closed"]
            .as_array()
            .expect("closed array")
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert!(
            closed.contains(&"detail.1".to_string()),
            "the params-bound tab naming a PR that can never equal `None` must close: {closed:?}"
        );

        if let Some(daemon) = &state.daemon {
            let reg = daemon.pane_registry.lock().unwrap();
            assert!(
                !reg.pane_ids("perri").contains(&"detail.1".to_string()),
                "the closed tab must actually be gone from the tree"
            );
            assert!(reg.source_for("perri", "detail.1").is_none());
        }

        let messages = drain_broadcasts(&mut bcast);
        for msg in &messages {
            if let ServerMsg::PaneContent { pane_id, .. } = msg {
                assert_ne!(
                    pane_id, "detail.1",
                    "a tab that was just closed must never receive a content push"
                );
            }
        }
    }

    #[tokio::test]
    async fn clear_current_pr_pushes_placeholder_to_a_surviving_paramless_pr_diff_tab_in_curated_layout(
    ) {
        // This is the test that proves the actual fix: a curated focus's
        // paramless PR pane is neither "diff" nor "queue" by name, so only
        // resolving targets from the live tree/bindings (rather than the
        // legacy hardcoded ids) finds it at all.
        let (state, _tmp, mut bcast) = make_curated_daemon_state().await;
        seed_curated_detail_tabs(&state, "perri");

        let result = clear_current_pr(&state, &json!({}), Some("perri")).await;
        assert_eq!(result["ok"], true);

        if let Some(daemon) = &state.daemon {
            let reg = daemon.pane_registry.lock().unwrap();
            assert!(
                reg.pane_ids("perri").contains(&"detail.0".to_string()),
                "the paramless survivor must not be closed by the teardown"
            );
        }

        let cleared: Vec<String> = result["cleared"]
            .as_array()
            .expect("cleared array")
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert!(
            cleared.contains(&"detail.0".to_string()),
            "detail.0 must be resolved as PR content: {cleared:?}"
        );

        let messages = drain_broadcasts(&mut bcast);
        let got_placeholder = messages.iter().any(|m| {
            matches!(
                m,
                ServerMsg::PaneContent { pane_id, content: PaneContentWire::Text { text }, .. }
                if pane_id == "detail.0" && text == "No PR loaded."
            )
        });
        assert!(
            got_placeholder,
            "expected detail.0 to receive the No PR loaded placeholder; got {messages:?}"
        );
    }

    #[tokio::test]
    async fn clear_current_pr_refreshes_a_curated_focus_queue_pane() {
        let (state, _tmp, mut bcast) = make_curated_daemon_state().await;
        // perri-curated's starting tree: just a bound "queue" and a "repl",
        // no detail region yet.

        let result = clear_current_pr(&state, &json!({}), Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert_eq!(result["queue"], json!(["queue"]));

        if let Some(daemon) = &state.daemon {
            assert_eq!(
                daemon
                    .pane_registry
                    .lock()
                    .unwrap()
                    .source_for("perri", "queue"),
                Some("perri.list_pr_queue")
            );
        }

        let messages = drain_broadcasts(&mut bcast);
        let got_queue_list = messages.iter().any(|m| {
            matches!(
                m,
                ServerMsg::PaneContent { pane_id, content: PaneContentWire::PrList { .. }, .. }
                if pane_id == "queue"
            )
        });
        assert!(
            got_queue_list,
            "expected the curated focus's queue pane to be refreshed; got {messages:?}"
        );
    }

    /// True when `result["warnings"]` (if present) contains an
    /// `{"skipped":"unknown_pane"}` entry.
    fn has_unknown_pane_warning(result: &Value) -> bool {
        result
            .get("warnings")
            .and_then(|w| w.as_array())
            .map(|warnings| {
                warnings
                    .iter()
                    .any(|w| w.get("skipped").and_then(|s| s.as_str()) == Some("unknown_pane"))
            })
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn clear_current_pr_never_reports_an_unknown_pane_warning_on_the_healthy_path() {
        // Regression guard: before this fix, a curated focus's real panes
        // were invisible to the hardcoded "diff"/"queue" pushes, which
        // produced a `{"pane_id":"diff","skipped":"unknown_pane"}` warning on
        // every clear. Once targets are resolved from the live tree, that
        // warning is unreachable on any focus that actually applied a layout.
        let (standard_state, _tmp1, _bcast1) = make_daemon_state().await;
        let result = clear_current_pr(&standard_state, &json!({}), Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert!(
            !has_unknown_pane_warning(&result),
            "perri-standard: unexpected unknown_pane warning in {result}"
        );

        let (curated_state, _tmp2, _bcast2) = make_curated_daemon_state().await;
        seed_curated_detail_tabs(&curated_state, "perri");
        let result = clear_current_pr(&curated_state, &json!({}), Some("perri")).await;
        assert_eq!(result["ok"], true);
        assert!(
            !has_unknown_pane_warning(&result),
            "perri-curated: unexpected unknown_pane warning in {result}"
        );
    }

    /// W7 — D4, the clearing half of `load_pr`'s refusal. Pre-W7 there was one
    /// machine-wide pointer, so a `clear_current_pr` that named no focus wiped
    /// "the" review and that was the intended behaviour. Now the pin belongs to
    /// a focus, so an unattributable clear would have to guess one — and the
    /// guess the pre-W7 shape makes is the built-in `perri` focus, silently
    /// destroying a review a human is in the middle of. The refusal must be an
    /// error *and* must leave every pin on disk untouched.
    #[tokio::test]
    async fn clear_current_pr_refuses_a_caller_it_cannot_attribute_to_a_focus() {
        let (state, tmp, _bcast) = make_daemon_state().await;
        let state_dir = tmp.path().join("perri-state");
        perri_current_pr::write_pointer(
            &state_dir,
            perri_current_pr::BUILTIN_PERRI_TAG,
            42,
            "acme/web",
            Some("check auth"),
        )
        .unwrap();
        let before = perri_current_pr::read_pin(&state_dir, perri_current_pr::BUILTIN_PERRI_TAG)
            .expect("seeded pin");

        let result = clear_current_pr(&state, &json!({}), None).await;

        assert_eq!(
            result["error"], "unidentified_caller",
            "a clear that names no focus must be refused, not aimed at a guessed focus"
        );
        assert!(
            result["ok"].as_bool() != Some(true),
            "a refused clear must not also report ok"
        );
        assert_eq!(
            perri_current_pr::read_pin(&state_dir, perri_current_pr::BUILTIN_PERRI_TAG),
            Some(before),
            "a refused clear must not remove any focus's PR under review"
        );
    }

    /// An empty-string `pty_id` counts as *absent*, not as a focus named "" —
    /// same family as `load_pr_with_an_empty_pty_id_is_refused_like_an_absent_one`,
    /// and the same pin must survive it.
    #[tokio::test]
    async fn clear_current_pr_with_an_empty_pty_id_is_refused_like_an_absent_one() {
        let (state, tmp, _bcast) = make_daemon_state().await;
        let state_dir = tmp.path().join("perri-state");
        perri_current_pr::write_pointer(
            &state_dir,
            perri_current_pr::BUILTIN_PERRI_TAG,
            42,
            "acme/web",
            Some("check auth"),
        )
        .unwrap();
        let before = perri_current_pr::read_pin(&state_dir, perri_current_pr::BUILTIN_PERRI_TAG)
            .expect("seeded pin");

        let result = clear_current_pr(&state, &json!({}), Some("")).await;

        assert_eq!(result["error"], "unidentified_caller");
        assert_eq!(
            perri_current_pr::read_pin(&state_dir, perri_current_pr::BUILTIN_PERRI_TAG),
            Some(before),
            "an empty pty_id must not be coerced into a focus whose review then gets wiped"
        );
    }

    /// The clearing half of
    /// `load_pr_blames_a_path_bearing_view_id_on_the_caller_and_not_on_the_disk`.
    /// Both handlers classify pin-store failures, and they used to do it with
    /// the same copy-pasted string sniff — so a test on only one of them
    /// leaves the other free to regress on its own.
    #[tokio::test]
    async fn clear_current_pr_blames_a_path_bearing_view_id_on_the_caller_and_not_on_the_disk() {
        let (state, _tmp, _bcast) = make_daemon_state().await;

        for view_id in ["../escape", "a/b", "..", ".", "nested/../../escape"] {
            let result =
                clear_current_pr(&state, &json!({ "view_id": view_id }), Some("perri")).await;

            assert_eq!(
                result["error"], "invalid_args",
                "a `view_id` of {view_id:?} is a malformed request, not an I/O failure: {result}"
            );
            let detail = result["detail"].as_str().unwrap_or_default();
            assert!(
                detail.starts_with("invalid_tag: "),
                "the operator-facing detail for a `view_id` of {view_id:?} must still name the \
                 tag as the problem, got {detail:?}"
            );
        }
    }

    #[tokio::test]
    async fn clear_current_pr_noop_when_no_pointer_file_is_success() {
        let (state, _tmp, _bcast) = make_daemon_state().await;
        let result = clear_current_pr(&state, &json!({}), Some("perri")).await;
        assert_eq!(result["ok"], true);
    }

    #[tokio::test]
    async fn clear_current_pr_no_state_dir_returns_not_supported() {
        let dir = TempDir::new().unwrap();
        let pane_registry = Arc::new(Mutex::new(PaneRegistry::with_store_path(
            dir.path().join("panes.json"),
        )));
        let session_mgr = Arc::new(Mutex::new(SessionManager::with_store_path(
            dir.path().join("sessions.json"),
        )));
        let (broadcast_tx, _rx) = broadcast::channel(64);
        let backend = DaemonMcpBackend {
            pane_registry,
            session_mgr,
            broadcast_tx,
            perri: PerriDaemonState::default(),
            decisions: Arc::new(Mutex::new(
                crate::ipc::decisions::DecisionRegistry::default(),
            )),
            tickets: Default::default(),
            tracker: Default::default(),
            terminals: crate::terminal::TerminalAgentApi::in_memory(),
            pane_policy: Default::default(),
            visuals: Default::default(),
        };
        let state = McpSharedState::for_daemon(backend);

        let result = clear_current_pr(&state, &json!({}), Some("perri")).await;
        assert_eq!(result["error"], "not_supported");
    }

    // ── clear_current_pr: dead refresh channels ─────────────────────────────

    /// A `tracing` writer that keeps everything in memory.
    ///
    /// This is the capture idiom already established in
    /// `tests/perri_targeted_relay.rs` (see `CapturedLogs` there); a type in
    /// an integration-test crate can't be reused from a unit-test module, so
    /// the same shape is repeated here rather than a new one invented.
    #[derive(Clone, Default)]
    struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

    impl CapturedLogs {
        fn text(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl std::io::Write for CapturedLogs {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
        type Writer = CapturedLogs;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    /// Capture every `WARN` emitted on *this* thread until the returned guard
    /// drops.
    ///
    /// `set_default` (guard), not `with_default` (closure): the handlers under
    /// test are `async`, and a `with_default` closure can only cover the
    /// synchronous body it wraps — it cannot span the `.await` at the call
    /// site, which is where the handler's warnings are actually emitted from.
    /// A held guard stays installed as the thread-local default across every
    /// poll. `#[tokio::test]` drives a current-thread runtime, so the whole
    /// future is polled on this thread and nothing escapes the capture.
    /// This is the same reasoning (and the same fix) as the note above
    /// `probe_failure_warns_after_three_consecutive_failures_then_resets` in
    /// `tests/perri_targeted_relay.rs`.
    fn capture_warnings() -> (CapturedLogs, tracing::subscriber::DefaultGuard) {
        crate::test_log::install_global_capture();
        let logs = CapturedLogs::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        (logs, guard)
    }

    /// Seed `tag`'s focus with the standard queue/diff/repl layout, so a
    /// second focus can be driven under a tag that isn't the literal string
    /// `"perri"` — otherwise "the warning names the focus" is unprovable,
    /// since every one of these messages already contains the tool name
    /// `perri.clear_current_pr`.
    async fn seed_standard_layout_for(state: &McpSharedState, tag: &str) {
        // An explicit `view_id` makes `apply_layout` refuse to invent the
        // focus (`unknown_view`), so register it first — exactly what a real
        // focus's session startup would already have done.
        {
            let reg = state.daemon.as_ref().unwrap().pane_registry.clone();
            reg.lock().unwrap().get_or_init(tag);
        }
        let res = apply_layout::apply_layout(
            state,
            &json!({ "name": "perri-standard", "view_id": tag }),
            Some(tag),
        )
        .await;
        assert_eq!(res["error"], Value::Null, "failed to seed `{tag}`: {res}");
    }

    /// f8. A closed `pr_refresh_tx` is not a hiccup: the receiver only goes
    /// away when `PerriPrNativeSource::run()` has already returned (its
    /// `build_client()` failed), so the re-fetch this clear just asked for
    /// will never happen — not now, and not on any later clear either.
    /// `load_pr` has always said that out loud, nineteen lines up, with a
    /// six-line comment explaining why. The clear path used to swallow the
    /// identical failure on the identical channel with `let _ = tx.send(..)`.
    ///
    /// The user-visible half of the operation genuinely succeeded — the pin
    /// really is gone — so the *only* evidence an operator can act on is the
    /// warning, and it has to name which focus is now wedged.
    #[tokio::test]
    async fn clear_current_pr_still_clears_the_pin_but_warns_naming_the_focus_when_the_pr_source_task_is_gone(
    ) {
        let (mut state, tmp, _bcast) = make_daemon_state().await;
        let tag = "reviewer-two";
        seed_standard_layout_for(&state, tag).await;

        let state_dir = tmp.path().join("perri-state");
        perri_current_pr::write_pointer(&state_dir, tag, 1, "acme/web", None).unwrap();

        // A dead source task, exactly as the daemon would leave it: the sender
        // outlives the receiver, so every `send` from here on fails.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        state.daemon.as_mut().unwrap().perri.pr_refresh_tx = Some(tx);

        let (logs, _guard) = capture_warnings();
        let result = clear_current_pr(&state, &json!({ "view_id": tag }), None).await;

        assert_eq!(
            result["ok"], true,
            "a dead PR source must not fail the clear — the pin really was removed; got: {result}"
        );
        assert!(
            !perri_current_pr::pin_path(&state_dir, tag)
                .unwrap()
                .exists(),
            "the pin file must be gone even though the refetch request could not be delivered"
        );

        let text = logs.text();
        assert!(
            text.contains(tag),
            "the warning must name the focus whose PR will never refetch; got:\n{text}"
        );
        assert!(
            text.contains("refetch"),
            "the warning must say what will not happen (the refetch); got:\n{text}"
        );
        assert!(
            text.contains("PR source task is gone"),
            "the warning must say why — the source task has exited, so this is permanent; got:\n{text}"
        );
        assert!(
            !text.contains("queue refresh"),
            "only the PR channel was dead here; the queue channel must not be blamed too; got:\n{text}"
        );
    }

    /// f8, the queue half. Same channel-closed-means-the-task-exited
    /// reasoning as the PR refetch above, but for the queue source: the
    /// review queue is now stale and will stay stale, and a silent
    /// `let _ = tx.send(())` left an operator staring at a queue that simply
    /// stops updating with nothing anywhere to explain it.
    #[tokio::test]
    async fn clear_current_pr_still_clears_the_pin_but_warns_that_the_queue_will_not_refresh_when_its_source_task_is_gone(
    ) {
        let (mut state, tmp, _bcast) = make_daemon_state().await;
        let tag = "reviewer-two";
        seed_standard_layout_for(&state, tag).await;

        let state_dir = tmp.path().join("perri-state");
        perri_current_pr::write_pointer(&state_dir, tag, 1, "acme/web", None).unwrap();

        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        state.daemon.as_mut().unwrap().perri.queue_refresh_tx = Some(tx);

        let (logs, _guard) = capture_warnings();
        let result = clear_current_pr(&state, &json!({ "view_id": tag }), None).await;

        assert_eq!(
            result["ok"], true,
            "a dead queue source must not fail the clear — the pin really was removed; got: {result}"
        );
        assert!(
            !perri_current_pr::pin_path(&state_dir, tag)
                .unwrap()
                .exists(),
            "the pin file must be gone even though the queue refresh could not be requested"
        );

        let text = logs.text();
        assert!(
            text.contains("queue refresh"),
            "the warning must say the queue refresh was never requested; got:\n{text}"
        );
        assert!(
            text.contains("queue source task is gone"),
            "the warning must say why — the queue source task has exited, so the queue stays stale; got:\n{text}"
        );
        assert!(
            !text.contains("refetch"),
            "only the queue channel was dead here; the PR refetch must not be blamed too; got:\n{text}"
        );
    }

    // ── set_selected_index / get_selected_index ─────────────────────────────

    #[tokio::test]
    async fn set_selected_index_clamps_to_single_item_queue() {
        let (mut state, _tmp, _bcast) = make_daemon_state().await;
        seed_queue(
            &mut state,
            json!([
                { "repo": "acme/web", "number": 1, "title": "a", "author": "x",
                  "bucket": "requested", "ci_state": "success", "url": "https://x" },
            ]),
        );

        let result = set_selected_index(&state, &json!({ "index": 5 }), None).await;
        assert_eq!(result["ok"], true);
        let result = get_selected_index(&state, None).await;
        assert_eq!(result["index"], 0);
    }

    #[tokio::test]
    async fn set_selected_index_clamps_to_zero_on_empty_queue() {
        let (mut state, _tmp, _bcast) = make_daemon_state().await;
        seed_queue(&mut state, json!([]));

        let result = set_selected_index(&state, &json!({ "index": 9 }), None).await;
        assert_eq!(result["ok"], true);
        let result = get_selected_index(&state, None).await;
        assert_eq!(result["index"], 0);
    }

    #[tokio::test]
    async fn set_selected_index_round_trips_within_bounds() {
        let (mut state, _tmp, _bcast) = make_daemon_state().await;
        seed_queue(
            &mut state,
            json!([
                { "repo": "a/a", "number": 1, "title": "a", "author": "x",
                  "bucket": "requested", "ci_state": "success", "url": "https://x" },
                { "repo": "a/b", "number": 2, "title": "b", "author": "x",
                  "bucket": "requested", "ci_state": "success", "url": "https://x" },
                { "repo": "a/c", "number": 3, "title": "c", "author": "x",
                  "bucket": "requested", "ci_state": "success", "url": "https://x" },
            ]),
        );

        let result = set_selected_index(&state, &json!({ "index": 2 }), None).await;
        assert_eq!(result["ok"], true);
        let result = get_selected_index(&state, None).await;
        assert_eq!(result["index"], 2);
    }

    #[tokio::test]
    async fn set_selected_index_missing_index_is_invalid_args() {
        let (state, _tmp, _bcast) = make_daemon_state().await;
        let result = set_selected_index(&state, &json!({}), None).await;
        assert_eq!(result["error"], "invalid_args");
    }

    // ── resolve_perri_targets ────────────────────────────────────────────────
    //
    // `resolve_perri_targets` is a pure function of `(&PaneRegistry, &str)` —
    // exercised directly here, independent of the daemon harness above, since
    // that's the cheapest way to pin every classification rule (D1/D2).

    fn strs(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    /// A tag registered against an in-memory registry with a flat tree of
    /// `ids` plus a mandatory trailing `repl` leaf — every id in `ids` starts
    /// out unbound; callers bind whichever ones their test cares about.
    fn registry_with_panes(tag: &str, ids: &[&str]) -> PaneRegistry {
        let mut children: Vec<PaneTree> = ids
            .iter()
            .map(|id| PaneTree::Leaf {
                pane_id: id.to_string(),
            })
            .collect();
        children.push(PaneTree::Leaf {
            pane_id: "repl".into(),
        });
        let n = children.len();
        let mut reg = PaneRegistry::in_memory();
        reg.get_or_init(tag);
        reg.set_layout(
            tag,
            &json!({ "tree": PaneTree::Split {
                direction: SplitDirection::Vertical,
                ratios: vec![1.0 / n as f32; n],
                children,
            }}),
        )
        .unwrap();
        reg
    }

    #[test]
    fn resolve_perri_targets_classifies_every_pr_backed_source_as_pr() {
        let tag = "focus";
        let mut reg = registry_with_panes(tag, &["cp", "pd", "pc"]);
        reg.bind_source(tag, "cp", apply_layout::SOURCE_CURRENT_PR);
        reg.bind_source(tag, "pd", apply_layout::SOURCE_PR_DIFF);
        reg.bind_source(tag, "pc", apply_layout::SOURCE_PR_CONVERSATION);

        let targets = resolve_perri_targets(&reg, tag);
        assert_eq!(targets.pr, strs(&["cp", "pd", "pc"]));
        assert!(targets.queue.is_empty());
        // Of the three PR-backed sources, only the one bound to
        // perri.get_current_pr is a valid load_pr target — see the dedicated
        // crux test below for why pd/pc must be excluded.
        assert_eq!(targets.current_pr, strs(&["cp"]));
    }

    #[test]
    fn resolve_perri_targets_classifies_a_current_pr_bound_pane_as_pr_and_current_pr() {
        let tag = "focus";
        let mut reg = registry_with_panes(tag, &["cp"]);
        reg.bind_source(tag, "cp", apply_layout::SOURCE_CURRENT_PR);

        let targets = resolve_perri_targets(&reg, tag);
        assert_eq!(targets.pr, strs(&["cp"]));
        assert_eq!(targets.current_pr, strs(&["cp"]));
    }

    #[test]
    fn resolve_perri_targets_excludes_pr_diff_and_pr_conversation_bound_panes_from_current_pr() {
        // The crux classification this fix depends on. A pane bound to
        // perri.get_pr_diff/perri.get_pr_conversation renders structured
        // Diff/Conversation content — it remains `pr` content for
        // clear_current_pr's purposes, but `load_pr`'s plain-text
        // summary/highlights must never target it: that would be a
        // content-kind mismatch, and the source's own broadcaster would just
        // clobber the pushed text again within 30s anyway.
        let tag = "focus";
        let mut reg = registry_with_panes(tag, &["pd", "pc"]);
        reg.bind_source(tag, "pd", apply_layout::SOURCE_PR_DIFF);
        reg.bind_source(tag, "pc", apply_layout::SOURCE_PR_CONVERSATION);

        let targets = resolve_perri_targets(&reg, tag);
        assert_eq!(targets.pr, strs(&["pd", "pc"]), "both remain PR content");
        assert!(
            targets.current_pr.is_empty(),
            "pr_diff/pr_conversation-bound panes must never be a load_pr \
             target: {:?}",
            targets.current_pr
        );
    }

    #[test]
    fn resolve_perri_targets_classifies_a_queue_bound_pane_as_queue() {
        let tag = "focus";
        let mut reg = registry_with_panes(tag, &["q"]);
        reg.bind_source(tag, "q", SOURCE_PR_QUEUE);

        let targets = resolve_perri_targets(&reg, tag);
        assert_eq!(targets.queue, strs(&["q"]));
        assert!(targets.pr.is_empty());
        assert!(targets.current_pr.is_empty());
    }

    #[test]
    fn resolve_perri_targets_classifies_file_and_ticket_bound_panes_as_neither() {
        let tag = "focus";
        let mut reg = registry_with_panes(tag, &["f", "tk"]);
        reg.bind_source(tag, "f", apply_layout::SOURCE_FILE);
        reg.bind_source(tag, "tk", apply_layout::SOURCE_TICKET);

        let targets = resolve_perri_targets(&reg, tag);
        assert!(targets.pr.is_empty());
        assert!(targets.queue.is_empty());
        assert!(targets.current_pr.is_empty());
    }

    #[test]
    fn resolve_perri_targets_treats_unbound_legacy_diff_and_queue_ids_as_pr_and_queue() {
        // D2's narrow legacy bridge: a pane literally named "diff"/"queue"
        // with *no* binding at all — perri-standard's shape immediately after
        // `perri.load_pr({ highlights })` severed diff's binding.
        let tag = "focus";
        let reg = registry_with_panes(tag, &["diff", "queue"]);
        // deliberately left unbound

        let targets = resolve_perri_targets(&reg, tag);
        assert_eq!(targets.pr, strs(&["diff"]));
        assert_eq!(targets.queue, strs(&["queue"]));
        // The unbound legacy "diff" pane is the same state load_pr's own
        // highlights push leaves behind (via unbind_source) — it must remain
        // a valid load_pr target, or a second load_pr call after the first
        // severed the binding would regress to the unknown_pane warning.
        assert_eq!(targets.current_pr, strs(&["diff"]));
    }

    #[test]
    fn resolve_perri_targets_treats_other_unbound_panes_as_neither() {
        // Neither an agent-authored unbound pane nor the mandatory "repl"
        // leaf (also unbound, and appended by `registry_with_panes`) is PR or
        // queue content just because it exists.
        let tag = "focus";
        let reg = registry_with_panes(tag, &["notes"]);

        let targets = resolve_perri_targets(&reg, tag);
        assert!(targets.pr.is_empty());
        assert!(targets.queue.is_empty());
        assert!(targets.current_pr.is_empty());
    }

    #[test]
    fn resolve_perri_targets_returns_empty_for_an_unregistered_tag() {
        let reg = PaneRegistry::in_memory();
        let targets = resolve_perri_targets(&reg, "no-such-focus");
        assert_eq!(targets, PerriTargets::default());
    }
}
