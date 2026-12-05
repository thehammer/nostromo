import AppKit
import Combine

/// The part of the Run Command UI that shows what the operator ran or typed: a card's command line, its
/// directory, and the sheet's command field and directory. A `TerminalPixelSource` and a withheld root
/// (`AppControlAX.isWithheldRoot`): in the real app app-control reads "command output hidden from
/// app-control" instead and a screenshot paints over it. The QA instance reads it.
///
/// It is one accessibility element of its own (a group with no children), so the accessibility walks that
/// app-control makes (`hits`, `dump`) meet this view and stop at it, instead of meeting the text inside it.
/// The system accessibility API is not app-control, but it reaches the same elements, so in the real app the
/// element's label is fixed (`withheldLabel`) and carries nothing of `spokenText`: the terminals' rule
/// (`TerminalScreenAccess`). A QA build reads `spokenText`.
final class RunCardRedactedView: NSView, TerminalPixelSource {
    static let withheldLabel = "Command details withheld"

    var pixelAreaLabel: String { RunOutputView.hiddenText }
    /// What an Accessibility client reads for this block in a QA build: the command, or the directory and times.
    var spokenText = ""
    var allowsSynthetic: () -> Bool = { SyntheticInputGate.allowsSynthetic }

    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .group }
    override func accessibilityLabel() -> String? {
        TerminalScreenAccess.accessibilityValue(screenText: { self.spokenText }, allowsSynthetic: allowsSynthetic)
            ?? Self.withheldLabel
    }
    override func accessibilityChildren() -> [Any]? { [] }
}

/// A run's card in the conversation: the operator's own run, never sent to the session.
///
/// Collapsed it is one line: the first line of the command, the status (`exit 0`, `exit 2`, `stopped`,
/// `timed out`, `could not start`, or "Running" with **Stop**) and the duration. Expanded it adds the full
/// command, the directory, the start time, the source, the output (head, "N lines omitted", tail) and
/// **Copy command** / **Copy output**.
///
/// Output is plain text (the daemon sanitised it): no colour, no links, no Markdown. The command and the
/// directory are what the operator typed, shown as typed with invisible characters made visible.
/// Stop acts only for a person (`RunCommandGate`).
final class RunResultCardView: NSView {

    /// What the turn height estimate assumes for a card before it is measured: one line collapsed; the
    /// command, directory and a few lines of output expanded.
    static let estimatedCollapsedHeight: CGFloat = 32
    static let estimatedExpandedHeight: CGFloat = 220

    let runId: String
    private(set) var record: RunRecord
    private(set) var isExpanded: Bool

    let toggleButton = NSButton(frame: .zero)
    let stopButton = PersonPressButton(frame: .zero)
    let copyCommandButton = NSButton(frame: .zero)
    let copyOutputButton = NSButton(frame: .zero)
    private let titleField = NSTextField(labelWithString: "")
    private let statusField = NSTextField(labelWithString: "")
    private let commandBlock = RunCardRedactedView(frame: .zero)
    private let commandField = NSTextField(wrappingLabelWithString: "")
    private let detailBlock = RunCardRedactedView(frame: .zero)
    private let metaField = NSTextField(wrappingLabelWithString: "")
    private let output = RunOutputView(maxHeight: 240)
    private let incompleteField = NSTextField(wrappingLabelWithString: "")
    private let buttonRow = NSStackView()
    private let detailStack = NSStackView()

    private let store: RunCommandStore
    private let gate: RunCommandGate
    private let copy: (String) -> Void
    private var cancellables = Set<AnyCancellable>()
    /// Stop was pressed and the run has not finished yet.
    private var stopRequested = false
    /// What the card shows, for tests and accessibility.
    private(set) var titleText = ""
    private(set) var statusText = ""
    private(set) var shownOutput = ""

    init(record: RunRecord, expanded: Bool, store: RunCommandStore = .shared, gate: RunCommandGate? = nil,
         copy: @escaping (String) -> Void = RunResultCardView.copyToPasteboard) {
        self.runId = record.runId
        self.record = record
        self.isExpanded = expanded
        self.store = store
        self.gate = gate ?? RunCommandGate(store: store)
        self.copy = copy
        super.init(frame: .zero)
        build()
        render()
        // An expanded card for a running command streams new output as it arrives (appended in place, so
        // a selection the reader made stays).
        store.changes.sink { [weak self] change in
            guard let self, case .output(let id, let text) = change, id == self.runId, self.isExpanded,
                  self.record.isRunning else { return }
            self.output.append(text)
            self.shownOutput = self.store.liveText(self.runId)
            self.copyOutputButton.isEnabled = !self.shownOutput.isEmpty
        }.store(in: &cancellables)
    }

    required init?(coder: NSCoder) { fatalError() }

    /// The store changed this run (or the card was expanded): redraw.
    func update(record: RunRecord, expanded: Bool) {
        self.record = record
        isExpanded = expanded
        render()
    }

    // MARK: - Actions

    /// Stop pressed with `event` as the gesture. Internal so tests hand it crafted events.
    func performStop(event: NSEvent?) {
        guard record.isRunning, !stopRequested else { return }
        guard gate.permit(.stop, event: event, control: stopButton) else { return }
        store.stop(runId: runId)
        stopRequested = true
        render()
    }

    func performCopyCommand() { copy(record.script) }

    func performCopyOutput() { copy(shownOutput) }

    @objc private func togglePressed(_ sender: Any?) { store.setExpanded(runId, !store.isExpanded(runId)) }
    @objc private func stopPressed(_ sender: Any?) { performStop(event: stopButton.pressEvent) }
    @objc private func copyCommandPressed(_ sender: Any?) { performCopyCommand() }
    @objc private func copyOutputPressed(_ sender: Any?) { performCopyOutput() }

    // MARK: - Text

    /// Head, then "N lines omitted" when the middle was cut, then tail: what the card shows and Copy output copies.
    static func outputText(for output: RunOutput) -> String {
        guard output.omittedLines > 0 else { return output.shownText }
        let head = output.head.hasSuffix("\n") || output.head.isEmpty ? output.head : output.head + "\n"
        let noun = output.omittedLines == 1 ? "line" : "lines"
        return head + "… \(output.omittedLines) \(noun) omitted …\n" + output.tail
    }

    static func durationText(milliseconds ms: Int) -> String {
        if ms < 1000 { return "\(ms) ms" }
        if ms < 60_000 { return String(format: "%.1f s", Double(ms) / 1000) }
        let seconds = ms / 1000
        return "\(seconds / 60) m \(String(format: "%02d", seconds % 60)) s"
    }

    /// The first line of a command, with invisible and bidi characters made visible (`U+XXXX`).
    static func firstLine(of script: String) -> String {
        let line = script.split(separator: "\n", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? ""
        return visible(line)
    }

    /// Text the operator typed, shown as typed except that every character a reader cannot see or tell from
    /// another appears as `‹U+XXXX›` (`RunVisibleText`, the one function the sheet's field and the directory
    /// label use too).
    static func visible(_ text: String) -> String { RunVisibleText.visible(text) }

    private static let startFormatter: DateFormatter = {
        let f = DateFormatter()
        f.dateStyle = .none
        f.timeStyle = .medium
        return f
    }()

    static func copyToPasteboard(_ text: String) {
        let board = NSPasteboard.general
        board.clearContents()
        board.setString(text, forType: .string)
    }

    // MARK: - Building

    private func build() {
        wantsLayer = true
        layer?.backgroundColor = NSColor(white: 1, alpha: 0.05).cgColor
        layer?.cornerRadius = 8
        layer?.borderWidth = 1
        layer?.borderColor = Theme.borderInactive.cgColor
        translatesAutoresizingMaskIntoConstraints = false
        setAccessibilityRole(.group)
        setAccessibilityIdentifier("run-card")

        toggleButton.bezelStyle = .inline
        toggleButton.isBordered = false
        toggleButton.target = self
        toggleButton.action = #selector(togglePressed(_:))
        toggleButton.setAccessibilityIdentifier("run-card-toggle")
        toggleButton.setContentHuggingPriority(.required, for: .horizontal)

        titleField.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
        titleField.textColor = Theme.fg
        titleField.lineBreakMode = .byTruncatingTail
        titleField.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        titleField.translatesAutoresizingMaskIntoConstraints = false
        commandBlock.translatesAutoresizingMaskIntoConstraints = false
        commandBlock.addSubview(titleField)
        NSLayoutConstraint.activate([
            titleField.leadingAnchor.constraint(equalTo: commandBlock.leadingAnchor),
            titleField.trailingAnchor.constraint(equalTo: commandBlock.trailingAnchor),
            titleField.topAnchor.constraint(equalTo: commandBlock.topAnchor),
            titleField.bottomAnchor.constraint(equalTo: commandBlock.bottomAnchor),
        ])
        commandBlock.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        statusField.font = .systemFont(ofSize: 11, weight: .semibold)
        statusField.textColor = Theme.fgMuted
        statusField.setContentHuggingPriority(.required, for: .horizontal)
        statusField.setContentCompressionResistancePriority(.required, for: .horizontal)
        statusField.setAccessibilityIdentifier("run-card-status")

        stopButton.title = "Stop"
        stopButton.bezelStyle = .rounded
        stopButton.controlSize = .small
        stopButton.target = self
        stopButton.action = #selector(stopPressed(_:))
        stopButton.setAccessibilityIdentifier("run-card-stop")

        let header = NSStackView(views: [toggleButton, commandBlock, statusField, stopButton])
        header.orientation = .horizontal
        header.alignment = .centerY
        header.spacing = 8

        commandField.font = .monospacedSystemFont(ofSize: 12, weight: .regular)
        commandField.textColor = Theme.fg
        commandField.isSelectable = false  // a selectable field's editor would be a readable element; Copy command copies
        commandField.maximumNumberOfLines = 0
        commandField.setAccessibilityIdentifier("run-card-command")
        metaField.font = .systemFont(ofSize: 11)
        metaField.textColor = Theme.fgMuted
        metaField.isSelectable = false
        metaField.maximumNumberOfLines = 0
        incompleteField.font = .systemFont(ofSize: 11)
        incompleteField.textColor = .systemOrange
        incompleteField.stringValue = "Some of this run's output could not be loaded."

        copyCommandButton.title = "Copy command"
        copyCommandButton.bezelStyle = .rounded
        copyCommandButton.controlSize = .small
        copyCommandButton.target = self
        copyCommandButton.action = #selector(copyCommandPressed(_:))
        copyCommandButton.setAccessibilityIdentifier("run-card-copy-command")
        copyOutputButton.title = "Copy output"
        copyOutputButton.bezelStyle = .rounded
        copyOutputButton.controlSize = .small
        copyOutputButton.target = self
        copyOutputButton.action = #selector(copyOutputPressed(_:))
        copyOutputButton.setAccessibilityIdentifier("run-card-copy-output")
        buttonRow.setViews([copyCommandButton, copyOutputButton], in: .leading)
        buttonRow.orientation = .horizontal
        buttonRow.spacing = 8

        // Directory, start time and source are what the operator typed or chose: they sit with the command.
        let detailContent = NSStackView(views: [commandField, metaField])
        detailContent.orientation = .vertical
        detailContent.alignment = .leading
        detailContent.spacing = 4
        detailContent.translatesAutoresizingMaskIntoConstraints = false
        detailBlock.translatesAutoresizingMaskIntoConstraints = false
        detailBlock.addSubview(detailContent)
        NSLayoutConstraint.activate([
            detailContent.leadingAnchor.constraint(equalTo: detailBlock.leadingAnchor),
            detailContent.trailingAnchor.constraint(equalTo: detailBlock.trailingAnchor),
            detailContent.topAnchor.constraint(equalTo: detailBlock.topAnchor),
            detailContent.bottomAnchor.constraint(equalTo: detailBlock.bottomAnchor),
            commandField.widthAnchor.constraint(equalTo: detailContent.widthAnchor),
            metaField.widthAnchor.constraint(equalTo: detailContent.widthAnchor),
        ])

        detailStack.setViews([detailBlock, output, incompleteField, buttonRow], in: .top)
        detailStack.orientation = .vertical
        detailStack.alignment = .leading
        detailStack.spacing = 6

        let root = NSStackView(views: [header, detailStack])
        root.orientation = .vertical
        root.alignment = .leading
        root.spacing = 6
        root.translatesAutoresizingMaskIntoConstraints = false
        addSubview(root)
        NSLayoutConstraint.activate([
            root.topAnchor.constraint(equalTo: topAnchor, constant: 7),
            root.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -7),
            root.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            root.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            header.widthAnchor.constraint(equalTo: root.widthAnchor),
            detailStack.widthAnchor.constraint(equalTo: root.widthAnchor),
            detailBlock.widthAnchor.constraint(equalTo: detailStack.widthAnchor),
            output.widthAnchor.constraint(equalTo: detailStack.widthAnchor),
            incompleteField.widthAnchor.constraint(equalTo: detailStack.widthAnchor),
        ])
    }

    private func render() {
        titleText = Self.firstLine(of: record.script)
        titleField.stringValue = titleText
        commandBlock.spokenText = "Command: \(titleText)"
        switch record.status {
        case .running:
            statusText = stopRequested ? "Stopping\u{2026}" : "Running"
        case .finished(let outcome, let durationMs):
            stopRequested = false
            statusText = "\(outcome.statusText) · \(Self.durationText(milliseconds: durationMs))"
        }
        statusField.stringValue = statusText
        stopButton.isHidden = !record.isRunning
        stopButton.isEnabled = !stopRequested
        toggleButton.image = NSImage(systemSymbolName: isExpanded ? "chevron.down" : "chevron.right",
                                     accessibilityDescription: isExpanded ? "Collapse" : "Expand")
        toggleButton.setAccessibilityLabel(isExpanded ? "Collapse command result" : "Expand command result")
        // The command is read from the redacted block inside; this label never carries it (app-control reads labels).
        setAccessibilityLabel("Command result: \(statusText)")
        detailStack.isHidden = !isExpanded
        guard isExpanded else { return }

        // Drawn left to right whatever letters it holds (an offered command's order on screen is its byte order).
        commandField.attributedStringValue = NSAttributedString(
            string: Self.visible(record.script),
            attributes: CommandOfferRules.drawnAttributes(font: .monospacedSystemFont(ofSize: 12, weight: .regular)))
        let started = Self.startFormatter.string(from: record.startedAt)
        metaField.stringValue = "Directory: \(Self.visible(record.cwd))\nStarted: \(started)\nSource: \(record.source.label)"
        detailBlock.spokenText = "\(commandField.stringValue). \(metaField.stringValue)"
        shownOutput = record.isRunning ? store.liveText(runId) : Self.outputText(for: record.output)
        if output.text != shownOutput { output.setText(shownOutput) }
        incompleteField.isHidden = !record.outputIncomplete
        copyOutputButton.isEnabled = !shownOutput.isEmpty
    }
}

/// A small note for a run the daemon could not send whole: never silently nothing.
final class RunUnloadedNoteView: NSView {
    let runId: String
    init(runId: String) {
        self.runId = runId
        super.init(frame: .zero)
        let field = NSTextField(wrappingLabelWithString: "This run's output could not be loaded (run \(runId)).")
        field.font = .systemFont(ofSize: 11)
        field.textColor = .systemOrange
        field.maximumNumberOfLines = 0
        field.translatesAutoresizingMaskIntoConstraints = false
        addSubview(field)
        translatesAutoresizingMaskIntoConstraints = false
        NSLayoutConstraint.activate([
            field.topAnchor.constraint(equalTo: topAnchor, constant: 4),
            field.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -4),
            field.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            field.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
        ])
        setAccessibilityLabel("This run's output could not be loaded")
    }
    required init?(coder: NSCoder) { fatalError() }
}

/// A vertical stack of cards: the cards anchored to one turn, or the fallback stack above the queued
/// messages. Reuses a card for a run it already shows. The owner gives it a width (one constraint) and
/// measures it with `measureIsland`.
final class RunCardsStackView: NSView {
    private let stack = NSStackView()
    private var views: [String: NSView] = [:]
    private let store: RunCommandStore
    private(set) var entries: [RunCardEntry] = []

    init(store: RunCommandStore = .shared) {
        self.store = store
        super.init(frame: .zero)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 6
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: topAnchor),
            stack.bottomAnchor.constraint(equalTo: bottomAnchor),
            stack.leadingAnchor.constraint(equalTo: leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: trailingAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    var cardViews: [RunResultCardView] { stack.arrangedSubviews.compactMap { $0 as? RunResultCardView } }

    /// Show exactly `entries`, reusing the view of a run that is still there.
    func update(entries: [RunCardEntry]) {
        self.entries = entries
        var next: [String: NSView] = [:]
        var order: [NSView] = []
        var fresh: [NSView] = []
        for entry in entries {
            switch entry {
            case .run(let record):
                let expanded = store.isExpanded(record.runId)
                if let card = views[record.runId] as? RunResultCardView {
                    card.update(record: record, expanded: expanded)
                    next[record.runId] = card
                    order.append(card)
                } else {
                    let card = RunResultCardView(record: record, expanded: expanded, store: store)
                    fresh.append(card)
                    next[record.runId] = card
                    order.append(card)
                }
            case .unloaded(let runId):
                let note: RunUnloadedNoteView
                if let existing = views[runId] as? RunUnloadedNoteView {
                    note = existing
                } else {
                    note = RunUnloadedNoteView(runId: runId)
                    fresh.append(note)
                }
                next[runId] = note
                order.append(note)
            }
        }
        for (id, view) in views where next[id] == nil { stack.removeArrangedSubview(view); view.removeFromSuperview() }
        views = next
        for (i, view) in order.enumerated() {
            if stack.arrangedSubviews.indices.contains(i), stack.arrangedSubviews[i] === view { continue }
            if stack.arrangedSubviews.contains(view) { stack.removeArrangedSubview(view) }
            stack.insertArrangedSubview(view, at: i)
        }
        // A width constraint needs both views in one hierarchy: after the insert.
        for view in fresh { view.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true }
    }
}

/// The run cards with no turn to sit at, in a small stack directly above the queued messages. Zero height
/// when empty; never taller than `maxHeight` (it scrolls past that).
final class RunFallbackHostView: NSView {
    static let maxHeight: CGFloat = 220

    private let scroll = NSScrollView(frame: .zero)
    private let container = FlippedContainer(frame: .zero)
    let stack: RunCardsStackView
    private var heightConstraint: NSLayoutConstraint!

    private final class FlippedContainer: NSView { override var isFlipped: Bool { true } }

    init(store: RunCommandStore = .shared) {
        stack = RunCardsStackView(store: store)
        super.init(frame: .zero)
        container.translatesAutoresizingMaskIntoConstraints = false
        stack.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(stack)
        scroll.documentView = container
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.drawsBackground = false
        scroll.borderType = .noBorder
        scroll.translatesAutoresizingMaskIntoConstraints = false
        addSubview(scroll)
        heightConstraint = heightAnchor.constraint(equalToConstant: 0)
        NSLayoutConstraint.activate([
            scroll.topAnchor.constraint(equalTo: topAnchor),
            scroll.bottomAnchor.constraint(equalTo: bottomAnchor),
            scroll.leadingAnchor.constraint(equalTo: leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: trailingAnchor),
            container.widthAnchor.constraint(equalTo: scroll.contentView.widthAnchor),
            stack.topAnchor.constraint(equalTo: container.topAnchor, constant: 6),
            stack.bottomAnchor.constraint(equalTo: container.bottomAnchor, constant: -6),
            stack.leadingAnchor.constraint(equalTo: container.leadingAnchor, constant: 14),
            stack.trailingAnchor.constraint(equalTo: container.trailingAnchor, constant: -14),
            heightConstraint,
        ])
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    func update(entries: [RunCardEntry]) {
        stack.update(entries: entries)
        isHidden = entries.isEmpty
        guard !entries.isEmpty else { heightConstraint.constant = 0; return }
        container.layoutSubtreeIfNeeded()
        heightConstraint.constant = min(Self.maxHeight, container.fittingSize.height)
    }
}
