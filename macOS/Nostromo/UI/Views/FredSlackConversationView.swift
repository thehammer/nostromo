import AppKit
import NostromoKit

// MARK: - Wording

/// The words the conversation view says. Plain, fixed text: nothing here comes from Slack.
enum FredSlackConversationWording {
    static let markRead = "Mark read"
    static let markingRead = "Marking read…"
    static let markedRead = "Marked read."
    static let markedReadThread = "Marked read in Fred."
    static let threadHelp = "Marks read in Fred only (Slack keeps its own thread state)."
    static let rateLimited = "Slack asked Fred to slow down; try again in a minute."
    static let network = "Couldn't reach Slack."
    static let couldNotMark = "Couldn't mark read."
    static let loading = "Loading…"
    static let couldNotLoad = "Couldn't load this conversation."
    static let noMessages = "No messages."
    static let openInSlack = "Open in Slack"
    static let askFred = "Ask Fred about this…"
    static let closeThread = "Close thread"
    static let sendToFred = "Send to Fred"
    static let cancel = "Cancel"

    /// The one-line note for a refused Mark read (`beyond_newest` is retried once before this is shown).
    static func markReadRefusal(_ reason: SlackRefusal?) -> String {
        switch reason {
        case .rateLimited: return rateLimited
        case .network: return network
        default: return couldNotMark
        }
    }

    static func replies(_ count: Int) -> String { count == 1 ? "1 reply" : "\(count) replies" }
}

// MARK: - State (pure)

/// The messages on screen for one conversation or thread, oldest first, and what paging needs.
struct FredSlackConversationState: Equatable {
    private(set) var messages: [SlackMessageWire] = []
    private(set) var hasMore = false
    /// The newest message the daemon says it showed: what Mark read sends as `up_to_ts`.
    private(set) var newestShownTs: String?
    private(set) var isLoaded = false

    /// The `before` for the next (older) page.
    var oldestTs: String? { messages.first?.ts }

    /// The newest page, replacing whatever was shown.
    mutating func replace(with frame: SlackConversationFrame) {
        messages = frame.messages
        hasMore = frame.hasMore
        newestShownTs = frame.newestShownTs ?? frame.messages.last?.ts
        isLoaded = true
    }

    /// An older page goes above what is shown; a message already shown is not repeated. What was newest stays.
    mutating func prepend(_ frame: SlackConversationFrame) {
        let known = Set(messages.map(\.ts))
        messages = frame.messages.filter { !known.contains($0.ts) } + messages
        hasMore = frame.hasMore
    }

    mutating func clear() { self = FredSlackConversationState() }
}

/// One drawn line of the list: a date header, or a message.
enum FredSlackConversationRow: Equatable {
    case date(String)
    case message(SlackMessageWire)
}

enum FredSlackConversationPresentation {
    /// Messages in order, with a date header before the first message of each day (in `zone`).
    static func rows(_ messages: [SlackMessageWire], in zone: TimeZone) -> [FredSlackConversationRow] {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone
        let formatter = DateFormatter()
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.timeZone = zone
        formatter.dateFormat = "EEEE, MMM d, yyyy"
        var out: [FredSlackConversationRow] = []
        var lastDay: Date?
        for message in messages {
            if let at = message.at, lastDay.map({ !calendar.isDate($0, inSameDayAs: at) }) ?? true {
                out.append(.date(formatter.string(from: at)))
                lastDay = at
            }
            out.append(.message(message))
        }
        return out
    }

    /// "Pat Peer  9:42 am".
    static func headerText(_ message: SlackMessageWire, in zone: TimeZone) -> (name: String, time: String) {
        let name = FredSlackSegments.cleanName(message.userName)
        let time = message.at.map { FredPresentation.clockText($0, in: zone) } ?? ""
        return (name.isEmpty ? "Someone" : name, time)
    }

    /// "📎 <name> · <filetype>": no preview, no download.
    static func fileLine(_ file: SlackFile) -> String {
        let name = FredSlackText.clean(file.name, limit: 120) ?? "file"
        guard let type = FredSlackText.clean(file.filetype, limit: 20) else { return "📎 \(name)" }
        return "📎 \(name) · \(type)"
    }

    /// The reply button's text on a thread parent (not shown inside the thread itself).
    static func repliesText(_ message: SlackMessageWire, inThread: Bool) -> String? {
        guard !inThread, message.replyCount > 0, message.threadTs == message.ts else { return nil }
        return FredSlackConversationWording.replies(message.replyCount)
    }

    /// The conversation or thread's own Open in Slack link; a message's when `message` is given.
    static func openURL(workspace: SlackWorkspace?, conversation: String, threadTs: String?,
                        message: SlackMessageWire? = nil) -> URL? {
        guard let workspace else { return nil }
        if let message {
            return FredSlackLinks.messageURL(domain: workspace.domain, conversation: conversation, ts: message.ts,
                                             threadTs: message.threadTs ?? threadTs)
        }
        if let threadTs {
            return FredSlackLinks.threadURL(domain: workspace.domain, conversation: conversation, threadTs: threadTs)
        }
        return FredSlackLinks.conversationURL(teamId: workspace.teamId, conversation: conversation)
    }

    /// The lines Ask Fred sends: "sender: text", one per message, the text on one line each.
    static func plainLines(_ messages: [SlackMessageWire]) -> [String] {
        messages.map { message in
            let name = FredSlackSegments.cleanName(message.userName)
            var text = FredSlackSegments.plainText(message.segments)
            for file in message.files { text += (text.isEmpty ? "" : " ") + "[file: \(FredSlackText.clean(file.name, limit: 120) ?? "file")]" }
            return "\(name.isEmpty ? "Someone" : name): \(text)"
        }
    }
}

// MARK: - What the view needs

/// What the conversation view is about: the conversation (and thread), and the facts the tab keeps current.
struct FredSlackConversationContext: Equatable {
    var conversationId: String
    /// Already cleaned: "#general", or the DM's names.
    var title: String
    var threadTs: String?
    var workspace: SlackWorkspace?
    var meName: String?
    var markReadAvailable: Bool
    var zone: TimeZone
}

// MARK: - The view

/// One conversation (or one thread): header with Mark read, Open in Slack and Ask Fred, and the messages.
/// Opening one sends only `slack_conversation_request`. Mark read is a person's press (button or ⌘⇧M).
/// Nothing here posts, reacts, edits, deletes, uploads, searches, joins or leaves.
final class FredSlackConversationView: NSView {

    private(set) var context: FredSlackConversationContext
    private(set) var state = FredSlackConversationState()
    /// The message highlighted (and scrolled to) once loaded.
    private(set) var highlightedTs: String?
    private(set) var noteText = ""
    private(set) var statusText = ""
    private(set) var isMarkingRead = false
    private(set) var isLoadingOlder = false
    private(set) var isConfirmingSeed = false
    private(set) var seedErrorText: String?
    /// Opens the thread of a parent message (`thread_ts`).
    var onOpenThread: ((String) -> Void)?
    var onClose: (() -> Void)?
    /// Said when Ask Fred finished: nil = Fred's session took it. The surface announces it.
    var onSeedResult: ((WorkError?) -> Void)?

    var isThread: Bool { context.threadTs != nil }
    var markReadButtonTitle: String { markReadButton.title }
    var markReadIsVisible: Bool { !markReadButton.isHidden }
    var markReadIsEnabled: Bool { markReadButton.isEnabled }
    var helpText: String { helpLabel.isHidden ? "" : helpLabel.stringValue }
    var headerButtonTitles: [String] { [markReadButton, openButton, askButton, closeButton].filter { !$0.isHidden }.map(\.title) }
    var promptText: String {
        get { promptView.string }
        set { promptView.string = newValue }
    }
    var messageViews: [FredSlackMessageView] { rowViews.compactMap { $0 as? FredSlackMessageView } }
    var dateHeaderTexts: [String] { rowViews.compactMap { ($0 as? NSTextField)?.stringValue } }
    let markReadButton = PersonPressButton(title: FredSlackConversationWording.markRead, target: nil, action: nil)
    let openButton = PersonPressButton(title: FredSlackConversationWording.openInSlack, target: nil, action: nil)
    let askButton = PersonPressButton(title: FredSlackConversationWording.askFred, target: nil, action: nil)
    let closeButton = NSButton(title: FredSlackConversationWording.closeThread, target: nil, action: nil)
    let sendButton = PersonPressButton(title: FredSlackConversationWording.sendToFred, target: nil, action: nil)
    let cancelButton = NSButton(title: FredSlackConversationWording.cancel, target: nil, action: nil)

    private let actions: FredSlackActions
    private let gate: PersonGate
    private var generation = 0
    private var didScrollToBottom = false
    private var seedShownAt: TimeInterval?
    private var isSeeding = false
    private var rowViews: [NSView] = []

    private let titleLabel = NSTextField(labelWithString: "")
    private let helpLabel = NSTextField(wrappingLabelWithString: "")
    private let noteLabel = NSTextField(wrappingLabelWithString: "")
    private let statusLabel = NSTextField(labelWithString: "")
    private let scroll = NSScrollView()
    private let document = FredSlackFlippedView()
    private let confirmBox = NSView()
    private let promptScroll = NSScrollView()
    private let promptView = FredPromptTextView()
    private let seedErrorLabel = NSTextField(wrappingLabelWithString: "")

    init(context: FredSlackConversationContext, actions: FredSlackActions, gate: PersonGate = PersonGate(),
         highlight: String? = nil) {
        self.context = context
        self.actions = actions
        self.gate = gate
        self.highlightedTs = highlight
        super.init(frame: NSRect(x: 0, y: 0, width: 500, height: 400))
        build()
        refreshHeader()
    }

    required init?(coder: NSCoder) { fatalError("FredSlackConversationView is built in code") }

    override var isFlipped: Bool { true }

    // MARK: Loading

    /// Ask for the newest page. Nothing but `slack_conversation_request` is sent.
    func load() {
        loadNewest { _ in }
    }

    private func loadNewest(then done: @escaping (Bool) -> Void) {
        generation += 1
        let mine = generation
        statusText = state.isLoaded ? "" : FredSlackConversationWording.loading
        refreshStatus()
        actions.conversation(context.conversationId, context.threadTs, nil) { [weak self] outcome in
            guard let self else { return done(false) }
            guard self.generation == mine else { return done(false) }
            switch outcome {
            case .frame(let frame):
                guard frame.conversation == self.context.conversationId, frame.threadTs == self.context.threadTs else {
                    return done(false)
                }
                self.state.replace(with: frame)
                self.statusText = frame.messages.isEmpty ? FredSlackConversationWording.noMessages : ""
                self.didScrollToBottom = false
                self.rebuildRows(keepingPosition: false)
                done(true)
            case .refused:
                self.statusText = self.state.isLoaded ? "" : FredSlackConversationWording.couldNotLoad
                done(false)
            }
            self.refreshStatus()
        }
    }

    /// The next page up (called when scrolled to the top while `has_more`).
    func loadOlder() {
        guard state.isLoaded, state.hasMore, !isLoadingOlder, let before = state.oldestTs else { return }
        isLoadingOlder = true
        let mine = generation
        actions.conversation(context.conversationId, context.threadTs, before) { [weak self] outcome in
            guard let self else { return }
            self.isLoadingOlder = false
            guard self.generation == mine else { return }
            if case .frame(let frame) = outcome,
               frame.conversation == self.context.conversationId, frame.threadTs == self.context.threadTs {
                self.state.prepend(frame)
                self.rebuildRows(keepingPosition: true)
            }
        }
    }

    /// The tab's facts changed (a new `slack_state`): the header follows; messages stay.
    func update(_ next: FredSlackConversationContext) {
        guard next.conversationId == context.conversationId, next.threadTs == context.threadTs else { return }
        let zoneChanged = next.zone != context.zone || next.meName != context.meName
        context = next
        refreshHeader()
        if zoneChanged { rebuildRows(keepingPosition: true) }
    }

    /// Scroll to `ts` and highlight it (a mention's message). Does nothing for a message not on screen.
    func highlight(ts: String) {
        highlightedTs = ts
        applyHighlight()
    }

    /// Drop everything shown: Slack signed out, or this view was closed. Late answers are ignored.
    func discard() {
        generation += 1
        state.clear()
        for v in rowViews { v.removeFromSuperview() }
        rowViews = []
        isConfirmingSeed = false
        promptView.string = ""
        confirmBox.isHidden = true
        noteText = ""
        statusText = ""
    }

    // MARK: Mark read

    /// The header button. A person's press only: an Accessibility press with VoiceOver off or a programmatic
    /// click sends nothing.
    @objc func markReadPressed() {
        guard gate.permit(button: markReadButton) != nil else { return }
        markRead(retried: false)
    }

    /// ⌘⇧M, for the conversation or thread on screen. False when there was nothing to mark (so the key falls
    /// through); true when the key was this view's, even if a person check refused it.
    func markReadFromKeystroke(_ event: NSEvent) -> Bool {
        guard context.markReadAvailable, state.newestShownTs != nil else { return false }
        guard gate.permit(event: event, control: self) != nil else { return true }
        markRead(retried: false)
        return true
    }

    private func markRead(retried: Bool) {
        guard context.markReadAvailable, !isMarkingRead, let upTo = state.newestShownTs else { return }
        isMarkingRead = true
        noteText = ""
        refreshHeader()
        let mine = generation
        let conversation = context.conversationId, thread = context.threadTs
        actions.markRead(conversation, thread, upTo) { [weak self] result in
            guard let self, self.generation == mine else { return }
            if result.ok {
                self.finishMarkRead(self.isThread ? FredSlackConversationWording.markedReadThread
                                                  : FredSlackConversationWording.markedRead)
            } else if result.reason == .beyondNewest, !retried {
                // New messages arrived since the page was loaded: reload, then try once more with what is shown.
                self.loadNewest { loaded in
                    self.isMarkingRead = false
                    if loaded { self.markRead(retried: true) } else { self.finishMarkRead(FredSlackConversationWording.couldNotMark) }
                }
            } else {
                self.finishMarkRead(FredSlackConversationWording.markReadRefusal(result.reason))
            }
        }
    }

    private func finishMarkRead(_ note: String) {
        isMarkingRead = false
        noteText = note
        refreshHeader()
    }

    // MARK: Open in Slack

    @objc func openInSlackPressed() {
        guard gate.permit(button: openButton) != nil else { return }
        openInSlack()
    }

    /// Open the conversation, or the thread, in the Slack app.
    func openInSlack() {
        guard let url = FredSlackConversationPresentation.openURL(workspace: context.workspace,
                                                                 conversation: context.conversationId,
                                                                 threadTs: context.threadTs) else { return }
        actions.openSlack(url)
    }

    /// Open one message in Slack (its link, with the thread for a reply).
    func openMessageInSlack(_ message: SlackMessageWire) {
        guard let url = FredSlackConversationPresentation.openURL(workspace: context.workspace,
                                                                 conversation: context.conversationId,
                                                                 threadTs: context.threadTs, message: message)
        else { return }
        actions.openSlack(url)
    }

    // MARK: Ask Fred

    /// "Ask Fred about this…": the inline confirmation with the prompt. Nothing is sent until Send.
    @objc func askFredPressed() {
        guard gate.permit(button: askButton) != nil else { return }
        beginSeed()
    }

    func beginSeed() {
        guard state.isLoaded, !state.messages.isEmpty, !isConfirmingSeed else { return }
        promptText = FredDetailPrompts.slackConversation(title: context.title, isThread: isThread,
                                                         lines: FredSlackConversationPresentation.plainLines(state.messages))
        isConfirmingSeed = true
        seedErrorText = nil
        seedErrorLabel.isHidden = true
        seedShownAt = gate.now()
        confirmBox.isHidden = false
        needsLayout = true
        window?.makeFirstResponder(promptView)
    }

    @objc func sendPressed() {
        guard gate.permitConfirmation(button: sendButton, shownAt: seedShownAt) != nil else { return }
        confirmSeed()
    }

    /// Send the (edited) prompt to Fred's session, once. Return in the prompt does this too.
    func confirmSeed() {
        let text = promptText.trimmingCharacters(in: .whitespacesAndNewlines)
        guard isConfirmingSeed, !isSeeding, !text.isEmpty else { return }
        isSeeding = true
        actions.seedFred(promptText) { [weak self] failure in
            guard let self else { return }
            self.isSeeding = false
            self.onSeedResult?(failure)
            if let failure {
                self.seedErrorText = failure.code == "fred_not_running"
                    ? FredDetailView.couldNotSeedNotRunning : "Couldn't send to Fred: \(failure.message)"
                self.seedErrorLabel.stringValue = self.seedErrorText ?? ""
                self.seedErrorLabel.isHidden = false
                self.needsLayout = true
            } else {
                self.closeConfirmation()
            }
        }
    }

    @objc func cancelSeed() {
        guard !isSeeding else { return }
        closeConfirmation()
    }

    private func closeConfirmation() {
        isConfirmingSeed = false
        confirmBox.isHidden = true
        seedShownAt = nil
        promptView.string = ""
        needsLayout = true
    }

    // MARK: Links

    /// A person clicked a safe link in a message: handed on only when it is still `http`, `https` or `mailto`.
    func openMessageLink(_ url: URL) {
        guard FredSlackLinks.isSafeMessageLink(url) else { return }
        actions.openLink(url)
    }

    @objc private func closePressed() { onClose?() }

    // MARK: Rows

    private func rebuildRows(keepingPosition: Bool) {
        let oldHeight = document.frame.height
        let oldOffset = scroll.contentView.bounds.origin.y
        for v in rowViews { v.removeFromSuperview() }
        rowViews = []
        for row in FredSlackConversationPresentation.rows(state.messages, in: context.zone) {
            switch row {
            case .date(let text):
                let label = NSTextField(labelWithString: text)
                label.font = .systemFont(ofSize: 11, weight: .semibold)
                label.textColor = Theme.fgMuted
                label.alignment = .center
                label.setAccessibilityIdentifier("fred.slack.date")
                document.addSubview(label)
                rowViews.append(label)
            case .message(let message):
                let view = FredSlackMessageView(message: message, inThread: isThread, zone: context.zone,
                                                meName: context.meName)
                view.onLink = { [weak self] url in self?.openMessageLink(url) }
                view.onOpenThread = { [weak self] ts in self?.onOpenThread?(ts) }
                view.gate = gate
                document.addSubview(view)
                rowViews.append(view)
            }
        }
        layoutRows()
        if keepingPosition {
            scroll.contentView.scroll(to: NSPoint(x: 0, y: oldOffset + (document.frame.height - oldHeight)))
            scroll.reflectScrolledClipView(scroll.contentView)
        } else if let ts = highlightedTs, messageViews.contains(where: { $0.message.ts == ts }) {
            applyHighlight()
        } else {
            scrollToBottom()
        }
    }

    private func applyHighlight() {
        for view in messageViews { view.isHighlighted = view.message.ts == highlightedTs }
        guard let target = messageViews.first(where: { $0.message.ts == highlightedTs }) else { return }
        didScrollToBottom = true
        let y = max(0, min(target.frame.minY - 8, document.frame.height - scroll.contentView.bounds.height))
        scroll.contentView.scroll(to: NSPoint(x: 0, y: y))
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    private func scrollToBottom() {
        let y = max(0, document.frame.height - scroll.contentView.bounds.height)
        scroll.contentView.scroll(to: NSPoint(x: 0, y: y))
        scroll.reflectScrolledClipView(scroll.contentView)
        didScrollToBottom = true
    }

    @objc private func scrolled() {
        guard didScrollToBottom, scroll.contentView.bounds.origin.y <= 1 else { return }
        loadOlder()
    }

    // MARK: Build

    private func build() {
        setAccessibilityIdentifier(isThread ? "fred.slack.thread" : "fred.slack.conversation")
        titleLabel.font = .systemFont(ofSize: 13, weight: .semibold)
        titleLabel.textColor = Theme.fg
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.setAccessibilityIdentifier("fred.slack.conversation.title")
        let buttons: [(NSButton, String)] = [(markReadButton, "markread"), (openButton, "open"), (askButton, "ask"),
                                             (closeButton, "close"), (sendButton, "seed.send"), (cancelButton, "seed.cancel")]
        for (b, id) in buttons {
            b.bezelStyle = .rounded
            b.controlSize = .small
            b.setAccessibilityIdentifier("fred.slack.\(id)")
        }
        markReadButton.target = self; markReadButton.action = #selector(markReadPressed)
        openButton.target = self; openButton.action = #selector(openInSlackPressed)
        askButton.target = self; askButton.action = #selector(askFredPressed)
        closeButton.target = self; closeButton.action = #selector(closePressed)
        sendButton.target = self; sendButton.action = #selector(sendPressed)
        cancelButton.target = self; cancelButton.action = #selector(cancelSeed)
        closeButton.isHidden = !isThread
        for l in [helpLabel, noteLabel, statusLabel, seedErrorLabel] {
            l.font = .systemFont(ofSize: 11)
            l.textColor = Theme.fgMuted
        }
        seedErrorLabel.textColor = Theme.redSweater
        seedErrorLabel.isHidden = true
        helpLabel.setAccessibilityIdentifier("fred.slack.markread-help")
        noteLabel.setAccessibilityIdentifier("fred.slack.markread-result")
        statusLabel.setAccessibilityIdentifier("fred.slack.conversation.status")

        scroll.documentView = document
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.drawsBackground = false
        scroll.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(self, selector: #selector(scrolled),
                                               name: NSView.boundsDidChangeNotification, object: scroll.contentView)

        promptView.isRichText = false
        promptView.font = .systemFont(ofSize: 12)
        promptView.isAutomaticQuoteSubstitutionEnabled = false
        promptView.onConfirm = { [weak self] in self?.confirmSeed() }
        promptView.onCancel = { [weak self] in self?.cancelSeed() }
        promptView.setAccessibilityIdentifier("fred.slack.seed.prompt")
        promptScroll.documentView = promptView
        promptScroll.hasVerticalScroller = true
        promptView.isVerticallyResizable = true
        promptView.autoresizingMask = [.width]
        confirmBox.wantsLayer = true
        confirmBox.layer?.backgroundColor = Theme.bg.cgColor
        confirmBox.isHidden = true
        for v in [promptScroll, sendButton, cancelButton, seedErrorLabel] { confirmBox.addSubview(v) }

        for v in [titleLabel, markReadButton, openButton, askButton, closeButton, helpLabel, noteLabel, statusLabel,
                  scroll, confirmBox] { addSubview(v) }
    }

    deinit { NotificationCenter.default.removeObserver(self) }

    private func refreshHeader() {
        titleLabel.stringValue = isThread ? "Thread in \(context.title)" : context.title
        markReadButton.isHidden = !context.markReadAvailable
        markReadButton.title = isMarkingRead ? FredSlackConversationWording.markingRead : FredSlackConversationWording.markRead
        markReadButton.isEnabled = !isMarkingRead
        helpLabel.stringValue = FredSlackConversationWording.threadHelp
        helpLabel.isHidden = !(isThread && context.markReadAvailable)
        noteLabel.stringValue = noteText
        noteLabel.isHidden = noteText.isEmpty
        openButton.isEnabled = FredSlackConversationPresentation.openURL(
            workspace: context.workspace, conversation: context.conversationId, threadTs: context.threadTs) != nil
        needsLayout = true
    }

    private func refreshStatus() {
        statusLabel.stringValue = statusText
        statusLabel.isHidden = statusText.isEmpty
        needsLayout = true
    }

    // MARK: Layout

    override func layout() {
        super.layout()
        let w = bounds.width
        var y: CGFloat = 6
        titleLabel.frame = NSRect(x: 10, y: y, width: max(0, w - 20), height: 18)
        y += 24
        var x: CGFloat = 10
        for b in [markReadButton, openButton, askButton, closeButton] where !b.isHidden {
            let bw = b.intrinsicContentSize.width + 4
            b.frame = NSRect(x: x, y: y, width: bw, height: 22)
            x += bw + 6
        }
        y += 28
        func place(_ label: NSTextField) {
            guard !label.isHidden else { label.frame = .zero; return }
            let h = label.sizeThatFits(NSSize(width: max(0, w - 20), height: .greatestFiniteMagnitude)).height
            label.frame = NSRect(x: 10, y: y, width: max(0, w - 20), height: h)
            y += h + 4
        }
        place(helpLabel)
        place(noteLabel)
        place(statusLabel)
        let confirmHeight: CGFloat = confirmBox.isHidden ? 0 : min(200, max(120, bounds.height / 3))
        scroll.frame = NSRect(x: 0, y: y, width: w, height: max(0, bounds.height - y - confirmHeight))
        confirmBox.frame = NSRect(x: 0, y: bounds.height - confirmHeight, width: w, height: confirmHeight)
        if confirmHeight > 0 {
            let errorHeight: CGFloat = seedErrorLabel.isHidden ? 0
                : seedErrorLabel.sizeThatFits(NSSize(width: max(0, w - 20), height: .greatestFiniteMagnitude)).height + 4
            seedErrorLabel.frame = NSRect(x: 10, y: confirmHeight - errorHeight - 30, width: max(0, w - 20), height: errorHeight)
            promptScroll.frame = NSRect(x: 10, y: 4, width: max(0, w - 20), height: max(0, confirmHeight - 40 - errorHeight))
            let by = confirmHeight - 28
            cancelButton.frame = NSRect(x: w - 10 - 70, y: by, width: 70, height: 22)
            sendButton.frame = NSRect(x: w - 10 - 70 - 6 - 100, y: by, width: 100, height: 22)
        }
        layoutRows()
    }

    private func layoutRows() {
        let w = max(0, scroll.contentSize.width)
        var y: CGFloat = 6
        for v in rowViews {
            if let m = v as? FredSlackMessageView {
                let h = m.height(for: w)
                m.frame = NSRect(x: 0, y: y, width: w, height: h)
                y += h
            } else {
                v.frame = NSRect(x: 10, y: y + 4, width: max(0, w - 20), height: 16)
                y += 26
            }
        }
        document.frame = NSRect(x: 0, y: 0, width: w, height: max(y + 6, scroll.contentSize.height))
    }
}

final class FredSlackFlippedView: NSView {
    override var isFlipped: Bool { true }
}

// MARK: - One message

/// A message: sender (bold), time, the text as plain text, files as lines, and "N replies" on a thread
/// parent. A link in the text acts on a person's click only.
final class FredSlackMessageView: NSView {
    let message: SlackMessageWire
    var onLink: ((URL) -> Void)? {
        didSet { body.onLink = onLink }
    }
    var onOpenThread: ((String) -> Void)?
    var gate: PersonGate? {
        didSet { body.gate = gate }
    }
    var isHighlighted = false {
        didSet {
            layer?.backgroundColor = isHighlighted ? Theme.followBlue.withAlphaComponent(0.18).cgColor : nil
        }
    }

    var senderText: String { header.string.components(separatedBy: "  ").first ?? "" }
    var headerText: String { header.string }
    var bodyText: String { body.string }
    var bodyAttributed: NSAttributedString { body.attributedString() }
    var fileLines: [String] { fileLabels.map(\.stringValue) }
    var repliesButtonTitle: String? { repliesButton.isHidden ? nil : repliesButton.title }
    var showsEdited: Bool { bodyText.hasSuffix("(edited)") }
    let body = FredSlackBodyTextView()
    let repliesButton = NSButton(title: "", target: nil, action: nil)

    private let header = FredSlackLabelText()
    private var fileLabels: [NSTextField] = []
    private static let padding: CGFloat = 10

    init(message: SlackMessageWire, inThread: Bool, zone: TimeZone, meName: String?) {
        self.message = message
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 4
        let (name, time) = FredSlackConversationPresentation.headerText(message, in: zone)
        let head = NSMutableAttributedString(string: name, attributes: [
            .font: NSFont.systemFont(ofSize: 12, weight: .bold), .foregroundColor: Theme.fg])
        head.append(NSAttributedString(string: "  \(time)", attributes: [
            .font: NSFont.systemFont(ofSize: 10), .foregroundColor: Theme.fgMuted]))
        header.textStorage?.setAttributedString(head)

        var style = FredSlackSegments.Style()
        style.meName = meName
        let text = NSMutableAttributedString(attributedString: FredSlackSegments.attributed(message.segments, style: style))
        if message.edited {
            text.append(NSAttributedString(string: text.length == 0 ? "(edited)" : " (edited)", attributes: [
                .font: NSFont.systemFont(ofSize: 10), .foregroundColor: Theme.fgMuted]))
        }
        body.textStorage?.setAttributedString(text)

        for file in message.files {
            let l = NSTextField(labelWithString: FredSlackConversationPresentation.fileLine(file))
            l.font = .systemFont(ofSize: 11)
            l.textColor = Theme.fgMuted
            l.lineBreakMode = .byTruncatingMiddle
            l.setAccessibilityIdentifier("fred.slack.file")
            fileLabels.append(l)
            addSubview(l)
        }
        if let replies = FredSlackConversationPresentation.repliesText(message, inThread: inThread) {
            repliesButton.title = replies
            repliesButton.isBordered = false
            repliesButton.font = .systemFont(ofSize: 11, weight: .semibold)
            repliesButton.contentTintColor = Theme.followBlue
            repliesButton.target = self
            repliesButton.action = #selector(repliesPressed)
            repliesButton.setAccessibilityIdentifier("fred.slack.replies")
        } else {
            repliesButton.isHidden = true
        }
        setAccessibilityIdentifier("fred.slack.message")
        addSubview(header)
        addSubview(body)
        addSubview(repliesButton)
    }

    required init?(coder: NSCoder) { fatalError("FredSlackMessageView is built in code") }

    override var isFlipped: Bool { true }

    @objc func repliesPressed() { onOpenThread?(message.threadTs ?? message.ts) }

    func height(for width: CGFloat) -> CGFloat {
        let inner = max(40, width - 2 * Self.padding)
        var h: CGFloat = 4 + 16 + body.textHeight(width: inner) + 4
        h += CGFloat(fileLabels.count) * 16
        if !repliesButton.isHidden { h += 20 }
        return h + 4
    }

    override func layout() {
        super.layout()
        let inner = max(0, bounds.width - 2 * Self.padding)
        var y: CGFloat = 4
        header.frame = NSRect(x: Self.padding, y: y, width: inner, height: 16)
        y += 16
        let bh = body.textHeight(width: inner)
        body.frame = NSRect(x: Self.padding, y: y, width: inner, height: bh)
        y += bh + 4
        for l in fileLabels {
            l.frame = NSRect(x: Self.padding, y: y, width: inner, height: 16)
            y += 16
        }
        if !repliesButton.isHidden { repliesButton.frame = NSRect(x: Self.padding, y: y, width: 120, height: 18) }
    }
}


/// A text view's own storage, layout manager and container (`NSTextView.init(frame:)` is not designated).
private func makeTextContainer() -> NSTextContainer {
    let storage = NSTextStorage()
    let layout = NSLayoutManager()
    storage.addLayoutManager(layout)
    let container = NSTextContainer(size: NSSize(width: 100, height: CGFloat.greatestFiniteMagnitude))
    layout.addTextContainer(container)
    return container
}

/// A single-line non-interactive text (the sender line).
final class FredSlackLabelText: NSTextView {
    init() {
        super.init(frame: .zero, textContainer: makeTextContainer())
        isEditable = false
        isSelectable = false
        drawsBackground = false
        textContainerInset = .zero
        textContainer?.lineFragmentPadding = 0
        textContainer?.maximumNumberOfLines = 1
        textContainer?.lineBreakMode = .byTruncatingTail
    }

    required init?(coder: NSCoder) { fatalError("FredSlackLabelText is built in code") }
}

/// The message text: selectable plain text. A safe link is acted on only by a person's click (a real mouse
/// event in this window, checked by the person gate); nothing is detected, nothing opens by itself.
final class FredSlackBodyTextView: NSTextView {
    var onLink: ((URL) -> Void)?
    var gate: PersonGate?

    init() {
        super.init(frame: .zero, textContainer: makeTextContainer())
        isEditable = false
        isSelectable = true
        isRichText = false
        drawsBackground = false
        textContainerInset = .zero
        textContainer?.lineFragmentPadding = 0
        textContainer?.widthTracksTextView = true
        isAutomaticLinkDetectionEnabled = false
        isAutomaticDataDetectionEnabled = false
        isAutomaticTextReplacementEnabled = false
        setAccessibilityIdentifier("fred.slack.message.body")
    }

    required init?(coder: NSCoder) { fatalError("FredSlackBodyTextView is built in code") }

    /// The height the text needs at `width`.
    func textHeight(width: CGFloat) -> CGFloat {
        guard let storage = textStorage, storage.length > 0 else { return 16 }
        let rect = storage.boundingRect(with: NSSize(width: width, height: .greatestFiniteMagnitude),
                                        options: [.usesLineFragmentOrigin, .usesFontLeading])
        return ceil(rect.height) + 2
    }

    /// The safe link at `point` (view coordinates), if any.
    func safeLink(at point: NSPoint) -> URL? {
        guard let layout = layoutManager, let container = textContainer, let storage = textStorage,
              storage.length > 0 else { return nil }
        let p = NSPoint(x: point.x - textContainerOrigin.x, y: point.y - textContainerOrigin.y)
        var fraction: CGFloat = 0
        let index = layout.characterIndex(for: p, in: container, fractionOfDistanceBetweenInsertionPoints: &fraction)
        let glyph = layout.glyphIndex(for: p, in: container)
        guard layout.boundingRect(forGlyphRange: NSRange(location: glyph, length: 1), in: container).contains(p),
              index < storage.length,
              let text = storage.attribute(FredSlackSegments.linkAttribute, at: index, effectiveRange: nil) as? String
        else { return nil }
        return FredSlackLinks.safeMessageURL(text)
    }

    override func mouseDown(with event: NSEvent) {
        if let url = safeLink(at: convert(event.locationInWindow, from: nil)) {
            if let gate, gate.permit(event: event, control: self) != nil { onLink?(url) }
            return
        }
        super.mouseDown(with: event)
    }
}
