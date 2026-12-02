import XCTest
import AppKit

// Settings slice: which shortcuts a person may give Show Sidebar. The rules are judged against the real
// main menu, so a shortcut some other item already owns is refused by name.

@MainActor
final class ShortcutRulesTests: XCTestCase {

    private typealias T = ShortcutTestSupport

    private var menu: NSMenu!

    override func setUp() {
        super.setUp()
        menu = MainMenu.make(target: nil)
    }

    private func verdict(_ key: String, _ flags: NSEvent.ModifierFlags = [], excluding: NSMenuItem? = nil) -> ShortcutVerdict {
        ShortcutRules.validate(T.shortcut(key, flags), mainMenu: menu, excluding: excluding)
    }

    private func assertReserved(_ v: ShortcutVerdict, _ message: String, file: StaticString = #filePath, line: UInt = #line) {
        if case .refusedReserved(let name) = v {
            XCTAssertFalse(name.isEmpty, "a reserved refusal names what owns the shortcut: \(message)", file: file, line: line)
        } else {
            XCTFail("\(message): expected refusedReserved, got \(v)", file: file, line: line)
        }
    }

    // MARK: Refused

    func testAKeyWithNoModifierIsRefused() {
        XCTAssertEqual(verdict("a"), .refusedNoModifier)
    }

    func testShiftOrOptionAloneIsRefusedBecauseItWouldTypeACharacter() {
        XCTAssertEqual(verdict("a", [.shift]), .refusedTypesCharacter)
        XCTAssertEqual(verdict("a", [.option]), .refusedTypesCharacter)
        XCTAssertEqual(verdict("a", [.shift, .option]), .refusedTypesCharacter)
    }

    func testShortcutsThatBelongToMacOSAreRefusedAsReserved() {
        assertReserved(verdict(" ", [.command]), "command-space (Spotlight)")
        assertReserved(verdict("4", [.shift, .command]), "shift-command-4 (screenshot)")
        assertReserved(verdict(T.functionKey(NSRightArrowFunctionKey), [.control]), "control-right-arrow (Spaces)")
        assertReserved(verdict("\t", [.command]), "command-tab")
        assertReserved(verdict("\r", [.command]), "command-return")
        assertReserved(verdict("h", [.command]), "command-H (Hide)")
        assertReserved(verdict("m", [.command]), "command-M (Minimize)")
    }

    func testTheScreenshotShortcutsAreRefusedAsRecordedFromARealEvent() throws {
        for (shifted, code, base) in [("#", UInt16(20), "3"), ("$", UInt16(21), "4"), ("%", UInt16(23), "5")] {
            let s = try XCTUnwrap(KeyShortcut(event: T.key(shifted, [.shift, .command], code: code)))
            XCTAssertEqual(s.key, base)
            assertReserved(ShortcutRules.validate(s, mainMenu: menu, excluding: nil), "shift-command-\(base)")
        }
    }

    func testEscapeReturnTabAndDeleteAreReservedWhateverTheModifiers() {
        for key in ["\u{1b}", "\r", "\u{3}", "\t", "\u{7f}"] {
            assertReserved(verdict(key, [.control, .command]), "key \(key.unicodeScalars.map { $0.value })")
        }
    }

    func testAShortcutAnotherMenuItemOwnsIsRefusedNamingThatItem() {
        XCTAssertEqual(verdict("n", [.command]), .refusedMenuConflict("File \u{25B8} New Focus\u{2026}"))
        XCTAssertEqual(verdict("n", [.command, .shift]), .refusedMenuConflict("File \u{25B8} Resume Conversation\u{2026}"))
        XCTAssertEqual(verdict("q", [.command]), .refusedMenuConflict("Nostromo \u{25B8} Quit Nostromo"))
        XCTAssertEqual(verdict(",", [.command]), .refusedMenuConflict("Nostromo \u{25B8} Settings\u{2026}"))
    }

    func testTheShortcutShowSidebarAlreadyHasConflictsWithItselfUnlessItIsExcluded() throws {
        let show = try XCTUnwrap(T.showSidebarItem(in: menu))
        XCTAssertEqual(verdict(";", [.command], excluding: show), .accepted,
                       "re-recording the current shortcut is not a conflict with itself")
        guard case .refusedMenuConflict(let path) = verdict(";", [.command]) else {
            return XCTFail("without excluding the item, its own shortcut is taken")
        }
        XCTAssertTrue(path.hasSuffix("Show Sidebar"), path)
    }

    // MARK: Allowed

    func testControlWithoutCommandIsAllowedButNeedsTheTerminalWarning() {
        XCTAssertEqual(verdict("a", [.control]), .needsTerminalWarning)
    }

    func testAnUnclaimedShortcutWithCommandIsAccepted() {
        XCTAssertEqual(verdict("a", [.control, .command]), .accepted)
        XCTAssertEqual(verdict("s", [.option, .command]), .accepted)
    }
}
