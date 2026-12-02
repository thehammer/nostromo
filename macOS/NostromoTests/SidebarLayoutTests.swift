import XCTest
import AppKit

// The sidebar inside a real MainLayout in an off-screen 1440x900 window: where the panes start in each
// state, that the toggle never moves, what is stacked above what, the accessibility surface, Reduce Motion,
// Reduce Transparency / Increase Contrast, and that the state is remembered per display.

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

    /// Stands in for the slide animation: the width lands at once, the completion waits for the test.
    private final class Slides {
        var completions: [() -> Void] = []
        lazy var run: (NSLayoutConstraint, CGFloat, @escaping () -> Void) -> Void = { [unowned self] constraint, width, completion in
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

    func testTheToggleDoesNotMoveWhenTheSidebarCollapsesOrReopens() {
        let layout = makeLayout()
        let toggle = layout.sidebar.container.toggleButton
        let before = windowRect(toggle)
        layout.sidebar.toggle(); settle(layout)
        XCTAssertEqual(windowRect(toggle), before, "after collapse")
        layout.sidebar.toggle(); settle(layout)
        XCTAssertEqual(windowRect(toggle), before, "after reopen")
    }

    func testAnUnpinnedOpenPanelOverlaysTheContentWithoutMovingIt() {
        let layout = makeLayout()
        layout.sidebar.togglePin()
        assertContentStarts(at: 36, layout)
        XCTAssertEqual(windowRect(layout.sidebar.container).width, 160, accuracy: 0.5)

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
    }

    func testReduceTransparencyOrIncreaseContrastKeepsTheUnpinnedPanelOpaque() {
        for (rt, ic) in [(true, false), (false, true), (true, true)] {
            let flags = Flags()
            flags.reduceTransparency = rt
            flags.increaseContrast = ic
            let layout = makeLayout(flags: flags)
            layout.sidebar.togglePin()
            XCTAssertEqual(layout.sidebar.state.mode, .openUnpinned)
            XCTAssertFalse(layout.sidebar.container.showsGlass, "rt \(rt) ic \(ic)")
            XCTAssertTrue(layout.sidebar.container.showsOpaquePanelBackground, "rt \(rt) ic \(ic)")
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
