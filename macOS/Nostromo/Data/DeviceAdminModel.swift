import Combine
import Foundation

/// What the model needs of the daemon connection. `NostromodClient` is the real one; tests pass a fake.
/// Every verb goes over the existing Unix socket to the local daemon (which relays to the primary).
protocol DeviceAdminTransport: AnyObject {
    func devicePairStart(requestId: String)
    func devicePairCancel(requestId: String, pairingId: String)
    func deviceList(requestId: String)
    func deviceRevoke(requestId: String, device: String)
    /// Step 1 of the Act grant (`act`) or its withdrawal (`watch`).
    func deviceSetTier(requestId: String, device: String, tier: String)
    /// The verbs below go to this Mac's own daemon with the connection's operator nonce. False: nothing was
    /// sent (no nonce, no connection, or an older daemon).
    @discardableResult func deviceActAccept(requestId: String, deviceId: String, keyId: String, accept: Bool) -> Bool
    @discardableResult func deviceActAcceptancesGet(requestId: String) -> Bool
    @discardableResult func deviceActivityQuery(requestId: String) -> Bool
    @discardableResult func focusDeviceSendSet(requestId: String, tag: String, open: Bool) -> Bool
}

/// Defaults so a transport that predates the Act verbs (a test double) still conforms: it sends nothing.
extension DeviceAdminTransport {
    func deviceSetTier(requestId: String, device: String, tier: String) {}
    func deviceActAccept(requestId: String, deviceId: String, keyId: String, accept: Bool) -> Bool { false }
    func deviceActAcceptancesGet(requestId: String) -> Bool { false }
    func deviceActivityQuery(requestId: String) -> Bool { false }
    func focusDeviceSendSet(requestId: String, tag: String, open: Bool) -> Bool { false }
}

extension NostromodClient: DeviceAdminTransport {}

/// Every sentence the device windows show. One place, so the Q2 rule (nothing mentions mail,
/// calendar or todos except the one Pair-window line) can be checked by a scan.
enum DeviceAdminCopy {
    static let sharingLine = "Mail, calendar and todos aren't shared from your Macs in this version."
    static let unreachable = "Can't reach your Nostromo server, so this Mac can't make a pairing code right now."
    static let unreachableList = "Can't reach your Nostromo server."
    static let lostConnection = "Lost the connection to your Nostromo server, so this code no longer works."
    static let waitingForServer = "Waiting for the server\u{2026}"
    static let expired = "This code expired"
    static let lockedOut = "Too many wrong attempts. This code is no longer valid"
    static let saveFailed = "The device paired but couldn't be saved. Make a new code and try again."
    static let issueFailed = "Couldn't make a pairing code. Try again."
    static let readOnly = "Changes are turned off on this Mac."
    static let off = "Device management is turned off on this Mac."
    static let wasConnected = "Disconnected just now"
    static let wasNotConnected = "Wasn't connected. It will be refused the next time it tries."
    static let replaced = "Replaced by re-pairing"
    static let notAUserAction = "That didn't come from a click or key press in this window, so nothing was sent. Try again."

    static func pairingOff(pairFrom: [String]) -> String {
        let command = "run `nostromo device pair` on your server."
        guard let host = pairFrom.first else { return "Pairing new devices is turned off on this Mac. Pair by running `nostromo device pair` on your server." }
        return "Pairing new devices is turned off on this Mac. Pair from \(host) or \(command)"
    }

    static func revokeConfirmation(name: String) -> String {
        "Revoke \(name)? It will be disconnected immediately and will need to pair again."
    }

    static func paired(name: String) -> String { "Paired: \(name)" }

    // MARK: Act (device actions)

    static let notConfirmed = "Not confirmed in 10 minutes"
    static let contested = "Two devices answered: raise again"
    static let badProofs = "Confirmation failed three times: raise again"
    static let stopAccepting = "Stop accepting"
    static let activityEmpty = "No device activity in the last 35 days."
    static let cantAcceptHere = "This Mac can't take that right now. Reopen the window and try again."

    static func allowToAct(name: String) -> String { "Allow \(name) to act" }
    static func stopActing(name: String) -> String { "Stop \(name) acting" }
    static func canAct(fingerprint: String?) -> String {
        "Can act" + (fingerprint.map { " \u{00B7} Key \($0)" } ?? "")
    }

    static func waitingToConfirm(name: String, remaining: TimeInterval) -> String {
        let s = max(0, Int(remaining.rounded(.up)))
        return "Waiting for \(name) to confirm with Face ID \u{00B7} \(s / 60):" + String(format: "%02d", s % 60) + " left"
    }

    static func canSendHere(_ names: [String]) -> String {
        switch names.count {
        case 0: return ""
        case 1: return "\(names[0]) can send here"
        default: return names.joined(separator: ", ") + " can send here"
        }
    }

    static func letSend(name: String, host: String) -> String { "Let \(name) send to sessions on \(host)" }
    static func key(_ fingerprint: String) -> String { "Key \(fingerprint)" }
    static let checkKey = "check it matches Settings \u{203A} Sending on the iPhone"
    static func similarName(_ other: String) -> String {
        "Its name is close to \(other), another device you have paired. Check the key before you accept."
    }

    /// What the Device activity table calls an entry's kind.
    static func activityKind(_ kind: String) -> String {
        switch kind {
        case "sent_message": return "Sent a message"
        case "answered_question": return "Answered a question"
        case "stopped_turn": return "Stopped a turn"
        case "refused_action": return "Refused an action"
        case "status": return "Checked status"
        default: return kind
        }
    }

    /// The result or refusal reason, in words.
    static func activityResult(_ entry: DeviceActivityEntryWire) -> String {
        var text: String
        if let reason = entry.reason {
            text = reasonText(reason)
        } else if let result = entry.result {
            text = resultText(result)
        } else {
            text = ""
        }
        if entry.suppressed > 0 { text += (text.isEmpty ? "" : " ") + "(+\(entry.suppressed) more refused)" }
        return text
    }

    private static func resultText(_ result: String) -> String {
        switch result {
        case "received": return "Received"
        case "queued": return "Queued"
        case "delivered": return "Delivered"
        case "taken_back": return "Taken back"
        case "stopped": return "Stopped"
        case "not_running": return "Nothing was running"
        case "refused": return "Refused"
        case "answered": return "Answered"
        case "answered_elsewhere": return "Answered elsewhere"
        case "lost": return "Lost"
        default: return result.replacingOccurrences(of: "_", with: " ").capitalized
        }
    }

    private static func reasonText(_ reason: String) -> String {
        switch reason {
        case "not_act": return "Refused: not allowed to act"
        case "revoked": return "Refused: device revoked"
        case "not_accepted": return "Refused: not accepted on this Mac"
        case "bad_proof": return "Refused: bad signature"
        case "expired": return "Refused: too old"
        case "clock_skew": return "Refused: clock off"
        case "rate_limited": return "Refused: too many"
        case "focus_closed": return "Refused: focus closed to devices"
        case "not_answerable": return "Refused: not a question a device can answer"
        case "too_long": return "Refused: too long"
        case "slash_command": return "Refused: slash command"
        case "file_mention": return "Refused: file mention"
        case "stopped_on_host": return "Dropped: stopped on this Mac"
        case "session_ended": return "Dropped: session ended"
        default: return "Refused: " + reason.replacingOccurrences(of: "_", with: " ")
        }
    }

    /// The unavailable sentence for a state where no code can be made.
    static func blocked(_ availability: DeviceAdminModel.Availability, pairFrom: [String]) -> String {
        switch availability {
        case .available: return ""
        case .serverUnreachable, .daemonNotRunning: return unreachable
        case .revokeOnly: return pairingOff(pairFrom: pairFrom)
        case .readOnly: return readOnly
        case .off: return off
        }
    }

    static func countdown(until expiresAt: Date, now: Date = Date()) -> String {
        let s = max(0, Int(expiresAt.timeIntervalSince(now).rounded(.up)))
        return "Expires in \(s / 60):" + String(format: "%02d", s % 60)
    }

    /// `123456` → `123 456`.
    static func groupedCode(_ code: String) -> String {
        stride(from: 0, to: code.count, by: 3).map { i -> String in
            let start = code.index(code.startIndex, offsetBy: i)
            return String(code[start..<code.index(start, offsetBy: min(3, code.count - i))])
        }.joined(separator: " ")
    }

    static func lastSeen(_ device: DeviceSummary, now: Date = Date()) -> String {
        if device.connected { return "Connected now" }
        guard let seen = device.lastSeenAt else { return "Never connected" }
        let f = RelativeDateTimeFormatter()
        f.unitsStyle = .full
        return "Last seen " + f.localizedString(for: seen, relativeTo: now)
    }

    static func revokedLabel(_ device: DeviceSummary, now: Date = Date()) -> String {
        if device.revokedBy == "replaced" { return replaced }
        guard let at = device.revokedAt else { return "" }
        let f = RelativeDateTimeFormatter()
        f.unitsStyle = .full
        return "Revoked " + f.localizedString(for: at, relativeTo: now)
    }
}

/// A pairing the daemon issued to this model. Never printed: `description` hides the code.
struct DevicePairingInfo: Equatable, CustomStringConvertible, CustomDebugStringConvertible {
    let pairingId: String
    let code: String
    let serverUrl: String
    let expiresAt: Date
    var description: String { "DevicePairingInfo(<redacted>)" }
    var debugDescription: String { description }
}

/// Device administration as the Mac app shows it: the device list, and the one pairing session the Pair
/// window runs. Holds no wire detail; the daemon relays to the primary, and refusals arrive as frames.
final class DeviceAdminModel: ObservableObject {

    enum Availability: Equatable {
        case available, serverUnreachable, daemonNotRunning, revokeOnly, readOnly, off
    }

    enum PairState: Equatable {
        case idle
        case issuing
        case showing(DevicePairingInfo)
        case paired(name: String)
        case expired
        case lockedOut
        case connectionLost
        /// The code was redeemed but the device could not be saved.
        case failed
        /// The primary or the daemon refused to make a code (or the pairing ended in a way this build does
        /// not know): the generic "couldn't make a pairing code" sentence.
        case issueFailed
        /// No code can be made; the window says why, from `adminAvailability`.
        case blocked
    }

    @Published private(set) var devices: [DeviceSummary] = []
    @Published private(set) var hasList = false
    @Published private(set) var level: DeviceAdminLevelWire?
    @Published private(set) var connected = false
    @Published private(set) var devicesSupported = false
    @Published private(set) var lastError: String?
    /// Why the last Pair or Revoke press sent nothing (it was not a person's own input); nil otherwise.
    @Published private(set) var gestureNotice: String?
    @Published private(set) var pair: PairState = .idle
    /// Per-device text after a revoke, keyed by device id.
    @Published private(set) var revokeStatus: [String: String] = [:]
    /// This Mac's daemon's devices waiting for acceptance and accepted (nil until it answers).
    @Published private(set) var acceptances: DeviceActAcceptancesWire?
    /// The Device activity log, newest first.
    @Published private(set) var activity: [DeviceActivityEntryWire] = []
    /// Show only this device's activity (a device id); nil shows all.
    @Published var activityFilter: String?
    /// Focus tags whose device messages are switched off here.
    @Published private(set) var closedFocuses: Set<String> = []
    /// Devices (by name) attached to a focus and accepted here, by focus tag.
    @Published private(set) var presence: [String: [String]] = [:]
    /// Why the last Accept or Stop accepting sent nothing; nil otherwise.
    @Published private(set) var acceptNotice: String?
    /// How each device's last raise ended, until it is raised again: lapsed or contested.
    @Published private(set) var raiseOutcome: [String: RaiseOutcome] = [:]

    enum RaiseOutcome: Equatable { case lapsed, contested, badProofs }

    /// What the Devices window says about one phone's or iPad's Act.
    enum ActStatus: Equatable {
        case watch
        case pending(remaining: TimeInterval)
        case act(fingerprint: String?)
        case lapsed
        case contested
        case badProofs
    }

    /// How long a raise waits for the device (the daemon's own limit, 10 minutes).
    static let raiseWindow: TimeInterval = 10 * 60

    private weak var transport: DeviceAdminTransport?
    private let makeId: () -> String
    private let now: () -> Date
    /// When each device was first seen with an open raise (or when this Mac raised it).
    private var pendingSince: [String: Date] = [:]
    /// Why the primary just voided a raise (`act_contested`, `act_bad_proofs`); the `devices` frame that
    /// follows shows the device back on Watch.
    private var voidReason: RaiseOutcome?
    private var pendingPairRequest: String?
    private var cancelledPairRequests = Set<String>()
    private var pendingRevokes: [String: String] = [:]

    init(transport: DeviceAdminTransport?, makeId: @escaping () -> String = { UUID().uuidString },
         now: @escaping () -> Date = Date.init) {
        self.transport = transport
        self.makeId = makeId
        self.now = now
    }

    // MARK: State

    var adminAvailability: Availability {
        if !connected { return .daemonNotRunning }
        if !devicesSupported || lastError == "server_unreachable" { return .serverUnreachable }
        switch level?.level {
        case nil: return lastError == "not_permitted_on_this_mac" ? .revokeOnly : .available
        case "full": return .available
        case "revoke_only": return .revokeOnly
        case "off": return .off
        // `read_only`, and any level this build does not know: never open a control for it.
        default: return .readOnly
        }
    }

    var pairFrom: [String] { level?.pairFrom ?? [] }

    var canPair: Bool { adminAvailability == .available }
    var canRevoke: Bool { adminAvailability == .available || adminAvailability == .revokeOnly }
    /// Raising Act needs this Mac's admin level to be `full`.
    var canRaise: Bool { adminAvailability == .available }
    /// Withdrawing Act is allowed from `revoke_only` up, like Revoke.
    var canWithdraw: Bool { canRevoke }
    /// New Code works only while the connection is up and this Mac may pair.
    var canRequestNewCode: Bool { canPair }

    var activeDevices: [DeviceSummary] { devices.filter { !$0.isRevoked } }
    var revokedDevices: [DeviceSummary] {
        devices.filter(\.isRevoked).sorted { ($0.revokedAt ?? .distantPast) > ($1.revokedAt ?? .distantPast) }
    }

    // MARK: Connection

    func connectionChanged(connected: Bool, devicesSupported: Bool) {
        self.connected = connected
        self.devicesSupported = connected && devicesSupported
        lastError = nil
        pendingRevokes.removeAll()
        if !connected {
            level = nil
            switch pair {
            case .issuing, .showing: pair = .connectionLost
            default: break
            }
            pendingPairRequest = nil
        }
    }

    // MARK: Pairing

    /// Ask for a code. `gesture` is the verdict of `HumanGesture.permit`; anything but a person's own
    /// input sends nothing.
    func beginPairing(gesture: HumanGestureVerdict) {
        let availability = adminAvailability
        guard availability == .available else {
            pair = .blocked
            probeIfStale(availability)
            return
        }
        guard case .human = gesture else {
            refuseGesture()
            return
        }
        gestureNotice = nil
        cancelOpenPairing()
        let id = makeId()
        pendingPairRequest = id
        pair = .issuing
        transport?.devicePairStart(requestId: id)
    }

    /// Cancel and forget the open pairing (the window closed, or Cancel). Leaves nothing open.
    func cancelPairing() {
        cancelOpenPairing()
        pair = .idle
    }

    private func cancelOpenPairing() {
        if case .showing(let info) = pair {
            transport?.devicePairCancel(requestId: makeId(), pairingId: info.pairingId)
        }
        if let pending = pendingPairRequest {
            cancelledPairRequests.insert(pending)
            pendingPairRequest = nil
        }
    }

    /// The Pair window came to the front. After a refusal or an unreachable answer, ask again: the answer
    /// tells whether the server is back (or still gone).
    func windowBecameKey() {
        probeIfStale(adminAvailability)
    }

    /// While the Pair window waits for the server, ask again (it calls this every few seconds). Nothing is
    /// asked once the window is closed (`idle`).
    func probeWhileWaiting() {
        guard lastError == "server_unreachable", pair != .idle else { return }
        requestList()
    }

    // MARK: Devices

    func requestList() {
        guard connected, devicesSupported else { return }
        transport?.deviceList(requestId: makeId())
    }

    func revoke(deviceId: String, gesture: HumanGestureVerdict) {
        guard case .human = gesture else {
            refuseGesture()
            return
        }
        guard canRevoke else { return }
        gestureNotice = nil
        let id = makeId()
        pendingRevokes[id] = deviceId
        revokeStatus[deviceId] = "Revoking\u{2026}"
        transport?.deviceRevoke(requestId: id, device: deviceId)
    }

    // MARK: Act

    /// Where `device`'s Act stands, for its row.
    func actStatus(of device: DeviceSummary) -> ActStatus {
        switch device.actTier {
        case .act: return .act(fingerprint: device.actKeyFingerprint)
        case .pending:
            let since = pendingSince[device.id] ?? now()
            let left = Self.raiseWindow - now().timeIntervalSince(since)
            return left > 0 ? .pending(remaining: left) : .lapsed
        case .watch:
            switch raiseOutcome[device.id] {
            case .lapsed: return .lapsed
            case .contested: return .contested
            case .badProofs: return .badProofs
            case nil: return .watch
            }
        }
    }

    /// Step 1: ask the primary to raise `deviceId` to Act. Nothing changes for the device until it confirms.
    func raiseAct(deviceId: String, gesture: HumanGestureVerdict) {
        guard case .human = gesture else { return refuseGesture() }
        guard canRaise, let device = devices.first(where: { $0.id == deviceId }),
              !device.isRevoked, device.canHoldAct, device.actTier != .act else { return }
        gestureNotice = nil
        raiseOutcome[deviceId] = nil
        pendingSince[deviceId] = now()
        transport?.deviceSetTier(requestId: makeId(), device: deviceId, tier: "act")
    }

    /// Take Act away (or cancel an open raise). Allowed from `revoke_only` up.
    func withdrawAct(deviceId: String, gesture: HumanGestureVerdict) {
        guard case .human = gesture else { return refuseGesture() }
        guard canWithdraw else { return }
        gestureNotice = nil
        raiseOutcome[deviceId] = nil
        pendingSince[deviceId] = nil
        transport?.deviceSetTier(requestId: makeId(), device: deviceId, tier: "watch")
    }

    func requestAcceptances() {
        guard connected else { return }
        transport?.deviceActAcceptancesGet(requestId: makeId())
    }

    /// Accept exactly the entry the human saw (device id and key id): a key that changed in between is
    /// refused by the daemon (`key_changed`). Sent only with the connection's operator nonce.
    func accept(deviceId: String, keyId: String, gesture: HumanGestureVerdict) {
        sendAccept(deviceId: deviceId, keyId: keyId, accept: true, gesture: gesture)
    }

    /// Withdraw this Mac's acceptance of an accepted device.
    func stopAccepting(deviceId: String, gesture: HumanGestureVerdict) {
        guard let entry = acceptances?.accepted.first(where: { $0.deviceId == deviceId }) else { return }
        sendAccept(deviceId: deviceId, keyId: entry.keyId, accept: false, gesture: gesture)
    }

    private func sendAccept(deviceId: String, keyId: String, accept: Bool, gesture: HumanGestureVerdict) {
        guard case .human = gesture else { return refuseGesture() }
        guard connected else { return }
        gestureNotice = nil
        let sent = transport?.deviceActAccept(requestId: makeId(), deviceId: deviceId, keyId: keyId, accept: accept) ?? false
        acceptNotice = sent ? nil : DeviceAdminCopy.cantAcceptHere
    }

    /// A pending device whose name is close to, but not the same as, another device's: a lookalike a person
    /// could mistake for the real one. Compared ignoring case, spaces and punctuation.
    func similarDeviceName(for entry: DeviceActEntryWire) -> String? {
        let mine = Self.normalized(entry.name)
        guard !mine.isEmpty else { return nil }
        let others = activeDevices.filter { $0.id != entry.deviceId }.map(\.name)
            + (acceptances?.accepted ?? []).filter { $0.deviceId != entry.deviceId }.map(\.name)
        return others.first { other in
            let theirs = Self.normalized(other)
            return !theirs.isEmpty && (mine == theirs || Self.editDistance(mine, theirs) <= 2)
        }
    }

    private static func normalized(_ name: String) -> String {
        String(name.lowercased().unicodeScalars.filter { CharacterSet.alphanumerics.contains($0) })
    }

    /// Levenshtein distance (inputs are short device names).
    private static func editDistance(_ a: String, _ b: String) -> Int {
        let a = Array(a), b = Array(b)
        var row = Array(0...b.count)
        for i in 0..<a.count {
            var prev = row[0]
            row[0] = i + 1
            for j in 0..<b.count {
                let above = row[j + 1]
                row[j + 1] = a[i] == b[j] ? prev : min(prev, above, row[j]) + 1
                prev = above
            }
        }
        return row[b.count]
    }

    // MARK: Device activity

    func requestActivity() {
        guard connected else { return }
        transport?.deviceActivityQuery(requestId: makeId())
    }

    /// The log as the table shows it: newest first, narrowed to `activityFilter`.
    var visibleActivity: [DeviceActivityEntryWire] {
        activity.filter { activityFilter == nil || $0.deviceId == activityFilter }
    }

    struct ActivityDevice: Identifiable, Equatable {
        let id: String
        let name: String
    }

    /// The devices that appear in the log, by name, for the filter.
    var activityDevices: [ActivityDevice] {
        var seen = Set<String>(), out: [ActivityDevice] = []
        for e in activity where seen.insert(e.deviceId).inserted { out.append(ActivityDevice(id: e.deviceId, name: e.deviceName)) }
        return out.sorted { $0.name.localizedCaseInsensitiveCompare($1.name) == .orderedAscending }
    }

    // MARK: Per focus

    func isFocusOpenToDevices(_ tag: String) -> Bool { !closedFocuses.contains(tag) }

    /// The device names on `tag` ("iPhone can send here"), or nil.
    func presenceLabel(for tag: String) -> String? {
        guard let names = presence[tag], !names.isEmpty else { return nil }
        return DeviceAdminCopy.canSendHere(names)
    }

    /// Switch device messages on or off for one focus. Switching them **on** is the permissive direction and
    /// needs a human gesture; switching them off never does. Sent only with the operator nonce.
    func setFocusSend(tag: String, open: Bool, gesture: HumanGestureVerdict) {
        if open, case .refused = gesture { return refuseGesture() }
        guard connected else { return }
        _ = transport?.focusDeviceSendSet(requestId: makeId(), tag: tag, open: open)
    }

    // MARK: Frames

    func handle(_ msg: ServerMsg) {
        switch msg {
        case .devicePairing(let w): handlePairing(w)
        case .devicePairOutcome(let w): handleOutcome(w)
        case .devices(let w):
            trackRaises(to: w.devices)
            devices = w.devices
            hasList = true
            if lastError == "server_unreachable" { lastError = nil }
            settleBlockedPair()
        case .deviceRevoked(let w):
            guard pendingRevokes.removeValue(forKey: w.requestId) != nil else { return }
            revokeStatus[w.deviceId] = w.wasConnected ? DeviceAdminCopy.wasConnected : DeviceAdminCopy.wasNotConnected
        case .deviceAdminError(let w): handleError(w)
        case .deviceActAcceptances(let w): acceptances = w
        case .deviceActivity(let w): activity = w.entries.sorted { $0.ts > $1.ts }
        case .focusDevicePresence(let w):
            if w.devices.isEmpty { presence[w.tag] = nil } else { presence[w.tag] = w.devices }
        case .focusDeviceGates(let w): closedFocuses = Set(w.closed)
        case .deviceAdminLevel(let w):
            level = w
            if lastError == "not_permitted_on_this_mac" || lastError == "server_unreachable" { lastError = nil }
            settleBlockedPair()
        default: break
        }
    }

    private func handlePairing(_ w: DevicePairingWire) {
        if cancelledPairRequests.remove(w.requestId) != nil {
            // The window closed before the code arrived: it must not stay open on the primary.
            transport?.devicePairCancel(requestId: makeId(), pairingId: w.pairingId)
            return
        }
        guard w.requestId == pendingPairRequest, case .issuing = pair else { return }
        pendingPairRequest = nil
        pair = .showing(DevicePairingInfo(pairingId: w.pairingId, code: w.code, serverUrl: w.serverUrl,
                                          expiresAt: w.expiresAt))
    }

    private func handleOutcome(_ w: DevicePairOutcomeWire) {
        guard case .showing(let info) = pair, info.pairingId == w.pairingId else { return }
        switch w.outcome {
        case .paired: pair = .paired(name: w.name ?? "")
        case .expired: pair = .expired
        case .cancelled: pair = .idle
        case .lockedOut: pair = .lockedOut
        case .connectionLost:
            // On a satellite the local socket stays up while the uplink to the primary is gone: nothing can be
            // asked of the server until an answer comes back (D3).
            pair = .connectionLost
            lastError = "server_unreachable"
            requestList()
        case .failed: pair = .failed
        case .unknown: pair = .issueFailed
        }
    }

    private func handleError(_ w: DeviceAdminErrorWire) {
        switch w.reason {
        case "act_contested": voidReason = .contested; return
        case "act_bad_proofs": voidReason = .badProofs; return
        default: break
        }
        if w.requestId == pendingPairRequest {
            pendingPairRequest = nil
            switch w.reason {
            case "server_unreachable", "not_permitted_on_this_mac":
                lastError = w.reason
                pair = .blocked
            default:
                // `too_many_pairings`, `devices_unavailable`, or a reason this build does not know.
                pair = .issueFailed
            }
            return
        }
        cancelledPairRequests.remove(w.requestId)
        if let deviceId = pendingRevokes.removeValue(forKey: w.requestId) {
            switch w.reason {
            case "server_unreachable":
                lastError = w.reason
                revokeStatus[deviceId] = nil
            case "not_permitted_on_this_mac":
                revokeStatus[deviceId] = DeviceAdminCopy.readOnly
            case "unknown_device":
                revokeStatus[deviceId] = "This device is already gone."
            default:
                revokeStatus[deviceId] = "Couldn't revoke this device. Try again."
            }
            return
        }
        if w.reason == "server_unreachable" || w.reason == "connection_lost" { lastError = "server_unreachable" }
    }

    /// A raise that ended without Act: after the window it lapsed; or the primary said it voided it
    /// (a second device answered, or three bad confirmations). A withdraw by this Mac forgets the raise
    /// first, so it shows neither.
    private func trackRaises(to new: [DeviceSummary]) {
        for device in new {
            switch device.actTier {
            case .pending:
                if pendingSince[device.id] == nil { pendingSince[device.id] = now() }
                raiseOutcome[device.id] = nil
            case .act:
                pendingSince[device.id] = nil
                raiseOutcome[device.id] = nil
            case .watch:
                guard let since = pendingSince.removeValue(forKey: device.id) else { continue }
                if let voided = voidReason {
                    raiseOutcome[device.id] = voided
                } else if now().timeIntervalSince(since) >= Self.raiseWindow {
                    raiseOutcome[device.id] = .lapsed
                }
            }
        }
        voidReason = nil
    }

    // MARK: Private

    /// Say so when a press was not a person's own input, instead of doing nothing silently.
    private func refuseGesture() {
        gestureNotice = DeviceAdminCopy.notAUserAction
        ActivationAudit.note("devices:gesture-refused")
    }

    /// Below `full` (or after an error) the app cannot tell a Mac that may not pair from a satellite whose
    /// uplink dropped (the satellite forgets its level and tells no local client). A `DeviceList` is allowed
    /// at revoke-only and read-only, and the answer says which it is: `server_unreachable` or the list.
    private func probeIfStale(_ availability: Availability) {
        switch availability {
        case .revokeOnly, .readOnly, .serverUnreachable: requestList()
        case .available, .off, .daemonNotRunning: break
        }
    }

    /// A blocked window whose block lifted (the server answered) goes back to asking for a code.
    private func settleBlockedPair() {
        if pair == .blocked, adminAvailability == .available { pair = .idle }
    }
}
