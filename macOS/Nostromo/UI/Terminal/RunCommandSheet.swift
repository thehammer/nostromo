import AppKit
import Combine

/// Terminal ▸ Run Command… (⌥⌘R): one short, possibly multi-line command, run in a focus's directory
/// without a terminal. A sheet on the key window.
///
/// It shows the focus name and the working directory, a multi-line monospaced editor that has the
/// keyboard, the fixed line "Runs without a terminal: no input, no prompts. Stops after 30 minutes.", **Run**
/// (⌘Return) and **Cancel** (Escape). While the command runs it shows its output as it arrives (a bounded
/// tail: a flood never builds a huge view), a running timer and **Stop**. Closing the sheet does not stop
/// the run: its result card is in the conversation.
///
/// Run and Stop act only for a person (`RunCommandGate`); a refusal does nothing and is reported. The
/// editor's text goes to the daemon exactly as typed. The daemon is the authority on refusals: the sheet
/// shows its code as a fixed sentence (`RunCommandRefusalText`).
///
/// The field takes text only from a person (`RunCommandTextView`); a command with characters a reader cannot
/// see (`RunVisibleText`) shows them as badges, a warning line names them, and Run waits for a person to tick
/// "Run it as shown" (which un-ticks whenever the text changes). The field and the directory are withheld
/// from app-control.
///
/// `initialText`, `source` and `offer` are for an offered command that Shift+click (or Return, Space, VoiceOver,
/// the menu) opens here to review: the text goes in through `RunCommandTextView.setReviewedText`, and the warning
/// and the acknowledgement treat it exactly as typed text. Run then sends the offer (its id and the SHA-256 of
/// the text that was shown, gesture `shift_review`) when the text is byte-for-byte what was offered, and the
/// operator's own typed run naming the offer (`edited_from_offer`) when it was edited.
final class RunCommandSheet: NSWindowController {

    static let fixedLine = "Runs without a terminal: no input, no prompts. Stops after 30 minutes."
    static let contentWidth: CGFloat = 560
    static let homeDirectoryLabel = "~"

    enum Phase: Equatable {
        case editing
        /// Sent; the daemon has not answered.
        case starting(requestId: String)
        /// Sent, and the connection dropped before the daemon answered: the command may have started. Run
        /// stays off (a second start could run it twice); **Check** asks the next snapshot.
        case lost(requestId: String)
        case running(runId: String)
        case finished(runId: String)

        /// The request the daemon has not answered, if there is one.
        var pendingRequestId: String? {
            switch self {
            case .starting(let id), .lost(let id): return id
            default: return nil
            }
        }
    }

    private final class SheetWindow: NSWindow {
        var onCancel: (() -> Void)?
        /// ⌘Return: told the key event itself, so the gate judges the very event that ran it.
        var onCommandReturn: ((NSEvent) -> Void)?
        override func cancelOperation(_ sender: Any?) { onCancel?() }
        override func performKeyEquivalent(with event: NSEvent) -> Bool {
            let isReturn = event.keyCode == 36 || event.keyCode == 76
            let modifiers = event.modifierFlags.intersection([.command, .option, .control, .shift])
            if event.type == .keyDown, isReturn, modifiers == [.command], let onCommandReturn {
                // Held keys repeat: a repeat after a refusal must not send the start again.
                if !event.isARepeat { onCommandReturn(event) }
                return true
            }
            return super.performKeyEquivalent(with: event)
        }
    }

    let editor = RunCommandTextView(frame: .zero)
    let runButton = PersonPressButton(frame: .zero)
    let cancelButton = NSButton(frame: .zero)
    let stopButton = PersonPressButton(frame: .zero)
    /// After a connection loss during a start: waits for the next snapshot and shows whether the run exists.
    let checkButton = PersonPressButton(frame: .zero)
    /// "Run it as shown": shown only when the command has characters a reader cannot see.
    let acknowledgeButton: PersonPressButton = {
        let box = PersonPressButton(frame: .zero)
        box.setButtonType(.switch)
        box.title = "Run it as shown"
        return box
    }()
    let output = RunOutputView(maxHeight: 240)
    /// What the sheet shows, for tests and accessibility.
    private(set) var phase: Phase = .editing
    private(set) var errorText = ""
    private(set) var statusText = ""
    private(set) var focusLineText = ""
    private(set) var directoryLineText = ""
    private(set) var sourceLineText: String?
    /// "7 lines": under the field, so text below its visible part is never a surprise.
    private(set) var lineCountText = ""
    /// "Contains 1 right-to-left override, 2 zero-width spaces", or nil when the command has none.
    private(set) var warningText: String?
    /// Whether the person ticked "Run it as shown" for the text as it is now.
    private(set) var isAcknowledged = false

    private let tag: String
    private let cwd: String?
    private let offer: CommandOfferReview?
    private let store: RunCommandStore
    private let gate: RunCommandGate
    private let clock: () -> Date
    private let onClose: () -> Void
    private var cancellables = Set<AnyCancellable>()
    private var timer: Timer?
    private var runStartedAt: Date?
    private let errorField = NSTextField(wrappingLabelWithString: "")
    private let lineCountField = NSTextField(labelWithString: "")
    private let warningField = NSTextField(wrappingLabelWithString: "")
    private var isBuilt = false
    private var stopRequested = false
    /// What was sent when the connection dropped, to find the run again in a snapshot.
    private var lostStart: (script: String, sentAt: Date)?
    private var isChecking = false
    /// The text "Run it as shown" was ticked for.
    private var acknowledgedText: String?
    /// Check could not tell whether the lost start ran: Run stays off for good.
    private var couldNotConfirm = false
    private let statusField = NSTextField(labelWithString: "")
    private var isClosed = false

    /// `cwd` is the directory ⌘T uses (`MainLayout.activeFocusProjectPath`); nil: the daemon's home directory.
    init(tag: String, focusName: String, cwd: String?, initialText: String? = nil, source: RunSource = .you,
         offer: CommandOfferReview? = nil,
         store: RunCommandStore = .shared, gate: RunCommandGate? = nil,
         clock: @escaping () -> Date = Date.init, onClose: @escaping () -> Void = {}) {
        self.tag = tag
        self.cwd = cwd
        self.offer = offer
        self.store = store
        self.gate = gate ?? RunCommandGate(store: store)
        self.clock = clock
        self.onClose = onClose
        let win = SheetWindow(contentRect: NSRect(x: 0, y: 0, width: Self.contentWidth, height: 300),
                              styleMask: [.titled], backing: .buffered, defer: false)
        win.title = "Run Command"
        win.isReleasedWhenClosed = false
        win.appearance = NSAppearance(named: .darkAqua)
        super.init(window: win)
        win.contentView = NSView(frame: NSRect(x: 0, y: 0, width: Self.contentWidth, height: 300))
        win.onCancel = { [weak self] in self?.cancelTapped(nil) }
        win.onCommandReturn = { [weak self] event in self?.performRun(event: event) }
        focusLineText = "Focus: \(focusName)"
        directoryLineText = "Directory: \(RunVisibleText.visible(cwd ?? Self.homeDirectoryLabel))"
        sourceLineText = source == .you ? nil : "Source: \(source.label)"
        build(initialText: initialText)
        observeStore()
        store.setPresenting(tag: tag)
        win.initialFirstResponder = editor
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit { timer?.invalidate() }

    /// Called by the presenter once the sheet is attached: the editor has the keyboard.
    func focusEditor() {
        window?.makeFirstResponder(editor)
    }

    /// Closes the sheet (named `dismiss` because `NSWindowController.close()` exists). The run, if any, keeps going.
    func dismiss() {
        guard !isClosed else { return }
        isClosed = true
        if store.presentingTag == tag { store.setPresenting(tag: nil) }
        timer?.invalidate()
        cancellables.removeAll()
        if let window, let parent = window.sheetParent { parent.endSheet(window) }
        onClose()
    }

    // MARK: - Actions

    /// Run pressed (or ⌘Return) with `event` as the gesture. Internal so tests hand it crafted events.
    func performRun(event: NSEvent?) {
        guard phase == .editing else { return }
        guard gate.permit(.run, event: event, control: runButton) else { return }
        let script = editor.string
        guard !script.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else {
            show(error: "There is no command to run.")
            return
        }
        guard store.isConnected else {
            show(error: "Not connected")
            return
        }
        // What was acknowledged is what the field held then: look at the text as it is now, not at what the
        // last change computed (an edit that skipped the field's change notifications leaves that stale).
        // A tick is for the exact text it was given for: other text with the same kind of warning is not it.
        let unchanged = RunVisibleText.warning(for: script) == warningText
            && (!isAcknowledged || acknowledgedText.map { Array($0.utf8) == Array(script.utf8) } == true)
        guard unchanged else {
            textChanged()
            show(error: "The command changed. Check it again before running.")
            return
        }
        guard warningText == nil || isAcknowledged else {
            show(error: "This command has characters you cannot see. Tick \u{201C}Run it as shown\u{201D} to run it.")
            return
        }
        show(error: "")
        lostStart = (script, clock())
        let requestId = startRequest(script: script)
        phase = .starting(requestId: requestId)
        refreshControls()
    }

    /// Sends the start. An offered command whose text is untouched runs as the offer (its id and the hash of
    /// the text shown); an edited one runs as the operator's own text, named for the offer it began as.
    private func startRequest(script: String) -> String {
        guard let offer else { return store.start(tag: tag, script: script, cwd: cwd, gesture: .modal) }
        if Array(script.utf8) == Array(offer.command.utf8) {  // bytes, not Swift string equality
            return store.startOffer(tag: tag, offerId: offer.offerId, sha256: offer.sha256, toolUseId: offer.toolUseId,
                                    agent: offer.agent, gesture: .shiftReview)
        }
        return store.startEdited(tag: tag, script: script, cwd: cwd, editedFromOffer: offer.offerId,
                                 toolUseId: offer.toolUseId, agent: offer.agent)
    }

    /// "Run it as shown" ticked or cleared with `event` as the gesture. Only a person's gesture counts: an
    /// agent must not be able to tick it for the operator. Internal so tests hand it crafted events.
    func performAcknowledge(_ on: Bool, event: NSEvent?) {
        guard phase == .editing, warningText != nil else { return }
        guard gate.permit(.run, event: event, control: acknowledgeButton) else {
            setAcknowledged(false)
            return
        }
        setAcknowledged(on)
        if on { show(error: "") }
    }

    /// Check pressed with `event` as the gesture: after a lost connection, wait for the next complete
    /// snapshot and show whether the run exists.
    func performCheck(event: NSEvent?) {
        guard case .lost = phase else { return }
        guard gate.permit(.run, event: event, control: checkButton) else { return }
        isChecking = true
        setStatus("Checking\u{2026}")
        checkButton.isEnabled = false
        evaluateCheckIfReady()
    }

    /// Stop pressed with `event` as the gesture.
    func performStop(event: NSEvent?) {
        guard case .running(let runId) = phase, !stopRequested else { return }
        guard gate.permit(.stop, event: event, control: stopButton) else { return }
        store.stop(runId: runId)
        stopRequested = true
        stopButton.isEnabled = false
        setStatus("Stopping\u{2026}")
    }

    @objc private func acknowledgePressed(_ sender: Any?) {
        performAcknowledge(acknowledgeButton.state == .on, event: acknowledgeButton.pressEvent)
    }
    @objc private func checkPressed(_ sender: Any?) { performCheck(event: checkButton.pressEvent) }
    @objc private func runPressed(_ sender: Any?) { performRun(event: runButton.pressEvent) }
    @objc private func stopPressed(_ sender: Any?) { performStop(event: stopButton.pressEvent) }
    @objc private func cancelTapped(_ sender: Any?) { dismiss() }

    // MARK: - Store

    private func observeStore() {
        store.changes
            .sink { [weak self] change in self?.handle(change) }
            .store(in: &cancellables)
    }

    /// Internal so tests can drive frames without a run loop.
    func handle(_ change: RunChange) {
        switch change {
        case .started(let requestId, let runId):
            guard phase.pendingRequestId == requestId else { return }
            isChecking = false
            phase = .running(runId: runId)
            runStartedAt = store.record(runId)?.startedAt ?? clock()
            output.setText(store.liveText(runId))
            startTimer()
            refreshControls()
        case .refused(let refusal):
            guard let requestId = phase.pendingRequestId, refusal.clientRequestId == requestId else { return }
            isChecking = false
            phase = .editing
            show(error: RunCommandRefusalText.sentence(for: refusal))
            refreshControls()
        case .output(let runId, let text):
            guard phase == .running(runId: runId) else { return }
            output.append(text)
        case .card(let runId, _):
            guard phase == .running(runId: runId) else { return }
            if let record = store.record(runId), case .finished(let outcome, let durationMs) = record.status {
                finish(runId: runId, record: record, outcome: outcome, durationMs: durationMs)
            }
        case .reset:
            switch phase {
            case .starting(let requestId) where !store.isConnected:
                // The start may or may not have reached the daemon: never offer a second one.
                phase = .lost(requestId: requestId)
                refreshControls()
            case .running(let runId) where store.record(runId) == nil:
                timer?.invalidate()
                phase = .finished(runId: runId)
                setStatus("Connection to the daemon was lost")
                refreshControls()
            case .lost:
                evaluateCheckIfReady()
            default:
                break
            }
        }
    }

    static let lostText = "Connection lost; the command may have started. See the conversation."
    static let couldNotConfirmText = "Could not confirm whether it started. See the conversation."

    /// Once the daemon's snapshot is complete: the run is there (the sheet shows it) or it never started.
    private func evaluateCheckIfReady() {
        guard isChecking, store.isConnected, store.snapshotComplete, let sent = lostStart else { return }
        isChecking = false
        // The run carries no request id in a snapshot: it is the focus's run with the very text sent,
        // started at or after the start was sent.
        let found = store.entries(forTag: tag).compactMap { entry -> RunRecord? in
            guard case .run(let record) = entry, record.script == sent.script,
                  record.startedAt >= sent.sentAt.addingTimeInterval(-5) else { return nil }
            return record
        }.last
        guard let record = found else {
            // A run the daemon could not send whole is a note, not a card: the start may be that run. Never say
            // "it did not start" (and offer Run again) while such a note could be this focus's, or is unknown.
            let unloadedNote = store.entries(forTag: tag).contains { if case .unloaded = $0 { return true } else { return false } }
            lostStart = nil
            if unloadedNote {
                couldNotConfirm = true
                show(error: "")
                refreshControls()
                return
            }
            phase = .editing
            show(error: "It did not start. You can run it again.")
            refreshControls()
            return
        }
        lostStart = nil
        show(error: "")
        switch record.status {
        case .running:
            phase = .running(runId: record.runId)
            runStartedAt = record.startedAt
            output.setText(store.liveText(record.runId))
            startTimer()
            refreshControls()
        case .finished(let outcome, let durationMs):
            finish(runId: record.runId, record: record, outcome: outcome, durationMs: durationMs)
        }
    }

    private func finish(runId: String, record: RunRecord, outcome: RunOutcome, durationMs: Int) {
        timer?.invalidate()
        stopRequested = false
        phase = .finished(runId: runId)
        output.setText(RunResultCardView.outputText(for: record.output))
        setStatus("\(outcome.statusText) · \(RunResultCardView.durationText(milliseconds: durationMs))")
        refreshControls()
    }

    // MARK: - Timer

    private func startTimer() {
        updateElapsed()
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.updateElapsed() }
    }

    private func updateElapsed() {
        guard case .running = phase, !stopRequested, let started = runStartedAt else { return }
        let seconds = max(0, Int(clock().timeIntervalSince(started)))
        setStatus(String(format: "Running %d:%02d", seconds / 60, seconds % 60))
    }

    // MARK: - Building

    private func setStatus(_ text: String) {
        statusText = text
        statusField.stringValue = text
        statusField.setAccessibilityLabel(text)
    }

    /// The field's text changed (typed, pasted or set for review): how many lines it has, which hidden
    /// characters it holds, and "Run it as shown" starts again from un-ticked.
    private func textChanged() {
        let text = editor.string
        let count = RunVisibleText.displayedLineCount(text)
        lineCountText = "\(count) \(count == 1 ? "line" : "lines")"
        lineCountField.stringValue = lineCountText
        warningText = RunVisibleText.warning(for: text)
        warningField.stringValue = warningText ?? ""
        warningField.setAccessibilityLabel(warningText)
        setAcknowledged(false)
        guard isBuilt else { return }
        refreshControls()
    }

    private func setAcknowledged(_ on: Bool) {
        isAcknowledged = on
        acknowledgedText = on ? editor.string : nil
        acknowledgeButton.state = on ? .on : .off
        guard isBuilt else { return }
        refreshControls()
    }

    private func show(error: String) {
        errorText = error
        errorField.stringValue = error
        errorField.isHidden = error.isEmpty
    }

    private func refreshControls() {
        let editing = phase == .editing
        editor.isEditable = editing
        runButton.isEnabled = editing && (warningText == nil || isAcknowledged)
        runButton.isHidden = !editing
        if case .running = phase { stopButton.isHidden = false } else { stopButton.isHidden = true }
        if case .running = phase { stopButton.isEnabled = !stopRequested }
        if case .lost = phase {
            checkButton.isHidden = couldNotConfirm
            checkButton.isEnabled = !isChecking
            if couldNotConfirm { setStatus(Self.couldNotConfirmText) } else if !isChecking { setStatus(Self.lostText) }
        } else {
            checkButton.isHidden = true
        }
        acknowledgeButton.isHidden = !editing || warningText == nil
        warningField.isHidden = warningText == nil
        let showsOutput: Bool
        switch phase {
        case .editing, .lost: showsOutput = false
        default: showsOutput = true
        }
        output.isHidden = !showsOutput
        if case .starting = phase { setStatus("Starting…") }
        cancelButton.title = editing ? "Cancel" : "Close"
        resizeToFit()
    }

    private func resizeToFit() {
        guard let contentView = window?.contentView else { return }
        contentView.layoutSubtreeIfNeeded()
        window?.setContentSize(NSSize(width: Self.contentWidth, height: contentView.fittingSize.height))
    }

    private func build(initialText: String?) {
        guard let contentView = window?.contentView else { return }
        let textWidth = Self.contentWidth - 40

        let focusField = label(focusLineText, font: .systemFont(ofSize: 13, weight: .semibold), color: Theme.fg)
        focusField.setAccessibilityIdentifier("run-focus")
        let directoryField = label(directoryLineText, font: Self.mono(12), color: Theme.fgMuted)
        // The whole directory, wrapped over as many lines as it needs: a truncated path hides what runs where.
        directoryField.lineBreakMode = .byCharWrapping
        directoryField.setAccessibilityIdentifier("run-directory")
        var lines: [NSView] = [focusField, Self.withheld(directoryField, width: textWidth)]
        if let sourceLineText {
            lines.append(label(sourceLineText, font: .systemFont(ofSize: 12), color: Theme.fgMuted))
        }

        // The editor: plain text, exactly as typed (no smart quotes, dashes or substitutions).
        editor.isEditable = true
        editor.configureAsPlainCommandField()
        editor.allowsUndo = true
        editor.font = Self.mono(13)
        editor.textColor = Theme.fg
        editor.insertionPointColor = Theme.fg
        editor.drawsBackground = true
        editor.backgroundColor = NSColor(white: 1, alpha: 0.06)
        editor.textContainerInset = NSSize(width: 6, height: 6)
        editor.isVerticallyResizable = true
        editor.isHorizontallyResizable = false
        editor.autoresizingMask = [.width]
        editor.textContainer?.widthTracksTextView = true
        editor.onRefusal = { [weak self] in self?.store.reportRefusal(op: .run) }
        editor.onTextChanged = { [weak self] in self?.textChanged() }
        editor.setReviewedText(initialText ?? "")
        editor.setAccessibilityLabel("Command")
        editor.setAccessibilityIdentifier("run-editor")
        let scroll = NSScrollView(frame: .zero)
        scroll.documentView = editor
        // Always-on scroller: text below the visible part of a 130 pt field must never go unnoticed.
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = false
        scroll.scrollerStyle = .legacy
        scroll.drawsBackground = false
        scroll.borderType = .noBorder
        scroll.translatesAutoresizingMaskIntoConstraints = false
        scroll.heightAnchor.constraint(equalToConstant: 130).isActive = true
        lines.append(Self.withheld(scroll, width: textWidth))
        lineCountField.font = .systemFont(ofSize: 11)
        lineCountField.textColor = Theme.fgMuted
        lineCountField.setAccessibilityIdentifier("run-line-count")
        lines.append(lineCountField)
        warningField.font = .systemFont(ofSize: 12, weight: .semibold)
        warningField.textColor = .systemRed
        warningField.maximumNumberOfLines = 0
        warningField.preferredMaxLayoutWidth = textWidth
        warningField.isSelectable = false
        warningField.isHidden = true
        warningField.setAccessibilityIdentifier("run-warning")
        lines.append(warningField)
        acknowledgeButton.target = self
        acknowledgeButton.action = #selector(acknowledgePressed(_:))
        acknowledgeButton.isHidden = true
        acknowledgeButton.setAccessibilityIdentifier("run-acknowledge")
        lines.append(acknowledgeButton)
        textChanged()

        let fixed = label(Self.fixedLine, font: .systemFont(ofSize: 12), color: Theme.fgMuted)
        fixed.setAccessibilityIdentifier("run-note")
        lines.append(fixed)

        errorField.font = .systemFont(ofSize: 12, weight: .semibold)
        errorField.textColor = .systemOrange
        errorField.maximumNumberOfLines = 0
        errorField.isHidden = true
        errorField.setAccessibilityIdentifier("run-error")
        lines.append(errorField)

        statusField.font = .systemFont(ofSize: 12, weight: .semibold)
        statusField.textColor = Theme.fg
        statusField.setAccessibilityIdentifier("run-status")
        output.isHidden = true
        lines.append(statusField)
        lines.append(output)

        runButton.title = "Run"
        runButton.bezelStyle = .rounded
        runButton.toolTip = "Run (⌘Return)"
        runButton.target = self
        runButton.action = #selector(runPressed(_:))
        runButton.setAccessibilityIdentifier("run-run")
        cancelButton.title = "Cancel"
        cancelButton.bezelStyle = .rounded
        cancelButton.keyEquivalent = "\u{1b}"
        cancelButton.target = self
        cancelButton.action = #selector(cancelTapped(_:))
        cancelButton.setAccessibilityIdentifier("run-cancel")
        stopButton.title = "Stop"
        stopButton.bezelStyle = .rounded
        stopButton.target = self
        stopButton.action = #selector(stopPressed(_:))
        stopButton.isHidden = true
        stopButton.setAccessibilityIdentifier("run-stop")
        checkButton.title = "Check"
        checkButton.bezelStyle = .rounded
        checkButton.toolTip = "Wait for the daemon's list of runs and see whether the command started"
        checkButton.target = self
        checkButton.action = #selector(checkPressed(_:))
        checkButton.isHidden = true
        checkButton.setAccessibilityIdentifier("run-check")

        let stack = NSStackView(views: lines)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        let buttons = NSStackView(views: [stopButton, checkButton, cancelButton, runButton])
        buttons.spacing = 8
        for view in [stack, buttons] {
            view.translatesAutoresizingMaskIntoConstraints = false
            contentView.addSubview(view)
        }
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: contentView.topAnchor, constant: 20),
            stack.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 20),
            stack.widthAnchor.constraint(equalToConstant: textWidth),
            output.widthAnchor.constraint(equalToConstant: textWidth),
            buttons.topAnchor.constraint(equalTo: stack.bottomAnchor, constant: 16),
            buttons.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -20),
            buttons.bottomAnchor.constraint(equalTo: contentView.bottomAnchor, constant: -18),
        ])
        isBuilt = true
        refreshControls()
    }

    /// `view` inside a withheld root (`RunCardRedactedView`): app-control reads a fixed text for it, never
    /// what is in it.
    private static func withheld(_ view: NSView, width: CGFloat) -> RunCardRedactedView {
        let root = RunCardRedactedView(frame: .zero)
        root.translatesAutoresizingMaskIntoConstraints = false
        view.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(view)
        NSLayoutConstraint.activate([
            view.topAnchor.constraint(equalTo: root.topAnchor),
            view.bottomAnchor.constraint(equalTo: root.bottomAnchor),
            view.leadingAnchor.constraint(equalTo: root.leadingAnchor),
            view.trailingAnchor.constraint(equalTo: root.trailingAnchor),
            root.widthAnchor.constraint(equalToConstant: width),
        ])
        return root
    }

    private func label(_ text: String, font: NSFont, color: NSColor) -> NSTextField {
        let field = NSTextField(wrappingLabelWithString: text)
        field.font = font
        field.textColor = color
        field.maximumNumberOfLines = 0
        field.isSelectable = false
        field.preferredMaxLayoutWidth = Self.contentWidth - 40
        return field
    }

    private static func mono(_ size: CGFloat) -> NSFont { .monospacedSystemFont(ofSize: size, weight: .regular) }
}
