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

    /// Where panes, usage bars and the status bar start: pushed aside only while open and pinned.
    static func contentLeading(_ s: SidebarState) -> CGFloat {
        s.mode == .openPinned ? panelWidth : columnWidth
    }

    /// Width of the sidebar container itself.
    static func containerWidth(_ s: SidebarState) -> CGFloat {
        s.isOpen ? panelWidth : columnWidth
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
    /// A mouse-down closes the panel only when it is open and unpinned, in this window, outside the
    /// panel, with no sheet up (a click on a sheet's window is not a click "outside").
    static func shouldClose(state: SidebarState, eventInThisWindow: Bool, pointInWindow: CGPoint,
                            panelRectInWindow: CGRect, sheetAttached: Bool) -> Bool {
        state.mode == .openUnpinned && eventInThisWindow && !sheetAttached && !panelRectInWindow.contains(pointInWindow)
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
/// their contrast whatever the panes beneath draw.
///
/// `worstCaseBackdrop` is the brightest opaque large-area fill a pane draws (`Theme.selectionBackground`,
/// 80/125/215), mixed 10% toward white for blurred text. `scrimAlpha` is the smallest step of
/// 0.50, 0.55 … 0.95 that keeps every row label at 4.5:1 and every bar at 3:1 over it (pinned in
/// `SidebarGlassContrastTests`): 0.90 leaves `fgMuted` at 4.47:1 on a blocking row, 0.95 gives 4.74:1
/// there. `needsYouNow`'s bar on a blocking row is 3.03:1.
enum SidebarGlass {
    static let scrimAlpha: CGFloat = 0.95
    /// Built from the colour's own components (no colour-space conversion), so the figure is the same on
    /// every machine; the contrast test does its arithmetic the same way.
    static let worstCaseBackdrop: NSColor = {
        let c = Theme.selectionBackground.cgColor.components ?? [80/255, 125/255, 215/255]
        func mixed(_ v: CGFloat) -> CGFloat { v * 0.9 + 0.1 }
        return NSColor(srgbRed: mixed(c[0]), green: mixed(c[1]), blue: mixed(c[2]), alpha: 1)
    }()
}
