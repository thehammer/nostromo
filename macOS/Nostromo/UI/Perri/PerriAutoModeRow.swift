import AppKit
import Combine
import NostromoKit

/// Auto mode's row on this Mac: at the top of the Perri pane and in Settings ▸ Devices. It follows the store
/// and draws `PerriAutoModeModel`.
///
/// Turn on… and Keep it on let the daemon post as the operator without asking, so they take a person's gesture
/// (`PersonPressButton` through `PersonGate`); Turn on… only opens the sheet, whose own Turn on is the consent.
/// Turn off is a plain button: anything may press it.
final class PerriAutoModeRow: NSStackView {
    /// The controls on offer now; nil when the state offers none.
    var turnOnButton: PersonPressButton? { model.buttons.contains(.turnOn) ? turnOn : nil }
    var keepOnButton: PersonPressButton? { model.buttons.contains(.keepOn) ? keepOn : nil }
    var turnOffButton: NSButton? { model.buttons.contains(.turnOff) ? turnOff : nil }

    private(set) var model: PerriAutoModeModel
    /// The sheet that is up.
    private(set) var sheet: PerriAutoModeSheet?

    /// Settings shows the row whatever the daemon offers; the pane only when it has auto mode.
    var alwaysShown = false { didSet { render() } }
    var onSizeChange: (() -> Void)?

    private let store: PerriAutoStore
    private let gate: PersonGate
    private let host: String
    private let timeZone: TimeZone
    private let now: () -> Date
    private let present: (PerriAutoModeSheet, NSWindow) -> Void

    private let headline = NSTextField(wrappingLabelWithString: "")
    private let detail = NSTextField(wrappingLabelWithString: "")
    private let banner = NSTextField(wrappingLabelWithString: "")
    private let notice = NSTextField(wrappingLabelWithString: "")
    private let turnOn = PersonPressButton(title: PerriAutoModeModel.Button.turnOn.title, target: nil, action: nil)
    private let keepOn = PersonPressButton(title: PerriAutoModeModel.Button.keepOn.title, target: nil, action: nil)
    private let turnOff = NSButton(title: PerriAutoModeModel.Button.turnOff.title, target: nil, action: nil)
    private let buttonRow = NSStackView()
    private var subscription: AnyCancellable?

    init(store: PerriAutoStore, gate: PersonGate = PersonGate(), host: String = PerriHostName.current,
         timeZone: TimeZone = .current, now: @escaping () -> Date = Date.init,
         present: @escaping (PerriAutoModeSheet, NSWindow) -> Void = PerriAutoModeRow.presentAsSheet) {
        self.store = store
        self.gate = gate
        self.host = host
        self.timeZone = timeZone
        self.now = now
        self.present = present
        model = PerriAutoModeModel(state: nil, now: now())
        super.init(frame: .zero)
        build()
        render()
        subscription = store.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.render() }
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    /// Wrapping text wraps at the row's width: tell each label so before AppKit asks for its height.
    override func layout() {
        super.layout()
        let width = max(0, bounds.width - 20)
        for case let label as NSTextField in arrangedSubviews where label.preferredMaxLayoutWidth != width {
            label.preferredMaxLayoutWidth = width
        }
    }

    /// Shows the daemon's state, never a click's own.
    func render() {
        let next = PerriAutoModeModel(state: store.state, notice: store.notice, supported: store.supported,
                                      offline: store.offline, now: now(), timeZone: timeZone)
        // It was turned on elsewhere, or can no longer be: there is nothing left to agree to.
        if !next.buttons.contains(.turnOn) { sheet?.close() }
        let hides = !(store.available || alwaysShown)
        guard next != model || hides != isHidden else { return }
        model = next
        isHidden = hides
        headline.attributedStringValue = headlineText(next)
        headline.setAccessibilityLabel(next.headline.replacingOccurrences(of: " · ", with: ", "))
        show(next.detailLine, in: detail)
        show(next.bannerLine, in: banner)
        show(next.noticeLine, in: notice)
        turnOn.isHidden = !next.buttons.contains(.turnOn)
        keepOn.isHidden = !next.buttons.contains(.keepOn)
        turnOff.isHidden = !next.buttons.contains(.turnOff)
        buttonRow.isHidden = next.buttons.isEmpty
        onSizeChange?()
    }

    /// The live way to put the sheet up. The window keeps it alive while it is.
    static func presentAsSheet(_ sheet: PerriAutoModeSheet, on window: NSWindow) {
        guard let sheetWindow = sheet.window else { return }
        window.beginSheet(sheetWindow) { _ in withExtendedLifetime(sheet) {} }
    }

    // MARK: Building

    private func build() {
        orientation = .vertical
        alignment = .leading
        spacing = 4
        edgeInsets = NSEdgeInsets(top: 8, left: 10, bottom: 4, right: 10)
        for label in [detail, banner, notice] {
            label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            label.textColor = .secondaryLabelColor
        }
        banner.textColor = .labelColor
        notice.textColor = .systemRed
        configure(turnOn, #selector(turnOnPressed(_:)), "Turn on Perri's auto mode")
        configure(keepOn, #selector(keepOnPressed(_:)), "Keep Perri's auto mode on")
        configure(turnOff, #selector(turnOffPressed(_:)), "Turn off Perri's auto mode")
        buttonRow.orientation = .horizontal
        buttonRow.spacing = 8
        for button in [turnOn, keepOn, turnOff] { buttonRow.addArrangedSubview(button) }
        for view in [headline, detail, banner, notice, buttonRow] { addArrangedSubview(view) }
        for label in [headline, detail, banner, notice] {
            label.translatesAutoresizingMaskIntoConstraints = false
            label.widthAnchor.constraint(lessThanOrEqualTo: widthAnchor, constant: -20).isActive = true
        }
        // Drawn before the first state comes.
        show(nil, in: detail)
        show(nil, in: banner)
        show(nil, in: notice)
        for button in [turnOn, keepOn, turnOff] { button.isHidden = true }
        headline.attributedStringValue = headlineText(model)
    }

    private func configure(_ button: NSButton, _ action: Selector, _ spoken: String) {
        button.bezelStyle = .rounded
        button.target = self
        button.action = action
        button.setAccessibilityLabel(spoken)
    }

    private func show(_ text: String?, in label: NSTextField) {
        label.stringValue = text ?? ""
        label.isHidden = text == nil
    }

    private func headlineText(_ model: PerriAutoModeModel) -> NSAttributedString {
        let text = NSMutableAttributedString(string: model.headlineLead, attributes: [
            .font: NSFont.systemFont(ofSize: 12, weight: .semibold),
            .foregroundColor: model.isOn ? NSColor.controlAccentColor : NSColor.labelColor,
        ])
        text.append(NSAttributedString(string: model.headlineRest, attributes: [
            .font: NSFont.systemFont(ofSize: 12), .foregroundColor: NSColor.labelColor,
        ]))
        return text
    }

    // MARK: Actions

    @objc private func turnOnPressed(_ sender: PersonPressButton) {
        // Only a person opens the sheet; nothing is sent by this click.
        guard gate.permit(button: sender) != nil, sheet == nil, let state = store.state, let window else { return }
        let sheet = PerriAutoModeSheet(state: state, host: host, gate: gate) { [store] rules, gesture in
            store.turnOn(rules: rules, gesture: gesture)
        }
        sheet.onClose = { [weak self] in self?.sheet = nil }
        self.sheet = sheet
        present(sheet, window)
        sheet.shown()
    }

    @objc private func keepOnPressed(_ sender: PersonPressButton) {
        store.keepOn(gesture: gate.permit(button: sender))
    }

    @objc private func turnOffPressed(_ sender: NSButton) { store.turnOff() }
}
