import XCTest
import AppKit

// Settings slice: a keyboard shortcut is read from a key event, shown the way macOS menus show it, and
// carried onto a menu item unchanged.

/// Builders shared by the shortcut tests (KeyShortcutTests, ShortcutRulesTests, SettingsWindowTests, ...).
enum ShortcutTestSupport {

    enum Code {
        static let a: UInt16 = 0, k: UInt16 = 40, n: UInt16 = 45, semicolon: UInt16 = 41
        static let comma: UInt16 = 43, space: UInt16 = 49, tab: UInt16 = 48, returnKey: UInt16 = 36
        static let four: UInt16 = 21, f1: UInt16 = 122, escape: UInt16 = 53, rightArrow: UInt16 = 124, leftArrow: UInt16 = 123
    }

    static let command = NSEvent.ModifierFlags.command
    static let control = NSEvent.ModifierFlags.control
    static let option = NSEvent.ModifierFlags.option
    static let shift = NSEvent.ModifierFlags.shift

    static func key(_ chars: String, _ flags: NSEvent.ModifierFlags = [], code: UInt16 = 0,
                    produced: String? = nil, type: NSEvent.EventType = .keyDown) -> NSEvent {
        NSEvent.keyEvent(with: type, location: .zero, modifierFlags: flags, timestamp: 0,
                         windowNumber: 0, context: nil, characters: produced ?? chars,
                         charactersIgnoringModifiers: chars, isARepeat: false, keyCode: code)!
    }

    static func shortcut(_ key: String, _ flags: NSEvent.ModifierFlags = []) -> KeyShortcut {
        KeyShortcut(key: key, modifiers: flags.rawValue)
    }

    static func functionKey(_ code: Int) -> String { String(UnicodeScalar(code)!) }

    static func item(identifiedBy id: NSUserInterfaceItemIdentifier, in menu: NSMenu) -> NSMenuItem? {
        for item in menu.items {
            if item.identifier == id { return item }
            if let sub = item.submenu, let found = Self.item(identifiedBy: id, in: sub) { return found }
        }
        return nil
    }

    static func showSidebarItem(in menu: NSMenu) -> NSMenuItem? {
        item(identifiedBy: SidebarMenu.showSidebarIdentifier, in: menu)
    }

    /// A throwaway defaults domain, removed by `drop`.
    static func makeDefaults(_ name: String) -> UserDefaults {
        let d = UserDefaults(suiteName: name)!
        d.removePersistentDomain(forName: name)
        return d
    }

    static func drop(_ defaults: UserDefaults, _ name: String) {
        defaults.removePersistentDomain(forName: name)
    }
}

final class KeyShortcutTests: XCTestCase {

    private typealias T = ShortcutTestSupport

    func testCommandSemicolonIsReadFromAKeyEvent() throws {
        let s = try XCTUnwrap(KeyShortcut(event: T.key(";", [.command], code: T.Code.semicolon)))
        XCTAssertEqual(s, KeyShortcut(key: ";", modifiers: NSEvent.ModifierFlags.command.rawValue))
        XCTAssertEqual(s, KeyShortcut.showSidebarDefault)
    }

    func testControlAIsReadFromAKeyEventEvenThoughTheTerminalCharacterIsAControlCode() throws {
        let s = try XCTUnwrap(KeyShortcut(event: T.key("a", [.control], code: T.Code.a, produced: "\u{01}")))
        XCTAssertEqual(s.key, "a")
        XCTAssertEqual(s.modifiers, NSEvent.ModifierFlags.control.rawValue)
    }

    func testTheKeyIsLowercasedAndAllFourModifiersAreKept() throws {
        let flags: NSEvent.ModifierFlags = [.option, .shift, .command]
        let s = try XCTUnwrap(KeyShortcut(event: T.key("K", flags, code: T.Code.k)))
        XCTAssertEqual(s.key, "k")
        XCTAssertEqual(s.modifiers, flags.rawValue)
    }

    func testModifiersOtherThanCommandOptionControlShiftAreDropped() throws {
        let noisy: NSEvent.ModifierFlags = [.command, .capsLock, .numericPad, .function]
        let s = try XCTUnwrap(KeyShortcut(event: T.key(";", noisy, code: T.Code.semicolon)))
        XCTAssertEqual(s.modifiers, NSEvent.ModifierFlags.command.rawValue)
    }

    func testPressingOnlyAModifierIsNotAShortcut() {
        let event = T.key("", [.command], code: 55, type: .flagsChanged)
        XCTAssertNil(KeyShortcut(event: event))
    }

    func testDisplayStringListsControlOptionShiftCommandThenTheKey() {
        XCTAssertEqual(T.shortcut(";", [.command]).displayString, "\u{2318};")
        XCTAssertEqual(T.shortcut("a", [.control]).displayString, "\u{2303}A")
        XCTAssertEqual(T.shortcut("k", [.command, .shift, .option]).displayString, "\u{2325}\u{21E7}\u{2318}K")
        XCTAssertEqual(T.shortcut("k", [.command, .shift, .option, .control]).displayString, "\u{2303}\u{2325}\u{21E7}\u{2318}K")
    }

    func testDisplayStringNamesKeysThatHaveNoLetter() {
        XCTAssertEqual(T.shortcut(" ", [.control, .option]).displayString, "\u{2303}\u{2325}Space")
        XCTAssertEqual(T.shortcut(T.functionKey(NSLeftArrowFunctionKey), [.command]).displayString, "\u{2318}\u{2190}")
        XCTAssertEqual(T.shortcut(T.functionKey(NSRightArrowFunctionKey), [.command]).displayString, "\u{2318}\u{2192}")
    }

    func testAShortcutCarriesOntoAMenuItemAsTheSameKeyAndModifiers() {
        for shortcut in [T.shortcut(";", [.command]), T.shortcut("k", [.option, .shift, .command]),
                         T.shortcut("a", [.control, .command])] {
            let item = NSMenuItem(title: "Probe", action: nil, keyEquivalent: "")
            item.keyEquivalent = shortcut.menuKeyEquivalent
            item.keyEquivalentModifierMask = shortcut.menuModifierMask
            XCTAssertEqual(item.keyEquivalent.lowercased(), shortcut.key, shortcut.displayString)
            XCTAssertEqual(item.keyEquivalentModifierMask.intersection(.deviceIndependentFlagsMask).rawValue,
                           shortcut.modifiers, shortcut.displayString)
        }
    }

    func testAShortcutSurvivesAnEncodeDecodeRoundTrip() throws {
        for original in [KeyShortcut.showSidebarDefault, T.shortcut("k", [.option, .shift, .command]),
                         T.shortcut(T.functionKey(NSRightArrowFunctionKey), [.control, .command])] {
            let data = try JSONEncoder().encode(original)
            XCTAssertEqual(try JSONDecoder().decode(KeyShortcut.self, from: data), original)
        }
    }
}

// The canonical form: the unshifted character plus the full modifier set, Shift included.
final class KeyShortcutCanonicalFormTests: XCTestCase {

    private typealias T = ShortcutTestSupport

    private func menuItem(for shortcut: KeyShortcut) -> NSMenuItem {
        let item = NSMenuItem(title: "Probe", action: nil, keyEquivalent: "")
        item.keyEquivalent = shortcut.menuKeyEquivalent
        item.keyEquivalentModifierMask = shortcut.menuModifierMask
        return item
    }

    /// Event -> shortcut -> menu item -> canonical form again: nothing is lost on the way.
    private func assertRoundTrip(_ event: NSEvent, key: String, mods: NSEvent.ModifierFlags,
                                 file: StaticString = #filePath, line: UInt = #line) throws {
        let s = try XCTUnwrap(KeyShortcut(event: event), file: file, line: line)
        XCTAssertEqual(s, T.shortcut(key, mods), file: file, line: line)
        let item = menuItem(for: s)
        let (k, m) = KeyShortcut.canonicalForm(key: item.keyEquivalent,
                                               modifiers: item.keyEquivalentModifierMask.intersection(KeyShortcut.relevantModifiers))
        XCTAssertEqual(k, key, file: file, line: line)
        XCTAssertEqual(m, mods, file: file, line: line)
    }

    func testALetterRoundTripsWithAndWithoutShift() throws {
        try assertRoundTrip(T.key("k", [.command], code: T.Code.k), key: "k", mods: [.command])
        try assertRoundTrip(T.key("K", [.command, .shift], code: T.Code.k), key: "k", mods: [.command, .shift])
        XCTAssertEqual(T.shortcut("k", [.command, .shift]).menuKeyEquivalent, "K")
        XCTAssertEqual(T.shortcut("k", [.command]).menuKeyEquivalent, "k")
    }

    func testAShiftedDigitIsRecordedAsTheDigitWithShift() throws {
        try assertRoundTrip(T.key("$", [.command, .shift], code: T.Code.four), key: "4", mods: [.command, .shift])
        XCTAssertEqual(T.shortcut("4", [.command, .shift]).menuKeyEquivalent, "4")
        XCTAssertEqual(T.shortcut("4", [.command, .shift]).displayString, "\u{21E7}\u{2318}4")
    }

    func testSemicolonAndColonAreTheSameKeyDistinguishedByShift() throws {
        try assertRoundTrip(T.key(";", [.command], code: T.Code.semicolon), key: ";", mods: [.command])
        try assertRoundTrip(T.key(":", [.command, .shift], code: T.Code.semicolon), key: ";", mods: [.command, .shift])
    }

    func testAFunctionKeyAndAnArrowRoundTrip() throws {
        let f1 = T.functionKey(NSF1FunctionKey), right = T.functionKey(NSRightArrowFunctionKey)
        try assertRoundTrip(T.key(f1, [.command], code: T.Code.f1), key: f1, mods: [.command])
        try assertRoundTrip(T.key(right, [.command, .shift], code: T.Code.rightArrow), key: right, mods: [.command, .shift])
    }

    // `characters(byApplyingModifiers: [])` yields a control character for function and arrow keys (U+0010 for
    // F1, U+001D for the right arrow), so these keep AppKit's function-key character (U+F700...U+F8FF) instead.
    // The key code (96, 126) drives the unmodified-character lookup; `characters` is never read.
    func testF5AndTheUpArrowRoundTrip() throws {
        let f5 = T.functionKey(NSF5FunctionKey), up = T.functionKey(NSUpArrowFunctionKey)
        try assertRoundTrip(T.key(f5, [.option], code: 96), key: f5, mods: [.option])
        try assertRoundTrip(T.key(up, [.command, .shift], code: 126), key: up, mods: [.command, .shift])
    }

    func testFunctionKeyMenuEquivalentMaskAndDisplay() {
        let f1 = T.shortcut(T.functionKey(NSF1FunctionKey), [.command])
        XCTAssertEqual(f1.menuKeyEquivalent, T.functionKey(NSF1FunctionKey))
        XCTAssertEqual(f1.displayString, "\u{2318}F1")
        let left = T.shortcut(T.functionKey(NSLeftArrowFunctionKey), [.command, .shift])
        XCTAssertEqual(left.menuKeyEquivalent, T.functionKey(NSLeftArrowFunctionKey))
        XCTAssertEqual(left.menuModifierMask, [.command, .shift])
        XCTAssertEqual(left.displayString, "\u{21E7}\u{2318}\u{2190}")
    }

    // Each event carries the real virtual key code of the key it names: `characters(byApplyingModifiers:)` is
    // computed by AppKit from the key code and layout, not from the strings the helper sets.
    func testNamedKeysKeepTheirCanonicalForm() throws {
        let cases: [(String, UInt16, String, String)] = [   // (name, key code, charactersIgnoringModifiers, canonical key)
            ("Return", 36, "\r", "\r"), ("Tab", 48, "\t", "\t"), ("Space", 49, " ", " "),
            ("Escape", 53, "\u{1b}", "\u{1b}"), ("Delete", 51, "\u{7f}", "\u{7f}"),
            ("Forward Delete", 117, T.functionKey(NSDeleteFunctionKey), "\u{7f}"),
            ("Keypad Enter", 76, "\u{3}", "\u{3}"),
        ]
        for (name, code, chars, expected) in cases {
            let s = try XCTUnwrap(KeyShortcut(event: T.key(chars, [.command], code: code)), name)
            XCTAssertEqual(s.key, expected, name)
        }
    }

    // No real key reports U+0008 (the Delete key reports U+007F), so this is a unit case on the function.
    func testABackspaceControlCharacterIsKeptByTheKeyCharacterFunction() {
        XCTAssertEqual(KeyShortcut.keyCharacter(ignoring: "\u{8}", unmodified: "\u{8}"), "\u{8}")
    }

    func testShiftTabIsRecordedAsTabWithShiftWhicheverCharacterAppKitReports() throws {
        for chars in ["\t", "\u{19}"] {
            let s = try XCTUnwrap(KeyShortcut(event: T.key(chars, [.command, .shift], code: 48)))
            XCTAssertEqual(s.key, "\t", "charactersIgnoringModifiers \(chars.unicodeScalars.map(\.value))")
            XCTAssertEqual(s.modifierFlags, [.command, .shift])
            let menu = MainMenu.make(target: nil)
            if case .refusedReserved = ShortcutRules.validate(s, mainMenu: menu, excluding: nil) {} else {
                XCTFail("shift-command-Tab must be refused as reserved")
            }
        }
    }

    func testHomeEndAndPageKeysHaveNames() {
        let names: [(Int, String)] = [(NSHomeFunctionKey, "Home"), (NSEndFunctionKey, "End"),
                                      (NSPageUpFunctionKey, "Page Up"), (NSPageDownFunctionKey, "Page Down")]
        for (code, name) in names {
            XCTAssertEqual(T.shortcut(T.functionKey(code), [.command]).displayString, "\u{2318}" + name)
        }
    }

    func testMenuSpellingsOfAShiftedShortcutReduceToTheCanonicalForm() {
        let upper = KeyShortcut.canonicalForm(key: "K", modifiers: [.command])
        XCTAssertEqual(upper.0, "k"); XCTAssertEqual(upper.1, [.command, .shift])
        let symbol = KeyShortcut.canonicalForm(key: "$", modifiers: [.command])
        XCTAssertEqual(symbol.0, "4"); XCTAssertEqual(symbol.1, [.command, .shift])
    }
}
