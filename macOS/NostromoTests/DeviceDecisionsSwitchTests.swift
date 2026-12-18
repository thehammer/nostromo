import XCTest
import AppKit

// "Decisions from devices", the Mac side: the switch in Settings > Devices that lets an accepted phone answer a
// decision a session is asking (`device_decisions_v1`). It is the approvals switch's twin, so the rules are the
// same and are pinned the same way (see DeviceApprovalsSwitchTests):
//
//   1. The wire: `device_decisions_state` and the two verbs, against the goldens in `tests/fixtures/act/`.
//   2. The model: the switch shows what the DAEMON last said (a click never flips it), ON needs a person, OFF
//      never does, an older daemon or no connection gets a disabled switch that says why, and the approvals
//      switch and this one never move each other.
//   3. The Settings control, driven the way AppKit and Accessibility drive a real button.

// MARK: - Fake transport

private final class DecisionsFakeTransport: DeviceAdminTransport {
    enum Call: Equatable {
        case decisionsSet(request: String, enabled: Bool)
        case decisionsGet(request: String)
        case approvalsSet(request: String, enabled: Bool)
        case approvalsGet(request: String)
    }
    var calls: [Call] = []
    var sends = true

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

    var decisionSets: [Bool] { calls.compactMap { if case .decisionsSet(_, let e) = $0 { return e } else { return nil } } }
    var decisionSetRequests: [String] { calls.compactMap { if case .decisionsSet(let r, _) = $0 { return r } else { return nil } } }
    var decisionGets: [String] { calls.compactMap { if case .decisionsGet(let r) = $0 { return r } else { return nil } } }
    var approvalSets: [Bool] { calls.compactMap { if case .approvalsSet(_, let e) = $0 { return e } else { return nil } } }
}

private let person = HumanGestureVerdict.human(sourcePid: nil, sourceState: nil)
private let notPerson = HumanGestureVerdict.refused(reason: .notAUserEvent)

/// A `device_decisions_state` frame as the client delivers it to the model.
private func decisionsFrame(_ enabled: Bool?, error: String? = nil, request: String? = nil) -> ServerMsg {
    var wire = DeviceApprovalsStateWire(requestId: request, enabled: enabled, error: error)
    wire.forDecisions = true
    return .deviceApprovalsState(wire)
}

/// A `device_approvals_state` frame.
private func approvalsFrame(_ enabled: Bool?, error: String? = nil, request: String? = nil) -> ServerMsg {
    .deviceApprovalsState(DeviceApprovalsStateWire(requestId: request, enabled: enabled, error: error))
}

// MARK: - The wire

final class DeviceDecisionsWireTests: XCTestCase {

    private let client = NostromodClient(socketPath: "/dev/null")

    private func decode(_ object: [String: Any]) throws -> ServerMsg {
        client.decode(type_: object["type"] as? String ?? "", json: object, raw: try DeviceApprovalsGolden.raw(object))
    }

    private func stateFrames() throws -> [DeviceApprovalsStateWire] {
        try DeviceApprovalsGolden.objects(at: "tests/fixtures/act/server-device-decisions-state.json").map {
            (object: [String: Any]) throws -> DeviceApprovalsStateWire in
            guard case .deviceApprovalsState(let wire) = try decode(object) else {
                XCTFail("\(object) must decode to a state frame")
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

    func testEveryDecisionsStateFrameIsMarkedAsDecisionsSoItNeverMovesTheApprovalsSwitch() throws {
        for wire in try stateFrames() { XCTAssertTrue(wire.forDecisions) }
    }

    func testAnApprovalsStateFrameIsNotMarkedAsDecisions() throws {
        let objects = try DeviceApprovalsGolden.objects(at: "tests/fixtures/act/server-device-approvals-state.json")
        for object in objects {
            guard case .deviceApprovalsState(let wire) = try decode(object) else { return XCTFail("\(object)") }
            XCTAssertFalse(wire.forDecisions)
        }
    }

    func testAStateFramePushedWithNoRequestHasNoRequestId() throws {
        let pushed = try stateFrames()[1]
        XCTAssertNil(pushed.requestId)
        XCTAssertEqual(pushed.enabled, false)
    }

    func testARefusedVerbCarriesNoSwitchValueSoItIsUnknownNotOff() throws {
        let refused = try stateFrames()[2]
        XCTAssertEqual(refused.error, "not_operator_app")
        XCTAssertNil(refused.enabled)
    }

    func testASaveThatFailedStillSaysWhatTheSwitchIs() throws {
        let failed = try stateFrames()[3]
        XCTAssertEqual(failed.error, "save_failed")
        XCTAssertEqual(failed.enabled, false)
    }

    func testTheSetVerbIsWhatTheDaemonsGoldenSays() throws {
        let golden = try DeviceApprovalsGolden.objects(at: "tests/fixtures/act/client-device-decisions-set.json")
        let sent = try DeviceApprovalsGolden.encoded(
            ClientDeviceDecisionsSet(requestId: "req-1", enabled: true, operatorNonce: "nonce-1"))
        XCTAssertTrue(DeviceApprovalsGolden.same(sent, golden[0]), "sent \(sent) but the golden is \(golden[0])")
    }

    func testTheGetVerbIsWhatTheDaemonsGoldenSays() throws {
        let golden = try DeviceApprovalsGolden.objects(at: "tests/fixtures/act/client-device-decisions-set.json")
        let sent = try DeviceApprovalsGolden.encoded(ClientDeviceDecisionsGet(requestId: "req-2"))
        XCTAssertTrue(DeviceApprovalsGolden.same(sent, golden[1]), "sent \(sent) but the golden is \(golden[1])")
    }

    func testTurningTheSwitchOffIsSentAsAnExplicitFalse() throws {
        let sent = try DeviceApprovalsGolden.encoded(
            ClientDeviceDecisionsSet(requestId: "req-9", enabled: false, operatorNonce: "nonce-9"))
        XCTAssertEqual(sent["enabled"] as? Bool, false)
        XCTAssertEqual(sent["type"] as? String, "device_decisions_set")
    }

    // decision_resolved.by_device

    private func resolvedFrames() throws -> [[String: Any]] {
        try DeviceApprovalsGolden.objects(at: "tests/fixtures/act/server-decision-resolved-by-device.json")
    }

    override func setUp() {
        super.setUp()
        // The table is shared: start empty.
        _ = DecisionDeviceAnswers.shared.take("7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11")
    }

    override func tearDown() {
        _ = DecisionDeviceAnswers.shared.take("7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11")
        super.tearDown()
    }

    func testAResolvedFrameStillDecodesAsAResolutionWhoeverAnswered() throws {
        let frames = try resolvedFrames()
        guard case .decisionResolved(let tag, let id, let resolution, let choice) = try decode(frames[0]) else {
            return XCTFail("a decision_resolved frame with by_device must still decode as .decisionResolved")
        }
        XCTAssertEqual(tag, "cody-1")
        XCTAssertEqual(id, "7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11")
        XCTAssertEqual(resolution, "answered")
        XCTAssertEqual(choice, "yes")
    }

    func testAResolvedFrameWithByDeviceNotesWhoAnsweredForTheRequest() throws {
        let frames = try resolvedFrames()
        _ = try decode(frames[0])
        XCTAssertEqual(DecisionDeviceAnswers.shared.take("7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11"), "Sample iPhone")
    }

    func testByDeviceIsNotedWhateverTheResolutionIs() throws {
        let frames = try resolvedFrames()
        _ = try decode(frames[1])   // dismissed from a device
        XCTAssertEqual(DecisionDeviceAnswers.shared.take("7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11"), "Sample iPad")
    }

    func testAResolvedFrameWithoutByDeviceNotesNobody() throws {
        let frames = try resolvedFrames()
        for object in [frames[2], frames[3]] {
            let msg = try decode(object)
            guard case .decisionResolved = msg else { return XCTFail("\(object)") }
            XCTAssertNil(DecisionDeviceAnswers.shared.take("7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11"))
        }
    }

    func testTheNotedNameIsTakenOnceOnly() throws {
        _ = try decode(try resolvedFrames()[0])
        XCTAssertNotNil(DecisionDeviceAnswers.shared.take("7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11"))
        XCTAssertNil(DecisionDeviceAnswers.shared.take("7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11"))
    }

    func testTheNotedNamesAreBoundedSoAnOldOneEventuallyGoes() {
        let answers = DecisionDeviceAnswers()
        answers.record("first", device: "Sample iPhone")
        for i in 0..<500 { answers.record("other-\(i)", device: "Sample iPad") }
        XCTAssertNil(answers.take("first"), "the table does not grow without limit")
        XCTAssertEqual(answers.take("other-499"), "Sample iPad", "the newest is kept")
    }
}

// MARK: - The model

final class DeviceDecisionsModelTests: XCTestCase {

    private var transport = DecisionsFakeTransport()
    private var model: DeviceAdminModel!
    private var idCounter = 0

    override func setUp() {
        super.setUp()
        transport = DecisionsFakeTransport()
        idCounter = 0
        model = DeviceAdminModel(transport: transport, makeId: { [unowned self] in
            idCounter += 1
            return "r\(idCounter)"
        }, now: { Date(timeIntervalSince1970: 1_800_000_000) })
    }

    private func connect(decisions: Bool = true, approvals: Bool = true) {
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: approvals,
                                decisionsSupported: decisions)
    }

    private let notSaved = "Not saved"

    // MARK: Whether it is offered

    func testConnectingToADaemonThatHasTheFeatureAsksForTheSwitch() {
        connect()
        XCTAssertEqual(transport.decisionGets.count, 1)
        XCTAssertFalse(transport.decisionGets[0].isEmpty)
        XCTAssertTrue(transport.decisionSets.isEmpty, "asking is not changing")
    }

    func testADaemonWithTheFeatureOffersTheSwitchWithNoNote() {
        connect()
        XCTAssertNil(model.decisionsSwitchNote)
        XCTAssertTrue(model.canSwitchDecisions)
        XCTAssertTrue(model.decisionsSupported)
    }

    func testAnOlderDaemonGetsNoQuestionAndADisabledSwitchThatSaysItNeedsAnUpdate() {
        connect(decisions: false)
        XCTAssertTrue(transport.decisionGets.isEmpty)
        XCTAssertEqual(model.decisionsSwitchNote, "Needs an updated Nostromo daemon")
        XCTAssertFalse(model.canSwitchDecisions)
        XCTAssertFalse(model.decisionsSupported)
    }

    func testWithNoConnectionTheSwitchIsUnknownAndSaysNotConnectedNeverBlamingTheDaemon() {
        XCTAssertFalse(model.canSwitchDecisions)
        XCTAssertEqual(model.decisionsSwitchNote, "Not connected to the daemon")
        XCTAssertNil(model.decisionsFromDevices)
    }

    func testADaemonThatHasApprovalsButNotDecisionsOffersOnlyTheApprovalsSwitch() {
        connect(decisions: false, approvals: true)
        XCTAssertTrue(model.canSwitchApprovals)
        XCTAssertFalse(model.canSwitchDecisions)
    }

    // MARK: Turning it on

    func testTurningItOnWithAPersonAsksTheDaemonToTurnItOn() {
        connect()
        transport.calls.removeAll()
        model.setDecisionsFromDevices(true, gesture: person)
        XCTAssertEqual(transport.decisionSets, [true])
        XCTAssertFalse(transport.decisionSetRequests[0].isEmpty)
        XCTAssertTrue(transport.approvalSets.isEmpty, "never the approvals verb")
    }

    func testTurningItOnWithoutAPersonSendsNothingAndSaysHowToDoIt() {
        connect()
        transport.calls.removeAll()
        model.setDecisionsFromDevices(true, gesture: notPerson)
        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertEqual(model.decisionsNotice, "Turn this on with a click on this Mac")
    }

    func testEveryKindOfRefusedGestureKeepsTheSwitchFromTurningOn() {
        let reasons: [HumanGestureRefusal] = [.appControl, .accessibilityPress, .notAUserEvent, .staleEvent, .futureEvent]
        for reason in reasons {
            let t = DecisionsFakeTransport()
            let m = DeviceAdminModel(transport: t, makeId: { "r" }, now: { Date() })
            m.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true, decisionsSupported: true)
            t.calls.removeAll()
            m.setDecisionsFromDevices(true, gesture: .refused(reason: reason))
            XCTAssertTrue(t.calls.isEmpty, "\(reason) must send nothing")
            XCTAssertNotEqual(m.decisionsFromDevices, true, "\(reason)")
        }
    }

    func testAPersonsLaterClickClearsTheNoteAboutTheRefusedOne() {
        connect()
        model.setDecisionsFromDevices(true, gesture: notPerson)
        XCTAssertNotNil(model.decisionsNotice)
        model.setDecisionsFromDevices(true, gesture: person)
        XCTAssertNil(model.decisionsNotice)
    }

    func testTurningItOnOnAnOlderDaemonSendsNothing() {
        connect(decisions: false)
        transport.calls.removeAll()
        model.setDecisionsFromDevices(true, gesture: person)
        XCTAssertTrue(transport.decisionSets.isEmpty)
        XCTAssertNotEqual(model.decisionsFromDevices, true)
    }

    func testTurningItOnWhileNotConnectedSendsNothing() {
        model.setDecisionsFromDevices(true, gesture: person)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    // MARK: Turning it off

    func testTurningItOffNeedsNoPersonAndSaysNothingAboutAGesture() {
        connect()
        model.handle(decisionsFrame(true))
        transport.calls.removeAll()
        model.setDecisionsFromDevices(false, gesture: notPerson)
        XCTAssertEqual(transport.decisionSets, [false], "off is the safe direction: never gated")
        XCTAssertNil(model.decisionsNotice)
    }

    func testTurningItOffWithAPersonSendsTheSameVerb() {
        connect()
        model.handle(decisionsFrame(true))
        transport.calls.removeAll()
        model.setDecisionsFromDevices(false, gesture: person)
        XCTAssertEqual(transport.decisionSets, [false])
    }

    // MARK: It follows the daemon, never the click

    func testAClickNeverFlipsTheSwitchOnItsOwn() {
        connect()
        XCTAssertNil(model.decisionsFromDevices)
        model.setDecisionsFromDevices(true, gesture: person)
        XCTAssertNil(model.decisionsFromDevices, "not on until the daemon says so")
        model.handle(decisionsFrame(true))
        model.setDecisionsFromDevices(false, gesture: person)
        XCTAssertEqual(model.decisionsFromDevices, true, "not off until the daemon says so")
    }

    func testTheDaemonsStateFrameSetsTheSwitchWhicheverWayItSaysAndPushedOnesCountToo() {
        connect()
        model.handle(decisionsFrame(true, request: "r1"))
        XCTAssertEqual(model.decisionsFromDevices, true)
        model.handle(decisionsFrame(false))
        XCTAssertEqual(model.decisionsFromDevices, false)
    }

    func testARefusedVerbLeavesWhatWasKnownAloneAndSaysItWasNotSaved() {
        connect()
        model.handle(decisionsFrame(true))
        model.handle(decisionsFrame(nil, error: "not_operator_app", request: "r9"))
        XCTAssertEqual(model.decisionsFromDevices, true, "absent `enabled` is unknown, not off")
        XCTAssertTrue(model.decisionsNotice?.hasPrefix(notSaved) ?? false, model.decisionsNotice ?? "nil")
    }

    func testARefusedVerbBeforeAnythingWasKnownLeavesItUnknownNotOff() {
        connect()
        model.handle(decisionsFrame(nil, error: "not_operator_app", request: "r9"))
        XCTAssertNil(model.decisionsFromDevices)
        XCTAssertNotNil(model.decisionsNotice)
    }

    func testASaveThatFailedShowsTheSwitchAsItStillIsAndSaysNotSaved() {
        connect()
        model.setDecisionsFromDevices(true, gesture: person)
        model.handle(decisionsFrame(false, error: "save_failed", request: "r9"))
        XCTAssertEqual(model.decisionsFromDevices, false)
        XCTAssertTrue(model.decisionsNotice?.hasPrefix(notSaved) ?? false, model.decisionsNotice ?? "nil")
    }

    func testAGoodStateFrameClearsTheNoteOfAFailedSave() {
        connect()
        model.handle(decisionsFrame(false, error: "save_failed"))
        XCTAssertNotNil(model.decisionsNotice)
        model.handle(decisionsFrame(true))
        XCTAssertNil(model.decisionsNotice)
        XCTAssertEqual(model.decisionsFromDevices, true)
    }

    func testAVerbTheTransportCouldNotSendIsNotSilentlyForgotten() {
        connect()
        transport.sends = false
        model.setDecisionsFromDevices(true, gesture: person)
        XCTAssertNotNil(model.decisionsNotice)
        XCTAssertNotEqual(model.decisionsFromDevices, true)
    }

    // MARK: Two switches, two settings

    func testADecisionsFrameNeverMovesTheApprovalsSwitchOrItsNote() {
        connect()
        model.handle(approvalsFrame(false))
        model.handle(decisionsFrame(true))
        XCTAssertEqual(model.approvalsFromDevices, false)
        XCTAssertEqual(model.decisionsFromDevices, true)
        model.handle(decisionsFrame(false, error: "save_failed"))
        XCTAssertNil(model.approvalsNotice, "a decisions failure is not an approvals failure")
        XCTAssertEqual(model.approvalsFromDevices, false)
    }

    func testAnApprovalsFrameNeverMovesTheDecisionsSwitchOrItsNote() {
        connect()
        model.handle(decisionsFrame(false))
        model.handle(approvalsFrame(true))
        XCTAssertEqual(model.decisionsFromDevices, false)
        XCTAssertEqual(model.approvalsFromDevices, true)
        model.handle(approvalsFrame(true, error: "save_failed"))
        XCTAssertNil(model.decisionsNotice)
        XCTAssertEqual(model.decisionsFromDevices, false)
    }

    func testAnApprovalsRefusalOfTheGestureDoesNotSpeakForDecisions() {
        connect()
        model.setApprovalsFromDevices(true, gesture: notPerson)
        XCTAssertNotNil(model.approvalsNotice)
        XCTAssertNil(model.decisionsNotice)
    }

    // MARK: The connection

    func testLosingTheConnectionForgetsTheSwitchAndTheNote() {
        connect()
        model.handle(decisionsFrame(true))
        model.setDecisionsFromDevices(true, gesture: notPerson)
        model.connectionChanged(connected: false, devicesSupported: false)
        XCTAssertNil(model.decisionsFromDevices)
        XCTAssertNil(model.decisionsNotice)
        XCTAssertFalse(model.canSwitchDecisions)
        XCTAssertFalse(model.decisionsSupported)
        XCTAssertEqual(model.decisionsSwitchNote, "Not connected to the daemon")
    }

    func testReconnectingDoesNotKeepTheLastConnectionsAnswerAndAsksAgain() {
        connect()
        model.handle(decisionsFrame(true))
        model.connectionChanged(connected: false, devicesSupported: false)
        transport.calls.removeAll()
        connect()
        XCTAssertNil(model.decisionsFromDevices)
        XCTAssertEqual(transport.decisionGets.count, 1)
    }
}

// MARK: - The Settings switch

final class DeviceDecisionsSettingsSwitchTests: MouseQueueTestCase {

    private var transport = DecisionsFakeTransport()
    private var model: DeviceAdminModel!
    private var windows: [NSWindow] = []

    override func setUp() {
        super.setUp()
        transport = DecisionsFakeTransport()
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
        let vc: DeviceDecisionsSettingsSection
        let window: NSWindow
        var button: PersonPressButton { vc.decisionsSwitch }
    }

    private func connect(decisions: Bool = true) {
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true,
                                decisionsSupported: decisions)
        transport.calls.removeAll()
    }

    private func makeRig(voiceOver: Bool = false, says: Bool? = false) -> Rig {
        let window = GestureFixtures.offscreenWindow()
        windows.append(window)
        let gate = PersonGate(voiceOverEnabled: { voiceOver }, allowsSynthetic: { false })
        let vc = DeviceDecisionsSettingsSection(model: model, gate: gate)
        DSS.host(vc, in: window)
        vc.layoutSubtreeIfNeeded()
        let rig = Rig(vc: vc, window: window)
        if let says { daemonSays(rig, decisionsFrame(says)) } else { vc.render() }
        transport.calls.removeAll()
        return rig
    }

    private func daemonSays(_ rig: Rig, _ message: ServerMsg) {
        model.handle(message)
        rig.vc.render()
    }

    private func personClicks(_ rig: Rig) {
        let event = GestureFixtures.mouse(.leftMouseUp, in: rig.window)
        rig.button.whileHandling(event) { rig.button.performClick(nil) }
    }

    private let refusalLine = "Turn this on with a click on this Mac"

    func testItIsASwitchNamedDecisionsFromDevices() {
        connect()
        let rig = makeRig()
        XCTAssertEqual(rig.button.title, "Decisions from devices")
        XCTAssertTrue(rig.button.isEnabled)
    }

    func testItShowsWhateverTheDaemonLastSaid() {
        connect()
        let rig = makeRig()
        daemonSays(rig, decisionsFrame(true))
        XCTAssertEqual(rig.button.state, .on)
        daemonSays(rig, decisionsFrame(false))
        XCTAssertEqual(rig.button.state, .off)
    }

    func testItIsDrawnMixedUntilTheDaemonHasSaid() {
        connect()
        let rig = makeRig(says: nil)
        XCTAssertEqual(rig.button.state, .mixed)
        XCTAssertTrue(rig.button.isEnabled)
    }

    func testAPersonsClickAsksTheDaemonToTurnItOnButTheSwitchWaitsForTheDaemon() {
        connect()
        let rig = makeRig()
        personClicks(rig)
        XCTAssertEqual(transport.decisionSets, [true])
        XCTAssertEqual(rig.button.state, .off, "the daemon has not said yes yet")
        daemonSays(rig, decisionsFrame(true, request: transport.decisionSetRequests[0]))
        XCTAssertEqual(rig.button.state, .on)
    }

    func testAProgrammaticClickDoesNotTurnItOnAndTheSwitchSaysHow() {
        connect()
        let rig = makeRig()
        rig.button.performClick(nil)
        XCTAssertTrue(transport.decisionSets.isEmpty)
        XCTAssertEqual(rig.button.state, .off)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, refusalLine)
    }

    func testAnAccessibilityPressWithVoiceOverOffDoesNotTurnItOn() {
        connect()
        let rig = makeRig(voiceOver: false)
        _ = rig.button.accessibilityPerformPress()
        XCTAssertTrue(transport.decisionSets.isEmpty)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, refusalLine)
    }

    func testTurningItOffIsNeverRefused() {
        connect()
        let rig = makeRig()
        daemonSays(rig, decisionsFrame(true))
        rig.button.performClick(nil)
        XCTAssertEqual(transport.decisionSets, [false])
        XCTAssertEqual(rig.button.state, .on, "still on: the daemon has not said it is off")
    }

    func testAnOlderDaemonLeavesItDisabledWithTheReasonShown() {
        connect(decisions: false)
        let rig = makeRig()
        XCTAssertFalse(rig.button.isEnabled)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, "Needs an updated Nostromo daemon")
    }

    func testWhileNotConnectedItIsDisabledMixedAndSaysWhy() {
        let rig = makeRig(says: nil)
        XCTAssertFalse(rig.button.isEnabled)
        XCTAssertEqual(rig.button.state, .mixed)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, "Not connected to the daemon")
    }

    func testASaveThatFailedIsShownBesideTheSwitchWhichStaysWhereTheDaemonSaysItIs() {
        connect()
        let rig = makeRig()
        daemonSays(rig, decisionsFrame(false, error: "save_failed"))
        XCTAssertEqual(rig.button.state, .off)
        XCTAssertTrue(rig.vc.statusLabel.stringValue.hasPrefix("Not saved"), rig.vc.statusLabel.stringValue)
    }

    func testAnApprovalsFrameDoesNotMoveThisSwitch() {
        connect()
        let rig = makeRig()
        daemonSays(rig, approvalsFrame(true))
        XCTAssertEqual(rig.button.state, .off)
    }

    func testTheSettingsTabShowsDecisionsRightBelowApprovals() {
        let vc = DevicesSettingsViewController(sharing: DeviceSharingStore(transport: DSSTransport()),
                                               approvals: model, gate: PersonGate())
        _ = vc.view
        XCTAssertEqual(vc.sections.count, 3)
        XCTAssertTrue(vc.sections[1] === vc.approvalsSection)
        XCTAssertTrue(vc.sections[2] === vc.decisionsSection)
    }
}
