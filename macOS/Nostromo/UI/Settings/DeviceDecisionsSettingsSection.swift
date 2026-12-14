import AppKit
import Combine

/// Settings ▸ Devices: "Decisions from devices", the switch that lets an accepted iPhone or iPad answer a
/// decision a session on this Mac is asking. It always shows the daemon's last `device_decisions_state`, never its own click.
///
/// Turning it ON is the permissive direction and is person-only: the switch is a `PersonPressButton`, so
/// `PersonGate` sees the real event (or none, for an Accessibility press) and the model refuses anything that
/// is not a person. Turning it OFF is never gated. The daemon's answer is unknown before its first reply, after
/// a refused read, and while not connected: the switch is drawn mixed then, and a click from mixed sends OFF,
/// never ON (the person can always tighten; loosening needs a known "off" to start from).
final class DeviceDecisionsSettingsSection: NSStackView, DevicesSettingsSection {
    let decisionsSwitch = PersonPressButton(checkboxWithTitle: "Decisions from devices", target: nil, action: nil)
    let explainLabel = NSTextField(wrappingLabelWithString: DeviceAdminCopy.decisionsExplanation)
    let statusLabel = NSTextField(wrappingLabelWithString: "")

    var onSizeChange: (() -> Void)?

    private let model: DeviceAdminModel
    private let gate: PersonGate
    private var subscription: AnyCancellable?

    init(model: DeviceAdminModel, gate: PersonGate) {
        self.model = model
        self.gate = gate
        super.init(frame: .zero)
        build()
        subscription = model.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.render() }
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    /// Shows the daemon's state: never the click's own.
    func render() {
        let wasHidden = statusLabel.isHidden
        let before = statusLabel.stringValue
        decisionsSwitch.isEnabled = model.canSwitchDecisions
        decisionsSwitch.state = shownState
        let line = model.decisionsSwitchNote ?? model.decisionsNotice
        statusLabel.stringValue = line ?? ""
        statusLabel.isHidden = line == nil
        decisionsSwitch.setAccessibilityHelp(line)
        if wasHidden != statusLabel.isHidden || before != statusLabel.stringValue { onSizeChange?() }
    }

    /// Mixed while the daemon's answer is unknown. A daemon without the feature cannot take decisions from devices:
    /// that is a known off.
    private var shownState: NSControl.StateValue {
        if model.connected && !model.decisionsSupported { return .off }
        switch model.decisionsFromDevices {
        case true?: return .on
        case false?: return .off
        case nil: return .mixed
        }
    }

    @objc private func decisionsClicked(_ sender: PersonPressButton) {
        // The click asks for the opposite of what the daemon last said, and only a known OFF can be turned on:
        // from unknown or on it sends OFF (a tightening, never gated). The button's own state is not read (an
        // Accessibility press leaves it untouched, a real click flips it first).
        let wantsOn = model.decisionsFromDevices == false
        model.setDecisionsFromDevices(wantsOn, gesture: gate.verdict(button: sender))
        // Not applied until the daemon says so: put the button back to what it last said.
        render()
    }

    private func build() {
        decisionsSwitch.setButtonType(.switch)
        decisionsSwitch.allowsMixedState = true
        decisionsSwitch.target = self
        decisionsSwitch.action = #selector(decisionsClicked(_:))
        decisionsSwitch.setAccessibilityLabel("Decisions from devices")
        for label in [explainLabel, statusLabel] {
            label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            label.textColor = .secondaryLabelColor
            label.preferredMaxLayoutWidth = 460
            label.maximumNumberOfLines = 0
        }
        statusLabel.isHidden = true
        for v in [decisionsSwitch, explainLabel, statusLabel] { addArrangedSubview(v) }
        orientation = .vertical
        alignment = .leading
        spacing = 8
        render()
    }
}
