// Nostromo iOS — TabStripView.swift
//
// A horizontal tab strip over a region's content (W5 — ios-curated-view-
// parity, D1). Replaces the old per-pane `TabView`/`.tabItem`, which nested
// a second bottom tab bar inside the app's own root five-tab bar — this
// renders as a plain view at the TOP of the region's content instead, at
// both compact and (later, W6) regular width.
//
// Parameterised by region (a `[TabPlanEntry]`, a frontmost pane id, an
// unread predicate, a caption, and a selection callback) rather than being a
// singleton, even though `DynamicFocusView` only ever instantiates one of
// these today — W6 (regular width) instantiates one per simultaneously-
// visible region without this view needing to change shape.
//
// The drawing lives in Hudson (`HudsonSwiftUI.TabStrip`); this is the thin
// wrapper that keeps the host's `reason:` parameter name.
//
// Selecting a tab is local client state (`onSelect`), with no daemon round
// trip — see `DaemonStore.selectPane`.
import SwiftUI
import NostromoKit
import HudsonSwiftUI

struct TabStripView: View {
    let entries:         [TabPlanEntry]
    let frontmostPaneId: String
    /// The frontmost tab's `PaneAddress.reason` (D8) — a one-line caption
    /// beneath the strip. `nil`/empty renders nothing.
    let reason:          String?
    let isUnread:        (String) -> Bool
    let onSelect:        (String) -> Void

    var body: some View {
        TabStrip(
            entries: entries,
            frontmostPaneId: frontmostPaneId,
            caption: reason,
            isUnread: isUnread,
            onSelect: onSelect
        )
    }
}
