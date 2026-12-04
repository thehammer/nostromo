import AppKit

/// Help ▸ Keyboard Shortcuts… (⌘H): a read-only reference of every shortcut, generated from the live main menu
/// and `ShortcutCatalog`. A panel like Settings (⌘W and Esc close it, and ⌘H again). Listing only:
/// activating a row does nothing. Remembers nothing: every opening rebuilds it from the menu as it is then.
final class KeyboardShortcutsPanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }

    override func cancelOperation(_ sender: Any?) { close() }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let mods = event.modifierFlags.intersection(KeyShortcut.relevantModifiers)
        if event.type == .keyDown, mods == .command, event.charactersIgnoringModifiers == "w" {
            close()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

final class KeyboardShortcutsController {
    static let shared = KeyboardShortcutsController()

    static let helpMenuTitle = "Help"
    static let menuItemTitle = "Keyboard Shortcuts\u{2026}"
    static let defaultSize = NSSize(width: 560, height: 620)

    private(set) var panel: KeyboardShortcutsPanel?
    private(set) var view: KeyboardShortcutsView?

    var isVisible: Bool { panel?.isVisible ?? false }

    /// ⌘H: open it, or close it when it is already open.
    func toggle(mainMenu: NSMenu? = NSApp.mainMenu, over keyWindow: NSWindow? = NSApp.keyWindow) {
        if isVisible { close() } else { show(mainMenu: mainMenu, over: keyWindow) }
    }

    func close() { panel?.close() }

    /// Builds the list from `mainMenu` as it is now, puts the
    /// search field in focus, and shows the panel centred over `keyWindow`'s display.
    func show(mainMenu: NSMenu?, over keyWindow: NSWindow? = nil) {
        let panel = makePanel()
        let content = KeyboardShortcutsView(sections: ShortcutList.sections(mainMenu: mainMenu))
        panel.contentView = content
        panel.initialFirstResponder = content.searchField
        self.panel = panel
        view = content
        let target = (keyWindow?.screen ?? NSScreen.main)?.visibleFrame
        if let target {
            panel.setFrameOrigin(NSPoint(x: target.midX - panel.frame.width / 2, y: target.midY - panel.frame.height / 2))
        }
        ActivationAudit.note("keyboard-shortcuts:open")
        panel.makeKeyAndOrderFront(nil)
        panel.makeFirstResponder(content.searchField)
    }

    private func makePanel() -> KeyboardShortcutsPanel {
        panel?.close()
        let panel = KeyboardShortcutsPanel(contentRect: NSRect(origin: .zero, size: Self.defaultSize),
                                           styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: true)
        panel.isFloatingPanel = false
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        panel.animationBehavior = .none
        panel.collectionBehavior = [.fullScreenAuxiliary, .moveToActiveSpace]
        panel.isRestorable = false
        panel.tabbingMode = .disallowed
        panel.minSize = NSSize(width: 320, height: 300)
        panel.title = "Keyboard Shortcuts"
        return panel
    }
}

/// The panel's content: a search field over a two-column list (what it does, keys) with a heading per section.
final class KeyboardShortcutsView: NSView, NSTableViewDataSource, NSTableViewDelegate, NSSearchFieldDelegate {

    private enum Item {
        case heading(String)
        case row(ShortcutRow)
    }

    let searchField = NSSearchField()
    let table = NSTableView()
    let scroll = NSScrollView()
    private let emptyLabel = NSTextField(labelWithString: "No shortcuts match")
    private let allSections: [ShortcutSection]
    private let keyColumnWidth: CGFloat
    private var items: [Item] = []
    private(set) var visibleSections: [ShortcutSection] = []

    private static let keyFont = NSFont.monospacedSystemFont(ofSize: NSFont.systemFontSize, weight: .medium)
    private static let descColumn = NSUserInterfaceItemIdentifier("what")

    init(sections: [ShortcutSection]) {
        allSections = sections
        keyColumnWidth = Self.widestKeyWidth(sections) + 16
        super.init(frame: NSRect(origin: .zero, size: KeyboardShortcutsController.defaultSize))
        build()
        apply(query: "")
    }

    required init?(coder: NSCoder) { fatalError() }

    // MARK: Query and selection

    /// The text in the search field; setting it filters, as typing does.
    var query: String {
        get { searchField.stringValue }
        set { searchField.stringValue = newValue; apply(query: newValue) }
    }

    /// The selected row's content, nil when no row is selected.
    var selectedRow: ShortcutRow? {
        guard table.selectedRow >= 0, case .row(let row) = items[table.selectedRow] else { return nil }
        return row
    }

    /// ↑ (-1) or ↓ (+1): the next row, skipping headings, stopping at the ends.
    func moveSelection(by step: Int) {
        var i = table.selectedRow
        repeat { i += step } while items.indices.contains(i) && isHeading(i)
        guard items.indices.contains(i) else { return }
        table.selectRowIndexes([i], byExtendingSelection: false)
        table.scrollRowToVisible(i)
    }

    var rowCount: Int { items.count }
    func rowView(at index: Int) -> NSView? { table.view(atColumn: 0, row: index, makeIfNecessary: true) }

    private func isHeading(_ i: Int) -> Bool { if case .heading = items[i] { return true } else { return false } }

    private func apply(query: String) {
        visibleSections = ShortcutList.filter(allSections, query: query)
        items = visibleSections.flatMap { [Item.heading($0.title)] + $0.rows.map(Item.row) }
        table.reloadData()
        emptyLabel.isHidden = !items.isEmpty
        scroll.isHidden = items.isEmpty
        if let first = items.indices.first(where: { !isHeading($0) }) {
            table.selectRowIndexes([first], byExtendingSelection: false)
        }
    }

    // MARK: Build

    private func build() {
        searchField.placeholderString = "Search shortcuts"
        searchField.delegate = self
        searchField.setAccessibilityLabel("Search shortcuts")
        searchField.translatesAutoresizingMaskIntoConstraints = false

        // One column holds both halves of a row (what it does, keys), so the key half is the same width in every row.
        let what = NSTableColumn(identifier: Self.descColumn)
        what.title = "Shortcut"
        what.resizingMask = .autoresizingMask
        table.addTableColumn(what)
        table.headerView = nil
        table.usesAutomaticRowHeights = true
        table.allowsEmptySelection = true
        table.columnAutoresizingStyle = .firstColumnOnlyAutoresizingStyle
        table.selectionHighlightStyle = .regular
        table.dataSource = self
        table.delegate = self
        table.setAccessibilityLabel("Keyboard shortcuts")
        table.refusesFirstResponder = true   // the search field keeps the keyboard; ↑/↓ are forwarded to the list

        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.drawsBackground = false
        scroll.translatesAutoresizingMaskIntoConstraints = false

        emptyLabel.textColor = .secondaryLabelColor
        emptyLabel.alignment = .center
        emptyLabel.translatesAutoresizingMaskIntoConstraints = false

        addSubview(searchField)
        addSubview(scroll)
        addSubview(emptyLabel)
        NSLayoutConstraint.activate([
            searchField.topAnchor.constraint(equalTo: topAnchor, constant: 12),
            searchField.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            searchField.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -12),
            scroll.topAnchor.constraint(equalTo: searchField.bottomAnchor, constant: 10),
            scroll.leadingAnchor.constraint(equalTo: leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: trailingAnchor),
            scroll.bottomAnchor.constraint(equalTo: bottomAnchor),
            emptyLabel.centerXAnchor.constraint(equalTo: centerXAnchor),
            emptyLabel.topAnchor.constraint(equalTo: searchField.bottomAnchor, constant: 40),
        ])
    }

    private static func widestKeyWidth(_ sections: [ShortcutSection]) -> CGFloat {
        let attrs: [NSAttributedString.Key: Any] = [.font: keyFont]
        return sections.flatMap(\.rows).map { ceil(($0.display as NSString).size(withAttributes: attrs).width) }.max() ?? 40
    }

    // MARK: Search field keys

    func controlTextDidChange(_ obj: Notification) { apply(query: searchField.stringValue) }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy selector: Selector) -> Bool {
        switch selector {
        case #selector(NSResponder.moveUp(_:)): moveSelection(by: -1); return true
        case #selector(NSResponder.moveDown(_:)): moveSelection(by: 1); return true
        case #selector(NSResponder.cancelOperation(_:)): window?.cancelOperation(nil); return true   // Esc closes; it does not just clear
        case #selector(NSResponder.insertNewline(_:)): return true                                    // listing only: Return runs nothing
        default: return false
        }
    }

    // MARK: Table

    func numberOfRows(in tableView: NSTableView) -> Int { items.count }

    func tableView(_ tableView: NSTableView, isGroupRow row: Int) -> Bool { isHeading(row) }

    func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool { !isHeading(row) }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        switch items[row] {
        case .heading(let title):
            return ShortcutHeadingView(title: title)
        case .row(let row):
            return ShortcutRowView(row: row, keyFont: Self.keyFont, keyWidth: keyColumnWidth)
        }
    }
}

// MARK: - Cells

private final class ShortcutHeadingView: NSTableCellView {
    init(title: String) {
        super.init(frame: .zero)
        let label = NSTextField(labelWithString: title)
        label.font = .systemFont(ofSize: NSFont.systemFontSize, weight: .semibold)
        label.textColor = .secondaryLabelColor
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            label.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -12),
            label.topAnchor.constraint(equalTo: topAnchor, constant: 6),
            label.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -4),
        ])
        setAccessibilityElement(true)
        setAccessibilityRole(NSAccessibility.Role(rawValue: "AXHeading"))
        setAccessibilityLabel(title)
    }

    required init?(coder: NSCoder) { fatalError() }
}

/// What the shortcut does (wrapping, with "also: …" beneath) and its keys in a key-cap style. The keys label
/// never compresses, so the key column never truncates.
final class ShortcutRowView: NSTableCellView {
    let titleLabel = NSTextField(wrappingLabelWithString: "")
    let keysLabel = NSTextField(labelWithString: "")
    private let alsoLabel = NSTextField(wrappingLabelWithString: "")
    let hintLabel = NSTextField(wrappingLabelWithString: "")

    init(row: ShortcutRow, keyFont: NSFont, keyWidth: CGFloat) {
        super.init(frame: .zero)
        titleLabel.stringValue = row.title
        titleLabel.font = .systemFont(ofSize: NSFont.systemFontSize)
        keysLabel.stringValue = row.display
        keysLabel.font = keyFont
        keysLabel.lineBreakMode = .byClipping
        keysLabel.alignment = .center
        keysLabel.wantsLayer = true
        keysLabel.layer?.cornerRadius = 4
        keysLabel.layer?.backgroundColor = NSColor.quaternaryLabelColor.cgColor
        alsoLabel.stringValue = row.also ?? ""
        alsoLabel.isHidden = row.also == nil
        alsoLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        // A clash the catalogue declares is information; an undeclared one (a unit test forbids them) is a warning.
        alsoLabel.textColor = row.alsoIsDeclared ? .secondaryLabelColor : .systemOrange
        hintLabel.stringValue = row.hint ?? ""
        hintLabel.isHidden = row.hint == nil
        hintLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        hintLabel.textColor = .secondaryLabelColor
        let text = NSStackView(views: [titleLabel, hintLabel, alsoLabel])
        text.orientation = .vertical
        text.alignment = .leading
        text.spacing = 2
        for v in [text, keysLabel] as [NSView] { v.translatesAutoresizingMaskIntoConstraints = false; addSubview(v) }
        keysLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
        keysLabel.setContentHuggingPriority(.required, for: .horizontal)
        text.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        NSLayoutConstraint.activate([
            text.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            text.topAnchor.constraint(equalTo: topAnchor, constant: 5),
            text.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -5),
            text.trailingAnchor.constraint(lessThanOrEqualTo: keysLabel.leadingAnchor, constant: -12),
            keysLabel.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -12),
            keysLabel.centerYAnchor.constraint(equalTo: centerYAnchor),
            keysLabel.widthAnchor.constraint(equalToConstant: keyWidth),
        ])
        setAccessibilityElement(true)
        setAccessibilityRole(.row)
        var label = row.accessibilityLabel
        if let hint = row.hint { label += ", " + hint }
        if let also = row.also { label += ", " + also }
        setAccessibilityLabel(label)
    }

    required init?(coder: NSCoder) { fatalError() }
}
