import AppKit
import Combine
import NostromoKit

/// The daemon's keep-awake state (`keep_awake_state`): whether this Mac is being kept awake for paired
/// devices and, when it is not, why. Closed vocabulary only. A reason or power kind this app does not know
/// decodes to `.unknown`: the daemon may add one, and the frame must never fail to decode.
struct KeepAwakeState: Equatable {
    enum Status: Equatable { case holding, notHolding }
    enum Reason: Equatable {
        case holding, switchedOff, unsupported, noDevicePaired, lidClosed, batteryLow
        case factsUnavailable, assertionFailed, lidUnknown, stopped, unknown

        init(wire: String?) {
            switch wire {
            case "holding":            self = .holding
            case "switched_off":       self = .switchedOff
            case "unsupported":        self = .unsupported
            case "no_device_paired":   self = .noDevicePaired
            case "lid_closed":         self = .lidClosed
            case "battery_low":        self = .batteryLow
            case "facts_unavailable":  self = .factsUnavailable
            case "assertion_failed":   self = .assertionFailed
            case "lid_unknown":        self = .lidUnknown
            case "stopped":            self = .stopped
            default:                   self = .unknown
            }
        }
    }
    enum Power: Equatable {
        case mains, battery, unknown

        init(wire: String?) {
            switch wire {
            case "mains":   self = .mains
            case "battery": self = .battery
            default:        self = .unknown
            }
        }
    }

    var enabled: Bool
    var status: Status
    var reason: Reason
    var power: Power
    var batteryPercent: Int?

    /// The state in a whole `keep_awake_state` frame (`{"type": ..., "state": {...}}`), or nil when
    /// `enabled` is missing (nothing sensible to show).
    static func decode(frame json: [String: Any]) -> KeepAwakeState? {
        guard let state = json["state"] as? [String: Any], let enabled = state["enabled"] as? Bool else { return nil }
        return KeepAwakeState(
            enabled: enabled,
            status: (state["status"] as? String) == "holding" ? .holding : .notHolding,
            reason: Reason(wire: state["reason"] as? String),
            power: Power(wire: state["power"] as? String),
            batteryPercent: state["battery_percent"] as? Int)
    }
}

/// The one line under the Settings switch.
func keepAwakeLine(_ state: KeepAwakeState) -> String {
    switch state.reason {
    case .holding:
        switch state.power {
        case .mains: return "Keeping this Mac awake (on mains power)"
        case .battery:
            if let percent = state.batteryPercent { return "Keeping this Mac awake (on battery, \(percent)%)" }
            return "Keeping this Mac awake (on battery)"
        case .unknown: return "Keeping this Mac awake"
        }
    case .switchedOff:
        return "Off: this Mac sleeps as usual"
    case .noDevicePaired:
        return "Not keeping awake: no paired device can reach this Mac"
    case .lidClosed:
        return "Not keeping awake: lid closed and no display attached"
    case .batteryLow:
        let battery = state.batteryPercent.map { "battery \($0)%" } ?? "battery low"
        return "Not keeping awake: \(battery) (resumes at 55% or on power)"
    case .unsupported:
        return "Not available on this daemon"
    case .factsUnavailable:
        return "Not keeping awake: power state unreadable"
    case .assertionFailed:
        // A refused release leaves the assertion held: say what is true.
        if state.status == .holding { return "Still keeping awake: macOS would not release it (trying again)" }
        return "Not keeping awake: macOS refused the request"
    case .lidUnknown:
        return "Not keeping awake: the lid state could not be read"
    case .stopped:
        return "Not keeping awake: the keep-awake service stopped (it restarts itself; restart Nostromo if this stays)"
    case .unknown:
        return "Not keeping awake"
    }
}

/// Whether the daemon can take the keep-awake switch right now.
enum KeepAwakeLink: Equatable {
    case disconnected
    case oldDaemon
    case available
}

/// What the Daemon section shows for a link and the daemon's last state.
struct KeepAwakePresentation: Equatable {
    var switchEnabled: Bool
    var switchOn: Bool
    var line: String
    /// Shown under the switch after the daemon could not save a change, until the next successful one.
    var errorLine: String?

    static let saveFailedLine = "Could not save this setting: the config file could not be written"

    static func make(link: KeepAwakeLink, state: KeepAwakeState?, saveFailed: Bool = false) -> KeepAwakePresentation {
        let errorLine = saveFailed ? saveFailedLine : nil
        switch link {
        case .disconnected:
            return KeepAwakePresentation(switchEnabled: false, switchOn: state?.enabled ?? false,
                                         line: "Daemon not connected", errorLine: nil)
        case .oldDaemon:
            return KeepAwakePresentation(switchEnabled: false, switchOn: false,
                                         line: "Needs a newer Nostromo daemon", errorLine: nil)
        case .available:
            guard let state else {
                return KeepAwakePresentation(switchEnabled: false, switchOn: false,
                                             line: "Reading the daemon's state", errorLine: nil)
            }
            return KeepAwakePresentation(switchEnabled: true, switchOn: state.enabled,
                                         line: keepAwakeLine(state), errorLine: errorLine)
        }
    }
}

/// Settings ▸ Daemon: the keep-awake switch and one line saying what the daemon is doing. The switch shows
/// the daemon's `enabled`; a click sends the request and the control follows the next state frame, so it
/// never assumes its own click applied.
final class DaemonSettingsViewController: NSViewController {
    let keepAwakeSwitch = NSSwitch()
    let statusLabel = NSTextField(wrappingLabelWithString: "")
    let errorLabel = NSTextField(wrappingLabelWithString: "")
    /// Tells VoiceOver about a change; replaceable so a test can see what was said.
    var announce: (String) -> Void = { text in
        NSAccessibility.post(element: NSApp as Any, notification: .announcementRequested,
                             userInfo: [.announcement: text, .priority: NSAccessibilityPriorityLevel.low.rawValue])
    }

    private let store: AppStore
    private var cancellable: AnyCancellable?
    private var lastSpoken: (line: String, error: String?)?

    init(store: AppStore = .shared) {
        self.store = store
        super.init(nibName: nil, bundle: nil)
        title = "Daemon"
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    override func loadView() {
        keepAwakeSwitch.target = self
        keepAwakeSwitch.action = #selector(switchClicked(_:))
        keepAwakeSwitch.setAccessibilityLabel("Keep this Mac awake for paired devices")
        statusLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        statusLabel.textColor = .secondaryLabelColor
        statusLabel.preferredMaxLayoutWidth = 460
        statusLabel.maximumNumberOfLines = 0
        errorLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        errorLabel.textColor = .systemRed
        errorLabel.preferredMaxLayoutWidth = 460
        errorLabel.maximumNumberOfLines = 0
        errorLabel.isHidden = true

        let title = NSTextField(labelWithString: "Keep this Mac awake for paired devices")
        let row = NSStackView(views: [keepAwakeSwitch, title])
        row.orientation = .horizontal
        row.spacing = 10
        // Which build this app is (`scripts/build-identity.sh`), as plain text.
        let buildLabel = NSTextField(labelWithString: BuildIdentity.reported.displayLine)
        buildLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        buildLabel.textColor = .secondaryLabelColor
        buildLabel.isSelectable = true
        let column = NSStackView(views: [row, statusLabel, errorLabel, buildLabel])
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

        cancellable = store.$keepAwakeState.combineLatest(store.$keepAwakeLink, store.$keepAwakeSaveFailed)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] state, link, failed in self?.render(link: link, state: state, saveFailed: failed) }
        container.layoutSubtreeIfNeeded()
        preferredContentSize = container.fittingSize
    }

    func render(link: KeepAwakeLink, state: KeepAwakeState?, saveFailed: Bool = false) {
        let shown = KeepAwakePresentation.make(link: link, state: state, saveFailed: saveFailed)
        keepAwakeSwitch.isEnabled = shown.switchEnabled
        keepAwakeSwitch.state = shown.switchOn ? .on : .off
        statusLabel.stringValue = shown.line
        errorLabel.stringValue = shown.errorLine ?? ""
        errorLabel.isHidden = shown.errorLine == nil
        // The line describes the switch for VoiceOver (its help text), and a change is announced politely.
        keepAwakeSwitch.setAccessibilityHelp([shown.line, shown.errorLine].compactMap { $0 }.joined(separator: ". "))
        // The first render only says what is already there.
        if let last = lastSpoken, last.line != shown.line || last.error != shown.errorLine {
            announce([shown.line, shown.errorLine].compactMap { $0 }.joined(separator: ". "))
        }
        lastSpoken = (shown.line, shown.errorLine)
    }

    @objc private func switchClicked(_ sender: NSSwitch) {
        store.setKeepAwake(enabled: sender.state == .on)
        // Not applied until the daemon says so: show what it last said.
        render(link: store.keepAwakeLink, state: store.keepAwakeState, saveFailed: store.keepAwakeSaveFailed)
    }
}
