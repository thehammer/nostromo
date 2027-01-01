// NostromoKit — ActWire.swift
//
// The Act tier's frames as a paired device decodes them (device Act, phase 2): the grant offer,
// the tier, the result of each action, the three frames of a routed attach that tell where a
// question, an approval stall and the focus's device gate stand, and the `sent_from` a turn carries.
// Mirrors `src/ipc/protocol.rs` and `src/ipc/act/mod.rs`; the golden frames in
// `tests/fixtures/hosts/act/` are the ground truth.
//
// Every enum here decodes an unknown value to its own `unknown` case and never fails the frame: a
// newer daemon's word costs the client a feature, not the connection. A client reads an unknown tier
// as "no Act", an unknown question state as "answer it on the host", an unknown refusal as a
// failure it cannot name.

import Foundation

// MARK: - Tier and alert

/// Where a device's Act grant stands (`ActTier`). Unknown is never Act.
public enum ActTier: String, Equatable {
    case watch
    /// A raise is open: the device is still on View until it confirms.
    case pending
    case act
    case unknown

    init(wire: String?) { self = wire.flatMap(ActTier.init(rawValue:)) ?? .unknown }
}

/// Why Act changed under the device (`ActAlert`).
public enum ActAlert: String, Equatable {
    /// Two devices answered one raise: Act was voided.
    case contested
    /// The raise was not confirmed in time.
    case lapsed
    case unknown

    init(wire: String) { self = ActAlert(rawValue: wire) ?? .unknown }
}

/// `device_act_offer`: sign the grant bytes and confirm before `expiresAt`.
public struct DeviceActOfferWire: Equatable {
    public let grantId: String
    public let challenge: String
    public let expiresAt: Date?
}

/// `device_act_state`: the device's own grant. `serverTimeMs` is the primary's clock, the base of
/// `ActClock`.
public struct DeviceActStateWire: Equatable {
    public let tier: ActTier
    public let keyId: String?
    public let hostsAccepted: [String]
    public let serverTimeMs: UInt64
    public let alert: ActAlert?
}

// MARK: - Result of an action

/// `ActState`: where one action stands.
public enum ActResultState: String, Equatable {
    case received
    case queued
    case delivered
    case takenBack = "taken_back"
    case stopped
    case notRunning = "not_running"
    case refused
    case answered
    case answeredElsewhere = "answered_elsewhere"
    case lost
    /// Perri's review was started by this action (`run_id` names the run).
    case runStarted = "run_started"
    /// Perri's review was already running (`run_id` names it).
    case runInProgress = "run_in_progress"
    /// A session was started by this action (`tag` names it).
    case sessionStarted = "session_started"
    /// Status only: the satellite never received this id. The literal wire value `"unknown"`.
    case neverReceived = "unknown"
    /// A state this build does not know. The message stays IN DOUBT: it is not "never received".
    case unrecognized

    init(wire: String) { self = ActResultState(rawValue: wire) ?? .unrecognized }
}

/// `ActRefusal`: why an action was refused (or, with `lost`, why it is in doubt).
public enum ActRefusalReason: String, Equatable {
    case notAct = "not_act"
    case revoked
    case notAccepted = "not_accepted"
    case badProof = "bad_proof"
    case expired
    case clockSkew = "clock_skew"
    case rateLimited = "rate_limited"
    case hostUnreachable = "host_unreachable"
    case egressMetadata = "egress_metadata"
    case focusClosed = "focus_closed"
    case notAnswerable = "not_answerable"
    case tooLong = "too_long"
    case slashCommand = "slash_command"
    case fileMention = "file_mention"
    case stoppedOnHost = "stopped_on_host"
    case sessionEnded = "session_ended"
    case mayHaveReached = "may_have_reached"
    case malformed
    // Pictures in a send.
    case tooManyImages = "too_many_images"
    case imageTooLarge = "image_too_large"
    case imageUnreadable = "image_unreadable"
    // Approval answers (`device_act_approve`).
    case approvalsOff = "approvals_off"
    case requestChanged = "request_changed"
    case timedOut = "timed_out"
    case denyOnly = "deny_only"
    /// Local only (the host never says it): the person left the screen while Face ID was up.
    case screenLeft = "screen_left"
    // Decision answers (`device_act_decide`).
    case decisionsOff = "decisions_off"
    case notPending = "not_pending"
    // Changes to the Perri queue (`device_act_perri_queue`).
    case perriOff = "perri_off"
    case notFound = "not_found"
    case noEffectOnChecks = "no_effect_on_checks"
    // Starting Perri's review and answering her decisions (`device_act_perri_start`, `device_act_perri_decide`).
    case perriUnavailable = "perri_unavailable"
    case decisionChanged = "decision_changed"
    case decisionStale = "decision_stale"
    case notOpen = "not_open"
    // Turning Perri's auto mode on, keeping it on or turning it off (`device_act_perri_auto`, `device_perri_auto_off`).
    case autoUnavailable = "auto_unavailable"
    case scopeChanged = "scope_changed"
    case notConfiguredAtMac = "not_configured_at_mac"
    case kindNotAllowed = "kind_not_allowed"
    // Starting a session (`device_act_session_create`).
    case sessionsOff = "sessions_off"
    case choicesChanged = "choices_changed"
    case startFailed = "start_failed"
    case unknown

    init(wire: String) { self = ActRefusalReason(rawValue: wire) ?? .unknown }
}

/// `device_act_result`. `reason` only with `refused` (and `may_have_reached` with `lost`); `by`
/// and `choice` with `answered` and `answered_elsewhere`; `run_id` with `run_started` and `run_in_progress`;
/// `tag` with `session_started`.
public struct DeviceActResultWire: Equatable {
    public let actionId: String
    public let host: String
    public let state: ActResultState
    public let reason: ActRefusalReason?
    public let atMs: UInt64
    public let serverTimeMs: UInt64
    public let by: String?
    public let choice: String?
    public let runId: String?
    public let tag: String?

    public init(actionId: String, host: String, state: ActResultState, reason: ActRefusalReason? = nil,
                atMs: UInt64 = 0, serverTimeMs: UInt64 = 0, by: String? = nil, choice: String? = nil,
                runId: String? = nil, tag: String? = nil) {
        self.actionId = actionId
        self.host = host
        self.state = state
        self.reason = reason
        self.atMs = atMs
        self.serverTimeMs = serverTimeMs
        self.by = by
        self.choice = choice
        self.runId = runId
        self.tag = tag
    }
}

// MARK: - Pairing a watch through the phone

/// `device_watch_pairing`: a single-use code, locked to a watch, for the phone that asked. `requestId` is
/// the proof's action id. The phone passes the watch only `code` and `expiresAtMs`.
public struct DeviceWatchPairingWire: Equatable {
    public let requestId: String
    public let code: String
    public let expiresAtMs: UInt64
    public let addresses: [String]
    public let port: UInt16
    public let pin: String?
}

/// `PairOutcomeKind`. Unknown words are `.unknown`.
public enum PairOutcome: String, Equatable {
    case paired
    case expired
    case cancelled
    case lockedOut = "locked_out"
    case connectionLost = "connection_lost"
    case failed
    case secured
    case unknown
}

/// `device_pair_outcome`: how a pairing this device issued ended.
public struct DevicePairOutcomeWire: Equatable {
    public let pairingId: String
    public let outcome: PairOutcome
    public let name: String?
    /// The device kind word (`watch`, ...), when the primary names it.
    public let kind: String?
}

// MARK: - Routed attach: questions, stalls, the gate

/// Names one question of a turn: the `AskUserQuestion` call's id (nil for a card without one), the
/// turn, and the block's index.
public struct QuestionKey: Hashable {
    public let toolUseId: String?
    public let turnId: String
    public let blockIndex: Int

    public init(toolUseId: String?, turnId: String, blockIndex: Int) {
        self.toolUseId = toolUseId
        self.turnId = turnId
        self.blockIndex = blockIndex
    }
}

/// Where a question stands (`QuestionState`).
public enum QuestionState: Equatable {
    /// Unanswered. `answerable`: a device may answer it; otherwise it reads "Answer it on <host>".
    case open(answerable: Bool)
    case answered(by: String, choice: String?)
    /// A held question ended without an answer.
    case closed
    /// A state this client does not know: read as "answer it on the host".
    case unknown
}

public struct SessionQuestionStateWire: Equatable {
    public let tag: String
    public let host: String?
    public let key: QuestionKey
    public let state: QuestionState
}

/// Where a tool-permission prompt stands (`StallState`). No verb changes it.
public enum StallState: String, Equatable {
    case waiting
    case approved
    case denied
    case unknown

    init(wire: String) { self = StallState(rawValue: wire) ?? .unknown }
}

public struct SessionApprovalStallWire: Equatable {
    public let tag: String
    public let host: String?
    public let stallId: String
    public let tool: String
    public let target: String
    public let state: StallState
}

/// Whether the attached focus lets this device answer a tool-permission prompt
/// (`session_device_gate.approvals`). Absent (an older daemon) and unknown are both closed.
public enum ApprovalsGate: Equatable {
    case open
    case switchedOff
    case notAccepted
    case focusClosed
    /// Absent or a value this build does not know: never open.
    case unknown

    init(wire: String?) {
        switch wire {
        case "open":         self = .open
        case "switched_off": self = .switchedOff
        case "not_accepted": self = .notAccepted
        case "focus_closed": self = .focusClosed
        default:             self = .unknown
        }
    }
}

/// Why a card can only be denied from a device (`deny_only`). A value this build does not know
/// is `unknown`: Deny only, with neutral words.
public enum ApprovalDenyOnly: Equatable {
    case remoteCommand
    /// Nothing shows a remote command, but the host could not check all of what it runs.
    case uncheckedCommand
    case staysOnHost
    case settingsWrite
    /// A request that names a protected item. The name is `nil` when the host sent none, or one
    /// this build does not know.
    case protectedTarget(ApprovalProtectedName?)
    case hiddenCharacters
    case tooLong
    case secret
    case unknown
    /// This build cannot tell what the host meant (a `deny_only` key that is missing, a tool or
    /// reason kind it does not know): Deny only, in the words of "can't be checked here".
    case cantCheck

    init(wire: String, protectedName: ApprovalProtectedName? = nil) {
        switch wire {
        case "protected_target":   self = .protectedTarget(protectedName)
        case "remote_command":     self = .remoteCommand
        case "unchecked_command":  self = .uncheckedCommand
        case "stays_on_host":      self = .staysOnHost
        case "settings_write":     self = .settingsWrite
        case "hidden_characters":  self = .hiddenCharacters
        case "too_long":           self = .tooLong
        case "secret":             self = .secret
        default:                   self = .unknown
        }
    }
}

/// Which protected item a `protected_target` card names (`protected_name`). A closed set.
public enum ApprovalProtectedName: String, Equatable {
    case claudeJson = "claude_json"
    case claudeFolder = "claude_folder"
    case nostromoFolder = "nostromo_folder"
    case claudeLocalMd = "claude_local_md"
    case claudeMd = "claude_md"
    case agentsMd = "agents_md"
    case mcpJson = "mcp_json"
    case nostromoConfig = "nostromo_config"
}

/// One field of a Bash input beyond `command` and `description` (`timeout`, `run_in_background`).
/// Shown on the card and part of the digest.
public struct ApprovalCardExtra: Decodable, Equatable {
    public let name: String
    public let value: String

    public init(name: String, value: String) {
        self.name = name
        self.value = value
    }
}

/// `session_approval_card.card`: a waiting prompt as a device may answer it.
public struct ApprovalCardWire: Equatable {
    public let cardId: String
    public let stallId: String
    public let nonce: String
    /// The daemon's digest of the card. Only ever compared with the phone's own, never signed.
    public let cardDigest: String
    public let agentName: String
    public let toolName: String
    public let displayName: String
    public let toolKind: String
    public let mcp: ApprovalMcpTool?
    public let display: ApprovalDisplay
    public let textOmitted: Bool
    public let extras: [ApprovalCardExtra]
    public let cwd: String?
    public let reasonKind: String
    public let description: String?
    public let preview: ApprovalPreview?
    public let createdAtMs: UInt64
    public let deadlineAtMs: UInt64
    public let denyOnly: ApprovalDenyOnly?

    public init(cardId: String, stallId: String, nonce: String, cardDigest: String, agentName: String,
                toolName: String, displayName: String, toolKind: String, mcp: ApprovalMcpTool? = nil,
                display: ApprovalDisplay, textOmitted: Bool = false, extras: [ApprovalCardExtra] = [],
                cwd: String?, reasonKind: String = "ask_rule", description: String? = nil,
                preview: ApprovalPreview? = nil, createdAtMs: UInt64, deadlineAtMs: UInt64,
                denyOnly: ApprovalDenyOnly? = nil) {
        self.cardId = cardId
        self.stallId = stallId
        self.nonce = nonce
        self.cardDigest = cardDigest
        self.agentName = agentName
        self.toolName = toolName
        self.displayName = displayName
        self.toolKind = toolKind
        self.mcp = mcp
        self.display = display
        self.textOmitted = textOmitted
        self.extras = extras
        self.cwd = cwd
        self.reasonKind = reasonKind
        self.description = description
        self.preview = preview
        self.createdAtMs = createdAtMs
        self.deadlineAtMs = deadlineAtMs
        self.denyOnly = denyOnly
    }
}

// MARK: - Sent from a device

/// What kind of device sent a message (`DeviceKind`).
public enum SentFromDeviceKind: String, Codable, Equatable {
    case iphone
    case ipad
    case satellite
    case unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = SentFromDeviceKind(rawValue: raw) ?? .unknown
    }
}

/// `Turn.sent_from`: the device a turn's message was sent from.
public struct SentFrom: Codable, Equatable {
    public let deviceName: String
    public let deviceKind: SentFromDeviceKind

    public init(deviceName: String, deviceKind: SentFromDeviceKind) {
        self.deviceName = deviceName
        self.deviceKind = deviceKind
    }

    enum CodingKeys: String, CodingKey {
        case deviceName = "device_name"
        case deviceKind = "device_kind"
    }
}

/// The `note_kind`s a device's action adds to a transcript.
public enum ActNoteKind {
    public static let sentFromDevice = "sent_from_device"
    public static let stoppedFromDevice = "stopped_from_device"
}

// MARK: - Decoding

extension ServerMsg {
    private struct OfferWrapper: Decodable {
        let grant_id: String
        let challenge: String
        let expires_at: String?
    }
    private struct StateWrapper: Decodable {
        let tier: String?
        let key_id: String?
        let hosts_accepted: [String]?
        let server_time_ms: UInt64?
        let alert: String?
    }
    private struct ResultWrapper: Decodable {
        let action_id: String
        let host: String
        let state: String
        let reason: String?
        let at_ms: UInt64?
        let server_time_ms: UInt64?
        let by: String?
        let choice: String?
        let run_id: String?
        let tag: String?
    }
    private struct WatchPairingWrapper: Decodable {
        let request_id: String
        let code: String
        let expires_at_ms: UInt64
        let addresses: [String]?
        let port: UInt16
        let pin: String?
    }
    private struct PairOutcomeWrapper: Decodable {
        let pairing_id: String
        let outcome: String
        let name: String?
        let kind: String?
    }
    private struct QuestionStateWrapper: Decodable {
        let tag: String
        let host: String?
        let tool_use_id: String?
        let turn_id: String
        let block_index: UInt32
        let state: QuestionStateBody

        enum CodingKeys: String, CodingKey { case tag, host, tool_use_id, turn_id, block_index, state }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            tag = try c.decode(String.self, forKey: .tag)
            host = try c.decodeIfPresent(String.self, forKey: .host)
            tool_use_id = try c.decodeIfPresent(String.self, forKey: .tool_use_id)
            turn_id = try c.decode(String.self, forKey: .turn_id)
            // A negative or oversized index fails this frame's decoding; it must not trap later.
            block_index = try c.decode(UInt32.self, forKey: .block_index)
            // A state of a shape this client does not know is `unknown`, not a failed frame.
            state = (try? c.decode(QuestionStateBody.self, forKey: .state)) ?? QuestionStateBody()
        }
    }
    private struct QuestionStateBody: Decodable {
        var kind: String?
        var answerable: Bool?
        var by: String?
        var choice: String?

        init() {}

        enum CodingKeys: String, CodingKey { case kind, answerable, by, choice }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            kind = try? c.decodeIfPresent(String.self, forKey: .kind)
            answerable = try? c.decodeIfPresent(Bool.self, forKey: .answerable)
            by = try? c.decodeIfPresent(String.self, forKey: .by)
            choice = try? c.decodeIfPresent(String.self, forKey: .choice)
        }
    }
    private struct StallWrapper: Decodable {
        let tag: String
        let host: String?
        let stall_id: String
        let tool: String
        let target: String
        let state: String
    }
    private struct GateWrapper: Decodable {
        let tag: String
        let open: Bool
        let approvals: String?
        let images: ImagesWrapper?
    }
    private struct ImagesWrapper: Decodable {
        let max_images: Int
        let max_image_bytes: Int
        let max_total_bytes: Int
        let max_edge_px: Int
    }
    private struct CardFrameWrapper: Decodable {
        let tag: String
        let card: CardBody
    }
    private struct CardBody: Decodable {
        let card_id: String
        let stall_id: String
        let nonce: String
        let card_digest: String
        let agent: ApprovalAgent
        let tool_name: String
        let display_name: String
        let tool_kind: String
        let mcp: ApprovalMcpTool?
        let display: ApprovalDisplay
        let text_omitted: Bool
        let extras: [ApprovalCardExtra]?
        let cwd: String?
        let reason_kind: String?
        let description: String?
        let preview: ApprovalPreview?
        let created_at_ms: UInt64
        let deadline_at_ms: UInt64
        let deny_only: String?
        let protected_name: String?
        /// The key was in the frame at all (the daemon always sends it, null when Allow is possible).
        let has_deny_only: Bool

        enum CodingKeys: String, CodingKey {
            case card_id, stall_id, nonce, card_digest, agent, tool_name, display_name, tool_kind, mcp, display
            case text_omitted, extras, cwd, reason_kind, description, preview, created_at_ms, deadline_at_ms
            case deny_only, protected_name
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            card_id = try c.decode(String.self, forKey: .card_id)
            stall_id = try c.decode(String.self, forKey: .stall_id)
            nonce = try c.decode(String.self, forKey: .nonce)
            card_digest = try c.decode(String.self, forKey: .card_digest)
            agent = try c.decode(ApprovalAgent.self, forKey: .agent)
            tool_name = try c.decode(String.self, forKey: .tool_name)
            display_name = try c.decode(String.self, forKey: .display_name)
            tool_kind = try c.decode(String.self, forKey: .tool_kind)
            mcp = try? c.decodeIfPresent(ApprovalMcpTool.self, forKey: .mcp)
            display = try c.decode(ApprovalDisplay.self, forKey: .display)
            text_omitted = try c.decodeIfPresent(Bool.self, forKey: .text_omitted) ?? false
            extras = try c.decodeIfPresent([ApprovalCardExtra].self, forKey: .extras)
            cwd = try c.decodeIfPresent(String.self, forKey: .cwd)
            reason_kind = try c.decodeIfPresent(String.self, forKey: .reason_kind)
            description = try c.decodeIfPresent(String.self, forKey: .description)
            // A preview this build cannot read costs the preview, not the card.
            preview = try? c.decodeIfPresent(ApprovalPreview.self, forKey: .preview)
            created_at_ms = try c.decode(UInt64.self, forKey: .created_at_ms)
            deadline_at_ms = try c.decode(UInt64.self, forKey: .deadline_at_ms)
            deny_only = try c.decodeIfPresent(String.self, forKey: .deny_only)
            has_deny_only = c.contains(.deny_only)
            // A name of the wrong shape costs the name, not the card.
            protected_name = try? c.decodeIfPresent(String.self, forKey: .protected_name)
        }

        /// Fails closed: a missing `deny_only` key (as against an explicit null), or a `tool_kind` or
        /// `reason_kind` this build does not know, is Deny only.
        var denyOnly: ApprovalDenyOnly? {
            if let why = deny_only {
                let name = protected_name.flatMap(ApprovalProtectedName.init(rawValue:))
                return ApprovalDenyOnly(wire: why, protectedName: name)
            }
            if !has_deny_only { return .cantCheck }
            if !Self.knownToolKinds.contains(tool_kind) { return .cantCheck }
            if let reason = reason_kind, !Self.knownReasonKinds.contains(reason) { return .cantCheck }
            return nil
        }

        static let knownToolKinds: Set<String> = ["bash", "edit", "write", "notebook_edit", "mcp", "other"]
        static let knownReasonKinds: Set<String> = ["ask_rule", "safety_check", "settings_write", "other"]
    }

    /// The Act frames; `nil` for any other type string. A frame of these types that is malformed
    /// is `.unknown`, never a throw.
    static func decodeActFrame(type_: String, data: Data) -> ServerMsg? {
        let dec = JSONDecoder()
        switch type_ {
        case "device_act_offer":
            guard let m = try? dec.decode(OfferWrapper.self, from: data) else { return .unknown }
            return .deviceActOffer(DeviceActOfferWire(
                grantId: m.grant_id, challenge: m.challenge,
                expiresAt: HostInfoWire.parseTimestamp(m.expires_at)))
        case "device_act_state":
            guard let m = try? dec.decode(StateWrapper.self, from: data) else { return .unknown }
            return .deviceActState(DeviceActStateWire(
                tier: ActTier(wire: m.tier), keyId: m.key_id, hostsAccepted: m.hosts_accepted ?? [],
                serverTimeMs: m.server_time_ms ?? 0, alert: m.alert.map(ActAlert.init(wire:))))
        case "device_act_result":
            guard let m = try? dec.decode(ResultWrapper.self, from: data) else { return .unknown }
            return .deviceActResult(DeviceActResultWire(
                actionId: m.action_id, host: m.host, state: ActResultState(wire: m.state),
                reason: m.reason.map(ActRefusalReason.init(wire:)), atMs: m.at_ms ?? 0,
                serverTimeMs: m.server_time_ms ?? 0, by: m.by, choice: m.choice, runId: m.run_id,
                tag: m.tag))
        case "perri_device_state":
            guard let state = try? dec.decode(PerriDeviceState.self, from: data) else { return .unknown }
            return .perriDeviceState(state)
        case "perri_review_text":
            guard let frame = try? dec.decode(PerriDeviceReviewTextFrame.self, from: data) else { return .unknown }
            return .perriReviewText(frame)
        case "perri_auto_status":
            guard let frame = try? dec.decode(PerriDeviceAutoStatusFrame.self, from: data) else { return .unknown }
            return .perriAutoStatus(frame.auto)
        case "device_watch_pairing":
            guard let m = try? dec.decode(WatchPairingWrapper.self, from: data) else { return .unknown }
            return .deviceWatchPairing(DeviceWatchPairingWire(
                requestId: m.request_id, code: m.code, expiresAtMs: m.expires_at_ms,
                addresses: m.addresses ?? [], port: m.port, pin: m.pin))
        case "device_pair_outcome":
            guard let m = try? dec.decode(PairOutcomeWrapper.self, from: data) else { return .unknown }
            return .devicePairOutcome(DevicePairOutcomeWire(
                pairingId: m.pairing_id, outcome: PairOutcome(rawValue: m.outcome) ?? .unknown,
                name: m.name, kind: m.kind))
        case "session_question_state":
            guard let m = try? dec.decode(QuestionStateWrapper.self, from: data) else { return .unknown }
            let state: QuestionState
            switch m.state.kind {
            case "open":
                // Not said to be answerable is not answerable.
                state = .open(answerable: m.state.answerable ?? false)
            case "answered":
                state = .answered(by: m.state.by ?? "", choice: m.state.choice)
            case "closed":
                state = .closed
            default:
                state = .unknown
            }
            return .sessionQuestionState(SessionQuestionStateWire(
                tag: m.tag, host: m.host,
                key: QuestionKey(toolUseId: m.tool_use_id, turnId: m.turn_id, blockIndex: Int(m.block_index)),
                state: state))
        case "session_approval_stall":
            guard let m = try? dec.decode(StallWrapper.self, from: data) else { return .unknown }
            return .sessionApprovalStall(SessionApprovalStallWire(
                tag: m.tag, host: m.host, stallId: m.stall_id, tool: m.tool, target: m.target,
                state: StallState(wire: m.state)))
        case "session_device_gate":
            guard let m = try? dec.decode(GateWrapper.self, from: data) else { return .unknown }
            let images = m.images.map {
                ImageLimitsWire(maxImages: $0.max_images, maxImageBytes: $0.max_image_bytes,
                                maxTotalBytes: $0.max_total_bytes, maxEdgePx: $0.max_edge_px)
            }
            return .sessionDeviceGate(tag: m.tag, open: m.open, approvals: ApprovalsGate(wire: m.approvals),
                                      images: images)
        case "session_approval_card":
            guard let m = try? dec.decode(CardFrameWrapper.self, from: data) else { return .unknown }
            let c = m.card
            return .sessionApprovalCard(tag: m.tag, card: ApprovalCardWire(
                cardId: c.card_id, stallId: c.stall_id, nonce: c.nonce, cardDigest: c.card_digest,
                agentName: c.agent.name, toolName: c.tool_name, displayName: c.display_name,
                toolKind: c.tool_kind, mcp: c.mcp, display: c.display, textOmitted: c.text_omitted,
                extras: c.extras ?? [], cwd: c.cwd, reasonKind: c.reason_kind ?? "other",
                description: c.description, preview: c.preview, createdAtMs: c.created_at_ms,
                deadlineAtMs: c.deadline_at_ms, denyOnly: c.denyOnly))
        default:
            return nil
        }
    }
}
