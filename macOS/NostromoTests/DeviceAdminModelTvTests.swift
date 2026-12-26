import XCTest

// The Apple TV half of the Devices window: approving a TV by the code on its screen, denying it, and choosing
// what each TV shows. The model talks to a recording fake transport; frames go to `handle` the way the client
// delivers them (the goldens in tests/fixtures/tv/ are decoded by the real client first where it matters).
final class DeviceAdminModelTvTests: XCTestCase {

    // MARK: Rig

    private final class FakeTransport: DeviceAdminTransport {
        enum Call: Equatable {
            case tvRequests(String)
            case tvApprove(request: String, code: String)
            case tvDeny(request: String, code: String)
            case tvProfile(request: String, device: String)
            case tvSetLevel(request: String, device: String, host: String, tag: String?, level: String?)
        }
        var calls: [Call] = []
        func devicePairStart(requestId: String) {}
        func devicePairCancel(requestId: String, pairingId: String) {}
        func deviceList(requestId: String) {}
        func deviceRevoke(requestId: String, device: String) {}
        func deviceTvRequests(requestId: String) { calls.append(.tvRequests(requestId)) }
        func deviceTvApprove(requestId: String, code: String) { calls.append(.tvApprove(request: requestId, code: code)) }
        func deviceTvDeny(requestId: String, code: String) { calls.append(.tvDeny(request: requestId, code: code)) }
        func deviceTvProfile(requestId: String, device: String) { calls.append(.tvProfile(request: requestId, device: device)) }
        func deviceTvSetLevel(requestId: String, device: String, host: String, tag: String?, level: String?) {
            calls.append(.tvSetLevel(request: requestId, device: device, host: host, tag: tag, level: level))
        }
    }

    private var transport = FakeTransport()
    private var model: DeviceAdminModel!
    private var idCounter = 0
    private var connectingIds = false

    private let human = HumanGestureVerdict.human(sourcePid: nil, sourceState: nil)
    private let notHuman = HumanGestureVerdict.refused(reason: .notAUserEvent)
    private let wrongCode = "That code doesn't match. Check the TV."
    private let gone = "That request is gone. It may have expired or been closed."
    private let saveFailed = "The code was right but the Apple TV couldn't be saved. Try again."
    private let generic = "Couldn't finish that. Try again."

    override func setUp() {
        super.setUp()
        model = makeModel(transport)
    }

    private func makeModel(_ t: DeviceAdminTransport) -> DeviceAdminModel {
        idCounter = 0
        connectingIds = false
        return DeviceAdminModel(transport: t, makeId: { [unowned self] in
            if connectingIds { return "connect-ask" }
            idCounter += 1
            return "r\(idCounter)"
        })
    }

    /// Connects (what connecting asks for goes under the id "connect-ask" and is forgotten) and sets the level.
    private func connect(_ m: DeviceAdminModel? = nil, _ t: FakeTransport? = nil, level: String = "full") {
        let m = m ?? model!
        let t = t ?? transport
        connectingIds = true
        m.connectionChanged(connected: true, devicesSupported: true)
        connectingIds = false
        t.calls.removeAll()
        m.handle(.deviceAdminLevel(DeviceAdminLevelWire(level: level)))
    }

    private func decoded(_ json: [String: Any]) -> ServerMsg {
        let raw = try! JSONSerialization.data(withJSONObject: json)
        return NostromodClient(socketPath: "/dev/null").decode(type_: json["type"] as! String, json: json, raw: raw)
    }

    private func requestsFrame(_ names: [(String, String)], request: String = "x") -> ServerMsg {
        decoded(["type": "device_tv_requests_resp", "request_id": request,
                 "requests": names.map { ["pairing_id": $0.0, "name": $0.1, "expires_at_ms": 1_795_000_300_000] }])
    }

    private func approveResp(_ request: String, ok: Bool, error: String? = nil) -> ServerMsg {
        var json: [String: Any] = ["type": "device_tv_approve_resp", "request_id": request, "ok": ok]
        if let error { json["error"] = error }
        return decoded(json)
    }

    private func profileFrame(device: String = "dev_tv", hosts: [(String, String, Bool)] = [("host-a", "names", true)],
                              focuses: [(String, String, String)] = []) -> ServerMsg {
        decoded(["type": "device_tv_profile_resp", "request_id": "x", "device": device,
                 "hosts": hosts.map { ["host": $0.0, "level": $0.1, "default": $0.2] },
                 "focuses": focuses.map { ["host": $0.0, "tag": $0.1, "level": $0.2] }])
    }

    // MARK: Asking for the waiting TVs

    func testConnectingAsksForTheWaitingTVsOnce() {
        connectingIds = true
        model.connectionChanged(connected: true, devicesSupported: true)
        connectingIds = false
        XCTAssertEqual(transport.calls.filter { if case .tvRequests = $0 { return true } else { return false } },
                       [.tvRequests("connect-ask")])
    }

    func testAskingForRequestsSendsNothingWhileDisconnectedOrUnsupported() {
        model.requestTvRequests()
        XCTAssertTrue(transport.calls.isEmpty)
        let t = FakeTransport()
        let m = makeModel(t)
        m.connectionChanged(connected: true, devicesSupported: false)
        t.calls.removeAll()
        m.requestTvRequests()
        XCTAssertTrue(t.calls.isEmpty, "an older daemon has no TV verbs")
    }

    func testAskingForRequestsSendsOneVerbWithAFreshId() {
        connect()
        model.requestTvRequests()
        XCTAssertEqual(transport.calls, [.tvRequests("r1")])
    }

    func testTheRequestsResponseSetsTheListAndTheNextOneReplacesIt() {
        connect()
        XCTAssertTrue(model.tvRequests.isEmpty)
        model.handle(requestsFrame([("p1", "Living Room"), ("p2", "Den")]))
        XCTAssertEqual(model.tvRequests.map(\.pairingId), ["p1", "p2"])
        XCTAssertEqual(model.tvRequests.map(\.name), ["Living Room", "Den"])
        model.handle(requestsFrame([("p3", "Bedroom")]))
        XCTAssertEqual(model.tvRequests.map(\.pairingId), ["p3"])
        model.handle(requestsFrame([]))
        XCTAssertTrue(model.tvRequests.isEmpty)
    }

    func testARequestsChangedPushAsksAgainAndTheNewListReplacesTheOld() {
        connect()
        model.handle(requestsFrame([("p1", "Living Room")]))
        model.handle(.deviceTvRequestsChanged)
        XCTAssertEqual(transport.calls, [.tvRequests("r1")])
        model.handle(requestsFrame([("p2", "Den")], request: "r1"))
        XCTAssertEqual(model.tvRequests.map(\.pairingId), ["p2"])
    }

    func testASatelliteShowsNoTVsWhenThePrimaryOwnsThem() {
        connect()
        model.handle(requestsFrame([("p1", "Living Room")]))
        model.requestTvRequests()
        model.handle(.deviceAdminError(DeviceAdminErrorWire(requestId: "r1", reason: "tv_on_primary")))
        XCTAssertTrue(model.tvRequests.isEmpty)
        XCTAssertNil(model.tvNotice)
    }

    // MARK: Approve and deny

    func testApproveSendsTheCodeWithAFreshRequestId() {
        connect()
        model.approveTv(code: "123456", gesture: human)
        XCTAssertEqual(transport.calls, [.tvApprove(request: "r1", code: "123456")])
        model.approveTv(code: "000042", gesture: human)
        XCTAssertEqual(transport.calls.last, .tvApprove(request: "r2", code: "000042"), "leading zeros are kept")
    }

    func testDenySendsTheDenyVerbWithTheCode() {
        connect()
        model.denyTv(code: "654321", gesture: human)
        XCTAssertEqual(transport.calls, [.tvDeny(request: "r1", code: "654321")])
    }

    func testAMalformedCodeSendsNothingAndSaysTheCodeDoesNotMatch() {
        for bad in ["12345", "1234567", "12345a", "abcdef", "", " 123456", "123 456", "١٢٣٤٥٦"] {
            let t = FakeTransport()
            let m = makeModel(t)
            connect(m, t)
            m.approveTv(code: bad, gesture: human)
            XCTAssertTrue(t.calls.isEmpty, "approve '\(bad)' must send nothing")
            XCTAssertEqual(m.tvNotice, wrongCode, "approve '\(bad)'")

            let t2 = FakeTransport()
            let m2 = makeModel(t2)
            connect(m2, t2)
            m2.denyTv(code: bad, gesture: human)
            XCTAssertTrue(t2.calls.isEmpty, "deny '\(bad)' must send nothing")
            XCTAssertEqual(m2.tvNotice, wrongCode, "deny '\(bad)'")
        }
    }

    func testARefusedGestureSendsNothingAndSaysSo() {
        connect()
        model.approveTv(code: "123456", gesture: notHuman)
        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertNotNil(model.gestureNotice)
        let t = FakeTransport()
        let m = makeModel(t)
        connect(m, t)
        m.denyTv(code: "123456", gesture: notHuman)
        XCTAssertTrue(t.calls.isEmpty)
        XCTAssertNotNil(m.gestureNotice)
    }

    func testApproveAndDenyNeedAdminLevelFull() {
        for level in ["revoke_only", "read_only", "off"] {
            let t = FakeTransport()
            let m = makeModel(t)
            connect(m, t, level: level)
            m.approveTv(code: "123456", gesture: human)
            m.denyTv(code: "123456", gesture: human)
            XCTAssertTrue(t.calls.isEmpty, "at \(level)")
        }
    }

    // MARK: The daemon's answer

    func testEachRefusalShowsItsOwnCopy() {
        let cases: [(String, String)] = [
            ("wrong_code", wrongCode), ("not_found", gone), ("expired", gone),
            ("save_failed", saveFailed), ("something_new", generic),
        ]
        for (reason, copy) in cases {
            let t = FakeTransport()
            let m = makeModel(t)
            connect(m, t)
            m.approveTv(code: "123456", gesture: human)
            m.handle(approveResp("r1", ok: false, error: reason))
            XCTAssertEqual(m.tvNotice, copy, reason)
        }
    }

    func testDenyRefusalsShowTheSameCopy() {
        connect()
        model.denyTv(code: "123456", gesture: human)
        model.handle(approveResp("r1", ok: false, error: "wrong_code"))
        XCTAssertEqual(model.tvNotice, wrongCode)
    }

    func testAnApprovedResponseClearsTheNoticeAndAsksForTheListAgain() {
        connect()
        model.approveTv(code: "12345", gesture: human)   // malformed: leaves a notice
        XCTAssertNotNil(model.tvNotice)
        model.approveTv(code: "123456", gesture: human)
        transport.calls.removeAll()
        model.handle(approveResp("r1", ok: true))
        XCTAssertNil(model.tvNotice)
        XCTAssertEqual(transport.calls, [.tvRequests("r2")])
    }

    func testADeniedResponseClearsTheNoticeAndAsksForTheListAgain() {
        connect()
        model.approveTv(code: "abc", gesture: human)
        model.denyTv(code: "123456", gesture: human)
        transport.calls.removeAll()
        model.handle(approveResp("r1", ok: true))
        XCTAssertNil(model.tvNotice)
        XCTAssertEqual(transport.calls, [.tvRequests("r2")])
    }

    func testAResponseToARequestItDidNotSendIsIgnored() {
        connect()
        model.approveTv(code: "123456", gesture: human)
        transport.calls.removeAll()
        model.handle(approveResp("someone-else", ok: false, error: "wrong_code"))
        XCTAssertNil(model.tvNotice)
        model.handle(approveResp("someone-else", ok: true))
        XCTAssertTrue(transport.calls.isEmpty, "an ok for a stranger must not re-ask")
    }

    // MARK: What each TV shows

    func testAskingForAProfileNamesTheDevice() {
        connect()
        model.requestTvProfile(deviceId: "dev_tv")
        XCTAssertEqual(transport.calls, [.tvProfile(request: "r1", device: "dev_tv")])
    }

    func testTheProfileResponseIsKeptPerDevice() {
        connect()
        model.handle(profileFrame(device: "dev_a", hosts: [("host-a", "names", true)]))
        model.handle(profileFrame(device: "dev_b", hosts: [("host-a", "hidden", false)],
                                  focuses: [("host-a", "f1", "counts")]))
        XCTAssertEqual(model.tvProfiles["dev_a"]?.hosts.map(\.level), ["names"])
        XCTAssertEqual(model.tvProfiles["dev_a"]?.hosts.map(\.isDefault), [true])
        XCTAssertEqual(model.tvProfiles["dev_b"]?.hosts.map(\.level), ["hidden"])
        XCTAssertEqual(model.tvProfiles["dev_b"]?.focuses.map(\.tag), ["f1"])
        model.handle(profileFrame(device: "dev_a", hosts: [("host-a", "details", false)]))
        XCTAssertEqual(model.tvProfiles["dev_a"]?.hosts.map(\.level), ["details"], "a newer profile replaces the old")
        XCTAssertEqual(model.tvProfiles.count, 2)
    }

    func testSettingAHostLevelSendsHostAndLevelWithNoTag() {
        connect()
        model.setTvLevel(deviceId: "dev_tv", host: "host-a", tag: nil, level: "details", gesture: human)
        XCTAssertEqual(transport.calls, [.tvSetLevel(request: "r1", device: "dev_tv", host: "host-a", tag: nil, level: "details")])
    }

    func testSettingAFocusLevelSendsTheTagToo() {
        connect()
        model.setTvLevel(deviceId: "dev_tv", host: "host-b", tag: "focus-1", level: "counts", gesture: human)
        XCTAssertEqual(transport.calls, [.tvSetLevel(request: "r1", device: "dev_tv", host: "host-b", tag: "focus-1", level: "counts")])
    }

    func testClearingAFocusOverrideSendsTheTagWithNoLevel() {
        connect()
        model.setTvLevel(deviceId: "dev_tv", host: "host-b", tag: "focus-1", level: nil, gesture: human)
        XCTAssertEqual(transport.calls, [.tvSetLevel(request: "r1", device: "dev_tv", host: "host-b", tag: "focus-1", level: nil)])
    }

    func testRestoringAHostDefaultSendsNeitherTagNorLevel() {
        connect()
        model.setTvLevel(deviceId: "dev_tv", host: "host-a", tag: nil, level: nil, gesture: human)
        XCTAssertEqual(transport.calls, [.tvSetLevel(request: "r1", device: "dev_tv", host: "host-a", tag: nil, level: nil)])
    }

    func testSettingALevelNeedsAHumanGestureAndAdminLevelFull() {
        connect()
        model.setTvLevel(deviceId: "dev_tv", host: "host-a", tag: nil, level: "names", gesture: notHuman)
        XCTAssertTrue(transport.calls.isEmpty)
        XCTAssertNotNil(model.gestureNotice)
        for level in ["revoke_only", "read_only", "off"] {
            let t = FakeTransport()
            let m = makeModel(t)
            connect(m, t, level: level)
            m.setTvLevel(deviceId: "dev_tv", host: "host-a", tag: nil, level: "names", gesture: human)
            XCTAssertTrue(t.calls.isEmpty, "at \(level)")
        }
    }

    func testTheResponseToASetLevelIsTheStoredProfile() {
        connect()
        model.setTvLevel(deviceId: "dev_tv", host: "host-a", tag: nil, level: "hidden", gesture: human)
        model.handle(profileFrame(device: "dev_tv", hosts: [("host-a", "hidden", false)]))
        XCTAssertEqual(model.tvProfiles["dev_tv"]?.hosts.first?.level, "hidden")
    }

    // MARK: No Act control for an Apple TV

    func testAnAppleTVCannotBeRaisedEvenWithAWatchTierAtAdminFull() {
        connect()
        let tv = DeviceSummary(id: "dev_t", name: "Living Room", kind: "appletv", pairedAt: Date(), tier: "watch")
        let phone = DeviceSummary(id: "dev_p", name: "iPhone", kind: "iphone", pairedAt: Date(), tier: "watch")
        XCTAssertTrue(model.canRaise(phone), "the same tier and level lets a phone be raised")
        XCTAssertFalse(model.canRaise(tv))
        XCTAssertFalse(tv.canHoldAct)
    }

    // MARK: The server fingerprint shown beside the code

    private func pairingFrame(fingerprint: String?) -> ServerMsg {
        var json: [String: Any] = ["type": "device_pairing", "request_id": "r1", "pairing_id": "p1", "code": "123456",
                                   "server_url": "nostromo://pair?v=1&host=h&port=7&code=123456",
                                   "expires_at": "2026-11-25T12:05:00Z"]
        if let fingerprint { json["server_fingerprint"] = fingerprint }
        return decoded(json)
    }

    private func uplink(_ s: UplinkSecurity, fingerprint: String?) -> ServerMsg {
        .uplinkSecurityState(UplinkSecurityStateWire(host: "h", uplinkSecurity: s, serverFingerprint: fingerprint))
    }

    func testTheFingerprintIsNilUntilOneIsKnown() {
        connect()
        XCTAssertNil(model.serverFingerprint)
    }

    func testAPinnedUplinkFingerprintWinsOverThePairingFrames() {
        connect()
        model.beginPairing(gesture: human)
        model.handle(pairingFrame(fingerprint: "AAAA BBBB"))
        XCTAssertEqual(model.serverFingerprint, "AAAA BBBB")
        model.handle(uplink(.pinned, fingerprint: "1111 2222"))
        XCTAssertEqual(model.serverFingerprint, "1111 2222")
    }

    func testAnUplinkThatIsNotPinnedDoesNotSupplyTheFingerprint() {
        connect()
        model.handle(uplink(.publicRoots, fingerprint: "1111 2222"))
        XCTAssertNil(model.serverFingerprint)
        model.handle(uplink(.pinned, fingerprint: nil))
        XCTAssertNil(model.serverFingerprint)
    }

    func testThePairingFramesFingerprintIsUsedWithoutAPinAndStaysAfterPairingEnds() {
        connect()
        model.beginPairing(gesture: human)
        model.handle(pairingFrame(fingerprint: "AAAA BBBB"))
        XCTAssertEqual(model.serverFingerprint, "AAAA BBBB")
        model.handle(.devicePairOutcome(DevicePairOutcomeWire(pairingId: "p1", outcome: .cancelled, name: nil)))
        XCTAssertEqual(model.serverFingerprint, "AAAA BBBB")
    }
}
