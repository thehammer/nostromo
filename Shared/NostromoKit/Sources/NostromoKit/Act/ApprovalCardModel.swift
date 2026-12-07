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
    /// A tab is NOT counted: the daemon allows it (`is_hidden_char` in `src/approvals/device.rs`), and
    /// the card still draws it as its visible token. See `uncountedCodePoints`.
    public let invisibleRunCount: Int

    /// The invisible code points the daemon's `is_hidden_char` does not count: a tab and a line feed.
    /// Pinned against the Rust source by a test, so the two cannot drift.
    public static let uncountedCodePoints: Set<UInt32> = [0x09, 0x0A]

    public init(card: ApprovalCardWire, gate: ApprovalsGate, host: String) {
        self.card = card
        self.gate = gate
        self.host = host
        let rendered = ApprovalDisplayModel.renderLines(card.display)
        lines = rendered.lines
        invisibleRunCount = rendered.lines.flatMap(\.runs).filter {
            $0.kind == .invisible && !($0.codePoint.map(Self.uncountedCodePoints.contains) ?? false)
        }.count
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

    /// Whether Allow is enabled: available, and the end of the text has been on screen for a second.
    public func allowEnabled(atMs nowMs: UInt64, gate readGate: ReadToEndGate, at now: ContinuousClock.Instant) -> Bool {
        allowAvailable(atMs: nowMs) && readGate.isRead(digest: localDigest, at: now)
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

    /// The header names the SIGNED tool (`tool_name` is in the digest; `display_name` is not, so on a
    /// plain connection it could say "Read" above a Bash command).
    public var header: String {
        ActCopy.approvalHeader(agent: Self.token(card.agentName), host: host, tool: Self.token(card.toolName))
    }

    /// The sentence of the Face ID sheet that confirms one Allow: the same names, the same tokens.
    public var faceIDReason: String {
        ActCopy.allowReason(agent: Self.token(card.agentName), tool: Self.token(card.toolName), host: host)
    }

    /// A name from the card with every hidden character as its visible token, so a real U+202C (or
    /// any other control) in it cannot end the left-to-right override that wraps the header.
    private static func token(_ name: String) -> String {
        ApprovalDisplayModel.contextText(name, keepingLineFeeds: false)
    }

    /// The header as drawn (forced left to right).
    public var shownHeader: String { ApprovalBidi.forced(header) }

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

    /// The working directory as drawn (forced left to right).
    public var shownWorkingDirectory: String? { workingDirectory.map(ApprovalBidi.forced) }

    /// The extra fields of a Bash input, `name: value`, shown with the text.
    public var extraLines: [String] {
        card.extras.map {
            "\(ApprovalDisplayModel.contextText($0.name, keepingLineFeeds: false)): "
                + ApprovalDisplayModel.contextText($0.value, keepingLineFeeds: false)
        }
    }

    /// Each extra as drawn: its name and its value each forced left to right.
    public var shownExtraLines: [String] {
        card.extras.map {
            ApprovalBidi.forced(ApprovalDisplayModel.contextText($0.name, keepingLineFeeds: false)) + ": "
                + ApprovalBidi.forced(ApprovalDisplayModel.contextText($0.value, keepingLineFeeds: false))
        }
    }

    /// The agent's claim as drawn (forced left to right).
    public var shownAgentClaim: String? { agentClaim.map(ApprovalBidi.forced) }

    /// What the line of a card shows in its gutter: its number, or a mark for a line that continues
    /// the one before it (no newline between them in the request). Wrapped rows have no gutter text.
    public static func gutter(for line: ApprovalRenderLine) -> String {
        line.cont ? "\u{21B3}" : String(line.number)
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

    /// The caption over the host's preview: it is the host's summary, not what Allow signs.
    public var previewCaption: String { ActCopy.previewCaption(host: host) }
}

// MARK: - What the buttons do

/// What the card's two buttons show and whether each is enabled, from the card, the read gate, the
/// state of the answer and the clock. The view only draws this.
public struct ApprovalCardControls: Equatable {
    /// A Deny-only card has no Allow at all.
    public let showsAllow: Bool
    /// No buttons at all: the stall is no longer waiting, the card only shows its outcome.
    public let readOnly: Bool
    public let allowTitle: String
    public let allowEnabled: Bool
    /// Tapping Allow opens the paged reader (the end cannot be observed and has not been read).
    public let allowOpensReader: Bool
    public let denyEnabled: Bool

    /// `appearanceGuard`: the card's own first second (the chat view always sets it).
    /// `canAnswer`: the chat is current and the gate open, so a tap would do something. Without it both
    /// buttons look disabled. `now` is the monotonic clock (for the pause before Allow).
    public init(model: ApprovalCardModel, readGate: ReadToEndGate, state: ApprovalChoiceState?,
                mode: ReadToEndGate.Mode, nowMs: UInt64, now: ContinuousClock.Instant,
                canAnswer: Bool = true, readOnly: Bool = false, appearanceGuard: Bool = false) {
        // With the guard on, neither button works until the card has been on screen for a second.
        let armed = !appearanceGuard || readGate.hasBeenShownLongEnough(digest: model.localDigest, at: now)
        let inFlight = state?.isInFlight == true
        let finished: Bool
        switch state {
        case .answered?, .answeredElsewhere?: finished = true
        default: finished = false
        }
        let read = readGate.isRead(digest: model.localDigest, at: now)
        self.readOnly = readOnly
        showsAllow = !model.isDenyOnly
        allowOpensReader = mode == .paged && !read
        allowTitle = allowOpensReader ? ActCopy.reviewToAllow : ActCopy.allowOnce
        let open = canAnswer && armed && !readOnly && !inFlight && !finished && model.allowAvailable(atMs: nowMs)
        allowEnabled = open && (read || allowOpensReader)
        denyEnabled = canAnswer && armed && !readOnly && !inFlight && !finished && model.gate == .open
    }
}

/// The text cut into pages for the paged reader, which is the fallback when the end of the text
/// cannot be observed in the scroll view.
public enum ApprovalCardPages {

    /// One row group on a page: a whole line, or a piece of one that is too long for a page.
    public struct Row: Equatable {
        /// The line's index in the card (0-based).
        public let line: Int
        public let text: String
        /// This is the first piece of its line (the gutter shows the line's number only here).
        public let startsLine: Bool
        /// The line goes on, on the next page: a visible mark is drawn after the text.
        public let continuesOnNextPage: Bool
    }

    /// The mark drawn after a piece of a line that goes on, on the next page.
    public static let continuationMark = "\u{21A9}"

    /// Lines laid out in pages of at most `rowsPerPage` rows, a line taking `ceil(count / columns)`
    /// rows. A page break falls BETWEEN lines; only a line longer than a whole page is cut, at a
    /// character boundary that never falls inside a `⟨ … ⟩` token, and the piece before the cut
    /// carries `continuesOnNextPage`. Nothing is dropped.
    public static func pages(of lines: [String], rowsPerPage: Int = 14, columns: Int = 36) -> [[Row]] {
        let rows = max(1, rowsPerPage)
        let width = max(1, columns)
        func needed(_ text: Substring) -> Int { max(1, (text.count + width - 1) / width) }
        var pages: [[Row]] = []
        var page: [Row] = []
        var used = 0
        func startNewPage() { pages.append(page); page = []; used = 0 }
        for (index, line) in lines.enumerated() {
            var rest = Substring(line)
            var first = true
            while true {
                if used == rows { startNewPage() }
                let cost = needed(rest)
                if cost <= rows - used {
                    page.append(Row(line: index, text: String(rest), startsLine: first, continuesOnNextPage: false))
                    used += cost
                    break
                }
                // A page break falls between lines: a line that fits a page of its own starts one.
                if first, cost <= rows, !page.isEmpty { startNewPage(); continue }
                // Longer than a whole page: fill what is left of this one and continue on the next.
                let room = (rows - used) * width
                var cut = cutIndex(in: rest, atMost: room)
                if cut == rest.startIndex {
                    // A token that starts here does not fit what is left: it gets a page of its own.
                    if used > 0 { startNewPage(); continue }
                    // Longer than a whole page itself: nothing else to do but cut it.
                    cut = rest.index(rest.startIndex, offsetBy: min(room, rest.count))
                }
                page.append(Row(line: index, text: String(rest[..<cut]), startsLine: first, continuesOnNextPage: true))
                rest = rest[cut...]
                first = false
                startNewPage()
            }
        }
        if !page.isEmpty || pages.isEmpty { pages.append(page) }
        return pages
    }

    /// A character boundary at most `count` characters in, never inside a `⟨ … ⟩` token. It is the start
    /// of `text` when a token begins there and does not fit `count`: the caller moves to a fresh page.
    private static func cutIndex(in text: Substring, atMost count: Int) -> Substring.Index {
        var cut = text.index(text.startIndex, offsetBy: min(count, text.count))
        let head = text[..<cut]
        if let open = head.lastIndex(of: "\u{27E8}"), !head[open...].contains("\u{27E9}") {
            cut = open
        }
        return cut
    }
}
