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
    /// Read a conversation (`thread_ts` for a thread) or the page older than `before`. Reading only.
    var conversation: (_ conversation: String, _ threadTs: String?, _ before: String?,
                       _ completion: @escaping (SlackConversationOutcome) -> Void) -> Void = { _, _, _, completion in
        completion(.refused(SlackResult(requestId: "", op: .conversation, ok: false, reason: .notSignedIn)))
    }
    /// Send `slack_mark_read`. Called only after a person's press.
    var markRead: (_ conversation: String, _ threadTs: String?, _ upToTs: String,
                   _ completion: @escaping (SlackResult) -> Void) -> Void = { _, _, _, completion in
        completion(SlackResult(requestId: "", op: .markRead, ok: false, reason: .notSignedIn))
    }
    /// Hand an Open in Slack link (`FredSlackLinks.isSlackDeepLink`) to the system.
    var openSlack: (URL) -> Void = { _ in }
    /// Send text into Fred's own session. `nil` = accepted.
    var seedFred: (_ text: String, _ completion: @escaping (WorkError?) -> Void) -> Void = { _, completion in
        completion(WorkError(code: "fred_not_running", message: "Fred's session isn't running"))
    }
}

// MARK: - Hostile text

/// Slack names and titles are set by other people (a DM or external-channel name, a message): one plain line,
/// no control, bidi or invisible characters, and a length cap. Everything drawn or spoken goes through here.
enum FredSlackText {
    static let nameLimit = 80
    static let titleLimit = 200

    /// Nil when nothing visible is left.
    static func clean(_ text: String, limit: Int) -> String? { AgentDisplayText.plain(text, limit: limit) }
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
    /// Said when the daemon never answered a sign-out in `signOutTimeout`.
    static let signOutUnknownWords = "Couldn't tell whether Slack signed out. Check the status above, then try again."
    static let signOutTimeout: TimeInterval = 30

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
        if signedIn, let raw = state?.workspace?.name,
           let name = FredSlackText.clean(raw, limit: FredSlackText.nameLimit) {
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
        let name = FredSlackText.clean(row.name, limit: FredSlackText.nameLimit)
        switch row.kind {
        case .im, .mpim: return name ?? "Direct message"
        case .public, .private, .unknown: return name.map { "#\($0)" } ?? "Channel"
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
    /// The open conversation and, beside it, the open thread.
    private(set) var conversationView: FredSlackConversationView?
    private(set) var threadView: FredSlackConversationView?
    /// Ask Fred finished (nil = accepted): the surface announces it.
    var onSeedResult: ((WorkError?) -> Void)?
    private var lastState: SlackState?
    private var zone: TimeZone = .current
    /// Asks "Sign out of Slack?"; the default is an alert sheet on the window. Tests replace it.
    var confirmSignOut: (_ decide: @escaping (Bool) -> Void) -> Void = { $0(false) }
    private(set) var connectSheet: FredSlackConnectController?
    /// The default sign-out confirmation while it is open.
    private(set) var signOutConfirmation: FredSlackSignOutConfirmation?
    private var signOutInFlight = false
    private var signOutAttempt = 0
    private let gate: PersonGate
    /// Runs `fire` after `seconds` on the main thread. Tests replace it with a clock they advance.
    private let schedule: (_ seconds: TimeInterval, _ fire: @escaping () -> Void) -> Void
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
    private let scroll = NSScrollView()
    let table = FredTable()

    var statusText: String { statusLabel.stringValue }
    var workspaceText: String { workspaceLabel.stringValue }
    var actionTitle: String? { actionButton.isHidden ? nil : actionButton.title }
    var menuTitles: [String] { menuButton.isHidden ? [] : menuButton.itemArray.dropFirst().map(\.title) }
    var showsList: Bool { !scroll.isHidden }

    init(actions: FredSlackActions?, gate: PersonGate = PersonGate(),
         schedule: @escaping (TimeInterval, @escaping () -> Void) -> Void = { seconds, fire in
             DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: fire)
         }) {
        self.actions = actions
        self.gate = gate
        self.schedule = schedule
        self.model = FredSlackTabModel(state: nil, source: nil, in: .current)
        super.init(frame: .zero)
        setAccessibilityIdentifier("fred.slack.pane")
        // An accessibility element of its own, so app-control meets it and reads one fixed entry
        // (`AppControlAX.isWithheldRoot`) instead of the conversation names and messages inside.
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Slack")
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

        for v in [statusLabel, actionButton, menuButton, workspaceLabel, noteLabel, infoLabel, scroll] {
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
        lastState = state
        self.zone = zone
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
        if !next.isSignedIn {
            // Signed out or not set up: no conversation content stays in memory.
            closeConversation()
        } else if let id = selectedConversationId {
            if let row = rows.rowIndex(of: id), table.selectedRow != row {
                table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
            }
            refreshViews()
        }
        needsLayout = true
    }

    /// Drop the open conversation and thread, and every message they held.
    func closeConversation() {
        for view in [conversationView, threadView] { view?.discard(); view?.removeFromSuperview() }
        conversationView = nil
        threadView = nil
        selectedConversationId = nil
        table.deselectAll(nil)
    }

    /// Keep the open views' header facts current (name, workspace, whether Mark read exists).
    private func refreshViews() {
        for view in [conversationView, threadView] {
            guard let view, let context = makeContext(conversationId: view.context.conversationId,
                                                      threadTs: view.context.threadTs) else { continue }
            view.update(context)
        }
    }

    private func makeContext(conversationId: String, threadTs: String?) -> FredSlackConversationContext? {
        guard let state = lastState else { return nil }
        let title = state.conversations.first { $0.id == conversationId }.map(FredSlackTabModel.displayName) ?? "Conversation"
        return FredSlackConversationContext(
            conversationId: conversationId, title: title, threadTs: threadTs, workspace: state.workspace,
            meName: state.me?.name, markReadAvailable: state.markReadAvailable, zone: zone)
    }

    /// Select a conversation as the user would (a click, or Enter on a Needs you row) and open it. `highlight`
    /// scrolls to and marks one message (a mention's); `thread` opens that thread beside it. Opening only reads:
    /// nothing is marked read.
    func select(conversationId id: String, highlight: String? = nil, thread: String? = nil) {
        guard model.isSignedIn else { return }
        selectedConversationId = id
        if let row = rows.rowIndex(of: id) {
            table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
            table.scrollRowToVisible(row)
        }
        openConversation(id, highlight: highlight)
        if let thread { openThread(thread) }
    }

    private func selectionChanged(_ table: FredTable) {
        guard let item = rows.item(at: table.selectedRow), case .conversation(let c) = item else { return }
        selectedConversationId = c.id
        openConversation(c.id, highlight: nil)
    }

    private func openConversation(_ id: String, highlight: String?) {
        if let existing = conversationView, existing.context.conversationId == id {
            if let highlight { existing.highlight(ts: highlight) }
            return
        }
        guard let actions, let context = makeContext(conversationId: id, threadTs: nil) else { return }
        closeThread()
        conversationView?.discard()
        conversationView?.removeFromSuperview()
        let view = FredSlackConversationView(context: context, actions: actions, gate: gate, highlight: highlight)
        view.onOpenThread = { [weak self] ts in self?.openThread(ts) }
        view.onSeedResult = { [weak self] failure in self?.onSeedResult?(failure) }
        addSubview(view)
        conversationView = view
        view.load()
        needsLayout = true
    }

    /// The thread whose parent is `ts`, in a split on the right.
    func openThread(_ ts: String) {
        guard let actions, let id = selectedConversationId, conversationView != nil,
              let context = makeContext(conversationId: id, threadTs: ts) else { return }
        if threadView?.context.threadTs == ts { return }
        closeThread()
        let view = FredSlackConversationView(context: context, actions: actions, gate: gate)
        view.onClose = { [weak self] in self?.closeThread() }
        view.onSeedResult = { [weak self] failure in self?.onSeedResult?(failure) }
        addSubview(view)
        threadView = view
        view.load()
        needsLayout = true
    }

    func closeThread() {
        threadView?.discard()
        threadView?.removeFromSuperview()
        threadView = nil
        needsLayout = true
    }

    /// ⌘⇧M: mark the thread read when the keyboard is in it, else the conversation on screen. True when the
    /// key was used (a person check that refused it still uses it); false when nothing is open to mark.
    /// A key typed in another window, or while this tab is hidden or its window is not the key one, is not
    /// this tab's: false, so it falls through and is not swallowed.
    func handleMarkReadKey(_ event: NSEvent) -> Bool {
        guard model.isSignedIn, !isHiddenOrHasHiddenAncestor, let window, window.isKeyWindow,
              event.window === window else { return false }
        var target = conversationView
        if let thread = threadView {
            if let responder = window.firstResponder as? NSView, responder.isDescendant(of: thread) {
                target = thread
            } else if thread.hasDroppedFocus {
                // The keyboard was in a thread message that scrolled away: do not fall back to the conversation.
                thread.refuseMarkReadFocusGone()
                return true
            }
        }
        return target?.markReadFromKeystroke(event) ?? false
    }

    // MARK: Actions

    @objc func actionPressed() {
        guard let action = model.action else { return }
        switch action {
        case .connect, .signIn: presentConnectSheet()
        case .retry, .tryAgain: onRetry?()
        }
    }

    /// Open the Connect Slack sheet on the window. With no window there is nothing to attach it to: nothing is
    /// built, so the next press can open it.
    func presentConnectSheet() {
        guard let actions, connectSheet == nil, let window else { return }
        let sheet = FredSlackConnectController(actions: actions, gate: gate)
        connectSheet = sheet
        sheet.onClose = { [weak self] in self?.connectSheetClosed() }
        window.beginSheet(sheet.window)
    }

    private func connectSheetClosed() {
        if let sheet = connectSheet, let parent = window, sheet.window.sheetParent === parent {
            parent.endSheet(sheet.window)
        }
        connectSheet = nil
    }

    /// The "⋯" menu's Sign out of Slack…: asks first. A second request while one is out is ignored.
    @objc func signOutChosen() {
        guard let actions, !signOutInFlight else { return }
        confirmSignOut { [weak self] confirmed in
            guard confirmed, let self, !self.signOutInFlight else { return }
            self.signOutInFlight = true
            self.signOutAttempt += 1
            let mine = self.signOutAttempt
            self.schedule(FredSlackTabModel.signOutTimeout) { [weak self] in
                guard let self, self.signOutInFlight, self.signOutAttempt == mine else { return }
                self.finishSignOut(FredSlackTabModel.signOutUnknownWords)
            }
            actions.signOut { [weak self] result in
                // After the wait ran out the tab already said it could not tell: the daemon's state shows the outcome.
                guard let self, self.signOutInFlight, self.signOutAttempt == mine else { return }
                self.finishSignOut(result.ok ? FredSlackTabModel.revokeNotice : FredSlackTabModel.signOutFailedWords)
            }
        }
    }

    private func finishSignOut(_ words: String) {
        signOutInFlight = false
        infoText = words
        infoLabel.stringValue = words
        infoLabel.isHidden = false
        needsLayout = true
    }

    /// The default confirmation: a sheet on the window whose Sign out button acts only for a person.
    func presentSignOutConfirmation(_ decide: @escaping (Bool) -> Void) {
        guard let window, signOutConfirmation == nil else { decide(false); return }
        let confirmation = FredSlackSignOutConfirmation(gate: gate)
        signOutConfirmation = confirmation
        confirmation.onDecision = { [weak self, weak confirmation] confirmed in
            if let confirmation, let parent = confirmation.window.sheetParent { parent.endSheet(confirmation.window) }
            self?.signOutConfirmation = nil
            decide(confirmed)
        }
        window.beginSheet(confirmation.window)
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
        let contentHeight = max(0, bounds.height - y)
        if conversationView == nil {
            scroll.frame = NSRect(x: 0, y: y, width: w, height: scroll.isHidden ? 0 : contentHeight)
        } else {
            let listWidth = scroll.isHidden ? 0 : min(260, w * 0.3)
            let threadWidth = threadView == nil ? 0 : min(380, max(260, w * 0.35))
            scroll.frame = NSRect(x: 0, y: y, width: listWidth, height: contentHeight)
            let conversationWidth = max(0, w - listWidth - threadWidth)
            conversationView?.frame = NSRect(x: listWidth, y: y, width: conversationWidth, height: contentHeight)
            threadView?.frame = NSRect(x: listWidth + conversationWidth, y: y, width: threadWidth, height: contentHeight)
        }
    }
}

// MARK: - Sign-out confirmation

/// "Sign out of Slack?": its Sign out button is a `PersonPressButton` behind the person gate, so an
/// Accessibility press with VoiceOver off or a programmatic click decides nothing. Cancel and Esc decline.
final class FredSlackSignOutConfirmation: NSObject {
    let window: NSWindow
    let confirmButton = PersonPressButton(title: "Sign out", target: nil, action: nil)
    let cancelButton = NSButton(title: "Cancel", target: nil, action: nil)
    /// Called once with the decision.
    var onDecision: ((Bool) -> Void)?

    private let gate: PersonGate
    /// When the confirmation went on screen, on the gate's clock: a press before `PersonGate.armDelay` is ignored.
    private let shownAt: TimeInterval
    private var decided = false

    init(gate: PersonGate = PersonGate()) {
        self.gate = gate
        shownAt = gate.now()
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 360, height: 130),
                          styleMask: [.titled], backing: .buffered, defer: true)
        super.init()
        window.isReleasedWhenClosed = false
        window.isRestorable = false
        let title = NSTextField(labelWithString: FredSlackTabModel.signOutConfirmTitle)
        title.font = .systemFont(ofSize: 13, weight: .semibold)
        title.setAccessibilityIdentifier("fred.slack.signout.title")
        let text = NSTextField(wrappingLabelWithString: FredSlackTabModel.signOutConfirmText)
        text.font = .systemFont(ofSize: 12)
        text.setAccessibilityIdentifier("fred.slack.signout.text")
        confirmButton.hasDestructiveAction = true
        confirmButton.target = self
        confirmButton.action = #selector(confirmPressed)
        confirmButton.setAccessibilityIdentifier("fred.slack.signout.confirm")
        cancelButton.target = self
        cancelButton.action = #selector(cancelPressed)
        cancelButton.keyEquivalent = "\u{1b}"
        cancelButton.setAccessibilityIdentifier("fred.slack.signout.cancel")
        let buttons = NSStackView(views: [cancelButton, confirmButton])
        buttons.orientation = .horizontal
        buttons.spacing = 8
        let stack = NSStackView(views: [title, text, buttons])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        stack.edgeInsets = NSEdgeInsets(top: 16, left: 20, bottom: 16, right: 20)
        stack.translatesAutoresizingMaskIntoConstraints = false
        let content = NSView(frame: NSRect(x: 0, y: 0, width: 360, height: 130))
        content.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            stack.topAnchor.constraint(equalTo: content.topAnchor),
            stack.bottomAnchor.constraint(lessThanOrEqualTo: content.bottomAnchor),
            text.widthAnchor.constraint(equalToConstant: 320),
        ])
        window.contentView = content
    }

    /// Only a person's click or key press on the button signs out, once the question has been up for the arm
    /// delay and not as the second click of a double-click; anything else does nothing.
    @objc func confirmPressed() {
        guard gate.permitConfirmation(button: confirmButton, shownAt: shownAt) != nil else { return }
        decide(true)
    }

    @objc func cancelPressed() { decide(false) }

    private func decide(_ confirmed: Bool) {
        guard !decided else { return }
        decided = true
        onDecision?(confirmed)
    }
}

// MARK: - Rows

final class FredSlackRows: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    var items: [FredSlackTabModel.Item] = []

    func item(at row: Int) -> FredSlackTabModel.Item? { items.indices.contains(row) ? items[row] : nil }

    func rowIndex(of conversationId: String) -> Int? {
        items.firstIndex { if case .conversation(let c) = $0 { return c.id == conversationId } else { return false } }
    }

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
