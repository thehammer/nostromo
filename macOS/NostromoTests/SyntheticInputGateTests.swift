import XCTest
import AppKit
import Combine
import NostromoKit

// Behavioural spec for `SyntheticInputGate`: telling input the app-control
// socket synthesised from input a person made.
//
// Two signals, either enough: depth (a request is running right now) and the
// marker every synthesised event carries in its CGEvent source user data.
// The marker has to survive the trip into an `NSEvent` and on to the action of
// a control that the synthesised click reaches: that last hop is pinned here
// against the real `AppControlMouse`.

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
        @objc func fire(_ sender: Any?) {
            events.append(NSApp.currentEvent)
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
    /// request inside `begin()/end()`, as here; that depth is what marks a click.
    /// (Clicks carry no marker: `NSEvent(cgEvent:)` rebuilds a mouse event's
    /// location unreliably, so app-control doesn't stamp them; see
    /// `SyntheticInputGate.stamped`.)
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

    // An app-control click carries no marker, so a turn later the depth is zero and the current event
    // looks like a person's mouse-up. The app must have judged the input when it arrived.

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
