import AppKit
import NostromoKit

// MARK: - Actions

/// What the Slack tab needs from the outside world. Closures, so tests inject fakes and production wires
/// the daemon (`FredBindings`). Completions arrive on the main thread.
struct FredSlackActions {
    /// Send `slack_sign_in` with the pasted tokens; the completion gets the daemon's answer.
    var signIn: (_ userToken: String, _ appToken: String?, _ completion: @escaping (SlackResult) -> Void) -> Void
    var signOut: (_ completion: @escaping (SlackResult) -> Void) -> Void
    /// Open a link in the default browser (only ever the Slack apps page).
    var openURL: (URL) -> Void
}

// MARK: - Presentation (pure)

/// Everything the Slack tab draws, from the daemon's `slack_state` and the source's status. Pure.
struct FredSlackTabModel: Equatable {

    enum Item: Equatable {
        case header(String)
        case conversation(SlackConversationRow)
    }

    static let sectionTitles: [(SlackSection, String)] = [
        (.dms, "Direct messages"), (.unread, "Unread channels"), (.channels, "Channels"),
    ]
    static let markReadUnavailableWords = "Slack's mark-as-read needs another permission for the Nostromo Fred app"
    static let signOutMenuTitle = "Sign out of Slack…"
    static let signOutConfirmTitle = "Sign out of Slack?"
    static let signOutConfirmText = "Fred will forget your Slack sign-in and clear Slack from this Mac."
    static let revokeNotice = "Also revoke the app-level token in your Slack app's settings (Basic Information → App-Level Tokens)."
    static let signOutFailedWords = "Couldn't sign out of Slack."
    static let selectionPlaceholder = "Conversation view arrives in the next update"

    /// The header's words, without the action's own word (the header draws a real button for it).
    let words: String
    let action: FredStateWording.SlackAction?
    /// "<workspace> · Signed in as you", when signed in.
    let workspaceLine: String?
    /// Plain reason the Mark read control is unavailable, when it is.
    let markReadNote: String?
    let items: [Item]
    let isSignedIn: Bool

    /// `state` is the latest `slack_state` (nil until one arrives: an older daemon, or not yet);
    /// `source` the status from `fred_state.sources`, used while `state` is absent.
    init(state: SlackState?, source: FredSourceStatus?, in zone: TimeZone, now: Date = Date()) {
        let status = state?.status ?? source ?? FredSourceStatus(source: .slack, state: .notSetUp)
        let hasSlackFrames = state != nil
        let signedIn = FredSlackTabModel.isSignedIn(status)
        isSignedIn = signedIn
        if state == nil && source == nil {
            // A daemon that reports no Slack source at all does not speak Slack: nothing to connect.
            words = "Slack isn't set up on this Mac"
            action = nil
        } else {
            words = FredStateWording.words(status, in: zone, includesRetry: false,
                                           elsewhereHost: state?.elsewhereHost, now: now)
            // Without a `slack_state` the daemon may not speak Slack: no sign-in is offered to a frame it ignores.
            action = hasSlackFrames ? FredStateWording.slackAction(status) : nil
        }
        if signedIn, let name = state?.workspace?.name {
            workspaceLine = "\(name) · Signed in as you"
        } else {
            workspaceLine = nil
        }
        markReadNote = signedIn && state?.markReadAvailable == false ? Self.markReadUnavailableWords : nil
        items = signedIn ? FredSlackTabModel.items(from: state?.conversations ?? []) : []
    }

    /// Signed in means Slack content may show: not signed out, not set up (here or elsewhere), not unknown.
    static func isSignedIn(_ status: FredSourceStatus) -> Bool {
        switch status.state {
        case .signedOut, .notSetUp, .unknown: return false
        case .live, .checked, .catchingUp, .liveOff, .stale, .rateLimited: return true
        }
    }

    /// Sections in order with their headers; rows keep the daemon's order inside a section. A row in a section
    /// this app does not know goes under Channels rather than disappearing.
    static func items(from conversations: [SlackConversationRow]) -> [Item] {
        var out: [Item] = []
        for (section, title) in sectionTitles {
            let rows = conversations.filter { row in
                row.section == section || (section == .channels && row.section == .unknown)
            }
            if !rows.isEmpty { out += [.header(title)] + rows.map { .conversation($0) } }
        }
        return out
    }

    /// DMs show their names; channels show "#name".
    static func displayName(_ row: SlackConversationRow) -> String {
        switch row.kind {
        case .im, .mpim: return row.name
        case .public, .private, .unknown: return "#\(row.name)"
        }
    }

    static func isPrivate(_ row: SlackConversationRow) -> Bool { row.kind == .private }

    /// "<name>, N unread, M mentions" (parts left out when zero), plus "private" and "external".
    static func spokenLabel(_ row: SlackConversationRow) -> String {
        var parts = [displayName(row)]
        if isPrivate(row) { parts.append("private") }
        if row.isExtShared { parts.append("external") }
        if row.unread > 0 { parts.append("\(row.unread) unread") }
        if row.mentions > 0 { parts.append("\(row.mentions) \(row.mentions == 1 ? "mention" : "mentions")") }
        return parts.joined(separator: ", ")
    }

    static func mentionBadge(_ row: SlackConversationRow) -> String? { row.mentions > 0 ? "@\(row.mentions)" : nil }
    static func unreadPill(_ row: SlackConversationRow) -> String? { row.unread > 0 ? "\(row.unread)" : nil }

    /// What a Connect or Sign in press opens, for the header's button.
    static func actionTitle(_ action: FredStateWording.SlackAction) -> String {
        switch action {
        case .connect: return "Connect Slack…"
        case .signIn: return "Sign in…"
        case .retry: return "Retry"
        case .tryAgain: return "Try again"
        }
    }
}

// MARK: - The tab

/// The Slack tab: the state's words with their action, the workspace line, a "⋯" menu with Sign out, and
/// the conversation list in three sections. Nothing here posts, reacts, edits, deletes, uploads, searches,
/// joins or leaves.
final class FredSlackTabView: NSView {

    private(set) var model: FredSlackTabModel
    /// Retry / Try again.
    var onRetry: (() -> Void)?
    /// The conversation chosen in the list (the Needs you row, or a click).
    private(set) var selectedConversationId: String?
    /// Asks "Sign out of Slack?"; the default is an alert sheet on the window. Tests replace it.
    var confirmSignOut: (_ decide: @escaping (Bool) -> Void) -> Void = { $0(false) }
    private(set) var connectSheet: FredSlackConnectController?
    /// The note shown after signing out (where to revoke the app-level token) or after a failed sign-out.
    private(set) var infoText: String?

    private let actions: FredSlackActions?
    private let rows = FredSlackRows()
    private let statusLabel = NSTextField(labelWithString: "")
    private let actionButton = NSButton(title: "", target: nil, action: nil)
    private let menuButton = NSPopUpButton(frame: .zero, pullsDown: true)
    private let workspaceLabel = NSTextField(labelWithString: "")
    private let noteLabel = NSTextField(wrappingLabelWithString: "")
    private let infoLabel = NSTextField(wrappingLabelWithString: "")
    private let placeholder = NSTextField(labelWithString: "")
    private let scroll = NSScrollView()
    let table = FredTable()

    var statusText: String { statusLabel.stringValue }
    var workspaceText: String { workspaceLabel.stringValue }
    var actionTitle: String? { actionButton.isHidden ? nil : actionButton.title }
    var placeholderText: String? { placeholder.isHidden ? nil : placeholder.stringValue }
    var menuTitles: [String] { menuButton.isHidden ? [] : menuButton.itemArray.dropFirst().map(\.title) }
    var showsList: Bool { !scroll.isHidden }

    init(actions: FredSlackActions?) {
        self.actions = actions
        self.model = FredSlackTabModel(state: nil, source: nil, in: .current)
        super.init(frame: .zero)
        setAccessibilityIdentifier("fred.slack.pane")
        wantsLayer = true
        layer?.backgroundColor = nil

        statusLabel.font = .systemFont(ofSize: 11, weight: .semibold)
        statusLabel.textColor = Theme.fg
        statusLabel.lineBreakMode = .byTruncatingTail
        statusLabel.setAccessibilityIdentifier("fred.slack.status")
        actionButton.bezelStyle = .rounded
        actionButton.controlSize = .small
        actionButton.target = self
        actionButton.action = #selector(actionPressed)
        actionButton.setAccessibilityIdentifier("fred.slack.action")
        menuButton.controlSize = .small
        menuButton.bezelStyle = .inline
        menuButton.setAccessibilityIdentifier("fred.slack.menu")
        menuButton.setAccessibilityLabel("Slack options")
        menuButton.addItem(withTitle: "⋯")
        let signOut = NSMenuItem(title: FredSlackTabModel.signOutMenuTitle, action: #selector(signOutChosen), keyEquivalent: "")
        signOut.target = self
        menuButton.menu?.addItem(signOut)
        workspaceLabel.font = .systemFont(ofSize: 11)
        workspaceLabel.textColor = Theme.fgMuted
        workspaceLabel.setAccessibilityIdentifier("fred.slack.workspace")
        for l in [noteLabel, infoLabel] {
            l.font = .systemFont(ofSize: 11)
            l.textColor = Theme.fgMuted
        }
        noteLabel.setAccessibilityIdentifier("fred.slack.markread-note")
        infoLabel.setAccessibilityIdentifier("fred.slack.info")
        placeholder.font = .systemFont(ofSize: 11)
        placeholder.textColor = Theme.fgMuted
        placeholder.stringValue = FredSlackTabModel.selectionPlaceholder
        placeholder.setAccessibilityIdentifier("fred.slack.placeholder")
        placeholder.isHidden = true

        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("fred.slack.col"))
        column.resizingMask = .autoresizingMask
        table.addTableColumn(column)
        table.headerView = nil
        table.rowHeight = 30
        table.intercellSpacing = .zero
        table.selectionHighlightStyle = .regular
        table.allowsEmptySelection = true
        table.backgroundColor = .clear
        table.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        table.dataSource = rows
        table.delegate = rows
        table.setAccessibilityIdentifier("fred.slack.table")
        table.setAccessibilityLabel("Slack list")
        table.onSelectionChange = { [weak self] table in self?.selectionChanged(table) }
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.drawsBackground = false

        for v in [statusLabel, actionButton, menuButton, workspaceLabel, noteLabel, infoLabel, placeholder, scroll] {
            addSubview(v)
        }
        confirmSignOut = { [weak self] decide in self?.presentSignOutConfirmation(decide) }
        apply(model)
    }

    required init?(coder: NSCoder) { fatalError("FredSlackTabView is built in code") }

    override var isFlipped: Bool { true }

    // MARK: Rendering

    /// Redraw from the daemon's state. The list is replaced whole: a signed-out or not-set-up state shows none.
    func render(state: SlackState?, source: FredSourceStatus?, in zone: TimeZone, now: Date) {
        let next = FredSlackTabModel(state: state, source: source, in: zone, now: now)
        // A signed-in state ends the "revoke the app-level token" note: it was about the sign-out before.
        if next.isSignedIn { infoText = nil }
        apply(next)
    }

    private func apply(_ next: FredSlackTabModel) {
        model = next
        statusLabel.stringValue = next.words
        statusLabel.setAccessibilityLabel(next.words)
        actionButton.title = next.action.map(FredSlackTabModel.actionTitle) ?? ""
        actionButton.isHidden = next.action == nil
        menuButton.isHidden = !next.isSignedIn
        workspaceLabel.stringValue = next.workspaceLine ?? ""
        workspaceLabel.isHidden = next.workspaceLine == nil
        noteLabel.stringValue = next.markReadNote ?? ""
        noteLabel.isHidden = next.markReadNote == nil
        infoLabel.stringValue = infoText ?? ""
        infoLabel.isHidden = infoText == nil
        rows.items = next.items
        scroll.isHidden = next.items.isEmpty
        table.reloadData()
        if let id = selectedConversationId { select(conversationId: id) }
        placeholder.isHidden = selectedConversationId == nil || next.items.isEmpty
        needsLayout = true
    }

    /// Select a conversation as the user would (a click, or Enter on a Needs you row). The conversation view
    /// is S1f's; until then the tab says so.
    func select(conversationId id: String) {
        selectedConversationId = id
        placeholder.isHidden = false
        if let row = rows.items.firstIndex(where: {
            if case .conversation(let c) = $0 { return c.id == id } else { return false }
        }) {
            table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
            table.scrollRowToVisible(row)
        }
        needsLayout = true
    }

    private func selectionChanged(_ table: FredTable) {
        guard let item = rows.item(at: table.selectedRow), case .conversation(let c) = item else { return }
        selectedConversationId = c.id
        placeholder.isHidden = false
        needsLayout = true
    }

    // MARK: Actions

    @objc func actionPressed() {
        guard let action = model.action else { return }
        switch action {
        case .connect, .signIn: presentConnectSheet()
        case .retry, .tryAgain: onRetry?()
        }
    }

    /// Open the Connect Slack sheet on the window (or just build it, with no window).
    func presentConnectSheet() {
        guard let actions, connectSheet == nil else { return }
        let sheet = FredSlackConnectController(actions: actions)
        connectSheet = sheet
        sheet.onClose = { [weak self] in self?.connectSheetClosed() }
        window?.beginSheet(sheet.window)
    }

    private func connectSheetClosed() {
        if let sheet = connectSheet, let parent = window, sheet.window.sheetParent === parent {
            parent.endSheet(sheet.window)
        }
        connectSheet = nil
    }

    /// The "⋯" menu's Sign out of Slack…: asks first.
    @objc func signOutChosen() {
        guard let actions else { return }
        confirmSignOut { [weak self] confirmed in
            guard confirmed, let self else { return }
            actions.signOut { [weak self] result in
                guard let self else { return }
                self.infoText = result.ok ? FredSlackTabModel.revokeNotice : FredSlackTabModel.signOutFailedWords
                self.infoLabel.stringValue = self.infoText ?? ""
                self.infoLabel.isHidden = false
                self.needsLayout = true
            }
        }
    }

    /// The default confirmation: an alert sheet on the window.
    func presentSignOutConfirmation(_ decide: @escaping (Bool) -> Void) {
        let alert = NSAlert()
        alert.messageText = FredSlackTabModel.signOutConfirmTitle
        alert.informativeText = FredSlackTabModel.signOutConfirmText
        alert.addButton(withTitle: "Sign out")
        alert.addButton(withTitle: "Cancel")
        guard let window else { decide(false); return }
        alert.beginSheetModal(for: window) { decide($0 == .alertFirstButtonReturn) }
    }

    // MARK: Layout

    override func layout() {
        super.layout()
        let w = bounds.width
        var y: CGFloat = 4
        let menuWidth: CGFloat = menuButton.isHidden ? 0 : 44
        let actionWidth: CGFloat = actionButton.isHidden ? 0 : min(150, max(60, actionButton.intrinsicContentSize.width + 8))
        menuButton.frame = NSRect(x: w - 10 - menuWidth, y: y, width: menuWidth, height: 22)
        actionButton.frame = NSRect(x: w - 10 - menuWidth - (menuWidth > 0 ? 6 : 0) - actionWidth, y: y, width: actionWidth, height: 22)
        let taken = menuWidth + actionWidth + (menuWidth > 0 ? 6 : 0) + (actionWidth > 0 ? 6 : 0)
        statusLabel.frame = NSRect(x: 10, y: y + 3, width: max(0, w - 20 - taken), height: 16)
        y += 28
        func place(_ label: NSTextField, height: CGFloat? = nil) {
            guard !label.isHidden else { label.frame = .zero; return }
            let h = height ?? label.sizeThatFits(NSSize(width: max(0, w - 20), height: .greatestFiniteMagnitude)).height
            label.frame = NSRect(x: 10, y: y, width: max(0, w - 20), height: h)
            y += h + 4
        }
        place(workspaceLabel, height: 16)
        place(noteLabel)
        place(infoLabel)
        let placeholderHeight: CGFloat = placeholder.isHidden ? 0 : 28
        scroll.frame = NSRect(x: 0, y: y, width: w, height: scroll.isHidden ? 0 : max(0, bounds.height - y - placeholderHeight))
        placeholder.frame = NSRect(x: 10, y: bounds.height - placeholderHeight + 6, width: max(0, w - 20), height: placeholderHeight == 0 ? 0 : 16)
    }
}

// MARK: - Rows

final class FredSlackRows: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    var items: [FredSlackTabModel.Item] = []

    func item(at row: Int) -> FredSlackTabModel.Item? { items.indices.contains(row) ? items[row] : nil }

    func numberOfRows(in tableView: NSTableView) -> Int { items.count }

    func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool {
        if case .conversation = items[row] { return true }
        return false
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        if let table = notification.object as? FredTable { table.onSelectionChange?(table) }
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard items.indices.contains(row) else { return nil }
        switch items[row] {
        case .header(let title):
            let cell = (tableView.makeView(withIdentifier: FredSlackHeaderCell.reuseID, owner: nil) as? FredSlackHeaderCell)
                ?? FredSlackHeaderCell()
            cell.configure(title)
            return cell
        case .conversation(let conversation):
            let cell = (tableView.makeView(withIdentifier: FredSlackRowCell.reuseID, owner: nil) as? FredSlackRowCell)
                ?? FredSlackRowCell()
            cell.configure(conversation)
            return cell
        }
    }
}

final class FredSlackHeaderCell: NSTableCellView {
    static let reuseID = NSUserInterfaceItemIdentifier("fred.slack.header.cell")
    private let label = NSTextField(labelWithString: "")

    init() {
        super.init(frame: .zero)
        identifier = Self.reuseID
        label.font = .systemFont(ofSize: 11, weight: .semibold)
        label.textColor = Theme.fgMuted
        label.translatesAutoresizingMaskIntoConstraints = false
        label.setAccessibilityIdentifier("fred.slack.section")
        addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            label.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError("FredSlackHeaderCell is built in code") }

    func configure(_ title: String) {
        label.stringValue = title
        setAccessibilityLabel(title)
        setAccessibilityRole(.staticText)
    }
}

final class FredSlackRowCell: NSTableCellView {
    static let reuseID = NSUserInterfaceItemIdentifier("fred.slack.row.cell")

    private let lock = NSImageView()
    private let name = NSTextField(labelWithString: "")
    private let external = NSTextField(labelWithString: "External")
    private let mention = NSTextField(labelWithString: "")
    private let pill = NSTextField(labelWithString: "")

    init() {
        super.init(frame: .zero)
        identifier = Self.reuseID
        lock.image = NSImage(systemSymbolName: "lock.fill", accessibilityDescription: "Private")
        lock.contentTintColor = Theme.fgMuted
        lock.translatesAutoresizingMaskIntoConstraints = false
        lock.widthAnchor.constraint(equalToConstant: 12).isActive = true
        lock.setAccessibilityIdentifier("fred.slack.row.lock")
        name.lineBreakMode = .byTruncatingTail
        name.textColor = Theme.fg
        name.setAccessibilityIdentifier("fred.slack.row.name")
        name.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        for (label, id) in [(external, "fred.slack.row.external"), (mention, "fred.slack.row.mentions"), (pill, "fred.slack.row.unread")] {
            label.font = .systemFont(ofSize: 10, weight: .semibold)
            label.alignment = .center
            label.wantsLayer = true
            label.layer?.cornerRadius = 7
            label.setAccessibilityIdentifier(id)
            label.setContentHuggingPriority(.required, for: .horizontal)
        }
        external.textColor = Theme.fgMuted
        external.layer?.borderColor = Theme.fgMuted.cgColor
        external.layer?.borderWidth = 1
        mention.textColor = .white
        mention.layer?.backgroundColor = NSColor.systemOrange.cgColor
        pill.textColor = .white
        pill.layer?.backgroundColor = NSColor.systemBlue.cgColor

        let stack = NSStackView(views: [lock, name, external, NSView(), mention, pill])
        stack.orientation = .horizontal
        stack.spacing = 6
        stack.alignment = .centerY
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            stack.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            stack.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
        setAccessibilityElement(true)
        setAccessibilityRole(.row)
    }

    required init?(coder: NSCoder) { fatalError("FredSlackRowCell is built in code") }

    func configure(_ row: SlackConversationRow) {
        name.stringValue = FredSlackTabModel.displayName(row)
        name.font = .systemFont(ofSize: 12, weight: row.unread > 0 ? .bold : .regular)
        lock.isHidden = !FredSlackTabModel.isPrivate(row)
        external.isHidden = !row.isExtShared
        mention.stringValue = FredSlackTabModel.mentionBadge(row) ?? ""
        mention.isHidden = FredSlackTabModel.mentionBadge(row) == nil
        pill.stringValue = FredSlackTabModel.unreadPill(row) ?? ""
        pill.isHidden = FredSlackTabModel.unreadPill(row) == nil
        setAccessibilityLabel(FredSlackTabModel.spokenLabel(row))
    }
}
