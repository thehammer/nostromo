import AppKit

/// A recorded menu shortcut in one canonical form: the character the key produces WITHOUT Shift (lowercased:
/// "4" for ⇧⌘4, ";" for ⇧⌘;) plus the full modifier set, Shift included (raw `NSEvent.ModifierFlags`,
/// restricted to ⌘⌥⌃⇧). Recording, the reserved table, the menu conflict check, storage, the menu item and
/// the display string all use it.
struct KeyShortcut: Codable, Equatable {
    var key: String
    var modifiers: UInt

    static let relevantModifiers: NSEvent.ModifierFlags = [.command, .option, .control, .shift]

    static let showSidebarDefault = KeyShortcut(key: SidebarMenu.defaultKeyEquivalent,
                                                modifiers: SidebarMenu.defaultModifiers.rawValue)

    /// Terminal ▸ Run Command… (⌥⌘R).
    static let runCommandShortcut = KeyShortcut(key: "r", modifiers: NSEvent.ModifierFlags([.command, .option]).rawValue)

    init(key: String, modifiers: UInt) {
        self.key = key
        self.modifiers = modifiers & Self.relevantModifiers.rawValue
    }

    /// nil for a bare modifier press (no character).
    init?(event: NSEvent) {
        // `charactersIgnoringModifiers` throws on a flagsChanged event, so check the type first.
        guard event.type == .keyDown || event.type == .keyUp else { return nil }
        guard let chars = Self.keyCharacter(ignoring: event.charactersIgnoringModifiers,
                                            unmodified: event.characters(byApplyingModifiers: []))
        else { return nil }
        let mods = event.modifierFlags.intersection(Self.relevantModifiers)
        let (key, flags) = Self.canonicalForm(key: chars, modifiers: mods)
        self.init(key: key, modifiers: flags.rawValue)
    }

    /// Picks the key's character. Function-key characters (arrows, F1-F35, Home, Forward Delete, ...) are kept
    /// as AppKit reports them, because `characters(byApplyingModifiers:)` yields a control character for them.
    /// Otherwise the unmodified character wins (so ⇧⌘4 reads as "4", not "$"), unless it is a control character.
    static func keyCharacter(ignoring: String?, unmodified: String?) -> String? {
        if let ignoring, let first = ignoring.unicodeScalars.first, (0xF700...0xF8FF).contains(first.value) {
            // Forward Delete keeps the DEL form it was always recorded as, which the reserved-key table matches.
            if first.value == UInt32(NSDeleteFunctionKey) { return "\u{7f}" }
            return ignoring
        }
        if let unmodified, let first = unmodified.unicodeScalars.first, first.value >= 0x20, first.value != 0x7F {
            return unmodified.lowercased()
        }
        guard let ignoring, !ignoring.isEmpty else { return nil }
        if ignoring == "\u{19}" { return "\t" }   // back-tab (⇧Tab); Shift stays in the modifiers
        return ignoring.lowercased()
    }

    private static let shiftedSymbols: [Character: String] = {
        let shifted = Array("!@#$%^&*()_+{}|:\"<>?~")
        let base = Array("1234567890-=[]\\;',./`")
        return Dictionary(uniqueKeysWithValues: zip(shifted, base.map(String.init)))
    }()

    /// Reduces any key-equivalent spelling to the canonical form: an uppercase letter or a (US-layout) shifted
    /// symbol becomes its unshifted key with Shift added to the modifiers. Used for menu items and for values
    /// stored before the canonical form existed.
    static func canonicalForm(key: String, modifiers: NSEvent.ModifierFlags) -> (String, NSEvent.ModifierFlags) {
        var mods = modifiers
        if key != key.lowercased() { mods.insert(.shift) }
        let lower = key.lowercased()
        if lower.count == 1, let base = shiftedSymbols[lower.first!] {
            mods.insert(.shift)
            return (base, mods)
        }
        return (lower, mods)
    }

    var modifierFlags: NSEvent.ModifierFlags { NSEvent.ModifierFlags(rawValue: modifiers) }
    /// What `NSMenuItem` needs: for a letter with Shift, AppKit takes the uppercase character as the Shift
    /// (and the mask carries it too); for digits and symbols the lowercase/base key plus Shift in the mask.
    var menuKeyEquivalent: String {
        if modifierFlags.contains(.shift), key.count == 1, key.first!.isLetter { return key.uppercased() }
        return key
    }
    var menuModifierMask: NSEvent.ModifierFlags { modifierFlags }

    var displayString: String { Self.modifierGlyphs(modifierFlags) + Self.keyName(key) }

    /// macOS order: ⌃⌥⇧⌘.
    static func modifierGlyphs(_ flags: NSEvent.ModifierFlags) -> String {
        var out = ""
        if flags.contains(.control) { out += "⌃" }
        if flags.contains(.option) { out += "⌥" }
        if flags.contains(.shift) { out += "⇧" }
        if flags.contains(.command) { out += "⌘" }
        return out
    }

    private static let namedKeys: [String: String] = [
        " ": "Space", "\r": "Return", "\u{3}": "Enter", "\t": "Tab", "\u{1b}": "Esc",
        "\u{7f}": "Delete", "\u{8}": "Delete",
        String(UnicodeScalar(NSLeftArrowFunctionKey)!): "←",
        String(UnicodeScalar(NSRightArrowFunctionKey)!): "→",
        String(UnicodeScalar(NSUpArrowFunctionKey)!): "↑",
        String(UnicodeScalar(NSDownArrowFunctionKey)!): "↓",
        String(UnicodeScalar(NSHomeFunctionKey)!): "Home",
        String(UnicodeScalar(NSEndFunctionKey)!): "End",
        String(UnicodeScalar(NSPageUpFunctionKey)!): "Page Up",
        String(UnicodeScalar(NSPageDownFunctionKey)!): "Page Down",
    ]

    private static func keyName(_ key: String) -> String {
        if let named = namedKeys[key] { return named }
        if let scalar = key.unicodeScalars.first, key.unicodeScalars.count == 1,
           (NSF1FunctionKey...NSF35FunctionKey).contains(Int(scalar.value)) {
            return "F\(Int(scalar.value) - NSF1FunctionKey + 1)"
        }
        return key.uppercased()
    }
}
