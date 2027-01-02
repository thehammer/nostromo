//! What a `work` satellite may publish upstream: fixed-vocabulary metadata
//! only, never Carefeed text (W10; the sequencing memo's per-topic publish
//! table, `work` column).
//!
//! [`redact_for_uplink_metadata`] is an exhaustive match over every
//! `ServerMsg` variant (no `_` arm), so a new frame cannot be added without
//! deciding whether it may leave a work host. It rebuilds each allowed frame
//! from an allow-list of fields; anything it does not copy is blanked.
//! [`is_uplink_metadata_shape`] is the pure check the primary runs on what a
//! `work` satellite sent: re-running the redaction there would re-hash the
//! `f-` tags, so its output never equals its input.
//!
//! Besides the queues' and sessions' metadata, one frame says something the
//! daemon does by itself: Perri's auto-mode status card (`perri_auto_status`,
//! `docs/perri-auto-mode.md`), which names no repository, PR, person or device.

use sha2::{Digest, Sha256};

use crate::ipc::changes_device::{gate_only, ChangesGate};
use crate::ipc::peer::SensitiveTags;
use crate::ipc::protocol::{DecisionChoice, FocusMeta, ServerMsg, SessionInfo};
use crate::mother::crew::{
    AttentionEntry, CrewDecision, CrewGates, CrewProgress, GateResultEntry, GateSignal, LensEntry,
    LensFindings, MovedBack, ProgressEta, ProgressFlag, ProgressSignals, ReviewWave,
};
use crate::mother::{MotherJob, MotherStatus};

/// Job states Mother reports. Anything else is sent as `other`.
const STATES: &[&str] = &[
    "queued",
    "ready",
    "running",
    "awaiting",
    "paused",
    "succeeded",
    "failed",
    "cancelled",
    "canceled",
    "blocked",
];
/// Reason, activity, attention, flag and decision-kind words (Mother's crew
/// vocabulary). Anything else is sent as `other`.
const REASONS: &[&str] = &[
    "gate_hold",
    "gate_fix",
    "review_wave",
    "review_hold",
    "decision_awaiting",
    "gates",
    "review",
    "build",
    "rework",
    "present",
    "done",
    "decision",
    "question",
    "plan_review",
    "approval",
    "budget",
    "rate_limit",
    "quota",
    "auth",
    "stale",
    "conflict",
    "ci_failed",
    "gates_failed",
    "review_blocked",
    "blocked",
    "timeout",
    "crashed",
    "idle",
    "working",
    "waiting",
    "queued",
    "running",
    "failed",
    "cancelled",
    "none",
    // What the primary's push engine reads (W13): the reasons a job waits and
    // the attention kinds it counts. Mother's own fixed words, never text.
    "user",
    "adherence_blocked",
    "operator_hold",
    "cost_cap",
    "pipeline_blocked",
    "progress_stalled",
    "burn_ahead",
    "gates_incomplete",
];
const STAGES: &[&str] = &["build", "rework", "gates", "review", "present", "done"];
const RESULTS: &[&str] = &[
    "passed",
    "failed",
    "skipped",
    "unavailable",
    "running",
    "pending",
    "overridden",
    "none",
];
const BASES: &[&str] = &["none", "history", "default", "fallback", "estimate"];
/// The agents a session can run as, by bare name. Another agent is `other`.
const AGENTS: &[&str] = &[
    "claude", "codex", "gemini", "cody", "perri", "redd", "marty", "ada", "archie", "mother",
    "huey", "bishop",
];
const BUCKETS: &[&str] = &["requested", "needs_review", "changes_req", "dependabot"];
const OTHER: &str = "other";
const MAX_COUNT: u64 = 100_000;
const MAX_LIST: usize = 512;

/// HMAC-SHA256 (RFC 2104) over `sha2`, for the pseudonymous tags.
fn hmac_sha256(key: &[u8; 32], msg: &[u8]) -> [u8; 32] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for (i, k) in key.iter().enumerate() {
        ipad[i] ^= k;
        opad[i] ^= k;
    }
    let inner = Sha256::new()
        .chain_update(ipad)
        .chain_update(msg)
        .finalize();
    Sha256::new()
        .chain_update(opad)
        .chain_update(inner)
        .finalize()
        .into()
}

fn hex8(bytes: &[u8]) -> String {
    bytes.iter().take(4).map(|b| format!("{b:02x}")).collect()
}

/// `f-` plus 8 hex of HMAC-SHA256(host_key, `tag:` + tag): stable per host,
/// opaque to everyone without the key. The `tag:` prefix keeps this domain apart
/// from the repository pseudonyms, so one string used as both never maps to
/// matching digests.
pub fn pseudonymous_tag(host_key: &[u8; 32], tag: &str) -> String {
    format!(
        "f-{}",
        hex8(&hmac_sha256(host_key, format!("tag:{tag}").as_bytes()))
    )
}

/// A short, lower-case-hex reference to a Mother job: the id's last eight
/// characters when they are hex already, else a keyed hash of the id.
fn short_ref(host_key: &[u8; 32], id: &str) -> String {
    let tail: String = id
        .chars()
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if tail.len() == 8 && is_hex8(&tail) {
        tail
    } else {
        hex8(&hmac_sha256(host_key, id.as_bytes()))
    }
}

fn is_hex8(s: &str) -> bool {
    s.len() == 8
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `r-` plus 8 hex of HMAC-SHA256(host_key, `repo:` + repo): stable per host,
/// opaque to everyone without the key (and apart from the tag pseudonyms by the
/// prefix). Empty stays empty.
fn pseudonymous_repo(host_key: &[u8; 32], repo: &str) -> String {
    if repo.is_empty() {
        return String::new();
    }
    format!(
        "r-{}",
        hex8(&hmac_sha256(host_key, format!("repo:{repo}").as_bytes()))
    )
}

fn is_pseudonymous_repo(s: &str) -> bool {
    s.is_empty() || s.strip_prefix("r-").is_some_and(is_hex8)
}

pub(crate) fn is_focus_tag(s: &str) -> bool {
    s.strip_prefix("f-").is_some_and(is_hex8)
}

fn in_vocab(s: &str, set: &[&str]) -> bool {
    s == OTHER || set.contains(&s)
}

fn vocab(s: &str, set: &[&str]) -> String {
    if set.contains(&s) {
        s.to_string()
    } else {
        OTHER.to_string()
    }
}

fn vocab_opt(s: &Option<String>, set: &[&str]) -> Option<String> {
    s.as_deref().map(|v| vocab(v, set))
}

/// The one token any quota pause is sent as. The push engine must tell a quota
/// pause (which resumes on its own) from a hold, and needs only the prefix; the
/// rest of the value (`quota_5h`, ...) is never sent.
const QUOTA_PAUSE: &str = "quota_limit";

/// A pause reason: the crew vocabulary, or [`QUOTA_PAUSE`] for any `quota_*`.
fn paused_reason(s: &str) -> String {
    if s.starts_with("quota_") {
        QUOTA_PAUSE.to_string()
    } else {
        vocab(s, REASONS)
    }
}

fn agent(name: &str) -> String {
    let bare = name
        .trim()
        .rsplit(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    vocab(&bare, AGENTS)
}

/// A timestamp is kept only if it parses: it is a number, not text.
fn ts(s: &Option<String>) -> Option<String> {
    s.as_deref()
        .filter(|v| chrono::DateTime::parse_from_rfc3339(v).is_ok())
        .map(str::to_string)
}

fn cap32(n: Option<u32>) -> Option<u32> {
    n.map(|n| n.min(MAX_COUNT as u32))
}

fn cap64(n: Option<u64>) -> Option<u64> {
    n.map(|n| n.min(MAX_COUNT))
}

pub(crate) fn tag_ok_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

// ── Mother job ───────────────────────────────────────────────────────────────

fn metadata_job(job: &MotherJob, key: &[u8; 32]) -> MotherJob {
    let mut out = MotherJob {
        id: short_ref(key, &job.id),
        state: vocab(&job.state, STATES),
        paused_reason: job.paused_reason.as_deref().map(paused_reason),
        // A timestamp is a number, not text: the push engine's grace delay starts here.
        paused_at: job.paused_at,
        activity: vocab_opt(&job.activity, REASONS),
        crew_opt_in: job.crew_opt_in,
        // `status_line` is deliberately not copied: it is free text (gate names,
        // reasons), and nothing but a fixed word leaves a work host. Because it
        // is blank here, `job_shape_ok` refuses a work host's job that carries one.
        ..MotherJob::default()
    };
    out.gates = job.gates.as_ref().map(|g| CrewGates {
        status: vocab_opt(&g.status, RESULTS),
        attempt: cap32(g.attempt),
        max_attempts: cap32(g.max_attempts),
        results: g
            .results
            .iter()
            .take(MAX_LIST)
            .map(|r| GateResultEntry {
                result: vocab(&r.result, RESULTS),
                blocking: r.blocking,
                ..GateResultEntry::default()
            })
            .collect(),
        ..CrewGates::default()
    });
    out.review_wave = job.review_wave.as_ref().map(|w| ReviewWave {
        cycle: cap32(w.cycle),
        cycle_cap: cap32(w.cycle_cap),
        status: vocab_opt(&w.status, RESULTS),
        lenses: w
            .lenses
            .iter()
            .take(MAX_LIST)
            .map(|l| LensEntry {
                state: vocab(&l.state, RESULTS),
                findings: LensFindings {
                    blocking: l.findings.blocking.min(MAX_COUNT as u32),
                    advisory: l.findings.advisory.min(MAX_COUNT as u32),
                },
                ..LensEntry::default()
            })
            .collect(),
        coverage_gaps: cap32(w.coverage_gaps),
        ..ReviewWave::default()
    });
    out.decision = job.decision.as_ref().map(|d| CrewDecision {
        kind: vocab(&d.kind, REASONS),
        resolved_at: d.resolved_at.as_ref().map(|_| "resolved".to_string()),
        ..CrewDecision::default()
    });
    let entries = |src: &[AttentionEntry]| -> Vec<AttentionEntry> {
        src.iter()
            .take(MAX_LIST)
            .map(|a| AttentionEntry {
                reason: vocab(&a.reason, REASONS),
                since: ts(&a.since),
                acked: a.acked,
            })
            .collect()
    };
    out.attention = entries(&job.attention);
    out.attention_reasons = entries(&job.attention_reasons);
    out.progress = job.progress.as_ref().map(|p| CrewProgress {
        v: cap32(p.v),
        pct: p.pct.map(|n| n.min(100)),
        stage: vocab_opt(&p.stage, STAGES),
        signals: p.signals.as_ref().map(|s| ProgressSignals {
            stage: vocab_opt(&s.stage, STAGES),
            gates: s.gates.as_ref().map(|g| GateSignal {
                passed: g.passed.min(MAX_COUNT as u32),
                failed: g.failed.min(MAX_COUNT as u32),
                total: g.total.min(MAX_COUNT as u32),
            }),
            elapsed_active_s: cap64(s.elapsed_active_s),
            cost: None,
        }),
        eta: p.eta.as_ref().map(|e| ProgressEta {
            lo_s: cap64(e.lo_s),
            hi_s: cap64(e.hi_s),
            label: None,
            basis: vocab_opt(&e.basis, BASES),
        }),
        paused: p.paused,
        moved_back: p.moved_back.as_ref().map(|m| MovedBack {
            reason: vocab_opt(&m.reason, REASONS),
            at: None,
        }),
        flags: p
            .flags
            .iter()
            .take(MAX_LIST)
            .map(|f| ProgressFlag {
                reason: vocab(&f.reason, REASONS),
                since: ts(&f.since),
            })
            .collect(),
        label: None,
        updated_at: None,
    });
    out
}

/// Is `j` exactly what [`metadata_job`] makes? The redaction is idempotent on
/// its own output (a ref that is already eight hex is kept whatever the key),
/// so a job passes only if redacting it changes nothing: every blanked field is
/// blank, every word is in its vocabulary, every list and number is within its
/// cap. A new `MotherJob` field the redaction does not copy is checked here
/// with no further edit.
fn job_shape_ok(j: &MotherJob) -> bool {
    is_hex8(&j.id) && metadata_job(j, &[0u8; 32]) == *j
}

// ── Focus and session frames ─────────────────────────────────────────────────

fn metadata_focus(m: &FocusMeta, key: &[u8; 32]) -> FocusMeta {
    let agent_name = agent(&m.agent_name);
    FocusMeta {
        tag: pseudonymous_tag(key, &m.tag),
        display_name: agent_name.clone(),
        agent_name,
        project_name: None,
        org: None,
        is_built_in: m.is_built_in,
        session_summary: None,
        label: None,
        project_path: None,
        select_for_client: None,
        initial_model: None,
        initial_effort: None,
        no_codebase: None,
        cwd: None,
        keep_running: None,
        started_from: None,
    }
}

fn focus_shape_ok(m: &FocusMeta) -> bool {
    is_focus_tag(&m.tag)
        && in_vocab(&m.agent_name, AGENTS)
        && m.display_name == m.agent_name
        && m.project_name.is_none()
        && m.org.is_none()
        && m.session_summary.is_none()
        && m.label.is_none()
        && m.project_path.is_none()
        && m.select_for_client.is_none()
        && m.initial_model.is_none()
        && m.initial_effort.is_none()
        && m.no_codebase.is_none()
        && m.cwd.is_none()
        && m.keep_running.is_none()
        && m.started_from.is_none()
}

fn metadata_session(s: &SessionInfo, key: &[u8; 32]) -> SessionInfo {
    SessionInfo {
        tag: pseudonymous_tag(key, &s.tag),
        agent_name: agent(&s.agent_name),
        view_name: String::new(),
        session_id: None,
        alive: s.alive,
        remote_control: s.remote_control,
        state: s.state,
        stop_reason: None,
        mcp_bridge_connected: s.mcp_bridge_connected,
        agent_turns: None,
        agent_messages: None,
        agent_problems: None,
        activity_epoch: None,
        last_problem: None,
    }
}

fn session_shape_ok(s: &SessionInfo) -> bool {
    is_focus_tag(&s.tag)
        && in_vocab(&s.agent_name, AGENTS)
        && s.view_name.is_empty()
        && s.session_id.is_none()
        && s.stop_reason.is_none()
        && s.agent_turns.is_none()
        && s.agent_messages.is_none()
        && s.agent_problems.is_none()
        && s.activity_epoch.is_none()
        && s.last_problem.is_none()
}

/// The shape of `msg` as a `work` satellite may publish it, or `None` when
/// the frame may not leave a work host at all.
///
/// Frames that carry no `host` field (and so cannot be attributed on the
/// primary), transcripts, panes, approvals' content, Teri/Fred/work frames,
/// terminals and every administrative frame return `None`. The match has no
/// wildcard arm on purpose.
///
/// `tags` is the daemon's [`SensitiveTags`], the list the network redaction
/// uses. A pseudonymous tag looks the same for a Huey (sensitive) focus as for
/// any other, so the primary's shape check cannot catch it: nothing about a
/// sensitive focus leaves a `work` host. A focus-scoped frame for a sensitive
/// tag returns `None`; the list frames drop their sensitive sessions, focuses
/// and jobs.
pub fn redact_for_uplink_metadata(
    msg: ServerMsg,
    host_key: &[u8; 32],
    tags: &SensitiveTags,
) -> Option<ServerMsg> {
    match msg {
        ServerMsg::MotherJobs { jobs, host } => Some(ServerMsg::MotherJobs {
            jobs: jobs
                .iter()
                .filter(|j| !j.is_work_send() && !tags.job_is_sensitive(&j.id))
                .take(MAX_LIST)
                .map(|j| metadata_job(j, host_key))
                .collect(),
            host,
        }),
        ServerMsg::MotherStatusline(status) => Some(ServerMsg::MotherStatusline(MotherStatus {
            running: status.running.min(MAX_COUNT as usize),
            queued: status.queued.min(MAX_COUNT as usize),
            failed: status.failed.min(MAX_COUNT as usize),
            awaiting: status.awaiting.min(MAX_COUNT as usize),
            host: status.host,
        })),
        ServerMsg::PerriState { tag, .. } if tags.tag_is_sensitive(&tag) => None,
        ServerMsg::SessionState { tag, .. }
        | ServerMsg::SessionBridge { tag, .. }
        | ServerMsg::ApprovalPending { tag, .. }
        | ServerMsg::DecisionRequest { tag, .. }
        | ServerMsg::DecisionResolved { tag, .. }
        | ServerMsg::TrackerSummary { tag, .. }
            if tags.tag_is_sensitive(&tag) =>
        {
            None
        }
        ServerMsg::FocusCreated { meta, .. }
            if tags.focus_is_sensitive(&meta.tag, &meta.agent_name) =>
        {
            None
        }
        ServerMsg::PerriState {
            tag,
            queue,
            host,
            queue_unfetched,
            queue_stale,
            queue_hidden,
            curation,
            ..
        } => Some(ServerMsg::PerriState {
            tag: pseudonymous_tag(host_key, &tag),
            queue: queue
                .iter()
                .take(MAX_LIST)
                .map(|q| metadata_queue_item(q, host_key))
                .collect(),
            current: None,
            jira_site: None,
            host,
            queue_unfetched,
            queue_stale,
            queue_hidden: queue_hidden
                .iter()
                .take(MAX_LIST)
                .map(|q| metadata_queue_item(q, host_key))
                .collect(),
            curation: curation.map(|c| crate::data::perri_curation::QueueCuration {
                revision: c.revision.min(MAX_COUNT),
                counts: cap_counts(c.counts),
                import_notice: None,
                // A closed word: kept.
                store: c.store,
                mirror: c.mirror,
            }),
        }),
        ServerMsg::SessionState { tag, state, host } => Some(ServerMsg::SessionState {
            tag: pseudonymous_tag(host_key, &tag),
            state,
            host,
        }),
        ServerMsg::SessionBridge {
            tag,
            connected,
            host,
        } => Some(ServerMsg::SessionBridge {
            tag: pseudonymous_tag(host_key, &tag),
            connected,
            host,
        }),
        ServerMsg::SessionListResp { sessions, host } => Some(ServerMsg::SessionListResp {
            sessions: sessions
                .iter()
                .filter(|s| !tags.focus_is_sensitive(&s.tag, &s.agent_name))
                .take(MAX_LIST)
                .map(|s| metadata_session(s, host_key))
                .collect(),
            host,
        }),
        ServerMsg::FocusListResp { focuses, host } => Some(ServerMsg::FocusListResp {
            focuses: focuses
                .iter()
                .filter(|m| !tags.focus_is_sensitive(&m.tag, &m.agent_name))
                .take(MAX_LIST)
                .map(|m| metadata_focus(m, host_key))
                .collect(),
            host,
        }),
        ServerMsg::FocusRegistryUpdated { focuses, host } => {
            Some(ServerMsg::FocusRegistryUpdated {
                focuses: focuses
                    .iter()
                    .filter(|m| !tags.focus_is_sensitive(&m.tag, &m.agent_name))
                    .take(MAX_LIST)
                    .map(|m| metadata_focus(m, host_key))
                    .collect(),
                host,
            })
        }
        ServerMsg::FocusCreated { meta, host } => Some(ServerMsg::FocusCreated {
            meta: metadata_focus(&meta, host_key),
            host,
        }),
        // Rebuilt field by field: the push facts a personal satellite may stamp
        // (device approvals slice 2) never leave a work host.
        ServerMsg::ApprovalPending {
            tag, count, host, ..
        } => Some(ServerMsg::ApprovalPending {
            tag: pseudonymous_tag(host_key, &tag),
            count: count.min(MAX_COUNT as u32),
            host,
            devices_may_answer: false,
            agent_class: None,
            repo: None,
            repo_owner: None,
        }),
        ServerMsg::DecisionRequest {
            tag,
            request_id,
            choices,
            host,
            deadline,
            agent_class,
            operator_presence,
            ..
        } => {
            if !tag_ok_request_id(&request_id) {
                return None;
            }
            Some(ServerMsg::DecisionRequest {
                tag: pseudonymous_tag(host_key, &tag),
                request_id,
                prompt: String::new(),
                detail: None,
                choices: (0..choices.len().min(MAX_LIST))
                    .map(|i| DecisionChoice {
                        id: format!("c{i}"),
                        label: String::new(),
                        detail: None,
                        is_default: false,
                    })
                    .collect(),
                context_pane_id: None,
                host,
                // Closed-vocabulary facts the primary's push engine needs (W13):
                // a timestamp, an enum mapped before egress, an enum. The
                // repository name and owner are dropped: a work host's is work data.
                deadline,
                agent_class,
                operator_presence,
                repo: None,
                repo_owner: None,
                // The two closed facts about who may answer are stamped after
                // this, by the uplink (`stamp_decision_request`), once its gate
                // has been asked; this function leaves them off.
                devices_may_answer: false,
                stays_on_host: None,
                you_may_answer: false,
            })
        }
        ServerMsg::DecisionResolved {
            tag,
            request_id,
            resolution,
            host,
            ..
        } => {
            if !tag_ok_request_id(&request_id) {
                return None;
            }
            Some(ServerMsg::DecisionResolved {
                tag: pseudonymous_tag(host_key, &tag),
                request_id,
                resolution,
                choice_id: None,
                host,
                by_device: None,
            })
        }
        // Perri's auto mode as a card: closed words, minutes and one count. The
        // names of who turned it on or off are blanked.
        ServerMsg::PerriAutoStatus { host, auto } => Some(ServerMsg::PerriAutoStatus {
            host,
            auto: crate::perri_auto::card::for_work_host(auto),
        }),
        // A work host's open PRs stay on it: the gate, and nothing else.
        ServerMsg::ChangesDeviceState { host, .. } => Some(gate_only(
            host,
            false,
            ChangesGate::StaysOnHost,
        )),
        // A work host does not take part in new sessions from devices, and its
        // card says that and nothing else.
        ServerMsg::DeviceSessionsCard { host, .. } => Some(ServerMsg::DeviceSessionsCard {
            host,
            supported: false,
            gate: crate::ipc::protocol::NewSessionGate::NotPersonal,
        }),
        ServerMsg::TrackerSummary {
            tag,
            has_tracker,
            counts,
            host,
        } => Some(ServerMsg::TrackerSummary {
            tag: pseudonymous_tag(host_key, &tag),
            has_tracker,
            counts: crate::tracker::Counts {
                todo: counts.todo.min(MAX_COUNT as usize),
                in_progress: counts.in_progress.min(MAX_COUNT as usize),
                blocked: counts.blocked.min(MAX_COUNT as usize),
                needs_you: counts.needs_you.min(MAX_COUNT as usize),
                done: counts.done.min(MAX_COUNT as usize),
            },
            host,
        }),

        // Everything else stays on the host: no host field to attribute it
        // by, content, administration, or another peer's business.
        ServerMsg::Welcome { .. }
        | ServerMsg::Activity(..)
        | ServerMsg::TeriState { .. }
        | ServerMsg::MotherAwaitDetected(..)
        | ServerMsg::FredState { .. }
        // Slack never leaves the Mac that holds the sign-in: not a satellite's
        // uplink either.
        | ServerMsg::SlackState { .. }
        | ServerMsg::SlackConversation { .. }
        | ServerMsg::SlackResult { .. }
        | ServerMsg::FredArchiveResult { .. }
        | ServerMsg::Pong
        | ServerMsg::Error { .. }
        | ServerMsg::SessionSpawned { .. }
        | ServerMsg::SessionTurns { .. }
        | ServerMsg::SessionTurnDelta { .. }
        | ServerMsg::SessionTurnOrigin { .. }
        | ServerMsg::SessionAttachRefused { .. }
        | ServerMsg::SessionPermissionRequest { .. }
        | ServerMsg::SessionExited { .. }
        | ServerMsg::SessionDown { .. }
        | ServerMsg::SessionSummaryUpdate { .. }
        | ServerMsg::MotherPeek { .. }
        | ServerMsg::FocusLayout { .. }
        | ServerMsg::PaneContent { .. }
        | ServerMsg::ApprovalRequest { .. }
        | ServerMsg::ApprovalPreview { .. }
        | ServerMsg::ApprovalsSnapshot { .. }
        | ServerMsg::ApprovalResolved { .. }
        | ServerMsg::ApprovalSessionRules { .. }
        | ServerMsg::ApprovalRules { .. }
        | ServerMsg::ApprovalGuardBlocked { .. }
        | ServerMsg::ApprovalsLogPage { .. }
        | ServerMsg::ApprovalsLogDetail { .. }
        | ServerMsg::ApprovalsLogRefused { .. }
        | ServerMsg::ApprovalAnswerRefused { .. }
        | ServerMsg::ClaudeLoginState { .. }
        | ServerMsg::SessionAutostartState { .. }
        | ServerMsg::PaneActionResult { .. }
        | ServerMsg::Notification { .. }
        | ServerMsg::ActivitySnapshot { .. }
        | ServerMsg::ActivityHealth { .. }
        | ServerMsg::WorkSourceStatus { .. }
        | ServerMsg::WorkSnapshot { .. }
        | ServerMsg::TeriPicks { .. }
        | ServerMsg::WorkDetail { .. }
        | ServerMsg::StandupState { .. }
        | ServerMsg::StandupDay { .. }
        | ServerMsg::WorkSendPreview { .. }
        | ServerMsg::WorkSendResult { .. }
        | ServerMsg::Withheld { .. }
        | ServerMsg::ModelCatalog { .. }
        | ServerMsg::SessionModelState(..)
        | ServerMsg::ModelDefaults { .. }
        | ServerMsg::ModelRequestResult { .. }
        | ServerMsg::SessionQueue { .. }
        | ServerMsg::SessionQueueResult { .. }
        | ServerMsg::SessionQueueReturned { .. }
        | ServerMsg::SessionTasks { .. }
        | ServerMsg::SessionTaskDetail { .. }
        | ServerMsg::SessionCommands { .. }
        | ServerMsg::ConversationHistory { .. }
        | ServerMsg::ConversationResumeResult { .. }
        | ServerMsg::ConversationHistoryChanged { .. }
        | ServerMsg::ConversationResumeFailed { .. }
        | ServerMsg::SessionTaskStopResult { .. }
        | ServerMsg::SessionMcpResult { .. }
        | ServerMsg::SessionTaskOutputResult { .. }
        | ServerMsg::TrackerBoard { .. }
        | ServerMsg::TrackerEditResult { .. }
        | ServerMsg::TerminalList { .. }
        | ServerMsg::TerminalState { .. }
        | ServerMsg::TerminalClosed(..)
        | ServerMsg::TerminalReplay { .. }
        | ServerMsg::TerminalOutput { .. }
        | ServerMsg::TerminalRefused { .. }
        | ServerMsg::TerminalRemoteSummary { .. }
        | ServerMsg::TerminalStagingList { .. }
        | ServerMsg::CommandOffers { .. }
        | ServerMsg::RunCommandStarted { .. }
        | ServerMsg::RunCommandOutput { .. }
        | ServerMsg::RunCommandFinished { .. }
        | ServerMsg::RunCommandRefused { .. }
        | ServerMsg::RunCommandSnapshotBegin { .. }
        | ServerMsg::RunCommandSnapshotRun { .. }
        | ServerMsg::RunCommandSnapshotEnd { .. }
        | ServerMsg::RunCommandRunError { .. }
        | ServerMsg::RemoteShellTargets { .. }
        | ServerMsg::RemoteShellConfirmRequest { .. }
        | ServerMsg::RemoteShellResolved { .. }
        | ServerMsg::EnvTunnelConfirmRequest { .. }
        | ServerMsg::EnvTunnelResolved { .. }
        | ServerMsg::EnvTunnelOpened { .. }
        | ServerMsg::EnvTunnelRefused { .. }
        | ServerMsg::EnvTunnelList { .. }
        | ServerMsg::EnvPolicyPreview { .. }
        | ServerMsg::EnvPolicyState { .. }
        | ServerMsg::EnvTunnelUnsanctioned { .. }
        | ServerMsg::DaemonReconnected
        | ServerMsg::MotherNoticeState { .. }
        | ServerMsg::AuthoredPrPreview { .. }
        | ServerMsg::AuthoredPrNotifyResult { .. }
        | ServerMsg::AuthoredPrStartSessionResult { .. }
        | ServerMsg::AuthoredPrLinkResult { .. }
        | ServerMsg::AuthoredPrMarkHandledResult { .. }
        | ServerMsg::AuthoredPrMergeResult { .. }
        | ServerMsg::PerriQueueActResult { .. }
        | ServerMsg::PerriQueueHistoryResp { .. }
        // The primary's manual states go down to a personal satellite only
        // and never up from any: nothing about them leaves a work host.
        | ServerMsg::PerriHiddenSync { .. }
        | ServerMsg::PerriHiddenWriteResult { .. }
        | ServerMsg::PerriHiddenHistoryResp { .. }
        | ServerMsg::AuthoredPrs { .. }
        | ServerMsg::PairOffer { .. }
        | ServerMsg::Paired { .. }
        | ServerMsg::DeviceTokenRotated { .. }
        | ServerMsg::PairRefused { .. }
        | ServerMsg::Unauthorized { .. }
        | ServerMsg::DeviceUnpaired
        | ServerMsg::PushSentLog { .. }
        | ServerMsg::PushWaiting { .. }
        | ServerMsg::PushDetail { .. }
        | ServerMsg::PushStatus(_)
        | ServerMsg::PushAdmin { .. }
        | ServerMsg::PushAdminTestResult { .. }
        | ServerMsg::DevicePairing { .. }
        | ServerMsg::DevicePairOutcome { .. }
        | ServerMsg::DeviceTvRequestsResp { .. }
        | ServerMsg::DeviceTvApproveResp { .. }
        | ServerMsg::DeviceTvProfileResp { .. }
        | ServerMsg::DeviceTvRequestsChanged { .. }
        | ServerMsg::Devices { .. }
        | ServerMsg::DeviceRevoked { .. }
        | ServerMsg::DeviceRenamed { .. }
        | ServerMsg::DeviceAdminError { .. }
        // The Act tier never goes to the work path: a work satellite is sent no
        // roster and its acceptance reports are dropped.
        | ServerMsg::DeviceActOffer { .. }
        | ServerMsg::DeviceActState { .. }
        | ServerMsg::DeviceActRoster { .. }
        | ServerMsg::DeviceActAcceptances { .. }
        | ServerMsg::DeviceActResult { .. }
        | ServerMsg::DeviceWatchPairing { .. }
        | ServerMsg::DeviceActAudit { .. }
        | ServerMsg::DeviceActivity { .. }
        // The attach frames of the Act tier answer a routed attach, which a
        // work satellite never gets; its presence and gate reports are local.
        | ServerMsg::SessionQuestionState { .. }
        | ServerMsg::SessionApprovalStall { .. }
        | ServerMsg::SessionDeviceGate { .. }
        // A card and the approvals switch never go to the work path.
        | ServerMsg::SessionApprovalCard { .. }
        // A work host's decision text has its own carrier and gate
        // (`device_decision_card`); the metadata path never holds it.
        | ServerMsg::DeviceDecisionCard { .. }
        // Agent visuals: a work host never shows a picture; nothing visual
        // is carried on the metadata path.
        | ServerMsg::VisualData { .. }
        | ServerMsg::VisualUnavailable { .. }
        // Client diagnostics never leave this Mac: both frames are local only.
        | ServerMsg::ClientDiagnosticsResult { .. }
        | ServerMsg::ClientDiagnosticsResp { .. }
        | ServerMsg::DeviceApprovalsState { .. }
        | ServerMsg::DeviceDecisionsState { .. }
        // Perri's review decisions never leave this Mac on the uplink.
        | ServerMsg::PerriDecisions { .. }
        | ServerMsg::PerriDecisionAnswerResult { .. }
        // Perri's headless run never leaves this Mac on the uplink.
        | ServerMsg::PerriRunStartResult { .. }
        | ServerMsg::PerriRunState { .. }
        // Perri from devices is a personal host's: a work host publishes no
        // projection and never serves a drafted review's text.
        | ServerMsg::DevicePerriState { .. }
        // The Mac's switch, and the names a new session can be started with.
        | ServerMsg::DeviceSessionsState { .. }
        | ServerMsg::NewSessionOptions { .. }
        | ServerMsg::PerriDeviceState { .. }
        | ServerMsg::PerriReviewText { .. }
        // Auto mode in full names the GitHub account, and its audit names
        // repositories: this Mac's own peers only.
        | ServerMsg::PerriAutoState { .. }
        | ServerMsg::PerriAutoLogRows { .. }
        | ServerMsg::FocusDevicePresence { .. }
        | ServerMsg::FocusDeviceGates { .. }
        | ServerMsg::DeviceSharingResult { .. }
        | ServerMsg::DeviceSharingState { .. }
        | ServerMsg::Hosts { .. }
        | ServerMsg::HostUnavailable { .. }
        | ServerMsg::Gap { .. }
        | ServerMsg::DeviceAdminLevel { .. }
        // This Mac's own power state: never leaves the Mac.
        | ServerMsg::KeepAwakeState { .. }
        // A satellite's own link state: never leaves the Mac.
        | ServerMsg::UplinkSecurityState { .. } => None,
    }
}

/// One queue row for a work-satellite uplink: the closed words (`group`,
/// `reason`, `also_reviewed`, `my_last_verdict`) and the dependabot flags pass;
/// every text field, version, package name and the reviewed head is dropped.
fn metadata_queue_item(
    q: &crate::data::perri_queue::PrQueueItem,
    host_key: &[u8; 32],
) -> crate::data::perri_queue::PrQueueItem {
    crate::data::perri_queue::PrQueueItem {
        number: q.number,
        bucket: vocab(&q.bucket, BUCKETS),
        // The repository is pseudonymous (so two PRs with one number
        // in two repositories stay two items), and the size is a number.
        repo: pseudonymous_repo(host_key, &q.repo),
        changed_lines: cap64(q.changed_lines),
        group: q.group,
        reason: q.reason,
        also_reviewed: q.also_reviewed,
        my_last_verdict: q.my_last_verdict,
        dependabot: q
            .dependabot
            .as_ref()
            .map(|d| crate::data::perri_curation::DependabotFacts {
                update_type: d.update_type,
                ecosystem: d.ecosystem,
                batch_ready: d.batch_ready,
                has_foreign_commits: d.has_foreign_commits,
                ..Default::default()
            }),
        // A manual state's closed words only: no reason, person or label,
        // and no times.
        hidden: q
            .hidden
            .as_ref()
            .map(|h| crate::data::perri_queue::HiddenFacts {
                state: h.state,
                set_by: crate::data::perri_curation::SetBy {
                    kind: h.set_by.kind,
                    label: String::new(),
                    via: None,
                },
                ..Default::default()
            }),
        ..Default::default()
    }
}

fn cap_counts(
    c: crate::data::perri_curation::QueueCounts,
) -> crate::data::perri_curation::QueueCounts {
    let cap = |n: u32| n.min(MAX_COUNT as u32);
    crate::data::perri_curation::QueueCounts {
        needs_you: cap(c.needs_you),
        bumps_ready: cap(c.bumps_ready),
        awaiting_author: cap(c.awaiting_author),
        approved_replies: cap(c.approved_replies),
        held: cap(c.held),
        deferred: cap(c.deferred),
        ignored: cap(c.ignored),
        ci_not_ready: cap(c.ci_not_ready),
    }
}

/// Is a queue row what [`metadata_queue_item`] makes?
fn queue_item_shape_ok(q: &crate::data::perri_queue::PrQueueItem) -> bool {
    in_vocab(&q.bucket, BUCKETS)
        && q.changed_lines.is_none_or(|n| n <= MAX_COUNT)
        && is_pseudonymous_repo(&q.repo)
        && q.title.is_empty()
        && q.author.is_empty()
        && q.url.is_empty()
        && q.head_sha.is_empty()
        && q.tickets.is_empty()
        && !q.new_activity
        && !q.author_responded
        && !q.others_reviewed
        && !q.is_bot
        && q.my_last_reviewed_head.is_none()
        && q.dependabot.as_ref().is_none_or(|d| {
            d.from_version.is_none() && d.to_version.is_none() && d.package.is_none()
        })
        && q.hidden.as_ref().is_none_or(|h| {
            h.reason.is_empty()
                && h.deferred_to.is_none()
                && h.set_by.label.is_empty()
                && h.set_at.is_none()
                && h.until.is_none()
                && h.resurface_on.is_empty()
        })
}

/// Does `msg` have the shape [`redact_for_uplink_metadata`] produces (host
/// tag aside: the `f-` hashes cannot be recomputed here)? A pure check on
/// what the primary received from a `work` satellite: every field the
/// metadata function blanks is absent or empty, every focus tag is `f-` and
/// eight hex, every job ref is eight hex, every enum is in its vocabulary
/// (or `other`), counts are bounded. Variants outside the metadata set are
/// `false`.
pub fn is_uplink_metadata_shape(msg: &ServerMsg) -> bool {
    match msg {
        ServerMsg::MotherJobs { jobs, .. } => {
            jobs.len() <= MAX_LIST && jobs.iter().all(job_shape_ok)
        }
        ServerMsg::MotherStatusline(s) => [s.running, s.queued, s.failed, s.awaiting]
            .iter()
            .all(|n| *n as u64 <= MAX_COUNT),
        ServerMsg::PerriState {
            tag,
            queue,
            current,
            jira_site,
            queue_hidden,
            curation,
            ..
        } => {
            is_focus_tag(tag)
                && current.is_none()
                && jira_site.is_none()
                && queue.len() <= MAX_LIST
                && queue.iter().all(queue_item_shape_ok)
                && queue_hidden.len() <= MAX_LIST
                && queue_hidden.iter().all(queue_item_shape_ok)
                && curation.is_none_or(|c| {
                    let k = c.counts;
                    c.revision <= MAX_COUNT
                        && c.import_notice.is_none()
                        && [
                            k.needs_you,
                            k.bumps_ready,
                            k.awaiting_author,
                            k.approved_replies,
                            k.held,
                            k.deferred,
                            k.ignored,
                            k.ci_not_ready,
                        ]
                        .iter()
                        .all(|n| u64::from(*n) <= MAX_COUNT)
                })
        }
        ServerMsg::SessionState { tag, .. } | ServerMsg::SessionBridge { tag, .. } => {
            is_focus_tag(tag)
        }
        ServerMsg::SessionListResp { sessions, .. } => {
            sessions.len() <= MAX_LIST && sessions.iter().all(session_shape_ok)
        }
        ServerMsg::FocusListResp { focuses, .. }
        | ServerMsg::FocusRegistryUpdated { focuses, .. } => {
            focuses.len() <= MAX_LIST && focuses.iter().all(focus_shape_ok)
        }
        ServerMsg::FocusCreated { meta, .. } => focus_shape_ok(meta),
        ServerMsg::ApprovalPending {
            tag,
            count,
            devices_may_answer,
            agent_class,
            repo,
            repo_owner,
            ..
        } => {
            is_focus_tag(tag)
                && u64::from(*count) <= MAX_COUNT
                && !devices_may_answer
                && agent_class.is_none()
                && repo.is_none()
                && repo_owner.is_none()
        }
        ServerMsg::DecisionRequest {
            tag,
            request_id,
            prompt,
            detail,
            choices,
            context_pane_id,
            repo,
            repo_owner,
            you_may_answer,
            ..
        } => {
            // `devices_may_answer` and `stays_on_host` are closed facts (a
            // flag and an enum from a fixed set) and are the only ones a work
            // host's metadata shell may carry; `you_may_answer` is the
            // primary's alone.
            is_focus_tag(tag)
                && tag_ok_request_id(request_id)
                && !you_may_answer
                && repo.is_none()
                && repo_owner.is_none()
                && prompt.is_empty()
                && detail.is_none()
                && context_pane_id.is_none()
                && choices.len() <= MAX_LIST
                && choices.iter().enumerate().all(|(i, c)| {
                    c.id == format!("c{i}")
                        && c.label.is_empty()
                        && c.detail.is_none()
                        && !c.is_default
                })
        }
        ServerMsg::DecisionResolved {
            tag,
            request_id,
            choice_id,
            by_device,
            ..
        } => {
            is_focus_tag(tag)
                && tag_ok_request_id(request_id)
                && choice_id.is_none()
                && by_device.is_none()
        }
        ServerMsg::TrackerSummary { tag, counts, .. } => {
            is_focus_tag(tag)
                && [
                    counts.todo,
                    counts.in_progress,
                    counts.blocked,
                    counts.needs_you,
                    counts.done,
                ]
                .iter()
                .all(|n| *n as u64 <= MAX_COUNT)
        }
        ServerMsg::PerriAutoStatus { auto, .. } => crate::perri_auto::card::is_work_shape(auto),
        ServerMsg::DeviceSessionsCard {
            supported, gate, ..
        } => !supported && *gate == crate::ipc::protocol::NewSessionGate::NotPersonal,
        ServerMsg::ChangesDeviceState {
            host: _,
            gate,
            rows,
            withheld_count,
            truncated,
            checked_at,
            poll,
            token,
            updated_at,
            local,
        } => {
            *gate == ChangesGate::StaysOnHost
                && rows.is_empty()
                && withheld_count.is_none()
                && !truncated
                && checked_at.is_none()
                && poll.is_none()
                && token.is_none()
                && updated_at.is_none()
                && !local
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 32] = [7; 32];

    #[test]
    fn tag_and_repo_pseudonyms_are_domain_separated() {
        // One string used as both a tag and a repository must not give the same
        // digest: a primary could otherwise equate the two.
        for s in ["perri", "Carefeed/admin-portal", "x"] {
            assert_ne!(
                &pseudonymous_tag(&KEY, s)[2..],
                &pseudonymous_repo(&KEY, s)[2..],
                "{s}"
            );
            // And neither is the bare keyed hash of the string.
            let bare = hex8(&hmac_sha256(&KEY, s.as_bytes()));
            assert_ne!(&pseudonymous_tag(&KEY, s)[2..], bare, "{s}");
            assert_ne!(&pseudonymous_repo(&KEY, s)[2..], bare, "{s}");
        }
        assert_eq!(pseudonymous_repo(&KEY, ""), "", "empty stays empty");
    }
}
