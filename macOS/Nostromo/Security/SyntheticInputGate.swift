import AppKit

/// Tells input the app-control socket synthesised from input a person made.
///
/// Controls that answer an agent (a decision's choices today, an approval's
/// Allow next) must accept only a human gesture: an agent can drive the
/// app-control socket (`bin/nostromo-app click/key/type`), so a click from
/// there must never answer for the human. Three signals, any one enough:
///
/// - **Depth.** `AppControlServer` runs every request between `begin()` and
///   `end()` on the main thread, so anything a control sees while the depth is
///   above zero came from app-control.
/// - **Marker.** Key events app-control synthesises carry `marker` in their
///   `CGEvent` `.eventSourceUserData`, so one that is delivered later is still
///   recognised. (Its clicks can't be stamped; see `stamped(_:)`.)
/// - **Recorded gesture.** A left-mouse gesture synthesised during a request is
///   remembered by event number and timestamp, so its events are still
///   recognised once the request is over: an action that runs a run-loop turn
///   later sees depth 0 with the gesture's mouse-up as `NSApp.currentEvent`.
///
/// So for up to `SynthesisedGestures.retention` after an app-control click,
/// input that brings no event of its own (a VoiceOver press, dictation, a
/// terminal's automatic reply) is refused while that click is still current: it
/// can't be told from a deferred action. A person's own click, drag or key
/// press has its own event and is not affected. Known remainder: a person's real
/// mouse event that was already queued when the gesture ran can be the current
/// one afterwards, so an action deferred from the synthetic click could still
/// pass, for up to `HumanGesture.maxEventAge`. Closing that would mean refusing
/// a real event.
///
/// Main thread only, like the events it judges.
enum SyntheticInputGate {

    /// Stamped into `.eventSourceUserData` of every synthesised event
    /// ("NSTMOAP1"). Arbitrary but fixed; real input carries 0 here.
    static let marker: Int64 = 0x4E53_544D_4F41_5031

    /// How many app-control requests are running on the main thread right now.
    private(set) static var depth = 0

    static func begin() {
        depth += 1
    }

    /// Never drops below zero, so a stray `end()` can't mask the next request.
    static func end() {
        depth = max(0, depth - 1)
    }

    private static var gestures = SynthesisedGestures()

    /// Remembers a mouse gesture app-control is about to deliver: its event number
    /// and the timestamps from mouse-down to mouse-up. Ignored outside a request:
    /// the server brackets every one, so a gesture made outside is not app-control's.
    static func recordMouseGesture(number: Int, span: ClosedRange<TimeInterval>) {
        guard depth > 0 else { return }
        gestures.record(number: number, span: span, now: ProcessInfo.processInfo.systemUptime)
    }

    /// True while app-control is running a request, when `event` carries the
    /// marker, or when it belongs to a recorded mouse gesture.
    static func isSynthetic(_ event: NSEvent?) -> Bool {
        if depth > 0 { return true }
        guard let event else { return false }
        if event.cgEvent?.getIntegerValueField(.eventSourceUserData) == marker { return true }
        return belongsToRecordedGesture(event)
    }

    private static func belongsToRecordedGesture(_ event: NSEvent) -> Bool {
        // The type first: AppKit raises when `eventNumber` is read on a key event.
        switch event.type {
        case .leftMouseDown, .leftMouseUp, .leftMouseDragged:
            return gestures.contains(number: event.eventNumber, timestamp: event.timestamp,
                                     now: ProcessInfo.processInfo.systemUptime)
        default:
            return false
        }
    }

    /// A synthesised key event with the marker stamped in, keeping its window,
    /// characters, key code and modifiers. Built through the event's own
    /// `CGEvent` (a `CGEvent` made from scratch loses the window). Returns the
    /// event unchanged if the round trip changes anything.
    ///
    /// Key events only: `NSEvent(cgEvent:)` rebuilds a mouse event's window
    /// location from its screen location, and does so unreliably (the same
    /// `CGEvent` converted twice lands on different points), so app-control's
    /// clicks are not stamped. The depth marks them synthetic while the request
    /// runs, and `recordMouseGesture` does afterwards.
    static func stamped(_ event: NSEvent) -> NSEvent {
        guard event.type == .keyDown || event.type == .keyUp, let cg = event.cgEvent else { return event }
        cg.setIntegerValueField(.eventSourceUserData, value: marker)
        guard let out = NSEvent(cgEvent: cg), out.type == event.type,
              out.windowNumber == event.windowNumber, out.keyCode == event.keyCode,
              out.characters == event.characters,
              out.charactersIgnoringModifiers == event.charactersIgnoringModifiers,
              out.modifierFlags.intersection(.deviceIndependentFlagsMask)
                == event.modifierFlags.intersection(.deviceIndependentFlagsMask)
        else { return event }
        return out
    }

    /// Whether this process may accept synthetic input as human: only a QA
    /// build (bundle id other than the user's app) started with
    /// `NOSTROMO_QA_ALLOW_SYNTHETIC_INPUT=1`. The user's app never does.
    static var allowsSynthetic: Bool {
        allowsSynthetic(bundleIdentifier: Bundle.main.bundleIdentifier,
                        environment: ProcessInfo.processInfo.environment)
    }

    static func allowsSynthetic(bundleIdentifier: String?, environment: [String: String]) -> Bool {
        guard let bundleIdentifier, bundleIdentifier != userAppBundleIdentifier else { return false }
        return environment["NOSTROMO_QA_ALLOW_SYNTHETIC_INPUT"] == "1"
    }

    private static let userAppBundleIdentifier = "dev.nostromo.mac"
}

/// Mouse gestures app-control synthesised, by event number, with the timestamps
/// each covers.
///
/// Both must match. The number alone would not do: a long session's real clicks
/// can reach app-control's range, and a person's later click then differs only in
/// its time. At most one entry per event number, and nothing unexpired is ever
/// evicted (that would let its events pass as a person's).
struct SynthesisedGestures {
    /// Room for the event queue rounding a timestamp.
    static let tolerance: TimeInterval = 0.001
    /// How long a gesture is remembered after its last timestamp. Past this,
    /// `HumanGesture.permit` refuses its events as stale anyway.
    static let retention = HumanGesture.maxEventAge + HumanGesture.maxFutureSkew

    private var spans: [Int: ClosedRange<TimeInterval>] = [:]

    mutating func record(number: Int, span: ClosedRange<TimeInterval>, now: TimeInterval) {
        spans = spans.filter { !Self.isExpired($0.value, now: now) }
        spans[number] = span
    }

    func contains(number: Int, timestamp: TimeInterval, now: TimeInterval) -> Bool {
        guard let span = spans[number], !Self.isExpired(span, now: now) else { return false }
        return timestamp >= span.lowerBound - Self.tolerance && timestamp <= span.upperBound + Self.tolerance
    }

    private static func isExpired(_ span: ClosedRange<TimeInterval>, now: TimeInterval) -> Bool {
        now - span.upperBound > retention
    }
}
