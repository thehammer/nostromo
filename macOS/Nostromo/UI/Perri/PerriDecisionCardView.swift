import AppKit

/// One decision Perri is waiting on, with her full draft and the answers the daemon offers. This is Kobe: the
/// draft is shown whole, as plain text, and nothing leaves the Mac.
///
/// An answer posts a review to GitHub as the operator and cannot be taken back, so it takes two person-only
/// steps. The answer button is a `PersonPressButton` through `PersonGate` and only opens an inline
/// confirmation; the confirmation's Post acts for a single click after the confirmation has been on screen
/// `PersonGate.armDelay` (the second click of a double-click, a synthetic or app-control event, a stale event and
/// an Accessibility press with VoiceOver off send nothing). Every sentence comes from `PerriDecisionCardModel`.
/// What Perri wrote is never rendered as markup: the draft is a plain-text view with no links.
final class PerriDecisionCardView: NSStackView {
    private(set) var answerButtons: [PersonPressButton] = []
    private(set) var postButton: PersonPressButton?
    private(set) var confirmationLabel: NSTextField?
    private(set) var cancelButton: NSButton?
    let draftTextView: NSTextView
    let statusLabel = NSTextField(wrappingLabelWithString: "")

    /// Called when the card's height changes (a confirmation opened or closed).
    var onSizeChange: (() -> Void)?

    let decision: PerriDecisionWire
    private(set) var lastResult: PerriAnswerResult?
    private(set) var isSending: Bool

    private let host: String
    private let timeZone: TimeZone
    private var model: PerriDecisionCardModel
    private let store: PerriDecisionsStore
    private let gate: PersonGate
    private let draftScroll: PerriDraftScrollView
    private let actionRow = NSStackView()
    private var confirming: PerriAnswer?
    private var confirmationShownAt: TimeInterval?

    init(decision: PerriDecisionWire, host: String, lastResult: PerriAnswerResult?, store: PerriDecisionsStore,
         gate: PersonGate, timeZone: TimeZone = .current) {
        self.decision = decision
        self.lastResult = lastResult
        self.store = store
        self.gate = gate
        self.host = host
        self.timeZone = timeZone
        let sending = store.isSending(decision.id)
        self.isSending = sending
        self.model = PerriDecisionCardModel(decision: decision, host: host, lastResult: lastResult,
                                            isSending: sending, timeZone: timeZone)
        let scroll = PerriDraftScrollView()
        self.draftScroll = scroll
        self.draftTextView = scroll.textView
        super.init(frame: .zero)
        build()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    /// Wrapping text wraps at the card's width: tell each label so before AppKit asks for its height.
    override func layout() {
        super.layout()
        let width = max(0, bounds.width - 20)
        for case let label as NSTextField in arrangedSubviews where label.preferredMaxLayoutWidth != width {
            label.preferredMaxLayoutWidth = width
        }
    }

    // MARK: Building

    private func build() {
        orientation = .vertical
        alignment = .leading
        spacing = 4
        edgeInsets = NSEdgeInsets(top: 8, left: 10, bottom: 8, right: 10)

        addFullWidth(headerRow())
        for title in model.memberTitles {
            addFullWidth(secondary(title, indent: true))
        }
        if let line = model.detailLine { addFullWidth(secondary(line)) }
        if let line = model.recommendationLine { addFullWidth(primary(line, weight: .semibold)) }
        for line in [model.confidenceLine, model.incompleteLine] {
            if let line { addFullWidth(secondary(line)) }
        }
        if let line = model.reasoningLine { addFullWidth(primary(line)) }
        if let draft = model.draftText {
            draftScroll.show(draft)
            addFullWidth(draftScroll)
        }
        if let line = model.autoSkipLine { addFullWidth(secondary(line)) }

        statusLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        statusLabel.textColor = .secondaryLabelColor
        showStatus()
        addFullWidth(statusLabel)

        actionRow.orientation = .horizontal
        actionRow.alignment = .centerY
        actionRow.spacing = 8
        addArrangedSubview(actionRow)
        showAnswers()
    }

    private func headerRow() -> NSView {
        let header = NSTextField(wrappingLabelWithString: "")
        let text = NSMutableAttributedString(string: model.headerLead, attributes: [
            .font: NSFont.systemFont(ofSize: 13, weight: .bold), .foregroundColor: NSColor.labelColor,
        ])
        text.append(NSAttributedString(string: model.headerRest, attributes: [
            .font: NSFont.systemFont(ofSize: 13), .foregroundColor: NSColor.labelColor,
        ]))
        header.attributedStringValue = text
        header.isSelectable = true
        header.allowsEditingTextAttributes = false
        header.setAccessibilityLabel(model.headerLine)
        guard model.showsAutoTag else { return header }
        let tag = NSTextField(labelWithString: "Auto")
        tag.font = .systemFont(ofSize: 10, weight: .semibold)
        tag.textColor = .secondaryLabelColor
        tag.setAccessibilityLabel("Auto mode")
        let row = NSStackView(views: [header, tag])
        row.orientation = .horizontal
        row.alignment = .firstBaseline
        row.spacing = 6
        return row
    }

    private func primary(_ text: String, weight: NSFont.Weight = .regular) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: 12, weight: weight)
        label.isSelectable = true
        label.allowsEditingTextAttributes = false
        return label
    }

    private func secondary(_ text: String, indent: Bool = false) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: (indent ? "\u{2022} " : "") + text)
        label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        label.textColor = .secondaryLabelColor
        return label
    }

    /// Added at the card's width less its insets, so wrapping text wraps.
    private func addFullWidth(_ view: NSView) {
        addArrangedSubview(view)
        view.translatesAutoresizingMaskIntoConstraints = false
        view.widthAnchor.constraint(equalTo: widthAnchor, constant: -20).isActive = true
    }

    // MARK: Answering

    private func showStatus() {
        statusLabel.stringValue = model.statusLine ?? ""
        statusLabel.isHidden = model.statusLine == nil
    }

    /// The answer buttons, or (after a person's click on one) the confirmation.
    private func showAnswers() {
        clearActionRow()
        confirming = nil
        confirmationShownAt = nil
        answerButtons = model.buttons.map { button in
            let b = PersonPressButton(title: button.label, target: self, action: #selector(answerPressed(_:)))
            b.bezelStyle = .rounded
            b.identifier = NSUserInterfaceItemIdentifier(button.answer.rawValue)
            b.setAccessibilityLabel(button.label)
            return b
        }
        answerButtons.forEach(actionRow.addArrangedSubview)
        actionRow.isHidden = answerButtons.isEmpty
        onSizeChange?()
    }

    private func showConfirmation(for answer: PerriAnswer) {
        clearActionRow()
        confirming = answer
        confirmationShownAt = gate.now()
        let label = NSTextField(wrappingLabelWithString: model.confirmation(for: answer))
        label.font = .systemFont(ofSize: 12, weight: .semibold)
        label.preferredMaxLayoutWidth = 320
        let post = PersonPressButton(title: "Post", target: self, action: #selector(postPressed(_:)))
        post.bezelStyle = .rounded
        post.setAccessibilityLabel("Post: " + model.confirmation(for: answer))
        let cancel = NSButton(title: "Cancel", target: self, action: #selector(cancelPressed(_:)))
        cancel.bezelStyle = .rounded
        confirmationLabel = label
        postButton = post
        cancelButton = cancel
        answerButtons = []
        for v in [label, post, cancel] { actionRow.addArrangedSubview(v) }
        actionRow.isHidden = false
        onSizeChange?()
    }

    private func clearActionRow() {
        for v in actionRow.arrangedSubviews {
            actionRow.removeArrangedSubview(v)
            v.removeFromSuperview()
        }
        confirmationLabel = nil
        postButton = nil
        cancelButton = nil
    }

    @objc private func answerPressed(_ sender: PersonPressButton) {
        // Only a person opens the confirmation; nothing is sent by this click.
        guard gate.permit(button: sender) != nil,
              let raw = sender.identifier?.rawValue, let answer = PerriAnswer(rawValue: raw) else { return }
        showConfirmation(for: answer)
    }

    @objc private func postPressed(_ sender: PersonPressButton) {
        // A press on a confirmation that is already gone (the second click of a double-click, a button held by
        // something else) does nothing.
        guard sender === postButton, let answer = confirming else { return }
        guard let gesture = gate.permitConfirmation(button: sender, shownAt: confirmationShownAt) else { return }
        store.answer(decisionId: decision.id, answer: answer, gesture: gesture)
        // Now, not on the pane's next rebuild: no button may be left to press while this one is on its way.
        lastResult = store.lastResults[decision.id]
        isSending = store.isSending(decision.id)
        model = PerriDecisionCardModel(decision: decision, host: host, lastResult: lastResult, isSending: isSending,
                                       timeZone: timeZone)
        showStatus()
        showAnswers()
    }

    @objc private func cancelPressed(_ sender: NSButton) {
        showAnswers()
    }

    /// For a card being replaced or removed: its Post, however long something holds on to it, does nothing.
    func closeConfirmation() {
        if confirming != nil { showAnswers() }
    }
}

/// The draft: monospaced, selectable, not editable, plain text with no link, in a scroll view with its own
/// scroll and a maximum height.
final class PerriDraftScrollView: NSScrollView {
    static let maxHeight: CGFloat = 220
    let textView: NSTextView

    private var measuredWidth: CGFloat = 0

    init() {
        let tv = NSTextView(frame: .zero)
        textView = tv
        super.init(frame: .zero)
        tv.isEditable = false
        tv.isSelectable = true
        tv.isRichText = false
        tv.importsGraphics = false
        tv.isAutomaticLinkDetectionEnabled = false
        tv.isAutomaticDataDetectionEnabled = false
        tv.isAutomaticQuoteSubstitutionEnabled = false
        tv.isAutomaticTextReplacementEnabled = false
        tv.displaysLinkToolTips = false
        tv.font = .monospacedSystemFont(ofSize: 11, weight: .regular)
        tv.textColor = .labelColor
        tv.drawsBackground = false
        tv.textContainerInset = NSSize(width: 6, height: 6)
        tv.isVerticallyResizable = true
        tv.isHorizontallyResizable = false
        tv.autoresizingMask = [.width]
        tv.textContainer?.widthTracksTextView = true
        documentView = tv
        hasVerticalScroller = true
        hasHorizontalScroller = false
        autohidesScrollers = true
        borderType = .lineBorder
        drawsBackground = false
        setAccessibilityLabel("Perri's draft review")
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    func show(_ text: String) {
        textView.string = text
        textView.font = .monospacedSystemFont(ofSize: 11, weight: .regular)
        textView.textColor = .labelColor
        invalidateIntrinsicContentSize()
    }

    override var intrinsicContentSize: NSSize {
        NSSize(width: NSView.noIntrinsicMetric, height: min(Self.maxHeight, ceil(contentHeight(width: bounds.width))))
    }

    override func layout() {
        super.layout()
        if abs(bounds.width - measuredWidth) > 0.5 {
            measuredWidth = bounds.width
            invalidateIntrinsicContentSize()
        }
    }

    /// The height the whole text needs at `width` (a default width before the first layout).
    private func contentHeight(width: CGFloat) -> CGFloat {
        guard let container = textView.textContainer, let manager = textView.layoutManager else { return 60 }
        let usable = max(120, (width > 0 ? width : 480) - 2 * textView.textContainerInset.width - 4)
        container.containerSize = NSSize(width: usable, height: .greatestFiniteMagnitude)
        manager.ensureLayout(for: container)
        return manager.usedRect(for: container).height + 2 * textView.textContainerInset.height + 4
    }
}
