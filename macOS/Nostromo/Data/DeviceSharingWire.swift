import Foundation

// The device-sharing frames (`device_sharing_v1`): which of this Mac's sessions a paired device can reach, and
// why not. Local only. Every enum decodes an unknown word to a safe value and never fails the frame: the
// daemon may add a code, and the app must keep working.

/// How a click or key press confirmed a loosening. Absent for a tightening.
enum SharingGesture: String, Encodable, Equatable {
    case click, key, voiceover
}

enum SharingActionWire: String, Encodable, Equatable {
    case share, keep
}

/// What a session's devices can do. An unknown word reads as the most closed state.
enum SharingAccess: String, Equatable {
    case macOnly = "mac_only", read, send
}

enum SharingShared: String, Equatable {
    case none, byDefault = "by_default", byYou = "by_you"
}

/// The button the daemon offers for a session.
enum SharingOffer: String, Equatable {
    case share, keep, none
}

enum SharingAvailable: String, Equatable {
    case yes, workEgress = "work_egress", noUplink = "no_uplink"
    /// A word this app does not know: sharing is treated as unavailable.
    case unknown
}

enum SharingHealth: String, Equatable {
    case ok
    case sensitiveListUnreadable = "sensitive_list_unreadable"
    case sharingChoicesUnreadable = "sharing_choices_unreadable"
    case notSaved = "not_saved"
    case unknown
}

enum SharingBlockerCode: String, Equatable {
    case remoteShell = "remote_shell", remoteShellFollowing = "remote_shell_following", propagated
    case workItem = "work_item", seeded, resumedSensitive = "resumed_sensitive"
    case recordRecovery = "record_recovery", noReasonRecorded = "no_reason_recorded"
    case keptByYou = "kept_by_you", protectedRepo = "protected_repo", hostNotSharing = "host_not_sharing"
    case workEgress = "work_egress", sensitiveListUnreadable = "sensitive_list_unreadable"
    case sharingChoicesUnreadable = "sharing_choices_unreadable"
    case unknown
}

enum SharingMarkCode: String, Equatable, CaseIterable {
    case remoteShell = "remote_shell", propagated, workItem = "work_item", seeded, restricted
    case builtInAgent = "built_in_agent", resumedSensitive = "resumed_sensitive"
    case recordRecovery = "record_recovery", noReasonRecorded = "no_reason_recorded"
    case unknown
}

enum SharingSendBlocker: String, Equatable {
    case focusSwitchOff = "focus_switch_off", noDeviceAccepted = "no_device_accepted", unknown
}

private func decodeWord<K: CodingKey, T: RawRepresentable>(_ c: KeyedDecodingContainer<K>, _ key: K,
                                                           fallback: T) -> T where T.RawValue == String {
    ((try? c.decodeIfPresent(String.self, forKey: key)) ?? nil).flatMap { T(rawValue: $0) } ?? fallback
}

private let sharingFormatterFraction: ISO8601DateFormatter = {
    let f = ISO8601DateFormatter()
    f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
    return f
}()
private let sharingFormatterBasic = ISO8601DateFormatter()

private func decodeDate<K: CodingKey>(_ c: KeyedDecodingContainer<K>, _ key: K) -> Date? {
    guard let text = (try? c.decodeIfPresent(String.self, forKey: key)) ?? nil else { return nil }
    return sharingFormatterBasic.date(from: text) ?? sharingFormatterFraction.date(from: text)
}

struct SharingBlockerWire: Decodable, Equatable {
    let code: SharingBlockerCode
    let at: Date?
    let env: String?
    let repo: String?
    let fromRemoteShell: Bool

    enum CodingKeys: String, CodingKey { case code, at, env, repo, fromRemoteShell = "from_remote_shell" }

    init(code: SharingBlockerCode, at: Date? = nil, env: String? = nil, repo: String? = nil,
         fromRemoteShell: Bool = false) {
        self.code = code; self.at = at; self.env = env; self.repo = repo; self.fromRemoteShell = fromRemoteShell
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        code = decodeWord(c, CodingKeys.code, fallback: .unknown)
        at = decodeDate(c, CodingKeys.at)
        env = (try? c.decodeIfPresent(String.self, forKey: .env)) ?? nil
        repo = (try? c.decodeIfPresent(String.self, forKey: .repo)) ?? nil
        fromRemoteShell = ((try? c.decodeIfPresent(Bool.self, forKey: .fromRemoteShell)) ?? nil) ?? false
    }
}

struct SharingMarkWire: Decodable, Equatable {
    let code: SharingMarkCode
    let at: Date?
    let env: String?
    let fromRemoteShell: Bool

    enum CodingKeys: String, CodingKey { case code, at, env, fromRemoteShell = "from_remote_shell" }

    init(code: SharingMarkCode, at: Date? = nil, env: String? = nil, fromRemoteShell: Bool = false) {
        self.code = code; self.at = at; self.env = env; self.fromRemoteShell = fromRemoteShell
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        code = decodeWord(c, CodingKeys.code, fallback: .unknown)
        at = decodeDate(c, CodingKeys.at)
        env = (try? c.decodeIfPresent(String.self, forKey: .env)) ?? nil
        fromRemoteShell = ((try? c.decodeIfPresent(Bool.self, forKey: .fromRemoteShell)) ?? nil) ?? false
    }
}

struct SessionSharingWire: Decodable, Equatable {
    let tag: String
    let access: SharingAccess
    let shared: SharingShared
    let sharedAt: Date?
    let keptAt: Date?
    let action: SharingOffer
    let blockers: [SharingBlockerWire]
    let marks: [SharingMarkWire]
    let sendBlockers: [SharingSendBlocker]

    enum CodingKeys: String, CodingKey {
        case tag, access, shared, sharedAt = "shared_at", keptAt = "kept_at", action, blockers, marks
        case sendBlockers = "send_blockers"
    }

    init(tag: String, access: SharingAccess, shared: SharingShared = .none, sharedAt: Date? = nil,
         keptAt: Date? = nil, action: SharingOffer = .none, blockers: [SharingBlockerWire] = [],
         marks: [SharingMarkWire] = [], sendBlockers: [SharingSendBlocker] = []) {
        self.tag = tag; self.access = access; self.shared = shared; self.sharedAt = sharedAt; self.keptAt = keptAt
        self.action = action; self.blockers = blockers; self.marks = marks; self.sendBlockers = sendBlockers
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        tag = try c.decode(String.self, forKey: .tag)
        access = decodeWord(c, CodingKeys.access, fallback: .macOnly)
        shared = decodeWord(c, CodingKeys.shared, fallback: .none)
        sharedAt = decodeDate(c, .sharedAt)
        keptAt = decodeDate(c, .keptAt)
        action = decodeWord(c, CodingKeys.action, fallback: .none)
        blockers = (try? c.decodeIfPresent([SharingBlockerWire].self, forKey: .blockers)) ?? []
        marks = (try? c.decodeIfPresent([SharingMarkWire].self, forKey: .marks)) ?? []
        let words = (try? c.decodeIfPresent([String].self, forKey: .sendBlockers)) ?? []
        sendBlockers = words.map { SharingSendBlocker(rawValue: $0) ?? .unknown }
    }

    /// Whether this session shows output from a production shell, in a blocker or a mark: the confirmation
    /// then carries the production-shell warning.
    var touchesRemoteShell: Bool {
        blockers.contains { $0.code == .remoteShell || $0.code == .remoteShellFollowing || $0.fromRemoteShell }
            || marks.contains { $0.code == .remoteShell || $0.fromRemoteShell }
    }
}

struct SharingSettingWire: Decodable, Equatable {
    let shareSessionsWithDevices: Bool
    let alsoShareRemoteShellSessions: Bool
    let alsoShareUnreasonedMarks: Bool

    enum CodingKeys: String, CodingKey {
        case shareSessionsWithDevices = "share_sessions_with_devices"
        case alsoShareRemoteShellSessions = "also_share_remote_shell_sessions"
        case alsoShareUnreasonedMarks = "also_share_unreasoned_marks"
    }

    init(share: Bool = false, remoteShell: Bool = false, unreasoned: Bool = false) {
        shareSessionsWithDevices = share; alsoShareRemoteShellSessions = remoteShell
        alsoShareUnreasonedMarks = unreasoned
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        shareSessionsWithDevices = ((try? c.decodeIfPresent(Bool.self, forKey: .shareSessionsWithDevices)) ?? nil) ?? false
        alsoShareRemoteShellSessions = ((try? c.decodeIfPresent(Bool.self, forKey: .alsoShareRemoteShellSessions)) ?? nil) ?? false
        alsoShareUnreasonedMarks = ((try? c.decodeIfPresent(Bool.self, forKey: .alsoShareUnreasonedMarks)) ?? nil) ?? false
    }
}

/// `device_sharing_state.state`.
struct DeviceSharingStateWire: Decodable, Equatable {
    let setting: SharingSettingWire
    let available: SharingAvailable
    let health: SharingHealth
    let uplinkConnected: Bool
    let sessions: [SessionSharingWire]
    /// How many entries of `sessions` could not be read and were left out (one bad entry never blanks the rest).
    let droppedSessions: Int

    enum CodingKeys: String, CodingKey {
        case setting, available, health, uplinkConnected = "uplink_connected", sessions
    }

    init(setting: SharingSettingWire = SharingSettingWire(), available: SharingAvailable = .yes,
         health: SharingHealth = .ok, uplinkConnected: Bool = true, sessions: [SessionSharingWire] = [],
         droppedSessions: Int = 0) {
        self.setting = setting; self.available = available; self.health = health
        self.uplinkConnected = uplinkConnected; self.sessions = sessions; self.droppedSessions = droppedSessions
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        setting = try c.decode(SharingSettingWire.self, forKey: .setting)
        available = decodeWord(c, CodingKeys.available, fallback: .unknown)
        health = decodeWord(c, CodingKeys.health, fallback: .unknown)
        uplinkConnected = ((try? c.decodeIfPresent(Bool.self, forKey: .uplinkConnected)) ?? nil) ?? false
        let entries = (try? c.decodeIfPresent([LossySession].self, forKey: .sessions)) ?? []
        sessions = entries.compactMap(\.value)
        droppedSessions = entries.count - sessions.count
    }
}

/// One element of `sessions`: a bad entry reads as nil instead of failing the whole array.
private struct LossySession: Decodable {
    let value: SessionSharingWire?
    init(from decoder: Decoder) throws { value = try? SessionSharingWire(from: decoder) }
}

/// A whole `device_sharing_state` frame.
struct DeviceSharingStateFrame: Decodable, Equatable {
    let state: DeviceSharingStateWire
}

/// `device_sharing_result`: the outcome of a sharing verb, to the connection that asked.
struct DeviceSharingResultWire: Decodable, Equatable {
    let requestId: String
    let ok: Bool
    let code: String?

    enum CodingKeys: String, CodingKey { case requestId = "request_id", ok, code }

    init(requestId: String, ok: Bool, code: String? = nil) {
        self.requestId = requestId; self.ok = ok; self.code = code
    }
}

// MARK: - Client verbs (the operator nonce is echoed on each)

struct ClientDeviceSharingGet: Encodable {
    let type_ = "device_sharing_get"
    let operatorNonce: String
    enum CodingKeys: String, CodingKey { case type_ = "type", operatorNonce = "operator_nonce" }
}

struct ClientDeviceSharingSet: Encodable {
    let type_ = "device_sharing_set"
    let requestId: String
    let shareSessionsWithDevices: Bool
    let alsoShareRemoteShellSessions: Bool
    let gesture: SharingGesture?
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", gesture, operatorNonce = "operator_nonce"
        case shareSessionsWithDevices = "share_sessions_with_devices"
        case alsoShareRemoteShellSessions = "also_share_remote_shell_sessions"
    }
}

struct ClientSessionSharingSet: Encodable {
    let type_ = "session_sharing_set"
    let requestId: String
    let tag: String
    let action: SharingActionWire
    let gesture: SharingGesture?
    let operatorNonce: String
    enum CodingKeys: String, CodingKey {
        case type_ = "type", requestId = "request_id", tag, action, gesture, operatorNonce = "operator_nonce"
    }
}
