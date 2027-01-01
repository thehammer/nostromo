import Foundation
import NostromoKit

// Wire shapes for device administration (daemon <-> the Mac app, over the local Unix socket).
// A device is never described by a credential: `DeviceSummary` has no token field, and an extra
// `token` key on the wire is ignored by the decoder, so it can never be stored or rendered.

struct DeviceSummary: Decodable, Equatable, Identifiable {
    let id: String
    let name: String
    /// `iphone`, `ipad`, `watch` or `satellite` (or a kind a newer daemon adds).
    let kind: String
    let pairedAt: Date
    let lastSeenAt: Date?
    let connected: Bool
    let revokedAt: Date?
    /// `operator`, `device` or `replaced`.
    let revokedBy: String?
    /// Phones and iPads: `watch`, `pending`, `act`. Absent (an older daemon, or a satellite) and any
    /// value this build does not know read as `watch`: never as Act.
    let tier: String?
    /// With `act`: the fingerprint of the key the device confirmed with (`4F2A 91C3 7B10 E5D2`).
    let actKeyFingerprint: String?
    /// How the device last connected: `tls` or `plain`. Absent (an older daemon, never seen) and any value this
    /// build does not know read as nil.
    let lastTransport: DeviceTransport?
    /// The device's current token was minted or replaced over TLS and never seen over plaintext: what "Secure"
    /// means. Absent reads as false.
    let isSecured: Bool
    /// When a token this device replaced was last used (and refused). Absent or unreadable reads as nil.
    let replacedCredentialSeenAt: Date?
    /// The build a connected phone or iPad reported (`81f40b076db1 · 2026-12-10`), nil when it reported none.
    /// Anything not in the strict form reads as nil.
    let clientBuild: BuildIdentity?

    var isRevoked: Bool { revokedAt != nil }

    enum CodingKeys: String, CodingKey {
        case id, name, kind, connected
        case pairedAt = "paired_at", lastSeenAt = "last_seen_at"
        case revokedAt = "revoked_at", revokedBy = "revoked_by"
        case tier, actKeyFingerprint = "act_key_fingerprint"
        case lastTransport = "last_transport"
        case isSecured = "token_secured", replacedCredentialSeenAt = "old_token_seen_at"
        case clientBuild = "client_build"
    }

    init(id: String, name: String, kind: String, pairedAt: Date, lastSeenAt: Date? = nil,
         connected: Bool = false, revokedAt: Date? = nil, revokedBy: String? = nil,
         tier: String? = nil, actKeyFingerprint: String? = nil, lastTransport: DeviceTransport? = nil,
         isSecured: Bool = false, replacedCredentialSeenAt: Date? = nil, clientBuild: BuildIdentity? = nil) {
        self.id = id; self.name = name; self.kind = kind; self.pairedAt = pairedAt
        self.lastSeenAt = lastSeenAt; self.connected = connected
        self.revokedAt = revokedAt; self.revokedBy = revokedBy
        self.tier = tier; self.actKeyFingerprint = actKeyFingerprint
        self.lastTransport = lastTransport
        self.isSecured = isSecured; self.replacedCredentialSeenAt = replacedCredentialSeenAt
        self.clientBuild = clientBuild
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decode(String.self, forKey: .name)
        kind = try c.decode(String.self, forKey: .kind)
        pairedAt = try c.decode(Date.self, forKey: .pairedAt)
        lastSeenAt = try c.decodeIfPresent(Date.self, forKey: .lastSeenAt)
        connected = try c.decodeIfPresent(Bool.self, forKey: .connected) ?? false
        revokedAt = try c.decodeIfPresent(Date.self, forKey: .revokedAt)
        revokedBy = try c.decodeIfPresent(String.self, forKey: .revokedBy)
        tier = try c.decodeIfPresent(String.self, forKey: .tier)
        actKeyFingerprint = try c.decodeIfPresent(String.self, forKey: .actKeyFingerprint)
        lastTransport = (try? c.decodeIfPresent(String.self, forKey: .lastTransport)).flatMap { $0 }
            .flatMap(DeviceTransport.init(rawValue:))
        isSecured = (try? c.decodeIfPresent(Bool.self, forKey: .isSecured)).flatMap { $0 } ?? false
        replacedCredentialSeenAt = (try? c.decodeIfPresent(Date.self, forKey: .replacedCredentialSeenAt)).flatMap { $0 }
        clientBuild = (try? c.decodeIfPresent(BuildIdentity.self, forKey: .clientBuild)).flatMap { $0 }
            .flatMap { $0.isKnown ? $0 : nil }
    }

    /// What the device may do, as this build reads it.
    var actTier: DeviceActTier {
        switch tier {
        case "act": return .act
        case "pending": return .pending
        default: return .watch
        }
    }

    /// A phone, an iPad or an Apple Watch can hold Act (a watch confirms with its own key).
    var canHoldAct: Bool { kind == "iphone" || kind == "ipad" || kind == "watch" }

    /// Whether the daemon's `devices` frame carried a `tier` for this device. A daemon that predates Act sends
    /// none, and raising Act there would do nothing.
    var advertisesTier: Bool { tier != nil }
}

enum DeviceActTier: Equatable { case watch, pending, act }

/// How a device last reached the daemon's listener (diagnostic; "Secure" is `isSecured`).
enum DeviceTransport: String, Equatable {
    case tls, plain
}

/// The words for a device's kind (`iphone`, `ipad`, `watch`, `satellite`, or a kind a newer daemon adds).
enum DeviceKindCopy {
    static func label(_ kind: String) -> String {
        switch kind {
        case "iphone": return "iPhone"
        case "ipad": return "iPad"
        case "watch": return "Apple Watch"
        case "appletv": return "Apple TV"
        default: return "Device"
        }
    }

    /// The kind, then whether its token is secure once it has connected: `iPhone · Secure` /
    /// `iPhone · Not secure`; a device that never connected shows its kind only.
    static func kindAndConnection(_ device: DeviceSummary) -> String {
        guard device.lastSeenAt != nil else { return label(device.kind) }
        return "\(label(device.kind)) \u{00B7} \(device.isSecured ? "Secure" : "Not secure")"
    }
}

/// `devices`: phones and iPads in `devices` (satellite Macs, in `hosts`, are not shown).
struct DevicesWire: Decodable, Equatable {
    let devices: [DeviceSummary]
    enum CodingKeys: String, CodingKey { case devices }
    init(devices: [DeviceSummary]) { self.devices = devices }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        devices = try c.decodeIfPresent([DeviceSummary].self, forKey: .devices) ?? []
    }
}

struct DevicePairingWire: Decodable, Equatable {
    let requestId: String
    let pairingId: String
    /// Digits only.
    let code: String
    /// `nostromo://pair?v=1&host=<h>&port=<p>&code=<c>`: the primary's address, never this Mac's.
    let serverUrl: String
    let expiresAt: Date
    /// The server key's fingerprint (`4F2A 91C3 7B10 E5D2`), when the daemon vouches for it: a satellite sends
    /// its own pin's, and only when its link is pinned. Absent otherwise.
    var serverFingerprint: String? = nil
    enum CodingKeys: String, CodingKey {
        case requestId = "request_id", pairingId = "pairing_id", code
        case serverUrl = "server_url", expiresAt = "expires_at", serverFingerprint = "server_fingerprint"
    }
}

/// How a satellite's link to its primary is secured (`uplink_security`). A value this build does not know
/// decodes as `.unknown` and shows nothing.
enum UplinkSecurity: String, Decodable, Equatable, CaseIterable {
    case pinned
    case publicRoots = "public_roots"
    case plaintext
    case keyChanged = "key_changed"
    case secureLinkNeeded = "secure_link_needed"
    case restartNeeded = "restart_needed"
    case resecureNeeded = "resecure_needed"
    case configRefused = "config_refused"
    case rotationIncomplete = "rotation_incomplete"
    case unknown

    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = UplinkSecurity(rawValue: raw) ?? .unknown
    }
}

/// `uplink_security_state`: this Mac's (a satellite's) link to the primary. Only a satellite's daemon sends it.
struct UplinkSecurityStateWire: Decodable, Equatable {
    /// This Mac's host name as the daemon knows it (for `nostromo device pair --satellite <host>`).
    let host: String
    let uplinkSecurity: UplinkSecurity
    /// This Mac's own pin as a fingerprint; present only when pinned.
    var serverFingerprint: String? = nil
    /// The key the primary presented instead (`key_changed` only).
    var seenFingerprint: String? = nil
    enum CodingKeys: String, CodingKey {
        case host, uplinkSecurity = "uplink_security", serverFingerprint = "server_fingerprint"
        case seenFingerprint = "seen_fingerprint"
    }
}

/// How a pairing ended. A value this build does not know decodes as `.unknown` (never an error), so a
/// newer daemon cannot make the whole frame fail and leave the window counting down a dead code.
enum DevicePairOutcomeKind: Decodable, Equatable {
    case paired, expired, cancelled, lockedOut, connectionLost, failed
    /// The code replaced a paired device's token over TLS (it keeps its record).
    case secured
    case unknown(String)

    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        switch raw {
        case "paired": self = .paired
        case "expired": self = .expired
        case "cancelled": self = .cancelled
        case "locked_out": self = .lockedOut
        case "connection_lost": self = .connectionLost
        case "failed": self = .failed
        case "secured": self = .secured
        default: self = .unknown(raw)
        }
    }
}

struct DevicePairOutcomeWire: Decodable, Equatable {
    let pairingId: String
    let outcome: DevicePairOutcomeKind
    let name: String?
    let kind: String?
    let replaced: Bool
    enum CodingKeys: String, CodingKey { case pairingId = "pairing_id", outcome, name, kind, replaced }
    init(pairingId: String, outcome: DevicePairOutcomeKind, name: String? = nil, kind: String? = nil,
         replaced: Bool = false) {
        self.pairingId = pairingId; self.outcome = outcome; self.name = name; self.kind = kind
        self.replaced = replaced
    }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        pairingId = try c.decode(String.self, forKey: .pairingId)
        outcome = try c.decode(DevicePairOutcomeKind.self, forKey: .outcome)
        name = try c.decodeIfPresent(String.self, forKey: .name)
        kind = try c.decodeIfPresent(String.self, forKey: .kind)
        replaced = try c.decodeIfPresent(Bool.self, forKey: .replaced) ?? false
    }
}

struct DeviceRevokedWire: Decodable, Equatable {
    let requestId: String
    let deviceId: String
    let wasConnected: Bool
    enum CodingKeys: String, CodingKey {
        case requestId = "request_id", deviceId = "device_id", wasConnected = "was_connected"
    }
}

struct DeviceAdminErrorWire: Decodable, Equatable {
    let requestId: String
    /// `server_unreachable`, `not_permitted_on_this_mac`, `unknown_device`, `ambiguous_name`, `not_saved`…
    let reason: String
    enum CodingKeys: String, CodingKey { case requestId = "request_id", reason }
}

/// What this Mac may do on the primary. `level` is one of `full`, `revoke_only`, `read_only`, `off`; any other
/// value is read as read-only by `DeviceAdminModel` (an unknown level never opens a control).
struct DeviceAdminLevelWire: Decodable, Equatable {
    let level: String
    let pairFrom: [String]
    enum CodingKeys: String, CodingKey { case level, pairFrom = "pair_from" }
    init(level: String, pairFrom: [String] = []) { self.level = level; self.pairFrom = pairFrom }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        level = try c.decode(String.self, forKey: .level)
        pairFrom = try c.decodeIfPresent([String].self, forKey: .pairFrom) ?? []
    }
}

// MARK: - Act (device actions on this Mac)

/// A device waiting for this Mac's acceptance, or one accepted: the fingerprint, never the key. An accept
/// is built from the exact entry the human saw (`deviceId` + `keyId`).
struct DeviceActEntryWire: Decodable, Equatable, Identifiable {
    let deviceId: String
    let name: String
    let kind: String
    let fingerprint: String
    let keyId: String
    let acceptedAt: String?
    let acceptedBy: String?
    var id: String { deviceId + "/" + keyId }
    enum CodingKeys: String, CodingKey {
        case deviceId = "device_id", name, kind, fingerprint, keyId = "key_id"
        case acceptedAt = "accepted_at", acceptedBy = "accepted_by"
    }
    init(deviceId: String, name: String, kind: String = "iphone", fingerprint: String, keyId: String,
         acceptedAt: String? = nil, acceptedBy: String? = nil) {
        self.deviceId = deviceId; self.name = name; self.kind = kind; self.fingerprint = fingerprint
        self.keyId = keyId; self.acceptedAt = acceptedAt; self.acceptedBy = acceptedBy
    }
}

/// `device_act_acceptances`: this satellite's devices waiting for acceptance, and those accepted.
struct DeviceActAcceptancesWire: Decodable, Equatable {
    let requestId: String?
    let pending: [DeviceActEntryWire]
    let accepted: [DeviceActEntryWire]
    enum CodingKeys: String, CodingKey { case requestId = "request_id", pending, accepted }
    init(requestId: String? = nil, pending: [DeviceActEntryWire], accepted: [DeviceActEntryWire]) {
        self.requestId = requestId; self.pending = pending; self.accepted = accepted
    }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        requestId = try c.decodeIfPresent(String.self, forKey: .requestId)
        pending = try c.decodeIfPresent([DeviceActEntryWire].self, forKey: .pending) ?? []
        accepted = try c.decodeIfPresent([DeviceActEntryWire].self, forKey: .accepted) ?? []
    }
}

/// One line of the Device activity log. Never message text.
struct DeviceActivityEntryWire: Decodable, Equatable, Identifiable {
    let ts: Date
    let deviceId: String
    let deviceName: String
    let host: String
    let tag: String
    let focusLabel: String?
    /// `sent_message`, `stopped_turn`, `answered_question`, `refused_action`, `status`; an unknown kind
    /// is shown as it came.
    let kind: String
    let actionId: String
    let result: String?
    let reason: String?
    let suppressed: Int
    /// On a sent message's lines: how many pictures it carried and their decoded bytes (never content).
    let imageCount: Int
    let imageBytes: Int64
    var id: String { "\(ts.timeIntervalSince1970)/\(deviceId)/\(actionId)/\(kind)" }
    enum CodingKeys: String, CodingKey {
        case ts, host, tag, kind, result, reason, suppressed
        case imageCount = "image_count", imageBytes = "image_bytes"
        case deviceId = "device_id", deviceName = "device_name", focusLabel = "focus_label"
        case actionId = "action_id"
    }
    init(ts: Date, deviceId: String, deviceName: String, host: String = "", tag: String = "",
         focusLabel: String? = nil, kind: String, actionId: String = "", result: String? = nil,
         reason: String? = nil, suppressed: Int = 0, imageCount: Int = 0, imageBytes: Int64 = 0) {
        self.ts = ts; self.deviceId = deviceId; self.deviceName = deviceName; self.host = host
        self.tag = tag; self.focusLabel = focusLabel; self.kind = kind; self.actionId = actionId
        self.result = result; self.reason = reason; self.suppressed = suppressed
        self.imageCount = imageCount; self.imageBytes = imageBytes
    }
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        ts = try c.decode(Date.self, forKey: .ts)
        deviceId = try c.decode(String.self, forKey: .deviceId)
        deviceName = try c.decodeIfPresent(String.self, forKey: .deviceName) ?? ""
        host = try c.decodeIfPresent(String.self, forKey: .host) ?? ""
        tag = try c.decodeIfPresent(String.self, forKey: .tag) ?? ""
        focusLabel = try c.decodeIfPresent(String.self, forKey: .focusLabel)
        kind = try c.decode(String.self, forKey: .kind)
        actionId = try c.decodeIfPresent(String.self, forKey: .actionId) ?? ""
        result = try c.decodeIfPresent(String.self, forKey: .result)
        reason = try c.decodeIfPresent(String.self, forKey: .reason)
        suppressed = try c.decodeIfPresent(Int.self, forKey: .suppressed) ?? 0
        imageCount = try c.decodeIfPresent(Int.self, forKey: .imageCount) ?? 0
        imageBytes = try c.decodeIfPresent(Int64.self, forKey: .imageBytes) ?? 0
    }
}

struct DeviceActivityWire: Decodable, Equatable {
    let requestId: String
    let entries: [DeviceActivityEntryWire]
    enum CodingKeys: String, CodingKey { case requestId = "request_id", entries }
}

/// `focus_device_presence`: the devices (by name) attached to a focus and accepted here.
struct FocusDevicePresenceWire: Decodable, Equatable {
    let tag: String
    let devices: [String]
}

/// `focus_device_gates`: the focuses whose device messages this Mac has switched off.
struct FocusDeviceGatesWire: Decodable, Equatable {
    let closed: [String]
}

/// `device_approvals_state`: whether this Mac lets an accepted device answer a held request. `enabled` is
/// omitted when the daemon refused the verb (`not_operator_app`): absent is unknown, not off. `error` is
/// `not_operator_app`, `save_failed`, or a value this build does not know.
struct DeviceApprovalsStateWire: Decodable, Equatable {
    let requestId: String?
    let enabled: Bool?
    let error: String?
    /// Set by the client for a `device_decisions_state` frame, which has the same shape: it is never decoded.
    var forDecisions = false
    /// Set by the client for a `device_perri_state` frame (the same shape): never decoded.
    var forPerri = false
    /// Set by the client for a `device_sessions_state` frame (the same shape): never decoded.
    var forSessions = false
    enum CodingKeys: String, CodingKey { case requestId = "request_id", enabled, error }
}

// MARK: - Apple TV (the primary's own Mac only; `docs/device-tv.md` T3, T7)

/// An open Apple TV pairing request. The code is never listed: approving needs the one read off the TV.
struct DeviceTvRequestWire: Decodable, Equatable, Identifiable {
    let pairingId: String
    let name: String
    let expiresAtMs: Int64
    var id: String { pairingId }
    var expiresAt: Date { Date(timeIntervalSince1970: TimeInterval(expiresAtMs) / 1000) }
    enum CodingKeys: String, CodingKey { case pairingId = "pairing_id", name, expiresAtMs = "expires_at_ms" }
}

struct DeviceTvRequestsWire: Decodable, Equatable {
    let requestId: String
    let requests: [DeviceTvRequestWire]
    enum CodingKeys: String, CodingKey { case requestId = "request_id", requests }
}

/// The answer to an approve or deny. `error`: `not_found`, `expired`, `wrong_code`, `save_failed`.
struct DeviceTvApproveRespWire: Decodable, Equatable {
    let requestId: String
    let ok: Bool
    let deviceId: String?
    let name: String?
    let error: String?
    enum CodingKeys: String, CodingKey { case requestId = "request_id", ok, deviceId = "device_id", name, error }
}

struct TvHostLevelWire: Decodable, Equatable {
    let host: String
    /// `hidden`, `counts`, `names` or `details`.
    let level: String
    let isDefault: Bool
    enum CodingKeys: String, CodingKey { case host, level, isDefault = "default" }
}

struct TvFocusLevelWire: Decodable, Equatable {
    let host: String
    let tag: String
    let level: String
}

/// An Apple TV's disclosure profile: the answer to `device_tv_profile` and `device_tv_set_level`.
struct DeviceTvProfileWire: Decodable, Equatable {
    let requestId: String
    let device: String
    let hosts: [TvHostLevelWire]
    let focuses: [TvFocusLevelWire]
    enum CodingKeys: String, CodingKey { case requestId = "request_id", device, hosts, focuses }
}

struct ClientDeviceTvRequests: Encodable {
    let type_ = "device_tv_requests"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}

struct ClientDeviceTvApprove: Encodable {
    let type_ = "device_tv_approve"
    let requestId: String
    let code: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", code }
}

struct ClientDeviceTvDeny: Encodable {
    let type_ = "device_tv_deny"
    let requestId: String
    let code: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", code }
}

struct ClientDeviceTvProfile: Encodable {
    let type_ = "device_tv_profile"
    let requestId: String
    let device: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", device }
}

/// `tag` absent: the host's level; `level` absent: restore the host default (no tag) or clear the focus override.
struct ClientDeviceTvSetLevel: Encodable {
    let type_ = "device_tv_set_level"
    let requestId: String
    let device: String
    let host: String
    let tag: String?
    let level: String?
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", device, host, tag, level }
}

// MARK: - Client verbs

struct ClientDevicePairStart: Encodable {
    let type_ = "device_pair_start"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}

struct ClientDevicePairCancel: Encodable {
    let type_ = "device_pair_cancel"
    let requestId: String
    let pairingId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", pairingId = "pairing_id" }
}

struct ClientDeviceList: Encodable {
    let type_ = "device_list"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}

struct ClientDeviceRevoke: Encodable {
    let type_ = "device_revoke"
    let requestId: String
    let device: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", device }
}

struct ClientOperatorPresence: Encodable {
    let type_ = "operator_presence"
    let state: String
    enum CodingKeys: String, CodingKey { case type_ = "type", state }
}

/// Step 1 of the Act grant (`act`) or its withdrawal (`watch`). Goes to the primary; no nonce.
struct ClientDeviceSetTier: Encodable {
    let type_ = "device_set_tier"
    let requestId: String
    let device: String
    /// `act` or `watch`.
    let tier: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", device, tier }
}

// The four verbs below are answered only for the verified app, so each echoes the connection's
// `operator_nonce`; the client builds them only when it has one.

struct ClientDeviceActAccept: Encodable {
    let type_ = "device_act_accept"
    let requestId: String
    let deviceId: String
    let keyId: String
    let accept: Bool
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", deviceId = "device_id", keyId = "key_id"
        case accept, operatorNonce = "operator_nonce"
    }
}

struct ClientDeviceActAcceptancesGet: Encodable {
    let type_ = "device_act_acceptances_get"
    let requestId: String
    let operatorNonce: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", operatorNonce = "operator_nonce" }
}

struct ClientDeviceActivityQuery: Encodable {
    let type_ = "device_activity_query"
    let requestId: String
    let operatorNonce: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id", operatorNonce = "operator_nonce" }
}

struct ClientFocusDeviceSendSet: Encodable {
    let type_ = "focus_device_send_set"
    let requestId: String
    let tag: String
    let open: Bool
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", tag, open, operatorNonce = "operator_nonce"
    }
}

struct ClientDeviceApprovalsSet: Encodable {
    let type_ = "device_approvals_set"
    let requestId: String
    let enabled: Bool
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", enabled, operatorNonce = "operator_nonce"
    }
}

struct ClientDeviceDecisionsSet: Encodable {
    let type_ = "device_decisions_set"
    let requestId: String
    let enabled: Bool
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", enabled, operatorNonce = "operator_nonce"
    }
}

struct ClientDeviceDecisionsGet: Encodable {
    let type_ = "device_decisions_get"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}

struct ClientDevicePerriSet: Encodable {
    let type_ = "device_perri_set"
    let requestId: String
    let enabled: Bool
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", enabled, operatorNonce = "operator_nonce"
    }
}

struct ClientDevicePerriGet: Encodable {
    let type_ = "device_perri_get"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}

struct ClientDeviceSessionsSet: Encodable {
    let type_ = "device_sessions_set"
    let requestId: String
    let enabled: Bool
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", enabled, operatorNonce = "operator_nonce"
    }
}

struct ClientDeviceSessionsGet: Encodable {
    let type_ = "device_sessions_get"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}

struct ClientDeviceApprovalsGet: Encodable {
    let type_ = "device_approvals_get"
    let requestId: String
    enum CodingKeys: String, CodingKey { case type_ = "type", requestId = "request_id" }
}
