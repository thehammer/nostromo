#if !os(tvOS)
// Not compiled for tvOS: it reads `DaemonStore`, which the Apple TV does not have.
// NostromoKit — HostedChatInputs.swift
//
// The few values the hosted chat's screen reads from `DaemonStore`, as one plain value. The chat is
// handed this instead of observing the whole store: the store republishes dozens of unrelated
// properties (sessions, activity, peeks, decisions) many times a second, and each of those used to
// redraw the whole conversation. Equal inputs mean the chat is not redrawn for the store's sake.

import Foundation

public struct HostedChatInputs: Equatable {
    /// Focus or All activity, the operator's one choice for every chat.
    public let chatViewMode: TranscriptViewMode
    /// The PR under review for this focus, if any (the header's PR line).
    public let focusPR: PrSnapshot?
    /// The link is coming back quietly: "Not current" and the box's notice wait (criterion 26a).
    public let isReconnectingQuietly: Bool

    public init(chatViewMode: TranscriptViewMode, focusPR: PrSnapshot?, isReconnectingQuietly: Bool) {
        self.chatViewMode = chatViewMode
        self.focusPR = focusPR
        self.isReconnectingQuietly = isReconnectingQuietly
    }
}

extension DaemonStore {
    /// What the chat for `(host, tag)` reads from this store now.
    public func hostedChatInputs(host: String, tag: String) -> HostedChatInputs {
        HostedChatInputs(chatViewMode: chatViewMode, focusPR: focusPR(host: host, tag: tag),
                         isReconnectingQuietly: isReconnectingQuietly)
    }
}
#endif
