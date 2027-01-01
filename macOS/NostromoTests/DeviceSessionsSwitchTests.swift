import XCTest
import AppKit

// "New sessions from devices", the Mac side: the switch in Settings > Devices that lets an accepted iPhone or iPad
// start a session on this Mac (`device_sessions_v1`, `docs/new-session-from-devices.md`). It is the sibling of the
// approvals, decisions and Perri switches, so the rules are the same, plus one: a work Mac cannot turn it on.
//
//   1. The wire: `device_sessions_state` and the two verbs.
//   2. The model: the switch shows what the DAEMON last said, ON needs a person, OFF never does, an older daemon
//      or no connection gets a disabled switch that says why.
//   3. The Settings control, driven the way AppKit and Accessibility drive a real button, through `PersonGate`.

// MARK: - Fake transport

private final class SessionsFakeTransport: DeviceAdminTransport {
    enum Call: Equatable {
        case sessionsSet(request: String, enabled: Bool)
        case sessionsGet(request: String)
        case otherSet
        case otherGet
    }
    var calls: [Call] = []
    var sends = true
    /// What the transport says when the model is not told (the way `AppStore` connects it).
    var advertisesSessions = false

    func devicePairStart(requestId: String) {}
    func devicePairCancel(requestId: String, pairingId: String) {}
    func deviceList(requestId: String) {}
    func deviceRevoke(requestId: String, device: String) {}
    func deviceApprovalsSet(requestId: String, enabled: Bool) -> Bool { calls.append(.otherSet); return sends }
    func deviceApprovalsGet(requestId: String) -> Bool { calls.append(.otherGet); return sends }
    func deviceDecisionsSet(requestId: String, enabled: Bool) -> Bool { calls.append(.otherSet); return sends }
    func deviceDecisionsGet(requestId: String) -> Bool { calls.append(.otherGet); return sends }
    func devicePerriSet(requestId: String, enabled: Bool) -> Bool { calls.append(.otherSet); return sends }
    func devicePerriGet(requestId: String) -> Bool { calls.append(.otherGet); return sends }
    func deviceSessionsSet(requestId: String, enabled: Bool) -> Bool {
        calls.append(.sessionsSet(request: requestId, enabled: enabled)); return sends
    }
    func deviceSessionsGet(requestId: String) -> Bool {
        calls.append(.sessionsGet(request: requestId)); return sends
    }
    var supportsDeviceSessions: Bool { advertisesSessions }

    var sets: [Bool] { calls.compactMap { if case .sessionsSet(_, let e) = $0 { return e } else { return nil } } }
    var setRequests: [String] { calls.compactMap { if case .sessionsSet(let r, _) = $0 { return r } else { return nil } } }
    var gets: [String] { calls.compactMap { if case .sessionsGet(let r) = $0 { return r } else { return nil } } }
    var otherSets: Int { calls.filter { $0 == .otherSet }.count }
}

private let sessionsPerson = HumanGestureVerdict.human(sourcePid: nil, sourceState: nil)
private let sessionsNotPerson = HumanGestureVerdict.refused(reason: .notAUserEvent)
private let sessionsRefusalLine = "Turn this on with a click on this Mac"

/// A `device_sessions_state` frame as the client delivers it to the model.
private func sessionsFrame(_ enabled: Bool?, error: String? = nil, request: String? = nil) -> ServerMsg {
    var wire = DeviceApprovalsStateWire(requestId: request, enabled: enabled, error: error)
    wire.forSessions = true
    return .deviceApprovalsState(wire)
}

private func sessionsSiblingFrame(_ enabled: Bool?, perri: Bool = false, decisions: Bool = false,
                                  error: String? = nil) -> ServerMsg {
    var wire = DeviceApprovalsStateWire(requestId: nil, enabled: enabled, error: error)
    wire.forPerri = perri
    wire.forDecisions = decisions
    return .deviceApprovalsState(wire)
}

// MARK: - The wire

final class DeviceSessionsWireTests: XCTestCase {

    private let client = NostromodClient(socketPath: "/dev/null")

    private func state(_ object: [String: Any], file: StaticString = #filePath, line: UInt = #line)
        throws -> DeviceApprovalsStateWire {
        let msg = client.decode(type_: object["type"] as? String ?? "", json: object,
                                raw: try DeviceApprovalsGolden.raw(object))
        guard case .deviceApprovalsState(let wire) = msg else {
            XCTFail("\(object) must decode to a state frame", file: file, line: line)
            throw NSError(domain: "decode", code: 1)
        }
        return wire
    }

    func testASessionsStateFrameDecodesAsTheSessionsSwitchAndNoOther() throws {
        let wire = try state(["type": "device_sessions_state", "request_id": "req-1", "enabled": true])

        XCTAssertTrue(wire.forSessions)
        XCTAssertFalse(wire.forPerri)
        XCTAssertFalse(wire.forDecisions)
        XCTAssertEqual(wire.requestId, "req-1")
        XCTAssertEqual(wire.enabled, true)
        XCTAssertNil(wire.error)
    }

    func testARefusedVerbCarriesNoSwitchValueSoItIsUnknownNotOff() throws {
        let wire = try state(["type": "device_sessions_state", "request_id": "req-2", "error": "not_operator_app"])

        XCTAssertTrue(wire.forSessions)
        XCTAssertNil(wire.enabled)
        XCTAssertEqual(wire.error, "not_operator_app")
    }

    func testTheOtherSwitchesFramesAreNotTakenForThisOne() throws {
        for type in ["device_approvals_state", "device_decisions_state", "device_perri_state"] {
            XCTAssertFalse(try state(["type": type, "enabled": true]).forSessions, type)
        }
    }

    func testAClientThatHasHadNoWelcomeDoesNotClaimTheFeatureOrSendTheVerbs() {
        XCTAssertFalse(client.supportsDeviceSessions)
        XCTAssertFalse(client.deviceSessionsSet(requestId: "r1", enabled: true))
        XCTAssertFalse(client.deviceSessionsGet(requestId: "r2"))
    }
}

// MARK: - The verbs on a real socket

final class DeviceSessionsClientTests: XCTestCase {

    private var daemon: FakeDaemon!
    private var client: NostromodClient?

    override func tearDown() {
        client = nil
        daemon?.stop()
        daemon = nil
        super.tearDown()
    }

    private func pumpUntil(_ seconds: TimeInterval, _ condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if condition() { return true }
            RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.02))
        }
        return condition()
    }

    /// The two verbs' frames a daemon advertising `features` got, after one set and one get.
    private func verbFrames(advertising features: [String]) throws -> [[String: Any]] {
        daemon = FakeDaemon(scripts: [.init(features: features, operatorNonce: "nonce-sessions")])
        try daemon.start()
        let c = NostromodClient(socketPath: daemon.path)
        client = c
        c.start()
        XCTAssertTrue(pumpUntil(5) { c.connected.value }, "the handshake never finished")
        _ = c.deviceSessionsSet(requestId: "r1", enabled: true)
        _ = c.deviceSessionsGet(requestId: "r2")
        // The socket is ordered: once the ping is there, so is anything sent before it.
        c.ping()
        XCTAssertTrue(pumpUntil(5) { !self.daemon.frames(connection: 0, ofType: "ping").isEmpty })
        return daemon.frames(connection: 0).filter { $0.type.hasPrefix("device_sessions") }.map(\.json)
    }

    func testTheVerbsReachADaemonWithTheFeatureWithTheNonceOnTheChangeOnly() throws {
        let frames = try verbFrames(advertising: ["devices", "device_sessions_v1"])

        XCTAssertEqual(frames.count, 2, "\(frames)")
        guard frames.count == 2 else { return }
        XCTAssertEqual(frames[0] as NSDictionary,
                       ["type": "device_sessions_set", "request_id": "r1", "enabled": true,
                        "operator_nonce": "nonce-sessions"] as NSDictionary)
        XCTAssertEqual(frames[1] as NSDictionary,
                       ["type": "device_sessions_get", "request_id": "r2"] as NSDictionary)
    }

    func testNeitherVerbReachesADaemonWithoutTheFeature() throws {
        XCTAssertEqual(try verbFrames(advertising: ["devices"]).count, 0)
    }
}

// MARK: - The model

final class DeviceSessionsModelTests: XCTestCase {

    private var transport = SessionsFakeTransport()
    private var model: DeviceAdminModel!
    private var idCounter = 0

    override func setUp() {
        super.setUp()
        transport = SessionsFakeTransport()
        idCounter = 0
        model = DeviceAdminModel(transport: transport, makeId: { [unowned self] in
            idCounter += 1
            return "r\(idCounter)"
        }, now: { Date(timeIntervalSince1970: 1_800_000_000) })
    }

    private func connect(sessions: Bool = true) {
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true,
                                decisionsSupported: true, perriSupported: true, sessionsSupported: sessions)
    }

    func testConnectingAsksForTheSwitchWhichIsUnknownUntilTheDaemonSays() {
        connect()

        XCTAssertEqual(transport.gets.count, 1)
        XCTAssertTrue(transport.sets.isEmpty, "asking is not changing")
        XCTAssertNil(model.sessionsFromDevices)
        XCTAssertTrue(model.canSwitchSessions)
        XCTAssertNil(model.sessionsSwitchNote)
    }

    func testWhenTheConnectionDoesNotSayTheTransportsAdvertisedFeatureDecides() {
        transport.advertisesSessions = true

        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true)

        XCTAssertTrue(model.sessionsSupported)
        XCTAssertEqual(transport.gets.count, 1)
    }

    func testAnOlderDaemonGetsNoQuestionNoChangeAndSaysItNeedsAnUpdate() {
        connect(sessions: false)

        model.setSessionsFromDevices(true, gesture: sessionsPerson)

        XCTAssertTrue(transport.gets.isEmpty)
        XCTAssertTrue(transport.sets.isEmpty)
        XCTAssertFalse(model.canSwitchSessions)
        XCTAssertEqual(model.sessionsSwitchNote, "Needs an updated Nostromo daemon")
    }

    func testWithNoConnectionItSaysNotConnectedAndSendsNothing() {
        model.setSessionsFromDevices(true, gesture: sessionsPerson)

        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertFalse(model.canSwitchSessions)
        XCTAssertEqual(model.sessionsSwitchNote, "Not connected to the daemon")
        XCTAssertNil(model.sessionsFromDevices)
    }

    func testAPersonCanTurnItOnAndItIsNotOnUntilTheDaemonSaysSo() {
        connect()

        model.setSessionsFromDevices(true, gesture: sessionsPerson)

        XCTAssertEqual(transport.sets, [true])
        XCTAssertEqual(transport.otherSets, 0, "no other switch's verb")
        XCTAssertNil(model.sessionsFromDevices)
        model.handle(sessionsFrame(true, request: transport.setRequests.first))
        XCTAssertEqual(model.sessionsFromDevices, true)
    }

    func testNothingButAPersonCanTurnItOn() {
        connect()
        model.handle(sessionsFrame(false))
        let reasons: [HumanGestureRefusal] = [.appControl, .accessibilityPress, .notAUserEvent, .staleEvent,
                                              .futureEvent]
        for reason in reasons {
            model.setSessionsFromDevices(true, gesture: .refused(reason: reason))

            XCTAssertTrue(transport.sets.isEmpty, "\(reason)")
            XCTAssertEqual(model.sessionsFromDevices, false, "\(reason)")
            XCTAssertEqual(model.sessionsNotice, sessionsRefusalLine, "\(reason)")
        }
    }

    func testTurningItOffNeedsNoPersonAndWaitsForTheDaemon() {
        connect()
        model.handle(sessionsFrame(true))

        model.setSessionsFromDevices(false, gesture: sessionsNotPerson)

        XCTAssertEqual(transport.sets, [false])
        XCTAssertNil(model.sessionsNotice)
        XCTAssertEqual(model.sessionsFromDevices, true)
    }

    func testARefusedChangeKeepsWhatWasKnownAndSaysItWasNotSaved() {
        for error in ["not_operator_app", "save_failed", "something_new"] {
            connect()
            model.handle(sessionsFrame(true))
            model.setSessionsFromDevices(false, gesture: sessionsPerson)

            model.handle(sessionsFrame(nil, error: error, request: transport.setRequests.last))

            XCTAssertEqual(model.sessionsFromDevices, true, error)
            XCTAssertTrue(model.sessionsNotice?.hasPrefix("Not saved") ?? false, model.sessionsNotice ?? "nil")
        }
    }

    func testARefusedReadNeverSaysNotSaved() {
        connect()

        model.handle(sessionsFrame(nil, error: "not_operator_app", request: transport.gets.first))

        XCTAssertEqual(model.sessionsNotice, DeviceAdminCopy.approvalsCantRead)
        XCTAssertNil(model.sessionsFromDevices)
    }

    func testAChangeThatCouldNotBeSentIsSaid() {
        connect()
        transport.sends = false

        model.setSessionsFromDevices(true, gesture: sessionsPerson)

        XCTAssertNotNil(model.sessionsNotice)
        XCTAssertNil(model.sessionsFromDevices)
    }

    func testLosingTheConnectionForgetsTheSwitch() {
        connect()
        model.handle(sessionsFrame(true))

        model.connectionChanged(connected: false, devicesSupported: false)

        XCTAssertNil(model.sessionsFromDevices)
        XCTAssertNil(model.sessionsNotice)
        XCTAssertFalse(model.sessionsSupported)
        XCTAssertFalse(model.canSwitchSessions)
    }

    func testThisSwitchAndTheOtherThreeNeverMoveEachOther() {
        connect()
        model.handle(sessionsSiblingFrame(false))
        model.handle(sessionsSiblingFrame(false, decisions: true))
        model.handle(sessionsSiblingFrame(false, perri: true))

        model.handle(sessionsFrame(true))

        XCTAssertEqual(model.approvalsFromDevices, false)
        XCTAssertEqual(model.decisionsFromDevices, false)
        XCTAssertEqual(model.perriFromDevices, false)
        model.handle(sessionsSiblingFrame(false, error: "save_failed"))
        model.handle(sessionsSiblingFrame(false, decisions: true, error: "save_failed"))
        model.handle(sessionsSiblingFrame(false, perri: true, error: "save_failed"))
        XCTAssertEqual(model.sessionsFromDevices, true)
        XCTAssertNil(model.sessionsNotice)
    }
}

// MARK: - The Settings switch

final class DeviceSessionsSettingsSwitchTests: MouseQueueTestCase {

    private var transport = SessionsFakeTransport()
    private var sharingTransport = DSSTransport()
    private var model: DeviceAdminModel!
    private var windows: [NSWindow] = []

    override func setUp() {
        super.setUp()
        transport = SessionsFakeTransport()
        sharingTransport = DSSTransport()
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
        let section: DeviceSessionsSettingsSection
        let sharing: DeviceSharingStore
        let window: NSWindow
        var button: PersonPressButton { section.sessionsSwitch }
    }

    private func connect(sessions: Bool = true) {
        model.connectionChanged(connected: true, devicesSupported: true, approvalsSupported: true,
                                decisionsSupported: true, perriSupported: true, sessionsSupported: sessions)
        transport.calls.removeAll()
    }

    /// `says`: what the daemon has said of the switch (nil: nothing yet). `work`: this is a work Mac.
    private func makeRig(says: Bool? = false, work: Bool = false, voiceOver: Bool = false) -> Rig {
        let window = GestureFixtures.offscreenWindow()
        windows.append(window)
        let sharing = DSS.connectedStore(sharingTransport, state: DSS.state(available: work ? .workEgress : .yes))
        let gate = PersonGate(voiceOverEnabled: { voiceOver }, allowsSynthetic: { false })
        let section = DeviceSessionsSettingsSection(model: model, sharing: sharing, gate: gate)
        DSS.host(section, in: window)
        section.layoutSubtreeIfNeeded()
        let rig = Rig(section: section, sharing: sharing, window: window)
        if let says { daemonSays(rig, sessionsFrame(says)) } else { section.render() }
        transport.calls.removeAll()
        return rig
    }

    private func daemonSays(_ rig: Rig, _ message: ServerMsg) {
        model.handle(message)
        rig.section.render()
    }

    private func personClicks(_ rig: Rig) {
        DSS.humanClick(rig.button, in: rig.window)
    }

    private func visibleText(_ rig: Rig) -> [String] {
        [rig.section.explainLabel, rig.section.statusLabel].filter { !$0.isHidden }.map(\.stringValue)
    }

    func testItIsASwitchNamedNewSessionsFromDevicesThatShowsTheDaemonsState() {
        connect()
        let rig = makeRig(says: false)

        XCTAssertEqual(rig.button.title, "New sessions from devices")
        XCTAssertTrue(rig.button.isEnabled)
        XCTAssertEqual(rig.button.state, .off)
        XCTAssertFalse(rig.section.explainLabel.stringValue.isEmpty)
        daemonSays(rig, sessionsFrame(true))
        XCTAssertEqual(rig.button.state, .on)
        XCTAssertFalse(visibleText(rig).contains(DeviceAdminCopy.sessionsWorkMac), "a personal Mac")
    }

    func testItIsDrawnMixedUntilTheDaemonHasSaidAndAClickThenOnlyEverTurnsItOff() {
        connect()
        let rig = makeRig(says: nil)
        XCTAssertEqual(rig.button.state, .mixed)

        personClicks(rig)

        XCTAssertEqual(transport.sets, [false])
        XCTAssertEqual(rig.button.state, .mixed)
    }

    func testAPersonsClickAsksForOnAndTheSwitchWaitsForTheDaemon() {
        connect()
        let rig = makeRig()

        personClicks(rig)

        XCTAssertEqual(transport.sets, [true])
        XCTAssertEqual(rig.button.state, .off)
        daemonSays(rig, sessionsFrame(true, request: transport.setRequests.first))
        XCTAssertEqual(rig.button.state, .on)
    }

    func testAnAccessibilityPressOrAProgrammaticClickDoesNotTurnItOn() {
        connect()
        let rig = makeRig()

        _ = rig.button.accessibilityPerformPress()
        rig.button.performClick(nil)

        XCTAssertTrue(transport.sets.isEmpty, "\(transport.calls)")
        XCTAssertEqual(rig.button.state, .off)
        XCTAssertEqual(rig.section.statusLabel.stringValue, sessionsRefusalLine)
        XCTAssertFalse(rig.section.statusLabel.isHidden)
    }

    func testTurningItOffIsNeverGated() {
        connect()
        let rig = makeRig(says: true)

        rig.button.performClick(nil)

        XCTAssertEqual(transport.sets, [false])
        XCTAssertEqual(rig.button.state, .on, "until the daemon says it is off")
    }

    func testADaemonWithoutTheFeatureSaysItNeedsUpdating() {
        connect(sessions: false)
        let rig = makeRig(says: nil)

        XCTAssertFalse(rig.button.isEnabled)
        XCTAssertEqual(rig.button.state, .off)
        XCTAssertEqual(rig.section.statusLabel.stringValue, "Needs an updated Nostromo daemon")
        XCTAssertFalse(rig.section.statusLabel.isHidden)
    }

    func testAWorkMacSaysItDoesNotApplyAndNoPressTurnsItOn() {
        connect()
        let rig = makeRig(says: false, work: true, voiceOver: true)

        personClicks(rig)
        _ = rig.button.accessibilityPerformPress()

        XCTAssertTrue(visibleText(rig).contains(DeviceAdminCopy.sessionsWorkMac), "\(visibleText(rig))")
        XCTAssertFalse(transport.sets.contains(true), "\(transport.calls)")
        XCTAssertEqual(rig.button.state, .off)
    }

    func testAWorkMacFoundToBeOnCanStillBeTurnedOff() {
        connect()
        let rig = makeRig(says: true, work: true)

        personClicks(rig)

        XCTAssertEqual(transport.sets, [false])
    }

    func testTheSectionFollowsWhenThisMacTurnsOutToBeAWorkMac() {
        connect()
        let rig = makeRig()

        DSS.push(DSS.state(available: .workEgress), to: rig.sharing)

        let deadline = Date().addingTimeInterval(2)
        while !visibleText(rig).contains(DeviceAdminCopy.sessionsWorkMac), Date() < deadline {
            RunLoop.current.run(until: Date().addingTimeInterval(0.01))
        }
        XCTAssertTrue(visibleText(rig).contains(DeviceAdminCopy.sessionsWorkMac), "\(visibleText(rig))")
    }

    func testTheDevicesTabShowsTheSection() {
        let sharing = DeviceSharingStore(transport: sharingTransport)
        let vc = DevicesSettingsViewController(sharing: sharing, approvals: model, gate: PersonGate())
        _ = vc.view

        XCTAssertTrue(vc.sections.contains { $0 === vc.sessionsSection })
    }
}
