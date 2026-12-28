import XCTest

// The Apple TV administration frames and verbs against the daemon's goldens in tests/fixtures/tv/ (written
// by the real Rust types). A golden wins over prose: decoding and encoding are checked against the files.
final class TvWireDecodingTests: XCTestCase {

    private static let dir = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()   // NostromoTests
        .deletingLastPathComponent()   // macOS
        .deletingLastPathComponent()   // <repo>
        .appendingPathComponent("tests/fixtures/tv")

    private func golden(_ name: String) throws -> (raw: Data, json: [String: Any]) {
        let raw = try Data(contentsOf: Self.dir.appendingPathComponent(name))
        let json = try XCTUnwrap(try JSONSerialization.jsonObject(with: raw) as? [String: Any], name)
        return (raw, json)
    }

    private func frame(_ name: String) throws -> ServerMsg {
        let (raw, json) = try golden(name)
        return NostromodClient(socketPath: "/dev/null")
            .decode(type_: json["type"] as? String ?? "", json: json, raw: raw)
    }

    private func approveResp(_ name: String, file: StaticString = #filePath, line: UInt = #line) throws -> DeviceTvApproveRespWire {
        guard case .deviceTvApproveResp(let w) = try frame(name) else {
            XCTFail("\(name) must decode to .deviceTvApproveResp", file: file, line: line)
            throw NSError(domain: "decode", code: 1)
        }
        return w
    }

    // MARK: Frames

    func testTheRequestsResponseCarriesEachWaitingTVWithItsNameAndExpiry() throws {
        guard case .deviceTvRequests(let w) = try frame("frame-device-tv-requests-resp.json")
        else { return XCTFail("must decode to .deviceTvRequests") }
        XCTAssertEqual(w.requestId, "req-3")
        XCTAssertEqual(w.requests.count, 1)
        XCTAssertEqual(w.requests[0].pairingId, "pair_abcdefghij")
        XCTAssertEqual(w.requests[0].id, "pair_abcdefghij")
        XCTAssertEqual(w.requests[0].name, "Living Room")
        XCTAssertEqual(w.requests[0].expiresAtMs, 1_795_000_300_000)
        XCTAssertEqual(w.requests[0].expiresAt, Date(timeIntervalSince1970: 1_795_000_300))
    }

    func testAnEmptyRequestsResponseDecodesAsNoWaitingTVs() throws {
        guard case .deviceTvRequests(let w) = try frame("frame-device-tv-requests-resp-empty.json")
        else { return XCTFail("must decode to .deviceTvRequests") }
        XCTAssertEqual(w.requestId, "req-1")
        XCTAssertTrue(w.requests.isEmpty)
    }

    func testAnApprovedResponseNamesTheNewDevice() throws {
        let w = try approveResp("frame-device-tv-approve-resp-approved.json")
        XCTAssertEqual(w.requestId, "req-5")
        XCTAssertTrue(w.ok)
        XCTAssertEqual(w.deviceId, "dev_abcdefghijkl")
        XCTAssertEqual(w.name, "Living Room")
        XCTAssertNil(w.error)
    }

    func testADeniedResponseIsOkWithANameAndNoDevice() throws {
        let w = try approveResp("frame-device-tv-approve-resp-denied.json")
        XCTAssertEqual(w.requestId, "req-6")
        XCTAssertTrue(w.ok)
        XCTAssertNil(w.deviceId)
        XCTAssertEqual(w.name, "Living Room")
        XCTAssertNil(w.error)
    }

    func testEachRefusalCarriesItsReasonAndIsNotOk() throws {
        let cases: [(String, String, String)] = [
            ("frame-device-tv-approve-resp-not-found.json", "req-2", "not_found"),
            ("frame-device-tv-approve-resp-wrong-code.json", "req-4", "wrong_code"),
            ("frame-device-tv-approve-resp-save-failed.json", "req-7", "save_failed"),
        ]
        for (file, request, reason) in cases {
            let w = try approveResp(file)
            XCTAssertEqual(w.requestId, request, file)
            XCTAssertFalse(w.ok, file)
            XCTAssertEqual(w.error, reason, file)
            XCTAssertNil(w.deviceId, file)
        }
    }

    func testTheRequestsChangedPushDecodes() throws {
        guard case .deviceTvRequestsChanged = try frame("frame-device-tv-requests-changed.json")
        else { return XCTFail("must decode to .deviceTvRequestsChanged") }
    }

    func testTheProfileResponseCarriesEachHostLevelAndEachFocusOverride() throws {
        guard case .deviceTvProfile(let w) = try frame("profile-response.json")
        else { return XCTFail("must decode to .deviceTvProfile") }
        XCTAssertEqual(w.requestId, "req-1")
        XCTAssertEqual(w.device, "dev_abcdefghijkl")
        XCTAssertEqual(w.hosts.map(\.host), ["host-a", "host-b", "host-c"])
        XCTAssertEqual(w.hosts.map(\.level), ["names", "details", "hidden"])
        XCTAssertEqual(w.hosts.map(\.isDefault), [true, false, false])
        XCTAssertEqual(w.focuses.map(\.host), ["host-b", "host-b"])
        XCTAssertEqual(w.focuses.map(\.tag), ["focus-1", "focus-2"])
        XCTAssertEqual(w.focuses.map(\.level), ["counts", "names"])
    }

    // MARK: Verbs

    private func assertEncodes<T: Encodable>(_ value: T, as name: String, file: StaticString = #filePath, line: UInt = #line) throws {
        let sent = try DeviceApprovalsGolden.encoded(value)
        let want = try golden(name).json
        XCTAssertTrue(DeviceApprovalsGolden.same(sent, want), "sent \(sent) but the golden is \(want)", file: file, line: line)
    }

    func testTheRequestsVerbIsWhatTheDaemonsGoldenSays() throws {
        try assertEncodes(ClientDeviceTvRequests(requestId: "req-1"), as: "client-device-tv-requests.json")
    }

    func testTheApproveVerbIsWhatTheDaemonsGoldenSays() throws {
        try assertEncodes(ClientDeviceTvApprove(requestId: "req-2", code: "123456"), as: "client-device-tv-approve.json")
    }

    func testTheDenyVerbIsWhatTheDaemonsGoldenSays() throws {
        try assertEncodes(ClientDeviceTvDeny(requestId: "req-3", code: "123456"), as: "client-device-tv-deny.json")
    }

    func testTheProfileVerbNamesTheDevice() throws {
        let sent = try DeviceApprovalsGolden.encoded(ClientDeviceTvProfile(requestId: "req-8", device: "dev_x"))
        XCTAssertEqual(sent["type"] as? String, "device_tv_profile")
        XCTAssertEqual(sent["request_id"] as? String, "req-8")
        XCTAssertEqual(sent["device"] as? String, "dev_x")
        XCTAssertEqual(sent.count, 3)
    }

    func testSetLevelOmitsTagAndLevelWhenNil() throws {
        let sent = try DeviceApprovalsGolden.encoded(
            ClientDeviceTvSetLevel(requestId: "req-9", device: "dev_x", host: "host-a", tag: nil, level: nil))
        XCTAssertEqual(sent["type"] as? String, "device_tv_set_level")
        XCTAssertEqual(sent["request_id"] as? String, "req-9")
        XCTAssertEqual(sent["device"] as? String, "dev_x")
        XCTAssertEqual(sent["host"] as? String, "host-a")
        XCTAssertNil(sent["tag"], "a missing tag is a host-level change and must be absent, not null")
        XCTAssertNil(sent["level"], "a missing level restores the default and must be absent, not null")
        XCTAssertEqual(sent.count, 4)
    }

    func testSetLevelIncludesTagAndLevelWhenSet() throws {
        let sent = try DeviceApprovalsGolden.encoded(
            ClientDeviceTvSetLevel(requestId: "req-9", device: "dev_x", host: "host-b", tag: "focus-1", level: "counts"))
        XCTAssertEqual(sent["tag"] as? String, "focus-1")
        XCTAssertEqual(sent["level"] as? String, "counts")
        XCTAssertEqual(sent["host"] as? String, "host-b")
        XCTAssertEqual(sent.count, 6)
    }
}
