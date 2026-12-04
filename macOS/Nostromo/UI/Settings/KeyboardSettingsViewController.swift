import AppKit
import Combine

/// Settings ▸ Keyboard: the Show Sidebar shortcut recorder, Clear and Restore Default.
final class KeyboardSettingsViewController: NSViewController {
    let recorder = ShortcutRecorderView()
    let messageLabel = NSTextField(labelWithString: "")
    let clearButton = NSButton(title: "Clear", target: nil, action: nil)
    let restoreButton = NSButton(title: "Restore Default", target: nil, action: nil)

    private let settings: ShortcutSettings
    private let mainMenu: () -> NSMenu?
    private let confirmTerminalWarning: ((KeyShortcut, @escaping (Bool) -> Void) -> Void)?
    private var cancellable: AnyCancellable?

    /// `confirmTerminalWarning` asks whether to use a ⌃-letter shortcut; the default shows a sheet on the
    /// Settings panel.
    init(settings: ShortcutSettings = .shared,
         mainMenu: @escaping () -> NSMenu? = { NSApp.mainMenu },
         confirmTerminalWarning: ((KeyShortcut, @escaping (Bool) -> Void) -> Void)? = nil) {
        self.settings = settings
        self.mainMenu = mainMenu
        self.confirmTerminalWarning = confirmTerminalWarning
        super.init(nibName: nil, bundle: nil)
        title = "Keyboard"
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    override func loadView() {
        let container = NSView()
        let label = NSTextField(labelWithString: "Show Sidebar")
        clearButton.target = self
        clearButton.action = #selector(clear(_:))
        restoreButton.target = self
        restoreButton.action = #selector(restoreDefault(_:))
        let row = NSStackView(views: [label, recorder, clearButton, restoreButton])
        row.spacing = 10
        let hint = NSTextField(labelWithString: "Shows the focus list and moves the keyboard into it.")
        hint.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        hint.textColor = .secondaryLabelColor
        messageLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        messageLabel.textColor = .secondaryLabelColor
        let column = NSStackView(views: [row, hint, messageLabel])
        column.orientation = .vertical
        column.alignment = .leading
        column.spacing = 8
        column.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(column)
        NSLayoutConstraint.activate([
            column.topAnchor.constraint(equalTo: container.topAnchor, constant: 24),
            column.leadingAnchor.constraint(equalTo: container.leadingAnchor, constant: 24),
            column.trailingAnchor.constraint(lessThanOrEqualTo: container.trailingAnchor, constant: -24),
            container.widthAnchor.constraint(greaterThanOrEqualToConstant: 520),
            container.heightAnchor.constraint(greaterThanOrEqualToConstant: 150),
        ])
        view = container
        container.layoutSubtreeIfNeeded()
        preferredContentSize = container.fittingSize
        recorder.shortcut = settings.showSidebar
        recorder.onCapture = { [weak self] in self?.captured($0) }
        cancellable = settings.$showSidebar.sink { [weak self] in self?.recorder.shortcut = $0 }
    }

    // MARK: - Actions

    @objc private func clear(_ sender: Any?) {
        settings.clear()
        messageLabel.stringValue = "Show Sidebar has no shortcut. View ▸ Show Sidebar still works."
    }

    @objc private func restoreDefault(_ sender: Any?) {
        settings.restoreDefault()
        messageLabel.stringValue = "Show Sidebar is now \(KeyShortcut.showSidebarDefault.displayString)."
    }

    private func captured(_ candidate: KeyShortcut) {
        let menu = mainMenu()
        let showItem = menu.flatMap { Self.item(SidebarMenu.showSidebarIdentifier, in: $0) }
        let name = candidate.displayString
        switch ShortcutRules.validate(candidate, mainMenu: menu, excluding: showItem) {
        case .accepted:
            store(candidate)
        case .needsTerminalWarning:
            confirm(candidate) { [weak self] use in
                if use { self?.store(candidate) } else { self?.messageLabel.stringValue = "Show Sidebar is unchanged." }
            }
        case .refusedNoModifier:
            messageLabel.stringValue = "Add a modifier key (⌘, ⌃, ⌥ or ⇧); a bare key can't be a shortcut."
        case .refusedTypesCharacter:
            messageLabel.stringValue = "\(name) types a character in a terminal or the composer. Use ⌘ or ⌃ too."
        case .refusedReserved(let what):
            messageLabel.stringValue = "\(name) is used by \(what)."
        case .refusedMenuConflict(let path):
            messageLabel.stringValue = "\(name) is used by \(path)."
        }
    }

    private func store(_ shortcut: KeyShortcut) {
        settings.set(shortcut)
        messageLabel.stringValue = "Show Sidebar is now \(shortcut.displayString)."
    }

    private func confirm(_ shortcut: KeyShortcut, _ done: @escaping (Bool) -> Void) {
        if let confirmTerminalWarning {
            confirmTerminalWarning(shortcut, done)
            return
        }
        // A sheet on the Settings panel, never on a main window.
        guard let window = view.window else { done(false); return }
        let name = shortcut.displayString
        let alert = NSAlert()
        alert.messageText = "Use \(name) for Show Sidebar?"
        alert.informativeText = "Terminal programs will no longer receive \(name) while Nostromo is in front."
        let use = alert.addButton(withTitle: "Use \(name)")
        let cancel = alert.addButton(withTitle: "Cancel")
        use.keyEquivalent = ""
        cancel.keyEquivalent = "\r"
        alert.beginSheetModal(for: window) { done($0 == .alertFirstButtonReturn) }
    }

    private static func item(_ id: NSUserInterfaceItemIdentifier, in menu: NSMenu) -> NSMenuItem? {
        for item in menu.items {
            if item.identifier == id { return item }
            if let sub = item.submenu, let found = Self.item(id, in: sub) { return found }
        }
        return nil
    }
}
