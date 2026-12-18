import XCTest
import AppKit
import SwiftUI

// The AppKit and SwiftUI side of the environment-access prompts (G3 fixup): which input may press Open
// and Load, that Open can never be reached from the keyboard, how the confirm sheet draws what an agent
// can influence, and that the policy sheet keeps Load and Keep Current on screen however long the preview.
//
// The wording and the store are in `EnvAccessWordingTests.swift`; the source-level backstops are in
// `EnvAccessSheetFitnessTests` there.

// MARK: - Which input may press Open and Load

/// `EnvAccessGesture` is `HumanGesture.permit` with synthetic input never allowed (not even in a QA
/// process, where `HumanGesture`'s own default would allow it), and Open refuses every key event.
///
/// The "even in a QA process" half cannot be set up here (the process's bundle id and environment decide
/// it, and the functions take no switch), so it is checked the way it shows: an event the app-control
/// socket made, or any event while an app-control request runs, is refused.
final class EnvAccessGestureTests: MouseQueueTestCase {

    private let clock: TimeInterval = 100

    private func makeWindowAndControl() -> (window: NSWindow, control: NSButton) {
        let window = GestureFixtures.offscreenWindow()
        addTeardownBlock { window.close() }
        return (window, GestureFixtures.control(in: window))
    }

    private func open(_ event: NSEvent?, _ control: NSView, voiceOver: Bool = false) -> Bool {
        EnvAccessGesture.permitsOpen(event: event, control: control, voiceOverEnabled: { voiceOver }, now: { self.clock })
    }

    private func load(_ event: NSEvent?, _ window: NSWindow?, voiceOver: Bool = false) -> Bool {
        EnvAccessGesture.permitsLoad(event: event, window: window, voiceOverEnabled: { voiceOver }, now: { self.clock })
    }

    private func freshClick(in window: NSWindow, _ type: NSEvent.EventType = .leftMouseUp) -> NSEvent {
        GestureFixtures.mouse(type, in: window, timestamp: clock - 0.2)
    }

    // MARK: Open

    func testAPersonsClickInTheOpenButtonsOwnWindowCountsForOpen() {
        let (window, control) = makeWindowAndControl()
        XCTAssertTrue(open(freshClick(in: window, .leftMouseUp), control))
        XCTAssertTrue(open(freshClick(in: window, .leftMouseDown), control))
    }

    func testAKeyPressNeverOpens() {
        let (window, control) = makeWindowAndControl()
        let space = GestureFixtures.key(.keyDown, in: window, characters: " ", keyCode: 49, timestamp: clock - 0.2)
        let enter = GestureFixtures.key(.keyDown, in: window, characters: "\r", keyCode: 36, timestamp: clock - 0.2)
        XCTAssertFalse(open(space, control), "Space on a focused Open must not open a tunnel")
        XCTAssertFalse(open(enter, control))
    }

    func testAnEventTheAppControlSocketMadeNeverOpensEvenWhenItIsFresh() throws {
        let (window, control) = makeWindowAndControl()
        XCTAssertFalse(open(try GestureFixtures.marked(freshClick(in: window)), control), "marked click")
        XCTAssertFalse(open(try GestureFixtures.marked(
            GestureFixtures.key(.keyDown, in: window, timestamp: clock - 0.2)), control), "marked key")
    }

    func testNothingOpensWhileAnAppControlRequestRuns() {
        let (window, control) = makeWindowAndControl()
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        XCTAssertFalse(open(freshClick(in: window), control), "a click delivered by app-control carries no mark")
        XCTAssertFalse(open(nil, control, voiceOver: true), "not even an event-less press")
    }

    func testAnOldOrAnotherWindowsOrANonUserEventDoesNotOpen() {
        let (window, control) = makeWindowAndControl()
        let other = GestureFixtures.offscreenWindow()
        addTeardownBlock { other.close() }
        XCTAssertFalse(open(GestureFixtures.mouse(.leftMouseUp, in: window, timestamp: clock - 5), control), "stale")
        XCTAssertFalse(open(GestureFixtures.mouse(.leftMouseUp, in: window, timestamp: clock + 5), control), "from the future")
        XCTAssertFalse(open(GestureFixtures.mouse(.leftMouseUp, in: other, timestamp: clock - 0.2), control), "another window")
        XCTAssertFalse(open(GestureFixtures.mouse(.mouseMoved, in: window, timestamp: clock - 0.2), control), "a mouse move")
        XCTAssertFalse(open(GestureFixtures.other(in: window), control), "an application event")
    }

    func testAnAccessibilityPressWithNoEventCountsOnlyWhileVoiceOverIsOn() {
        let (_, control) = makeWindowAndControl()
        XCTAssertTrue(open(nil, control, voiceOver: true), "a VoiceOver user presses Open with the VoiceOver cursor")
        XCTAssertFalse(open(nil, control, voiceOver: false), "another process's AXPress")
    }

    // MARK: Load

    func testAPersonsClickOrKeyInThePolicySheetsOwnWindowCountsForLoad() {
        let (window, _) = makeWindowAndControl()
        XCTAssertTrue(load(freshClick(in: window, .leftMouseUp), window))
        XCTAssertTrue(load(freshClick(in: window, .leftMouseDown), window))
        // A keyboard user presses a focused Load with Space.
        XCTAssertTrue(load(GestureFixtures.key(.keyDown, in: window, characters: " ", keyCode: 49, timestamp: clock - 0.2),
                           window))
    }

    func testAnEventTheAppControlSocketMadeNeverLoads() throws {
        let (window, _) = makeWindowAndControl()
        XCTAssertFalse(load(try GestureFixtures.marked(freshClick(in: window)), window), "marked click")
        XCTAssertFalse(load(try GestureFixtures.marked(
            GestureFixtures.key(.keyDown, in: window, timestamp: clock - 0.2)), window), "marked key")
    }

    func testNothingLoadsWhileAnAppControlRequestRuns() {
        let (window, _) = makeWindowAndControl()
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        XCTAssertFalse(load(freshClick(in: window), window))
        XCTAssertFalse(load(nil, window, voiceOver: true))
    }

    func testAnOldOrAnotherWindowsOrNoWindowDoesNotLoad() {
        let (window, _) = makeWindowAndControl()
        let other = GestureFixtures.offscreenWindow()
        addTeardownBlock { other.close() }
        XCTAssertFalse(load(GestureFixtures.mouse(.leftMouseUp, in: window, timestamp: clock - 5), window), "stale")
        XCTAssertFalse(load(GestureFixtures.mouse(.leftMouseUp, in: other, timestamp: clock - 0.2), window), "another window")
        XCTAssertFalse(load(freshClick(in: window), nil), "no window to judge the event against")
    }

    func testAnAccessibilityPressWithNoEventLoadsOnlyWhileVoiceOverIsOn() {
        let (window, _) = makeWindowAndControl()
        XCTAssertTrue(load(nil, window, voiceOver: true))
        XCTAssertFalse(load(nil, window, voiceOver: false))
    }
}

// MARK: - The tunnel confirm sheet, as built

/// The real `EnvTunnelConfirmSheet`, not shown: what the person can reach with the keyboard and how each row
/// is drawn. (Nothing here presses a button: the gesture is `EnvAccessGestureTests`, the answer is
/// `EnvAccessStoreTests`.)
final class EnvTunnelConfirmSheetBuildTests: XCTestCase {

    /// The sheets under test, kept alive for the test (a controller that is gone no longer owns its window).
    private var sheets: [EnvTunnelConfirmSheet] = []

    private func makeSheet(focusName: String = "Cody", hostClass: String = "portal database")
        throws -> (sheet: EnvTunnelConfirmSheet, window: NSWindow) {
        _ = NSApplication.shared
        let store = EnvAccessStore(transport: { _ in }, now: { Date(timeIntervalSince1970: 1_800_000_000) })
        let request = EnvTunnelConfirmRequest(
            requestId: "req-1", tunnelId: "tunnel-1", envClass: "production", access: "read", hostClass: hostClass,
            launcher: "staging-db", ttlSecs: 900, focusTag: "cody-fixture", expiresAt: "2026-12-16T15:02:00Z")
        guard case .sheet(let model) = store.present(.request(request), focusName: { _ in focusName }) else {
            XCTFail("a valid request should be shown")
            throw XCTSkip("no sheet")
        }
        let sheet = EnvTunnelConfirmSheet(requestId: "req-1", model: model, store: store)
        let window = try XCTUnwrap(sheet.window)
        sheets.append(sheet)
        window.contentView?.layoutSubtreeIfNeeded()
        addTeardownBlock { sheet.closeWithoutAnswering(); window.close() }
        return (sheet, window)
    }

    private func descendants(of view: NSView) -> [NSView] {
        view.subviews + view.subviews.flatMap { descendants(of: $0) }
    }

    private func view(_ identifier: String, in window: NSWindow, file: StaticString = #filePath, line: UInt = #line) throws -> NSView {
        let all = descendants(of: try XCTUnwrap(window.contentView, file: file, line: line))
        return try XCTUnwrap(all.first { $0.accessibilityIdentifier() == identifier },
                             "no view with accessibility identifier \(identifier)", file: file, line: line)
    }

    // MARK: Keyboard

    func testOpenCanNeitherBecomeAKeyViewNorTakeTheKeyboardFocus() throws {
        let (_, window) = try makeSheet()
        let open = try XCTUnwrap(try view("env-tunnel-open", in: window) as? NSButton)
        XCTAssertFalse(open.canBecomeKeyView, "Tab must skip Open")
        XCTAssertFalse(open.acceptsFirstResponder, "Open never holds the keyboard focus")
        XCTAssertTrue(open.refusesFirstResponder, "even a click does not give Open the focus")
        // A programmatic `makeFirstResponder(open)` can still force it (AppKit allows that); no Tab or click
        // can, and a key event never counts for Open anyway (`EnvAccessGestureTests.testAKeyPressNeverOpens`).
        XCTAssertNotEqual(open.keyEquivalent, "\r", "Open is never the default button")
        XCTAssertEqual(open.keyEquivalent, "", "Open has no key equivalent")
    }

    func testDenyHoldsTheFocusFirstAndIsTheDefaultButton() throws {
        let (_, window) = try makeSheet()
        let deny = try XCTUnwrap(try view("env-tunnel-deny", in: window) as? NSButton)
        XCTAssertTrue(window.initialFirstResponder === deny, "a stray Space or Return goes to Deny")
        XCTAssertTrue(deny.canBecomeKeyView)
        XCTAssertTrue(deny.acceptsFirstResponder)
        XCTAssertEqual(deny.keyEquivalent, "\r", "Return denies")
    }

    func testTabbingAroundTheSheetNeverLandsOnOpen() throws {
        let (_, window) = try makeSheet()
        let deny = try XCTUnwrap(try view("env-tunnel-deny", in: window) as? NSButton)
        let open = try view("env-tunnel-open", in: window)
        window.recalculateKeyViewLoop()
        var forward: [NSView] = []
        var current: NSView? = deny
        for _ in 0..<12 {
            current = current?.nextValidKeyView
            guard let next = current, next !== deny else { break }
            forward.append(next)
        }
        var backward: [NSView] = []
        current = deny
        for _ in 0..<12 {
            current = current?.previousValidKeyView
            guard let next = current, next !== deny else { break }
            backward.append(next)
        }
        XCTAssertFalse(forward.contains { $0 === open }, "Tab reached Open: \(forward)")
        XCTAssertFalse(backward.contains { $0 === open }, "Shift-Tab reached Open: \(backward)")
    }

    // MARK: Rows

    func testEveryRowValueIsOneTruncatingLineSoNoValueCanSpillIntoTheRowsBelow() throws {
        let (_, window) = try makeSheet(focusName: String(repeating: "Perri ", count: 40))
        for label in ["Environment", "Access", "Database", "Launcher", "Asked by", "Closes after"] {
            let field = try XCTUnwrap(try XCTUnwrap(
                descendants(of: try XCTUnwrap(window.contentView)).first {
                    $0.accessibilityIdentifier() == (label == "Asked by" ? "env-tunnel-asked-by" : "env-tunnel-row-\(label)")
                }, label) as? NSTextField, label)
            XCTAssertEqual(field.maximumNumberOfLines, 1, label)
            XCTAssertEqual(field.lineBreakMode, .byTruncatingTail, label)
            XCTAssertTrue(field.usesSingleLineMode, label)
            XCTAssertFalse(field.stringValue.contains("\n"), label)
        }
    }

    func testTheAskedByValueIsStyledApartFromTheDaemonsRows() throws {
        let (_, window) = try makeSheet()
        let askedBy = try XCTUnwrap(try view("env-tunnel-asked-by", in: window) as? NSTextField)
        let database = try XCTUnwrap(try view("env-tunnel-row-Database", in: window) as? NSTextField)
        XCTAssertEqual(askedBy.stringValue, "Cody")
        XCTAssertTrue(askedBy.isBordered != database.isBordered || askedBy.drawsBackground != database.drawsBackground,
                      "a name an agent can set must not look like one of the daemon's rows")
    }
}

// MARK: - The policy sheet keeps Load and Keep Current on screen

/// 100 tunnels in the preview must not push Load and Keep Current out of the sheet's fixed 520 x 560 window.
///
/// The buttons are found as `NSButton`s when SwiftUI backs them with AppKit ones (their frames must lie
/// inside the window); when it does not (the unit-test process builds no accessibility tree for SwiftUI, see
/// `DeviceWindowGestureTests`), they are found the way that file drives SwiftUI: real mouse events through
/// the window over the strip where the buttons belong, watching their effect on the store.
final class EnvPolicySheetLayoutTests: MouseQueueTestCase {

    private static let size = NSSize(width: 520, height: 560)

    private final class Rig {
        var sent: [EnvAccessClientMessage] = []
        let store: EnvAccessStore
        let window: NSWindow
        let hosting: NSHostingView<EnvPolicyView>
        init(preview: EnvPolicyPreview) {
            var record: ((EnvAccessClientMessage) -> Void)?
            store = EnvAccessStore(transport: { record?($0) }, now: { Date(timeIntervalSince1970: 1_800_000_000) })
            store.receive(preview: preview)
            let model = EnvPolicyViewModel(store: store)
            hosting = NSHostingView(rootView: EnvPolicyView(model: model, gesture: { true }, done: {}))
            window = GestureFixtures.offscreenWindow(size: EnvPolicySheetLayoutTests.size)
            window.contentView = hosting
            hosting.frame = NSRect(origin: .zero, size: EnvPolicySheetLayoutTests.size)
            record = { [unowned self] in self.sent.append($0) }
            for _ in 0..<6 { RunLoop.main.run(until: Date().addingTimeInterval(0.03)) }
            hosting.layoutSubtreeIfNeeded()
        }
    }

    private func rig(_ preview: EnvPolicyPreview) -> Rig {
        let r = Rig(preview: preview)
        addTeardownBlock { r.window.close() }
        return r
    }

    private func longPreview(tunnels: Int, withChangeMarks: Bool) -> EnvPolicyPreview {
        EnvPolicyPreview(
            previewId: "preview-1", state: "loaded", reason: nil,
            tunnels: (0..<tunnels).map {
                EnvPolicyPreviewTunnel(id: "tunnel-\($0)", envClass: $0 % 3 == 0 ? "production" : "staging", access: "read",
                                       hostClass: "portal database", ttlSecs: 3600, readOnlyDbUser: true,
                                       change: withChangeMarks ? "added" : nil, changed: [])
            },
            launchers: (0..<8).map {
                EnvPolicyPreviewLauncher(name: "launcher-\($0)", tunnels: (0..<6).map { "tunnel-\($0)" }, hashChanged: true,
                                         change: withChangeMarks ? "added" : nil, changed: [])
            },
            current: withChangeMarks ? "absent" : nil, watcher: withChangeMarks ? "enforce" : nil)
    }

    private func buttons(in view: NSView) -> [NSButton] {
        var found: [NSButton] = []
        for sub in view.subviews {
            if let button = sub as? NSButton { found.append(button) }
            found.append(contentsOf: buttons(in: sub))
        }
        return found
    }

    private func click(_ window: NSWindow, at point: NSPoint) {
        let now = ProcessInfo.processInfo.systemUptime
        let down = NSEvent.mouseEvent(with: .leftMouseDown, location: point, modifierFlags: [], timestamp: now,
                                      windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: 1, pressure: 1)!
        let up = NSEvent.mouseEvent(with: .leftMouseUp, location: point, modifierFlags: [], timestamp: now,
                                    windowNumber: window.windowNumber, context: nil, eventNumber: 1, clickCount: 1, pressure: 0)!
        NSApp.postEvent(up, atStart: false)
        window.sendEvent(down)
        window.sendEvent(up)
        MouseQueueTestCase.drainEventQueue()
    }

    /// Whether Load and Keep Current can both be pressed inside the window.
    private func assertLoadAndKeepCurrentAreOnScreen(_ r: Rig, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        let found = buttons(in: r.hosting)
        if let load = found.first(where: { $0.title == "Load" }), let keep = found.first(where: { $0.title == "Keep Current" }) {
            let bounds = r.hosting.bounds.insetBy(dx: -0.5, dy: -0.5)
            for (name, button) in [("Load", load), ("Keep Current", keep)] {
                let frame = r.hosting.convert(button.bounds, from: button)
                XCTAssertFalse(button.isHidden, "\(what): \(name) is hidden", file: file, line: line)
                XCTAssertTrue(bounds.contains(frame), "\(what): \(name) is at \(frame), outside the \(r.hosting.bounds) window",
                              file: file, line: line)
            }
            return
        }
        // SwiftUI did not back them with NSButtons: press where they belong (the strip above Done) until both acted.
        var loadWorked: Bool { r.sent.contains(.policyReloadConfirm(previewId: "preview-1")) }
        var keepWorked: Bool { r.store.preview == nil }
        outer: for y in stride(from: 12.0, through: 170.0, by: 6.0) {
            for x in stride(from: 6.0, through: Self.size.width - 6, by: 8.0) {
                click(r.window, at: NSPoint(x: x, y: y))
                if loadWorked && keepWorked { break outer }
            }
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        XCTAssertTrue(loadWorked, "\(what): no press in the bottom of the window reached Load", file: file, line: line)
        XCTAssertTrue(keepWorked, "\(what): no press in the bottom of the window reached Keep Current", file: file, line: line)
    }

    func testLoadAndKeepCurrentAreOnScreenWithAShortPreview() {
        assertLoadAndKeepCurrentAreOnScreen(rig(longPreview(tunnels: 2, withChangeMarks: true)), "2 tunnels")
    }

    func testLoadAndKeepCurrentAreOnScreenWithAHundredTunnelsAndChangeMarks() {
        assertLoadAndKeepCurrentAreOnScreen(rig(longPreview(tunnels: 100, withChangeMarks: true)), "100 tunnels")
    }

    func testLoadAndKeepCurrentAreOnScreenWithAHundredTunnelsFromADaemonThatSendsNoChangeMarks() {
        assertLoadAndKeepCurrentAreOnScreen(rig(longPreview(tunnels: 100, withChangeMarks: false)), "100 tunnels, no marks")
    }
}
