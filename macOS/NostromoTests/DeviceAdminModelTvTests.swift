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
                              focuses: [(String, String, String)] = [], request: String = "x") -> ServerMsg {
        decoded(["type": "device_tv_profile_resp", "request_id": request, "device": device,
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

    func testOnlyThePinnedUplinkKeyIsTheServerFingerprint() {
        connect()
        model.beginPairing(gesture: human)
        model.handle(pairingFrame(fingerprint: "AAAA BBBB"))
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

    func testAPairingFramesFingerprintIsNeverTheServerFingerprint() {
        connect()
        model.beginPairing(gesture: human)
        model.handle(pairingFrame(fingerprint: "AAAA BBBB"))
        XCTAssertNil(model.serverFingerprint)
        model.handle(.devicePairOutcome(DevicePairOutcomeWire(pairingId: "p1", outcome: .cancelled, name: nil)))
        XCTAssertNil(model.serverFingerprint)
    }

    func testTheFingerprintIsForgottenOnDisconnect() {
        connect()
        model.handle(uplink(.pinned, fingerprint: "1111 2222"))
        model.connectionChanged(connected: false, devicesSupported: false)
        XCTAssertNil(model.serverFingerprint)
        connect()
        XCTAssertNil(model.serverFingerprint, "the new daemon has not said yet")
    }

    func testWithNoKeyTheCopySaysItIsNotAvailableHereAndHowToReadIt() {
        let line = DeviceAdminCopy.tvCheckKey(nil)
        XCTAssertTrue(line.contains("Server key"), line)
        XCTAssertTrue(line.contains("available on this Mac"), line)
        XCTAssertTrue(line.contains("nostromo tls show"), line)
    }

    // MARK: Return never approves

    /// An app source file without its whole-line comments, so a comment may name what is banned.
    private func appSource(_ path: String) throws -> String {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Nostromo")
            .appendingPathComponent(path)
        return try String(contentsOf: url, encoding: .utf8)
            .split(separator: "\n", omittingEmptySubsequences: false)
            .filter { !$0.trimmingCharacters(in: .whitespaces).hasPrefix("//") }
            .joined(separator: "\n")
    }

    func testNoKeyPressCanApproveOrDenyFromTheTVSections() throws {
        let source = try appSource("UI/DevicesTvSections.swift")
        XCTAssertTrue(source.contains("Approve"), "the scan must have read the view")
        for banned in [".onSubmit", ".keyboardShortcut(", ".onKeyPress", ".defaultAction", "onCommit"] {
            XCTAssertFalse(source.contains(banned), "\(banned) would let a key press act on a TV request")
        }
    }

    func testTheDevicesWindowHasNoDefaultButtonAndNoShortcutButCancel() throws {
        let source = try appSource("UI/DevicesWindow.swift")
        XCTAssertTrue(source.contains("TvWaitingSection"), "the scan must have read the window")
        XCTAssertFalse(source.contains(".defaultAction"))
        let shortcuts = source.components(separatedBy: ".keyboardShortcut(").count
        let cancels = source.components(separatedBy: ".keyboardShortcut(.cancelAction)").count
        XCTAssertEqual(shortcuts, cancels, "the only shortcut allowed in this window is Cancel")
    }

    // MARK: One decision per code

    private func press(_ m: DeviceAdminModel, _ code: String, deny: Bool) {
        if deny { m.denyTv(code: code, gesture: human) } else { m.approveTv(code: code, gesture: human) }
    }

    private func decisions(_ t: FakeTransport) -> [FakeTransport.Call] {
        t.calls.filter {
            switch $0 {
            case .tvApprove, .tvDeny: return true
            default: return false
            }
        }
    }

    private func requestId(_ call: FakeTransport.Call?) throws -> String {
        switch try XCTUnwrap(call) {
        case .tvRequests(let id): return id
        case .tvApprove(let id, _), .tvDeny(let id, _): return id
        case .tvProfile(let id, _): return id
        case .tvSetLevel(let id, _, _, _, _): return id
        }
    }

    /// A fresh connected model and its transport.
    private func connected() -> (DeviceAdminModel, FakeTransport) {
        let t = FakeTransport()
        let m = makeModel(t)
        connect(m, t)
        return (m, t)
    }

    func testTwoQuickPressesSendOneRequestAndLeaveNoNotice() throws {
        for deny in [false, true] {
            let (m, t) = connected()
            XCTAssertFalse(m.isTvDecisionPending(code: "123456"))
            press(m, "123456", deny: deny)
            XCTAssertTrue(m.isTvDecisionPending(code: "123456"))
            press(m, "123456", deny: deny)
            press(m, "123456", deny: !deny)
            XCTAssertEqual(decisions(t).count, 1, "deny=\(deny): one request for one unanswered code")
            m.handle(approveResp(try requestId(decisions(t).first), ok: true))
            XCTAssertNil(m.tvNotice, "deny=\(deny)")
        }
    }

    func testAnotherCodeStillSendsWhileOneIsUnanswered() {
        let (m, t) = connected()
        press(m, "123456", deny: false)
        XCTAssertFalse(m.isTvDecisionPending(code: "654321"))
        press(m, "654321", deny: false)
        XCTAssertEqual(decisions(t).count, 2)
    }

    func testAPressThatSendsNothingLeavesNoCodePending() {
        connect()
        model.approveTv(code: "123456", gesture: notHuman)
        XCTAssertFalse(model.isTvDecisionPending(code: "123456"))
        model.approveTv(code: "12345", gesture: human)
        XCTAssertFalse(model.isTvDecisionPending(code: "12345"))
    }

    func testAListThatArrivesBeforeTheAnswerDoesNotReleaseTheCode() {
        let (m, t) = connected()
        press(m, "123456", deny: false)
        m.handle(requestsFrame([("p1", "Living Room")]))
        press(m, "123456", deny: false)
        XCTAssertTrue(m.isTvDecisionPending(code: "123456"))
        XCTAssertEqual(decisions(t).count, 1)
    }

    func testAfterAnOkTheCodeStaysPendingUntilTheNextList() throws {
        for deny in [false, true] {
            let (m, t) = connected()
            press(m, "123456", deny: deny)
            m.handle(approveResp(try requestId(decisions(t).first), ok: true))
            XCTAssertTrue(m.isTvDecisionPending(code: "123456"), "the row is still on screen (deny=\(deny))")
            press(m, "123456", deny: deny)
            XCTAssertEqual(decisions(t).count, 1, "deny=\(deny)")
            m.handle(requestsFrame([]))
            XCTAssertFalse(m.isTvDecisionPending(code: "123456"), "deny=\(deny)")
        }
    }

    func testARefusalReleasesTheCode() throws {
        for deny in [false, true] {
            for reason in ["wrong_code", "not_found", "expired", "save_failed", "something_new"] {
                let (m, t) = connected()
                press(m, "123456", deny: deny)
                m.handle(approveResp(try requestId(decisions(t).first), ok: false, error: reason))
                XCTAssertFalse(m.isTvDecisionPending(code: "123456"), "\(reason) deny=\(deny)")
                press(m, "123456", deny: deny)
                XCTAssertEqual(decisions(t).count, 2, "\(reason) deny=\(deny): the person may try again")
            }
        }
    }

    func testAnAdminErrorForTheRequestReleasesTheCode() throws {
        for deny in [false, true] {
            for reason in ["devices_unavailable", "tv_on_primary"] {
                let (m, t) = connected()
                press(m, "123456", deny: deny)
                let id = try requestId(decisions(t).first)
                m.handle(.deviceAdminError(DeviceAdminErrorWire(requestId: id, reason: reason)))
                XCTAssertFalse(m.isTvDecisionPending(code: "123456"), "\(reason) deny=\(deny)")
                press(m, "123456", deny: deny)
                XCTAssertEqual(decisions(t).count, 2, "\(reason) deny=\(deny)")
            }
        }
    }

    func testDisconnectingReleasesTheCode() {
        for deny in [false, true] {
            let (m, t) = connected()
            press(m, "123456", deny: deny)
            m.connectionChanged(connected: false, devicesSupported: false)
            XCTAssertFalse(m.isTvDecisionPending(code: "123456"))
            connect(m, t)
            press(m, "123456", deny: deny)
            XCTAssertEqual(decisions(t).count, 1, "connect() cleared the log; this is the new press")
        }
    }

    func testALateOkClearsTheNoticeLeftByAnotherPress() throws {
        for deny in [false, true] {
            let (m, t) = connected()
            press(m, "123456", deny: deny)
            let first = try requestId(decisions(t).last)
            press(m, "654321", deny: deny)
            m.handle(approveResp(try requestId(decisions(t).last), ok: false, error: "wrong_code"))
            XCTAssertEqual(m.tvNotice, wrongCode)
            m.handle(approveResp(first, ok: true))
            XCTAssertNil(m.tvNotice, "deny=\(deny)")
        }
    }

    // MARK: When a request row's buttons work

    private let t0 = Date(timeIntervalSince1970: 1_795_000_000)

    private func controls(left: TimeInterval = 120, code: String = "123456", canAct: Bool = true,
                          pending: Bool = false, fingerprint: String? = "AAAA BBBB",
                          compared: Bool = false) -> TvRequestControls {
        TvRequestControls(expiresAt: t0.addingTimeInterval(left), now: t0, code: code, canAct: canAct,
                          pending: pending, fingerprint: fingerprint, compared: compared)
    }

    func testWithAKnownKeyAndSixDigitsBothButtonsWork() {
        let c = controls()
        XCTAssertFalse(c.expired)
        XCTAssertFalse(c.asksKeyComparison)
        XCTAssertTrue(c.canApprove)
        XCTAssertTrue(c.canDeny)
        XCTAssertTrue(controls(left: 1).canApprove, "a second left is not expired")
    }

    func testAnIncompleteCodeAPendingDecisionOrAMacThatMayNotActEnablesNeither() {
        let cases = [("no code", controls(code: "")), ("five", controls(code: "12345")),
                     ("seven", controls(code: "1234567")), ("pending", controls(pending: true)),
                     ("may not act", controls(canAct: false))]
        for (name, c) in cases {
            XCTAssertFalse(c.canApprove, name)
            XCTAssertFalse(c.canDeny, name)
        }
    }

    func testWithNoKeyApproveWaitsForTheComparisonAndDenyDoesNot() {
        let before = controls(fingerprint: nil, compared: false)
        XCTAssertTrue(before.asksKeyComparison)
        XCTAssertFalse(before.canApprove)
        XCTAssertTrue(before.canDeny)
        let after = controls(fingerprint: nil, compared: true)
        XCTAssertTrue(after.asksKeyComparison, "the box stays on screen once ticked")
        XCTAssertTrue(after.canApprove)
    }

    func testAnExpiredRequestNeverEnablesAnything() {
        for left: TimeInterval in [0, -1, -3600] {
            for fingerprint in ["AAAA BBBB", nil] as [String?] {
                for compared in [false, true] {
                    let c = controls(left: left, fingerprint: fingerprint, compared: compared)
                    XCTAssertTrue(c.expired, "left=\(left)")
                    XCTAssertFalse(c.canApprove, "left=\(left) compared=\(compared)")
                    XCTAssertFalse(c.canDeny, "left=\(left) compared=\(compared)")
                }
            }
        }
    }

    func testAnUnknownAdminLevelOrNoConnectionNeverEnablesApprove() {
        connect(level: "something_new")
        XCTAssertFalse(controls(canAct: model.canPair).canApprove)
        model.connectionChanged(connected: false, devicesSupported: false)
        XCTAssertFalse(controls(canAct: model.canPair).canApprove)
    }

    func testTheTimeLeftReadsExpiredOnceItHasRunOut() {
        func text(_ left: TimeInterval) -> String {
            DeviceAdminCopy.tvExpires(until: t0.addingTimeInterval(left), now: t0)
        }
        XCTAssertEqual(text(300), "expires in 5 min")
        XCTAssertEqual(text(61), "expires in 2 min")
        XCTAssertEqual(text(1), "expires in 1 min")
        XCTAssertEqual(text(0), "Expired")
        XCTAssertEqual(text(-90), "Expired")
    }

    // MARK: Where a TV's profile stands

    func testAProfileIsLoadingUntilItArrives() throws {
        connect()
        XCTAssertEqual(model.tvProfileState(deviceId: "dev_tv"), .loading)
        model.handle(profileFrame(device: "dev_tv"))
        let profile = try XCTUnwrap(model.tvProfiles["dev_tv"])
        XCTAssertEqual(model.tvProfileState(deviceId: "dev_tv"), .loaded(profile))
        XCTAssertEqual(model.tvProfileState(deviceId: "dev_other"), .loading)
    }

    func testDisconnectedOrAnOlderDaemonIsNotConnectedNeverLoading() {
        XCTAssertEqual(model.tvProfileState(deviceId: "dev_tv"), .notConnected, "before any connection")
        model.connectionChanged(connected: true, devicesSupported: false)
        XCTAssertEqual(model.tvProfileState(deviceId: "dev_tv"), .notConnected, "older daemon")
        connect()
        model.handle(profileFrame(device: "dev_tv"))
        model.connectionChanged(connected: false, devicesSupported: false)
        XCTAssertEqual(model.tvProfileState(deviceId: "dev_tv"), .notConnected)
    }

    func testAnUnreachableServerIsNotConnectedUnlessAProfileIsAlreadyHeld() throws {
        connect()
        model.handle(profileFrame(device: "dev_held"))
        model.requestTvProfile(deviceId: "dev_tv")
        let id = try requestId(transport.calls.last)
        model.handle(.deviceAdminError(DeviceAdminErrorWire(requestId: id, reason: "server_unreachable")))
        XCTAssertEqual(model.tvProfileState(deviceId: "dev_tv"), .notConnected)
        let held = try XCTUnwrap(model.tvProfiles["dev_held"])
        XCTAssertEqual(model.tvProfileState(deviceId: "dev_held"), .loaded(held))
    }

    func testASatelliteSaysTheTVIsSetOnThePrimaryAndSendsNoReRead() throws {
        for reason in ["tv_on_primary", "tv_levels_on_primary"] {
            for setting in [false, true] {
                let what = "\(reason) setting=\(setting)"
                let (m, t) = connected()
                if setting {
                    m.setTvLevel(deviceId: "dev_tv", host: "host-a", tag: nil, level: "names", gesture: human)
                } else {
                    m.requestTvProfile(deviceId: "dev_tv")
                }
                let id = try requestId(t.calls.last)
                m.handle(.deviceAdminError(DeviceAdminErrorWire(requestId: id, reason: reason)))
                XCTAssertEqual(m.tvProfileState(deviceId: "dev_tv"), .notPrimary, what)
                XCTAssertEqual(t.calls.count, 1, "\(what): no re-read")
                XCTAssertTrue(m.tvProfileNotices.isEmpty, what)
                m.requestTvProfile(deviceId: "dev_tv")
                XCTAssertEqual(m.tvProfileState(deviceId: "dev_tv"), .notPrimary, "\(what): never back to loading")

                m.connectionChanged(connected: false, devicesSupported: false)
                XCTAssertEqual(m.tvProfileState(deviceId: "dev_tv"), .notConnected, what)
                connect(m, t)
                XCTAssertEqual(m.tvProfileState(deviceId: "dev_tv"), .loading, "\(what): a new daemon is asked afresh")
            }
        }
    }

    // MARK: A level change that did not happen

    /// A level change for `device` that the primary refused. Returns the id of the automatic re-read.
    private func refuseLevel(device: String = "dev_a", reason: String = "unknown_device") throws -> String {
        model.setTvLevel(deviceId: device, host: "host-a", tag: nil, level: "details", gesture: human)
        let id = try requestId(transport.calls.last)
        model.handle(.deviceAdminError(DeviceAdminErrorWire(requestId: id, reason: reason)))
        let reread = try requestId(transport.calls.last)
        XCTAssertEqual(transport.calls.last, .tvProfile(request: reread, device: device), "the profile is read again")
        return reread
    }

    func testARefusedLevelChangeIsSaidForThatTVOnly() throws {
        connect()
        _ = try refuseLevel(device: "dev_a", reason: "unknown_device")
        XCTAssertEqual(model.tvProfileNotices, ["dev_a": DeviceAdminCopy.tvLevelNotChanged])
        _ = try refuseLevel(device: "dev_b", reason: "not_saved")
        XCTAssertEqual(model.tvProfileNotices, ["dev_a": DeviceAdminCopy.tvLevelNotChanged,
                                                "dev_b": DeviceAdminCopy.tvLevelNotSaved])
    }

    func testTheReReadsAnswerKeepsTheNoticeAndALaterReadClearsIt() throws {
        connect()
        let reread = try refuseLevel()
        model.handle(profileFrame(device: "dev_a", request: reread))
        XCTAssertNotNil(model.tvProfiles["dev_a"])
        XCTAssertEqual(model.tvProfileNotices["dev_a"], DeviceAdminCopy.tvLevelNotChanged)
        model.requestTvProfile(deviceId: "dev_a")
        model.handle(profileFrame(device: "dev_a", request: try requestId(transport.calls.last)))
        XCTAssertNil(model.tvProfileNotices["dev_a"])
    }

    func testALaterSetLevelAnswerClearsTheNotice() throws {
        connect()
        let reread = try refuseLevel()
        model.handle(profileFrame(device: "dev_a", request: reread))
        model.setTvLevel(deviceId: "dev_a", host: "host-a", tag: nil, level: "counts", gesture: human)
        model.handle(profileFrame(device: "dev_a", request: try requestId(transport.calls.last)))
        XCTAssertNil(model.tvProfileNotices["dev_a"])
    }

    func testAnotherTVsProfileLeavesTheNotice() throws {
        connect()
        let reread = try refuseLevel()
        model.handle(profileFrame(device: "dev_a", request: reread))
        model.requestTvProfile(deviceId: "dev_b")
        model.handle(profileFrame(device: "dev_b", request: try requestId(transport.calls.last)))
        XCTAssertEqual(model.tvProfileNotices["dev_a"], DeviceAdminCopy.tvLevelNotChanged)
    }

    func testLevelNoticesAreForgottenOnDisconnect() throws {
        connect()
        _ = try refuseLevel()
        model.connectionChanged(connected: false, devicesSupported: false)
        XCTAssertTrue(model.tvProfileNotices.isEmpty)
    }
}
