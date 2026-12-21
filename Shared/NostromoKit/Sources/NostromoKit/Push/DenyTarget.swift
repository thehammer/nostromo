#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — DenyTarget.swift
//
// Which session a notification's Deny may open on (N1). A tap may GUESS where to navigate (`ApprovalRoute`:
// with no tag named, the host's single session with approvals waiting); a Deny may not, because it is the
// one route that ends in a signed answer. So this takes only what the primary said about THIS item:
//
//   - waiting, with a valid tag it named, and the store lists that session: `.session`;
//   - waiting, the tag named, the store does not list it yet: `.awaiting` (the app waits a few seconds, then refuses);
//   - no longer waiting: `.ended` with how, when the primary says, else nothing waiting;
//   - no answer, or an answer that names no tag, or another item's: refused, `.unresolved`;
//   - never `ApprovalRoute.withoutTag`, never another session's cards.

import Foundation

public enum DenyTarget: Equatable, Sendable {
    case session(host: String, tag: String)
    case awaiting
    case ended(PushEndedWire)
    case failed(DenyAllModel.Failure)

    public static func resolve(payload: PushPayload, detail: PushDetailWire?,
                               context: ApprovalRoute.Context) -> DenyTarget {
        if payload.resolved { return .failed(.nothingWaiting) }
        guard let detail, detail.itemRef == payload.item, detail.host == nil || detail.host == payload.host else {
            return .failed(context.connected ? .unresolved : .unreachable)
        }
        guard detail.waiting else {
            if let ended = detail.ended { return .ended(ended) }
            return .failed(.nothingWaiting)
        }
        guard let tag = detail.tag, ApprovalLink.isValidTag(tag), !isBuiltInFocus(tag: tag, agentName: "") else {
            return .failed(.unresolved)
        }
        let session = ApprovalRoute.Session(host: payload.host, tag: tag)
        if context.blocked.contains(session) { return .failed(.unresolved) }
        if context.waiting.contains(session) || context.focuses.contains(session) {
            return .session(host: payload.host, tag: tag)
        }
        return .awaiting   // the host or the session may not be in the store yet; the caller bounds the wait
    }
}
#endif
