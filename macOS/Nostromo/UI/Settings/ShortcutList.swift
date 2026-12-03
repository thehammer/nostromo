import AppKit

/// One line of the Keyboard Shortcuts sheet.
struct ShortcutRow: Equatable {
    /// The top-level menu ("File", "View", …) or the catalogue context ("In the composer").
    let section: String
    let title: String
    let keys: KeyShortcut
    /// True for a catalogue entry (a key a view handles), false for a menu item.
    let isCatalogued: Bool
    /// "also: <other>" naming rows that use the same keys where both are active; nil when none.
    var also: String?
    /// True when every clash in `also` is one the catalogue declares (`shadows`): drawn as information, not a warning.
    var alsoIsDeclared = false
    /// For a catalogue row: the menu item it deliberately shadows.
    var shadows: String?
    /// The Fn / Globe flag on a menu item's key equivalent (AppKit's own items carry it, e.g. Emoji & Symbols).
    var usesFn = false
    /// Where the item works, from a static table keyed by its action; never from whether it is enabled right now.
    var hint: String?

    var display: String { (usesFn ? Self.globe : "") + keys.displayString }
    var spoken: String { (usesFn ? "Globe " : "") + keys.spokenString }
    /// "<description>, <keys spelled out>".
    var accessibilityLabel: String { "\(title), \(spoken)" }

    static let globe = "\u{1F310}"
}

struct ShortcutSection: Equatable {
    let title: String
    var rows: [ShortcutRow]
}

/// Builds the sheet's content: the live main menu plus `ShortcutCatalog`, grouped, conflict-marked and searchable.
enum ShortcutList {

    static let appMenuName = "Nostromo"

    // MARK: Menu extraction

    /// Where a context-dependent menu item works, by its action. A help list is a reference, not a status display,
    /// so the sheet never reads the item's momentary enabled state.
    static let contextHints: [String: String] = [
        "terminalFind:": "in a terminal or plan",
        "terminalSendSelection:": "with text selected in a terminal",
        "focusStagedCommands:": "in a terminal",
    ]

    /// Every visible menu item with a key equivalent, grouped by top-level menu in menu order. Disabled items
    /// are listed like any other (enabled state is not read); hidden items, and everything under a hidden item
    /// or menu, are not.
    static func menuSections(from mainMenu: NSMenu) -> [ShortcutSection] {
        var sections: [ShortcutSection] = []
        for (index, top) in mainMenu.items.enumerated() where !top.isHidden {
            guard let sub = top.submenu else { continue }
            let name = !sub.title.isEmpty ? sub.title : (index == 0 ? appMenuName : top.title)
            var rows: [ShortcutRow] = []
            collect(sub, section: name, prefix: "", into: &rows)
            if !rows.isEmpty { sections.append(ShortcutSection(title: name, rows: rows)) }
        }
        return sections
    }

    private static func collect(_ menu: NSMenu, section: String, prefix: String, into rows: inout [ShortcutRow]) {
        for item in menu.items where !item.isHidden && !item.isSeparatorItem {
            if !item.keyEquivalent.isEmpty {
                let (key, mods) = KeyShortcut.canonicalForm(
                    key: item.keyEquivalent, modifiers: item.keyEquivalentModifierMask.intersection(KeyShortcut.relevantModifiers))
                var row = ShortcutRow(section: section, title: prefix + item.title,
                                      keys: KeyShortcut(key: key, modifiers: mods.rawValue), isCatalogued: false, also: nil)
                row.usesFn = item.keyEquivalentModifierMask.contains(.function)
                row.hint = item.action.flatMap { contextHints[NSStringFromSelector($0)] }
                rows.append(row)
            }
            if let sub = item.submenu {
                collect(sub, section: section, prefix: prefix + item.title + " \u{25B8} ", into: &rows)
            }
        }
    }

    // MARK: Whole list

    /// The sheet's sections: menus in menu order, then the catalogue's contexts in catalogue order.
    static func sections(mainMenu: NSMenu?, catalogue: [CatalogShortcut] = ShortcutCatalog.entries) -> [ShortcutSection] {
        var sections = mainMenu.map { menuSections(from: $0) } ?? []
        var order: [String] = []
        var byContext: [String: [ShortcutRow]] = [:]
        for entry in catalogue {
            if byContext[entry.context] == nil { order.append(entry.context) }
            var row = ShortcutRow(section: entry.context, title: entry.detail, keys: entry.keys, isCatalogued: true, also: nil)
            row.shadows = entry.shadows
            byContext[entry.context, default: []].append(row)
        }
        sections += order.map { ShortcutSection(title: $0, rows: byContext[$0]!) }
        return markConflicts(sections)
    }

    /// Two rows conflict when their keys are the same and they can be active together: both in one catalogue
    /// context, or a menu item (active everywhere) against any other row.
    static func conflicts(_ a: ShortcutRow, _ b: ShortcutRow) -> Bool {
        guard a.keys == b.keys, a.usesFn == b.usesFn else { return false }
        if !a.isCatalogued || !b.isCatalogued { return true }
        return a.section == b.section
    }

    static func markConflicts(_ sections: [ShortcutSection]) -> [ShortcutSection] {
        let all = sections.flatMap(\.rows)
        return sections.map { section in
            var copy = section
            copy.rows = section.rows.map { row in
                var marked = row
                let others = all.filter { $0 != row && conflicts(row, $0) }
                if !others.isEmpty {
                    marked.alsoIsDeclared = others.allSatisfy { declares(row, $0) }
                    marked.also = "also: " + others.map { $0.isCatalogued ? "\($0.title) (\($0.section))" : "\($0.section) \u{25B8} \($0.title)" }
                        .joined(separator: "; ")
                }
                return marked
            }
            return copy
        }
    }

    /// True when the catalogue declares the clash between these two rows (`shadows`): a catalogue row over its menu item.
    private static func declares(_ a: ShortcutRow, _ b: ShortcutRow) -> Bool {
        (a.isCatalogued && !b.isCatalogued && a.shadows == b.title) || (b.isCatalogued && !a.isCatalogued && b.shadows == a.title)
    }

    /// Conflicts that are not declared in the catalogue (`shadows`). Empty on a healthy app.
    static func undeclaredConflicts(mainMenu: NSMenu, catalogue: [CatalogShortcut] = ShortcutCatalog.entries) -> [String] {
        var found: [String] = []
        let menuRows = menuSections(from: mainMenu).flatMap(\.rows)
        for (i, a) in menuRows.enumerated() {
            for b in menuRows[(i + 1)...] where a.keys == b.keys {
                found.append("\(a.keys.displayString): menu \(a.title) and \(b.title)")
            }
        }
        for (i, a) in catalogue.enumerated() {
            for b in catalogue[(i + 1)...] where a.keys == b.keys && a.context == b.context {
                found.append("\(a.keys.displayString) in \(a.context): \(a.detail) and \(b.detail)")
            }
            for menu in menuRows where menu.keys == a.keys && a.shadows != menu.title {
                found.append("\(a.keys.displayString): \(a.context) \(a.detail) and menu \(menu.title)")
            }
        }
        return found
    }

    // MARK: Search

    /// Rows matching `query`, sections with no match dropped. A query that reads as a key combination
    /// ("cmd r", "⌘R", "option command r") matches that exact combination; anything else is a
    /// case-insensitive match on title, section, key names and spelled-out keys.
    static func filter(_ sections: [ShortcutSection], query: String) -> [ShortcutSection] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return sections }
        let combo = KeyShortcut.parseQuery(trimmed)
        let modifiers = KeyShortcut.parseModifiersOnly(trimmed)
        let words = trimmed.lowercased().split(whereSeparator: { $0 == " " }).map(String.init)
        return sections.compactMap { section in
            let rows = section.rows.filter { row in
                if let combo { return row.keys == combo }
                if let modifiers, row.keys.modifierFlags.contains(modifiers) { return true }
                let hay = [row.title, row.section, row.display, row.spoken].joined(separator: " ").lowercased()
                return words.allSatisfy { hay.contains($0) }
            }
            return rows.isEmpty ? nil : ShortcutSection(title: section.title, rows: rows)
        }
    }
}

// MARK: - Key spelling

extension KeyShortcut {

    private static let spokenKeys: [String: String] = [
        " ": "Space", "\r": "Return", "\u{3}": "Enter", "\t": "Tab", "\u{1b}": "Escape", "\u{7f}": "Delete", "\u{8}": "Delete",
        ";": "Semicolon", "'": "Apostrophe", ",": "Comma", ".": "Period", "/": "Slash", "\\": "Backslash",
        "-": "Minus", "=": "Equals", "[": "Left Bracket", "]": "Right Bracket", "`": "Grave Accent",
        String(UnicodeScalar(NSLeftArrowFunctionKey)!): "Left Arrow",
        String(UnicodeScalar(NSRightArrowFunctionKey)!): "Right Arrow",
        String(UnicodeScalar(NSUpArrowFunctionKey)!): "Up Arrow",
        String(UnicodeScalar(NSDownArrowFunctionKey)!): "Down Arrow",
        String(UnicodeScalar(NSHomeFunctionKey)!): "Home", String(UnicodeScalar(NSEndFunctionKey)!): "End",
        String(UnicodeScalar(NSPageUpFunctionKey)!): "Page Up", String(UnicodeScalar(NSPageDownFunctionKey)!): "Page Down",
    ]

    /// The keys as VoiceOver should read them: "Option Command R", "Command Up Arrow".
    var spokenString: String {
        var words: [String] = []
        let flags = modifierFlags
        if flags.contains(.control) { words.append("Control") }
        if flags.contains(.option) { words.append("Option") }
        if flags.contains(.shift) { words.append("Shift") }
        if flags.contains(.command) { words.append("Command") }
        words.append(Self.spokenKeys[key] ?? displayString.replacingOccurrences(of: Self.modifierGlyphs(flags), with: ""))
        return words.joined(separator: " ")
    }

    private static let modifierWords: [String: NSEvent.ModifierFlags] = [
        "⌘": .command, "cmd": .command, "command": .command,
        "⌥": .option, "opt": .option, "option": .option, "alt": .option,
        "⌃": .control, "ctrl": .control, "control": .control,
        "⇧": .shift, "shift": .shift,
    ]

    /// Key names a query may use, matched against `spokenKeys` and the arrows' glyphs.
    private static let queryKeys: [String: String] = {
        var map: [String: String] = [:]
        for (key, name) in spokenKeys { map[name.lowercased()] = key }
        map["esc"] = "\u{1b}"; map["escape"] = "\u{1b}"; map["enter"] = "\u{3}"; map["return"] = "\r"
        map["up"] = spokenKeys.first { $0.value == "Up Arrow" }!.key
        map["down"] = spokenKeys.first { $0.value == "Down Arrow" }!.key
        map["left"] = spokenKeys.first { $0.value == "Left Arrow" }!.key
        map["right"] = spokenKeys.first { $0.value == "Right Arrow" }!.key
        map["↑"] = map["up"]; map["↓"] = map["down"]; map["←"] = map["left"]; map["→"] = map["right"]
        map["⎋"] = "\u{1b}"; map["↩"] = "\r"; map["⇥"] = "\t"; map["⌫"] = "\u{7f}"
        return map
    }()

    /// Splits a query into modifier and key tokens. Glyph runs ("⇧⌘N") give one token per glyph; words split on
    /// spaces and "+", and on "-" right after a modifier word ("cmd-r"; "cmd--" is ⌘ and the minus key).
    private static func queryTokens(_ text: String) -> [String] {
        var tokens: [String] = []
        var word = ""
        func flush() { if !word.isEmpty { tokens.append(word); word = "" } }
        for ch in text.lowercased() {
            if modifierWords[String(ch)] != nil {
                flush()
                tokens.append(String(ch))
            } else if ch == " " || ch == "+" || (ch == "-" && modifierWords[word] != nil) {
                flush()
            } else {
                word.append(ch)
            }
        }
        flush()
        return tokens
    }

    /// A query that is modifiers and nothing else ("cmd", "opt ctrl", "⇧⌘"), as the flags; nil for anything else.
    static func parseModifiersOnly(_ text: String) -> NSEvent.ModifierFlags? {
        var flags: NSEvent.ModifierFlags = []
        let tokens = queryTokens(text)
        for token in tokens {
            guard let flag = modifierWords[token] else { return nil }
            flags.insert(flag)
        }
        return tokens.isEmpty ? nil : flags
    }

    /// A query that is modifiers plus exactly one key ("cmd r", "cmd-r", "⌘R", "⇧⌘N", "option command up"), as a
    /// canonical shortcut; nil for anything else (including a bare key or bare modifiers).
    static func parseQuery(_ text: String) -> KeyShortcut? {
        var flags: NSEvent.ModifierFlags = []
        var key: String?
        for token in queryTokens(text) {
            if let flag = modifierWords[token] { flags.insert(flag); continue }
            guard key == nil else { return nil }
            if let named = queryKeys[token] { key = named } else if token.count == 1 { key = token } else { return nil }
        }
        guard let key, !flags.isEmpty else { return nil }
        let (k, f) = canonicalForm(key: key, modifiers: flags)
        return KeyShortcut(key: k, modifiers: f.rawValue)
    }
}
