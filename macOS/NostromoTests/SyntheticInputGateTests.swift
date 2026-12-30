import XCTest
import AppKit
import Combine
import NostromoKit

// Behavioural spec for `SyntheticInputGate`: telling input the app-control
// socket synthesised from input a person made.
//
// Three signals, any one enough: depth (a request is running right now), the
// marker a synthesised key event carries in its CGEvent source user data, and
// the record of each mouse gesture synthesised during a request (event number
// and timestamp), since a mouse event can't carry the marker. What the signals
// have to survive (the trip into an `NSEvent`, the event queue, the action of a
// control, a later run-loop turn) is pinned here against the real
// `AppControlMouse`.

final class SyntheticInputGateTests: MouseQueueTestCase {

    private let userApp = "dev.nostromo.mac"
    private let qaApp = "dev.nostromo.mac.qa"
    private let flag = "NOSTROMO_QA_ALLOW_SYNTHETIC_INPUT"

    private func realEvent() -> NSEvent {
        NSEvent.mouseEvent(with: .leftMouseUp, location: NSPoint(x: 10, y: 10), modifierFlags: [],
                           timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: 0, context: nil,
                           eventNumber: 1, clickCount: 1, pressure: 0)!
    }

    // MARK: Depth

    func testNothingIsSyntheticWhenNoAppControlRequestIsRunning() {
        XCTAssertEqual(SyntheticInputGate.depth, 0)
        XCTAssertFalse(SyntheticInputGate.isSynthetic(nil))
        XCTAssertFalse(SyntheticInputGate.isSynthetic(realEvent()))
    }

    func testEverythingIsSyntheticWhileARequestIsRunningAndNotAfter() {
        SyntheticInputGate.begin()
        XCTAssertTrue(SyntheticInputGate.isSynthetic(nil), "no event at all, during a request")
        XCTAssertTrue(SyntheticInputGate.isSynthetic(realEvent()), "a plain event, during a request")
        SyntheticInputGate.end()
        XCTAssertEqual(SyntheticInputGate.depth, 0)
        XCTAssertFalse(SyntheticInputGate.isSynthetic(nil))
        XCTAssertFalse(SyntheticInputGate.isSynthetic(realEvent()))
    }

    func testNestedRequestsStaySyntheticUntilTheOutermostEnds() {
        SyntheticInputGate.begin()
        SyntheticInputGate.begin()
        SyntheticInputGate.end()
        XCTAssertTrue(SyntheticInputGate.isSynthetic(realEvent()), "inner request ended, outer still running")
        SyntheticInputGate.end()
        XCTAssertFalse(SyntheticInputGate.isSynthetic(realEvent()))
        XCTAssertEqual(SyntheticInputGate.depth, 0)
    }

    func testAStrayEndCannotMaskTheNextRequest() {
        SyntheticInputGate.end()
        XCTAssertEqual(SyntheticInputGate.depth, 0, "depth must not go negative")
        SyntheticInputGate.begin()
        XCTAssertTrue(SyntheticInputGate.isSynthetic(realEvent()))
        SyntheticInputGate.end()
        XCTAssertFalse(SyntheticInputGate.isSynthetic(realEvent()))
    }

    // MARK: Marker

    func testTheMarkerIsAFixedNonzeroValue() {
        XCTAssertNotEqual(SyntheticInputGate.marker, 0, "0 is what every unstamped event carries")
    }

    func testAnEventBuiltFromAStampedCGEventIsSyntheticAndKeepsItsMarker() throws {
        let event = try GestureFixtures.marked(realEvent())
        XCTAssertEqual(try XCTUnwrap(event.cgEvent).getIntegerValueField(.eventSourceUserData),
                       SyntheticInputGate.marker, "the marker must survive NSEvent(cgEvent:)")
        XCTAssertTrue(SyntheticInputGate.isSynthetic(event))
    }

    func testAMarkedKeyEventIsSynthetic() throws {
        let window = GestureFixtures.offscreenWindow()
        addTeardownBlock { window.close() }
        let event = try GestureFixtures.marked(GestureFixtures.key(in: window))
        XCTAssertTrue(SyntheticInputGate.isSynthetic(event))
    }

    func testAnOrdinaryEventIsNotSynthetic() {
        XCTAssertFalse(SyntheticInputGate.isSynthetic(realEvent()))
    }

    func testAnEventWithAnotherUserDataValueIsNotSynthetic() throws {
        let other = try GestureFixtures.throughCGEvent(realEvent(), userData: SyntheticInputGate.marker &+ 1)
        XCTAssertFalse(SyntheticInputGate.isSynthetic(other))
        let zero = try GestureFixtures.throughCGEvent(realEvent(), userData: 0)
        XCTAssertFalse(SyntheticInputGate.isSynthetic(zero), "hardware events carry user data 0")
    }

    // MARK: Which builds accept synthetic input

    func testTheUsersAppNeverAcceptsSyntheticInput() {
        XCTAssertFalse(SyntheticInputGate.allowsSynthetic(bundleIdentifier: userApp, environment: [flag: "1"]))
        XCTAssertFalse(SyntheticInputGate.allowsSynthetic(bundleIdentifier: userApp, environment: [:]))
    }

    func testAQABuildAcceptsSyntheticInputOnlyWhenTheFlagIsExactlyOne() {
        XCTAssertTrue(SyntheticInputGate.allowsSynthetic(bundleIdentifier: qaApp, environment: [flag: "1"]))
        XCTAssertFalse(SyntheticInputGate.allowsSynthetic(bundleIdentifier: qaApp, environment: [:]))
        XCTAssertFalse(SyntheticInputGate.allowsSynthetic(bundleIdentifier: qaApp, environment: [flag: "0"]))
        XCTAssertFalse(SyntheticInputGate.allowsSynthetic(bundleIdentifier: qaApp, environment: [flag: "true"]))
        XCTAssertFalse(SyntheticInputGate.allowsSynthetic(bundleIdentifier: qaApp, environment: [flag: ""]))
    }

    func testAnUnknownBundleIdentifierNeverAcceptsSyntheticInput() {
        XCTAssertFalse(SyntheticInputGate.allowsSynthetic(bundleIdentifier: nil, environment: [flag: "1"]))
    }

    // MARK: Through AppControlMouse

    /// Records the event behind an action: what a control would hand `permit`.
    private final class Recorder: NSObject {
        var events: [NSEvent?] = []
        var syntheticAtAction: [Bool] = []
        /// What `permit` told the control, judging at the moment of its action.
        var verdicts: [HumanGestureVerdict] = []
        @objc func fire(_ sender: Any?) {
            events.append(NSApp.currentEvent)
            if let control = sender as? NSView {
                verdicts.append(HumanGesture.permit(NSApp.currentEvent, control: control))
            }
            syntheticAtAction.append(SyntheticInputGate.isSynthetic(NSApp.currentEvent))
        }
    }

    private final class FirstMouseButton: NSButton {
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    }

    private final class OffscreenKeyWindow: NSWindow {
        override var canBecomeKey: Bool { true }
    }

    /// A click app-control synthesises reaches the button's action as synthetic,
    /// so a control can tell it from a person's. `AppControlServer` runs every
    /// request inside `begin()/end()`, as here; while it runs, that depth marks
    /// the click. (Clicks carry no marker: `NSEvent(cgEvent:)` rebuilds a mouse
    /// event's location unreliably, so app-control doesn't stamp them; see
    /// `SyntheticInputGate.stamped`. Once the request is over, the recorded
    /// gesture is what marks them.)
    func testAClickSynthesisedByAppControlIsSyntheticAtTheButtonAction() throws {
        _ = NSApplication.shared
        let window = OffscreenKeyWindow(contentRect: NSRect(x: 0, y: 0, width: 400, height: 240),
                                        styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window.orderFrontRegardless()
        window.makeKey()
        RunLoop.current.run(until: Date().addingTimeInterval(0.1))
        addTeardownBlock { window.close() }

        let recorder = Recorder()
        let button = FirstMouseButton(title: "Go", target: recorder, action: #selector(Recorder.fire(_:)))
        button.frame = NSRect(x: 50, y: 50, width: 120, height: 32)
        window.contentView!.addSubview(button)
        let point = button.convert(NSPoint(x: button.bounds.midX, y: button.bounds.midY), to: nil)

        // Watchdog: a click that parks in the button's tracking loop is released
        // by a mouse-up from a background thread so the test fails instead of hanging.
        let releases = (0..<20).map { i in
            NSEvent.mouseEvent(with: .leftMouseUp, location: point, modifierFlags: [],
                               timestamp: ProcessInfo.processInfo.systemUptime,
                               windowNumber: window.windowNumber, context: nil,
                               eventNumber: 900_000 + i, clickCount: 1, pressure: 0)!
        }
        let timer = DispatchSource.makeTimerSource(queue: .global())
        let lock = NSLock()
        var next = 0
        timer.schedule(deadline: .now() + 3, repeating: 0.25)
        timer.setEventHandler {
            lock.lock(); defer { lock.unlock() }
            guard next < releases.count else { return }
            NSApp.postEvent(releases[next], atStart: false)
            next += 1
        }
        timer.resume()
        defer { timer.cancel() }

        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        try AppControlMouse.click(in: window, at: point)

        let mask: NSEvent.EventTypeMask = [.leftMouseDown, .leftMouseUp, .leftMouseDragged]
        while NSApp.nextEvent(matching: mask, until: .distantPast, inMode: .default, dequeue: true) != nil {}

        XCTAssertEqual(recorder.events.count, 1, "the click must fire the button's action exactly once")
        guard let event = recorder.events.first ?? nil else {
            return XCTFail("the action saw no NSApp.currentEvent, so a control cannot judge it")
        }
        // Evidence for the OS-level question (events posted by another process): what an
        // in-process synthesised event reports as its source.
        let cg = event.cgEvent
        let pid = cg?.getIntegerValueField(.eventSourceUnixProcessID)
        let state = cg?.getIntegerValueField(.eventSourceStateID)
        print("AP1 synthetic event source: pid=\(pid.map(String.init) ?? "nil") state=\(state.map(String.init) ?? "nil")"
              + " type=\(event.type.rawValue) userData=\(cg?.getIntegerValueField(.eventSourceUserData).description ?? "nil")"
              + " (this process pid=\(ProcessInfo.processInfo.processIdentifier))")
        XCTAssertTrue(recorder.syntheticAtAction.first ?? false,
                      "isSynthetic must be true for the event app-control's click delivers")
        XCTAssertEqual(event.type, .leftMouseUp)
    }

    // MARK: Stamping key events

    func testAStampedKeyEventCarriesTheMarkerAndKeepsEverythingElse() throws {
        let window = GestureFixtures.offscreenWindow()
        addTeardownBlock { window.close() }
        let key = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.command],
                                                 timestamp: ProcessInfo.processInfo.systemUptime,
                                                 windowNumber: window.windowNumber, context: nil,
                                                 characters: "c", charactersIgnoringModifiers: "c",
                                                 isARepeat: false, keyCode: 8))
        let stamped = SyntheticInputGate.stamped(key)

        XCTAssertEqual(stamped.cgEvent?.getIntegerValueField(.eventSourceUserData), SyntheticInputGate.marker)
        XCTAssertTrue(SyntheticInputGate.isSynthetic(stamped))
        XCTAssertEqual(stamped.type, .keyDown)
        XCTAssertEqual(stamped.windowNumber, window.windowNumber)
        XCTAssertEqual(stamped.characters, "c")
        XCTAssertEqual(stamped.charactersIgnoringModifiers, "c")
        XCTAssertEqual(stamped.keyCode, 8)
        XCTAssertTrue(stamped.modifierFlags.contains(.command))
    }

    func testStampingLeavesAMouseEventAsItIs() {
        let mouse = realEvent()
        XCTAssertTrue(SyntheticInputGate.stamped(mouse) === mouse)
    }
}

// MARK: - App-control cannot archive or undo
//
// `bin/nostromo-app` can send any key or click over the app-control socket, and the daemon sees the result
// as the verified app's own, so only the app can stop a script or agent from archiving mail. These drive the
// real `FredSurfaceView` / `FredDetailView` the way `AppControlServer` does and count what leaves the UI:
// the archive store's two senders. The gate is the real one; nothing here lets synthetic input through.
//
// Not repeated here, because `FredSurfaceViewTests` covers it end to end (real gate, VoiceOver test seam,
// sender recorded): the row's "Archive" accessibility action with VoiceOver on sends exactly one request
// (`testEachInboxRowsArchiveActionArchivesThatRowsMessageAsAnAccessibilityArchive`).

private final class ArchiveRigWindow: NSWindow {
    override var canBecomeKey: Bool { true }
    override var isKeyWindow: Bool { true }
}

@MainActor
private struct ArchiveRig {
    final class Sent {
        var archives: [String] = []
        var undos: [String] = []
    }
    let window: NSWindow
    let surface: FredSurfaceView
    let store: FredArchiveStore
    let sent: Sent
}

@MainActor
extension SyntheticInputGateTests {

    /// One Outlook message (`m-0`), connected, archive permission granted, in a shown off-screen window.
    private func makeArchiveRig() throws -> ArchiveRig {
        _ = NSApplication.shared
        XCTAssertFalse(SyntheticInputGate.allowsSynthetic, "this process must judge like the user's app")
        let now = Date()
        let sent = ArchiveRig.Sent()
        // The store's timers never fire, so the toast stays up for as long as a test looks at it.
        let store = FredArchiveStore(
            clock: { now },
            after: { _, _ in AnyCancellable {} },
            sendArchive: { _, messageId, _, _ in sent.archives.append(messageId); return true },
            sendUndo: { _, messageId in sent.undos.append(messageId); return true })
        store.setAvailability(.ready)

        let stamp = ISO8601DateFormatter().string(from: now)
        let mailbox = try decodeFixture(MailboxSnapshot.self, [
            "generated_at": stamp, "unread_count": 1, "stale": false, "state": "fresh",
            "items": [["id": "m-0", "from": "Alice Example <alice@example.com>", "subject": "Quarterly numbers",
                       "received_at": stamp, "vip": false, "is_invite": false, "is_read": false,
                       "web_link": "https://outlook.office.com/mail/m-0"] as [String: Any]],
        ])
        let detail = try decodeFixture(WorkItemDetail.self, [
            "item_id": "mail:m-0", "title": "Quarterly numbers", "markdown": "Numbers attached.",
        ])
        let surface = FredSurfaceView(
            model: FredSurfaceModel(mailbox: mailbox, isConnected: true),
            keyMonitor: FredKeyMonitor { _ in AnyCancellable {} },
            detail: FredDetailActions(requestDetail: { _, done in done(.success(detail)) },
                                      seedFred: { _, done in done(nil) },
                                      open: { _ in }),
            archive: store)

        let window = ArchiveRigWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 420),
                                      styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.animationBehavior = .none
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window.contentView = surface
        window.orderFrontRegardless()
        window.makeKey()
        addTeardownBlock { @MainActor in window.close() }
        let rig = ArchiveRig(window: window, surface: surface, store: store, sent: sent)
        settle(rig)
        return rig
    }

    private func decodeFixture<T: Decodable>(_ type: T.Type, _ object: [String: Any]) throws -> T {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        return try decoder.decode(T.self, from: JSONSerialization.data(withJSONObject: object))
    }

    /// Long enough for delayed work and animations.
    private func settle(_ rig: ArchiveRig) {
        RunLoop.current.run(until: Date().addingTimeInterval(0.6))
        rig.surface.layoutSubtreeIfNeeded()
    }

    private func find<T: NSView>(_ identifier: String, in root: NSView, as type: T.Type = T.self) -> T? {
        if root.accessibilityIdentifier() == identifier, let match = root as? T { return match }
        for sub in root.subviews {
            if let match: T = find(identifier, in: sub) { return match }
        }
        return nil
    }

    private func require<T: NSView>(_ identifier: String, in rig: ArchiveRig, as type: T.Type = T.self,
                                    file: StaticString = #filePath, line: UInt = #line) throws -> T {
        let view: T = try XCTUnwrap(find(identifier, in: rig.surface), "no \(identifier)", file: file, line: line)
        XCTAssertFalse(view.isHiddenOrHasHiddenAncestor, "\(identifier) is hidden", file: file, line: line)
        return view
    }

    /// A never-activated xctest process drops a mouse-down on a view that refuses first mouse, which every
    /// stock `NSButton` does; the user's active app does not. So the real button is made to accept it, and
    /// nothing else about it changes.
    private func acceptFirstMouse(_ view: NSView) throws {
        let original: AnyClass = try XCTUnwrap(object_getClass(view))
        let name = "FirstMouse_" + NSStringFromClass(original)
        var subclass: AnyClass? = NSClassFromString(name)
        if subclass == nil, let made = objc_allocateClassPair(original, name, 0) {
            let selector = #selector(NSView.acceptsFirstMouse(for:))
            let yes: @convention(block) (AnyObject, NSEvent?) -> Bool = { _, _ in true }
            let method = try XCTUnwrap(class_getInstanceMethod(NSView.self, selector))
            class_addMethod(made, selector, imp_implementationWithBlock(yes), method_getTypeEncoding(method))
            objc_registerClassPair(made)
            subclass = made
        }
        _ = object_setClass(view, try XCTUnwrap(subclass))
    }

    /// The middle of `view` in window coordinates, checked to be what a click there would hit.
    private func clickPoint(_ view: NSView, in rig: ArchiveRig,
                            file: StaticString = #filePath, line: UInt = #line) throws -> NSPoint {
        let point = view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil)
        let hit = try acceptFirstMouse(at: point, in: rig, file: file, line: line)
        XCTAssertTrue(hit.isDescendant(of: view), "a click there hits \(hit)", file: file, line: line)
        return point
    }

    /// Lets the view a mouse-down at `point` would hit take it in this never-activated process.
    @discardableResult
    private func acceptFirstMouse(at point: NSPoint, in rig: ArchiveRig,
                                  file: StaticString = #filePath, line: UInt = #line) throws -> NSView {
        let content = try XCTUnwrap(rig.window.contentView, file: file, line: line)
        let hit = try XCTUnwrap(content.hitTest(content.superview?.convert(point, from: nil) ?? point),
                                "nothing at \(point)", file: file, line: line)
        try acceptFirstMouse(hit)
        return hit
    }

    // MARK: As app-control

    /// Everything one request does, as `AppControlServer.serve` runs it.
    private func asAppControl(_ body: () throws -> Void) rethrows {
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        try body()
    }

    /// Runs a mouse gesture; if it parks in a tracking loop, a background timer posts mouse-ups to release
    /// it and the test fails instead of hanging.
    private func guarded(_ window: NSWindow, at point: NSPoint,
                         file: StaticString = #filePath, line: UInt = #line, _ body: () throws -> Void) rethrows {
        let releases = (0..<40).map { i in
            NSEvent.mouseEvent(with: .leftMouseUp, location: point, modifierFlags: [],
                               timestamp: ProcessInfo.processInfo.systemUptime,
                               windowNumber: window.windowNumber, context: nil,
                               eventNumber: 900_000 + i, clickCount: 1, pressure: 0)!
        }
        let timer = DispatchSource.makeTimerSource(queue: .global())
        let lock = NSLock()
        var next = 0
        timer.schedule(deadline: .now() + 3, repeating: 0.25)
        timer.setEventHandler {
            lock.lock(); defer { lock.unlock() }
            guard next < releases.count else { return }
            NSApp.postEvent(releases[next], atStart: false)
            next += 1
        }
        timer.resume()
        defer {
            timer.cancel()
            lock.lock(); defer { lock.unlock() }
            XCTAssertEqual(next, 0, "the gesture parked until the watchdog released it", file: file, line: line)
        }
        try body()
    }

    /// `AppControlServer.click`: the synthesised click, then a short run of the run loop.
    private func click(_ window: NSWindow, at point: NSPoint,
                       file: StaticString = #filePath, line: UInt = #line) throws {
        try guarded(window, at: point, file: file, line: line) {
            try AppControlMouse.click(in: window, at: point)
            RunLoop.current.run(until: Date().addingTimeInterval(0.1))
        }
    }

    /// A key down and up as `AppControlServer.key` builds them; `stamped: false` is the same pair as a
    /// person's keyboard would send it.
    private func sendKey(_ chars: String, keyCode: UInt16, modifiers: NSEvent.ModifierFlags,
                         to window: NSWindow, stamped: Bool) throws {
        for type in [NSEvent.EventType.keyDown, .keyUp] {
            let raw = try XCTUnwrap(NSEvent.keyEvent(with: type, location: .zero, modifierFlags: modifiers,
                                                     timestamp: ProcessInfo.processInfo.systemUptime,
                                                     windowNumber: window.windowNumber, context: nil,
                                                     characters: chars,
                                                     charactersIgnoringModifiers: chars.lowercased(),
                                                     isARepeat: false, keyCode: keyCode))
            let event = stamped ? SyntheticInputGate.stamped(raw) : raw
            XCTAssertEqual(SyntheticInputGate.isSynthetic(event), stamped, "harness: the marker")
            NSApp.sendEvent(event)
        }
    }

    /// An ordinary archive by a person, leaving the Undo toast up.
    private func archiveAsAPerson(_ rig: ArchiveRig) throws {
        rig.surface.requestArchive(messageId: "m-0", origin: .keyboard,
                                   event: GestureFixtures.key(in: rig.window),
                                   control: try require("fred.inbox.table", in: rig))
        settle(rig)
        XCTAssertEqual(rig.sent.archives, ["m-0"], "precondition: the archive that raises the toast")
        _ = try require("fred.undo.toast", in: rig, as: NSView.self)
    }

    // MARK: Keys

    func testControlCommandAFromAppControlSendsNoArchiveAndTheSameKeyFromAPersonSendsOne() throws {
        let rig = try makeArchiveRig()
        rig.surface.selectInboxRow(0)
        XCTAssertTrue(rig.window.makeFirstResponder(try require("fred.inbox.table", in: rig)))

        try asAppControl {
            try sendKey("a", keyCode: 0, modifiers: [.control, .command], to: rig.window, stamped: true)
        }
        settle(rig)
        XCTAssertEqual(rig.sent.archives, [])

        try sendKey("a", keyCode: 0, modifiers: [.control, .command], to: rig.window, stamped: false)
        settle(rig)
        XCTAssertEqual(rig.sent.archives, ["m-0"])
    }

    func testCommandZFromAppControlSendsNoUndoAndTheSameKeyFromAPersonSendsOne() throws {
        let rig = try makeArchiveRig()
        try archiveAsAPerson(rig)

        try asAppControl {
            try sendKey("z", keyCode: 6, modifiers: .command, to: rig.window, stamped: true)
        }
        settle(rig)
        XCTAssertEqual(rig.sent.undos, [])

        try sendKey("z", keyCode: 6, modifiers: .command, to: rig.window, stamped: false)
        settle(rig)
        XCTAssertEqual(rig.sent.undos, ["m-0"])
    }

    // MARK: Clicks and drags

    func testAClickOnTheDetailsArchiveButtonFromAppControlSendsNoArchiveAndAPersonsSendsOne() throws {
        let rig = try makeArchiveRig()
        rig.surface.selectInboxRow(0)
        settle(rig)
        let button: NSButton = try require("fred.detail.archive", in: rig)
        XCTAssertTrue(button.isEnabled)
        let point = try clickPoint(button, in: rig)

        try asAppControl { try click(rig.window, at: point) }
        settle(rig)
        XCTAssertEqual(rig.sent.archives, [])

        try click(rig.window, at: point)
        settle(rig)
        XCTAssertEqual(rig.sent.archives, ["m-0"])
    }

    func testAClickOnUndoFromAppControlSendsNoUndoAndAPersonsSendsOne() throws {
        let rig = try makeArchiveRig()
        try archiveAsAPerson(rig)
        let point = try clickPoint(try require("fred.undo.toast.button", in: rig, as: NSButton.self), in: rig)

        try asAppControl { try click(rig.window, at: point) }
        settle(rig)
        XCTAssertEqual(rig.sent.undos, [])

        try click(rig.window, at: point)
        settle(rig)
        XCTAssertEqual(rig.sent.undos, ["m-0"])
    }

    func testALeftDragAcrossAnInboxRowFromAppControlSendsNothing() throws {
        for (start, end) in [(0.9, 0.05), (0.05, 0.9)] {
            let rig = try makeArchiveRig()
            let table: NSTableView = try require("fred.inbox.table", in: rig)
            let row = table.rect(ofRow: 0)
            let from = table.convert(NSPoint(x: row.minX + row.width * start, y: row.midY), to: nil)
            let to = table.convert(NSPoint(x: row.minX + row.width * end, y: row.midY), to: nil)
            try acceptFirstMouse(at: from, in: rig)
            table.deselectAll(nil)
            XCTAssertEqual(table.selectedRow, -1, "harness: nothing selected before the drag")

            try asAppControl {
                try guarded(rig.window, at: to) {
                    try AppControlMouse.drag(in: rig.window, from: from, to: to)
                    RunLoop.current.run(until: Date().addingTimeInterval(0.1))
                }
            }
            settle(rig)

            XCTAssertEqual(table.selectedRow, 0, "harness: the drag reached the row")
            XCTAssertEqual(rig.sent.archives, [], "drag from \(start) to \(end)")
            XCTAssertEqual(rig.sent.undos, [], "drag from \(start) to \(end)")
        }
    }

    // MARK: The revealed swipe action

    // AppKit gives no way to reveal a row action off screen, so these take the action from the table's
    // delegate, as `FredSurfaceViewTests` does, and run its handler.

    private func swipeArchiveHandler(_ rig: ArchiveRig) throws -> () -> Void {
        let table: FredTable = try require("fred.inbox.table", in: rig)
        let actions = table.delegate?.tableView?(table, rowActionsForRow: 0, edge: .trailing) ?? []
        let action = try XCTUnwrap(actions.first, "no swipe action")
        XCTAssertEqual(action.title, "Archive")
        table.rowActionsVisibleOverride = true
        typealias Handler = @convention(block) (NSTableViewRowAction, Int) -> Void
        let block = try XCTUnwrap(action.value(forKey: "handler")) as AnyObject
        let handler = unsafeBitCast(block, to: Handler.self)
        return { handler(action, 0) }
    }

    /// An app-control click on the Inbox row, its request over before this returns.
    private func appControlClickOnTheRow(_ rig: ArchiveRig) throws {
        let table: NSTableView = try require("fred.inbox.table", in: rig)
        let row = table.rect(ofRow: 0)
        let point = table.convert(NSPoint(x: row.midX, y: row.midY), to: nil)
        try acceptFirstMouse(at: point, in: rig)
        table.deselectAll(nil)
        XCTAssertEqual(table.selectedRow, -1, "harness: nothing selected before the click")
        try asAppControl { try click(rig.window, at: point) }
        XCTAssertEqual(table.selectedRow, 0, "harness: the click reached the row")
    }

    /// Runs `body` on the next main run-loop turn and waits for it.
    private func onTheNextTurn(_ body: @escaping () -> Void) {
        var ran = false
        DispatchQueue.main.async { body(); ran = true }
        let deadline = Date().addingTimeInterval(5)
        while !ran && Date() < deadline { RunLoop.main.run(mode: .default, before: Date().addingTimeInterval(0.01)) }
        XCTAssertTrue(ran, "the next turn never came")
    }

    func testTheSwipeActionChosenDuringAnAppControlRequestSendsNoArchive() throws {
        let rig = try makeArchiveRig()
        let choose = try swipeArchiveHandler(rig)

        asAppControl { choose() }
        settle(rig)

        XCTAssertEqual(rig.sent.archives, [])
    }

    // MARK: Actions that run on a later turn than the click

    // An app-control click carries no marker, and a turn later the depth is zero while its mouse-up is
    // still the current event. The record of the gesture (its event number and timestamp) is what still
    // tells it from a person's mouse-up.

    func testTheSwipeActionRunningATurnAfterAnAppControlClickSendsNoArchive() throws {
        let rig = try makeArchiveRig()
        let choose = try swipeArchiveHandler(rig)
        try appControlClickOnTheRow(rig)

        onTheNextTurn(choose)
        settle(rig)

        XCTAssertEqual(rig.sent.archives, [])
    }

    func testUndoRunningATurnAfterAnAppControlClickSendsNoUndo() throws {
        let rig = try makeArchiveRig()
        try archiveAsAPerson(rig)
        let toast: FredUndoToastView = try require("fred.undo.toast", in: rig)
        let undo = try XCTUnwrap(toast.onUndo)
        // The row has left only the store's books, not this model, so it is still there to click.
        try appControlClickOnTheRow(rig)

        onTheNextTurn(undo)
        settle(rig)

        XCTAssertEqual(rig.sent.undos, [])
    }

    // MARK: The server still does what these tests copy

    func testAppControlServerStillBracketsEveryRequestAndStampsItsKeys() throws {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Nostromo/AppControl/AppControlServer.swift")
        let source = try String(contentsOf: url, encoding: .utf8)

        func body(of declaration: String) throws -> Substring {
            let start = try XCTUnwrap(source.range(of: declaration), "\(declaration) not found")
            let rest = source[start.upperBound...]
            return rest[..<(rest.range(of: "\n    }\n")?.lowerBound ?? rest.endIndex)]
        }

        let serve = try body(of: "private func serve(")
        let begin = try XCTUnwrap(serve.range(of: "SyntheticInputGate.begin()"), "serve must call begin()")
        let end = try XCTUnwrap(serve.range(of: "defer { SyntheticInputGate.end() }"), "serve must defer end()")
        let handle = try XCTUnwrap(serve.range(of: "self.handle(line)"), "serve must call handle")
        XCTAssertLessThan(begin.lowerBound, end.lowerBound)
        XCTAssertLessThan(end.lowerBound, handle.lowerBound, "handle runs inside the bracket")
        XCTAssertEqual(source.components(separatedBy: "handle(line").count - 1, 1, "handle has no other caller")

        let key = try body(of: "private func key(")
        XCTAssertTrue(key.contains(".map(SyntheticInputGate.stamped)"), "key must stamp its events")
        XCTAssertTrue(key.contains("NSApp.sendEvent(e)"), "key must send the stamped events")
        XCTAssertTrue(try body(of: "private func click(").contains("AppControlMouse.click("))
        XCTAssertTrue(try body(of: "private func drag(").contains("AppControlMouse.drag("))
    }
}

// MARK: - App-control's mouse gestures are remembered after the request

/// Keeps the mouse events that reach it. Takes a first mouse (see `acceptFirstMouse`).
private final class EventLogView: NSView {
    var received: [NSEvent] = []
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func mouseDown(with event: NSEvent) { received.append(event) }
    override func mouseDragged(with event: NSEvent) { received.append(event) }
    override func mouseUp(with event: NSEvent) { received.append(event) }
}

/// The record lasts `SynthesisedGestures.retention` and is process-wide, so the tests here that build their
/// own mouse events use numbers app-control hands out to no one (below 0x4000), unless reusing one is the point.
@MainActor
extension SyntheticInputGateTests {

    // MARK: Harness

    private func makeKeyWindow() -> NSWindow {
        _ = NSApplication.shared
        XCTAssertFalse(SyntheticInputGate.allowsSynthetic, "this process must judge like the user's app")
        let window = OffscreenKeyWindow(contentRect: NSRect(x: 0, y: 0, width: 400, height: 240),
                                        styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.animationBehavior = .none
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window.orderFrontRegardless()
        window.makeKey()
        RunLoop.current.run(until: Date().addingTimeInterval(0.1))
        addTeardownBlock { @MainActor in window.close() }
        return window
    }

    private func makeEventLogWindow() -> (window: NSWindow, view: EventLogView, centre: NSPoint) {
        let window = makeKeyWindow()
        let view = EventLogView(frame: NSRect(x: 50, y: 50, width: 200, height: 100))
        window.contentView!.addSubview(view)
        return (window, view, view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil))
    }

    private func mouseEvent(_ type: NSEvent.EventType, in window: NSWindow, at point: NSPoint = NSPoint(x: 30, y: 30),
                            number: Int, timestamp: TimeInterval) throws -> NSEvent {
        try XCTUnwrap(NSEvent.mouseEvent(with: type, location: point, modifierFlags: [], timestamp: timestamp,
                                         windowNumber: window.windowNumber, context: nil, eventNumber: number,
                                         clickCount: 1, pressure: type == .leftMouseUp ? 0 : 1))
    }

    /// `event`, checked to be a left-mouse event of `type` that `AppControlMouse` made for `window`.
    @discardableResult
    private func requireAppControlEvent(_ current: NSEvent?, _ type: NSEvent.EventType, in window: NSWindow,
                                        file: StaticString = #filePath, line: UInt = #line) throws -> NSEvent {
        // The type first: AppKit raises when `eventNumber` is read on an event that has none.
        let event = try XCTUnwrap(current?.type == type ? current : nil,
                                  "not a type \(type.rawValue) event: \(String(describing: current))",
                                  file: file, line: line)
        XCTAssertEqual(event.windowNumber, window.windowNumber, file: file, line: line)
        XCTAssertTrue((0x4000...0x7FFF).contains(event.eventNumber),
                      "not one of app-control's event numbers: \(event.eventNumber)", file: file, line: line)
        return event
    }

    /// One app-control click on a plain view, its request over; `up` is the mouse-up it delivered.
    private func appControlClickOnAPlainView() throws -> (window: NSWindow, view: EventLogView, up: NSEvent) {
        let (window, view, centre) = makeEventLogWindow()
        try asAppControl {
            try guarded(window, at: centre) { try AppControlMouse.click(in: window, at: centre) }
        }
        XCTAssertEqual(view.received.map(\.type), [.leftMouseDown, .leftMouseUp], "harness: the click arrived")
        let up = try requireAppControlEvent(NSApp.currentEvent, .leftMouseUp, in: window)
        return (window, view, up)
    }

    /// `permit` on the next run-loop turn, asked about the app-control mouse-up that is still current.
    private func verdictOnTheNextTurn(for view: NSView, in window: NSWindow) -> HumanGestureVerdict? {
        var verdict: HumanGestureVerdict?
        onTheNextTurn {
            XCTAssertEqual(SyntheticInputGate.depth, 0, "precondition: the request is over")
            // `do`/`catch`, not `XCTAssertNoThrow(try …)`: a `try` in there makes this closure a throwing one.
            do { try self.requireAppControlEvent(NSApp.currentEvent, .leftMouseUp, in: window) }
            catch { XCTFail("precondition: \(error)") }
            verdict = HumanGesture.permit(NSApp.currentEvent, control: view)
        }
        return verdict
    }

    private func assertPermitted(_ verdict: HumanGestureVerdict?, _ message: String,
                                 file: StaticString = #filePath, line: UInt = #line) {
        guard let verdict, case .human = verdict else {
            return XCTFail("\(message): \(String(describing: verdict))", file: file, line: line)
        }
    }

    // MARK: After the request

    func testAnAppControlClickIsStillRefusedOnTheTurnAfterItsRequest() throws {
        let click = try appControlClickOnAPlainView()

        XCTAssertEqual(verdictOnTheNextTurn(for: click.view, in: click.window), .refused(reason: .appControl))
        for event in click.view.received {
            XCTAssertTrue(SyntheticInputGate.isSynthetic(event), "event type \(event.type.rawValue)")
        }
    }

    func testAnAppControlDragIsStillRefusedOnTheTurnAfterItsRequest() throws {
        let (window, view, _) = makeEventLogWindow()
        let from = view.convert(NSPoint(x: 10, y: 10), to: nil)
        let to = view.convert(NSPoint(x: 150, y: 80), to: nil)
        try asAppControl {
            try guarded(window, at: to) { try AppControlMouse.drag(in: window, from: from, to: to) }
        }
        XCTAssertEqual(view.received.first?.type, .leftMouseDown, "harness: the drag arrived")
        XCTAssertEqual(view.received.last?.type, .leftMouseUp, "harness: the drag ended")
        XCTAssertTrue(view.received.contains { $0.type == .leftMouseDragged }, "harness: it dragged")

        XCTAssertEqual(verdictOnTheNextTurn(for: view, in: window), .refused(reason: .appControl))
        for event in view.received {
            XCTAssertTrue(SyntheticInputGate.isSynthetic(event),
                          "event type \(event.type.rawValue) at \(event.timestamp)")
        }
    }

    func testBothClicksOfAnAppControlDoubleClickAreStillRecognisedAfterItsRequest() throws {
        let (window, view, centre) = makeEventLogWindow()
        try asAppControl {
            try guarded(window, at: centre) { try AppControlMouse.click(in: window, at: centre, count: 2) }
        }
        XCTAssertEqual(view.received.map(\.type), [.leftMouseDown, .leftMouseUp, .leftMouseDown, .leftMouseUp],
                       "harness: both clicks arrived")

        for (index, event) in view.received.enumerated() {
            XCTAssertTrue(SyntheticInputGate.isSynthetic(event), "event #\(index)")
        }
    }

    // MARK: A person, straight afterwards

    func testAPersonsClickStraightAfterAnAppControlClickIsPermitted() throws {
        let window = makeKeyWindow()
        let recorder = Recorder()
        let button = FirstMouseButton(title: "Go", target: recorder, action: #selector(Recorder.fire(_:)))
        button.frame = NSRect(x: 50, y: 50, width: 120, height: 32)
        window.contentView!.addSubview(button)
        let point = button.convert(NSPoint(x: button.bounds.midX, y: button.bounds.midY), to: nil)

        try asAppControl {
            try guarded(window, at: point) { try AppControlMouse.click(in: window, at: point) }
        }
        XCTAssertEqual(recorder.verdicts, [.refused(reason: .appControl)], "precondition: app-control's own click")

        // No wait, and not through `AppControlMouse`: the events the window server would hand over.
        let now = ProcessInfo.processInfo.systemUptime
        let down = try mouseEvent(.leftMouseDown, in: window, at: point, number: 101, timestamp: now)
        let up = try mouseEvent(.leftMouseUp, in: window, at: point, number: 101, timestamp: now)
        guarded(window, at: point) {
            NSApp.postEvent(up, atStart: false)
            window.sendEvent(down)
        }

        XCTAssertEqual(recorder.events.count, 2, "harness: the person's click fired the action")
        guard recorder.events.count == 2, let current = recorder.events[1], current.type == .leftMouseUp else {
            return XCTFail("the action did not see the person's mouse-up as the current event")
        }
        XCTAssertEqual(current.eventNumber, 101, "harness: the person's mouse-up")
        assertPermitted(recorder.verdicts.last, "a person's click right after app-control's")
    }

    func testAnEventSharingOnlyTheNumberOrOnlyTheTimeOfAnAppControlGestureIsAPersons() throws {
        let click = try appControlClickOnAPlainView()
        XCTAssertEqual(HumanGesture.permit(click.up, control: click.view), .refused(reason: .appControl),
                       "precondition: the gesture itself is recognised")
        RunLoop.current.run(until: Date().addingTimeInterval(0.1))

        let sameNumberLater = try mouseEvent(.leftMouseUp, in: click.window, number: click.up.eventNumber,
                                             timestamp: ProcessInfo.processInfo.systemUptime)
        XCTAssertGreaterThan(sameNumberLater.timestamp, click.up.timestamp + SynthesisedGestures.tolerance,
                             "precondition: later than the gesture")
        assertPermitted(HumanGesture.permit(sameNumberLater, control: click.view), "same number, later time")

        let sameTimeOtherNumber = try mouseEvent(.leftMouseUp, in: click.window, number: 101,
                                                 timestamp: click.up.timestamp)
        assertPermitted(HumanGesture.permit(sameTimeOtherNumber, control: click.view), "same time, other number")
    }

    func testAKeyPressIsJudgedAsAPersonsWhileAnAppControlGestureIsRemembered() throws {
        let click = try appControlClickOnAPlainView()
        XCTAssertTrue(SyntheticInputGate.isSynthetic(click.up), "precondition: a gesture is remembered")

        // These have no event number: asking one for it raises and takes the process down.
        let events = [GestureFixtures.key(in: click.window, timestamp: click.up.timestamp),
                      GestureFixtures.key(.keyUp, in: click.window, timestamp: click.up.timestamp),
                      GestureFixtures.key(.flagsChanged, in: click.window, timestamp: click.up.timestamp),
                      GestureFixtures.other(in: click.window)]
        for event in events {
            XCTAssertFalse(SyntheticInputGate.isSynthetic(event), "event type \(event.type.rawValue)")
        }
        assertPermitted(HumanGesture.permit(GestureFixtures.key(in: click.window), control: click.view),
                        "a key press after an app-control click")
    }

    func testAGestureMadeOutsideARequestStaysAPersons() throws {
        let (window, view, centre) = makeEventLogWindow()

        try guarded(window, at: centre) { try AppControlMouse.click(in: window, at: centre) }

        XCTAssertEqual(view.received.map(\.type), [.leftMouseDown, .leftMouseUp], "harness: the click arrived")
        try requireAppControlEvent(NSApp.currentEvent, .leftMouseUp, in: window)
        assertPermitted(verdictOnTheNextTurn(for: view, in: window), "a click no request made")
        for event in view.received {
            XCTAssertFalse(SyntheticInputGate.isSynthetic(event), "event type \(event.type.rawValue)")
        }
    }

    func testTheGateRemembersOnlyLeftMouseEventsOfGesturesRecordedDuringARequest() throws {
        let window = makeKeyWindow()
        let t = ProcessInfo.processInfo.systemUptime

        SyntheticInputGate.recordMouseGesture(number: 0x2C01, span: t...(t + 0.001))
        XCTAssertFalse(SyntheticInputGate.isSynthetic(
            try mouseEvent(.leftMouseUp, in: window, number: 0x2C01, timestamp: t)), "recorded outside a request")

        asAppControl { SyntheticInputGate.recordMouseGesture(number: 0x2C02, span: t...(t + 0.001)) }
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp, .leftMouseDragged] {
            XCTAssertTrue(SyntheticInputGate.isSynthetic(
                try mouseEvent(type, in: window, number: 0x2C02, timestamp: t)), "event type \(type.rawValue)")
        }
        XCTAssertFalse(SyntheticInputGate.isSynthetic(
            try mouseEvent(.rightMouseUp, in: window, number: 0x2C02, timestamp: t)), "not a left-button event")
    }

    // MARK: What is remembered, and for how long

    func testAGestureIsRememberedForAsLongAsOneOfItsEventsCouldStillBeAccepted() {
        var gestures = SynthesisedGestures()
        gestures.record(number: 0x4000, span: 100.0...100.009, now: 100.0)

        XCTAssertTrue(gestures.contains(number: 0x4000, timestamp: 100.0, now: 101.009), "1 s after the gesture")
        XCTAssertTrue(gestures.contains(number: 0x4000, timestamp: 100.009,
                                        now: 100.009 + SynthesisedGestures.retention - 0.01))
        XCTAssertFalse(gestures.contains(number: 0x4000, timestamp: 100.009,
                                         now: 100.009 + SynthesisedGestures.retention + 0.01))
        XCTAssertGreaterThanOrEqual(SynthesisedGestures.retention,
                                    HumanGesture.maxEventAge + HumanGesture.maxFutureSkew)
    }

    func testAGestureStampedAheadOfTheClockIsNotExpired() {
        var gestures = SynthesisedGestures()
        gestures.record(number: 0x4000, span: 100.2...100.4, now: 100.0)

        XCTAssertTrue(gestures.contains(number: 0x4000, timestamp: 100.3, now: 100.0))
    }

    func testOnlyTheGesturesOwnNumberAndTimesMatchWithinTheTolerance() {
        XCTAssertEqual(SynthesisedGestures.tolerance, 0.001)
        var gestures = SynthesisedGestures()
        XCTAssertFalse(gestures.contains(number: 0x4000, timestamp: 100.0, now: 100.0), "nothing recorded yet")
        gestures.record(number: 0x4000, span: 100.0...100.009, now: 100.0)

        let inside: [TimeInterval] = [99.9995, 100.0, 100.005, 100.009, 100.0095]
        for time in inside {
            XCTAssertTrue(gestures.contains(number: 0x4000, timestamp: time, now: 100.01), "at \(time)")
        }
        let outside: [TimeInterval] = [99.998, 100.011, 100.5, 99.0]
        for time in outside {
            XCTAssertFalse(gestures.contains(number: 0x4000, timestamp: time, now: 100.01), "at \(time)")
        }
        XCTAssertFalse(gestures.contains(number: 0x4001, timestamp: 100.005, now: 100.01), "another number")
    }

    func testTheNextRecordedGestureRemovesTheExpiredOnes() {
        var gestures = SynthesisedGestures()
        gestures.record(number: 0x4000, span: 100.0...100.001, now: 100.0)
        XCTAssertTrue(gestures.contains(number: 0x4000, timestamp: 100.0, now: 100.0), "precondition")

        gestures.record(number: 0x4001, span: 200.0...200.001, now: 200.0)

        // Asked as of its own time again, so only removal can make this false.
        XCTAssertFalse(gestures.contains(number: 0x4000, timestamp: 100.0, now: 100.0))
        XCTAssertTrue(gestures.contains(number: 0x4001, timestamp: 200.0, now: 200.0))
    }

    func testManyLaterGesturesNeverEvictOneThatHasNotExpired() {
        var gestures = SynthesisedGestures()
        gestures.record(number: 0x4000, span: 100.0...100.001, now: 100.0)

        for i in 1...2000 {
            let t = 100.0 + Double(i) * 0.0005   // the last is 1 s on
            gestures.record(number: 0x4000 + i, span: t...(t + 0.0001), now: t)
        }

        XCTAssertTrue(gestures.contains(number: 0x4000, timestamp: 100.0, now: 101.0))
    }

    // MARK: Only the server synthesises mouse gestures

    func testNothingInTheAppButAppControlServerSynthesisesAMouseGesture() throws {
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Nostromo")
        let files = try XCTUnwrap(FileManager.default.enumerator(at: root, includingPropertiesForKeys: nil))
        var scanned = 0
        var clickCallers: [String] = []
        var dragCallers: [String] = []
        for case let url as URL in files where url.pathExtension == "swift" {
            let source = try String(contentsOf: url, encoding: .utf8)
            scanned += 1
            if source.contains("AppControlMouse.click(") { clickCallers.append(url.lastPathComponent) }
            if source.contains("AppControlMouse.drag(") { dragCallers.append(url.lastPathComponent) }
        }

        XCTAssertGreaterThan(scanned, 50, "harness: the app's sources were not found under \(root.path)")
        XCTAssertEqual(clickCallers, ["AppControlServer.swift"])
        XCTAssertEqual(dragCallers, ["AppControlServer.swift"])
    }
}

// MARK: - App-control cannot grant permission to archive
//
// Granting permission lets Nostromo change the user's mailbox, so only a person may do it. `bin/nostromo-app`
// can click and type inside a sheet, and the daemon sees the result as the verified app's own. These show
// the real consent sheet and count the `fred_archive_consent` frames that reach a fake daemon through a real
// client. The sheet keeps its real gate; nothing here lets synthetic input through. Opening the sheet is not
// covered: it changes nothing.
//
// Not repeated here: `FredSurfaceViewTests.testOnlyAPersonCanGrant` covers a programmatic press and a marked
// event handed straight to the button (neither goes through `AppControlMouse` or the key path).

@MainActor
private struct ConsentRig {
    let window: NSWindow
    let surface: FredSurfaceView
    let sheet: FredArchiveConsentController
    let client: NostromodClient
    let daemon: FakeDaemon
}

@MainActor
extension SyntheticInputGateTests {

    /// Fred's surface in a shown off-screen window with the real consent sheet on it. Granting sends through
    /// a real client, as `AppStore.requestFredArchiveConsent` does.
    private func makeConsentRig() throws -> ConsentRig {
        _ = NSApplication.shared
        XCTAssertFalse(SyntheticInputGate.allowsSynthetic, "this process must judge like the user's app")

        let daemon = FakeDaemon(scripts: [.init(features: nil, operatorNonce: "nonce-consent")])
        try daemon.start()
        let client = NostromodClient(socketPath: daemon.path)
        // The closure also holds the client until the test is over.
        addTeardownBlock {
            _ = client
            daemon.stop()
        }
        client.start()
        XCTAssertTrue(waitForDaemon { client.connected.value }, "harness: the client never connected")

        let surface = FredSurfaceView(
            model: FredSurfaceModel(isConnected: true, archiveCapability: .off),
            archiveConsent: FredArchiveConsentActions(grant: { client.fredArchiveConsent(.enable) },
                                                      turnOff: { client.fredArchiveConsent(.turnOff) }))
        let window = ArchiveRigWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 420),
                                      styleMask: .titled, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.animationBehavior = .none
        window.contentView = surface
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window.orderFrontRegardless()
        window.makeKey()
        addTeardownBlock { @MainActor in
            if let sheet = window.attachedSheet { window.endSheet(sheet) }
            window.close()
        }
        surface.layoutSubtreeIfNeeded()

        surface.presentArchiveConsent()
        // The sheet has no arming delay; this is only for it to finish attaching.
        RunLoop.current.run(until: Date().addingTimeInterval(0.6))
        let sheet = try XCTUnwrap(surface.archiveConsentController, "the sheet should be open")
        XCTAssertTrue(sheet.window.sheetParent === window, "harness: the sheet is on Fred's window")
        XCTAssertFalse(sheet.grantButton.isHiddenOrHasHiddenAncestor, "harness: Grant permission is showing")
        XCTAssertTrue(sheet.grantButton.isEnabled, "harness: Grant permission is enabled")
        return ConsentRig(window: window, surface: surface, sheet: sheet, client: client, daemon: daemon)
    }

    private func waitForDaemon(_ condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(10)
        while !condition() {
            if Date() >= deadline { return false }
            RunLoop.main.run(mode: .default, before: Date().addingTimeInterval(0.01))
        }
        return true
    }

    /// The `action` of every consent frame the daemon has received. Waits for delayed work first, then sends a
    /// probe: a frame written before it arrives before it, so once the probe is in, the count is complete.
    private func consentActionsSent(_ rig: ConsentRig,
                                    file: StaticString = #filePath, line: UInt = #line) -> [String] {
        RunLoop.current.run(until: Date().addingTimeInterval(0.6))
        let probe = "probe-" + UUID().uuidString
        rig.client.decisionAnswer(requestId: probe, choiceId: "deny")
        XCTAssertTrue(waitForDaemon {
            rig.daemon.frames(connection: 0, ofType: "decision_answer")
                .contains { $0.json["request_id"] as? String == probe }
        }, "harness: the daemon never received the probe", file: file, line: line)
        return rig.daemon.frames(connection: 0, ofType: "fred_archive_consent")
            .map { $0.json["action"] as? String ?? "?" }
    }

    /// The middle of Grant permission, checked to be what a click there would hit.
    private func grantPoint(_ rig: ConsentRig) throws -> NSPoint {
        let button = rig.sheet.grantButton
        let content = try XCTUnwrap(rig.sheet.window.contentView)
        let point = button.convert(NSPoint(x: button.bounds.midX, y: button.bounds.midY), to: nil)
        let hit = content.hitTest(content.superview?.convert(point, from: nil) ?? point)
        XCTAssertTrue(hit === button, "a click there hits \(String(describing: hit))")
        try acceptFirstMouse(button)
        return point
    }

    func testAClickOnGrantPermissionFromAppControlSendsNoConsentAndThenAPersonsSendsOne() throws {
        let rig = try makeConsentRig()
        let point = try grantPoint(rig)

        try asAppControl { try click(rig.sheet.window, at: point) }
        XCTAssertEqual(consentActionsSent(rig), [])

        try click(rig.sheet.window, at: point)
        XCTAssertEqual(consentActionsSent(rig), ["enable"], "the same click outside a request is a person's")
    }

    func testReturnFromAppControlSentToTheConsentSheetSendsNoConsent() throws {
        let rig = try makeConsentRig()
        // Focus the button, so the key has the best chance of pressing it.
        XCTAssertTrue(rig.sheet.window.makeFirstResponder(rig.sheet.grantButton))

        try asAppControl {
            try sendKey("\r", keyCode: 36, modifiers: [], to: rig.sheet.window, stamped: true)
        }

        XCTAssertEqual(consentActionsSent(rig), [])
    }
}
