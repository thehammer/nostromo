import XCTest
import AppKit

// The catalogue lists shortcuts handled in code rather than by a menu item. These tests keep it honest:
// every entry is complete, none clashes silently with another or with the live menu, and the app's own menu
// refuses to hand out the key the Help menu uses.

@MainActor
final class ShortcutCatalogTests: XCTestCase {

    private typealias F = ShortcutListFixtures
    private typealias T = ShortcutTestSupport

    func testNoCatalogueEntryClashesWithAnotherOrWithTheLiveMenuUnlessItDeclaresIt() {
        let found = ShortcutList.undeclaredConflicts(mainMenu: MainMenu.make(target: nil))
        XCTAssertTrue(found.isEmpty, "Undeclared shortcut conflicts (change a key, or declare `shadows:` on the entry):\n"
                      + found.joined(separator: "\n"))
    }

    func testEveryEntryHasADescriptionAContextAndSourceFiles() {
        for entry in ShortcutCatalog.entries {
            let who = "\(entry.context): \(entry.detail) [\(entry.keys.displayString)]"
            XCTAssertFalse(entry.detail.trimmingCharacters(in: .whitespaces).isEmpty, "detail: \(who)")
            XCTAssertFalse(entry.context.trimmingCharacters(in: .whitespaces).isEmpty, "context: \(who)")
            XCTAssertFalse(entry.sources.isEmpty, "sources: \(who)")
            XCTAssertTrue(entry.sources.allSatisfy { !$0.isEmpty }, "a blank source name: \(who)")
        }
        XCTAssertFalse(ShortcutCatalog.entries.isEmpty)
    }

    func testEveryEntryRendersVisibleAndSpokenKeys() {
        for entry in ShortcutCatalog.entries {
            let who = "\(entry.context): \(entry.detail)"
            XCTAssertFalse(entry.keys.displayString.isEmpty, "display: \(who)")
            XCTAssertFalse(entry.keys.spokenString.isEmpty, "spoken: \(who)")
        }
    }

    func testNoTwoEntriesInOneContextShareKeys() {
        var seen: [String: String] = [:]
        for entry in ShortcutCatalog.entries {
            let id = "\(entry.context)|\(entry.keys.key)|\(entry.keys.modifiers)"
            if let other = seen[id] {
                XCTFail("\(entry.context): \(entry.keys.displayString) is both \"\(other)\" and \"\(entry.detail)\"")
            }
            seen[id] = entry.detail
        }
    }

    func testCommandZForFredsArchiveUndoIsListedOnceAndDeclaresThatItShadowsUndo() {
        let found = ShortcutCatalog.entries.filter {
            $0.keys.key == "z" && $0.keys.modifiers == NSEvent.ModifierFlags.command.rawValue
        }
        XCTAssertEqual(found.count, 1, "expected exactly one command-Z entry")
        XCTAssertEqual(found.first?.sources.contains("FredSurfaceView.swift"), true)
        XCTAssertEqual(found.first?.shadows, "Undo")
    }

    // MARK: The checker itself

    private func fixtureMenu() -> NSMenu {
        F.mainMenu([F.top(F.menu("File", [F.item("Reload", "r", .command), F.item("Open", "o", .command)]))])
    }

    func testUndeclaredConflictsFlagsTwoEntriesInOneContextWithTheSameKeys() {
        let found = ShortcutList.undeclaredConflicts(mainMenu: fixtureMenu(), catalogue: [
            F.entry("In the box", "j", .command, "Jump"),
            F.entry("In the box", "j", .command, "Join"),
        ])
        XCTAssertEqual(found.count, 1)
        XCTAssertTrue(found.first?.contains("Jump") == true && found.first?.contains("Join") == true)
    }

    func testUndeclaredConflictsFlagsAnEntryThatClashesWithAMenuItem() {
        let found = ShortcutList.undeclaredConflicts(mainMenu: fixtureMenu(), catalogue: [
            F.entry("In the box", "r", .command, "Rewind"),
        ])
        XCTAssertEqual(found.count, 1)
        XCTAssertTrue(found.first?.contains("Reload") == true)
    }

    func testUndeclaredConflictsFlagsTwoMenuItemsWithTheSameKeys() {
        let menu = F.mainMenu([F.top(F.menu("File", [F.item("One", "j", .command), F.item("Two", "j", .command)]))])
        XCTAssertEqual(ShortcutList.undeclaredConflicts(mainMenu: menu, catalogue: []).count, 1)
    }

    func testUndeclaredConflictsAcceptsAMenuClashDeclaredViaShadows() {
        let found = ShortcutList.undeclaredConflicts(mainMenu: fixtureMenu(), catalogue: [
            F.entry("In the box", "r", .command, "Rewind", shadows: "Reload"),
        ])
        XCTAssertEqual(found, [])
    }

    func testUndeclaredConflictsAcceptsTheSameKeysInDifferentContextsAndDifferentKeys() {
        let found = ShortcutList.undeclaredConflicts(mainMenu: fixtureMenu(), catalogue: [
            F.entry("In the box", "j", .command, "Jump"),
            F.entry("In the bag", "j", .command, "Join"),
            F.entry("In the bag", "j", [.command, .shift], "Join all"),
        ])
        XCTAssertEqual(found, [])
    }

    func testShadowsNamingAnotherItemDoesNotExcuseTheClash() {
        let found = ShortcutList.undeclaredConflicts(mainMenu: fixtureMenu(), catalogue: [
            F.entry("In the box", "r", .command, "Rewind", shadows: "Open"),
        ])
        XCTAssertEqual(found.count, 1)
    }

    // MARK: Command-H belongs to Help

    /// Protection 1: the reserved table names ⌘H (Hide), so it is refused even with no menu to conflict with.
    func testCommandHIsRefusedByTheReservedTableAlone() {
        let verdict = ShortcutRules.validate(T.shortcut("h", [.command]), mainMenu: nil, excluding: nil)
        guard case .refusedReserved = verdict else { return XCTFail("command-H must be refused as reserved, got \(verdict)") }
    }

    /// Protection 2: the live-menu conflict check finds Help ▸ Keyboard Shortcuts… on ⌘H, whatever the reserved table says.
    func testCommandHIsFoundByTheLiveMenuConflictCheckAlone() {
        let owner = ShortcutRules.conflict(for: T.shortcut("h", [.command]), in: MainMenu.make(target: nil), path: nil, excluding: nil)
        XCTAssertEqual(owner, "Help \u{25B8} Keyboard Shortcuts\u{2026}")
    }
}
