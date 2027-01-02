// NostromoKit — ServerMsg.swift
//
// Inbound messages received from the nostromd daemon.
// Mirrors the Rust `ServerMsg` enum in `src/ipc/protocol.rs`.
//
// Ported from macOS/Nostromo/Data/NostromodClient.swift — the decode/encode
// logic and all `Daemon*` wire types are preserved verbatim. Pure value types.

import Foundation

// MARK: - Top-level ServerMsg

/// Decoded form of a daemon → client message.
public enum ServerMsg {
    case welcome(protocolVersion: Int, daemonPid: Int, enabledAgents: EnabledAgents = .all)
    case pong
    case error(String)

    /// Snapshot of all daemon-hosted sessions (response to `session_list`).
    case sessionListResp([SessionInfo])

    /// A session was spawned or was already live.
    case sessionSpawned(tag: String, sessionId: String?)
    /// Session lifecycle state changed.
    case sessionState(tag: String, state: SessionState)
    /// The session's MCP bridge connected to (`true`) or was lost from
    /// (`false`) the daemon.
    case sessionBridge(tag: String, connected: Bool)
    /// The session has been permanently stopped.
    case sessionDown(tag: String, reason: StopReason)
    /// Auto-generated one-line summary for this session.
    case sessionSummaryUpdate(tag: String, summary: String)
    /// Full turn snapshot sent immediately on attach.
    case sessionTurns(tag: String, turns: [DaemonTurn])
    /// Incremental turn update.
    case sessionTurnDelta(tag: String, delta: DaemonTurnDelta)
    /// A turn's origin changed in place (a background wake merged another event).
    case sessionTurnOrigin(tag: String, turnId: String, origin: TurnOriginWire)
    /// A routed `session_attach` the primary will not serve (slice 1 of the read-only hosted chat).
    case sessionAttachRefused(tag: String, reason: AttachRefusalReason, kept: AttachKept?)
    /// A permission request surfaced on the stream.
    case sessionPermissionRequest(tag: String, requestId: String, tool: String)
    /// The session's child process exited.
    case sessionExited(tag: String, exitCode: Int?)

    /// Response to `focus_list`.
    case focusListResp([FocusMeta])
    /// Broadcast registry change.
    case focusRegistryUpdated([FocusMeta])

    /// Broadcast snapshot of all Mother jobs.
    case motherJobs([MotherJob])

    /// Live peek snapshot for one active Mother job.
    /// Sent every ~3 s while a job is running or awaiting.
    /// An empty `todos` array signals that the job left the active set (terminal clear).
    case motherPeek(MotherPeekSnapshot)

    /// Broadcast snapshot of one focus's PR review state (W7/W8).
    ///
    /// `queue` is fleet-wide — byte-identical in every frame regardless of
    /// `tag` — because there is one set of open PRs and every focus sees the
    /// same one. `current` is per-focus: the PR **`tag`'s focus** has under
    /// review, or `nil` when it has none. Callers must key `current` by
    /// `tag` and never let one focus's frame overwrite another's.
    /// `queueHidden` and `curation` are the curated queue's parts (empty and `nil` from an older daemon).
    case perriState(tag: String, queue: [PrQueueItem], current: PrSnapshot?,
                    queueHidden: [PrQueueItem] = [], curation: PerriQueueCuration? = nil)

    /// Broadcast snapshot of Fred's mailbox + calendar state.
    case fredState(mailbox: MailboxSnapshot, calendar: CalendarSnapshot,
                   needsYou: FredNeedsYouSnapshot?, sources: [FredSourceStatus]?)

    /// Broadcast snapshot of Teri's active todos.
    case teriState(TeriTodosSnapshot)
    /// Fred's Slack state and conversation list. Only the verified Mac app receives these frames.
    case slackState(SlackState)
    /// A page of one conversation or thread, answering `slack_conversation_request`.
    case slackConversation(SlackConversationFrame)
    /// The answer to a Slack verb.
    case slackResult(SlackResult)
    /// The answer to a Fred archive or undo request.
    case fredArchiveResult(FredArchiveResult)

    /// Structural layout update for a focus (create_pane / reset_panes / set_pane_layout).
    case focusLayout(tag: String, tree: PaneTree, focusedPane: String?)

    /// Content update for a single pane (set_pane_content — does not touch geometry).
    /// `freshness` is `nil` for content with no staleness concept (e.g.
    /// agent-authored content) and for frames from a daemon that predates
    /// this field — always decodes successfully either way. `address` (W1 —
    /// curated-agent-views) is likewise `nil` for any push with nothing to
    /// point at, and for frames from a daemon that predates the field.
    case paneContent(tag: String, paneId: String, content: PaneContentWire, freshness: PaneFreshness?, address: PaneAddress?)

    /// A new daemon-hosted focus was spawned via `create_focus`.
    case focusCreated(meta: FocusCreatedMeta)

    /// A daemon-driven decision request (`nostromo.ask_decision`). `deadlineMs` is the host's own whole
    /// millisecond (read from the wire string's digits); `youMayAnswer` is the primary's per-connection
    /// stamp (absent means false); `staysOnHost` says why the card cannot be answered on a device.
    /// A deadline that is present and unreadable decodes as `staysOnHost == .unknown` (the digest could
    /// not be computed, so nothing is signed for it).
    case decisionRequest(tag: String, requestId: String, prompt: String, detail: String?,
                         choices: [DecisionChoice], contextPaneId: String?,
                         deadlineMs: UInt64? = nil, youMayAnswer: Bool = false,
                         staysOnHost: DecisionStaysOnHost? = nil)

    /// A decision request was resolved — answered, dismissed, timed out, or
    /// its owning session went away (multi-window decision-sheet fix). Like
    /// `decisionRequest`, iOS decodes this so the frame doesn't fall through
    /// to `.unknown`. `byDevice` names the device that answered, when one did.
    case decisionResolved(tag: String, requestId: String, resolution: String, choiceId: String?,
                          byDevice: String? = nil)

    // ── ambient activity (activity-path wedge) ───────────────────────────────
    // iOS decodes these without throwing but renders nothing — no iOS UI in
    // this wedge (see the plan's "Out of scope"). Mirrors the Rust
    // `ServerMsg::Activity`/`ActivitySnapshot`/`ActivityHealth` variants.

    /// One ambient activity event, broadcast live.
    case activity(ActivityEvent)
    /// Full snapshot of one focus's activity streams (response to
    /// `activity_snapshot_request`, and replayed on attach).
    case activitySnapshot(tag: String, streams: [ActivityStreamWire])
    /// Ingestion health verdict for the ambient activity feed.
    case activityHealth(ingesting: Bool, reason: String?, lastEventAt: Date?, hookInstalled: Bool)

    /// The daemon withheld these topics from this (network) connection.
    case withheld(topics: [String], reason: String)

    // ── model switching ───────────────────────────────────────────────────────
    // Delivered only to a client that subscribes to the `model` topic.

    /// The model families the installed CLI offers, cheapest first.
    case modelCatalog(families: [ModelFamilyWire], stale: Bool, fetchedAt: String?)
    /// One focus's model: recorded, reported, any switch in progress.
    case sessionModelState(SessionModelStateWire)
    /// Per-agent defaults, and the model each agent declares. `declared` is
    /// empty for network peers.
    case modelDefaults(defaults: [String: AgentModelDefaultWire], declared: [String: String])
    /// Answer to a `session_model_set` / `model_default_set`, sent to the
    /// requesting connection only.
    case modelRequestResult(requestId: String, status: ModelRequestStatusWire,
                            code: String?, message: String?, warning: String?)

    // ── background tasks ──────────────────────────────────────────────────────

    /// Every background task of a session (full snapshot; replaces the last).
    /// Metadata only; also sent to network peers for non-sensitive focuses.
    case sessionTasks(SessionTasksWire)
    /// The text derived from one task's output or the conversation. Local
    /// clients only: the daemon never sends it to a network peer.
    case sessionTaskDetail(SessionTaskDetailWire)
    /// The answer to a `session_task_stop`. Local clients only.
    case sessionTaskStopResult(SessionTaskStopResultWire)
    /// The answer to a `session_mcp` of this connection. Local clients only.
    case sessionMcpResult(SessionMcpResultWire)
    /// The answer to a `session_task_output`. Local clients only.
    case sessionTaskOutputResult(SessionTaskOutputResultWire)
    /// The commands a session's CLI reports, the answer to a `session_commands_get`. Local only.
    case sessionCommands(SessionCommandsWire)
    /// The author's open PRs (`authored_prs_v1`). Local clients only; a client must name the topic.
    case authoredPrs(AuthoredPrsSnapshot)

    // ── agent tracker ─────────────────────────────────────────────────────────

    /// The whole board the tracker pane shows for a focus (REPLACE snapshot);
    /// `board` is `nil` when the focus has no tracker. Local clients only.
    case trackerBoard(TrackerBoardFrameWire)
    /// Whether a focus has a tracker and its per-status counts. The only
    /// tracker frame a network peer receives (non-sensitive focuses).
    case trackerSummary(TrackerSummaryFrameWire)
    /// The answer to this connection's `tracker_edit`. Local clients only.
    case trackerEditResult(TrackerEditResultWire)

    // ── device pairing and satellite hosts (W9, W10) ─────────────────────────

    /// The answer to a `pair_check`. `knowsDevice` is present only in the answer to the first proof.
    case pairOffer(nameHint: String?, serverId: String, challenge: String, knowsDevice: Bool?)
    /// The answer to `pair`: the device's token, shown once.
    case paired(deviceId: String, token: SecretToken, name: String, serverId: String, replaced: Bool)
    /// A pairing code was refused.
    case pairRefused(PairRefusal)
    /// This connection is not (or no longer) allowed; followed by close code 4001.
    case unauthorized(reason: String)
    /// The answer to `device_unpair_self`.
    case deviceUnpaired
    /// The answer to this connection's `device_rotate_token`: its new token (T3).
    case deviceTokenRotated(requestId: String, token: SecretToken)
    /// A device verb was refused (`device_admin_error`). An unknown reason reads as `notPermitted`.
    case deviceAdminError(requestId: String, reason: DeviceAdminRefusal)
    /// How many permission requests a focus has held: the count only, the one approval frame a
    /// network peer receives. `host` is the satellite it came from (see `HostedServerMsg`).
    case approvalPending(tag: String, count: Int)
    /// The satellites currently connected to the primary.
    case hosts([HostInfoWire])
    /// A request naming `host` could not be routed.
    case hostUnavailable(host: String, reason: HostUnavailableReason)
    /// Updates on `topic` between `from` and `to` (inclusive numbers) did not reach this connection:
    /// the topic's list may be stale (W12). `host` is `nil` for the primary's own.
    case gap(topic: String, host: String?, from: UInt64, to: UInt64, reason: GapReason)

    // ── push notifications (W13): replies to this device's own push verbs ──────
    /// This device's notifications of the last seven days (the answer to `push_sent_log`).
    case pushSentLog([PushSentEntryWire])
    /// What waits on the operator now, and the badge the app should show (the answer to `push_waiting`).
    case pushWaiting(items: [PushWaitingItemWire], badge: Int)
    /// This device's settings and whether notifications are getting through.
    case pushStatus(PushStatusWire)
    /// The answer to `push_detail` (W16): whether an item still waits and, for a personal item, its first line.
    case pushDetail(PushDetailWire)

    // ── device Act (phase 2): the grant and where this device's own actions stand ────────────
    /// A human raised Act for this device: sign the grant and confirm it before `expiresAt`.
    case deviceActOffer(DeviceActOfferWire)
    /// Where this device's Act grant stands.
    case deviceActState(DeviceActStateWire)
    /// Where one of this device's actions stands on a host.
    case deviceActResult(DeviceActResultWire)
    /// The code the primary minted for this phone's Apple Watch (the answer to this phone's signed pair-watch request).
    case deviceWatchPairing(DeviceWatchPairingWire)
    /// How a pairing this device issued ended (for a phone: its watch redeemed the code, or it lapsed).
    case devicePairOutcome(DevicePairOutcomeWire)
    // ── routed-attach frames (host-carrying, like `session_state`) ────────────────────────────
    /// Where one of the attached focus's questions stands.
    case sessionQuestionState(SessionQuestionStateWire)
    /// A tool-permission prompt waits on the host, or was answered there. Read-only.
    case sessionApprovalStall(SessionApprovalStallWire)
    /// Whether the attached focus takes device messages right now.
    case sessionDeviceGate(tag: String, open: Bool, approvals: ApprovalsGate = .unknown,
                           images: ImageLimitsWire? = nil)
    /// A waiting tool-permission prompt as a device may answer it (sent only to a device that asked
    /// with `approval_cards`).
    case sessionApprovalCard(tag: String, card: ApprovalCardWire)
    /// A personal satellite's Perri as its paired devices see it: the gate, the run and the decision cards.
    case perriDeviceState(PerriDeviceState)
    /// One Mac's open PRs, read only. The host is the frame's own.
    case changesDeviceState(ChangesDeviceState)
    /// The drafted review of one of Perri's decisions, sent only to the device that asked for it.
    case perriReviewText(PerriDeviceReviewTextFrame)
    /// One Mac's auto mode, work Macs too. The host is the frame's own.
    case perriAutoStatus(PerriDeviceAutoCard)
    /// The choices one Mac offers for a new session, sent only to the device that asked.
    case newSessionOptions(NewSessionOptionsWire)
    /// Whether one Mac takes sessions from devices.
    case deviceSessionsCard(DeviceSessionsCardWire)
    /// The primary's answer to a `client_diagnostics_report` (matched by `seq`).
    case clientDiagnosticsResult(seq: UInt32, outcome: DiagReportOutcome)

    case unknown
}

// MARK: - DecisionStaysOnHost

/// Why a decision cannot be answered on a device (`stays_on_host`). A word this build does not know is
/// `.unknown`, which is treated as staying on the host.
public enum DecisionStaysOnHost: String, Equatable {
    case tooManyChoices = "too_many_choices"
    case tooLong = "too_long"
    case hiddenCharacters = "hidden_characters"
    case unknown

    init(wire: String) { self = DecisionStaysOnHost(rawValue: wire) ?? .unknown }
}

// MARK: - DecisionChoice

/// One choice offered by a `decision_request` frame.
/// Mirrors `DecisionChoice` in `src/ipc/protocol.rs`.
public struct DecisionChoice: Decodable, Equatable {
    public let id: String
    public let label: String
    public let detail: String?
    /// The choice Return and Escape pick (`is_default`; absent means false).
    public var isDefault: Bool = false
}

extension DecisionChoice {
    private enum Keys: String, CodingKey { case id, label, detail, isDefault = "is_default" }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: Keys.self)
        id = try c.decode(String.self, forKey: .id)
        label = try c.decode(String.self, forKey: .label)
        detail = try c.decodeIfPresent(String.self, forKey: .detail)
        isDefault = try c.decodeIfPresent(Bool.self, forKey: .isDefault) ?? false
    }
}

// MARK: - ActivityEvent / ActivityStreamWire

/// Mirrors the Rust `agent_bus::ActivityEvent`. Every field beyond the
/// original four is optional and `#[serde(default)]` on the Rust side, so an
/// old 4-field line still decodes here too.
public struct ActivityEvent: Decodable {
    public let ts:            Date
    public let agent:         String
    public let kind:          String
    public let summary:       String
    public let focusTag:      String?
    public let sessionId:     String?
    public let agentId:       String?
    public let agentType:     String?
    public let parentAgentId: String?
    public let toolName:      String?
    public let toolUseId:     String?
    public let cwd:           String?
    public let seq:           UInt64?

    enum CodingKeys: String, CodingKey {
        case ts, agent, kind, summary
        case focusTag      = "focus_tag"
        case sessionId     = "session_id"
        case agentId       = "agent_id"
        case agentType     = "agent_type"
        case parentAgentId = "parent_agent_id"
        case toolName      = "tool_name"
        case toolUseId     = "tool_use_id"
        case cwd
        case seq
    }
}

/// Mirrors the Rust `ipc::protocol::ActivityStreamWire` — one focus's main
/// stream (`agentId == nil`) or one subagent's stream.
public struct ActivityStreamWire: Decodable {
    public let agentId:       String?
    public let agentType:     String?
    public let parentAgentId: String?
    public let events:        [ActivityEvent]
    public let finished:      Bool

    enum CodingKeys: String, CodingKey {
        case agentId       = "agent_id"
        case agentType     = "agent_type"
        case parentAgentId = "parent_agent_id"
        case events, finished
    }
}

// MARK: - SessionInfo

/// Metadata about a daemon-hosted persistent session.
/// Mirrors `SessionInfo` in `src/ipc/protocol.rs`.
public struct SessionInfo: Decodable {
    public let tag:           String
    public let agentName:     String
    public let viewName:      String
    public let sessionId:     String?
    public let alive:         Bool
    public let remoteControl: Bool
    public let state:         SessionState
    public let stopReason:    StopReason?
    /// Whether the session's `nostromo-mcp-bridge` is connected to the daemon.
    /// `nil` when the daemon does not say (an older daemon, or a session that
    /// never had a bridge): absence is never read as "offline".
    public let mcpBridgeConnected: Bool?
    /// Focus activity counters (`focus_activity_v1`): all `nil` from a daemon that does not send
    /// them, which reads as "unknown", never as zero. A value of the wrong type is also `nil`: it
    /// never costs the whole entry (or the whole list).
    public let agentTurns:     UInt64?
    public let agentMessages:  UInt64?
    public let agentProblems:  UInt64?
    /// Names the run the three counters belong to; when it changes they cannot be compared.
    public let activityEpoch:  String?
    public let lastProblem:    ProblemKind?

    /// The counters as one value; `nil` unless the epoch and all three counters are present.
    public var activity: FocusActivityCounters? {
        FocusActivityCounters.make(epoch: activityEpoch, turns: agentTurns, messages: agentMessages,
                                   problems: agentProblems, lastProblem: lastProblem)
    }

    init(tag: String, agentName: String, viewName: String, sessionId: String?, alive: Bool,
         remoteControl: Bool, state: SessionState, stopReason: StopReason?, mcpBridgeConnected: Bool?,
         agentTurns: UInt64? = nil, agentMessages: UInt64? = nil, agentProblems: UInt64? = nil,
         activityEpoch: String? = nil, lastProblem: ProblemKind? = nil) {
        self.tag = tag
        self.agentName = agentName
        self.viewName = viewName
        self.sessionId = sessionId
        self.alive = alive
        self.remoteControl = remoteControl
        self.state = state
        self.stopReason = stopReason
        self.mcpBridgeConnected = mcpBridgeConnected
        self.agentTurns = agentTurns
        self.agentMessages = agentMessages
        self.agentProblems = agentProblems
        self.activityEpoch = activityEpoch
        self.lastProblem = lastProblem
    }

    enum CodingKeys: String, CodingKey {
        case tag
        case agentName     = "agent_name"
        case viewName      = "view_name"
        case sessionId     = "session_id"
        case alive
        case remoteControl = "remote_control"
        case state
        case stopReason    = "stop_reason"
        case mcpBridgeConnected = "mcp_bridge_connected"
        case agentTurns    = "agent_turns"
        case agentMessages = "agent_messages"
        case agentProblems = "agent_problems"
        case activityEpoch = "activity_epoch"
        case lastProblem   = "last_problem"
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        tag           = try c.decode(String.self, forKey: .tag)
        agentName     = try c.decode(String.self, forKey: .agentName)
        viewName      = try c.decode(String.self, forKey: .viewName)
        sessionId     = try c.decodeIfPresent(String.self, forKey: .sessionId)
        alive         = try c.decode(Bool.self, forKey: .alive)
        remoteControl = try c.decode(Bool.self, forKey: .remoteControl)
        state         = try c.decode(SessionState.self, forKey: .state)
        stopReason    = try c.decodeIfPresent(StopReason.self, forKey: .stopReason)
        mcpBridgeConnected = try c.decodeIfPresent(Bool.self, forKey: .mcpBridgeConnected)
        let activity  = FocusActivityWire(decoding: decoder)
        agentTurns    = activity.turns
        agentMessages = activity.messages
        agentProblems = activity.problems
        activityEpoch = activity.epoch
        lastProblem   = activity.lastProblem
    }
}

// MARK: - AttachRefusalReason

/// Why the primary refused a routed `session_attach`. Any reason this client does not know is
/// `.unknown` (the phone treats it as "stays on the host").
public enum AttachRefusalReason: String, Decodable, Equatable {
    case staysOnHost = "stays_on_host"
    case busy
    case resync
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = AttachRefusalReason(rawValue: raw) ?? .unknown
    }
}

/// Why the Mac keeps a focus (`kept` on a `stays_on_host` refusal), and whether the operator can
/// share it from that Mac. Absent from older hosts.
public struct AttachKept: Decodable, Equatable {
    public let reason: KeptReason
    public let shareable: Bool

    public init(reason: KeptReason, shareable: Bool) {
        self.reason = reason
        self.shareable = shareable
    }

    private enum CodingKeys: String, CodingKey { case reason, shareable }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        reason = try c.decode(KeptReason.self, forKey: .reason)
        shareable = try c.decodeIfPresent(Bool.self, forKey: .shareable) ?? false
    }
}

/// The closed set of reasons a Mac keeps a focus. Any code this client does not know is `.unknown`.
public enum KeptReason: String, Decodable, Equatable {
    case remoteShell = "remote_shell"
    case propagated
    case workItem = "work_item"
    case seeded
    case resumedSensitive = "resumed_sensitive"
    case recordRecovery = "record_recovery"
    case noReasonRecorded = "no_reason_recorded"
    case keptByYou = "kept_by_you"
    case hostNotSharing = "host_not_sharing"
    case sensitiveListUnreadable = "sensitive_list_unreadable"
    case sharingChoicesUnreadable = "sharing_choices_unreadable"
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = KeptReason(rawValue: raw) ?? .unknown
    }
}

// MARK: - SessionState

/// Lifecycle state of a daemon-hosted session.
/// Mirrors `stream_json::SessionState` in Rust.
public enum SessionState: String, Decodable, Equatable {
    case idle
    case midTurn            = "mid_turn"
    case awaitingPermission = "awaiting_permission"
    case crashed
}

// MARK: - StopReason

/// Why a session was intentionally stopped.
/// Unknown strings decode safely to `.user` to avoid false alarms on new variants.
public enum StopReason: String, Decodable {
    case user           = "user"
    case crashLoopGuard = "crash_loop_guard"
    case staleId        = "stale_id"

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = StopReason(rawValue: raw) ?? .user
    }
}

// MARK: - ProblemKind

/// What kind of problem a session had (`last_problem` on `SessionInfo`).
/// Mirrors `ipc::focus_activity::ProblemKind` in Rust. A string this client does not know, or a
/// value that is not a string, decodes as `.unknown`: a newer daemon never breaks the list.
public enum ProblemKind: String, Decodable, Equatable {
    case crashed
    case stopped
    case crashLoopGuard = "crash_loop_guard"
    case turnError      = "turn_error"
    case apiError       = "api_error"
    case rateLimited    = "rate_limited"
    case loginHold      = "login_hold"
    case sendRefused    = "send_refused"
    case noText         = "no_text"
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try? decoder.singleValueContainer().decode(String.self)
        self = raw.flatMap(ProblemKind.init(rawValue:)) ?? .unknown
    }

    /// What happened, as a fragment that reads after "problem:".
    public var summary: String {
        switch self {
        case .crashed:        return "the session crashed"
        case .stopped:        return "the session was stopped"
        case .crashLoopGuard: return "the session stopped after repeated crashes"
        case .turnError:      return "a turn ended in an error"
        case .apiError:       return "a turn ended on an API error"
        case .rateLimited:    return "a turn hit a usage limit"
        case .loginHold:      return "a message is held until Claude signs in"
        case .sendRefused:    return "a message could not be sent"
        case .noText:         return "a turn finished without a reply"
        case .unknown:        return "something went wrong"
        }
    }
}

// MARK: - DaemonTurn / DaemonTurnDelta / DaemonTurnBlock

/// Mirrors `stream_json::Turn` in Rust.
public struct DaemonTurn: Codable, Equatable {
    public let id:          String
    public let userInput:   String
    public let timestamp:   String?
    public let blocks:      [DaemonTurnBlock]
    public let isComplete:  Bool
    /// What opened the turn when it was not something the user typed (output from a followed
    /// terminal, a follow notice). Nil for an ordinary turn, for an older daemon, and for an
    /// origin kind this client does not know: an unknown kind never costs the whole turn.
    public let origin:      TurnOriginWire?
    /// Two or more entries: the turn answers several messages the daemon merged into one frame
    /// (`merged_turns_v1`), and these are the messages as typed, in order. `userInput` is them
    /// joined by a blank line, so a client that ignores this shows one readable bubble. Empty for
    /// an ordinary turn and for an older daemon.
    public let userParts:   [String]
    /// The device (an iPhone, an iPad) the message of this turn was sent from, when one with Act
    /// sent it. Nil for a turn typed on the host, for an older daemon and for a value that is not
    /// a device description: it never costs the turn.
    public let sentFrom:    SentFrom?
    /// How many pictures the message of this turn came with (0: none, an older daemon). Only the
    /// count: the bytes are never sent back.
    public let imageCount:  Int

    public init(id: String, userInput: String, timestamp: String?, blocks: [DaemonTurnBlock],
                isComplete: Bool, origin: TurnOriginWire? = nil, userParts: [String] = [],
                sentFrom: SentFrom? = nil, imageCount: Int = 0) {
        self.imageCount = imageCount
        self.id = id
        self.userInput = userInput
        self.timestamp = timestamp
        self.blocks = blocks
        self.isComplete = isComplete
        self.origin = origin
        self.userParts = userParts
        self.sentFrom = sentFrom
    }

    enum CodingKeys: String, CodingKey {
        case id
        case userInput  = "user_input"
        case timestamp
        case blocks
        case isComplete = "is_complete"
        case origin
        case userParts  = "user_parts"
        case sentFrom   = "sent_from"
        case imageCount = "image_count"
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id)
        try c.encode(userInput, forKey: .userInput)
        try c.encodeIfPresent(timestamp, forKey: .timestamp)
        try c.encode(blocks, forKey: .blocks)
        try c.encode(isComplete, forKey: .isComplete)
        try c.encodeIfPresent(origin, forKey: .origin)
        try c.encode(userParts, forKey: .userParts)
        try c.encodeIfPresent(sentFrom, forKey: .sentFrom)
        if imageCount > 0 { try c.encode(imageCount, forKey: .imageCount) }
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.init(id: try c.decode(String.self, forKey: .id),
                  userInput: try c.decode(String.self, forKey: .userInput),
                  timestamp: try c.decodeIfPresent(String.self, forKey: .timestamp),
                  blocks: try c.decode([DaemonTurnBlock].self, forKey: .blocks),
                  isComplete: try c.decode(Bool.self, forKey: .isComplete),
                  origin: (try? c.decodeIfPresent(TurnOriginWire.self, forKey: .origin)) ?? nil,
                  userParts: (try? c.decodeIfPresent([String].self, forKey: .userParts)) ?? [],
                  sentFrom: (try? c.decodeIfPresent(SentFrom.self, forKey: .sentFrom)) ?? nil,
                  imageCount: max(0, (try? c.decodeIfPresent(Int.self, forKey: .imageCount)) ?? 0))
    }
}

extension DaemonTurn {
    /// Return a copy with `block` appended to `blocks`.
    func appending(_ block: DaemonTurnBlock) -> DaemonTurn {
        DaemonTurn(id: id, userInput: userInput, timestamp: timestamp,
                   blocks: blocks + [block], isComplete: isComplete, origin: origin,
                   userParts: userParts, sentFrom: sentFrom, imageCount: imageCount)
    }

    /// Return a copy with `isComplete` set to `true`.
    func completed() -> DaemonTurn {
        DaemonTurn(id: id, userInput: userInput, timestamp: timestamp,
                   blocks: blocks, isComplete: true, origin: origin, userParts: userParts,
                   sentFrom: sentFrom, imageCount: imageCount)
    }
}

/// Mirrors `stream_json::TurnOrigin` — tagged by `type` (`terminal_delivery`,
/// `terminal_follow_notice`, `mother_job_notice`).
///
/// The two terminal kinds carry the same item shape here: a follow notice's items decode with
/// `kind` `"notice"`, as the daemon's own delivery items do for a notice sent with output. A Mother
/// job notice carries `MotherNoticeItemWire`s. Decoding an unknown `type` throws; `DaemonTurn`
/// turns that into a nil origin.
public enum TurnOriginWire: Codable, Equatable {
    /// Output from followed terminals, plus any notices sent with it, in the order the message
    /// has them.
    case terminalDelivery(items: [TerminalOriginItem])
    /// Follow notices only (following started, stopped, paused, resumed).
    case terminalFollowNotice(items: [TerminalOriginItem])
    /// Mother jobs the focus queued that moved, as the daemon told the agent.
    case motherJobNotice(items: [MotherNoticeItemWire])
    /// Background task events (a Monitor line, a finished shell or agent) that woke the agent;
    /// `omitted` counts events the daemon dropped past its cap.
    case taskWake(items: [TaskWakeItemWire], omitted: Int)
    /// Messages other Claude sessions sent (`peer_message`); `omitted` counts messages past the cap.
    case peerMessage(items: [PeerMessageItemWire], omitted: Int)
    /// Text the CLI injected as a user message that the user did not type (`injected_context`): a
    /// loaded skill (`skill`), a conversation summary (`summary`) or other context (`other`).
    case injectedContext(kind: String, title: String, text: String, truncated: Bool)
    /// A slash command the CLI answered itself, with no model turn (`/context`, `/model haiku`):
    /// shown as a muted, collapsible record, never as a message from the user. `stream` is `stdout`
    /// or `stderr`; `output` has the CLI's wrapper removed.
    /// `compact` is set only on a `/compact` record: the tokens before and after, or why it failed.
    case localCommand(command: String, args: String, output: String, stream: String, truncated: Bool,
                      compact: CompactInfoWire? = nil)

    private enum K: String, CodingKey { case type, items, omitted, kind, title, text, truncated
        case command, args, output, stream, compact }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: K.self)
        switch try c.decode(String.self, forKey: .type) {
        case "terminal_delivery":
            self = .terminalDelivery(items: try c.decode([TerminalOriginItem].self, forKey: .items))
        case "terminal_follow_notice":
            let items = try c.decode([TerminalOriginItem].self, forKey: .items)
            self = .terminalFollowNotice(items: items.map { $0.asNotice })
        case "mother_job_notice":
            // A malformed item is skipped; with none left there is nothing to draw, so the
            // origin is not one (the turn then shows as the plain bubble it is).
            let items = try c.decode([LossyItem].self, forKey: .items).compactMap(\.value)
            guard !items.isEmpty else {
                throw DecodingError.dataCorruptedError(forKey: .items, in: c,
                    debugDescription: "mother_job_notice without a readable item")
            }
            self = .motherJobNotice(items: items)
        case "task_wake":
            let items = try c.decode([LossyWakeItem].self, forKey: .items).compactMap(\.value)
            guard !items.isEmpty else {
                throw DecodingError.dataCorruptedError(forKey: .items, in: c,
                    debugDescription: "task_wake without a readable item")
            }
            let omitted = (try? c.decodeIfPresent(Int.self, forKey: .omitted)) ?? 0
            self = .taskWake(items: items, omitted: max(0, omitted))
        case "peer_message":
            // A peer message with nothing readable is still not something the user typed: it
            // becomes the generic marker, never a nil origin (which draws the placeholder as a bubble).
            let items = ((try? c.decode([LossyPeerItem].self, forKey: .items)) ?? []).compactMap(\.value)
            guard !items.isEmpty else {
                self = .injectedContext(kind: "other", title: "", text: "", truncated: false)
                return
            }
            let omitted = (try? c.decodeIfPresent(Int.self, forKey: .omitted)) ?? 0
            self = .peerMessage(items: items, omitted: max(0, omitted))
        case "injected_context":
            self = .injectedContext(
                kind: (try? c.decodeIfPresent(String.self, forKey: .kind)) ?? "other",
                title: (try? c.decodeIfPresent(String.self, forKey: .title)) ?? "",
                text: (try? c.decodeIfPresent(String.self, forKey: .text)) ?? "",
                truncated: (try? c.decodeIfPresent(Bool.self, forKey: .truncated)) ?? false)
        case "local_command":
            // Missing optional fields default; a missing `command` throws, so the turn falls back
            // to the plain bubble of its `user_input`.
            self = .localCommand(
                command: try c.decode(String.self, forKey: .command),
                args: (try? c.decodeIfPresent(String.self, forKey: .args)) ?? "",
                output: (try? c.decodeIfPresent(String.self, forKey: .output)) ?? "",
                stream: (try? c.decodeIfPresent(String.self, forKey: .stream)) ?? "stdout",
                truncated: (try? c.decodeIfPresent(Bool.self, forKey: .truncated)) ?? false,
                // Absent or malformed means no compaction detail, never a failed turn.
                compact: (try? c.decodeIfPresent(CompactInfoWire.self, forKey: .compact)) ?? nil)
        case let other:
            throw DecodingError.dataCorruptedError(forKey: .type, in: c,
                debugDescription: "unknown TurnOrigin type: \(other)")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: K.self)
        switch self {
        case .terminalDelivery(let items):
            try c.encode("terminal_delivery", forKey: .type)
            try c.encode(items, forKey: .items)
        case .terminalFollowNotice(let items):
            try c.encode("terminal_follow_notice", forKey: .type)
            try c.encode(items, forKey: .items)
        case .motherJobNotice(let items):
            try c.encode("mother_job_notice", forKey: .type)
            try c.encode(items, forKey: .items)
        case .taskWake(let items, let omitted):
            try c.encode("task_wake", forKey: .type)
            try c.encode(items, forKey: .items)
            if omitted > 0 { try c.encode(omitted, forKey: .omitted) }
        case .peerMessage(let items, let omitted):
            try c.encode("peer_message", forKey: .type)
            try c.encode(items, forKey: .items)
            if omitted > 0 { try c.encode(omitted, forKey: .omitted) }
        case .injectedContext(let kind, let title, let text, let truncated):
            try c.encode("injected_context", forKey: .type)
            try c.encode(kind, forKey: .kind)
            try c.encode(title, forKey: .title)
            try c.encode(text, forKey: .text)
            if truncated { try c.encode(true, forKey: .truncated) }
        case .localCommand(let command, let args, let output, let stream, let truncated, let compact):
            try c.encode("local_command", forKey: .type)
            try c.encode(command, forKey: .command)
            try c.encode(args, forKey: .args)
            try c.encode(output, forKey: .output)
            try c.encode(stream, forKey: .stream)
            if truncated { try c.encode(true, forKey: .truncated) }
            if let compact { try c.encode(compact, forKey: .compact) }
        }
    }

    /// The terminal items of a terminal origin; empty for a Mother job notice.
    public var items: [TerminalOriginItem] {
        switch self {
        case .terminalDelivery(let items), .terminalFollowNotice(let items): return items
        case .motherJobNotice, .taskWake, .peerMessage, .injectedContext, .localCommand: return []
        }
    }

    /// Events the daemon dropped past its cap; 0 for any other origin.
    public var taskWakeOmitted: Int {
        if case .taskWake(_, let omitted) = self { return omitted }
        return 0
    }

    /// The events of a task wake; empty for any other origin.
    public var taskWakeItems: [TaskWakeItemWire] {
        if case .taskWake(let items, _) = self { return items }
        return []
    }

    /// The jobs of a Mother job notice; empty for a terminal origin.
    public var motherNoticeItems: [MotherNoticeItemWire] {
        if case .motherJobNotice(let items) = self { return items }
        return []
    }

    private struct LossyPeerItem: Decodable {
        let value: PeerMessageItemWire?
        init(from decoder: Decoder) throws { value = try? PeerMessageItemWire(from: decoder) }
    }

    private struct LossyWakeItem: Decodable {
        let value: TaskWakeItemWire?
        init(from decoder: Decoder) throws { value = try? TaskWakeItemWire(from: decoder) }
    }

    private struct LossyItem: Decodable {
        let value: MotherNoticeItemWire?
        init(from decoder: Decoder) throws { value = try? MotherNoticeItemWire(from: decoder) }
    }
}

/// One element of a terminal delivery message: a `<nostromo-terminal-output>` (kind `lines`,
/// `screen` or `selection`) or a `<nostromo-terminal-follow/>` notice (kind `notice`, with
/// `event` and maybe `reason`). Mirrors `DeliveryItem` / `NoticeItem` in Rust; a count the wire
/// omits is 0.
public struct TerminalOriginItem: Codable, Equatable {
    public let terminalId:  String
    public let pane:        String
    public let kind:        String
    public let lines:       Int
    public let omitted:     Int
    public let redactions:  Int
    public let event:       String?
    public let reason:      String?

    public static let noticeKind = "notice"

    public var isNotice: Bool { kind == Self.noticeKind }

    public init(terminalId: String, pane: String, kind: String, lines: Int = 0, omitted: Int = 0,
                redactions: Int = 0, event: String? = nil, reason: String? = nil) {
        self.terminalId = terminalId
        self.pane = pane
        self.kind = kind
        self.lines = lines
        self.omitted = omitted
        self.redactions = redactions
        self.event = event
        self.reason = reason
    }

    enum CodingKeys: String, CodingKey {
        case terminalId = "terminal_id"
        case pane, kind, lines, omitted, redactions, event, reason
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let event = try c.decodeIfPresent(String.self, forKey: .event)
        self.init(terminalId: try c.decodeIfPresent(String.self, forKey: .terminalId) ?? "",
                  pane: try c.decodeIfPresent(String.self, forKey: .pane) ?? "",
                  // A follow notice's item has an `event` and no `kind`; an output element's
                  // kind defaults to `lines`, as the daemon reads it.
                  kind: try c.decodeIfPresent(String.self, forKey: .kind) ?? (event == nil ? "lines" : Self.noticeKind),
                  lines: try c.decodeIfPresent(Int.self, forKey: .lines) ?? 0,
                  omitted: try c.decodeIfPresent(Int.self, forKey: .omitted) ?? 0,
                  redactions: try c.decodeIfPresent(Int.self, forKey: .redactions) ?? 0,
                  event: event,
                  reason: try c.decodeIfPresent(String.self, forKey: .reason))
    }

    fileprivate var asNotice: TerminalOriginItem {
        TerminalOriginItem(terminalId: terminalId, pane: pane, kind: Self.noticeKind,
                           event: event, reason: reason)
    }
}

public struct DaemonAskOption: Codable, Equatable {
    public let label:       String
    public let description: String
}

/// The optional identity, time and subagent facts a daemon attaches to a tool
/// call or tool result (`stream_json::TurnBlock::ToolCall` / `ToolResult`).
/// Every field is absent from an older daemon's wire, so every field is optional.
public struct DaemonToolMeta: Equatable {
    /// The CLI's `tool_use.id` (a call), or the id of the call a result answers.
    public var toolUseId: String?
    /// The Agent/Task call a subagent's block came from; `"?"` when the daemon
    /// knew it was a subagent's but not whose.
    public var parentToolUseId: String?
    /// The file a file tool works on (calls only).
    public var target: String?
    /// When the call was made, or the result arrived. Absent when unknown.
    public var ts: Date?

    public init(toolUseId: String? = nil, parentToolUseId: String? = nil, target: String? = nil, ts: Date? = nil) {
        self.toolUseId = toolUseId
        self.parentToolUseId = parentToolUseId
        self.target = target
        self.ts = ts
    }

    public static let none = DaemonToolMeta()
}

/// Parses the daemon's RFC 3339 timestamps (`chrono`, with or without a
/// fractional part). An unparseable value is `nil`, never a decode failure: a
/// time is decoration and must not cost a client the whole turn.
enum DaemonTimestamp {
    /// The fractional OUTPUT formatter: a one-time static (allow-listed by the ISO-8601 policy test).
    /// Parsing goes through `ISO8601Timestamp`, which caches.
    private static let fractional: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()

    static func format(_ date: Date) -> String { fractional.string(from: date) }

    static func parse(_ raw: String?) -> Date? {
        guard let raw else { return nil }
        return ISO8601Timestamp.parse(raw)
    }
}

/// Mirrors `stream_json::TurnBlock` — tagged by `kind`.
public enum DaemonTurnBlock: Codable, Equatable {
    /// `parentToolUseId`: the Agent/Task call a subagent said this under.
    case text(String, parentToolUseId: String? = nil)
    case toolCall(toolName: String, inputSummary: String, inputFull: String, meta: DaemonToolMeta = .none)
    /// `content` is empty for a quiet success (the daemon keeps those so a client can tell a finished call from a running one).
    case toolResult(content: String, isError: Bool, meta: DaemonToolMeta = .none)
    /// `interrupted`: the operator pressed Stop — the CLI reports that as an error result, which clients render as "Interrupted", not a failure.
    case resultSummary(durationMs: Int, costUsd: Double, isError: Bool, interrupted: Bool = false)
    case errorMessage(String)
    /// `toolUseId`: the `AskUserQuestion` call's id; nil for a `CONFIRM:` card and from a daemon that predates the field (the card stays interactive).
    case askQuestion(question: String, header: String, options: [DaemonAskOption], multiSelect: Bool, toolUseId: String? = nil)
    /// A daemon-authored transcript marker ("Model changed to Opus (from
    /// Sonnet) by you."): not a message, never sent to the agent. `kind` is the
    /// raw `note_kind` (`model_changed`, `model_pending`, `model_failed`, ...).
    case note(kind: String, text: String, ts: String?)

    private enum K: String, CodingKey {
        case kind
        case noteKind     = "note_kind"
        case ts
        case text
        case toolName     = "tool_name"
        case inputSummary = "input_summary"
        case inputFull    = "input_full"
        case toolUseId    = "tool_use_id"
        case parentToolUseId = "parent_tool_use_id"
        case target
        case content
        case isError      = "is_error"
        case interrupted
        case durationMs   = "duration_ms"
        case costUsd      = "cost_usd"
        case message
        case question, header, options
        case multiSelect  = "multi_select"
    }

    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: K.self)
        switch try c.decode(String.self, forKey: .kind) {
        case "text":
            self = .text(try c.decode(String.self, forKey: .text),
                         parentToolUseId: try c.decodeIfPresent(String.self, forKey: .parentToolUseId))
        case "tool_call":
            self = .toolCall(
                toolName:     try c.decode(String.self, forKey: .toolName),
                inputSummary: try c.decode(String.self, forKey: .inputSummary),
                inputFull:    try c.decode(String.self, forKey: .inputFull),
                meta:         try Self.decodeMeta(c)
            )
        case "tool_result":
            self = .toolResult(
                content: try c.decode(String.self, forKey: .content),
                isError: try c.decode(Bool.self,   forKey: .isError),
                meta:    try Self.decodeMeta(c)
            )
        case "result_summary":
            self = .resultSummary(
                durationMs: try c.decode(Int.self,    forKey: .durationMs),
                costUsd:    try c.decode(Double.self, forKey: .costUsd),
                isError:    try c.decode(Bool.self,   forKey: .isError),
                interrupted: try c.decodeIfPresent(Bool.self, forKey: .interrupted) ?? false
            )
        case "error_message":
            self = .errorMessage(try c.decode(String.self, forKey: .message))
        case "ask_question":
            self = .askQuestion(
                question:    try c.decode(String.self,           forKey: .question),
                header:      try c.decode(String.self,           forKey: .header),
                options:     try c.decode([DaemonAskOption].self, forKey: .options),
                multiSelect: try c.decode(Bool.self,             forKey: .multiSelect),
                toolUseId:   try c.decodeIfPresent(String.self,  forKey: .toolUseId)
            )
        case "note":
            // `note_kind`, not `kind`: `kind` is this enum's own tag.
            self = .note(
                kind: try c.decodeIfPresent(String.self, forKey: .noteKind) ?? "",
                text: try c.decode(String.self, forKey: .text),
                ts:   try c.decodeIfPresent(String.self, forKey: .ts)
            )
        case let other:
            throw DecodingError.dataCorruptedError(forKey: .kind, in: c,
                debugDescription: "unknown TurnBlock kind: \(other)")
        }
    }
}

extension DaemonTurnBlock {
    /// Writes the same wire shape `init(from:)` reads, so a cached turn decodes back to itself.
    public func encode(to e: Encoder) throws {
        var c = e.container(keyedBy: K.self)
        func meta(_ m: DaemonToolMeta) throws {
            try c.encodeIfPresent(m.toolUseId, forKey: .toolUseId)
            try c.encodeIfPresent(m.parentToolUseId, forKey: .parentToolUseId)
            try c.encodeIfPresent(m.target, forKey: .target)
            if let ts = m.ts {
                try c.encode(DaemonTimestamp.format(ts), forKey: .ts)
            }
        }
        switch self {
        case .text(let text, let parent):
            try c.encode("text", forKey: .kind)
            try c.encode(text, forKey: .text)
            try c.encodeIfPresent(parent, forKey: .parentToolUseId)
        case .toolCall(let name, let summary, let full, let m):
            try c.encode("tool_call", forKey: .kind)
            try c.encode(name, forKey: .toolName)
            try c.encode(summary, forKey: .inputSummary)
            try c.encode(full, forKey: .inputFull)
            try meta(m)
        case .toolResult(let content, let isError, let m):
            try c.encode("tool_result", forKey: .kind)
            try c.encode(content, forKey: .content)
            try c.encode(isError, forKey: .isError)
            try meta(m)
        case .resultSummary(let ms, let cost, let isError, let interrupted):
            try c.encode("result_summary", forKey: .kind)
            try c.encode(ms, forKey: .durationMs)
            try c.encode(cost, forKey: .costUsd)
            try c.encode(isError, forKey: .isError)
            try c.encode(interrupted, forKey: .interrupted)
        case .errorMessage(let message):
            try c.encode("error_message", forKey: .kind)
            try c.encode(message, forKey: .message)
        case .askQuestion(let question, let header, let options, let multi, let id):
            try c.encode("ask_question", forKey: .kind)
            try c.encode(question, forKey: .question)
            try c.encode(header, forKey: .header)
            try c.encode(options, forKey: .options)
            try c.encode(multi, forKey: .multiSelect)
            try c.encodeIfPresent(id, forKey: .toolUseId)
        case .note(let kind, let text, let ts):
            try c.encode("note", forKey: .kind)
            try c.encode(kind, forKey: .noteKind)
            try c.encode(text, forKey: .text)
            try c.encodeIfPresent(ts, forKey: .ts)
        }
    }

    private static func decodeMeta(_ c: KeyedDecodingContainer<K>) throws -> DaemonToolMeta {
        DaemonToolMeta(
            toolUseId:       try c.decodeIfPresent(String.self, forKey: .toolUseId),
            parentToolUseId: try c.decodeIfPresent(String.self, forKey: .parentToolUseId),
            target:          try c.decodeIfPresent(String.self, forKey: .target),
            ts:              DaemonTimestamp.parse(try c.decodeIfPresent(String.self, forKey: .ts))
        )
    }
}

public struct DaemonResultSummary: Decodable {
    public let durationMs: Int
    public let costUsd:    Double
    public let isError:    Bool
    /// See `DaemonTurnBlock.resultSummary`'s `interrupted`. Absent from older daemons → `nil`.
    public let interrupted: Bool?

    enum CodingKeys: String, CodingKey {
        case durationMs = "duration_ms"
        case costUsd    = "cost_usd"
        case isError    = "is_error"
        case interrupted
    }
}

/// Mirrors `stream_json::TurnDelta` — tagged by `delta`.
public enum DaemonTurnDelta: Decodable {
    case turnStarted(DaemonTurn)
    case blockAppended(turnId: String, block: DaemonTurnBlock)
    case turnCompleted(turnId: String, summary: DaemonResultSummary)
    case turnErrored(turnId: String, message: String)
    /// A `note` block was added after turn `turnId`; `nil` means the session
    /// has no turn yet.
    case note(turnId: String?, block: DaemonTurnBlock)

    private enum K: String, CodingKey {
        case delta
        case turn
        case turnId  = "turn_id"
        case block
        case summary
        case message
    }

    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: K.self)
        switch try c.decode(String.self, forKey: .delta) {
        case "turn_started":
            self = .turnStarted(try c.decode(DaemonTurn.self, forKey: .turn))
        case "block_appended":
            self = .blockAppended(
                turnId: try c.decode(String.self,            forKey: .turnId),
                block:  try c.decode(DaemonTurnBlock.self,   forKey: .block)
            )
        case "turn_completed":
            self = .turnCompleted(
                turnId:  try c.decode(String.self,               forKey: .turnId),
                summary: try c.decode(DaemonResultSummary.self,  forKey: .summary)
            )
        case "turn_errored":
            self = .turnErrored(
                turnId:  try c.decode(String.self, forKey: .turnId),
                message: try c.decode(String.self, forKey: .message)
            )
        case "note":
            self = .note(
                turnId: try c.decodeIfPresent(String.self, forKey: .turnId),
                block:  try c.decode(DaemonTurnBlock.self, forKey: .block)
            )
        case let other:
            throw DecodingError.dataCorruptedError(forKey: .delta, in: c,
                debugDescription: "unknown TurnDelta: \(other)")
        }
    }
}

// MARK: - Decoder helper (JSON date strategy)

/// JSON decoder configured with a custom date strategy that accepts both
/// `2026-05-30T09:30:56Z` and `2026-05-30T09:30:56.510874Z` (with fractional
/// seconds).  Swift's built-in `.iso8601` strategy rejects fractional seconds.
public extension JSONDecoder {
    static var nostromo: JSONDecoder {
        let d = JSONDecoder()
        d.dateDecodingStrategy = .custom { decoder in
            let c   = try decoder.singleValueContainer()
            let str = try c.decode(String.self)
            if let date = ISO8601Timestamp.parse(str) { return date }
            throw DecodingError.dataCorruptedError(in: c,
                debugDescription: "Cannot parse date: \(str)")
        }
        return d
    }
}

// MARK: - ServerMsg decoding

extension ServerMsg {
    // Private helpers for decoding the response-wrapper structs below.
    private struct WithheldWrapper: Decodable { let topics: [String]; let reason: String }
    private struct SessionListRespWrapper:   Decodable { let sessions: [SessionInfo] }
    private struct SessionSpawnedWrapper:    Decodable { let tag: String; let session_id: String? }
    private struct SessionStateWrapper:      Decodable { let tag: String; let state: SessionState }
    private struct SessionBridgeWrapper:     Decodable { let tag: String; let connected: Bool }
    private struct SessionDownWrapper:       Decodable { let tag: String; let reason: StopReason }
    private struct SessionSummaryWrapper:    Decodable { let tag: String; let summary: String }
    private struct SessionTurnsWrapper:      Decodable { let tag: String; let turns: [DaemonTurn] }
    private struct SessionTurnDeltaWrapper:  Decodable { let tag: String; let delta: DaemonTurnDelta }
    private struct SessionTurnOriginWrapper: Decodable {
        let tag: String; let turnId: String; let origin: TurnOriginWire
        enum CodingKeys: String, CodingKey { case tag, turnId = "turn_id", origin }
    }
    private struct SessionAttachRefusedWrapper: Decodable {
        let tag: String; let reason: AttachRefusalReason; let kept: AttachKept?
        private enum CodingKeys: String, CodingKey { case tag, reason, kept }
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            tag = try c.decode(String.self, forKey: .tag)
            reason = try c.decode(AttachRefusalReason.self, forKey: .reason)
            // A malformed `kept` costs only the extra sentence, never the refusal itself.
            kept = try? c.decodeIfPresent(AttachKept.self, forKey: .kept)
        }
    }
    private struct SessionPermWrapper:       Decodable { let tag: String; let request_id: String; let tool: String }
    private struct SessionExitedWrapper:     Decodable { let tag: String; let exit_code: Int? }
    private struct FocusListWrapper:         Decodable { let focuses: [FocusMeta] }
    private struct MotherJobsWrapper:        Decodable { let jobs: [MotherJob] }
    private struct PerriStateWrapper: Decodable {
        let tag: String
        let queue: [PrQueueItem]
        let current: PrSnapshot?
        let queueHidden: [PrQueueItem]
        let curation: PerriQueueCuration?
        enum CodingKeys: String, CodingKey { case tag, queue, current, curation, queueHidden = "queue_hidden" }
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            tag = try c.decode(String.self, forKey: .tag)
            queue = try c.decode([PrQueueItem].self, forKey: .queue)
            current = try? c.decode(PrSnapshot.self, forKey: .current)
            queueHidden = (try? c.decode([PrQueueItem].self, forKey: .queueHidden)) ?? []
            curation = try? c.decode(PerriQueueCuration.self, forKey: .curation)
        }
    }
    private struct FredStateWrapper:         Decodable {
        let mailbox: MailboxSnapshot; let calendar: CalendarSnapshot
        let needs_you: FredNeedsYouSnapshot?; let sources: [FredSourceStatus]?
    }
    private struct TeriStateWrapper:         Decodable { let todos: TeriTodosSnapshot }
    private struct FocusLayoutWrapper:       Decodable { let tag: String; let tree: PaneTree; let focused_pane: String? }
    private struct PaneContentWrapper:       Decodable { let tag: String; let pane_id: String; let content: PaneContentWire; let freshness: PaneFreshness?; let address: PaneAddress? }
    private struct DecisionRequestWrapper:   Decodable {
        let tag: String
        let request_id: String
        let prompt: String
        let detail: String?
        let choices: [DecisionChoice]
        let context_pane_id: String?
        let deadlineMs: UInt64?
        let youMayAnswer: Bool
        let staysOnHost: DecisionStaysOnHost?

        private enum Keys: String, CodingKey {
            case tag, request_id, prompt, detail, choices, context_pane_id, deadline, you_may_answer, stays_on_host
        }

        /// The new fields are read leniently: a value of an unexpected type costs the feature (no answer
        /// from this phone), never the frame.
        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: Keys.self)
            tag = try c.decode(String.self, forKey: .tag)
            request_id = try c.decode(String.self, forKey: .request_id)
            prompt = try c.decode(String.self, forKey: .prompt)
            detail = try c.decodeIfPresent(String.self, forKey: .detail)
            choices = try c.decode([DecisionChoice].self, forKey: .choices)
            context_pane_id = try c.decodeIfPresent(String.self, forKey: .context_pane_id)
            youMayAnswer = ((try? c.decodeIfPresent(Bool.self, forKey: .you_may_answer)) ?? nil) ?? false
            var stays: DecisionStaysOnHost?
            if c.contains(.stays_on_host), (try? c.decodeNil(forKey: .stays_on_host)) != true {
                stays = ((try? c.decode(String.self, forKey: .stays_on_host)).map(DecisionStaysOnHost.init(wire:))) ?? .unknown
            }
            var deadline: UInt64?
            if c.contains(.deadline), (try? c.decodeNil(forKey: .deadline)) != true {
                if let text = try? c.decode(String.self, forKey: .deadline),
                   let ms = DecisionCardDigest.deadlineMs(fromWire: text) {
                    deadline = ms
                } else {
                    // Present and unreadable: the card cannot be hashed, so it cannot be answered here.
                    stays = stays ?? .unknown
                }
            }
            deadlineMs = deadline
            staysOnHost = stays
        }
    }
    private struct FocusCreatedWrapper: Decodable { let meta: FocusCreatedMeta }
    private struct DecisionResolvedWrapper:  Decodable {
        let tag: String
        let request_id: String
        let resolution: String
        let choice_id: String?
        let byDevice: String?

        private enum Keys: String, CodingKey { case tag, request_id, resolution, choice_id, by_device }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: Keys.self)
            tag = try c.decode(String.self, forKey: .tag)
            request_id = try c.decode(String.self, forKey: .request_id)
            resolution = try c.decode(String.self, forKey: .resolution)
            choice_id = try c.decodeIfPresent(String.self, forKey: .choice_id)
            byDevice = ((try? c.decodeIfPresent(String.self, forKey: .by_device)) ?? nil)
        }
    }
    private struct ActivitySnapshotWrapper:  Decodable { let tag: String; let streams: [ActivityStreamWire] }
    private struct ActivityHealthWrapper:    Decodable {
        let ingesting: Bool
        let reason: String?
        let last_event_at: Date?
        let hook_installed: Bool
    }

    private struct ModelRequestResultWrapper: Decodable {
        let request_id: String
        let status: ModelRequestStatusWire
        let code: String?
        let message: String?
        let warning: String?
    }

    /// Decode a raw JSON frame from the daemon.
    /// Unknown message types decode to `.unknown` rather than throwing.
    public static func decode(from data: Data) -> ServerMsg {
        guard
            let json  = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
            let type_ = json["type"] as? String
        else { return .unknown }

        let dec = JSONDecoder.nostromo

        if let pairing = decodePairingFrame(type_: type_, data: data) { return pairing }
        if let push = decodePushFrame(type_: type_, data: data) { return push }
        if let act = decodeActFrame(type_: type_, data: data) { return act }
        if let newSession = decodeNewSessionFrame(type_: type_, data: data) { return newSession }

        switch type_ {
        case "client_diagnostics_result":
            if let m = try? dec.decode(ClientDiagnosticsResultWrapper.self, from: data) {
                return .clientDiagnosticsResult(seq: m.seq, outcome: DiagReportOutcome(wire: m.outcome))
            }

        case "welcome":
            return .welcome(
                protocolVersion: json["protocol_version"] as? Int ?? 0,
                daemonPid:       json["daemon_pid"]       as? Int ?? 0,
                enabledAgents:   EnabledAgents(wireValue: json["enabled_agents"])
            )

        case "pong":
            return .pong

        case "error":
            return .error(json["message"] as? String ?? "unknown error")

        case "session_list_resp":
            if let m = try? dec.decode(SessionListRespWrapper.self, from: data) {
                return .sessionListResp(m.sessions)
            }

        case "session_spawned":
            if let m = try? dec.decode(SessionSpawnedWrapper.self, from: data) {
                return .sessionSpawned(tag: m.tag, sessionId: m.session_id)
            }

        case "session_state":
            if let m = try? dec.decode(SessionStateWrapper.self, from: data) {
                return .sessionState(tag: m.tag, state: m.state)
            }

        case "session_bridge":
            if let m = try? dec.decode(SessionBridgeWrapper.self, from: data) {
                return .sessionBridge(tag: m.tag, connected: m.connected)
            }

        case "session_down":
            if let m = try? dec.decode(SessionDownWrapper.self, from: data) {
                return .sessionDown(tag: m.tag, reason: m.reason)
            }

        case "session_summary_update":
            if let m = try? dec.decode(SessionSummaryWrapper.self, from: data) {
                return .sessionSummaryUpdate(tag: m.tag, summary: m.summary)
            }

        case "session_turns":
            if let m = try? dec.decode(SessionTurnsWrapper.self, from: data) {
                return .sessionTurns(tag: m.tag, turns: m.turns)
            }

        case "session_turn_delta":
            if let m = try? dec.decode(SessionTurnDeltaWrapper.self, from: data) {
                return .sessionTurnDelta(tag: m.tag, delta: m.delta)
            }

        case "session_attach_refused":
            if let m = try? dec.decode(SessionAttachRefusedWrapper.self, from: data) {
                return .sessionAttachRefused(tag: m.tag, reason: m.reason, kept: m.kept)
            }

        case "session_turn_origin":
            if let m = try? dec.decode(SessionTurnOriginWrapper.self, from: data) {
                return .sessionTurnOrigin(tag: m.tag, turnId: m.turnId, origin: m.origin)
            }

        case "session_permission_request":
            if let m = try? dec.decode(SessionPermWrapper.self, from: data) {
                return .sessionPermissionRequest(tag: m.tag, requestId: m.request_id, tool: m.tool)
            }

        case "session_exited":
            if let m = try? dec.decode(SessionExitedWrapper.self, from: data) {
                return .sessionExited(tag: m.tag, exitCode: m.exit_code)
            }

        case "focus_list_resp":
            if let m = try? dec.decode(FocusListWrapper.self, from: data) {
                return .focusListResp(m.focuses)
            }

        case "focus_registry_updated":
            if let m = try? dec.decode(FocusListWrapper.self, from: data) {
                return .focusRegistryUpdated(m.focuses)
            }

        case "mother_jobs":
            if let m = try? dec.decode(MotherJobsWrapper.self, from: data) {
                return .motherJobs(m.jobs)
            }

        case "mother_peek":
            if let snap = try? dec.decode(MotherPeekSnapshot.self, from: data) {
                return .motherPeek(snap)
            }

        case "perri_state":
            if let m = try? dec.decode(PerriStateWrapper.self, from: data) {
                return .perriState(tag: m.tag, queue: m.queue, current: m.current,
                                   queueHidden: m.queueHidden, curation: m.curation)
            }

        case "fred_state":
            if let m = try? dec.decode(FredStateWrapper.self, from: data) {
                return .fredState(mailbox: m.mailbox, calendar: m.calendar, needsYou: m.needs_you, sources: m.sources)
            }

        case "slack_state":
            if let m = try? dec.decode(SlackState.self, from: data) { return .slackState(m) }

        case "slack_conversation":
            if let m = try? dec.decode(SlackConversationFrame.self, from: data) { return .slackConversation(m) }

        case "slack_result":
            if let m = try? dec.decode(SlackResult.self, from: data) { return .slackResult(m) }

        case "fred_archive_result":
            if let m = try? dec.decode(FredArchiveResult.self, from: data) { return .fredArchiveResult(m) }

        case "withheld":
            if let m = try? dec.decode(WithheldWrapper.self, from: data) {
                return .withheld(topics: m.topics, reason: m.reason)
            }

        case "teri_state":
            if let m = try? dec.decode(TeriStateWrapper.self, from: data) {
                return .teriState(m.todos)
            }

        case "focus_layout":
            if let m = try? dec.decode(FocusLayoutWrapper.self, from: data) {
                return .focusLayout(tag: m.tag, tree: m.tree, focusedPane: m.focused_pane)
            }

        case "pane_content":
            if let m = try? dec.decode(PaneContentWrapper.self, from: data) {
                return .paneContent(tag: m.tag, paneId: m.pane_id, content: m.content, freshness: m.freshness, address: m.address)
            }

        case "focus_created":
            if let m = try? dec.decode(FocusCreatedWrapper.self, from: data) {
                return .focusCreated(meta: m.meta)
            }

        case "decision_request":
            if let m = try? dec.decode(DecisionRequestWrapper.self, from: data) {
                return .decisionRequest(tag: m.tag, requestId: m.request_id, prompt: m.prompt,
                                        detail: m.detail, choices: m.choices,
                                        contextPaneId: m.context_pane_id, deadlineMs: m.deadlineMs,
                                        youMayAnswer: m.youMayAnswer, staysOnHost: m.staysOnHost)
            }

        case "decision_resolved":
            if let m = try? dec.decode(DecisionResolvedWrapper.self, from: data) {
                return .decisionResolved(tag: m.tag, requestId: m.request_id,
                                         resolution: m.resolution, choiceId: m.choice_id,
                                         byDevice: m.byDevice)
            }

        case "activity":
            if let ev = try? dec.decode(ActivityEvent.self, from: data) {
                return .activity(ev)
            }

        case "activity_snapshot":
            if let m = try? dec.decode(ActivitySnapshotWrapper.self, from: data) {
                return .activitySnapshot(tag: m.tag, streams: m.streams)
            }

        case "activity_health":
            if let m = try? dec.decode(ActivityHealthWrapper.self, from: data) {
                return .activityHealth(
                    ingesting: m.ingesting,
                    reason: m.reason,
                    lastEventAt: m.last_event_at,
                    hookInstalled: m.hook_installed
                )
            }

        case "model_catalog":
            if let m = try? dec.decode(ModelCatalogFrame.self, from: data) {
                return .modelCatalog(families: m.families, stale: m.stale, fetchedAt: m.fetchedAt)
            }

        case "session_model_state":
            if let m = try? dec.decode(SessionModelStateWire.self, from: data) {
                return .sessionModelState(m)
            }

        case "model_defaults":
            if let m = try? dec.decode(ModelDefaultsFrame.self, from: data) {
                return .modelDefaults(defaults: m.defaults, declared: m.declared)
            }

        case "model_request_result":
            if let m = try? dec.decode(ModelRequestResultWrapper.self, from: data) {
                return .modelRequestResult(requestId: m.request_id, status: m.status,
                                           code: m.code, message: m.message, warning: m.warning)
            }

        case "session_tasks":
            if let m = try? dec.decode(SessionTasksWire.self, from: data) {
                return .sessionTasks(m)
            }

        case "session_task_detail":
            if let m = try? dec.decode(SessionTaskDetailWire.self, from: data) {
                return .sessionTaskDetail(m)
            }

        case "session_task_stop_result":
            if let m = try? dec.decode(SessionTaskStopResultWire.self, from: data) {
                return .sessionTaskStopResult(m)
            }

        case "session_mcp_result":
            if let m = try? dec.decode(SessionMcpResultWire.self, from: data) {
                return .sessionMcpResult(m)
            }

        case "session_task_output_result":
            if let m = try? dec.decode(SessionTaskOutputResultWire.self, from: data) {
                return .sessionTaskOutputResult(m)
            }

        case "session_commands":
            if let m = try? dec.decode(SessionCommandsWire.self, from: data) {
                return .sessionCommands(m)
            }

        case "changes_device_state":
            if let state = try? dec.decode(ChangesDeviceState.self, from: data) {
                return .changesDeviceState(state)
            }

        case "authored_prs":
            if let m = try? dec.decode(AuthoredPrsFrame.self, from: data) {
                return .authoredPrs(m.snapshot)
            }

        case "tracker_board":
            if let m = try? dec.decode(TrackerBoardFrameWire.self, from: data) {
                return .trackerBoard(m)
            }

        case "tracker_summary":
            if let m = try? dec.decode(TrackerSummaryFrameWire.self, from: data) {
                return .trackerSummary(m)
            }

        case "tracker_edit_result":
            if let m = try? dec.decode(TrackerEditResultWire.self, from: data) {
                return .trackerEditResult(m)
            }

        default:
            break
        }

        return .unknown
    }
}

/// What a `/compact` did, as the daemon reports it on the record's origin. Every field is optional on
/// the wire: a number that is missing or not a number reads as nil, so one odd field never costs the record.
public struct CompactInfoWire: Codable, Equatable {
    public var preTokens: Int?
    public var postTokens: Int?
    public var failed: Bool
    public var error: String?

    public init(preTokens: Int? = nil, postTokens: Int? = nil, failed: Bool = false, error: String? = nil) {
        self.preTokens = preTokens
        self.postTokens = postTokens
        self.failed = failed
        self.error = error
    }

    private enum K: String, CodingKey { case preTokens = "pre_tokens", postTokens = "post_tokens", failed, error }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: K.self)
        preTokens = (try? c.decodeIfPresent(Int.self, forKey: .preTokens)) ?? nil
        postTokens = (try? c.decodeIfPresent(Int.self, forKey: .postTokens)) ?? nil
        failed = (try? c.decodeIfPresent(Bool.self, forKey: .failed)) ?? false
        error = (try? c.decodeIfPresent(String.self, forKey: .error)) ?? nil
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: K.self)
        try c.encodeIfPresent(preTokens, forKey: .preTokens)
        try c.encodeIfPresent(postTokens, forKey: .postTokens)
        if failed { try c.encode(true, forKey: .failed) }
        try c.encodeIfPresent(error, forKey: .error)
    }
}
