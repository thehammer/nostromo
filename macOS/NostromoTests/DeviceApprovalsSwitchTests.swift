import XCTest
import AppKit

// "Approvals from devices", the Mac side: the one switch in Settings > Devices that lets an accepted phone
// Allow once or Deny a request waiting on this Mac (`device_approvals_v1`). Four things are pinned here.
//
//   1. The wire: `device_approvals_state` as the daemon writes it, and the two verbs the Mac writes, against
//      the goldens in `tests/fixtures/act/` (the Rust tests read the same files).
//   2. The model: the switch always shows what the DAEMON last said (a click never flips it), turning it ON
//      is the permissive direction and needs a person, turning it OFF never does, and an older daemon gets a
//      disabled switch that says why.
//   3. The gate: the same person-only rule as Run Command. A synthetic or app-control event, a stale or
//      missing event (an Accessibility press with VoiceOver off) does nothing and says so.
//   4. The Settings control itself, driven the way AppKit and Accessibility drive a real button, and the
//      words the Device activity table uses for what a device approved or was refused.
//
// Harness notes. The goldens are arrays of frames; each is read as one JSON object, so a fixture path is one
// string literal naming `tests/fixtures/act/`. The model talks to a fake transport that records what would go
// to the daemon; frames go to `handle` the way the client delivers them. A person's click is
// `whileHandling(<mouse event>) { performClick }` (standing in for AppKit's `mouseDown`, which blocks until
// the mouse-up); an Accessibility press is `accessibilityPerformPress()`, after a fresh person's click was made
// genuinely current (the defect the person-only buttons guard against: `NSApp.currentEvent` is a person's).

// MARK: - Goldens

/// Reads one frame (or verb) out of a golden array. Shared with `ApprovalByDeviceTests`.
enum DeviceApprovalsGolden {
    private static var repoRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()   // NostromoTests
            .deletingLastPathComponent()   // macOS
            .deletingLastPathComponent()   // <repo>
    }

    /// The golden at `path` (relative to the repo root) as the array of JSON objects it holds.
    static func objects(at path: String) throws -> [[String: Any]] {
        let data = try Data(contentsOf: repoRoot.appendingPathComponent(path))
        return try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [[String: Any]], path)
    }

    static func raw(_ object: [String: Any]) throws -> Data { try JSONSerialization.data(withJSONObject: object) }

    /// Whether two parsed JSON objects hold the same keys and values.
    static func same(_ a: [String: Any], _ b: [String: Any]) -> Bool { NSDictionary(dictionary: a).isEqual(to: b) }

    static func encoded<T: Encodable>(_ value: T) throws -> [String: Any] {
        let data = try JSONEncoder().encode(value)
        return try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
    }
}

// MARK: - Fake transport

private final class ApprovalsFakeTransport: DeviceAdminTransport {
    enum Call: Equatable {
        case set(request: String, enabled: Bool)
        case get(request: String)
    }
    var calls: [Call] = []
    /// What the approvals verbs report: whether anything was sent.
    var sends = true

    func devicePairStart(requestId: String) {}
    func devicePairCancel(requestId: String, pairingId: String) {}
    func deviceList(requestId: String) {}
    func deviceRevoke(requestId: String, device: String) {}
    func deviceApprovalsSet(requestId: String, enabled: Bool) -> Bool {
        calls.append(.set(request: requestId, enabled: enabled)); return sends
    }
    func deviceApprovalsGet(requestId: String) -> Bool {
        calls.append(.get(request: requestId)); return sends
    }

    struct SetCall: Equatable { let request: String; let enabled: Bool }
    var sets: [SetCall] {
        calls.compactMap { if case .set(let r, let e) = $0 { return SetCall(request: r, enabled: e) } else { return nil } }
    }
    var gets: [String] { calls.compactMap { if case .get(let r) = $0 { return r } else { return nil } } }
}

private let human = HumanGestureVerdict.human(sourcePid: nil, sourceState: nil)
private let notHuman = HumanGestureVerdict.refused(reason: .notAUserEvent)

private func stateFrame(_ enabled: Bool?, error: String? = nil, request: String? = nil) -> ServerMsg {
    .deviceApprovalsState(DeviceApprovalsStateWire(requestId: request, enabled: enabled, error: error))
}

// MARK: - The wire

final class DeviceApprovalsWireTests: XCTestCase {

    private let client = NostromodClient(socketPath: "/dev/null")

    private func decode(_ object: [String: Any]) throws -> ServerMsg {
        client.decode(type_: object["type"] as? String ?? "", json: object, raw: try DeviceApprovalsGolden.raw(object))
    }

    private func stateFrames() throws -> [DeviceApprovalsStateWire] {
        try DeviceApprovalsGolden.objects(at: "tests/fixtures/act/server-device-approvals-state.json").map {
            (object: [String: Any]) throws -> DeviceApprovalsStateWire in
            guard case .deviceApprovalsState(let wire) = try decode(object) else {
                XCTFail("\(object) must decode to .deviceApprovalsState")
                throw NSError(domain: "decode", code: 1)
            }
            return wire
        }
    }

    func testTheStateFrameCarriesTheSwitchAndTheRequestItAnswers() throws {
        let on = try stateFrames()[0]
        XCTAssertEqual(on.requestId, "req-1")
        XCTAssertEqual(on.enabled, true)
        XCTAssertNil(on.error)
    }

    func testAStateFrameThePrimaryPushesOnItsOwnHasNoRequestId() throws {
        let pushed = try stateFrames()[1]
        XCTAssertNil(pushed.requestId)
        XCTAssertEqual(pushed.enabled, false)
    }

    func testARefusedVerbCarriesNoSwitchValueSoItIsUnknownNotOff() throws {
        let refused = try stateFrames()[2]
        XCTAssertEqual(refused.error, "not_operator_app")
        XCTAssertEqual(refused.requestId, "req-2")
        XCTAssertNil(refused.enabled, "an absent `enabled` is unknown, not false")
    }

    func testASaveThatFailedStillSaysWhatTheSwitchIs() throws {
        let failed = try stateFrames()[3]
        XCTAssertEqual(failed.error, "save_failed")
        XCTAssertEqual(failed.enabled, false)
        XCTAssertEqual(failed.requestId, "req-3")
    }

    func testTheSetVerbIsByteForByteWhatTheDaemonsGoldenSays() throws {
        let golden = try DeviceApprovalsGolden.objects(at: "tests/fixtures/act/client-device-approvals-set.json")
        let sent = try DeviceApprovalsGolden.encoded(
            ClientDeviceApprovalsSet(requestId: "req-1", enabled: true, operatorNonce: "nonce-1"))
        XCTAssertTrue(DeviceApprovalsGolden.same(sent, golden[0]), "sent \(sent) but the golden is \(golden[0])")
    }

    func testTheGetVerbIsWhatTheDaemonsGoldenSays() throws {
        let golden = try DeviceApprovalsGolden.objects(at: "tests/fixtures/act/client-device-approvals-set.json")
        let sent = try DeviceApprovalsGolden.encoded(ClientDeviceApprovalsGet(requestId: "req-2"))
        XCTAssertTrue(DeviceApprovalsGolden.same(sent, golden[1]), "sent \(sent) but the golden is \(golden[1])")
    }

    func testTurningTheSwitchOffIsSentAsAnExplicitFalseNeverLeftOut() throws {
        let sent = try DeviceApprovalsGolden.encoded(
            ClientDeviceApprovalsSet(requestId: "req-9", enabled: false, operatorNonce: "nonce-9"))
        XCTAssertEqual(sent["enabled"] as? Bool, false)
        XCTAssertEqual(sent["type"] as? String, "device_approvals_set")
        XCTAssertEqual(sent["operator_nonce"] as? String, "nonce-9")
    }
}

// MARK: - The model

final class DeviceApprovalsModelTests: XCTestCase {

    private var transport = ApprovalsFakeTransport()
    private var model: DeviceAdminModel!
    private var idCounter = 0

    override func setUp() {
        super.setUp()
        transport = ApprovalsFakeTransport()
        idCounter = 0
        model = DeviceAdminModel(transport: transport, makeId: { [unowned self] in
            idCounter += 1
            return "r\(idCounter)"
        }, now: { Date(timeIntervalSince1970: 1_800_000_000) })
    }

    private func connect(approvals: Bool = true) {
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: approvals)
    }

    // MARK: Whether it is offered

    func testConnectingToADaemonThatHasTheFeatureAsksForTheSwitch() {
        connect(approvals: true)
        XCTAssertEqual(transport.gets.count, 1)
        XCTAssertFalse(transport.gets[0].isEmpty)
        XCTAssertTrue(transport.sets.isEmpty, "asking is not changing")
    }

    func testConnectingToAnOlderDaemonAsksNothingAndSaysItNeedsAnUpdate() {
        connect(approvals: false)
        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertEqual(model.approvalsSwitchNote, "Needs an updated Nostromo daemon")
        XCTAssertFalse(model.canSwitchApprovals)
        XCTAssertFalse(model.approvalsSupported)
    }

    func testADaemonWithTheFeatureOffersTheSwitchWithNoNote() {
        connect(approvals: true)
        XCTAssertNil(model.approvalsSwitchNote)
        XCTAssertTrue(model.canSwitchApprovals)
        XCTAssertTrue(model.approvalsSupported)
    }

    func testWithNoConnectionTheSwitchIsUnknownAndSaysNotConnectedNeverBlamingTheDaemon() {
        XCTAssertFalse(model.canSwitchApprovals)
        XCTAssertEqual(model.approvalsSwitchNote, "Not connected to the daemon")
        XCTAssertNotEqual(model.approvalsSwitchNote, "Needs an updated Nostromo daemon",
                          "nobody is connected, so there is no daemon to call out of date")
        XCTAssertNil(model.approvalsFromDevices)
    }

    // MARK: Turning it on

    func testTurningItOnWithAPersonAsksTheDaemonToTurnItOn() {
        connect()
        transport.calls.removeAll()
        model.setApprovalsFromDevices(true, gesture: human)
        XCTAssertEqual(transport.sets.count, 1)
        XCTAssertEqual(transport.sets.first?.enabled, true)
        XCTAssertFalse(transport.sets.first?.request.isEmpty ?? true)
    }

    func testTurningItOnWithoutAPersonSendsNothingAndSaysHowToDoIt() {
        connect()
        transport.calls.removeAll()
        model.setApprovalsFromDevices(true, gesture: notHuman)
        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertEqual(model.approvalsNotice, "Turn this on with a click on this Mac")
    }

    func testEveryKindOfRefusedGestureKeepsTheSwitchFromTurningOn() {
        let reasons: [HumanGestureRefusal] = [.appControl, .accessibilityPress, .notAUserEvent, .staleEvent, .futureEvent]
        for reason in reasons {
            let t = ApprovalsFakeTransport()
            let m = DeviceAdminModel(transport: t, makeId: { "r" }, now: { Date() })
            m.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true)
            t.calls.removeAll()
            m.setApprovalsFromDevices(true, gesture: .refused(reason: reason))
            XCTAssertTrue(t.calls.isEmpty, "\(reason) must send nothing")
            XCTAssertNotEqual(m.approvalsFromDevices, true, "\(reason)")
        }
    }

    func testAPersonsLaterClickClearsTheNoteAboutTheRefusedOne() {
        connect()
        model.setApprovalsFromDevices(true, gesture: notHuman)
        XCTAssertNotNil(model.approvalsNotice)
        model.setApprovalsFromDevices(true, gesture: human)
        XCTAssertNil(model.approvalsNotice)
    }

    func testTurningItOnOnAnOlderDaemonSendsNothing() {
        connect(approvals: false)
        model.setApprovalsFromDevices(true, gesture: human)
        XCTAssertTrue(transport.sets.isEmpty)
        XCTAssertNotEqual(model.approvalsFromDevices, true)
    }

    func testTurningItOnWhileNotConnectedSendsNothing() {
        model.setApprovalsFromDevices(true, gesture: human)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    // MARK: Turning it off

    func testTurningItOffNeedsNoPerson() {
        connect()
        model.handle(stateFrame(true))
        transport.calls.removeAll()
        model.setApprovalsFromDevices(false, gesture: notHuman)
        XCTAssertEqual(transport.sets.count, 1, "off is the safe direction: never gated")
        XCTAssertEqual(transport.sets.first?.enabled, false)
        XCTAssertNil(model.approvalsNotice, "and a refused gesture says nothing about off")
    }

    func testTurningItOffWithAPersonSendsTheSameVerb() {
        connect()
        model.handle(stateFrame(true))
        transport.calls.removeAll()
        model.setApprovalsFromDevices(false, gesture: human)
        XCTAssertEqual(transport.sets.map(\.enabled), [false])
    }

    // MARK: It follows the daemon, never the click

    func testTheSwitchIsUnknownUntilTheDaemonSaysAndAClickDoesNotSettleIt() {
        connect()
        XCTAssertNil(model.approvalsFromDevices)
        model.setApprovalsFromDevices(true, gesture: human)
        XCTAssertNil(model.approvalsFromDevices, "no optimistic flip: it is not on until the daemon says so")
    }

    func testAnOffSwitchStaysOnUntilTheDaemonSaysOff() {
        connect()
        model.handle(stateFrame(true))
        model.setApprovalsFromDevices(false, gesture: human)
        XCTAssertEqual(model.approvalsFromDevices, true)
        model.handle(stateFrame(false))
        XCTAssertEqual(model.approvalsFromDevices, false)
    }

    func testTheDaemonsStateFrameSetsTheSwitchWhicheverWayItSays() {
        connect()
        model.handle(stateFrame(true, request: "r1"))
        XCTAssertEqual(model.approvalsFromDevices, true)
        model.handle(stateFrame(false))
        XCTAssertEqual(model.approvalsFromDevices, false, "a frame pushed with no request id counts too")
    }

    func testARefusedVerbLeavesWhatWasKnownAloneAndSaysItWasNotSaved() {
        connect()
        model.handle(stateFrame(true))
        model.handle(stateFrame(nil, error: "not_operator_app", request: "r2"))
        XCTAssertEqual(model.approvalsFromDevices, true, "absent `enabled` is unknown, not off")
        XCTAssertTrue(model.approvalsNotice?.hasPrefix("Not saved") ?? false, model.approvalsNotice ?? "nil")
    }

    func testARefusedVerbBeforeAnythingWasKnownLeavesItUnknownNotOff() {
        connect()
        model.handle(stateFrame(nil, error: "not_operator_app"))
        XCTAssertNil(model.approvalsFromDevices)
        XCTAssertTrue(model.approvalsNotice?.hasPrefix("Not saved") ?? false)
    }

    func testASaveThatFailedShowsTheSwitchAsItStillIsAndSaysNotSaved() {
        connect()
        model.setApprovalsFromDevices(true, gesture: human)
        model.handle(stateFrame(false, error: "save_failed", request: "r3"))
        XCTAssertEqual(model.approvalsFromDevices, false)
        XCTAssertTrue(model.approvalsNotice?.hasPrefix("Not saved") ?? false, model.approvalsNotice ?? "nil")
    }

    func testAnErrorThisBuildDoesNotKnowIsStillShownAsNotSaved() {
        connect()
        model.handle(stateFrame(false, error: "something_new"))
        XCTAssertTrue(model.approvalsNotice?.hasPrefix("Not saved") ?? false, model.approvalsNotice ?? "nil")
    }

    func testAGoodStateFrameClearsTheNoteOfAFailedSave() {
        connect()
        model.handle(stateFrame(false, error: "save_failed"))
        XCTAssertNotNil(model.approvalsNotice)
        model.handle(stateFrame(true))
        XCTAssertNil(model.approvalsNotice)
        XCTAssertEqual(model.approvalsFromDevices, true)
    }

    func testAVerbTheTransportCouldNotSendIsNotSilentlyForgotten() {
        connect()
        transport.sends = false
        model.setApprovalsFromDevices(true, gesture: human)
        XCTAssertNotNil(model.approvalsNotice, "a click that went nowhere says so")
        XCTAssertNotEqual(model.approvalsFromDevices, true)
    }

    // MARK: The connection

    func testLosingTheConnectionForgetsTheSwitchAndTheNote() {
        connect()
        model.handle(stateFrame(true))
        model.setApprovalsFromDevices(true, gesture: notHuman)
        model.connectionChanged(connected: false, devicesSupported: false)
        XCTAssertNil(model.approvalsFromDevices)
        XCTAssertNil(model.approvalsNotice)
        XCTAssertFalse(model.canSwitchApprovals)
        XCTAssertFalse(model.approvalsSupported)
    }

    func testReconnectingDoesNotKeepTheLastConnectionsAnswer() {
        connect()
        model.handle(stateFrame(true))
        model.connectionChanged(connected: false, devicesSupported: false)
        transport.calls.removeAll()
        connect()
        XCTAssertNil(model.approvalsFromDevices, "unknown until the new connection's daemon says")
        XCTAssertEqual(transport.gets.count, 1, "and it asks again")
    }

    func testReconnectingToADaemonThatLostTheFeatureSaysItNeedsAnUpdate() {
        connect(approvals: true)
        model.connectionChanged(connected: false, devicesSupported: false)
        connect(approvals: false)
        XCTAssertEqual(model.approvalsSwitchNote, "Needs an updated Nostromo daemon")
        XCTAssertFalse(model.canSwitchApprovals)
    }
}

// MARK: - The gate

final class PersonGateTests: MouseQueueTestCase {

    private var window: NSWindow!
    private var control: NSButton!

    override func setUp() {
        super.setUp()
        window = GestureFixtures.offscreenWindow()
        control = GestureFixtures.control(in: window)
    }

    override func tearDown() {
        window.contentView = nil
        window.close()
        window = nil
        super.tearDown()
    }

    private func gate(voiceOver: Bool = false, allowsSynthetic: Bool = false,
                      now: (() -> TimeInterval)? = nil) -> PersonGate {
        var g = PersonGate(voiceOverEnabled: { voiceOver }, allowsSynthetic: { allowsSynthetic })
        if let now { g.now = now }
        return g
    }

    private func isHuman(_ verdict: HumanGestureVerdict) -> Bool {
        if case .human = verdict { return true } else { return false }
    }

    func testAPersonsFreshClickOnTheControlIsAPerson() {
        let event = GestureFixtures.mouse(.leftMouseUp, in: window)
        XCTAssertTrue(isHuman(gate().verdict(event: event, control: control)))
    }

    func testAPersonsFreshKeyPressOnTheControlIsAPerson() {
        let event = GestureFixtures.key(in: window, characters: " ", keyCode: 49)
        XCTAssertTrue(isHuman(gate().verdict(event: event, control: control)))
    }

    func testNoEventWithVoiceOverOffIsNotAPerson() {
        XCTAssertFalse(isHuman(gate(voiceOver: false).verdict(event: nil, control: control)),
                       "an Accessibility press from another process")
    }

    func testNoEventWithVoiceOverOnIsAPerson() {
        XCTAssertTrue(isHuman(gate(voiceOver: true).verdict(event: nil, control: control)))
    }

    func testAnEventAppControlMarkedIsNotAPersonEvenWithVoiceOverOn() throws {
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: window))
        XCTAssertTrue(SyntheticInputGate.isSynthetic(marked), "harness: it is marked")
        XCTAssertFalse(isHuman(gate(voiceOver: true).verdict(event: marked, control: control)))
    }

    func testTheQAInstanceLetsAMarkedEventThrough() throws {
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: window))
        XCTAssertTrue(isHuman(gate(allowsSynthetic: true).verdict(event: marked, control: control)))
    }

    func testAnEventThatIsOldIsNotAPerson() {
        let event = GestureFixtures.mouse(.leftMouseUp, in: window, timestamp: ProcessInfo.processInfo.systemUptime - 10)
        XCTAssertFalse(isHuman(gate().verdict(event: event, control: control)))
    }

    func testTheGateReadsItsOwnClockSoAnEventIsOldByTheClockItIsGiven() {
        let event = GestureFixtures.mouse(.leftMouseUp, in: window)
        let later = gate(now: { event.timestamp + 5 })
        XCTAssertFalse(isHuman(later.verdict(event: event, control: control)))
        let soon = gate(now: { event.timestamp + 0.1 })
        XCTAssertTrue(isHuman(soon.verdict(event: event, control: control)))
    }

    func testAnEventStampedInTheFutureIsNotAPerson() {
        let event = GestureFixtures.mouse(.leftMouseUp, in: window, timestamp: ProcessInfo.processInfo.systemUptime + 60)
        XCTAssertFalse(isHuman(gate().verdict(event: event, control: control)))
    }

    func testAnEventInAnotherWindowIsNotAPerson() {
        let other = GestureFixtures.offscreenWindow()
        defer { other.close() }
        let event = GestureFixtures.mouse(.leftMouseUp, in: other)
        XCTAssertFalse(isHuman(gate().verdict(event: event, control: control)))
    }

    func testAnEventThatIsNotAMouseOrKeyPressIsNotAPerson() {
        XCTAssertFalse(isHuman(gate().verdict(event: GestureFixtures.other(in: window), control: control)))
    }

    func testAnythingWhileAppControlRunsARequestIsNotAPersonEvenAFreshClick() {
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        let event = GestureFixtures.mouse(.leftMouseUp, in: window)
        XCTAssertFalse(isHuman(gate(voiceOver: true).verdict(event: event, control: control)))
        XCTAssertFalse(isHuman(gate(voiceOver: true).verdict(event: nil, control: control)))
    }
}

// MARK: - The Settings switch

final class DevicesSettingsSwitchTests: MouseQueueTestCase {

    private var transport = ApprovalsFakeTransport()
    private var model: DeviceAdminModel!
    private var windows: [NSWindow] = []
    private var idCounter = 0

    override func setUp() {
        super.setUp()
        transport = ApprovalsFakeTransport()
        idCounter = 0
        windows = []
        model = DeviceAdminModel(transport: transport, makeId: { [unowned self] in
            idCounter += 1
            return "r\(idCounter)"
        }, now: { Date(timeIntervalSince1970: 1_800_000_000) })
    }

    override func tearDown() {
        for window in windows {
            window.contentViewController = nil
            window.contentView = nil
            window.close()
        }
        windows = []
        super.tearDown()
    }

    private struct Rig {
        let vc: DeviceApprovalsSettingsSection
        let window: NSWindow
        var button: PersonPressButton { vc.approvalsSwitch }
    }

    private func connect(approvals: Bool = true) {
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: approvals)
        transport.calls.removeAll()
    }

    /// The approvals section hosted in an offscreen window, with VoiceOver and the QA instance answered by the
    /// arguments (the machine's own settings must not matter). `says` is what the daemon has said so far:
    /// off by default (so a click asks to turn it on); nil is the unknown state before its first reply.
    private func makeRig(voiceOver: Bool = false, allowsSynthetic: Bool = false, says: Bool? = false) -> Rig {
        let window = GestureFixtures.offscreenWindow()
        windows.append(window)
        let gate = PersonGate(voiceOverEnabled: { voiceOver }, allowsSynthetic: { allowsSynthetic })
        let vc = DeviceApprovalsSettingsSection(model: model, gate: gate)
        DSS.host(vc, in: window)
        vc.layoutSubtreeIfNeeded()
        let rig = Rig(vc: vc, window: window)
        if let says { daemonSays(rig, stateFrame(says)) } else { vc.render() }
        transport.calls.removeAll()
        return rig
    }

    private func daemonSays(_ rig: Rig, _ message: ServerMsg) {
        model.handle(message)
        rig.vc.render()
    }

    private func makeCurrent(_ event: NSEvent, file: StaticString = #filePath, line: UInt = #line) {
        _ = NSApplication.shared
        NSApp.postEvent(event, atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)
        XCTAssertEqual(NSApp.currentEvent?.type, event.type, "could not make the event current", file: file, line: line)
    }

    /// A person clicks the switch.
    private func personClicks(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        let event = GestureFixtures.mouse(.leftMouseUp, in: rig.window)
        rig.button.whileHandling(event) { rig.button.performClick(nil) }
    }

    /// Another process presses the switch through Accessibility while a person's recent click is still the app's
    /// current event.
    private func pressThroughAccessibility(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: rig.window), file: file, line: line)
        _ = rig.button.accessibilityPerformPress()
    }

    private let refusalLine = "Turn this on with a click on this Mac"

    private func assertTurnedOnNothing(_ rig: Rig, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(transport.sets.isEmpty, "\(what): nothing may be sent (\(transport.calls))", file: file, line: line)
        XCTAssertEqual(rig.button.state, .off, "\(what): the switch is back to what the daemon said", file: file, line: line)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, refusalLine, "\(what): it says how to do it", file: file, line: line)
        XCTAssertFalse(rig.vc.statusLabel.isHidden, "\(what): and shows it", file: file, line: line)
    }

    // MARK: What it shows

    func testItIsACheckboxSwitchNamedApprovalsFromDevices() {
        connect()
        let rig = makeRig()
        XCTAssertEqual(rig.button.title, "Approvals from devices")
        XCTAssertTrue(rig.button.isEnabled)
    }

    func testItIsDrawnMixedUntilTheDaemonHasSaid() {
        connect()
        let rig = makeRig(says: nil)
        XCTAssertTrue(rig.button.allowsMixedState)
        XCTAssertEqual(rig.button.state, .mixed, "unknown is shown as unknown, not as off")
        XCTAssertTrue(rig.button.isEnabled, "and it can be turned off")
    }

    func testAClickFromMixedSendsOffWithNoGestureNeededAndNeverOn() {
        connect()
        let rig = makeRig(voiceOver: false, says: nil)
        pressThroughAccessibility(rig)   // not a person: an off needs none
        XCTAssertEqual(transport.sets.map(\.enabled), [false])
        personClicks(rig)
        XCTAssertEqual(transport.sets.map(\.enabled), [false, false], "a person's click from mixed is still OFF")
        rig.button.performClick(nil)
        XCTAssertFalse(transport.sets.contains { $0.enabled }, "nothing ever asks for ON from unknown")
        XCTAssertEqual(rig.button.state, .mixed, "the button keeps showing what the daemon said")
    }

    func testAMixedSwitchIsOffTheMomentTheDaemonAnswersOff() {
        connect()
        let rig = makeRig(says: nil)
        daemonSays(rig, stateFrame(false))
        XCTAssertEqual(rig.button.state, .off)
        personClicks(rig)
        XCTAssertEqual(transport.sets.map(\.enabled), [true], "from a known off a person's click turns it on")
    }

    func testARefusedReadHasItsOwnPlainLineAndNeverSaysNotSaved() {
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true)
        let readId = transport.gets.first ?? "none"
        XCTAssertEqual(transport.gets.count, 1, "harness: the connection asked once")
        let rig = makeRig(says: nil)
        daemonSays(rig, stateFrame(nil, error: "not_operator_app", request: readId))
        XCTAssertEqual(rig.vc.statusLabel.stringValue, DeviceAdminCopy.approvalsCantRead)
        XCTAssertFalse(rig.vc.statusLabel.stringValue.contains("Not saved"))
        XCTAssertFalse(rig.vc.statusLabel.isHidden)
        XCTAssertEqual(rig.button.state, .mixed, "still unknown")
    }

    func testARefusedWriteStillSaysNotSaved() {
        connect()
        let rig = makeRig()
        personClicks(rig)
        daemonSays(rig, stateFrame(nil, error: "not_operator_app", request: transport.sets[0].request))
        XCTAssertTrue(rig.vc.statusLabel.stringValue.hasPrefix("Not saved"), rig.vc.statusLabel.stringValue)
    }

    func testTheExplanationSaysThisMacOnlyAndNamesWhatOnlyADeviceCanDeny() {
        connect()
        let rig = makeRig()
        let text = rig.vc.explainLabel.stringValue
        XCTAssertTrue(text.contains("this Mac only"), text)
        for named in ["remote and production commands", "changes to Claude or Nostromo settings",
                      "text with hidden characters", "text too long to show in full", "secrets"] {
            XCTAssertTrue(text.contains(named), "\(named): \(text)")
        }
    }

    func testTheSettingsTabShowsTheApprovalsSectionRightBelowSharing() {
        let vc = DevicesSettingsViewController(sharing: DeviceSharingStore(transport: DSSTransport()),
                                               approvals: model, gate: PersonGate())
        _ = vc.view
        XCTAssertEqual(vc.sections.count, 3)
        XCTAssertTrue(vc.sections[0] === vc.sharingSection)
        XCTAssertTrue(vc.sections[1] === vc.approvalsSection)
        XCTAssertTrue(vc.sections[2] === vc.decisionsSection)
    }

    func testItShowsWhateverTheDaemonLastSaid() {
        connect()
        let rig = makeRig()
        daemonSays(rig, stateFrame(true))
        XCTAssertEqual(rig.button.state, .on)
        daemonSays(rig, stateFrame(false))
        XCTAssertEqual(rig.button.state, .off)
    }

    func testItFollowsTheDaemonOnItsOwnWithoutBeingToldToRedraw() {
        connect()
        let rig = makeRig()
        model.handle(stateFrame(true))
        let deadline = Date().addingTimeInterval(2)
        while rig.button.state != .on, Date() < deadline { RunLoop.current.run(until: Date().addingTimeInterval(0.01)) }
        XCTAssertEqual(rig.button.state, .on)
    }

    func testAnOlderDaemonLeavesItDisabledWithTheReasonShown() {
        connect(approvals: false)
        let rig = makeRig()
        XCTAssertFalse(rig.button.isEnabled)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, "Needs an updated Nostromo daemon")
        XCTAssertFalse(rig.vc.statusLabel.isHidden)
    }

    func testClickingItOnAnOlderDaemonSendsNothing() {
        connect(approvals: false)
        let rig = makeRig(voiceOver: true)
        personClicks(rig)
        _ = rig.button.accessibilityPerformPress()
        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertEqual(rig.button.state, .off)
    }

    func testWhileNotConnectedItIsDisabledMixedAndSaysWhy() {
        let rig = makeRig(says: nil)
        XCTAssertFalse(rig.button.isEnabled)
        XCTAssertEqual(rig.button.state, .mixed)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, "Not connected to the daemon")
        XCTAssertFalse(rig.vc.statusLabel.isHidden)
    }

    func testLosingTheConnectionTurnsItOffAndDisablesIt() {
        connect()
        let rig = makeRig()
        daemonSays(rig, stateFrame(true))
        model.connectionChanged(connected: false, devicesSupported: false)
        rig.vc.render()
        XCTAssertFalse(rig.button.isEnabled)
        XCTAssertEqual(rig.button.state, .mixed, "unknown is shown as unknown, never as on")
        XCTAssertEqual(rig.vc.statusLabel.stringValue, "Not connected to the daemon")
    }

    func testASaveThatFailedIsShownBesideTheSwitchWhichStaysWhereTheDaemonSaysItIs() {
        connect()
        let rig = makeRig()
        daemonSays(rig, stateFrame(false, error: "save_failed"))
        XCTAssertEqual(rig.button.state, .off)
        XCTAssertTrue(rig.vc.statusLabel.stringValue.hasPrefix("Not saved"), rig.vc.statusLabel.stringValue)
        XCTAssertFalse(rig.vc.statusLabel.isHidden)
    }

    func testARefusedVerbDoesNotTurnAnOnSwitchOff() {
        connect()
        let rig = makeRig()
        daemonSays(rig, stateFrame(true))
        daemonSays(rig, stateFrame(nil, error: "not_operator_app"))
        XCTAssertEqual(rig.button.state, .on, "absent is unknown, not off")
        XCTAssertTrue(rig.vc.statusLabel.stringValue.hasPrefix("Not saved"), rig.vc.statusLabel.stringValue)
    }

    func testWithNothingToSayTheStatusLineIsEmpty() {
        connect()
        let rig = makeRig()
        XCTAssertTrue(rig.vc.statusLabel.stringValue.isEmpty || rig.vc.statusLabel.isHidden)
    }

    // MARK: A person turns it on

    func testAPersonsClickAsksTheDaemonToTurnItOn() {
        connect()
        let rig = makeRig()
        personClicks(rig)
        XCTAssertEqual(transport.sets.map(\.enabled), [true])
    }

    func testAPersonsKeyPressOnTheSwitchAsksTheDaemonToTurnItOn() {
        connect()
        let rig = makeRig()
        let key = GestureFixtures.key(in: rig.window, characters: " ", keyCode: 49)
        rig.button.whileHandling(key) { rig.button.performClick(nil) }
        XCTAssertEqual(transport.sets.map(\.enabled), [true])
    }

    func testTheSwitchDoesNotShowOnUntilTheDaemonSaysSo() {
        connect()
        let rig = makeRig()
        personClicks(rig)
        XCTAssertEqual(transport.sets.count, 1, "harness: the verb went")
        XCTAssertEqual(rig.button.state, .off, "the daemon has not said yes yet")
        daemonSays(rig, stateFrame(true, request: transport.sets[0].request))
        XCTAssertEqual(rig.button.state, .on)
    }

    func testIfTheDaemonSaysItWasNotSavedTheSwitchNeverShowedOn() {
        connect()
        let rig = makeRig()
        personClicks(rig)
        daemonSays(rig, stateFrame(false, error: "save_failed", request: transport.sets[0].request))
        XCTAssertEqual(rig.button.state, .off)
        XCTAssertTrue(rig.vc.statusLabel.stringValue.hasPrefix("Not saved"))
    }

    func testAnAccessibilityPressWithVoiceOverOnAsksTheDaemonToTurnItOn() {
        connect()
        let rig = makeRig(voiceOver: true)
        pressThroughAccessibility(rig)
        XCTAssertEqual(transport.sets.map(\.enabled), [true])
    }

    func testTheQAInstanceLetsAnAppControlClickTurnItOn() throws {
        connect()
        let rig = makeRig(allowsSynthetic: true)
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
        rig.button.whileHandling(marked) { rig.button.performClick(nil) }
        XCTAssertEqual(transport.sets.map(\.enabled), [true])
    }

    // MARK: Only a person turns it on

    func testAnAccessibilityPressWithVoiceOverOffDoesNotTurnItOnEvenRightAfterAPersonClickedInTheWindow() {
        connect()
        let rig = makeRig(voiceOver: false)
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
        XCTAssertTrue(TerminalInputGuard.allowsControl(event: NSApp.currentEvent, control: rig.button,
                                                       voiceOverEnabled: { false }, allowsSynthetic: { false }),
                      "harness: the event left current looks like a person's gesture on the button")

        _ = rig.button.accessibilityPerformPress()

        assertTurnedOnNothing(rig, "an Accessibility press")
    }

    func testAProgrammaticClickDoesNotTurnItOnEvenWhenAFreshPersonsEventIsCurrent() {
        connect()
        let rig = makeRig(voiceOver: false)
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
        rig.button.performClick(nil)
        assertTurnedOnNothing(rig, "performClick from code")
    }

    func testAProgrammaticClickDoesNotTurnItOnEvenWhenAFreshKeyPressIsCurrent() {
        connect()
        let rig = makeRig(voiceOver: false)
        makeCurrent(GestureFixtures.key(in: rig.window, characters: " ", keyCode: 49))
        rig.button.performClick(nil)
        assertTurnedOnNothing(rig, "performClick from code under a key press")
    }

    func testAnAppControlClickDoesNotTurnItOnEvenWithVoiceOverOn() throws {
        connect()
        let rig = makeRig(voiceOver: true)
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
        XCTAssertTrue(SyntheticInputGate.isSynthetic(marked), "harness: app-control marked it")

        rig.button.whileHandling(marked) { rig.button.performClick(nil) }

        assertTurnedOnNothing(rig, "an app-control click")
    }

    func testAnAppControlKeyPressDoesNotTurnItOnEvenWithVoiceOverOn() {
        connect()
        let rig = makeRig(voiceOver: true)
        let key = SyntheticInputGate.stamped(GestureFixtures.key(in: rig.window, characters: " ", keyCode: 49))
        XCTAssertTrue(SyntheticInputGate.isSynthetic(key), "harness: app-control stamped it")

        rig.button.whileHandling(key) { rig.button.performClick(nil) }

        assertTurnedOnNothing(rig, "an app-control key press")
    }

    func testAnAccessibilityPressWhileAppControlRunsARequestDoesNotTurnItOnEvenWithVoiceOverOn() {
        connect()
        let rig = makeRig(voiceOver: true)
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }

        pressThroughAccessibility(rig)

        assertTurnedOnNothing(rig, "an Accessibility press during an app-control request")
    }

    func testAClickThatLooksHumanWhileAppControlRunsARequestDoesNotTurnItOn() {
        connect()
        let rig = makeRig()
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }

        personClicks(rig)

        assertTurnedOnNothing(rig, "a human-looking click during an app-control request")
    }

    func testAnOldClickDoesNotTurnItOn() {
        connect()
        let rig = makeRig()
        let old = GestureFixtures.mouse(.leftMouseUp, in: rig.window, timestamp: ProcessInfo.processInfo.systemUptime - 10)

        rig.button.whileHandling(old) { rig.button.performClick(nil) }

        assertTurnedOnNothing(rig, "a stale click")
    }

    func testAClickStampedInTheFutureDoesNotTurnItOn() {
        connect()
        let rig = makeRig()
        let future = GestureFixtures.mouse(.leftMouseUp, in: rig.window, timestamp: ProcessInfo.processInfo.systemUptime + 60)

        rig.button.whileHandling(future) { rig.button.performClick(nil) }

        assertTurnedOnNothing(rig, "a click stamped in the future")
    }

    func testARefusedPressDoesNotStopAPersonsNextClickFromWorking() {
        connect()
        let rig = makeRig()
        pressThroughAccessibility(rig)
        XCTAssertTrue(transport.sets.isEmpty, "harness: the press was refused")

        personClicks(rig)

        XCTAssertEqual(transport.sets.map(\.enabled), [true])
        XCTAssertNotEqual(rig.vc.statusLabel.stringValue, refusalLine, "the refusal's line is gone")
    }

    func testTheRefusalLineGoesAwayWhenTheDaemonNextSpeaks() {
        connect()
        let rig = makeRig()
        pressThroughAccessibility(rig)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, refusalLine, "harness")

        personClicks(rig)
        daemonSays(rig, stateFrame(true))

        XCTAssertTrue(rig.vc.statusLabel.stringValue.isEmpty || rig.vc.statusLabel.isHidden)
        XCTAssertEqual(rig.button.state, .on)
    }

    // MARK: Turning it off never asks

    func testAnAccessibilityPressWithVoiceOverOffStillTurnsItOff() {
        connect()
        let rig = makeRig(voiceOver: false)
        daemonSays(rig, stateFrame(true))
        XCTAssertEqual(rig.button.state, .on, "harness")

        pressThroughAccessibility(rig)

        XCTAssertEqual(transport.sets.map(\.enabled), [false], "off is the safe direction")
        XCTAssertNotEqual(rig.vc.statusLabel.stringValue, refusalLine)
    }

    func testAProgrammaticClickStillTurnsItOff() {
        connect()
        let rig = makeRig(voiceOver: false)
        daemonSays(rig, stateFrame(true))
        rig.button.performClick(nil)
        XCTAssertEqual(transport.sets.map(\.enabled), [false])
    }

    func testAnAppControlClickStillTurnsItOff() throws {
        connect()
        let rig = makeRig()
        daemonSays(rig, stateFrame(true))
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: rig.window))

        rig.button.whileHandling(marked) { rig.button.performClick(nil) }

        XCTAssertEqual(transport.sets.map(\.enabled), [false])
    }

    func testTurningItOffDoesNotShowOffUntilTheDaemonSaysSo() {
        connect()
        let rig = makeRig()
        daemonSays(rig, stateFrame(true))

        personClicks(rig)

        XCTAssertEqual(transport.sets.map(\.enabled), [false], "harness: the verb went")
        XCTAssertEqual(rig.button.state, .on, "still on: the daemon has not said it is off")
        daemonSays(rig, stateFrame(false, request: transport.sets[0].request))
        XCTAssertEqual(rig.button.state, .off)
    }
}

// MARK: - What the Device activity table says

final class DeviceApprovalsActivityWordsTests: XCTestCase {

    private func entry(kind: String, result: String? = nil, reason: String? = nil) -> DeviceActivityEntryWire {
        DeviceActivityEntryWire(ts: Date(timeIntervalSince1970: 1_800_000_000), deviceId: "d1", deviceName: "Ada's iPhone",
                                kind: kind, actionId: "a1", result: result, reason: reason)
    }

    func testAnApprovedRequestAndADeniedRequestAreNamedInWords() {
        XCTAssertEqual(DeviceAdminCopy.activityKind("approved_request"), "Approved a request")
        XCTAssertEqual(DeviceAdminCopy.activityKind("denied_request"), "Denied a request")
    }

    func testEachReasonAnApprovalCanBeRefusedForReadsInWords() {
        let expected: [(reason: String, words: String)] = [
            ("approvals_off", "Approvals from devices are turned off on this Mac"),
            ("request_changed", "The request changed before it was answered"),
            ("timed_out", "The answer came too late"),
            ("deny_only", "This kind of request can only be denied from a device"),
            ("not_pending", "The request was no longer waiting"),
        ]
        for (reason, words) in expected {
            XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "refused_action", reason: reason)),
                           "Refused: " + words, reason)
            XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "refused_action", result: "refused", reason: reason)),
                           "Refused: " + words, "\(reason) with a result")
        }
    }
}
