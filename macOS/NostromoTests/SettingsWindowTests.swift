import XCTest
import AppKit

// Settings slice: the Settings window and its Keyboard section. A person records a shortcut for Show
// Sidebar; the window refuses what the menu or macOS already owns, says why, and keeps what was there.

@MainActor
final class SettingsPanelTests: XCTestCase {

    func testSettingsIsAFloatingPanelThatCanTakeKeysButNeverBecomesTheMainWindow() {
        let panel = SettingsWindowController.shared.panel
        XCTAssertFalse(panel is NostromoWindow, "Settings is not a Nostromo main window")
        XCTAssertTrue(panel.canBecomeKey)
        XCTAssertFalse(panel.canBecomeMain)
        XCTAssertFalse(panel.hidesOnDeactivate)
        XCTAssertTrue(panel.collectionBehavior.contains(.fullScreenAuxiliary))
        XCTAssertTrue(panel.collectionBehavior.contains(.moveToActiveSpace),
                      "an existing panel comes to the Space the operator is in")
    }

    func testCreatingThePanelShowsNothing() {
        XCTAssertFalse(SettingsWindowController.shared.panel.isVisible)
    }

    func testTheSectionsAreKeyboardThenAppearance() {
        XCTAssertEqual(SettingsWindowController.makeSections().map(\.label), ["Keyboard", "Appearance", "Daemon", "Devices"])
    }
}

@MainActor
final class KeyboardSettingsTests: XCTestCase {

    private typealias T = ShortcutTestSupport

    private let suite = "nostromo.tests.keyboard-settings"
    private let storageKey = "nostromo.settings.showSidebarShortcut"
    private var defaults: UserDefaults!
    private var settings: ShortcutSettings!
    private var menu: NSMenu!
    private var vc: KeyboardSettingsViewController!
    private var confirmations: [KeyShortcut] = []
    private var terminalWarningAnswer = false

    override func setUp() {
        super.setUp()
        defaults = T.makeDefaults(suite)
        settings = ShortcutSettings(defaults: defaults)
        menu = MainMenu.make(target: nil)
        confirmations = []
        terminalWarningAnswer = false
        vc = KeyboardSettingsViewController(
            settings: settings,
            mainMenu: { [unowned self] in self.menu },
            confirmTerminalWarning: { [unowned self] shortcut, answer in
                self.confirmations.append(shortcut)
                answer(self.terminalWarningAnswer)
            })
        vc.loadViewIfNeeded()
    }

    override func tearDown() {
        vc.recorder.cancelRecording()
        vc = nil
        menu = nil
        settings = nil
        T.drop(defaults, suite)
        defaults = nil
        super.tearDown()
    }

    /// Press `key` while the recorder is recording, the way the window's key handling delivers it.
    @discardableResult
    private func record(_ key: String, _ flags: NSEvent.ModifierFlags, code: UInt16, produced: String? = nil) -> Bool {
        vc.recorder.beginRecording()
        XCTAssertTrue(vc.recorder.isRecording)
        let handled = vc.recorder.performKeyEquivalent(with: T.key(key, flags, code: code, produced: produced))
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        return handled
    }

    private func applyToMenu() {
        SidebarMenu.applyShortcut(settings.showSidebar, to: menu)
    }

    private var showSidebarItem: NSMenuItem { T.showSidebarItem(in: menu)! }

    // MARK: Refused

    func testPressingAShortcutTheMenuOwnsIsCapturedNotPerformedAndRefusedByName() {
        let handled = record("n", [.command], code: T.Code.n)

        XCTAssertTrue(handled, "the recorder swallows the key; it must not reach the menu and run New Focus")
        XCTAssertEqual(settings.showSidebar, KeyShortcut.showSidebarDefault, "nothing was changed")
        XCTAssertNil(defaults.object(forKey: storageKey), "nothing was stored")
        XCTAssertTrue(vc.messageLabel.stringValue.contains("File \u{25B8} New Focus\u{2026}"), vc.messageLabel.stringValue)
    }

    func testAReservedShortcutIsRefusedAndNothingIsStored() {
        let handled = record(" ", [.command], code: T.Code.space)

        XCTAssertTrue(handled)
        XCTAssertNil(defaults.object(forKey: storageKey))
        XCTAssertFalse(vc.messageLabel.stringValue.isEmpty, "a refusal always says why")
        XCTAssertFalse(vc.messageLabel.stringValue.hasPrefix("Show Sidebar is now "))
    }

    // MARK: Accepted

    func testAnAcceptableShortcutIsStoredAnnouncedAndReachesTheMenu() {
        let handled = record("k", [.control, .command], code: T.Code.k)

        let chosen = T.shortcut("k", [.control, .command])
        XCTAssertTrue(handled)
        XCTAssertEqual(settings.showSidebar, chosen)
        XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, chosen, "it is persisted")
        XCTAssertTrue(vc.messageLabel.stringValue.hasPrefix("Show Sidebar is now "), vc.messageLabel.stringValue)
        XCTAssertTrue(vc.messageLabel.stringValue.contains(chosen.displayString), vc.messageLabel.stringValue)

        applyToMenu()
        XCTAssertEqual(showSidebarItem.keyEquivalent.lowercased(), "k")
        XCTAssertEqual(showSidebarItem.keyEquivalentModifierMask.intersection(.deviceIndependentFlagsMask), [.control, .command])
        XCTAssertTrue(confirmations.isEmpty, "a command shortcut needs no terminal warning")
    }

    // MARK: Cancel

    func testEscapeCancelsRecordingAndStoresNothing() {
        vc.recorder.beginRecording()
        _ = vc.recorder.performKeyEquivalent(with: T.key("\u{1b}", [], code: T.Code.escape))

        XCTAssertFalse(vc.recorder.isRecording)
        XCTAssertEqual(settings.showSidebar, KeyShortcut.showSidebarDefault)
        XCTAssertNil(defaults.object(forKey: storageKey))
    }

    func testCancellingRecordingLeavesTheCurrentShortcutInPlace() {
        vc.recorder.beginRecording()
        vc.recorder.cancelRecording()

        XCTAssertFalse(vc.recorder.isRecording)
        XCTAssertEqual(settings.showSidebar, KeyShortcut.showSidebarDefault)
    }

    // MARK: Clear and Restore Default

    func testClearRemovesTheShortcutAndTheMenuItemLosesItsKeyEquivalent() {
        vc.clearButton.performClick(nil)

        XCTAssertNil(settings.showSidebar)
        XCTAssertNil(ShortcutSettings(defaults: defaults).showSidebar)
        applyToMenu()
        XCTAssertEqual(showSidebarItem.keyEquivalent, "")
        XCTAssertEqual(showSidebarItem.title, SidebarMenu.showSidebarTitle)
    }

    func testRestoreDefaultBringsBackCommandSemicolon() {
        record("k", [.control, .command], code: T.Code.k)
        vc.clearButton.performClick(nil)
        XCTAssertNil(settings.showSidebar)

        vc.restoreButton.performClick(nil)

        XCTAssertEqual(settings.showSidebar, KeyShortcut.showSidebarDefault)
        applyToMenu()
        XCTAssertEqual(showSidebarItem.keyEquivalent, ";")
        XCTAssertEqual(showSidebarItem.keyEquivalentModifierMask.intersection(.deviceIndependentFlagsMask), [.command])
    }

    // MARK: Terminal warning

    func testAControlOnlyShortcutIsStoredWhenThePersonConfirmsTheTerminalWarning() {
        terminalWarningAnswer = true

        let handled = record("a", [.control], code: T.Code.a, produced: "\u{01}")

        XCTAssertTrue(handled)
        XCTAssertEqual(confirmations, [T.shortcut("a", [.control])], "the person is asked once, about this shortcut")
        XCTAssertEqual(settings.showSidebar, T.shortcut("a", [.control]))
    }

    func testAControlOnlyShortcutIsNotStoredWhenThePersonDeclinesTheTerminalWarning() {
        terminalWarningAnswer = false

        let handled = record("a", [.control], code: T.Code.a, produced: "\u{01}")

        XCTAssertTrue(handled)
        XCTAssertEqual(confirmations, [T.shortcut("a", [.control])])
        XCTAssertEqual(settings.showSidebar, KeyShortcut.showSidebarDefault, "declining keeps what was there")
        XCTAssertNil(defaults.object(forKey: storageKey))
    }
}

// MARK: - Recorder: keyboard start and focus ring

@MainActor
final class ShortcutRecorderKeyboardTests: XCTestCase {

    private typealias T = ShortcutTestSupport

    func testSpaceStartsRecordingWhenIdle() {
        let recorder = ShortcutRecorderView()
        recorder.keyDown(with: T.key(" ", [], code: T.Code.space))
        XCTAssertTrue(recorder.isRecording)
    }

    func testReturnStartsRecordingWhenIdle() {
        let recorder = ShortcutRecorderView()
        recorder.keyDown(with: T.key("\r", [], code: T.Code.returnKey))
        XCTAssertTrue(recorder.isRecording)
    }

    func testAnyOtherKeyWhenIdleDoesNotStartOrRecord() {
        let recorder = ShortcutRecorderView()
        var captured: [KeyShortcut] = []
        recorder.onCapture = { captured.append($0) }
        recorder.keyDown(with: T.key("k", [.command], code: T.Code.k))
        recorder.keyDown(with: T.key("a", [], code: T.Code.a))
        XCTAssertFalse(recorder.isRecording)
        XCTAssertTrue(captured.isEmpty)
    }

    func testTheRecorderDrawsTheStandardFocusRing() {
        let recorder = ShortcutRecorderView()
        XCTAssertEqual(recorder.focusRingType, .exterior)
        XCTAssertEqual(recorder.focusRingMaskBounds, recorder.bounds)
        XCTAssertTrue(recorder.acceptsFirstResponder)
    }
}

// MARK: - Panel: placement, stale recording, Esc

@MainActor
final class SettingsPanelBehaviourTests: XCTestCase {

    private typealias T = ShortcutTestSupport

    private var controller: SettingsWindowController { .shared }
    private var panel: SettingsPanel { controller.panel }

    override func setUp() {
        super.setUp()
        panel.close()
    }

    override func tearDown() {
        panel.close()
        super.tearDown()
    }

    private var screenFrame: NSRect { (NSScreen.main ?? NSScreen.screens[0]).visibleFrame }

    private func centre(of frame: NSRect, in visible: NSRect) -> NSPoint {
        NSPoint(x: visible.midX - frame.width / 2, y: visible.midY - frame.height / 2)
    }

    // MARK: Placement

    func testFirstShowCentresThePanelOnTheTargetScreen() {
        controller.show(in: screenFrame)
        XCTAssertTrue(panel.isVisible)
        XCTAssertEqual(panel.frame.origin, centre(of: panel.frame, in: screenFrame))
    }

    func testShowAfterCloseCentresAgain() {
        controller.show(in: screenFrame)
        panel.setFrameOrigin(NSPoint(x: screenFrame.minX + 3, y: screenFrame.minY + 3))
        panel.close()
        controller.show(in: screenFrame)
        XCTAssertEqual(panel.frame.origin, centre(of: panel.frame, in: screenFrame))
    }

    func testASecondShowOnTheSameScreenLeavesAPlacedPanelWhereItIs() {
        controller.show(in: screenFrame)
        let placed = NSPoint(x: screenFrame.minX + 40, y: screenFrame.minY + 60)
        panel.setFrameOrigin(placed)
        controller.show(in: panel.screen?.visibleFrame ?? screenFrame)
        XCTAssertEqual(panel.frame.origin, placed)
        XCTAssertTrue(panel.isVisible)
    }

    // The placement rule is tested on the pure function: a real window cannot be put on a screen that
    // does not exist, and a one-display machine cannot show the "other screen" case.

    func testPlacementCentresAVisiblePanelOnAnotherScreen() {
        let a = NSRect(x: 0, y: 0, width: 1000, height: 800)
        let b = NSRect(x: 1200, y: 100, width: 600, height: 400)
        let origin = SettingsWindowController.placement(
            isVisible: true, currentScreenFrame: a, target: b, panelSize: NSSize(width: 100, height: 60))
        XCTAssertEqual(origin, NSPoint(x: 1450, y: 270))
    }

    func testPlacementLeavesAVisiblePanelOnTheTargetScreenAlone() {
        let a = NSRect(x: 0, y: 0, width: 1000, height: 800)
        XCTAssertNil(SettingsWindowController.placement(
            isVisible: true, currentScreenFrame: a, target: a, panelSize: NSSize(width: 100, height: 60)))
    }

    func testPlacementCentresAHiddenPanel() {
        let a = NSRect(x: 0, y: 0, width: 1000, height: 800)
        let origin = SettingsWindowController.placement(
            isVisible: false, currentScreenFrame: a, target: a, panelSize: NSSize(width: 100, height: 60))
        XCTAssertEqual(origin, NSPoint(x: 450, y: 370))
    }

    func testPlacementWithNoTargetDoesNothing() {
        XCTAssertNil(SettingsWindowController.placement(
            isVisible: false, currentScreenFrame: nil, target: nil, panelSize: NSSize(width: 100, height: 60)))
    }

    // MARK: Stale recording

    private func startRecording() {
        controller.show(in: screenFrame)
        panel.keyboardRecorder?.beginRecording()
        XCTAssertEqual(panel.keyboardRecorder?.isRecording, true)
    }

    func testClosingThePanelCancelsRecording() {
        startRecording()
        panel.close()
        XCTAssertEqual(panel.keyboardRecorder?.isRecording, false)
    }

    func testThePanelLosingKeyCancelsRecording() {
        startRecording()
        panel.resignKey()
        XCTAssertEqual(panel.keyboardRecorder?.isRecording, false)
    }

    func testClickingEmptySpaceInThePanelCancelsRecording() throws {
        startRecording()
        let content = try XCTUnwrap(panel.contentView)
        content.layoutSubtreeIfNeeded()
        let point = content.convert(NSPoint(x: content.bounds.maxX - 5, y: 5), to: nil)
        let click = try XCTUnwrap(NSEvent.mouseEvent(
            with: .leftMouseDown, location: point, modifierFlags: [], timestamp: 0,
            windowNumber: panel.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
        panel.sendEvent(click)
        XCTAssertEqual(panel.keyboardRecorder?.isRecording, false)
    }

    // MARK: Esc

    func testEscapeWhileIdleClosesThePanel() {
        controller.show(in: screenFrame)
        panel.keyDown(with: T.key("\u{1b}", [], code: T.Code.escape))
        XCTAssertFalse(panel.isVisible)
    }

    func testEscapeWhileRecordingCancelsRecordingAndKeepsThePanelOpen() {
        startRecording()
        panel.cancelOperation(nil)
        XCTAssertEqual(panel.keyboardRecorder?.isRecording, false)
        XCTAssertTrue(panel.isVisible)
    }
}
