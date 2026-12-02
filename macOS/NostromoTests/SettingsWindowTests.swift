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
    }

    func testCreatingThePanelShowsNothing() {
        XCTAssertFalse(SettingsWindowController.shared.panel.isVisible)
    }

    func testTheOnlySectionIsKeyboard() {
        XCTAssertEqual(SettingsWindowController.makeSections().map(\.label), ["Keyboard"])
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
