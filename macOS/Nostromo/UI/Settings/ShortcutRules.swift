import AppKit

enum ShortcutVerdict: Equatable {
    case accepted
    case needsTerminalWarning
    case refusedNoModifier
    case refusedTypesCharacter
    case refusedReserved(String)
    case refusedMenuConflict(String)
}

enum ShortcutRules {

    private static func arrow(_ code: Int) -> String { String(UnicodeScalar(code)!) }

    /// Combinations the system or text editing owns. Key is the menu key equivalent; modifiers are exact.
    private static let reserved: [(key: String, modifiers: NSEvent.ModifierFlags, name: String)] = [
        (" ", [.command], "Spotlight (⌘Space)"),
        (" ", [.control], "Input Sources (⌃Space)"),
        (" ", [.control, .option], "Input Sources (⌃⌥Space)"),
        ("\t", [.command], "the app switcher (⌘Tab)"),
        ("\t", [.command, .shift], "the app switcher (⇧⌘Tab)"),
        ("`", [.command], "Cycle Windows (⌘`)"),
        ("3", [.command, .shift], "Screenshots (⇧⌘3)"),
        ("4", [.command, .shift], "Screenshots (⇧⌘4)"),
        ("5", [.command, .shift], "Screenshots (⇧⌘5)"),
        ("q", [.control, .command], "Lock Screen (⌃⌘Q)"),
        (" ", [.control, .command], "the Character Viewer (⌃⌘Space)"),
        ("\u{1b}", [.option, .command], "Force Quit (⌥⌘Esc)"),
        (arrow(NSLeftArrowFunctionKey), [.control], "Spaces (⌃←)"),
        (arrow(NSRightArrowFunctionKey), [.control], "Spaces (⌃→)"),
        (arrow(NSUpArrowFunctionKey), [.control], "Mission Control (⌃↑)"),
        (arrow(NSDownArrowFunctionKey), [.control], "App Exposé (⌃↓)"),
        ("h", [.command], "Hide (⌘H)"),
        ("h", [.option, .command], "Hide Others (⌥⌘H)"),
        ("m", [.command], "Minimize (⌘M)"),
    ]

    /// Keys no combination may use (they edit text or confirm and cancel).
    private static let reservedKeys: [String: String] = [
        "\u{1b}": "Esc", "\r": "Return", "\u{3}": "Enter", "\t": "Tab", "\u{7f}": "Delete", "\u{8}": "Delete",
    ]

    static func validate(_ s: KeyShortcut, mainMenu: NSMenu?, excluding item: NSMenuItem?) -> ShortcutVerdict {
        let mods = s.modifierFlags
        if mods.isEmpty { return .refusedNoModifier }
        // ⌥A types å in a terminal and the composer; ⇧A types A. One case so the rule is easy to drop.
        if !mods.contains(.command) && !mods.contains(.control) { return .refusedTypesCharacter }
        if let hit = reserved.first(where: { $0.key == s.key && $0.modifiers == mods }) {
            return .refusedReserved(hit.name)
        }
        if let name = reservedKeys[s.key] { return .refusedReserved("the \(name) key") }
        if let mainMenu, let path = conflict(for: s, in: mainMenu, path: nil, excluding: item) {
            return .refusedMenuConflict(path)
        }
        if mods.contains(.control) && !mods.contains(.command) { return .needsTerminalWarning }
        return .accepted
    }

    private static func conflict(for s: KeyShortcut, in menu: NSMenu, path: String?, excluding: NSMenuItem?) -> String? {
        for item in menu.items where item !== excluding {
            if !item.isSeparatorItem, !item.keyEquivalent.isEmpty {
                let (key, mods) = normalised(item)
                if key == s.key && mods == s.modifierFlags {
                    return "\(path ?? "Nostromo") ▸ \(item.title)"
                }
            }
            if let sub = item.submenu {
                let isAppMenu = path == nil && item === menu.items.first
                let title = !sub.title.isEmpty ? sub.title : (isAppMenu ? "Nostromo" : item.title)
                if let found = conflict(for: s, in: sub, path: path ?? title, excluding: excluding) { return found }
            }
        }
        return nil
    }

    /// An uppercase key equivalent means ⇧.
    private static func normalised(_ item: NSMenuItem) -> (String, NSEvent.ModifierFlags) {
        var mods = item.keyEquivalentModifierMask.intersection(KeyShortcut.relevantModifiers)
        let key = item.keyEquivalent
        if key != key.lowercased() { mods.insert(.shift) }
        return (key.lowercased(), mods)
    }
}
