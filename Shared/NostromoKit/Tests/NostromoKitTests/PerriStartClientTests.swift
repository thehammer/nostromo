// NostromoKit — PerriStartClientTests.swift
//
// Starting Perri's review on a personal Mac from this device, with the real stack and the fakes at the
// edges (software key, fake authenticator, fake transport, hand-moved clocks): `PerriStartStore` first,
// then the same thing through `DaemonStore`. What these guard:
//   * a tap does nothing at all unless this device may start on that Mac; Face ID is asked only when no
//     Act session is open, and cancelling it sends nothing and leaves things as they were;
//   * one tap is one signed `device_act_perri_start`; a double tap sends once;
//   * the answer, the silence and the lateness of an answer each end in the right state;
//   * an unanswered start goes again only on a tap, byte for byte, inside its window;
//   * NOTHING else ever sends a start: not a reconnect, not becoming active, not a timer, not a
//     projection, not building or connecting a store;
//   * a wipe leaves nothing behind, and a late answer brings nothing back;
//   * the store keeps each Mac's projection, never on disk, and offers Start only where the card does.
//
// Nothing here uses the wall clock: the rig's clocks move by hand.

import XCTest
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class PerriStartClientTests: XCTestCase {

    private typealias Phase = PerriStartAttempt.Phase

    private static let primary = "studio"
    /// The host the daemon's goldens name.
    private static let host = "mac-b"
    private static let otherHost = "air"
    private static let goldenRunId = "RunRunRunRunRunRunRun0"
    private static let goldenAtMs: Int64 = 1_795_000_001_000

    private struct Setup {
        let rig: ActRig
        let starts: PerriStartStore
    }

    private func makeSetup(features: Set<String> = ["act"], hasKey: Bool = true, tier: ActTier? = .act,
                           keyId: String? = nil,
                           hostsAccepted: [String] = [PerriStartClientTests.host, PerriStartClientTests.otherHost],
                           connected: Bool = true) async -> Setup {
        let rig = ActRig(hasKey: hasKey, connected: connected, features: features)
        rig.transport.primaryHostName = Self.primary
        if let tier { rig.feedState(tier: tier, keyId: keyId ?? rig.keyId, hostsAccepted: hostsAccepted) }
        let starts = PerriStartStore(transport: rig.transport, client: rig.client, store: rig.store,
                                     session: rig.session, clock: rig.clock)
        await actPump()
        return Setup(rig: rig, starts: starts)
    }

    // MARK: - Helpers

    private func frames(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_perri_start") }
    private func frameData(_ setup: Setup) -> [Data] { setup.rig.transport.sendData("device_act_perri_start") }
    private func statusReads(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_status") }

    private func attempt(_ setup: Setup, _ host: String = PerriStartClientTests.host) -> PerriStartAttempt? {
        setup.starts.attempts[host]
    }

    private func phase(_ setup: Setup, _ host: String = PerriStartClientTests.host) -> Phase? {
        attempt(setup, host)?.phase
    }

    private func actionId(_ frame: [String: Any]) throws -> String {
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        return try XCTUnwrap(proof["action_id"] as? String)
    }

    private func createdAtMs(_ frame: [String: Any]) throws -> UInt64 {
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        return try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value)
    }

    /// Taps Start and waits until it is on the wire; returns its action id.
    @discardableResult
    private func startAndSend(_ setup: Setup, _ host: String = PerriStartClientTests.host) async throws -> String {
        let before = frames(setup).count
        setup.starts.start(host: host)
        await actEventually("the start is sent") { self.frames(setup).count == before + 1 }
        return try actionId(try XCTUnwrap(frames(setup).last))
    }

    private func deliver(_ setup: Setup, _ frame: HostedServerMsg) async {
        setup.rig.transport.frames.send(frame)
        await actPump()
    }

    private func result(_ setup: Setup, _ id: String, _ state: ActResultState,
                        reason: ActRefusalReason? = nil) async {
        await deliver(setup, actResultFrame(id, state, host: Self.host, reason: reason))
    }

    /// The golden result frame `name`, answering the action `id` instead of the golden's own.
    private func goldenResult(_ name: String, answering id: String,
                              from filePath: String = #filePath) throws -> HostedServerMsg {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/act/server-device-act-result-perri.json")
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        let golden = try actJSONObject(try Data(contentsOf: url))
        var object = try XCTUnwrap(golden[name] as? [String: Any], name)
        object["action_id"] = id
        return ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object))
    }

    /// Puts the Face ID prompt up for a tap and leaves it there.
    private func holdAtFaceID(_ setup: Setup) async {
        setup.rig.authenticator.mode = .suspend
        setup.starts.start(host: Self.host)
        await actEventually("Face ID is up") { setup.rig.authenticator.pendingCount == 1 }
    }

    private func passFaceID(_ setup: Setup) {
        setup.rig.authenticator.resumePending(with: SpyContext())
        setup.rig.authenticator.mode = .succeed
    }

    /// An attempt that was signed and could not go: the link went while Face ID was up.
    private func makeNotSent(_ setup: Setup) async {
        await holdAtFaceID(setup)
        await setup.rig.setConnected(false)
        passFaceID(setup)
        await actEventually("the start is not sent") { self.phase(setup) == Phase.notSent }
    }

    /// An attempt that was sent and has had no answer for more than 30 s.
    @discardableResult
    private func makeNoAnswer(_ setup: Setup) async throws -> String {
        let id = try await startAndSend(setup)
        setup.rig.time.advance(seconds: 31)
        setup.starts.checkTimeouts()
        XCTAssertEqual(phase(setup), Phase.noAnswer)
        return id
    }

    private func running(_ state: PerriDeviceRunState, runId: String = "run-1") -> PerriDeviceState {
        PerriDeviceState(
            gate: .open, queueCount: 27,
            run: PerriDeviceRun(runId: runId, state: state,
                                startedBy: PerriDeviceRunStarter(kind: .mac, name: Self.host),
                                startedAtMs: 1, updatedAtMs: 2),
            updatedAtMs: 2)
    }

    // MARK: - Face ID

    func testTheAnswerWindowIsThirtySeconds() {
        XCTAssertEqual(PerriStartStore.answerWindow, .seconds(30))
    }

    func testATapWithNoSessionOpenAsksForFaceIDSayingWhatItIsForThenSendsOnce() async throws {
        let setup = await makeSetup()

        try await startAndSend(setup)

        XCTAssertEqual(setup.rig.authenticator.reasons, ["Start Perri's review on mac-b"])
        XCTAssertEqual(ActCopy.perriStartReason(host: "mac-b"), "Start Perri's review on mac-b")
        XCTAssertEqual(frames(setup).count, 1)
        XCTAssertEqual(phase(setup), Phase.sending)
    }

    func testATapInAnOpenSessionAsksForNothing() async throws {
        let setup = await makeSetup()
        await setup.rig.unlock()

        try await startAndSend(setup)

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "only the one that opened the session")
        XCTAssertEqual(phase(setup), Phase.sending)
    }

    func testWhileFaceIDIsUpNothingIsSentAndASecondTapDoesNothing() async throws {
        let setup = await makeSetup()
        await holdAtFaceID(setup)
        let first = try XCTUnwrap(attempt(setup))
        XCTAssertEqual(first.phase, .authenticating)
        XCTAssertTrue(frames(setup).isEmpty)

        setup.starts.start(host: Self.host)
        passFaceID(setup)
        await actEventually("the start is sent") { !self.frames(setup).isEmpty }
        await actSettle()

        XCTAssertEqual(frames(setup).count, 1)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        XCTAssertEqual(attempt(setup)?.id, first.id, "the same tap")
    }

    func testASecondTapWhileTheStartIsBeingSentDoesNothing() async throws {
        let setup = await makeSetup()
        try await startAndSend(setup)
        let first = try XCTUnwrap(attempt(setup))

        setup.starts.start(host: Self.host)
        await actSettle()

        XCTAssertEqual(frames(setup).count, 1)
        XCTAssertEqual(attempt(setup), first)
    }

    func testAStartOnOneMacDoesNotHoldUpAnother() async throws {
        let setup = await makeSetup()
        await setup.rig.unlock()

        try await startAndSend(setup, Self.host)
        try await startAndSend(setup, Self.otherHost)

        XCTAssertEqual(frames(setup).map { $0["host"] as? String }, ["mac-b", "air"])
        XCTAssertEqual(phase(setup, Self.host), Phase.sending)
        XCTAssertEqual(phase(setup, Self.otherHost), Phase.sending)
    }

    func testCancellingFaceIDSendsNothingAndLeavesNoAttempt() async {
        let setup = await makeSetup()
        setup.rig.authenticator.mode = .fail

        setup.starts.start(host: Self.host)
        await actEventually("Face ID was asked") { setup.rig.authenticator.callCount == 1 }
        await actSettle()

        XCTAssertTrue(frames(setup).isEmpty)
        XCTAssertNil(attempt(setup))
    }

    func testCancellingFaceIDPutsTheEarlierAttemptBackExactly() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)
        await result(setup, id, .refused, reason: .rateLimited)
        let earlier = try XCTUnwrap(attempt(setup))
        setup.rig.session.lock()
        setup.rig.authenticator.mode = .fail

        setup.starts.start(host: Self.host)
        await actEventually("Face ID was asked again") { setup.rig.authenticator.callCount == 2 }
        await actSettle()

        XCTAssertEqual(attempt(setup), earlier)
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testAPromptDroppedBecauseTheAppWentToTheBackgroundSendsNothing() async {
        let setup = await makeSetup()
        await holdAtFaceID(setup)

        setup.rig.session.scenePhaseChanged(to: .background)
        passFaceID(setup)
        await actSettle()

        XCTAssertTrue(frames(setup).isEmpty)
        XCTAssertNil(attempt(setup))
    }

    func testAStartWaitsForTheAppToBeActiveAgainAfterTheFaceIDSheet() async throws {
        let setup = await makeSetup()
        await holdAtFaceID(setup)

        // The system sheet leaves the app inactive, and it still is when the prompt passes.
        setup.rig.session.scenePhaseChanged(to: .inactive)
        passFaceID(setup)
        await actSettle()
        XCTAssertTrue(frames(setup).isEmpty, "nothing goes while the app is not active")

        setup.rig.session.scenePhaseChanged(to: .active)

        await actEventually("the start is sent") { self.frames(setup).count == 1 }
        XCTAssertEqual(phase(setup), Phase.sending)
    }

    // MARK: - What stops a start

    func testEveryGuardStopsATapBeforeFaceIDWithNoAttemptAndNothingSent() async {
        let cases: [(name: String, setup: Setup)] = [
            ("disconnected", await makeSetup(connected: false)),
            ("a Watch-tier device", await makeSetup(tier: .watch)),
            ("no tier yet", await makeSetup(tier: nil)),
            ("no key of its own", await makeSetup(hasKey: false)),
            ("Act held under another key", await makeSetup(keyId: "someone-elses-key-id")),
            ("a primary without Act", await makeSetup(features: [])),
            ("a Mac that has not accepted it", await makeSetup(hostsAccepted: ["elsewhere"])),
        ]
        for (name, setup) in cases {
            setup.starts.start(host: Self.host)
            await actSettle()

            XCTAssertEqual(setup.rig.authenticator.callCount, 0, "\(name): no Face ID")
            XCTAssertNil(attempt(setup), name)
            XCTAssertTrue(frames(setup).isEmpty, name)
        }
    }

    func testAGrantWithdrawnWhileFaceIDIsUpSendsNothing() async {
        let setup = await makeSetup()
        await holdAtFaceID(setup)

        setup.rig.feedState(tier: .watch, keyId: setup.rig.keyId)
        passFaceID(setup)
        await actSettle()

        XCTAssertTrue(frames(setup).isEmpty)
        XCTAssertNotEqual(phase(setup), Phase.authenticating, "and nothing is left in flight")
        XCTAssertNotEqual(phase(setup), Phase.sending)
    }

    // MARK: - What is sent

    func testTheFrameNamesTheMacCarriesNothingElseAndVerifiesUnderTheDevicesKey() async throws {
        let setup = await makeSetup()

        let id = try await startAndSend(setup)

        let frame = try XCTUnwrap(frames(setup).first)
        XCTAssertEqual(Set(frame.keys), ["type", "host", "proof"])
        XCTAssertEqual(frame["host"] as? String, "mac-b", "the satellite, not the primary")
        XCTAssertTrue(actIsLowercaseUUIDv4(id))
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        let bytes = try ActProof.actionBytes(
            kind: .perriStart, deviceId: setup.rig.credential.deviceId, host: "mac-b", tag: "perri",
            actionId: id, createdAtMs: try createdAtMs(frame), body: ActProof.perriStartBody())
        XCTAssertTrue(actVerifies(signature: try XCTUnwrap(proof["sig"] as? String), over: bytes,
                                  publicKeyX963: setup.rig.publicKeyX963))
    }

    func testASignedStartNeedsAnUnlockedActSessionToGo() async throws {
        let setup = await makeSetup()
        let envelope = try setup.rig.client.signPerriStart(host: Self.host, signer: setup.rig.ownSigner)

        XCTAssertEqual(setup.rig.client.transmit(envelope), .locked)
        XCTAssertTrue(frames(setup).isEmpty)

        await setup.rig.unlock()

        XCTAssertNil(setup.rig.client.transmit(envelope))
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testALinkGoneByTheTimeFaceIDPassesLeavesItNotSent() async {
        let setup = await makeSetup()

        await makeNotSent(setup)

        XCTAssertTrue(frames(setup).isEmpty)
    }

    func testAPromptAnsweredMoreThan110SecondsAfterTheTapExpiresAndSendsNothing() async {
        let setup = await makeSetup()
        await holdAtFaceID(setup)

        setup.rig.time.advance(seconds: 111)
        passFaceID(setup)

        await actEventually("the tap expired") { self.phase(setup) == Phase.refused(.expired) }
        XCTAssertTrue(frames(setup).isEmpty)
    }

    func testAPromptAnsweredInsideTheWindowStillSends() async {
        let setup = await makeSetup()
        await holdAtFaceID(setup)

        setup.rig.time.advance(seconds: 109)
        passFaceID(setup)

        await actEventually("the start is sent") { self.frames(setup).count == 1 }
    }

    // MARK: - Answers

    func testARunStartedOrAlreadyInProgressIsStartedWithItsRunAndTime() async throws {
        for name in ["run_started", "run_in_progress"] {
            let setup = await makeSetup()
            let id = try await startAndSend(setup)

            await deliver(setup, try goldenResult(name, answering: id))

            XCTAssertEqual(phase(setup), Phase.started(runId: Self.goldenRunId, atMs: Self.goldenAtMs), name)
        }
    }

    func testARefusalKeepsItsReason() async throws {
        let golden: [(String, ActRefusalReason)] = [
            ("clock_skew", .clockSkew), ("not_accepted", .notAccepted), ("not_answerable", .notAnswerable),
            ("perri_off", .perriOff), ("perri_unavailable", .perriUnavailable),
        ]
        for (name, reason) in golden {
            let setup = await makeSetup()
            let id = try await startAndSend(setup)
            await deliver(setup, try goldenResult(name, answering: id))
            XCTAssertEqual(phase(setup), Phase.refused(reason), name)
        }
        for reason in [ActRefusalReason.hostUnreachable, .rateLimited, .expired, .badProof, .unknown] {
            let setup = await makeSetup()
            let id = try await startAndSend(setup)
            await result(setup, id, .refused, reason: reason)
            XCTAssertEqual(phase(setup), Phase.refused(reason), "\(reason)")
        }
    }

    func testALostStartMayHaveReachedTheMac() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)

        await result(setup, id, .lost, reason: .mayHaveReached)

        XCTAssertEqual(phase(setup), Phase.refused(.mayHaveReached))
    }

    func testAStartTheMacNeverReceivedHasNoAnswerAndIsNotSentAgainByItself() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)

        await result(setup, id, .neverReceived)
        await actSettle()

        XCTAssertEqual(phase(setup), Phase.noAnswer)
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testAnAcknowledgementAWordThisBuildDoesNotKnowOrAnotherActionsAnswerKeepsItWaiting() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)

        await result(setup, id, .received)
        await result(setup, id, .unrecognized)
        await result(setup, "someone-elses-action", .refused, reason: .rateLimited)
        await deliver(setup, try goldenResult("run_started", answering: "someone-elses-action"))
        await actSettle()

        XCTAssertEqual(phase(setup), Phase.sending)
        await deliver(setup, try goldenResult("run_started", answering: id))
        XCTAssertEqual(phase(setup), Phase.started(runId: Self.goldenRunId, atMs: Self.goldenAtMs))
    }

    // MARK: - Silence

    func testThirtySecondsWithNoAnswerIsSaidAndAskedAboutOnceAndNotSentAgain() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)

        setup.rig.time.advance(seconds: 29)
        setup.starts.checkTimeouts()
        XCTAssertEqual(phase(setup), Phase.sending, "29 s is not yet silence")
        XCTAssertTrue(statusReads(setup).isEmpty)

        setup.rig.time.advance(seconds: 2)
        setup.starts.checkTimeouts()
        setup.starts.checkTimeouts()

        XCTAssertEqual(phase(setup), Phase.noAnswer)
        XCTAssertEqual(statusReads(setup).count, 1, "one read")
        XCTAssertEqual(statusReads(setup).first?["host"] as? String, "mac-b")
        XCTAssertEqual(statusReads(setup).first?["action_ids"] as? [String], [id])
        XCTAssertEqual(frames(setup).count, 1, "a read, not another start")
    }

    func testAnUnansweredStartExpires110SecondsAfterItWasSigned() async throws {
        let setup = await makeSetup()
        try await makeNoAnswer(setup)

        setup.rig.time.advance(seconds: 69)     // 100 s
        setup.starts.checkTimeouts()
        XCTAssertEqual(phase(setup), Phase.noAnswer)

        setup.rig.time.advance(seconds: 11)     // 111 s
        setup.starts.checkTimeouts()

        XCTAssertEqual(phase(setup), Phase.refused(.expired))
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testAStartThatWasNeverSentExpiresTooAndIsStillNotSent() async {
        let setup = await makeSetup()
        await makeNotSent(setup)
        await setup.rig.setConnected(true)

        setup.rig.time.advance(seconds: 111)
        setup.starts.checkTimeouts()

        XCTAssertEqual(phase(setup), Phase.refused(.expired))
        XCTAssertTrue(frames(setup).isEmpty)
    }

    func testAnAnsweredStartIsLeftAloneByTheTimer() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)
        await deliver(setup, try goldenResult("run_started", answering: id))

        setup.rig.time.advance(seconds: 600)
        setup.starts.checkTimeouts()

        XCTAssertEqual(phase(setup), Phase.started(runId: Self.goldenRunId, atMs: Self.goldenAtMs))
        XCTAssertTrue(statusReads(setup).isEmpty)
    }

    // MARK: - Tapping again

    func testATapOnAnUnansweredStartInsideTheWindowSendsTheSameBytesAgain() async throws {
        let setup = await makeSetup()
        try await makeNoAnswer(setup)
        let firstTap = try XCTUnwrap(attempt(setup)).id
        setup.rig.time.advance(seconds: 78)     // 109 s after the signature

        try await startAndSend(setup)

        let all = frameData(setup)
        XCTAssertEqual(all.count, 2)
        XCTAssertEqual(all[1], all[0], "the same action id, time and signature")
        XCTAssertEqual(phase(setup), Phase.sending)
        XCTAssertNotEqual(attempt(setup)?.id, firstTap, "a new tap")
        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "the session is still open")
    }

    func testATapOnAStartThatWasNeverSentSendsWhatWasSignedThen() async throws {
        let setup = await makeSetup()
        let signedAtMs = setup.rig.clock.createdAtMs()
        await makeNotSent(setup)
        await setup.rig.setConnected(true)
        setup.rig.time.advance(seconds: 20)

        try await startAndSend(setup)

        XCTAssertEqual(try createdAtMs(try XCTUnwrap(frames(setup).first)), signedAtMs)
        XCTAssertEqual(phase(setup), Phase.sending)
    }

    func testATapAfterTheSessionWasLockedAsksAgainAndStillSendsTheSameBytes() async throws {
        let setup = await makeSetup()
        try await makeNoAnswer(setup)
        setup.rig.session.lock()

        try await startAndSend(setup)

        XCTAssertEqual(setup.rig.authenticator.callCount, 2)
        let all = frameData(setup)
        XCTAssertEqual(all[1], all[0])
    }

    func testATapAfterARefusalSignsANewAction() async throws {
        for reason in [ActRefusalReason.rateLimited, .hostUnreachable, .mayHaveReached] {
            let setup = await makeSetup()
            let first = try await startAndSend(setup)
            await result(setup, first, reason == .mayHaveReached ? .lost : .refused, reason: reason)

            let second = try await startAndSend(setup)

            XCTAssertNotEqual(second, first, "\(reason)")
        }
    }

    func testATapPastTheWindowSignsANewActionWhetherOrNotTheTimerHasRun() async throws {
        for timerRan in [true, false] {
            let setup = await makeSetup()
            let first = try await makeNoAnswer(setup)
            setup.rig.time.advance(seconds: 80)     // 111 s after the signature
            if timerRan { setup.starts.checkTimeouts() }

            let second = try await startAndSend(setup)

            XCTAssertNotEqual(second, first, "timer ran: \(timerRan)")
            XCTAssertEqual(try createdAtMs(try XCTUnwrap(frames(setup).last)), setup.rig.clock.createdAtMs())
        }
    }

    func testEveryGuardStopsASecondSendTooAndKeepsTheAttempt() async throws {
        let setup = await makeSetup()
        try await makeNoAnswer(setup)
        let before = try XCTUnwrap(attempt(setup))

        await setup.rig.setConnected(false)
        setup.starts.start(host: Self.host)
        await actSettle()
        XCTAssertEqual(attempt(setup), before, "disconnected")

        await setup.rig.setConnected(true)
        setup.rig.feedState(tier: .act, keyId: setup.rig.keyId, hostsAccepted: [])
        setup.starts.start(host: Self.host)
        await actSettle()
        XCTAssertEqual(attempt(setup), before, "no longer accepted")
        XCTAssertEqual(frames(setup).count, 1)
    }

    // MARK: - Nothing is sent without a tap

    func testBuildingConnectingAndTickingAStoreSendsNothingAndAsksForNothing() async {
        let setup = await makeSetup()

        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        setup.starts.didBecomeActive()
        setup.starts.noteProjection(host: Self.host, state: running(.running))
        setup.starts.checkTimeouts()
        await actSettle()

        XCTAssertTrue(frames(setup).isEmpty)
        XCTAssertTrue(statusReads(setup).isEmpty)
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        XCTAssertTrue(setup.starts.attempts.isEmpty)
    }

    func testAReconnectAsksAboutASentStartOnceAndDoesNotSendItAgain() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)

        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        await actSettle()

        XCTAssertEqual(statusReads(setup).count, 1)
        XCTAssertEqual(statusReads(setup).first?["action_ids"] as? [String], [id])
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testBecomingActiveAsksAboutASentStartOnceAndDoesNotSendItAgain() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)

        setup.starts.didBecomeActive()
        await actSettle()

        XCTAssertEqual(statusReads(setup).count, 1)
        XCTAssertEqual(statusReads(setup).first?["action_ids"] as? [String], [id])
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testAnUnansweredStartIsNeverSentAgainByAReconnectAWakeOrTheTimer() async throws {
        let setup = await makeSetup()
        try await makeNoAnswer(setup)

        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        setup.starts.didBecomeActive()
        setup.starts.checkTimeouts()
        setup.rig.time.advance(seconds: 120)
        setup.starts.checkTimeouts()
        await actSettle()

        XCTAssertEqual(frames(setup).count, 1)
    }

    func testAStartThatWasNeverSentIsNotAskedAboutOrSentByAReconnectOrAWake() async {
        let setup = await makeSetup()
        await makeNotSent(setup)

        await setup.rig.setConnected(true)
        setup.starts.didBecomeActive()
        setup.starts.checkTimeouts()
        await actSettle()

        XCTAssertTrue(frames(setup).isEmpty)
        XCTAssertTrue(statusReads(setup).isEmpty)
        XCTAssertEqual(phase(setup), Phase.notSent)
    }

    // MARK: - Late answers

    func testARunStartedThatArrivesAfterNoAnswerOrAfterItExpiredStillCounts() async throws {
        for expired in [false, true] {
            let setup = await makeSetup()
            let id = try await makeNoAnswer(setup)
            if expired {
                setup.rig.time.advance(seconds: 80)
                setup.starts.checkTimeouts()
                XCTAssertEqual(phase(setup), Phase.refused(.expired))
            }

            await deliver(setup, try goldenResult("run_started", answering: id))

            XCTAssertEqual(phase(setup), Phase.started(runId: Self.goldenRunId, atMs: Self.goldenAtMs),
                           "expired: \(expired)")
        }
    }

    func testASentStartThatExpiredHereIsStillAskedAboutBecauseTheMacMayHaveRunIt() async throws {
        let setup = await makeSetup()
        let id = try await makeNoAnswer(setup)
        setup.rig.time.advance(seconds: 80)
        setup.starts.checkTimeouts()
        XCTAssertEqual(phase(setup), Phase.refused(.expired))
        let before = statusReads(setup).count

        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        await actSettle()

        XCTAssertEqual(statusReads(setup).count, before + 1)
        XCTAssertEqual(statusReads(setup).last?["action_ids"] as? [String], [id])
        XCTAssertEqual(frames(setup).count, 1, "a read, not another start")
    }

    func testAStartTheMacSaysItNeverGotIsNotAskedAboutAgain() async throws {
        let setup = await makeSetup()
        let id = try await makeNoAnswer(setup)
        await result(setup, id, .neverReceived)
        let before = statusReads(setup).count

        setup.starts.didBecomeActive()
        await actSettle()

        XCTAssertEqual(statusReads(setup).count, before)
    }

    func testComingBackAfterThirtySecondsAsksOnceNotTwice() async throws {
        let setup = await makeSetup()
        try await startAndSend(setup)
        setup.rig.time.advance(seconds: 31)

        setup.starts.didBecomeActive()
        await actSettle()

        XCTAssertEqual(phase(setup), Phase.noAnswer)
        XCTAssertEqual(statusReads(setup).count, 1)
    }

    func testASecondCopyThePrimaryTurnsAwayDoesNotDenyTheFirst() async throws {
        for reason in [ActRefusalReason.hostUnreachable, .rateLimited] {
            let setup = await makeSetup()
            let id = try await makeNoAnswer(setup)
            try await startAndSend(setup)

            await result(setup, id, .refused, reason: reason)
            XCTAssertEqual(phase(setup), Phase.refused(.mayHaveReached), "\(reason)")

            await deliver(setup, try goldenResult("run_started", answering: id))
            XCTAssertEqual(phase(setup), Phase.started(runId: Self.goldenRunId, atMs: Self.goldenAtMs), "\(reason)")
        }
    }

    func testTheMacsOwnRefusalOfASecondCopyKeepsItsReason() async throws {
        let setup = await makeSetup()
        let id = try await makeNoAnswer(setup)
        try await startAndSend(setup)

        await result(setup, id, .refused, reason: .perriOff)

        XCTAssertEqual(phase(setup), Phase.refused(.perriOff))
    }

    func testASecondCopyThatCannotGoOutLeavesNoAnswerRatherThanNoConnection() async throws {
        let setup = await makeSetup()
        try await makeNoAnswer(setup)
        setup.rig.session.lock()
        await holdAtFaceID(setup)

        await setup.rig.setConnected(false)
        passFaceID(setup)

        await actEventually("the second tap ended") { self.phase(setup) == Phase.noAnswer }
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testARefusalThatArrivesWhileFaceIDIsUpIsWhatACancelPutsBack() async throws {
        let setup = await makeSetup()
        let id = try await makeNoAnswer(setup)
        let firstTap = try XCTUnwrap(attempt(setup)).id
        setup.rig.session.lock()
        await holdAtFaceID(setup)

        await result(setup, id, .refused, reason: .perriUnavailable)
        XCTAssertEqual(phase(setup), Phase.authenticating, "the sheet is still up")
        setup.rig.session.lock()        // drops the prompt, as a cancel does
        passFaceID(setup)
        await actSettle()

        XCTAssertEqual(attempt(setup), PerriStartAttempt(id: firstTap, phase: .refused(.perriUnavailable)))
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testALateAnswerToAnAttemptThatWasReplacedIsIgnored() async throws {
        let setup = await makeSetup()
        let first = try await makeNoAnswer(setup)
        setup.rig.time.advance(seconds: 80)
        setup.starts.checkTimeouts()
        try await startAndSend(setup)

        await deliver(setup, try goldenResult("run_started", answering: first))
        await actSettle()

        XCTAssertEqual(phase(setup), Phase.sending)
    }

    // MARK: - Projections

    func testAQueuedOrRunningProjectionClearsAnAttemptThatDidNotStartTheRun() async throws {
        for state in [PerriDeviceRunState.queued, .running] {
            let refused = await makeSetup()
            let id = try await startAndSend(refused)
            await result(refused, id, .refused, reason: .rateLimited)
            let unanswered = await makeSetup()
            try await makeNoAnswer(unanswered)
            let unsent = await makeSetup()
            await makeNotSent(unsent)

            for (name, setup) in [("refused", refused), ("no answer", unanswered), ("not sent", unsent)] {
                setup.starts.noteProjection(host: Self.host, state: running(state))
                XCTAssertNil(attempt(setup), "\(name), \(state)")
            }
        }
    }

    func testARunningProjectionLeavesAStartBeingSentOrAlreadyStarted() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)
        let sending = try XCTUnwrap(attempt(setup))

        setup.starts.noteProjection(host: Self.host, state: running(.running))
        XCTAssertEqual(attempt(setup), sending)

        await deliver(setup, try goldenResult("run_started", answering: id))
        let started = try XCTUnwrap(attempt(setup))
        setup.starts.noteProjection(host: Self.host, state: running(.running))
        XCTAssertEqual(attempt(setup), started)
    }

    func testAProjectionWithNoReviewUnderWayOrForAnotherMacClearsNothing() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)
        await result(setup, id, .refused, reason: .rateLimited)
        let refused = try XCTUnwrap(attempt(setup))

        for state in [PerriDeviceRunState.done, .failed] {
            setup.starts.noteProjection(host: Self.host, state: running(state))
            XCTAssertEqual(attempt(setup), refused, "\(state)")
        }
        setup.starts.noteProjection(host: Self.host,
                                    state: PerriDeviceState(gate: .open, queueCount: 3, updatedAtMs: 2))
        XCTAssertEqual(attempt(setup), refused, "no run")
        setup.starts.noteProjection(host: Self.otherHost, state: running(.running))
        XCTAssertEqual(attempt(setup), refused, "another Mac's review")
    }

    // MARK: - Wipe

    func testAWipeForgetsEveryAttemptAndALateAnswerBringsNoneBack() async throws {
        let setup = await makeSetup()
        let id = try await startAndSend(setup)

        setup.starts.wipe()
        XCTAssertTrue(setup.starts.attempts.isEmpty)

        await deliver(setup, try goldenResult("run_started", answering: id))
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        setup.starts.didBecomeActive()
        setup.rig.time.advance(seconds: 31)
        setup.starts.checkTimeouts()
        await actSettle()

        XCTAssertTrue(setup.starts.attempts.isEmpty)
        XCTAssertEqual(frames(setup).count, 1)
        XCTAssertTrue(statusReads(setup).isEmpty)
    }

    // MARK: - Through the store

    private struct StoreRig {
        let store: DaemonStore
        let transport: ActFakeTransport
        let authenticator: FakeAuthenticator
        let keyId: String

        @MainActor var starts: [[String: Any]] { transport.sends("device_act_perri_start") }
    }

    private func makeStoreRig(cache: ContentCache? = nil, tier: ActTier = .act,
                              hostsAccepted: [String] = [PerriStartClientTests.host],
                              hosts: [(name: String, egress: String)] = [("mac-b", "personal")]) async throws
        -> StoreRig {
        let suite = "PerriStartClientTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let transport = ActFakeTransport()
        transport.primaryHostName = Self.primary
        let key = P256.Signing.PrivateKey()
        let authenticator = FakeAuthenticator()
        let credential = DeviceCredential(token: "tok_test", deviceId: "dev_0000000000000000000000",
                                          serverId: "srv-1", name: "Ada's iPhone")
        let store = DaemonStore(client: transport, cache: cache, chatCache: nil, scopeDefaults: defaults,
                                actKeyStore: SoftwareActKeyStore(key: key), actAuthenticator: authenticator,
                                actCredential: { credential })
        store.scenePhaseChanged(to: .active)
        await actPump()
        let rig = StoreRig(store: store, transport: transport, authenticator: authenticator,
                           keyId: ActFingerprint.keyId(key.publicKey.x963Representation))
        await feedHosts(rig, hosts)
        transport.frames.send(HostedServerMsg(host: nil, msg: .deviceActState(
            DeviceActStateWire(tier: tier, keyId: rig.keyId, hostsAccepted: hostsAccepted,
                               serverTimeMs: ActRig.serverTimeMs, alert: nil))))
        await actPump()
        return rig
    }

    private func makeCache() throws -> (cache: ContentCache, url: URL) {
        let url = try actTemporaryDirectory(for: self).appendingPathComponent("content-cache.json")
        return (ContentCache(url: url, debounce: 60), url)
    }

    private func send(_ rig: StoreRig, _ object: [String: Any]) async throws {
        rig.transport.frames.send(ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object)))
        await actPump()
    }

    private func feedHosts(_ rig: StoreRig, _ hosts: [(name: String, egress: String)]) async {
        let list: [[String: Any]] = hosts.map { ["name": $0.name, "egress": $0.egress] }
        try? await send(rig, ["type": "hosts", "hosts": list])
    }

    private func feedProjection(_ rig: StoreRig, host: String = PerriStartClientTests.host, gate: String = "open",
                                queue: Int = 27, run: String? = nil, runId: String = "run-1",
                                updatedAtMs: Int64 = 1_795_000_000_500) async throws {
        var runObject: Any = NSNull()
        if let run {
            runObject = [
                "run_id": runId, "state": run, "failure": NSNull(),
                "started_by": ["kind": "mac", "name": host], "started_at_ms": 1_795_000_000_000,
                "updated_at_ms": updatedAtMs, "ended_at_ms": NSNull(), "total": 27, "reviewed": 6, "decided": 4,
                "left_for_host": 2, "waiting": 0,
            ] as [String: Any]
        }
        try await send(rig, ["type": "perri_device_state", "host": host, "gate": gate, "queue_count": queue,
                             "run": runObject, "decisions": [Any](), "updated_at_ms": updatedAtMs])
    }

    private func feedQueueRows(_ rig: StoreRig, host: String) async throws {
        let item: [String: Any] = ["repo": "example-org/app", "number": 1, "title": "T", "author": "a",
                                   "bucket": "requested", "url": ""]
        try await send(rig, ["type": "perri_state", "host": host, "tag": "perri", "queue": [item],
                             "current": NSNull()])
    }

    private func storeCard(_ rig: StoreRig, _ host: String = PerriStartClientTests.host,
                      file: StaticString = #filePath, line: UInt = #line) throws -> PerriReviewCardModel {
        try XCTUnwrap(rig.store.perriReviewCard(host: host, primaryName: Self.primary), "no card for \(host)",
                      file: file, line: line)
    }

    private func tapStart(_ rig: StoreRig, _ host: String = PerriStartClientTests.host) {
        rig.store.startPerriReview(host: host, primaryName: Self.primary)
    }

    /// Taps Start on the card and waits until it is on the wire; returns its action id.
    @discardableResult
    private func storeStartAndSend(_ rig: StoreRig) async throws -> String {
        let before = rig.starts.count
        tapStart(rig)
        await actEventually("the start is sent") { rig.starts.count == before + 1 }
        return try actionId(try XCTUnwrap(rig.starts.last))
    }

    // MARK: Projections

    func testTheStoreKeepsEachMacsProjectionAndReplacesItFrameByFrame() async throws {
        let rig = try await makeStoreRig(hosts: [("mac-b", "personal"), ("air", "personal")])
        XCTAssertTrue(rig.store.hostedPerriDevice.isEmpty)

        try await feedProjection(rig, host: "mac-b", queue: 27, run: "running")
        try await feedProjection(rig, host: "air", queue: 2)

        XCTAssertEqual(rig.store.hostedPerriDevice["mac-b"]?.queueCount, 27)
        XCTAssertEqual(rig.store.hostedPerriDevice["mac-b"]?.run?.state, .running)
        XCTAssertEqual(rig.store.hostedPerriDevice["air"]?.queueCount, 2)

        try await feedProjection(rig, host: "mac-b", queue: 5)

        XCTAssertEqual(rig.store.hostedPerriDevice["mac-b"]?.queueCount, 5)
        XCTAssertNil(rig.store.hostedPerriDevice["mac-b"]?.run, "replaced, not merged")
        XCTAssertEqual(rig.store.hostedPerriDevice["air"]?.queueCount, 2)
    }

    func testAProjectionIsLastKnownContentAndSurvivesADropWithACache() async throws {
        let rig = try await makeStoreRig(cache: try makeCache().cache)
        XCTAssertFalse(rig.store.hasLastKnownContent)

        try await feedProjection(rig)
        XCTAssertTrue(rig.store.hasLastKnownContent)

        rig.transport.connectedSubject.send(false)
        await actPump()

        XCTAssertNotNil(rig.store.hostedPerriDevice["mac-b"])
    }

    func testWithNoCacheADisconnectClearsTheProjections() async throws {
        let rig = try await makeStoreRig()
        try await feedProjection(rig)
        XCTAssertNotNil(rig.store.hostedPerriDevice["mac-b"])

        rig.transport.connectedSubject.send(false)
        await actPump()

        XCTAssertTrue(rig.store.hostedPerriDevice.isEmpty)
    }

    func testAProjectionIsNeverWrittenToDisk() async throws {
        XCTAssertFalse(ContentCache.cachedTypes.contains("perri_device_state"))
        let (cache, url) = try makeCache()
        let rig = try await makeStoreRig(cache: cache)

        try await feedProjection(rig, run: "running", runId: "run-secret")
        cache.flush()

        let onDisk = try String(contentsOf: url, encoding: .utf8)   // the `hosts` frame is cached
        XCTAssertFalse(onDisk.contains("perri_device_state"))
        XCTAssertFalse(onDisk.contains("run-secret"))
    }

    func testAWipeLeavesNoProjectionNoAttemptAndNothingInFlightBringsThemBack() async throws {
        let rig = try await makeStoreRig()
        try await feedProjection(rig)
        let id = try await storeStartAndSend(rig)

        rig.store.wipeAll()

        XCTAssertTrue(rig.store.hostedPerriDevice.isEmpty)
        XCTAssertTrue(rig.store.perriStartStore.attempts.isEmpty)
        try await feedProjection(rig)
        rig.transport.frames.send(try goldenResult("run_started", answering: id))
        await actPump()
        XCTAssertTrue(rig.store.hostedPerriDevice.isEmpty)
        XCTAssertTrue(rig.store.perriStartStore.attempts.isEmpty)
    }

    func testAWipeWhileFaceIDIsUpSendsNothingAndRestoresNoEarlierAttempt() async throws {
        let rig = try await makeStoreRig()
        try await feedProjection(rig)
        let id = try await storeStartAndSend(rig)
        rig.transport.frames.send(actResultFrame(id, .refused, host: Self.host, reason: .rateLimited))
        await actPump()
        rig.store.protectedDataWillBecomeUnavailable()      // the next tap asks again
        rig.authenticator.mode = .suspend
        tapStart(rig)
        await actEventually("Face ID is up") { rig.authenticator.pendingCount == 1 }

        rig.store.wipeAll()
        rig.authenticator.resumePending(with: SpyContext())
        await actSettle()

        XCTAssertEqual(rig.starts.count, 1, "only the one before the wipe")
        XCTAssertTrue(rig.store.perriStartStore.attempts.isEmpty)
    }

    // MARK: Which Macs have a card

    func testTheCardsAreForPersonalMacsWithAProjectionAndWorkMacsWithRowsInNameOrderUnderTheScope() async throws {
        let rig = try await makeStoreRig(hosts: [
            ("zed", "personal"), ("mac-b", "personal"), ("kobe", "work"), ("air", "personal"), ("lab", "work"),
        ])
        try await feedProjection(rig, host: "zed")
        try await feedProjection(rig, host: "mac-b")
        try await feedQueueRows(rig, host: "kobe")
        func cardHosts() -> [String] { rig.store.perriReviewCardHosts(primaryName: Self.primary) }

        XCTAssertEqual(cardHosts(), ["kobe", "mac-b", "zed"])
        rig.store.selectScope(.work)
        XCTAssertEqual(cardHosts(), ["kobe"])
        rig.store.selectScope(.personal)
        XCTAssertEqual(cardHosts(), ["mac-b", "zed"])
        rig.store.selectScope(.host("zed"))
        XCTAssertEqual(cardHosts(), ["zed"])
    }

    func testAPersonalMacsCardOffersStart() async throws {
        let rig = try await makeStoreRig()
        XCTAssertNil(rig.store.perriReviewCard(host: Self.host, primaryName: Self.primary), "no projection yet")

        try await feedProjection(rig)

        let card = try storeCard(rig)
        XCTAssertEqual(card.lines, [PerriReviewCardModel.Line(.status, "Perri on mac-b · 27 PRs waiting")])
        XCTAssertEqual(card.control, .start(isEnabled: true))
    }

    func testAWorkMacsCardSaysDetailsStayOnItAndNeverStarts() async throws {
        let rig = try await makeStoreRig(hostsAccepted: ["kobe"], hosts: [("kobe", "work")])
        try await feedQueueRows(rig, host: "kobe")
        try await feedProjection(rig, host: "kobe")     // even if one were to arrive

        let card = try storeCard(rig, "kobe")
        XCTAssertEqual(card.lines,
                       [PerriReviewCardModel.Line(.status, "Perri on kobe · Details stay on kobe")])
        XCTAssertEqual(card.control, PerriReviewCardModel.Control.none)
        tapStart(rig, "kobe")
        await actSettle()
        XCTAssertEqual(rig.authenticator.callCount, 0)
        XCTAssertTrue(rig.starts.isEmpty)
    }

    func testAMacThatIsNoLongerListedIsNotReachableAndOffersNoStart() async throws {
        let rig = try await makeStoreRig()
        try await feedProjection(rig, run: "running")

        await feedHosts(rig, [])

        let card = try storeCard(rig)
        XCTAssertEqual(card.lines.first?.text, "mac-b went to sleep during the review")
        XCTAssertEqual(card.control, PerriReviewCardModel.Control.none)
    }

    func testWithThePhonesLinkDownTheCardIsLastKnownNotAwayAndStartsNothing() async throws {
        let rig = try await makeStoreRig(cache: try makeCache().cache)
        try await feedProjection(rig)

        rig.transport.connectedSubject.send(false)
        await actPump()

        let card = try storeCard(rig)
        XCTAssertEqual(card.lines, [
            PerriReviewCardModel.Line(.status, "Perri on mac-b · 27 PRs waiting"),
            PerriReviewCardModel.Line(.lastKnown, "Last known"),
        ])
        XCTAssertEqual(card.control, .start(isEnabled: false))
        tapStart(rig)
        await actSettle()
        XCTAssertEqual(rig.authenticator.callCount, 0)
        XCTAssertTrue(rig.starts.isEmpty)
    }

    func testDuringAQuietReconnectTheCardIsCurrentButStartCannotBeTapped() async throws {
        let rig = try await makeStoreRig(cache: try makeCache().cache)
        try await feedProjection(rig)

        rig.transport.quietSubject.send(true)
        await actPump()
        rig.transport.connectedSubject.send(false)
        await actPump()

        let card = try storeCard(rig)
        XCTAssertEqual(card.lines.map(\.kind), [.status], "no Last known for a link the app is remaking")
        XCTAssertEqual(card.control, .start(isEnabled: false), "a tap now would do nothing")

        rig.transport.connectedSubject.send(true)
        rig.transport.quietSubject.send(false)
        await actPump()
        XCTAssertEqual(try storeCard(rig).control, .start(isEnabled: true))
    }

    func testAMacAsleepSinceBeforeLaunchIsStillAPersonalMac() async throws {
        let rig = try await makeStoreRig(hosts: [])     // `hosts` names only the Macs connected now
        try await feedQueueRows(rig, host: Self.host)
        try await feedProjection(rig, run: "running")

        XCTAssertEqual(rig.store.perriReviewCardHosts(primaryName: Self.primary), ["mac-b"])
        XCTAssertEqual(try storeCard(rig).lines.first?.text, "mac-b went to sleep during the review")
        rig.store.selectScope(.personal)
        XCTAssertEqual(rig.store.perriReviewCardHosts(primaryName: Self.primary), ["mac-b"])
    }

    // MARK: Starting through the store

    func testTheStoreStartsNothingTheCardDoesNotOffer() async throws {
        let watch = try await makeStoreRig(tier: .watch)
        try await feedProjection(watch)
        let notAccepted = try await makeStoreRig(hostsAccepted: [])
        try await feedProjection(notAccepted)
        let switchedOff = try await makeStoreRig()
        try await feedProjection(switchedOff, gate: "switched_off", queue: 0)
        let perriOff = try await makeStoreRig()
        try await feedProjection(perriOff, gate: "perri_off", queue: 0)
        let queued = try await makeStoreRig()
        try await feedProjection(queued, run: "queued")
        let running = try await makeStoreRig()
        try await feedProjection(running, run: "running")
        let unknownRun = try await makeStoreRig()
        try await feedProjection(unknownRun, run: "warping")
        let away = try await makeStoreRig()
        try await feedProjection(away)
        await feedHosts(away, [])
        let noProjection = try await makeStoreRig()
        let neverListed = try await makeStoreRig(hosts: [])
        try await feedProjection(neverListed)

        let cases: [(String, StoreRig)] = [
            ("Watch tier", watch), ("not accepted", notAccepted), ("switched off", switchedOff),
            ("Perri not set up", perriOff), ("queued", queued), ("running", running),
            ("unknown run state", unknownRun), ("away", away), ("no projection", noProjection),
            ("a Mac never listed", neverListed),
        ]
        for (name, rig) in cases {
            tapStart(rig)
            await actSettle()

            XCTAssertEqual(rig.authenticator.callCount, 0, "\(name): no Face ID")
            XCTAssertTrue(rig.starts.isEmpty, name)
            XCTAssertTrue(rig.store.perriStartStore.attempts.isEmpty, name)
        }
    }

    func testATapOnTheCardAsksOnceSendsOnceAndTheCardFollowsTheStart() async throws {
        let rig = try await makeStoreRig()
        try await feedProjection(rig)
        rig.authenticator.mode = .suspend

        tapStart(rig)
        await actEventually("Face ID is up") { rig.authenticator.pendingCount == 1 }
        XCTAssertEqual(try storeCard(rig).control, .start(isEnabled: false))
        tapStart(rig)
        rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the start is sent") { !rig.starts.isEmpty }
        await actSettle()
        tapStart(rig)
        await actSettle()

        XCTAssertEqual(rig.authenticator.reasons, ["Start Perri's review on mac-b"])
        XCTAssertEqual(rig.starts.count, 1)
        XCTAssertEqual(try storeCard(rig).lines, [PerriReviewCardModel.Line(.status, "Starting on mac-b…")])
        XCTAssertEqual(try storeCard(rig).control, .starting)

        let id = try actionId(try XCTUnwrap(rig.starts.first))
        rig.transport.frames.send(try goldenResult("run_started", answering: id))
        await actPump()

        XCTAssertEqual(try storeCard(rig).lines.map(\.kind), [.status, .detail])
        XCTAssertTrue(try storeCard(rig).lines.first?.text.hasPrefix("Queued · ") ?? false)
        XCTAssertEqual(try storeCard(rig).lines.last?.text, "Perri is starting on mac-b")
        XCTAssertEqual(try storeCard(rig).control, PerriReviewCardModel.Control.none)

        try await feedProjection(rig, run: "running", runId: Self.goldenRunId, updatedAtMs: 1_795_000_002_000)

        XCTAssertTrue(try storeCard(rig).lines.first?.text.hasPrefix("Reviewing · 6 of 27 · since ") ?? false)
    }

    func testAProjectionShowingAReviewClearsARefusedAttemptInTheStore() async throws {
        let rig = try await makeStoreRig()
        try await feedProjection(rig)
        let id = try await storeStartAndSend(rig)
        rig.transport.frames.send(actResultFrame(id, .refused, host: Self.host, reason: .rateLimited))
        await actPump()
        XCTAssertEqual(rig.store.perriStartStore.attempts["mac-b"]?.phase, Phase.refused(.rateLimited))
        XCTAssertEqual(try storeCard(rig).lines.last?.kind, .notStarted)

        try await feedProjection(rig, run: "running")

        XCTAssertNil(rig.store.perriStartStore.attempts["mac-b"])
    }

    func testTheAppBecomingActiveAsksTheStoreAboutASentStartWithoutSendingIt() async throws {
        let rig = try await makeStoreRig()
        try await feedProjection(rig)
        let id = try await storeStartAndSend(rig)

        rig.store.scenePhaseChanged(to: .inactive)
        rig.store.scenePhaseChanged(to: .active)
        await actSettle()

        let reads = rig.transport.sends("device_act_status")
        XCTAssertEqual(reads.count, 1)
        XCTAssertEqual(reads.first?["action_ids"] as? [String], [id])
        XCTAssertEqual(rig.starts.count, 1)
    }

    func testBuildingConnectingAndFeedingAStoreNeverStartsAReview() async throws {
        let rig = try await makeStoreRig(cache: try makeCache().cache)

        try await feedProjection(rig)
        try await feedProjection(rig, run: "done")
        try await feedProjection(rig)
        rig.transport.connectedSubject.send(false)
        await actPump()
        rig.transport.connectedSubject.send(true)
        await actPump()
        rig.store.scenePhaseChanged(to: .background)
        rig.store.scenePhaseChanged(to: .active)
        rig.store.perriStartStore.checkTimeouts()
        await actSettle()

        XCTAssertTrue(rig.starts.isEmpty)
        XCTAssertEqual(rig.authenticator.callCount, 0)
    }
}
