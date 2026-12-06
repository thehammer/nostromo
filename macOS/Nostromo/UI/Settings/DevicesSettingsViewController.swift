import AppKit
import Combine

/// What the Devices section's two checkboxes show for the daemon's last state. The checkboxes always show the
/// daemon's answer, never their own click.
struct DevicesPresentation: Equatable {
    var mainEnabled: Bool
    var mainOn: Bool
    var subEnabled: Bool
    var subOn: Bool
    /// The line saying why the controls are disabled, nil while they work.
    var disabledLine: String?
    /// Whether the read-only "older marks" line shows (`also_share_unreasoned_marks`, set in config).
    var showsUnreasonedLine: Bool

    static func make(featurePresent: Bool, connected: Bool, state: DeviceSharingStateWire?) -> DevicesPresentation {
        let setting = state?.setting
        let reason = AccessCopy.settingsDisabledReason(featurePresent: featurePresent, connected: connected, state: state)
        let on = setting?.shareSessionsWithDevices ?? false
        return DevicesPresentation(
            mainEnabled: reason == nil, mainOn: on,
            subEnabled: reason == nil && on,
            subOn: setting?.alsoShareRemoteShellSessions ?? false,
            disabledLine: reason,
            showsUnreasonedLine: reason == nil && setting?.alsoShareUnreasonedMarks == true)
    }
}

/// Settings ▸ Devices: "Share sessions with my devices" and, under it, "Also share sessions that have shown
/// remote-shell output". Turning either ON is a loosening: it goes through `SharingGate` (the checkboxes are
/// `PersonPressButton`s, so the gate sees the real event) and then an inline confirmation whose button is gated
/// the same way; the checkbox stays off until the daemon's state says on. Turning one OFF sends at once.
final class DevicesSettingsViewController: NSViewController {
    enum Confirmation: Equatable { case main, sub }

    let mainCheckbox = PersonPressButton(frame: .zero)
    let subCheckbox = PersonPressButton(frame: .zero)
    let explanationLabel = NSTextField(wrappingLabelWithString: AccessCopy.settingExplanation)
    let statusLabel = NSTextField(wrappingLabelWithString: "")
    let unreasonedLabel = NSTextField(wrappingLabelWithString: AccessCopy.unreasonedLine)
    let noticeLabel = NSTextField(wrappingLabelWithString: "")
    private(set) var confirmation: Confirmation?
    private(set) var mainConfirmBox = NSStackView()
    private(set) var subConfirmBox = NSStackView()
    private(set) var turnOnButton = PersonPressButton(frame: .zero)
    private(set) var shareThemButton = PersonPressButton(frame: .zero)
    private(set) var mainCancelButton = NSButton()
    private(set) var subCancelButton = NSButton()

    private let sharing: DeviceSharingStore
    private let gate: SharingGate
    private var subscription: AnyCancellable?

    init(sharing: DeviceSharingStore = AppStore.shared.deviceSharing, gate: SharingGate = SharingGate()) {
        self.sharing = sharing
        self.gate = gate
        super.init(nibName: nil, bundle: nil)
        title = "Devices"
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    override func loadView() {
        for box in [mainCheckbox, subCheckbox] {
            box.setButtonType(.switch)
            box.target = self
        }
        mainCheckbox.title = AccessCopy.settingTitle
        mainCheckbox.action = #selector(mainClicked(_:))
        subCheckbox.title = AccessCopy.subSettingTitle
        subCheckbox.action = #selector(subClicked(_:))
        for label in [explanationLabel, statusLabel, unreasonedLabel, noticeLabel] {
            label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            label.textColor = .secondaryLabelColor
            label.preferredMaxLayoutWidth = 460
            label.maximumNumberOfLines = 0
        }
        noticeLabel.textColor = .systemRed
        noticeLabel.isHidden = true

        mainConfirmBox = makeConfirmation(title: AccessCopy.confirmSettingTitle, body: AccessCopy.confirmSettingBody,
                                          confirm: turnOnButton, confirmTitle: AccessCopy.turnOn,
                                          confirmAction: #selector(turnOnPressed(_:)), cancel: mainCancelButton)
        subConfirmBox = makeConfirmation(title: AccessCopy.confirmSubTitle, body: AccessCopy.confirmSubBody,
                                         confirm: shareThemButton, confirmTitle: AccessCopy.shareThem,
                                         confirmAction: #selector(shareThemPressed(_:)), cancel: subCancelButton)

        let subRow = NSStackView(views: [subCheckbox])
        subRow.edgeInsets = NSEdgeInsets(top: 0, left: 20, bottom: 0, right: 0)
        let column = NSStackView(views: [mainCheckbox, explanationLabel, mainConfirmBox, subRow, subConfirmBox,
                                         unreasonedLabel, statusLabel, noticeLabel])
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

        subscription = sharing.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.render() }
        render()
        container.layoutSubtreeIfNeeded()
        preferredContentSize = container.fittingSize
    }

    // MARK: Rendering

    /// Show the daemon's state: checkboxes, disabled line, notice, and whichever confirmation is open.
    func render() {
        let shown = DevicesPresentation.make(featurePresent: sharing.featurePresent, connected: sharing.connected,
                                             state: sharing.state)
        mainCheckbox.isEnabled = shown.mainEnabled
        mainCheckbox.state = shown.mainOn ? .on : .off
        subCheckbox.isEnabled = shown.subEnabled
        subCheckbox.state = shown.subOn ? .on : .off
        statusLabel.stringValue = shown.disabledLine ?? ""
        statusLabel.isHidden = shown.disabledLine == nil
        unreasonedLabel.isHidden = !shown.showsUnreasonedLine
        noticeLabel.stringValue = sharing.settingNotice ?? ""
        noticeLabel.isHidden = sharing.settingNotice == nil
        // A confirmation is for turning ON: gone once it is on, or when the controls stop working.
        if !shown.mainEnabled || (confirmation == .main && shown.mainOn) { confirmation = nil }
        if !shown.subEnabled || (confirmation == .sub && shown.subOn) { confirmation = nil }
        mainConfirmBox.isHidden = confirmation != .main
        subConfirmBox.isHidden = confirmation != .sub
    }

    // MARK: Actions

    /// The checkbox was clicked: ON asks for a confirmation (after the gate); OFF sends at once.
    @objc func mainClicked(_ sender: PersonPressButton) {
        // A click asks for the opposite of what the daemon last said: the box never decides for itself (an
        // Accessibility press leaves its state untouched, a real click flips it first).
        let wantsOn = !currentMainOn
        defer { render() }   // the box shows the daemon's answer, not this click
        if wantsOn {
            guard gate.permit(button: sender) != nil else { return }
            confirmation = .main
        } else {
            confirmation = nil
            sharing.setSetting(share: false, alsoShareRemoteShell: currentSubOn, gesture: nil)
        }
    }

    @objc func subClicked(_ sender: PersonPressButton) {
        let wantsOn = !currentSubOn
        defer { render() }
        if wantsOn {
            guard gate.permit(button: sender) != nil else { return }
            confirmation = .sub
        } else {
            confirmation = nil
            sharing.setSetting(share: currentMainOn, alsoShareRemoteShell: false, gesture: nil)
        }
    }

    /// Turn On: sends the setting with the person's gesture. A refusal sends nothing.
    @objc func turnOnPressed(_ sender: PersonPressButton) {
        guard let gesture = gate.permit(button: sender) else { return }
        confirmation = nil
        sharing.setSetting(share: true, alsoShareRemoteShell: currentSubOn, gesture: gesture)
        render()
    }

    @objc func shareThemPressed(_ sender: PersonPressButton) {
        guard let gesture = gate.permit(button: sender) else { return }
        confirmation = nil
        sharing.setSetting(share: currentMainOn, alsoShareRemoteShell: true, gesture: gesture)
        render()
    }

    @objc func cancelPressed() {
        confirmation = nil
        render()
    }

    private var currentMainOn: Bool { sharing.state?.setting.shareSessionsWithDevices ?? false }
    private var currentSubOn: Bool { sharing.state?.setting.alsoShareRemoteShellSessions ?? false }

    // MARK: Building

    private func makeConfirmation(title: String, body: String, confirm: PersonPressButton, confirmTitle: String,
                                  confirmAction: Selector, cancel: NSButton) -> NSStackView {
        let heading = NSTextField(labelWithString: title)
        heading.font = .boldSystemFont(ofSize: NSFont.systemFontSize)
        let text = NSTextField(wrappingLabelWithString: body)
        text.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        text.preferredMaxLayoutWidth = 440
        text.maximumNumberOfLines = 0
        cancel.title = AccessCopy.cancel
        cancel.bezelStyle = .rounded
        cancel.target = self
        cancel.action = #selector(cancelPressed)
        confirm.title = confirmTitle
        confirm.bezelStyle = .rounded
        confirm.target = self
        confirm.action = confirmAction
        let buttons = NSStackView(views: [cancel, confirm])
        buttons.orientation = .horizontal
        buttons.spacing = 8
        let box = NSStackView(views: [heading, text, buttons])
        box.orientation = .vertical
        box.alignment = .leading
        box.spacing = 6
        box.edgeInsets = NSEdgeInsets(top: 4, left: 20, bottom: 4, right: 0)
        box.isHidden = true
        return box
    }
}
