// NostromoKit — TurnUserSlot.swift
//
// What a turn's user slot draws on the phone: the operator's message, or a muted marker for a turn the
// daemon says the user did not type. Keyed on the daemon's `origin` (and `sentFrom`) only, never on the
// turn's text. Every string a marker draws is sanitized by `WakeMarkerText` / `TerminalDeliveryText`
// (or `FoldTextSanitizer` here), and nothing in it is markup.

import Foundation

public enum TurnUserSlot: Equatable {
    /// `leftover`: text the agent received that the marker does not explain (terminal origins only);
    /// drawn as a bubble under the marker, so nothing the agent received is hidden.
    case marker(WakeMarkerText.InjectedTurnMarker, leftover: String?)
    case message

    /// First match wins: a device's message is always the operator's; a turn with no marker origin is
    /// a message; a terminal origin keeps any text its elements do not explain; any other marker origin
    /// is a marker alone.
    public static func of(_ turn: DaemonTurn) -> TurnUserSlot {
        if turn.sentFrom != nil { return .message }
        guard let m = marker(for: turn.origin) else { return .message }
        switch turn.origin {
        case .terminalDelivery(let items)?, .terminalFollowNotice(let items)?:
            return .marker(m, leftover: TerminalDeliveryText.unshownText(for: items, in: turn.userInput))
        default:
            return .marker(m, leftover: nil)
        }
    }

    /// The marker for an origin, or nil (no origin, a local command).
    public static func marker(for origin: TurnOriginWire?) -> WakeMarkerText.InjectedTurnMarker? {
        switch origin {
        case .peerMessage?, .injectedContext?:
            return WakeMarkerText.injectedTurnMarker(for: origin)
        case .motherJobNotice(let items)?:
            return WakeMarkerText.InjectedTurnMarker(label: "Mother", content: WakeMarkerText.motherNotice(items))
        case .taskWake(let items, let omitted)?:
            return WakeMarkerText.InjectedTurnMarker(label: "Background",
                                                     content: WakeMarkerText.taskWake(items, omitted: omitted))
        case .terminalDelivery(let items)?, .terminalFollowNotice(let items)?:
            return WakeMarkerText.InjectedTurnMarker(label: "Terminal", content: terminalContent(items))
        case .localCommand?, nil:
            return nil
        }
    }

    // MARK: Terminal

    private static let terminalLineLimit = 120

    private static func terminalContent(_ items: [TerminalOriginItem]) -> WakeMarkerContent {
        if items.count == 1, let item = items.first {
            let line = clean(TerminalDeliveryText.summary(for: item))
            let spoken: String
            if item.isNotice {
                spoken = line
            } else {
                let full = clean(TerminalDeliveryText.spokenLabel(for: item, isExpanded: false))
                let tail = ", collapsed"
                spoken = full.hasSuffix(tail) ? String(full.dropLast(tail.count)) : full
            }
            return WakeMarkerContent(line: line, tooltipLines: [],
                                     accessibilityLabel: spoken + ". Not typed by you.", target: .none)
        }
        let n = items.count
        var lines = items.prefix(WakeMarkerText.tooltipJobLimit).map { clean(TerminalDeliveryText.summary(for: $0)) }
        if n > WakeMarkerText.tooltipJobLimit { lines.append("…and \(n - WakeMarkerText.tooltipJobLimit) more") }
        return WakeMarkerContent(line: "\(n) terminal updates", tooltipLines: lines,
                                 accessibilityLabel: "\(n) terminal updates. " + lines.joined(separator: "; "),
                                 target: .none)
    }

    private static func clean(_ text: String) -> String {
        let s = FoldTextSanitizer.sanitize(text)
        return s.count > terminalLineLimit ? String(s.prefix(terminalLineLimit - 1)) + "…" : s
    }
}

extension WakeMarkerText.InjectedTurnMarker {
    /// Whether the row has details to show behind a tap. A hosted injected-context marker has none (the
    /// relay drops its text); a Mother, wake, peer or multi-item terminal marker does.
    public var isExpandable: Bool { !content.tooltipLines.isEmpty }
}
