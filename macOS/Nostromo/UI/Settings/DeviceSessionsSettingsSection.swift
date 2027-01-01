import AppKit
import Combine

/// Settings ▸ Devices: "New sessions from devices", the switch that lets an accepted iPhone or iPad start a session
/// on this Mac. It always shows the daemon's last `device_sessions_state`, never its own click.
///
/// The rules are the Perri switch's (`DevicePerriSettingsSection`): turning it ON is person-only, OFF is never gated,
/// and an unknown state is drawn mixed, from which a click sends OFF. A work Mac takes no sessions from devices, so
/// there it says so and cannot be turned on.
final class DeviceSessionsSettingsSection: NSStackView, DevicesSettingsSection {
    let sessionsSwitch = PersonPressButton(checkboxWithTitle: "New sessions from devices", target: nil, action: nil)
    let explainLabel = NSTextField(wrappingLabelWithString: DeviceAdminCopy.sessionsExplanation)
    let statusLabel = NSTextField(wrappingLabelWithString: "")

    var onSizeChange: (() -> Void)?

    private let model: DeviceAdminModel
    private let sharing: DeviceSharingStore
    private let gate: PersonGate
    private var subscriptions = Set<AnyCancellable>()

    init(model: DeviceAdminModel, sharing: DeviceSharingStore, gate: PersonGate) {
        self.model = model
        self.sharing = sharing
        self.gate = gate
        super.init(frame: .zero)
        build()
        for change in [model.objectWillChange, sharing.objectWillChange] {
            change.receive(on: DispatchQueue.main)
                .sink { [weak self] in self?.render() }
                .store(in: &subscriptions)
        }
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    private var isWorkMac: Bool { sharing.state?.available == .workEgress }

    /// Shows the daemon's state: never the click's own.
    func render() {
        let wasHidden = statusLabel.isHidden
        let before = statusLabel.stringValue
        // A work Mac found to be on can still be turned off.
        sessionsSwitch.isEnabled = model.canSwitchSessions && !(isWorkMac && model.sessionsFromDevices == false)
        sessionsSwitch.state = shownState
        let line = model.sessionsSwitchNote ?? model.sessionsNotice ?? (isWorkMac ? DeviceAdminCopy.sessionsWorkMac : nil)
        statusLabel.stringValue = line ?? ""
        statusLabel.isHidden = line == nil
        sessionsSwitch.setAccessibilityHelp(line)
        if wasHidden != statusLabel.isHidden || before != statusLabel.stringValue { onSizeChange?() }
    }

    /// Mixed while the daemon's answer is unknown. A daemon without the feature starts nothing: a known off.
    private var shownState: NSControl.StateValue {
        if model.connected && !model.sessionsSupported { return .off }
        switch model.sessionsFromDevices {
        case true?: return .on
        case false?: return .off
        case nil: return .mixed
        }
    }

    @objc private func sessionsClicked(_ sender: PersonPressButton) {
        // Only a known OFF can be turned on, and never on a work Mac; anything else sends OFF. The button's own
        // state is not read (an Accessibility press leaves it untouched, a real click flips it first).
        let wantsOn = model.sessionsFromDevices == false && !isWorkMac
        model.setSessionsFromDevices(wantsOn, gesture: gate.verdict(button: sender))
        // Not applied until the daemon says so: put the button back to what it last said.
        render()
    }

    private func build() {
        sessionsSwitch.setButtonType(.switch)
        sessionsSwitch.allowsMixedState = true
        sessionsSwitch.target = self
        sessionsSwitch.action = #selector(sessionsClicked(_:))
        sessionsSwitch.setAccessibilityLabel("New sessions from devices")
        for label in [explainLabel, statusLabel] {
            label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            label.textColor = .secondaryLabelColor
            label.preferredMaxLayoutWidth = 460
            label.maximumNumberOfLines = 0
        }
        statusLabel.isHidden = true
        for v in [sessionsSwitch, explainLabel, statusLabel] { addArrangedSubview(v) }
        orientation = .vertical
        alignment = .leading
        spacing = 8
        render()
    }
}
