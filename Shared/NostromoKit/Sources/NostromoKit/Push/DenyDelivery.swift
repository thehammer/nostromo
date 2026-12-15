// NostromoKit — DenyDelivery.swift
//
// When a notification's Deny action may put the Deny-only confirm on screen (N1). The same rules the approval
// route and the decision sheet follow (`ApprovalRoute.Delivery`), and two more:
//
//   - a Face ID prompt, an Act grant or a pairing confirmation is NEVER covered: the Deny waits (`hold`);
//   - the app's other sheets (the decision sheet, the item sheet) close first, so the Deny sheet is not queued
//     behind them and never shown;
//   - the app must be in front: a tap that arrived while it was not (a paired watch's) waits for it;
//   - a request that waited more than `lifetime` (30 s, as a held approval route) is DROPPED: the confirm lists
//     what is waiting when it opens, so one opened much later would list a later state than the tap;
//   - one Deny at a time: a second asked for while one is held or on screen is ignored (`accepts`).

import Foundation

public enum DenyDelivery: Equatable, Sendable {
    case present
    case dismissSheetsFirst
    case hold
    case expired

    /// How long a Deny request may wait for a prompt or the app to be in front before it is dropped.
    public static let lifetime: TimeInterval = ApprovalRoute.Held.lifetime

    public static func decide(since: Date, now: Date, appActive: Bool, criticalPromptActive: Bool,
                              otherSheetUp: Bool) -> DenyDelivery {
        guard now.timeIntervalSince(since) <= lifetime else { return .expired }
        guard appActive else { return .hold }
        switch ApprovalRoute.Delivery.delivery(criticalPromptActive: criticalPromptActive, otherSheetUp: otherSheetUp) {
        case .hold: return .hold
        case .dismissSheetsFirst: return .dismissSheetsFirst
        case .now: return .present
        }
    }

    /// Whether a new Deny request is taken: not while one is held or on screen.
    public static func accepts(held: Bool, onScreen: Bool) -> Bool { !held && !onScreen }
}
