import XCTest
import struct NostromoKit.PerriAutoRules
import enum NostromoKit.PerriAutoScopeDigest

// Perri's auto mode, what the Mac and the daemon must agree on byte for byte (`docs/perri-auto-mode.md`).
//
//   1. The scope digest is what a person agrees to when they turn it on. The Mac computes it from the rules it
//      drew, and it must be the daemon's for the same version.
//   2. Every frame the daemon writes decodes, with no word the app does not know.
//   3. Every verb the Mac writes is the daemon's golden, key for key: an absent key is left out, never `null`,
//      and turning it off carries neither a digest nor the operator nonce.

// MARK: - The digest

final class PerriAutoScopeDigestTests: XCTestCase {

    private func vector(_ path: String) throws -> (version: Int, digest: String) {
        let object = try PerriAutoGoldens.object(at: path)
        return (try XCTUnwrap(object["rules_version"] as? Int), try XCTUnwrap(object["digest"] as? String))
    }

    func testTheDigestOfEachRulesVersionIsTheDaemonsVector() throws {
        for path in [PerriAutoGoldens.digestV1, PerriAutoGoldens.digestV2] {
            let golden = try vector(path)
            XCTAssertEqual(PerriAutoScopeDigest.digest(rulesVersion: golden.version), golden.digest,
                           "rules version \(golden.version)")
        }
    }

    func testTheRulesThisAppCanShowAgreeToTheDigestOfTheirOwnVersion() throws {
        let rules = try XCTUnwrap(PerriAutoRules.rules(for: 1))
        XCTAssertEqual(rules.version, 1)
        XCTAssertEqual(rules.scopeDigest, try vector(PerriAutoGoldens.digestV1).digest)
    }

    func testThereAreNoRulesForAVersionThisAppHasNoWordsFor() {
        XCTAssertNil(PerriAutoRules.rules(for: 0))
        XCTAssertNil(PerriAutoRules.rules(for: 2))
    }
}

// MARK: - The wire

final class PerriAutoClientWireTests: XCTestCase {

    private func golden(_ name: String) throws -> [String: Any] {
        try XCTUnwrap(try PerriGoldenFiles.frames(at: PerriAutoGoldens.clientVerbs)[name], "no verb named \(name)")
    }

    private func assertSends<T: Encodable>(_ value: T, _ name: String, file: StaticString = #filePath,
                                           line: UInt = #line) throws {
        let sent = try PerriGoldenFiles.encoded(value)
        let expected = try golden(name)
        XCTAssertTrue(PerriGoldenFiles.same(sent, expected), "\(name): sent \(sent), golden \(expected)",
                      file: file, line: line)
    }

    // MARK: What the daemon writes

    func testEveryStateFrameInTheGoldenDecodes() throws {
        let frames = try PerriGoldenFiles.frames(at: PerriAutoGoldens.states)
        XCTAssertGreaterThan(frames.count, 10, "harness: the golden was read")
        for (name, object) in frames {
            guard case .perriAutoState(let frame) = try PerriAutoGoldens.decode(object) else {
                XCTFail("\(name) must decode to .perriAutoState"); continue
            }
            XCTAssertEqual(frame.auto == nil, name == "error_not_operator_app", name)
            XCTAssertNotEqual(frame.error, .unknown, name)
            XCTAssertNotEqual(frame.auto?.state, .unknown, name)
        }
    }

    func testEveryLogFrameInTheGoldenDecodes() throws {
        for (name, object) in try PerriGoldenFiles.frames(at: PerriAutoGoldens.logRows) {
            guard case .perriAutoLogRows(let frame) = try PerriAutoGoldens.decode(object) else {
                XCTFail("\(name) must decode to .perriAutoLogRows"); continue
            }
            XCTAssertEqual(frame.rows.count, (object["rows"] as? [Any])?.count, name)
        }
    }

    func testAPostedAndANotPostedRowSayWhichReviewItWas() throws {
        let rows = try PerriAutoGoldens.goldenRows().map { try PerriAutoGoldens.row($0) }
        XCTAssertEqual(rows.first { $0.event == "posted" }?.reviewEvent, .approve)
        XCTAssertEqual(rows.first { $0.event == "not_posted" }?.reviewEvent, .approve)
        XCTAssertNil(try XCTUnwrap(rows.first { $0.event == "skipped" }).reviewEvent)
        XCTAssertNil(try XCTUnwrap(rows.first { $0.event == "armed" }).reviewEvent)
    }

    func testAReviewEventFromANewerDaemonReadsUnknownAndTheRowStillDecodes() throws {
        var object = try XCTUnwrap(try PerriAutoGoldens.goldenRows().first { $0["event"] as? String == "posted" })
        object["review_event"] = "shrug"
        XCTAssertEqual(try PerriAutoGoldens.row(object).reviewEvent, .unknown)
    }

    func testEveryAutoSkipWordTheDaemonWritesIsOneTheAppKnows() throws {
        let words = try XCTUnwrap(
            try PerriAutoGoldens.object(at: PerriAutoGoldens.skipVocabulary)["auto_skip"] as? [String])
        XCTAssertTrue(words.contains("unsafe_text"), "harness")
        for word in words {
            XCTAssertNotNil(PerriAutoSkip(rawValue: word), word)
        }
    }

    // MARK: What the Mac writes

    func testAskingForTheStateIsTheGolden() throws {
        try assertSends(ClientPerriAutoGet(requestId: "req-1"), "get")
    }

    func testTurningItOnAndKeepingItOnAreTheGoldens() throws {
        let digest = PerriAutoScopeDigest.digest(rulesVersion: 1)
        try assertSends(ClientPerriAutoSet(requestId: "req-2", enabled: true, reconfirm: false, scopeDigest: digest,
                                           operatorNonce: "sample-nonce"), "arm")
        try assertSends(ClientPerriAutoSet(requestId: "req-2", enabled: true, reconfirm: true, scopeDigest: digest,
                                           operatorNonce: "sample-nonce"), "keep_on")
    }

    func testTurningItOffCarriesNeitherADigestNorTheNonce() throws {
        let off = ClientPerriAutoSet(requestId: "req-2", enabled: false, reconfirm: false, scopeDigest: nil,
                                     operatorNonce: nil)
        try assertSends(off, "off")
        let sent = try PerriGoldenFiles.encoded(off)
        XCTAssertNil(sent["operator_nonce"], "left out, not null")
        XCTAssertNil(sent["scope_digest"], "left out, not null")
    }

    func testAskingForTheLogIsTheGoldenWithAndWithoutASince() throws {
        try assertSends(ClientPerriAutoLog(requestId: "req-3", sinceMs: 1_795_000_000_123, limit: 200), "log")
        try assertSends(ClientPerriAutoLog(requestId: "req-4", sinceMs: nil, limit: 50), "log_newest")
    }

    // MARK: The client

    func testTheFeatureIsTheOneTheDaemonAdvertises() {
        XCTAssertEqual(NostromodClient.perriAutoFeature, "perri_auto_v1")
    }

    func testAClientThatHasHadNoWelcomeDoesNotClaimTheFeatureOrSendAVerb() {
        let client = NostromodClient(socketPath: "/dev/null")
        XCTAssertFalse(client.supportsPerriAuto)
        XCTAssertFalse(client.perriAutoGet(requestId: "r1"))
        XCTAssertFalse(client.perriAutoTurnOn(requestId: "r2", reconfirm: false,
                                              scopeDigest: PerriAutoScopeDigest.digest(rulesVersion: 1)))
        XCTAssertFalse(client.perriAutoTurnOff(requestId: "r3"))
        XCTAssertFalse(client.perriAutoLog(requestId: "r4", limit: 20))
    }
}
