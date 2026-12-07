import Foundation
import Combine

/// What the store writes to the daemon. `NostromodClient` is the real one. Each verb returns false when
/// nothing was sent (no connection, no operator nonce, or a daemon without `device_sharing_v1`).
protocol DeviceSharingTransport: AnyObject {
    @discardableResult func deviceSharingGet() -> Bool
    @discardableResult func deviceSharingSet(requestId: String, share: Bool, alsoShareRemoteShell: Bool,
                                             gesture: SharingGesture?) -> Bool
    @discardableResult func sessionSharingSet(requestId: String, tag: String, action: SharingActionWire,
                                              gesture: SharingGesture?) -> Bool
}

extension NostromodClient: DeviceSharingTransport {}

/// The daemon's account of who can reach each of this Mac's sessions (`device_sharing_state`), kept by tag,
/// and the answers to the verbs that change it. The chips, the popover, the sidebar locks and Settings ▸
/// Devices read it; none of them assumes its own click applied: they show what the daemon last said.
///
/// A session with no entry (a built-in, or one the daemon does not list) has no chip. Without the feature,
/// or without a connection, nothing is shown at all and nothing errors.
final class DeviceSharingStore: ObservableObject {

    /// A request in flight, so its result reaches the right line.
    private enum Pending {
        case session(tag: String, kind: AccessCopy.RequestKind)
        case setting
    }

    @Published private(set) var featurePresent = false
    @Published private(set) var connected = false
    @Published private(set) var state: DeviceSharingStateWire?
    /// The line under a session's action button after the daemon refused (or could not save) a change.
    @Published private(set) var sessionNotices: [String: String] = [:]
    /// The line under Settings ▸ Devices after the daemon refused a change.
    @Published private(set) var settingNotice: String?

    private weak var transport: DeviceSharingTransport?
    private var pending: [String: Pending] = [:]
    private var nextId = 0

    init(transport: DeviceSharingTransport? = nil) {
        self.transport = transport
    }

    // MARK: Reading

    /// The entry for `tag`, nil when there is no feature, no connection or no entry.
    func entry(for tag: String) -> SessionSharingWire? {
        guard featurePresent, connected, let state else { return nil }
        return state.sessions.first { $0.tag == tag }
    }

    /// Whether `tag`'s sidebar row shows the lock.
    func isKeptOnThisMac(_ tag: String) -> Bool { entry(for: tag)?.access == .macOnly }

    /// Why Settings ▸ Devices is disabled, nil when its controls work.
    var settingsDisabledReason: String? {
        AccessCopy.settingsDisabledReason(featurePresent: featurePresent, connected: connected, state: state)
    }

    // MARK: Connection and frames

    /// The connection came up or went away. On a new connection with the feature, asks for the state.
    func connectionChanged(connected: Bool, supported: Bool) {
        self.connected = connected
        // Whether the daemon has the feature is known only from a connection: a dropped one keeps the last
        // answer, so Settings says "Daemon not connected" rather than "Needs a newer Nostromo daemon".
        if connected || supported { featurePresent = supported }
        pending = [:]
        if !connected || !supported {
            state = nil
            sessionNotices = [:]
            settingNotice = nil
        }
        if connected && supported { transport?.deviceSharingGet() }
    }

    func handle(_ msg: ServerMsg) {
        switch msg {
        case .deviceSharingState(let wire):
            if wire != state { state = wire }
        case .deviceSharingResult(let wire):
            handleResult(wire)
        default:
            break
        }
    }

    // MARK: Verbs

    /// Keep `tag` on this Mac. A tightening: no gesture, no confirmation.
    func keep(tag: String) {
        sessionNotices[tag] = nil
        let id = makeId()
        pending[id] = .session(tag: tag, kind: .keep)
        if transport?.sessionSharingSet(requestId: id, tag: tag, action: .keep, gesture: nil) != true {
            pending[id] = nil
        }
    }

    /// Share `tag` with devices. `gesture` is the person's, from `SharingGate`; the caller sends nothing
    /// without one.
    func share(tag: String, gesture: SharingGesture) {
        sessionNotices[tag] = nil
        let id = makeId()
        pending[id] = .session(tag: tag, kind: .share)
        if transport?.sessionSharingSet(requestId: id, tag: tag, action: .share, gesture: gesture) != true {
            pending[id] = nil
        }
    }

    /// Change the machine setting. `gesture` is nil only for a tightening (anything turned off, nothing
    /// newly turned on); the daemon refuses a loosening without one.
    func setSetting(share: Bool, alsoShareRemoteShell: Bool, gesture: SharingGesture?) {
        settingNotice = nil
        let id = makeId()
        pending[id] = .setting
        if transport?.deviceSharingSet(requestId: id, share: share, alsoShareRemoteShell: alsoShareRemoteShell,
                                       gesture: gesture) != true {
            pending[id] = nil
        }
    }

    // MARK: Private

    private func makeId() -> String {
        nextId += 1
        return "sharing-\(nextId)"
    }

    private func handleResult(_ wire: DeviceSharingResultWire) {
        guard let request = pending.removeValue(forKey: wire.requestId) else { return }
        let health = state?.health ?? .ok
        switch request {
        case .session(let tag, let kind):
            sessionNotices[tag] = wire.ok ? nil : AccessCopy.resultLine(code: wire.code ?? "unknown", kind: kind, health: health)
        case .setting:
            settingNotice = wire.ok ? nil : AccessCopy.resultLine(code: wire.code ?? "unknown", kind: .setting, health: health)
        }
    }
}
