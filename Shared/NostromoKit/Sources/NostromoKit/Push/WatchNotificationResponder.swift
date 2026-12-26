#if !os(tvOS)
// Not compiled for tvOS: the Apple TV has no notifications.
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — WatchNotificationResponder.swift
//
// Once the watch app is installed, a foreground action tapped on a phone notification mirrored to the watch
// ("Answer…" on a decision, "Deny" on an approval) can be delivered to the WATCH app. The watch is View
// tier and holds no Act key: it answers nothing. It shows "Open on iPhone" with the host and sends
// nothing. This type has no transport, by design: it can only say what to show.

import Foundation

public enum WatchNotificationOutcome: Equatable {
    /// "Open on iPhone" (with the host, when the notification names one). Nothing is sent.
    case openOnIPhone(host: String?)
    /// The default tap: open the app.
    case openApp
    /// A dismissal or an identifier this build does not know.
    case ignore
}

public enum WatchNotificationResponder {
    /// `UNNotificationDefaultActionIdentifier`, spelled out so the Kit needs no UserNotifications import.
    static let defaultActionIdentifier = "com.apple.UNNotificationDefaultActionIdentifier"

    public static func outcome(actionIdentifier: String, userInfo: [AnyHashable: Any]) -> WatchNotificationOutcome {
        switch actionIdentifier {
        case NotificationActions.answerIdentifier, NotificationActions.denyIdentifier:
            let host = (userInfo["host"] as? String).flatMap { $0.isEmpty ? nil : $0 }
            return .openOnIPhone(host: host)
        case defaultActionIdentifier:
            return .openApp
        default:
            return .ignore
        }
    }
}
#endif
