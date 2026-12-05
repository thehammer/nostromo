import AppKit

// The right pane of the Stand-up tab: the selected section or item, with an "Open in…" pull-down (⌘O).
// All text is plain strings with fonts and colours only: nothing is parsed as markup and no text is a link.
// Links are opened only when the daemon built them and they pass the allowlist (https; github.com or the
// configured Jira host), through the same opener and web-URL rule as `WorkDetailView`.

final class StandupDetailView: NSView {
    /// Performs an open. Replaceable so tests never launch anything.
    var opener: (WorkOpenTarget) -> Void = WorkDetailView.openWithWorkspace

    /// Called when "Send to agent…" is chosen, with the item's wire id (`standup:<date>:<escaped id>`).
    var onSendToAgent: ((String) -> Void)?
    /// The report text size (see `TeriStandupTab.textScaleSteps`).
    var textScale: Double = 1.0 {
        didSet { if textScale != oldValue { show(selection, day: shownDay, jiraHost: jiraHost, canSend: canSend) } }
    }

    private(set) var openTargets: [WorkOpenTarget] = []
    private(set) var selection: StandupSelection?

    private let textView = NSTextView()
    private let scroll = NSScrollView()
    private let openButton = NSPopUpButton(frame: .zero, pullsDown: true)
    private let sendButton: PersonPressButton = {
        let button = PersonPressButton(frame: .zero)
        button.title = WorkDetailView.sendTitle
        return button
    }()
    /// Whether a press is a person's own (`HumanGesture`): an Accessibility press or a programmatic click is not.
    var permit: (NSView, NSEvent?) -> HumanGestureVerdict = { HumanGesture.permit($1, control: $0) }
    private var shownDay: StandupDay?
    private var jiraHost: String?
    private var canSend = false
    private var isSendPreparing = false

    static let openMenuTitle = "Open in…"

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        setUp()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        setUp()
    }

    // MARK: Public

    /// Show `selection` (nil: the empty pane). `day` supplies the Markdown file; `jiraHost` the link allowlist.
    /// `canSend` is whether the daemon offers Send to agent (`standup_send_v1`).
    func show(_ selection: StandupSelection?, day: StandupDay?, jiraHost: String?, canSend: Bool = false) {
        self.selection = selection
        shownDay = day
        self.jiraHost = jiraHost
        self.canSend = canSend
        openTargets = Self.targets(for: selection, day: day, jiraHost: jiraHost)
        textView.textStorage?.setAttributedString(Self.text(for: selection, scale: CGFloat(textScale)))
        textView.scrollToBeginningOfDocument(nil)
        rebuildMenu()
        updateSendButton()
    }

    /// The id "Send to agent…" would send: an item of an `ok` day, nil otherwise.
    var sendItemId: String? {
        guard canSend, case .item(let item)? = selection, let day = shownDay, day.outcome == .ok else { return nil }
        return StandupItemID.wire(date: day.date, itemId: item.id)
    }

    var isSendVisible: Bool { !sendButton.isHidden }
    var isSendEnabled: Bool { sendButton.isEnabled }
    var sendButtonTitle: String { sendButton.title }

    /// Show (or stop showing) that a send is being prepared.
    func setSendPreparing(_ preparing: Bool) {
        isSendPreparing = preparing
        sendButton.title = preparing ? WorkDetailView.preparingTitle : WorkDetailView.sendTitle
        updateSendButton()
    }

    /// Press the button's action without the gesture gate (tests).
    func pressSend() { send() }

    /// The Send button itself (tests).
    var sendControl: PersonPressButton { sendButton }

    private func updateSendButton() {
        sendButton.isHidden = !canSend
        sendButton.isEnabled = sendItemId != nil && !isSendPreparing
    }

    @objc private func sendPressed() {
        guard case .human = permit(sendButton, sendButton.pressEvent) else { return }
        send()
    }

    private func send() {
        guard let id = sendItemId else { return }
        onSendToAgent?(id)
    }

    var shownText: String { textView.string }

    /// ⌘O: open the first target. False when there is none.
    @discardableResult
    func openPrimary() -> Bool {
        guard let first = openTargets.first else { return false }
        opener(first)
        return true
    }

    /// Open the target at `index` (as if chosen from the menu).
    func open(at index: Int) {
        guard openTargets.indices.contains(index) else { return }
        opener(openTargets[index])
    }

    var menuTitles: [String] { openButton.menu?.items.dropFirst().map(\.title) ?? [] }
    var textViewForTesting: NSTextView { textView }

    // MARK: Targets

    static func targets(for selection: StandupSelection?, day: StandupDay?, jiraHost: String?) -> [WorkOpenTarget] {
        var targets: [WorkOpenTarget] = []
        func link(_ label: String, _ url: URL?) {
            guard let url, WorkDetailView.isWebURL(url), StandupLinkPolicy.isAllowed(url, jiraHost: jiraHost) else { return }
            targets.append(.url(label: label, url: url))
        }
        if case .item(let item)? = selection {
            if let ticket = item.ticket { link("Open \(ticket) in Jira", item.ticketURL) }
            for related in item.related { link("Open \(related.key) in Jira", related.url) }
            for pr in item.prs { link("Open \(pr.label)", pr.url) }
        }
        if selection != nil, let path = day?.mdPath, StandupLinkPolicy.isInsideReportsFolder(path) {
            targets.append(.path(label: "Open the Markdown file", path: path))
        }
        return targets
    }

    // MARK: Text

    static func text(for selection: StandupSelection?, scale: CGFloat = 1) -> NSAttributedString {
        let out = NSMutableAttributedString()
        func add(_ text: String, size baseSize: CGFloat = 13, weight: NSFont.Weight = .regular, color: NSColor = Theme.fg,
                 newline: Bool = true) {
            let size = baseSize * scale
            out.append(NSAttributedString(string: text + (newline ? "\n" : ""), attributes: [
                .font: NSFont.systemFont(ofSize: size, weight: weight), .foregroundColor: color,
            ]))
        }
        switch selection {
        case nil:
            add("Select a section or an item.", color: Theme.fgMuted)
        case .section(let s)?:
            add(StandupDisplay.clean(s.title), size: 16, weight: .bold)
            if let summary = s.summary, !summary.isEmpty { add(StandupDisplay.clean(summary), color: Theme.fgMuted) }
            let flags = s.flags.compactMap(\.words)
            if !flags.isEmpty { add(flags.joined(separator: " · "), size: 12, weight: .medium, color: Theme.amber) }
            add("\(s.count) \(s.count == 1 ? "item" : "items")", size: 12, color: Theme.fgMuted)
        case .item(let item)?:
            add(StandupDisplay.clean(item.headline), size: TeriStandupTab.headlineFontSize + 2, weight: .semibold)
            let flags = item.flagWords
            if !flags.isEmpty { add(flags.joined(separator: " · "), size: 12, weight: .medium, color: Theme.amber) }
            if let line = item.ticketLine, !line.isEmpty { add(StandupDisplay.clean(line), size: 12, color: Theme.fgMuted) }
            if !item.related.isEmpty {
                add("Related: " + item.related.map { StandupDisplay.clean($0.key) }.joined(separator: ", "), size: 12, color: Theme.fgMuted)
            }
            if !item.prs.isEmpty {
                add("Pull requests: " + item.prs.map { StandupDisplay.clean($0.label) }.joined(separator: ", "), size: 12, color: Theme.fgMuted)
            }
            if !item.details.isEmpty { add("") }
            func details(_ nodes: [StandupNode], depth: Int) {
                let indent = String(repeating: "    ", count: depth)
                for node in nodes {
                    if let prefix = node.label?.prefix {
                        let tint: NSColor = node.label == .decision ? Theme.amber
                            : (node.label == .question ? Theme.attention : Theme.fg)
                        out.append(NSAttributedString(string: indent + prefix + " ", attributes: [
                            .font: NSFont.systemFont(ofSize: 12 * scale, weight: .bold), .foregroundColor: tint]))
                        add(StandupDisplay.clean(node.text), size: 12)
                    } else {
                        add(indent + StandupDisplay.clean(node.text), size: 12)
                    }
                    details(node.children, depth: depth + 1)
                }
            }
            details(item.details, depth: 0)
        }
        return out
    }

    // MARK: Build

    private func setUp() {
        textView.isEditable = false
        textView.isSelectable = true
        textView.isRichText = false
        textView.drawsBackground = false
        textView.isAutomaticLinkDetectionEnabled = false
        textView.isAutomaticDataDetectionEnabled = false
        textView.textContainerInset = NSSize(width: 10, height: 10)
        textView.isVerticallyResizable = true
        textView.isHorizontallyResizable = false
        textView.autoresizingMask = [.width]
        textView.textContainer?.widthTracksTextView = true
        textView.setAccessibilityLabel("Stand-up detail")

        scroll.documentView = textView
        scroll.hasVerticalScroller = true
        scroll.drawsBackground = false

        openButton.controlSize = .small
        openButton.setAccessibilityLabel(Self.openMenuTitle)
        sendButton.bezelStyle = .rounded
        sendButton.controlSize = .small
        sendButton.target = self
        sendButton.action = #selector(sendPressed)
        sendButton.isEnabled = false
        sendButton.isHidden = true
        sendButton.setAccessibilityLabel(WorkDetailView.sendTitle)
        sendButton.setAccessibilityHelp("Command Shift S")
        let bar = NSStackView(views: [openButton, sendButton])
        bar.orientation = .horizontal
        bar.edgeInsets = NSEdgeInsets(top: 8, left: 10, bottom: 4, right: 10)

        let column = NSStackView(views: [bar, scroll])
        column.orientation = .vertical
        column.alignment = .leading
        column.spacing = 0
        column.translatesAutoresizingMaskIntoConstraints = false
        addSubview(column)
        NSLayoutConstraint.activate([
            column.topAnchor.constraint(equalTo: topAnchor),
            column.bottomAnchor.constraint(equalTo: bottomAnchor),
            column.leadingAnchor.constraint(equalTo: leadingAnchor),
            column.trailingAnchor.constraint(equalTo: trailingAnchor),
            scroll.widthAnchor.constraint(equalTo: column.widthAnchor),
        ])
        show(nil, day: nil, jiraHost: nil)
    }

    private func rebuildMenu() {
        let menu = NSMenu()
        menu.addItem(NSMenuItem(title: Self.openMenuTitle, action: nil, keyEquivalent: ""))
        for (index, target) in openTargets.enumerated() {
            let item = NSMenuItem(title: target.label, action: #selector(menuChose(_:)), keyEquivalent: "")
            item.tag = index
            item.target = self
            menu.addItem(item)
        }
        openButton.menu = menu
        openButton.isEnabled = !openTargets.isEmpty
    }

    @objc private func menuChose(_ sender: NSMenuItem) { open(at: sender.tag) }
}
