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
    static let scrollIntoViewReason = "Scroll the whole command into view to run it, or Shift+click to review."

    /// How an offered command is drawn, and measured: `font`, forced left to right (Hebrew or Arabic letters
    /// must not reorder a command line: what is drawn is what runs), the same attributes a staged row uses
    /// for an agent's command (`StagingRowView.commandText`).
    static func drawnAttributes(font: NSFont, color: NSColor = Theme.fg) -> [NSAttributedString.Key: Any] {
        let style = NSMutableParagraphStyle()
        style.alignment = .left
        style.baseWritingDirection = .leftToRight
        style.lineBreakMode = .byCharWrapping
        // Left-to-right OVERRIDE (what U+202D does, as an attribute so the command's own text is untouched).
        let override = NSNumber(value: NSWritingDirection.leftToRight.rawValue | (1 << 1))
        return [.font: font, .foregroundColor: color, .ligature: 0, .paragraphStyle: style, .writingDirection: [override]]
    }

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
        let attributes = drawnAttributes(font: font)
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
    /// Whether the system asks for Reduce Motion: no animation, no spinner (a still glyph instead).
    var reduceMotion: () -> Bool = { NSWorkspace.shared.accessibilityDisplayShouldReduceMotion }
}

/// The names of the offered-command tool as a transcript shows it.
enum CommandOfferTool {
    static let names: Set<String> = ["mcp__nostromo__nostromo_offer_command", "mcp__nostromo__nostromo.offer_command"]

    static func isOffer(_ call: ToolCallData) -> Bool { names.contains(call.toolName) }
}

// MARK: - Why a click was refused

/// Every reason the card itself refuses a ⌘+click or ⌃Return (or says an earlier one is still being handled).
/// Each has one sentence in `CommandOfferFeedbackText`; the card keeps the reason as a value, never as text it
/// compares, so rewording a sentence cannot change what the card does.
enum CommandOfferRefusal: Equatable, CaseIterable {
    case guardNotPassed, notWhollyOnScreen, covered, notLive, disabled, changedSinceShown
    case notConnected, olderDaemon, alreadyRun, connectionLost
}

/// What the card's status line (in its withheld outcome area) is showing.
enum CommandOfferStatusLine: Equatable {
    case none
    case refusal(CommandOfferRefusal)
    /// The command cannot run on one gesture: `reason` is the sentence `CommandOfferRules` gives for it.
    case reviewFirst(reason: String)
    /// The daemon refused the start with `code`.
    case daemonRefused(code: String)

    var text: String {
        switch self {
        case .none: return ""
        case .refusal(let reason): return CommandOfferFeedbackText.text(for: reason)
        case .reviewFirst(let reason): return reason
        case .daemonRefused(let code): return CommandOfferFeedbackText.text(forDaemonCode: code) ?? RunCommandRefusalText.fallback
        }
    }
}

/// The one table of sentences for a refused click: the card's own reasons and the daemon's `offer_*` codes.
/// Plain words; none contains the command's text.
enum CommandOfferFeedbackText {
    static let daemonCodes = ["offer_not_live", "offer_wrong_gesture", "offer_needs_review", "offer_too_new",
                              "offer_changed"]

    static func text(for refusal: CommandOfferRefusal) -> String {
        switch refusal {
        case .guardNotPassed: return "Just appeared: try again in a moment"
        case .notWhollyOnScreen: return CommandOfferRules.scrollIntoViewReason
        case .covered: return "Something is covering the command: move it away to run it, or Shift-click to review."
        case .notLive: return "This offer can no longer be run."
        case .disabled: return "Running offered commands is switched off."
        case .changedSinceShown: return "The command changed since it was shown, so nothing ran. Shift-click to review it."
        case .notConnected: return "Not connected"
        case .olderDaemon: return "This daemon is too old for offered commands: update nostromd."
        case .alreadyRun: return "Already run: Shift-click to review and run it again"
        case .connectionLost: return "Connection lost; the command may have started."
        }
    }

    /// The daemon's refusal of an offered command's start; nil for any other code.
    static func text(forDaemonCode code: String) -> String? {
        switch code {
        case "offer_not_live": return "This offer can no longer be run."
        case "offer_wrong_gesture": return "An offered command runs from its card: Shift+click it to review and run it."
        case "offer_needs_review": return "Review first: Shift+click the card to see the whole command."
        case "offer_too_new": return "The offer appeared a moment ago; try again."
        case "offer_changed": return "The command is not the one that was shown, so nothing ran. The card shows what it is now."
        default: return nil
        }
    }
}

/// The hint with the gestures, drawn over the card for a few seconds after a plain click. It is an overlay (the
/// card's height does not change), a withheld root and omitted from app-control (`AppControlAX.isOmitted`): it
/// exists only because a person clicked, so no placeholder of it may be read either. Never a click target.
final class CommandOfferHintBubbleView: NSView, TerminalPixelSource {
    /// A fixed size, shown or not: a screenshot's painted block for it is the same before, during and after a
    /// plain click, so the picture never says that someone clicked.
    static let width: CGFloat = 220
    static let height: CGFloat = 18
    var pixelAreaLabel: String { RunOutputView.hiddenText }
    private(set) var text = ""
    private let label = NSTextField(labelWithString: "")

    override init(frame: NSRect) {
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        wantsLayer = true
        layer?.backgroundColor = NSColor(white: 0.16, alpha: 1).cgColor
        layer?.cornerRadius = 4
        label.font = .systemFont(ofSize: 11)
        label.textColor = Theme.fgMuted
        label.lineBreakMode = .byTruncatingTail
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 6),
            label.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6),
            label.topAnchor.constraint(equalTo: topAnchor, constant: 2),
            label.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -2),
        ])
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    func show(_ text: String) {
        self.text = text
        label.stringValue = text
        isHidden = false
    }

    func hide() {
        text = ""
        label.stringValue = ""
        isHidden = true
    }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }
    override func isAccessibilityElement() -> Bool { false }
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

    /// How the control is drawn. Every state is drawing inside this withheld view: none of them changes a frame,
    /// a text or an accessibility value that app-control can read.
    enum Display: Equatable {
        case normal
        /// The pointer is over it (a colour change only).
        case hover
        /// ⌘ or Shift is down on it, from a person.
        case pressed
        /// A plain click registered (brief).
        case acknowledged
        /// A start was sent and no answer has come: a spinner (a still glyph under Reduce Motion).
        case running
        /// The connection dropped while waiting: the command may have started.
        case lost
    }

    var onMouseDown: ((NSEvent) -> Void)?
    var onMouseUp: ((NSEvent, _ inside: Bool) -> Void)?
    var onMenu: ((NSEvent) -> NSMenu?)?
    var onRightMouseDown: ((NSEvent) -> Void)?

    /// Whether the system asks for Reduce Motion (read when a state is drawn).
    var reduceMotion: () -> Bool = { NSWorkspace.shared.accessibilityDisplayShouldReduceMotion }

    private(set) var display = Display.normal
    /// Disabled while a start is waiting for its answer: it ignores every mouse event.
    var isEnabled = true
    var showsSpinner: Bool { !spinner.isHidden }

    private let imageView = NSImageView(frame: .zero)
    private let spinner = NSProgressIndicator(frame: .zero)
    private var hovering = false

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
        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isIndeterminate = true
        spinner.isDisplayedWhenStopped = false
        spinner.isHidden = true
        spinner.translatesAutoresizingMaskIntoConstraints = false
        spinner.setAccessibilityLabel("Running")
        addSubview(spinner)
        NSLayoutConstraint.activate([
            spinner.centerXAnchor.constraint(equalTo: centerXAnchor),
            spinner.centerYAnchor.constraint(equalTo: centerYAnchor),
            spinner.widthAnchor.constraint(equalToConstant: 14),
            spinner.heightAnchor.constraint(equalToConstant: 14),
        ])
        wantsLayer = true
        layer?.cornerRadius = 5
        draw(.normal)
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect],
                                       owner: self, userInfo: nil))
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Show `state`. A transient state (hover) never replaces a card state (pressed, running, lost).
    func setDisplay(_ state: Display) {
        guard state != display else { return }
        draw(state)
    }

    private func draw(_ state: Display) {
        display = state
        let alpha: CGFloat
        var symbol = Self.symbol
        switch state {
        case .normal: alpha = 0.08
        case .hover: alpha = 0.16
        case .pressed, .acknowledged: alpha = 0.30
        case .running: alpha = 0.08
        case .lost: alpha = 0.08; symbol = "exclamationmark.triangle.fill"
        }
        let spinning = state == .running && !reduceMotion()
        if state == .running && !spinning { symbol = "ellipsis" }
        imageView.image = NSImage(systemSymbolName: symbol, accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 12, weight: .semibold))
        imageView.isHidden = spinning
        imageView.alphaValue = (state == .pressed || state == .lost) ? 0.7 : 1
        if spinning { spinner.isHidden = false; spinner.startAnimation(nil) } else { spinner.stopAnimation(nil); spinner.isHidden = true }
        let color = NSColor(white: 1, alpha: alpha).cgColor
        // A flash that fades, unless the system asks for no motion (then it simply is).
        if state == .acknowledged, !reduceMotion(), let layer {
            let fade = CABasicAnimation(keyPath: "backgroundColor")
            fade.fromValue = layer.backgroundColor
            fade.toValue = color
            fade.duration = 0.2
            layer.add(fade, forKey: "acknowledge")
        }
        layer?.backgroundColor = color
    }

    override func mouseEntered(with event: NSEvent) {
        hovering = true
        if rest == .normal, display == .normal { setDisplay(.hover) }
    }

    override func mouseExited(with event: NSEvent) {
        hovering = false
        if display == .hover { setDisplay(.normal) }
    }

    /// What the card says the control is (normal, running or lost); a press, a flash or hover shows over `normal` only.
    private(set) var rest = Display.normal

    /// The state the control rests in when nothing is happening to it.
    var restingDisplay: Display { rest == .normal ? (hovering ? .hover : .normal) : rest }

    func setRest(_ state: Display) {
        rest = state
        setDisplay(restingDisplay)
    }

    /// A click on a window that is not key only activates it: a run never starts from the activating click.
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { false }

    /// The image is not a click target of its own.
    override func hitTest(_ point: NSPoint) -> NSView? {
        bounds.contains(convert(point, from: superview)) ? self : nil
    }

    override func mouseDown(with event: NSEvent) {
        guard isEnabled else { return }
        onMouseDown?(event)
    }

    override func mouseUp(with event: NSEvent) {
        guard isEnabled else { return }
        onMouseUp?(event, bounds.contains(convert(event.locationInWindow, from: nil)))
    }

    override func rightMouseDown(with event: NSEvent) {
        onRightMouseDown?(event)
        super.rightMouseDown(with: event)
    }

    override func menu(for event: NSEvent) -> NSMenu? { onMenu?(event) }

    override func isAccessibilityElement() -> Bool { false }
}

// MARK: - What happened to the offer

/// Everything on a command card that says what became of the offer: the result cards under it ("Running", the
/// exit status, the duration, Stop), "Edited before running" and the refusal text. A withheld root for
/// app-control (`AppControlAX.isWithheldRoot`) and painted over in a screenshot: an agent that offered a command
/// must not learn, through the app it can drive, whether the person ran it, edited it or what came of it. The
/// command text stays readable (the agent wrote it). It is a plain container otherwise, so VoiceOver reads and
/// reaches everything inside, Stop included, and a click reaches the buttons.
final class CommandOfferOutcomeView: NSView, TerminalPixelSource {
    var pixelAreaLabel: String { RunOutputView.hiddenText }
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
/// - ⌘+click, ⌃Return: runs at once, only when the command is visible in full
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
    /// The hint with the gestures: the run control's tooltip, the card's help text and what a plain click shows.
    static let runTooltip = "\u{2318}-click to run \u{00B7} Shift-click to review"
    static let reviewOnlyHint = "Shift-click to review"
    /// The keyboard forms, shown instead when the card has keyboard focus.
    static let keyboardHint = "\u{2303}Return runs \u{00B7} Return reviews"
    /// How long a plain click shows the hint.
    static let hintDuration: TimeInterval = 3
    /// How long a card with no record waits before it says "Not runnable here".
    static let noRecordTimeout: TimeInterval = 30
    static let notRunnableHint = "Copy it and use Run Command\u{2026}"
    static let reviewMenuTitle = "Review and Run\u{2026}"
    /// The one Accessibility action on the card (the default press). Said plainly: it opens the sheet, it does not run.
    static let reviewActionName = "Review command before running"

    /// What one gesture was judged on, taken at mouse-down (or key-down).
    struct Snapshot: Equatable {
        let review: CommandOfferReview
        let verdict: CommandOfferRules.RunNowVerdict
        /// The one-second guard had passed when this was taken: a press begun inside it never runs.
        let guardPassed: Bool
        /// The whole command text was on screen (every line, through every clipping ancestor) when this was
        /// taken: ⌘+click and ⌃Return run only then.
        let whollyOnScreen: Bool
        /// Another view was drawn over the command text when this was taken.
        var covered = false
    }

    /// Whether a start is waiting for the daemon's answer, or was lost with the connection.
    private enum StartPhase: Equatable { case idle, starting(requestId: String), lost }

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
    /// What the status line shows (a refusal): nothing otherwise. Typed, so rewording a sentence changes no logic.
    private(set) var statusLine = CommandOfferStatusLine.none
    var statusText: String { statusLine.text }
    /// "Run 2 minutes ago" once this app ran the offer (from the result it holds); nil before.
    private(set) var ranText: String?
    /// The hint a plain click shows, over the card (never in the layout).
    let hintBubble = CommandOfferHintBubbleView(frame: .zero)
    /// A start was sent and the daemon has not answered: the run control is disabled.
    var isStartPending: Bool { if case .starting = startPhase { return true } else { return false } }
    /// The connection dropped while waiting for the answer: nothing re-enables a ⌘+click.
    var isConnectionLost: Bool { startPhase == .lost }
    /// "Edited before running" when a run from this card was edited in the review sheet.
    private(set) var editedText: String?
    /// The run icon's tooltip.
    private(set) var runTooltipText = CommandOfferCardView.runTooltip
    /// When the run control last appeared where it is now, on screen: the one-second guard counts from here. Nil
    /// while the card is out of a window or the run control is hidden or clipped out of sight; restarted when the
    /// control's frame on screen changes (a card, or its whole window, moved under a stationary pointer).
    private(set) var appearedAt: Date?
    /// When the card first reached a window (the 30 s wait for a record counts from here).
    private(set) var firstSeenAt: Date?
    /// The run icon's frame in SCREEN coordinates when `appearedAt` was set: a window that slides on screen under
    /// a stationary pointer moves the control as the pointer sees it, though not in its window.
    private var guardFrame: NSRect?
    private var geometryObservers: [NSObjectProtocol] = []
    /// When something last may have moved the run control, until it has been looked at.
    private var pendingChangeAt: Date?
    private var sampleScheduled = false
    /// Why the guard's clock started over, each time it did (oldest first): a record for tests and diagnostics,
    /// read by nothing in the app. A failing test says what restarted the guard instead of "refused".
    private(set) var guardRestarts: [GuardRestart] = []
    private var restartCause: GuardRestart.Cause?

    struct GuardRestart: Equatable {
        enum Cause: Equatable {
            /// First time on screen (also: back from out of a window or out of sight).
            case cameIntoView
            /// The run icon's frame on screen changed.
            case moved
            /// The window became visible again (`didChangeOcclusionState`).
            case windowBecameVisible
        }
        let cause: Cause
        let at: Date
    }

    private let headerField = NSTextField(wrappingLabelWithString: "")
    private let commandField = NSTextField(wrappingLabelWithString: "")
    private let noteField = NSTextField(wrappingLabelWithString: "")
    private let stateField = NSTextField(labelWithString: "")
    private let hintField = NSTextField(wrappingLabelWithString: "")
    private let statusField = NSTextField(wrappingLabelWithString: "")
    private let outcome = CommandOfferOutcomeView(frame: .zero)
    private let editedField = NSTextField(labelWithString: "")
    private let ranField = NSTextField(labelWithString: "")
    private let results: RunCardsStackView
    private let gate: RunCommandGate
    private var cancellables = Set<AnyCancellable>()
    private var occlusionObserver: NSObjectProtocol?
    private var windowMoveObservers: [NSObjectProtocol] = []
    /// Whether the status line is the guard's "just appeared" reason (cleared when the guard passes).
    private var showingGuardReason: Bool { statusLine == .refusal(.guardNotPassed) }
    private var startPhase = StartPhase.idle
    private var hintGeneration = 0
    private var guardReasonCheckScheduled = false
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
        restoreLostStart()
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        noRecordTimer?.invalidate()
        if let occlusionObserver { NotificationCenter.default.removeObserver(occlusionObserver) }
        windowMoveObservers.forEach(NotificationCenter.default.removeObserver)
        geometryObservers.forEach(NotificationCenter.default.removeObserver)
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
        windowMoveObservers.forEach(NotificationCenter.default.removeObserver)
        windowMoveObservers = []
        guard let window else {
            // Out of a window the control is not on screen: its clock stops, and counts afresh when it returns.
            stopObservingGeometry()
            appearedAt = nil
            guardFrame = nil
            return
        }
        if firstSeenAt == nil { firstSeenAt = binding.now(); scheduleNoRecordCheck() }
        // Seen again after being off screen: the first second of that counts too.
        occlusionObserver = NotificationCenter.default.addObserver(
            forName: NSWindow.didChangeOcclusionStateNotification, object: window, queue: .main
        ) { [weak self] _ in
            guard let self, let window = self.window, window.occlusionState.contains(.visible) else { return }
            self.restartGuard()
        }
        // The window itself moved (keyboard tiling, a display change, Stage Manager, a drag or a live resize):
        // the control is somewhere else under the pointer. Each change restarts the guard; a pointer that is
        // dragging the window cannot click.
        windowMoveObservers = [NSWindow.didMoveNotification, NSWindow.didChangeScreenNotification,
                               NSWindow.didEndLiveResizeNotification].map { name in
            NotificationCenter.default.addObserver(forName: name, object: window, queue: .main) { [weak self] _ in
                self?.geometryMayHaveChanged()
            }
        }
        observeGeometry()
        refreshAvailability()
    }

    override func viewDidMoveToSuperview() {
        super.viewDidMoveToSuperview()
        if window != nil { observeGeometry() }
        geometryMayHaveChanged()
    }

    /// Whether the run icon is on screen now: in a window, not hidden, and at least partly inside every clipping
    /// ancestor (a scroll view's clip view included).
    private var runIconIsOnScreen: Bool {
        guard window != nil, !runIcon.isHiddenOrHasHiddenAncestor else { return false }
        // `visibleRect` is the ancestors' clip in the view's own coordinates; it can reach past the view.
        let visible = runIcon.bounds.intersection(runIcon.visibleRect)
        return visible.width > 0 && visible.height > 0
    }

    /// Whether every line of the command is on screen: the command text's visible rect, through every clipping
    /// ancestor, is all of it.
    private var commandIsWhollyOnScreen: Bool { commandVisibility == .whole }

    private enum CommandVisibility { case whole, partial, covered }

    private var commandVisibility: CommandVisibility {
        guard window != nil, !isHiddenOrHasHiddenAncestor else { return .partial }
        let bounds = commandField.bounds
        guard bounds.width > 0, bounds.height > 0 else { return .partial }
        // Clipped by the transcript's scroll view or the window, `visibleRect` is less than all of the text's
        // bounds (it can also reach past them, which is why it is cut to them first).
        guard Self.isSame(bounds.intersection(commandField.visibleRect), bounds) else { return .partial }
        return commandFieldIsUncovered ? .whole : .covered
    }

    /// Whether nothing else in the window is drawn over the command text (the jump-to-bottom button, a floating
    /// panel, a sheet): along the top edge, the centre line and the bottom edge of the field (every 8 points, so a
    /// narrow button cannot hide between samples) the hit view must be the field, a view inside it, or one of its
    /// ancestors (a label hit-tests only over its glyphs; what is under it is then its own card). Anything else
    /// is another view drawn over the text.
    private var commandFieldIsUncovered: Bool {
        guard let window, window.attachedSheet == nil, let content = window.contentView else { return false }
        let root = content.superview ?? content
        let b = commandField.bounds
        let inset: CGFloat = 1
        let step: CGFloat = 8
        var xs = Array(stride(from: b.minX + inset, to: b.maxX - inset, by: step))
        xs.append(b.maxX - inset)
        for y in [b.minY + inset, b.midY, b.maxY - inset] {
            for x in xs {
                let inWindow = commandField.convert(NSPoint(x: x, y: y), to: nil)
                guard let hit = root.hitTest(root.convert(inWindow, from: nil)) else { return false }
                if hit === commandField || hit.isDescendant(of: commandField) || commandField.isDescendant(of: hit) { continue }
                return false
            }
        }
        return true
    }

    /// Something may have moved the run control on screen (a layout, an ancestor's move, a scroll): remember when,
    /// and look at where it is once the layout pass is over. The frames of a card's inner views are only final
    /// when the pass has ended (inside it the icon is still where the last pass left it), so nothing is
    /// measured here: the sample is taken after the pass (the next turn of the run loop) and at the next
    /// gesture, whichever comes first, and counts from the moment of the change.
    private func geometryMayHaveChanged() {
        pendingChangeAt = binding.now()  // the latest: a move after an earlier one is what counts
        guard !sampleScheduled else { return }
        sampleScheduled = true
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.sampleScheduled = false
            self.updateGuardClock()
        }
    }

    /// The guard's clock follows where the run control is on screen. It restarts whenever the control's frame in
    /// the window changes, and whenever it goes from out of sight to in sight; it stops while it is out of sight.
    /// Sampled after each layout pass and each ancestor's move and scroll (`geometryMayHaveChanged`), and again at
    /// each gesture, so a move nobody told the card about still costs the click that follows it.
    func updateGuardClock() {
        let changedAt = pendingChangeAt ?? binding.now()
        pendingChangeAt = nil
        guard runIconIsOnScreen else {
            appearedAt = nil
            guardFrame = nil
            return
        }
        if showingGuardReason { scheduleGuardReasonCheck() }
        guard let window else { return }
        let frame = window.convertToScreen(runIcon.convert(runIcon.bounds, to: nil))
        if appearedAt == nil || guardFrame.map({ !Self.isSame($0, frame) }) ?? true {
            guardRestarts.append(GuardRestart(
                cause: restartCause ?? (appearedAt == nil ? .cameIntoView : .moved), at: changedAt))
            appearedAt = changedAt
            guardFrame = frame
        }
        restartCause = nil
    }

    /// Start the guard's clock over, where the control is now (if it is on screen).
    private func restartGuard() {
        restartCause = .windowBecameVisible
        appearedAt = nil
        guardFrame = nil
        pendingChangeAt = binding.now()
        geometryMayHaveChanged()
    }

    private static func isSame(_ a: NSRect, _ b: NSRect) -> Bool {
        abs(a.minX - b.minX) < 0.5 && abs(a.minY - b.minY) < 0.5
            && abs(a.width - b.width) < 0.5 && abs(a.height - b.height) < 0.5
    }

    private func stopObservingGeometry() {
        geometryObservers.forEach(NotificationCenter.default.removeObserver)
        geometryObservers = []
    }

    /// Hear of every move of an ancestor (its frame) and every scroll (a clip view's bounds): the control's place
    /// on screen can change without the card being laid out again.
    private func observeGeometry() {
        stopObservingGeometry()
        var ancestor = superview
        while let view = ancestor {
            view.postsFrameChangedNotifications = true
            geometryObservers.append(NotificationCenter.default.addObserver(
                forName: NSView.frameDidChangeNotification, object: view, queue: .main
            ) { [weak self] _ in self?.geometryMayHaveChanged() })
            if let clip = view as? NSClipView {
                clip.postsBoundsChangedNotifications = true
                geometryObservers.append(NotificationCenter.default.addObserver(
                    forName: NSView.boundsDidChangeNotification, object: clip, queue: .main
                ) { [weak self] _ in self?.geometryMayHaveChanged() })
            }
            ancestor = view.superview
        }
    }

    /// The card's own clock moved (the 30 s wait for a record, the one-second guard): redraw.
    func refresh() {
        render()
        // The guard's reason goes once the guard has passed.
        if showingGuardReason { _ = guardPassed() }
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
        geometryMayHaveChanged()
    }

    // MARK: - Actions

    /// Open the review sheet for `snapshot` (Shift+click, Return, Space, the default VoiceOver action, the menu).
    /// Internal so tests hand it crafted events. Returns whether the sheet was asked for.
    @discardableResult
    func performReview(_ snapshot: Snapshot, event: NSEvent?, fromMenu: Bool = false) -> Bool {
        guard permitted(event: event, fromMenu: fromMenu) else { return false }
        // A start is waiting for its answer: a second one (a review's Run too) must not begin.
        guard !isStartPending else { return false }
        guard guardPassed() else { showGuardReason(); return false }
        if let present = binding.presentReview {
            present(snapshot.review, self)
        } else if let layout = window?.contentView as? MainLayout {
            layout.presentOfferReview(snapshot.review)
        } else {
            NSSound.beep()
            return false
        }
        show(.none)
        return true
    }

    /// Run `snapshot` now (⌘+click, ⌃Return), only when the whole command is visible in full. Returns whether a
    /// start was sent. The event is not optional: no Accessibility action, which carries none, can reach this.
    @discardableResult
    func performRunNow(_ snapshot: Snapshot, event: NSEvent) -> Bool {
        guard permitted(event: event, fromMenu: false) else { return false }
        // A second click or key press while the first start waits for its answer does nothing at all.
        guard !isStartPending else { return false }
        guard guardPassed() else { showGuardReason(); return false }
        guard !isConnectionLost else { return refuse(.refusal(.connectionLost)) }
        guard binding.runs.isConnected else { return refuse(.refusal(.notConnected)) }
        let review = snapshot.review
        // Once this app has run the offer, running it again takes the review gesture, never a ⌘+click.
        if hasRun(toolUseId: review.toolUseId) { return refuse(.refusal(.alreadyRun)) }
        // What the daemon would refuse is refused here first, in plain words (the offer may have changed since the
        // gesture began).
        if let refusal = unrunnableRefusal(comparedTo: review.command) { return refuse(.refusal(refusal)) }
        if case .needsReview(let reason) = snapshot.verdict { return refuse(.reviewFirst(reason: reason)) }
        // The command must have been in view, whole, when the gesture began (a card at the edge of the
        // transcript shows its run icon with the later lines still below the fold), and nothing over it.
        if snapshot.covered { return refuse(.refusal(.covered)) }
        if !snapshot.whollyOnScreen { return refuse(.refusal(.notWhollyOnScreen)) }
        let requestId = binding.runs.startOffer(tag: review.tag, offerId: review.offerId, sha256: review.sha256,
                                                toolUseId: review.toolUseId, agent: review.agent, gesture: .cmdRun)
        lastRequestId = requestId
        startPhase = .starting(requestId: requestId)
        show(.none)
        runIcon.isEnabled = false
        runIcon.setRest(.running)
        announce("Running")
        return true
    }

    /// A card built for an offer whose start was lost (the transcript dropped the old card and made this one)
    /// is as lost as the old one: no second start, the same words.
    private func restoreLostStart() {
        guard let id = data.toolUseId, binding.offers.isStartLost(forTag: binding.tag, toolUseId: id) else { return }
        startPhase = .lost
        runIcon.setRest(.lost)
        show(.refusal(.connectionLost))
    }

    private func refuse(_ line: CommandOfferStatusLine) -> Bool {
        show(line)
        return false
    }

    private func hasRun(toolUseId: String) -> Bool {
        !binding.runs.entries(forOfferToolUseId: toolUseId, tag: binding.tag).isEmpty
    }

    /// Why the offer cannot run right now (nil when it can). `command`: the text the gesture was judged on.
    private func unrunnableRefusal(comparedTo command: String?) -> CommandOfferRefusal? {
        if !binding.offers.isConnected { return .notConnected }
        if !binding.offers.featureAdvertised() { return .olderDaemon }
        if !binding.offers.isEnabled { return .disabled }
        guard let offer, binding.offers.effectiveState(of: offer).isLive else { return .notLive }
        if offer.command != (command ?? renderedCommand) { return .changedSinceShown }
        return nil
    }

    func performCopy() {
        binding.copy(copyText)
    }

    private func permitted(event: NSEvent?, fromMenu: Bool) -> Bool {
        // The card's context menu offers only Copy and Review and Run…: choosing Review can also be done by
        // releasing the right button or from the keyboard (`contextMenuPick`), and it opens the sheet, which
        // runs nothing by itself.
        gate.permit(fromMenu ? .menu : .run, event: event, control: self, fromMenu: fromMenu,
                    contextMenuPick: fromMenu)
    }

    /// A gesture in the first second the card is on screen, or the first after offers were switched on again or
    /// the app reconnected, does nothing: a card that appears under the pointer cannot be clicked into running.
    private func guardPassed() -> Bool {
        updateGuardClock()
        let passed = binding.offers.renderGuardPassed(appearedAt: appearedAt)
        if passed { clearGuardReason() }
        return passed
    }

    /// The guard refused a gesture: say why, on the card's outcome area (withheld from app-control), until the
    /// guard has passed.
    private func showGuardReason() {
        guard !showingGuardReason else { return }
        show(.refusal(.guardNotPassed))
        scheduleGuardReasonCheck()
    }

    private func clearGuardReason() {
        guard showingGuardReason else { return }
        show(.none)
    }

    private func scheduleGuardReasonCheck() {
        guard !guardReasonCheckScheduled else { return }
        guardReasonCheckScheduled = true
        DispatchQueue.main.asyncAfter(deadline: .now() + CommandOfferStore.renderGuardInterval + 0.05) { [weak self] in
            guard let self else { return }
            self.guardReasonCheckScheduled = false
            guard self.showingGuardReason else { return }
            self.updateGuardClock()
            // Off screen or out of a window the card is not being looked at: no re-check until it is seen again
            // (`updateGuardClock` resumes it).
            guard self.runIconIsOnScreen else { return }
            if self.binding.offers.renderGuardPassed(appearedAt: self.appearedAt) { self.clearGuardReason() }
            else { self.scheduleGuardReasonCheck() }
        }
    }

    /// The card's state as one gesture will use it, or nil when there is nothing to run. `forGesture`: also look at
    /// where the card is (the guard's clock, whether the command is wholly on screen); layout passes ask without
    /// (their frames are not final until the pass ends).
    private func takeSnapshot(forGesture: Bool = true) -> Snapshot? {
        guard let offer, binding.offers.canRun, binding.offers.effectiveState(of: offer).isLive,
              renderedCommand == offer.command else { return nil }
        let review = CommandOfferReview(tag: binding.tag, offerId: offer.offerId, toolUseId: offer.toolUseId,
                                        agent: offer.agent, command: offer.command,
                                        sha256: CommandOfferRules.sha256Hex(offer.command), cwd: offer.cwd)
        let verdict = CommandOfferRules.runNowVerdict(command: offer.command, font: Self.commandFont,
                                                      width: max(0, commandTextWidth - Self.cellInset))
        let visibility = forGesture ? commandVisibility : .partial
        return Snapshot(review: review, verdict: verdict, guardPassed: forGesture && guardPassed(),
                        whollyOnScreen: visibility == .whole, covered: visibility == .covered)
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
        case []:
            // A plain click shows the hint and that it registered, and does nothing more.
            acknowledgePlainClick(event)
            return
        default: return
        }
        guard let snapshot = takeSnapshot() else { return }
        // The press itself must be a person's: a click app-control stamped does not begin a gesture that a
        // person's release could finish. Asked first, so a synthetic click is refused (and reported) whatever
        // the guard says, and never makes the card show the guard's reason.
        guard gate.permit(.run, event: event, control: self) else { return }
        // A new gesture clears what the last one said.
        if !showingGuardReason { show(.none) }
        // The guard must have passed already when the press begins: a press begun in the first second and
        // released after it does nothing.
        guard snapshot.guardPassed else { showGuardReason(); return }
        pending = (snapshot, action)
        if runIcon.rest == .normal { runIcon.setDisplay(.pressed) }
    }

    private func iconMouseUp(_ event: NSEvent, inside: Bool) {
        let taken = pending
        pending = nil
        if runIcon.display == .pressed { runIcon.setDisplay(runIcon.restingDisplay) }
        guard let taken, inside else { return }
        switch taken.action {
        case .review: performReview(taken.snapshot, event: event)
        case .runNow: performRunNow(taken.snapshot, event: event)
        }
    }

    // MARK: - The hint

    /// The hint for a card in its present state: the keyboard forms when the card has keyboard focus.
    private var currentHint: String {
        if window?.firstResponder === self { return Self.keyboardHint }
        return staticHint
    }

    /// The hint with the gestures for this offer's command: the same for every card of the same kind, whoever is
    /// pointing at it (the tooltip and the help text).
    private var staticHint: String {
        guard let offer else { return Self.reviewOnlyHint }
        let verdict = CommandOfferRules.runNowVerdict(command: offer.command, font: Self.commandFont,
                                                      width: max(0, commandTextWidth - Self.cellInset))
        return verdict.isAllowed ? Self.runTooltip : Self.reviewOnlyHint
    }

    /// A plain click on the run control or the command: the hint for a few seconds, over the card, and the
    /// control flashes. Only for a person's click (a synthetic one shows nothing). Sends nothing, opens nothing.
    private func acknowledgePlainClick(_ event: NSEvent) {
        guard hasRunControl, runIcon.rest == .normal,
              TerminalInputGuard.allowsControl(event: event, control: self, voiceOverEnabled: gate.voiceOverEnabled,
                                               allowsSynthetic: gate.allowsSynthetic, now: gate.now) else { return }
        let hint = currentHint
        hintBubble.show(hint)
        runIcon.setDisplay(.acknowledged)
        announce(hint)
        hintGeneration += 1
        let generation = hintGeneration
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.hintDuration) { [weak self] in
            guard let self, self.hintGeneration == generation else { return }
            self.endHint()
        }
    }

    /// Hide the hint (the timer calls this).
    func endHint() {
        hintGeneration += 1
        hintBubble.hide()
        if runIcon.display == .acknowledged { runIcon.setDisplay(runIcon.restingDisplay) }
    }

    /// Say `text` to VoiceOver, politely. Never the command.
    private func announce(_ text: String) {
        NSAccessibility.post(element: self, notification: .announcementRequested, userInfo: [
            .announcement: text, .priority: NSAccessibilityPriorityLevel.medium.rawValue,
        ])
    }

    /// A plain click on the command's text shows the hint too (it does nothing else).
    override func mouseDown(with event: NSEvent) {
        let point = commandField.convert(event.locationInWindow, from: nil)
        if commandField.bounds.contains(point), event.clickCount == 1,
           event.modifierFlags.intersection([.shift, .command, .option, .control]).isEmpty {
            acknowledgePlainClick(event)
            return
        }
        super.mouseDown(with: event)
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
            if let snapshot = takeSnapshot() { performRunNow(snapshot, event: event) } else { refuseWithoutSnapshot(event) }
        } else if (isReturn || event.keyCode == 49) && modifiers.isEmpty {
            if let snapshot = takeSnapshot() { performReview(snapshot, event: event) } else { refuseWithoutSnapshot(event) }
        } else {
            super.keyDown(with: event)
        }
    }

    /// A key that would run or review an offer that cannot run now says why (for a person's key only).
    private func refuseWithoutSnapshot(_ event: NSEvent) {
        guard !isStartPending, permitted(event: event, fromMenu: false) else { return }
        let refusal = unrunnableRefusal(comparedTo: nil)
            ?? (startPhase == .lost ? .connectionLost : .notLive)
        show(.refusal(refusal))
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
        review.isEnabled = takeSnapshot(forGesture: false) != nil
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
        if !outcome.isHidden { children.append(outcome) }
        return children
    }

    override func accessibilityActionNames() -> [NSAccessibility.Action] {
        hasRunControl ? [.press] : []
    }

    /// The default action reviews. It never runs, and the card offers no other Accessibility action: running
    /// takes a person's click or key on the card, or the sheet's Run.
    override func accessibilityActionDescription(_ action: NSAccessibility.Action) -> String? {
        action == .press ? Self.reviewActionName : nil
    }

    /// No event is passed on an Accessibility action: `NSApp.currentEvent` is the last real event of the app,
    /// which another process's Accessibility press can arrive under. With no event the gate allows the action only
    /// while VoiceOver is on (and never while app-control is running a request).
    override func accessibilityPerformPress() -> Bool {
        guard let snapshot = takeSnapshot() else { return false }
        return performReview(snapshot, event: nil)
    }

    /// The gesture hint, the same text whoever is pointing at the card and whatever became of the offer: nothing
    /// in it can tell app-control about a click or a run.
    override func accessibilityHelp() -> String? { offer == nil ? nil : staticHint }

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

        ranField.font = .systemFont(ofSize: 11)
        ranField.textColor = Theme.fgMuted
        ranField.setAccessibilityIdentifier("command-offer-ran")
        ranField.isHidden = true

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

        let outcomeStack = NSStackView(views: [statusField, ranField, editedField, results])
        outcomeStack.orientation = .vertical
        outcomeStack.alignment = .leading
        outcomeStack.spacing = 4
        outcomeStack.translatesAutoresizingMaskIntoConstraints = false
        outcome.translatesAutoresizingMaskIntoConstraints = false
        outcome.addSubview(outcomeStack)
        outcome.isHidden = true
        NSLayoutConstraint.activate([
            outcomeStack.topAnchor.constraint(equalTo: outcome.topAnchor),
            outcomeStack.bottomAnchor.constraint(equalTo: outcome.bottomAnchor),
            outcomeStack.leadingAnchor.constraint(equalTo: outcome.leadingAnchor),
            outcomeStack.trailingAnchor.constraint(equalTo: outcome.trailingAnchor),
            statusField.widthAnchor.constraint(equalTo: outcomeStack.widthAnchor),
            results.widthAnchor.constraint(equalTo: outcomeStack.widthAnchor),
        ])

        let root = NSStackView(views: [top, commandField, noteField, hintField, outcome])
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
            outcome.widthAnchor.constraint(equalTo: root.widthAnchor),
        ])

        // The hint a plain click shows floats over the card's top right: it takes no room in the layout.
        runIcon.reduceMotion = binding.reduceMotion
        addSubview(hintBubble)
        NSLayoutConstraint.activate([
            hintBubble.topAnchor.constraint(equalTo: topAnchor, constant: 3),
            hintBubble.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -Self.padding),
            hintBubble.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: Self.padding),
            hintBubble.heightAnchor.constraint(equalToConstant: CommandOfferHintBubbleView.height),
        ])
        // Fixed width (a very narrow card gives way quietly), so the painted block never depends on the text.
        let bubbleWidth = hintBubble.widthAnchor.constraint(equalToConstant: CommandOfferHintBubbleView.width)
        bubbleWidth.priority = .init(999)
        bubbleWidth.isActive = true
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
            // The connection dropped while a start waited: it may or may not have reached the daemon. Nothing
            // re-enables a second start (the Run Command sheet does the same).
            if case .starting = startPhase, !binding.runs.isConnected {
                startPhase = .lost
                if let id = data.toolUseId { binding.offers.markStartLost(forTag: binding.tag, toolUseId: id) }
                lastRequestId = nil
                runIcon.isEnabled = true
                runIcon.setRest(.lost)
                show(.refusal(.connectionLost))
                announce(CommandOfferFeedbackText.text(for: .connectionLost))
            }
            refreshResults()
        case .refused(let refusal):
            guard let id = lastRequestId, refusal.clientRequestId == id else { return }
            lastRequestId = nil
            endStart()
            show(.daemonRefused(code: refusal.code))
        case .started(let requestId, _):
            if requestId == lastRequestId { lastRequestId = nil }
            if startPhase == .starting(requestId: requestId) { endStart() }
        case .output:
            break
        }
    }

    /// The start was answered (run started, or refused): the control is normal and enabled again.
    private func endStart() {
        startPhase = .idle
        runIcon.isEnabled = true
        runIcon.setRest(.normal)
    }

    // MARK: - Drawing the state

    private func render() {
        let offer = self.offer
        let timedOut = offer == nil && (firstSeenAt.map { binding.now().timeIntervalSince($0) >= Self.noRecordTimeout } ?? false)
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
        commandField.attributedStringValue = NSAttributedString(
            string: commandText, attributes: CommandOfferRules.drawnAttributes(font: Self.commandFont))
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
        let snapshot = takeSnapshot(forGesture: false)
        if runIcon.isHidden != (snapshot == nil) {
            runIcon.isHidden = snapshot == nil
            // A run control that appears where there was none (a record arriving late, a resend after a
            // reconnect) starts its own first second: a click already on its way must not land on it.
            restartGuard()
        }
        copyButton.isHidden = false
        if let snapshot {
            switch snapshot.verdict {
            case .allowed: runTooltipText = Self.runTooltip
            case .needsReview(let reason): runTooltipText = "\(Self.reviewOnlyHint) \u{00B7} \(reason)"
            }
        } else {
            runTooltipText = ""
        }
        runIcon.toolTip = snapshot == nil ? nil : runTooltipText
    }

    /// "Run 2 minutes ago".
    static func ranText(since date: Date, now: Date) -> String {
        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .full
        return "Run " + formatter.localizedString(for: date, relativeTo: now)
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
        let ranAt = entries.compactMap { entry -> Date? in if case .run(let record) = entry { return record.startedAt } else { return nil } }.max()
        ranText = ranAt.map { Self.ranText(since: $0, now: binding.now()) }
        ranField.stringValue = ranText ?? ""
        ranField.isHidden = ranText == nil
        refreshOutcomeVisibility()
        notifyHeight()
    }

    private func show(_ line: CommandOfferStatusLine) {
        guard statusLine != line else { return }
        statusLine = line
        let text = line.text
        statusField.stringValue = text
        statusField.isHidden = text.isEmpty
        refreshOutcomeVisibility()
        if !text.isEmpty { announce(text) }
        notifyHeight()
    }

    /// The outcome container shows while any of its parts does.
    private func refreshOutcomeVisibility() {
        outcome.isHidden = statusField.isHidden && editedField.isHidden && ranField.isHidden && results.isHidden
    }

    private func notifyHeight() {
        guard isBuilt else { return }
        invalidateIntrinsicContentSize()
        needsLayout = true
        onHeightChange?()
    }
}
