// NostromoKit — ApprovalSequence.swift
//
// Where each waiting tool-permission prompt of a chat stands when this phone may answer several: the
// OLDEST held card is the current one (the only card drawn, the only one with a reader and buttons);
// every other answerable prompt is "Next: n of m". One pure function, used by the chat view and by
// nothing that draws request text: a "Next" row has no text of its own beyond the stall row.
//
// A prompt is answerable only while its stall waits, this phone holds a card for it, and the
// approvals gate is open. Anything else is `.elsewhere` and keeps its own wording.

import Foundation

public enum ApprovalSequence {

    public enum Place: Equatable {
        /// The card to read and answer now, `position` is always 1.
        case current(position: Int, of: Int)
        /// Answerable after the ones above it.
        case next(position: Int, of: Int)
        /// This phone cannot answer it (no card held, the gate is not open, or it is not waiting).
        case elsewhere
    }

    /// Each stall's place, by stall id. `waitingCards` are the held cards of stalls that still wait,
    /// oldest first (`HostedChatStore.waitingApprovalCards`); their order is the answering order. A NEWER
    /// card arriving never changes which one is current; an OLDER card arriving late takes over as
    /// current (and gets the full appearance guard and a fresh read gate, like any card shown anew).
    public static func places(stalls: [ApprovalStall], waitingCards: [ApprovalCardWire],
                              gate: ApprovalsGate) -> [String: Place] {
        var places = Dictionary(stalls.map { ($0.stallId, Place.elsewhere) }, uniquingKeysWith: { first, _ in first })
        guard gate == .open else { return places }
        let waiting = Set(stalls.filter { $0.state == .waiting }.map(\.stallId))
        var seen = Set<String>()
        let answerable = waitingCards.map(\.stallId).filter { waiting.contains($0) && seen.insert($0).inserted }
        for (index, stallId) in answerable.enumerated() {
            places[stallId] = index == 0 ? .current(position: 1, of: answerable.count)
                                         : .next(position: index + 1, of: answerable.count)
        }
        return places
    }

    /// The card id of the current card, nil when none is answerable.
    public static func currentCardId(stalls: [ApprovalStall], waitingCards: [ApprovalCardWire],
                                     gate: ApprovalsGate) -> String? {
        let places = places(stalls: stalls, waitingCards: waitingCards, gate: gate)
        return waitingCards.first { if case .current? = places[$0.stallId] { return true } else { return false } }?.cardId
    }

    /// What a "Next" row says. No request text.
    public static func nextText(position: Int, of count: Int) -> String {
        "Next: \(position) of \(count). Answer the one above first."
    }

    /// "1 of 3" on the current card's header; nothing when it is the only one.
    public static func positionLabel(position: Int, of count: Int) -> String? {
        count > 1 ? "\(position) of \(count)" : nil
    }
}
