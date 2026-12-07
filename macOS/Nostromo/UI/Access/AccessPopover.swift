import AppKit
import Combine

/// The popover the access chip opens: why a session is, or is not, open to the operator's devices, and the
/// one action the daemon offers (`action`): Keep on This Mac (a tightening: a plain button, no gate, no
/// confirmation) or Share with My Devices… (a loosening: a `PersonPressButton` through `SharingGate`, which
/// swaps the bottom of the popover for a confirmation whose Share is gated the same way).
///
/// Lines in order, each its own accessibility element, buttons after them in key-view order: the headline,
/// a line per blocker, what is shared and marked, the send lines, who is open here, the uplink line, the
/// action, and under it one line for a refused or unsaved change. It redraws from the store's pushed state
/// while open, so a new mark, a share, a re-keep or a device coming or going shows within a moment.
final class AccessPopoverController: NSViewController {
    private let tag: String
    private let store: DeviceSharingStore
    private let presence: () -> [String]
    private let gate: SharingGate
    private let now: () -> Date
    private let calendar: Calendar
    /// When the confirmation went on screen (the gate's clock): its Share is armed only after a short delay.
    private var confirmShownAt: TimeInterval?
    private let stack = NSStackView()
    private var subscriptions: Set<AnyCancellable> = []

    /// Called when the session has no entry any more (the popover has nothing to say).
    var onEmpty: (() -> Void)?

    private(set) var isConfirming = false
    /// The details lines currently shown, in order (headline first), for tests and VoiceOver order checks.
    private(set) var lineTexts: [String] = []
    private(set) var noticeText: String?
    private(set) var actionButton: NSButton?
    private(set) var confirmShareButton: PersonPressButton?
    private(set) var cancelButton: NSButton?
    /// Everything in the stack, top to bottom: the accessibility and key-view order.
    var orderedViews: [NSView] { stack.arrangedSubviews }

    static let width: CGFloat = 320

    private let presenceChanges: AnyPublisher<Void, Never>

    init(tag: String, store: DeviceSharingStore, presence: @escaping () -> [String],
         presenceChanges: AnyPublisher<Void, Never> = Empty().eraseToAnyPublisher(), gate: SharingGate = SharingGate(),
         now: @escaping () -> Date = Date.init, calendar: Calendar = .current) {
        self.calendar = calendar
        self.presenceChanges = presenceChanges
        self.tag = tag
        self.store = store
        self.presence = presence
        self.gate = gate
        self.now = now
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func loadView() {
        let root = NSView()
        root.appearance = NSAppearance(named: .darkAqua)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 6
        stack.translatesAutoresizingMaskIntoConstraints = false
        root.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: root.topAnchor, constant: 12),
            stack.leadingAnchor.constraint(equalTo: root.leadingAnchor, constant: 14),
            stack.trailingAnchor.constraint(equalTo: root.trailingAnchor, constant: -14),
            stack.bottomAnchor.constraint(equalTo: root.bottomAnchor, constant: -12),
            root.widthAnchor.constraint(equalToConstant: Self.width),
        ])
        view = root
        store.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.rebuildSoon() }
            .store(in: &subscriptions)
        presenceChanges
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.rebuildSoon() }
            .store(in: &subscriptions)
        rebuild()
    }

    /// `objectWillChange` fires before the new value is set: read it on the next turn.
    private func rebuildSoon() {
        DispatchQueue.main.async { [weak self] in self?.rebuild() }
    }

    /// Redraw from the store. Exposed for tests (the sink is asynchronous).
    func rebuild() {
        for v in stack.arrangedSubviews { stack.removeArrangedSubview(v); v.removeFromSuperview() }
        actionButton = nil; confirmShareButton = nil; cancelButton = nil; noticeText = nil
        guard let session = store.entry(for: tag) else {
            lineTexts = []
            onEmpty?()
            return
        }
        if isConfirming && session.action != .share { isConfirming = false }
        if isConfirming {
            lineTexts = []
            buildConfirmation(session)
        } else {
            lineTexts = AccessCopy.popoverLines(session, presence: presence(), uplinkConnected: store.state?.uplinkConnected ?? true,
                                                health: store.state?.health ?? .ok, now: now(), calendar: calendar)
            for (index, text) in lineTexts.enumerated() { add(line: text, headline: index == 0) }
            buildAction(session)
        }
        view.layoutSubtreeIfNeeded()
        preferredContentSize = NSSize(width: Self.width, height: stack.fittingSize.height + 24)
    }

    // MARK: Building

    private func add(line text: String, headline: Bool = false, bold: Bool = false) {
        let field = NSTextField(wrappingLabelWithString: text)
        field.font = headline || bold ? .systemFont(ofSize: 13, weight: .semibold) : .systemFont(ofSize: 12)
        field.textColor = NSColor.white.withAlphaComponent(headline || bold ? 0.95 : 0.88)
        field.preferredMaxLayoutWidth = Self.width - 28
        field.isSelectable = false
        field.setAccessibilityElement(true)
        field.setAccessibilityRole(.staticText)
        field.setAccessibilityLabel(text)
        stack.addArrangedSubview(field)
    }

    private func buildAction(_ session: SessionSharingWire) {
        switch session.action {
        case .keep:
            let button = NSButton(title: AccessCopy.keepButton, target: self, action: #selector(keepPressed))
            button.bezelStyle = .rounded
            actionButton = button
            stack.addArrangedSubview(button)
        case .share:
            let button = PersonPressButton(frame: .zero)
            button.title = AccessCopy.shareButton
            button.bezelStyle = .rounded
            button.target = self
            button.action = #selector(sharePressed(_:))
            actionButton = button
            stack.addArrangedSubview(button)
        case .none:
            break
        }
        if let notice = store.sessionNotices[tag] {
            noticeText = notice
            add(line: notice)
        }
    }

    private func buildConfirmation(_ session: SessionSharingWire) {
        add(line: AccessCopy.confirmShareTitle, headline: true)
        add(line: AccessCopy.confirmShareBody)
        if session.touchesRemoteShell {
            add(line: AccessCopy.productionShellBold, bold: true)
            add(line: AccessCopy.productionShellRest)
        }
        let cancel = NSButton(title: AccessCopy.cancel, target: self, action: #selector(cancelPressed))
        cancel.bezelStyle = .rounded
        let share = PersonPressButton(frame: .zero)
        share.title = AccessCopy.share
        share.bezelStyle = .rounded
        share.target = self
        share.action = #selector(confirmSharePressed(_:))
        // Cancel on the leading side, Share on the trailing side: Share never sits where the button that
        // opened this confirmation was, so the second click of a double-click cannot land on it.
        let spacer = NSView()
        spacer.setContentHuggingPriority(NSLayoutConstraint.Priority(1), for: .horizontal)
        let row = NSStackView(views: [cancel, spacer, share])
        row.orientation = .horizontal
        row.spacing = 8
        row.translatesAutoresizingMaskIntoConstraints = false
        cancelButton = cancel
        confirmShareButton = share
        stack.addArrangedSubview(row)
        row.widthAnchor.constraint(equalTo: stack.widthAnchor).isActive = true
        if let notice = store.sessionNotices[tag] {
            noticeText = notice
            add(line: notice)
        }
    }

    // MARK: Actions

    @objc private func keepPressed() {
        store.keep(tag: tag)
    }

    /// Share with My Devices…: only a person's press opens the confirmation. A refusal does nothing.
    @objc func sharePressed(_ sender: PersonPressButton) {
        guard gate.permit(button: sender) != nil else { return }
        isConfirming = true
        confirmShownAt = gate.now()
        rebuild()
    }

    @objc func cancelPressed() {
        isConfirming = false
        rebuild()
    }

    /// The confirmation's Share: sends `session_sharing_set share` with the person's gesture. A refusal
    /// sends nothing: a press by anything but a person, part of a multi-click, or before the confirmation
    /// has been on screen for `SharingGate.armDelay`.
    @objc func confirmSharePressed(_ sender: PersonPressButton) {
        guard let gesture = gate.permitConfirmation(button: sender, shownAt: confirmShownAt) else { return }
        store.share(tag: tag, gesture: gesture)
        isConfirming = false
        rebuild()
    }
}

/// The popover itself, one per input bar.
final class AccessPopover: NSPopover, NSPopoverDelegate {
    let controller: AccessPopoverController
    var onDidClose: (() -> Void)?

    init(controller: AccessPopoverController) {
        self.controller = controller
        super.init()
        behavior = .transient
        animates = false
        appearance = NSAppearance(named: .darkAqua)
        contentViewController = controller
        delegate = self
        controller.onEmpty = { [weak self] in self?.close() }
    }

    func popoverDidClose(_ notification: Notification) { onDidClose?() }

    required init?(coder: NSCoder) { fatalError() }
}
