import AppKit
import NostromoKit

// MARK: - Wording

/// The words the conversation view says. Plain, fixed text: nothing here comes from Slack.
enum FredSlackConversationWording {
    static let markRead = "Mark read"
    /// A thread's (always) and a read-only app's conversation Mark read: Fred's own mark, no Slack call.
    static let markReadInFred = "Mark read in Fred"
    static let readOnlyReason = "Slack's own read mark needs another permission; this only marks it read in Fred"
    static let reload = "Reload"
    static let reloadFailed = "Couldn't reload this conversation."
    static let markingRead = "Marking read…"
    static let markedRead = "Marked read."
    static let markedReadThread = "Marked read in Fred."
    static let threadHelp = "Marks read in Fred only (Slack keeps its own thread state)."
    static let rateLimited = "Slack asked Fred to slow down; try again in a minute."
    static let network = "Couldn't reach Slack."
    static let couldNotMark = "Couldn't mark read."
    static let markReadOlder = "That is older than what Slack already shows as read."
    static let focusGone = "The message you were in scrolled out of view. Click in this thread, then press ⌘⇧M again."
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
        case .markReadOlder: return markReadOlder
        default: return couldNotMark
        }
    }

    static func replies(_ count: Int) -> String { count == 1 ? "1 reply" : "\(count) replies" }
}

// MARK: - State (pure)

/// The messages on screen for one conversation or thread, oldest first, and what paging needs.
///
/// Only a fixed window of `windowSize` messages is ever held. Paging back adds an older page at the top and drops
/// the newest messages beyond the window (`hasNewer`); the way forward is a reload of the newest page, which
/// replaces the window (the daemon's request has `before` only), dropping the old end. Memory and the rows built
/// stay bounded however far a person pages.
struct FredSlackConversationState: Equatable {
    /// The most messages held at once.
    static let windowSize = 300

    private(set) var messages: [SlackMessageWire] = []
    private(set) var hasMore = false
    /// Newer messages were dropped from the window to make room for older ones.
    private(set) var hasNewer = false
    /// The high-water mark of what this load has shown: what Mark read sends as `up_to_ts`. Trimming the window
    /// never lowers it (Slack moves its read mark to whatever it is given, so a lower ts would make newer
    /// messages unread); only a reload of the newest page sets it again, and a message that arrives later does
    /// not raise it until a load shows it.
    private(set) var newestShownTs: String?
    private(set) var isLoaded = false

    /// The `before` for the next (older) page.
    var oldestTs: String? { messages.first?.ts }

    /// The newest page, replacing whatever was shown.
    mutating func replace(with frame: SlackConversationFrame) {
        messages = frame.messages
        hasMore = frame.hasMore
        newestShownTs = frame.newestShownTs ?? frame.messages.last?.ts
        hasNewer = false
        isLoaded = true
    }

    /// An older page goes above what is shown; a message already shown is not repeated. Beyond `windowSize` the
    /// newest messages are dropped; Mark read still reaches the high-water mark (the newest ever shown).
    mutating func prepend(_ frame: SlackConversationFrame) {
        let known = Set(messages.map(\.ts))
        messages = frame.messages.filter { !known.contains($0.ts) } + messages
        hasMore = frame.hasMore
        if messages.count > Self.windowSize {
            messages.removeLast(messages.count - Self.windowSize)
            hasNewer = true
        }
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

// MARK: - The text menu

/// The right-click menu of every text view in the conversation: Copy and Select All (Cut and Paste in the
/// editable prompt) and nothing else. No Search With Google, Share…, Services, Look Up or Translate: message
/// text leaves this Mac only through a person pasting it somewhere.
enum FredSlackTextMenu {
    static let readOnlyTitles = ["Copy", "Select All"]
    static let editableTitles = ["Cut", "Copy", "Paste", "Select All"]

    static func make(editable: Bool) -> NSMenu {
        let menu = NSMenu()
        menu.allowsContextMenuPlugIns = false
        func add(_ title: String, _ action: Selector) {
            menu.addItem(NSMenuItem(title: title, action: action, keyEquivalent: ""))
        }
        if editable { add("Cut", #selector(NSText.cut(_:))) }
        add("Copy", #selector(NSText.copy(_:)))
        if editable { add("Paste", #selector(NSText.paste(_:))) }
        add("Select All", #selector(NSText.selectAll(_:)))
        return menu
    }
}

// MARK: - The view

/// One conversation (or one thread): header with Mark read, Open in Slack, Ask Fred and Reload, and the
/// messages. Opening one sends only `slack_conversation_request`. Mark read is a person's press (button or ⌘⇧M).
/// Nothing here posts, reacts, edits, deletes, uploads, searches, joins or leaves.
///
/// Only the rows near the visible part of the list have views; the rest are a height and an offset. With the
/// state's fixed window of messages that keeps both memory and the work per page bounded.
final class FredSlackConversationView: NSView {

    /// How long the daemon may take to answer a conversation request before the view gives up on it.
    static let defaultLoadTimeout: TimeInterval = 20
    /// Rows within this many points of the visible rectangle have views.
    static let rowBuffer: CGFloat = 200

    private(set) var context: FredSlackConversationContext
    private(set) var state = FredSlackConversationState()
    /// The message highlighted (and scrolled to) once loaded.
    private(set) var highlightedTs: String?
    private(set) var noteText = ""
    private(set) var statusText = ""
    private(set) var isMarkingRead = false
    private(set) var isLoadingOlder = false
    /// The keyboard was in a message that scrolled off screen (its view was dropped): ⌘⇧M must not guess.
    /// Holds the responder focus fell to; it counts only while that is still the first responder.
    private weak var droppedFocusResponder: NSResponder?
    private(set) var isConfirmingSeed = false
    private(set) var seedErrorText: String?
    /// When the newest page was last loaded (the injected clock): the conversation is a snapshot from then.
    private(set) var loadedAt: Date?
    /// Opens the thread of a parent message (`thread_ts`).
    var onOpenThread: ((String) -> Void)?
    var onClose: (() -> Void)?
    /// Said when Ask Fred finished: nil = Fred's session took it. The surface announces it.
    var onSeedResult: ((WorkError?) -> Void)?

    var isThread: Bool { context.threadTs != nil }
    /// Mark read only in Fred: a thread always, a conversation when Slack's own mark is not available.
    var marksInFredOnly: Bool { isThread || !context.markReadAvailable }
    var markReadButtonTitle: String { markReadButton.title }
    var markReadIsVisible: Bool { !markReadButton.isHidden }
    var markReadIsEnabled: Bool { markReadButton.isEnabled }
    var helpText: String { helpLabel.isHidden ? "" : helpLabel.stringValue }
    var asOfText: String { asOfLabel.isHidden ? "" : asOfLabel.stringValue }
    var headerButtonTitles: [String] {
        [markReadButton, openButton, askButton, reloadButton, closeButton].filter { !$0.isHidden }.map(\.title)
    }
    var promptText: String {
        get { promptView.string }
        set { promptView.string = newValue }
    }
    /// The prompt's text view, for tests and the person gate.
    var promptTextView: NSTextView { promptView }
    /// The views that exist now: the rows near the visible part of the list.
    var messageViews: [FredSlackMessageView] { rowKeys.compactMap { liveViews[$0] as? FredSlackMessageView } }
    var dateHeaderTexts: [String] { rowKeys.compactMap { (liveViews[$0] as? NSTextField)?.stringValue } }
    /// Rows in the list (a view exists only for those near the visible part) and the views that exist.
    var rowCount: Int { rows.count }
    var liveRowCount: Int { liveViews.count }
    let markReadButton = PersonPressButton(title: FredSlackConversationWording.markRead, target: nil, action: nil)
    let openButton = PersonPressButton(title: FredSlackConversationWording.openInSlack, target: nil, action: nil)
    let askButton = PersonPressButton(title: FredSlackConversationWording.askFred, target: nil, action: nil)
    let reloadButton = PersonPressButton(title: FredSlackConversationWording.reload, target: nil, action: nil)
    let closeButton = NSButton(title: FredSlackConversationWording.closeThread, target: nil, action: nil)
    let sendButton = PersonPressButton(title: FredSlackConversationWording.sendToFred, target: nil, action: nil)
    let cancelButton = NSButton(title: FredSlackConversationWording.cancel, target: nil, action: nil)

    private let actions: FredSlackActions
    private let gate: PersonGate
    private let clock: () -> Date
    private let loadTimeout: TimeInterval
    /// Bumped by `discard`: answers to anything asked before it are ignored.
    private var generation = 0
    /// Bumped by every newest-page load and by its timeout: only the latest load's answer counts.
    private var loadToken = 0
    private var olderToken = 0
    private var loadStartedAt: Date?
    private var olderStartedAt: Date?
    private var loadDone: ((Bool) -> Void)?
    private var didScrollToBottom = false
    private var needsInitialPosition = false
    private var seedShownAt: TimeInterval?
    private var isSeeding = false
    private var rows: [FredSlackConversationRow] = []
    private var rowTops: [CGFloat] = []
    private var rowHeights: [CGFloat] = []
    private var heightCache: [String: CGFloat] = [:]
    private var heightCacheWidth: CGFloat = -1
    /// What identifies each row (a message's ts, a day's header), so a page of older messages keeps the views
    /// of the rows it did not change.
    private var rowKeys: [String] = []
    private var liveViews: [String: NSView] = [:]

    private let titleLabel = NSTextField(labelWithString: "")
    private let helpLabel = NSTextField(wrappingLabelWithString: "")
    private let asOfLabel = NSTextField(labelWithString: "")
    private let noteLabel = NSTextField(wrappingLabelWithString: "")
    private let statusLabel = NSTextField(labelWithString: "")
    private let scroll = NSScrollView()
    private let document = FredSlackFlippedView()
    private let confirmBox = NSView()
    private let promptScroll = NSScrollView()
    private let promptView = FredPromptTextView()
    private let seedErrorLabel = NSTextField(wrappingLabelWithString: "")

    init(context: FredSlackConversationContext, actions: FredSlackActions, gate: PersonGate = PersonGate(),
         highlight: String? = nil, clock: @escaping () -> Date = Date.init,
         loadTimeout: TimeInterval = FredSlackConversationView.defaultLoadTimeout) {
        self.context = context
        self.actions = actions
        self.gate = gate
        self.clock = clock
        self.loadTimeout = loadTimeout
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
        loadToken += 1
        // An older page still in flight must not land on the page this load replaces (a silent gap).
        olderToken += 1
        isLoadingOlder = false
        olderStartedAt = nil
        let mine = loadToken, gen = generation
        loadStartedAt = clock()
        loadDone = done
        statusText = state.isLoaded ? "" : FredSlackConversationWording.loading
        refreshStatus()
        DispatchQueue.main.asyncAfter(deadline: .now() + loadTimeout) { [weak self] in self?.checkLoadTimeout() }
        actions.conversation(context.conversationId, context.threadTs, nil) { [weak self] outcome in
            guard let self else { return done(false) }
            guard self.generation == gen, self.loadToken == mine else { return done(false) }
            self.loadStartedAt = nil
            self.loadDone = nil
            switch outcome {
            case .frame(let frame):
                guard frame.conversation == self.context.conversationId, frame.threadTs == self.context.threadTs else {
                    return done(false)
                }
                self.state.replace(with: frame)
                // A message may have gained replies or been edited: no height from before this load is trusted.
                self.heightCache = [:]
                self.loadedAt = self.clock()
                self.statusText = frame.messages.isEmpty ? FredSlackConversationWording.noMessages : ""
                self.didScrollToBottom = false
                self.refreshHeader()
                self.rebuildRows(keepingPosition: false, reuseViews: false)
                done(true)
            case .refused:
                self.statusText = self.state.isLoaded ? FredSlackConversationWording.reloadFailed
                                                      : FredSlackConversationWording.couldNotLoad
                done(false)
            }
            self.refreshStatus()
        }
    }

    /// Give up on a request the daemon never answered (the injected clock says how long it has waited): the
    /// view says it couldn't load, a late answer is ignored, and Reload tries again. Called by a timer after
    /// `loadTimeout`; tests call it after moving their clock.
    func checkLoadTimeout() {
        let now = clock()
        if let started = loadStartedAt, now.timeIntervalSince(started) >= loadTimeout {
            loadToken += 1
            loadStartedAt = nil
            statusText = state.isLoaded ? FredSlackConversationWording.reloadFailed : FredSlackConversationWording.couldNotLoad
            refreshStatus()
            let done = loadDone
            loadDone = nil
            done?(false)
        }
        if let started = olderStartedAt, now.timeIntervalSince(started) >= loadTimeout {
            olderToken += 1
            olderStartedAt = nil
            isLoadingOlder = false
        }
    }

    /// The next page up (called when scrolled to the top while `has_more`).
    func loadOlder() {
        guard state.isLoaded, state.hasMore, !isLoadingOlder, let before = state.oldestTs else { return }
        isLoadingOlder = true
        olderToken += 1
        let mine = olderToken, gen = generation
        olderStartedAt = clock()
        DispatchQueue.main.asyncAfter(deadline: .now() + loadTimeout) { [weak self] in self?.checkLoadTimeout() }
        actions.conversation(context.conversationId, context.threadTs, before) { [weak self] outcome in
            guard let self, self.generation == gen, self.olderToken == mine else { return }
            self.isLoadingOlder = false
            self.olderStartedAt = nil
            if case .frame(let frame) = outcome,
               frame.conversation == self.context.conversationId, frame.threadTs == self.context.threadTs {
                self.state.prepend(frame)
                self.rebuildRows(keepingPosition: true, reuseViews: true)
            }
        }
    }

    /// Back at the newest end after paging away from it: the window holds older messages only, so the way
    /// forward is the newest page again (which replaces the window).
    private func loadNewer() {
        guard state.hasNewer, loadStartedAt == nil else { return }
        loadNewest { _ in }
    }

    /// The header's Reload: a person's press only (it costs a Slack request).
    @objc func reloadPressed() {
        guard gate.permit(button: reloadButton) != nil else { return }
        loadNewest { _ in }
    }

    /// The tab's facts changed (a new `slack_state`): the header follows; messages stay.
    func update(_ next: FredSlackConversationContext) {
        guard next.conversationId == context.conversationId, next.threadTs == context.threadTs else { return }
        let zoneChanged = next.zone != context.zone || next.meName != context.meName
        context = next
        refreshHeader()
        if zoneChanged {
            heightCache = [:]
            rebuildRows(keepingPosition: true, reuseViews: false)
        }
    }

    /// Scroll to `ts` and highlight it (a mention's message). Does nothing for a message not on screen.
    func highlight(ts: String) {
        highlightedTs = ts
        applyHighlight()
    }

    /// Drop everything shown: Slack signed out, or this view was closed. Late answers are ignored.
    func discard() {
        generation += 1
        loadStartedAt = nil
        olderStartedAt = nil
        loadDone = nil
        isLoadingOlder = false
        state.clear()
        loadedAt = nil
        for v in liveViews.values { v.removeFromSuperview() }
        liveViews = [:]
        rows = []
        rowTops = []
        rowHeights = []
        rowKeys = []
        heightCache = [:]
        needsInitialPosition = false
        isConfirmingSeed = false
        promptView.string = ""
        confirmBox.isHidden = true
        noteText = ""
        statusText = ""
        refreshHeader()
    }

    // MARK: Mark read

    /// The header button. A person's press only: an Accessibility press with VoiceOver off or a programmatic
    /// click sends nothing.
    @objc func markReadPressed() {
        guard gate.permit(button: markReadButton) != nil else { return }
        markRead(retried: false)
    }

    /// ⌘⇧M, for the conversation or thread on screen. False when there was nothing to mark or the key was typed
    /// in another window (so the key falls through); true when the key was this view's, even if a person check
    /// refused it.
    var hasDroppedFocus: Bool {
        guard let dropped = droppedFocusResponder, let window else { return false }
        return window.firstResponder === dropped
    }

    /// ⌘⇧M when the keyboard had been in a message here that scrolled away: say so, mark nothing.
    func refuseMarkReadFocusGone() {
        noteText = FredSlackConversationWording.focusGone
        refreshHeader()
    }

    func markReadFromKeystroke(_ event: NSEvent) -> Bool {
        guard state.newestShownTs != nil, let window, event.window === window else { return false }
        guard gate.permit(event: event, control: self) != nil else { return true }
        markRead(retried: false)
        return true
    }

    private func markRead(retried: Bool) {
        guard !isMarkingRead, let upTo = state.newestShownTs else { return }
        isMarkingRead = true
        noteText = ""
        refreshHeader()
        let mine = generation
        let conversation = context.conversationId, thread = context.threadTs
        actions.markRead(conversation, thread, upTo) { [weak self] result in
            guard let self, self.generation == mine else { return }
            if result.ok {
                self.finishMarkRead(self.marksInFredOnly ? FredSlackConversationWording.markedReadThread
                                                         : FredSlackConversationWording.markedRead)
            } else if result.reason == .markReadUnavailable {
                // Slack was not asked (no write permission); the daemon kept Fred's own mark.
                self.finishMarkRead(FredSlackConversationWording.markedReadThread)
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
        open(url)
    }

    /// Open one message in Slack (its link, with the thread for a reply).
    func openMessageInSlack(_ message: SlackMessageWire) {
        guard let url = FredSlackConversationPresentation.openURL(workspace: context.workspace,
                                                                 conversation: context.conversationId,
                                                                 threadTs: context.threadTs, message: message)
        else { return }
        open(url)
    }

    /// Only this workspace's own Open in Slack shapes reach the system.
    private func open(_ url: URL) {
        guard FredSlackLinks.isSlackDeepLink(url, workspace: context.workspace) else { return }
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

    /// Return typed in the prompt: sends only for a person's key (a key-down, not a repeat, not app-control's,
    /// fresh, in this window) after the confirmation has been on screen for the arm delay.
    func promptReturnPressed(_ event: NSEvent) {
        guard gate.permitConfirmation(returnKey: event, control: promptView, shownAt: seedShownAt) != nil else { return }
        confirmSeed()
    }

    /// Send the (edited) prompt to Fred's session, once. Reached only through `sendPressed` and
    /// `promptReturnPressed`, which check for a person.
    private func confirmSeed() {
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

    @objc private func closePressed() { onClose?() }

    // MARK: Rows

    /// Recompute the rows (a date header before each day's first message) from the window of messages and show
    /// views for the visible part only. `keepingPosition`: the row at the top stays where it was.
    private func rebuildRows(keepingPosition: Bool, reuseViews: Bool) {
        let anchor = keepingPosition ? topAnchor() : nil
        rows = FredSlackConversationPresentation.rows(state.messages, in: context.zone)
        rowKeys = rows.map(Self.key)
        let known = Set(state.messages.map(\.ts))
        heightCache = heightCache.filter { known.contains($0.key) }
        let keep = reuseViews ? Set(rowKeys) : []
        for (key, v) in liveViews where !keep.contains(key) {
            v.removeFromSuperview()
            liveViews[key] = nil
        }
        layoutRows(sync: false)
        if let anchor, let index = messageRowIndex(ts: anchor.ts) {
            scrollTo(y: rowTops[index] + anchor.delta)
        } else if scroll.contentSize.height <= 0 {
            // Not laid out yet (an answer that beat the first layout pass): position once it has a height.
            needsInitialPosition = true
        } else {
            positionAfterLoad()
        }
        syncVisibleRows()
    }

    /// A newly loaded conversation shows its highlighted message, else its newest end.
    private func positionAfterLoad() {
        if let ts = highlightedTs, messageRowIndex(ts: ts) != nil { applyHighlight() } else { scrollToBottom() }
    }

    private static func key(_ row: FredSlackConversationRow) -> String {
        switch row {
        case .date(let text): return "d:\(text)"
        case .message(let m): return "m:\(m.ts)"
        }
    }

    private func messageRowIndex(ts: String) -> Int? {
        rows.firstIndex { if case .message(let m) = $0 { return m.ts == ts } else { return false } }
    }

    /// The first message at or below the top of the visible rectangle, and how far the top is below its top.
    private func topAnchor() -> (ts: String, delta: CGFloat)? {
        guard rowTops.count == rows.count else { return nil }
        let offset = scroll.contentView.bounds.origin.y
        let start = rows.indices.first { rowTops[$0] + rowHeights[$0] > offset } ?? 0
        for i in start..<rows.count {
            if case .message(let m) = rows[i] { return (m.ts, offset - rowTops[i]) }
        }
        return nil
    }

    private func scrollTo(y: CGFloat) {
        let top = max(0, min(y, document.frame.height - scroll.contentView.bounds.height))
        scroll.contentView.scroll(to: NSPoint(x: 0, y: top))
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    private func applyHighlight() {
        for view in messageViews { view.isHighlighted = view.message.ts == highlightedTs }
        guard let ts = highlightedTs, let index = messageRowIndex(ts: ts), index < rowTops.count else { return }
        didScrollToBottom = true
        scrollTo(y: rowTops[index] - 8)
        syncVisibleRows()
        for view in messageViews { view.isHighlighted = view.message.ts == highlightedTs }
    }

    private func scrollToBottom() {
        scrollTo(y: document.frame.height)
        didScrollToBottom = true
    }

    @objc private func scrolled() {
        syncVisibleRows()
        // Only a list taller than the view can be scrolled to its top or bottom.
        guard didScrollToBottom, document.frame.height > scroll.contentSize.height + 1 else { return }
        let bounds = scroll.contentView.bounds
        if bounds.origin.y <= 1 {
            loadOlder()
        } else if state.hasNewer, bounds.maxY >= document.frame.height - 1 {
            loadNewer()
        }
    }

    /// Row heights and offsets for the current width; the document's height. Heights are cached per message.
    private func layoutRows(sync: Bool = true) {
        let w = max(0, scroll.contentSize.width)
        if w != heightCacheWidth {
            heightCache = [:]
            heightCacheWidth = w
        }
        var y: CGFloat = 6
        rowTops = []
        rowHeights = []
        rowTops.reserveCapacity(rows.count)
        rowHeights.reserveCapacity(rows.count)
        for row in rows {
            let h: CGFloat
            switch row {
            case .date: h = 26
            case .message(let message):
                if let cached = heightCache[message.ts] {
                    h = cached
                } else {
                    h = FredSlackMessageView.height(for: message, inThread: isThread, meName: context.meName, width: w)
                    heightCache[message.ts] = h
                }
            }
            rowTops.append(y)
            rowHeights.append(h)
            y += h
        }
        document.frame = NSRect(x: 0, y: 0, width: w, height: max(y + 6, scroll.contentSize.height))
        for (index, key) in rowKeys.enumerated() { liveViews[key]?.frame = frame(ofRow: index, width: w) }
        if sync { syncVisibleRows() }
    }

    private func frame(ofRow index: Int, width w: CGFloat) -> NSRect {
        switch rows[index] {
        case .date: return NSRect(x: 10, y: rowTops[index] + 4, width: max(0, w - 20), height: 16)
        case .message: return NSRect(x: 0, y: rowTops[index], width: w, height: rowHeights[index])
        }
    }

    /// Create views for the rows near the visible rectangle and drop the others.
    private func syncVisibleRows() {
        guard rowTops.count == rows.count, rowKeys.count == rows.count else { return }
        let visible = scroll.contentView.bounds
        let low = visible.minY - Self.rowBuffer, high = visible.maxY + Self.rowBuffer
        var wanted = Set<Int>()
        for i in rows.indices where rowTops[i] + rowHeights[i] >= low && rowTops[i] <= high { wanted.insert(i) }
        let wantedKeys = Set(wanted.map { rowKeys[$0] })
        for (key, v) in liveViews where !wantedKeys.contains(key) {
            if let window, let responder = window.firstResponder as? NSView, responder.isDescendant(of: v) {
                // Removing the view moves focus to the window: remember that it was in a message.
                v.removeFromSuperview()
                droppedFocusResponder = window.firstResponder
            } else {
                v.removeFromSuperview()
            }
            liveViews[key] = nil
        }
        let w = max(0, scroll.contentSize.width)
        for index in wanted.sorted() where liveViews[rowKeys[index]] == nil {
            let view: NSView
            switch rows[index] {
            case .date(let text):
                let label = NSTextField(labelWithString: text)
                label.font = .systemFont(ofSize: 11, weight: .semibold)
                label.textColor = Theme.fgMuted
                label.alignment = .center
                label.setAccessibilityIdentifier("fred.slack.date")
                view = label
            case .message(let message):
                let m = FredSlackMessageView(message: message, inThread: isThread, zone: context.zone,
                                             meName: context.meName)
                m.onOpenThread = { [weak self] ts in self?.onOpenThread?(ts) }
                m.isHighlighted = message.ts == highlightedTs
                view = m
            }
            view.frame = frame(ofRow: index, width: w)
            document.addSubview(view)
            liveViews[rowKeys[index]] = view
        }
    }

    // MARK: Build

    private func build() {
        setAccessibilityIdentifier(isThread ? "fred.slack.thread" : "fred.slack.conversation")
        // An accessibility element of its own, so app-control meets it (a plain view is skipped and its
        // children surface in the parent's list) and reads its fixed entry instead of the text.
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Slack conversation")
        titleLabel.font = .systemFont(ofSize: 13, weight: .semibold)
        titleLabel.textColor = Theme.fg
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.setAccessibilityIdentifier("fred.slack.conversation.title")
        let buttons: [(NSButton, String)] = [(markReadButton, "markread"), (openButton, "open"), (askButton, "ask"),
                                             (reloadButton, "reload"), (closeButton, "close"),
                                             (sendButton, "seed.send"), (cancelButton, "seed.cancel")]
        for (b, id) in buttons {
            b.bezelStyle = .rounded
            b.controlSize = .small
            b.setAccessibilityIdentifier("fred.slack.\(id)")
        }
        markReadButton.target = self; markReadButton.action = #selector(markReadPressed)
        openButton.target = self; openButton.action = #selector(openInSlackPressed)
        askButton.target = self; askButton.action = #selector(askFredPressed)
        reloadButton.target = self; reloadButton.action = #selector(reloadPressed)
        closeButton.target = self; closeButton.action = #selector(closePressed)
        sendButton.target = self; sendButton.action = #selector(sendPressed)
        cancelButton.target = self; cancelButton.action = #selector(cancelSeed)
        closeButton.isHidden = !isThread
        for l in [helpLabel, asOfLabel, noteLabel, statusLabel, seedErrorLabel] {
            l.font = .systemFont(ofSize: 11)
            l.textColor = Theme.fgMuted
        }
        seedErrorLabel.textColor = Theme.redSweater
        seedErrorLabel.isHidden = true
        asOfLabel.isHidden = true
        helpLabel.setAccessibilityIdentifier("fred.slack.markread-help")
        asOfLabel.setAccessibilityIdentifier("fred.slack.conversation.asof")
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
        promptView.isAutomaticDataDetectionEnabled = false
        promptView.isAutomaticLinkDetectionEnabled = false
        promptView.limitsMenu = true
        FredSlackTextSafety.turnOffWritingTools(promptView)
        promptView.isAutomaticTextCompletionEnabled = false
        promptView.isAutomaticSpellingCorrectionEnabled = false
        promptView.isContinuousSpellCheckingEnabled = false
        promptView.isAutomaticTextReplacementEnabled = false
        promptView.isGrammarCheckingEnabled = false
        promptView.onConfirmKey = { [weak self] event in self?.promptReturnPressed(event) }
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

        for v in [titleLabel, markReadButton, openButton, askButton, reloadButton, closeButton, helpLabel, asOfLabel,
                  noteLabel, statusLabel, scroll, confirmBox] { addSubview(v) }
    }

    deinit { NotificationCenter.default.removeObserver(self) }

    private func refreshHeader() {
        titleLabel.stringValue = isThread ? "Thread in \(context.title)" : context.title
        markReadButton.isHidden = false
        markReadButton.title = isMarkingRead ? FredSlackConversationWording.markingRead
            : (marksInFredOnly ? FredSlackConversationWording.markReadInFred : FredSlackConversationWording.markRead)
        markReadButton.isEnabled = !isMarkingRead
        helpLabel.stringValue = isThread ? FredSlackConversationWording.threadHelp
            : (context.markReadAvailable ? "" : FredSlackConversationWording.readOnlyReason)
        helpLabel.isHidden = helpLabel.stringValue.isEmpty
        if let loadedAt {
            asOfLabel.stringValue = "as of \(FredPresentation.clockText(loadedAt, in: context.zone))"
            asOfLabel.isHidden = false
        } else {
            asOfLabel.stringValue = ""
            asOfLabel.isHidden = true
        }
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
        for b in [markReadButton, openButton, askButton, reloadButton, closeButton] where !b.isHidden {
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
        place(asOfLabel)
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
        if needsInitialPosition, scroll.contentSize.height > 0 {
            needsInitialPosition = false
            positionAfterLoad()
            syncVisibleRows()
        }
    }
}

final class FredSlackFlippedView: NSView {
    override var isFlipped: Bool { true }
}

// MARK: - One message

/// A message: sender (bold), time, the text as plain text, files as lines, and "N replies" on a thread
/// parent. Nothing in the text is clickable: a link is shown as inert, selectable text.
final class FredSlackMessageView: NSView {
    let message: SlackMessageWire
    var onOpenThread: ((String) -> Void)?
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
    /// Every text view this message draws (the sender line and the body).
    var textViews: [NSTextView] { [header, body] }
    let body = FredSlackBodyTextView.make()
    let repliesButton = NSButton(title: "", target: nil, action: nil)

    private let header = FredSlackLabelText.make()
    private var fileLabels: [NSTextField] = []
    private let inThread: Bool
    private static let padding: CGFloat = 10

    init(message: SlackMessageWire, inThread: Bool, zone: TimeZone, meName: String?) {
        self.message = message
        self.inThread = inThread
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = 4
        let (name, time) = FredSlackConversationPresentation.headerText(message, in: zone)
        let head = NSMutableAttributedString(string: name, attributes: [
            .font: NSFont.systemFont(ofSize: 12, weight: .bold), .foregroundColor: Theme.fg])
        head.append(NSAttributedString(string: "  \(time)", attributes: [
            .font: NSFont.systemFont(ofSize: 10), .foregroundColor: Theme.fgMuted]))
        header.textStorage?.setAttributedString(head)

        body.textStorage?.setAttributedString(Self.bodyText(for: message, meName: meName))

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

    /// The message's text as drawn: its segments, then "(edited)".
    static func bodyText(for message: SlackMessageWire, meName: String?) -> NSAttributedString {
        var style = FredSlackSegments.Style()
        style.meName = meName
        let text = NSMutableAttributedString(attributedString: FredSlackSegments.attributed(message.segments, style: style))
        if message.edited {
            text.append(NSAttributedString(string: text.length == 0 ? "(edited)" : " (edited)", attributes: [
                .font: NSFont.systemFont(ofSize: 10), .foregroundColor: Theme.fgMuted]))
        }
        return text
    }

    /// The height a message needs at `width`, without a view.
    static func height(for message: SlackMessageWire, inThread: Bool, meName: String?, width: CGFloat) -> CGFloat {
        let inner = max(40, width - 2 * padding)
        var h: CGFloat = 4 + 16 + FredSlackBodyTextView.textHeight(of: bodyText(for: message, meName: meName), width: inner) + 4
        h += CGFloat(message.files.count) * 16
        if FredSlackConversationPresentation.repliesText(message, inThread: inThread) != nil { h += 20 }
        return h + 4
    }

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

/// AppKit provides `showWritingTools:` up the responder chain without a declaration `#selector` can name.
@objc private protocol WritingToolsAction {
    func showWritingTools(_ sender: Any?)
}

/// Slack text must not reach Apple Intelligence or a spelling/replacement service that can leave this Mac.
enum FredSlackTextSafety {
    static let showWritingToolsSelector = #selector(WritingToolsAction.showWritingTools(_:))

    static func turnOffWritingTools(_ v: NSTextView) {
        if #available(macOS 15.0, *) { v.writingToolsBehavior = .none }
    }

    static func refusesWritingTools(_ item: NSValidatedUserInterfaceItem) -> Bool {
        item.action == showWritingToolsSelector
    }
}

/// A single-line non-interactive text (the sender line): no selection, no menu.
final class FredSlackLabelText: NSTextView {
    static func make() -> FredSlackLabelText {
        let v = FredSlackLabelText(frame: .zero)
        v.isEditable = false
        v.isSelectable = false
        v.drawsBackground = false
        v.textContainerInset = .zero
        v.textContainer?.lineFragmentPadding = 0
        v.textContainer?.maximumNumberOfLines = 1
        v.textContainer?.lineBreakMode = .byTruncatingTail
        FredSlackTextSafety.turnOffWritingTools(v)
        return v
    }

    override func validateUserInterfaceItem(_ item: NSValidatedUserInterfaceItem) -> Bool {
        FredSlackTextSafety.refusesWritingTools(item) ? false : super.validateUserInterfaceItem(item)
    }

    override func menu(for event: NSEvent) -> NSMenu? { nil }
    override func validRequestor(forSendType sendType: NSPasteboard.PasteboardType?,
                                 returnType: NSPasteboard.PasteboardType?) -> Any? { nil }
    override func quickLook(with event: NSEvent) {}
}

/// The message text: selectable, copyable plain text. Nothing in it is clickable (a link is inert text),
/// nothing is detected, nothing opens by itself, and the right-click menu offers Copy and Select All only: no
/// search, sharing, services or Look Up.
final class FredSlackBodyTextView: NSTextView {

    static func make() -> FredSlackBodyTextView {
        let v = FredSlackBodyTextView(frame: .zero)
        v.isEditable = false
        v.isSelectable = true
        v.isRichText = false
        v.drawsBackground = false
        v.textContainerInset = .zero
        v.textContainer?.lineFragmentPadding = 0
        v.textContainer?.widthTracksTextView = true
        v.isAutomaticLinkDetectionEnabled = false
        v.isAutomaticDataDetectionEnabled = false
        v.isAutomaticTextReplacementEnabled = false
        v.setAccessibilityIdentifier("fred.slack.message.body")
        FredSlackTextSafety.turnOffWritingTools(v)
        return v
    }

    override func validateUserInterfaceItem(_ item: NSValidatedUserInterfaceItem) -> Bool {
        FredSlackTextSafety.refusesWritingTools(item) ? false : super.validateUserInterfaceItem(item)
    }

    /// The height the text needs at `width`.
    func textHeight(width: CGFloat) -> CGFloat {
        guard let storage = textStorage else { return 16 }
        return Self.textHeight(of: storage, width: width)
    }

    static func textHeight(of text: NSAttributedString, width: CGFloat) -> CGFloat {
        guard text.length > 0 else { return 16 }
        let rect = text.boundingRect(with: NSSize(width: width, height: .greatestFiniteMagnitude),
                                     options: [.usesLineFragmentOrigin, .usesFontLeading])
        return ceil(rect.height) + 2
    }

    override func menu(for event: NSEvent) -> NSMenu? { FredSlackTextMenu.make(editable: false) }

    /// No Services (and so no Share…): nothing is a valid requestor.
    override func validRequestor(forSendType sendType: NSPasteboard.PasteboardType?,
                                 returnType: NSPasteboard.PasteboardType?) -> Any? { nil }

    /// Look Up and the three-finger tap's Quick Look do nothing.
    override func quickLook(with event: NSEvent) {}
    override func showDefinition(for attrString: NSAttributedString?, at textBaselineOrigin: NSPoint) {}
}
