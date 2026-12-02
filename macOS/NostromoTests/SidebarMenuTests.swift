import XCTest
import AppKit

// View > Show Sidebar (⌘;) and Pin Sidebar (a checkmark item, no shortcut), and when they are enabled.

final class SidebarMenuTests: XCTestCase {

    private func allItems(_ menu: NSMenu) -> [NSMenuItem] {
        menu.items.flatMap { item -> [NSMenuItem] in
            [item] + (item.submenu.map(allItems) ?? [])
        }
    }

    private func item(titled title: String) -> NSMenuItem? {
        allItems(MainMenu.make(target: nil)).first { $0.title == title }
    }

    private func makeLayout() -> MainLayout {
        let name = "SidebarMenuTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name)!
        addTeardownBlock { defaults.removePersistentDomain(forName: name) }
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("SidebarMenuTests-\(UUID().uuidString)")
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let env = SidebarController.Environment(defaults: defaults, reduceMotion: { true },
                                                reduceTransparency: { false }, increaseContrast: { false })
        return MainLayout(windowIndex: 0, displayUUID: "menu-\(UUID().uuidString)",
                          focusStore: FocusStore(storageURL: dir.appendingPathComponent("focuses.json")),
                          sidebarEnvironment: env)
    }

    func testShowSidebarIsInTheMenuWithCommandSemicolon() throws {
        let show = try XCTUnwrap(item(titled: "Show Sidebar"))
        XCTAssertEqual(show.keyEquivalent, ";")
        XCTAssertEqual(show.keyEquivalentModifierMask.intersection(.deviceIndependentFlagsMask), [.command])
    }

    func testPinSidebarIsInTheMenuWithNoShortcut() throws {
        let pin = try XCTUnwrap(item(titled: "Pin Sidebar"))
        XCTAssertEqual(pin.keyEquivalent, "")
    }

    func testBothItemsLiveInTheViewMenu() throws {
        let menu = MainMenu.make(target: nil)
        let view = try XCTUnwrap(menu.items.first { $0.submenu?.items.contains { $0.title == "Show My PRs" } == true }?.submenu)
        XCTAssertTrue(view.items.contains { $0.title == "Show Sidebar" })
        XCTAssertTrue(view.items.contains { $0.title == "Pin Sidebar" })
    }

    func testBothItemsAreDisabledWithoutAMainWindow() throws {
        for title in ["Show Sidebar", "Pin Sidebar"] {
            let i = try XCTUnwrap(item(titled: title))
            XCTAssertFalse(SidebarMenu.validate(i, layout: nil), title)
        }
    }

    func testBothItemsAreEnabledWithAMainWindow() throws {
        let layout = makeLayout()
        for title in ["Show Sidebar", "Pin Sidebar"] {
            let i = try XCTUnwrap(item(titled: title))
            XCTAssertTrue(SidebarMenu.validate(i, layout: layout), title)
        }
    }

    func testPinSidebarIsCheckedExactlyWhileThePanelIsPinned() throws {
        let layout = makeLayout()
        let pin = try XCTUnwrap(item(titled: "Pin Sidebar"))
        _ = SidebarMenu.validate(pin, layout: layout)
        XCTAssertEqual(pin.state, .on, "a fresh display is pinned")
        layout.sidebar.togglePin()
        _ = SidebarMenu.validate(pin, layout: layout)
        XCTAssertEqual(pin.state, .off)
        layout.sidebar.togglePin()
        _ = SidebarMenu.validate(pin, layout: layout)
        XCTAssertEqual(pin.state, .on)
    }

    func testPinSidebarIsUncheckedWithNoWindow() throws {
        let pin = try XCTUnwrap(item(titled: "Pin Sidebar"))
        pin.state = .on
        _ = SidebarMenu.validate(pin, layout: nil)
        XCTAssertEqual(pin.state, .off)
    }
}
