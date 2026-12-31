import AppKit
import NostromoKit

/// What a person reads before auto mode is turned on here. In full until it was turned on on this Mac once under
/// these rules; a short reminder after that.
///
/// Its Turn on is the consent: it acts only for a person's single click after the sheet has been on screen
/// `PersonGate.armDelay`, and hands back the rules it DREW, whose digest is what is sent. Rules this app has no text
/// for cannot be agreed to: the sheet then has no Turn on.
final class PerriAutoModeSheet: NSWindowController {
    /// The rules drawn; nil when this app has none for the daemon's version.
    let rules: PerriAutoRules?
    let isShort: Bool
    private(set) var turnOnButton: PersonPressButton?
    let cancelButton = NSButton(title: "Cancel", target: nil, action: nil)

    /// Everything the sheet says, in order.
    private(set) var texts: [String] = []
    /// Called once, when the sheet has gone.
    var onClose: (() -> Void)?

    private static let contentWidth: CGFloat = 480

    private let gate: PersonGate
    private let onTurnOn: (PerriAutoRules, SharingGesture) -> Void
    private var shownAt: TimeInterval?
    private var isClosed = false

    init(state: PerriAutoStateWire, host: String, gate: PersonGate,
         onTurnOn: @escaping (PerriAutoRules, SharingGesture) -> Void) {
        rules = PerriAutoRules.rules(for: state.rulesVersion)
        isShort = state.configuredAtMac
        self.gate = gate
        self.onTurnOn = onTurnOn
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: Self.contentWidth, height: 200),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.title = "Perri's auto mode"
        window.isReleasedWhenClosed = false
        super.init(window: window)
        build(state: state, host: host)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    /// The sheet is on screen: its Turn on arms from now.
    func shown() { shownAt = gate.now() }

    override func close() {
        guard !isClosed else { return }
        isClosed = true
        shownAt = nil
        if let window, let parent = window.sheetParent { parent.endSheet(window) } else { window?.orderOut(nil) }
        onClose?()
    }

    /// Escape does what Cancel does.
    override func cancelOperation(_ sender: Any?) { close() }

    // MARK: Building

    private func build(state: PerriAutoStateWire, host: String) {
        guard let contentView = window?.contentView else { return }
        let stack = NSStackView()
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        stack.translatesAutoresizingMaskIntoConstraints = false
        contentView.addSubview(stack)

        stack.addArrangedSubview(label(PerriAutoCopy.sheetTitle, font: .systemFont(ofSize: 15, weight: .bold)))
        for text in bodyTexts(state: state, host: host) {
            stack.addArrangedSubview(label(text, font: .systemFont(ofSize: 12)))
        }

        let buttons = buttonBar()
        contentView.addSubview(buttons)

        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: contentView.topAnchor, constant: 20),
            stack.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 20),
            stack.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -20),
            buttons.topAnchor.constraint(equalTo: stack.bottomAnchor, constant: 18),
            buttons.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -20),
            buttons.bottomAnchor.constraint(equalTo: contentView.bottomAnchor, constant: -20),
        ])
        contentView.layoutSubtreeIfNeeded()
        window?.setContentSize(NSSize(width: Self.contentWidth, height: contentView.fittingSize.height))
    }

    /// Cancel, and Turn on only when there are rules to agree to.
    private func buttonBar() -> NSStackView {
        let buttons = NSStackView()
        buttons.orientation = .horizontal
        buttons.spacing = 12
        buttons.translatesAutoresizingMaskIntoConstraints = false
        cancelButton.target = self
        cancelButton.action = #selector(cancelPressed(_:))
        cancelButton.bezelStyle = .rounded
        buttons.addArrangedSubview(cancelButton)
        if rules != nil {
            let turnOn = PersonPressButton(title: "Turn on", target: self, action: #selector(turnOnPressed(_:)))
            turnOn.bezelStyle = .rounded
            turnOn.setAccessibilityLabel("Turn on Perri's auto mode")
            buttons.addArrangedSubview(turnOn)
            turnOnButton = turnOn
        }
        return buttons
    }

    private func bodyTexts(state: PerriAutoStateWire, host: String) -> [String] {
        guard let rules else { return [PerriAutoRules.updateNostromo] }
        if isShort {
            return ["Nostromo on \(host) posts Perri's recommendation to GitHub as you, without asking you first."
                        + " The rules are in Settings \u{25B8} Devices."]
        }
        return ["While auto mode is on, Nostromo on \(host) posts Perri's recommendation to GitHub as you, without"
                    + " asking you first, when every rule below holds."]
            + rules.macLines(account: state.account, hostEgress: state.hostEgress)
    }

    private func label(_ text: String, font: NSFont) -> NSTextField {
        texts.append(text)
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = font
        label.preferredMaxLayoutWidth = Self.contentWidth - 40
        label.maximumNumberOfLines = 0
        return label
    }

    // MARK: Actions

    @objc private func turnOnPressed(_ sender: PersonPressButton) {
        guard !isClosed, let rules, let gesture = gate.permitConfirmation(button: sender, shownAt: shownAt)
        else { return }
        onTurnOn(rules, gesture)
        close()
    }

    @objc private func cancelPressed(_ sender: Any?) { close() }
}
