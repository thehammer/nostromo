// NostromoKit — ApprovalCardModel.swift
//
// What the phone's approval card says and whether Allow may be offered. Pure and testable: built
// from the decoded card, the focus's approvals gate and the host's name.
//
// "What you see is what runs": the lines are drawn by `ApprovalDisplayModel` (so the hidden-character
// tokens are the Mac card's), and the digest that Allow signs is computed HERE from those lines. The
// card's own `card_digest` is only compared: a card whose digest the phone cannot reproduce can be
// denied, never allowed.

import Foundation

public struct ApprovalCardModel: Equatable {

    /// The single switch for the paged reader. Off, the card never falls back and Allow waits on
    /// the end sentinel alone.
    public static let pagedFallbackEnabled = true

    public let card: ApprovalCardWire
    public let gate: ApprovalsGate
    public let host: String

    /// The lines to draw, never truncated, hidden characters as tokens.
    public let lines: [ApprovalRenderLine]
    /// The runs checked on their own (T-INV-2 without the raw input a card does not carry).
    public let roundTrip: ApprovalRoundTrip
    /// The digest of what was rendered. This is what Allow and Deny sign.
    public let localDigest: String
    /// Hidden characters found in what was rendered (the daemon should have made such a card Deny-only).
    public let invisibleRunCount: Int

    public init(card: ApprovalCardWire, gate: ApprovalsGate, host: String) {
        self.card = card
        self.gate = gate
        self.host = host
        let rendered = ApprovalDisplayModel.renderLines(card.display)
        lines = rendered.lines
        invisibleRunCount = rendered.invisible
        var check = ApprovalDisplayModel.checkRuns(rendered.lines)
        // A line kind this build cannot name cannot be hashed the way the host hashed it.
        if check == .verified, rendered.lines.contains(where: { $0.kind == .unknown }) {
            check = .mismatch("a line of a kind this app does not know")
        }
        roundTrip = check
        localDigest = ApprovalCardDigest.digest(of: ApprovalCardDigest.bytes(
            cardId: card.cardId, nonce: card.nonce, createdAtMs: card.createdAtMs, toolName: card.toolName,
            cwd: card.cwd, textOmitted: card.textOmitted, lines: rendered.lines, extras: card.extras))
    }

    // MARK: Checks

    public var roundTripOK: Bool { roundTrip == .verified }

    /// The phone's own digest equals the one the card carries.
    public var digestMatches: Bool { localDigest == card.cardDigest }

    public func isExpired(atMs nowMs: UInt64) -> Bool { nowMs >= card.deadlineAtMs }

    /// Allow once may be offered (it is enabled once `ReadToEndGate` also says the end was seen).
    public func allowAvailable(atMs nowMs: UInt64) -> Bool {
        gate == .open && card.denyOnly == nil && !card.textOmitted && roundTripOK && digestMatches
            && invisibleRunCount == 0 && !isExpired(atMs: nowMs)
    }

    /// Whether Allow is enabled: available, and the whole text has been on screen.
    public func allowEnabled(atMs nowMs: UInt64, gate readGate: ReadToEndGate) -> Bool {
        allowAvailable(atMs: nowMs) && readGate.isRead(digest: localDigest)
    }

    /// Whether the card offers only Deny.
    public var isDenyOnly: Bool { !isAllowEverPossible }

    private var isAllowEverPossible: Bool {
        card.denyOnly == nil && !card.textOmitted && roundTripOK && digestMatches && invisibleRunCount == 0
    }

    /// Which way the end of the text is shown: scrolling with a sentinel, or the paged reader.
    public func readMode(gate readGate: ReadToEndGate, at now: ContinuousClock.Instant) -> ReadToEndGate.Mode {
        guard Self.pagedFallbackEnabled else { return .scroll }
        return readGate.mode(digest: localDigest, at: now)
    }

    // MARK: Words

    public var header: String {
        ActCopy.approvalHeader(agent: card.agentName, host: host, tool: card.displayName)
    }

    /// The plain reason Allow is not offered; nil when it may be.
    public var denyOnlyText: String? {
        if let why = card.denyOnly { return ActCopy.denyOnly(why, host: host) }
        if card.textOmitted { return ActCopy.denyOnly(.tooLong, host: host) }
        if !roundTripOK || !digestMatches || invisibleRunCount > 0 { return ActCopy.cantCheckHere(host: host) }
        return nil
    }

    /// `Cody says: List the files`, or nil without a claim.
    public var agentClaim: String? {
        guard let claim = card.description, !claim.isEmpty else { return nil }
        return ActCopy.agentSays(agent: card.agentName, claim: ApprovalDisplayModel.contextText(claim))
    }

    /// The full working directory, hidden characters as tokens.
    public var workingDirectory: String? {
        card.cwd.map { ApprovalDisplayModel.contextText($0, keepingLineFeeds: false) }
    }

    /// The extra fields of a Bash input, `name: value`, shown with the text.
    public var extraLines: [String] {
        card.extras.map {
            "\(ApprovalDisplayModel.contextText($0.name, keepingLineFeeds: false)): "
                + ApprovalDisplayModel.contextText($0.value, keepingLineFeeds: false)
        }
    }

    public var previewLines: [ApprovalPreviewText.Line] {
        guard let preview = card.preview else { return [] }
        return ApprovalPreviewText.lines(for: preview, cwd: card.cwd)
    }

    public func timeLeft(atMs nowMs: UInt64) -> String {
        ApprovalCountdown.label(deadlineAtMs: card.deadlineAtMs, nowMs: nowMs)
    }

    /// The text to read: every line as shown, one string, for the paged reader.
    public var shownLines: [String] { lines.map(\.text) }
}
