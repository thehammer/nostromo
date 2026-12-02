import AppKit

/// A recorded menu shortcut: the menu key equivalent plus the modifiers (raw `NSEvent.ModifierFlags`,
/// restricted to ⌘⌥⌃⇧).
struct KeyShortcut: Codable, Equatable {
    var key: String
    var modifiers: UInt

    static let relevantModifiers: NSEvent.ModifierFlags = [.command, .option, .control, .shift]

    static let showSidebarDefault = KeyShortcut(key: SidebarMenu.defaultKeyEquivalent,
                                                modifiers: SidebarMenu.defaultModifiers.rawValue)

    init(key: String, modifiers: UInt) {
        self.key = key
        self.modifiers = modifiers & Self.relevantModifiers.rawValue
    }

    /// nil for a bare modifier press (no character).
    init?(event: NSEvent) {
        // `charactersIgnoringModifiers` throws on a flagsChanged event, so check the type first.
        guard event.type == .keyDown || event.type == .keyUp,
              let chars = event.charactersIgnoringModifiers?.lowercased(), !chars.isEmpty else { return nil }
        self.init(key: chars, modifiers: event.modifierFlags.intersection(Self.relevantModifiers).rawValue)
    }

    var modifierFlags: NSEvent.ModifierFlags { NSEvent.ModifierFlags(rawValue: modifiers) }
    var menuKeyEquivalent: String { key }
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
