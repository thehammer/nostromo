import Foundation
import Combine
import os

/// User settings for keyboard shortcuts. Writes go to `UserDefaults` at once.
final class ShortcutSettings: ObservableObject {
    static let shared = ShortcutSettings(defaults: .standard)
    static let showSidebarKey = "nostromo.settings.showSidebarShortcut"
    private static let noneMarker = "none"
    private static let log = Logger(subsystem: "com.hammer.nostromo.mac", category: "settings")

    @Published private(set) var showSidebar: KeyShortcut?

    private let defaults: UserDefaults

    init(defaults: UserDefaults) {
        self.defaults = defaults
        showSidebar = Self.read(defaults)
    }

    func set(_ shortcut: KeyShortcut) {
        if let data = try? JSONEncoder().encode(shortcut) { defaults.set(data, forKey: Self.showSidebarKey) }
        showSidebar = shortcut
    }

    func clear() {
        defaults.set(Self.noneMarker, forKey: Self.showSidebarKey)
        showSidebar = nil
    }

    func restoreDefault() {
        defaults.removeObject(forKey: Self.showSidebarKey)
        showSidebar = .showSidebarDefault
    }

    private static func read(_ defaults: UserDefaults) -> KeyShortcut? {
        guard let stored = defaults.object(forKey: showSidebarKey) else { return .showSidebarDefault }
        if let text = stored as? String, text == noneMarker { return nil }
        if let data = stored as? Data, let shortcut = try? JSONDecoder().decode(KeyShortcut.self, from: data) {
            // A value stored before the canonical form (e.g. "$" with ⇧⌘) is brought into it.
            let (key, mods) = KeyShortcut.canonicalForm(key: shortcut.key, modifiers: shortcut.modifierFlags)
            let canonical = KeyShortcut(key: key, modifiers: mods.rawValue)
            // ⌥⌘R belongs to Terminal ▸ Run Command…. It was bindable here before that item existed, so a
            // value stored then is read as the default instead of shadowing the menu item.
            if canonical == .runCommandShortcut {
                log.info("The stored Show Sidebar shortcut is ⌥⌘R, which Run Command now owns; using the default")
                return .showSidebarDefault
            }
            return canonical
        }
        log.error("Unreadable Show Sidebar shortcut setting; using the default")
        return .showSidebarDefault
    }
}
