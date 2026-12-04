import AppKit

/// The person-only gate for Run Command: Run, Stop (the sheet's and a card's), Terminal ▸ Run Command… and
/// ⌥⌘R act only for a person (`HumanGesture.permit` through `TerminalInputGuard.allowsControl`, the one
/// gate terminals use). A synthetic key or click, an event app-control marked, a stale event and an
/// Accessibility press with VoiceOver off all do nothing, and each is reported to the daemon
/// (`run_command_refusal_report`, at most one a second per kind) so it lands in the audit. The QA instance
/// (`SyntheticInputGate.allowsSynthetic`) is allowed through.
///
/// Every control that starts or stops a run calls `permit` first and does nothing on `false`. The seams are
/// the ones `HumanGesture` already exposes, for tests.
struct RunCommandGate {
    var store: RunCommandStore = .shared
    var voiceOverEnabled: () -> Bool = { NSWorkspace.shared.isVoiceOverEnabled }
    var allowsSynthetic: () -> Bool = { SyntheticInputGate.allowsSynthetic }
    var now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }

    /// Whether `event` is a person's gesture on `control`. `fromMenu`: the control is a main-menu item
    /// (AppKit gives a chosen item the mouse event that tracked the menu, which is not in the key window).
    /// A refusal is reported as `op`.
    /// `contextMenuPick`: with `fromMenu`, the item is in a context menu, which is also chosen by releasing the
    /// right button or from the keyboard (only for a step that cannot itself run anything).
    func permit(_ op: RunRefusedOp, event: NSEvent?, control: NSView, fromMenu: Bool = false,
                contextMenuPick: Bool = false) -> Bool {
        if TerminalInputGuard.allowsControl(event: event, control: control, fromMenu: fromMenu,
                                            contextMenuPick: contextMenuPick,
                                            voiceOverEnabled: voiceOverEnabled, allowsSynthetic: allowsSynthetic,
                                            now: now) {
            return true
        }
        store.reportRefusal(op: op)
        return false
    }
}

/// What the sheet says when the daemon refused a start. The code decides, never free text from a peer,
/// except the two the daemon words itself: the remote-shell reminder (shown as the daemon wrote it) and the
/// limit.
enum RunCommandRefusalText {
    static let remoteShell = "Remote and production shells open only from Terminal > New Remote Shell."
    static let limit = "3 commands are already running in this focus"

    static func sentence(for refusal: RunCommandRefusedWire) -> String {
        switch refusal.code {
        case "remote_shell_command": return refusal.detail.isEmpty ? remoteShell : refusal.detail
        case "run_limit_reached": return refusal.detail.isEmpty ? limit : refusal.detail
        case "run_command_forbidden": return "Only the Nostromo app can run a command."
        case "unknown_focus": return "That focus does not exist on this Mac."
        case "invalid_working_directory": return "The focus's working directory is not an existing folder."
        case "empty_command": return "There is no command to run."
        case "command_too_long": return "The command is longer than 64 KiB."
        case "run_audit_unavailable": return "The audit log is unavailable, so nothing was run."
        case "shutting_down": return "The daemon is stopping."
        // An offered command (the card shows these by itself).
        case "offer_not_live": return "This offer can no longer be run."
        case "offer_wrong_gesture": return "An offered command runs from its card: Shift+click it to review and run it."
        case "offer_needs_review": return "Review first: Shift+click the card to see the whole command."
        case "offer_too_new": return "The offer appeared a moment ago; try again."
        case "offer_changed": return "The command is not the one that was shown, so nothing ran. The card shows what it is now."
        default: return "The command could not be started."
        }
    }
}

/// Terminal ▸ Run Command… (⌥⌘R): what the menu item enables on and does. The app delegate calls these.
///
/// The Mac app shows only this Mac's focuses (its focus list has no host field and the daemon's registry holds
/// only its own sessions), so there is no "focus hosted elsewhere" case here; the daemon refuses an unknown
/// focus (`unknown_focus`) as the backstop.
enum RunCommandMenu {
    static let notConnectedReason = "Not connected to the daemon."
    static let notAdvertisedReason = "This daemon is too old for Run Command: update nostromd."
    static let notVerifiedReason = "The daemon has not verified this app as the operator."
    static let noFocusReason = "Open a focus window first."

    /// Why the item is disabled, nil when it is enabled: the key window is a main window (it has a focus), the
    /// daemon is connected, it verified this app as the operator, and it advertised `run_command_v1`.
    static func disabledReason(keyWindow: NSWindow?, connected: Bool, advertised: Bool = true,
                               operatorVerified: Bool = true) -> String? {
        guard keyWindow?.contentView is MainLayout else { return noFocusReason }
        guard connected else { return notConnectedReason }
        guard operatorVerified else { return notVerifiedReason }
        guard advertised else { return notAdvertisedReason }
        return nil
    }

    static func validate(keyWindow: NSWindow?, connected: Bool, advertised: Bool = true,
                         operatorVerified: Bool = true) -> Bool {
        disabledReason(keyWindow: keyWindow, connected: connected, advertised: advertised,
                       operatorVerified: operatorVerified) == nil
    }

    /// Opens the sheet on the key window's focus, only for a person's gesture (`event` through the gate,
    /// `fromMenu`). A refusal opens nothing and is reported as `menu`. Returns whether the sheet was asked for.
    @discardableResult
    static func perform(keyWindow: NSWindow?, connected: Bool, advertised: Bool = true, operatorVerified: Bool = true,
                        event: NSEvent?, gate: RunCommandGate = RunCommandGate(),
                        present: (MainLayout) -> Void = { $0.presentRunCommandSheet() }) -> Bool {
        guard validate(keyWindow: keyWindow, connected: connected, advertised: advertised,
                       operatorVerified: operatorVerified),
              let layout = keyWindow?.contentView as? MainLayout else {
            NSSound.beep()
            return false
        }
        guard gate.permit(.menu, event: event, control: layout, fromMenu: true) else { return false }
        present(layout)
        return true
    }
}
