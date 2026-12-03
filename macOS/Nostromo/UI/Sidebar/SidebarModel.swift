import AppKit

// The sidebar's rules with no views in them: what each event does to its state, where everything
// sits in each state, what is remembered per display, and when a click or a card closes the panel.
// (See docs/prds/sidebar-appearance.md, "A. The sidebar".)

/// The three things the sidebar can look like.
enum SidebarMode: Equatable {
    case collapsed
    case openPinned
    case openUnpinned
}

enum SidebarBackground: Equatable {
    case opaque
    case glass
}

struct SidebarState: Equatable {
    var isOpen: Bool
    var isPinned: Bool

    /// What a display with nothing saved shows: open and pinned, as the sidebar always was.
    static let firstLaunch = SidebarState(isOpen: true, isPinned: true)

    var mode: SidebarMode {
        guard isOpen else { return .collapsed }
        return isPinned ? .openPinned : .openUnpinned
    }
}

enum SidebarEvent {
    case toggleClicked
    case pinClicked
    case rowClicked
    case clickOutside
    case sidebarSheetOpening
    case approvalCardUnderPanel
}

extension SidebarState {
    static func reduce(_ state: SidebarState, _ event: SidebarEvent) -> SidebarState {
        var next = state
        switch event {
        case .toggleClicked:
            next.isOpen.toggle()
        case .pinClicked:
            next.isPinned.toggle()
        case .rowClicked, .clickOutside, .sidebarSheetOpening, .approvalCardUnderPanel:
            if state.mode == .openUnpinned { next.isOpen = false }
        }
        return next
    }
}

enum SidebarMetrics {
    static let columnWidth = Theme.sidebarColumnWidth
    static let panelWidth = Theme.sidebarWidth
    static let headerHeight = Theme.sidebarHeaderHeight
    static let toggleInset: CGFloat = 6
    static let controlSize: CGFloat = 24

    // The floating card (the open, unpinned panel). Constants the operator judges at the screen.
    static let floatingMargin: CGFloat = 6
    static let floatingCornerRadius: CGFloat = 12
    static let floatingShadowRadius: CGFloat = 12
    static let floatingShadowOpacity: Float = 0.35
    static let floatingShadowOffsetX: CGFloat = 4

    /// Where panes, usage bars and the status bar start: pushed aside only while open and pinned.
    static func contentLeading(_ s: SidebarState) -> CGFloat {
        s.mode == .openPinned ? panelWidth : columnWidth
    }

    /// Width of the sidebar container itself: the floating card sits `floatingMargin` in from its edge.
    static func containerWidth(_ s: SidebarState) -> CGFloat {
        switch s.mode {
        case .collapsed: return columnWidth
        case .openPinned: return panelWidth
        case .openUnpinned: return floatingMargin + panelWidth
        }
    }

    /// Whether the open panel draws as the floating card: exactly when open and unpinned.
    static func floats(_ s: SidebarState) -> Bool { s.mode == .openUnpinned }

    /// The panel surface (card or attached panel) in the container's own coordinates (y up, container
    /// height `h`). Collapsed: `.zero`. Pinned: the full height. Floating: inset by `floatingMargin` at the
    /// leading edge, top and bottom.
    static func panelRect(_ s: SidebarState, containerHeight h: CGFloat) -> CGRect {
        switch s.mode {
        case .collapsed: return .zero
        case .openPinned: return CGRect(x: 0, y: 0, width: panelWidth, height: h)
        case .openUnpinned:
            return CGRect(x: floatingMargin, y: floatingMargin, width: panelWidth, height: h - 2 * floatingMargin)
        }
    }

    /// The toggle in container coordinates: the same in every state.
    static func toggleRect(containerHeight h: CGFloat) -> CGRect {
        CGRect(x: toggleInset, y: h - toggleInset - controlSize, width: controlSize, height: controlSize)
    }

    /// Where clicks land on the sidebar at all: the column, the panel surface and the toggle. Anything else
    /// in the container's bounds (the floating card's margins and shadow) passes through to what is beneath.
    static func hitRegions(_ s: SidebarState, containerHeight h: CGFloat) -> [CGRect] {
        [CGRect(x: 0, y: 0, width: columnWidth, height: h), panelRect(s, containerHeight: h), toggleRect(containerHeight: h)]
    }

    /// The header's height inside the panel surface: the full `headerHeight` when attached, less the margin
    /// when floating, so the list starts `headerHeight` below the window top in every open state.
    static func panelHeaderHeight(_ s: SidebarState) -> CGFloat {
        floats(s) ? headerHeight - floatingMargin : headerHeight
    }

    static func background(_ s: SidebarState, reduceTransparency: Bool, increaseContrast: Bool) -> SidebarBackground {
        s.mode == .openUnpinned && !reduceTransparency && !increaseContrast ? .glass : .opaque
    }
}

/// Open and pinned, remembered per display (beside the display's active focus).
enum SidebarPersistence {
    static func load(displayUUID: String, defaults: UserDefaults) -> SidebarState {
        var state = SidebarState.firstLaunch
        if let open = defaults.object(forKey: DisplayFocusKeys.sidebarOpenKey(displayUUID: displayUUID)) as? Bool {
            state.isOpen = open
        }
        if let pinned = defaults.object(forKey: DisplayFocusKeys.sidebarPinnedKey(displayUUID: displayUUID)) as? Bool {
            state.isPinned = pinned
        }
        return state
    }

    static func save(_ state: SidebarState, displayUUID: String, defaults: UserDefaults) {
        defaults.set(state.isOpen, forKey: DisplayFocusKeys.sidebarOpenKey(displayUUID: displayUUID))
        defaults.set(state.isPinned, forKey: DisplayFocusKeys.sidebarPinnedKey(displayUUID: displayUUID))
    }
}

enum SidebarClickOutside {
    /// A mouse-down closes the panel only when it is open and unpinned, in this window, outside every
    /// exempt rect (the panel and the toggle: a click on the toggle must not both close here and reopen
    /// there), with no sheet up (a click on a sheet's window is not a click "outside").
    static func shouldClose(state: SidebarState, eventInThisWindow: Bool, pointInWindow: CGPoint,
                            exemptRects: [CGRect], sheetAttached: Bool) -> Bool {
        state.mode == .openUnpinned && eventInThisWindow && !sheetAttached
            && !exemptRects.contains { $0.contains(pointInWindow) }
    }
}

enum SidebarOverlayPolicy {
    /// An approval card (or its collapsed bar) that appeared while the unpinned panel was open, and sits
    /// under it, closes the panel: moving the card instead would put an Allow button under the pointer.
    /// A card already showing when the panel opened (`seenAtOpen`) is the operator's choice: the panel
    /// stays and the card shows through the glass. Empty rects are ignored. One place to change the rule.
    static func shouldYield(panelRect: CGRect, cards: [(id: String, rect: CGRect)], seenAtOpen: Set<String>) -> Bool {
        cards.contains { card in
            guard !seenAtOpen.contains(card.id), !card.rect.isEmpty else { return false }
            let overlap = card.rect.intersection(panelRect)
            return !overlap.isNull && overlap.width > 0 && overlap.height > 0
        }
    }
}

/// The unpinned panel's glass: a material under a dark scrim, so row labels and the leading bars keep
/// their contrast over the panes beneath.
///
/// `scrimAlpha` is the operator's choice (2026-12-03): more glass, knowing that no even scrim below about
/// 0.92 holds every label at 4.5:1 and every bar at 3:1 over every bright backdrop. At 0.65 they hold over
/// the app's ordinary pane backgrounds (`Theme.bg`, `Theme.bgBar`, each mixed 10% toward white for blurred
/// text). Over brighter fills some pairings fall short: `Theme.codeBlockBackground` (`fgMuted` on a blocking
/// row, the red bar on the active and blocking rows), text selection highlights and light web pages (more
/// pairings). `SidebarGlassContrastTests` records the measured ratio of every pairing over each, so a
/// colour change that moves one is caught.
enum SidebarGlass {
    static let scrimAlpha: CGFloat = 0.65
}
