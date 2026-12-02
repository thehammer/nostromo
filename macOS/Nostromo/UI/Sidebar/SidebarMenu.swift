import AppKit

/// View ▸ Show Sidebar (⌘;) and Pin Sidebar.
enum SidebarMenu {
    static let showSidebarTitle = "Show Sidebar"
    static let pinSidebarTitle = "Pin Sidebar"
    static let showSidebarIdentifier = NSUserInterfaceItemIdentifier("show-sidebar")
    static let pinSidebarIdentifier = NSUserInterfaceItemIdentifier("pin-sidebar")
    static let defaultKeyEquivalent = ";"
    static let defaultModifiers: NSEvent.ModifierFlags = [.command]

    static func install(in viewMenu: NSMenu, target: AnyObject?) {
        viewMenu.addItem(.separator())
        let show = NSMenuItem(title: showSidebarTitle, action: #selector(MainMenuActions.showSidebar(_:)),
                              keyEquivalent: defaultKeyEquivalent)
        show.keyEquivalentModifierMask = defaultModifiers
        show.identifier = showSidebarIdentifier
        show.target = target
        viewMenu.addItem(show)
        let pin = NSMenuItem(title: pinSidebarTitle, action: #selector(MainMenuActions.toggleSidebarPin(_:)), keyEquivalent: "")
        pin.identifier = pinSidebarIdentifier
        pin.target = target
        viewMenu.addItem(pin)
    }

    /// Applies the user's Show Sidebar shortcut (nil = none) to the menu's item; the title stays.
    static func applyShortcut(_ shortcut: KeyShortcut?, to mainMenu: NSMenu) {
        guard let item = findItem(showSidebarIdentifier, in: mainMenu) else { return }
        item.keyEquivalent = shortcut?.menuKeyEquivalent ?? ""
        item.keyEquivalentModifierMask = shortcut?.menuModifierMask ?? []
    }

    private static func findItem(_ id: NSUserInterfaceItemIdentifier, in menu: NSMenu) -> NSMenuItem? {
        for item in menu.items {
            if item.identifier == id { return item }
            if let sub = item.submenu, let found = findItem(id, in: sub) { return found }
        }
        return nil
    }

    /// Enabled whenever a main window is key, whatever holds the keyboard.
    static func validate(_ item: NSMenuItem, layout: MainLayout?) -> Bool {
        if item.identifier == pinSidebarIdentifier {
            item.state = (layout?.sidebarIsPinned ?? false) ? .on : .off
        }
        return layout != nil
    }
}
