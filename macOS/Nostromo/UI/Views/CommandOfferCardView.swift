import AppKit
import Combine
import CryptoKit

// MARK: - Rules

/// The rules that decide whether an offered command may run on one gesture, as pure functions of its text, the
/// card's font and the width its text has. The daemon enforces the same count rule itself (`offer_needs_review`);
/// the card applies it up front.
///
/// ⌘+click and ⌃Return run an offer at once only when the whole command is visible in full: at most 6 lines,
/// none over 200 characters, nothing collapsed, no line wider than the card's text (a line that would wrap
/// disqualifies), and no character a reader cannot see. Anything else is reviewed first (Shift+click), where
/// the whole text, and the warning for hidden characters, are in front of the operator.
enum CommandOfferRules {
    static let maxLines = 6
    static let maxLineScalars = 200

    enum RunNowVerdict: Equatable {
        case allowed
        /// Not eligible for one gesture; `reason` is the sentence the card shows.
        case needsReview(reason: String)

        var isAllowed: Bool { self == .allowed }
    }

    static let hiddenCharactersReason = "Review first: the command has characters you cannot see."
    static let tooLongReason = "Review first: the command is longer than a card shows in full."
    static let tooWideReason = "Review first: a line is wider than the card, so it would wrap."
    static let notMeasuredReason = "Review first: the card has not been laid out yet."

    /// The lines of `text`, split at `\n` only.
    static func lines(of text: String) -> [Substring] {
        text.split(separator: "\n", omittingEmptySubsequences: false)
    }

    /// Only printable characters and `\n`: no control character (a tab included), no format, bidirectional,
    /// unusual-space, line-separator or default-ignorable character (`RunVisibleText` decides which).
    static func isPrintable(_ text: String) -> Bool {
        text.unicodeScalars.allSatisfy { scalar in
            scalar == "\n" || (scalar != "\t" && RunVisibleText.name(for: scalar) == nil)
        }
    }

    /// At most `maxLines` lines, each at most `maxLineScalars` Unicode scalars (continuations are not joined).
    static func withinDaemonLimits(_ text: String) -> Bool {
        let all = lines(of: text)
        return all.count <= maxLines && all.allSatisfy { $0.unicodeScalars.count <= maxLineScalars }
    }

    /// Whether every line of `text`, typeset in `font`, fits in `width` points (so none wraps).
    static func fitsWidth(_ text: String, font: NSFont, width: CGFloat) -> Bool {
        guard width > 0 else { return false }
        let attributes: [NSAttributedString.Key: Any] = [.font: font, .ligature: 0]
        return lines(of: text).allSatisfy {
            ceil(NSAttributedString(string: String($0), attributes: attributes).size().width) <= width
        }
    }

    static func runNowVerdict(command: String, font: NSFont, width: CGFloat) -> RunNowVerdict {
        guard isPrintable(command) else { return .needsReview(reason: hiddenCharactersReason) }
        guard withinDaemonLimits(command) else { return .needsReview(reason: tooLongReason) }
        guard width > 0 else { return .needsReview(reason: notMeasuredReason) }
        guard fitsWidth(command, font: font, width: width) else { return .needsReview(reason: tooWideReason) }
        return .allowed
    }

    /// Lowercase hex SHA-256 of the UTF-8 bytes of `text`: what a run from an offer sends.
    static func sha256Hex(_ text: String) -> String {
        SHA256.hash(data: Data(text.utf8)).map { String(format: "%02x", $0) }.joined()
    }
}

// MARK: - Binding

/// What a command card needs from its pane: the focus's tag, the two stores, the person-only gate, a clock, the
/// pasteboard and how the review sheet opens. Absent (nil) in a view that is not a pane's transcript: it shows
/// the plain text and copy only. The seams are for tests.
struct CommandOfferBinding {
    var tag: String
    var offers: CommandOfferStore = .shared
    var runs: RunCommandStore = .shared
    var gate: RunCommandGate? = nil
    var now: () -> Date = Date.init
    var copy: (String) -> Void = RunResultCardView.copyToPasteboard
    /// Opens the Run Command sheet pre-filled with the offer (nil: the card's window's `MainLayout` does).
    var presentReview: ((CommandOfferReview, NSView) -> Void)? = nil
    /// Shows a context menu for a Control+click (nil: `NSMenu.popUpContextMenu`).
    var popUpMenu: ((NSMenu, NSEvent, NSView) -> Void)? = nil
}

/// The names of the offered-command tool as a transcript shows it.
enum CommandOfferTool {
    static let names: Set<String> = ["mcp__nostromo__nostromo_offer_command", "mcp__nostromo__nostromo.offer_command"]

    static func isOffer(_ call: ToolCallData) -> Bool { names.contains(call.toolName) }
}

// MARK: - The run icon

/// The run control of a command card: an icon that reacts only to a Shift+click or a ⌘+click of a person, and
/// to nothing else. It forwards mouse events to its card, which decides. A withheld root for app-control
/// (`AppControlAX.isWithheldRoot`): an agent driving the app cannot find it, and no Accessibility press
/// reaches it (the card carries the VoiceOver actions).
final class CommandRunIconView: NSView, TerminalPixelSource {
    static let side: CGFloat = 22
    static let symbol = "play.fill"

    var pixelAreaLabel: String { RunOutputView.hiddenText }

    var onMouseDown: ((NSEvent) -> Void)?
    var onMouseUp: ((NSEvent, _ inside: Bool) -> Void)?
    var onMenu: ((NSEvent) -> NSMenu?)?
    var onRightMouseDown: ((NSEvent) -> Void)?

    private let imageView = NSImageView(frame: .zero)

    override init(frame: NSRect) {
        super.init(frame: NSRect(x: 0, y: 0, width: Self.side, height: Self.side))
        translatesAutoresizingMaskIntoConstraints = false
        imageView.image = NSImage(systemSymbolName: Self.symbol, accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 12, weight: .semibold))
        imageView.contentTintColor = Theme.fg
        imageView.translatesAutoresizingMaskIntoConstraints = false
        addSubview(imageView)
        NSLayoutConstraint.activate([
            widthAnchor.constraint(equalToConstant: Self.side),
            heightAnchor.constraint(equalToConstant: Self.side),
            imageView.centerXAnchor.constraint(equalTo: centerXAnchor),
            imageView.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
        wantsLayer = true
        layer?.cornerRadius = 5
        layer?.backgroundColor = NSColor(white: 1, alpha: 0.08).cgColor
    }

    required init?(coder: NSCoder) { fatalError() }

    /// A click on a window that is not key only activates it: a run never starts from the activating click.
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { false }

    /// The image is not a click target of its own.
    override func hitTest(_ point: NSPoint) -> NSView? {
        bounds.contains(convert(point, from: superview)) ? self : nil
    }

    override func mouseDown(with event: NSEvent) { onMouseDown?(event) }

    override func mouseUp(with event: NSEvent) {
        onMouseUp?(event, bounds.contains(convert(event.locationInWindow, from: nil)))
    }

    override func rightMouseDown(with event: NSEvent) {
        onRightMouseDown?(event)
        super.rightMouseDown(with: event)
    }

    override func menu(for event: NSEvent) -> NSMenu? { onMenu?(event) }

    override func isAccessibilityElement() -> Bool { false }
}

// MARK: - The card

/// An agent's offered command, drawn where its tool call is in the transcript.
///
/// It shows the daemon's record of the offer (found by the call's `tool_use_id`): the whole command in plain
/// monospaced text (hidden characters drawn as badges by `RunVisibleText.visible`; no Markdown, no links, no
/// truncation), the note, "Offered by <agent> · runs in <directory>", a copy icon and, while the offer is
/// live, a run icon. With no record (another surface, an old daemon, not yet paired) it shows the call's own
/// input as plain text with copy only.
///
/// **What a gesture does** (every one passes the person-only gate; a refusal does nothing and is reported):
/// - a plain click on the run icon: nothing;
/// - Shift+click, Return, Space, VoiceOver's default action, the menu's "Review and Run…": the Run Command
///   sheet, pre-filled with exactly the offered text. Nothing runs until Run is pressed there;
/// - ⌘+click, ⌃Return, VoiceOver's "Run now": runs at once, only when the command is visible in full
///   (`CommandOfferRules`); otherwise it says why and runs nothing;
/// - Control+click, right-click, two-finger click: a menu of Copy and Review and Run…, never a run;
/// - a double-click is one gesture; a gesture in the first second the card is on screen does nothing.
///
/// A click is judged by what was under the pointer at mouse-down (the text, its SHA-256, whether it is visible
/// in full) and acts at mouse-up inside the icon, so a replace or relayout between the two cannot change what
/// runs. The run sends the offer id and the SHA-256 of the exact text shown; the daemon runs the text it
/// stored, only if they match.
final class CommandOfferCardView: NSView, WidthPresettable {

    static let commandFont = Theme.monoFont
    static let runTooltip = "Shift+click to review \u{00B7} \u{2318}+click to run now"
    /// How long a card with no record waits before it says "Not runnable here".
    static let noRecordTimeout: TimeInterval = 30
    static let notRunnableHint = "Copy it and use Run Command\u{2026}"
    static let reviewMenuTitle = "Review and Run\u{2026}"
    static let reviewActionName = "Review and run"
    static let runNowActionName = "Run now"

    /// What one gesture was judged on, taken at mouse-down (or key-down).
    struct Snapshot: Equatable {
        let review: CommandOfferReview
        let verdict: CommandOfferRules.RunNowVerdict
    }

    private enum Action { case review, runNow }

    let data: ToolCallData
    let binding: CommandOfferBinding

    let copyButton = NSButton(frame: .zero)
    let runIcon = CommandRunIconView(frame: .zero)
    /// Told when the card's height changed by itself (a state, a result card, a message): the owner re-measures.
    var onHeightChange: (() -> Void)?

    /// What the card shows, for tests and accessibility.
    private(set) var headerText = ""
    private(set) var commandText = ""
    private(set) var noteText: String?
    /// "Expired: session ended", "Expired", "Replaced", "Not runnable here"; nil when none applies.
    private(set) var stateLabelText: String?
    private(set) var hintText: String?
    /// A refusal, or why ⌘+click is off: nothing otherwise.
    private(set) var statusText = ""
    /// "Edited before running" when a run from this card was edited in the review sheet.
    private(set) var editedText: String?
    /// The run icon's tooltip.
    private(set) var runTooltipText = CommandOfferCardView.runTooltip
    /// When the card first reached a window (the one-second guard counts from here).
    private(set) var appearedAt: Date?

    private let headerField = NSTextField(wrappingLabelWithString: "")
    private let commandField = NSTextField(wrappingLabelWithString: "")
    private let noteField = NSTextField(wrappingLabelWithString: "")
    private let stateField = NSTextField(labelWithString: "")
    private let hintField = NSTextField(wrappingLabelWithString: "")
    private let statusField = NSTextField(wrappingLabelWithString: "")
    private let editedField = NSTextField(labelWithString: "")
    private let results: RunCardsStackView
    private let gate: RunCommandGate
    private var cancellables = Set<AnyCancellable>()
    private var occlusionObserver: NSObjectProtocol?
    private var noRecordTimer: Timer?
    private var pending: (snapshot: Snapshot, action: Action)?
    private var lastRequestId: String?
    /// The command the card drew last (what a gesture compares with the daemon's record).
    private var renderedCommand: String?
    private var isBuilt = false

    init(data: ToolCallData, binding: CommandOfferBinding) {
        self.data = data
        self.binding = binding
        self.gate = binding.gate ?? RunCommandGate(store: binding.runs)
        self.results = RunCardsStackView(store: binding.runs)
        super.init(frame: .zero)
        build()
        observeStores()
        render()
        isBuilt = true
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        noRecordTimer?.invalidate()
        if let occlusionObserver { NotificationCenter.default.removeObserver(occlusionObserver) }
    }

    // MARK: - Reading

    /// The daemon's record of this card's offer, if it has one.
    var offer: CommandOffer? {
        data.toolUseId.flatMap { binding.offers.offer(forTag: binding.tag, toolUseId: $0) }
    }

    /// Whether the run icon is there: a live offer, the switch on, the daemon connected.
    var hasRunControl: Bool { !runIcon.isHidden }

    /// What is copied: the offered command, byte for byte; with no record, the call's own input.
    var copyText: String { offer?.command ?? plainText }

    /// The command text a person could run now by one gesture is exactly this; nil with no run control.
    func currentSnapshot() -> Snapshot? { takeSnapshot() }

    /// The result cards under this card.
    var resultCardViews: [RunResultCardView] { results.cardViews }

    private var plainText: String { data.inputFull.isEmpty ? data.inputSummary : data.inputFull }

    // MARK: - Window

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if let occlusionObserver { NotificationCenter.default.removeObserver(occlusionObserver) }
        occlusionObserver = nil
        guard let window else { return }
        if appearedAt == nil { appearedAt = binding.now(); scheduleNoRecordCheck() }
        // Seen again after being off screen: the first second of that counts too.
        occlusionObserver = NotificationCenter.default.addObserver(
            forName: NSWindow.didChangeOcclusionStateNotification, object: window, queue: .main
        ) { [weak self] _ in
            guard let self, let window = self.window, window.occlusionState.contains(.visible) else { return }
            self.appearedAt = self.binding.now()
        }
        refreshAvailability()
    }

    /// The card's own clock moved (the 30 s wait for a record, the one-second guard): redraw.
    func refresh() {
        render()
    }

    private func scheduleNoRecordCheck() {
        noRecordTimer?.invalidate()
        guard offer == nil else { return }
        noRecordTimer = Timer.scheduledTimer(withTimeInterval: Self.noRecordTimeout, repeats: false) { [weak self] _ in
            self?.refresh()
        }
    }

    // MARK: - Layout

    func presetLayoutWidth(_ width: CGFloat) {
        let text = max(1, width - 2 * Self.padding)
        for field in [headerField, commandField, noteField, hintField, statusField] { field.preferredMaxLayoutWidth = text }
    }

    /// The width the command text has: the card's width less its padding (the text fills the stack the padding
    /// frames). Read from the card, not from the label, which is laid out after the card's own `layout()`.
    private var commandTextWidth: CGFloat { max(0, bounds.width - 2 * Self.padding) }

    override func layout() {
        super.layout()
        let text = commandTextWidth
        if text > 0, commandField.preferredMaxLayoutWidth != text {
            for field in [headerField, commandField, noteField, hintField, statusField] { field.preferredMaxLayoutWidth = text }
        }
        // Whether ⌘+click is on depends on the width the text has: a resize re-evaluates.
        refreshAvailability()
    }

    // MARK: - Actions

    /// Open the review sheet for `snapshot` (Shift+click, Return, Space, the default VoiceOver action, the menu).
    /// Internal so tests hand it crafted events. Returns whether the sheet was asked for.
    @discardableResult
    func performReview(_ snapshot: Snapshot, event: NSEvent?, fromMenu: Bool = false) -> Bool {
        guard permitted(event: event, fromMenu: fromMenu) else { return false }
        guard guardPassed() else { return false }
        if let present = binding.presentReview {
            present(snapshot.review, self)
        } else if let layout = window?.contentView as? MainLayout {
            layout.presentOfferReview(snapshot.review)
        } else {
            NSSound.beep()
            return false
        }
        show(status: "")
        return true
    }

    /// Run `snapshot` now (⌘+click, ⌃Return, VoiceOver's "Run now"), only when the whole command is visible in
    /// full. Returns whether a start was sent.
    @discardableResult
    func performRunNow(_ snapshot: Snapshot, event: NSEvent?) -> Bool {
        guard permitted(event: event, fromMenu: false) else { return false }
        guard guardPassed() else { return false }
        guard binding.runs.isConnected else {
            show(status: "Not connected")
            return false
        }
        if case .needsReview(let reason) = snapshot.verdict {
            show(status: reason)
            return false
        }
        let review = snapshot.review
        lastRequestId = binding.runs.startOffer(tag: review.tag, offerId: review.offerId, sha256: review.sha256,
                                                toolUseId: review.toolUseId, agent: review.agent, gesture: .cmdRun)
        show(status: "")
        return true
    }

    func performCopy() {
        binding.copy(copyText)
    }

    private func permitted(event: NSEvent?, fromMenu: Bool) -> Bool {
        gate.permit(fromMenu ? .menu : .run, event: event, control: self, fromMenu: fromMenu)
    }

    /// A gesture in the first second the card is on screen, or the first after offers were switched on again or
    /// the app reconnected, does nothing: a card that appears under the pointer cannot be clicked into running.
    private func guardPassed() -> Bool {
        binding.offers.renderGuardPassed(appearedAt: appearedAt)
    }

    /// The card's state as one gesture will use it, or nil when there is nothing to run.
    private func takeSnapshot() -> Snapshot? {
        guard let offer, binding.offers.canRun, binding.offers.effectiveState(of: offer).isLive,
              renderedCommand == offer.command else { return nil }
        let review = CommandOfferReview(tag: binding.tag, offerId: offer.offerId, toolUseId: offer.toolUseId,
                                        agent: offer.agent, command: offer.command,
                                        sha256: CommandOfferRules.sha256Hex(offer.command), cwd: offer.cwd)
        let verdict = CommandOfferRules.runNowVerdict(command: offer.command, font: Self.commandFont,
                                                      width: max(0, commandTextWidth - Self.cellInset))
        return Snapshot(review: review, verdict: verdict)
    }

    // MARK: - Mouse (on the run icon)

    private func iconMouseDown(_ event: NSEvent) {
        pending = nil
        // Control+click is the secondary click: the menu, never a run.
        if event.modifierFlags.contains(.control) {
            if let menu = makeMenu() { popUp(menu, event) }
            return
        }
        // The second click of a double-click is no gesture of its own.
        guard event.clickCount == 1 else { return }
        let modifiers = event.modifierFlags.intersection([.shift, .command, .option])
        let action: Action
        switch modifiers {
        case [.shift]: action = .review
        case [.command]: action = .runNow
        default: return  // a plain click shows the tooltip and nothing more
        }
        guard let snapshot = takeSnapshot() else { return }
        // The press itself must be a person's too: a click app-control stamped does not begin a gesture that a
        // person's release could finish.
        guard gate.permit(.run, event: event, control: self) else { return }
        pending = (snapshot, action)
    }

    private func iconMouseUp(_ event: NSEvent, inside: Bool) {
        let taken = pending
        pending = nil
        guard let taken, inside else { return }
        switch taken.action {
        case .review: performReview(taken.snapshot, event: event)
        case .runNow: performRunNow(taken.snapshot, event: event)
        }
    }

    private func popUp(_ menu: NSMenu, _ event: NSEvent) {
        if let popUpMenu = binding.popUpMenu { popUpMenu(menu, event, runIcon) } else {
            NSMenu.popUpContextMenu(menu, with: event, for: runIcon)
        }
    }

    // MARK: - Keyboard

    override var acceptsFirstResponder: Bool { true }

    override func keyDown(with event: NSEvent) {
        if event.isARepeat { return }
        let modifiers = event.modifierFlags.intersection([.shift, .control, .option, .command])
        let isReturn = event.keyCode == 36 || event.keyCode == 76
        if isReturn && modifiers == [.control] {
            if let snapshot = takeSnapshot() { performRunNow(snapshot, event: event) }
        } else if (isReturn || event.keyCode == 49) && modifiers.isEmpty {
            if let snapshot = takeSnapshot() { performReview(snapshot, event: event) }
        } else {
            super.keyDown(with: event)
        }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let modifiers = event.modifierFlags.intersection([.shift, .control, .option, .command])
        if event.type == .keyDown, modifiers == [.command], event.charactersIgnoringModifiers == "c",
           window?.firstResponder === self {
            performCopy()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }

    /// Edit ▸ Copy (⌘C) with the card focused.
    @objc func copy(_ sender: Any?) { performCopy() }

    override func drawFocusRingMask() { NSBezierPath(roundedRect: bounds, xRadius: 6, yRadius: 6).fill() }
    override var focusRingMaskBounds: NSRect { bounds }

    // MARK: - Menu (Copy and Review and Run…, never Run now)

    override func menu(for event: NSEvent) -> NSMenu? { makeMenu() }

    func makeMenu() -> NSMenu? {
        let menu = NSMenu(title: "Offered command")
        menu.autoenablesItems = false
        let copy = NSMenuItem(title: "Copy", action: #selector(copyFromMenu(_:)), keyEquivalent: "")
        copy.target = self
        let review = NSMenuItem(title: Self.reviewMenuTitle, action: #selector(reviewFromMenu(_:)), keyEquivalent: "")
        review.target = self
        review.isEnabled = takeSnapshot() != nil
        menu.addItem(copy)
        menu.addItem(review)
        return menu
    }

    @objc private func copyFromMenu(_ sender: Any?) { performCopy() }

    @objc private func reviewFromMenu(_ sender: Any?) {
        guard let snapshot = takeSnapshot() else { return }
        performReview(snapshot, event: NSApp.currentEvent, fromMenu: true)
    }

    @objc private func copyPressed(_ sender: Any?) { performCopy() }

    // MARK: - Accessibility

    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .group }

    /// "Command offered by cody, runs in /Users/dev/app: git status".
    override func accessibilityLabel() -> String? { spokenText }

    override func accessibilityChildren() -> [Any]? {
        var children: [Any] = [copyButton]
        if !results.entries.isEmpty { children.append(results) }
        return children
    }

    override func accessibilityActionNames() -> [NSAccessibility.Action] {
        hasRunControl ? [.press] : []
    }

    /// The default action reviews. It never runs.
    override func accessibilityActionDescription(_ action: NSAccessibility.Action) -> String? {
        action == .press ? Self.reviewActionName : super.accessibilityActionDescription(action)
    }

    /// No event is passed on an Accessibility action: `NSApp.currentEvent` is the last real event of the app,
    /// which another process's Accessibility press can arrive under. With no event the gate allows the action only
    /// while VoiceOver is on (and never while app-control is running a request).
    override func accessibilityPerformPress() -> Bool {
        guard let snapshot = takeSnapshot() else { return false }
        return performReview(snapshot, event: nil)
    }

    override func accessibilityCustomActions() -> [NSAccessibilityCustomAction]? {
        guard hasRunControl else { return nil }
        return [NSAccessibilityCustomAction(name: Self.runNowActionName) { [weak self] in
            guard let self, let snapshot = self.takeSnapshot() else { return false }
            return self.performRunNow(snapshot, event: nil)
        }]
    }

    /// What VoiceOver reads.
    var spokenText: String {
        guard let offer else { return "Command offered, copy only: \(commandText)" }
        var text = "Command offered by \(RunVisibleText.visible(offer.agent)), runs in \(RunVisibleText.visible(offer.cwd)): \(commandText)"
        if let stateLabelText { text += ". \(stateLabelText)" }
        return text
    }

    // MARK: - Building

    private static let padding: CGFloat = 10
    /// A label's cell draws its text 2 pt in from each side.
    private static let cellInset: CGFloat = 4

    private func build() {
        wantsLayer = true
        layer?.backgroundColor = NSColor(white: 0.10, alpha: 1).cgColor
        layer?.cornerRadius = 6
        layer?.borderWidth = 1
        layer?.borderColor = Theme.borderInactive.cgColor
        translatesAutoresizingMaskIntoConstraints = false
        focusRingType = .exterior
        setAccessibilityIdentifier("command-offer-card")

        headerField.font = .systemFont(ofSize: 11, weight: .semibold)
        headerField.textColor = Theme.fgMuted
        headerField.lineBreakMode = .byCharWrapping
        headerField.maximumNumberOfLines = 0
        headerField.isSelectable = false
        headerField.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        headerField.setAccessibilityIdentifier("command-offer-header")

        commandField.lineBreakMode = .byCharWrapping
        commandField.maximumNumberOfLines = 0
        commandField.isSelectable = false  // copy is the icon, ⌘C and the menu
        commandField.setAccessibilityIdentifier("command-offer-command")

        noteField.font = .systemFont(ofSize: 11)
        noteField.textColor = Theme.fgMuted
        noteField.maximumNumberOfLines = 0
        noteField.isSelectable = false
        noteField.setAccessibilityIdentifier("command-offer-note")

        stateField.font = .systemFont(ofSize: 11, weight: .semibold)
        stateField.textColor = Theme.fgMuted
        stateField.setContentHuggingPriority(.required, for: .horizontal)
        stateField.setContentCompressionResistancePriority(.required, for: .horizontal)
        stateField.setAccessibilityIdentifier("command-offer-state")

        hintField.font = .systemFont(ofSize: 11)
        hintField.textColor = Theme.fgMuted
        hintField.maximumNumberOfLines = 0
        hintField.isSelectable = false

        statusField.font = .systemFont(ofSize: 11, weight: .semibold)
        statusField.textColor = .systemOrange
        statusField.maximumNumberOfLines = 0
        statusField.isSelectable = false
        statusField.isHidden = true
        statusField.setAccessibilityIdentifier("command-offer-status")

        editedField.font = .systemFont(ofSize: 11)
        editedField.textColor = Theme.fgMuted
        editedField.setAccessibilityIdentifier("command-offer-edited")
        editedField.isHidden = true

        copyButton.isBordered = false
        copyButton.imagePosition = .imageOnly
        copyButton.image = NSImage(systemSymbolName: "doc.on.doc", accessibilityDescription: "Copy command")?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 13, weight: .regular))
        copyButton.contentTintColor = Theme.fgMuted
        copyButton.toolTip = "Copy command"
        copyButton.refusesFirstResponder = true
        copyButton.target = self
        copyButton.action = #selector(copyPressed(_:))
        copyButton.setAccessibilityLabel("Copy command")
        copyButton.setAccessibilityIdentifier("command-offer-copy")
        copyButton.translatesAutoresizingMaskIntoConstraints = false
        copyButton.setContentHuggingPriority(.required, for: .horizontal)
        NSLayoutConstraint.activate([copyButton.widthAnchor.constraint(equalToConstant: 22),
                                     copyButton.heightAnchor.constraint(equalToConstant: 22)])

        runIcon.setAccessibilityIdentifier("command-offer-run")
        runIcon.onMouseDown = { [weak self] in self?.iconMouseDown($0) }
        runIcon.onMouseUp = { [weak self] event, inside in self?.iconMouseUp(event, inside: inside) }
        runIcon.onMenu = { [weak self] _ in self?.makeMenu() }
        runIcon.onRightMouseDown = { [weak self] _ in self?.pending = nil }

        let top = NSStackView(views: [headerField, stateField, copyButton, runIcon])
        top.orientation = .horizontal
        top.alignment = .centerY
        top.spacing = 8

        results.translatesAutoresizingMaskIntoConstraints = false
        results.isHidden = true

        let root = NSStackView(views: [top, commandField, noteField, hintField, statusField, editedField, results])
        root.orientation = .vertical
        root.alignment = .leading
        root.spacing = 4
        root.translatesAutoresizingMaskIntoConstraints = false
        addSubview(root)
        NSLayoutConstraint.activate([
            root.topAnchor.constraint(equalTo: topAnchor, constant: 7),
            root.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -7),
            root.leadingAnchor.constraint(equalTo: leadingAnchor, constant: Self.padding),
            root.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -Self.padding),
            top.widthAnchor.constraint(equalTo: root.widthAnchor),
            commandField.widthAnchor.constraint(equalTo: root.widthAnchor),
            noteField.widthAnchor.constraint(equalTo: root.widthAnchor),
            hintField.widthAnchor.constraint(equalTo: root.widthAnchor),
            statusField.widthAnchor.constraint(equalTo: root.widthAnchor),
            results.widthAnchor.constraint(equalTo: root.widthAnchor),
        ])
    }

    private func observeStores() {
        binding.offers.changes
            .sink { [weak self] change in
                guard let self else { return }
                switch change {
                case .offers(let tag): if tag == self.binding.tag { self.refresh() }
                case .reset, .availability: self.refresh()
                }
            }
            .store(in: &cancellables)
        binding.runs.changes
            .sink { [weak self] change in self?.handle(change) }
            .store(in: &cancellables)
    }

    private func handle(_ change: RunChange) {
        switch change {
        case .card(_, let tag):
            if tag == nil || tag == binding.tag { refreshResults() }
        case .reset:
            refreshResults()
        case .refused(let refusal):
            guard let id = lastRequestId, refusal.clientRequestId == id else { return }
            lastRequestId = nil
            show(status: RunCommandRefusalText.sentence(for: refusal))
        case .started(let requestId, _):
            if requestId == lastRequestId { lastRequestId = nil }
        case .output:
            break
        }
    }

    // MARK: - Drawing the state

    private func render() {
        let offer = self.offer
        let timedOut = offer == nil && (appearedAt.map { binding.now().timeIntervalSince($0) >= Self.noRecordTimeout } ?? false)
        let state = offer.map { binding.offers.effectiveState(of: $0) }

        if let offer {
            headerText = "Offered by \(RunVisibleText.visible(offer.agent)) \u{00B7} runs in \(RunVisibleText.visible(offer.cwd))"
            commandText = RunVisibleText.visible(offer.command)
            noteText = offer.note.map(RunVisibleText.visible)
            renderedCommand = offer.command
        } else {
            headerText = "Offered command"
            commandText = RunVisibleText.visible(plainText)
            noteText = nil
            renderedCommand = nil
        }
        stateLabelText = Self.label(for: state, noRecordTimedOut: timedOut)
        hintText = stateLabelText == Self.notRunnableText ? Self.notRunnableHint : nil

        headerField.stringValue = headerText
        commandField.attributedStringValue = NSAttributedString(string: commandText, attributes: [
            .font: Self.commandFont, .foregroundColor: Theme.fg, .ligature: 0,
        ])
        noteField.stringValue = noteText ?? ""
        noteField.isHidden = noteText == nil
        stateField.stringValue = stateLabelText ?? ""
        stateField.isHidden = stateLabelText == nil
        hintField.stringValue = hintText ?? ""
        hintField.isHidden = hintText == nil
        setAccessibilityLabel(spokenText)
        refreshResults()
        refreshAvailability()
        if isBuilt { invalidateIntrinsicContentSize() }
    }

    static let notRunnableText = "Not runnable here"

    private static func label(for state: CommandOfferState?, noRecordTimedOut: Bool) -> String? {
        guard let state else { return noRecordTimedOut ? notRunnableText : nil }
        switch state {
        case .expiredSession: return "Expired: session ended"
        case .expired: return "Expired"
        case .replaced: return "Replaced"
        case .notRunnableHere: return notRunnableText
        case .live, .disabled, .unknown: return nil
        }
    }

    /// Whether the run icon is there, and what its tooltip says (⌘+click depends on the width the text has).
    private func refreshAvailability() {
        let snapshot = takeSnapshot()
        if runIcon.isHidden != (snapshot == nil) {
            runIcon.isHidden = snapshot == nil
            // A run control that appears where there was none (a record arriving late, a resend after a
            // reconnect) starts its own first second: a click already on its way must not land on it.
            if snapshot != nil { appearedAt = window == nil ? nil : binding.now() }
        }
        copyButton.isHidden = false
        if let snapshot {
            switch snapshot.verdict {
            case .allowed: runTooltipText = Self.runTooltip
            case .needsReview(let reason): runTooltipText = "Shift+click to review \u{00B7} \(reason)"
            }
        } else {
            runTooltipText = ""
        }
        runIcon.toolTip = snapshot == nil ? nil : runTooltipText
    }

    private func refreshResults() {
        guard let id = data.toolUseId else { return }
        let entries = binding.runs.entries(forOfferToolUseId: id, tag: binding.tag)
        results.update(entries: entries)
        results.isHidden = entries.isEmpty
        let edited = entries.contains { if case .run(let record) = $0 { return record.offerEdited } else { return false } }
        editedText = edited ? "Edited before running" : nil
        editedField.stringValue = editedText ?? ""
        editedField.isHidden = editedText == nil
        notifyHeight()
    }

    private func show(status: String) {
        guard statusText != status else { return }
        statusText = status
        statusField.stringValue = status
        statusField.isHidden = status.isEmpty
        runIcon.toolTip = runTooltipText.isEmpty ? nil : (status.isEmpty ? runTooltipText : "\(runTooltipText)\n\(status)")
        notifyHeight()
    }

    private func notifyHeight() {
        guard isBuilt else { return }
        invalidateIntrinsicContentSize()
        needsLayout = true
        onHeightChange?()
    }
}
