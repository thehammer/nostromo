// NostromoKit — ApprovalRoute.swift
//
// Where a tapped approval notification (or an `nostromo://approval` link) goes (device approvals,
// slice 2c). Pure: the app asks the primary `push_detail` for the tapped item, then hands this the
// payload, the answer (or none) and what the store knows. It returns a place, never text: the
// request's words are shown only on the card in the chat the route opens.
//
//   - the primary names the session (`waiting` with a `tag`): that session's chat;
//   - otherwise, by the store's approval rows on the payload's host: exactly one session: its chat;
//     several: the Queue tab (never a guess); none and connected: the Queue tab; not connected: unavailable;
//   - a withdrawal ("no longer needs you"): the Queue tab.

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

        public init(waiting: [Session], focuses: [Session] = [], connected: Bool) {
            self.waiting = waiting
            self.focuses = focuses
            self.connected = connected
        }
    }

    /// The route for a tapped notification. `detail` is the primary's `push_detail` answer, if any.
    public static func resolve(payload: PushPayload, detail: PushDetailWire?, context: Context) -> ApprovalRoute {
        if payload.resolved { return .queue }
        if let detail, detail.waiting, let tag = detail.tag, ApprovalLink.isValidTag(tag),
           detail.itemRef == payload.item, detail.host == nil || detail.host == payload.host {
            return .chat(host: payload.host, tag: tag)
        }
        return withoutTag(host: payload.host, context: context)
    }

    /// The route for `nostromo://approval?host=&tag=`.
    public static func resolve(link: ApprovalLink, context: Context) -> ApprovalRoute {
        if let tag = link.tag {
            let known = Session(host: link.host, tag: tag)
            if !context.blocked.contains(known), !isBuiltInFocus(tag: tag, agentName: ""), context.waiting.contains(known) || context.focuses.contains(known) {
                return .chat(host: link.host, tag: tag)
            }
        }
        return withoutTag(host: link.host, context: context)
    }

    private static func withoutTag(host: String, context: Context) -> ApprovalRoute {
        let tags = Set(context.waiting.filter { $0.host == host }.map(\.tag))
        if tags.count == 1, let only = tags.first { return .chat(host: host, tag: only) }
        if tags.count > 1 { return .queue }
        return context.connected ? .queue : .unavailable
    }
}
