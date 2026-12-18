import XCTest
@testable import NostromoKit

final class PushWireTests: XCTestCase {

    private func object<T: Encodable>(_ value: T) throws -> [String: Any] {
        try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(value)) as? [String: Any])
    }

    // MARK: - Verbs

    func testRegisterPushEncodesTheDaemonsShape() throws {
        let json = try object(ClientRegisterPush(apnsToken: "ab12", environment: .sandbox, tz: "America/Chicago"))
        XCTAssertEqual(json["type"] as? String, "register_push")
        XCTAssertEqual(json["apns_token"] as? String, "ab12")
        XCTAssertEqual(json["environment"] as? String, "sandbox")
        XCTAssertEqual(json["tz"] as? String, "America/Chicago")
        XCTAssertEqual((json["capabilities"] as? [String: Any])?["nse_withdraw"] as? Bool, false)
    }

    func testTheOtherPushVerbsEncodeTheirType() throws {
        XCTAssertEqual(try object(ClientPushSentLog())["type"] as? String, "push_sent_log")
        XCTAssertEqual(try object(ClientPushWaiting())["type"] as? String, "push_waiting")
        XCTAssertEqual(try object(ClientSetPushPrefs(prefs: .default))["type"] as? String, "set_push_prefs")
    }

    func testTurningTheEveningSummaryOffSendsAnExplicitNull() throws {
        // Leaving the key out would mean "the default (17:30)" to the daemon.
        var prefs = PushPrefsWire.default
        prefs.eveningSummary = nil
        let data = try JSONEncoder().encode(ClientSetPushPrefs(prefs: prefs))
        let text = try XCTUnwrap(String(data: data, encoding: .utf8))
        XCTAssertTrue(text.contains("\"evening_summary\":null"), text)
        let on = try JSONEncoder().encode(ClientSetPushPrefs(prefs: .default))
        XCTAssertTrue(try XCTUnwrap(String(data: on, encoding: .utf8)).contains("\"evening_summary\":\"17:30\""))
    }

    func testPrefsRoundTripAndAnAbsentEveningSummaryIsTheDefault() throws {
        var prefs = PushPrefsWire(kinds: PushKindsWire(mother: true, decision: false, review: true),
                                  quiet: PushQuietWire(start: "21:00", end: "06:30", enabled: false),
                                  eveningSummary: nil, tz: "Asia/Tokyo")
        let back = try JSONDecoder().decode(PushPrefsWire.self, from: JSONEncoder().encode(prefs))
        XCTAssertEqual(back, prefs)
        prefs.eveningSummary = "18:00"
        XCTAssertEqual(try JSONDecoder().decode(PushPrefsWire.self, from: JSONEncoder().encode(prefs)), prefs)
        let bare = try JSONDecoder().decode(PushPrefsWire.self, from: Data("{\"tz\":\"UTC\"}".utf8))
        XCTAssertEqual(bare.eveningSummary, "17:30")
        XCTAssertEqual(bare.kinds, PushKindsWire())
    }

    func testTheApprovalSwitchIsOnByDefaultAndEditableLikeTheOthers() throws {
        XCTAssertTrue(PushKindsWire().approval)
        XCTAssertTrue(PushKindWire.allCases.contains(.approval))
        var kinds = PushKindsWire()
        kinds.set(.approval, to: false)
        XCTAssertFalse(kinds.enabled(.approval))
        XCTAssertTrue(kinds.enabled(.mother) && kinds.enabled(.decision) && kinds.enabled(.review),
                      "switching approvals off touches no other kind")
        kinds.set(.approval, to: true)
        XCTAssertTrue(kinds.enabled(.approval))
    }

    func testAnApprovalSwitchRoundTripsAndIsSentAsApproval() throws {
        var prefs = PushPrefsWire.default
        prefs.kinds.set(.approval, to: false)
        let back = try JSONDecoder().decode(PushPrefsWire.self, from: JSONEncoder().encode(prefs))
        XCTAssertEqual(back, prefs)
        XCTAssertFalse(back.kinds.approval)
        let sent = try object(ClientSetPushPrefs(prefs: prefs))
        let kinds = try XCTUnwrap((sent["prefs"] as? [String: Any])?["kinds"] as? [String: Bool])
        XCTAssertEqual(kinds["approval"], false)
        XCTAssertEqual(kinds["mother"], true)
    }

    func testRegisterPushCanSayThisBuildShowsApprovals() throws {
        let json = try object(ClientRegisterPush(apnsToken: "ab12", environment: .production, tz: "UTC",
                                                 capabilities: PushCapabilitiesWire(nse: true, approvals: true)))
        let capabilities = try XCTUnwrap(json["capabilities"] as? [String: Bool])
        XCTAssertEqual(capabilities["approvals"], true)
        XCTAssertEqual(capabilities["nse"], true)
        XCTAssertEqual(capabilities["nse_withdraw"], false)
    }

    func testThePushVerbsAreAllowedOverTheSocketAndTheyAreNotNetworkVerbs() {
        for type in ["register_push", "set_push_prefs", "push_sent_log", "push_waiting"] {
            XCTAssertTrue(OutboundPolicy.allows(type: type), type)
            XCTAssertTrue(OutboundPolicy.pairedDeviceTypes.contains(type), type)
            // They are not in the daemon's NETWORK_ALLOWED list, which `allowedTypes` mirrors.
            XCTAssertFalse(OutboundPolicy.allowedTypes.contains(type), type)
        }
        for refused in ["decision_answer", "approval_answer", "mother_action", "mother_resume", "operator_presence"] {
            XCTAssertFalse(OutboundPolicy.allows(type: refused), refused)
        }
    }

    // MARK: - Frames

    private func decode(_ json: String) -> ServerMsg { ServerMsg.decode(from: Data(json.utf8)) }

    func testPushStatusDecodes() throws {
        let msg = decode("""
        {"type":"push_status","prefs":{"kinds":{"mother":true,"decision":false,"review":true},
         "quiet":{"start":"22:00","end":"07:00","enabled":true},"evening_summary":null,"tz":"America/Chicago"},
         "host_classes":{"sendai":"personal","kobe":"work"},"work_owners":["Carefeed"],
         "last_ok_at":"2026-11-26T18:00:00Z","failing_since":"2026-11-26T19:14:00.500Z","future_field":1}
        """)
        guard case .pushStatus(let status) = msg else { return XCTFail("\(msg)") }
        XCTAssertFalse(status.prefs.kinds.decision)
        XCTAssertNil(status.prefs.eveningSummary)
        XCTAssertEqual(status.prefs.tz, "America/Chicago")
        XCTAssertEqual(status.hostClasses, ["sendai": .personal, "kobe": .work])
        XCTAssertEqual(status.workOwners, ["Carefeed"])
        XCTAssertNotNil(status.lastOkAt)
        XCTAssertNotNil(status.failingSince)
    }

    func testAnOlderPushStatusWithoutTheApprovalSwitchReadsAsOn() throws {
        let msg = decode("""
        {"type":"push_status","prefs":{"kinds":{"mother":true,"decision":false,"review":true},
         "quiet":{"start":"22:00","end":"07:00","enabled":true},"evening_summary":"17:30","tz":"UTC"},
         "host_classes":{"sendai":"personal"},"work_owners":[]}
        """)
        guard case .pushStatus(let status) = msg else { return XCTFail("\(msg)") }
        XCTAssertTrue(status.prefs.kinds.approval, "an older daemon does not know the switch: the default is on")
        XCTAssertFalse(status.prefs.kinds.decision, "and what it did send is kept")
        let bare = decode("""
        {"type":"push_status","prefs":{"kinds":{},"quiet":{"start":"22:00","end":"07:00","enabled":true},
         "evening_summary":null,"tz":"UTC"},"host_classes":{},"work_owners":[]}
        """)
        guard case .pushStatus(let bareStatus) = bare else { return XCTFail("\(bare)") }
        XCTAssertEqual(bareStatus.prefs.kinds, PushKindsWire())
    }

    func testPushStatusCarriesTheApprovalSwitchWhenTheDaemonSendsIt() throws {
        let msg = decode("""
        {"type":"push_status","prefs":{"kinds":{"mother":true,"decision":true,"review":true,"approval":false},
         "quiet":{"start":"22:00","end":"07:00","enabled":true},"evening_summary":"17:30","tz":"UTC"},
         "host_classes":{},"work_owners":[]}
        """)
        guard case .pushStatus(let status) = msg else { return XCTFail("\(msg)") }
        XCTAssertFalse(status.prefs.kinds.approval)
    }

    func testPushWaitingDecodesAnApprovalRowWithNoReference() {
        let msg = decode("""
        {"type":"push_waiting","badge":2,"items":[
         {"item_ref":"aa","kind":"approval","host":"sendai"},
         {"item_ref":"bb","kind":"mother","host":"sendai","ref":"Job 3f9a1c2e"}]}
        """)
        guard case .pushWaiting(let items, let badge) = msg else { return XCTFail("\(msg)") }
        XCTAssertEqual(badge, 2)
        XCTAssertEqual(items.map(\.kind), [.approval, .mother])
        XCTAssertNil(items.first?.ref)
    }

    func testPushWaitingDecodesAndSkipsRowsItCannotRead() {
        let msg = decode("""
        {"type":"push_waiting","badge":3,"items":[
         {"item_ref":"aa","kind":"mother","host":"kobe","ref":"Job 3f9a1c2e"},
         {"item_ref":"bb","kind":"decision","host":"tokyo"},
         {"item_ref":"cc","kind":"calendar","host":"tokyo"},
         {"kind":"review","host":"tokyo"}]}
        """)
        guard case .pushWaiting(let items, let badge) = msg else { return XCTFail("\(msg)") }
        XCTAssertEqual(badge, 3)
        XCTAssertEqual(items.map(\.itemRef), ["aa", "bb", "cc"], "a kind this build does not know is kept: the badge counts it")
        XCTAssertEqual(items.map(\.isGeneric), [false, false, true])
        XCTAssertEqual(items.first?.ref, "Job 3f9a1c2e")
        XCTAssertNil(items.last?.ref)
    }

    func testPushSentLogDecodesAnUnknownOutcomeAsOther() {
        let msg = decode("""
        {"type":"push_sent_log","entries":[
         {"ts":"2026-11-26T18:00:00Z","kind":"mother","host":"kobe","title":"Mother · kobe",
          "body":"Job 3f9a1c2e asked a question","outcome":"delivered_to_apple"},
         {"ts":"2026-11-26T18:01:00Z","kind":"summary","host":"all","title":"Waiting for you",
          "body":"3 items · 3 on kobe","outcome":"something_new"}]}
        """)
        guard case .pushSentLog(let entries) = msg else { return XCTFail("\(msg)") }
        XCTAssertEqual(entries.map(\.outcome), [.deliveredToApple, .other])
        XCTAssertEqual(entries.first?.title, "Mother · kobe")
        XCTAssertEqual(PushOutcomeWire.skippedResolvedInGrace.label, "Skipped: resolved during grace delay")
    }

    // MARK: - Pure helpers

    func testStaleItemsAreThoseNoLongerWaitingAndASummaryStays() {
        let waiting = [PushWaitingItemWire(itemRef: "live", kind: .mother, host: "kobe", ref: nil)]
        let delivered = [
            PushPayload(item: "live", kind: .mother, host: "kobe"),
            PushPayload(item: "gone", kind: .review, host: "kobe"),
            PushPayload(item: "summary", kind: .summary, host: "all"),
        ]
        XCTAssertEqual(PushModel.staleItems(delivered: delivered, waiting: waiting), ["gone"])
    }

    func testAnApprovalNoLongerWaitingIsStaleAndOneStillWaitingIsNot() {
        let waiting = [PushWaitingItemWire(itemRef: "live", kind: .approval, host: "sendai", ref: nil)]
        let delivered = [
            PushPayload(item: "live", kind: .approval, host: "sendai"),
            PushPayload(item: "gone", kind: .approval, host: "sendai"),
        ]
        XCTAssertEqual(PushModel.staleItems(delivered: delivered, waiting: waiting), ["gone"])
    }

    func testTheBannerAppearsOnlyAfterFifteenMinutes() throws {
        let utc = try XCTUnwrap(TimeZone(identifier: "UTC"))
        let since = Date(timeIntervalSince1970: 1_800_000_000)
        XCTAssertNil(PushModel.bannerText(failingSince: nil, now: since, timeZone: utc))
        XCTAssertNil(PushModel.bannerText(failingSince: since, now: since.addingTimeInterval(15 * 60), timeZone: utc))
        let text = try XCTUnwrap(PushModel.bannerText(failingSince: since, now: since.addingTimeInterval(15 * 60 + 1), timeZone: utc))
        XCTAssertTrue(text.hasPrefix("Notifications haven't been delivered since "), text)
        XCTAssertTrue(text.hasSuffix("am") || text.hasSuffix("pm"), text)
    }

    func testWorkHostsAreEveryHostNotClassifiedPersonal() {
        let classes: [String: HostClassWire] = ["sendai": .personal, "kobe": .work]
        XCTAssertEqual(PushModel.workHosts(in: classes, seen: ["kobe", "tokyo", "sendai"]), ["kobe", "tokyo"])
    }
}
