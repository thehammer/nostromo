// NostromoKit — TabRoute.swift
//
// Where an entry point lands: which tab to show and what goes on its stack. Pure.
//
// The rule: **a session's chat is only ever pushed onto the Sessions tab's stack.** Every approval and
// decision lives on the Sessions tab (`TabBadges.home`), so every route to a session's chat opens there.
// Queue (Mother jobs) and Perri (reviews) are reached through `.root(...)`, popped to their root; a Perri
// decision's row in the Queue opens the Perri tab at that decision's card (`.perriDecision`).
// One function per entry point; the app applies the result in one place.

import Foundation

public enum TabRoute: Equatable, Sendable {
    /// Show that tab, popped to its root.
    case root(TabBadges.Home)
    /// The Sessions tab, its stack holding only that session's chat.
    case sessionChat(host: String, tag: String)
    /// The Perri tab, at the card of that decision.
    case perriDecision(host: String, id: String)

    /// The tab this route shows.
    public var tab: TabBadges.Home {
        switch self {
        case .root(let home): return home
        case .sessionChat: return .sessions
        case .perriDecision: return .perri
        }
    }

    /// An approval notification, link or Answer button. A resolved chat opens on the Sessions stack; an
    /// ambiguous or not-yet-listed one (`.queue`) shows the Sessions list; `.unavailable` opens nothing.
    public static func approval(_ route: ApprovalRoute) -> TabRoute? {
        switch route {
        case .chat(let host, let tag): return .sessionChat(host: host, tag: tag)
        case .queue: return .root(.sessions)
        case .unavailable: return nil
        }
    }

    /// The "N waiting on you" notification: the first home with something waiting, else Queue.
    public static func waitingList(firstHome: TabBadges.Home?) -> TabRoute {
        .root(firstHome ?? .queue)
    }

    /// The waiting banner's tap: that home's tab.
    public static func banner(home: TabBadges.Home) -> TabRoute { .root(home) }

    /// The screenshot offer's "Continue in chat".
    public static func sendScreenChat(host: String, tag: String) -> TabRoute {
        .sessionChat(host: host, tag: tag)
    }
}
