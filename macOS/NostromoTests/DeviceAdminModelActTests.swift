import XCTest

// The Act tier as the Devices window drives it (slice 5, M5-1..M5-4, M5-6, M5-7): raising and withdrawing a
// phone's or iPad's Act, where each device's Act stands (watch / waiting / act / lapsed / contested), the
// acceptance of a device on this Mac, the Device activity log and the per-focus send switch. The model
// talks to a fake transport that records what would go to the daemon; frames go to `handle` the way the
// client delivers them; the clock is injected.

final class DeviceAdminModelActTests: XCTestCase {

    // MARK: Rig

    private final class FakeTransport: DeviceAdminTransport {
        enum Call: Equatable {
            case setTier(request: String, device: String, tier: String)
            case accept(request: String, deviceId: String, keyId: String, accept: Bool)
            case acceptancesGet(String)
            case activityQuery(String)
            case focusSend(request: String, tag: String, open: Bool)
        }
        var calls: [Call] = []
        /// What the nonce-bearing verbs report: whether anything was sent.
        var sends = true
        func devicePairStart(requestId: String) {}
        func devicePairCancel(requestId: String, pairingId: String) {}
        func deviceList(requestId: String) {}
        func deviceRevoke(requestId: String, device: String) {}
        func deviceSetTier(requestId: String, device: String, tier: String) {
            calls.append(.setTier(request: requestId, device: device, tier: tier))
        }
        func deviceActAccept(requestId: String, deviceId: String, keyId: String, accept: Bool) -> Bool {
            calls.append(.accept(request: requestId, deviceId: deviceId, keyId: keyId, accept: accept)); return sends
        }
        func deviceActAcceptancesGet(requestId: String) -> Bool { calls.append(.acceptancesGet(requestId)); return sends }
        func deviceActivityQuery(requestId: String) -> Bool { calls.append(.activityQuery(requestId)); return sends }
        func focusDeviceSendSet(requestId: String, tag: String, open: Bool) -> Bool {
            calls.append(.focusSend(request: requestId, tag: tag, open: open)); return sends
        }
    }

    private var transport = FakeTransport()
    private var model: DeviceAdminModel!
    private var clock = Date(timeIntervalSince1970: 1_800_000_000)
    /// The request ids the model has made so far (`r1`, `r2`, ...).
    private var idCounter = 0
    /// While `connect()` runs: the acceptances ask that connecting makes gets an id of its own, never `r1`.
    private var connectingIds = false

    private let human = HumanGestureVerdict.human(sourcePid: nil, sourceState: nil)
    private let notHuman = HumanGestureVerdict.refused(reason: .notAUserEvent)
    private let paired = Date(timeIntervalSince1970: 1_700_000_000)

    override func setUp() {
        super.setUp()
        transport = FakeTransport()
        clock = Date(timeIntervalSince1970: 1_800_000_000)
        idCounter = 0
        connectingIds = false
        model = DeviceAdminModel(transport: transport, makeId: { [unowned self] in
            if connectingIds { return "connect-ask" }
            idCounter += 1
            return "r\(idCounter)"
        }, now: { [unowned self] in clock })
    }

    /// Connects, and forgets the acceptances ask that connecting makes (pinned on its own in the connect tests
    /// below): the tests that use this one count calls and request ids from their own first request.
    private func connect(level: String? = "full") {
        connectingIds = true
        connectRaw()
        connectingIds = false
        transport.calls.removeAll()
        if let level { model.handle(.deviceAdminLevel(DeviceAdminLevelWire(level: level))) }
    }

    /// Connects and leaves everything the connection did on the transport, as the connect tests need.
    private func connectRaw(devicesSupported: Bool = true) {
        model.connectionChanged(connected: true, devicesSupported: devicesSupported)
    }

    private func gates(closed: [String] = []) {
        model.handle(.focusDeviceGates(FocusDeviceGatesWire(closed: closed)))
    }

    private func device(_ id: String, _ name: String = "Ada's iPhone", kind: String = "iphone", tier: String? = nil,
                        fingerprint: String? = nil, revoked: Bool = false) -> DeviceSummary {
        DeviceSummary(id: id, name: name, kind: kind, pairedAt: paired,
                      revokedAt: revoked ? paired : nil, revokedBy: revoked ? "operator" : nil,
                      tier: tier, actKeyFingerprint: fingerprint)
    }

    private func list(_ devices: [DeviceSummary]) { model.handle(.devices(DevicesWire(devices: devices))) }

    private func adminError(_ reason: String, request: String = "") {
        model.handle(.deviceAdminError(DeviceAdminErrorWire(requestId: request, reason: reason)))
    }

    private func entry(_ id: String, _ name: String = "Ada's iPhone", key: String = "k1",
                       fingerprint: String = "4F2A 91C3 7B10 E5D2") -> DeviceActEntryWire {
        DeviceActEntryWire(deviceId: id, name: name, fingerprint: fingerprint, keyId: key)
    }

    private func acceptances(pending: [DeviceActEntryWire] = [], accepted: [DeviceActEntryWire] = []) {
        model.handle(.deviceActAcceptances(DeviceActAcceptancesWire(pending: pending, accepted: accepted)))
    }

    private func setTierCalls() -> [FakeTransport.Call] {
        transport.calls.filter { if case .setTier = $0 { return true } else { return false } }
    }

    // MARK: M5-1 raising Act

    func testRaiseAsksThePrimaryForActOnTheDevice() {
        connect()
        list([device("d1")])
        model.raiseAct(deviceId: "d1", gesture: human)
        XCTAssertEqual(transport.calls, [.setTier(request: "r1", device: "d1", tier: "act")])
    }

    func testRaiseNeedsAdminLevelFull() {
        for level in ["revoke_only", "read_only", "off"] {
            let t = FakeTransport()
            let m = DeviceAdminModel(transport: t, makeId: { "r" }, now: { Date() })
            m.connectionChanged(connected: true, devicesSupported: true)
            t.calls.removeAll()   // the acceptances ask that connecting makes
            m.handle(.deviceAdminLevel(DeviceAdminLevelWire(level: level)))
            m.handle(.devices(DevicesWire(devices: [device("d1")])))
            m.raiseAct(deviceId: "d1", gesture: human)
            XCTAssertTrue(t.calls.isEmpty, "a raise at \(level) must send nothing")
            XCTAssertFalse(m.canRaise, level)
        }
    }

    func testRaiseWorksForAnIPad() {
        connect()
        list([device("d1", "Ada's iPad", kind: "ipad")])
        model.raiseAct(deviceId: "d1", gesture: human)
        XCTAssertEqual(setTierCalls().count, 1)
    }

    func testRaiseWorksForAnAppleWatch() {
        connect()
        list([device("w1", "Apple Watch", kind: "watch", tier: "watch")])
        model.raiseAct(deviceId: "w1", gesture: human)
        XCTAssertEqual(transport.calls, [.setTier(request: "r1", device: "w1", tier: "act")])
    }

    func testRaiseSendsNothingForADeviceThatCannotHoldAct() {
        connect()
        list([device("h1", "sendai", kind: "satellite")])
        model.raiseAct(deviceId: "h1", gesture: human)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    func testRaiseSendsNothingForADeviceAlreadyAtAct() {
        connect()
        list([device("d1", tier: "act", fingerprint: "4F2A 91C3 7B10 E5D2")])
        model.raiseAct(deviceId: "d1", gesture: human)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    func testRaiseSendsNothingForARevokedOrUnknownDevice() {
        connect()
        list([device("d1", revoked: true)])
        model.raiseAct(deviceId: "d1", gesture: human)
        model.raiseAct(deviceId: "nope", gesture: human)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    func testRaiseByAnythingButAPersonSendsNothingAndSaysSo() {
        connect()
        list([device("d1")])
        model.raiseAct(deviceId: "d1", gesture: notHuman)
        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertNotNil(model.gestureNotice)
    }

    func testTheNextHumanRaiseClearsTheNotice() {
        connect()
        list([device("d1")])
        model.raiseAct(deviceId: "d1", gesture: notHuman)
        model.raiseAct(deviceId: "d1", gesture: human)
        XCTAssertNil(model.gestureNotice)
        XCTAssertEqual(setTierCalls().count, 1)
    }

    // MARK: M5-2 withdrawing Act

    func testWithdrawIsAllowedAtFullAndRevokeOnly() {
        for level in ["full", "revoke_only"] {
            let t = FakeTransport()
            let m = DeviceAdminModel(transport: t, makeId: { "r1" }, now: { Date() })
            m.connectionChanged(connected: true, devicesSupported: true)
            t.calls.removeAll()   // the acceptances ask that connecting makes
            m.handle(.deviceAdminLevel(DeviceAdminLevelWire(level: level)))
            m.withdrawAct(deviceId: "d1", gesture: human)
            XCTAssertEqual(t.calls, [.setTier(request: "r1", device: "d1", tier: "watch")], level)
        }
    }

    func testWithdrawIsNotAllowedAtReadOnlyOrOff() {
        for level in ["read_only", "off"] {
            let t = FakeTransport()
            let m = DeviceAdminModel(transport: t, makeId: { "r1" }, now: { Date() })
            m.connectionChanged(connected: true, devicesSupported: true)
            t.calls.removeAll()   // the acceptances ask that connecting makes
            m.handle(.deviceAdminLevel(DeviceAdminLevelWire(level: level)))
            m.withdrawAct(deviceId: "d1", gesture: human)
            XCTAssertTrue(t.calls.isEmpty, level)
            XCTAssertFalse(m.canWithdraw, level)
        }
    }

    func testWithdrawByAnythingButAPersonSendsNothingAndSaysSo() {
        connect()
        model.withdrawAct(deviceId: "d1", gesture: notHuman)
        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertNotNil(model.gestureNotice)
    }

    // MARK: M5-1 / M5-3 where a device's Act stands

    func testADeviceOnWatchAndADeviceAtActReadAsSuch() {
        connect()
        list([device("d1"), device("d2", tier: "act", fingerprint: "4F2A 91C3 7B10 E5D2")])
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .watch)
        XCTAssertEqual(model.actStatus(of: model.devices[1]), .act(fingerprint: "4F2A 91C3 7B10 E5D2"))
    }

    func testAnUnknownTierReadsAsWatchNeverAsAct() {
        connect()
        list([device("d1", tier: "supervised", fingerprint: "4F2A 91C3 7B10 E5D2")])
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .watch)
    }

    func testARaisedDeviceCountsDownTenMinutesFromTheRaise() {
        connect()
        list([device("d1")])
        model.raiseAct(deviceId: "d1", gesture: human)
        list([device("d1", tier: "pending")])
        clock = clock.addingTimeInterval(19)
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .pending(remaining: 581))
    }

    func testADeviceFirstSeenWaitingCountsDownFromWhenItWasSeen() {
        connect()
        list([device("d1", tier: "pending")])
        clock = clock.addingTimeInterval(60)
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .pending(remaining: 540))
    }

    func testTheWaitingLineReadsWithTheDeviceNameAndTheTimeLeft() {
        XCTAssertEqual(DeviceAdminCopy.waitingToConfirm(name: "Ada's iPhone", remaining: 581),
                       "Waiting for Ada's iPhone to confirm with Face ID \u{00B7} 9:41 left")
        XCTAssertEqual(DeviceAdminCopy.waitingToConfirm(name: "Ada's iPhone", remaining: 600),
                       "Waiting for Ada's iPhone to confirm with Face ID \u{00B7} 10:00 left")
        XCTAssertEqual(DeviceAdminCopy.waitingToConfirm(name: "Ada's iPhone", remaining: 5),
                       "Waiting for Ada's iPhone to confirm with Face ID \u{00B7} 0:05 left")
    }

    func testARaiseStillWaitingAfterTenMinutesHasLapsed() {
        connect()
        list([device("d1", tier: "pending")])
        clock = clock.addingTimeInterval(601)
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .lapsed)
    }

    func testARaiseThatGoesBackToWatchAfterTenMinutesHasLapsed() {
        connect()
        list([device("d1", tier: "pending")])
        clock = clock.addingTimeInterval(601)
        list([device("d1", tier: "watch")])
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .lapsed)
    }

    func testARaiseThatGoesBackToWatchWithinTheWindowShowsNothingWentWrong() {
        connect()
        list([device("d1", tier: "pending")])
        clock = clock.addingTimeInterval(120)
        list([device("d1", tier: "watch")])
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .watch)
    }

    func testADeviceThatConfirmedIsAtActAndNeverLapsed() {
        connect()
        list([device("d1", tier: "pending")])
        clock = clock.addingTimeInterval(30)
        list([device("d1", tier: "act", fingerprint: "4F2A 91C3 7B10 E5D2")])
        clock = clock.addingTimeInterval(3600)
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .act(fingerprint: "4F2A 91C3 7B10 E5D2"))
    }

    func testTwoDevicesAnsweringShowsContestedOnceTheDeviceIsBackOnWatch() {
        connect()
        list([device("d1", tier: "pending")])
        adminError("act_contested")
        list([device("d1", tier: "watch")])
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .contested)
        XCTAssertNil(model.lastError, "a contested raise is not a connection or pairing failure")
    }

    func testThreeBadConfirmationsShowBadProofsOnceTheDeviceIsBackOnWatch() {
        connect()
        list([device("d1", tier: "pending")])
        adminError("act_bad_proofs")
        list([device("d1", tier: "watch")])
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .badProofs)
    }

    func testAMacSideWithdrawWhileWaitingShowsNeitherLapsedNorContested() {
        connect()
        list([device("d1", tier: "pending")])
        model.withdrawAct(deviceId: "d1", gesture: human)
        clock = clock.addingTimeInterval(601)
        list([device("d1", tier: "watch")])
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .watch)
    }

    func testRaisingAgainClearsTheLastOutcome() {
        connect()
        list([device("d1", tier: "pending")])
        adminError("act_contested")
        list([device("d1", tier: "watch")])
        model.raiseAct(deviceId: "d1", gesture: human)
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .watch)
    }

    // MARK: Words

    func testTheActWordsAreTheDocumentedOnes() {
        XCTAssertEqual(DeviceAdminCopy.allowToAct(name: "Ada's iPhone"), "Allow Ada's iPhone to act")
        XCTAssertEqual(DeviceAdminCopy.stopActing(name: "Ada's iPhone"), "Stop Ada's iPhone acting")
        XCTAssertEqual(DeviceAdminCopy.notConfirmed, "Not confirmed in 10 minutes")
        XCTAssertEqual(DeviceAdminCopy.contested, "Two devices answered: raise again")
        XCTAssertEqual(DeviceAdminCopy.letSend(name: "Ada's iPhone", host: "sendai"),
                       "Let Ada's iPhone send to sessions on sendai")
        XCTAssertEqual(DeviceAdminCopy.key("4F2A 91C3 7B10 E5D2"), "Key 4F2A 91C3 7B10 E5D2")
        XCTAssertEqual(DeviceAdminCopy.stopAccepting, "Stop accepting")
    }

    func testACanActLineCarriesTheKeyFingerprintWhenThereIsOne() {
        XCTAssertEqual(DeviceAdminCopy.canAct(fingerprint: "4F2A 91C3 7B10 E5D2"), "Can act \u{00B7} Key 4F2A 91C3 7B10 E5D2")
        XCTAssertEqual(DeviceAdminCopy.canAct(fingerprint: nil), "Can act")
    }

    // MARK: M5-6 accepting a device on this Mac

    func testAcceptSendsTheDeviceIdAndKeyIdOfTheEntryThePersonSaw() {
        connect()
        let seen = entry("d1", key: "k-seen")
        acceptances(pending: [seen])
        model.accept(deviceId: seen.deviceId, keyId: seen.keyId, gesture: human)
        XCTAssertEqual(transport.calls, [.accept(request: "r1", deviceId: "d1", keyId: "k-seen", accept: true)])
        XCTAssertNil(model.acceptNotice)
    }

    func testStopAcceptingSendsAcceptFalseWithTheAcceptedEntrysKeyId() {
        connect()
        acceptances(accepted: [entry("d1", key: "k-accepted")])
        model.stopAccepting(deviceId: "d1", gesture: human)
        XCTAssertEqual(transport.calls, [.accept(request: "r1", deviceId: "d1", keyId: "k-accepted", accept: false)])
    }

    func testStopAcceptingADeviceThatIsNotAcceptedSendsNothing() {
        connect()
        acceptances(pending: [entry("d1")])
        model.stopAccepting(deviceId: "d1", gesture: human)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    func testAcceptAndStopAcceptingNeedAPerson() {
        connect()
        acceptances(pending: [entry("d1")], accepted: [entry("d2", key: "k2")])
        model.accept(deviceId: "d1", keyId: "k1", gesture: notHuman)
        XCTAssertNotNil(model.gestureNotice)
        model.stopAccepting(deviceId: "d2", gesture: notHuman)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    func testWhenNothingWasSentBecauseThereIsNoNonceTheWindowSaysSo() {
        connect()
        transport.sends = false
        model.accept(deviceId: "d1", keyId: "k1", gesture: human)
        XCTAssertNotNil(model.acceptNotice)
    }

    func testAStopAcceptingThatSentNothingSaysSoAndTheNextOneThatSendsClearsIt() {
        connect()
        acceptances(accepted: [entry("d1")])
        transport.sends = false
        model.stopAccepting(deviceId: "d1", gesture: human)
        XCTAssertNotNil(model.acceptNotice)
        transport.sends = true
        model.stopAccepting(deviceId: "d1", gesture: human)
        XCTAssertNil(model.acceptNotice)
    }

    func testAcceptWhileDisconnectedSendsNothing() {
        model.accept(deviceId: "d1", keyId: "k1", gesture: human)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    func testAcceptancesFrameFillsThePendingAndAcceptedLists() {
        connect()
        acceptances(pending: [entry("d1")], accepted: [entry("d2")])
        XCTAssertEqual(model.acceptances?.pending.map(\.deviceId), ["d1"])
        XCTAssertEqual(model.acceptances?.accepted.map(\.deviceId), ["d2"])
    }

    func testRequestingAcceptancesAsksOnlyWhileConnected() {
        model.requestAcceptances()
        XCTAssertTrue(transport.calls.isEmpty)
        connect()
        model.requestAcceptances()
        XCTAssertEqual(transport.calls, [.acceptancesGet("r1")])
    }

    // MARK: M5-6 a lookalike name

    func testANameCloseToAnotherPairedDeviceWarns() {
        connect()
        list([device("d1", "Ada's iPhone")])
        XCTAssertEqual(model.similarDeviceName(for: entry("dx", "Adas iPhone")), "Ada's iPhone")
        XCTAssertEqual(model.similarDeviceName(for: entry("dx", "Ada's iPhne")), "Ada's iPhone")
        XCTAssertEqual(model.similarDeviceName(for: entry("dx", "ADA'S IPHONE")), "Ada's iPhone")
    }

    func testTheSameDeviceIsNotALookalikeOfItself() {
        connect()
        list([device("d1", "Ada's iPhone")])
        XCTAssertNil(model.similarDeviceName(for: entry("d1", "Ada's iPhone")))
    }

    func testAnUnrelatedNameDoesNotWarn() {
        connect()
        list([device("d1", "Ada's iPhone")])
        XCTAssertNil(model.similarDeviceName(for: entry("dx", "Kitchen iPad")))
    }

    // MARK: M5-7 Device activity

    private func activity(_ id: String, _ name: String, at seconds: TimeInterval, kind: String = "sent_message",
                          result: String? = "delivered") -> DeviceActivityEntryWire {
        DeviceActivityEntryWire(ts: Date(timeIntervalSince1970: 1_800_000_000 + seconds), deviceId: id, deviceName: name,
                                tag: "cody-1", kind: kind, actionId: "a\(Int(seconds))", result: result)
    }

    private func feedActivity(_ entries: [DeviceActivityEntryWire]) {
        model.handle(.deviceActivity(DeviceActivityWire(requestId: "r1", entries: entries)))
    }

    func testRequestingActivityAsksOnlyWhileConnected() {
        model.requestActivity()
        XCTAssertTrue(transport.calls.isEmpty)
        connect()
        model.requestActivity()
        XCTAssertEqual(transport.calls, [.activityQuery("r1")])
    }

    func testTheActivityLogShowsNewestFirst() {
        connect()
        feedActivity([activity("d1", "Ada's iPhone", at: 10), activity("d1", "Ada's iPhone", at: 30), activity("d2", "Ada's iPad", at: 20)])
        XCTAssertEqual(model.visibleActivity.map(\.actionId), ["a30", "a20", "a10"])
    }

    func testTheDeviceFilterNarrowsTheLogToOneDevice() {
        connect()
        feedActivity([activity("d1", "Ada's iPhone", at: 10), activity("d2", "Ada's iPad", at: 20), activity("d1", "Ada's iPhone", at: 30)])
        model.activityFilter = "d1"
        XCTAssertEqual(model.visibleActivity.map(\.actionId), ["a30", "a10"])
        model.activityFilter = nil
        XCTAssertEqual(model.visibleActivity.count, 3)
    }

    func testTheFilterListsEachDeviceInTheLogOnceByName() {
        connect()
        feedActivity([activity("d2", "Ada's iPad", at: 10), activity("d1", "Ada's iPhone", at: 20), activity("d2", "Ada's iPad", at: 30)])
        XCTAssertEqual(model.activityDevices.map(\.id), ["d2", "d1"])
        XCTAssertEqual(model.activityDevices.map(\.name), ["Ada's iPad", "Ada's iPhone"])
    }

    // MARK: M5-4 the per-focus switch

    func testClosingAFocusToDevicesNeedsNoGesture() {
        connect()
        gates()
        model.setFocusSend(tag: "cody-1", open: false, gesture: notHuman)
        XCTAssertEqual(transport.calls, [.focusSend(request: "r1", tag: "cody-1", open: false)])
        XCTAssertNil(model.gestureNotice)
    }

    func testOpeningAFocusToDevicesNeedsAPerson() {
        connect()
        gates(closed: ["cody-1"])
        model.setFocusSend(tag: "cody-1", open: true, gesture: notHuman)
        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertNotNil(model.gestureNotice)
        model.setFocusSend(tag: "cody-1", open: true, gesture: human)
        XCTAssertEqual(transport.calls, [.focusSend(request: "r1", tag: "cody-1", open: true)])
    }

    func testAFocusSwitchWhileDisconnectedSendsNothing() {
        model.setFocusSend(tag: "cody-1", open: false, gesture: human)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    func testTheClosedFocusesFollowTheDaemonsGatesFrame() {
        connect()
        XCTAssertTrue(model.isFocusOpenToDevices("cody-1"))
        model.handle(.focusDeviceGates(FocusDeviceGatesWire(closed: ["cody-1"])))
        XCTAssertEqual(model.closedFocuses, ["cody-1"])
        XCTAssertFalse(model.isFocusOpenToDevices("cody-1"))
        XCTAssertTrue(model.isFocusOpenToDevices("teri-1"))
        model.handle(.focusDeviceGates(FocusDeviceGatesWire(closed: [])))
        XCTAssertTrue(model.isFocusOpenToDevices("cody-1"))
    }

    func testAFocusWithADeviceAttachedSaysTheDeviceCanSendHere() {
        connect()
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: "cody-1", devices: ["iPhone"])))
        XCTAssertEqual(model.presenceLabel(for: "cody-1"), "iPhone can send here")
        XCTAssertNil(model.presenceLabel(for: "teri-1"))
    }

    func testTheLabelGoesWhenTheDeviceListIsEmptied() {
        connect()
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: "cody-1", devices: ["iPhone"])))
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: "cody-1", devices: [])))
        XCTAssertNil(model.presenceLabel(for: "cody-1"))
    }
}

// MARK: - Connecting, and what a connection's daemon said

extension DeviceAdminModelActTests {

    func testConnectingAsksTheDaemonForItsAcceptancesWithoutAnyoneOpeningTheWindow() {
        connectRaw()
        XCTAssertEqual(transport.calls, [.acceptancesGet("r1")])
    }

    func testAfterReconnectingTheDaemonsSwitchedOffFocusIsShownAsSwitchedOff() {
        connectRaw()
        XCTAssertFalse(model.canSwitchFocusSend, "nothing is known until the daemon answers")
        gates(closed: ["cody-1"])   // the daemon's answer to the ask connecting made
        XCTAssertFalse(model.isFocusOpenToDevices("cody-1"))
        XCTAssertTrue(model.isFocusOpenToDevices("teri-1"))
        XCTAssertTrue(model.canSwitchFocusSend)
    }

    func testConnectingToADaemonWithoutDevicesSupportSendsNothing() {
        connectRaw(devicesSupported: false)
        XCTAssertTrue(transport.calls.isEmpty)
    }

    func testTheSwitchIsNotOfferedAndSendsNothingUntilTheDaemonHasSentItsGates() {
        connect()
        XCTAssertFalse(model.canSwitchFocusSend)
        model.setFocusSend(tag: "cody-1", open: false, gesture: human)
        XCTAssertTrue(transport.calls.isEmpty, "the Mac does not know yet what to switch")
        gates()
        XCTAssertTrue(model.canSwitchFocusSend)
        model.setFocusSend(tag: "cody-1", open: false, gesture: human)
        XCTAssertEqual(transport.calls, [.focusSend(request: "r1", tag: "cody-1", open: false)])
    }

    func testLosingTheConnectionForgetsWhatTheDaemonSaid() {
        connectRaw()
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: "cody-1", devices: ["iPhone"])))
        gates(closed: ["teri-1"])
        acceptances(pending: [entry("d1")], accepted: [entry("d2", key: "k2")])
        XCTAssertEqual(model.presenceLabel(for: "cody-1"), "iPhone can send here")

        model.connectionChanged(connected: false, devicesSupported: false)

        XCTAssertNil(model.presenceLabel(for: "cody-1"), "a stale \"iPhone can send here\" does not outlive the connection")
        XCTAssertTrue(model.presence.isEmpty)
        XCTAssertTrue(model.closedFocuses.isEmpty)
        XCTAssertTrue(model.isFocusOpenToDevices("teri-1"))
        XCTAssertNil(model.acceptances)
        XCTAssertFalse(model.canSwitchFocusSend)
        XCTAssertNil(model.deviceLine(for: "cody-1"))
    }

    func testLosingTheConnectionForgetsRefusalsAndTheActivityOutcome() {
        connect()
        gates()
        acceptances(pending: [entry("d1")])
        model.accept(deviceId: "d1", keyId: "k1", gesture: human)
        adminError("not_permitted", request: "r1")
        model.setFocusSend(tag: "cody-1", open: false, gesture: human)
        adminError("not_available", request: "r2")
        model.requestActivity()
        adminError("io_error", request: "r3")
        transport.sends = false
        model.accept(deviceId: "d9", keyId: "k9", gesture: human)   // sends nothing: the window says so
        XCTAssertFalse(model.acceptNotices.isEmpty)
        XCTAssertFalse(model.focusNotices.isEmpty)
        XCTAssertEqual(model.activityLoad, .couldNotRead)
        XCTAssertNotNil(model.acceptNotice)

        model.connectionChanged(connected: false, devicesSupported: false)

        XCTAssertTrue(model.acceptNotices.isEmpty)
        XCTAssertTrue(model.focusNotices.isEmpty)
        XCTAssertNil(model.acceptNotice)
        XCTAssertEqual(model.activityLoad, .notAsked)
    }

    func testReconnectingAsksAgainAndTheNewAnswerFillsInWhatIsKnown() {
        connectRaw()
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: "cody-1", devices: ["iPhone"])))
        model.connectionChanged(connected: false, devicesSupported: false)
        transport.calls.removeAll()

        connectRaw()

        XCTAssertEqual(transport.calls.count, 1)
        guard case .acceptancesGet = transport.calls[0] else { return XCTFail("expected an acceptances ask, got \(transport.calls)") }
        XCTAssertNil(model.presenceLabel(for: "cody-1"), "nothing is believed until the new connection says it")
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: "cody-1", devices: ["iPad"])))
        gates(closed: ["teri-1"])
        XCTAssertEqual(model.presenceLabel(for: "cody-1"), "iPad can send here")
        XCTAssertFalse(model.isFocusOpenToDevices("teri-1"))
        XCTAssertTrue(model.canSwitchFocusSend)
    }

    func testAMacThatIsNotASatelliteRefusingTheConnectTimeAskIsSaidNowhere() {
        connectRaw()
        adminError("not_a_satellite", request: "r1")
        XCTAssertTrue(model.acceptNotices.isEmpty)
        XCTAssertTrue(model.focusNotices.isEmpty)
        XCTAssertNil(model.acceptNotice)
        XCTAssertNil(model.gestureNotice)
        XCTAssertNil(model.lastError)
        XCTAssertEqual(model.activityLoad, .notAsked)
        XCTAssertEqual(model.pair, .idle)
        XCTAssertFalse(model.canSwitchFocusSend, "no gates ever came, so the switch is never offered")
    }

    func testARefusalOfARequestThisModelNeverTrackedIsSaidNowhere() {
        connect()
        adminError("not_a_satellite", request: "somebody-elses")
        adminError("not_saved", request: "")
        XCTAssertTrue(model.acceptNotices.isEmpty)
        XCTAssertTrue(model.focusNotices.isEmpty)
        XCTAssertEqual(model.activityLoad, .notAsked)
    }

    func testTheWindowOpeningAsksAgainAndItsRefusalIsAlsoSilent() {
        connect()
        model.requestAcceptances()
        adminError("not_a_satellite", request: "r1")
        XCTAssertTrue(model.acceptNotices.isEmpty)
        XCTAssertNil(model.acceptNotice)
    }
}

// MARK: - What a focus says above its composer

extension DeviceAdminModelActTests {

    func testAFocusSwitchedOffForDevicesSaysNoDeviceCanSendThere() {
        connect()
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: "cody-1", devices: ["iPhone"])))
        gates(closed: ["cody-1"])
        XCTAssertNil(model.presenceLabel(for: "cody-1"), "they cannot send there, whoever is attached")
        XCTAssertNil(model.deviceLine(for: "cody-1"))
        gates(closed: [])
        XCTAssertEqual(model.presenceLabel(for: "cody-1"), "iPhone can send here")
    }

    func testTheLineIsJustWhoCanSendWhenNothingWasRefused() {
        connect()
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: "cody-1", devices: ["iPhone"])))
        XCTAssertEqual(model.deviceLine(for: "cody-1"), "iPhone can send here")
        XCTAssertNil(model.deviceLine(for: "teri-1"))
    }

    func testTheLineLeadsWithWhatBecameOfTheSwitchThenWhoCanSend() {
        connect()
        gates()
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: "cody-1", devices: ["iPhone"])))
        model.setFocusSend(tag: "cody-1", open: false, gesture: human)
        adminError("not_available", request: "r1")
        let notice = DeviceAdminCopy.focusSwitchRefused("not_available")
        XCTAssertEqual(model.deviceLine(for: "cody-1"), notice + " \u{00B7} iPhone can send here")
    }

    func testTheLineIsJustTheNoticeWhenNoDeviceIsAttached() {
        connect()
        gates()
        model.setFocusSend(tag: "cody-1", open: false, gesture: human)
        adminError("not_available", request: "r1")
        XCTAssertEqual(model.deviceLine(for: "cody-1"), DeviceAdminCopy.focusSwitchRefused("not_available"))
    }
}

// MARK: - Accept and Stop accepting are refused

extension DeviceAdminModelActTests {

    private func askToAccept(_ id: String = "d1", key: String = "k1", name: String = "Ada's iPhone") {
        acceptances(pending: [entry(id, name, key: key)])
        model.accept(deviceId: id, keyId: key, gesture: human)
    }

    private func askToStopAccepting(_ id: String = "d1", key: String = "k1", name: String = "Ada's iPhone") {
        acceptances(accepted: [entry(id, name, key: key)])
        model.stopAccepting(deviceId: id, gesture: human)
    }

    private func assertAcceptRefusal(_ reason: String, saying phrase: String, accepting: Bool,
                                     file: StaticString = #filePath, line: UInt = #line) {
        connect()
        if accepting { askToAccept() } else { askToStopAccepting() }
        adminError(reason, request: "r1")
        guard let notice = model.acceptNotices["d1"] else {
            return XCTFail("a refused \(accepting ? "Accept" : "Stop accepting") (\(reason)) must be shown", file: file, line: line)
        }
        XCTAssertEqual(notice.text, DeviceAdminCopy.acceptRefused(reason, name: "Ada's iPhone"), file: file, line: line)
        XCTAssertTrue(notice.text.lowercased().contains(phrase.lowercased()), "\(reason): \(notice.text)", file: file, line: line)
        XCTAssertFalse(notice.unsaved, "a refusal is not an unsaved change", file: file, line: line)
        XCTAssertNil(notice.retry, "a refusal offers no retry", file: file, line: line)
        XCTAssertNil(model.lastError, "an acceptance refusal is not a connection failure", file: file, line: line)
        XCTAssertEqual(model.pair, .idle, file: file, line: line)
    }

    func testAcceptRefusedBecauseTheKeyChangedSaysSoAndFetchesTheCurrentOne() {
        assertAcceptRefusal("key_changed", saying: "key changed", accepting: true)
        XCTAssertEqual(transport.calls.count, 2)
        XCTAssertEqual(transport.calls.last, .acceptancesGet("r2"), "the row on screen is stale: ask for the current one")
    }

    func testAcceptRefusedBecauseTheDeviceLeftTheRosterSaysSoAndFetchesTheCurrentList() {
        assertAcceptRefusal("not_in_roster", saying: "not on your server's list", accepting: true)
        XCTAssertEqual(transport.calls.last, .acceptancesGet("r2"))
    }

    func testAcceptRefusedAsNotAcceptedSaysSo() {
        assertAcceptRefusal("not_accepted", saying: "not accepted", accepting: true)
        XCTAssertEqual(transport.calls.count, 1, "no fresh ask for this one")
    }

    func testAcceptRefusedBecauseThisWindowMayNotSaysToReopenNostromo() {
        assertAcceptRefusal("not_permitted", saying: "reopen nostromo", accepting: true)
        XCTAssertEqual(transport.calls.count, 1)
    }

    func testAcceptRefusedOnAMacThatIsNotASatelliteSaysSo() {
        assertAcceptRefusal("not_a_satellite", saying: "not one of your satellites", accepting: true)
    }

    func testAcceptRefusedAsNotAvailableSaysSo() {
        assertAcceptRefusal("not_available", saying: "not available", accepting: true)
    }

    func testAcceptRefusedForAReasonThisBuildDoesNotKnowStillSaysNothingWasChanged() {
        assertAcceptRefusal("disk_on_fire", saying: "disk on fire", accepting: true)
        XCTAssertTrue(model.acceptNotices["d1"]?.text.contains("Nothing was changed") == true)
    }

    func testStopAcceptingRefusedAsNotAcceptedSaysThereWasNothingToStop() {
        assertAcceptRefusal("not_accepted", saying: "nothing to stop", accepting: false)
    }

    func testStopAcceptingRefusedAsNotPermittedSaysToReopenNostromo() {
        assertAcceptRefusal("not_permitted", saying: "reopen nostromo", accepting: false)
    }

    func testStopAcceptingRefusedOnAMacThatIsNotASatelliteSaysSo() {
        assertAcceptRefusal("not_a_satellite", saying: "not one of your satellites", accepting: false)
    }

    func testStopAcceptingRefusedAsNotAvailableSaysSo() {
        assertAcceptRefusal("not_available", saying: "not available", accepting: false)
    }

    func testStopAcceptingRefusedForAReasonThisBuildDoesNotKnowStillSaysNothingWasChanged() {
        assertAcceptRefusal("disk_on_fire", saying: "disk on fire", accepting: false)
        XCTAssertTrue(model.acceptNotices["d1"]?.text.contains("Nothing was changed") == true)
    }

    func testARefusalIsOnlyForTheDeviceThatWasAskedAbout() {
        connect()
        acceptances(pending: [entry("d1"), entry("d2", "Ada's iPad", key: "k2")])
        model.accept(deviceId: "d1", keyId: "k1", gesture: human)
        adminError("not_permitted", request: "r1")
        XCTAssertNotNil(model.acceptNotices["d1"])
        XCTAssertNil(model.acceptNotices["d2"])
    }

    func testTheNextAttemptForTheDeviceClearsItsRefusal() {
        connect()
        askToAccept()
        adminError("not_permitted", request: "r1")
        XCTAssertNotNil(model.acceptNotices["d1"])
        model.accept(deviceId: "d1", keyId: "k1", gesture: human)
        XCTAssertNil(model.acceptNotices["d1"])
    }

    func testASuccessfulReplyForTheRequestClearsTheDevicesNotice() {
        connect()
        askToAccept()                                                   // r1
        model.accept(deviceId: "d1", keyId: "k1", gesture: human)       // r2, sent before r1's answer came back
        adminError("key_changed", request: "r1")
        XCTAssertNotNil(model.acceptNotices["d1"])

        model.handle(.deviceActAcceptances(DeviceActAcceptancesWire(
            requestId: "r2", pending: [], accepted: [entry("d1")])))

        XCTAssertNil(model.acceptNotices["d1"])
    }

    func testStopAcceptingNotSavedKeepsAnUnsavedNoticeEvenThoughTheDaemonAlreadyBroadcastTheDeviceGone() {
        connect()
        askToStopAccepting()                                            // r1
        // The daemon changed its answer in memory and told every connection (no request id) ...
        acceptances(pending: [], accepted: [])
        XCTAssertNil(model.acceptNotices["d1"], "nothing is wrong yet")
        // ... then told this one it could not write that down.
        adminError("not_saved", request: "r1")

        let notice = model.acceptNotices["d1"]
        XCTAssertEqual(notice?.unsaved, true)
        XCTAssertTrue(notice?.text.contains("could not save") == true, notice?.text ?? "nil")
        XCTAssertTrue(notice?.text.contains("restarts") == true, notice?.text ?? "nil")
        XCTAssertNil(notice?.retry, "there is nothing to accept again: the device is not accepted right now")
    }

    func testAcceptNotSavedKeepsAnUnsavedNoticeThatOffersTryAgainForTheSameKey() {
        connect()
        askToAccept("d1", key: "k-seen")                                // r1
        acceptances(pending: [], accepted: [entry("d1", key: "k-seen")])   // the daemon's broadcast
        adminError("not_saved", request: "r1")

        let notice = model.acceptNotices["d1"]
        XCTAssertEqual(notice?.unsaved, true)
        XCTAssertTrue(notice?.text.contains("could not save") == true, notice?.text ?? "nil")
        XCTAssertTrue(notice?.text.contains("restarts") == true, notice?.text ?? "nil")
        XCTAssertEqual(notice?.retry, DeviceAdminModel.ActNotice.Retry(deviceId: "d1", keyId: "k-seen"))
    }

    func testTryAgainSendsTheSameAcceptAgainWithTheSameKeyAndClearsTheNotice() throws {
        connect()
        askToAccept("d1", key: "k-seen")
        adminError("not_saved", request: "r1")
        let retry = try XCTUnwrap(model.acceptNotices["d1"]?.retry)
        transport.calls.removeAll()

        model.retryAccept(retry, gesture: human)

        XCTAssertEqual(transport.calls, [.accept(request: "r2", deviceId: "d1", keyId: "k-seen", accept: true)])
        XCTAssertNil(model.acceptNotices["d1"])
    }

    func testTryAgainNeedsAPerson() throws {
        connect()
        askToAccept("d1", key: "k-seen")
        adminError("not_saved", request: "r1")
        let retry = try XCTUnwrap(model.acceptNotices["d1"]?.retry)
        transport.calls.removeAll()

        model.retryAccept(retry, gesture: notHuman)

        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertNotNil(model.gestureNotice)
        XCTAssertNotNil(model.acceptNotices["d1"], "the notice stays until a person tries again")
    }

    func testAnAcceptanceRefusalDoesNotDisturbPairingOrRevokeErrors() {
        connect()
        model.beginPairing(gesture: human)                              // r1: a pairing request
        askToAccept()                                                   // r2
        adminError("not_permitted", request: "r2")
        XCTAssertEqual(model.pair, .issuing, "the pairing request is not the acceptance's")
        adminError("server_unreachable", request: "r1")
        XCTAssertEqual(model.pair, .blocked)
        XCTAssertEqual(model.lastError, "server_unreachable")
    }
}

// MARK: - The per-focus switch is refused

extension DeviceAdminModelActTests {

    private func switchFocus(open: Bool) {
        connect()
        gates(closed: open ? ["cody-1"] : [])
        model.setFocusSend(tag: "cody-1", open: open, gesture: human)
    }

    func testAFocusSwitchRefusedForEachReasonIsSaidForThatFocus() {
        let reasons: [(reason: String, phrase: String)] = [
            ("not_permitted", "reopen nostromo"),
            ("not_a_satellite", "not one of your satellites"),
            ("not_available", "not available"),
            ("disk_on_fire", "disk on fire"),
        ]
        for (reason, phrase) in reasons {
            setUp()
            switchFocus(open: false)
            adminError(reason, request: "r1")
            guard let notice = model.focusNotices["cody-1"] else { XCTFail("\(reason): no notice"); continue }
            XCTAssertEqual(notice.text, DeviceAdminCopy.focusSwitchRefused(reason), reason)
            XCTAssertTrue(notice.text.lowercased().contains(phrase), "\(reason): \(notice.text)")
            XCTAssertFalse(notice.unsaved, reason)
            XCTAssertNil(model.focusNotices["teri-1"], "only the focus that was switched")
            XCTAssertNil(model.lastError, reason)
        }
    }

    func testAFocusSwitchOffThatWasNotSavedSaysItHoldsOnlyUntilTheDaemonRestarts() {
        switchFocus(open: false)
        adminError("not_saved", request: "r1")
        let notice = model.focusNotices["cody-1"]
        XCTAssertEqual(notice?.unsaved, true)
        XCTAssertEqual(notice?.text, DeviceAdminCopy.focusNotSaved(open: false))
        XCTAssertTrue(notice?.text.contains("restarts") == true)
    }

    func testAFocusSwitchOnThatWasNotSavedSaysItWithTheWordsForOn() {
        switchFocus(open: true)
        adminError("not_saved", request: "r1")
        let notice = model.focusNotices["cody-1"]
        XCTAssertEqual(notice?.unsaved, true)
        XCTAssertEqual(notice?.text, DeviceAdminCopy.focusNotSaved(open: true))
        XCTAssertNotEqual(DeviceAdminCopy.focusNotSaved(open: true), DeviceAdminCopy.focusNotSaved(open: false),
                          "switching on and switching off are not the same sentence")
    }

    func testTheGatesFrameTheDaemonBroadcastsBeforeItsNotSavedErrorDoesNotLoseTheNotice() {
        switchFocus(open: false)
        gates(closed: ["cody-1"])               // the daemon broadcast the new switch first ...
        adminError("not_saved", request: "r1")  // ... then said it could not write it down
        XCTAssertEqual(model.focusNotices["cody-1"]?.unsaved, true)
        XCTAssertFalse(model.isFocusOpenToDevices("cody-1"), "the switch itself holds, in memory")
    }

    func testTheNotSavedErrorFollowedByTheBroadcastGatesFrameKeepsTheNoticeToo() {
        // The broadcast and the reply travel different channels, so either can arrive first.
        switchFocus(open: false)
        adminError("not_saved", request: "r1")
        gates(closed: ["cody-1"])
        XCTAssertEqual(model.focusNotices["cody-1"]?.unsaved, true, "a gates frame is not proof the change was saved")
    }

    func testTheNextSwitchAttemptClearsTheFocusNotice() {
        switchFocus(open: false)
        adminError("not_permitted", request: "r1")
        XCTAssertNotNil(model.focusNotices["cody-1"])
        model.setFocusSend(tag: "cody-1", open: false, gesture: human)
        XCTAssertNil(model.focusNotices["cody-1"])
    }

    func testAFocusSwitchThatSentNothingSaysTheMacCannotTakeItRightNow() {
        connect()
        gates()
        transport.sends = false
        model.setFocusSend(tag: "cody-1", open: false, gesture: human)
        XCTAssertEqual(model.focusNotices["cody-1"]?.text, DeviceAdminCopy.cantAcceptHere)
    }
}

// MARK: - The Device activity query

extension DeviceAdminModelActTests {

    private func activityFrame(request: String, _ entries: [DeviceActivityEntryWire]) {
        model.handle(.deviceActivity(DeviceActivityWire(requestId: request, entries: entries)))
    }

    func testTheActivityIsLoadedOnceTheDaemonAnswers() {
        connect()
        XCTAssertEqual(model.activityLoad, .notAsked)
        model.requestActivity()
        activityFrame(request: "r1", [activity("d1", "Ada's iPhone", at: 10)])
        XCTAssertEqual(model.activityLoad, .loaded)
        XCTAssertEqual(model.visibleActivity.count, 1)
    }

    func testAnEmptyActivityAnswerIsLoadedAndMeansNone() {
        connect()
        model.requestActivity()
        activityFrame(request: "r1", [])
        XCTAssertEqual(model.activityLoad, .loaded)
        XCTAssertTrue(model.visibleActivity.isEmpty)
    }

    func testAnActivityQueryTheMacDoesNotKeepIsNotAvailable() {
        connect()
        model.requestActivity()
        adminError("not_available", request: "r1")
        XCTAssertEqual(model.activityLoad, .notAvailable)
    }

    func testAnActivityQueryRefusedForAnyOtherReasonCouldNotBeRead() {
        for reason in ["not_permitted", "not_a_satellite", "io_error", "disk_on_fire"] {
            setUp()
            connect()
            model.requestActivity()
            adminError(reason, request: "r1")
            XCTAssertEqual(model.activityLoad, .couldNotRead, reason)
        }
    }

    func testAnActivityQueryThatSentNothingCouldNotBeRead() {
        connect()
        transport.sends = false
        model.requestActivity()
        XCTAssertEqual(model.activityLoad, .couldNotRead)
    }

    func testWithoutDevicesSupportTheActivityIsNotAvailable() {
        connectRaw(devicesSupported: false)
        transport.sends = false     // a transport with nothing to send to
        model.requestActivity()
        XCTAssertEqual(model.activityLoad, .notAvailable)
    }

    func testAFailedRefreshKeepsTheEarlierRowsAndSaysTheyMayBeOutOfDate() {
        connect()
        model.requestActivity()
        activityFrame(request: "r1", [activity("d1", "Ada's iPhone", at: 10), activity("d1", "Ada's iPhone", at: 20)])
        model.requestActivity()
        adminError("io_error", request: "r2")
        XCTAssertEqual(model.activityLoad, .couldNotRead)
        XCTAssertEqual(model.visibleActivity.count, 2, "the earlier rows stay")
    }

    func testARefreshThatWorksAfterAFailureIsLoadedAgain() {
        connect()
        model.requestActivity()
        adminError("io_error", request: "r1")
        model.requestActivity()
        activityFrame(request: "r2", [])
        XCTAssertEqual(model.activityLoad, .loaded)
    }

    func testTwoLinesThatShareATimeADeviceAndAKindWithNoActionIdStillGetDistinctRows() {
        connect()
        let at = Date(timeIntervalSince1970: 1_800_000_100)
        let first = DeviceActivityEntryWire(ts: at, deviceId: "d1", deviceName: "Ada's iPhone", kind: "refused_action",
                                            actionId: "", reason: "rate_limited")
        let second = DeviceActivityEntryWire(ts: at, deviceId: "d1", deviceName: "Ada's iPhone", kind: "refused_action",
                                             actionId: "", reason: "focus_closed")
        XCTAssertEqual(first.id, second.id, "the premise: the entries' own ids collide")
        model.requestActivity()
        activityFrame(request: "r1", [first, second])

        let rows = model.visibleActivityRows
        XCTAssertEqual(rows.count, 2)
        XCTAssertEqual(Set(rows.map(\.id)).count, 2, "a table cannot hold two rows with one id")
        XCTAssertEqual(Set(rows.compactMap(\.entry.reason)), ["rate_limited", "focus_closed"])
    }
}

// MARK: - Allow to act, the key's words, withdrawing a waiting raise

extension DeviceAdminModelActTests {

    func testAllowToActIsOfferedOnlyForADeviceWhoseFrameCarriedATier() {
        connect(level: "full")
        list([device("old", tier: nil), device("new", tier: "watch")])
        let old = model.devices[0], new = model.devices[1]
        XCTAssertFalse(old.advertisesTier)
        XCTAssertTrue(new.advertisesTier)
        XCTAssertFalse(model.canRaise(old), "a daemon that predates Act sends no tier, and a raise there does nothing")
        XCTAssertTrue(model.canRaise(new))
    }

    func testAllowToActIsNotOfferedBelowFullEvenWithATier() {
        connect(level: "revoke_only")
        list([device("new", tier: "watch")])
        XCTAssertFalse(model.canRaise(model.devices[0]))
    }

    func testTheKeyIsShownWithNonBreakingSpacesSoANarrowWindowNeverSplitsAGroup() {
        let text = DeviceAdminCopy.fingerprintText("4F2A 91C3 7B10 E5D2")
        XCTAssertFalse(text.contains("\u{0020}"))
        XCTAssertEqual(text.filter { $0 == "\u{00A0}" }.count, 3)
        XCTAssertEqual(text.replacingOccurrences(of: "\u{00A0}", with: " "), "4F2A 91C3 7B10 E5D2")
    }

    func testAnAcceptedDeviceSaysItIsAcceptedOnThisMacOnly() {
        let text = DeviceAdminCopy.acceptedOn(host: "sendai")
        XCTAssertTrue(text.contains("sendai"), text)
        XCTAssertTrue(text.contains("Another satellite needs its own acceptance"), text)
    }

    func testStoppingAWaitingRaiseReadsStoppingUntilTheListShowsTheDeviceOffWaiting() {
        connect()
        list([device("d1", tier: "pending")])
        model.withdrawAct(deviceId: "d1", gesture: human)
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .stopping)
        list([device("d1", tier: "pending")])   // a list that was already on its way
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .stopping)
        list([device("d1", tier: "watch")])
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .watch)
    }

    func testWithdrawingActFromADeviceAtActNeverReadsStopping() {
        connect()
        list([device("d1", tier: "act", fingerprint: "4F2A 91C3 7B10 E5D2")])
        model.withdrawAct(deviceId: "d1", gesture: human)
        XCTAssertEqual(model.actStatus(of: model.devices[0]), .act(fingerprint: "4F2A 91C3 7B10 E5D2"))
    }
}

// MARK: - The focus menu's switch

extension DeviceAdminModelActTests {

    func testTheMenuItemIsHiddenUntilTheDaemonHasSentItsGates() {
        let item = NSMenuItem(title: "Stop accepting messages from devices", action: nil, keyEquivalent: "")
        connect()
        DeviceSendMenu.configure(item, tag: "cody-1", model: model)
        XCTAssertTrue(item.isHidden)
    }

    func testAfterTheGatesTheItemIsShownAndCheckedExactlyForAFocusTheDaemonListsAsClosed() {
        let item = NSMenuItem(title: "Stop accepting messages from devices", action: nil, keyEquivalent: "")
        connect()
        gates(closed: ["cody-1"])

        DeviceSendMenu.configure(item, tag: "cody-1", model: model)
        XCTAssertFalse(item.isHidden)
        XCTAssertEqual(item.state, .on)

        DeviceSendMenu.configure(item, tag: "teri-1", model: model)
        XCTAssertFalse(item.isHidden)
        XCTAssertEqual(item.state, .off)

        gates(closed: [])
        DeviceSendMenu.configure(item, tag: "cody-1", model: model)
        XCTAssertEqual(item.state, .off, "the check follows the daemon, never the last click")
    }

    func testTheItemIsHiddenAgainOnceTheConnectionIsLost() {
        let item = NSMenuItem(title: "Stop accepting messages from devices", action: nil, keyEquivalent: "")
        connect()
        gates(closed: ["cody-1"])
        DeviceSendMenu.configure(item, tag: "cody-1", model: model)
        XCTAssertFalse(item.isHidden)

        model.connectionChanged(connected: false, devicesSupported: false)
        DeviceSendMenu.configure(item, tag: "cody-1", model: model)

        XCTAssertTrue(item.isHidden)
        XCTAssertEqual(item.state, .off)
    }
}
