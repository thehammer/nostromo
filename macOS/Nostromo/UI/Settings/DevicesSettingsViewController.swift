import AppKit
import Combine

/// The person-only gate for the "Approvals from devices" switch, the same mechanism as `RunCommandGate`:
/// turning it ON acts only for a person's real click or key on the button (`PersonPressButton.pressEvent`
/// through `TerminalInputGuard.allowsControl`, the one gate terminals use). A synthetic event, one app-control
/// marked, a stale one, a missing one (an Accessibility press) with VoiceOver off all refuse. Turning it OFF
/// never asks. The seams are the ones `HumanGesture` exposes, for tests.
struct DeviceApprovalsGate {
    var voiceOverEnabled: () -> Bool = { NSWorkspace.shared.isVoiceOverEnabled }
    var allowsSynthetic: () -> Bool = { SyntheticInputGate.allowsSynthetic }
    var now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }

    func verdict(event: NSEvent?, control: NSView) -> HumanGestureVerdict {
        TerminalInputGuard.allowsControl(event: event, control: control, voiceOverEnabled: voiceOverEnabled,
                                         allowsSynthetic: allowsSynthetic, now: now)
            ? .human(sourcePid: nil, sourceState: nil)
            : .refused(reason: .notAUserEvent)
    }
}

/// Settings ▸ Devices: the "Approvals from devices" switch. It always shows the daemon's last
/// `device_approvals_state`; a click sends the verb and the button follows the next state frame.
final class DevicesSettingsViewController: NSViewController {
    let approvalsSwitch = PersonPressButton(checkboxWithTitle: "Approvals from devices", target: nil, action: nil)
    let explainLabel = NSTextField(wrappingLabelWithString:
        "Your iPhone can Allow once or Deny a request waiting in a session it can send to. "
        + "Allow asks for Face ID each time. Off by default.")
    let statusLabel = NSTextField(wrappingLabelWithString: "")

    private let model: DeviceAdminModel
    private let gate: DeviceApprovalsGate
    private var cancellables: Set<AnyCancellable> = []

    init(model: DeviceAdminModel = AppStore.shared.deviceAdmin, gate: DeviceApprovalsGate = DeviceApprovalsGate()) {
        self.model = model
        self.gate = gate
        super.init(nibName: nil, bundle: nil)
        title = "Devices"
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    override func loadView() {
        approvalsSwitch.setButtonType(.switch)
        approvalsSwitch.target = self
        approvalsSwitch.action = #selector(approvalsClicked(_:))
        approvalsSwitch.setAccessibilityLabel("Approvals from devices")
        for label in [explainLabel, statusLabel] {
            label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            label.textColor = .secondaryLabelColor
            label.preferredMaxLayoutWidth = 460
            label.maximumNumberOfLines = 0
        }
        statusLabel.isHidden = true
        let column = NSStackView(views: [approvalsSwitch, explainLabel, statusLabel])
        column.orientation = .vertical
        column.alignment = .leading
        column.spacing = 8
        column.translatesAutoresizingMaskIntoConstraints = false
        let container = NSView()
        container.addSubview(column)
        NSLayoutConstraint.activate([
            column.topAnchor.constraint(equalTo: container.topAnchor, constant: 24),
            column.leadingAnchor.constraint(equalTo: container.leadingAnchor, constant: 24),
            column.trailingAnchor.constraint(lessThanOrEqualTo: container.trailingAnchor, constant: -24),
            column.bottomAnchor.constraint(equalTo: container.bottomAnchor, constant: -24),
            container.widthAnchor.constraint(greaterThanOrEqualToConstant: 520),
        ])
        view = container

        model.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.render() }
            .store(in: &cancellables)
        render()
        container.layoutSubtreeIfNeeded()
        preferredContentSize = container.fittingSize
    }

    /// Shows the daemon's state: never the click's own.
    func render() {
        approvalsSwitch.isEnabled = model.canSwitchApprovals
        approvalsSwitch.state = model.approvalsFromDevices == true ? .on : .off
        let line = model.approvalsSwitchNote ?? model.approvalsNotice
        statusLabel.stringValue = line ?? ""
        statusLabel.isHidden = line == nil
        approvalsSwitch.setAccessibilityHelp(line)
    }

    @objc private func approvalsClicked(_ sender: PersonPressButton) {
        let on = sender.state == .on
        model.setApprovalsFromDevices(on, gesture: gate.verdict(event: sender.pressEvent, control: sender))
        // Not applied until the daemon says so: put the button back to what it last said.
        render()
    }
}
