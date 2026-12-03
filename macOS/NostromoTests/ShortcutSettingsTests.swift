import XCTest
import AppKit
import Combine

// Settings slice: the Show Sidebar shortcut a person chose survives a relaunch. Missing means the default
// (⌘;), "none" means they cleared it, anything unreadable falls back to the default.

@MainActor
final class ShortcutSettingsTests: XCTestCase {

    private typealias T = ShortcutTestSupport

    private let suite = "nostromo.tests.shortcut-settings"
    private let storageKey = "nostromo.settings.showSidebarShortcut"
    private var defaults: UserDefaults!
    private var cancellables: Set<AnyCancellable> = []

    override func setUp() {
        super.setUp()
        defaults = T.makeDefaults(suite)
    }

    override func tearDown() {
        cancellables = []
        T.drop(defaults, suite)
        defaults = nil
        super.tearDown()
    }

    func testWithNothingStoredTheShortcutIsTheDefault() {
        XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, KeyShortcut.showSidebarDefault)
    }

    func testAChosenShortcutIsReadBackByANewInstance() {
        let chosen = T.shortcut("k", [.control, .command])
        ShortcutSettings(defaults: defaults).set(chosen)

        let reopened = ShortcutSettings(defaults: defaults)
        XCTAssertEqual(reopened.showSidebar, chosen)
    }

    func testClearingStoresNoShortcutAndANewInstanceReadsNil() {
        let settings = ShortcutSettings(defaults: defaults)
        settings.set(T.shortcut("k", [.control, .command]))
        settings.clear()

        XCTAssertNil(settings.showSidebar)
        XCTAssertEqual(defaults.string(forKey: storageKey), "none")
        XCTAssertNil(ShortcutSettings(defaults: defaults).showSidebar)
    }

    func testRestoreDefaultBringsBackCommandSemicolonAndForgetsTheChoice() {
        let settings = ShortcutSettings(defaults: defaults)
        settings.set(T.shortcut("k", [.control, .command]))
        settings.restoreDefault()
        XCTAssertEqual(settings.showSidebar, KeyShortcut.showSidebarDefault)
        XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, KeyShortcut.showSidebarDefault)

        settings.clear()
        settings.restoreDefault()
        XCTAssertEqual(settings.showSidebar, KeyShortcut.showSidebarDefault, "restoring after clearing also brings it back")
    }

    func testUnreadableStoredValuesFallBackToTheDefault() {
        defaults.set("this is not a shortcut", forKey: storageKey)
        XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, KeyShortcut.showSidebarDefault)

        defaults.set(Data([0xFF, 0x00, 0x13]), forKey: storageKey)
        XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, KeyShortcut.showSidebarDefault)

        defaults.set(42, forKey: storageKey)
        XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, KeyShortcut.showSidebarDefault)
    }

    func testChangesArePublishedToSubscribers() {
        let settings = ShortcutSettings(defaults: defaults)
        var seen: [KeyShortcut?] = []
        settings.$showSidebar.dropFirst().sink { seen.append($0) }.store(in: &cancellables)

        let chosen = T.shortcut("k", [.control, .command])
        settings.set(chosen)
        settings.clear()
        settings.restoreDefault()

        XCTAssertEqual(seen, [chosen, nil, KeyShortcut.showSidebarDefault])
    }

    func testAValueStoredInTheOldShiftedSymbolFormLoadsInTheCanonicalForm() throws {
        let old = KeyShortcut(key: "$", modifiers: NSEvent.ModifierFlags([.command, .shift]).rawValue)
        defaults.set(try JSONEncoder().encode(old), forKey: storageKey)
        XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, T.shortcut("4", [.command, .shift]))
    }

    // MARK: ⌥⌘R belongs to Terminal ▸ Run Command…

    func testRunCommandsShortcutIsOptionCommandR() {
        XCTAssertEqual(KeyShortcut.runCommandShortcut, T.shortcut("r", [.command, .option]))
        XCTAssertEqual(KeyShortcut.runCommandShortcut.key, "r")
        XCTAssertEqual(KeyShortcut.runCommandShortcut.modifierFlags, [.command, .option])
    }

    func testAShowSidebarShortcutStoredAsOptionCommandRReadsBackAsTheDefault() {
        // Bindable before Run Command existed: a person may have chosen it. It must not shadow the menu item.
        ShortcutSettings(defaults: defaults).set(T.shortcut("r", [.command, .option]))

        XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, KeyShortcut.showSidebarDefault)
    }

    func testOptionCommandRStoredInAnotherOrderOrFormStillReadsBackAsTheDefault() throws {
        let stored = KeyShortcut(key: "r", modifiers: NSEvent.ModifierFlags([.option, .command]).rawValue)
        defaults.set(try JSONEncoder().encode(stored), forKey: storageKey)

        XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, KeyShortcut.showSidebarDefault)
    }

    func testOtherStoredShortcutsAreUnaffectedByTheRunCommandRule() {
        let others = [T.shortcut("r", [.command]), T.shortcut("r", [.command, .shift]), T.shortcut("r", [.control, .command]),
                      T.shortcut("t", [.command, .option]), T.shortcut("k", [.control, .command]),
                      T.shortcut("a", [.command, .option])]
        for chosen in others {
            ShortcutSettings(defaults: defaults).set(chosen)
            XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, chosen, "\(chosen)")
        }
    }

    func testClearedAndDefaultSettingsAreUnaffectedByTheRunCommandRule() {
        let settings = ShortcutSettings(defaults: defaults)
        settings.clear()
        XCTAssertNil(ShortcutSettings(defaults: defaults).showSidebar, "cleared stays cleared")
        settings.restoreDefault()
        XCTAssertEqual(ShortcutSettings(defaults: defaults).showSidebar, KeyShortcut.showSidebarDefault)
    }

    func testTheShortcutRulesRefuseOptionCommandRAsAConflictWithRunCommand() {
        let verdict = ShortcutRules.validate(KeyShortcut.runCommandShortcut, mainMenu: MainMenu.make(target: nil), excluding: nil)

        XCTAssertEqual(verdict, .refusedMenuConflict("Terminal \u{25B8} Run Command\u{2026}"))
    }
}
