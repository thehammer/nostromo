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
/// `initialText` and `source` are for offered commands (a later slice) that open this sheet pre-filled.
final class RunCommandSheet: NSWindowController {

    static let fixedLine = "Runs without a terminal: no input, no prompts. Stops after 30 minutes."
    static let contentWidth: CGFloat = 560
    static let homeDirectoryLabel = "~"

    enum Phase: Equatable {
        case editing
        /// Sent; the daemon has not answered.
        case starting(requestId: String)
        case running(runId: String)
        case finished(runId: String)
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
                onCommandReturn(event)
                return true
            }
            return super.performKeyEquivalent(with: event)
        }
    }

    let editor = RunCommandTextView(frame: .zero)
    let runButton = NSButton(frame: .zero)
    let cancelButton = NSButton(frame: .zero)
    let stopButton = NSButton(frame: .zero)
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

    private let tag: String
    private let cwd: String?
    private let store: RunCommandStore
    private let gate: RunCommandGate
    private let clock: () -> Date
    private let onClose: () -> Void
    private var cancellables = Set<AnyCancellable>()
    private var timer: Timer?
    private var runStartedAt: Date?
    private let errorField = NSTextField(wrappingLabelWithString: "")
    private let lineCountField = NSTextField(labelWithString: "")
    private let statusField = NSTextField(labelWithString: "")
    private var isClosed = false

    /// `cwd` is the directory ⌘T uses (`MainLayout.activeFocusProjectPath`); nil: the daemon's home directory.
    init(tag: String, focusName: String, cwd: String?, initialText: String? = nil, source: RunSource = .you,
         store: RunCommandStore = .shared, gate: RunCommandGate? = nil,
         clock: @escaping () -> Date = Date.init, onClose: @escaping () -> Void = {}) {
        self.tag = tag
        self.cwd = cwd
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
        directoryLineText = "Directory: \(cwd ?? Self.homeDirectoryLabel)"
        sourceLineText = source == .you ? nil : "Source: \(source.label)"
        build(initialText: initialText)
        observeStore()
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
        show(error: "")
        let requestId = store.start(tag: tag, script: script, cwd: cwd, gesture: .modal)
        phase = .starting(requestId: requestId)
        refreshControls()
    }

    /// Stop pressed with `event` as the gesture.
    func performStop(event: NSEvent?) {
        guard case .running(let runId) = phase else { return }
        guard gate.permit(.stop, event: event, control: stopButton) else { return }
        store.stop(runId: runId)
    }

    @objc private func runPressed(_ sender: Any?) { performRun(event: NSApp.currentEvent) }
    @objc private func stopPressed(_ sender: Any?) { performStop(event: NSApp.currentEvent) }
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
            guard phase == .starting(requestId: requestId) else { return }
            phase = .running(runId: runId)
            runStartedAt = store.record(runId)?.startedAt ?? clock()
            output.setText(store.liveText(runId))
            startTimer()
            refreshControls()
        case .refused(let refusal):
            guard case .starting(let requestId) = phase, refusal.clientRequestId == requestId else { return }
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
            if case .running(let runId) = phase, store.record(runId) == nil {
                timer?.invalidate()
                phase = .finished(runId: runId)
                setStatus("Connection to the daemon was lost")
                refreshControls()
            }
        }
    }

    private func finish(runId: String, record: RunRecord, outcome: RunOutcome, durationMs: Int) {
        timer?.invalidate()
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
        guard case .running = phase, let started = runStartedAt else { return }
        let seconds = max(0, Int(clock().timeIntervalSince(started)))
        setStatus(String(format: "Running %d:%02d", seconds / 60, seconds % 60))
    }

    // MARK: - Building

    private func setStatus(_ text: String) {
        statusText = text
        statusField.stringValue = text
        statusField.setAccessibilityLabel(text)
    }

    /// The field's text changed: how many lines it has, so text below the visible part is never a surprise.
    private func textChanged() {
        let count = editor.string.isEmpty ? 0 : editor.string.components(separatedBy: "\n").count
        lineCountText = "\(count) \(count == 1 ? "line" : "lines")"
        lineCountField.stringValue = lineCountText
    }

    private func show(error: String) {
        errorText = error
        errorField.stringValue = error
        errorField.isHidden = error.isEmpty
    }

    private func refreshControls() {
        let editing = phase == .editing
        editor.isEditable = editing
        runButton.isEnabled = editing
        runButton.isHidden = !editing
        if case .running = phase { stopButton.isHidden = false } else { stopButton.isHidden = true }
        output.isHidden = editing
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
        directoryField.lineBreakMode = .byTruncatingMiddle
        directoryField.setAccessibilityIdentifier("run-directory")
        var lines: [NSView] = [focusField, Self.withheld(directoryField, width: textWidth)]
        if let sourceLineText {
            lines.append(label(sourceLineText, font: .systemFont(ofSize: 12), color: Theme.fgMuted))
        }

        // The editor: plain text, exactly as typed (no smart quotes, dashes or substitutions).
        editor.isEditable = true
        editor.isRichText = false
        editor.allowsUndo = true
        editor.font = Self.mono(13)
        editor.textColor = Theme.fg
        editor.insertionPointColor = Theme.fg
        editor.drawsBackground = true
        editor.backgroundColor = NSColor(white: 1, alpha: 0.06)
        editor.textContainerInset = NSSize(width: 6, height: 6)
        editor.isAutomaticQuoteSubstitutionEnabled = false
        editor.isAutomaticDashSubstitutionEnabled = false
        editor.isAutomaticTextReplacementEnabled = false
        editor.isAutomaticSpellingCorrectionEnabled = false
        editor.isAutomaticLinkDetectionEnabled = false
        editor.isAutomaticDataDetectionEnabled = false
        editor.isContinuousSpellCheckingEnabled = false
        editor.isGrammarCheckingEnabled = false
        editor.smartInsertDeleteEnabled = false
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

        let stack = NSStackView(views: lines)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        let buttons = NSStackView(views: [stopButton, cancelButton, runButton])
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
        resizeToFit()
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
