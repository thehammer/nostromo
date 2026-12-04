import XCTest
import AppKit

// Keyboard Shortcuts sheet: what a person reads. The list is generated from the live main menu, so these tests
// pin how a menu item becomes a row (title, keys as macOS shows them, hidden/disabled handling), how the list
// is searched, how keys are spoken for VoiceOver, and how clashes are flagged.

/// Menu and row builders shared by the shortcut-list tests.
enum ShortcutListFixtures {

    static func item(_ title: String, _ key: String, _ mods: NSEvent.ModifierFlags = [],
                     enabled: Bool = true, hidden: Bool = false) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: Selector(("fixtureAction:")), keyEquivalent: key)
        item.keyEquivalentModifierMask = mods
        item.isEnabled = enabled
        item.isHidden = hidden
        return item
    }

    static func menu(_ title: String, _ items: [NSMenuItem]) -> NSMenu {
        let menu = NSMenu(title: title)
        menu.autoenablesItems = false
        items.forEach(menu.addItem)
        return menu
    }

    /// A top-level entry holding `submenu`. `title` is the bar item's title; the submenu keeps its own.
    static func top(_ submenu: NSMenu, title: String? = nil, hidden: Bool = false) -> NSMenuItem {
        let top = NSMenuItem(title: title ?? submenu.title, action: nil, keyEquivalent: "")
        top.submenu = submenu
        top.isHidden = hidden
        return top
    }

    static func mainMenu(_ tops: [NSMenuItem]) -> NSMenu {
        let main = NSMenu(title: "")
        main.autoenablesItems = false
        tops.forEach(main.addItem)
        return main
    }

    static func arrow(_ code: Int) -> String { String(UnicodeScalar(code)!) }

    /// An app menu with an empty title at index 0, a File menu exercising every key shape, and hidden menus.
    static func fixtureMenu() -> NSMenu {
        let cmd = NSEvent.ModifierFlags.command

        let appMenu = menu("", [item("Quit Fixture", "q", cmd)])

        let alternate = item("Refresh All", "r", [.command, .option])
        alternate.isAlternate = true

        let advanced = menu("Advanced", [item("Raw", "u", .control)])
        let export = menu("Export", [item("PDF", "p", [.command, .shift]), top(advanced, title: "Advanced")])

        let hiddenGroup = menu("Hidden Group", [item("Ghost Child", "j", cmd)])

        let file = menu("File", [
            item("Reload", "r", cmd),
            alternate,
            item("Hard Reload", "R", cmd),
            item("Everything", "\r", [.control, .option, .shift, .command]),
            item("Spotlight Like", " ", cmd),
            item("Dismiss", "\u{1b}", []),
            item("Next Tab", "\t", .control),
            item("Up", arrow(NSUpArrowFunctionKey), cmd),
            item("Left Spaces", arrow(NSLeftArrowFunctionKey), [.control, .option]),
            item("Semi", ";", cmd),
            item("Quote", "'", cmd),
            item("Zoom Back", "Z", cmd),
            item("No Key At All", ""),
            .separator(),
            item("Archive", "e", cmd, enabled: false),
            item("Secret", "y", cmd, hidden: true),
            top(export, title: "Export"),
            top(hiddenGroup, title: "Hidden Group", hidden: true),
        ])

        let ghost = menu("Ghosts", [item("Ghost", "g", cmd)])

        return mainMenu([top(appMenu, title: ""), top(file), top(ghost, hidden: true)])
    }

    static func rows(_ sections: [ShortcutSection]) -> [ShortcutRow] { sections.flatMap(\.rows) }

    static func row(_ title: String, in sections: [ShortcutSection]) -> ShortcutRow? {
        rows(sections).first { $0.title == title }
    }

    static func entry(_ context: String, _ key: String, _ mods: NSEvent.ModifierFlags = [], _ detail: String,
                      shadows: String? = nil) -> CatalogShortcut {
        CatalogShortcut(context: context, keys: KeyShortcut(key: key, modifiers: mods.rawValue), detail: detail,
                        sources: ["Fixture.swift"], shadows: shadows)
    }
}

/// An item whose key-equivalent mask AppKit would not let a plain `NSMenuItem` keep (the Fn / Globe flag the system sets on
/// its own items), held as given.
final class FnMenuItem: NSMenuItem {
    private var storedMask: NSEvent.ModifierFlags = []
    override var keyEquivalentModifierMask: NSEvent.ModifierFlags {
        get { storedMask }
        set { storedMask = newValue }
    }
}

extension ShortcutListFixtures {
    static func fnItem(_ title: String, _ key: String, _ mods: NSEvent.ModifierFlags = []) -> NSMenuItem {
        let item = FnMenuItem(title: title, action: Selector(("fixtureAction:")), keyEquivalent: key)
        item.keyEquivalentModifierMask = mods.union(.function)
        return item
    }
}

@MainActor
final class ShortcutListTests: XCTestCase {

    private typealias F = ShortcutListFixtures
    private typealias T = ShortcutTestSupport

    // MARK: Menu extraction (fixture menu)

    func testTheTopLevelMenuWithAnEmptyTitleAtIndexZeroIsCalledNostromo() {
        let sections = ShortcutList.menuSections(from: F.fixtureMenu())
        XCTAssertEqual(sections.first?.title, "Nostromo")
        XCTAssertEqual(sections.first?.rows.map(\.title), ["Quit Fixture"])
        XCTAssertEqual(sections.map(\.title), ["Nostromo", "File"], "menus appear in menu order; the hidden one is absent")
    }

    func testKeysAreRenderedTheWayMacOSMenusShowThem() throws {
        let sections = ShortcutList.menuSections(from: F.fixtureMenu())
        let expected: [(String, String)] = [
            ("Quit Fixture", "⌘Q"),
            ("Reload", "⌘R"),
            ("Refresh All", "⌥⌘R"),
            ("Hard Reload", "⇧⌘R"),
            ("Everything", "⌃⌥⇧⌘Return"),
            ("Spotlight Like", "⌘Space"),
            ("Dismiss", "Esc"),
            ("Next Tab", "⌃Tab"),
            ("Up", "⌘↑"),
            ("Left Spaces", "⌃⌥←"),
            ("Semi", "⌘;"),
            ("Quote", "⌘'"),
            ("Zoom Back", "⇧⌘Z"),
        ]
        for (title, display) in expected {
            let row = try XCTUnwrap(F.row(title, in: sections), "\(title) is listed")
            XCTAssertEqual(row.display, display, title)
        }
    }

    func testAnUppercaseKeyEquivalentReadsAsShiftEvenWithoutShiftInTheMask() throws {
        let menu = F.mainMenu([F.top(F.menu("File", [F.item("Redo Like", "Z", .command)]))])
        let row = try XCTUnwrap(F.row("Redo Like", in: ShortcutList.menuSections(from: menu)))
        XCTAssertEqual(row.display, "⇧⌘Z")
    }

    func testNestedItemsAreTitledWithTheirParents() {
        let sections = ShortcutList.menuSections(from: F.fixtureMenu())
        XCTAssertEqual(F.row("Export \u{25B8} PDF", in: sections)?.display, "⇧⌘P")
        XCTAssertEqual(F.row("Export \u{25B8} Advanced \u{25B8} Raw", in: sections)?.display, "⌃U")
        XCTAssertEqual(F.row("Export \u{25B8} PDF", in: sections)?.section, "File")
    }

    func testADisabledItemIsListedLikeAnyOtherWithNoHint() throws {
        let sections = ShortcutList.menuSections(from: F.fixtureMenu())
        let archive = try XCTUnwrap(F.row("Archive", in: sections))
        let reload = try XCTUnwrap(F.row("Reload", in: sections))
        XCTAssertEqual(archive.display, "⌘E")
        XCTAssertNil(archive.hint, "a help list is a reference: enabled state is never read")
        XCTAssertEqual(archive.also, reload.also)
    }

    func testAContextDependentItemGetsItsHintFromItsActionWhetherEnabledOrNot() throws {
        for enabled in [true, false] {
            let menu = MainMenu.make(target: nil)
            menu.autoenablesItems = false
            func setEnabled(_ title: String) {
                for top in menu.items { for item in top.submenu?.items ?? [] where item.title == title { item.isEnabled = enabled } }
            }
            ["Find\u{2026}", "Find Next", "Focus Staged Commands"].forEach(setEnabled)
            let sections = ShortcutList.menuSections(from: menu)
            XCTAssertEqual(F.row("Find\u{2026}", in: sections)?.hint, "in a terminal or plan", "enabled: \(enabled)")
            XCTAssertEqual(F.row("Find Next", in: sections)?.hint, "in a terminal or plan", "enabled: \(enabled)")
            XCTAssertEqual(F.row("Focus Staged Commands", in: sections)?.hint, "in a terminal", "enabled: \(enabled)")
            XCTAssertNil(F.row("Show Sidebar", in: sections)?.hint, "an everywhere item has no hint")
        }
    }

    func testAnFnFlaggedKeyEquivalentIsDrawnWithTheGlobeInsteadOfAsABareLetter() throws {
        let menu = F.mainMenu([F.top(F.menu("Edit", [
            F.fnItem("Emoji & Symbols", "e"),
            F.fnItem("Fill", "f", .control),
            F.item("Plain E", "e", .command),
        ]))])
        let sections = ShortcutList.menuSections(from: menu)
        let emoji = try XCTUnwrap(F.row("Emoji & Symbols", in: sections))
        XCTAssertEqual(emoji.display, "\u{1F310}E")
        XCTAssertEqual(emoji.spoken, "Globe E")
        XCTAssertEqual(emoji.accessibilityLabel, "Emoji & Symbols, Globe E")
        XCTAssertEqual(try XCTUnwrap(F.row("Fill", in: sections)).display, "\u{1F310}⌃F")
        XCTAssertEqual(try XCTUnwrap(F.row("Plain E", in: sections)).display, "⌘E")
        XCTAssertFalse(emoji.display == "E", "never a bare letter")
    }

    func testAnFnRowDoesNotClashWithTheSameKeysWithoutFn() {
        let menu = F.mainMenu([F.top(F.menu("Edit", [F.fnItem("Globe E", "e"), F.item("Plain E", "e", [])]))])
        let rows = F.rows(ShortcutList.sections(mainMenu: menu, catalogue: []))
        XCTAssertTrue(rows.allSatisfy { $0.also == nil })
    }

    func testHiddenItemsAndEverythingUnderHiddenMenusAreDropped() {
        let titles = F.rows(ShortcutList.menuSections(from: F.fixtureMenu())).map(\.title)
        XCTAssertFalse(titles.contains("Secret"), "a hidden item")
        XCTAssertFalse(titles.contains { $0.contains("Ghost") }, "items under a hidden menu or hidden submenu")
    }

    func testItemsWithoutAKeyAndSeparatorsAreNotListed() {
        let titles = F.rows(ShortcutList.menuSections(from: F.fixtureMenu())).map(\.title)
        XCTAssertFalse(titles.contains("No Key At All"))
        XCTAssertFalse(titles.contains(""))
    }

    func testAnAlternateItemIsListedWithItsOwnKeys() {
        let sections = ShortcutList.menuSections(from: F.fixtureMenu())
        XCTAssertEqual(F.row("Refresh All", in: sections)?.display, "⌥⌘R")
        XCTAssertEqual(F.row("Reload", in: sections)?.display, "⌘R")
    }

    // MARK: The live menu

    func testEveryVisibleKeyedItemOfTheLiveMenuIsListedExactlyOnceUnderItsTopLevelMenu() {
        let menu = MainMenu.make(target: nil)
        let sections = ShortcutList.menuSections(from: menu)

        var expected: [String: [String]] = [:]   // section -> "title|display"
        func walk(_ m: NSMenu, section: String, prefix: String) {
            for item in m.items where !item.isHidden && !item.isSeparatorItem {
                if !item.keyEquivalent.isEmpty {
                    let (key, mods) = KeyShortcut.canonicalForm(
                        key: item.keyEquivalent, modifiers: item.keyEquivalentModifierMask.intersection(KeyShortcut.relevantModifiers))
                    expected[section, default: []].append(prefix + item.title + "|" + KeyShortcut(key: key, modifiers: mods.rawValue).displayString)
                }
                if let sub = item.submenu { walk(sub, section: section, prefix: prefix + item.title + " \u{25B8} ") }
            }
        }
        for (index, top) in menu.items.enumerated() where !top.isHidden {
            guard let sub = top.submenu else { continue }
            walk(sub, section: !sub.title.isEmpty ? sub.title : (index == 0 ? "Nostromo" : top.title), prefix: "")
        }

        for (section, wanted) in expected {
            let got = sections.first { $0.title == section }?.rows.map { "\($0.title)|\($0.display)" } ?? []
            XCTAssertEqual(got.sorted(), wanted.sorted(), "\(section) lists each keyed item exactly once")
        }
        XCTAssertEqual(Set(sections.map(\.title)), Set(expected.keys), "no section without keyed items, none missing")
    }

    func testTheHelpMenuListsKeyboardShortcutsOnCommandH() throws {
        let sections = ShortcutList.menuSections(from: MainMenu.make(target: nil))
        let help = try XCTUnwrap(sections.first { $0.title == "Help" }, "a Help menu is listed")
        let row = try XCTUnwrap(help.rows.first { $0.title == "Keyboard Shortcuts\u{2026}" })
        XCTAssertEqual(row.display, "⌘H")
    }

    func testAReboundShowSidebarKeyShowsTheReboundKeysNotTheDefault() throws {
        let menu = MainMenu.make(target: nil)
        let before = try XCTUnwrap(F.row("Show Sidebar", in: ShortcutList.menuSections(from: menu)))
        XCTAssertEqual(before.display, "⌘;")

        SidebarMenu.applyShortcut(T.shortcut("k", [.command, .option]), to: menu)
        let after = try XCTUnwrap(F.row("Show Sidebar", in: ShortcutList.menuSections(from: menu)))
        XCTAssertEqual(after.display, "⌥⌘K")
        XCTAssertFalse(F.rows(ShortcutList.menuSections(from: menu)).contains { $0.title == "Show Sidebar" && $0.display == "⌘;" })
    }

    func testShowSidebarWithNoShortcutIsNotListed() {
        let menu = MainMenu.make(target: nil)
        SidebarMenu.applyShortcut(nil, to: menu)
        XCTAssertNil(F.row("Show Sidebar", in: ShortcutList.menuSections(from: menu)))
    }

    // MARK: Search

    private var searchable: [ShortcutSection] {
        ShortcutList.sections(mainMenu: F.fixtureMenu(), catalogue: [])
    }

    private func titles(_ query: String) -> [String] {
        F.rows(ShortcutList.filter(searchable, query: query)).map(\.title)
    }

    func testAnEmptyQueryShowsEverything() {
        XCTAssertEqual(ShortcutList.filter(searchable, query: ""), searchable)
        XCTAssertEqual(ShortcutList.filter(searchable, query: "   "), searchable)
    }

    func testSearchMatchesTheTitleWithoutRegardToCase() {
        XCTAssertEqual(Set(titles("reload")), ["Reload", "Hard Reload"])
        XCTAssertEqual(Set(titles("RELOAD")), ["Reload", "Hard Reload"])
        XCTAssertEqual(titles("hard"), ["Hard Reload"])
    }

    func testSearchMatchesSpelledOutKeys() {
        XCTAssertEqual(titles("option command r"), ["Refresh All"])
        XCTAssertEqual(titles("Option Command R"), ["Refresh All"])
    }

    func testSearchMatchesKeyGlyphs() {
        XCTAssertEqual(titles("⌘R"), ["Reload"])
        XCTAssertEqual(titles("⌥⌘R"), ["Refresh All"])
        XCTAssertEqual(titles("⇧⌘R"), ["Hard Reload"])
    }

    func testCmdRMatchesTheCommandRRowAndNotShiftCommandR() {
        XCTAssertEqual(titles("cmd r"), ["Reload"])
        XCTAssertEqual(titles("CMD R"), ["Reload"])
        XCTAssertFalse(titles("cmd r").contains("Hard Reload"))
        XCTAssertFalse(titles("cmd r").contains("Refresh All"))
    }

    func testCmdDashRParsesAsAKeyCombination() {
        XCTAssertEqual(titles("cmd-r"), ["Reload"])
        XCTAssertEqual(titles("opt-cmd-r"), ["Refresh All"])
        XCTAssertEqual(titles("shift+cmd+r"), ["Hard Reload"])
        XCTAssertEqual(KeyShortcut.parseQuery("cmd--"), T.shortcut("-", [.command]), "⌘ and the minus key")
    }

    func testABareModifierWordMatchesRowsContainingThatModifier() {
        let all = ShortcutList.filter(searchable, query: "ctrl")
        let rows = F.rows(all)
        XCTAssertTrue(rows.contains { $0.title.hasSuffix("Raw") }, "⌃U")
        XCTAssertTrue(rows.contains { $0.title == "Everything" }, "⌃⌥⇧⌘↩ has control too")
        XCTAssertFalse(rows.contains { $0.title == "Reload" }, "⌘R has no control")
        XCTAssertTrue(F.rows(ShortcutList.filter(searchable, query: "opt")).contains { $0.title == "Refresh All" })
        XCTAssertFalse(F.rows(ShortcutList.filter(searchable, query: "opt")).contains { $0.title == "Reload" })
        XCTAssertTrue(F.rows(ShortcutList.filter(searchable, query: "cmd")).contains { $0.title == "Reload" })
    }

    func testSearchDropsSectionsWithNoMatchingRows() {
        let result = ShortcutList.filter(searchable, query: "reload")
        XCTAssertEqual(result.map(\.title), ["File"])
    }

    func testAQueryThatMatchesNothingReturnsNothing() {
        XCTAssertEqual(ShortcutList.filter(searchable, query: "zzzzqqq"), [])
        XCTAssertEqual(ShortcutList.filter(searchable, query: "cmd q w"), [])
    }

    // MARK: Spoken keys

    func testKeysAreSpokenWordForWordForVoiceOver() {
        XCTAssertEqual(T.shortcut("r", [.option, .command]).spokenString, "Option Command R")
        XCTAssertEqual(T.shortcut(T.functionKey(NSUpArrowFunctionKey), [.command]).spokenString, "Command Up Arrow")
        XCTAssertEqual(T.shortcut(";", [.command]).spokenString, "Command Semicolon")
        XCTAssertEqual(T.shortcut("\r", [.control, .option, .shift, .command]).spokenString, "Control Option Shift Command Return")
        XCTAssertEqual(T.shortcut(" ", [.command]).spokenString, "Command Space")
    }

    func testARowReadsAsItsTitleThenItsSpokenKeys() throws {
        let row = try XCTUnwrap(F.row("Refresh All", in: searchable))
        XCTAssertEqual(row.accessibilityLabel, "Refresh All, Option Command R")
    }

    // MARK: Conflicts

    func testTwoRowsInOneContextWithTheSameKeysAreBothMarked() throws {
        let sections = ShortcutList.sections(mainMenu: nil, catalogue: [
            F.entry("In the box", "j", .command, "Jump"),
            F.entry("In the box", "j", .command, "Join"),
            F.entry("In the box", "k", .command, "Kick"),
        ])
        let rows = F.rows(sections)
        let jump = try XCTUnwrap(rows.first { $0.title == "Jump" })
        let join = try XCTUnwrap(rows.first { $0.title == "Join" })
        XCTAssertTrue(try XCTUnwrap(jump.also).hasPrefix("also: "))
        XCTAssertTrue(try XCTUnwrap(jump.also).contains("Join"))
        XCTAssertTrue(try XCTUnwrap(join.also).contains("Jump"))
        XCTAssertNil(rows.first { $0.title == "Kick" }?.also, "a row with its own keys is not marked")
    }

    func testAClashTheCatalogueDeclaresIsMarkedDeclaredAndAnUndeclaredOneIsNot() throws {
        let menu = F.mainMenu([F.top(F.menu("Edit", [F.item("Find", "f", .command), F.item("Other", "k", .command)]))])
        let sections = ShortcutList.sections(mainMenu: menu, catalogue: [
            F.entry("In the box", "f", .command, "Box search", shadows: "Find"),
            F.entry("In the box", "k", .command, "Box kick"),
        ])
        XCTAssertTrue(try XCTUnwrap(F.row("Box search", in: sections)).alsoIsDeclared)
        XCTAssertTrue(try XCTUnwrap(F.row("Find", in: sections)).alsoIsDeclared)
        let kick = try XCTUnwrap(F.row("Box kick", in: sections))
        XCTAssertNotNil(kick.also)
        XCTAssertFalse(kick.alsoIsDeclared, "an undeclared duplicate keeps the warning colour")
    }

    func testTheSameKeysInDifferentCatalogueContextsDoNotConflict() {
        let sections = ShortcutList.sections(mainMenu: nil, catalogue: [
            F.entry("In the box", "j", .command, "Jump"),
            F.entry("In the bag", "j", .command, "Join"),
        ])
        XCTAssertTrue(F.rows(sections).allSatisfy { $0.also == nil })
    }

    func testAMenuItemAndACatalogueEntryWithTheSameKeysAreBothMarked() throws {
        let menu = F.mainMenu([F.top(F.menu("File", [F.item("Jump Menu", "j", .command)]))])
        let sections = ShortcutList.sections(mainMenu: menu, catalogue: [F.entry("In the box", "j", .command, "Jump Entry")])
        let menuRow = try XCTUnwrap(F.row("Jump Menu", in: sections))
        let entryRow = try XCTUnwrap(F.row("Jump Entry", in: sections))
        XCTAssertTrue(try XCTUnwrap(menuRow.also).contains("Jump Entry"))
        XCTAssertTrue(try XCTUnwrap(entryRow.also).contains("Jump Menu"))
    }

    func testConflictsIsTrueForMenuVersusAnyAndFalseForDifferentKeys() {
        let keys = T.shortcut("j", [.command])
        func row(_ section: String, catalogued: Bool, _ keys: KeyShortcut) -> ShortcutRow {
            ShortcutRow(section: section, title: "t", keys: keys, isCatalogued: catalogued, also: nil)
        }
        XCTAssertTrue(ShortcutList.conflicts(row("File", catalogued: false, keys), row("In the box", catalogued: true, keys)))
        XCTAssertTrue(ShortcutList.conflicts(row("In the box", catalogued: true, keys), row("In the box", catalogued: true, keys)))
        XCTAssertFalse(ShortcutList.conflicts(row("In the box", catalogued: true, keys), row("In the bag", catalogued: true, keys)))
        XCTAssertFalse(ShortcutList.conflicts(row("File", catalogued: false, keys), row("File", catalogued: false, T.shortcut("k", [.command]))))
    }

    func testDisabledAndEnabledRowsWithTheSameKeysStillConflict() {
        let menu = F.mainMenu([F.top(F.menu("File", [
            F.item("One", "j", .command), F.item("Two", "j", .command, enabled: false),
        ]))])
        let rows = F.rows(ShortcutList.sections(mainMenu: menu, catalogue: []))
        XCTAssertTrue(rows.allSatisfy { $0.also != nil })
    }
}
