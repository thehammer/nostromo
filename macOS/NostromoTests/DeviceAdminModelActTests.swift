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

    private let human = HumanGestureVerdict.human(sourcePid: nil, sourceState: nil)
    private let notHuman = HumanGestureVerdict.refused(reason: .notAUserEvent)
    private let paired = Date(timeIntervalSince1970: 1_700_000_000)

    override func setUp() {
        super.setUp()
        transport = FakeTransport()
        clock = Date(timeIntervalSince1970: 1_800_000_000)
        var n = 0
        model = DeviceAdminModel(transport: transport, makeId: { n += 1; return "r\(n)" }, now: { [unowned self] in clock })
    }

    private func connect(level: String? = "full") {
        model.connectionChanged(connected: true, devicesSupported: true)
        if let level { model.handle(.deviceAdminLevel(DeviceAdminLevelWire(level: level))) }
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
        model.setFocusSend(tag: "cody-1", open: false, gesture: notHuman)
        XCTAssertEqual(transport.calls, [.focusSend(request: "r1", tag: "cody-1", open: false)])
        XCTAssertNil(model.gestureNotice)
    }

    func testOpeningAFocusToDevicesNeedsAPerson() {
        connect()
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
