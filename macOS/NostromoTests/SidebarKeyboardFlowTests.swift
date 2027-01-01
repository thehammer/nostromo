import XCTest
import AppKit

// The sidebar's keyboard path in a real MainLayout in an off-screen 1440x900 window: ⌘; (View > Show Sidebar)
// gives the focus list the keyboard, ↑/↓ move a highlight over the focus rows (never a header), Return
// switches to the highlighted focus, Esc gives the keyboard back, and a row click or Return lands the
// keyboard in the new focus's pane.
//
// A stand-in editable text view inside the active focus's content plays the terminal: it is where the keyboard
// is before the list takes it. It records the keys that reach it, so "a key never reaches the pane" is
// observed, not assumed. Keys are delivered to the window's first responder (`keyDown(with:)`), which is
// where AppKit hands a key that no key equivalent took; ⌘; itself is the menu action
// (`MainLayout.showSidebarFromMenu`), because the menu is not part of this harness. A click outside the
// panel is `SidebarController.apply(.clickOutside)`, which is what the controller's mouse monitor calls.

final class SidebarKeyboardFlowTests: XCTestCase {

    private final class FixedWindow: NSWindow {
        override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
    }

    /// An editable text view that records the key codes that reach it and does nothing with them.
    private final class TerminalStandIn: NSTextView {
        private(set) var keyCodes: [UInt16] = []
        override func keyDown(with event: NSEvent) { keyCodes.append(event.keyCode) }
    }

    private struct Rig {
        let layout: MainLayout
        let window: NSWindow
        let tabBar: TabBarView
        let list: SidebarListKeyView
        let terminal: TerminalStandIn
    }

    private let upKey: UInt16 = 126
    private let downKey: UInt16 = 125
    private let returnKey: UInt16 = 36
    private let escapeKey: UInt16 = 53

    // A and B share a repo (so a repo header sits above them); Z is alone in a repo that sorts after it. The
    // built-ins come first, so the rows run: built-ins, [repo header], A, B, Z.
    private let focusA = Focus(id: "kbflow-a", agentTag: "cody", projectPath: "/Users/hammer/Code/nostromo-kbflow-test", isBuiltIn: false)
    private let focusB = Focus(id: "kbflow-b", agentTag: "dora", projectPath: "/Users/hammer/Code/nostromo-kbflow-test", isBuiltIn: false)
    private let focusZ = Focus(id: "kbflow-z", agentTag: "cody", projectPath: "/Users/hammer/Code/zz-nostromo-kbflow-other", isBuiltIn: false)

    private var focusStore: FocusStore!
    private var windows: [NSWindow] = []

    override func setUpWithError() throws {
        try super.setUpWithError()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("SidebarKeyboardFlowTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        focusStore = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
        for focus in [focusA, focusB, focusZ] { focusStore.add(focus) }
    }

    override func tearDown() {
        for w in windows { w.orderOut(nil); w.contentView = nil }
        windows = []
        super.tearDown()
    }

    // MARK: Harness

    private func waitUntil(_ condition: @escaping () -> Bool, timeout: TimeInterval = 5) {
        let expectation = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in condition() }, object: nil)
        wait(for: [expectation], timeout: timeout)
    }

    private func settle(_ layout: MainLayout) {
        layout.needsLayout = true
        layout.layoutSubtreeIfNeeded()
    }

    private func allViews(in root: NSView) -> [NSView] {
        root.subviews.flatMap { [$0] + allViews(in: $0) }
    }

    private func descendants<T: NSView>(of root: NSView, _ type: T.Type) -> [T] {
        allViews(in: root).compactMap { $0 as? T }
    }

    /// The plain `NSView` that holds the panes: a direct subview of exactly class `NSView`, not the sidebar.
    private func contentContainer(_ layout: MainLayout) -> NSView {
        let candidates = layout.subviews.filter { type(of: $0) == NSView.self && $0 !== layout.sidebar.container }
        XCTAssertFalse(candidates.isEmpty, "found no plain NSView content container")
        return candidates.max { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }!
    }

    /// The shown focus's content (a custom focus is a `DynamicFocusView`).
    private func currentContent(_ layout: MainLayout) -> NSView? {
        contentContainer(layout).subviews.first { $0 is DynamicFocusView }
    }

    private func makeRig(state: SidebarState = .firstLaunch, terminalHoldsKeyboard: Bool = true,
                         nostromoWindow: Bool = false) throws -> Rig {
        let uuid = "kbflow-\(UUID().uuidString)"
        let activeKey = DisplayFocusKeys.activeTabKey(displayUUID: uuid)
        UserDefaults.standard.set(focusA.id, forKey: activeKey)
        addTeardownBlock { UserDefaults.standard.removeObject(forKey: activeKey) }

        let suite = "SidebarKeyboardFlowTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        addTeardownBlock { defaults.removePersistentDomain(forName: suite) }
        SidebarPersistence.save(state, displayUUID: uuid, defaults: defaults)

        var env = SidebarController.Environment(defaults: defaults, reduceMotion: { true },
                                                reduceTransparency: { false }, increaseContrast: { false })
        env.approvals = ApprovalRecorder().makeStore()
        let layout = MainLayout(windowIndex: 0, displayUUID: uuid, focusStore: focusStore, sidebarEnvironment: env)
        let size = NSSize(width: 1440, height: 900)
        let frame = NSRect(origin: NSPoint(x: 40, y: 40), size: size)
        let window: NSWindow = nostromoWindow
            ? NostromoWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false)
            : FixedWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .darkAqua)
        window.contentView = layout
        window.setContentSize(size)
        window.alphaValue = 0
        window.orderFront(nil)
        windows.append(window)
        settle(layout)

        let tabBar = try XCTUnwrap(descendants(of: layout, TabBarView.self).first)
        let expectedRows = buildNavRows(focusStore.focuses).compactMap { row -> String? in
            if case .focus(let focus, _, _, _) = row { return focus.id } else { return nil }
        }
        waitUntil { tabBar.focusRowIds == expectedRows }
        XCTAssertEqual(tabBar.focusRowIds, expectedRows, "the focus list has its rows")
        settle(layout)
        XCTAssertEqual(layout.activeFocusTag, focusA.sessionTag, "precondition: focus A is shown")

        let list = try XCTUnwrap(layout.sidebar.container.subviews.compactMap { $0 as? SidebarListKeyView }.first)
        let content = try XCTUnwrap(currentContent(layout))
        let terminal = TerminalStandIn(frame: NSRect(x: 20, y: 20, width: 300, height: 40))
        terminal.string = "draft"
        content.addSubview(terminal)
        if terminalHoldsKeyboard {
            XCTAssertTrue(window.makeFirstResponder(terminal))
            XCTAssertTrue(window.firstResponder === terminal)
        }
        return Rig(layout: layout, window: window, tabBar: tabBar, list: list, terminal: terminal)
    }

    private func press(_ code: UInt16, _ characters: String = "", flags: NSEvent.ModifierFlags = [], in rig: Rig) {
        let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0,
                                     windowNumber: rig.window.windowNumber, context: nil, characters: characters,
                                     charactersIgnoringModifiers: characters, isARepeat: false, keyCode: code)!
        rig.window.firstResponder?.keyDown(with: event)
    }

    /// A key through AppKit's window dispatch (`sendEvent`), as the event loop delivers it.
    private func send(_ type: NSEvent.EventType, _ code: UInt16, _ characters: String = "", flags: NSEvent.ModifierFlags = [],
                      isRepeat: Bool = false, in rig: Rig) throws {
        let event = try XCTUnwrap(NSEvent.keyEvent(with: type, location: .zero, modifierFlags: flags, timestamp: 0,
                                                   windowNumber: rig.window.windowNumber, context: nil, characters: characters,
                                                   charactersIgnoringModifiers: characters, isARepeat: isRepeat, keyCode: code))
        rig.window.sendEvent(event)
    }

    /// The list's keyboard highlight: one overlay in the list's document view.
    private func highlightOverlay(_ rig: Rig) -> NSView? {
        let overlays = allViews(in: rig.tabBar).filter { String(describing: type(of: $0)).contains("ClickThroughView") }
        guard let overlay = overlays.first, overlay.superview != nil else { return nil }
        return overlay
    }

    /// The focus row the highlight is drawn over (nil: no highlight). The overlay has the row's top, bottom and
    /// trailing edge; its leading edge starts after the row's bar slots.
    private func highlightedFocusId(_ rig: Rig) -> String? {
        guard let overlay = highlightOverlay(rig) else { return nil }
        return descendants(of: rig.tabBar, NavTabItem.self).first {
            $0.frame.minY == overlay.frame.minY && $0.frame.maxY == overlay.frame.maxY && $0.frame.maxX == overlay.frame.maxX
        }?.focus.id
    }

    private func item(_ focus: Focus, in rig: Rig) throws -> NavTabItem {
        try XCTUnwrap(descendants(of: rig.tabBar, NavTabItem.self).first { $0.focus.id == focus.id }, "row for \(focus.id)")
    }

    private func firstResponder(of rig: Rig, isInside view: NSView?) -> Bool {
        guard let view, let responder = rig.window.firstResponder as? NSView else { return false }
        return responder.isDescendant(of: view)
    }

    /// The message input of the shown focus: the keyboard goes here when there is no saved pane to go back to.
    private func assertKeyboardIsInTheMessageInput(of rig: Rig, file: StaticString = #filePath, line: UInt = #line) throws {
        let content = try XCTUnwrap(currentContent(rig.layout), file: file, line: line)
        let repl = try XCTUnwrap(descendants(of: content, ReplView.self).first, "the shown focus has a message pane", file: file, line: line)
        XCTAssertTrue(firstResponder(of: rig, isInside: repl), "the keyboard is in the message input", file: file, line: line)
        XCTAssertFalse(rig.window.firstResponder === rig.list, file: file, line: line)
    }

    // MARK: ⌘; opens the panel and the list holds the keyboard

    func testTheShortcutFromCollapsedOpensThePanelAndTheListHoldsTheKeyboard() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: true))
        XCTAssertEqual(rig.layout.sidebar.state, SidebarState(isOpen: false, isPinned: true), "precondition: collapsed, pinned stored")

        rig.layout.showSidebarFromMenu()
        settle(rig.layout)

        XCTAssertEqual(rig.layout.sidebar.state, SidebarState(isOpen: true, isPinned: true))
        XCTAssertTrue(rig.layout.sidebar.listHasKeyboard)
        XCTAssertTrue(rig.list.isEngaged)
        XCTAssertTrue(rig.window.firstResponder === rig.list)
        XCTAssertEqual(highlightedFocusId(rig), focusA.id, "the highlight starts on the active focus")
    }

    func testTheShortcutFromCollapsedWithAnUnpinnedPanelOpensItUnpinned() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))

        rig.layout.showSidebarFromMenu()

        XCTAssertEqual(rig.layout.sidebar.state.mode, .openUnpinned)
        XCTAssertTrue(rig.window.firstResponder === rig.list)
        XCTAssertEqual(highlightedFocusId(rig), focusA.id)
    }

    func testTheShortcutWithThePanelOpenAndNobodyHoldingTheKeyboardEngagesTheList() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.sidebar.toggle()
        XCTAssertEqual(rig.layout.sidebar.state.mode, .openUnpinned)
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)

        rig.layout.showSidebarFromMenu()

        XCTAssertEqual(rig.layout.sidebar.state.mode, .openUnpinned, "still open")
        XCTAssertTrue(rig.window.firstResponder === rig.list)
        XCTAssertEqual(highlightedFocusId(rig), focusA.id)
    }

    // MARK: Nothing reaches the pane behind the list

    func testAKeyReachesThePaneWhenTheListDoesNotHoldTheKeyboard() throws {
        let rig = try makeRig()
        press(0, "a", in: rig)
        XCTAssertEqual(rig.terminal.keyCodes, [0], "the stand-in really does receive the keys the list must keep from it")
    }

    func testTypingWhileTheListHoldsTheKeyboardNeverReachesThePane() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.showSidebarFromMenu()
        XCTAssertTrue(rig.window.firstResponder === rig.list)
        let stateBefore = rig.layout.sidebar.state

        // Letters, digits, Tab, Space, Delete, Left and Right, plain and with Shift / Option / Control.
        let keys: [(UInt16, String)] = [(0, "a"), (1, "s"), (6, "z"), (18, "1"), (29, "0"), (48, "\t"), (49, " "),
                                        (51, "\u{7F}"), (123, ""), (124, "")]
        for (code, characters) in keys {
            for flags: NSEvent.ModifierFlags in [[], .shift, .option, .control] {
                press(code, characters, flags: flags, in: rig)
            }
        }

        XCTAssertTrue(rig.terminal.keyCodes.isEmpty, "no key reached the pane: \(rig.terminal.keyCodes)")
        XCTAssertEqual(rig.terminal.string, "draft")
        XCTAssertTrue(rig.window.firstResponder === rig.list, "the list still holds the keyboard")
        XCTAssertEqual(rig.layout.sidebar.state, stateBefore)
        XCTAssertEqual(highlightedFocusId(rig), focusA.id, "and the highlight has not moved")
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag)
    }

    // MARK: ↑ and ↓

    private func rowPosition(_ id: String, in rows: [NavRow]) -> Int? {
        rows.firstIndex { if case .focus(let f, _, _, _) = $0 { return f.id == id } else { return false } }
    }

    private func isFocusRow(_ row: NavRow) -> Bool {
        if case .focus = row { return true }
        return false
    }

    func testUpAndDownMoveOverFocusRowsAndStepOverHeaders() throws {
        let rig = try makeRig()
        rig.layout.showSidebarFromMenu()
        let ids = rig.tabBar.focusRowIds
        let rows = buildNavRows(focusStore.focuses)
        let a = try XCTUnwrap(ids.firstIndex(of: focusA.id))
        XCTAssertGreaterThan(a, 0)
        XCTAssertEqual(ids[a + 1], focusB.id)
        XCTAssertEqual(ids[a + 2], focusZ.id)
        let above = ids[a - 1]

        // A repo header sits between the row above A and A itself: the highlight goes over it, not onto it.
        let aPosition = try XCTUnwrap(rowPosition(focusA.id, in: rows))
        let abovePosition = try XCTUnwrap(rowPosition(above, in: rows))
        XCTAssertGreaterThan(aPosition - abovePosition, 1, "precondition: a header lies between")
        XCTAssertFalse(isFocusRow(rows[abovePosition + 1]), "the row after it is a header")

        press(upKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), above, "up from A: the previous focus row")
        press(downKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusA.id, "down again: back over the header onto A")
        press(downKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusB.id)
        press(downKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusZ.id)
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag, "moving the highlight switches nothing")
    }

    func testUpAtTheTopAndDownAtTheBottomStayPut() throws {
        let rig = try makeRig()
        rig.layout.showSidebarFromMenu()
        let ids = rig.tabBar.focusRowIds

        for _ in 0 ... ids.count { press(upKey, in: rig) }
        XCTAssertEqual(highlightedFocusId(rig), ids.first)
        press(upKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), ids.first, "up at the top stays")

        for _ in 0 ... ids.count { press(downKey, in: rig) }
        XCTAssertEqual(highlightedFocusId(rig), ids.last)
        press(downKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), ids.last, "down at the bottom stays")
        XCTAssertTrue(rig.window.firstResponder === rig.list)
    }

    // MARK: Esc

    func testEscapeGivesTheKeyboardBackToThePaneAndCollapsesAnUnpinnedPanel() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)

        press(escapeKey, in: rig)

        XCTAssertTrue(rig.window.firstResponder === rig.terminal, "the same text view has the keyboard again")
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        XCTAssertFalse(rig.list.isEngaged)
        XCTAssertEqual(rig.layout.sidebar.state, SidebarState(isOpen: false, isPinned: false), "the unpinned panel closes")
        XCTAssertNil(highlightedFocusId(rig), "the highlight is gone")
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag, "Esc switches nothing")
        XCTAssertEqual(rig.terminal.string, "draft")

        press(0, "a", in: rig)
        XCTAssertEqual(rig.terminal.keyCodes, [0], "typing reaches the pane again")
    }

    func testEscapeLeavesAPinnedPanelOpen() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()
        XCTAssertTrue(rig.window.firstResponder === rig.list)

        press(escapeKey, in: rig)

        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
        XCTAssertEqual(rig.layout.sidebar.state, SidebarState(isOpen: true, isPinned: true), "still open and pinned")
        XCTAssertNil(highlightedFocusId(rig))
    }

    func testEscapeWithNoPaneToGoBackToPutsTheKeyboardInTheFocusInput() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true), terminalHoldsKeyboard: false)
        XCTAssertFalse(rig.window.firstResponder === rig.terminal)
        rig.layout.showSidebarFromMenu()
        XCTAssertTrue(rig.window.firstResponder === rig.list)

        press(escapeKey, in: rig)

        try assertKeyboardIsInTheMessageInput(of: rig)
    }

    func testTheShortcutWhileTheListHoldsTheKeyboardIsAnEscape() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.showSidebarFromMenu()
        XCTAssertTrue(rig.window.firstResponder === rig.list)

        rig.layout.showSidebarFromMenu()

        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        XCTAssertFalse(rig.layout.sidebar.isOpen, "an unpinned panel closes, as on Esc")
        XCTAssertNil(highlightedFocusId(rig))
    }

    func testTheShortcutWhileTheListHoldsTheKeyboardLeavesAPinnedPanelOpen() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()
        rig.layout.showSidebarFromMenu()

        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
        XCTAssertEqual(rig.layout.sidebar.state, SidebarState(isOpen: true, isPinned: true))
    }

    // MARK: Return

    func testReturnOnTheActiveFocusIsAnEscape() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.showSidebarFromMenu()
        XCTAssertEqual(highlightedFocusId(rig), focusA.id)

        press(returnKey, in: rig)

        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag, "no switch")
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        XCTAssertFalse(rig.layout.sidebar.isOpen)
    }

    func testDownThenReturnSwitchesFocusAndTheKeyboardLandsInTheNewFocusInput() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusB.id)

        press(returnKey, in: rig)

        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag)
        try assertKeyboardIsInTheMessageInput(of: rig)
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        XCTAssertNil(highlightedFocusId(rig))
        XCTAssertFalse(rig.layout.sidebar.isOpen, "an unpinned panel closes on the switch")
    }

    func testReturnLeavesAPinnedPanelOpen() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)
        press(returnKey, in: rig)

        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag)
        XCTAssertEqual(rig.layout.sidebar.state, SidebarState(isOpen: true, isPinned: true))
        try assertKeyboardIsInTheMessageInput(of: rig)
    }

    func testReturningToAFocusPutsTheKeyboardBackInThePaneThatHadIt() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)
        press(returnKey, in: rig)
        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag)

        rig.layout.showSidebarFromMenu()
        XCTAssertEqual(highlightedFocusId(rig), focusB.id)
        press(upKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusA.id)
        press(returnKey, in: rig)

        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag)
        XCTAssertTrue(rig.window.firstResponder === rig.terminal, "the stand-in terminal, not A's message input")
        XCTAssertEqual(rig.terminal.string, "draft")
        XCTAssertFalse(rig.layout.sidebar.isOpen)
    }

    func testAFocusWithASavedPaneGetsItBackNotItsInput() throws {
        // B gets a stand-in terminal of its own and the keyboard in it; A is reached by Return from B.
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        try item(focusB, in: rig).simulateRowClick()
        let contentB = try XCTUnwrap(currentContent(rig.layout))
        let terminalB = TerminalStandIn(frame: NSRect(x: 20, y: 20, width: 300, height: 40))
        contentB.addSubview(terminalB)
        XCTAssertTrue(rig.window.makeFirstResponder(terminalB))

        rig.layout.showSidebarFromMenu()
        XCTAssertEqual(highlightedFocusId(rig), focusB.id)
        press(upKey, in: rig)
        press(returnKey, in: rig)
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag)
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)

        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)
        press(returnKey, in: rig)
        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag)
        XCTAssertTrue(rig.window.firstResponder === terminalB, "B's own terminal, not its message input")
    }

    // MARK: Row clicks

    func testARowClickLandsTheKeyboardInTheNewFocusInputAndLeavesAPinnedPanelOpen() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))

        try item(focusB, in: rig).simulateRowClick()

        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag)
        try assertKeyboardIsInTheMessageInput(of: rig)
        XCTAssertEqual(rig.layout.sidebar.state, SidebarState(isOpen: true, isPinned: true))

        try item(focusA, in: rig).simulateRowClick()
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag)
        XCTAssertTrue(rig.window.firstResponder === rig.terminal, "back in A, the keyboard is where it was")
    }

    func testARowClickWithAnUnpinnedPanelLandsTheKeyboardAndCollapsesIt() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.sidebar.toggle()
        XCTAssertEqual(rig.layout.sidebar.state.mode, .openUnpinned)
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)

        try item(focusB, in: rig).simulateRowClick()

        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag)
        XCTAssertFalse(rig.layout.sidebar.isOpen, "the unpinned panel closes")
        try assertKeyboardIsInTheMessageInput(of: rig)

        rig.layout.sidebar.toggle()
        try item(focusA, in: rig).simulateRowClick()
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag)
        XCTAssertFalse(rig.layout.sidebar.isOpen)
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
    }

    func testARowClickWhileTheListHoldsTheKeyboardReleasesItAndRemembersWhereItCameFrom() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.showSidebarFromMenu()
        XCTAssertTrue(rig.window.firstResponder === rig.list)

        try item(focusB, in: rig).simulateRowClick()

        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag)
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        XCTAssertNil(highlightedFocusId(rig))
        try assertKeyboardIsInTheMessageInput(of: rig)
        XCTAssertFalse(rig.layout.sidebar.isOpen)

        // A's saved pane is the terminal it had before the list took the keyboard, not the list.
        try item(focusA, in: rig).simulateRowClick()
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
    }

    // MARK: The panel opened by a click, not the shortcut

    func testEscapeSentToThePaneWithTheUnpinnedPanelOpenByToggleChangesNothing() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.sidebar.toggle()
        XCTAssertEqual(rig.layout.sidebar.state.mode, .openUnpinned)
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)

        press(escapeKey, in: rig)

        XCTAssertEqual(rig.terminal.keyCodes, [escapeKey], "Esc goes to the pane, as it always did")
        XCTAssertEqual(rig.layout.sidebar.state.mode, .openUnpinned, "the panel stays open")
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
    }

    // MARK: The keyboard leaves by another road

    func testAClickOutsideWhileTheListHoldsTheKeyboardRestoresThePane() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)
        XCTAssertTrue(rig.window.firstResponder === rig.list)

        rig.layout.sidebar.apply(.clickOutside)

        XCTAssertFalse(rig.layout.sidebar.isOpen)
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        XCTAssertTrue(rig.window.firstResponder === rig.terminal, "the saved responder is back, not left in the hidden list")
        XCTAssertNil(highlightedFocusId(rig))
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag)
    }

    func testAClickInAnotherPaneWhileTheListHoldsTheKeyboardLetsTheListGoWithoutRestoring() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        let other = TerminalStandIn(frame: NSRect(x: 20, y: 80, width: 300, height: 40))
        try XCTUnwrap(currentContent(rig.layout)).addSubview(other)
        rig.layout.showSidebarFromMenu()
        XCTAssertTrue(rig.window.firstResponder === rig.list)

        XCTAssertTrue(rig.window.makeFirstResponder(other))   // what a click in a pane does

        XCTAssertTrue(rig.window.firstResponder === other, "the keyboard stays where the operator put it")
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        XCTAssertFalse(rig.list.isEngaged)
        XCTAssertNil(highlightedFocusId(rig))
        XCTAssertEqual(rig.layout.sidebar.state, SidebarState(isOpen: true, isPinned: true))

        press(0, "a", in: rig)
        XCTAssertEqual(other.keyCodes, [0])
        XCTAssertTrue(rig.terminal.keyCodes.isEmpty)
    }

    // MARK: A saved pane that is no longer visible

    func testEscapeDoesNotPutTheKeyboardInASavedPaneOnADeselectedTab() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()
        XCTAssertTrue(rig.window.firstResponder === rig.list)
        rig.terminal.isHidden = true   // what TabRegionView does to a tab that was deselected meanwhile

        press(escapeKey, in: rig)

        XCTAssertFalse(rig.window.firstResponder === rig.terminal, "not an invisible pane")
        try assertKeyboardIsInTheMessageInput(of: rig)
    }

    func testASwitchBackToAFocusWhoseSavedPaneIsNowHiddenPlacesTheKeyboardInAVisibleChoice() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)
        press(returnKey, in: rig)
        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag)
        rig.terminal.isHidden = true   // A's saved pane sits on a tab that has been deselected since

        rig.layout.showSidebarFromMenu()
        press(upKey, in: rig)
        press(returnKey, in: rig)

        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag)
        XCTAssertFalse(rig.window.firstResponder === rig.terminal, "not an invisible pane")
        try assertKeyboardIsInTheMessageInput(of: rig)
    }

    // MARK: Held Return

    func testAHeldReturnDoesNotAutoRepeatIntoThePaneTheCommitHandedTheKeyboardTo() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true), nostromoWindow: true)
        // B has a stand-in terminal with the keyboard; A (where the list starts) is reached from B, then B again.
        try item(focusB, in: rig).simulateRowClick()
        let terminalB = TerminalStandIn(frame: NSRect(x: 20, y: 20, width: 300, height: 40))
        try XCTUnwrap(currentContent(rig.layout)).addSubview(terminalB)
        XCTAssertTrue(rig.window.makeFirstResponder(terminalB))
        rig.layout.showSidebarFromMenu()
        press(upKey, in: rig)
        press(returnKey, in: rig)
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag)
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)

        try send(.keyDown, returnKey, "\r", in: rig)
        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag)
        XCTAssertTrue(rig.window.firstResponder === terminalB, "the commit handed the keyboard over")

        try send(.keyDown, returnKey, "\r", isRepeat: true, in: rig)
        try send(.keyDown, returnKey, "\r", isRepeat: true, in: rig)
        XCTAssertTrue(terminalB.keyCodes.isEmpty, "the held key's repeats never reach the pane")

        try send(.keyUp, returnKey, "\r", in: rig)
        try send(.keyDown, 0, "a", in: rig)
        XCTAssertEqual(terminalB.keyCodes, [0], "after the key-up keys reach the pane again")
    }

    func testARepeatOfReturnOnTheListDoesNothing() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)
        let event = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                                                   windowNumber: rig.window.windowNumber, context: nil, characters: "\r",
                                                   charactersIgnoringModifiers: "\r", isARepeat: true, keyCode: returnKey))
        rig.window.firstResponder?.keyDown(with: event)

        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag, "no switch")
        XCTAssertTrue(rig.layout.sidebar.listHasKeyboard)
    }

    func testCommandOptionAndControlArrowsAndReturnAreNotPlainOnes() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()
        let start = highlightedFocusId(rig)
        for flags: NSEvent.ModifierFlags in [.command, .option, .control] {
            press(downKey, flags: flags, in: rig)
            press(returnKey, flags: flags, in: rig)
        }
        XCTAssertEqual(highlightedFocusId(rig), start)
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag)
        XCTAssertTrue(rig.layout.sidebar.listHasKeyboard)
    }

    // MARK: A programmatic switch does not move the keyboard (SB-9)

    func testAProgrammaticFocusSwitchDoesNotPlaceTheKeyboard() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)

        XCTAssertTrue(rig.layout.showFocus(tag: focusB.sessionTag))   // the entry point notices and MCP show use

        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag)
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        XCTAssertFalse(rig.window.firstResponder === rig.list)
        XCTAssertFalse(firstResponder(of: rig, isInside: currentContent(rig.layout)), "nothing was placed in the new focus")
        XCTAssertTrue(rig.terminal.keyCodes.isEmpty)
    }

    // MARK: Reordering with ⌥⌘↑ / ⌥⌘↓

    private final class Heard { var lines: [String] = [] }

    /// Gives the rig's sidebar a defaults-backed organisation store and records what it announces.
    private func attachOrganization(to rig: Rig) -> (defaults: UserDefaults, heard: Heard) {
        let suite = "SidebarKeyboardFlowTests-organization-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        addTeardownBlock { defaults.removePersistentDomain(forName: suite) }
        rig.tabBar.organizationStore = FocusListOrganizationStore(defaults: defaults)
        let heard = Heard()
        rig.tabBar.announce = { heard.lines.append($0) }
        settle(rig.layout)
        return (defaults, heard)
    }

    private func reorder(_ code: UInt16, in rig: Rig) {
        press(code, flags: [.option, .command, .numericPad, .function], in: rig)
        flushMain()
        settle(rig.layout)
    }

    private var testRepoSection: String { FocusListOrder.sectionKey(org: "Carefeed", repo: "Nostromo Kbflow Test") }

    /// The three dynamic focuses, in the order the list shows them.
    private func dynamicOrder(_ rig: Rig) -> [String] {
        let mine = [focusA.id, focusB.id, focusZ.id]
        return rig.tabBar.focusRowIds.filter { mine.contains($0) }
    }

    // FL1a-9
    func testOptionCommandDownMovesTheHighlightedFocusAndTheHighlightFollowsIt() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        let (defaults, heard) = attachOrganization(to: rig)
        rig.layout.showSidebarFromMenu()
        XCTAssertEqual(highlightedFocusId(rig), focusA.id)

        reorder(downKey, in: rig)

        XCTAssertEqual(dynamicOrder(rig), [focusB.id, focusA.id, focusZ.id])
        XCTAssertEqual(highlightedFocusId(rig), focusA.id, "the highlight goes with the focus")
        XCTAssertEqual(heard.lines, ["Moved to 2 of 2 in Nostromo Kbflow Test"])
        XCTAssertEqual(FocusListOrganizationStore(defaults: defaults).byRepo.members[testRepoSection],
                       [focusB.id, focusA.id], "saved")
        XCTAssertTrue(rig.layout.sidebar.listHasKeyboard)
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag, "moving switches nothing")
        XCTAssertTrue(rig.terminal.keyCodes.isEmpty)

        // The plain arrows still only move the highlight, over the new order.
        press(upKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusB.id)
        press(downKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusA.id)
        press(downKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusZ.id)
        XCTAssertEqual(dynamicOrder(rig), [focusB.id, focusA.id, focusZ.id])
    }

    // FL1a-4, FL1a-9
    func testOptionCommandArrowsAtTheEndOfASectionOrOnABuiltInDoNothing() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        let (_, heard) = attachOrganization(to: rig)
        rig.layout.showSidebarFromMenu()
        let ids = rig.tabBar.focusRowIds

        reorder(upKey, in: rig)   // A is first in its group
        XCTAssertEqual(rig.tabBar.focusRowIds, ids)
        XCTAssertEqual(highlightedFocusId(rig), focusA.id)

        press(downKey, in: rig)
        reorder(downKey, in: rig)   // B is last in its group, and does not spill into Z's
        XCTAssertEqual(rig.tabBar.focusRowIds, ids)
        XCTAssertEqual(highlightedFocusId(rig), focusB.id)

        press(upKey, in: rig)
        press(upKey, in: rig)
        let builtIn = highlightedFocusId(rig)
        XCTAssertEqual(builtIn, "teri", "precondition: a built-in is highlighted")
        reorder(upKey, in: rig)
        reorder(downKey, in: rig)
        XCTAssertEqual(rig.tabBar.focusRowIds, ids)
        XCTAssertEqual(highlightedFocusId(rig), builtIn)
        XCTAssertTrue(heard.lines.isEmpty, "\(heard.lines)")
    }

    // FL1a-3
    func testOptionCommandUpOnALoneRepoFocusMovesItsRepoGroup() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        let (_, heard) = attachOrganization(to: rig)
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)
        press(downKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusZ.id)

        reorder(upKey, in: rig)

        XCTAssertEqual(dynamicOrder(rig), [focusZ.id, focusA.id, focusB.id])
        XCTAssertEqual(highlightedFocusId(rig), focusZ.id)
        XCTAssertEqual(heard.lines, ["Moved to 1 of 2 in Carefeed"])
    }

    // MARK: The highlight stays with its focus

    // FL1a-11
    func testARowInsertedAboveLeavesTheHighlightOnTheSameFocus() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusB.id)

        // A no-repo focus is drawn above every repo group.
        let added = Focus(id: "kbflow-new", agentTag: "aaa", projectPath: nil, isBuiltIn: false, org: "Carefeed")
        focusStore.add(added)
        let tabBar = rig.tabBar
        waitUntil { tabBar.focusRowIds.contains("kbflow-new") }
        flushMain()
        settle(rig.layout)
        XCTAssertLessThan(try XCTUnwrap(tabBar.focusRowIds.firstIndex(of: added.id)),
                          try XCTUnwrap(tabBar.focusRowIds.firstIndex(of: focusB.id)), "precondition: inserted above")

        XCTAssertEqual(highlightedFocusId(rig), focusB.id)
        press(returnKey, in: rig)
        XCTAssertEqual(rig.layout.activeFocusTag, focusB.sessionTag, "Return opens the highlighted focus")
    }

    // FL1a-11
    func testRemovingTheHighlightedFocusMovesTheHighlightToANeighbouringRow() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()
        press(downKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), focusB.id)

        focusStore.remove(focusB)
        let tabBar = rig.tabBar
        let removed = focusB.id
        waitUntil { !tabBar.focusRowIds.contains(removed) }
        flushMain()
        settle(rig.layout)

        let highlighted = try XCTUnwrap(highlightedFocusId(rig), "the highlight is still on a row")
        XCTAssertTrue([focusA.id, focusZ.id].contains(highlighted), "a neighbour of the removed row: \(highlighted)")
        XCTAssertTrue(rig.layout.sidebar.listHasKeyboard)
        let index = try XCTUnwrap(tabBar.focusRowIds.firstIndex(of: highlighted))
        press(upKey, in: rig)
        XCTAssertEqual(highlightedFocusId(rig), tabBar.focusRowIds[index - 1], "and the arrows go on from there")
    }

    // MARK: The highlight does not cover the bars

    // FL1a-13
    func testTheHighlightLeavesAllFourBarSlotsUncovered() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()

        func check(_ id: String) throws {
            rig.window.contentView?.layoutSubtreeIfNeeded()
            XCTAssertEqual(highlightedFocusId(rig), id)
            let overlay = try XCTUnwrap(highlightOverlay(rig))
            let row = try XCTUnwrap(descendants(of: rig.tabBar, NavTabItem.self).first { $0.focus.id == id })
            XCTAssertEqual(row.barSlotFrames.count, 4)
            for (slot, frame) in row.barSlotFrames.enumerated() {
                XCTAssertFalse(overlay.frame.intersects(row.convert(frame, to: overlay.superview)),
                               "\(id): the highlight covers bar slot \(slot)")
            }
            XCTAssertEqual(overlay.frame.minX, row.frame.minX + NavTabItem.barsWidth, "\(id): it starts just after the bars")
            XCTAssertEqual(overlay.frame.maxX, row.frame.maxX, "\(id): and still covers the rest of the row")
            XCTAssertEqual(overlay.frame.height, row.frame.height, id)
        }

        try check(focusA.id)     // an indented row
        press(upKey, in: rig)
        try check("teri")        // a built-in row
    }
}
