import XCTest
import AppKit

// The sidebar inside a real MainLayout in an off-screen 1440x900 window: where the panes start in each
// state, the floating card (a rounded, shadowed panel inset 6 pt from the window's edges while open and
// unpinned), that the toggle never moves, what is stacked above what, where a click lands, the accessibility
// surface, Reduce Motion, Reduce Transparency / Increase Contrast, and that the state is remembered per display.

final class SidebarLayoutTests: XCTestCase {

    private final class FixedWindow: NSWindow {
        override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
    }

    private var focusStore: FocusStore!
    private var windows: [NSWindow] = []

    override func setUpWithError() throws {
        try super.setUpWithError()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("SidebarLayoutTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        focusStore = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
        focusStore.add(Focus(id: UUID().uuidString, agentTag: "cody", projectPath: "/Users/hammer/Code/nostromo-sidebar-test",
                             isBuiltIn: false, label: "Sidebar test focus"))
    }

    override func tearDown() {
        for w in windows { w.orderOut(nil); w.contentView = nil }
        windows = []
        super.tearDown()
    }

    // MARK: Harness

    private func throwawayDefaults() -> UserDefaults {
        let name = "SidebarLayoutTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name)!
        addTeardownBlock { defaults.removePersistentDomain(forName: name) }
        return defaults
    }

    private final class Flags {
        var reduceMotion = true
        var reduceTransparency = false
        var increaseContrast = false
    }

    /// Stands in for the slide animation: the constraint lands on its target at once, the completion waits
    /// for the test. Each call is recorded: the constraint, the constant it had when called, and the target.
    private final class Slides {
        struct Call {
            let constraint: NSLayoutConstraint
            let start: CGFloat
            let target: CGFloat
        }
        var calls: [Call] = []
        var completions: [() -> Void] = []
        lazy var run: (NSLayoutConstraint, CGFloat, @escaping () -> Void) -> Void = { [unowned self] constraint, width, completion in
            self.calls.append(Call(constraint: constraint, start: constraint.constant, target: width))
            constraint.constant = width
            self.completions.append(completion)
        }
        func finishAll() {
            let pending = completions
            completions = []
            pending.forEach { $0() }
        }
    }

    private func makeLayout(uuid: String = "sidebar-\(UUID().uuidString)", defaults: UserDefaults? = nil,
                            flags: Flags = Flags(), approvals: ApprovalStore = ApprovalRecorder().makeStore(),
                            slides: Slides? = nil, beforeWindow: ((MainLayout) -> Void)? = nil) -> MainLayout {
        var env = SidebarController.Environment(defaults: defaults ?? throwawayDefaults(),
                                                reduceMotion: { flags.reduceMotion },
                                                reduceTransparency: { flags.reduceTransparency },
                                                increaseContrast: { flags.increaseContrast })
        env.approvals = approvals
        if let slides { env.slide = slides.run }
        let layout = MainLayout(windowIndex: 0, displayUUID: uuid, focusStore: focusStore, sidebarEnvironment: env)
        beforeWindow?(layout)   // what a restored window already shows when it first gets its window
        let size = NSSize(width: 1440, height: 900)
        let window = FixedWindow(contentRect: NSRect(origin: NSPoint(x: 40, y: 40), size: size),
                                 styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .darkAqua)
        window.contentView = layout
        window.setContentSize(size)
        window.alphaValue = 0
        window.orderFront(nil)
        windows.append(window)
        settle(layout)
        return layout
    }

    private func settle(_ layout: MainLayout) {
        layout.needsLayout = true
        layout.layoutSubtreeIfNeeded()
    }

    private func waitUntil(_ condition: @escaping () -> Bool, timeout: TimeInterval = 5) {
        let expectation = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in condition() }, object: nil)
        wait(for: [expectation], timeout: timeout)
    }

    private func first<T: NSView>(_ type: T.Type, in layout: MainLayout) -> T {
        layout.subviews.compactMap { $0 as? T }.first!
    }

    private func tabBar(_ layout: MainLayout) -> TabBarView {
        descendants(of: layout, TabBarView.self).first!
    }

    /// The plain `NSView` that holds the panes: a direct subview of exactly class `NSView`, not the sidebar.
    private func contentContainer(_ layout: MainLayout) -> NSView {
        let candidates = layout.subviews.filter { type(of: $0) == NSView.self && $0 !== layout.sidebar.container }
        XCTAssertFalse(candidates.isEmpty, "found no plain NSView content container")
        return candidates.max { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }!
    }

    private func windowRect(_ v: NSView) -> NSRect { v.convert(v.bounds, to: nil) }

    private func assertRect(_ actual: CGRect, _ expected: CGRect, _ what: String = "", accuracy: CGFloat = 0.5,
                            file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(actual.minX, expected.minX, accuracy: accuracy, "\(what) x", file: file, line: line)
        XCTAssertEqual(actual.minY, expected.minY, accuracy: accuracy, "\(what) y", file: file, line: line)
        XCTAssertEqual(actual.width, expected.width, accuracy: accuracy, "\(what) width", file: file, line: line)
        XCTAssertEqual(actual.height, expected.height, accuracy: accuracy, "\(what) height", file: file, line: line)
    }

    /// The deepest view under a point given in window coordinates. `hitTest(_:)` takes its point in the
    /// receiver's superview's coordinates (the window's frame view, for the content view).
    private func hitView(_ layout: MainLayout, atWindowPoint p: CGPoint) -> NSView? {
        guard let frameView = layout.superview else {
            XCTFail("the layout has no superview")
            return nil
        }
        return layout.hitTest(frameView.convert(p, from: nil))
    }

    private let collapsedState = SidebarState(isOpen: false, isPinned: false)
    private let pinnedState = SidebarState(isOpen: true, isPinned: true)
    private let floatingState = SidebarState(isOpen: true, isPinned: false)

    /// A layout whose window opens with this state already restored (no slide runs to get there).
    private func makeRestoredLayout(_ state: SidebarState, flags: Flags = Flags(), slides: Slides? = nil) -> MainLayout {
        let defaults = throwawayDefaults()
        let uuid = "sidebar-restored-\(UUID().uuidString)"
        SidebarPersistence.save(state, displayUUID: uuid, defaults: defaults)
        return makeLayout(uuid: uuid, defaults: defaults, flags: flags, slides: slides)
    }

    /// The floating card as the window sees it: inset 6 pt from the top, bottom and leading edges.
    private let floatingCard = CGRect(x: 6, y: 6, width: 160, height: 888)

    private func descendants<T: NSView>(of root: NSView, _ type: T.Type) -> [T] {
        root.subviews.flatMap { sub -> [T] in
            (sub as? T).map { [$0] + descendants(of: sub, type) } ?? descendants(of: sub, type)
        }
    }

    private func assertContentStarts(at x: CGFloat, _ layout: MainLayout, file: StaticString = #filePath, line: UInt = #line) {
        settle(layout)
        XCTAssertEqual(windowRect(contentContainer(layout)).minX, x, accuracy: 0.5, "content", file: file, line: line)
        XCTAssertEqual(windowRect(first(PaceBarsView.self, in: layout)).minX, x, accuracy: 0.5, "usage bars", file: file, line: line)
        XCTAssertEqual(windowRect(first(StatusBarView.self, in: layout)).minX, x, accuracy: 0.5, "status bar", file: file, line: line)
    }

    private func setState(_ layout: MainLayout, open: Bool, pinned: Bool) {
        if layout.sidebar.state.isPinned != pinned { layout.sidebar.togglePin() }
        if layout.sidebar.state.isOpen != open { layout.sidebar.toggle() }
        settle(layout)
    }

    // MARK: Where things sit

    func testByDefaultTheSidebarIsOpenAndPinnedAndPanesStartAfterIt() {
        let layout = makeLayout()
        XCTAssertEqual(layout.sidebar.state, SidebarState(isOpen: true, isPinned: true))
        assertContentStarts(at: 160, layout)
        XCTAssertEqual(windowRect(layout.sidebar.container).width, 160, accuracy: 0.5)
        let list = tabBar(layout)
        XCTAssertFalse(list.isHiddenOrHasHiddenAncestor)
        // The focus list reaches the tab bar on the next main-queue turn.
        waitUntil { !self.descendants(of: list, NavTabItem.self).isEmpty }
        XCTAssertFalse(descendants(of: list, NavTabItem.self).isEmpty, "the focus rows are there")
    }

    func testCollapsingLeavesA36PointColumnAndPanesStartAfterIt() {
        let layout = makeLayout()
        layout.sidebar.toggle()
        assertContentStarts(at: 36, layout)
        XCTAssertEqual(windowRect(layout.sidebar.container).width, 36, accuracy: 0.5)
    }

    func testTheToggleDoesNotMoveWhenTheSidebarCollapsesReopensOrFloats() {
        let layout = makeLayout()
        let container = layout.sidebar.container
        let toggle = container.toggleButton
        let before = windowRect(toggle)
        assertRect(before, CGRect(x: 6, y: 870, width: 24, height: 24), "pinned, at the start")
        let sequence: [(open: Bool, pinned: Bool, name: String)] = [
            (false, false, "collapsed"), (true, true, "pinned"), (true, false, "floating"),
            (false, false, "collapsed again"), (true, false, "floating again"), (true, true, "pinned again"),
        ]
        for step in sequence {
            setState(layout, open: step.open, pinned: step.pinned)
            assertRect(windowRect(toggle), before, step.name)
            assertRect(container.toggleRectInWindow, before, "\(step.name): toggleRectInWindow")
        }
    }

    func testThePinButtonDoesNotMoveBetweenPinnedAndFloating() {
        let layout = makeLayout()
        let pin = layout.sidebar.container.pinButton
        let before = windowRect(pin)
        assertRect(before, CGRect(x: before.minX, y: before.minY, width: 24, height: 24), "pin button is 24 x 24")
        for (pinned, name) in [(false, "floating"), (true, "pinned again"), (false, "floating again")] {
            setState(layout, open: true, pinned: pinned)
            assertRect(windowRect(pin), before, name)
            XCTAssertEqual(windowRect(pin).width, 24, accuracy: 0.5, "\(name): width")
            XCTAssertEqual(windowRect(pin).height, 24, accuracy: 0.5, "\(name): height")
        }
    }

    // MARK: The floating card

    func testAnOpenUnpinnedPanelIsARoundedShadowedCardInsetFromTheWindowEdges() {
        let layout = makeLayout()
        setState(layout, open: true, pinned: false)
        let container = layout.sidebar.container
        assertRect(container.panelRectInWindow, floatingCard, "the card")
        assertRect(container.panelFrameInSuperview, floatingCard, "the card in the layout's space")
        XCTAssertTrue(container.isFloating)
        XCTAssertEqual(container.panelCornerRadius, 12, accuracy: 0.001)
        XCTAssertTrue(container.showsPanelShadow)
        XCTAssertFalse(container.showsTrailingBorder, "a floating card has no attached edge to draw")
        XCTAssertEqual(container.layer?.masksToBounds, false, "the shadow must be allowed outside the container")
    }

    func testAPinnedPanelStaysAttachedFullHeightSquareAndBordered() {
        let layout = makeLayout()
        setState(layout, open: true, pinned: true)
        let container = layout.sidebar.container
        assertRect(container.panelRectInWindow, CGRect(x: 0, y: 0, width: 160, height: 900), "the attached panel")
        assertRect(container.panelFrameInSuperview, CGRect(x: 0, y: 0, width: 160, height: 900), "in the layout's space")
        XCTAssertFalse(container.isFloating)
        XCTAssertEqual(container.panelCornerRadius, 0, accuracy: 0.001)
        XCTAssertFalse(container.showsPanelShadow)
        XCTAssertTrue(container.showsTrailingBorder)
        XCTAssertEqual(container.layer?.masksToBounds, true)
    }

    func testACollapsedSidebarHasNoPanelAndNoShadow() {
        let layout = makeLayout()
        setState(layout, open: false, pinned: false)
        let container = layout.sidebar.container
        XCTAssertEqual(container.panelRectInWindow, .zero)
        XCTAssertEqual(container.panelFrameInSuperview, .zero)
        XCTAssertFalse(container.isFloating)
        XCTAssertEqual(container.panelCornerRadius, 0, accuracy: 0.001)
        XCTAssertFalse(container.showsPanelShadow)
        XCTAssertTrue(container.showsTrailingBorder)
        XCTAssertEqual(container.layer?.masksToBounds, true)
        assertRect(windowRect(layout.sidebar.container), CGRect(x: 0, y: 0, width: 36, height: 900), "the column")
    }

    func testTheFocusListStartsAtTheSurfacesLeadingEdgeInEveryOpenState() {
        let layout = makeLayout()
        let list = tabBar(layout)
        for (pinned, leading) in [(true, CGFloat(0)), (false, CGFloat(6))] {
            setState(layout, open: true, pinned: pinned)
            XCTAssertEqual(windowRect(list).minX, leading, accuracy: 0.5, "pinned \(pinned)")
            XCTAssertEqual(windowRect(list).minX, layout.sidebar.container.panelRectInWindow.minX, accuracy: 0.5,
                           "pinned \(pinned): the list sits on the panel surface")
        }
    }

    func testAnUnpinnedOpenPanelOverlaysTheContentWithoutMovingIt() {
        let layout = makeLayout()
        layout.sidebar.togglePin()
        assertContentStarts(at: 36, layout)
        XCTAssertEqual(windowRect(layout.sidebar.container).width, 166, accuracy: 0.5, "6 pt margin and the 160 pt card")
        XCTAssertEqual(layout.sidebar.container.panelRectInWindow.width, 160, accuracy: 0.5)

        let order = layout.subviews
        let sidebarIndex = order.firstIndex(of: layout.sidebar.container)!
        let below: [NSView] = [contentContainer(layout), first(PaceBarsView.self, in: layout),
                               first(StatusBarView.self, in: layout), first(ActivityTickerView.self, in: layout)]
        for v in below {
            XCTAssertLessThan(order.firstIndex(of: v)!, sidebarIndex, "\(type(of: v)) is under the sidebar")
        }
        XCTAssertGreaterThan(order.firstIndex(of: first(ToastBannerView.self, in: layout))!, sidebarIndex,
                             "toasts stay above the sidebar")
    }

    func testTheLayoutNeverOverflowsTheWindowInAnyState() {
        let layout = makeLayout()
        for (open, pinned) in [(true, true), (true, false), (false, false), (false, true)] {
            setState(layout, open: open, pinned: pinned)
            XCTAssertEqual(layout.contentOverflow, .zero, "open \(open) pinned \(pinned)")
        }
    }

    func testTheFocusListStarts36PointsBelowTheWindowTopInEveryOpenState() {
        let layout = makeLayout()
        let list = tabBar(layout)
        for pinned in [true, false] {
            setState(layout, open: true, pinned: pinned)
            let topGap = layout.window!.contentView!.bounds.height - windowRect(list).maxY
            XCTAssertEqual(topGap, 36, accuracy: 0.5, "pinned \(pinned)")
        }
    }

    // MARK: The floating card's geometry (no views)

    private let h: CGFloat = 900

    private func regionsHolding(_ point: CGPoint, _ state: SidebarState, height: CGFloat = 900) -> Int {
        SidebarMetrics.hitRegions(state, containerHeight: height).filter { $0.contains(point) }.count
    }

    /// Whether a mouse-down at `point` (window coordinates, the container at the window's origin) closes the
    /// panel, exempting what the panel exempts: its surface and the toggle.
    private func closes(_ state: SidebarState, at point: CGPoint, sameWindow: Bool = true, sheet: Bool = false) -> Bool {
        SidebarClickOutside.shouldClose(
            state: state, eventInThisWindow: sameWindow, pointInWindow: point,
            exemptRects: [SidebarMetrics.panelRect(state, containerHeight: h), SidebarMetrics.toggleRect(containerHeight: h)],
            sheetAttached: sheet)
    }

    func testOnlyTheOpenUnpinnedPanelFloats() {
        XCTAssertTrue(SidebarMetrics.floats(floatingState))
        XCTAssertFalse(SidebarMetrics.floats(pinnedState))
        XCTAssertFalse(SidebarMetrics.floats(collapsedState))
        XCTAssertFalse(SidebarMetrics.floats(SidebarState(isOpen: false, isPinned: true)))
    }

    func testTheFloatingCardsLookIsFixed() {
        XCTAssertEqual(SidebarMetrics.floatingMargin, 6)
        XCTAssertEqual(SidebarMetrics.floatingCornerRadius, 12)
        XCTAssertEqual(SidebarMetrics.floatingShadowRadius, 12)
        XCTAssertEqual(SidebarMetrics.floatingShadowOpacity, 0.35, accuracy: 0.001)
        XCTAssertEqual(SidebarMetrics.floatingShadowOffsetX, 4)
    }

    func testThePanelRectInEachState() {
        XCTAssertEqual(SidebarMetrics.panelRect(collapsedState, containerHeight: h), .zero)
        XCTAssertEqual(SidebarMetrics.panelRect(SidebarState(isOpen: false, isPinned: true), containerHeight: h), .zero)
        XCTAssertEqual(SidebarMetrics.panelRect(pinnedState, containerHeight: h), CGRect(x: 0, y: 0, width: 160, height: 900))
        XCTAssertEqual(SidebarMetrics.panelRect(floatingState, containerHeight: h), CGRect(x: 6, y: 6, width: 160, height: 888))
        XCTAssertEqual(SidebarMetrics.panelRect(floatingState, containerHeight: 700), CGRect(x: 6, y: 6, width: 160, height: 688),
                       "the card follows the window's height")
    }

    func testTheToggleRectIsTheSameInEveryStateAndFollowsTheTopEdge() {
        XCTAssertEqual(SidebarMetrics.toggleRect(containerHeight: h), CGRect(x: 6, y: 870, width: 24, height: 24))
        XCTAssertEqual(SidebarMetrics.toggleRect(containerHeight: 700), CGRect(x: 6, y: 670, width: 24, height: 24))
    }

    func testTheToggleSitsInsideThePanelWhenItIsOpen() {
        for state in [pinnedState, floatingState] {
            XCTAssertTrue(SidebarMetrics.panelRect(state, containerHeight: h).contains(SidebarMetrics.toggleRect(containerHeight: h)),
                          "\(state)")
        }
    }

    func testThePanelHeaderIs36AttachedAndShorterWhenFloating() {
        XCTAssertEqual(SidebarMetrics.panelHeaderHeight(collapsedState), 36)
        XCTAssertEqual(SidebarMetrics.panelHeaderHeight(pinnedState), 36)
        XCTAssertEqual(SidebarMetrics.panelHeaderHeight(floatingState), 30, "so the list still starts 36 pt below the window top")
    }

    func testTheContainerIsWideEnoughForTheMarginAndTheCardWhenFloating() {
        XCTAssertEqual(SidebarMetrics.containerWidth(collapsedState), 36)
        XCTAssertEqual(SidebarMetrics.containerWidth(pinnedState), 160)
        XCTAssertEqual(SidebarMetrics.containerWidth(floatingState), 166)
        XCTAssertEqual(SidebarMetrics.contentLeading(pinnedState), 160)
        XCTAssertEqual(SidebarMetrics.contentLeading(floatingState), 36)
        XCTAssertEqual(SidebarMetrics.contentLeading(collapsedState), 36)
    }

    func testOnlyTheCardTheColumnAndTheToggleTakeClicksWhileFloating() {
        let margin = CGPoint(x: 100, y: 897)
        XCTAssertEqual(regionsHolding(margin, floatingState), 0, "the strip above the card")
        XCTAssertEqual(regionsHolding(CGPoint(x: 100, y: 3), floatingState), 0, "the strip below the card")
        XCTAssertEqual(regionsHolding(CGPoint(x: 165, y: 450), floatingState), 1, "the card's trailing edge")
        XCTAssertEqual(regionsHolding(CGPoint(x: 167, y: 450), floatingState), 0, "past the container")
        XCTAssertGreaterThanOrEqual(regionsHolding(CGPoint(x: 100, y: 450), floatingState), 1, "on the card")
        XCTAssertGreaterThanOrEqual(regionsHolding(CGPoint(x: 18, y: 450), floatingState), 1, "on the column")
        XCTAssertGreaterThanOrEqual(regionsHolding(CGPoint(x: 18, y: 882), floatingState), 1, "on the toggle")
    }

    func testTheColumnAndTheToggleTakeClicksWhileCollapsed() {
        XCTAssertGreaterThanOrEqual(regionsHolding(CGPoint(x: 18, y: 450), collapsedState), 1)
        XCTAssertGreaterThanOrEqual(regionsHolding(CGPoint(x: 18, y: 882), collapsedState), 1)
        XCTAssertEqual(regionsHolding(CGPoint(x: 100, y: 450), collapsedState), 0, "beside the column")
    }

    func testAClickInTheMarginAboveOrBesideTheFloatingCardClosesIt() {
        XCTAssertTrue(closes(floatingState, at: CGPoint(x: 100, y: 897)), "the top margin")
        XCTAssertTrue(closes(floatingState, at: CGPoint(x: 100, y: 3)), "the bottom margin")
        XCTAssertTrue(closes(floatingState, at: CGPoint(x: 200, y: 450)), "the content beside the card")
    }

    func testAClickOnTheToggleOrTheCardNeverClosesTheFloatingPanel() {
        XCTAssertFalse(closes(floatingState, at: CGPoint(x: 18, y: 882)), "the toggle")
        XCTAssertFalse(closes(floatingState, at: CGPoint(x: 100, y: 450)), "the card")
        XCTAssertFalse(closes(floatingState, at: CGPoint(x: 7, y: 7)), "the card's corner")
    }

    func testAClickNeverClosesAPinnedOrCollapsedSidebarWhateverItHits() {
        for state in [pinnedState, collapsedState, SidebarState(isOpen: false, isPinned: true)] {
            XCTAssertFalse(closes(state, at: CGPoint(x: 100, y: 897)), "\(state) margin")
            XCTAssertFalse(closes(state, at: CGPoint(x: 500, y: 450)), "\(state) content")
        }
    }

    func testAClickInAnotherWindowOrWithASheetUpNeverClosesTheFloatingPanel() {
        XCTAssertFalse(closes(floatingState, at: CGPoint(x: 100, y: 897), sameWindow: false))
        XCTAssertFalse(closes(floatingState, at: CGPoint(x: 100, y: 897), sheet: true))
    }

    // MARK: Accessibility

    func testToggleReadsHideWhenOpenAndShowWhenCollapsed() {
        let layout = makeLayout()
        let toggle = layout.sidebar.container.toggleButton
        XCTAssertEqual(toggle.accessibilityLabel(), "Hide Sidebar")
        layout.sidebar.toggle()
        XCTAssertEqual(toggle.accessibilityLabel(), "Show Sidebar")
        layout.sidebar.toggle()
        XCTAssertEqual(toggle.accessibilityLabel(), "Hide Sidebar")
    }

    func testPinIsACheckboxLabelledPinSidebarWhoseValueTracksThePin() {
        let layout = makeLayout()
        let pin = layout.sidebar.container.pinButton
        XCTAssertEqual(pin.accessibilityRole(), .checkBox)
        XCTAssertEqual(pin.accessibilityLabel(), "Pin Sidebar")
        XCTAssertEqual((pin.accessibilityValue() as? NSNumber)?.intValue, 1)
        layout.sidebar.togglePin()
        XCTAssertEqual((pin.accessibilityValue() as? NSNumber)?.intValue, 0)
        XCTAssertEqual(pin.accessibilityLabel(), "Pin Sidebar")
        layout.sidebar.togglePin()
        XCTAssertEqual((pin.accessibilityValue() as? NSNumber)?.intValue, 1)
    }

    func testBothButtonsWorkFromTheVoiceOverCursor() {
        let layout = makeLayout()
        let container = layout.sidebar.container

        container.pinButton.accessibilityPerformPress()
        XCTAssertFalse(layout.sidebar.state.isPinned)
        container.pinButton.accessibilityPerformPress()
        XCTAssertTrue(layout.sidebar.state.isPinned)

        container.toggleButton.accessibilityPerformPress()
        XCTAssertFalse(layout.sidebar.state.isOpen)
        container.toggleButton.accessibilityPerformPress()
        XCTAssertTrue(layout.sidebar.state.isOpen)
    }

    func testNeitherButtonTakesTheKeyboardOrDrawsAFocusRing() {
        let container = makeLayout().sidebar.container
        for button in [container.toggleButton, container.pinButton] {
            XCTAssertTrue(button.refusesFirstResponder)
            XCTAssertEqual(button.focusRingType, .none)
        }
    }

    // MARK: Motion and transparency

    func testWithReduceMotionTheWidthChangesAtOnce() {
        let flags = Flags()
        flags.reduceMotion = true
        let layout = makeLayout(flags: flags)
        layout.sidebar.toggle()
        XCTAssertEqual(layout.sidebar.container.widthConstraint.constant, 36)
        settle(layout)
        XCTAssertEqual(layout.sidebar.container.frame.width, 36, accuracy: 0.5)
        layout.sidebar.toggle()
        XCTAssertEqual(layout.sidebar.container.widthConstraint.constant, 160)
        settle(layout)
        XCTAssertEqual(layout.sidebar.container.frame.width, 160, accuracy: 0.5)
        layout.sidebar.togglePin()   // floating: the 6 pt margin and the 160 pt card
        XCTAssertEqual(layout.sidebar.container.widthConstraint.constant, 166)
        settle(layout)
        XCTAssertEqual(layout.sidebar.container.frame.width, 166, accuracy: 0.5)
    }

    func testReduceTransparencyOrIncreaseContrastKeepsTheUnpinnedPanelOpaque() {
        for (rt, ic) in [(true, false), (false, true), (true, true)] {
            let flags = Flags()
            flags.reduceTransparency = rt
            flags.increaseContrast = ic
            let layout = makeLayout(flags: flags)
            layout.sidebar.togglePin()
            settle(layout)
            XCTAssertEqual(layout.sidebar.state.mode, .openUnpinned)
            let container = layout.sidebar.container
            XCTAssertFalse(container.showsGlass, "rt \(rt) ic \(ic)")
            XCTAssertTrue(container.showsOpaquePanelBackground, "rt \(rt) ic \(ic)")
            // Opaque, but still a floating card: the shape does not depend on what it is filled with.
            XCTAssertEqual(container.panelCornerRadius, 12, accuracy: 0.001, "rt \(rt) ic \(ic)")
            XCTAssertTrue(container.showsPanelShadow, "rt \(rt) ic \(ic)")
            assertRect(container.panelRectInWindow, floatingCard, "rt \(rt) ic \(ic): the card")
        }
    }

    func testTheUnpinnedPanelIsGlassWithBothSettingsOffAndFollowsALiveSettingChange() {
        let flags = Flags()
        flags.reduceTransparency = true
        flags.increaseContrast = true
        let layout = makeLayout(flags: flags)
        layout.sidebar.togglePin()
        XCTAssertFalse(layout.sidebar.container.showsGlass)

        flags.reduceTransparency = false
        flags.increaseContrast = false
        NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
        waitUntil { layout.sidebar.container.showsGlass }
        XCTAssertTrue(layout.sidebar.container.showsGlass)
        XCTAssertFalse(layout.sidebar.container.showsOpaquePanelBackground)
    }

    func testAPinnedPanelIsNeverGlass() {
        let layout = makeLayout()
        XCTAssertFalse(layout.sidebar.container.showsGlass)
        XCTAssertTrue(layout.sidebar.container.showsOpaquePanelBackground)
    }

    // MARK: Remembered per display

    func testTheStateIsRestoredWhenTheSameDisplayGetsANewWindow() {
        let defaults = throwawayDefaults()
        let uuid = "sidebar-persist-\(UUID().uuidString)"
        let first = makeLayout(uuid: uuid, defaults: defaults)
        first.sidebar.togglePin()
        first.sidebar.toggle()
        XCTAssertEqual(first.sidebar.state, SidebarState(isOpen: false, isPinned: false))

        let second = makeLayout(uuid: uuid, defaults: defaults)
        XCTAssertEqual(second.sidebar.state, SidebarState(isOpen: false, isPinned: false))
        assertContentStarts(at: 36, second)
        XCTAssertEqual(windowRect(second.sidebar.container).width, 36, accuracy: 0.5)

        let other = makeLayout(uuid: "sidebar-other-\(UUID().uuidString)", defaults: defaults)
        XCTAssertEqual(other.sidebar.state, .firstLaunch, "another display is unaffected")
    }

    // MARK: Approval cards under the panel

    private func addHost(tag: String, store: ApprovalStore, to layout: MainLayout) -> ApprovalOverlayHost {
        let content = contentContainer(layout)
        let host = ApprovalOverlayHost(tag: tag, store: store, windowID: { "w-test" }, permit: ApprovalCardHarness.humanPermit,
                                       armDelay: 0, isOnScreen: { true }, reduceMotion: { true })
        host.frame = content.bounds
        host.autoresizingMask = [.width, .height]
        content.addSubview(host)
        return host
    }

    /// Lets the controller's two main-queue hops after a store change run.
    private func drainMainQueue() {
        let done = expectation(description: "main queue drained")
        DispatchQueue.main.async { DispatchQueue.main.async { DispatchQueue.main.async { done.fulfill() } } }
        wait(for: [done], timeout: 5)
    }

    private func openUnpinned(_ layout: MainLayout) {
        setState(layout, open: false, pinned: false)
        layout.sidebar.toggle()
        XCTAssertEqual(layout.sidebar.state.mode, .openUnpinned)
        settle(layout)
    }

    func testACardThatAppearsUnderTheOpenPanelClosesItWithoutAnyLayoutFirst() throws {
        let store = ApprovalRecorder().makeStore()
        let layout = makeLayout(approvals: store)
        _ = addHost(tag: "cody-1", store: store, to: layout)
        openUnpinned(layout)

        store.handle(.request(try ApprovalTestRequests.simpleRm(id: "req-1", tag: "cody-1")))

        waitUntil { !layout.sidebar.isOpen }
        XCTAssertFalse(layout.sidebar.isOpen, "the new card is not left under the panel")
    }

    func testAPanelOpenedWhileACardShowsStaysOpenThroughUnrelatedStoreChanges() throws {
        let store = ApprovalRecorder().makeStore()
        let layout = makeLayout(approvals: store)
        let host = addHost(tag: "cody-1", store: store, to: layout)
        store.handle(.request(try ApprovalTestRequests.simpleRm(id: "req-1", tag: "cody-1")))
        settle(layout)
        host.layoutSubtreeIfNeeded()
        XCTAssertNotNil(host.card)

        openUnpinned(layout)
        drainMainQueue()
        XCTAssertTrue(layout.sidebar.isOpen, "the operator opened it on purpose")

        store.setCollapsed("req-1", true)
        drainMainQueue()
        XCTAssertTrue(layout.sidebar.isOpen, "collapsing the card")
        store.setCollapsed("req-1", false)
        drainMainQueue()
        XCTAssertTrue(layout.sidebar.isOpen, "expanding it again")
    }

    func testANewCardUnderAPanelOpenedOnPurposeStillClosesIt() throws {
        let store = ApprovalRecorder().makeStore()
        let layout = makeLayout(approvals: store)
        _ = addHost(tag: "cody-1", store: store, to: layout)
        _ = addHost(tag: "cody-2", store: store, to: layout)
        store.handle(.request(try ApprovalTestRequests.simpleRm(id: "req-1", tag: "cody-1")))
        openUnpinned(layout)
        drainMainQueue()
        XCTAssertTrue(layout.sidebar.isOpen)

        store.handle(.request(try ApprovalTestRequests.simpleRm(id: "req-2", tag: "cody-2")))

        waitUntil { !layout.sidebar.isOpen }
        XCTAssertFalse(layout.sidebar.isOpen)
    }

    func testAPanelRestoredOpenUnpinnedWithACardAlreadyShowingStaysOpenThroughUnrelatedChangesAndStillClosesForANewCard() throws {
        let store = ApprovalRecorder().makeStore()
        let defaults = throwawayDefaults()
        let uuid = "sidebar-restored-\(UUID().uuidString)"
        SidebarPersistence.save(SidebarState(isOpen: true, isPinned: false), displayUUID: uuid, defaults: defaults)
        let first = try ApprovalTestRequests.simpleRm(id: "req-1", tag: "cody-1")
        var hosts: [ApprovalOverlayHost] = []

        // The card is showing before the window has a sidebar to look at: the panel is restored open with it there.
        let layout = makeLayout(uuid: uuid, defaults: defaults, approvals: store) { layout in
            hosts = [self.addHost(tag: "cody-1", store: store, to: layout), self.addHost(tag: "cody-2", store: store, to: layout)]
            store.handle(.request(first))
        }
        XCTAssertEqual(layout.sidebar.state.mode, .openUnpinned, "precondition: restored open and unpinned")
        XCTAssertNotNil(hosts[0].card, "precondition: the card is showing")
        drainMainQueue()
        XCTAssertTrue(layout.sidebar.isOpen, "a card that was already there is not a reason to close the panel")

        store.setCollapsed("req-1", true)
        drainMainQueue()
        XCTAssertTrue(layout.sidebar.isOpen, "collapsing that card")
        store.setCollapsed("req-1", false)
        drainMainQueue()
        XCTAssertTrue(layout.sidebar.isOpen, "expanding it again")

        // A card for another pane that arrives under the open panel still closes it.
        settle(layout)
        for host in hosts { host.frame = contentContainer(layout).bounds }
        store.handle(.request(try ApprovalTestRequests.simpleRm(id: "req-2", tag: "cody-2")))
        waitUntil { !layout.sidebar.isOpen }
        XCTAssertFalse(layout.sidebar.isOpen, "a new card is not left under the panel")
    }

    func testACardThatArrivedBeforeTheContainerIsReparentedStillCountsAsNew() throws {
        let store = ApprovalRecorder().makeStore()
        let layout = makeLayout(approvals: store)
        _ = addHost(tag: "cody-1", store: store, to: layout)
        _ = addHost(tag: "cody-2", store: store, to: layout)
        store.handle(.request(try ApprovalTestRequests.simpleRm(id: "req-1", tag: "cody-1")))
        openUnpinned(layout)
        drainMainQueue()
        XCTAssertTrue(layout.sidebar.isOpen)

        // A new card arrives; the controller has not looked yet (its hops run after this block). Meanwhile the
        // container gets a window again while open (what a re-parent does): that must not mark the card as seen.
        store.handle(.request(try ApprovalTestRequests.simpleRm(id: "req-2", tag: "cody-2")))
        layout.sidebar.container.viewDidMoveToWindow()

        waitUntil { !layout.sidebar.isOpen }
        XCTAssertFalse(layout.sidebar.isOpen, "the card that arrived unseen is still new on the next store change")
    }

    /// Driving a real card into a chosen rect is impractical here (the host sizes and places its card), so
    /// this asks the policy directly, with the rect the controller is meant to use: the card's own frame,
    /// not the container's, which is wider and taller than what is drawn.
    func testACardInTheFloatingPanelsMarginsDoesNotYieldButOneUnderTheCardDoes() {
        let layout = makeLayout()
        openUnpinned(layout)
        let container = layout.sidebar.container
        let panel = container.panelFrameInSuperview
        assertRect(panel, floatingCard, "precondition: the card")

        let inTopMargin = CGRect(x: 40, y: 894, width: 120, height: 6)
        let inLeadingMargin = CGRect(x: 0, y: 100, width: 6, height: 200)
        let underCard = CGRect(x: 100, y: 300, width: 400, height: 200)
        XCTAssertTrue(container.frame.intersects(inTopMargin), "precondition: the container's own frame covers the margin")

        XCTAssertFalse(SidebarOverlayPolicy.shouldYield(panelRect: panel, cards: [("margin", inTopMargin)], seenAtOpen: []),
                       "a card only in the top margin is not under the panel")
        XCTAssertFalse(SidebarOverlayPolicy.shouldYield(panelRect: panel, cards: [("margin", inLeadingMargin)], seenAtOpen: []),
                       "nor one only in the leading margin")
        XCTAssertTrue(SidebarOverlayPolicy.shouldYield(panelRect: panel, cards: [("card", underCard)], seenAtOpen: []),
                      "a card under the card yields")
    }

    // MARK: Closing slide

    func testAClosingSlideKeepsTheListDrawnUntilItEnds() {
        let flags = Flags()
        flags.reduceMotion = false
        let slides = Slides()
        let layout = makeLayout(flags: flags, slides: slides)
        let list = tabBar(layout)

        layout.sidebar.toggle()
        XCTAssertFalse(list.isHiddenOrHasHiddenAncestor, "still drawn during the slide")
        XCTAssertTrue(layout.sidebar.container.showsOpaquePanelBackground, "and so is the panel behind it")

        slides.finishAll()
        XCTAssertTrue(list.isHiddenOrHasHiddenAncestor, "hidden once the slide has ended")
        XCTAssertFalse(layout.sidebar.container.showsOpaquePanelBackground)
        assertContentStarts(at: 36, layout)
        XCTAssertEqual(layout.sidebar.container.frame.width, 36, accuracy: 0.5)
    }

    func testClosingThenReopeningBeforeTheFirstSlideEndsSettlesOnTheFinalState() {
        let flags = Flags()
        flags.reduceMotion = false
        let slides = Slides()
        let layout = makeLayout(flags: flags, slides: slides)

        layout.sidebar.toggle()
        layout.sidebar.toggle()
        XCTAssertEqual(slides.completions.count, 2)
        slides.finishAll()

        XCTAssertTrue(layout.sidebar.isOpen)
        XCTAssertFalse(tabBar(layout).isHiddenOrHasHiddenAncestor)
        assertContentStarts(at: 160, layout)
        XCTAssertEqual(layout.sidebar.container.frame.width, 160, accuracy: 0.5)
    }

    // MARK: Floating slides

    func testOpeningTheFloatingPanelFromTheColumnSlidesTheCardInFromOffTheLeadingEdge() {
        let flags = Flags()
        flags.reduceMotion = false
        let slides = Slides()
        let layout = makeRestoredLayout(collapsedState, flags: flags, slides: slides)
        let container = layout.sidebar.container
        XCTAssertTrue(slides.calls.isEmpty, "precondition: restoring a state does not slide")

        layout.sidebar.toggle()

        XCTAssertEqual(slides.calls.count, 1)
        XCTAssertTrue(slides.calls.first?.constraint === container.panelLeadingConstraint, "the card's leading offset slides")
        XCTAssertEqual(slides.calls.first?.start ?? 0, -166, accuracy: 0.5, "from fully off the leading edge")
        XCTAssertEqual(slides.calls.first?.target ?? 0, 6, accuracy: 0.5, "to its resting inset")
        XCTAssertEqual(container.widthConstraint.constant, 166, "the container is as wide as it will be from the start")

        slides.finishAll()
        settle(layout)
        XCTAssertFalse(tabBar(layout).isHiddenOrHasHiddenAncestor)
        XCTAssertTrue(container.showsGlass)
        assertRect(container.panelRectInWindow, floatingCard, "the card once it has landed")
        assertContentStarts(at: 36, layout)
    }

    func testClosingTheFloatingPanelSlidesTheCardOffAndKeepsItDrawnUntilItEnds() {
        let flags = Flags()
        flags.reduceMotion = false
        let slides = Slides()
        let layout = makeRestoredLayout(floatingState, flags: flags, slides: slides)
        let container = layout.sidebar.container
        let list = tabBar(layout)
        XCTAssertTrue(slides.calls.isEmpty, "precondition: restoring a state does not slide")
        XCTAssertFalse(list.isHiddenOrHasHiddenAncestor, "precondition: open")

        layout.sidebar.toggle()

        XCTAssertEqual(slides.calls.count, 1)
        XCTAssertTrue(slides.calls.first?.constraint === container.panelLeadingConstraint)
        XCTAssertEqual(slides.calls.first?.target ?? 0, -166, accuracy: 0.5, "off the leading edge")
        XCTAssertFalse(list.isHiddenOrHasHiddenAncestor, "still drawn during the slide")
        XCTAssertTrue(container.showsGlass, "and so is the glass behind it")
        XCTAssertEqual(container.widthConstraint.constant, 166, "the container keeps its open width until the slide ends")

        slides.finishAll()
        XCTAssertTrue(list.isHiddenOrHasHiddenAncestor, "hidden once the slide has ended")
        XCTAssertFalse(container.showsGlass)
        XCTAssertEqual(container.widthConstraint.constant, 36)
        settle(layout)
        XCTAssertEqual(container.frame.width, 36, accuracy: 0.5)
        XCTAssertEqual(container.panelRectInWindow, .zero)
        assertContentStarts(at: 36, layout)
    }

    func testClosingThenReopeningTheFloatingPanelBeforeTheFirstSlideEndsSettlesOnTheOpenCard() {
        let flags = Flags()
        flags.reduceMotion = false
        let slides = Slides()
        let layout = makeRestoredLayout(floatingState, flags: flags, slides: slides)
        let container = layout.sidebar.container

        layout.sidebar.toggle()
        layout.sidebar.toggle()
        XCTAssertEqual(slides.completions.count, 2)
        slides.finishAll()   // the first, superseded slide's completion must not undo the second

        XCTAssertTrue(layout.sidebar.isOpen)
        XCTAssertFalse(tabBar(layout).isHiddenOrHasHiddenAncestor)
        XCTAssertTrue(container.showsGlass)
        XCTAssertEqual(container.widthConstraint.constant, 166)
        XCTAssertEqual(container.panelLeadingConstraint.constant, 6, accuracy: 0.5)
        settle(layout)
        assertRect(container.panelRectInWindow, floatingCard, "the card")
        assertContentStarts(at: 36, layout)
    }

    func testWithReduceMotionTheFloatingCardAppearsAndDisappearsAtOnce() {
        let flags = Flags()
        flags.reduceMotion = true
        let slides = Slides()
        let layout = makeRestoredLayout(collapsedState, flags: flags, slides: slides)
        let container = layout.sidebar.container
        let list = tabBar(layout)

        layout.sidebar.toggle()
        XCTAssertEqual(container.widthConstraint.constant, 166)
        XCTAssertEqual(container.panelLeadingConstraint.constant, 6, accuracy: 0.5)
        settle(layout)
        assertRect(container.panelRectInWindow, floatingCard, "the card")
        XCTAssertFalse(list.isHiddenOrHasHiddenAncestor)

        layout.sidebar.toggle()
        XCTAssertEqual(container.widthConstraint.constant, 36)
        settle(layout)
        XCTAssertEqual(container.frame.width, 36, accuracy: 0.5)
        XCTAssertEqual(container.panelRectInWindow, .zero)
        XCTAssertTrue(list.isHiddenOrHasHiddenAncestor)
        XCTAssertFalse(container.showsGlass)

        XCTAssertTrue(slides.calls.isEmpty, "nothing slid")
    }

    func testPinningAndUnpinningAnOpenPanelSnapsWithoutSliding() {
        let flags = Flags()
        flags.reduceMotion = false
        let slides = Slides()
        let layout = makeRestoredLayout(pinnedState, flags: flags, slides: slides)
        let container = layout.sidebar.container

        layout.sidebar.togglePin()   // pinned -> floating
        XCTAssertEqual(container.widthConstraint.constant, 166)
        XCTAssertEqual(container.panelLeadingConstraint.constant, 6, accuracy: 0.5)
        settle(layout)
        assertRect(container.panelRectInWindow, floatingCard, "floating")

        layout.sidebar.togglePin()   // floating -> pinned
        XCTAssertEqual(container.widthConstraint.constant, 160)
        XCTAssertEqual(container.panelLeadingConstraint.constant, 0, accuracy: 0.5)
        settle(layout)
        assertRect(container.panelRectInWindow, CGRect(x: 0, y: 0, width: 160, height: 900), "pinned")

        XCTAssertTrue(slides.calls.isEmpty, "pinning is a snap, not a slide")
        XCTAssertTrue(slides.completions.isEmpty)
    }

    // MARK: Where a click lands

    func testAClickInTheFloatingCardsTopMarginReachesTheContentNotTheSidebar() {
        let layout = makeLayout()
        setState(layout, open: true, pinned: false)
        let hit = hitView(layout, atWindowPoint: CGPoint(x: 100, y: 897))   // 3 pt below the window's top edge
        XCTAssertNotEqual(hit?.isDescendant(of: layout.sidebar.container), true, "the margin above the card is not the sidebar")
        let below = hitView(layout, atWindowPoint: CGPoint(x: 100, y: 3))
        XCTAssertNotEqual(below?.isDescendant(of: layout.sidebar.container), true, "nor is the margin below it")
        let beside = hitView(layout, atWindowPoint: CGPoint(x: 170, y: 450))   // the card's shadow, past its trailing edge
        XCTAssertNotEqual(beside?.isDescendant(of: layout.sidebar.container), true, "nor is the shadow beside it")
    }

    func testAClickOnTheFloatingCardLandsInTheSidebar() {
        let layout = makeLayout()
        setState(layout, open: true, pinned: false)
        for point in [CGPoint(x: 100, y: 450), CGPoint(x: 18, y: 450), CGPoint(x: 18, y: 882)] {
            let hit = hitView(layout, atWindowPoint: point)
            XCTAssertEqual(hit?.isDescendant(of: layout.sidebar.container), true, "at \(point)")
        }
    }

    func testAClickOnTheCollapsedColumnLandsInTheSidebar() {
        let layout = makeLayout()
        setState(layout, open: false, pinned: false)
        for point in [CGPoint(x: 18, y: 450), CGPoint(x: 18, y: 882), CGPoint(x: 18, y: 3)] {
            let hit = hitView(layout, atWindowPoint: point)
            XCTAssertEqual(hit?.isDescendant(of: layout.sidebar.container), true, "at \(point)")
        }
        let beside = hitView(layout, atWindowPoint: CGPoint(x: 100, y: 450))
        XCTAssertNotEqual(beside?.isDescendant(of: layout.sidebar.container), true, "the content beside the column is not the sidebar")
    }

    // MARK: Glass

    func testTheScrimIsTheGlassContentViewWhereTheGlassExistsElseASubviewOfTheMaterial() {
        let container = makeLayout().sidebar.container
        if #available(macOS 26.0, *), let glass = container.glassBackground as? NSGlassEffectView {
            XCTAssertTrue(glass.contentView === container.scrim)
        } else {
            XCTAssertTrue(container.scrim.superview === container.glassBackground)
        }
    }
}
