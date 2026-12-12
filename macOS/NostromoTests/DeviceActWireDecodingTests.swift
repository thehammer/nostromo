import XCTest

// The Act-tier frames as the Rust daemon writes them, decoded by the real client's `decode`, and the verbs
// the Mac writes, compared with the daemon's golden files. The goldens live in `tests/fixtures/act/` and
// `tests/fixtures/hosts/act/`; the Rust tests read the same files, so a drift on either side fails a test on
// that side. The activity, presence and gate frames have no golden yet: their JSON is written here.

final class DeviceActWireDecodingTests: XCTestCase {

    // MARK: Fixtures

    private static let fixtures = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()   // NostromoTests
        .deletingLastPathComponent()   // macOS
        .deletingLastPathComponent()   // <repo>
        .appendingPathComponent("tests/fixtures")

    private func golden(_ path: String) throws -> (raw: Data, json: [String: Any]) {
        let raw = try Data(contentsOf: Self.fixtures.appendingPathComponent(path))
        let json = try XCTUnwrap(try JSONSerialization.jsonObject(with: raw) as? [String: Any], path)
        return (raw, json)
    }

    private let client = NostromodClient(socketPath: "/dev/null")

    private func decode(_ path: String) throws -> ServerMsg {
        let g = try golden(path)
        return client.decode(type_: g.json["type"] as? String ?? "", json: g.json, raw: g.raw)
    }

    private func decode(json: [String: Any]) throws -> ServerMsg {
        let raw = try JSONSerialization.data(withJSONObject: json)
        return client.decode(type_: json["type"] as? String ?? "", json: json, raw: raw)
    }

    private func devices(_ path: String) throws -> [DeviceSummary] {
        guard case .devices(let w) = try decode(path) else { XCTFail("\(path) must decode to .devices"); return [] }
        return w.devices
    }

    private func acceptances(_ path: String) throws -> DeviceActAcceptancesWire {
        guard case .deviceActAcceptances(let w) = try decode(path) else {
            XCTFail("\(path) must decode to .deviceActAcceptances")
            throw NSError(domain: "decode", code: 1)
        }
        return w
    }

    // MARK: devices

    // "Secure" is `token_secured`: the current token was minted over TLS and never seen in the clear. How the
    // device last connected (`last_transport`) is diagnostic and decides nothing.
    func testTheDevicesFrameSaysWhetherEachDevicesTokenIsSecureAndTheLastTransportDecidesNothing() throws {
        let frame: [String: Any] = [
            "type": "devices",
            "devices": [
                ["id": "dev_1", "name": "iPhone", "kind": "iphone", "paired_at": "2026-12-01T00:00:00Z",
                 "last_seen_at": "2026-12-02T00:00:00Z", "last_transport": "tls", "token_secured": true],
                // Last connected over TLS, but its token was minted in the clear: not secure.
                ["id": "dev_2", "name": "iPad", "kind": "ipad", "paired_at": "2026-12-01T00:00:00Z",
                 "last_seen_at": "2026-12-02T00:00:00Z", "last_transport": "tls"],
                // Never connected: the kind alone.
                ["id": "dev_3", "name": "Old", "kind": "iphone", "paired_at": "2026-12-01T00:00:00Z"],
                ["id": "dev_4", "name": "New", "kind": "iphone", "paired_at": "2026-12-01T00:00:00Z",
                 "last_seen_at": "2026-12-02T00:00:00Z", "last_transport": "quic"],
            ],
            "hosts": [],
        ]
        guard case .devices(let w) = try decode(json: frame) else { return XCTFail("must decode to .devices") }
        XCTAssertEqual(w.devices.map(\.lastTransport), [.tls, .tls, nil, nil])
        XCTAssertEqual(w.devices.map(\.isSecured), [true, false, false, false])
        XCTAssertEqual(DeviceKindCopy.kindAndConnection(w.devices[0]), "iPhone \u{00B7} Secure")
        XCTAssertEqual(DeviceKindCopy.kindAndConnection(w.devices[1]), "iPad \u{00B7} Not secure")
        XCTAssertEqual(DeviceKindCopy.kindAndConnection(w.devices[2]), "iPhone")
        XCTAssertEqual(DeviceKindCopy.kindAndConnection(w.devices[3]), "iPhone \u{00B7} Not secure")
    }

    func testTheDevicesFixtureCarriesTokenSecuredAndWhenAnOldTokenWasSeen() throws {
        let list = try devices("tls/server-device-list-last-transport.json")
        XCTAssertEqual(list.map(\.id), ["dev_1", "dev_2", "dev_3"])
        XCTAssertEqual(list.map(\.isSecured), [true, false, false], "absent reads as false")
        XCTAssertEqual(list[0].replacedCredentialSeenAt, ISO8601DateFormatter().date(from: "2026-11-26T08:00:00Z"))
        XCTAssertNil(list[1].replacedCredentialSeenAt)
        XCTAssertNil(list[2].replacedCredentialSeenAt)
        XCTAssertEqual(DeviceKindCopy.kindAndConnection(list[0]), "iPhone \u{00B7} Secure")
        XCTAssertEqual(DeviceKindCopy.kindAndConnection(list[1]), "iPad \u{00B7} Not secure")
        XCTAssertEqual(DeviceKindCopy.kindAndConnection(list[2]), "iPhone", "never connected")
    }

    func testAnOldTokenSeenAtThatCannotBeReadReadsAsNilAndTheRestOfTheRowStillDecodes() throws {
        let row: ([String: Any]) -> [String: Any] = { extra in
            var r: [String: Any] = ["id": "d", "name": "iPhone", "kind": "iphone",
                                    "paired_at": "2026-12-01T00:00:00Z", "token_secured": true]
            r.merge(extra) { _, new in new }
            return r
        }
        let unreadables: [Any] = ["not a date", 7, ["a": 1], NSNull()]
        for unreadable in unreadables {
            guard case .devices(let w) = try decode(json: [
                "type": "devices", "devices": [row(["old_token_seen_at": unreadable])], "hosts": [],
            ]) else { return XCTFail("a row with an unreadable old_token_seen_at must still decode") }
            XCTAssertNil(w.devices[0].replacedCredentialSeenAt, "\(unreadable)")
            XCTAssertTrue(w.devices[0].isSecured, "\(unreadable)")
        }
    }

    func testTheDevicesFrameCarriesEachDevicesTierAndTheActKeyFingerprint() throws {
        let list = try devices("act/frame-devices-act-tiers.json")
        XCTAssertEqual(list.map(\.id), ["dev_1", "dev_2", "dev_3"])
        XCTAssertEqual(list[0].actTier, .act)
        XCTAssertEqual(list[0].actKeyFingerprint, "6CBE AB95 D53A 1BD7")
        XCTAssertEqual(list[1].actTier, .pending)
        XCTAssertNil(list[1].actKeyFingerprint)
        XCTAssertEqual(list[2].actTier, .watch)
    }

    func testATierFromTheFutureReadsAsWatchNeverAsAct() throws {
        let list = try devices("act/frame-devices-tier-from-the-future.json")
        XCTAssertEqual(list[0].actTier, .watch)
        XCTAssertEqual(list[1].actTier, .pending, "the tiers this build knows still read as themselves")
    }

    func testADeviceWithoutATierReadsAsWatch() throws {
        guard case .devices(let w) = try decode(json: [
            "type": "devices",
            "devices": [["id": "d1", "name": "Ada's iPhone", "kind": "iphone", "paired_at": "2026-11-20T10:00:00Z"]],
        ]) else { return XCTFail("devices must decode") }
        XCTAssertNil(w.devices[0].tier)
        XCTAssertEqual(w.devices[0].actTier, .watch)
    }

    func testOnlyAPhoneOrAnIPadCanHoldAct() throws {
        let list = try devices("act/frame-devices-act-tiers.json")
        XCTAssertTrue(list.allSatisfy(\.canHoldAct))
        XCTAssertFalse(DeviceSummary(id: "h", name: "sendai", kind: "satellite", pairedAt: Date()).canHoldAct)
    }

    // MARK: acceptances

    func testAPendingAcceptanceCarriesTheFingerprintAndKeyId() throws {
        let w = try acceptances("act/frame-device-act-acceptances-pending.json")
        XCTAssertEqual(w.pending.count, 1)
        XCTAssertTrue(w.accepted.isEmpty)
        let e = w.pending[0]
        XCTAssertEqual(e.deviceId, "dev_1")
        XCTAssertEqual(e.name, "Ada's iPhone")
        XCTAssertEqual(e.kind, "iphone")
        XCTAssertEqual(e.fingerprint, "6CBE AB95 D53A 1BD7")
        XCTAssertEqual(e.keyId, "bL6rldU6G9e770ES")
        XCTAssertNil(e.acceptedAt)
    }

    func testAnAcceptedEntryCarriesWhenAndByWhomItWasAccepted() throws {
        let w = try acceptances("act/frame-device-act-acceptances-accepted.json")
        XCTAssertTrue(w.pending.isEmpty)
        XCTAssertEqual(w.requestId, "r2")
        XCTAssertEqual(w.accepted[0].acceptedAt, "2026-11-30T12:05:00Z")
        XCTAssertEqual(w.accepted[0].acceptedBy, "ada@studio")
    }

    func testAnAcceptedEntryWithoutAcceptedByStillDecodes() throws {
        let w = try acceptances("act/frame-device-act-acceptances-accepted-without-accepted-by.json")
        XCTAssertEqual(w.accepted.count, 1)
        XCTAssertNil(w.accepted[0].acceptedBy)
        XCTAssertEqual(w.accepted[0].deviceId, "dev_1")
    }

    func testAnAcceptancesFrameWithNoListsDecodesAsEmpty() throws {
        guard case .deviceActAcceptances(let w) = try decode(json: ["type": "device_act_acceptances"])
        else { return XCTFail("must decode") }
        XCTAssertTrue(w.pending.isEmpty)
        XCTAssertTrue(w.accepted.isEmpty)
    }

    // MARK: errors

    func testTheContestedRaiseErrorHasNoRequestIdAndTheReason() throws {
        guard case .deviceAdminError(let w) = try decode("act/frame-device-admin-error-act-contested.json")
        else { return XCTFail("must decode to .deviceAdminError") }
        XCTAssertEqual(w.requestId, "")
        XCTAssertEqual(w.reason, "act_contested")
    }

    func testTheBadProofsErrorDecodes() throws {
        guard case .deviceAdminError(let w) = try decode("act/frame-device-admin-error-act-bad-proofs.json")
        else { return XCTFail("must decode to .deviceAdminError") }
        XCTAssertEqual(w.reason, "act_bad_proofs")
    }

    // MARK: Device activity, presence, gates (no golden: hand-written)

    func testTheActivityFrameDecodesEveryEntryKind() throws {
        func entry(_ kind: String, extra: [String: Any] = [:]) -> [String: Any] {
            var e: [String: Any] = ["ts": "2026-11-30T12:00:00Z", "device_id": "dev_1", "device_name": "Ada's iPhone",
                                    "host": "studio", "tag": "cody-1", "focus_label": "Cody", "kind": kind,
                                    "action_id": "a-\(kind)"]
            e.merge(extra) { $1 }
            return e
        }
        guard case .deviceActivity(let w) = try decode(json: [
            "type": "device_activity", "request_id": "r1",
            "entries": [
                entry("sent_message", extra: ["result": "delivered"]),
                entry("answered_question", extra: ["result": "answered"]),
                entry("stopped_turn", extra: ["result": "stopped"]),
                entry("refused_action", extra: ["reason": "rate_limited", "suppressed": 4]),
            ],
        ]) else { return XCTFail("device_activity must decode") }
        XCTAssertEqual(w.requestId, "r1")
        XCTAssertEqual(w.entries.map(\.kind), ["sent_message", "answered_question", "stopped_turn", "refused_action"])
        XCTAssertEqual(w.entries[0].deviceName, "Ada's iPhone")
        XCTAssertEqual(w.entries[0].focusLabel, "Cody")
        XCTAssertEqual(w.entries[0].result, "delivered")
        XCTAssertEqual(w.entries[0].suppressed, 0, "suppressed defaults to zero")
        XCTAssertEqual(w.entries[0].imageCount, 0, "image_count defaults to zero")
        XCTAssertEqual(w.entries[0].imageBytes, 0, "image_bytes defaults to zero")
        XCTAssertEqual(w.entries[3].reason, "rate_limited")
        XCTAssertEqual(w.entries[3].suppressed, 4)
        XCTAssertEqual(w.entries[0].ts, ISO8601DateFormatter().date(from: "2026-11-30T12:00:00Z"))
    }

    func testASentMessageLineCarriesItsPictureCountAndBytes() throws {
        guard case .deviceActivity(let w) = try decode(json: [
            "type": "device_activity", "request_id": "r1",
            "entries": [[
                "ts": "2026-11-30T12:00:00Z", "device_id": "dev_1", "device_name": "Ada's iPhone",
                "host": "studio", "tag": "cody-1", "kind": "sent_message", "action_id": "a-1",
                "result": "delivered", "image_count": 3, "image_bytes": 1_258_291,
            ]],
        ]) else { return XCTFail("device_activity must decode") }
        XCTAssertEqual(w.entries[0].imageCount, 3)
        XCTAssertEqual(w.entries[0].imageBytes, 1_258_291)
    }

    func testTheFocusPresenceFrameCarriesTheTagAndTheDeviceNames() throws {
        guard case .focusDevicePresence(let w) = try decode(json: [
            "type": "focus_device_presence", "tag": "cody-1", "devices": ["iPhone", "iPad"],
        ]) else { return XCTFail("must decode") }
        XCTAssertEqual(w.tag, "cody-1")
        XCTAssertEqual(w.devices, ["iPhone", "iPad"])
    }

    func testTheFocusGatesFrameCarriesTheClosedFocuses() throws {
        guard case .focusDeviceGates(let w) = try decode(json: [
            "type": "focus_device_gates", "closed": ["cody-1", "teri-1"],
        ]) else { return XCTFail("must decode") }
        XCTAssertEqual(w.closed, ["cody-1", "teri-1"])
    }

    // MARK: Turns sent from a device

    private func turnDelta(_ path: String) throws -> DaemonTurnDelta {
        guard case .sessionTurnDelta(let tag, let delta) = try decode(path) else {
            XCTFail("\(path) must decode to .sessionTurnDelta")
            throw NSError(domain: "decode", code: 1)
        }
        XCTAssertEqual(tag, "cody-1")
        return delta
    }

    func testATurnStartedByADeviceNamesTheDevice() throws {
        guard case .turnStarted(let turn) = try turnDelta("hosts/act/session_turn_delta.turn_started.sent_from.json")
        else { return XCTFail("must be turn_started") }
        XCTAssertEqual(turn.sentFrom, DeviceSentFrom(deviceName: "Ada's iPhone", deviceKind: "iphone"))
        XCTAssertEqual(turn.userInput, "Run the tests again, please.")
    }

    func testStoppedFromADeviceIsANoteOfThatKind() throws {
        guard case .note(let turnId, let block) = try turnDelta("hosts/act/session_turn_delta.note.stopped_from_device.json")
        else { return XCTFail("must be a note") }
        XCTAssertEqual(turnId, "t7")
        guard case .note(let kind, let text, _) = block else { return XCTFail("block must be a note") }
        XCTAssertEqual(kind, "stopped_from_device")
        XCTAssertEqual(text, "Stopped from Ada's iPhone")
    }

    func testATurnWithoutSentFromHasNone() throws {
        var g = try golden("hosts/act/session_turn_delta.turn_started.sent_from.json").json
        var delta = try XCTUnwrap(g["delta"] as? [String: Any])
        var turn = try XCTUnwrap(delta["turn"] as? [String: Any])
        turn["sent_from"] = nil
        delta["turn"] = turn
        g["delta"] = delta
        guard case .sessionTurnDelta(_, .turnStarted(let decoded)) = try decode(json: g) else { return XCTFail("must decode") }
        XCTAssertNil(decoded.sentFrom)
    }

    func testAMalformedSentFromReadsAsNoneWithoutFailingTheTurn() throws {
        let malformed: [Any] = [["nope": 1], "an iPhone", 7, [String: Any]()]
        for bad in malformed {
            var g = try golden("hosts/act/session_turn_delta.turn_started.sent_from.json").json
            var delta = try XCTUnwrap(g["delta"] as? [String: Any])
            var turn = try XCTUnwrap(delta["turn"] as? [String: Any])
            turn["sent_from"] = bad
            delta["turn"] = turn
            g["delta"] = delta
            guard case .sessionTurnDelta(_, .turnStarted(let decoded)) = try decode(json: g)
            else { XCTFail("a malformed sent_from (\(bad)) must not fail the turn"); continue }
            XCTAssertNil(decoded.sentFrom, "\(bad)")
            XCTAssertEqual(decoded.id, "t7")
            XCTAssertEqual(decoded.userInput, "Run the tests again, please.")
        }
    }

    func testASentFromWithoutAKindKeepsTheDeviceName() throws {
        var g = try golden("hosts/act/session_turn_delta.turn_started.sent_from.json").json
        var delta = try XCTUnwrap(g["delta"] as? [String: Any])
        var turn = try XCTUnwrap(delta["turn"] as? [String: Any])
        turn["sent_from"] = ["device_name": "Ada's iPhone"]
        delta["turn"] = turn
        g["delta"] = delta
        guard case .sessionTurnDelta(_, .turnStarted(let decoded)) = try decode(json: g) else { return XCTFail("must decode") }
        XCTAssertEqual(decoded.sentFrom?.deviceName, "Ada's iPhone")
    }

    // MARK: Verbs the Mac writes

    private func encoded<T: Encodable>(_ value: T) throws -> NSDictionary {
        let data = try JSONEncoder().encode(value)
        return try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? NSDictionary)
    }

    private func expected(_ path: String) throws -> NSDictionary {
        NSDictionary(dictionary: try golden(path).json)
    }

    func testSetTierToActIsTheGoldenFrame() throws {
        let g = try golden("act/client-device-set-tier-act.json").json
        let frame = ClientDeviceSetTier(requestId: g["request_id"] as! String, device: g["device"] as! String, tier: "act")
        XCTAssertEqual(try encoded(frame), try expected("act/client-device-set-tier-act.json"))
    }

    func testAcceptIsTheGoldenFrameWithTheOperatorNonce() throws {
        let g = try golden("act/client-device-act-accept-with-nonce.json").json
        let frame = ClientDeviceActAccept(requestId: g["request_id"] as! String, deviceId: g["device_id"] as! String,
                                          keyId: g["key_id"] as! String, accept: true,
                                          operatorNonce: g["operator_nonce"] as! String)
        XCTAssertEqual(try encoded(frame), try expected("act/client-device-act-accept-with-nonce.json"))
    }

    func testStopAcceptingIsTheGoldenWithdrawFrame() throws {
        let g = try golden("act/client-device-act-accept-withdraw.json").json
        let frame = ClientDeviceActAccept(requestId: g["request_id"] as! String, deviceId: g["device_id"] as! String,
                                          keyId: g["key_id"] as! String, accept: false,
                                          operatorNonce: g["operator_nonce"] as! String)
        XCTAssertEqual(try encoded(frame), try expected("act/client-device-act-accept-withdraw.json"))
    }

    func testTheAcceptancesGetIsTheGoldenFrameWithTheOperatorNonce() throws {
        let g = try golden("act/client-device-act-acceptances-get-with-nonce.json").json
        let frame = ClientDeviceActAcceptancesGet(requestId: g["request_id"] as! String,
                                                  operatorNonce: g["operator_nonce"] as! String)
        XCTAssertEqual(try encoded(frame), try expected("act/client-device-act-acceptances-get-with-nonce.json"))
    }
}
