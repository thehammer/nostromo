#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — NotificationActions.swift
//
// The only actions a Nostromo notification offers, as a table so a test can pin them (N1):
//
//   - a decision: "Answer…", which opens the app on the decision card (A1/A2's route);
//   - an approval: "Deny", destructive and needing an unlocked device. It ALSO opens the app, onto a
//     Deny-only confirm: Face ID cannot run in the background and a watch tap cannot be told from a
//     phone tap, so nothing is signed until the operator presses the on-screen button and passes a
//     fresh Face ID (see docs/push.md, "Actions").
//
// There is no Allow action, on any category, on any device. The extension never adds actions.

import Foundation

public enum NotificationActions {

    /// What a button does when the app is told which one was tapped.
    public enum Kind: String, Equatable, Sendable {
        case answer
        case deny
    }

    /// How an action behaves, as the Kit states it (the app maps these onto `UNNotificationActionOptions`).
    public struct Spec: Equatable, Sendable {
        public let kind: Kind
        public let identifier: String
        public let title: String
        /// Opens the app (`.foreground`). True for every action: none runs in the background.
        public let foreground: Bool
        public let destructive: Bool
        /// Needs an unlocked device (`.authenticationRequired`).
        public let authenticationRequired: Bool
    }

    public static let answerIdentifier = "nostromo.action.answer"
    public static let denyIdentifier = "nostromo.action.deny"

    public static let answer = Spec(kind: .answer, identifier: answerIdentifier, title: "Answer…",
                                    foreground: true, destructive: false, authenticationRequired: false)
    public static let deny = Spec(kind: .deny, identifier: denyIdentifier, title: "Deny",
                                  foreground: true, destructive: true, authenticationRequired: true)

    /// The category ids the primary puts on every alert (`nostromo.<kind>`).
    public static let categoryIdentifiers = ["nostromo.mother", "nostromo.decision", "nostromo.review",
                                             "nostromo.summary", "nostromo.approval"]

    /// The actions of each category: exactly one on a decision and on an approval, none on the others.
    public static func actions(forCategory category: String) -> [Spec] {
        switch category {
        case "nostromo.decision": return [answer]
        case "nostromo.approval": return [deny]
        default: return []
        }
    }

    /// The action a response's identifier names; nil for the default tap, a dismissal or anything unknown.
    public static func kind(forIdentifier identifier: String) -> Kind? {
        switch identifier {
        case answerIdentifier: return .answer
        case denyIdentifier: return .deny
        default: return nil
        }
    }
}
#endif
