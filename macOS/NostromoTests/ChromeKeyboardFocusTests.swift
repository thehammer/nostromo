import XCTest
import AppKit

// Chrome never takes the keyboard (docs/prds/sidebar-appearance.md, "Keyboard"): the sidebar, the usage bars, the
// status bar, the ticker and every control in them refuse first responder and draw no focus ring, so Tab, a
// click on a button and a stray key never move the keyboard out of the pane, and the sidebar list is the
// only chrome that ever holds it (and only while engaged, which the controller alone decides).
//
// Part 1 walks every view of a real MainLayout outside the content area, in each sidebar state. Part 2 looks
// at the chrome views that are built apart from it: a tab strip with closable tabs, the session-health
// strip and the Tools-offline badge. Part 3: a toast with a button.

final class ChromeKeyboardFocusTests: XCTestCase {

    private final class FixedWindow: NSWindow {
        override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
    }

    private var windows: [NSWindow] = []

    override func tearDown() {
        for w in windows { w.orderOut(nil); w.contentView = nil }
        windows = []
        super.tearDown()
    }

    // MARK: Harness

    private func allViews(in root: NSView) -> [NSView] {
        root.subviews.flatMap { [$0] + allViews(in: $0) }
    }

    private func makeLayout(state: SidebarState) throws -> MainLayout {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("ChromeKeyboardFocusTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let store = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))

        let uuid = "chromekb-\(UUID().uuidString)"
        let suite = "ChromeKeyboardFocusTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        addTeardownBlock { defaults.removePersistentDomain(forName: suite) }
        SidebarPersistence.save(state, displayUUID: uuid, defaults: defaults)
        var env = SidebarController.Environment(defaults: defaults, reduceMotion: { true },
                                                reduceTransparency: { false }, increaseContrast: { false })
        env.approvals = ApprovalRecorder().makeStore()

        let layout = MainLayout(windowIndex: 0, displayUUID: uuid, focusStore: store, sidebarEnvironment: env)
        let activeKey = DisplayFocusKeys.activeTabKey(displayUUID: uuid)
        addTeardownBlock { UserDefaults.standard.removeObject(forKey: activeKey) }
        host(layout, size: NSSize(width: 1440, height: 900))
        layout.needsLayout = true
        layout.layoutSubtreeIfNeeded()
        // The focus rows reach the list on the next main-queue turn.
        let tabBar = try XCTUnwrap(allViews(in: layout).compactMap { $0 as? TabBarView }.first)
        let expectation = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in !tabBar.focusRowIds.isEmpty }, object: nil)
        wait(for: [expectation], timeout: 5)
        layout.layoutSubtreeIfNeeded()
        return layout
    }

    @discardableResult
    private func host(_ view: NSView, size: NSSize) -> NSWindow {
        _ = NSApplication.shared
        let window = FixedWindow(contentRect: NSRect(origin: NSPoint(x: 40, y: 40), size: size),
                                 styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .darkAqua)
        if view is MainLayout {
            window.contentView = view
        } else {
            view.frame = NSRect(origin: .zero, size: size)
            window.contentView?.addSubview(view)
        }
        window.setContentSize(size)
        window.alphaValue = 0
        window.orderFront(nil)
        windows.append(window)
        return window
    }

    /// The plain `NSView` that holds the panes: a direct subview of exactly class `NSView`, not the sidebar.
    private func contentContainer(_ layout: MainLayout) -> NSView {
        let candidates = layout.subviews.filter { type(of: $0) == NSView.self && $0 !== layout.sidebar.container }
        XCTAssertFalse(candidates.isEmpty, "found no plain NSView content container")
        return candidates.max { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }!
    }

    /// Every view of the layout except the content area and what is inside it.
    private func chromeViews(of layout: MainLayout) -> [NSView] {
        let content = contentContainer(layout)
        func walk(_ view: NSView) -> [NSView] {
            view.subviews.flatMap { sub -> [NSView] in sub === content ? [] : [sub] + walk(sub) }
        }
        return walk(layout)
    }

    private func name(_ view: NSView) -> String {
        var parts: [String] = []
        var current: NSView? = view
        while let v = current, !(v is MainLayout) {
            parts.append(String(describing: type(of: v)))
            current = v.superview
        }
        return parts.reversed().joined(separator: " > ")
    }

    /// A label (a text field nobody can edit) cannot take the keyboard; every button must refuse it and draw
    /// no ring; every other view (the system's passive image views and scrollers included) must not accept it.
    private func assertTakesNoKeyboard(_ view: NSView, file: StaticString = #filePath, line: UInt = #line) {
        if let field = view as? NSTextField, !field.isEditable {
            XCTAssertFalse(field.acceptsFirstResponder, "label \(name(view))", file: file, line: line)
        } else if let control = view as? NSControl, control is NSButton || control is NSTextField {
            XCTAssertTrue(control.refusesFirstResponder, "control \(name(view)) refuses first responder", file: file, line: line)
            XCTAssertEqual(control.focusRingType, .none, "control \(name(view)) draws no focus ring", file: file, line: line)
            XCTAssertFalse(control.acceptsFirstResponder, "control \(name(view))", file: file, line: line)
            XCTAssertFalse(control.canBecomeKeyView, "control \(name(view)) is not in the key loop", file: file, line: line)
        } else {
            XCTAssertFalse(view.acceptsFirstResponder, "view \(name(view))", file: file, line: line)
        }
    }

    private func assertWholeChromeTakesNoKeyboard(_ layout: MainLayout, _ label: String,
                                                  file: StaticString = #filePath, line: UInt = #line) {
        let views = chromeViews(of: layout)
        XCTAssertGreaterThan(views.count, 10, "\(label): the chrome walk found the chrome", file: file, line: line)
        XCTAssertTrue(views.contains { $0 is NSButton }, "\(label): the walk reaches the sidebar's buttons", file: file, line: line)
        XCTAssertTrue(views.contains { $0 is SidebarListKeyView }, "\(label): and the list's key view", file: file, line: line)
        for view in views { assertTakesNoKeyboard(view, file: file, line: line) }
        let listKeyView = views.compactMap { $0 as? SidebarListKeyView }.first
        XCTAssertEqual(listKeyView?.isEngaged, false, "\(label): the list is not engaged", file: file, line: line)
    }

    // MARK: 1. A whole layout

    func testNothingInTheChromeOfADefaultLayoutTakesTheKeyboard() throws {
        let layout = try makeLayout(state: .firstLaunch)
        assertWholeChromeTakesNoKeyboard(layout, "open and pinned")
    }

    func testNothingInTheChromeOfACollapsedLayoutTakesTheKeyboard() throws {
        let layout = try makeLayout(state: SidebarState(isOpen: false, isPinned: true))
        assertWholeChromeTakesNoKeyboard(layout, "collapsed")
    }

    func testNothingInTheChromeOfAnUnpinnedOpenLayoutTakesTheKeyboard() throws {
        let layout = try makeLayout(state: SidebarState(isOpen: false, isPinned: false))
        layout.sidebar.toggle()
        XCTAssertEqual(layout.sidebar.state.mode, .openUnpinned)
        layout.layoutSubtreeIfNeeded()
        assertWholeChromeTakesNoKeyboard(layout, "open and unpinned")
    }

    func testTheSidebarsOwnButtonsRefuseTheKeyboardAndDrawNoRing() throws {
        let container = try makeLayout(state: .firstLaunch).sidebar.container
        for button in [container.toggleButton, container.pinButton] {
            XCTAssertTrue(button.refusesFirstResponder)
            XCTAssertEqual(button.focusRingType, .none)
        }
    }

    // MARK: 2. Chrome built apart

    func testTheTabStripsButtonsRefuseTheKeyboardAndDrawNoRing() {
        let tabs = [
            TabRegionView.Tab(paneId: "repl", label: "Conversation", view: NSView()),
            TabRegionView.Tab(paneId: "diff-1", label: "Diff one", view: NSView()),
            TabRegionView.Tab(paneId: "diff-2", label: "Diff two", view: NSView()),
        ]
        XCTAssertFalse(TabRegionView.isClosable(paneId: "repl"))
        XCTAssertTrue(TabRegionView.isClosable(paneId: "diff-1"))
        let region = TabRegionView(tabs: tabs, activePaneId: "repl")
        host(region, size: NSSize(width: 880, height: 481))
        region.layoutSubtreeIfNeeded()

        let buttons = allViews(in: region).compactMap { $0 as? NSButton }
        XCTAssertGreaterThanOrEqual(buttons.count, 5, "a button per tab and a close button per closable tab")
        let closeButtons = buttons.filter { $0.toolTip == "Close tab" && !$0.isHidden }
        XCTAssertEqual(closeButtons.count, 2, "the two closable tabs show their ×")
        for button in buttons {
            XCTAssertTrue(button.refusesFirstResponder, "\(name(button))")
            XCTAssertEqual(button.focusRingType, .none, "\(name(button))")
            XCTAssertFalse(button.acceptsFirstResponder, "\(name(button))")
        }
    }

    func testTheSessionHealthStripsButtonsRefuseTheKeyboardAndDrawNoRing() {
        let strip = SessionHealthStatusView(frame: NSRect(x: 0, y: 0, width: 600, height: 30))
        host(strip, size: NSSize(width: 600, height: 30))
        strip.configure(health: .recovering, chatSession: nil)
        strip.layoutSubtreeIfNeeded()

        let buttons = allViews(in: strip).compactMap { $0 as? NSButton }
        XCTAssertEqual(buttons.map(\.title).sorted(), ["Dismiss", "New session", "Restart"])
        for button in buttons {
            XCTAssertTrue(button.refusesFirstResponder, button.title)
            XCTAssertEqual(button.focusRingType, .none, button.title)
            XCTAssertFalse(button.acceptsFirstResponder, button.title)
        }
    }

    func testTheToolsOfflineBadgeNeverTakesTheKeyboardEvenWhenItCanBeClicked() {
        let badge = ToolsOfflineBadgeView()
        host(badge, size: NSSize(width: 300, height: 40))
        XCTAssertFalse(badge.acceptsFirstResponder)
        XCTAssertFalse(badge.canBecomeKeyView)

        badge.apply(offline: true)
        XCTAssertFalse(badge.isHidden)
        XCTAssertFalse(badge.acceptsFirstResponder, "shown")
        XCTAssertFalse(badge.canBecomeKeyView, "shown")
        for view in allViews(in: badge) { assertTakesNoKeyboard(view) }
    }

    // MARK: 3. A toast with a button

    func testAToastWithAButtonTakesNoKeyboard() throws {
        let layout = try makeLayout(state: .firstLaunch)
        let toasts = try XCTUnwrap(layout.subviews.compactMap { $0 as? ToastBannerView }.first)

        toasts.showToast(message: "Remote shell closed", severity: .warning,
                         action: ToastAction(title: "Reconnect", handler: {}))

        let toastViews = allViews(in: toasts)
        XCTAssertTrue(toastViews.contains { $0 is NSButton }, "precondition: the toast has its button")
        for view in toastViews { assertTakesNoKeyboard(view) }
    }
}
