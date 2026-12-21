// NostromoKit — ApprovalRoute.swift
//
// Where a tapped approval notification (or an `nostromo://approval` link) goes (device approvals,
// slice 2c). Pure: the app asks the primary `push_detail` for the tapped item, then hands this the
// payload, the answer (or none) and what the store knows. It returns a place, never text: the
// request's words are shown only on the card in the chat the route opens.
//
//   - the primary names the session (`waiting` with a valid `tag`): that session's chat when the store
//     lists it; when it does not list it YET, the Sessions list (the app waits a few seconds first). Never
//     another session: the no-tag rules below apply only when the primary named NO tag;
//   - otherwise, by the store's approval rows on the payload's host: exactly one session: its chat;
//     several: the Sessions list (never a guess); none and connected: the Sessions list; not connected: unavailable;
//   - a withdrawal ("no longer needs you"): the Sessions list.
// `.queue` is the "show the Sessions list" route: approvals live on the Sessions tab, so `TabRoute.approval`
// maps it to the Sessions tab at its root. The case keeps its name.
//
// A tap or a link (which ANY app on the phone can open) only NAVIGATES, and only to a chat the person
// could open by hand: a session on a PERSONAL satellite that is not a built-in (the Sessions tab's approval
// rows and the Sessions list's rules, see `Context.make`). A host the phone does not know, a work
// host, the primary, a built-in or an invented tag is not a route: `unavailable`, which says nothing
// about whether such a session exists. A route never falls back to the primary's chat (tags collide
// across Macs).

import Foundation

public enum ApprovalRoute: Equatable, Sendable {
    case chat(host: String, tag: String)
    case queue
    case unavailable

    /// A session on a host, as the store lists it (an approval row, or a focus the host reports).
    public struct Session: Hashable, Sendable {
        public let host: String
        public let tag: String
        public init(host: String, tag: String) {
            self.host = host
            self.tag = tag
        }
    }

    /// What the store knows right now.
    public struct Context: Equatable, Sendable {
        /// Sessions with an approval waiting (distinct host and tag).
        public var waiting: [Session]
        /// Every session the store lists on every host.
        public var focuses: [Session]
        public var connected: Bool
        /// The personal satellites the phone knows (a route may name only these, or a host of a session above).
        public var hosts: Set<String>
        /// Sessions a host lists that are built-ins by their agent (the Sessions list never shows them).
        public var blocked: Set<Session>

        public init(waiting: [Session], focuses: [Session] = [], connected: Bool, hosts: Set<String> = [],
                    blocked: Set<Session> = []) {
            self.waiting = waiting
            self.focuses = focuses
            self.connected = connected
            self.hosts = hosts
            self.blocked = blocked
        }

        /// True when a route may name `host`.
        func knows(_ host: String) -> Bool {
            hosts.contains(host) || waiting.contains { $0.host == host } || focuses.contains { $0.host == host }
        }

        /// The sessions a notification or link may open: what the person can open by hand. Pure.
        /// - `hosts`: the Macs the phone knows (`DaemonStore.hostEntries`). Only a non-primary host with
        ///   personal egress counts: the Sessions list shows a work host's focus as a small card, never a
        ///   chat, and the primary's sessions open their own view, not a hosted chat.
        /// - `approvalRows`: the Queue's approval rows `(host, tag)`; a row of the primary has no host and
        ///   a work host's row no tag. Built-in tags are dropped again here.
        /// - `hostedFocuses`: each satellite's focuses; built-ins dropped by `isBuiltInFocus`, as the Sessions list does.
        public static func make(hosts: [HostEntry], approvalRows: [(host: String?, tag: String)],
                                hostedFocuses: [String: [FocusMeta]], connected: Bool) -> Context {
            let personal = Set(hosts.filter { !$0.isPrimary && $0.egress == .personal }.map(\.name))
            var blocked = Set<Session>()
            var focuses: [Session] = []
            for (host, list) in hostedFocuses where personal.contains(host) {
                for focus in list {
                    let session = Session(host: host, tag: focus.tag)
                    if isBuiltInFocus(tag: focus.tag, agentName: focus.agentName) {
                        blocked.insert(session)
                    } else {
                        focuses.append(session)
                    }
                }
            }
            let waiting = approvalRows.compactMap { row -> Session? in
                guard let host = row.host, personal.contains(host), !isBuiltInFocus(tag: row.tag, agentName: "")
                else { return nil }
                let session = Session(host: host, tag: row.tag)
                return blocked.contains(session) ? nil : session
            }
            return Context(waiting: waiting, focuses: focuses, connected: connected, hosts: personal, blocked: blocked)
        }
    }

    public var isChat: Bool {
        if case .chat = self { return true }
        return false
    }

    /// What to do with a route when something is already on screen. A Face ID prompt or an Act grant in
    /// progress is NEVER dismissed (the route waits until it ends); the app's other sheets are closed
    /// first so the chat is not pushed underneath them, out of sight.
    public enum Delivery: Equatable, Sendable {
        case now
        case dismissSheetsFirst
        case hold

        public static func delivery(criticalPromptActive: Bool, otherSheetUp: Bool) -> Delivery {
            if criticalPromptActive { return .hold }
            return otherSheetUp ? .dismissSheetsFirst : .now
        }

        /// A critical prompt is up: the Act session unlocking, an Act grant on offer, a pairing
        /// confirmation, or the Face ID prompt for one Allow.
        public static func criticalPromptActive(unlocking: Bool, grantOffered: Bool, pairingConfirmation: Bool,
                                                allowFaceIDUp: Bool) -> Bool {
            unlocking || grantOffered || pairingConfirmation || allowFaceIDUp
        }
    }

    /// What a route was asked for: kept while it is held so it can be resolved again when it fires.
    public enum Request: Equatable, Sendable {
        case notification(PushPayload, PushDetailWire?)
        case link(ApprovalLink)

        public func resolve(context: Context) -> ApprovalRoute {
            switch self {
            case .notification(let payload, let detail): return ApprovalRoute.resolve(payload: payload, detail: detail, context: context)
            case .link(let link): return ApprovalRoute.resolve(link: link, context: context)
            }
        }
    }

    /// A route held for a prompt. When the hold ends it is resolved again against what the store knows
    /// NOW; one held longer than `lifetime` does nothing (the notification is still in Notification Center).
    public struct Held: Equatable, Sendable {
        public static let lifetime: TimeInterval = 30
        public let request: Request
        public let since: Date

        public init(request: Request, since: Date) {
            self.request = request
            self.since = since
        }

        /// The route to open now, or nil when the hold outlived `lifetime`.
        public func fire(now: Date, context: Context) -> ApprovalRoute? {
            guard now.timeIntervalSince(since) <= Self.lifetime else { return nil }
            return request.resolve(context: context)
        }
    }

    /// True when the primary named a valid tag for this item and host that the store does not list (yet):
    /// the app waits a few seconds for it to appear. The route meanwhile is the Sessions list, never another session.
    public static func awaitsNamedTag(payload: PushPayload, detail: PushDetailWire?, context: Context) -> Bool {
        guard !payload.resolved, let tag = namedTag(payload: payload, detail: detail) else { return false }
        let session = Session(host: payload.host, tag: tag)
        return context.knows(payload.host) && !isBuiltInFocus(tag: tag, agentName: "")
            && !context.blocked.contains(session) && !isListed(session, context)
    }

    /// The valid tag the primary's answer names for THIS item and host, if it does.
    private static func namedTag(payload: PushPayload, detail: PushDetailWire?) -> String? {
        guard let detail, detail.waiting, let tag = detail.tag, ApprovalLink.isValidTag(tag),
              detail.itemRef == payload.item, detail.host == nil || detail.host == payload.host
        else { return nil }
        return tag
    }

    /// The route for a tapped notification. `detail` is the primary's `push_detail` answer, if any.
    public static func resolve(payload: PushPayload, detail: PushDetailWire?, context: Context) -> ApprovalRoute {
        if payload.resolved { return .queue }
        if let tag = namedTag(payload: payload, detail: detail) {
            // The primary named a session: that one or the Sessions list, never another session.
            if isListed(Session(host: payload.host, tag: tag), context) { return .chat(host: payload.host, tag: tag) }
            return context.knows(payload.host) ? .queue : .unavailable
        }
        return withoutTag(host: payload.host, context: context)
    }

    /// The route for `nostromo://approval?host=&tag=`.
    public static func resolve(link: ApprovalLink, context: Context) -> ApprovalRoute {
        // Whatever the link names, an unknown host is no route and reveals nothing about its sessions.
        guard context.knows(link.host) else { return .unavailable }
        if let tag = link.tag {
            let known = Session(host: link.host, tag: tag)
            if isListed(known, context) {
                return .chat(host: link.host, tag: tag)
            }
        }
        return withoutTag(host: link.host, context: context)
    }

    /// A session the person could open by hand: one the store lists (an approval row or a focus) on a host
    /// it knows, not a built-in. A tag from the primary's `push_detail` is held to the same rule.
    private static func isListed(_ session: Session, _ context: Context) -> Bool {
        !isBuiltInFocus(tag: session.tag, agentName: "") && !context.blocked.contains(session)
            && (context.waiting.contains(session) || context.focuses.contains(session))
    }

    private static func withoutTag(host: String, context: Context) -> ApprovalRoute {
        guard context.knows(host) else { return .unavailable }
        let tags = Set(context.waiting.filter { $0.host == host }.map(\.tag))
        if tags.count == 1, let only = tags.first { return .chat(host: host, tag: only) }
        if tags.count > 1 { return .queue }
        return context.connected ? .queue : .unavailable
    }
}
