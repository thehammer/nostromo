import XCTest
import AppKit

// The sidebar's rules with no views: the state table from docs/prds/sidebar-appearance.md, where the
// content starts in each state, what is remembered per display, and when a click or a card closes the panel.

final class SidebarModelTests: XCTestCase {

    private func state(_ mode: SidebarMode, pinned: Bool? = nil) -> SidebarState {
        switch mode {
        case .collapsed: return SidebarState(isOpen: false, isPinned: pinned ?? true)
        case .openPinned: return SidebarState(isOpen: true, isPinned: true)
        case .openUnpinned: return SidebarState(isOpen: true, isPinned: false)
        }
    }

    // MARK: State table

    func testToggleOpensACollapsedSidebarAndKeepsItsPin() {
        for pinned in [true, false] {
            let next = SidebarState.reduce(SidebarState(isOpen: false, isPinned: pinned), .toggleClicked)
            XCTAssertEqual(next, SidebarState(isOpen: true, isPinned: pinned))
        }
    }

    func testToggleCollapsesAnOpenSidebarWhetherPinnedOrNot() {
        XCTAssertEqual(SidebarState.reduce(state(.openPinned), .toggleClicked).mode, .collapsed)
        XCTAssertEqual(SidebarState.reduce(state(.openUnpinned), .toggleClicked).mode, .collapsed)
        // and keeps the pin
        XCTAssertTrue(SidebarState.reduce(state(.openPinned), .toggleClicked).isPinned)
        XCTAssertFalse(SidebarState.reduce(state(.openUnpinned), .toggleClicked).isPinned)
    }

    func testPinClickedFlipsThePinAndNothingElseInEveryMode() {
        for pinned in [true, false] {
            let s = SidebarState(isOpen: false, isPinned: pinned)
            XCTAssertEqual(SidebarState.reduce(s, .pinClicked), SidebarState(isOpen: false, isPinned: !pinned),
                           "pin while collapsed flips pin only")
        }
        XCTAssertEqual(SidebarState.reduce(state(.openPinned), .pinClicked).mode, .openUnpinned)
        XCTAssertEqual(SidebarState.reduce(state(.openUnpinned), .pinClicked).mode, .openPinned)
    }

    func testRowClickClickOutsideSheetAndApprovalCardCloseOnlyAnOpenUnpinnedPanel() {
        let closers: [SidebarEvent] = [.rowClicked, .clickOutside, .sidebarSheetOpening, .approvalCardUnderPanel]
        for event in closers {
            XCTAssertEqual(SidebarState.reduce(state(.openUnpinned), event), SidebarState(isOpen: false, isPinned: false),
                           "\(event) closes the unpinned panel")
            XCTAssertEqual(SidebarState.reduce(state(.openPinned), event), state(.openPinned),
                           "\(event) leaves a pinned panel alone")
            XCTAssertEqual(SidebarState.reduce(state(.collapsed, pinned: true), event), state(.collapsed, pinned: true),
                           "\(event) leaves a collapsed pinned sidebar alone")
            XCTAssertEqual(SidebarState.reduce(state(.collapsed, pinned: false), event), state(.collapsed, pinned: false),
                           "\(event) leaves a collapsed unpinned sidebar alone")
        }
    }

    func testModeNamesTheThreeLooks() {
        XCTAssertEqual(SidebarState(isOpen: false, isPinned: true).mode, .collapsed)
        XCTAssertEqual(SidebarState(isOpen: false, isPinned: false).mode, .collapsed)
        XCTAssertEqual(SidebarState(isOpen: true, isPinned: true).mode, .openPinned)
        XCTAssertEqual(SidebarState(isOpen: true, isPinned: false).mode, .openUnpinned)
    }

    // MARK: Metrics

    func testContentStartsAfterThePanelOnlyWhileOpenAndPinned() {
        XCTAssertEqual(SidebarMetrics.contentLeading(state(.openPinned)), 160)
        XCTAssertEqual(SidebarMetrics.contentLeading(state(.openUnpinned)), 36)
        XCTAssertEqual(SidebarMetrics.contentLeading(state(.collapsed)), 36)
    }

    func testContainerIsThePanelWidthWhenOpenAndTheColumnWidthWhenCollapsed() {
        XCTAssertEqual(SidebarMetrics.containerWidth(state(.openPinned)), 160)
        XCTAssertEqual(SidebarMetrics.containerWidth(state(.openUnpinned)), 166)   // the floating card's 6 pt margin + 160
        XCTAssertEqual(SidebarMetrics.containerWidth(state(.collapsed)), 36)
    }

    func testAFreshDisplayStartsWhereTheSidebarAlwaysWas() {
        XCTAssertEqual(SidebarMetrics.contentLeading(.firstLaunch), Theme.sidebarWidth)
        XCTAssertEqual(SidebarMetrics.contentLeading(.firstLaunch), 160)
    }

    func testOnlyAnOpenUnpinnedPanelIsGlassAndOnlyWithBothAccessibilitySettingsOff() {
        for mode in [SidebarMode.collapsed, .openPinned, .openUnpinned] {
            for rt in [false, true] {
                for ic in [false, true] {
                    let expected: SidebarBackground = (mode == .openUnpinned && !rt && !ic) ? .glass : .opaque
                    XCTAssertEqual(SidebarMetrics.background(state(mode), reduceTransparency: rt, increaseContrast: ic),
                                   expected, "mode \(mode) reduceTransparency \(rt) increaseContrast \(ic)")
                }
            }
        }
    }

    // MARK: Persistence

    private func throwawayDefaults() -> UserDefaults {
        let name = "SidebarModelTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name)!
        addTeardownBlock { defaults.removePersistentDomain(forName: name) }
        return defaults
    }

    func testADisplayWithNothingSavedIsOpenAndPinned() {
        XCTAssertEqual(SidebarPersistence.load(displayUUID: "D1", defaults: throwawayDefaults()),
                       SidebarState(isOpen: true, isPinned: true))
    }

    func testSavedStateComesBackExactly() {
        let defaults = throwawayDefaults()
        for open in [true, false] {
            for pinned in [true, false] {
                let s = SidebarState(isOpen: open, isPinned: pinned)
                SidebarPersistence.save(s, displayUUID: "D1", defaults: defaults)
                XCTAssertEqual(SidebarPersistence.load(displayUUID: "D1", defaults: defaults), s)
            }
        }
    }

    func testTwoDisplaysRememberTheirOwnState() {
        let defaults = throwawayDefaults()
        SidebarPersistence.save(SidebarState(isOpen: false, isPinned: false), displayUUID: "A", defaults: defaults)
        SidebarPersistence.save(SidebarState(isOpen: true, isPinned: true), displayUUID: "B", defaults: defaults)
        XCTAssertEqual(SidebarPersistence.load(displayUUID: "A", defaults: defaults), SidebarState(isOpen: false, isPinned: false))
        XCTAssertEqual(SidebarPersistence.load(displayUUID: "B", defaults: defaults), SidebarState(isOpen: true, isPinned: true))
        XCTAssertEqual(SidebarPersistence.load(displayUUID: "C", defaults: defaults), .firstLaunch)
    }

    func testStateIsKeptUnderTheDocumentedDefaultsKeys() {
        let defaults = throwawayDefaults()
        SidebarPersistence.save(SidebarState(isOpen: false, isPinned: false), displayUUID: "U-1", defaults: defaults)
        XCTAssertEqual(defaults.object(forKey: "nostromo.display.U-1.sidebarOpen") as? Bool, false)
        XCTAssertEqual(defaults.object(forKey: "nostromo.display.U-1.sidebarPinned") as? Bool, false)
    }

    // MARK: Click outside

    private let panel = CGRect(x: 0, y: 0, width: 160, height: 900)

    private func shouldClose(_ s: SidebarState, sameWindow: Bool = true, at p: CGPoint = CGPoint(x: 500, y: 400),
                             sheet: Bool = false) -> Bool {
        SidebarClickOutside.shouldClose(state: s, eventInThisWindow: sameWindow, pointInWindow: p,
                                        exemptRects: [panel], sheetAttached: sheet)
    }

    func testAClickOutsideAnOpenUnpinnedPanelInThisWindowClosesIt() {
        XCTAssertTrue(shouldClose(state(.openUnpinned)))
    }

    func testAClickInsideThePanelDoesNotClose() {
        XCTAssertFalse(shouldClose(state(.openUnpinned), at: CGPoint(x: 80, y: 400)))
    }

    func testAClickInAnotherWindowDoesNotClose() {
        XCTAssertFalse(shouldClose(state(.openUnpinned), sameWindow: false))
    }

    func testAClickWhileASheetIsAttachedDoesNotClose() {
        XCTAssertFalse(shouldClose(state(.openUnpinned), sheet: true))
    }

    func testAClickNeverClosesAPinnedOrCollapsedSidebar() {
        XCTAssertFalse(shouldClose(state(.openPinned)))
        XCTAssertFalse(shouldClose(state(.collapsed, pinned: false)))
        XCTAssertFalse(shouldClose(state(.collapsed, pinned: true)))
    }

    // MARK: Approval cards

    private func yields(_ cards: [(id: String, rect: CGRect)], seen: Set<String> = []) -> Bool {
        SidebarOverlayPolicy.shouldYield(panelRect: panel, cards: cards, seenAtOpen: seen)
    }

    private let overlapping = CGRect(x: 100, y: 300, width: 400, height: 200)

    func testANewCardOverlappingThePanelMakesItYield() {
        XCTAssertTrue(yields([("a", overlapping)]))
        XCTAssertTrue(yields([("b", CGRect(x: 500, y: 0, width: 10, height: 10)), ("a", overlapping)]))
    }

    func testACardSeenWhenThePanelOpenedNeverMakesItYield() {
        XCTAssertFalse(yields([("a", overlapping)], seen: ["a"]))
    }

    func testANewCardThatDoesNotOverlapDoesNotMakeItYield() {
        XCTAssertFalse(yields([("a", CGRect(x: 300, y: 300, width: 400, height: 200))]))
    }

    func testANewCardAlongsideASeenOneStillMakesItYield() {
        XCTAssertTrue(yields([("a", overlapping), ("b", overlapping)], seen: ["a"]))
    }

    func testASeenCardGoingAndANewOneArrivingMakesItYield() {
        XCTAssertTrue(yields([("b", overlapping)], seen: ["a"]))
    }

    func testACardThatOnlyTouchesThePanelEdgeDoesNotMakeItYield() {
        XCTAssertFalse(yields([("a", CGRect(x: 160, y: 300, width: 400, height: 200))]))
    }

    func testAnEmptyCardRectDoesNotMakeThePanelYield() {
        XCTAssertFalse(yields([("a", CGRect(x: 50, y: 50, width: 0, height: 0))]))
        XCTAssertFalse(yields([("a", CGRect(x: 50, y: 50, width: 0, height: 100))]))
    }

    func testNoCardsMeansNoYield() {
        XCTAssertFalse(yields([]))
    }
}
