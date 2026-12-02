import XCTest
import AppKit

// Settings slice: View ▸ Show Sidebar carries whatever shortcut the person chose, or none.

@MainActor
final class SidebarMenuShortcutTests: XCTestCase {

    private typealias T = ShortcutTestSupport

    private func mask(_ item: NSMenuItem) -> NSEvent.ModifierFlags {
        item.keyEquivalentModifierMask.intersection(.deviceIndependentFlagsMask)
    }

    func testAppliedShortcutBecomesTheShowSidebarKeyEquivalent() throws {
        let menu = MainMenu.make(target: nil)
        let item = try XCTUnwrap(T.showSidebarItem(in: menu))
        let chosen = T.shortcut("k", [.control, .command])

        SidebarMenu.applyShortcut(chosen, to: menu)

        XCTAssertEqual(item.keyEquivalent.lowercased(), "k")
        XCTAssertEqual(mask(item), [.control, .command])
    }

    func testNoShortcutClearsTheKeyEquivalentAndModifiers() throws {
        let menu = MainMenu.make(target: nil)
        let item = try XCTUnwrap(T.showSidebarItem(in: menu))

        SidebarMenu.applyShortcut(nil, to: menu)

        XCTAssertEqual(item.keyEquivalent, "")
        XCTAssertTrue(mask(item).isEmpty)
    }

    func testTheTitleIsTheSameWhateverShortcutIsApplied() throws {
        let menu = MainMenu.make(target: nil)
        let item = try XCTUnwrap(T.showSidebarItem(in: menu))

        SidebarMenu.applyShortcut(T.shortcut("k", [.control, .command]), to: menu)
        XCTAssertEqual(item.title, SidebarMenu.showSidebarTitle)
        SidebarMenu.applyShortcut(nil, to: menu)
        XCTAssertEqual(item.title, SidebarMenu.showSidebarTitle)
    }

    func testApplyingTheDefaultAfterClearingPutsCommandSemicolonBack() throws {
        let menu = MainMenu.make(target: nil)
        let item = try XCTUnwrap(T.showSidebarItem(in: menu))

        SidebarMenu.applyShortcut(nil, to: menu)
        SidebarMenu.applyShortcut(KeyShortcut.showSidebarDefault, to: menu)

        XCTAssertEqual(item.keyEquivalent, ";")
        XCTAssertEqual(mask(item), [.command])
    }

    func testApplyingAShortcutLeavesPinSidebarAlone() throws {
        let menu = MainMenu.make(target: nil)
        let pin = try XCTUnwrap(T.item(identifiedBy: SidebarMenu.pinSidebarIdentifier, in: menu))

        SidebarMenu.applyShortcut(T.shortcut("k", [.control, .command]), to: menu)

        XCTAssertEqual(pin.keyEquivalent, "")
    }
}
