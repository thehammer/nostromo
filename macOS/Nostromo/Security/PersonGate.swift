import AppKit

/// The person-only gate for every control that loosens what a device can do: Share with My Devices…, the
/// confirmation's Share, Settings ▸ Devices' sharing switch and its two confirmations, and the "Approvals from
/// devices" switch (which takes `verdict(button:)`). A control acts only for a
/// person (`HumanGesture.permit`): a synthetic click or key, an event the app-control socket marked, a stale
/// event and an Accessibility press with VoiceOver off all send nothing. What it allows maps to the gesture
/// the daemon records: a mouse event → `click`, a key → `key`, an Accessibility press with VoiceOver on →
/// `voiceover`. Tightening (Keep, a switch off) never goes through here.
///
/// The controls are `PersonPressButton`s, so the event handed to `permit` is the real one behind the action,
/// or nil for an Accessibility press. The seams are the ones `HumanGesture` exposes, for tests.
struct PersonGate {
    var voiceOverEnabled: () -> Bool = { NSWorkspace.shared.isVoiceOverEnabled }
    var allowsSynthetic: () -> Bool = { SyntheticInputGate.allowsSynthetic }
    /// How long a confirmation must have been on screen before its button acts.
    static let armDelay: TimeInterval = 0.6

    var now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }

    /// Whether a person did `event` on `control`: `HumanGesture.permit` with this gate's seams.
    func verdict(event: NSEvent?, control: NSView) -> HumanGestureVerdict {
        HumanGesture.permit(event, control: control, voiceOverEnabled: voiceOverEnabled,
                            allowsSynthetic: allowsSynthetic, now: now)
    }

    /// The verdict for a press on `button` (its real event, or none for an Accessibility press).
    func verdict(button: PersonPressButton) -> HumanGestureVerdict {
        verdict(event: button.pressEvent, control: button)
    }

    /// The gesture to send for `event` on `control`, or nil when a person did not do it.
    func permit(event: NSEvent?, control: NSView) -> SharingGesture? {
        guard case .human = verdict(event: event, control: control) else { return nil }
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

    /// The gesture for Return typed in a confirmation's prompt, which went on screen at `shownAt`. Nil unless a
    /// person typed it: a key-down (not a key-up), not a held key repeating, after `armDelay`, and a real key
    /// event for this window (`permit`: not app-control's, not stale, not another window's).
    func permitConfirmation(returnKey event: NSEvent, control: NSView, shownAt: TimeInterval?) -> SharingGesture? {
        guard event.type == .keyDown, !event.isARepeat,
              let shownAt, now() - shownAt >= Self.armDelay else { return nil }
        return permit(event: event, control: control)
    }
}
