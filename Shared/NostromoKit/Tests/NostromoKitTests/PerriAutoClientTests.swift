// NostromoKit — PerriAutoClientTests.swift
//
// Turning Perri's auto mode on, keeping it on and turning it off from this device, with the real Act stack and
// the fakes at the edges. Turning it on lets reviews be posted under the operator's name with nobody asked, so
// what these guard is:
//   * only a confirmed sheet arms or keeps on, each time with its own fresh Face ID; a cancel sends nothing;
//   * what is signed is the digest of the rules this build showed, and the card is checked again after Face ID;
//   * a signed arm goes within 60 s or never, byte for byte;
//   * turning it off asks for nothing: no Face ID, no key, no tier; and it drops an arm still on its way;
//   * a late or old tap is never sent.
//
// Nothing here uses the wall clock: the rig's clocks move by hand.

import XCTest
@testable import NostromoKit

// MARK: - The setup

@MainActor
private final class PerriAutoSetup {
    let rig: ActRig
    let auto: PerriAutoStore
    let host = PerriAutoFixtures.host

    init(tier: ActTier = .act, hostsAccepted: [String] = [PerriAutoFixtures.host], hasKey: Bool = true,
         features: Set<String> = ["act"]) async {
        let rig = ActRig(hasKey: hasKey, features: features)
        rig.transport.primaryHostName = "studio"
        rig.feedState(tier: tier, keyId: tier == .act ? rig.keyId : nil, hostsAccepted: hostsAccepted)
        let auto = PerriAutoStore(transport: rig.transport, client: rig.client, store: rig.store,
                                  session: rig.session, clock: rig.clock)
        await actPump()
        self.rig = rig
        self.auto = auto
    }

    var arms: [[String: Any]] { rig.transport.sends("device_act_perri_auto") }
    var armData: [Data] { rig.transport.sendData("device_act_perri_auto") }
    var offs: [[String: Any]] { rig.transport.sends("device_perri_auto_off") }
    var statusReads: [[String: Any]] { rig.transport.sends("device_act_status") }
    var attempt: PerriAutoAttempt? { auto.attempts[host] }
    var phase: PerriAutoAttempt.Phase? { attempt?.phase }

    var isAccepted: Bool {
        guard let phase, case .accepted = phase else { return false }
        return true
    }

    func deliver(_ frame: HostedServerMsg) async {
        rig.transport.frames.send(frame)
        await actPump()
    }

    func card(_ entry: String, _ edit: (inout [String: Any]) -> Void = { _ in }) async throws {
        await deliver(try PerriAutoFixtures.hosted(try PerriAutoFixtures.frame(entry, host: host, edit)))
    }

    func result(_ name: String, answering actionId: String) async throws {
        await deliver(try PerriAutoFixtures.result(name, answering: actionId))
    }

    /// The sheet for the card the store holds.
    func sheet(_ op: PerriAutoOp = .arm, file: StaticString = #filePath, line: UInt = #line) throws
        -> PerriAutoSheetModel {
        let card = try XCTUnwrap(auto.cards[host], "no card", file: file, line: line)
        return PerriAutoSheetModel(host: host, card: card, op: op)
    }

    /// Confirms the sheet and waits until it is on the wire; returns the action id.
    @discardableResult
    func send(_ op: PerriAutoOp = .arm, file: StaticString = #filePath, line: UInt = #line) async throws -> String {
        let before = arms.count
        auto.confirm(try sheet(op, file: file, line: line))
        await actEventually("it is sent", file: file, line: line) { self.arms.count == before + 1 }
        let proof = try XCTUnwrap(arms.last?["proof"] as? [String: Any], file: file, line: line)
        return try XCTUnwrap(proof["action_id"] as? String, file: file, line: line)
    }

    /// Taps off and waits until it is on the wire; returns the action id.
    @discardableResult
    func off(file: StaticString = #filePath, line: UInt = #line) async throws -> String {
        let before = offs.count
        auto.turnOff(host: host)
        await actEventually("the off is sent", file: file, line: line) { self.offs.count == before + 1 }
        return try XCTUnwrap(offs.last?["action_id"] as? String, file: file, line: line)
    }

    /// Confirms and leaves the Face ID prompt up.
    func holdAtFaceID(_ op: PerriAutoOp = .arm, file: StaticString = #filePath, line: UInt = #line) async throws {
        rig.authenticator.mode = .suspend
        auto.confirm(try sheet(op, file: file, line: line))
        await actEventually("Face ID is up", file: file, line: line) { self.rig.authenticator.pendingCount == 1 }
    }

    func passFaceID() {
        rig.authenticator.resumePending(with: SpyContext())
        rig.authenticator.mode = .succeed
    }

    func pass(seconds: Int) {
        rig.time.advance(seconds: seconds)
        auto.checkTimeouts()
    }
}

// MARK: - Tests

@MainActor
final class PerriAutoClientTests: XCTestCase {

    private let armReason = "Turn on Perri's auto mode on mac-b"
    private let keepReason = "Keep Perri's auto mode on on mac-b"

    /// A setup whose Mac is off and lets this phone turn it on.
    private func armable() async throws -> PerriAutoSetup {
        let setup = await PerriAutoSetup()
        try await setup.card("personal_off_by_device")
        return setup
    }

    private func on(_ entry: String = "personal_on") async throws -> PerriAutoSetup {
        let setup = await PerriAutoSetup()
        try await setup.card(entry)
        return setup
    }

    private func assertNothingSent(_ setup: PerriAutoSetup, _ message: String,
                                   file: StaticString = #filePath, line: UInt = #line) async {
        await actSettle()
        XCTAssertTrue(setup.arms.isEmpty, "\(message): no arm", file: file, line: line)
        XCTAssertTrue(setup.offs.isEmpty, "\(message): no off", file: file, line: line)
    }

    // MARK: Face ID

    func testEveryArmAndKeepOnAsksForItsOwnFaceIDEvenInAnOpenActSession() async throws {
        let cases: [(String, PerriAutoOp, String)] = [
            ("personal_off_by_device", .arm, armReason),
            ("personal_reconfirm_due", .reconfirm, keepReason),
        ]
        for (entry, op, reason) in cases {
            let setup = try await on(entry)
            await setup.rig.unlock()

            try await setup.send(op)

            XCTAssertEqual(setup.rig.authenticator.callCount, 2, "the session's own, then this one's")
            XCTAssertEqual(setup.rig.authenticator.reasons.last, reason)
            let contexts = setup.rig.authenticator.contexts
            XCTAssertGreaterThanOrEqual(contexts[1].invalidateCount, 1, "one signature, then gone")
            XCTAssertEqual(contexts[0].invalidateCount, 0, "the Act session is left as it was")
        }
    }

    func testCancellingFaceIDSendsNothingAndLeavesNoAttempt() async throws {
        let setup = try await armable()
        setup.rig.authenticator.mode = .fail

        setup.auto.confirm(try setup.sheet())

        await actEventually("Face ID was asked") { setup.rig.authenticator.callCount == 1 }
        await actEventually("the attempt is gone") { setup.attempt == nil }
        await assertNothingSent(setup, "cancelled")
        XCTAssertNil(setup.auto.felt)
    }

    func testCancellingFaceIDPutsTheEarlierAttemptBack() async throws {
        let setup = try await armable()
        let first = try await setup.send()
        try await setup.result("scope_changed", answering: first)
        let earlier = try XCTUnwrap(setup.attempt)
        setup.rig.authenticator.mode = .fail

        setup.auto.confirm(try setup.sheet())

        await actEventually("Face ID was asked again") { setup.rig.authenticator.callCount == 2 }
        await actEventually("the earlier attempt is back") { setup.attempt == earlier }
        await actSettle()
        XCTAssertEqual(setup.arms.count, 1)
    }

    // MARK: What cannot be confirmed

    func testASheetForRulesThisBuildDoesNotHoldSendsNothing() async throws {
        let edits: [(String, (inout [String: Any]) -> Void)] = [
            ("another digest", { $0["scope_digest"] = PerriAutoFixtures.digestV2 }),
            ("an unknown version", {
                $0["rules_version"] = 2
                $0["scope_digest"] = PerriAutoFixtures.digestV2
            }),
        ]
        for (name, edit) in edits {
            let setup = await PerriAutoSetup()
            try await setup.card("personal_off_by_device", edit)

            setup.auto.confirm(try setup.sheet())

            await assertNothingSent(setup, name)
            XCTAssertEqual(setup.rig.authenticator.callCount, 0, name)
            XCTAssertNil(setup.attempt, name)
        }
    }

    func testConfirmDoesNothingWhereTheCardDoesNotOfferIt() async throws {
        let cases: [(String, PerriAutoSetup, String)] = [
            ("Watch tier", await PerriAutoSetup(tier: .watch), "personal_off_by_device"),
            ("not accepted", await PerriAutoSetup(hostsAccepted: []), "personal_off_by_device"),
            ("never on at the Mac", await PerriAutoSetup(), "personal_off"),
            ("a work Mac", await PerriAutoSetup(), "work_off"),
        ]
        for (name, setup, entry) in cases {
            try await setup.card(entry)

            setup.auto.confirm(try setup.sheet())

            await assertNothingSent(setup, name)
            XCTAssertEqual(setup.rig.authenticator.callCount, 0, name)
            XCTAssertNil(setup.attempt, name)
        }
    }

    func testASheetForAMacWithNoCardNowDoesNothing() async throws {
        let setup = await PerriAutoSetup()
        let sheet = PerriAutoSheetModel(host: "mac-b", card: try PerriAutoFixtures.card("personal_off_by_device"),
                                        op: .arm)

        setup.auto.confirm(sheet)

        await assertNothingSent(setup, "no card")
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
    }

    func testConfirmForWhatTheCardAlreadySaysSendsNothingAndAsksForNoFaceID() async throws {
        // Everything else would let these through: the Mac allows a device, this one may, and the rules match.
        let cases: [(String, PerriAutoOp)] = [
            ("personal_on", .arm),
            ("personal_reconfirm_due", .arm),
            ("personal_off_by_device", .reconfirm),
            ("personal_tripped_github_refused", .reconfirm),
            ("personal_lapsed_not_reconfirmed", .reconfirm),
        ]
        for (entry, op) in cases {
            let name = "\(op.rawValue) on \(entry)"
            let setup = try await on(entry)
            let sheet = try setup.sheet(op)
            XCTAssertEqual(setup.auto.cards[setup.host]?.deviceArm, .allowed, name)
            XCTAssertTrue(setup.auto.holdsAct, name)
            XCTAssertTrue(sheet.canConfirm, name)

            setup.auto.confirm(sheet)

            await assertNothingSent(setup, name)
            XCTAssertEqual(setup.rig.authenticator.callCount, 0, name)
            XCTAssertNil(setup.attempt, name)
            XCTAssertNil(setup.auto.felt, name)
        }
    }

    func testASecondConfirmWhileFaceIDIsUpDoesNotAskAgainAndOneArmGoesOut() async throws {
        let setup = try await armable()
        try await setup.holdAtFaceID()
        let first = try XCTUnwrap(setup.attempt)

        setup.auto.confirm(try setup.sheet())
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "not asked again")
        XCTAssertEqual(setup.rig.authenticator.pendingCount, 1)
        XCTAssertEqual(setup.attempt, first, "the first tap is still the one waiting")

        setup.passFaceID()

        await actEventually("it is sent") { !setup.arms.isEmpty }
        await actSettle()
        XCTAssertEqual(setup.arms.count, 1)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        XCTAssertEqual(setup.phase, .sending)
    }

    func testNothingIsSentWithoutATap() async throws {
        let setup = await PerriAutoSetup()
        await assertNothingSent(setup, "init")

        for entry in ["personal_off_by_device", "personal_reconfirm_due", "personal_tripped_github_refused",
                      "personal_lapsed_not_reconfirmed", "personal_on"] {
            try await setup.card(entry)
        }
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        setup.auto.didBecomeActive()
        setup.pass(seconds: 120)

        await assertNothingSent(setup, "cards, reconnect and wake")
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
    }

    // MARK: What is sent

    func testTheArmFrameIsSignedOverTheLocalDigest() async throws {
        let cases: [(String, PerriAutoOp)] = [("personal_off_by_device", .arm), ("personal_reconfirm_due", .reconfirm)]
        for (entry, op) in cases {
            let setup = try await on(entry)

            let actionId = try await setup.send(op)

            let frame = try XCTUnwrap(setup.arms.first)
            XCTAssertEqual(Set(frame.keys), ["type", "host", "op", "scope_digest", "proof"])
            XCTAssertEqual(frame["host"] as? String, "mac-b")
            XCTAssertEqual(frame["op"] as? String, op.rawValue)
            XCTAssertEqual(frame["scope_digest"] as? String, PerriAutoFixtures.digestV1)
            XCTAssertTrue(actIsLowercaseUUIDv4(actionId))
            let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
            let createdAt = try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value)
            let bytes = try ActProof.actionBytes(
                kind: .perriAuto, deviceId: setup.rig.credential.deviceId, host: "mac-b", tag: "perri",
                actionId: actionId, createdAtMs: createdAt,
                body: ActProof.perriAutoBody(op: op, scopeDigest: PerriAutoFixtures.digestV1))
            XCTAssertTrue(actVerifies(signature: try XCTUnwrap(proof["sig"] as? String), over: bytes,
                                      publicKeyX963: setup.rig.publicKeyX963), op.rawValue)
            XCTAssertEqual(setup.phase, .sending)
        }
    }

    func testRulesThatChangedDuringFaceIDAreNotAgreedTo() async throws {
        let setup = try await armable()
        try await setup.holdAtFaceID()

        try await setup.card("personal_off_by_device") { $0["scope_digest"] = PerriAutoFixtures.digestV2 }
        setup.passFaceID()

        await actEventually("it is refused") { setup.phase == .refused(.scopeChanged) }
        await assertNothingSent(setup, "other rules")
    }

    // MARK: No link, and the minute

    private func signedOffline() async throws -> PerriAutoSetup {
        let setup = try await armable()
        try await setup.holdAtFaceID()
        await setup.rig.setConnected(false)
        setup.passFaceID()
        await actEventually("it is signed and waiting") { setup.phase == .sending }
        await actSettle()
        XCTAssertTrue(setup.arms.isEmpty)
        return setup
    }

    func testWithNoLinkTheSignedArmGoesOnReconnectInsideTheMinute() async throws {
        let setup = try await signedOffline()
        let signedAtMs = setup.rig.clock.createdAtMs()
        setup.pass(seconds: 59)
        XCTAssertEqual(setup.phase, .sending)

        await setup.rig.setConnected(true)

        await actEventually("it is sent") { setup.arms.count == 1 }
        let proof = try XCTUnwrap(setup.arms.first?["proof"] as? [String: Any])
        XCTAssertEqual((proof["created_at_ms"] as? NSNumber)?.uint64Value, signedAtMs, "what was signed then")
        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "no second Face ID")
    }

    func testAnArmNeverSentExpiresAtOneMinuteAndNeverGoes() async throws {
        let setup = try await signedOffline()

        setup.pass(seconds: 61)
        XCTAssertEqual(setup.phase, .expired)

        await setup.rig.setConnected(true)
        setup.auto.didBecomeActive()
        setup.pass(seconds: 60)

        await assertNothingSent(setup, "expired")
        XCTAssertEqual(setup.phase, .expired)
    }

    func testAReconnectAfterTheMinuteSendsNothingEvenBeforeTheTimerRan() async throws {
        let setup = try await signedOffline()
        setup.rig.time.advance(seconds: 61)

        await setup.rig.setConnected(true)
        setup.auto.didBecomeActive()

        await assertNothingSent(setup, "too old")
    }

    func testASentArmWithNoResultIsAskedAboutOnceThenMayHaveReached() async throws {
        let setup = try await armable()
        let actionId = try await setup.send()

        setup.pass(seconds: 59)
        XCTAssertTrue(setup.statusReads.isEmpty)
        setup.pass(seconds: 2)
        setup.auto.checkTimeouts()

        XCTAssertEqual(setup.statusReads.count, 1)
        XCTAssertEqual(setup.statusReads.first?["host"] as? String, "mac-b")
        XCTAssertEqual(setup.statusReads.first?["action_ids"] as? [String], [actionId])
        XCTAssertEqual(setup.phase, .sending, "the read has time to be answered")

        setup.pass(seconds: 11)

        XCTAssertEqual(setup.phase, .refused(.mayHaveReached))
        setup.pass(seconds: 60)
        await actSettle()
        XCTAssertEqual(setup.arms.count, 1)
        XCTAssertEqual(setup.statusReads.count, 1)
    }

    func testAnArmTheMacNeverReceivedGoesAgainByteForByteOnlyInsideTheMinute() async throws {
        let inside = try await armable()
        let first = try await inside.send()
        inside.pass(seconds: 30)

        await inside.deliver(actResultFrame(first, .neverReceived, host: "mac-b"))

        await actEventually("it goes again") { inside.arms.count == 2 }
        XCTAssertEqual(inside.armData[1], inside.armData[0])
        XCTAssertEqual(inside.rig.authenticator.callCount, 1)

        let after = try await armable()
        let second = try await after.send()
        after.pass(seconds: 61)
        await after.deliver(actResultFrame(second, .neverReceived, host: "mac-b"))
        await actSettle()

        XCTAssertEqual(after.arms.count, 1)
        XCTAssertEqual(after.phase, .expired)
    }

    /// The automatic refresh after a gap waits for `awaitsHost`: a tap with no answer must let go of it.
    func testATapIsAwaitedFromFaceIDUntilItsAnswerOrItsTimeIsUp() async throws {
        let arm = try await armable()
        XCTAssertFalse(arm.auto.awaitsHost)
        try await arm.holdAtFaceID()
        XCTAssertTrue(arm.auto.awaitsHost, "Face ID is up")
        arm.passFaceID()
        await actEventually("it is sent") { arm.arms.count == 1 }
        XCTAssertTrue(arm.auto.awaitsHost, "on its way")
        arm.pass(seconds: 61)
        arm.pass(seconds: 11)
        XCTAssertFalse(arm.auto.awaitsHost, "nobody answered")

        let off = try await on()
        let actionId = try await off.off()
        XCTAssertTrue(off.auto.awaitsHost)
        try await off.result("off", answering: actionId)
        XCTAssertFalse(off.auto.awaitsHost, "answered")
    }

    // MARK: Results

    func testEveryRefusalOfAnArmKeepsItsReason() async throws {
        let cases: [(String, ActRefusalReason)] = [
            ("auto_unavailable", .autoUnavailable), ("egress_metadata", .egressMetadata),
            ("kind_not_allowed", .kindNotAllowed), ("not_configured_at_mac", .notConfiguredAtMac),
            ("not_open", .notOpen), ("scope_changed", .scopeChanged),
        ]
        for (name, reason) in cases {
            let setup = try await armable()
            let actionId = try await setup.send()

            try await setup.result(name, answering: actionId)

            XCTAssertEqual(setup.phase, .refused(reason), name)
        }
    }

    func testAnAnsweredArmOrKeepOnIsAccepted() async throws {
        let arm = try await armable()
        try await arm.result("on", answering: try await arm.send())
        XCTAssertTrue(arm.isAccepted, "\(String(describing: arm.phase))")
        XCTAssertEqual(arm.attempt?.kind, .turnOn)
        XCTAssertEqual(arm.auto.felt?.event, .turnedOn)

        let keep = try await on("personal_reconfirm_due")
        try await keep.result("reconfirmed", answering: try await keep.send(.reconfirm))
        XCTAssertTrue(keep.isAccepted, "\(String(describing: keep.phase))")
        XCTAssertEqual(keep.attempt?.kind, .keepOn)
    }

    func testEveryResultOfAnOff() async throws {
        let accepted = try await on()
        try await accepted.result("off", answering: try await accepted.off())
        XCTAssertTrue(accepted.isAccepted, "\(String(describing: accepted.phase))")
        XCTAssertEqual(accepted.attempt?.kind, .turnOff)

        let refusals: [(String, ActRefusalReason)] = [
            ("off_host_unreachable", .hostUnreachable), ("off_kind_not_allowed", .kindNotAllowed),
        ]
        for (name, reason) in refusals {
            let setup = try await on()
            try await setup.result(name, answering: try await setup.off())
            XCTAssertEqual(setup.phase, .refused(reason), name)
        }
    }

    func testAnAcceptedAttemptStaysUntilTheCardMoves() async throws {
        let setup = try await armable()
        try await setup.result("on", answering: try await setup.send())

        try await setup.card("personal_off_by_device")
        XCTAssertTrue(setup.isAccepted, "the same card again")

        try await setup.card("personal_on")
        XCTAssertNil(setup.attempt)
    }

    func testItRemembersThatTheOffWasMadeHere() async throws {
        let setup = try await on()
        XCTAssertNil(setup.auto.turnedOffHereAtMs(host: "mac-b"))

        try await setup.result("off", answering: try await setup.off())

        let at = try XCTUnwrap(setup.auto.turnedOffHereAtMs(host: "mac-b"))
        XCTAssertLessThanOrEqual(abs(at - 1_795_000_001_000), 120_000, "about when the Mac did it")
        XCTAssertNil(setup.auto.turnedOffHereAtMs(host: "air"))
    }

    func testAnAutoModeThatStoppedByItselfIsFelt() async throws {
        let setup = try await on()

        try await setup.card("personal_tripped_github_refused")

        XCTAssertEqual(setup.auto.felt?.event, .stopped)
    }

    func testWhatHappenedWhileTheLinkWasDownIsNotFelt() async throws {
        let setup = try await on()
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)

        try await setup.card("personal_tripped_github_refused")

        XCTAssertNil(setup.auto.felt)
    }

    // MARK: Turning it off

    func testTurningItOffAsksForNothingAndSendsAnUnsignedFrame() async throws {
        let setup = try await on()
        await setup.rig.unlock()

        let actionId = try await setup.off()

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "only the one that opened the session")
        let frame = try XCTUnwrap(setup.offs.first)
        XCTAssertEqual(Set(frame.keys), ["type", "host", "action_id"])
        XCTAssertEqual(frame["host"] as? String, "mac-b")
        XCTAssertTrue(actIsLowercaseUUIDv4(actionId))
        XCTAssertEqual(setup.phase, .sending)
    }

    func testAViewDeviceWithNoKeyAndNoActCanTurnItOff() async throws {
        let setup = await PerriAutoSetup(tier: .watch, hostsAccepted: [], hasKey: false, features: [])
        try await setup.card("personal_on")

        try await setup.off()

        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
    }

    func testAWorkMacCanBeTurnedOff() async throws {
        let setup = try await on("work_on")

        let actionId = try await setup.off()
        try await setup.result("off", answering: actionId)

        XCTAssertTrue(setup.isAccepted, "\(String(describing: setup.phase))")
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
    }

    func testADoubleTapSendsOneOff() async throws {
        let setup = try await on()

        setup.auto.turnOff(host: "mac-b")
        setup.auto.turnOff(host: "mac-b")

        await actEventually("the off is sent") { !setup.offs.isEmpty }
        setup.auto.turnOff(host: "mac-b")
        await actSettle()
        XCTAssertEqual(setup.offs.count, 1)
    }

    func testEveryNewOffTapHasItsOwnId() async throws {
        let setup = try await on()
        let first = try await setup.off()
        try await setup.result("off_host_unreachable", answering: first)

        let second = try await setup.off()

        XCTAssertNotEqual(second, first)
    }

    func testWithNoLinkTheOffGoesOnReconnectInsideItsWindow() async throws {
        let setup = try await on()
        await setup.rig.setConnected(false)
        setup.auto.turnOff(host: "mac-b")
        setup.pass(seconds: 14)
        XCTAssertEqual(setup.phase, .sending)
        XCTAssertTrue(setup.offs.isEmpty)

        await setup.rig.setConnected(true)

        await actEventually("the off is sent") { setup.offs.count == 1 }
    }

    func testAnOffOlderThanItsWindowIsNeverSent() async throws {
        let setup = try await on()
        await setup.rig.setConnected(false)
        setup.auto.turnOff(host: "mac-b")

        setup.pass(seconds: 16)
        XCTAssertEqual(setup.phase, .noAnswer)

        await setup.rig.setConnected(true)
        setup.auto.didBecomeActive()
        setup.pass(seconds: 60)

        await assertNothingSent(setup, "an old off could turn off a permission given since")
        XCTAssertEqual(setup.phase, .noAnswer)
    }

    func testASentOffWithNoAnswerSaysSoAndIsNotSentAgain() async throws {
        let setup = try await on()
        try await setup.off()

        setup.pass(seconds: 16)
        XCTAssertEqual(setup.phase, .noAnswer)
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        setup.auto.didBecomeActive()
        await actSettle()

        XCTAssertEqual(setup.offs.count, 1)
    }

    // MARK: Off beats an arm on its way

    func testAnOffDropsASignedArmStillWaitingForTheLink() async throws {
        let setup = try await signedOffline()

        setup.auto.turnOff(host: "mac-b")
        await setup.rig.setConnected(true)

        await actEventually("the off is sent") { setup.offs.count == 1 }
        setup.auto.didBecomeActive()
        await actSettle()
        XCTAssertTrue(setup.arms.isEmpty)
        XCTAssertEqual(setup.attempt?.kind, .turnOff)
    }

    func testAnOffWhileFaceIDIsUpMeansTheArmIsNeverSent() async throws {
        let setup = try await armable()
        try await setup.holdAtFaceID()

        try await setup.off()
        setup.passFaceID()
        await actSettle()

        XCTAssertTrue(setup.arms.isEmpty)
        XCTAssertEqual(setup.attempt?.kind, .turnOff)
    }

    func testAnOffMeansASentArmIsNotSentAgain() async throws {
        let setup = try await armable()
        let arm = try await setup.send()

        try await setup.off()
        await setup.deliver(actResultFrame(arm, .neverReceived, host: "mac-b"))
        await actSettle()

        XCTAssertEqual(setup.arms.count, 1)
        XCTAssertEqual(setup.attempt?.kind, .turnOff)
    }

    // MARK: Cards, wipe

    func testEachMacsCardIsReplacedByItsNext() async throws {
        let setup = try await on()

        try await setup.card("personal_off_by_device")

        XCTAssertEqual(setup.auto.cards["mac-b"]?.state, .off)
        XCTAssertEqual(setup.auto.cards.count, 1)
    }

    func testAFrameThatNamesNoMacIsIgnored() async throws {
        let setup = await PerriAutoSetup()

        await setup.deliver(HostedServerMsg(host: nil, msg: .perriAutoStatus(
            try PerriAutoFixtures.card("personal_on"))))

        XCTAssertTrue(setup.auto.cards.isEmpty)
    }

    func testAWipeForgetsEverything() async throws {
        let setup = try await on()
        let actionId = try await setup.off()
        try await setup.result("off", answering: actionId)

        setup.auto.wipe()

        XCTAssertTrue(setup.auto.cards.isEmpty)
        XCTAssertTrue(setup.auto.attempts.isEmpty)
        XCTAssertNil(setup.auto.felt)
        XCTAssertNil(setup.auto.turnedOffHereAtMs(host: "mac-b"))
        try await setup.result("off", answering: actionId)
        XCTAssertTrue(setup.auto.attempts.isEmpty, "a late result brings nothing back")
    }

    func testAWipeDropsWhatWasWaitingToGo() async throws {
        let arm = try await signedOffline()
        arm.auto.wipe()
        await arm.rig.setConnected(true)
        arm.auto.didBecomeActive()
        await assertNothingSent(arm, "a waiting arm")
        XCTAssertTrue(arm.auto.attempts.isEmpty)

        let off = try await on()
        await off.rig.setConnected(false)
        off.auto.turnOff(host: "mac-b")
        off.auto.wipe()
        await off.rig.setConnected(true)
        off.auto.didBecomeActive()
        await assertNothingSent(off, "a waiting off")
    }

    func testAWipeWhileFaceIDIsUpSendsNothing() async throws {
        let setup = try await armable()
        try await setup.holdAtFaceID()

        setup.auto.wipe()
        setup.passFaceID()

        await assertNothingSent(setup, "wiped")
        XCTAssertTrue(setup.auto.attempts.isEmpty)
    }

    // MARK: The client's own guard on the unsigned off

    func testTheOffLeavesOnlyAnActiveAndConnectedAppAndNeedsNothingElse() async throws {
        let rig = ActRig(hasKey: false, features: [], active: false)
        let golden = try PerriDecisionFixtures.object("client-device-perri-auto-off.json")
        let actionId = try XCTUnwrap(golden["action_id"] as? String)

        XCTAssertEqual(rig.client.sendPerriAutoOff(host: "mac-b", actionId: actionId), .notActive)
        rig.session.scenePhaseChanged(to: .active)
        await rig.setConnected(false)
        XCTAssertEqual(rig.client.sendPerriAutoOff(host: "mac-b", actionId: actionId), .disconnected)
        XCTAssertTrue(rig.transport.sent.isEmpty)

        await rig.setConnected(true)
        XCTAssertNil(rig.client.sendPerriAutoOff(host: "mac-b", actionId: actionId))

        XCTAssertEqual(rig.transport.sends("device_perri_auto_off").map { $0 as NSDictionary },
                       [golden as NSDictionary])
        XCTAssertEqual(rig.authenticator.callCount, 0)
    }
}
