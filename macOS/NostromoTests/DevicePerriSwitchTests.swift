import XCTest
import AppKit

// "Perri from devices", the Mac side: the switch in Settings > Devices that lets an accepted iPhone or iPad start
// Perri's review on this Mac and post her reviews to GitHub as you (`device_perri_v1`). It is the approvals and
// decisions switches' sibling, so the rules are the same and are pinned the same way (see
// DeviceApprovalsSwitchTests and DeviceDecisionsSwitchTests):
//
//   1. The wire: `device_perri_state` and the two verbs. There is no golden yet, so the frames are the shape the
//      daemon's `ServerMsg::DevicePerriState` writes (`request_id`, `enabled` and `error`, each left out when
//      absent; `enabled` is left out on a refusal).
//   2. The model: the switch shows what the DAEMON last said (a click never flips it), ON needs a person, OFF
//      never does, an older daemon or no connection gets a disabled switch that says why, and this switch, the
//      approvals switch and the decisions switch never move each other.
//   3. The Settings control, driven the way AppKit and Accessibility drive a real button, through `PersonGate`.

// MARK: - Fake transport

private final class PerriFakeTransport: DeviceAdminTransport {
    enum Call: Equatable {
        case perriSet(request: String, enabled: Bool)
        case perriGet(request: String)
        case decisionsSet(request: String, enabled: Bool)
        case decisionsGet(request: String)
        case approvalsSet(request: String, enabled: Bool)
        case approvalsGet(request: String)
    }
    var calls: [Call] = []
    /// What the verbs report: whether anything was sent.
    var sends = true
    /// What the transport says when the model is not told whether the daemon has `device_perri_v1` (the way
    /// `AppStore` connects it).
    var advertisesPerri = false
    var advertisesDecisions = false

    func devicePairStart(requestId: String) {}
    func devicePairCancel(requestId: String, pairingId: String) {}
    func deviceList(requestId: String) {}
    func deviceRevoke(requestId: String, device: String) {}
    func deviceApprovalsSet(requestId: String, enabled: Bool) -> Bool {
        calls.append(.approvalsSet(request: requestId, enabled: enabled)); return sends
    }
    func deviceApprovalsGet(requestId: String) -> Bool {
        calls.append(.approvalsGet(request: requestId)); return sends
    }
    func deviceDecisionsSet(requestId: String, enabled: Bool) -> Bool {
        calls.append(.decisionsSet(request: requestId, enabled: enabled)); return sends
    }
    func deviceDecisionsGet(requestId: String) -> Bool {
        calls.append(.decisionsGet(request: requestId)); return sends
    }
    var supportsDeviceDecisions: Bool { advertisesDecisions }
    func devicePerriSet(requestId: String, enabled: Bool) -> Bool {
        calls.append(.perriSet(request: requestId, enabled: enabled)); return sends
    }
    func devicePerriGet(requestId: String) -> Bool {
        calls.append(.perriGet(request: requestId)); return sends
    }
    var supportsDevicePerri: Bool { advertisesPerri }

    var perriSets: [Bool] { calls.compactMap { if case .perriSet(_, let e) = $0 { return e } else { return nil } } }
    var perriSetRequests: [String] { calls.compactMap { if case .perriSet(let r, _) = $0 { return r } else { return nil } } }
    var perriGets: [String] { calls.compactMap { if case .perriGet(let r) = $0 { return r } else { return nil } } }
    var decisionSets: [Bool] { calls.compactMap { if case .decisionsSet(_, let e) = $0 { return e } else { return nil } } }
    var approvalSets: [Bool] { calls.compactMap { if case .approvalsSet(_, let e) = $0 { return e } else { return nil } } }
}

private let perriPerson = HumanGestureVerdict.human(sourcePid: nil, sourceState: nil)
private let perriNotPerson = HumanGestureVerdict.refused(reason: .notAUserEvent)

/// A `device_perri_state` frame as the client delivers it to the model.
private func perriFrame(_ enabled: Bool?, error: String? = nil, request: String? = nil) -> ServerMsg {
    var wire = DeviceApprovalsStateWire(requestId: request, enabled: enabled, error: error)
    wire.forPerri = true
    return .deviceApprovalsState(wire)
}

/// A `device_decisions_state` frame.
private func perriTestDecisionsFrame(_ enabled: Bool?, error: String? = nil, request: String? = nil) -> ServerMsg {
    var wire = DeviceApprovalsStateWire(requestId: request, enabled: enabled, error: error)
    wire.forDecisions = true
    return .deviceApprovalsState(wire)
}

/// A `device_approvals_state` frame.
private func perriTestApprovalsFrame(_ enabled: Bool?, error: String? = nil, request: String? = nil) -> ServerMsg {
    .deviceApprovalsState(DeviceApprovalsStateWire(requestId: request, enabled: enabled, error: error))
}

// MARK: - The wire

final class DevicePerriWireTests: XCTestCase {

    private let client = NostromodClient(socketPath: "/dev/null")

    private func decode(_ object: [String: Any]) throws -> ServerMsg {
        client.decode(type_: object["type"] as? String ?? "", json: object, raw: try DeviceApprovalsGolden.raw(object))
    }

    private func perriState(_ object: [String: Any], file: StaticString = #filePath, line: UInt = #line)
        throws -> DeviceApprovalsStateWire {
        guard case .deviceApprovalsState(let wire) = try decode(object) else {
            XCTFail("\(object) must decode to a state frame", file: file, line: line)
            throw NSError(domain: "decode", code: 1)
        }
        return wire
    }

    func testAPerriStateFrameDecodesAsThePerriSwitchAndNeitherOfTheOthers() throws {
        let wire = try perriState(["type": "device_perri_state", "request_id": "req-1", "enabled": true])
        XCTAssertTrue(wire.forPerri, "it is the Perri switch's frame")
        XCTAssertFalse(wire.forDecisions, "never the decisions switch's")
        XCTAssertEqual(wire.requestId, "req-1")
        XCTAssertEqual(wire.enabled, true)
        XCTAssertNil(wire.error)
    }

    func testAPerriStateFramePushedWithNoRequestHasNoRequestId() throws {
        let wire = try perriState(["type": "device_perri_state", "enabled": false])
        XCTAssertTrue(wire.forPerri)
        XCTAssertNil(wire.requestId)
        XCTAssertEqual(wire.enabled, false)
    }

    func testARefusedPerriVerbCarriesNoSwitchValueSoItIsUnknownNotOff() throws {
        let wire = try perriState(["type": "device_perri_state", "request_id": "req-2", "error": "not_operator_app"])
        XCTAssertTrue(wire.forPerri)
        XCTAssertEqual(wire.error, "not_operator_app")
        XCTAssertNil(wire.enabled, "an absent `enabled` is unknown, not false")
    }

    func testAPerriSaveThatFailedStillSaysWhatTheSwitchIs() throws {
        let wire = try perriState(["type": "device_perri_state", "request_id": "req-3", "enabled": false,
                                   "error": "save_failed"])
        XCTAssertTrue(wire.forPerri)
        XCTAssertEqual(wire.error, "save_failed")
        XCTAssertEqual(wire.enabled, false)
    }

    func testNoDecisionsOrApprovalsStateFrameIsTakenForThePerriSwitch() throws {
        for path in ["tests/fixtures/act/server-device-decisions-state.json",
                     "tests/fixtures/act/server-device-approvals-state.json"] {
            let objects = try DeviceApprovalsGolden.objects(at: path)
            XCTAssertFalse(objects.isEmpty, "harness: \(path) was read")
            for object in objects {
                XCTAssertFalse(try perriState(object).forPerri, "\(path): \(object)")
            }
        }
    }

    func testTheDecisionsFrameStillDecodesAsDecisions() throws {
        let objects = try DeviceApprovalsGolden.objects(at: "tests/fixtures/act/server-device-decisions-state.json")
        for object in objects { XCTAssertTrue(try perriState(object).forDecisions, "\(object)") }
    }

    func testTheSetVerbIsDevicePerriSetWithTheSwitchAndTheNonce() throws {
        let sent = try DeviceApprovalsGolden.encoded(
            ClientDevicePerriSet(requestId: "req-1", enabled: true, operatorNonce: "nonce-1"))
        let expected: [String: Any] = ["type": "device_perri_set", "request_id": "req-1", "enabled": true,
                                       "operator_nonce": "nonce-1"]
        XCTAssertTrue(DeviceApprovalsGolden.same(sent, expected), "sent \(sent)")
    }

    func testTurningTheSwitchOffIsSentAsAnExplicitFalse() throws {
        let sent = try DeviceApprovalsGolden.encoded(
            ClientDevicePerriSet(requestId: "req-9", enabled: false, operatorNonce: "nonce-9"))
        XCTAssertEqual(sent["type"] as? String, "device_perri_set")
        XCTAssertEqual(sent["enabled"] as? Bool, false)
    }

    func testTheGetVerbIsDevicePerriGetWithOnlyItsRequest() throws {
        let sent = try DeviceApprovalsGolden.encoded(ClientDevicePerriGet(requestId: "req-2"))
        let expected: [String: Any] = ["type": "device_perri_get", "request_id": "req-2"]
        XCTAssertTrue(DeviceApprovalsGolden.same(sent, expected), "sent \(sent)")
    }

    func testTheFeatureIsTheOneTheDaemonAdvertises() {
        XCTAssertEqual(NostromodClient.devicePerriFeature, "device_perri_v1")
    }

    func testAClientThatHasHadNoWelcomeDoesNotClaimTheFeatureOrSendTheVerbs() {
        XCTAssertFalse(client.supportsDevicePerri)
        XCTAssertFalse(client.devicePerriSet(requestId: "r1", enabled: true))
        XCTAssertFalse(client.devicePerriGet(requestId: "r2"))
    }
}

// MARK: - The model

final class DevicePerriModelTests: XCTestCase {

    private var transport = PerriFakeTransport()
    private var model: DeviceAdminModel!
    private var idCounter = 0

    override func setUp() {
        super.setUp()
        transport = PerriFakeTransport()
        idCounter = 0
        model = DeviceAdminModel(transport: transport, makeId: { [unowned self] in
            idCounter += 1
            return "r\(idCounter)"
        }, now: { Date(timeIntervalSince1970: 1_800_000_000) })
    }

    private func connect(perri: Bool = true, decisions: Bool = true, approvals: Bool = true) {
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: approvals,
                                decisionsSupported: decisions, perriSupported: perri)
    }

    private let notSaved = "Not saved"

    // MARK: Whether it is offered

    func testConnectingToADaemonThatHasTheFeatureAsksForTheSwitch() {
        connect()
        XCTAssertEqual(transport.perriGets.count, 1)
        XCTAssertFalse(transport.perriGets[0].isEmpty)
        XCTAssertTrue(transport.perriSets.isEmpty, "asking is not changing")
    }

    func testWhenTheConnectionDoesNotSayTheTransportsAdvertisedFeatureDecides() {
        // The way the app connects: `AppStore` does not pass `perriSupported`.
        transport.advertisesPerri = true
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true)
        XCTAssertEqual(transport.perriGets.count, 1)
        XCTAssertTrue(model.canSwitchPerri)
        XCTAssertNil(model.perriSwitchNote)
    }

    func testWhenTheConnectionDoesNotSayAndTheTransportLacksTheFeatureItNeedsAnUpdate() {
        transport.advertisesPerri = false
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true)
        XCTAssertTrue(transport.perriGets.isEmpty)
        XCTAssertFalse(model.canSwitchPerri)
        XCTAssertEqual(model.perriSwitchNote, "Needs an updated Nostromo daemon")
    }

    func testADaemonWithTheFeatureOffersTheSwitchWithNoNote() {
        connect()
        XCTAssertNil(model.perriSwitchNote)
        XCTAssertTrue(model.canSwitchPerri)
        XCTAssertTrue(model.perriSupported)
    }

    func testAnOlderDaemonGetsNoQuestionAndADisabledSwitchThatSaysItNeedsAnUpdate() {
        connect(perri: false)
        XCTAssertTrue(transport.perriGets.isEmpty)
        XCTAssertEqual(model.perriSwitchNote, "Needs an updated Nostromo daemon")
        XCTAssertFalse(model.canSwitchPerri)
        XCTAssertFalse(model.perriSupported)
    }

    func testWithNoConnectionTheSwitchIsUnknownAndSaysNotConnectedNeverBlamingTheDaemon() {
        XCTAssertFalse(model.canSwitchPerri)
        XCTAssertEqual(model.perriSwitchNote, "Not connected to the daemon")
        XCTAssertNil(model.perriFromDevices)
    }

    func testADaemonWithDecisionsButNotPerriOffersOnlyTheDecisionsSwitch() {
        connect(perri: false, decisions: true)
        XCTAssertTrue(model.canSwitchDecisions)
        XCTAssertFalse(model.canSwitchPerri)
    }

    func testADaemonWithPerriButNotDecisionsOffersThePerriSwitch() {
        connect(perri: true, decisions: false)
        XCTAssertFalse(model.canSwitchDecisions)
        XCTAssertTrue(model.canSwitchPerri)
    }

    // MARK: Turning it on

    func testTurningItOnWithAPersonAsksTheDaemonToTurnItOn() {
        connect()
        transport.calls.removeAll()
        model.setPerriFromDevices(true, gesture: perriPerson)
        XCTAssertEqual(transport.perriSets, [true])
        XCTAssertFalse(transport.perriSetRequests[0].isEmpty)
        XCTAssertTrue(transport.decisionSets.isEmpty, "never the decisions verb")
        XCTAssertTrue(transport.approvalSets.isEmpty, "never the approvals verb")
    }

    func testTurningItOnWithoutAPersonSendsNothingAndSaysHowToDoIt() {
        connect()
        transport.calls.removeAll()
        model.setPerriFromDevices(true, gesture: perriNotPerson)
        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertEqual(model.perriNotice, "Turn this on with a click on this Mac")
    }

    func testEveryKindOfRefusedGestureKeepsTheSwitchFromTurningOn() {
        let reasons: [HumanGestureRefusal] = [.appControl, .accessibilityPress, .notAUserEvent, .staleEvent, .futureEvent]
        for reason in reasons {
            let t = PerriFakeTransport()
            let m = DeviceAdminModel(transport: t, makeId: { "r" }, now: { Date() })
            m.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true,
                                decisionsSupported: true, perriSupported: true)
            m.handle(perriFrame(false))
            t.calls.removeAll()
            m.setPerriFromDevices(true, gesture: .refused(reason: reason))
            XCTAssertTrue(t.calls.isEmpty, "\(reason) must send nothing")
            XCTAssertEqual(m.perriFromDevices, false, "\(reason)")
            XCTAssertEqual(m.perriNotice, "Turn this on with a click on this Mac", "\(reason)")
        }
    }

    func testAPersonsLaterClickClearsTheNoteAboutTheRefusedOne() {
        connect()
        model.setPerriFromDevices(true, gesture: perriNotPerson)
        XCTAssertNotNil(model.perriNotice)
        model.setPerriFromDevices(true, gesture: perriPerson)
        XCTAssertNil(model.perriNotice)
    }

    func testTurningItOnOnAnOlderDaemonSendsNothing() {
        connect(perri: false)
        transport.calls.removeAll()
        model.setPerriFromDevices(true, gesture: perriPerson)
        XCTAssertTrue(transport.perriSets.isEmpty)
        XCTAssertNotEqual(model.perriFromDevices, true)
    }

    func testTurningItOnWhileNotConnectedSendsNothing() {
        model.setPerriFromDevices(true, gesture: perriPerson)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    // MARK: Turning it off

    func testTurningItOffNeedsNoPersonAndSaysNothingAboutAGesture() {
        connect()
        model.handle(perriFrame(true))
        transport.calls.removeAll()
        model.setPerriFromDevices(false, gesture: perriNotPerson)
        XCTAssertEqual(transport.perriSets, [false], "off is the safe direction: never gated")
        XCTAssertNil(model.perriNotice)
    }

    func testTurningItOffWithAPersonSendsTheSameVerb() {
        connect()
        model.handle(perriFrame(true))
        transport.calls.removeAll()
        model.setPerriFromDevices(false, gesture: perriPerson)
        XCTAssertEqual(transport.perriSets, [false])
    }

    // MARK: It follows the daemon, never the click

    func testAClickNeverFlipsTheSwitchOnItsOwn() {
        connect()
        XCTAssertNil(model.perriFromDevices)
        model.setPerriFromDevices(true, gesture: perriPerson)
        XCTAssertNil(model.perriFromDevices, "not on until the daemon says so")
        model.handle(perriFrame(true))
        model.setPerriFromDevices(false, gesture: perriPerson)
        XCTAssertEqual(model.perriFromDevices, true, "not off until the daemon says so")
    }

    func testTheDaemonsStateFrameSetsTheSwitchWhicheverWayItSaysAndPushedOnesCountToo() {
        connect()
        model.handle(perriFrame(true, request: "r1"))
        XCTAssertEqual(model.perriFromDevices, true)
        model.handle(perriFrame(false))
        XCTAssertEqual(model.perriFromDevices, false)
    }

    // MARK: Errors

    func testARefusedWriteLeavesWhatWasKnownAloneAndSaysItWasNotSaved() {
        connect()
        model.handle(perriFrame(true))
        model.setPerriFromDevices(false, gesture: perriPerson)
        let write = transport.perriSetRequests.last ?? "none"
        model.handle(perriFrame(nil, error: "not_operator_app", request: write))
        XCTAssertEqual(model.perriFromDevices, true, "absent `enabled` is unknown, not off")
        XCTAssertTrue(model.perriNotice?.hasPrefix(notSaved) ?? false, model.perriNotice ?? "nil")
    }

    func testARefusedVerbBeforeAnythingWasKnownLeavesItUnknownNotOff() {
        connect()
        model.handle(perriFrame(nil, error: "not_operator_app", request: "r9"))
        XCTAssertNil(model.perriFromDevices)
        XCTAssertTrue(model.perriNotice?.hasPrefix(notSaved) ?? false, model.perriNotice ?? "nil")
    }

    func testARefusedReadHasItsOwnPlainLineAndNeverSaysNotSaved() {
        connect()
        let read = transport.perriGets.first ?? "none"
        XCTAssertEqual(transport.perriGets.count, 1, "harness: the connection asked once")
        model.handle(perriFrame(nil, error: "not_operator_app", request: read))
        XCTAssertEqual(model.perriNotice, DeviceAdminCopy.approvalsCantRead)
        XCTAssertFalse(model.perriNotice?.contains(notSaved) ?? true)
        XCTAssertNil(model.perriFromDevices, "still unknown")
    }

    func testASaveThatFailedShowsTheSwitchAsItStillIsAndSaysNotSaved() {
        connect()
        model.setPerriFromDevices(true, gesture: perriPerson)
        model.handle(perriFrame(false, error: "save_failed", request: transport.perriSetRequests.last))
        XCTAssertEqual(model.perriFromDevices, false)
        XCTAssertTrue(model.perriNotice?.hasPrefix(notSaved) ?? false, model.perriNotice ?? "nil")
    }

    func testAnErrorThisBuildDoesNotKnowIsStillShownAsNotSaved() {
        connect()
        model.handle(perriFrame(false, error: "something_new"))
        XCTAssertTrue(model.perriNotice?.hasPrefix(notSaved) ?? false, model.perriNotice ?? "nil")
    }

    func testAGoodStateFrameClearsTheNoteOfAFailedSave() {
        connect()
        model.handle(perriFrame(false, error: "save_failed"))
        XCTAssertNotNil(model.perriNotice)
        model.handle(perriFrame(true))
        XCTAssertNil(model.perriNotice)
        XCTAssertEqual(model.perriFromDevices, true)
    }

    func testAVerbTheTransportCouldNotSendIsNotSilentlyForgotten() {
        connect()
        transport.sends = false
        model.setPerriFromDevices(true, gesture: perriPerson)
        XCTAssertNotNil(model.perriNotice)
        XCTAssertNotEqual(model.perriFromDevices, true)
    }

    // MARK: Three switches, three settings

    func testAPerriFrameNeverMovesTheApprovalsOrDecisionsSwitchOrTheirNotes() {
        connect()
        model.handle(perriTestApprovalsFrame(false))
        model.handle(perriTestDecisionsFrame(false))
        model.handle(perriFrame(true))
        XCTAssertEqual(model.perriFromDevices, true)
        XCTAssertEqual(model.approvalsFromDevices, false)
        XCTAssertEqual(model.decisionsFromDevices, false)
        model.handle(perriFrame(false, error: "save_failed"))
        XCTAssertNil(model.approvalsNotice, "a Perri failure is not an approvals failure")
        XCTAssertNil(model.decisionsNotice, "nor a decisions failure")
        XCTAssertEqual(model.approvalsFromDevices, false)
        XCTAssertEqual(model.decisionsFromDevices, false)
    }

    func testADecisionsOrApprovalsFrameNeverMovesThePerriSwitchOrItsNote() {
        connect()
        model.handle(perriFrame(false))
        model.handle(perriTestDecisionsFrame(true))
        model.handle(perriTestApprovalsFrame(true))
        XCTAssertEqual(model.perriFromDevices, false)
        model.handle(perriTestDecisionsFrame(true, error: "save_failed"))
        model.handle(perriTestApprovalsFrame(true, error: "save_failed"))
        XCTAssertNil(model.perriNotice)
        XCTAssertEqual(model.perriFromDevices, false)
    }

    func testAnotherSwitchsRefusedGestureDoesNotSpeakForPerriNorPerrisForThem() {
        connect()
        model.setDecisionsFromDevices(true, gesture: perriNotPerson)
        model.setApprovalsFromDevices(true, gesture: perriNotPerson)
        XCTAssertNil(model.perriNotice)
        let t = PerriFakeTransport()
        let m = DeviceAdminModel(transport: t, makeId: { "r" }, now: { Date() })
        m.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true,
                            decisionsSupported: true, perriSupported: true)
        m.setPerriFromDevices(true, gesture: perriNotPerson)
        XCTAssertNotNil(m.perriNotice)
        XCTAssertNil(m.decisionsNotice)
        XCTAssertNil(m.approvalsNotice)
    }

    // MARK: The connection

    func testLosingTheConnectionForgetsTheSwitchAndTheNote() {
        connect()
        model.handle(perriFrame(true))
        model.setPerriFromDevices(true, gesture: perriNotPerson)
        model.connectionChanged(connected: false, devicesSupported: false)
        XCTAssertNil(model.perriFromDevices)
        XCTAssertNil(model.perriNotice)
        XCTAssertFalse(model.canSwitchPerri)
        XCTAssertFalse(model.perriSupported)
        XCTAssertEqual(model.perriSwitchNote, "Not connected to the daemon")
    }

    func testReconnectingDoesNotKeepTheLastConnectionsAnswerAndAsksAgain() {
        connect()
        model.handle(perriFrame(true))
        model.connectionChanged(connected: false, devicesSupported: false)
        transport.calls.removeAll()
        connect()
        XCTAssertNil(model.perriFromDevices)
        XCTAssertEqual(transport.perriGets.count, 1)
    }
}

// MARK: - The Settings switch

final class DevicePerriSettingsSwitchTests: MouseQueueTestCase {

    private var transport = PerriFakeTransport()
    private var model: DeviceAdminModel!
    private var windows: [NSWindow] = []

    override func setUp() {
        super.setUp()
        transport = PerriFakeTransport()
        windows = []
        var counter = 0
        model = DeviceAdminModel(transport: transport, makeId: { counter += 1; return "r\(counter)" },
                                 now: { Date(timeIntervalSince1970: 1_800_000_000) })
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
        let vc: DevicePerriSettingsSection
        let window: NSWindow
        var button: PersonPressButton { vc.perriSwitch }
    }

    private func connect(perri: Bool = true) {
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true,
                                decisionsSupported: true, perriSupported: perri)
        transport.calls.removeAll()
    }

    /// The Perri section hosted in an offscreen window, with VoiceOver and the QA instance answered by the
    /// arguments (the machine's own settings must not matter). `says` is what the daemon has said so far: off by
    /// default (so a click asks to turn it on); nil is the unknown state before its first reply.
    private func makeRig(voiceOver: Bool = false, allowsSynthetic: Bool = false, says: Bool? = false) -> Rig {
        let window = GestureFixtures.offscreenWindow()
        windows.append(window)
        let gate = PersonGate(voiceOverEnabled: { voiceOver }, allowsSynthetic: { allowsSynthetic })
        let vc = DevicePerriSettingsSection(model: model, gate: gate)
        DSS.host(vc, in: window)
        vc.layoutSubtreeIfNeeded()
        let rig = Rig(vc: vc, window: window)
        if let says { daemonSays(rig, perriFrame(says)) } else { vc.render() }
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
    private func personClicks(_ rig: Rig) {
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
        XCTAssertTrue(transport.perriSets.isEmpty, "\(what): nothing may be sent (\(transport.calls))", file: file, line: line)
        XCTAssertEqual(rig.button.state, .off, "\(what): the switch is back to what the daemon said", file: file, line: line)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, refusalLine, "\(what): it says how to do it", file: file, line: line)
        XCTAssertFalse(rig.vc.statusLabel.isHidden, "\(what): and shows it", file: file, line: line)
    }

    // MARK: What it shows

    func testItIsASwitchNamedPerriFromDevicesWithItsExplanation() {
        connect()
        let rig = makeRig()
        XCTAssertEqual(rig.button.title, "Perri from devices")
        XCTAssertTrue(rig.button.isEnabled)
        XCTAssertEqual(rig.vc.explainLabel.stringValue,
                       "Lets your accepted iPhone or iPad start Perri's review here and post her reviews to GitHub as you.")
    }

    func testItShowsWhateverTheDaemonLastSaid() {
        connect()
        let rig = makeRig()
        daemonSays(rig, perriFrame(true))
        XCTAssertEqual(rig.button.state, .on)
        daemonSays(rig, perriFrame(false))
        XCTAssertEqual(rig.button.state, .off)
    }

    func testItFollowsTheDaemonOnItsOwnWithoutBeingToldToRedraw() {
        connect()
        let rig = makeRig()
        model.handle(perriFrame(true))
        let deadline = Date().addingTimeInterval(2)
        while rig.button.state != .on, Date() < deadline { RunLoop.current.run(until: Date().addingTimeInterval(0.01)) }
        XCTAssertEqual(rig.button.state, .on)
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
        XCTAssertEqual(transport.perriSets, [false])
        personClicks(rig)
        XCTAssertEqual(transport.perriSets, [false, false], "a person's click from mixed is still OFF")
        rig.button.performClick(nil)
        XCTAssertFalse(transport.perriSets.contains(true), "nothing ever asks for ON from unknown")
        XCTAssertEqual(rig.button.state, .mixed, "the button keeps showing what the daemon said")
    }

    func testAMixedSwitchIsOffTheMomentTheDaemonAnswersOffAndThenAPersonCanTurnItOn() {
        connect()
        let rig = makeRig(says: nil)
        daemonSays(rig, perriFrame(false))
        XCTAssertEqual(rig.button.state, .off)
        personClicks(rig)
        XCTAssertEqual(transport.perriSets, [true])
    }

    func testAnOlderDaemonLeavesItDisabledOffWithTheReasonShown() {
        connect(perri: false)
        let rig = makeRig(says: nil)
        XCTAssertFalse(rig.button.isEnabled)
        XCTAssertEqual(rig.button.state, .off, "a daemon without the feature has no Perri from devices")
        XCTAssertEqual(rig.vc.statusLabel.stringValue, "Needs an updated Nostromo daemon")
        XCTAssertFalse(rig.vc.statusLabel.isHidden)
    }

    func testClickingItOnAnOlderDaemonSendsNothing() {
        connect(perri: false)
        let rig = makeRig(voiceOver: true, says: nil)
        personClicks(rig)
        _ = rig.button.accessibilityPerformPress()
        XCTAssertTrue(transport.perriSets.isEmpty)
        XCTAssertEqual(rig.button.state, .off)
    }

    func testWhileNotConnectedItIsDisabledMixedAndSaysWhy() {
        let rig = makeRig(says: nil)
        XCTAssertFalse(rig.button.isEnabled)
        XCTAssertEqual(rig.button.state, .mixed)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, "Not connected to the daemon")
        XCTAssertFalse(rig.vc.statusLabel.isHidden)
    }

    func testWithNothingToSayTheStatusLineIsEmpty() {
        connect()
        let rig = makeRig()
        XCTAssertTrue(rig.vc.statusLabel.stringValue.isEmpty || rig.vc.statusLabel.isHidden)
    }

    // MARK: Errors beside the switch

    func testASaveThatFailedIsShownBesideTheSwitchWhichStaysWhereTheDaemonSaysItIs() {
        connect()
        let rig = makeRig()
        personClicks(rig)
        daemonSays(rig, perriFrame(false, error: "save_failed", request: transport.perriSetRequests.first))
        XCTAssertEqual(rig.button.state, .off, "the switch never showed on")
        XCTAssertTrue(rig.vc.statusLabel.stringValue.hasPrefix("Not saved"), rig.vc.statusLabel.stringValue)
        XCTAssertFalse(rig.vc.statusLabel.isHidden)
    }

    func testARefusedWriteSaysNotSavedAndDoesNotTurnAnOnSwitchOff() {
        connect()
        let rig = makeRig()
        daemonSays(rig, perriFrame(true))
        personClicks(rig)
        XCTAssertEqual(transport.perriSets, [false], "harness: the off went")
        daemonSays(rig, perriFrame(nil, error: "not_operator_app", request: transport.perriSetRequests[0]))
        XCTAssertEqual(rig.button.state, .on, "absent is unknown, not off")
        XCTAssertTrue(rig.vc.statusLabel.stringValue.hasPrefix("Not saved"), rig.vc.statusLabel.stringValue)
    }

    func testARefusedReadHasItsOwnPlainLineAndNeverSaysNotSaved() {
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true,
                                decisionsSupported: true, perriSupported: true)
        let readId = transport.perriGets.first ?? "none"
        XCTAssertEqual(transport.perriGets.count, 1, "harness: the connection asked once")
        let rig = makeRig(says: nil)
        daemonSays(rig, perriFrame(nil, error: "not_operator_app", request: readId))
        XCTAssertEqual(rig.vc.statusLabel.stringValue, DeviceAdminCopy.approvalsCantRead)
        XCTAssertFalse(rig.vc.statusLabel.stringValue.contains("Not saved"))
        XCTAssertFalse(rig.vc.statusLabel.isHidden)
        XCTAssertEqual(rig.button.state, .mixed, "still unknown")
    }

    // MARK: The other switches' frames

    func testADecisionsOrApprovalsFrameDoesNotMoveThisSwitch() {
        connect()
        let rig = makeRig()
        daemonSays(rig, perriTestDecisionsFrame(true))
        daemonSays(rig, perriTestApprovalsFrame(true))
        XCTAssertEqual(rig.button.state, .off)
    }

    // MARK: A person turns it on

    func testAPersonsClickAsksTheDaemonToTurnItOnButTheSwitchWaitsForTheDaemon() {
        connect()
        let rig = makeRig()
        personClicks(rig)
        XCTAssertEqual(transport.perriSets, [true])
        XCTAssertTrue(transport.decisionSets.isEmpty && transport.approvalSets.isEmpty, "only the Perri verb")
        XCTAssertEqual(rig.button.state, .off, "the daemon has not said yes yet")
        daemonSays(rig, perriFrame(true, request: transport.perriSetRequests[0]))
        XCTAssertEqual(rig.button.state, .on)
    }

    func testAPersonsKeyPressOnTheSwitchAsksTheDaemonToTurnItOn() {
        connect()
        let rig = makeRig()
        let key = GestureFixtures.key(in: rig.window, characters: " ", keyCode: 49)
        rig.button.whileHandling(key) { rig.button.performClick(nil) }
        XCTAssertEqual(transport.perriSets, [true])
    }

    func testAnAccessibilityPressWithVoiceOverOnAsksTheDaemonToTurnItOn() {
        connect()
        let rig = makeRig(voiceOver: true)
        pressThroughAccessibility(rig)
        XCTAssertEqual(transport.perriSets, [true])
    }

    func testTheQAInstanceLetsAnAppControlClickTurnItOn() throws {
        connect()
        let rig = makeRig(allowsSynthetic: true)
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
        rig.button.whileHandling(marked) { rig.button.performClick(nil) }
        XCTAssertEqual(transport.perriSets, [true])
    }

    // MARK: Only a person turns it on

    func testAnAccessibilityPressWithVoiceOverOffDoesNotTurnItOnEvenRightAfterAPersonClickedInTheWindow() {
        connect()
        let rig = makeRig(voiceOver: false)
        pressThroughAccessibility(rig)
        assertTurnedOnNothing(rig, "an Accessibility press")
    }

    func testAProgrammaticClickDoesNotTurnItOnEvenWhenAFreshPersonsEventIsCurrent() {
        connect()
        let rig = makeRig(voiceOver: false)
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
        rig.button.performClick(nil)
        assertTurnedOnNothing(rig, "performClick from code")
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

    func testAClickThatLooksHumanWhileAppControlRunsARequestDoesNotTurnItOn() {
        connect()
        let rig = makeRig()
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }

        personClicks(rig)

        assertTurnedOnNothing(rig, "a human-looking click during an app-control request")
    }

    func testAnAccessibilityPressWhileAppControlRunsARequestDoesNotTurnItOnEvenWithVoiceOverOn() {
        connect()
        let rig = makeRig(voiceOver: true)
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }

        pressThroughAccessibility(rig)

        assertTurnedOnNothing(rig, "an Accessibility press during an app-control request")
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
        let future = GestureFixtures.mouse(.leftMouseUp, in: rig.window,
                                           timestamp: ProcessInfo.processInfo.systemUptime + 60)

        rig.button.whileHandling(future) { rig.button.performClick(nil) }

        assertTurnedOnNothing(rig, "a click stamped in the future")
    }

    func testARefusedPressDoesNotStopAPersonsNextClickFromWorking() {
        connect()
        let rig = makeRig()
        pressThroughAccessibility(rig)
        XCTAssertTrue(transport.perriSets.isEmpty, "harness: the press was refused")

        personClicks(rig)

        XCTAssertEqual(transport.perriSets, [true])
        XCTAssertNotEqual(rig.vc.statusLabel.stringValue, refusalLine, "the refusal's line is gone")
    }

    // MARK: Turning it off never asks

    func testAnAccessibilityPressWithVoiceOverOffStillTurnsItOff() {
        connect()
        let rig = makeRig(voiceOver: false)
        daemonSays(rig, perriFrame(true))
        XCTAssertEqual(rig.button.state, .on, "harness")

        pressThroughAccessibility(rig)

        XCTAssertEqual(transport.perriSets, [false], "off is the safe direction")
        XCTAssertNotEqual(rig.vc.statusLabel.stringValue, refusalLine)
    }

    func testAProgrammaticClickStillTurnsItOff() {
        connect()
        let rig = makeRig(voiceOver: false)
        daemonSays(rig, perriFrame(true))
        rig.button.performClick(nil)
        XCTAssertEqual(transport.perriSets, [false])
    }

    func testAnAppControlClickStillTurnsItOff() throws {
        connect()
        let rig = makeRig()
        daemonSays(rig, perriFrame(true))
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: rig.window))

        rig.button.whileHandling(marked) { rig.button.performClick(nil) }

        XCTAssertEqual(transport.perriSets, [false])
    }

    func testTurningItOffDoesNotShowOffUntilTheDaemonSaysSo() {
        connect()
        let rig = makeRig()
        daemonSays(rig, perriFrame(true))

        personClicks(rig)

        XCTAssertEqual(transport.perriSets, [false], "harness: the verb went")
        XCTAssertEqual(rig.button.state, .on, "still on: the daemon has not said it is off")
        daemonSays(rig, perriFrame(false, request: transport.perriSetRequests[0]))
        XCTAssertEqual(rig.button.state, .off)
    }

    // MARK: Where it lives

    func testTheSettingsTabShowsThePerriSectionAfterTheDecisionsSwitch() {
        let vc = DevicesSettingsViewController(sharing: DeviceSharingStore(transport: DSSTransport()),
                                               approvals: model, gate: PersonGate())
        _ = vc.view
        XCTAssertEqual(vc.sections.count, 4)
        XCTAssertTrue(vc.sections[2] === vc.decisionsSection)
        XCTAssertTrue(vc.sections[3] === vc.perriSection)
    }
}
