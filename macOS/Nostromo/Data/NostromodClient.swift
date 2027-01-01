import Foundation
import Combine
import os
import NostromoKit

private let log = Logger(subsystem: "dev.nostromo.mac", category: "ipc")

// MARK: - Wire types (ClientMsg outbound)

private struct ClientHello: Encodable {
    let type_            = "hello"
    let clientId:         String
    let protocolVersion:  Int
    /// Says this is the Mac app. The daemon also checks the connecting
    /// process's app bundle; only both together let this connection answer
    /// an agent's decision. Older daemons ignore the key.
    let clientKind       = "mac_app"
    /// What this app renders beyond the base protocol. `merged_turns_v1`: a turn may answer several
    /// queued messages the daemon merged into one frame (`DaemonTurn.userParts`). Older daemons
    /// ignore the key.
    let capabilities     = [mergedTurnsFeature]
    /// Which build this app is (`scripts/build-identity.sh`), only when it names a commit. The daemon shows
    /// it to the agent on request (`nostromo.get_self`). Older daemons ignore the key.
    let clientBuild      = BuildIdentity.reported.isKnown ? BuildIdentity.reported : nil
    enum CodingKeys: String, CodingKey {
        case type_           = "type"
        case clientId        = "client_id"
        case protocolVersion = "protocol_version"
        case clientKind      = "client_kind"
        case capabilities
        case clientBuild     = "client_build"
    }
}

private struct ClientSubscribe: Encodable {
    let type_  = "subscribe"
    let topics: [String]
    /// Whether this app shows permission-approval requests. The daemon holds a
    /// request for a human only while a verified app that says so is connected, so
    /// the claim is made only on a connection whose `welcome` advertised
    /// `approvals_v1` (see `NostromodClient.claimsRendersApprovals`): the first
    /// subscribe, sent before any welcome, never makes it.
    var rendersApprovals = false
    /// Optional client capabilities (`terminal_ui`). Sent only on a connection the daemon verified as the
    /// operator app, and omitted when empty.
    var capabilities: [String] = []
    /// The `operator_nonce` from this connection's `welcome`. The daemon honours the app's terminal
    /// verbs only after a subscribe that echoes it. Omitted when nil.
    var operatorNonce: String? = nil
    enum CodingKeys: String, CodingKey {
        case type_  = "type"
        case topics
        case rendersApprovals = "renders_approvals"
        case capabilities
        case operatorNonce = "operator_nonce"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(type_, forKey: .type_)
        try c.encode(topics, forKey: .topics)
        try c.encode(rendersApprovals, forKey: .rendersApprovals)
        if !capabilities.isEmpty { try c.encode(capabilities, forKey: .capabilities) }
        try c.encodeIfPresent(operatorNonce, forKey: .operatorNonce)
    }
}

private struct ClientPingMsg: Encodable {
    let type_ = "ping"
    enum CodingKeys: String, CodingKey { case type_ = "type" }
}

// MARK: - Mother peek wire types

struct MotherPeekItem: Decodable {
    let status: String
    let content: String
}

struct MotherPeekTool: Decodable {
    let tool: String
    let brief: String
}

struct MotherPeekPayload {
    let jobId:     String
    let todos:     [MotherPeekItem]
    let toolTrail: [MotherPeekTool]
    let lastText:  String

    var isEmpty: Bool { todos.isEmpty }
}

private struct MotherPeekResp: Decodable {
    let job_id:     String
    let todos:      [MotherPeekItem]
    let tool_trail: [MotherPeekTool]
    let last_text:  String
}

// MARK: - FocusCreatedMeta (agent-authored pane layout, Phase 1)

/// Inbound wire form of a daemon-announced focus_created message
/// (mirrors `FocusMeta` in `src/ipc/protocol.rs`).
/// Distinct from the outbound `NostromodClient.FocusMetaWire` (Encodable, nested in NostromodClient).
struct FocusCreatedMeta: Decodable {
    let tag:            String
    let displayName:    String
    let agentName:      String
    let projectName:    String?
    let org:            String?
    let isBuiltIn:      Bool
    let sessionSummary: String?
    /// User-facing label (a Jira key, a doc title), when the creator supplied one.
    let label:          String?
    /// Absolute working directory the focus was created in. Present only on the
    /// local (Unix-socket) connection — the daemon strips it for network peers.
    let projectPath:    String?
    /// `client_id` whose windows should select this focus when it appears.
    let selectForClient: String?
    /// The focus has no codebase: it runs in `cwd`. Local connection only, like the two below.
    let noCodebase: Bool?
    let cwd: String?
    /// The name of the device that started this session, for a session a paired device started.
    let startedFrom: String?

    // Explicit so the additive fields default to nil for callers (and tests)
    // that predate them — the compiler-synthesized memberwise init has no defaults
    // for `let` properties.
    init(tag: String, displayName: String, agentName: String, projectName: String?,
         org: String?, isBuiltIn: Bool, sessionSummary: String?,
         label: String? = nil, projectPath: String? = nil, selectForClient: String? = nil,
         noCodebase: Bool? = nil, cwd: String? = nil, startedFrom: String? = nil) {
        self.tag = tag; self.displayName = displayName; self.agentName = agentName
        self.projectName = projectName; self.org = org; self.isBuiltIn = isBuiltIn
        self.sessionSummary = sessionSummary; self.label = label
        self.projectPath = projectPath; self.selectForClient = selectForClient
        self.noCodebase = noCodebase; self.cwd = cwd; self.startedFrom = startedFrom
    }

    enum CodingKeys: String, CodingKey {
        case tag
        case displayName    = "display_name"
        case agentName      = "agent_name"
        case projectName    = "project_name"
        case org
        case isBuiltIn      = "is_built_in"
        case sessionSummary = "session_summary"
        case label
        case projectPath    = "project_path"
        case selectForClient = "select_for_client"
        case noCodebase     = "no_codebase"
        case cwd
        case startedFrom    = "started_from"
    }

    /// Convert to a `Focus` model for insertion into `FocusStore`.
    ///
    /// `tag` goes into **both** `id` and `daemonTag`. `id` alone is not enough:
    /// `Focus.sessionTag` — the tag every client-side lookup and the registry
    /// push are keyed on — derives from `id` for an app-minted focus, and that
    /// derivation mangles a tag that is already a tag. `daemonTag` is what
    /// makes `sessionTag` return the daemon's own tag verbatim, so the focus
    /// the daemon created and the focus this app renders are the same focus.
    func toFocus() -> Focus {
        Focus(
            id:          tag,
            agentTag:    agentName,
            projectPath: projectPath,   // nil for built-ins and older daemons
            isBuiltIn:   isBuiltIn,
            org:         org,
            sessionSummary: sessionSummary,
            daemonTag:   tag,
            label:       Focus.normalizedLabel(label),
            noCodebase:  noCodebase ?? false,
            workingDirectory: noCodebase == true ? cwd : nil,
            startedFrom: Focus.normalizedLabel(startedFrom)
        )
    }
}

struct KeepAwakeGetFrame: Encodable { let type = "keep_awake_get" }
struct KeepAwakeSetFrame: Encodable {
    let type = "keep_awake_set"
    let enabled: Bool
}

// MARK: - ServerMsg (inbound)

/// What the daemon reports about permission to archive Fred mail.
enum FredArchiveUpdate {
    case state(capability: FredArchiveCapability, prompt: DeviceFlowPrompt?)
    case grantRefused
}

enum ServerMsg {
    case welcome(protocolVersion: Int, daemonPid: Int, enabledAgents: EnabledAgents = .all)
    case activity(ActivityEvent)
    case motherJobs([MotherJob])
    /// The daemon's per-job notes (who queued each job), keyed by job id. The jobs themselves come
    /// from the broker; only `id` and `nostromo` are read here, never a date.
    case motherAnnotations([String: MotherJobAnnotation])
    /// The notice switches and each focus's notice state (`mother_notice_state`).
    case motherNoticeState(MotherNoticeStateWire)
    /// Which focus sessions the daemon is keeping running, and which are waiting (`session_autostart_state`).
    case sessionAutostartState(SessionAutostartState)
    /// This Mac's keep-awake state (`keep_awake_state`), local only.
    case keepAwakeState(KeepAwakeState)
    case motherStatusline(MotherStatus)
    case motherPeek(MotherPeekPayload)
    case pong
    case error(String)
    // ── persistent session responses (protocol v3) ──────────────────────────
    case sessionSpawned(tag: String, sessionId: String?)
    case sessionTurns(tag: String, turns: [DaemonTurn])
    case sessionTurnDelta(tag: String, delta: DaemonTurnDelta)
    /// A turn's origin changed in place (a background wake merged another event).
    case sessionTurnOrigin(tag: String, turnId: String, origin: TurnOriginWire)
    case sessionState(tag: String, state: DaemonSessionState)
    /// The reply to `session_list`: read for each session's activity counters only (the sidebar's marks).
    case sessionListResp([SessionActivityEntry])
    /// The session's MCP bridge (the process carrying its `mcp__nostromo__*` tools to the daemon)
    /// connected to, or was lost from, the daemon. Absent from daemons that predate it.
    case sessionBridge(tag: String, connected: Bool)
    case sessionPermissionRequest(tag: String, requestId: String, tool: String)
    case sessionExited(tag: String, exitCode: Int?)
    /// The session has been permanently stopped and will not auto-restart.
    /// `reason: .user` → benign user stop (clear indicator); `reason: .crashLoopGuard` → alarm.
    case sessionDown(tag: String, reason: DaemonStopReason)
    /// Auto-generated one-line summary derived from the first user message.
    /// Sent once per session lifetime by the daemon.
    case sessionSummaryUpdate(tag: String, summary: String)
    /// Broadcast snapshot of one focus's PR review state (W7/W8). `queue` is
    /// fleet-wide (identical regardless of `tag`); `current` is per-focus —
    /// the PR `tag`'s focus has under review, or `nil` when it has none.
    case perriState(tag: String, queue: [PRQueueItem], current: PRDetail?, jiraSite: String? = nil,
                    curation: PerriCurationInfo? = nil)
    /// The answer to a `perri_queue_act`, and to a `perri_queue_history` (matched by `request_id`).
    case perriQueueActResult(PerriQueueActResult)
    case perriQueueHistoryResp(PerriQueueHistoryResponse)
    /// Broadcast snapshot of Fred's mailbox + calendar state. `archive` is which messages are pending,
    /// archived or moving back (empty from an older daemon).
    case fredState(mailbox: MailboxSnapshot, calendar: CalendarSnapshot,
                   needsYou: FredNeedsYouSnapshot?, sources: [FredSourceStatus]?,
                   archive: [FredArchiveRow] = [])
    /// Broadcast snapshot of Teri's active todos.
    case teriState(TeriTodosSnapshot)
    /// Fred's Slack state, conversation list and answers (verified Mac app only).
    case slackState(SlackState)
    case slackConversation(SlackConversationFrame)
    case slackResult(SlackResult)
    /// The answer to a Fred archive or undo request (matched by `request_id`).
    case fredArchiveResult(FredArchiveResult)
    // ── agent-authored pane layout (Phase 1) ───────────────────────────────
    /// Structural layout broadcast — the full pane tree for a focus, sent
    /// whenever the tree changes and replayed on `session_attach` so a
    /// reconnecting client renders the already-assembled workspace.
    case focusLayout(tag: String, tree: PaneTree, focusedPane: String?)
    /// Content push for a single pane; never carries split geometry so an
    /// operator's drag-resize survives content refreshes. `freshness` is
    /// `nil` for content with no staleness concept and for frames from a
    /// daemon that predates this field — always decodes successfully either
    /// way. `address` (W1 — curated-agent-views) is likewise `nil` for any
    /// push with nothing to point at, and for frames from a daemon that
    /// predates the field.
    case paneContent(tag: String, paneId: String, content: PaneContentWire, freshness: PaneFreshness?, address: PaneAddress?)
    /// An agent-spawned focus was created; every client should add the new tab.
    case focusCreated(meta: FocusCreatedMeta)
    /// A daemon-driven decision modal request — an agent posed a question with
    /// a fixed set of choices and is blocked awaiting the operator's answer.
    case decisionRequest(tag: String, requestId: String, prompt: String, detail: String?,
                         choices: [DecisionChoiceWire], contextPaneId: String?)
    /// A decision request was resolved — answered, dismissed, timed out, or
    /// its owning session went away (multi-window decision-sheet fix). Lets
    /// every window's sheet for the same request learn it's done and close
    /// itself without itself sending an answer.
    case decisionResolved(tag: String, requestId: String, resolution: String, choiceId: String?)

    /// A daemon-originated, tag-addressed, operator-facing notification (W5
    /// — current-pr-collision), modelled on `decisionRequest` above. `level`
    /// is carried as the raw wire string ("info"/"warning"/"alert") rather
    /// than a typed enum here — `AppStore` maps it to `ToastSeverity` at the
    /// point it actually renders, the same distance `DecisionRequestResp`
    /// keeps from its own presentation type. No production trigger sends
    /// this yet; a later wedge (the same-PR advisory) wires the first one.
    case notification(tag: String, level: String, message: String)

    // ── ambient activity (activity-path wedge) ───────────────────────────────
    /// Full snapshot of one focus's activity streams — replayed on attach and
    /// sent in response to `requestActivitySnapshot(tag:)`.
    case activitySnapshot(tag: String, streams: [ActivityStreamWire])
    /// Ingestion health verdict for the ambient activity feed.
    case activityHealth(ingesting: Bool, reason: String?, lastEventAt: Date?, hookInstalled: Bool)

    // ── Teri/Fred work views (sensitive; never sent over TCP) ────────────────
    /// Health of one work source.
    case workSourceStatus(SourceStatus)
    /// Full replacement of one group's items (`group == nil` for single-group sources).
    case workSnapshot(source: WorkSource, group: String?, items: [WorkItem])
    case teriPicks(PicksSnapshot)
    /// Targeted answers, keyed by the `request_id` of the request.
    case workDetail(requestId: String, result: WorkResult<WorkItemDetail>)
    case workSendPreview(requestId: String, result: WorkResult<SendPreview>)
    case workSendResult(requestId: String, result: WorkResult<SendOutcome>)
    /// The retained stand-up report state (topic `work`), and the targeted answer to `standup_day_request`.
    case standupState(StandupState)
    case standupDay(requestId: String, day: StandupDay?)
    /// The daemon withheld these topics from this (network) connection. Informational.
    case withheld(topics: [String], reason: String)

    // ── model switching (delivered only to a client subscribed to the `model` topic,
    // except for the targeted replies to its own requests) ─────────────────────
    /// The model families the installed CLI offers, cheapest first.
    case modelCatalog(families: [ModelFamilyWire], stale: Bool, fetchedAt: String?, newer: [ModelFamilyWire] = [])
    /// One focus's model: recorded, reported, any switch in progress. Retained per
    /// tag by the daemon and replayed on subscribe.
    case sessionModelState(SessionModelStateWire)
    /// Per-agent defaults and the model each agent declares.
    case modelDefaults(defaults: [String: AgentModelDefaultWire], declared: [String: String])
    /// Answer to a `session_model_set` / `model_default_set` of this connection.
    case modelRequestResult(requestId: String, status: ModelRequestStatusWire,
                            code: String?, message: String?, warning: String?)

    // ── permission approvals (AP0b; nothing renders them until AP2a) ─────────
    /// A request the daemon is holding for a human. Only sent to a connection that
    /// subscribed with `renders_approvals`, which this app does not yet.
    case approvalRequest(tag: String, request: ApprovalRequestWire)
    /// Every request still held (targeted, on subscribe with `renders_approvals`).
    case approvalsSnapshot([ApprovalRequestWire])
    /// A held request ended.
    case approvalResolved(ApprovalResolvedFrame)
    /// The counts of a held request's consequence preview (AP7).
    case approvalPreview(ApprovalPreviewFrame)
    /// How many requests a focus has held.
    case approvalPending(tag: String, count: Int)
    /// The production-shell guard blocked a call.
    case approvalGuardBlocked(ApprovalGuardBlockedFrame)
    /// An `approval_answer` was not applied.
    case approvalAnswerRefused(ApprovalAnswerRefusedFrame)
    /// A page of the Approvals log (AP5; the answer to `approvals_log_query`).
    case approvalsLogPage(ApprovalsLogPageFrame)
    /// One log entry in full (the answer to `approvals_log_entry`).
    case approvalsLogDetail(ApprovalsLogDetailFrame)
    /// A log request was refused (`not_operator_app`, `bad_cursor`, `unavailable`, …).
    case approvalsLogRefused(ApprovalsLogRefusedFrame)
    /// A focus's active session rules (full picture; replaces the last).
    case approvalSessionRules(ApprovalSessionRulesFrame)
    /// The persisted "Always allow…" rules and any quarantine (full picture; replaces the last).
    case approvalRules(ApprovalRulesFrame)

    // ── Claude sign-in (CL1; CL2 renders it) ──────────────────────────────────
    /// Every session waiting for a Claude sign-in (full picture; replaces the last).
    case claudeLoginState(ClaudeLoginStateFrame)

    // ── message queue (`session_queue_v1`; message queue S2) ──────────────────
    /// The session's queued messages (full snapshot; replaces the last). Only after a `session_queue_watch`.
    case sessionQueue(SessionQueueWire)
    /// The answer to a take-back or remove of this connection.
    case sessionQueueResult(SessionQueueResultWire)
    /// The typed messages Stop dropped, to the connection that pressed Stop.
    case sessionQueueReturned(SessionQueueReturnedWire)

    // ── background tasks ──────────────────────────────────────────────────────
    /// Every background task of a session (full snapshot; replaces the last).
    case sessionTasks(SessionTasksWire)
    /// Output- or conversation-derived text of one task. Local clients only.
    case sessionTaskDetail(SessionTaskDetailWire)
    /// The answer to a `session_task_stop` of this connection. Local only.
    case sessionTaskStopResult(SessionTaskStopResultWire)
    /// The answer to a `session_mcp` of this connection. Local only.
    case sessionMcpResult(SessionMcpResultWire)
    /// The answer to a `session_task_output` of this connection. Local only.
    case sessionTaskOutputResult(SessionTaskOutputResultWire)
    /// The commands a session's CLI reports: the answer to a `session_commands_get`. Local only.
    case sessionCommands(SessionCommandsWire)
    /// The author's open PRs (`authored_prs_v1`). Local only.
    case authoredPrs(AuthoredPrsSnapshot)
    /// The answer to a hand-off verb of this connection (`authored_prs_notify_v1`). Local only.
    case authoredPrAnswer(AuthoredPrAnswerFrame)

    // ── device administration (`devices`; local clients only) ────────────────
    case devicePairing(DevicePairingWire)
    case devicePairOutcome(DevicePairOutcomeWire)
    case devices(DevicesWire)
    case deviceRevoked(DeviceRevokedWire)
    case deviceAdminError(DeviceAdminErrorWire)
    case deviceAdminLevel(DeviceAdminLevelWire)
    case deviceTvRequests(DeviceTvRequestsWire)
    case deviceTvApproveResp(DeviceTvApproveRespWire)
    case deviceTvRequestsChanged
    case deviceTvProfile(DeviceTvProfileWire)
    case uplinkSecurityState(UplinkSecurityStateWire)
    // ── device actions (Act tier; this Mac's own daemon, operator app only) ──
    case deviceActAcceptances(DeviceActAcceptancesWire)
    case deviceActivity(DeviceActivityWire)
    case focusDevicePresence(FocusDevicePresenceWire)
    case focusDeviceGates(FocusDeviceGatesWire)
    case deviceApprovalsState(DeviceApprovalsStateWire)
    // ── Perri's review decisions and her headless run (`perri_decisions_v1`, `perri_run_v1`; operator app only) ──
    case perriDecisions(PerriDecisionsFrame)
    case perriDecisionAnswerResult(PerriDecisionAnswerResultWire)
    case perriRunState(PerriRunStateFrame)
    case perriRunStartResult(PerriRunStartResultWire)
    // ── Perri's auto mode (`perri_auto_v1`) ──
    case perriAutoState(PerriAutoStateFrame)
    case perriAutoLogRows(PerriAutoLogRowsFrame)
    case perriAutoStatus(PerriAutoStatusFrame)
    // ── device sharing (`device_sharing_v1`; this Mac's own daemon, operator app only) ──
    case deviceSharingState(DeviceSharingStateWire)
    case deviceSharingResult(DeviceSharingResultWire)

    // ── conversation history (`conversation_history_v1`; operator app only) ──
    case conversationHistory(ConversationHistoryWire)
    case conversationResumeResult(ConversationResumeResultWire)
    /// The history changed; ask again. Payload-free.
    case conversationHistoryChanged(revision: UInt64)
    /// A resumed focus's conversation could not be opened (`not_found_here`).
    case conversationResumeFailed(tag: String, reason: String)

    // ── document panes ────────────────────────────────────────────────────────
    /// The answer to a `pane_action` of this connection. Local only.
    case paneActionResult(PaneActionResultWire)

    // ── agent tracker ─────────────────────────────────────────────────────────
    /// The whole board of one focus (full snapshot). Local clients only.
    case trackerBoard(TrackerBoardFrameWire)
    /// Whether a focus has a tracker, and its counts.
    case trackerSummary(TrackerSummaryFrameWire)
    /// The answer to this connection's `tracker_edit`. Local only.
    case trackerEditResult(TrackerEditResultWire)

    // ── terminal panes (1d) ───────────────────────────────────────────────────
    /// Every terminal the daemon knows. Local clients only.
    case terminalList(TerminalListFrame)
    /// One terminal's metadata changed (opened, resized, ended, restarted).
    case terminalState(TerminalInfo)
    /// A terminal and its pane are gone.
    case terminalClosed(TerminalClosedInfo)
    /// The start of an attachment: reset the view and feed these bytes.
    case terminalReplay(TerminalReplayFrame)
    /// Bytes from an attached terminal.
    case terminalOutput(TerminalOutputFrame)
    /// A terminal request was refused or failed; nothing changed.
    case terminalRefused(TerminalRefusedFrame)
    /// The commands an agent that follows a terminal has staged (S1). Local clients that declared
    /// `terminal_staging_ui` only.
    case terminalStagingList(TerminalStagingList)
    /// A `terminal_staging_list` frame that did not decode but names its terminal: that terminal's list is
    /// dropped, so the drawer cannot keep offering text the agent has since replaced.
    case terminalStagingUnreadable(terminalId: String)

    /// A Run Command frame (`run_command_*`): local operator clients that declared `run_command_ui` only.
    case runCommand(RunCommandFrame)

    /// The commands agents have offered in one focus (`command_offers`, the focus's whole list). Local operator
    /// clients that declared `command_offers_ui` only.
    case commandOffers(CommandOffersFrame)

    // ── remote shells (2c) ────────────────────────────────────────────────────
    /// What the picker offers: projects, environments, services, shell types.
    case remoteShellTargets(RemoteShellTargets)
    /// Show the "Connect to PRODUCTION" sheet. Sent only to a verified app that declared
    /// `remote_shell_confirm`.
    case remoteShellConfirmRequest(RemoteShellConfirmRequest)
    /// How a confirm request ended: the sheet closes, and a failed connection says why.
    case remoteShellResolved(RemoteShellResolved)

    // ── environment access (G3) ───────────────────────────────────────────────
    /// A database tunnel waiting for a person's click. Sent only to a verified app that declared
    /// `env_tunnel_confirm`. A frame that is damaged but names its request is `.malformed`, so it is
    /// still answered (Deny).
    case envTunnelConfirm(EnvTunnelConfirmFrame)
    /// How a tunnel confirm request ended: the sheet closes.
    case envTunnelResolved(EnvTunnelResolved)
    /// The process watcher found an AWS session started outside Nostromo (G2w).
    case envTunnelUnsanctioned(EnvTunnelUnsanctioned)
    /// What a policy reload would load.
    case envPolicyPreview(EnvPolicyPreview)
    /// The policy the daemon holds (the reply to a reload confirm).
    case envPolicyState(EnvPolicyState)

    case unknown
}

/// One choice offered by a `decision_request` frame.
/// Mirrors `DecisionChoice` in `src/ipc/protocol.rs`.
struct DecisionChoiceWire: Decodable, Equatable {
    let id: String
    let label: String
    let detail: String?
    /// The choice Return and Escape pick (`is_default`; absent means false).
    var isDefault: Bool = false
}

extension DecisionChoiceWire {
    private enum Keys: String, CodingKey { case id, label, detail, isDefault = "is_default" }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        id = try c.decode(String.self, forKey: .id)
        label = try c.decode(String.self, forKey: .label)
        detail = try c.decodeIfPresent(String.self, forKey: .detail)
        isDefault = try c.decodeIfPresent(Bool.self, forKey: .isDefault) ?? false
    }
}

/// Mirrors `ipc::protocol::ActivityStreamWire` — one focus's main stream
/// (`agentId == nil`) or one subagent's stream.
struct ActivityStreamWire: Decodable {
    let agentId:       String?
    let agentType:     String?
    let parentAgentId: String?
    let events:        [ActivityEvent]
    let finished:      Bool

    enum CodingKeys: String, CodingKey {
        case agentId       = "agent_id"
        case agentType     = "agent_type"
        case parentAgentId = "parent_agent_id"
        case events, finished
    }
}

// MARK: - Session wire types (mirror src/ipc/stream_json.rs; snake_case/tagged)

enum DaemonSessionState: String, Decodable {
    case idle
    case midTurn            = "mid_turn"
    case awaitingPermission = "awaiting_permission"
    case crashed
}

/// Mirrors `StopReason` in `session_manager.rs`. Unknown strings decode safely
/// to `.user` (benign) so future variants never cause an alarm false-positive.
enum DaemonStopReason: String, Decodable {
    case user             = "user"
    case crashLoopGuard   = "crash_loop_guard"
    case staleId          = "stale_id"

    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = DaemonStopReason(rawValue: raw) ?? .user
    }
}

struct DaemonAskOption: Decodable {
    let label: String
    let description: String
    /// True when this is Perri's (or the agent's) recommended choice — the
    /// daemon only ever sets this from the `submit-review` skill's `CONFIRM:`
    /// JSON. Absent on older daemon builds, so decode defaults to `false`.
    let recommended: Bool

    enum CodingKeys: String, CodingKey {
        case label, description, recommended
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        label       = try c.decode(String.self, forKey: .label)
        description = try c.decode(String.self, forKey: .description)
        recommended = try c.decodeIfPresent(Bool.self, forKey: .recommended) ?? false
    }
}

/// The optional identity, time and subagent facts the daemon attaches to a tool call or
/// tool result (`stream_json::TurnBlock::ToolCall` / `ToolResult`). Every field is absent
/// from an older daemon's wire, so every field is optional.
struct DaemonToolMeta: Equatable {
    /// The CLI's `tool_use.id` (a call), or the id of the call a result answers.
    var toolUseId: String?
    /// The Agent/Task call a subagent's block came from; `"?"` when the daemon knew it was
    /// a subagent's but not whose.
    var parentToolUseId: String?
    /// The file a file tool works on (calls only).
    var target: String?
    /// When the call was made, or the result arrived. Nil when unknown.
    var ts: Date?

    static let none = DaemonToolMeta()

    /// Parses the daemon's RFC 3339 timestamps, with or without a fractional part. An
    /// unparseable value is nil, never a decode failure: a time is decoration and must not
    /// cost the client the whole turn.
    static func parseTimestamp(_ raw: String?) -> Date? {
        guard let raw else { return nil }
        return fractionalFormatter.date(from: raw) ?? wholeFormatter.date(from: raw)
    }

    private static let fractionalFormatter: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()
    private static let wholeFormatter: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f
    }()
}

/// Mirrors `stream_json::TurnBlock` — tagged by `kind`.
enum DaemonTurnBlock: Decodable {
    /// `parentToolUseId`: the Agent/Task call a subagent said this under.
    case text(String, parentToolUseId: String? = nil)
    case toolCall(toolName: String, inputSummary: String, inputFull: String, meta: DaemonToolMeta = .none)
    /// `content` is empty for a quiet success: the daemon keeps those so the client can tell a
    /// finished call from a running one (`ToolCompletionFolding` folds them into the call).
    case toolResult(content: String, isError: Bool, meta: DaemonToolMeta = .none)
    case resultSummary(durationMs: Int, costUsd: Double, isError: Bool, interrupted: Bool = false)
    case errorMessage(String)
    /// `toolUseId`: the `AskUserQuestion` call's id; nil for a `CONFIRM:` card and from a daemon that predates the field (the card stays interactive).
    case askQuestion(question: String, header: String, options: [DaemonAskOption], multiSelect: Bool, toolUseId: String? = nil)
    /// A daemon-authored marker ("Model changed to Opus (from Sonnet) by you."): not a
    /// message, never sent to the agent. `kind` is the raw `note_kind` (`model_changed`,
    /// `model_pending`, `model_failed`, ...), kept as a string so a kind a newer daemon
    /// adds still renders.
    case note(kind: String, text: String, ts: String?)

    private enum K: String, CodingKey {
        case kind, text, noteKind = "note_kind", ts
        case toolName = "tool_name", inputSummary = "input_summary", inputFull = "input_full"
        case toolUseId = "tool_use_id", parentToolUseId = "parent_tool_use_id", target
        case content, isError = "is_error", interrupted
        case durationMs = "duration_ms", costUsd = "cost_usd"
        case message, question, header, options, multiSelect = "multi_select"
    }

    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: K.self)
        switch try c.decode(String.self, forKey: .kind) {
        case "text":
            self = .text(try c.decode(String.self, forKey: .text),
                         parentToolUseId: try c.decodeIfPresent(String.self, forKey: .parentToolUseId))
        case "tool_call":
            self = .toolCall(toolName: try c.decode(String.self, forKey: .toolName),
                             inputSummary: try c.decode(String.self, forKey: .inputSummary),
                             inputFull: try c.decode(String.self, forKey: .inputFull),
                             meta: try Self.decodeMeta(c))
        case "tool_result":
            self = .toolResult(content: try c.decode(String.self, forKey: .content),
                               isError: try c.decode(Bool.self, forKey: .isError),
                               meta: try Self.decodeMeta(c))
        case "result_summary":
            self = .resultSummary(durationMs: try c.decode(Int.self, forKey: .durationMs),
                                  costUsd: try c.decode(Double.self, forKey: .costUsd),
                                  isError: try c.decode(Bool.self, forKey: .isError),
                                  interrupted: try c.decodeIfPresent(Bool.self, forKey: .interrupted) ?? false)
        case "error_message":
            self = .errorMessage(try c.decode(String.self, forKey: .message))
        case "ask_question":
            self = .askQuestion(question: try c.decode(String.self, forKey: .question),
                                header: try c.decode(String.self, forKey: .header),
                                options: try c.decode([DaemonAskOption].self, forKey: .options),
                                multiSelect: try c.decode(Bool.self, forKey: .multiSelect),
                                toolUseId: try c.decodeIfPresent(String.self, forKey: .toolUseId))
        case "note":
            // `note_kind`, not `kind`: `kind` is this enum's own tag.
            self = .note(kind: try c.decodeIfPresent(String.self, forKey: .noteKind) ?? "",
                         text: try c.decode(String.self, forKey: .text),
                         ts: try c.decodeIfPresent(String.self, forKey: .ts))
        case let other:
            throw DecodingError.dataCorruptedError(forKey: .kind, in: c,
                debugDescription: "unknown TurnBlock kind: \(other)")
        }
    }
}

extension DaemonTurnBlock {
    /// The subagent call this block is prose from, if it is.
    var textParent: String? {
        if case .text(_, let parent) = self { return parent }
        return nil
    }

    private static func decodeMeta(_ c: KeyedDecodingContainer<K>) throws -> DaemonToolMeta {
        DaemonToolMeta(
            toolUseId: try c.decodeIfPresent(String.self, forKey: .toolUseId),
            parentToolUseId: try c.decodeIfPresent(String.self, forKey: .parentToolUseId),
            target: try c.decodeIfPresent(String.self, forKey: .target),
            ts: DaemonToolMeta.parseTimestamp(try c.decodeIfPresent(String.self, forKey: .ts)))
    }
}

struct DaemonResultSummary: Decodable {
    let durationMs: Int
    let costUsd: Double
    let isError: Bool
    /// Present only when the operator pressed Stop (older daemons omit it).
    var interrupted: Bool? = nil
    enum CodingKeys: String, CodingKey {
        case durationMs = "duration_ms", costUsd = "cost_usd", isError = "is_error", interrupted
    }
}

struct DaemonTurn: Decodable {
    let id: String
    let userInput: String
    let timestamp: String?
    let blocks: [DaemonTurnBlock]
    let isComplete: Bool
    /// What opened the turn when the user did not type it (terminal output, a follow notice).
    /// Absent from an older daemon's wire; an origin kind this app does not know decodes to nil.
    var origin: TurnOriginWire? = nil
    /// Two or more entries: the turn answers several messages the daemon merged into one frame
    /// (`merged_turns_v1`), as typed, in order; `userInput` is them joined by a blank line.
    /// Empty for an ordinary turn and for an older daemon.
    var userParts: [String] = []
    /// The device a phone's or iPad's message came from (Act tier). Nil for a message typed here or
    /// by an older daemon; a malformed value decodes to nil too.
    var sentFrom: DeviceSentFrom? = nil
    enum CodingKeys: String, CodingKey {
        case id, userInput = "user_input", timestamp, blocks, isComplete = "is_complete", origin
        case userParts = "user_parts", sentFrom = "sent_from"
    }
}

extension DaemonTurn {
    // In an extension, so the memberwise initializer (`origin` optional) stays.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.init(id: try c.decode(String.self, forKey: .id),
                  userInput: try c.decode(String.self, forKey: .userInput),
                  timestamp: try c.decodeIfPresent(String.self, forKey: .timestamp),
                  blocks: try c.decode([DaemonTurnBlock].self, forKey: .blocks),
                  isComplete: try c.decode(Bool.self, forKey: .isComplete),
                  origin: (try? c.decodeIfPresent(TurnOriginWire.self, forKey: .origin)) ?? nil,
                  userParts: (try? c.decodeIfPresent([String].self, forKey: .userParts)) ?? [],
                  sentFrom: (try? c.decodeIfPresent(DeviceSentFrom.self, forKey: .sentFrom)) ?? nil)
    }
}

/// `Turn.sent_from`: the device a turn's message was sent from.
struct DeviceSentFrom: Decodable, Equatable {
    let deviceName: String
    /// `iphone`, `ipad`, `satellite`; anything else is read as unknown.
    let deviceKind: String
    enum CodingKeys: String, CodingKey { case deviceName = "device_name", deviceKind = "device_kind" }
    init(deviceName: String, deviceKind: String = "unknown") { self.deviceName = deviceName; self.deviceKind = deviceKind }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        deviceName = try c.decode(String.self, forKey: .deviceName)
        deviceKind = (try? c.decodeIfPresent(String.self, forKey: .deviceKind)) ?? "unknown"
    }

    /// The caption under a device's bubble.
    var caption: String { "from \(deviceName)" }
    /// What VoiceOver reads for the bubble.
    func accessibilityLabel(text: String) -> String { "Message from \(deviceName): \(text)" }
    /// SF Symbol for the device.
    var symbolName: String {
        switch deviceKind {
        case "ipad": return "ipad"
        case "watch": return "applewatch"
        case "satellite": return "desktopcomputer"
        default: return "iphone"
        }
    }
}

/// Mirrors `stream_json::TurnDelta` — tagged by `delta`.
enum DaemonTurnDelta: Decodable {
    case turnStarted(DaemonTurn)
    case blockAppended(turnId: String, block: DaemonTurnBlock)
    case turnCompleted(turnId: String, summary: DaemonResultSummary, contextTokens: Int?)
    case turnErrored(turnId: String, message: String)
    /// A `note` block was added after turn `turnId` (the latest one when the note was
    /// made). `nil` means the session had no turn yet; the daemon then also leads the
    /// next `turnStarted` turn's blocks with the same note.
    case note(turnId: String?, block: DaemonTurnBlock)

    private enum K: String, CodingKey {
        case delta, turn, turnId = "turn_id", block, summary, message
        case contextTokens = "context_tokens"
    }

    init(from d: Decoder) throws {
        let c = try d.container(keyedBy: K.self)
        switch try c.decode(String.self, forKey: .delta) {
        case "turn_started":
            self = .turnStarted(try c.decode(DaemonTurn.self, forKey: .turn))
        case "block_appended":
            self = .blockAppended(turnId: try c.decode(String.self, forKey: .turnId),
                                  block: try c.decode(DaemonTurnBlock.self, forKey: .block))
        case "turn_completed":
            self = .turnCompleted(
                turnId:        try c.decode(String.self, forKey: .turnId),
                summary:       try c.decode(DaemonResultSummary.self, forKey: .summary),
                contextTokens: try? c.decodeIfPresent(Int.self, forKey: .contextTokens)
            )
        case "turn_errored":
            self = .turnErrored(turnId: try c.decode(String.self, forKey: .turnId),
                                message: try c.decode(String.self, forKey: .message))
        case "note":
            self = .note(turnId: try c.decodeIfPresent(String.self, forKey: .turnId),
                         block: try c.decode(DaemonTurnBlock.self, forKey: .block))
        case let other:
            throw DecodingError.dataCorruptedError(forKey: .delta, in: c,
                debugDescription: "unknown TurnDelta: \(other)")
        }
    }
}

// MARK: - Outbound session commands (ClientMsg, protocol v3)

private struct SessionSpawnMsg: Encodable {
    let type_ = "session_spawn"
    let tag: String
    let agentName: String
    let viewName: String
    let cwd: String?
    let sessionId: String?
    let remoteControl: Bool
    /// The focus has no codebase: the daemon refuses the spawn without a `cwd`, whatever its registry says.
    let noCodebase: Bool
    enum CodingKeys: String, CodingKey {
        case type_ = "type", tag, agentName = "agent_name", viewName = "view_name"
        case cwd, sessionId = "session_id", remoteControl = "remote_control", noCodebase = "no_codebase"
    }
}

private struct SessionAttachMsg: Encodable {
    let type_ = "session_attach"
    let tag: String
    enum CodingKeys: String, CodingKey { case type_ = "type", tag }
}

private struct ClosePaneMsg: Encodable {
    let type_ = "close_pane"
    let tag: String
    let paneId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", tag, paneId = "pane_id" }
}

private struct SessionInterruptMsg: Encodable {
    let type_ = "session_interrupt"
    let tag: String
    enum CodingKeys: String, CodingKey { case type_ = "type", tag }
}

private struct SessionDetachMsg: Encodable {
    let type_ = "session_detach"
    let tag: String
    enum CodingKeys: String, CodingKey { case type_ = "type", tag }
}

private struct SessionSendMsg: Encodable {
    let type_ = "session_send"
    let tag: String
    let text: String
    let images: [String]
    /// Only against a daemon that advertised `session_queue_v1`; omitted otherwise (and when nil).
    var clientRef: String? = nil
    enum CodingKeys: String, CodingKey { case type_ = "type", tag, text, images, clientRef = "client_ref" }
    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(type_, forKey: .type_)
        try c.encode(tag, forKey: .tag)
        try c.encode(text, forKey: .text)
        try c.encode(images, forKey: .images)
        try c.encodeIfPresent(clientRef, forKey: .clientRef)
    }
}

private struct ClientSessionQueueWatch: Encodable {
    let type_ = "session_queue_watch"
    let tag: String
    enum CodingKeys: String, CodingKey { case type_ = "type", tag }
}

/// `session_queue_take_back` / `session_queue_remove`: the verified app only, with this connection's nonce.
private struct ClientSessionQueueEntryAction: Encodable {
    let type_: String
    let tag: String
    let id: String
    let requestId: String
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", tag, id, requestId = "request_id", operatorNonce = "operator_nonce"
    }
}

private struct SessionControlMsg: Encodable {
    let type_ = "session_control"
    let tag: String
    let action: String
    enum CodingKeys: String, CodingKey { case type_ = "type", tag, action }
}

private struct DecisionAnswerMsg: Encodable {
    let type_ = "decision_answer"
    let requestId: String
    let choiceId: String?
    /// The nonce the daemon issued in this connection's `welcome`. Omitted when
    /// nil; `choice_id` is always present, `null` for a dismissal.
    let operatorNonce: String?
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", choiceId = "choice_id", operatorNonce = "operator_nonce"
    }
    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(type_, forKey: .type_)
        try c.encode(requestId, forKey: .requestId)
        try c.encode(choiceId, forKey: .choiceId)
        try c.encodeIfPresent(operatorNonce, forKey: .operatorNonce)
    }
}

/// The two things `fred_archive_consent` can ask for.
enum FredArchiveConsentAction: String, Encodable {
    case enable
    case turnOff = "turn_off"
}

/// `fred_archive_consent`: the daemon acts on it only for the verified app, with this connection's nonce.
private struct ClientFredArchiveConsent: Encodable {
    let type_ = "fred_archive_consent"
    let action: FredArchiveConsentAction
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", action, operatorNonce = "operator_nonce"
    }
}

/// `tracker_open_link`: the reader clicked a PR, ticket or file chip of a tracker item. The daemon
/// opens it as a `nostromo.show` would. Refused for network peers; needs no operator nonce.
private struct ClientTrackerOpenLink: Encodable {
    let type_ = "tracker_open_link"
    let tag: String
    let itemId: String
    let linkIndex: Int
    enum CodingKeys: String, CodingKey {
        case type_ = "type", tag, itemId = "item_id", linkIndex = "link_index"
    }
}

/// `pane_action`: the reader pressed a button, or followed a `nostromo-action:` link, in a document
/// pane. The daemon applies it only from the verified app, echoing the connection's operator nonce.
private struct ClientPaneAction: Encodable {
    let type_ = "pane_action"
    let tag: String
    let paneId: String
    let actionId: String
    /// Omitted when nil.
    let operatorNonce: String?
    enum CodingKeys: String, CodingKey {
        case type_ = "type", tag, paneId = "pane_id", actionId = "action_id", operatorNonce = "operator_nonce"
    }
    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(type_, forKey: .type_)
        try c.encode(tag, forKey: .tag)
        try c.encode(paneId, forKey: .paneId)
        try c.encode(actionId, forKey: .actionId)
        try c.encodeIfPresent(operatorNonce, forKey: .operatorNonce)
    }
}

/// `pane_action_result`: what came of a `pane_action`. `message` is plain English for the reader;
/// `open_url` is for the Mac to open, and only if `DocumentLinkPolicy` allows it.
struct PaneActionResultWire: Decodable, Equatable {
    let tag: String
    let paneId: String
    let actionId: String
    let ok: Bool
    let message: String?
    let openURL: String?

    enum CodingKeys: String, CodingKey {
        case tag, paneId = "pane_id", actionId = "action_id", ok, message, openURL = "open_url"
    }

    init(tag: String, paneId: String, actionId: String, ok: Bool, message: String? = nil, openURL: String? = nil) {
        self.tag = tag
        self.paneId = paneId
        self.actionId = actionId
        self.ok = ok
        self.message = message
        self.openURL = openURL
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        tag = try c.decode(String.self, forKey: .tag)
        paneId = try c.decode(String.self, forKey: .paneId)
        actionId = try c.decode(String.self, forKey: .actionId)
        ok = (try? c.decode(Bool.self, forKey: .ok)) ?? false
        message = (try? c.decodeIfPresent(String.self, forKey: .message)) ?? nil
        openURL = (try? c.decodeIfPresent(String.self, forKey: .openURL)) ?? nil
    }
}

// MARK: - NostromodClient

/// Unix-socket IPC client for nostromd.
///
/// Frames: 4-byte big-endian length prefix + UTF-8 JSON body (max 4 MiB).
/// Auto-reconnects with exponential backoff (1 s → 30 s).
class NostromodClient {

    // Socket path honours NOSTROMD_SOCKET env var, matching the Rust daemon.
    static let defaultSocketPath: String = {
        if let v = ProcessInfo.processInfo.environment["NOSTROMD_SOCKET"] { return v }
        let home = NostromoHome.current.path
        return "\(home)/.nostromo/nostromd.sock"
    }()

    /// Publishes decoded server messages on the main queue.
    let messages = PassthroughSubject<ServerMsg, Never>()

    /// Publishes changes to the Fred archive permission on the main queue.
    let fredArchiveUpdates = PassthroughSubject<FredArchiveUpdate, Never>()

    /// Current connection state: true once the daemon's `welcome` for this connection has been
    /// handled and the topic subscribes it calls for are sent (so spawn/attach, which follow
    /// this flag, come after them). CurrentValueSubject replays the latest value to
    /// new subscribers, so a ChatSession created while already connected spawns
    /// exactly once, and a reconnect (false→true) re-triggers spawn/attach —
    /// without the init+welcome double that caused duplicate-rendered turns.
    let connected = CurrentValueSubject<Bool, Never>(false)

    /// IPC round-trip / frame latency stats. Instance-owned (not global) so
    /// tests construct their own `NostromodClient` and inspect independent
    /// stats. See `IPCLatencyStats` for the correlation rules.
    let latency = IPCLatencyStats()

    private var fd: Int32 = -1            // POSIX AF_UNIX socket (NWConnection's
                                         // .unix endpoint fails with ENETDOWN).
    private let sendLock = NSLock()
    /// The `operator_nonce` from the `welcome` of the connection on `sock`, if
    /// the daemon verified this app as the operator. Echoed in every
    /// `decision_answer` written to that same socket, and never to another:
    /// cleared when the socket is torn down and when a new one connects (fd
    /// numbers are reused). Guarded by `sendLock`.
    private var operatorNonce: (sock: Int32, value: String)?
    /// `welcome.features` of the current connection (guarded by `sendLock`).
    private var advertisedFeatures: [String] = []
    /// Whether the "not verified as the operator" error was logged already.
    private var loggedNoOperatorNonce = false
    private let socketPath: String
    private let q = DispatchQueue(label: "dev.nostromo.mac.ipc", qos: .utility)
    private var reconnectDelay: TimeInterval = 1.0
    private let encoder = JSONEncoder()
    private let decoder: JSONDecoder = {
        let d = JSONDecoder()
        // nostromd timestamps include microseconds ("2026-05-30T09:30:56.510874Z").
        // Swift's built-in .iso8601 strategy rejects fractional seconds, so the
        // entire MotherJob silently fails to decode. Use a custom strategy that
        // handles both formats.
        let fmtFrac = ISO8601DateFormatter()
        fmtFrac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let fmtBasic = ISO8601DateFormatter()
        fmtBasic.formatOptions = [.withInternetDateTime]
        d.dateDecodingStrategy = .custom { decoder in
            let c   = try decoder.singleValueContainer()
            let str = try c.decode(String.self)
            if let date = fmtFrac.date(from: str)  { return date }
            if let date = fmtBasic.date(from: str) { return date }
            throw DecodingError.dataCorruptedError(in: c,
                debugDescription: "Cannot parse date: \(str)")
        }
        return d
    }()

    init(socketPath: String = NostromodClient.defaultSocketPath) {
        self.socketPath = socketPath
    }

    func start() {
        log.info("Starting — socket: \(self.socketPath, privacy: .public)")
        connect()
    }

    // MARK: - Connection lifecycle

    private func connect() {
        // Run the blocking connect off any caller thread.
        q.async { [weak self] in self?.doConnect() }
    }

    private func doConnect() {
        let sock = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard sock >= 0 else {
            log.warning("socket() failed errno=\(errno, privacy: .public)")
            scheduleReconnect(); return
        }
        // A write to a socket the daemon has closed must fail with EPIPE, not raise SIGPIPE.
        SocketSafety.disableSigPipe(sock)

        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let cap = MemoryLayout.size(ofValue: addr.sun_path)   // 104 on Darwin
        let pathBytes = socketPath.utf8CString                 // includes NUL
        guard pathBytes.count <= cap else {
            log.error("socket path too long: \(self.socketPath, privacy: .public)")
            Darwin.close(sock); return
        }
        withUnsafeMutablePointer(to: &addr.sun_path) { p in
            p.withMemoryRebound(to: CChar.self, capacity: cap) { dst in
                pathBytes.withUnsafeBufferPointer { src in
                    dst.update(from: src.baseAddress!, count: src.count)
                }
            }
        }
        let len = socklen_t(MemoryLayout<sockaddr_un>.size)
        let r = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                Darwin.connect(sock, $0, len)
            }
        }
        guard r == 0 else {
            log.warning("connect failed errno=\(errno, privacy: .public) — retrying in \(self.reconnectDelay, privacy: .public)s")
            Darwin.close(sock); scheduleReconnect(); return
        }

        log.info("Connected to nostromd at \(self.socketPath, privacy: .public)")
        sendLock.lock()
        operatorNonce = nil
        advertisedFeatures = []
        sendLock.unlock()
        fd = sock
        reconnectDelay = 1.0
        sendHello()
        // `connected` flips true once this connection's `welcome` has been handled (see
        // `dispatch`): spawn/attach must follow the `model` subscribe, because the daemon
        // strips transcript notes from a snapshot sent to a connection that has not named it.
        latency.noteConnect()
        // Blocking frame reader on a dedicated background queue.
        DispatchQueue.global(qos: .utility).async { [weak self] in self?.readLoop(sock) }
    }

    private func scheduleReconnect() {
        let delay = reconnectDelay
        reconnectDelay = min(reconnectDelay * 2, 30.0)
        q.asyncAfter(deadline: .now() + delay) { [weak self] in
            self?.connect()
        }
    }

    // MARK: - Handshake

    /// Stable for the life of the process: the id the daemon knows this app by,
    /// and the one `select_for_client` on a `focus_created` frame names.
    let clientId = UUID().uuidString

    private func sendHello() {
        // protocol v4 adds the focus registry push/pull family. The daemon holds
        // MIN_CLIENT_VERSION at 2, so the shipped GUI keeps working against older daemons.
        send(ClientHello(clientId: clientId, protocolVersion: 4), type: "hello")
        // "layout" subscribes to FocusLayout / PaneContent / FocusCreated broadcasts.
        // "decision" subscribes to daemon-driven DecisionRequest broadcasts — being
        // subscribed is also what tells the daemon a client (an operator) exists at
        // all, so `nostromo.ask_decision` can fail fast with `no_operator` otherwise.
        //
        // Only topics EVERY daemon knows go out here. A daemon that predates a topic
        // cannot decode a `subscribe` naming it and drops the connection, so a
        // rebuilt app would loop connect/fail against a not-yet-reinstalled daemon.
        // Optional topics are added by a second `subscribe` once this connection's
        // `welcome` advertises them (see `subscribeToAdvertisedFeatures`).
        send(ClientSubscribe(topics: NostromodClient.baseTopics), type: "subscribe")
    }

    /// The `welcome.features` entry that says the daemon holds permission requests for a human.
    static let approvalsFeature = "approvals_v1"

    /// Does this app claim to render permission-approval requests on a connection whose
    /// daemon advertised `features`? Only if that daemon advertised `approvals_v1`: an older
    /// daemon never hears the claim, and the first subscribe (before any welcome) never makes it.
    /// The approval card exists (AP2a), so the claim is true whenever it is made.
    static func claimsRendersApprovals(features: [String]?) -> Bool {
        features?.contains(approvalsFeature) == true
    }

    /// The `welcome.features` entry that says the daemon knows the staging-only follow (its invite frame,
    /// `TerminalFollower.mode`, `terminal_staging_list.staging_only`).
    static let stagingOnlyFeature = "terminal_staging_only_v1"

    /// Does a daemon that advertised `features` know the staging-only follow? The popover offers the mode only
    /// then: an older daemon would not understand its invite frame.
    static func supportsStagingOnly(features: [String]?) -> Bool {
        features?.contains(stagingOnlyFeature) == true
    }

    /// The `welcome.features` entry that says the daemon takes `session_commands_get` and writes
    /// `local_command` turn origins and slash-command echo turns.
    static let slashCommandsFeature = "slash_commands_v1"

    /// Does a daemon that advertised `features` know slash commands? The picker asks it for the session's
    /// list, and a typed local command shows as a record, only then: an older daemon answers neither, so the
    /// Mac keeps today's behaviour with it.
    static func supportsSlashCommands(features: [String]?) -> Bool {
        features?.contains(slashCommandsFeature) == true
    }

    /// The `welcome.features` entry that says the daemon publishes the author's open PRs (topic `authored_prs`)
    /// and takes `authored_prs_demand` and `authored_prs_refresh`.
    static let authoredPrsFeature = "authored_prs_v1"

    /// Does a daemon that advertised `features` know the open-PR list? The Mother pane shows the Overview's
    /// pinned row and content, and the app reports demand, only then; an older daemon keeps today's pane.
    static func supportsAuthoredPrs(features: [String]?) -> Bool {
        features?.contains(authoredPrsFeature) == true
    }

    /// Does a daemon that advertised `features` hand a PR to a focus (`authored_prs_notify_v1`)? The Overview's
    /// buttons, picker and pills appear only then; with just `authored_prs_v1` it stays read-only.
    static func supportsAuthoredPrsNotify(features: [String]?) -> Bool {
        features?.contains(authoredPrsNotifyFeature) == true
    }

    /// Does a daemon that advertised `features` send Perri's verdict on rows (`authored_prs_perri_v1`)?
    static func supportsAuthoredPrsPerri(features: [String]?) -> Bool {
        features?.contains(authoredPrsPerriFeature) == true
    }

    /// Does a daemon that advertised `features` take the Merge verb (`authored_prs_merge_v1`)?
    static func supportsAuthoredPrsMerge(features: [String]?) -> Bool {
        features?.contains(authoredPrsMergeFeature) == true
    }

    /// Does a daemon that advertised `features` take the Merge verb through a merge queue (`authored_prs_merge_queue_v1`)?
    static func supportsAuthoredPrsMergeQueue(features: [String]?) -> Bool {
        features?.contains(authoredPrsMergeQueueFeature) == true
    }

    /// Does a daemon that advertised `features` take Mark as handled (`authored_prs_ack_v1`)?
    static func supportsAuthoredPrsAck(features: [String]?) -> Bool {
        features?.contains(authoredPrsAckFeature) == true
    }

    /// The `welcome.features` entry that says the daemon keeps the private conversation history.
    static let conversationHistoryFeature = "conversation_history_v1"

    static func supportsConversationHistory(features: [String]?) -> Bool {
        features?.contains(conversationHistoryFeature) == true
    }

    /// Topics every daemon this app can talk to understands.
    static let baseTopics = ["activity", "mother_jobs", "mother_statusline", "mother_peek", "perri", "fred", "teri", "layout", "decision"]

    /// `welcome.features` that add a topic, in the order they are subscribed.
    /// "work" carries the Teri work-item frames (`work_source_status`,
    /// `work_snapshot`, `teri_picks`).
    /// "model" carries the model-switching frames (`model_catalog`,
    /// `session_model_state`, `model_defaults`) and the transcript `note` blocks. The
    /// daemon delivers them only to a client that names the topic, so a reconnect to
    /// a daemon that advertises the feature subscribes again (this runs per `welcome`).
    static let featureTopics: [String: String] = ["work": "work", "model": "model",
                                                  "authored_prs_v1": "authored_prs",
                                                  "devices": "devices"]

    /// Re-subscribe with the base topics plus the topic of every feature this
    /// connection's daemon advertised. Evaluated per connection (a daemon that is
    /// replaced by an older or newer build between reconnects is re-detected from
    /// its own `welcome`); a daemon with no `features` gets nothing extra.
    ///
    /// A connection the daemon verified as the operator app (its `welcome` carried an `operator_nonce`)
    /// also names the `terminal` topic, declares the `terminal_ui` capability and echoes the nonce:
    /// the daemon honours the app's terminal verbs only after such a subscribe. A daemon that predates
    /// the topic reads it as an unknown topic and ignores it.
    private func subscribeToAdvertisedFeatures(_ features: [String], operatorNonce nonce: String?) {
        let extra = features.compactMap { NostromodClient.featureTopics[$0] }
        let approvals = NostromodClient.claimsRendersApprovals(features: features)
        let terminals = nonce != nil
        guard !extra.isEmpty || approvals || terminals else { return }
        send(ClientSubscribe(topics: NostromodClient.baseTopics + extra + (terminals ? [NostromodClient.terminalTopic] : []),
                             rendersApprovals: approvals,
                             capabilities: terminals ? NostromodClient.operatorCapabilities : [],
                             operatorNonce: nonce),
             type: "subscribe")
        // The subscribe declared `terminal_staging_ui`: the daemon now needs the app's global switch.
        if terminals { onStagingUISubscribed?() }
    }

    /// Called right after a Subscribe that declares `terminal_staging_ui` (`AppStore` sends the global switch).
    var onStagingUISubscribed: (() -> Void)?

    /// The topic that carries terminal metadata (`terminal_state`, `terminal_closed`).
    static let terminalTopic = "terminal"
    /// The client capability that says this app draws terminal panes.
    static let terminalUICapability = "terminal_ui"
    /// The client capability that says this app shows the remote-shell confirm sheet. The daemon sends
    /// a confirm request only to a verified app that declared it, and answers an agent's request with
    /// `no_operator` when none has.
    static let remoteShellConfirmCapability = "remote_shell_confirm"
    /// The client capability that says this app shows who follows a terminal and can stop it (the header's
    /// Follow control). The daemon accepts an invite, and an agent's follow request, only with it.
    static let terminalFollowUICapability = "terminal_follow_ui"
    /// What a connection the daemon verified as the operator app declares.
    /// The client capability that says this app shows the staging drawer. Until an app declares it, every
    /// `nostromo.terminal_staging` call is refused `no_operator`.
    static let terminalStagingUICapability = "terminal_staging_ui"
    /// The client capability that says this app can grant, show and revoke a staging-only follow (the Follow
    /// badge, the popover's mode choice and the drawer's `NO OUTPUT` label). Until an app declares it, the
    /// daemon answers every staging-only request `no_operator`.
    static let terminalStagingOnlyUICapability = "terminal_staging_only_ui"
    /// The client capability that says this app shows the Run Command sheet and result cards. The daemon
    /// sends `run_command_*` frames, and honours `run_command_start`, only for a connection that declared it.
    static let runCommandUICapability = "run_command_ui"
    /// The client capability that says this app shows command cards for offered commands. The daemon sends
    /// `command_offers` only to a connection that declared it (running an offer also needs `run_command_ui`).
    static let commandOffersUICapability = "command_offers_ui"
    /// The client capability that says this app shows the database-tunnel confirm sheet and the environment
    /// policy reload preview. The daemon sends `env_tunnel_confirm_request` only to a verified app that
    /// declared it, and ends every request that needs a click `no_operator` when none has.
    static let envTunnelConfirmCapability = "env_tunnel_confirm"
    static let operatorCapabilities = [terminalUICapability, remoteShellConfirmCapability, terminalFollowUICapability,
                                       terminalStagingUICapability, terminalStagingOnlyUICapability,
                                       runCommandUICapability, commandOffersUICapability, envTunnelConfirmCapability]

    /// Clean, unambiguous round-trip probe: no side effects, no fan-out
    /// ambiguity (unlike `session_send`, which is answered by a broadcast
    /// every attached client receives).
    func ping() {
        send(ClientPingMsg(), type: "ping")
    }

    // MARK: - Session commands (protocol v3)

    /// Spawn (or resume) a focus's persistent daemon-hosted session. Idempotent.
    func sessionSpawn(tag: String, agentName: String, viewName: String,
                      cwd: String?, sessionId: String?, remoteControl: Bool, noCodebase: Bool = false) {
        send(SessionSpawnMsg(tag: tag, agentName: agentName, viewName: viewName,
                             cwd: cwd, sessionId: sessionId, remoteControl: remoteControl,
                             noCodebase: noCodebase),
             type: "session_spawn", tag: tag)
    }

    /// Attach to a session — daemon replies with a `SessionTurns` snapshot then
    /// streams `SessionTurnDelta`/`SessionState`.
    func sessionAttach(tag: String) {
        send(SessionAttachMsg(tag: tag), type: "session_attach", tag: tag)
    }

    /// Stop receiving deltas for a session without stopping the child.
    func sessionDetach(tag: String) {
        send(SessionDetachMsg(tag: tag), type: "session_detach", tag: tag)
    }

    /// Close a tab (its × button). The daemon refuses the review queue and the
    /// REPL, and answers with the new layout for every client.
    func closePane(tag: String, paneId: String) {
        send(ClosePaneMsg(tag: tag, paneId: paneId), type: "close_pane", tag: tag)
    }

    /// Interrupt the turn this session is running (the Stop button). The
    /// session stays alive; the daemon also drops any messages queued behind
    /// the running turn. A no-op when the session is idle.
    func sessionInterrupt(tag: String) {
        send(SessionInterruptMsg(tag: tag), type: "session_interrupt", tag: tag)
    }

    /// Enqueue a user message; the daemon writes it to the child's stdin.
    @discardableResult
    func sessionSend(tag: String, text: String, imagePaths: [String] = []) -> Bool {
        send(SessionSendMsg(tag: tag, text: text, images: imagePaths), type: "session_send", tag: tag)
    }

    /// `sessionSend` that names the message, so a queue snapshot can say which entry is this app's own.
    /// The `client_ref` goes out only when the daemon advertised `session_queue_v1`; otherwise this is
    /// the frame `sessionSend(tag:text:imagePaths:)` writes.
    @discardableResult
    func sessionSend(tag: String, text: String, imagePaths: [String] = [], clientRef: String?) -> Bool {
        let ref = daemonAdvertisesSessionQueue ? clientRef : nil
        return send(SessionSendMsg(tag: tag, text: text, images: imagePaths, clientRef: ref), type: "session_send", tag: tag)
    }

    /// Watch `tag`'s queue: a `session_queue` snapshot now and on every change. Nothing is sent to a
    /// daemon without `session_queue_v1`.
    func sessionQueueWatch(tag: String) {
        guard daemonAdvertisesSessionQueue else { return }
        send(ClientSessionQueueWatch(tag: tag), type: "session_queue_watch", tag: tag)
    }

    /// Take back a queued message (answered with `ServerMsg.sessionQueueResult` for `requestId`). Carries
    /// this connection's operator nonce, like `sendPaneAction`. Returns whether the frame was written:
    /// false (nothing sent) without the feature, a connection or a nonce for it.
    @discardableResult
    func sendSessionQueueTakeBack(tag: String, id: String, requestId: String) -> Bool {
        sendSessionQueueEntryAction("session_queue_take_back", tag: tag, id: id, requestId: requestId)
    }

    /// Remove a queued message (same rules as `sendSessionQueueTakeBack`).
    @discardableResult
    func sendSessionQueueRemove(tag: String, id: String, requestId: String) -> Bool {
        sendSessionQueueEntryAction("session_queue_remove", tag: tag, id: id, requestId: requestId)
    }

    private func sendSessionQueueEntryAction(_ type: String, tag: String, id: String, requestId: String) -> Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("\(type, privacy: .public) dropped — not connected"); return false }
        guard advertisedFeatures.contains(sessionQueueFeature) else { return false }
        guard let nonce = operatorNonce.flatMap({ $0.sock == curFd ? $0.value : nil }) else {
            log.debug("\(type, privacy: .public) dropped — no operator nonce for this connection")
            return false
        }
        guard let body = try? encoder.encode(ClientSessionQueueEntryAction(type_: type, tag: tag, id: id,
                                                                           requestId: requestId, operatorNonce: nonce))
        else { return false }
        writeFrameLocked(body, to: curFd, type: type, tag: tag)
        return true
    }

    /// Lifecycle control: "stop" | "restart" | "new_session".
    func sessionControl(tag: String, action: String) {
        send(SessionControlMsg(tag: tag, action: action), type: "session_control", tag: tag)
    }

    // MARK: - Model switching commands

    /// Ask for the model catalogue; answered with `ServerMsg.modelCatalog`.
    func modelCatalogRequest() {
        send(ClientModelCatalogRequest(), type: "model_catalog_request")
    }

    /// Re-probe the installed CLI for its models; the daemon broadcasts the result.
    func modelCatalogRefresh() {
        send(ClientModelCatalogRefresh(), type: "model_catalog_refresh")
    }

    /// Read the per-agent defaults; answered with `ServerMsg.modelDefaults`.
    func modelDefaultsRequest() {
        send(ClientModelDefaultsRequest(), type: "model_defaults_request")
    }

    /// Read one focus's model; answered with `ServerMsg.sessionModelState`.
    func sessionModelGet(tag: String) {
        send(ClientSessionModelGet(tag: tag), type: "session_model_get", tag: tag)
    }

    /// Switch a focus's model and/or effort. `nil` keeps the current value, an effort
    /// of `"default"` resets it. Answered with `ServerMsg.modelRequestResult`.
    func sessionModelSet(tag: String, model: String?, effort: String?,
                         setAsAgentDefault: Bool = false, requestId: String) {
        send(ClientSessionModelSet(tag: tag, model: model, effort: effort,
                                   setAsAgentDefault: setAsAgentDefault, requestId: requestId),
             type: "session_model_set", tag: tag)
    }

    /// Set (or, with `clear`, remove) an agent's default model.
    func modelDefaultSet(agent: String, model: String?, effort: String?,
                         clear: Bool = false, requestId: String) {
        send(ClientModelDefaultSet(agent: agent, model: model, effort: effort,
                                   clear: clear, requestId: requestId),
             type: "model_default_set")
    }

    // MARK: - Mother notice switches

    /// Change a Mother notice switch: one focus's mode (`scope: .focus`, `tag`, `mode`) or the global
    /// one (`scope: .global`, `enabled`). Operator app only. Nothing is applied here: the new state
    /// comes back as `ServerMsg.motherNoticeState`.
    func sendMotherNoticeSettings(scope: ClientMotherNoticeSettingsSet.Scope, tag: String? = nil,
                                  mode: MotherNoticeMode? = nil, enabled: Bool? = nil) {
        send(ClientMotherNoticeSettingsSet(scope: scope, tag: tag, mode: mode?.rawValue, enabled: enabled),
             type: "mother_notice_settings_set")
    }

    // MARK: - Keep-awake switch

    /// The `welcome.features` entry that says the daemon serves the keep-awake verbs.
    static let keepAwakeFeature = "keep_awake_v1"

    /// Does a daemon that advertised `features` serve the keep-awake verbs?
    static func supportsKeepAwake(features: [String]?) -> Bool {
        features?.contains(keepAwakeFeature) == true
    }

    /// Ask for the keep-awake state; answered with `ServerMsg.keepAwakeState`.
    func sendKeepAwakeGet() {
        send(KeepAwakeGetFrame(), type: "keep_awake_get")
    }

    /// Turn keep-awake on or off. The daemon writes `config.toml`, applies it and answers with the state.
    func sendKeepAwakeSet(enabled: Bool) {
        send(KeepAwakeSetFrame(enabled: enabled), type: "keep_awake_set")
    }

    // MARK: - Background task commands

    /// Stop a background task; answered with `ServerMsg.sessionTaskStopResult`.
    func sendTaskStop(requestId: String, tag: String, taskId: String) {
        send(ClientSessionTaskStop(requestId: requestId, tag: tag, taskId: taskId),
             type: "session_task_stop", tag: tag)
    }

    /// Read a shell or monitor task's output (`offset` nil: the tail); answered with
    /// `ServerMsg.sessionTaskOutputResult`.
    func sendTaskOutput(requestId: String, tag: String, taskId: String, offset: UInt64?, maxBytes: UInt32) {
        send(ClientSessionTaskOutput(requestId: requestId, tag: tag, taskId: taskId,
                                     offset: offset, maxBytes: maxBytes),
             type: "session_task_output", tag: tag)
    }

    /// Read a session's slash commands; answered with `ServerMsg.sessionCommands`. Nothing is written
    /// unless the daemon advertised `slash_commands_v1`.
    func sessionCommandsGet(tag: String, requestId: String) {
        guard daemonAdvertisesSlashCommands else { return }
        send(ClientSessionCommandsGet(requestId: requestId, tag: tag), type: "session_commands_get", tag: tag)
    }

    /// Whether the connection's last `welcome` advertised `devices` (device administration).
    var daemonAdvertisesDevices: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(NostromodClient.devicesFeature)
    }

    /// Whether the connection's last `welcome` advertised `presence` (operator presence, W13).
    var daemonAdvertisesPresence: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(NostromodClient.presenceFeature)
    }

    static let devicesFeature = "devices"
    static let presenceFeature = "presence"

    // The device-administration verbs. Each is written only to a daemon that advertised `devices`
    // (an older daemon cannot decode them). All traffic goes over the existing Unix socket.
    func devicePairStart(requestId: String) {
        guard daemonAdvertisesDevices else { return }
        send(ClientDevicePairStart(requestId: requestId), type: "device_pair_start")
    }

    func devicePairCancel(requestId: String, pairingId: String) {
        guard daemonAdvertisesDevices else { return }
        send(ClientDevicePairCancel(requestId: requestId, pairingId: pairingId), type: "device_pair_cancel")
    }

    func deviceList(requestId: String) {
        guard daemonAdvertisesDevices else { return }
        send(ClientDeviceList(requestId: requestId), type: "device_list")
    }

    func deviceRevoke(requestId: String, device: String) {
        guard daemonAdvertisesDevices else { return }
        send(ClientDeviceRevoke(requestId: requestId, device: device), type: "device_revoke")
    }

    func deviceSetTier(requestId: String, device: String, tier: String) {
        guard daemonAdvertisesDevices else { return }
        send(ClientDeviceSetTier(requestId: requestId, device: device, tier: tier), type: "device_set_tier")
    }

    func deviceTvRequests(requestId: String) {
        guard daemonAdvertisesDevices else { return }
        send(ClientDeviceTvRequests(requestId: requestId), type: "device_tv_requests")
    }

    func deviceTvApprove(requestId: String, code: String) {
        guard daemonAdvertisesDevices else { return }
        send(ClientDeviceTvApprove(requestId: requestId, code: code), type: "device_tv_approve")
    }

    func deviceTvDeny(requestId: String, code: String) {
        guard daemonAdvertisesDevices else { return }
        send(ClientDeviceTvDeny(requestId: requestId, code: code), type: "device_tv_deny")
    }

    func deviceTvProfile(requestId: String, device: String) {
        guard daemonAdvertisesDevices else { return }
        send(ClientDeviceTvProfile(requestId: requestId, device: device), type: "device_tv_profile")
    }

    func deviceTvSetLevel(requestId: String, device: String, host: String, tag: String?, level: String?) {
        guard daemonAdvertisesDevices else { return }
        send(ClientDeviceTvSetLevel(requestId: requestId, device: device, host: host, tag: tag, level: level),
             type: "device_tv_set_level")
    }

    /// The Act acceptance verbs: written only to a daemon that advertised `devices`, and only with this
    /// connection's operator nonce (the daemon answers them for the verified app alone). False = nothing sent.
    @discardableResult
    func deviceActAccept(requestId: String, deviceId: String, keyId: String, accept: Bool) -> Bool {
        sendOperatorNonceVerb("device_act_accept") {
            ClientDeviceActAccept(requestId: requestId, deviceId: deviceId, keyId: keyId, accept: accept,
                                  operatorNonce: $0)
        }
    }

    @discardableResult
    func deviceActAcceptancesGet(requestId: String) -> Bool {
        sendOperatorNonceVerb("device_act_acceptances_get") {
            ClientDeviceActAcceptancesGet(requestId: requestId, operatorNonce: $0)
        }
    }

    @discardableResult
    func deviceActivityQuery(requestId: String) -> Bool {
        sendOperatorNonceVerb("device_activity_query") {
            ClientDeviceActivityQuery(requestId: requestId, operatorNonce: $0)
        }
    }

    @discardableResult
    func focusDeviceSendSet(requestId: String, tag: String, open: Bool) -> Bool {
        sendOperatorNonceVerb("focus_device_send_set") {
            ClientFocusDeviceSendSet(requestId: requestId, tag: tag, open: open, operatorNonce: $0)
        }
    }

    /// "Approvals from devices" (`device_approvals_v1`): the verbs go only to a daemon that advertised it.
    @discardableResult
    func deviceApprovalsSet(requestId: String, enabled: Bool) -> Bool {
        guard supportsDeviceApprovals else { return false }
        return sendOperatorNonceVerb("device_approvals_set") {
            ClientDeviceApprovalsSet(requestId: requestId, enabled: enabled, operatorNonce: $0)
        }
    }

    @discardableResult
    func deviceApprovalsGet(requestId: String) -> Bool {
        guard supportsDeviceApprovals else { return false }
        return sendOperatorNonceVerb("device_approvals_get") { _ in ClientDeviceApprovalsGet(requestId: requestId) }
    }

    /// "Decisions from devices" (`device_decisions_v1`): same rule as approvals.
    @discardableResult
    func deviceDecisionsSet(requestId: String, enabled: Bool) -> Bool {
        guard supportsDeviceDecisions else { return false }
        return sendOperatorNonceVerb("device_decisions_set") {
            ClientDeviceDecisionsSet(requestId: requestId, enabled: enabled, operatorNonce: $0)
        }
    }

    @discardableResult
    func deviceDecisionsGet(requestId: String) -> Bool {
        guard supportsDeviceDecisions else { return false }
        return sendOperatorNonceVerb("device_decisions_get") { _ in ClientDeviceDecisionsGet(requestId: requestId) }
    }

    static let deviceDecisionsFeature = "device_decisions_v1"

    // MARK: Perri's decisions and run (`perri_decisions_v1`, `perri_run_v1`)

    static let perriDecisionsFeature = "perri_decisions_v1"
    static let perriRunFeature = "perri_run_v1"

    var supportsPerriDecisions: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(NostromodClient.perriDecisionsFeature)
    }

    var supportsPerriRun: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(NostromodClient.perriRunFeature)
    }

    /// The verbs below go to this Mac's own daemon, only when it advertised the feature, and over a connection
    /// that has the operator nonce. False: nothing was sent.
    @discardableResult
    func perriDecisionsGet(requestId: String) -> Bool {
        sendOperatorNonceVerb("perri_decisions_get", requiring: NostromodClient.perriDecisionsFeature) { _ in
            ClientPerriDecisionsGet(requestId: requestId)
        }
    }

    /// Posts exactly the review `answer` implies, once. The nonce rides with it; the person gate is the caller's.
    @discardableResult
    func perriDecisionAnswer(requestId: String, decisionId: String, answer: PerriAnswer) -> Bool {
        sendOperatorNonceVerb("perri_decision_answer", requiring: NostromodClient.perriDecisionsFeature) {
            ClientPerriDecisionAnswer(requestId: requestId, decisionId: decisionId, answer: answer, operatorNonce: $0)
        }
    }

    @discardableResult
    func perriRunGet(requestId: String) -> Bool {
        sendOperatorNonceVerb("perri_run_get", requiring: NostromodClient.perriRunFeature) { _ in
            ClientPerriRunGet(requestId: requestId)
        }
    }

    @discardableResult
    func perriRunStart(requestId: String) -> Bool {
        sendOperatorNonceVerb("perri_run_start", requiring: NostromodClient.perriRunFeature) {
            ClientPerriRunStart(requestId: requestId, operatorNonce: $0)
        }
    }

    @discardableResult
    func perriRunStop(requestId: String) -> Bool {
        sendOperatorNonceVerb("perri_run_stop", requiring: NostromodClient.perriRunFeature) { _ in
            ClientPerriRunStop(requestId: requestId)
        }
    }

    // MARK: Perri's auto mode (`perri_auto_v1`)

    static let perriAutoFeature = "perri_auto_v1"

    var supportsPerriAuto: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(NostromodClient.perriAutoFeature)
    }

    @discardableResult
    func perriAutoGet(requestId: String) -> Bool {
        sendPerriAutoVerb("perri_auto_get", ClientPerriAutoGet(requestId: requestId))
    }

    /// Turns it on, or with `reconfirm` keeps it on. The nonce rides with it; the person gate is the caller's.
    @discardableResult
    func perriAutoTurnOn(requestId: String, reconfirm: Bool, scopeDigest: String) -> Bool {
        sendOperatorNonceVerb("perri_auto_set", requiring: NostromodClient.perriAutoFeature) {
            ClientPerriAutoSet(requestId: requestId, enabled: true, reconfirm: reconfirm, scopeDigest: scopeDigest,
                               operatorNonce: $0)
        }
    }

    /// The kill switch: it carries no nonce, so it works on a connection that has none.
    @discardableResult
    func perriAutoTurnOff(requestId: String) -> Bool {
        sendPerriAutoVerb("perri_auto_set", ClientPerriAutoSet(requestId: requestId, enabled: false, reconfirm: false,
                                                               scopeDigest: nil, operatorNonce: nil))
    }

    @discardableResult
    func perriAutoLog(requestId: String, limit: Int) -> Bool {
        sendPerriAutoVerb("perri_auto_log", ClientPerriAutoLog(requestId: requestId, sinceMs: nil, limit: limit))
    }

    /// The auto verbs any local app may send: only the feature is needed.
    private func sendPerriAutoVerb<T: Encodable>(_ type: String, _ message: T) -> Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0, advertisedFeatures.contains(NostromodClient.perriAutoFeature),
              let body = try? encoder.encode(message) else { return false }
        return writeFrameLocked(body, to: curFd, type: type, tag: nil)
    }

    /// Whether the current connection's daemon advertised `device_decisions_v1`.
    var supportsDeviceDecisions: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(NostromodClient.deviceDecisionsFeature)
    }

    /// "Perri from devices" (`device_perri_v1`): same rule as approvals.
    @discardableResult
    func devicePerriSet(requestId: String, enabled: Bool) -> Bool {
        guard supportsDevicePerri else { return false }
        return sendOperatorNonceVerb("device_perri_set") {
            ClientDevicePerriSet(requestId: requestId, enabled: enabled, operatorNonce: $0)
        }
    }

    @discardableResult
    func devicePerriGet(requestId: String) -> Bool {
        guard supportsDevicePerri else { return false }
        return sendOperatorNonceVerb("device_perri_get") { _ in ClientDevicePerriGet(requestId: requestId) }
    }

    static let devicePerriFeature = "device_perri_v1"

    /// Whether the current connection's daemon advertised `device_perri_v1`.
    var supportsDevicePerri: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(NostromodClient.devicePerriFeature)
    }

    /// "New sessions from devices" (`device_sessions_v1`): same rule as approvals.
    @discardableResult
    func deviceSessionsSet(requestId: String, enabled: Bool) -> Bool {
        guard supportsDeviceSessions else { return false }
        return sendOperatorNonceVerb("device_sessions_set") {
            ClientDeviceSessionsSet(requestId: requestId, enabled: enabled, operatorNonce: $0)
        }
    }

    @discardableResult
    func deviceSessionsGet(requestId: String) -> Bool {
        guard supportsDeviceSessions else { return false }
        return sendOperatorNonceVerb("device_sessions_get") { _ in ClientDeviceSessionsGet(requestId: requestId) }
    }

    static let deviceSessionsFeature = "device_sessions_v1"

    /// Whether the current connection's daemon advertised `device_sessions_v1`.
    var supportsDeviceSessions: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(NostromodClient.deviceSessionsFeature)
    }

    /// The `welcome.features` entry that says the daemon lets an accepted device answer a held request.
    static let deviceApprovalsFeature = "device_approvals_v1"

    /// Whether the current connection's daemon advertised `device_approvals_v1`.
    var supportsDeviceApprovals: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(NostromodClient.deviceApprovalsFeature)
    }


    /// Whether the connection's last `welcome` advertised `device_sharing_v1`.
    var daemonAdvertisesDeviceSharing: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(NostromodClient.deviceSharingFeature)
    }

    static let deviceSharingFeature = "device_sharing_v1"

    /// Ask for the sharing state; answered with `device_sharing_state`. Nothing is sent to a daemon that did
    /// not advertise `device_sharing_v1`.
    @discardableResult
    func deviceSharingGet() -> Bool {
        sendOperatorNonceVerb("device_sharing_get", requiring: NostromodClient.deviceSharingFeature) {
            ClientDeviceSharingGet(operatorNonce: $0)
        }
    }

    /// Change the machine setting. `gesture` is nil for a tightening.
    @discardableResult
    func deviceSharingSet(requestId: String, share: Bool, alsoShareRemoteShell: Bool, gesture: SharingGesture?) -> Bool {
        sendOperatorNonceVerb("device_sharing_set", requiring: NostromodClient.deviceSharingFeature) {
            ClientDeviceSharingSet(requestId: requestId, shareSessionsWithDevices: share,
                                   alsoShareRemoteShellSessions: alsoShareRemoteShell, gesture: gesture,
                                   operatorNonce: $0)
        }
    }

    /// Share or keep one session. `gesture` is nil for Keep.
    @discardableResult
    func sessionSharingSet(requestId: String, tag: String, action: SharingActionWire, gesture: SharingGesture?) -> Bool {
        sendOperatorNonceVerb("session_sharing_set", requiring: NostromodClient.deviceSharingFeature) {
            ClientSessionSharingSet(requestId: requestId, tag: tag, action: action, gesture: gesture,
                                    operatorNonce: $0)
        }
    }

    private func sendOperatorNonceVerb<T: Encodable>(_ type: String, requiring feature: String? = NostromodClient.devicesFeature,
                                                     build: (String) -> T) -> Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("\(type, privacy: .public) dropped — not connected"); return false }
        if let feature, !advertisedFeatures.contains(feature) { return false }
        guard let nonce = operatorNonce.flatMap({ $0.sock == curFd ? $0.value : nil }) else {
            log.debug("\(type, privacy: .public) dropped — no operator nonce for this connection")
            return false
        }
        guard let body = try? encoder.encode(build(nonce)) else { return false }
        return writeFrameLocked(body, to: curFd, type: type, tag: nil)
    }

    /// Fred's Slack verbs. The daemon answers them for the verified app alone (`operator_nonce`), and
    /// advertises no feature for them, so only the nonce gates the send. False = nothing was sent.
    /// Nothing here logs the request: `slack_sign_in` carries the pasted tokens.
    @discardableResult
    func slackSignIn(requestId: String, userToken: String, appToken: String?) -> Bool {
        sendOperatorNonceVerb("slack_sign_in", requiring: nil) {
            SlackSignInRequest(requestId: requestId, userToken: userToken, appToken: appToken, operatorNonce: $0)
        }
    }

    @discardableResult
    func slackSignOut(requestId: String) -> Bool {
        sendOperatorNonceVerb("slack_sign_out", requiring: nil) {
            SlackSignOutRequest(requestId: requestId, operatorNonce: $0)
        }
    }

    /// Read a conversation or thread (newest page, or the page older than `before`). Reading only.
    @discardableResult
    func slackConversationRequest(requestId: String, conversation: String, threadTs: String?, before: String?,
                                  limit: Int = SlackConversationRequest.maxLimit) -> Bool {
        sendOperatorNonceVerb("slack_conversation_request", requiring: nil) {
            SlackConversationRequest(requestId: requestId, conversation: conversation, threadTs: threadTs,
                                     before: before, limit: limit, operatorNonce: $0)
        }
    }

    /// Mark a conversation (Slack's own read cursor) or a thread (kept in Fred only) read up to `upToTs`.
    @discardableResult
    func slackMarkRead(requestId: String, conversation: String, threadTs: String?, upToTs: String) -> Bool {
        sendOperatorNonceVerb("slack_mark_read", requiring: nil) {
            SlackMarkReadRequest(requestId: requestId, conversation: conversation, threadTs: threadTs,
                                 upToTs: upToTs, operatorNonce: $0)
        }
    }

    /// Move one message to the Archive folder. False = nothing was sent, and nothing is queued.
    @discardableResult
    func fredArchive(requestId: String, messageId: String, committedAtMs: Int64) -> Bool {
        sendOperatorNonceVerb("fred_archive", requiring: nil) {
            FredArchiveRequest(requestId: requestId, messageId: messageId, committedAtMs: committedAtMs,
                               operatorNonce: $0)
        }
    }

    /// Move an archived message back. Sent, or not, as `fredArchive` is.
    @discardableResult
    func fredUndoArchive(requestId: String, messageId: String, requestedAtMs: Int64) -> Bool {
        sendOperatorNonceVerb("fred_undo_archive", requiring: nil) {
            FredUndoArchiveRequest(requestId: requestId, messageId: messageId, requestedAtMs: requestedAtMs,
                                   operatorNonce: $0)
        }
    }

    /// Start the sign-in that lets Fred archive mail, or turn archive off. There is no reply: the
    /// outcome is the next `fred_state`. False = nothing was sent, and nothing is queued.
    @discardableResult
    func fredArchiveConsent(_ action: FredArchiveConsentAction) -> Bool {
        sendOperatorNonceVerb("fred_archive_consent", requiring: nil) {
            ClientFredArchiveConsent(action: action, operatorNonce: $0)
        }
    }

    /// Whether the operator is at this Mac. Written only to a daemon that advertised `presence`.
    func sendOperatorPresence(state: String) {
        guard daemonAdvertisesPresence else { return }
        send(ClientOperatorPresence(state: state), type: "operator_presence")
    }

    /// Whether the connection's last `welcome` advertised `authored_prs_v1`.
    var daemonAdvertisesAuthoredPrs: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsAuthoredPrs(features: advertisedFeatures)
    }

    /// Whether the connection's last `welcome` advertised `authored_prs_notify_v1`.
    var daemonAdvertisesAuthoredPrsNotify: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsAuthoredPrsNotify(features: advertisedFeatures)
    }

    /// Whether the connection's last `welcome` advertised `authored_prs_perri_v1`.
    var daemonAdvertisesAuthoredPrsPerri: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsAuthoredPrsPerri(features: advertisedFeatures)
    }

    /// Whether the connection's last `welcome` advertised `authored_prs_merge_v1`.
    var daemonAdvertisesAuthoredPrsMerge: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsAuthoredPrsMerge(features: advertisedFeatures)
    }

    /// Whether the connection's last `welcome` advertised `authored_prs_merge_queue_v1`.
    var daemonAdvertisesAuthoredPrsMergeQueue: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsAuthoredPrsMergeQueue(features: advertisedFeatures)
    }

    /// Whether the connection's last `welcome` advertised `authored_prs_ack_v1`.
    var daemonAdvertisesAuthoredPrsAck: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsAuthoredPrsAck(features: advertisedFeatures)
    }

    /// Mark as handled. Written only to a daemon that advertised `authored_prs_ack_v1`, and only ever after a
    /// human gesture.
    func sendAuthoredPrMarkHandled(_ msg: ClientAuthoredPrMarkHandled) {
        guard daemonAdvertisesAuthoredPrsAck else { return }
        send(msg, type: "authored_pr_mark_handled")
    }

    /// The Merge verb. Written only to a daemon that advertised `authored_prs_merge_v1`, and only ever after a
    /// human gesture (the daemon cannot see one and enforces its own rules anyway).
    func sendAuthoredPrMerge(_ msg: ClientAuthoredPrMerge) {
        guard daemonAdvertisesAuthoredPrsMerge else { return }
        send(msg, type: "authored_pr_merge")
    }

    /// The hand-off verbs. Each is written only to a daemon that advertised `authored_prs_notify_v1`.
    func sendAuthoredPrPreview(_ msg: ClientAuthoredPrPreviewRequest) {
        guard daemonAdvertisesAuthoredPrsNotify else { return }
        send(msg, type: "authored_pr_preview_request")
    }

    func sendAuthoredPrNotify(_ msg: ClientAuthoredPrNotify) {
        guard daemonAdvertisesAuthoredPrsNotify else { return }
        send(msg, type: "authored_pr_notify")
    }

    func sendAuthoredPrStartSession(_ msg: ClientAuthoredPrStartSession) {
        guard daemonAdvertisesAuthoredPrsNotify else { return }
        send(msg, type: "authored_pr_start_session")
    }

    func sendAuthoredPrLink(_ msg: ClientAuthoredPrLink) {
        guard daemonAdvertisesAuthoredPrsNotify else { return }
        send(msg, type: "authored_pr_link")
    }

    /// Tell the daemon whether the PR list is visible, hidden or the user is idle. Nothing is written
    /// unless the daemon advertised `authored_prs_v1` (an older daemon cannot decode the message).
    func sendAuthoredPrsDemand(level: String) {
        guard daemonAdvertisesAuthoredPrs else { return }
        send(ClientAuthoredPrsDemand(level: level), type: "authored_prs_demand")
    }

    /// Ask for a full reconcile now. The daemon refuses it while one runs or while paused.
    func sendAuthoredPrsRefresh() {
        guard daemonAdvertisesAuthoredPrs else { return }
        send(ClientAuthoredPrsRefresh(), type: "authored_prs_refresh")
    }

    // MARK: - Conversation history (Resume tab)

    /// Each is written only to a daemon that advertised `conversation_history_v1`.
    func conversationHistoryGet(requestId: String) {
        guard daemonAdvertisesConversationHistory else { return }
        send(ClientConversationHistoryGet(requestId: requestId), type: "conversation_history_get")
    }

    func conversationResume(requestId: String, id: String, newTag: String, place: String?,
                            noCodebaseFolder: String?, confirmActiveElsewhere: Bool, agent: String?) {
        guard daemonAdvertisesConversationHistory else { return }
        send(ClientConversationResume(requestId: requestId, id: id, newTag: newTag, place: place,
                                      noCodebaseFolder: noCodebaseFolder,
                                      confirmActiveElsewhere: confirmActiveElsewhere, agent: agent),
             type: "conversation_resume")
    }

    func conversationHistoryRename(requestId: String, id: String, title: String?) {
        guard daemonAdvertisesConversationHistory else { return }
        send(ClientConversationHistoryRename(requestId: requestId, id: id, title: title),
             type: "conversation_history_rename")
    }

    func conversationResumeRelease(tag: String) {
        guard daemonAdvertisesConversationHistory else { return }
        send(ClientConversationResumeRelease(tag: tag), type: "conversation_resume_release")
    }

    func conversationHistoryRemove(requestId: String, id: String) {
        guard daemonAdvertisesConversationHistory else { return }
        send(ClientConversationHistoryEdit(type: "conversation_history_remove", requestId: requestId, id: id),
             type: "conversation_history_remove")
    }

    func conversationHistoryRestore(requestId: String, id: String) {
        guard daemonAdvertisesConversationHistory else { return }
        send(ClientConversationHistoryEdit(type: "conversation_history_restore", requestId: requestId, id: id),
             type: "conversation_history_restore")
    }

    func conversationHistoryPurgeRemoved(requestId: String) {
        guard daemonAdvertisesConversationHistory else { return }
        send(ClientConversationHistoryPurgeRemoved(requestId: requestId), type: "conversation_history_purge_removed")
    }

    func conversationHistorySettingsSet(requestId: String, firstPromptsEnabled: Bool) {
        guard daemonAdvertisesConversationHistory else { return }
        send(ClientConversationHistorySettingsSet(requestId: requestId, firstPromptsEnabled: firstPromptsEnabled),
             type: "conversation_history_settings_set")
    }

    func conversationHistoryIncludeOutsideSet(requestId: String, includeOutside: Bool) {
        guard daemonAdvertisesConversationHistory else { return }
        send(ClientConversationHistorySettingsSet(requestId: requestId, includeOutside: includeOutside),
             type: "conversation_history_settings_set")
    }

    /// Whether the connection's last `welcome` advertised `conversation_history_v1`.
    var daemonAdvertisesConversationHistory: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsConversationHistory(features: advertisedFeatures)
    }

    // MARK: - Decision modal commands

    /// Answer a `decision_request` by `requestId`. `choiceId: nil` means
    /// dismissed without choosing — a distinct outcome, not a default choice.
    /// This is the first client→daemon message carrying a request id that the
    /// daemon actually consumes (unlike `SessionAnswerPermission`, which is a
    /// deliberate no-op) — see `ClientMsg::DecisionAnswer` in
    /// `src/ipc/protocol.rs`.
    ///
    /// The frame carries the `operator_nonce` of the connection it is written
    /// to: the nonce and the socket are read under the same lock as the write,
    /// so a reconnect in between can't pair one connection's nonce with
    /// another's socket.
    func decisionAnswer(requestId: String, choiceId: String?) {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("decision_answer dropped — not connected"); return }
        let nonce = operatorNonce.flatMap { $0.sock == curFd ? $0.value : nil }
        guard let body = try? encoder.encode(DecisionAnswerMsg(requestId: requestId, choiceId: choiceId,
                                                                 operatorNonce: nonce))
        else { return }
        writeFrameLocked(body, to: curFd, type: "decision_answer", tag: nil)
    }

    // MARK: - Permission approvals (AP2a)

    /// Whether there is a daemon connection to write to right now.
    var hasConnection: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return fd >= 0
    }

    /// Send the human's answer to a held permission request. Like `decisionAnswer`, the
    /// frame carries the `operator_nonce` of the connection it is written to, read under
    /// the same lock as the write. `note` is a deny note the agent will read.
    func approvalAnswer(requestId: String, decision: ApprovalDecisionWire, windowId: String) {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("approval_answer dropped — not connected"); return }
        let nonce = operatorNonce.flatMap { $0.sock == curFd ? $0.value : nil }
        guard let body = try? encoder.encode(ClientApprovalAnswer(requestId: requestId, decision: decision,
                                                                   windowId: windowId, operatorNonce: nonce))
        else { return }
        writeFrameLocked(body, to: curFd, type: "approval_answer", tag: nil)
    }

    /// Revoke one active session rule. Carries the connection's `operator_nonce`, like `approvalAnswer`.
    func approvalRevokeSessionRule(tag: String, ruleId: String) {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("approval_revoke_session_rule dropped — not connected"); return }
        let nonce = operatorNonce.flatMap { $0.sock == curFd ? $0.value : nil }
        guard let body = try? encoder.encode(ClientApprovalRevokeSessionRule(tag: tag, ruleId: ruleId, operatorNonce: nonce))
        else { return }
        writeFrameLocked(body, to: curFd, type: "approval_revoke_session_rule", tag: tag)
    }

    /// Remove one persisted rule (AP6). Carries the connection's `operator_nonce`, like `approvalAnswer`.
    func approvalRemoveRule(ruleId: String) {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("approval_remove_rule dropped — not connected"); return }
        let nonce = operatorNonce.flatMap { $0.sock == curFd ? $0.value : nil }
        guard let body = try? encoder.encode(ClientApprovalRemoveRule(ruleId: ruleId, operatorNonce: nonce)) else { return }
        writeFrameLocked(body, to: curFd, type: "approval_remove_rule", tag: nil)
    }

    /// Keep the quarantined rules file the human reviewed (`fileSha256` is its hash).
    func approvalRulesKeep(fileSha256: String) {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("approval_rules_keep dropped — not connected"); return }
        let nonce = operatorNonce.flatMap { $0.sock == curFd ? $0.value : nil }
        guard let body = try? encoder.encode(ClientApprovalRulesKeep(fileSha256: fileSha256, operatorNonce: nonce)) else { return }
        writeFrameLocked(body, to: curFd, type: "approval_rules_keep", tag: nil)
    }

    /// Discard the quarantined rules file.
    func approvalRulesDiscard() {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("approval_rules_discard dropped — not connected"); return }
        let nonce = operatorNonce.flatMap { $0.sock == curFd ? $0.value : nil }
        guard let body = try? encoder.encode(ClientApprovalRulesDiscard(operatorNonce: nonce)) else { return }
        writeFrameLocked(body, to: curFd, type: "approval_rules_discard", tag: nil)
    }

    /// Ask for a page of the Approvals log (read-only). Carries the connection's `operator_nonce`.
    func sendApprovalsLogQuery(tag: String?, outcome: String?, sinceMs: Int64?, limit: Int, cursor: String?,
                               requestId: String) {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("approvals_log_query dropped — not connected"); return }
        let nonce = operatorNonce.flatMap { $0.sock == curFd ? $0.value : nil }
        guard let body = try? encoder.encode(ClientApprovalsLogQuery(tag: tag, outcome: outcome, sinceMs: sinceMs,
                                                                     limit: limit, cursor: cursor, requestId: requestId,
                                                                     operatorNonce: nonce))
        else { return }
        writeFrameLocked(body, to: curFd, type: "approvals_log_query", tag: nil)
    }

    /// Ask for one log entry in full (read-only). Carries the connection's `operator_nonce`.
    func sendApprovalsLogEntry(id: String, tsMs: Int64?) {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("approvals_log_entry dropped — not connected"); return }
        let nonce = operatorNonce.flatMap { $0.sock == curFd ? $0.value : nil }
        guard let body = try? encoder.encode(ClientApprovalsLogEntry(id: id, tsMs: tsMs, operatorNonce: nonce)) else { return }
        writeFrameLocked(body, to: curFd, type: "approvals_log_entry", tag: nil)
    }

    /// Whether the connection's last `welcome` advertised `tasks` (background task frames, BA0).
    var daemonAdvertisesTasks: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains("tasks")
    }

    /// Whether the connection's last `welcome` advertised `terminal_staging_only_v1`.
    var daemonAdvertisesStagingOnly: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsStagingOnly(features: advertisedFeatures)
    }

    /// The `welcome.features` entry that says the daemon runs Run Command (`run_command_v1`). An older daemon
    /// does not advertise it and answers a start with nothing.
    static let runCommandFeature = "run_command_v1"

    static func supportsRunCommand(features: [String]?) -> Bool {
        features?.contains(runCommandFeature) == true
    }

    /// Whether the connection's last `welcome` advertised `run_command_v1`.
    var daemonAdvertisesRunCommand: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsRunCommand(features: advertisedFeatures)
    }

    /// The `welcome.features` entry that says the daemon binds and runs offered commands (`command_offers_v1`).
    /// An older daemon ignores an offer source and would run `script` as typed text, so no offer is run without it.
    static let commandOffersFeature = "command_offers_v1"

    static func supportsCommandOffers(features: [String]?) -> Bool {
        features?.contains(commandOffersFeature) == true
    }

    /// Whether the connection's last `welcome` advertised `command_offers_v1`.
    var daemonAdvertisesCommandOffers: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsCommandOffers(features: advertisedFeatures)
    }

    /// Whether the daemon verified this app as the operator on the current connection (its `welcome` carried
    /// an `operator_nonce` for this socket). Run Command starts only from a verified app.
    var isOperatorVerified: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        guard let nonce = operatorNonce else { return false }
        return nonce.sock == fd
    }

    /// Pretend the daemon's `welcome` advertised `features` (tests: there is no daemon behind a client
    /// pointed at `/dev/null`).
    func setAdvertisedFeaturesForTesting(_ features: [String]) {
        sendLock.lock(); defer { sendLock.unlock() }
        advertisedFeatures = features
    }

    /// Whether the connection's last `welcome` advertised both `tracker_edit_v1` and
    /// `tracker_conflict_ids_v1`: the tracker pane edits the board only against such a daemon.
    var daemonAdvertisesTrackerEdit: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return trackerEditSupported(features: advertisedFeatures)
    }

    /// The `welcome.features` of the current connection (empty before the first `welcome`).
    var daemonFeatures: [String] {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures
    }

    /// Whether the connection's last `welcome` advertised `slash_commands_v1`.
    var daemonAdvertisesSlashCommands: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsSlashCommands(features: advertisedFeatures)
    }

    /// The `welcome.features` entry that says the daemon takes `session_mcp` (the `/mcp` panel).
    static let sessionMcpFeature = "session_mcp_v1"

    /// Does a daemon that advertised `features` take `session_mcp`? Without it `/mcp` goes to the CLI
    /// as typed and the "Tools offline" badge is not clickable.
    static func supportsSessionMcp(features: [String]?) -> Bool {
        features?.contains(sessionMcpFeature) == true
    }

    /// Whether the connection's last `welcome` advertised `session_mcp_v1`.
    var daemonAdvertisesSessionMcp: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return NostromodClient.supportsSessionMcp(features: advertisedFeatures)
    }

    /// Ask the daemon to read or change a session's MCP servers; answered with
    /// `ServerMsg.sessionMcpResult`. Nothing is written unless the daemon advertised `session_mcp_v1`.
    func sendSessionMcp(requestId: String, tag: String, action: String, server: String? = nil, enabled: Bool? = nil) {
        guard daemonAdvertisesSessionMcp else { return }
        send(ClientSessionMcp(requestId: requestId, tag: tag, action: action, server: server, enabled: enabled),
             type: "session_mcp", tag: tag)
    }

    /// Whether the connection's last `welcome` advertised `claude_login_v1`.
    var daemonAdvertisesClaudeLogin: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(claudeLoginFeature)
    }

    /// Whether the connection's last `welcome` advertised `session_queue_v1`.
    var daemonAdvertisesSessionQueue: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(sessionQueueFeature)
    }

    /// Whether the connection's last `welcome` advertised `session_autostart_v1`.
    var daemonAdvertisesSessionAutostart: Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        return advertisedFeatures.contains(sessionAutostartFeature)
    }

    /// Send the held message again, or drop it (CL2). Carries the connection's operator nonce, like
    /// `approvalAnswer`. Nothing is written unless the daemon advertised `claude_login_v1`.
    func sendClaudeLoginAction(action: ClaudeLoginActionKind, tag: String, holdID: String) {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("claude_login_action dropped — not connected"); return }
        guard advertisedFeatures.contains(claudeLoginFeature) else { return }
        let nonce = operatorNonce.flatMap { $0.sock == curFd ? $0.value : nil }
        guard let body = try? encoder.encode(ClientClaudeLoginAction(action: action, tag: tag, holdId: holdID,
                                                                     operatorNonce: nonce))
        else { return }
        writeFrameLocked(body, to: curFd, type: "claude_login_action", tag: tag)
    }

    /// Send a document pane's action (a button, or a `nostromo-action:` link) to the daemon. Carries
    /// the connection's operator nonce, like `sendClaudeLoginAction`; the answer arrives as
    /// `ServerMsg.paneActionResult`. Returns whether the frame was written. Without a nonce for
    /// this connection (before it arrives, an older daemon, right after a reconnect) the daemon
    /// would refuse the frame with an `Error` the app only logs, a silent no-op, so nothing is
    /// sent and the caller gets `false` (the pane shows its failed-send warning).
    @discardableResult
    func sendPaneAction(tag: String, paneId: String, actionId: String) -> Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("pane_action dropped — not connected"); return false }
        guard let nonce = operatorNonce.flatMap({ $0.sock == curFd ? $0.value : nil }) else {
            log.debug("pane_action dropped — no operator nonce for this connection")
            return false
        }
        guard let body = try? encoder.encode(ClientPaneAction(tag: tag, paneId: paneId, actionId: actionId,
                                                              operatorNonce: nonce))
        else { return false }
        writeFrameLocked(body, to: curFd, type: "pane_action", tag: tag)
        return true
    }

    /// Ask the daemon to open link `linkIndex` of tracker item `itemId` of `tag`'s board. Returns
    /// whether the frame was written (dropped when not connected).
    @discardableResult
    func sendTrackerOpenLink(tag: String, itemId: String, linkIndex: Int) -> Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("tracker_open_link dropped — not connected"); return false }
        guard let body = try? encoder.encode(ClientTrackerOpenLink(tag: tag, itemId: itemId, linkIndex: linkIndex))
        else { return false }
        writeFrameLocked(body, to: curFd, type: "tracker_open_link", tag: tag)
        return true
    }

    /// Edit tracker `tag`'s board as the user (`tracker_edit`): ops made against `baseVersion`, the
    /// board version the pane showed. The daemon applies it only from the verified app, echoing this
    /// connection's operator nonce, and answers with `ServerMsg.trackerEditResult`. Returns whether
    /// the frame was written (dropped when not connected, or without a nonce for this connection).
    @discardableResult
    func sendTrackerEdit(tag: String, requestId: String, baseVersion: UInt64, baseEpoch: String? = nil,
                         ops: [TrackerPaneOpWire]) -> Bool {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { log.debug("tracker_edit dropped — not connected"); return false }
        let nonce = operatorNonce.flatMap { $0.sock == curFd ? $0.value : nil }
        guard let body = try? encoder.encode(TrackerEditRequestWire(tag: tag, requestId: requestId,
                                                                    baseVersion: baseVersion, baseEpoch: baseEpoch,
                                                                    operatorNonce: nonce, ops: ops))
        else { return false }
        writeFrameLocked(body, to: curFd, type: "tracker_edit", tag: tag)
        return true
    }

    /// Tell the daemon an input that was not a person's was refused at an approval control.
    func approvalRefusalReport(requestId: String?, control: String, channel: ApprovalRefusalChannel) {
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { return }
        guard let body = try? encoder.encode(ClientApprovalRefusalReport(requestId: requestId, control: control,
                                                                          channel: channel))
        else { return }
        writeFrameLocked(body, to: curFd, type: "approval_refusal_report", tag: nil)
    }

    // MARK: - Terminal panes (1d)

    /// Send one terminal frame. Dropped when not connected (the store attaches again on a reconnect).
    ///
    /// A keystroke is written here, on the calling (main) thread. A large `terminal_input` (a paste
    /// chunk) is encoded and written on `terminalWriteQueue` instead, so a slow socket never stalls the
    /// UI; while any such write is pending every later terminal frame goes through the same serial
    /// queue, so the daemon still receives them in the order they were sent.
    func sendTerminal(_ msg: TerminalClientMessage) {
        var large = false
        if case .input(_, let bytes, _, _) = msg { large = bytes.count > Self.terminalInlineInputBytes }
        terminalWritesLock.lock()
        let queued = large || terminalWritesPending > 0
        if queued { terminalWritesPending += 1 }
        terminalWritesLock.unlock()
        guard queued else {
            writeTerminal(msg)
            return
        }
        terminalWriteQueue.async { [weak self] in
            guard let self else { return }
            self.writeTerminal(msg)
            self.terminalWritesLock.lock()
            self.terminalWritesPending -= 1
            self.terminalWritesLock.unlock()
        }
    }

    /// The most input bytes a terminal frame carries and still goes out on the calling thread.
    static let terminalInlineInputBytes = 4096
    private let terminalWriteQueue = DispatchQueue(label: "dev.nostromo.mac.ipc.terminal-write", qos: .userInitiated)
    private let terminalWritesLock = NSLock()
    /// Terminal frames queued on `terminalWriteQueue` and not yet written. Guarded by `terminalWritesLock`.
    private var terminalWritesPending = 0

    private func writeTerminal(_ msg: TerminalClientMessage) {
        guard let body = msg.encoded() else { return }
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { return }
        writeFrameLocked(body, to: curFd, type: msg.wireType, tag: nil)
    }

    // MARK: - Run Command (no terminal)

    /// Send one Run Command frame. Dropped when not connected.
    func sendRunCommand(_ msg: RunCommandClientMessage) {
        guard let body = msg.encoded() else { return }
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { return }
        writeFrameLocked(body, to: curFd, type: msg.wireType, tag: nil)
    }

    /// Send one offered-command frame (the operator switch). Dropped when not connected.
    func sendCommandOffers(_ msg: CommandOffersClientMessage) {
        guard let body = msg.encoded() else { return }
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { return }
        writeFrameLocked(body, to: curFd, type: msg.wireType, tag: nil)
    }

    // MARK: - Remote shells (2c)

    /// Send one remote-shell frame (the vocabulary request, a New Remote Shell request, or the answer
    /// to a confirm sheet). Dropped when not connected.
    func sendRemoteShell(_ msg: RemoteShellClientMessage) {
        guard let body = msg.encoded() else { return }
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { return }
        writeFrameLocked(body, to: curFd, type: msg.wireType, tag: nil)
    }

    // MARK: - Environment access (G3)

    /// Send one environment-access frame (the answer to a tunnel confirm sheet, the policy preview or
    /// the reload confirm). Dropped when not connected.
    func sendEnvAccess(_ msg: EnvAccessClientMessage) {
        guard let body = msg.encoded() else { return }
        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { return }
        writeFrameLocked(body, to: curFd, type: msg.wireType, tag: nil)
    }

    /// Record (or clear) the operator nonce from the `welcome` on `sock`.
    private func noteWelcome(operatorNonce nonce: String?, on sock: Int32) {
        sendLock.lock()
        operatorNonce = nonce.map { (sock: sock, value: $0) }
        let logNow = nonce == nil && !loggedNoOperatorNonce
        if logNow { loggedNoOperatorNonce = true }
        sendLock.unlock()
        if logNow {
            log.error("daemon did not verify this app as the operator; decisions can't be answered from it. Run make mac-install")
        }
    }

    // MARK: - Focus registry commands (Phase 1)

    struct FocusMetaWire: Encodable {
        let tag: String
        let display_name: String
        let agent_name: String
        let project_name: String?
        let org: String?
        let is_built_in: Bool
        let session_summary: String?
        /// The model chosen when the focus was created; the daemon reads it only to create the
        /// focus's model record. Omitted from the JSON when nil.
        var initial_model: String? = nil
        var initial_effort: String? = nil
        /// True for a focus with no codebase (it runs in a private folder). Omitted when false.
        var no_codebase: Bool? = nil
        /// The operator's label for the focus (the sidebar name; may be a Jira key). Nil when
        /// unset or blank, and then omitted from the JSON.
        var label: String? = nil
        /// The absolute folder the focus's session runs in. Omitted when nil (and for a built-in).
        var cwd: String? = nil
        /// `false` when the operator opted this focus out of Keep Session Running. Omitted when kept running.
        var keep_running: Bool? = nil
    }

    private struct FocusRegistryPushMsg: Encodable {
        let type_ = "focus_registry_push"
        let focuses: [FocusMetaWire]
        /// Registry schema 2 carries each focus's folder and opt-out. Always sent: an old daemon ignores it.
        var schema: Int? = 2
        enum CodingKeys: String, CodingKey { case type_ = "type", focuses, schema }
    }

    /// Publish the full focus registry to the daemon, replacing its in-memory registry.
    func focusRegistryPush(_ focuses: [FocusMetaWire]) {
        send(FocusRegistryPushMsg(focuses: focuses), type: "focus_registry_push")
    }

    // MARK: - Ambient activity (activity-path wedge)

    private struct ActivitySnapshotRequestMsg: Encodable {
        let type_ = "activity_snapshot_request"
        let tag: String
        enum CodingKeys: String, CodingKey { case type_ = "type", tag }
    }

    private struct SessionListMsg: Encodable {
        let type_ = "session_list"
        enum CodingKeys: String, CodingKey { case type_ = "type" }
    }

    /// Ask the daemon for its session list. The reply (`ServerMsg.sessionListResp`) is the only place the
    /// daemon sends the per-session activity counters: it does not push when one changes.
    func requestSessionList() {
        send(SessionListMsg(), type: "session_list")
    }

    /// Request a full activity-stream snapshot for `tag`. The daemon replies
    /// with `ServerMsg.activitySnapshot` — used both for the gap-recovery
    /// path (a `seq` gap was observed) and for an on-demand refresh (e.g. the
    /// ticker's expanded panel opening for a focus with no cached snapshot yet).
    func requestActivitySnapshot(tag: String) {
        send(ActivitySnapshotRequestMsg(tag: tag), type: "activity_snapshot_request", tag: tag)
    }

    // MARK: - Render-state visibility (W1)

    private struct RenderedShapeMsg: Encodable {
        let type_ = "rendered_shape"
        let tag: String
        let windowId: String
        let paneIds: [String]
        /// RFC3339 with fractional seconds, matching `decoder`'s `fmtFrac`
        /// strategy above and the `chrono::DateTime<Utc>` the daemon decodes
        /// this into — encoded as a plain string (not a `Date` field) since
        /// `encoder` has no `dateEncodingStrategy` configured and every other
        /// outgoing message on this connection is timestamp-free.
        let renderedAt: String
        enum CodingKeys: String, CodingKey {
            case type_ = "type", tag
            case windowId = "window_id"
            case paneIds = "pane_ids"
            case renderedAt = "rendered_at"
        }
    }

    private static let renderedAtFormatter: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()

    /// Report which pane ids `windowId` actually materialised for `tag`, as
    /// of right now — sent once per window at the end of
    /// `DynamicFocusView.reconcile`. The daemon stores the most recent report
    /// per `(window_id, tag)` and serves it back through
    /// `nostromo.get_render_state` / `nostromo.get_view_state`'s
    /// `render_state` section, diffed against its own `PaneRegistry` tree.
    func reportRenderedShape(tag: String, windowId: String, paneIds: [String]) {
        let renderedAt = Self.renderedAtFormatter.string(from: Date())
        send(
            RenderedShapeMsg(tag: tag, windowId: windowId, paneIds: paneIds, renderedAt: renderedAt),
            type: "rendered_shape",
            tag: tag
        )
    }

    private struct DescribedInterfaceDrawnMsg: Encodable {
        let type_ = "described_interface_drawn"
        let tag: String
        let paneId: String
        let windowId: String
        let version: UInt64
        let errors: Int
        enum CodingKeys: String, CodingKey {
            case type_ = "type", tag
            case paneId = "pane_id"
            case windowId = "window_id"
            case version, errors
        }
    }

    /// Report the described-interface `version` this window drew for a pane, with the renderer's
    /// error count. The daemon never answers, and drops its record with the connection, so the
    /// caller sends its latest report again after a reconnect.
    func reportDescribedInterfaceDrawn(tag: String, paneId: String, windowId: String, version: UInt64, errors: Int) {
        send(
            DescribedInterfaceDrawnMsg(tag: tag, paneId: paneId, windowId: windowId, version: version, errors: errors),
            type: "described_interface_drawn",
            tag: tag
        )
    }

    /// The JSON body `reportDescribedInterfaceDrawn` sends, for tests.
    static func describedInterfaceDrawnBody(tag: String, paneId: String, windowId: String, version: UInt64, errors: Int) -> Data? {
        try? JSONEncoder().encode(
            DescribedInterfaceDrawnMsg(tag: tag, paneId: paneId, windowId: windowId, version: version, errors: errors))
    }

    /// Send one of the Teri/Fred work-view frames. The daemon refuses these over
    /// TCP, so this is only meaningful on the Unix-socket connection (the only
    /// one this client opens). Answers arrive as `ServerMsg.work*` keyed by `request_id`.
    func send(_ msg: WorkClientMessage) {
        send(msg, type: msg.wireType)
    }

    /// Ask the daemon for one stand-up day (answered by `ServerMsg.standupDay`).
    func send(_ msg: StandupDayRequestFrame) {
        send(msg, type: "standup_day_request")
    }

    /// Send a per-focus `perri_action` (`load_pr` pins the PR for `tag`'s focus
    /// and opens nothing).
    func sendPerriAction(action: String, prNumber: Int?, repo: String?, tag: String?) {
        send(ClientPerriAction(action: action, prNumber: prNumber, repo: repo, tag: tag),
             type: "perri_action", tag: tag)
    }

    /// The Perri queue's manual-state verbs. Returns whether the frame left the process.
    @discardableResult
    func sendPerriQueueAct(_ msg: ClientPerriQueueAct) -> Bool { send(msg, type: "perri_queue_act") }

    @discardableResult
    func sendPerriQueueHistory(_ msg: ClientPerriQueueHistory) -> Bool { send(msg, type: "perri_queue_history") }

    /// Encode and send `msg`. `type`/`tag` identify the frame for
    /// `IPCLatencyStats` correlation — they must match the wire `type` field
    /// (and, where present, the `tag` field) the `Encodable` struct itself
    /// emits. The send is only recorded once every byte has actually left
    /// the process: recording a send that never left would leave a pending
    /// entry in `latency` that can never match, inflating `unmatchedPending`.
    /// Returns whether every byte of the frame was written; false means it did not leave the process.
    @discardableResult
    private func send(_ msg: some Encodable, type: String, tag: String? = nil) -> Bool {
        guard fd >= 0, let body = try? encoder.encode(msg)
        else { log.debug("send dropped — not connected (fd=\(self.fd, privacy: .public))"); return false }

        sendLock.lock(); defer { sendLock.unlock() }
        let curFd = fd
        guard curFd >= 0 else { return false }
        return writeFrameLocked(body, to: curFd, type: type, tag: tag)
    }

    /// Write one length-prefixed frame to `curFd`. The caller holds `sendLock`.
    @discardableResult
    private func writeFrameLocked(_ body: Data, to curFd: Int32, type: String, tag: String?) -> Bool {
        var bigEndianLen = UInt32(body.count).bigEndian
        var frame = Data(bytes: &bigEndianLen, count: 4)
        frame.append(body)
        var wroteFully = false
        frame.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
            guard let base = raw.baseAddress else { return }
            var off = 0
            while off < raw.count {
                let n = Darwin.write(curFd, base.advanced(by: off), raw.count - off)
                if n <= 0 { log.warning("write failed errno=\(errno, privacy: .public)"); return }
                off += n
            }
            wroteFully = true
        }
        if wroteFully {
            latency.recordSend(type: type, tag: tag, bytes: frame.count)
        }
        return wroteFully
    }

    // MARK: - Frame reading

    /// Blocking frame reader: 4-byte big-endian length prefix + JSON body.
    /// Runs on a background queue; on EOF/error it closes the fd and reconnects.
    private func readLoop(_ sock: Int32) {
        // One autorelease pool per frame, not one per connection. GCD drains a worker's pool only when
        // the block it is running returns, and this block returns when the socket closes, which is
        // days. Every Foundation object a frame creates (the `JSONSerialization` tree, its readers,
        // the decoder's temporaries) is autoreleased and was therefore kept until then. What was
        // measured: the 2026-10-25 heap held 67,400 `_NSJSONReader`s, and `ReadLoopChurnTests` shows
        // roughly 64 live malloc blocks kept per frame before the fix, a few per frame after. What was
        // NOT established is how much of that incident's 1.8 GB this loop accounts for: the same heap
        // held about 2 million AppKit `NSKeyValueDependency` objects that no read loop creates.
        var more = true
        while more {
            more = autoreleasepool { () -> Bool in
                guard let header = readN(sock, 4) else { return false }
                let length = header.withUnsafeBytes { UInt32(bigEndian: $0.loadUnaligned(as: UInt32.self)) }
                guard length > 0, length <= 4 * 1024 * 1024 else { return false }
                guard let body = readN(sock, Int(length)) else { return false }
                dispatch(body, from: sock)   // hops to main internally
                return true
            }
        }
        log.info("read loop ended (fd=\(sock, privacy: .public)) — reconnecting")
        Darwin.close(sock)
        sendLock.lock()
        if operatorNonce?.sock == sock { operatorNonce = nil; advertisedFeatures = [] }
        sendLock.unlock()
        if fd == sock { fd = -1 }
        connected.send(false)
        latency.noteDisconnect()
        scheduleReconnect()
    }

    /// Read exactly `count` bytes, or nil on EOF/error.
    private func readN(_ sock: Int32, _ count: Int) -> Data? {
        var buf = Data(count: count)
        let ok = buf.withUnsafeMutableBytes { (raw: UnsafeMutableRawBufferPointer) -> Bool in
            guard let base = raw.baseAddress else { return false }
            var got = 0
            while got < count {
                let n = Darwin.read(sock, base.advanced(by: got), count - got)
                if n <= 0 { return false }
                got += n
            }
            return true
        }
        return ok ? buf : nil
    }

    // MARK: - Decoding

    private func dispatch(_ data: Data, from sock: Int32) {
        guard let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let type_ = json["type"] as? String
        else { return }

        // The daemon says which optional capabilities it serves; ask for their
        // topics now, but only on the connection that said so.
        // Then the connection is declared up: everything keyed on `connected` (ChatSession's
        // spawn + attach, the model catalogue request) is sent after those subscribes, on the
        // same ordered socket, so the first attach snapshot already carries transcript notes.
        // Re-sending an attach later is not an option: the daemon would start a second
        // forwarder and every delta would render twice.
        if type_ == "welcome", fd == sock {
            noteWelcome(operatorNonce: json["operator_nonce"] as? String, on: sock)
            sendLock.lock(); advertisedFeatures = json["features"] as? [String] ?? []; sendLock.unlock()
            subscribeToAdvertisedFeatures(json["features"] as? [String] ?? [],
                                          operatorNonce: json["operator_nonce"] as? String)
            connected.send(true)
        }

        let t0 = Date()
        let msg = decode(type_: type_, json: json, raw: data)
        let decodeSeconds = Date().timeIntervalSince(t0)
        // `session_turn_delta` nests its discriminator: {"type":"session_turn_delta",
        // "tag":…,"delta":{"delta":"turn_started",…}} — the top-level object has no
        // `delta` string field of its own.
        latency.recordReceive(
            type: type_,
            tag: json["tag"] as? String,
            deltaKind: (json["delta"] as? [String: Any])?["delta"] as? String,
            bytes: data.count,
            decodeSeconds: decodeSeconds)

        log.debug("← \(type_, privacy: .public) (\(data.count, privacy: .public) bytes)")
        DispatchQueue.main.async { [weak self] in
            self?.messages.send(msg)
            // No daemon sends a write capability yet, so report the value that hides the controls.
            if case .fredState = msg {
                self?.fredArchiveUpdates.send(.state(capability: .unsupported, prompt: nil))
            }
        }
    }

    /// `jobs[].nostromo` by `jobs[].id`. An entry that is missing, malformed or the wrong type is
    /// skipped; it never costs the others.
    static func motherAnnotations(from json: [String: Any]) -> [String: MotherJobAnnotation] {
        var out: [String: MotherJobAnnotation] = [:]
        for case let job as [String: Any] in json["jobs"] as? [Any] ?? [] {
            guard let id = job["id"] as? String,
                  let note = job["nostromo"] as? [String: Any],
                  let data = try? JSONSerialization.data(withJSONObject: note),
                  let annotation = try? JSONDecoder().decode(MotherJobAnnotation.self, from: data)
            else { continue }
            out[id] = annotation
        }
        return out
    }

    func decode(type_: String, json: [String: Any], raw: Data) -> ServerMsg {
        switch type_ {

        case "welcome":
            return .welcome(
                protocolVersion: json["protocol_version"] as? Int ?? 0,
                daemonPid:       json["daemon_pid"]       as? Int ?? 0,
                enabledAgents:   EnabledAgents(wireValue: json["enabled_agents"])
            )

        case "activity":
            // ActivityEvent fields are flattened into the top-level object.
            if let ev = try? decoder.decode(ActivityEvent.self, from: raw) {
                return .activity(ev)
            }

        case "mother_jobs":
            // Jobs are sourced from the broker. This frame is read lightly, for `jobs[].id` and
            // `jobs[].nostromo` only: a full decode trips on the fractional-seconds dates.
            return .motherAnnotations(Self.motherAnnotations(from: json))

        case "keep_awake_state":
            if let state = KeepAwakeState.decode(frame: json) { return .keepAwakeState(state) }
            log.error("failed to decode keep_awake_state")

        case "mother_notice_state":
            if let state = MotherNoticeStateWire.decode(from: json) { return .motherNoticeState(state) }
            log.error("failed to decode mother_notice_state")

        case "session_autostart_state":
            if let state = try? decoder.decode(SessionAutostartState.self, from: raw) {
                return .sessionAutostartState(state)
            }
            log.error("failed to decode session_autostart_state")

        case "mother_statusline":
            return .motherStatusline(MotherStatus(
                running:  json["running"]  as? Int ?? 0,
                queued:   json["queued"]   as? Int ?? 0,
                failed:   json["failed"]   as? Int ?? 0,
                awaiting: json["awaiting"] as? Int ?? 0
            ))

        case "pong":
            return .pong

        case "error":
            return .error(json["message"] as? String ?? "unknown error")

        // ── persistent session responses (protocol v3) ──────────────────────
        case "mother_peek":
            if let m = try? decoder.decode(MotherPeekResp.self, from: raw) {
                let payload = MotherPeekPayload(
                    jobId:     m.job_id,
                    todos:     m.todos,
                    toolTrail: m.tool_trail,
                    lastText:  m.last_text
                )
                return .motherPeek(payload)
            }

        case "session_spawned":
            if let m = try? decoder.decode(SessionSpawnedResp.self, from: raw) {
                return .sessionSpawned(tag: m.tag, sessionId: m.session_id)
            }

        case "session_turns":
            if let m = try? decoder.decode(SessionTurnsResp.self, from: raw) {
                return .sessionTurns(tag: m.tag, turns: m.turns)
            }

        case "session_turn_origin":
            if let m = try? decoder.decode(SessionTurnOriginResp.self, from: raw) {
                return .sessionTurnOrigin(tag: m.tag, turnId: m.turnId, origin: m.origin)
            } else {
                log.error("failed to decode session_turn_origin")
            }

        case "session_turn_delta":
            if let m = try? decoder.decode(SessionTurnDeltaResp.self, from: raw) {
                return .sessionTurnDelta(tag: m.tag, delta: m.delta)
            } else {
                log.error("failed to decode session_turn_delta")
            }

        case "session_state":
            if let m = try? decoder.decode(SessionStateResp.self, from: raw) {
                return .sessionState(tag: m.tag, state: m.state)
            }

        case "session_list_resp":
            if let m = try? decoder.decode(SessionListActivityResp.self, from: raw) {
                return .sessionListResp(m.sessions)
            } else {
                log.error("failed to decode session_list_resp")
            }

        case "session_bridge":
            if let m = try? decoder.decode(SessionBridgeResp.self, from: raw) {
                return .sessionBridge(tag: m.tag, connected: m.connected)
            }

        case "session_permission_request":
            if let m = try? decoder.decode(SessionPermResp.self, from: raw) {
                return .sessionPermissionRequest(tag: m.tag, requestId: m.request_id, tool: m.tool)
            }

        case "session_exited":
            if let m = try? decoder.decode(SessionExitedResp.self, from: raw) {
                return .sessionExited(tag: m.tag, exitCode: m.exit_code)
            }

        case "session_down":
            if let m = try? decoder.decode(SessionDownResp.self, from: raw) {
                return .sessionDown(tag: m.tag, reason: m.reason)
            }

        case "session_summary_update":
            if let m = try? decoder.decode(SessionSummaryUpdateResp.self, from: raw) {
                return .sessionSummaryUpdate(tag: m.tag, summary: m.summary)
            }

        case "perri_state":
            if let m = try? decoder.decode(PerriStateResp.self, from: raw) {
                return .perriState(tag: m.tag, queue: m.queue.map(\.asPRQueueItem), current: m.current, jiraSite: m.jiraSite,
                                   curation: m.curation)
            }

        case "perri_queue_act_result":
            if let m = try? decoder.decode(PerriQueueActResult.self, from: raw) { return .perriQueueActResult(m) }
            log.error("failed to decode perri_queue_act_result")

        case "perri_queue_history_resp":
            if let m = try? decoder.decode(PerriQueueHistoryResponse.self, from: raw) { return .perriQueueHistoryResp(m) }
            log.error("failed to decode perri_queue_history_resp")

        case "fred_state":
            if let m = try? decoder.decode(FredStateResp.self, from: raw) {
                // Decoded apart, so a bad `archive` list reads as no rows instead of losing the frame.
                let archive = (try? decoder.decode(FredStateArchive.self, from: raw))?.archive ?? []
                return .fredState(mailbox: m.mailbox, calendar: m.calendar, needsYou: m.needs_you, sources: m.sources,
                                  archive: archive)
            }

        case "slack_state":
            if let m = try? decoder.decode(SlackState.self, from: raw) { return .slackState(m) }

        case "slack_conversation":
            if let m = try? decoder.decode(SlackConversationFrame.self, from: raw) { return .slackConversation(m) }

        case "slack_result":
            if let m = try? decoder.decode(SlackResult.self, from: raw) { return .slackResult(m) }

        case "fred_archive_result":
            if let m = try? decoder.decode(FredArchiveResult.self, from: raw) { return .fredArchiveResult(m) }

        case "teri_state":
            if let m = try? decoder.decode(TeriStateResp.self, from: raw) {
                return .teriState(m.todos)
            }

        // ── agent-authored pane layout (Phase 1) ─────────────────────────────
        case "focus_layout":
            if let m = try? decoder.decode(FocusLayoutResp.self, from: raw) {
                return .focusLayout(tag: m.tag, tree: m.tree, focusedPane: m.focused_pane)
            }

        case "pane_content":
            // Captured before the decode attempt so a frame that fails to
            // decode is still on disk to inspect — a decode failure is
            // exactly the moment the raw bytes matter most.
            PaneContentDump.writeIfRequested(raw: raw, paneId: json["pane_id"] as? String)
            do {
                let m = try decoder.decode(PaneContentResp.self, from: raw)
                return .paneContent(tag: m.tag, paneId: m.pane_id, content: m.content, freshness: m.freshness, address: m.address)
            } catch {
                log.error("""
                    failed to decode pane_content (pane_id=\(json["pane_id"] as? String ?? "unknown", privacy: .public)): \
                    \(String(describing: error), privacy: .public)
                    """)
            }

        case "focus_created":
            if let m = try? decoder.decode(FocusCreatedResp.self, from: raw) {
                return .focusCreated(meta: m.meta)
            }

        case "decision_request":
            if let m = try? decoder.decode(DecisionRequestResp.self, from: raw) {
                return .decisionRequest(tag: m.tag, requestId: m.request_id, prompt: m.prompt,
                                        detail: m.detail, choices: m.choices,
                                        contextPaneId: m.context_pane_id)
            }

        case "decision_resolved":
            if let m = try? decoder.decode(DecisionResolvedResp.self, from: raw) {
                // `by_device` (absent from an older daemon): note who answered, for the decision coordinator.
                if let device = m.by_device, !device.isEmpty { DecisionDeviceAnswers.shared.record(m.request_id, device: device) }
                return .decisionResolved(tag: m.tag, requestId: m.request_id,
                                         resolution: m.resolution, choiceId: m.choice_id)
            }

        case "notification":
            if let m = try? decoder.decode(NotificationResp.self, from: raw) {
                return .notification(tag: m.tag, level: m.level, message: m.message)
            }

        // ── ambient activity (activity-path wedge) ───────────────────────────
        case "activity_snapshot":
            if let m = try? decoder.decode(ActivitySnapshotResp.self, from: raw) {
                return .activitySnapshot(tag: m.tag, streams: m.streams)
            }

        case "activity_health":
            if let m = try? decoder.decode(ActivityHealthResp.self, from: raw) {
                return .activityHealth(
                    ingesting: m.ingesting,
                    reason: m.reason,
                    lastEventAt: m.last_event_at,
                    hookInstalled: m.hook_installed
                )
            }

        // ── Teri/Fred work views ─────────────────────────────────────────────
        case "work_source_status":
            if let m = try? decoder.decode(WorkSourceStatusResp.self, from: raw) {
                return .workSourceStatus(m.status)
            }

        case "work_snapshot":
            if let m = try? decoder.decode(WorkSnapshotResp.self, from: raw) {
                return .workSnapshot(source: m.source, group: m.group, items: m.items)
            }

        case "teri_picks":
            if let m = try? decoder.decode(TeriPicksResp.self, from: raw) {
                return .teriPicks(m.picks)
            }

        case "standup_state":
            if let m = try? decoder.decode(StandupStateFrame.self, from: raw) {
                return .standupState(m.state)
            }
            log.error("failed to decode standup_state")

        case "standup_day":
            if let m = try? decoder.decode(StandupDayReply.self, from: raw) {
                return .standupDay(requestId: m.requestId, day: m.day)
            }
            log.error("failed to decode standup_day")

        case "work_detail":
            if let m = try? decoder.decode(WorkDetailResp.self, from: raw) {
                return .workDetail(requestId: m.request_id, result: m.result)
            }

        case "work_send_preview":
            if let m = try? decoder.decode(WorkSendPreviewResp.self, from: raw) {
                return .workSendPreview(requestId: m.request_id, result: m.result)
            }

        case "work_send_result":
            if let m = try? decoder.decode(WorkSendResultResp.self, from: raw) {
                return .workSendResult(requestId: m.request_id, result: m.result)
            }

        case "withheld":
            if let m = try? decoder.decode(WithheldResp.self, from: raw) {
                return .withheld(topics: m.topics, reason: m.reason)
            }

        // ── model switching ──────────────────────────────────────────────────
        case "model_catalog":
            if let m = try? decoder.decode(ModelCatalogFrame.self, from: raw) {
                return .modelCatalog(families: m.families, stale: m.stale, fetchedAt: m.fetchedAt, newer: m.newer)
            }

        case "session_model_state":
            if let m = try? decoder.decode(SessionModelStateWire.self, from: raw) {
                return .sessionModelState(m)
            } else {
                log.error("failed to decode session_model_state")
            }

        case "model_defaults":
            if let m = try? decoder.decode(ModelDefaultsFrame.self, from: raw) {
                return .modelDefaults(defaults: m.defaults, declared: m.declared)
            }

        case "model_request_result":
            if let m = try? decoder.decode(ModelRequestResultResp.self, from: raw) {
                return .modelRequestResult(requestId: m.request_id, status: m.status,
                                           code: m.code, message: m.message, warning: m.warning)
            }

        // ── permission approvals ─────────────────────────────────────────────
        case "approval_request":
            if let m = try? decoder.decode(ApprovalRequestFrame.self, from: raw) {
                return .approvalRequest(tag: m.tag, request: m.request)
            } else {
                log.error("failed to decode approval_request")
            }

        case "approvals_snapshot":
            if let m = try? decoder.decode(ApprovalsSnapshotFrame.self, from: raw) {
                return .approvalsSnapshot(m.requests)
            } else {
                log.error("failed to decode approvals_snapshot")
            }

        case "approval_resolved":
            if let m = try? decoder.decode(ApprovalResolvedFrame.self, from: raw) {
                // The Kit frame has no `by_device`: note who answered from a device for the store.
                struct ByDevice: Decodable { let by_device: String? }
                if let device = (try? decoder.decode(ByDevice.self, from: raw))?.by_device, !device.isEmpty {
                    ApprovalDeviceAnswers.shared.record(m.requestId, device: device)
                }
                return .approvalResolved(m)
            } else {
                log.error("failed to decode approval_resolved")
            }

        case "approval_preview":
            if let m = try? decoder.decode(ApprovalPreviewFrame.self, from: raw) {
                return .approvalPreview(m)
            } else {
                log.error("failed to decode approval_preview")
            }

        case "approval_session_rules":
            if let m = try? decoder.decode(ApprovalSessionRulesFrame.self, from: raw) {
                return .approvalSessionRules(m)
            } else {
                log.error("failed to decode approval_session_rules")
            }

        case "approval_rules":
            if let m = try? decoder.decode(ApprovalRulesFrame.self, from: raw) {
                return .approvalRules(m)
            } else {
                log.error("failed to decode approval_rules")
            }

        case "approval_pending":
            if let m = try? decoder.decode(ApprovalPendingFrame.self, from: raw) {
                return .approvalPending(tag: m.tag, count: m.count)
            } else {
                log.error("failed to decode approval_pending")
            }

        case "approval_guard_blocked":
            if let m = try? decoder.decode(ApprovalGuardBlockedFrame.self, from: raw) {
                return .approvalGuardBlocked(m)
            } else {
                log.error("failed to decode approval_guard_blocked")
            }

        case "approval_answer_refused":
            if let m = try? decoder.decode(ApprovalAnswerRefusedFrame.self, from: raw) {
                return .approvalAnswerRefused(m)
            } else {
                log.error("failed to decode approval_answer_refused")
            }

        case "approvals_log_page":
            if let m = try? decoder.decode(ApprovalsLogPageFrame.self, from: raw) {
                return .approvalsLogPage(m)
            } else {
                log.error("failed to decode approvals_log_page")
            }

        case "approvals_log_detail":
            if let m = try? decoder.decode(ApprovalsLogDetailFrame.self, from: raw) {
                return .approvalsLogDetail(m)
            } else {
                log.error("failed to decode approvals_log_detail")
            }

        case "approvals_log_refused":
            if let m = try? decoder.decode(ApprovalsLogRefusedFrame.self, from: raw) {
                return .approvalsLogRefused(m)
            } else {
                log.error("failed to decode approvals_log_refused")
            }

        case "claude_login_state":
            if let m = try? decoder.decode(ClaudeLoginStateFrame.self, from: raw) {
                return .claudeLoginState(m)
            } else {
                log.error("failed to decode claude_login_state")
            }

        case "pane_action_result":
            if let m = try? decoder.decode(PaneActionResultWire.self, from: raw) {
                return .paneActionResult(m)
            } else {
                log.error("failed to decode pane_action_result")
            }

        case "session_queue":
            if let m = try? decoder.decode(SessionQueueWire.self, from: raw) {
                return .sessionQueue(m)
            } else {
                log.error("failed to decode session_queue")
            }

        case "session_queue_result":
            if let m = try? decoder.decode(SessionQueueResultWire.self, from: raw) {
                return .sessionQueueResult(m)
            } else {
                log.error("failed to decode session_queue_result")
            }

        case "session_queue_returned":
            if let m = try? decoder.decode(SessionQueueReturnedWire.self, from: raw) {
                return .sessionQueueReturned(m)
            } else {
                log.error("failed to decode session_queue_returned")
            }

        case "session_tasks":
            if let m = try? decoder.decode(SessionTasksWire.self, from: raw) {
                return .sessionTasks(m)
            } else {
                log.error("failed to decode session_tasks")
            }

        case "session_task_detail":
            if let m = try? decoder.decode(SessionTaskDetailWire.self, from: raw) {
                return .sessionTaskDetail(m)
            }

        case "session_task_stop_result":
            if let m = try? decoder.decode(SessionTaskStopResultWire.self, from: raw) {
                return .sessionTaskStopResult(m)
            } else {
                log.error("failed to decode session_task_stop_result")
            }

        case "session_mcp_result":
            if let m = try? decoder.decode(SessionMcpResultWire.self, from: raw) {
                return .sessionMcpResult(m)
            } else {
                log.error("failed to decode session_mcp_result")
            }

        case "session_task_output_result":
            if let m = try? decoder.decode(SessionTaskOutputResultWire.self, from: raw) {
                return .sessionTaskOutputResult(m)
            } else {
                log.error("failed to decode session_task_output_result")
            }

        case "conversation_history":
            if let m = try? decoder.decode(ConversationHistoryWire.self, from: raw) {
                return .conversationHistory(m)
            } else {
                log.error("failed to decode conversation_history")
            }

        case "conversation_resume_result":
            if let m = try? decoder.decode(ConversationResumeResultWire.self, from: raw) {
                return .conversationResumeResult(m)
            } else {
                log.error("failed to decode conversation_resume_result")
            }

        case "conversation_history_changed":
            return .conversationHistoryChanged(revision: (json["revision"] as? NSNumber)?.uint64Value ?? 0)

        case "conversation_resume_failed":
            if let tag = json["tag"] as? String {
                return .conversationResumeFailed(tag: tag, reason: json["reason"] as? String ?? "")
            }

        case "session_commands":
            if let m = try? decoder.decode(SessionCommandsWire.self, from: raw) {
                return .sessionCommands(m)
            } else {
                log.error("failed to decode session_commands")
            }

        case "device_pairing":
            if let m = try? decoder.decode(DevicePairingWire.self, from: raw) { return .devicePairing(m) }
            log.error("failed to decode device_pairing")   // never log the frame: it carries a code

        case "device_pair_outcome":
            if let m = try? decoder.decode(DevicePairOutcomeWire.self, from: raw) { return .devicePairOutcome(m) }
            log.error("failed to decode device_pair_outcome")

        case "devices":
            if let m = try? decoder.decode(DevicesWire.self, from: raw) { return .devices(m) }
            log.error("failed to decode devices")

        case "device_revoked":
            if let m = try? decoder.decode(DeviceRevokedWire.self, from: raw) { return .deviceRevoked(m) }
            log.error("failed to decode device_revoked")

        case "device_admin_error":
            if let m = try? decoder.decode(DeviceAdminErrorWire.self, from: raw) { return .deviceAdminError(m) }
            log.error("failed to decode device_admin_error")

        case "device_admin_level":
            if let m = try? decoder.decode(DeviceAdminLevelWire.self, from: raw) { return .deviceAdminLevel(m) }
            log.error("failed to decode device_admin_level")

        case "device_tv_requests_resp":
            if let m = try? decoder.decode(DeviceTvRequestsWire.self, from: raw) { return .deviceTvRequests(m) }
            log.error("failed to decode device_tv_requests_resp")

        case "device_tv_approve_resp":
            if let m = try? decoder.decode(DeviceTvApproveRespWire.self, from: raw) { return .deviceTvApproveResp(m) }
            log.error("failed to decode device_tv_approve_resp")

        case "device_tv_requests_changed":
            return .deviceTvRequestsChanged

        case "device_tv_profile_resp":
            if let m = try? decoder.decode(DeviceTvProfileWire.self, from: raw) { return .deviceTvProfile(m) }
            log.error("failed to decode device_tv_profile_resp")

        case "uplink_security_state":
            if let m = try? decoder.decode(UplinkSecurityStateWire.self, from: raw) { return .uplinkSecurityState(m) }
            log.error("failed to decode uplink_security_state")

        case "device_act_acceptances":
            if let m = try? decoder.decode(DeviceActAcceptancesWire.self, from: raw) { return .deviceActAcceptances(m) }
            log.error("failed to decode device_act_acceptances")

        case "device_activity":
            if let m = try? decoder.decode(DeviceActivityWire.self, from: raw) { return .deviceActivity(m) }
            log.error("failed to decode device_activity")

        case "device_sharing_state":
            if let m = try? decoder.decode(DeviceSharingStateFrame.self, from: raw) { return .deviceSharingState(m.state) }
            log.error("failed to decode device_sharing_state")

        case "device_sharing_result":
            if let m = try? decoder.decode(DeviceSharingResultWire.self, from: raw) { return .deviceSharingResult(m) }
            log.error("failed to decode device_sharing_result")

        case "focus_device_presence":
            if let m = try? decoder.decode(FocusDevicePresenceWire.self, from: raw) { return .focusDevicePresence(m) }
            log.error("failed to decode focus_device_presence")

        case "focus_device_gates":
            if let m = try? decoder.decode(FocusDeviceGatesWire.self, from: raw) { return .focusDeviceGates(m) }
            log.error("failed to decode focus_device_gates")

        case "device_approvals_state":
            if let m = try? decoder.decode(DeviceApprovalsStateWire.self, from: raw) { return .deviceApprovalsState(m) }
            log.error("failed to decode device_approvals_state")

        case "perri_decisions":
            if let m = try? decoder.decode(PerriDecisionsFrame.self, from: raw) { return .perriDecisions(m) }
            log.error("failed to decode perri_decisions")

        case "perri_decision_answer_result":
            if let m = try? decoder.decode(PerriDecisionAnswerResultWire.self, from: raw) {
                return .perriDecisionAnswerResult(m)
            }
            log.error("failed to decode perri_decision_answer_result")

        case "perri_run_state":
            if let m = try? decoder.decode(PerriRunStateFrame.self, from: raw) { return .perriRunState(m) }
            log.error("failed to decode perri_run_state")

        case "perri_run_start_result":
            if let m = try? decoder.decode(PerriRunStartResultWire.self, from: raw) { return .perriRunStartResult(m) }
            log.error("failed to decode perri_run_start_result")

        case "perri_auto_state":
            if let m = try? decoder.decode(PerriAutoStateFrame.self, from: raw) { return .perriAutoState(m) }
            log.error("failed to decode perri_auto_state")

        case "perri_auto_log_rows":
            if let m = try? decoder.decode(PerriAutoLogRowsFrame.self, from: raw) { return .perriAutoLogRows(m) }
            log.error("failed to decode perri_auto_log_rows")

        case "perri_auto_status":
            if let m = try? decoder.decode(PerriAutoStatusFrame.self, from: raw) { return .perriAutoStatus(m) }
            log.error("failed to decode perri_auto_status")

        case "device_decisions_state":
            // Rides the approvals case: `AppStore` routes that one to the device model, which splits on the flag.
            if var m = try? decoder.decode(DeviceApprovalsStateWire.self, from: raw) {
                m.forDecisions = true
                return .deviceApprovalsState(m)
            }
            log.error("failed to decode device_decisions_state")

        case "device_perri_state":
            // Rides the approvals case too: the device model splits on the flag.
            if var m = try? decoder.decode(DeviceApprovalsStateWire.self, from: raw) {
                m.forPerri = true
                return .deviceApprovalsState(m)
            }
            log.error("failed to decode device_perri_state")

        case "device_sessions_state":
            // Rides the approvals case too: the device model splits on the flag.
            if var m = try? decoder.decode(DeviceApprovalsStateWire.self, from: raw) {
                m.forSessions = true
                return .deviceApprovalsState(m)
            }
            log.error("failed to decode device_sessions_state")

        case "authored_prs":
            if let m = try? decoder.decode(AuthoredPrsFrame.self, from: raw) {
                return .authoredPrs(m.snapshot)
            } else {
                log.error("failed to decode authored_prs")
            }

        case "authored_pr_preview", "authored_pr_notify_result", "authored_pr_start_session_result",
             "authored_pr_link_result", "authored_pr_merge_result", "authored_pr_mark_handled_result":
            if let frame = AuthoredPrAnswerFrame.decode(raw) {
                return .authoredPrAnswer(frame)
            } else {
                log.error("failed to decode an authored_pr answer")
            }

        case "tracker_board":
            if let m = try? decoder.decode(TrackerBoardFrameWire.self, from: raw) {
                return .trackerBoard(m)
            } else {
                log.error("failed to decode tracker_board")
            }

        case "tracker_summary":
            if let m = try? decoder.decode(TrackerSummaryFrameWire.self, from: raw) {
                return .trackerSummary(m)
            } else {
                log.error("failed to decode tracker_summary")
            }

        case "tracker_edit_result":
            if let m = try? decoder.decode(TrackerEditResultWire.self, from: raw) {
                return .trackerEditResult(m)
            } else {
                log.error("failed to decode tracker_edit_result")
            }

        // ── terminal panes (1d) ─────────────────────────────────────────────
        case "terminal_list":
            if let m = try? decoder.decode(TerminalListFrame.self, from: raw) {
                return .terminalList(m)
            } else {
                log.error("failed to decode terminal_list")
            }

        case "terminal_state":
            if let m = try? decoder.decode(TerminalStateFrame.self, from: raw) {
                return .terminalState(m.terminal)
            } else {
                log.error("failed to decode terminal_state")
            }

        case "terminal_closed":
            if let m = try? decoder.decode(TerminalClosedInfo.self, from: raw) {
                return .terminalClosed(m)
            } else {
                log.error("failed to decode terminal_closed")
            }

        // Output is the hot path: read the already parsed object instead of decoding the frame again.
        case "terminal_replay":
            if let id = json["terminal_id"] as? String, let text = json["bytes"] as? String,
               let bytes = Data(base64Encoded: text) {
                return .terminalReplay(TerminalReplayFrame(terminalId: id, cols: json["cols"] as? Int ?? 80,
                                                           rows: json["rows"] as? Int ?? 24, bytes: [UInt8](bytes)))
            } else {
                log.error("failed to decode terminal_replay")
            }

        case "terminal_output":
            if let id = json["terminal_id"] as? String, let text = json["bytes"] as? String,
               let bytes = Data(base64Encoded: text) {
                return .terminalOutput(TerminalOutputFrame(terminalId: id, bytes: [UInt8](bytes)))
            } else {
                log.error("failed to decode terminal_output")
            }

        case "terminal_refused":
            if let m = try? decoder.decode(TerminalRefusedFrame.self, from: raw) {
                return .terminalRefused(m)
            } else {
                log.error("failed to decode terminal_refused")
            }

        case "terminal_staging_list":
            // Never logged: a frame carries text an agent chose.
            if let m = try? decoder.decode(TerminalStagingList.self, from: raw) {
                return .terminalStagingList(m)
            }
            // A newer frame that does not decode must not leave the older list on screen: the agent has
            // replaced it. If the frame still names its terminal, that terminal's list is dropped.
            if let terminalId = json["terminal_id"] as? String {
                log.warning("terminal_staging_list did not decode; dropping that terminal's staged list")
                return .terminalStagingUnreadable(terminalId: terminalId)
            }
            log.warning("terminal_staging_list did not decode and names no terminal")

        // ── Run Command (no terminal) ───────────────────────────────────────
        // Never logged beyond the frame type: a frame carries a command and its output.
        case let type where RunCommandFrame.isRunCommandType(type):
            if let frame = RunCommandFrame.decode(type: type, raw: raw) {
                return .runCommand(frame)
            }
            log.warning("a run_command frame did not decode (\(type, privacy: .public))")

        // ── Offered commands ────────────────────────────────────────────────
        // Never logged beyond the frame type: a frame carries commands an agent wrote.
        case CommandOffersFrame.wireType:
            if let frame = CommandOffersFrame.decode(raw: raw) {
                return .commandOffers(frame)
            }
            log.warning("a command_offers frame did not decode")

        case "remote_shell_targets":
            if let m = try? decoder.decode(RemoteShellTargets.self, from: raw) {
                return .remoteShellTargets(m)
            } else {
                log.error("failed to decode remote_shell_targets")
            }

        case "remote_shell_confirm_request":
            if let m = try? decoder.decode(RemoteShellConfirmRequest.self, from: raw) {
                return .remoteShellConfirmRequest(m)
            } else {
                log.error("failed to decode remote_shell_confirm_request")
            }

        case "remote_shell_resolved":
            if let m = try? decoder.decode(RemoteShellResolved.self, from: raw) {
                return .remoteShellResolved(m)
            } else {
                log.error("failed to decode remote_shell_resolved")
            }

        // Environment access (G3). Never logged beyond the frame type: closed facts, but a hostile one
        // must not reach the log either.
        case "env_tunnel_confirm_request":
            if let frame = EnvTunnelConfirmFrame.decode(raw: raw, using: decoder) {
                return .envTunnelConfirm(frame)
            }
            log.error("an env_tunnel_confirm_request frame named no request")

        case "env_tunnel_resolved":
            if let m = try? decoder.decode(EnvTunnelResolved.self, from: raw) {
                return .envTunnelResolved(m)
            }
            log.error("failed to decode env_tunnel_resolved")

        case "env_tunnel_unsanctioned":
            if let m = try? decoder.decode(EnvTunnelUnsanctioned.self, from: raw) {
                return .envTunnelUnsanctioned(m)
            }
            log.error("failed to decode env_tunnel_unsanctioned")

        case "env_policy_preview":
            if let m = try? decoder.decode(EnvPolicyPreview.self, from: raw) {
                return .envPolicyPreview(m)
            }
            log.error("failed to decode env_policy_preview")

        case "env_policy_state":
            if let m = try? decoder.decode(EnvPolicyState.self, from: raw) {
                return .envPolicyState(m)
            }
            log.error("failed to decode env_policy_state")

        default:
            break
        }

        return .unknown
    }
}

// MARK: - Model switching response wrappers

private struct ModelRequestResultResp: Decodable {
    let request_id: String
    let status: ModelRequestStatusWire
    let code: String?
    let message: String?
    let warning: String?
}

// MARK: - Teri/Fred work view response wrappers

private struct WorkSourceStatusResp: Decodable { let status: SourceStatus }
private struct WorkSnapshotResp: Decodable {
    let source: WorkSource
    let group: String?
    let items: [WorkItem]
}
private struct TeriPicksResp: Decodable { let picks: PicksSnapshot }
private struct WorkDetailResp: Decodable {
    let request_id: String
    let result: WorkResult<WorkItemDetail>
}
private struct WorkSendPreviewResp: Decodable {
    let request_id: String
    let result: WorkResult<SendPreview>
}
private struct WorkSendResultResp: Decodable {
    let request_id: String
    let result: WorkResult<SendOutcome>
}
private struct WithheldResp: Decodable {
    let topics: [String]
    let reason: String
}

// MARK: - Ambient activity response wrappers (activity-path wedge)

private struct ActivitySnapshotResp: Decodable { let tag: String; let streams: [ActivityStreamWire] }
private struct ActivityHealthResp: Decodable {
    let ingesting: Bool
    let reason: String?
    let last_event_at: Date?
    let hook_installed: Bool
}

// MARK: - Agent-authored pane layout response wrappers (Phase 1)

private struct FocusLayoutResp: Decodable {
    let tag:          String
    let tree:         PaneTree
    let focused_pane: String?
}

private struct PaneContentResp: Decodable {
    let tag:       String
    let pane_id:   String
    let content:   PaneContentWire
    let freshness: PaneFreshness?
    let address:   PaneAddress?
}

private struct FocusCreatedResp: Decodable {
    let meta: FocusCreatedMeta
}

private struct DecisionRequestResp: Decodable {
    let tag: String
    let request_id: String
    let prompt: String
    let detail: String?
    let choices: [DecisionChoiceWire]
    let context_pane_id: String?
}

private struct DecisionResolvedResp: Decodable {
    let tag: String
    let request_id: String
    let resolution: String
    let choice_id: String?
    let by_device: String?
}

/// Mirrors `ServerMsg::Notification` in `src/ipc/protocol.rs` (W5 —
/// current-pr-collision). `level` decodes as the raw wire string
/// ("info"/"warning"/"alert") — `AppStore` maps it to `ToastSeverity` at the
/// point it actually renders.
private struct NotificationResp: Decodable {
    let tag: String
    let level: String
    let message: String
}

// MARK: - Inbound session response wrappers (decoded from the raw frame)

private struct SessionSpawnedResp: Decodable { let tag: String; let session_id: String? }
private struct SessionTurnsResp:   Decodable { let tag: String; let turns: [DaemonTurn] }
private struct SessionTurnDeltaResp: Decodable { let tag: String; let delta: DaemonTurnDelta }
private struct SessionTurnOriginResp: Decodable {
    let tag: String; let turnId: String; let origin: TurnOriginWire
    enum CodingKeys: String, CodingKey { case tag, turnId = "turn_id", origin }
}
private struct SessionStateResp:   Decodable { let tag: String; let state: DaemonSessionState }
private struct SessionBridgeResp:  Decodable { let tag: String; let connected: Bool }
private struct SessionListActivityResp: Decodable { let sessions: [SessionActivityEntry] }
private struct SessionPermResp:    Decodable { let tag: String; let request_id: String; let tool: String }
private struct SessionExitedResp:  Decodable { let tag: String; let exit_code: Int? }
private struct SessionDownResp:          Decodable { let tag: String; let reason: DaemonStopReason }
private struct SessionSummaryUpdateResp: Decodable { let tag: String; let summary: String }

// MARK: - Perri state wire wrapper

/// Thin `Decodable` wrapper for `perri_state` frames.
/// Decodes the daemon wire shape and converts the queue items to the macOS
/// `PRQueueItem` model (which is not `Decodable` itself).
private struct PerriStateResp: Decodable {
    let tag:     String
    let queue:   [PRQueueItemWire]
    let current: PRDetail?
    let jiraSite: String?
    let curation: PerriCurationInfo?

    enum CodingKeys: String, CodingKey {
        case tag, queue, current, curation
        case jiraSite = "jira_site"
    }

    /// Wire form of a queue item (decodes directly from daemon JSON).
    struct PRQueueItemWire: Decodable {
        let repo:        String
        let number:      Int
        let title:       String
        let author:      String
        let bucket:      String
        let newActivity: Bool
        let url:         String
        let ciState:     String?
        let headSha:     String?
        let tickets:     [String]

        enum CodingKeys: String, CodingKey {
            case repo, number, title, author, bucket, url, tickets
            case newActivity = "new_activity"
            case ciState     = "ci_state"
            case headSha     = "head_sha"
        }

        init(from d: Decoder) throws {
            let c       = try d.container(keyedBy: CodingKeys.self)
            repo        = try c.decode(String.self, forKey: .repo)
            number      = try c.decode(Int.self,    forKey: .number)
            title       = try c.decode(String.self, forKey: .title)
            author      = try c.decode(String.self, forKey: .author)
            bucket      = (try? c.decode(String.self, forKey: .bucket)) ?? "needs_review"
            newActivity = (try? c.decode(Bool.self,   forKey: .newActivity)) ?? false
            url         = try c.decode(String.self, forKey: .url)
            ciState     = try? c.decodeIfPresent(String.self, forKey: .ciState)
            headSha     = try? c.decodeIfPresent(String.self, forKey: .headSha)
            tickets     = TicketKeys.sanitize((try? c.decode([String].self, forKey: .tickets)) ?? [])
        }

        var asPRQueueItem: PRQueueItem {
            PRQueueItem(
                repo:        repo,
                number:      number,
                title:       title,
                author:      author,
                bucket:      bucket,
                newActivity: newActivity,
                url:         url,
                ciState:     CiState.from(ciStateString: ciState),
                headSha:     headSha ?? "",
                tickets:     tickets
            )
        }
    }
}

private struct FredStateResp: Decodable {
    let mailbox: MailboxSnapshot; let calendar: CalendarSnapshot
    let needs_you: FredNeedsYouSnapshot?; let sources: [FredSourceStatus]?
}
private struct TeriStateResp: Decodable { let todos: TeriTodosSnapshot }

extension NostromodClient: SessionListRequesting {}
