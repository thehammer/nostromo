import Foundation
import NostromoKit

/// Says once, as a system notification, that Perri's auto mode stopped by itself or has to be kept on. Fed every
/// state the daemon sends. It names no account, repository or PR.
///
/// The first state seen is where it starts from, and each stop or due date is said once (they are known by their
/// times), so a reconnect that replays a state says nothing. What changed while the app was not connected is still
/// said: a daemon that restarts with new rules lapses it then.
final class PerriAutoNotifier {
    static let producer = "perri_auto"

    private let center: NotificationCenterLike
    private let timeZone: TimeZone
    private var last: PerriAutoStateWire?
    private var said: Set<String> = []

    init(center: NotificationCenterLike, timeZone: TimeZone = .current) {
        self.center = center
        self.timeZone = timeZone
    }

    func observe(_ state: PerriAutoStateWire) {
        defer { last = state }
        guard let key = Self.key(state), said.insert(key).inserted, let last, last.state != state.state,
              last.isOn, let words = words(state) else { return }
        center.post(id: "\(Self.producer):\(key)", content: NeedsYouNotificationContent(
            title: words.title, body: words.body, threadIdentifier: Self.producer,
            userInfo: ["producer": Self.producer]))
    }

    /// What names the stop, or the due date, `state` tells of; nil for a state that is no news.
    private static func key(_ state: PerriAutoStateWire) -> String? {
        switch state.state {
        case .tripped, .lapsed: return "\(state.state.rawValue):\(state.endedAtMs ?? 0)"
        case .reconfirmDue: return "\(state.state.rawValue):\(state.reconfirmDueAtMs ?? 0)"
        case .off, .on, .unavailable, .unknown: return nil
        }
    }

    private func words(_ state: PerriAutoStateWire) -> (title: String, body: String)? {
        switch state.state {
        case .tripped:
            return ("Perri's auto mode turned itself off", state.tripWords ?? "Look at it in Nostromo")
        case .lapsed:
            return ("Perri's auto mode lapsed", state.lapseWords ?? "Look at it in Nostromo")
        case .reconfirmDue:
            let body = state.lapsesAtMs.map {
                "It turns off at \(PerriCardTime.text(ms: $0, now: Date(), in: timeZone)) unless you keep it on."
            }
            return ("Keep Perri's auto mode on?", body ?? "It turns off unless you keep it on.")
        case .off, .on, .unavailable, .unknown:
            return nil
        }
    }
}
