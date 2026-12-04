import Foundation

/// Decides when a terminal's `backgroundOpacity` must really be set. SwiftTerm's setter does a full colour
/// refresh (attribute caches cleared, whole screen redrawn), and the wash publishes on every appearance
/// change, so a slider drag would refresh every terminal on every tick. The terminal only ever needs 0
/// (pane drawn translucent: default-background cells show the wash) or 1 (pane drawn opaque), so it is set
/// only when that value differs from the last one applied. No SwiftTerm here: the test bundle cannot link it.
struct TerminalOpacityGate {
    private var lastApplied: Double?

    /// The terminal opacity for a pane opacity: 0 while the pane is translucent, 1 once it is opaque.
    static func terminalOpacity(forPaneOpacity paneOpacity: Double) -> Double {
        paneOpacity < 1 ? 0 : 1
    }

    /// The value to set on the terminal, or nil when it already has it.
    mutating func valueToApply(forPaneOpacity paneOpacity: Double) -> Double? {
        let wanted = Self.terminalOpacity(forPaneOpacity: paneOpacity)
        guard wanted != lastApplied else { return nil }
        lastApplied = wanted
        return wanted
    }
}
