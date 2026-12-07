import XCTest
import AppKit

// Shared support for the who-can-connect tests (AccessCopyTests, DeviceSharingStoreTests, SharingGateTests,
// AccessChipTests, DevicesSettingsTests): a recording `DeviceSharingTransport`, wire builders, a fixed calendar
// and clock, gate seams, event builders and a window host. Nothing here reads the wall clock, a daemon or the
// user's app.

/// A `DeviceSharingTransport` that records what the store asked it to write. The store holds its transport
/// weakly: a test keeps this alive for as long as it uses the store.
final class DSSTransport: DeviceSharingTransport {
    struct SessionSent: Equatable {
        let tag: String
        let action: SharingActionWire
        let gesture: SharingGesture?
    }
    struct SettingSent: Equatable {
        let share: Bool
        let alsoShareRemoteShell: Bool
        let gesture: SharingGesture?
    }

    private(set) var gets = 0
    private(set) var sessions: [SessionSent] = []
    private(set) var settings: [SettingSent] = []
    private(set) var lastRequestId: String?
    /// What each verb answers: false pretends nothing was written (no connection, no feature).
    var accepts = true

    /// Nothing was asked of the daemon but (possibly) the state.
    var sentNothingButGets: Bool { sessions.isEmpty && settings.isEmpty }

    func clear() { gets = 0; sessions = []; settings = []; lastRequestId = nil }

    func deviceSharingGet() -> Bool { gets += 1; return accepts }

    func deviceSharingSet(requestId: String, share: Bool, alsoShareRemoteShell: Bool, gesture: SharingGesture?) -> Bool {
        lastRequestId = requestId
        settings.append(SettingSent(share: share, alsoShareRemoteShell: alsoShareRemoteShell, gesture: gesture))
        return accepts
    }

    func sessionSharingSet(requestId: String, tag: String, action: SharingActionWire, gesture: SharingGesture?) -> Bool {
        lastRequestId = requestId
        sessions.append(SessionSent(tag: tag, action: action, gesture: gesture))
        return accepts
    }
}

/// A clock turned by hand, on `NSEvent.timestamp`'s scale (seconds since boot). It is both what the gate reads
/// (freshness of an event, how long a confirmation has been on screen) and the stamp of the events a test
/// builds with it, so "a fresh click, 0.7 s later" is `clock.advance(0.7)` and then a new event from the clock.
final class DSSClock {
    private(set) var now: TimeInterval = ProcessInfo.processInfo.systemUptime

    func advance(_ seconds: TimeInterval) { now += seconds }

    /// Far enough on for a confirmation's button to be armed.
    func passArmDelay() { advance(SharingGate.armDelay + 0.1) }
}

enum DSS {

    // MARK: Time (a fixed calendar and clock)

    static var calendar: Calendar {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = TimeZone(identifier: "UTC")!
        c.locale = Locale(identifier: "en_US_POSIX")
        return c
    }

    static func date(_ month: Int, _ day: Int, _ hour: Int, _ minute: Int, year: Int = 2026) -> Date {
        calendar.date(from: DateComponents(year: year, month: month, day: day, hour: hour, minute: minute))!
    }

    /// 2026-12-04 12:00 UTC.
    static let now = date(12, 4, 12, 0)

    // MARK: Wire builders

    static func session(_ tag: String = "gate", access: SharingAccess = .macOnly, shared: SharingShared = .none,
                        action: SharingOffer = .none, blockers: [SharingBlockerWire] = [],
                        marks: [SharingMarkWire] = [], sendBlockers: [SharingSendBlocker] = [],
                        sharedAt: Date? = nil, keptAt: Date? = nil) -> SessionSharingWire {
        SessionSharingWire(tag: tag, access: access, shared: shared, sharedAt: sharedAt, keptAt: keptAt,
                           action: action, blockers: blockers, marks: marks, sendBlockers: sendBlockers)
    }

    static func state(_ sessions: [SessionSharingWire] = [], share: Bool = false, remoteShell: Bool = false,
                      unreasoned: Bool = false, available: SharingAvailable = .yes, health: SharingHealth = .ok,
                      uplink: Bool = true) -> DeviceSharingStateWire {
        DeviceSharingStateWire(setting: SharingSettingWire(share: share, remoteShell: remoteShell, unreasoned: unreasoned),
                               available: available, health: health, uplinkConnected: uplink, sessions: sessions)
    }

    static func result(_ requestId: String, ok: Bool, code: String? = nil) -> ServerMsg {
        .deviceSharingResult(DeviceSharingResultWire(requestId: requestId, ok: ok, code: code))
    }

    // MARK: Stores

    /// A store on a daemon that has the feature and is connected, holding `state` when given. The initial
    /// `device_sharing_get` the connection sends is forgotten (`transport.clear()`).
    static func connectedStore(_ transport: DSSTransport, state: DeviceSharingStateWire? = nil) -> DeviceSharingStore {
        let store = DeviceSharingStore(transport: transport)
        store.connectionChanged(connected: true, supported: true)
        if let state { store.handle(.deviceSharingState(state)) }
        transport.clear()
        return store
    }

    static func push(_ state: DeviceSharingStateWire, to store: DeviceSharingStore) {
        store.handle(.deviceSharingState(state))
    }

    // MARK: Gate seams and events

    static func gate(voiceOver: Bool = false, allowsSynthetic: Bool = false, now: (() -> TimeInterval)? = nil,
                     clock: DSSClock? = nil) -> SharingGate {
        var gate = SharingGate(voiceOverEnabled: { voiceOver }, allowsSynthetic: { allowsSynthetic })
        if let now { gate.now = now }
        if let clock { gate.now = { clock.now } }
        return gate
    }

    /// A left-mouse-up in `window`, the event behind a person's click: fresh on the real clock, or stamped
    /// with `clock` (use the same clock the gate reads). `clickCount` 2 is the second click of a double-click.
    static func click(in window: NSWindow, clickCount: Int = 1, clock: DSSClock? = nil) -> NSEvent {
        GestureFixtures.mouse(.leftMouseUp, in: window,
                              timestamp: clock?.now ?? ProcessInfo.processInfo.systemUptime, clickCount: clickCount)
    }

    /// Space, pressed in `window`.
    static func space(in window: NSWindow, clock: DSSClock? = nil) -> NSEvent {
        GestureFixtures.key(in: window, characters: " ", keyCode: 49,
                            timestamp: clock?.now ?? ProcessInfo.processInfo.systemUptime)
    }

    /// Press `button` the way a person's mouse does: its action runs with a real event behind it.
    static func humanClick(_ button: PersonPressButton, in window: NSWindow, clickCount: Int = 1, clock: DSSClock? = nil) {
        button.whileHandling(click(in: window, clickCount: clickCount, clock: clock)) { button.performClick(nil) }
    }

    /// Press `button` with Space.
    static func humanSpace(_ button: PersonPressButton, in window: NSWindow, clock: DSSClock? = nil) {
        button.whileHandling(space(in: window, clock: clock)) { button.performClick(nil) }
    }

    /// `view`'s frame in its window's coordinates.
    static func windowFrame(_ view: NSView) -> NSRect { view.convert(view.bounds, to: nil) }

    // MARK: Hosting and waiting

    /// `view` in `window`, pinned to its top-left, so a control in it has a window to be judged against.
    static func host(_ view: NSView, in window: NSWindow) {
        view.translatesAutoresizingMaskIntoConstraints = false
        window.contentView!.addSubview(view)
        NSLayoutConstraint.activate([
            view.topAnchor.constraint(equalTo: window.contentView!.topAnchor),
            view.leadingAnchor.constraint(equalTo: window.contentView!.leadingAnchor),
        ])
    }

    /// Let queued main-queue work (the store's `receive(on: main)` hops) run.
    static func pump(_ turns: Int = 6) {
        for _ in 0 ..< turns {
            var ran = false
            DispatchQueue.main.async { ran = true }
            while !ran { RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.01)) }
        }
    }

    @discardableResult
    static func waitUntil(maxTurns: Int = 200, file: StaticString = #filePath, line: UInt = #line,
                          _ condition: () -> Bool) -> Bool {
        for _ in 0 ..< maxTurns {
            if condition() { return true }
            pump(1)
        }
        if condition() { return true }
        XCTFail("condition not met within \(maxTurns) run-loop turns", file: file, line: line)
        return false
    }

    /// Every text field below `view`, in order.
    static func texts(in view: NSView) -> [String] {
        var out: [String] = []
        for sub in view.subviews {
            if let field = sub as? NSTextField { out.append(field.stringValue) }
            out += texts(in: sub)
        }
        return out
    }
}
