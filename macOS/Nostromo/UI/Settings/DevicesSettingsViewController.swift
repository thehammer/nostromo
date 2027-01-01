import AppKit
import Combine

/// What the Devices section's two checkboxes show for the daemon's last state. The checkboxes always show the
/// daemon's answer, never their own click.
///
/// Turning ON needs a working daemon (`disabledLine` nil). A checkbox that shows ON can always be turned OFF
/// (a tightening) while there is a daemon to tell: whatever the health, availability or pending state. Only
/// "the daemon does not have the feature" and "not connected" disable it, and the line says so.
struct DevicesPresentation: Equatable {
    var mainEnabled: Bool
    var mainOn: Bool
    var subEnabled: Bool
    var subOn: Bool
    /// The line saying why the controls cannot be turned on, nil while they work.
    var disabledLine: String?
    /// Whether the read-only "older marks" line shows (`also_share_unreasoned_marks`, set in config).
    var showsUnreasonedLine: Bool

    static func make(featurePresent: Bool, connected: Bool, state: DeviceSharingStateWire?) -> DevicesPresentation {
        let setting = state?.setting
        let reason = AccessCopy.settingsDisabledReason(featurePresent: featurePresent, connected: connected, state: state)
        let canAsk = featurePresent && connected && state != nil
        let on = setting?.shareSessionsWithDevices ?? false
        let subOn = setting?.alsoShareRemoteShellSessions ?? false
        return DevicesPresentation(
            mainEnabled: on ? canAsk : reason == nil, mainOn: on,
            subEnabled: subOn ? canAsk : (reason == nil && on),
            subOn: subOn,
            disabledLine: reason,
            showsUnreasonedLine: reason == nil && setting?.alsoShareUnreasonedMarks == true)
    }
}

/// A block of the Devices tab: a small view that draws from the stores it reads, and says when its size changed
/// (a confirmation opened or closed) so the tab can resize the window.
protocol DevicesSettingsSection: NSView {
    var onSizeChange: (() -> Void)? { get set }
    func render()
}

/// Settings ▸ Devices: the sections, one small view each, in a stack. A new switch is a new
/// `DevicesSettingsSection` added with `addSection`; nothing here knows what a section holds.
final class DevicesSettingsViewController: NSViewController {
    /// "Share sessions with my devices" and its sub-option.
    let sharingSection: SessionSharingSettingsSection
    /// "Approvals from devices", below the sharing switch.
    let approvalsSection: DeviceApprovalsSettingsSection
    /// "Decisions from devices", directly under the approvals switch.
    let decisionsSection: DeviceDecisionsSettingsSection
    /// "Perri from devices", beside the approvals and decisions switches.
    let perriSection: DevicePerriSettingsSection
    /// "Perri auto mode", under "Perri from devices".
    let autoSection: PerriAutoSettingsSection
    /// "New sessions from devices".
    let sessionsSection: DeviceSessionsSettingsSection
    private(set) var sections: [DevicesSettingsSection] = []
    private let column = NSStackView()

    init(sharing: DeviceSharingStore = AppStore.shared.deviceSharing,
         approvals: DeviceAdminModel = AppStore.shared.deviceAdmin,
         auto: PerriAutoStore = AppStore.shared.perriAuto, gate: PersonGate = PersonGate()) {
        sharingSection = SessionSharingSettingsSection(sharing: sharing, gate: gate)
        approvalsSection = DeviceApprovalsSettingsSection(model: approvals, gate: gate)
        decisionsSection = DeviceDecisionsSettingsSection(model: approvals, gate: gate)
        perriSection = DevicePerriSettingsSection(model: approvals, gate: gate)
        autoSection = PerriAutoSettingsSection(store: auto, gate: gate)
        sessionsSection = DeviceSessionsSettingsSection(model: approvals, sharing: sharing, gate: gate)
        super.init(nibName: nil, bundle: nil)
        title = "Devices"
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    override func loadView() {
        column.orientation = .vertical
        column.alignment = .leading
        column.spacing = 20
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
        addSection(sharingSection)
        addSection(approvalsSection)
        addSection(decisionsSection)
        addSection(perriSection)
        addSection(autoSection)
        addSection(sessionsSection)
    }

    /// Add `section` under the ones already here.
    func addSection(_ section: DevicesSettingsSection) {
        _ = view
        sections.append(section)
        column.addArrangedSubview(section)
        section.onSizeChange = { [weak self] in self?.resize() }
        section.render()
        resize()
    }

    func render() { sections.forEach { $0.render() } }

    /// The window follows the content: a confirmation that opens must be inside it.
    func resize() {
        view.layoutSubtreeIfNeeded()
        preferredContentSize = view.fittingSize
        (parent as? SettingsTabViewController)?.fitWindowToSelection()
    }

    // The sharing section's controls, for callers that only know the tab.
    var mainCheckbox: PersonPressButton { sharingSection.mainCheckbox }
    var subCheckbox: PersonPressButton { sharingSection.subCheckbox }
    var explanationLabel: NSTextField { sharingSection.explanationLabel }
    var statusLabel: NSTextField { sharingSection.statusLabel }
    var unreasonedLabel: NSTextField { sharingSection.unreasonedLabel }
    var noticeLabel: NSTextField { sharingSection.noticeLabel }
    var confirmation: SessionSharingSettingsSection.Confirmation? { sharingSection.confirmation }
    var mainConfirmBox: NSStackView { sharingSection.mainConfirmBox }
    var subConfirmBox: NSStackView { sharingSection.subConfirmBox }
    var turnOnButton: PersonPressButton { sharingSection.turnOnButton }
    var shareThemButton: PersonPressButton { sharingSection.shareThemButton }
    var mainCancelButton: NSButton { sharingSection.mainCancelButton }
    var subCancelButton: NSButton { sharingSection.subCancelButton }
    var mainConfirmBodyText: String { sharingSection.mainConfirmBodyText }
}

/// "Share sessions with my devices" and, under it, "Also share sessions that have shown remote-shell output".
/// Turning either ON is a loosening: it goes through `PersonGate` (the checkboxes are `PersonPressButton`s, so
/// the gate sees the real event) and then an inline confirmation whose button is gated the same way, and armed
/// only after the confirmation has been on screen for `PersonGate.armDelay` (a double-click on the checkbox
/// cannot confirm it); the checkbox stays off until the daemon's state says on. Turning one OFF is a tightening:
/// it sends at once, in every state but "no feature" and "not connected".
///
/// The two settings go together on the wire. Turn On always sends the sub-option off (only its own
/// confirmation turns it on), turning the main setting off sends it off too, and a request never carries a
/// value that is true unless the daemon's last state says true or the person is confirming it now.
final class SessionSharingSettingsSection: NSStackView, DevicesSettingsSection {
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
    /// The text of the main confirmation as shown now (it depends on the daemon's remote-shell option).
    private(set) var mainConfirmBodyText = AccessCopy.confirmSettingBody

    var onSizeChange: (() -> Void)?

    private let sharing: DeviceSharingStore
    private let gate: PersonGate
    private var subscription: AnyCancellable?
    private var mainBody = NSTextField(wrappingLabelWithString: "")
    /// When the open confirmation went on screen (the gate's clock).
    private var confirmShownAt: TimeInterval?

    init(sharing: DeviceSharingStore, gate: PersonGate) {
        self.sharing = sharing
        self.gate = gate
        super.init(frame: .zero)
        build()
        subscription = sharing.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.render() }
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    // MARK: Rendering

    /// Show the daemon's state: checkboxes, disabled line, notice, and whichever confirmation is open.
    func render() {
        let shown = DevicesPresentation.make(featurePresent: sharing.featurePresent, connected: sharing.connected,
                                             state: sharing.state)
        let before = (mainConfirmBox.isHidden, subConfirmBox.isHidden, statusLabel.isHidden, noticeLabel.isHidden,
                      unreasonedLabel.isHidden)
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
        if confirmation == .main, shown.disabledLine != nil || shown.mainOn { confirmation = nil }
        if confirmation == .sub, shown.disabledLine != nil || !shown.mainOn || shown.subOn { confirmation = nil }
        if confirmation == nil { confirmShownAt = nil }
        mainConfirmBodyText = currentSubOn ? AccessCopy.confirmSettingBodyWithShell : AccessCopy.confirmSettingBody
        mainBody.stringValue = mainConfirmBodyText
        mainConfirmBox.isHidden = confirmation != .main
        subConfirmBox.isHidden = confirmation != .sub
        let after = (mainConfirmBox.isHidden, subConfirmBox.isHidden, statusLabel.isHidden, noticeLabel.isHidden,
                     unreasonedLabel.isHidden)
        if before != after { onSizeChange?() }
    }

    // MARK: Actions

    /// The checkbox was clicked: ON asks for a confirmation (after the gate); OFF sends at once and takes the
    /// remote-shell option with it.
    @objc func mainClicked(_ sender: PersonPressButton) {
        // A click asks for the opposite of what the daemon last said: the box never decides for itself (an
        // Accessibility press leaves its state untouched, a real click flips it first).
        let wantsOn = !currentMainOn
        defer { render() }   // the box shows the daemon's answer, not this click
        if wantsOn {
            guard gate.permit(button: sender) != nil else { return }
            open(.main)
        } else {
            confirmation = nil
            sharing.setSetting(share: false, alsoShareRemoteShell: false, gesture: nil)
        }
    }

    @objc func subClicked(_ sender: PersonPressButton) {
        let wantsOn = !currentSubOn
        defer { render() }
        if wantsOn {
            guard gate.permit(button: sender) != nil else { return }
            open(.sub)
        } else {
            confirmation = nil
            sharing.setSetting(share: currentMainOn, alsoShareRemoteShell: false, gesture: nil)
        }
    }

    /// Turn On: sends the setting on, the remote-shell option off, with the person's gesture. A refusal
    /// (not a person, a multi-click, not yet armed) sends nothing.
    @objc func turnOnPressed(_ sender: PersonPressButton) {
        guard let gesture = gate.permitConfirmation(button: sender, shownAt: confirmShownAt) else { return }
        confirmation = nil
        sharing.setSetting(share: true, alsoShareRemoteShell: false, gesture: gesture)
        render()
    }

    @objc func shareThemPressed(_ sender: PersonPressButton) {
        guard let gesture = gate.permitConfirmation(button: sender, shownAt: confirmShownAt) else { return }
        confirmation = nil
        sharing.setSetting(share: currentMainOn, alsoShareRemoteShell: true, gesture: gesture)
        render()
    }

    @objc func cancelPressed() {
        confirmation = nil
        render()
    }

    private func open(_ which: Confirmation) {
        confirmation = which
        confirmShownAt = gate.now()
    }

    private var currentMainOn: Bool { sharing.state?.setting.shareSessionsWithDevices ?? false }
    private var currentSubOn: Bool { sharing.state?.setting.alsoShareRemoteShellSessions ?? false }

    // MARK: Building

    private func build() {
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
        mainBody = mainConfirmBox.arrangedSubviews[1] as? NSTextField ?? mainBody
        subConfirmBox = makeConfirmation(title: AccessCopy.confirmSubTitle, body: AccessCopy.confirmSubBody,
                                         confirm: shareThemButton, confirmTitle: AccessCopy.shareThem,
                                         confirmAction: #selector(shareThemPressed(_:)), cancel: subCancelButton)

        let subRow = NSStackView(views: [subCheckbox])
        subRow.edgeInsets = NSEdgeInsets(top: 0, left: 20, bottom: 0, right: 0)
        for v in [mainCheckbox, explanationLabel, mainConfirmBox, subRow, subConfirmBox, unreasonedLabel, statusLabel,
                  noticeLabel] {
            addArrangedSubview(v)
        }
        orientation = .vertical
        alignment = .leading
        spacing = 8
        render()
    }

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
