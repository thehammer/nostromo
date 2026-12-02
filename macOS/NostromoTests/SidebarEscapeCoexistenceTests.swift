import XCTest
import AppKit

// Esc has two older jobs in the window: `NostromoWindow.cancelOperation` swallows it (so it cannot leave
// full screen) and first gives `ApprovalStore.collapseAfterEscape()` the chance to collapse the approval card a
// first Esc just left. The sidebar list now takes Esc too, when it holds the keyboard. The two must not
// meet: with the list not engaged the window's Esc still collapses the card; with the list engaged the
// key goes to the list and the card's pending second-Esc is left alone.
//
// A real `MainLayout` in a real `NostromoWindow`, off screen. The window's Esc reads `ApprovalStore.shared`,
// so the card lives there and is removed again in teardown.

final class SidebarEscapeCoexistenceTests: XCTestCase {

    private final class TerminalStandIn: NSTextView {
        private(set) var keyCodes: [UInt16] = []
        override func keyDown(with event: NSEvent) { keyCodes.append(event.keyCode) }
    }

    private struct Rig {
        let layout: MainLayout
        let window: NostromoWindow
        let list: SidebarListKeyView
        let terminal: TerminalStandIn
    }

    private let escapeKey: UInt16 = 53
    private var focusStore: FocusStore!
    private var windows: [NSWindow] = []

    override func setUpWithError() throws {
        try super.setUpWithError()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("SidebarEscapeCoexistenceTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        focusStore = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
        focusStore.add(Focus(id: "escco-a", agentTag: "cody", projectPath: "/Users/hammer/Code/nostromo-escco-test", isBuiltIn: false))
    }

    override func tearDown() {
        for w in windows { w.orderOut(nil); w.contentView = nil }
        windows = []
        super.tearDown()
    }

    // MARK: Harness

    private func makeRig(state: SidebarState) throws -> Rig {
        let uuid = "escco-\(UUID().uuidString)"
        let activeKey = DisplayFocusKeys.activeTabKey(displayUUID: uuid)
        UserDefaults.standard.set("escco-a", forKey: activeKey)
        addTeardownBlock { UserDefaults.standard.removeObject(forKey: activeKey) }

        let suite = "SidebarEscapeCoexistenceTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        addTeardownBlock { defaults.removePersistentDomain(forName: suite) }
        SidebarPersistence.save(state, displayUUID: uuid, defaults: defaults)

        var env = SidebarController.Environment(defaults: defaults, reduceMotion: { true },
                                                reduceTransparency: { false }, increaseContrast: { false })
        env.approvals = ApprovalRecorder().makeStore()
        let layout = MainLayout(windowIndex: 0, displayUUID: uuid, focusStore: focusStore, sidebarEnvironment: env)
        let size = NSSize(width: 1440, height: 900)
        let window = NostromoWindow(contentRect: NSRect(origin: NSPoint(x: 40, y: 40), size: size),
                                    styleMask: [.titled], backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: .darkAqua)
        window.contentView = layout
        window.setContentSize(size)
        window.alphaValue = 0
        window.orderFront(nil)
        windows.append(window)
        layout.needsLayout = true
        layout.layoutSubtreeIfNeeded()

        let list = try XCTUnwrap(layout.sidebar.container.subviews.compactMap { $0 as? SidebarListKeyView }.first)
        let content = try XCTUnwrap(layout.subviews
            .first { type(of: $0) == NSView.self && $0 !== layout.sidebar.container }?.subviews
            .first { $0 is DynamicFocusView })
        let terminal = TerminalStandIn(frame: NSRect(x: 20, y: 20, width: 300, height: 40))
        content.addSubview(terminal)
        XCTAssertTrue(window.makeFirstResponder(terminal))
        return Rig(layout: layout, window: window, list: list, terminal: terminal)
    }

    /// A pending request in the shared store whose card the operator has just left with Esc (the first Esc),
    /// so the next Esc, within `ApprovalStore.escapeWindow`, collapses it.
    private func cardJustLeftWithEscape(at start: Date) throws -> String {
        let store = ApprovalStore.shared
        store.handle(.snapshot([]))
        addTeardownBlock { store.handle(.snapshot([])) }
        let id = "escco-req-\(UUID().uuidString.prefix(8))"
        store.handle(.request(try ApprovalTestRequests.simpleRm(id: id, tag: "cody-escco")))
        XCTAssertEqual(store.entry(id: id)?.state, .pending, "precondition: the request waits")
        XCTAssertFalse(store.isCollapsed(id))
        store.noteEscapeFromCard(id, now: start)
        return id
    }

    private func pressEscape(in rig: Rig) {
        let event = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                                     windowNumber: rig.window.windowNumber, context: nil, characters: "\u{1B}",
                                     charactersIgnoringModifiers: "\u{1B}", isARepeat: false, keyCode: escapeKey)!
        rig.window.firstResponder?.keyDown(with: event)
    }

    // MARK: The list is not engaged

    func testWithTheListNotEngagedTheWindowsEscapeStillCollapsesTheCardTheFirstEscLeft() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        let id = try cardJustLeftWithEscape(at: Date())

        rig.window.cancelOperation(nil)   // where Esc ends up when nothing in the responder chain takes it

        XCTAssertTrue(ApprovalStore.shared.isCollapsed(id), "the second Esc collapses the card")
        XCTAssertEqual(ApprovalStore.shared.entry(id: id)?.state, .pending, "collapsing answers nothing")
        XCTAssertEqual(rig.layout.sidebar.state, SidebarState(isOpen: true, isPinned: true), "and the sidebar is untouched")
    }

    func testWithTheListNotEngagedAnOpenPanelDoesNotInterceptEscape() throws {
        // The panel opened by a click: Esc is the pane's, not the sidebar's.
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.sidebar.toggle()
        XCTAssertEqual(rig.layout.sidebar.state.mode, .openUnpinned)
        let id = try cardJustLeftWithEscape(at: Date())

        pressEscape(in: rig)
        XCTAssertEqual(rig.terminal.keyCodes, [escapeKey], "Esc reached the pane")
        XCTAssertEqual(rig.layout.sidebar.state.mode, .openUnpinned)

        rig.window.cancelOperation(nil)
        XCTAssertTrue(ApprovalStore.shared.isCollapsed(id))
    }

    // MARK: The list is engaged

    func testWithTheListEngagedEscapeGoesToTheListAndTheCardsSecondEscIsNotUsedUp() throws {
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.showSidebarFromMenu()
        XCTAssertTrue(rig.window.firstResponder === rig.list)
        let start = Date()
        let id = try cardJustLeftWithEscape(at: start)

        pressEscape(in: rig)

        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard, "the list took the Esc and let go")
        XCTAssertFalse(rig.layout.sidebar.isOpen, "an unpinned panel closed")
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
        XCTAssertTrue(rig.terminal.keyCodes.isEmpty, "the pane did not see it")
        XCTAssertFalse(ApprovalStore.shared.isCollapsed(id), "the card was not collapsed by the list's Esc")
        XCTAssertEqual(ApprovalStore.shared.entry(id: id)?.state, .pending)
        // The pending second-Esc was not consumed: it still collapses the card within its window.
        XCTAssertTrue(ApprovalStore.shared.collapseAfterEscape(now: start.addingTimeInterval(0.5)),
                      "the first Esc's mark is still there for the window's Esc")
    }

    func testWithTheListEngagedTheWindowsEscapeIsNeverReached() throws {
        // The list handles `keyDown` itself and does not pass the key up the chain, so `cancelOperation` on the
        // window (which would consume the card's mark) does not run for the key.
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        rig.layout.showSidebarFromMenu()
        XCTAssertTrue(rig.window.firstResponder === rig.list)
        let id = try cardJustLeftWithEscape(at: Date())

        pressEscape(in: rig)

        XCTAssertFalse(ApprovalStore.shared.isCollapsed(id))
        XCTAssertEqual(rig.layout.sidebar.state, SidebarState(isOpen: true, isPinned: true), "a pinned panel stays")
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
    }

    func testTheListsOwnCancelOperationIsAnEscapeToo() throws {
        // `cancelOperation:` reaches the list when an input method or a menu sends it rather than the raw key.
        let rig = try makeRig(state: SidebarState(isOpen: false, isPinned: false))
        rig.layout.showSidebarFromMenu()
        let start = Date()
        let id = try cardJustLeftWithEscape(at: start)

        rig.list.cancelOperation(nil)

        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
        XCTAssertFalse(ApprovalStore.shared.isCollapsed(id))
    }

    // MARK: Through AppKit's dispatch

    /// A stub for the main menu's target: View > Show Sidebar runs the key window's layout, as the app delegate does.
    private final class MenuTarget: NSObject {
        let layout: MainLayout
        init(_ layout: MainLayout) { self.layout = layout }
        @objc func showSidebar(_ sender: Any?) { layout.showSidebarFromMenu() }
    }

    private func key(_ type: NSEvent.EventType, _ code: UInt16, _ characters: String, flags: NSEvent.ModifierFlags = [],
                     in rig: Rig) throws -> NSEvent {
        try XCTUnwrap(NSEvent.keyEvent(with: type, location: .zero, modifierFlags: flags, timestamp: 0,
                                       windowNumber: rig.window.windowNumber, context: nil, characters: characters,
                                       charactersIgnoringModifiers: characters, isARepeat: false, keyCode: code))
    }

    func testTheCoreFlowThroughSendEventOnARealWindow() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        let target = MenuTarget(rig.layout)
        let menu = MainMenu.make(target: target)

        // ⌘; is a key equivalent: the menu takes it, the terminal stand-in's performKeyEquivalent did not.
        XCTAssertFalse(rig.terminal.performKeyEquivalent(with: try key(.keyDown, 41, ";", flags: .command, in: rig)))
        XCTAssertTrue(menu.performKeyEquivalent(with: try key(.keyDown, 41, ";", flags: .command, in: rig)))
        XCTAssertTrue(rig.layout.sidebar.listHasKeyboard)
        XCTAssertTrue(rig.window.firstResponder === rig.list)

        rig.window.sendEvent(try key(.keyDown, 125, "\u{F701}", in: rig))   // ↓
        rig.window.sendEvent(try key(.keyDown, 0, "a", in: rig))
        XCTAssertTrue(rig.terminal.keyCodes.isEmpty, "nothing reached the pane")

        rig.window.sendEvent(try key(.keyDown, escapeKey, "\u{1B}", in: rig))
        XCTAssertFalse(rig.layout.sidebar.listHasKeyboard)
        XCTAssertTrue(rig.window.firstResponder === rig.terminal, "Esc restored the keyboard")
        XCTAssertTrue(rig.terminal.keyCodes.isEmpty)
    }

    func testAnEscapeThroughSendEventWithTheListNotEngagedStillReachesTheWindowsCancelOperation() throws {
        let rig = try makeRig(state: SidebarState(isOpen: true, isPinned: true))
        // A pane that does not handle Esc itself passes it up the chain, as a text view does.
        let plain = NSTextView(frame: NSRect(x: 20, y: 80, width: 300, height: 40))
        rig.terminal.superview?.addSubview(plain)
        XCTAssertTrue(rig.window.makeFirstResponder(plain))
        let id = try cardJustLeftWithEscape(at: Date())

        rig.window.sendEvent(try key(.keyDown, escapeKey, "\u{1B}", in: rig))

        XCTAssertTrue(ApprovalStore.shared.isCollapsed(id), "the second Esc collapsed the card: it reached NostromoWindow.cancelOperation")
    }
}
