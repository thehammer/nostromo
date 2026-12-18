// NostromoKit — PendingDecision.swift
//
// A daemon-driven decision request awaiting the operator's answer
// (`nostromo.ask_decision`, ios-curated-view-parity W3). Ported from
// `macOS/Nostromo/Data/Models.swift`'s `PendingDecision` — macOS keeps its
// own copy (the two clients decode their own wire types independently), so
// this is a deliberate duplication, not a shared source of truth.
//
// `contextPaneId` is carried through but rendered nowhere in this wedge —
// deferred; see the wedge's plan for why.

import Foundation

public struct PendingDecision: Equatable, Identifiable {
    /// `requestId` doubles as the `Identifiable` id — a decision request's
    /// identity on the wire already IS its request id, so a second id
    /// scheme would just be one more thing that could disagree with it.
    public var id: String { requestId }

    public let tag: String
    public let requestId: String
    public let prompt: String
    public let detail: String?
    public let choices: [DecisionChoice]
    public let contextPaneId: String?
    /// The host's own whole-millisecond deadline, nil when the request has none.
    public let deadlineMs: UInt64?
    /// The primary's per-connection stamp: this device may answer it.
    public let youMayAnswer: Bool
    /// Why it cannot be answered on a device, when it cannot.
    public let staysOnHost: DecisionStaysOnHost?

    public init(
        tag: String,
        requestId: String,
        prompt: String,
        detail: String?,
        choices: [DecisionChoice],
        contextPaneId: String?,
        deadlineMs: UInt64? = nil,
        youMayAnswer: Bool = false,
        staysOnHost: DecisionStaysOnHost? = nil
    ) {
        self.deadlineMs = deadlineMs
        self.youMayAnswer = youMayAnswer
        self.staysOnHost = staysOnHost
        self.tag = tag
        self.requestId = requestId
        self.prompt = prompt
        self.detail = detail
        self.choices = choices
        self.contextPaneId = contextPaneId
    }
}
