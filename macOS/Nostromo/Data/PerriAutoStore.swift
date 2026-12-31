import Combine
import Foundation
import NostromoKit

/// What the store needs of the daemon connection. `NostromodClient` is the real one (it adds the operator nonce to
/// a turn on, and sends only to a daemon that advertised `perri_auto_v1`); tests pass a fake. False: nothing was sent.
protocol PerriAutoTransport: AnyObject {
    @discardableResult func perriAutoGet(requestId: String) -> Bool
    @discardableResult func perriAutoTurnOn(requestId: String, reconfirm: Bool, scopeDigest: String) -> Bool
    @discardableResult func perriAutoTurnOff(requestId: String) -> Bool
    @discardableResult func perriAutoLog(requestId: String, limit: Int) -> Bool
}

extension NostromodClient: PerriAutoTransport {}

/// Why the last click did not do what it asked.
enum PerriAutoNotice: Equatable {
    case rulesChanged, couldNotTurnOn, couldNotTurnOff, unavailable, updateNostromo

    var text: String {
        switch self {
        case .rulesChanged: return "The rules changed: look again"
        case .couldNotTurnOn: return "Could not turn on: try again"
        case .couldNotTurnOff: return "Could not turn off: try again"
        case .unavailable: return PerriAutoModeModel.unavailableLine
        case .updateNostromo: return PerriAutoRules.updateNostromo
        }
    }
}

/// Perri's auto mode on this Mac, as the daemon last said it, never as a click asked for.
///
/// Turning it on, and keeping it on, let the daemon post reviews as the operator with nobody asked: both need a
/// person's gesture (the caller passes the `SharingGesture` `PersonGate` allowed; nil sends nothing) and send the
/// digest of the rules this app has the text of, which must be the daemon's. Turning it off needs nothing.
final class PerriAutoStore: ObservableObject {
    /// How many lines of the audit Settings shows.
    static let logLimit = 20

    @Published private(set) var state: PerriAutoStateWire?
    @Published private(set) var supported = false
    /// The connection dropped after a daemon had offered auto mode: the row says so rather than vanishing.
    @Published private(set) var offline = false
    @Published private(set) var notice: PerriAutoNotice?
    /// What auto mode did lately, oldest first.
    @Published private(set) var logRows: [PerriAutoLogRowWire] = []

    private let transport: PerriAutoTransport?
    private let makeId: () -> String
    /// The last change asked for and not yet answered: whether it was a turn on.
    private var asked: (requestId: String, turnsOn: Bool)?

    init(transport: PerriAutoTransport?, makeId: @escaping () -> String = { UUID().uuidString }) {
        self.transport = transport
        self.makeId = makeId
    }

    /// Whether the Perri pane has a row to show.
    var available: Bool { supported || offline }

    func connectionChanged(connected: Bool, supported: Bool) {
        offline = !connected && (offline || self.supported)
        self.supported = connected && supported
        state = nil
        notice = nil
        logRows = []
        asked = nil
        // The daemon sends every later change only to a connection that asked once.
        if self.supported { refresh() }
    }

    func handle(_ msg: ServerMsg) {
        switch msg {
        case .perriAutoState(let frame):
            receive(frame)
        case .perriAutoLogRows(let frame):
            logRows = frame.rows
        default:
            break
        }
    }

    /// Turns it on. `rules` are the ones the person was SHOWN. Only for a person's gesture.
    func turnOn(rules: PerriAutoRules, gesture: SharingGesture?) {
        send(rules: rules, reconfirm: false, gesture: gesture)
    }

    /// Keeps it on for another week. Only for a person's gesture.
    func keepOn(gesture: SharingGesture?) {
        guard gesture != nil, let state else { return }
        guard let rules = PerriAutoRules.rules(for: state.rulesVersion) else { return notice = .updateNostromo }
        send(rules: rules, reconfirm: true, gesture: gesture)
    }

    /// The kill switch: needs no gesture.
    func turnOff() {
        notice = nil
        let id = makeId()
        asked = (id, false)
        if transport?.perriAutoTurnOff(requestId: id) != true { notice = .couldNotTurnOff }
    }

    /// Asks what auto mode did lately.
    func loadLog() {
        guard supported else { return }
        transport?.perriAutoLog(requestId: makeId(), limit: Self.logLimit)
    }

    private func refresh() {
        transport?.perriAutoGet(requestId: makeId())
    }

    private func send(rules: PerriAutoRules, reconfirm: Bool, gesture: SharingGesture?) {
        guard gesture != nil, let state else { return }
        guard rules.scopeDigest == state.scopeDigest else {
            notice = .rulesChanged
            return refresh()
        }
        notice = nil
        let id = makeId()
        asked = (id, true)
        if transport?.perriAutoTurnOn(requestId: id, reconfirm: reconfirm, scopeDigest: rules.scopeDigest) != true {
            notice = .couldNotTurnOn
        }
    }

    private func receive(_ frame: PerriAutoStateFrame) {
        if let auto = frame.auto {
            if auto.state != state?.state { notice = nil }
            state = auto
        }
        guard let asked, frame.requestId == asked.requestId else { return }
        self.asked = nil
        guard let error = frame.error else { return notice = nil }
        // An off the daemon could not save has stopped it all the same: only its state says otherwise.
        guard asked.turnsOn else { return notice = state?.isOn == true ? .couldNotTurnOff : nil }
        switch error {
        case .scopeChanged:
            notice = .rulesChanged
            refresh()
        case .unavailable:
            notice = .unavailable
        case .notOperatorApp, .saveFailed, .unknown:
            notice = .couldNotTurnOn
        }
    }
}
