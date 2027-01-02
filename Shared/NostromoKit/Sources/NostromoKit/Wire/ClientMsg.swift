// NostromoKit — ClientMsg.swift
//
// Outbound messages sent from NostromoKit clients to the daemon.
// Mirrors the Rust `ClientMsg` enum in `src/ipc/protocol.rs`.
// All types are pure value types (Encodable); no import dependencies.

import Foundation
#if canImport(UIKit)
import UIKit
#endif

// MARK: - Hello

/// First message sent on every new connection.
struct ClientHello: Encodable {
    let type_           = "hello"
    let clientId:        String
    let protocolVersion: Int
    /// What this client can render beyond the base protocol. `merged_turns_v1`: a turn may answer
    /// several queued messages merged into one frame (`DaemonTurn.userParts`).
    let capabilities:    [String]
    /// The build this app says it is (`Hello.client_build`), nil when it does not know it. Untrusted and
    /// information only on the daemon's side; older daemons ignore the key.
    let clientBuild:     BuildIdentity?

    init(clientId: String, protocolVersion: Int, capabilities: [String] = ["merged_turns_v1"],
         clientBuild: BuildIdentity? = BuildIdentity.reported) {
        self.clientId = clientId
        self.protocolVersion = protocolVersion
        self.capabilities = capabilities
        self.clientBuild = clientBuild
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(type_, forKey: .type_)
        try c.encode(clientId, forKey: .clientId)
        try c.encode(protocolVersion, forKey: .protocolVersion)
        try c.encode(capabilities, forKey: .capabilities)
        try c.encodeIfPresent(clientBuild?.helloPayload, forKey: .clientBuild)
    }

    enum CodingKeys: String, CodingKey {
        case type_           = "type"
        case clientId        = "client_id"
        case protocolVersion = "protocol_version"
        case capabilities
        case clientBuild     = "client_build"
    }
}

// MARK: - Subscribe

/// Subscribe to one or more broadcast topic streams.
///
/// `rendersDecisions` declares that this client can actually present a
/// decision-modal request to a human and answer it — the fact
/// `nostromo.ask_decision` needs before it will submit a request rather than
/// fail fast with `no_operator`. Naming `"decision"` in `topics` makes the
/// same claim; either is sufficient. Mirrors `ClientMsg::Subscribe` in
/// `src/ipc/protocol.rs`.
///
/// `init` gives `rendersDecisions` no default value deliberately — every
/// construction site must state it explicitly, so a future flip to `true`
/// (once a client can actually render a decision) is a visible, one-word diff
/// rather than an easy-to-miss omission.
///
/// `rendersApprovals` declares that this client shows permission-approval
/// requests (`approval_request`) and can answer them. The daemon honours it only
/// from the verified Mac app. Defaults to `false` on the wire: iOS never
/// presents approvals, and the Mac app does not yet either (AP2a flips it).
struct ClientSubscribe: Encodable {
    let type_:            String = "subscribe"
    let topics:            [String]
    let rendersDecisions:  Bool
    let rendersApprovals:  Bool
    /// The last `seq` seen per topic (W12). Sent only to a daemon that listed `"seq"` in
    /// `Welcome.features`; `nil` (no key on the wire) means "no resume".
    let resume:            [String: UInt64]?
    /// The daemon run (`Welcome.seq_epoch`) the numbers in `resume` were given under; sent with a
    /// resume so a restarted daemon can tell the numbers are not its own. `nil` when not resuming.
    let seqEpoch:          UInt64?

    init(topics: [String], rendersDecisions: Bool, rendersApprovals: Bool = false,
         resume: [String: UInt64] = [:], seqEpoch: UInt64? = nil) {
        self.topics = topics
        self.rendersDecisions = rendersDecisions
        self.rendersApprovals = rendersApprovals
        self.resume = resume.isEmpty ? nil : resume
        self.seqEpoch = resume.isEmpty ? nil : seqEpoch
    }

    /// What a one-shot authenticated socket sends after the `Welcome` (the notification extension's
    /// `push_detail`, `DeviceUnpairer`'s `device_unpair_self`): the daemon hangs up on a connection whose
    /// second frame is not a `subscribe`. One topic, never `[]` (which means every topic, with the
    /// attach-time replay of each: more than a one-shot socket can read). `terminal` is a topic a paired
    /// device is never sent a frame on, so only the few frames the daemon sends every connection arrive.
    static let oneShot = ClientSubscribe(topics: ["terminal"], rendersDecisions: false)

    enum CodingKeys: String, CodingKey {
        case type_            = "type"
        case topics
        case rendersDecisions = "renders_decisions"
        case rendersApprovals = "renders_approvals"
        case resume
        case seqEpoch = "seq_epoch"
    }
}

// MARK: - Ping

struct ClientPing: Encodable {
    let type_ = "ping"
    enum CodingKeys: String, CodingKey { case type_ = "type" }
}

// MARK: - Changes

/// "I am looking at Changes" from a paired iPhone or iPad: a lease the daemon lapses after 90 s.
/// `refresh` asks for a check now. Mirrors `ClientMsg::ChangesWatch` in `src/ipc/protocol.rs`.
public struct ClientChangesWatch: Encodable, Equatable {
    let type_ = "changes_watch"
    public let visible: Bool
    public let refresh: Bool

    public init(visible: Bool, refresh: Bool) {
        self.visible = visible
        self.refresh = refresh
    }

    enum CodingKeys: String, CodingKey { case type_ = "type", visible, refresh }
}

// MARK: - SessionList

/// Request a snapshot of all daemon-hosted sessions.
struct ClientSessionList: Encodable {
    let type_ = "session_list"
    /// W10: ask one satellite host's queue instead of the primary's own. `nil` omits the field.
    var host: String? = nil
    enum CodingKeys: String, CodingKey { case type_ = "type", host }
}

// MARK: - FocusList

/// Request the daemon's focus registry snapshot.
struct ClientFocusList: Encodable {
    let type_ = "focus_list"
    /// W10: see `ClientSessionList.host`.
    var host: String? = nil
    enum CodingKeys: String, CodingKey { case type_ = "type", host }
}

// MARK: - SessionSpawn

struct ClientSessionSpawn: Encodable {
    let type_          = "session_spawn"
    let tag:            String
    let agentName:      String
    let viewName:       String
    let cwd:            String?
    let sessionId:      String?
    let remoteControl:  Bool

    enum CodingKeys: String, CodingKey {
        case type_         = "type"
        case tag
        case agentName     = "agent_name"
        case viewName      = "view_name"
        case cwd
        case sessionId     = "session_id"
        case remoteControl = "remote_control"
    }
}

// MARK: - SessionAttach / Detach / Control

struct ClientSessionAttach: Encodable {
    let type_ = "session_attach"
    let tag:   String
    /// W10: the satellite host that owns `tag`. `nil` omits the field.
    var host:  String? = nil
    /// Ask to be sent the full prompt as a card. Only a device that holds Act asks; `nil` omits it.
    var approvalCards: Bool? = nil
    enum CodingKeys: String, CodingKey { case type_ = "type", tag, host, approvalCards = "approval_cards" }
}

struct ClientSessionDetach: Encodable {
    let type_ = "session_detach"
    let tag:   String
    var host:  String? = nil
    enum CodingKeys: String, CodingKey { case type_ = "type", tag, host }
}

/// Close one tab (the tab's × button). The daemon refuses the review queue and
/// the REPL, and answers every client with the new layout.
public struct ClientClosePane: Encodable {
    let type_ = "close_pane"
    public let tag: String
    public let paneId: String
    public init(tag: String, paneId: String) { self.tag = tag; self.paneId = paneId }
    enum CodingKeys: String, CodingKey { case type_ = "type", tag, paneId = "pane_id" }
}

/// Move one mail message to the Archive folder. Only the operator's Mac app sends it.
/// The daemon answers `fred_archive_result`.
public struct ClientFredArchive: Encodable {
    let type_ = "fred_archive"
    public let requestId: String
    public let messageId: String
    /// When the person committed, in ms since 1970.
    public let committedAtMs: Int64
    public let operatorNonce: String?
    public init(requestId: String, messageId: String, committedAtMs: Int64, operatorNonce: String?) {
        self.requestId = requestId
        self.messageId = messageId
        self.committedAtMs = committedAtMs
        self.operatorNonce = operatorNonce
    }
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", messageId = "message_id",
             committedAtMs = "committed_at_ms", operatorNonce = "operator_nonce"
    }
}

/// Move an archived message back. Answered as `ClientFredArchive` is.
public struct ClientFredUndoArchive: Encodable {
    let type_ = "fred_undo_archive"
    public let requestId: String
    public let messageId: String
    /// When the person asked, in ms since 1970.
    public let requestedAtMs: Int64
    public let operatorNonce: String?
    public init(requestId: String, messageId: String, requestedAtMs: Int64, operatorNonce: String?) {
        self.requestId = requestId
        self.messageId = messageId
        self.requestedAtMs = requestedAtMs
        self.operatorNonce = operatorNonce
    }
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", messageId = "message_id",
             requestedAtMs = "requested_at_ms", operatorNonce = "operator_nonce"
    }
}

/// Interrupt the turn a session is running (the Stop button) without killing the
/// session. Distinct from `ClientSessionControl`'s `"stop"`, which does kill it.
public struct ClientSessionInterrupt: Encodable {
    let type_ = "session_interrupt"
    public let tag: String
    public init(tag: String) { self.tag = tag }
    enum CodingKeys: String, CodingKey { case type_ = "type", tag }
}

public struct ClientSessionControl: Encodable {
    let type_:  String = "session_control"
    public let tag:    String
    public let action: String

    public init(tag: String, action: String) {
        self.tag = tag
        self.action = action
    }

    enum CodingKeys: String, CodingKey { case type_ = "type", tag, action }
}

struct ClientSessionSend: Encodable {
    let type_:  String = "session_send"
    let tag:    String
    let text:   String
    let images: [String]
    enum CodingKeys: String, CodingKey { case type_ = "type", tag, text, images }
}

// MARK: - MotherAction

/// Request a Mother job action (cancel / retry / force_start).
/// Mirrors `ClientMsg::MotherAction` in `src/ipc/protocol.rs`.
public struct ClientMotherAction: Encodable {
    let type_:  String = "mother_action"
    public let jobId:  String
    public let action: String

    public init(jobId: String, action: String) {
        self.jobId  = jobId
        self.action = action
    }

    enum CodingKeys: String, CodingKey {
        case type_  = "type"
        case jobId  = "job_id"
        case action
    }
}

// MARK: - MotherResume

/// Resume an awaiting Mother job by supplying the operator's answer.
/// Mirrors `ClientMsg::MotherResume` in `src/ipc/protocol.rs`.
public struct ClientMotherResume: Encodable {
    let type_:         String = "mother_resume"
    public let jobId:  String
    public let answer: String

    public init(jobId: String, answer: String) {
        self.jobId  = jobId
        self.answer = answer
    }

    enum CodingKeys: String, CodingKey {
        case type_  = "type"
        case jobId  = "job_id"
        case answer
    }
}

// MARK: - PerriAction

/// Request a Perri action from the daemon.
/// Mirrors `ClientMsg::PerriAction` in `src/ipc/protocol.rs`.
///
/// Supported actions:
///   - `"load_pr"` — load a specific PR; requires `prNumber` + `repo`.
///   - `"clear"`   — clear the current PR; `prNumber`/`repo` are ignored.
///   - `"approve"` — approve a PR; requires `prNumber` + `repo`. The daemon
///     resolves the HEAD sha, posts `gh pr review --approve`, and writes the
///     Phase 1 approval signal for instant queue suppression. Always gate
///     behind a `confirmationDialog` — the first tap should only stage the
///     pending approval; confirmation triggers this send.
public struct ClientPerriAction: Encodable {
    let type_:         String = "perri_action"
    public let action: String
    public let prNumber: Int?
    public let repo:     String?
    /// The focus the action is for (`load_pr` pins the PR for that focus).
    /// Omitted from the JSON when nil, which the daemon reads as "the built-in
    /// Perri focus" — what iOS sends.
    public let tag:      String?

    public init(action: String, prNumber: Int?, repo: String?, tag: String? = nil) {
        self.action   = action
        self.prNumber = prNumber
        self.repo     = repo
        self.tag      = tag
    }

    enum CodingKeys: String, CodingKey {
        case type_    = "type"
        case action
        case prNumber = "pr_number"
        case repo
        case tag
    }
}

// MARK: - DecisionAnswer

/// Answer a `decision_request` (W6 decision modals).
/// Mirrors `ClientMsg::DecisionAnswer` in `src/ipc/protocol.rs`.
///
/// `choiceId: nil` means dismissed without choosing — a distinct, meaningful
/// outcome, not a default choice — so unlike most optional fields on this
/// wire, `choice_id` is always present, as a string or as `null`.
///
/// This is why `encode(to:)` is hand-written rather than synthesized:
/// Swift's compiler-generated `Encodable` conformance encodes an `Optional`
/// property with `encodeIfPresent`, which **omits** the key entirely when
/// `nil` — exactly the ambiguous-with-"an old peer that didn't understand
/// this field" shape this type's own doc comment (and
/// `src/ipc/protocol.rs`'s `ClientMsg::DecisionAnswer`) says `choice_id`
/// must never have.
public struct ClientDecisionAnswer: Encodable {
    let type_: String = "decision_answer"
    public let requestId: String
    public let choiceId: String?

    public init(requestId: String, choiceId: String?) {
        self.requestId = requestId
        self.choiceId = choiceId
    }

    enum CodingKeys: String, CodingKey {
        case type_     = "type"
        case requestId = "request_id"
        case choiceId  = "choice_id"
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)
        try container.encode(type_, forKey: .type_)
        try container.encode(requestId, forKey: .requestId)
        // `encode`, not `encodeIfPresent` — a nil choiceId must serialize as
        // an explicit JSON `null`, never as an absent key.
        try container.encode(choiceId, forKey: .choiceId)
    }
}

// MARK: - ActivitySnapshotRequest

/// Request a full ambient-activity snapshot (all streams) for one focus.
/// The daemon replies with a `ServerMsg.activitySnapshot`.
/// Mirrors `ClientMsg::ActivitySnapshotRequest` in `src/ipc/protocol.rs`.
public struct ClientActivitySnapshotRequest: Encodable {
    let type_: String = "activity_snapshot_request"
    public let tag: String
    /// W10: the satellite host that owns `tag`. `nil` omits the field.
    public let host: String?

    public init(tag: String, host: String? = nil) {
        self.tag = tag
        self.host = host
    }

    enum CodingKeys: String, CodingKey { case type_ = "type", tag, host }
}

// MARK: - Background tasks

/// Stop a background task. The daemon answers with
/// `ServerMsg.sessionTaskStopResult`; refused over TCP.
/// Mirrors `ClientMsg::SessionTaskStop` in `src/ipc/protocol.rs`.
public struct ClientSessionTaskStop: Encodable, Equatable {
    let type_: String = "session_task_stop"
    public let requestId: String
    public let tag: String
    public let taskId: String

    public init(requestId: String, tag: String, taskId: String) {
        self.requestId = requestId
        self.tag = tag
        self.taskId = taskId
    }

    enum CodingKeys: String, CodingKey {
        case type_ = "type", tag
        case requestId = "request_id"
        case taskId = "task_id"
    }
}

/// Read the slash commands a session's CLI reports. Answered with
/// `ServerMsg.sessionCommands`; refused over TCP; sent only to a daemon that advertised
/// `slash_commands_v1`. Mirrors `ClientMsg::SessionCommandsGet` in `src/ipc/protocol.rs`.
public struct ClientSessionCommandsGet: Encodable, Equatable {
    let type_: String = "session_commands_get"
    public let requestId: String
    public let tag: String

    public init(requestId: String, tag: String) {
        self.requestId = requestId
        self.tag = tag
    }

    enum CodingKeys: String, CodingKey {
        case type_ = "type", tag
        case requestId = "request_id"
    }
}

/// Read a shell or monitor task's output. `offset` is a raw byte offset into the
/// output (`nil`: the tail); the daemon clamps `maxBytes` to 1 MiB. Answered with
/// `ServerMsg.sessionTaskOutputResult`; refused over TCP.
/// Mirrors `ClientMsg::SessionTaskOutput` in `src/ipc/protocol.rs`.
public struct ClientSessionTaskOutput: Encodable, Equatable {
    let type_: String = "session_task_output"
    public let requestId: String
    public let tag: String
    public let taskId: String
    public let offset: UInt64?
    public let maxBytes: UInt32

    public init(requestId: String, tag: String, taskId: String, offset: UInt64?, maxBytes: UInt32) {
        self.requestId = requestId
        self.tag = tag
        self.taskId = taskId
        self.offset = offset
        self.maxBytes = maxBytes
    }

    enum CodingKeys: String, CodingKey {
        case type_ = "type", tag, offset
        case requestId = "request_id"
        case taskId = "task_id"
        case maxBytes = "max_bytes"
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(type_, forKey: .type_)
        try c.encode(requestId, forKey: .requestId)
        try c.encode(tag, forKey: .tag)
        try c.encode(taskId, forKey: .taskId)
        // Absent means "the tail"; the daemon reads a missing `offset` as `None`.
        try c.encodeIfPresent(offset, forKey: .offset)
        try c.encode(maxBytes, forKey: .maxBytes)
    }
}

// MARK: - Device pairing (W9, W11)

/// Asks a token-less pairing socket whether `code` is live. With `proof` it also asks whether this
/// server already knows the device (D6). Never uses the code up. Mirrors `ClientMsg::PairCheck`.
public struct ClientPairCheck: Encodable, Equatable {
    let type_ = "pair_check"
    public let code: String
    public let proof: String?
    public init(code: String, proof: String? = nil) { self.code = code; self.proof = proof }
    enum CodingKeys: String, CodingKey { case type_ = "type", code, proof }
}

/// Redeems a code for a token. `replace` asks the server to replace the record the earlier proof
/// matched on this same socket. Mirrors `ClientMsg::Pair`.
public struct ClientPair: Encodable, Equatable {
    let type_ = "pair"
    public let code: String
    public let name: String
    public let kind: DeviceKindWire
    public let replace: Bool
    public init(code: String, name: String, kind: DeviceKindWire, replace: Bool = false) {
        self.code = code; self.name = name; self.kind = kind; self.replace = replace
    }
    enum CodingKeys: String, CodingKey { case type_ = "type", code, name, kind, replace }
}

/// An authenticated device removes its own pairing. Mirrors `ClientMsg::DeviceUnpairSelf`.
public struct ClientDeviceUnpairSelf: Encodable, Equatable {
    let type_ = "device_unpair_self"
    public init() {}
    enum CodingKeys: String, CodingKey { case type_ = "type" }
}

/// A paired device asks for a new token for itself (T1 "Token rotation"): only on its own pinned TLS
/// connection, with a fresh pairing `code` from a secured issuer, and `proof` (the Act key's signature
/// over `ActProof.rotateBytes`) when the device holds an Act grant. Mirrors `ClientMsg::DeviceRotateToken`.
/// `proof` is omitted from the wire when nil. Never printed: the code is redacted.
public struct ClientDeviceRotateToken: Encodable, Equatable, CustomStringConvertible, CustomDebugStringConvertible,
                                       CustomReflectable {
    let type_ = "device_rotate_token"
    public let requestId: String
    public let code: String
    public let proof: String?
    public init(requestId: String, code: String, proof: String?) {
        self.requestId = requestId; self.code = code; self.proof = proof
    }
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", code, proof }
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(type_, forKey: .type_)
        try c.encode(requestId, forKey: .requestId)
        try c.encode(code, forKey: .code)
        try c.encodeIfPresent(proof, forKey: .proof)
    }
    public var description: String { "ClientDeviceRotateToken(request: \(requestId), code: <redacted>, proof: \(proof == nil ? "none" : "<present>"))" }
    public var debugDescription: String { description }
    public var customMirror: Mirror { Mirror(self, children: ["requestId": requestId]) }
}

/// What kind of device is pairing (`DeviceKind` in `src/ipc/devices.rs`; a phone never sends
/// `satellite`).
public enum DeviceKindWire: String, Codable, Equatable {
    case iphone, ipad

    /// This device's kind. Kept in Kit so no app view reads the device idiom (the iOS policy: the
    /// presentation is chosen by width class alone).
    public static var current: DeviceKindWire {
        // watchOS: the watch app sets its own kind (UIDevice does not exist there).
        #if canImport(UIKit) && !os(watchOS)
        return UIDevice.current.userInterfaceIdiom == .pad ? .ipad : .iphone
        #else
        return .iphone
        #endif
    }
}

// MARK: - Device Act (phase 2)
//
// The five verbs a device holding Act sends, handled by the daemon's act pre-dispatch hook for a
// paired device only. `internal`: only NostromoKit can build them, and only
// `Act/DeviceActClient.swift` does (`tests/ios_policy/test_ios_hosted_chat_policy.py`).

/// The signature that goes with an action: its id, when the device made it (primary time, ms) and
/// the DER ECDSA signature over the canonical bytes, base64url.
struct ActProofWire: Codable, Equatable {
    let actionId: String
    let createdAtMs: UInt64
    let sig: String

    enum CodingKeys: String, CodingKey {
        case actionId    = "action_id"
        case createdAtMs = "created_at_ms"
        case sig
    }
}

/// Step 2 of the grant: the device proves it holds the key (`public_key` is the X9.63 point,
/// `signature` the DER ECDSA over the grant bytes, both base64url).
struct ClientDeviceActConfirm: Encodable {
    let type_ = "device_act_confirm"
    let grantId: String
    let publicKey: String
    let signature: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", grantId = "grant_id", publicKey = "public_key", signature
    }
}

struct ClientDeviceActSend: Codable, Equatable {
    var type_ = "device_act_send"
    let host: String
    let tag: String
    let text: String
    /// Nil for a text-only send: the key is then not on the wire at all.
    var images: [ClientDeviceActImage]?
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey { case type_ = "type", host, tag, text, images, proof }
}

/// One picture of a send: `data` is standard padded base64 of the JPEG.
struct ClientDeviceActImage: Codable, Equatable {
    let mediaType: String
    let source: String
    let data: String
    enum CodingKeys: String, CodingKey { case mediaType = "media_type", source, data }
}

struct ClientDeviceActAnswer: Codable, Equatable {
    var type_ = "device_act_answer"
    let host: String
    let tag: String
    let toolUseId: String?
    let turnId: String
    let blockIndex: UInt32
    let optionIndex: UInt32
    let optionLabel: String
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey {
        case type_ = "type", host, tag, toolUseId = "tool_use_id", turnId = "turn_id"
        case blockIndex = "block_index", optionIndex = "option_index", optionLabel = "option_label", proof
    }
}

/// The only answers a device can give a tool-permission prompt.
public enum ApprovalChoice: String, Equatable {
    case allowOnce = "allow_once"
    case deny
}

struct ClientDeviceActApprove: Codable, Equatable {
    var type_ = "device_act_approve"
    let host: String
    let tag: String
    let cardId: String
    let cardDigest: String
    let nonce: String
    let answer: String
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey {
        case type_ = "type", host, tag, cardId = "card_id", cardDigest = "card_digest", nonce, answer, proof
    }
}

/// What a device answers a decision with: one of the choices it was offered, or Dismiss.
public enum DeviceDecideAnswer: Equatable {
    case choice(String)
    case dismiss

    /// The answer as the signed body spells it: `choice:{id}` or `dismiss`.
    var bodyText: String {
        switch self {
        case .choice(let id): return "choice:\(id)"
        case .dismiss:        return "dismiss"
        }
    }
}

extension DeviceDecideAnswer: Codable {
    private enum CodingKeys: String, CodingKey { case kind, choiceId = "choice_id" }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .kind) {
        case "choice": self = .choice(try c.decode(String.self, forKey: .choiceId))
        case "dismiss": self = .dismiss
        default:
            throw DecodingError.dataCorruptedError(forKey: .kind, in: c, debugDescription: "answer")
        }
    }

    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .choice(let id):
            try c.encode("choice", forKey: .kind)
            try c.encode(id, forKey: .choiceId)
        case .dismiss:
            try c.encode("dismiss", forKey: .kind)
        }
    }
}

struct ClientDeviceActDecide: Codable, Equatable {
    var type_ = "device_act_decide"
    let host: String
    let tag: String
    let requestId: String
    let cardDigest: String
    let answer: DeviceDecideAnswer
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey {
        case type_ = "type", host, tag, requestId = "request_id", cardDigest = "card_digest", answer, proof
    }
}

/// The two flags of a `perri_queue`: whether a defer comes back on a new commit, and whether an ignore
/// does. `nil` is the daemon's default, which is on, and is what the signed body spells `1`.
public struct PerriQueueFlags: Equatable {
    public var resurfaceOnNewHead: Bool?
    public var untilHeadChanges: Bool?

    public init(resurfaceOnNewHead: Bool? = nil, untilHeadChanges: Bool? = nil) {
        self.resurfaceOnNewHead = resurfaceOnNewHead
        self.untilHeadChanges = untilHeadChanges
    }

    /// `resurface_on_new_head` then `until_head_changes`, `0` or `1` each.
    var bits: String { "\((resurfaceOnNewHead ?? true) ? 1 : 0)\((untilHeadChanges ?? true) ? 1 : 0)" }
}

struct ClientDeviceActPerriQueue: Codable, Equatable {
    var type_ = "device_act_perri_queue"
    let host: String
    let op: PerriQueueVerb
    let repo: String
    let number: Int
    let reason: String?
    let deferredTo: String?
    let until: String?
    let resurfaceOnNewHead: Bool?
    let untilHeadChanges: Bool?
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey {
        case type_ = "type", host, op, repo, number, reason, until, proof
        case deferredTo = "deferred_to", resurfaceOnNewHead = "resurface_on_new_head"
        case untilHeadChanges = "until_head_changes"
    }
}

/// Start Perri's review on `host`. It names nothing else: no PR, no text, no agent.
struct ClientDeviceActPerriStart: Codable, Equatable {
    var type_ = "device_act_perri_start"
    let host: String
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey { case type_ = "type", host, proof }
}

/// Asks `host` for the choices it offers for a new session (a read; `docs/new-session-from-devices.md`).
struct ClientNewSessionOptionsGet: Codable, Equatable {
    var type_ = "new_session_options_get"
    let host: String
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", host, requestId = "request_id" }
}

/// Start a session on `host`. An untouched choice is an explicit null, which the signature covers as absent.
struct ClientDeviceActCreateSession: Codable, Equatable {
    var type_ = "device_act_session_create"
    let host: String
    let agent: String
    let project: String?
    let model: String?
    let effort: String?
    let label: String?
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey { case type_ = "type", host, agent, project, model, effort, label, proof }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(type_, forKey: .type_)
        try c.encode(host, forKey: .host)
        try c.encode(agent, forKey: .agent)
        try c.encode(project, forKey: .project)
        try c.encode(model, forKey: .model)
        try c.encode(effort, forKey: .effort)
        try c.encode(label, forKey: .label)
        try c.encode(proof, forKey: .proof)
    }
}

/// The operator's answer to one of Perri's decisions. It names the decision and, by digest, what was shown.
/// It has no field for a PR or a text.
struct ClientDeviceActPerriDecide: Codable, Equatable {
    var type_ = "device_act_perri_decide"
    let host: String
    let decisionId: String
    let cardDigest: String
    let reviewDigest: String
    let nonce: String
    let answer: PerriDecideAnswer
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey {
        case type_ = "type", host, decisionId = "decision_id", cardDigest = "card_digest"
        case reviewDigest = "review_digest", nonce, answer, proof
    }
}

/// What a signed auto-mode verb asks for: turn it on, or keep it on for another week.
public enum PerriAutoOp: String, Codable, Equatable {
    case arm, reconfirm
}

/// Turns Perri's auto mode on on `host`, or keeps it on. It says what was agreed to by the digest of the rules
/// this phone showed, and nothing else: the daemon refuses a frame with any other field.
struct ClientDeviceActPerriAuto: Codable, Equatable {
    var type_ = "device_act_perri_auto"
    let host: String
    let op: PerriAutoOp
    let scopeDigest: String
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey { case type_ = "type", host, op, scopeDigest = "scope_digest", proof }
}

/// Turns Perri's auto mode off on `host`. Any paired iPhone or iPad may: nothing is signed.
struct ClientDevicePerriAutoOff: Codable, Equatable {
    var type_ = "device_perri_auto_off"
    let host: String
    let actionId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", host, actionId = "action_id" }
}

/// Asks `host` for the drafted review of one decision. A read: nothing is signed.
struct ClientPerriReviewRead: Codable, Equatable {
    var type_ = "perri_review_read"
    let host: String
    let decisionId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", host, decisionId = "decision_id" }
}

struct ClientDeviceActStop: Codable, Equatable {
    var type_ = "device_act_stop"
    let host: String
    let tag: String
    let turnId: String?
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey { case type_ = "type", host, tag, turnId = "turn_id", proof }
}

/// A phone holding Act asks for a code to pair its Apple Watch (`docs/device-watch.md`). Signed with kind
/// `pair_watch`, empty host and tag, body = `nonce`. Answered `device_watch_pairing` or a refused
/// `device_act_result`. Golden: `tests/fixtures/watch/client-device-act-pair-watch.json`.
struct ClientDeviceActPairWatch: Codable, Equatable {
    var type_ = "device_act_pair_watch"
    let nonce: String
    let proof: ActProofWire
    enum CodingKeys: String, CodingKey { case type_ = "type", nonce, proof }

    init(nonce: String, proof: ActProofWire) {
        self.nonce = nonce
        self.proof = proof
    }
}

/// A read: where the device's own actions stand on `host` (at most 20 ids).
struct ClientDeviceActStatus: Encodable {
    let type_ = "device_act_status"
    let host: String
    let actionIds: [String]
    enum CodingKeys: String, CodingKey { case type_ = "type", host, actionIds = "action_ids" }
}
