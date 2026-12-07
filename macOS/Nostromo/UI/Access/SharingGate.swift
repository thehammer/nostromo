import AppKit

/// The person-only gate for every control that loosens who can reach a session: Share with My Devices…, the
/// confirmation's Share, and Settings ▸ Devices' switch and its two confirmations. A control acts only for a
/// person (`HumanGesture.permit`): a synthetic click or key, an event the app-control socket marked, a stale
/// event and an Accessibility press with VoiceOver off all send nothing. What it allows maps to the gesture
/// the daemon records: a mouse event → `click`, a key → `key`, an Accessibility press with VoiceOver on →
/// `voiceover`. Tightening (Keep, a switch off) never goes through here.
///
/// The controls are `PersonPressButton`s, so the event handed to `permit` is the real one behind the action,
/// or nil for an Accessibility press. The seams are the ones `HumanGesture` exposes, for tests.
struct SharingGate {
    var voiceOverEnabled: () -> Bool = { NSWorkspace.shared.isVoiceOverEnabled }
    var allowsSynthetic: () -> Bool = { SyntheticInputGate.allowsSynthetic }
    /// How long a confirmation must have been on screen before its button acts.
    static let armDelay: TimeInterval = 0.6

    var now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }

    /// The gesture to send for `event` on `control`, or nil when a person did not do it.
    func permit(event: NSEvent?, control: NSView) -> SharingGesture? {
        let verdict = HumanGesture.permit(event, control: control, voiceOverEnabled: voiceOverEnabled,
                                          allowsSynthetic: allowsSynthetic, now: now)
        guard case .human = verdict else { return nil }
        guard let event else { return .voiceover }
        return event.type == .keyDown ? .key : .click
    }

    /// The gesture for a press on `button`: the real event behind its action, or none for an Accessibility
    /// press (which is allowed only with VoiceOver on).
    func permit(button: PersonPressButton) -> SharingGesture? {
        permit(event: button.pressEvent, control: button)
    }

    /// The gesture for a press on a confirmation's `button`, which went on screen at `shownAt` (this gate's
    /// clock). Nil as well when the press is part of a multi-click, or came before `armDelay` had passed: the
    /// second click of a double-click on the button that opened the confirmation must not confirm it.
    func permitConfirmation(button: PersonPressButton, shownAt: TimeInterval?) -> SharingGesture? {
        guard let shownAt, now() - shownAt >= Self.armDelay else { return nil }
        if let event = button.pressEvent, event.type == .leftMouseUp || event.type == .leftMouseDown,
           event.clickCount > 1 { return nil }
        return permit(button: button)
    }
}
