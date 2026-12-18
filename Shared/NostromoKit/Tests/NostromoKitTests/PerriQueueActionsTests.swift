// NostromoKit — PerriQueueActionsTests.swift
//
// Changing the operator's Perri queue from this device (defer, ignore, hold, show in Needs you), with
// the real stack and the fakes at the edges (software key, fake authenticator, fake transport,
// hand-moved clocks). What these guard:
//   * a change is offered only when the primary lists `act_perri_queue_v1`, this device holds Act with
//     its own key, and the link is up; otherwise nothing is asked and nothing is sent;
//   * every change asks for Face ID afresh (one per change, a new context each time); cancelling sends
//     nothing;
//   * what is sent is one `device_act_perri_queue` for the primary's own name, signed over the
//     `perri_queue` bytes of what the sheet held, and it verifies under the device's key;
//   * `answered` is Applied; every refusal the host can send, and `lost`, end in words: no underscore,
//     no raw code, never a code the build does not know;
//   * a change that was not delivered goes again inside its minute with the same bytes, and is given up
//     on after it.
//
// Nothing here uses the wall clock: the rig's clocks move by hand.

import XCTest
import CryptoKit
import SwiftUI
@testable import NostromoKit

@MainActor
final class PerriQueueActionsTests: XCTestCase {

    private struct Setup {
        let rig: ActRig
        let actions: PerriQueueActions
    }

    private static let primary = "studio"
    private static let feature = "act_perri_queue_v1"

    private func makeSetup(features: Set<String> = ["act", PerriQueueActionsTests.feature],
                           hasKey: Bool = true, tier: ActTier? = .act, primaryName: String? = PerriQueueActionsTests.primary,
                           connected: Bool = true) -> Setup {
        let rig = ActRig(hasKey: hasKey, connected: connected, features: features)
        rig.transport.primaryHostName = primaryName
        if let tier { rig.feedState(tier: tier, keyId: rig.keyId, hostsAccepted: [Self.primary]) }
        let actions = PerriQueueActions(transport: rig.transport, client: rig.client, store: rig.store,
                                        session: rig.session, clock: rig.clock)
        return Setup(rig: rig, actions: actions)
    }

    private func hold(_ number: Int = 102, reason: String = "parked until the schema lands") -> PerriQueueActRequest {
        PerriQueueActRequest(op: .hold, repo: "example-org/app", number: number, reason: reason)
    }

    private func frames(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_perri_queue") }

    private func proof(_ frame: [String: Any]) throws -> (id: String, at: UInt64, sig: String) {
        let wire = try XCTUnwrap(frame["proof"] as? [String: Any])
        return (try XCTUnwrap(wire["action_id"] as? String),
                try XCTUnwrap((wire["created_at_ms"] as? NSNumber)?.uint64Value),
                try XCTUnwrap(wire["sig"] as? String))
    }

    /// Starts a change and waits until it is on the wire; returns the task and the action id.
    private func startAndSend(_ setup: Setup, _ request: PerriQueueActRequest, sentSoFar: Int = 0)
        async throws -> (task: Task<PerriQueueActOutcome, Never>, id: String) {
        let actions = setup.actions
        let task = Task { await actions.act(request) }
        await actEventually("the change is sent") { self.frames(setup).count == sentSoFar + 1 }
        return (task, try proof(try XCTUnwrap(frames(setup).last)).id)
    }

    private func fixtureObject(_ file: String, from filePath: String = #filePath) throws -> [String: Any] {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/act", isDirectory: true).appendingPathComponent(file)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try actJSONObject(try Data(contentsOf: url))
    }

    /// The golden result frame `name`, answering the action `id` instead of the golden's own.
    private func resultFrame(_ name: String, answering id: String) throws -> HostedServerMsg {
        var object = try XCTUnwrap(try fixtureObject("server-device-act-result-perri-queue.json")[name] as? [String: Any], name)
        object["action_id"] = id
        return ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object))
    }

    // MARK: - Available

    func testAChangeIsAvailableWhenThePrimaryListsTheFeatureThisDeviceHoldsActAndTheLinkIsUp() {
        XCTAssertTrue(makeSetup().actions.isAvailable)
    }

    func testAChangeIsNotAvailableWithoutTheFeature() {
        XCTAssertFalse(makeSetup(features: ["act"]).actions.isAvailable, "the primary does not list act_perri_queue_v1")
        XCTAssertFalse(makeSetup(features: [Self.feature]).actions.isAvailable, "and not without Act itself")
        XCTAssertFalse(makeSetup(features: []).actions.isAvailable)
    }

    func testAChangeIsNotAvailableToAWatchTierDeviceOrOneWithNoTierYet() {
        XCTAssertFalse(makeSetup(tier: .watch).actions.isAvailable)
        XCTAssertFalse(makeSetup(tier: nil).actions.isAvailable, "before the primary has said")
    }

    func testAChangeIsNotAvailableWithoutThisDevicesOwnKey() {
        XCTAssertFalse(makeSetup(hasKey: false).actions.isAvailable)
        let rig = ActRig()
        rig.transport.primaryHostName = Self.primary
        rig.transport.features = ["act", Self.feature]
        rig.feedState(tier: .act, keyId: "someone-elses-key-id", hostsAccepted: [Self.primary])
        let actions = PerriQueueActions(transport: rig.transport, client: rig.client, store: rig.store,
                                        session: rig.session, clock: rig.clock)
        XCTAssertFalse(actions.isAvailable, "Act is held under a different key")
    }

    func testAChangeIsNotAvailableWhileDisconnected() async {
        let setup = makeSetup()
        XCTAssertTrue(setup.actions.isAvailable)

        await setup.rig.setConnected(false)

        XCTAssertFalse(setup.actions.isAvailable)
        XCTAssertFalse(makeSetup(connected: false).actions.isAvailable)
    }

    func testAChangeIsNotAvailableWhenThePrimaryHasNoName() {
        XCTAssertFalse(makeSetup(primaryName: nil).actions.isAvailable, "there is no host to sign it for")
    }

    func testAChangeAskedForWhenNotAvailableAsksForNoFaceIDSendsNothingAndSaysSo() async {
        for setup in [makeSetup(features: ["act"]), makeSetup(tier: .watch), makeSetup(connected: false)] {
            let outcome = await setup.actions.act(hold())

            XCTAssertEqual(outcome, .failed(PerriQueueActWording.notAvailable))
            XCTAssertEqual(setup.rig.authenticator.callCount, 0, "no Face ID for a change that cannot be sent")
            XCTAssertTrue(frames(setup).isEmpty)
            XCTAssertFalse(setup.actions.inFlight)
        }
    }

    // MARK: - Face ID

    func testCancellingFaceIDSendsNothing() async {
        let setup = makeSetup()
        setup.rig.authenticator.mode = .fail

        let outcome = await setup.actions.act(hold())

        XCTAssertEqual(outcome, .cancelled)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        XCTAssertTrue(frames(setup).isEmpty)
        XCTAssertFalse(setup.actions.inFlight)
    }

    func testAChangeCancelledAtFaceIDCanBeAskedAgainAndThenGoes() async throws {
        let setup = makeSetup()
        setup.rig.authenticator.mode = .fail
        _ = await setup.actions.act(hold())

        setup.rig.authenticator.mode = .succeed
        let (task, id) = try await startAndSend(setup, hold())
        setup.rig.transport.frames.send(actResultFrame(id, .answered))

        let outcome = await task.value
        XCTAssertEqual(outcome, .applied)
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testEveryChangeAsksForOneFreshFaceIDWithItsOwnContext() async throws {
        let setup = makeSetup()

        let first = try await startAndSend(setup, hold(1))
        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "one Face ID for one change")
        setup.rig.transport.frames.send(actResultFrame(first.id, .answered))
        let firstOutcome = await first.task.value
        XCTAssertEqual(firstOutcome, .applied)

        let second = try await startAndSend(setup, hold(2), sentSoFar: 1)
        setup.rig.transport.frames.send(actResultFrame(second.id, .answered))
        let secondOutcome = await second.task.value

        XCTAssertEqual(secondOutcome, .applied)
        XCTAssertEqual(setup.rig.authenticator.callCount, 2, "two changes, two Face IDs")
        let contexts = setup.rig.authenticator.contexts
        XCTAssertEqual(contexts.count, 2)
        XCTAssertTrue(contexts[0] !== contexts[1], "a context is never reused")
        XCTAssertTrue(contexts.allSatisfy { $0.invalidateCount == 1 }, "each is invalidated once it signed")
        XCTAssertFalse(setup.rig.session.isUnlocked, "the Act session is not what proved it")
    }

    func testFaceIDSaysWhatIsBeingDoneAndNothingAboutThePullRequest() async throws {
        let setup = makeSetup()
        let request = PerriQueueActRequest(op: .deferPR, repo: "example-org/app", number: 4821,
                                           reason: "waiting on the schema review", deferredTo: "dave")

        let (task, id) = try await startAndSend(setup, request)
        setup.rig.transport.frames.send(actResultFrame(id, .answered))
        _ = await task.value

        let reason = try XCTUnwrap(setup.rig.authenticator.reasons.first)
        XCTAssertEqual(reason, "Defer a pull request in Perri's queue")
        for secret in ["example-org", "4821", "schema", "dave"] {
            XCTAssertFalse(reason.contains(secret), "the sheet is on the lock screen: \(reason)")
        }
    }

    func testASecondChangeWhileOneIsWaitingIsBusyAndSendsNothing() async throws {
        let setup = makeSetup()
        let (task, id) = try await startAndSend(setup, hold(1))
        XCTAssertTrue(setup.actions.inFlight)

        let outcome = await setup.actions.act(hold(2))

        XCTAssertEqual(outcome, .failed(PerriQueueActWording.busy))
        XCTAssertEqual(frames(setup).count, 1)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        setup.rig.transport.frames.send(actResultFrame(id, .answered))
        let first = await task.value
        XCTAssertEqual(first, .applied)
        XCTAssertFalse(setup.actions.inFlight)
    }

    // MARK: - What is sent

    func testTheFrameNamesThePrimaryAndIsSignedOverTheBytesOfWhatTheSheetHeld() async throws {
        let setup = makeSetup()
        let request = PerriQueueActRequest(op: .deferPR, repo: "example-org/app", number: 102,
                                           reason: "waiting on the schema review", deferredTo: "dave",
                                           until: "2026-12-22", flags: PerriQueueFlags(resurfaceOnNewHead: false))

        let (task, id) = try await startAndSend(setup, request)

        let frame = try XCTUnwrap(frames(setup).first)
        XCTAssertEqual(frame["type"] as? String, "device_act_perri_queue")
        XCTAssertEqual(frame["host"] as? String, "studio", "the primary's own name")
        XCTAssertEqual(frame["op"] as? String, "defer")
        XCTAssertEqual(frame["repo"] as? String, "example-org/app")
        XCTAssertEqual(frame["number"] as? Int, 102)
        XCTAssertEqual(frame["reason"] as? String, "waiting on the schema review")
        XCTAssertEqual(frame["deferred_to"] as? String, "dave")
        XCTAssertEqual(frame["until"] as? String, "2026-12-22")
        XCTAssertEqual(frame["resurface_on_new_head"] as? Bool, false)
        XCTAssertNil(frame["until_head_changes"], "an untouched flag is left to the daemon's default")
        let signed = try proof(frame)
        XCTAssertEqual(signed.id, id)
        XCTAssertTrue(actIsLowercaseUUIDv4(signed.id))
        let body = ActProof.perriQueueBody(op: .deferPR, repo: "example-org/app", number: 102, until: "2026-12-22",
                                           flags: PerriQueueFlags(resurfaceOnNewHead: false),
                                           reason: "waiting on the schema review", deferredTo: "dave")
        let bytes = try ActProof.actionBytes(kind: .perriQueue, deviceId: setup.rig.credential.deviceId,
                                             host: "studio", tag: "perri", actionId: signed.id,
                                             createdAtMs: signed.at, body: body)
        XCTAssertTrue(actVerifies(signature: signed.sig, over: bytes, publicKeyX963: setup.rig.publicKeyX963))

        setup.rig.transport.frames.send(actResultFrame(id, .answered))
        _ = await task.value
    }

    func testEachVerbIsSentAsItsOwnWord() async throws {
        let setup = makeSetup()
        let requests: [(PerriQueueActRequest, String)] = [
            (PerriQueueActRequest(op: .ignore, repo: "example-org/app", number: 1, reason: "no",
                                  flags: PerriQueueFlags(untilHeadChanges: false)), "ignore"),
            (PerriQueueActRequest(op: .hold, repo: "example-org/app", number: 2, reason: "later"), "hold"),
            (PerriQueueActRequest(op: .unhide, repo: "example-org/app", number: 3), "unhide"),
        ]
        for (index, entry) in requests.enumerated() {
            let (task, id) = try await startAndSend(setup, entry.0, sentSoFar: index)
            XCTAssertEqual(frames(setup).last?["op"] as? String, entry.1)
            setup.rig.transport.frames.send(actResultFrame(id, .answered))
            let outcome = await task.value
            XCTAssertEqual(outcome, .applied, entry.1)
        }
        XCTAssertEqual(frames(setup).last?["reason"] as? String, nil, "an unhide carries no note")
    }

    func testTheChangeNeedsNoUnlockedActSession() async throws {
        let setup = makeSetup()
        XCTAssertFalse(setup.rig.session.isUnlocked)

        let (task, id) = try await startAndSend(setup, hold())
        setup.rig.transport.frames.send(actResultFrame(id, .answered))
        let outcome = await task.value

        XCTAssertEqual(outcome, .applied)
        XCTAssertFalse(setup.rig.session.isUnlocked)
    }

    // MARK: - Results

    func testAnAnsweredResultIsApplied() async throws {
        let setup = makeSetup()
        let (task, id) = try await startAndSend(setup, hold())

        setup.rig.transport.frames.send(try resultFrame("answered", answering: id))

        let outcome = await task.value
        XCTAssertEqual(outcome, .applied)
        XCTAssertFalse(setup.actions.inFlight)
    }

    func testAResultThatIsOnlyAnAcknowledgementDoesNotEndTheChange() async throws {
        let setup = makeSetup()
        let (task, id) = try await startAndSend(setup, hold())

        setup.rig.transport.frames.send(try resultFrame("received", answering: id))
        await actSettle()
        XCTAssertTrue(setup.actions.inFlight, "still waiting for the answer")

        setup.rig.transport.frames.send(try resultFrame("answered", answering: id))
        let outcome = await task.value
        XCTAssertEqual(outcome, .applied)
    }

    func testAResultForAnotherActionIsIgnored() async throws {
        let setup = makeSetup()
        let (task, id) = try await startAndSend(setup, hold())

        setup.rig.transport.frames.send(actResultFrame("someone-elses-action", .answered))
        await actSettle()
        XCTAssertTrue(setup.actions.inFlight)

        setup.rig.transport.frames.send(actResultFrame(id, .answered))
        let outcome = await task.value
        XCTAssertEqual(outcome, .applied)
    }

    private let refusals: [(name: String, reason: ActRefusalReason)] = [
        ("bad_proof", .badProof), ("expired", .expired), ("host_unreachable", .hostUnreachable),
        ("malformed", .malformed), ("no_effect_on_checks", .noEffectOnChecks), ("not_accepted", .notAccepted),
        ("not_found", .notFound), ("perri_off", .perriOff), ("too_long", .tooLong),
    ]

    func testEveryRefusalTheHostCanSendEndsInWordsWithNoCode() async throws {
        let golden = try fixtureObject("server-device-act-result-perri-queue.json")
        XCTAssertEqual(Set(golden.keys), Set(refusals.map { $0.name }).union(["answered", "received"]),
                       "the golden holds exactly the cases tested here")

        for refusal in refusals {
            let setup = makeSetup()
            let (task, id) = try await startAndSend(setup, hold())

            setup.rig.transport.frames.send(try resultFrame(refusal.name, answering: id))

            let outcome = await task.value
            guard case .failed(let words) = outcome else {
                XCTFail("\(refusal.name) ended as \(outcome)")
                continue
            }
            XCTAssertFalse(words.isEmpty, refusal.name)
            XCTAssertFalse(words.contains("_"), "no raw code reaches the screen: \(words)")
            XCTAssertFalse(words.contains(refusal.name), "\(refusal.name) is not shown as a code: \(words)")
            XCTAssertFalse(words.contains(refusal.reason.rawValue), words)
            XCTAssertEqual(words, PerriQueueActWording.message(for: refusal.reason, primary: "studio",
                                                               device: setup.rig.credential.name), refusal.name)
            XCTAssertFalse(setup.actions.inFlight, refusal.name)
        }
    }

    func testTheRefusalsSayDifferentThingsWhereTheRemedyDiffers() {
        let words = Set(refusals.map {
            PerriQueueActWording.message(for: $0.reason, primary: "studio", device: "iPhone")
        })
        XCTAssertGreaterThanOrEqual(words.count, 8, "each refusal is told apart, not one line for all")
        XCTAssertTrue(PerriQueueActWording.message(for: .hostUnreachable, primary: "studio", device: "iPhone")
            .contains("studio"), "it says which Mac it could not reach")
        XCTAssertTrue(PerriQueueActWording.message(for: .tooLong, primary: "studio", device: "iPhone")
            .contains("140"), "and how long a note may be")
    }

    func testAReasonThisBuildDoesNotKnowOrNoReasonGetsTheGeneralLineNeverTheCode() {
        for reason in [ActRefusalReason.unknown, .sessionEnded, .focusClosed, .egressMetadata] {
            let words = PerriQueueActWording.message(for: reason, primary: "studio", device: "iPhone")
            XCTAssertEqual(words, "Something went wrong. Try again.", "\(reason)")
            XCTAssertFalse(words.contains("_"))
        }
        XCTAssertEqual(PerriQueueActWording.message(for: nil, primary: "studio", device: "iPhone"),
                       "Something went wrong. Try again.")
    }

    func testAnUnknownRefusalWordOnTheWireEndsInTheGeneralLine() async throws {
        let setup = makeSetup()
        let (task, id) = try await startAndSend(setup, hold())
        var object = try XCTUnwrap(try fixtureObject("server-device-act-result-perri-queue.json")["bad_proof"] as? [String: Any])
        object["action_id"] = id
        object["reason"] = "gravity_failed"

        setup.rig.transport.frames.send(ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object)))

        let outcome = await task.value
        XCTAssertEqual(outcome, .failed("Something went wrong. Try again."))
    }

    func testALostResultSaysItMayNotHaveGoneThroughInWords() async throws {
        let setup = makeSetup()
        let (task, id) = try await startAndSend(setup, hold())

        setup.rig.transport.frames.send(actResultFrame(id, .lost, reason: .mayHaveReached))

        let outcome = await task.value
        guard case .failed(let words) = outcome else { return XCTFail("a lost change ended as \(outcome)") }
        XCTAssertEqual(words, PerriQueueActWording.mayHaveReached)
        XCTAssertFalse(words.contains("_"))
        XCTAssertFalse(words.isEmpty)
    }

    func testTheLineTheOperatorReadsIsNeverACode() {
        let lines = [PerriQueueActWording.notConnected, PerriQueueActWording.notAvailable, PerriQueueActWording.busy,
                     PerriQueueActWording.noAnswer, PerriQueueActWording.mayHaveReached]
            + [PerriQueueVerb.deferPR, .ignore, .hold, .unhide, .unknown].map { PerriQueueActWording.faceIDReason(op: $0) }
        for line in lines {
            XCTAssertFalse(line.isEmpty)
            XCTAssertFalse(line.contains("_"), line)
        }
    }

    // MARK: - The minute

    func testAChangeThatWasNotDeliveredIsSentAgainInsideItsMinuteWithTheSameBytes() async throws {
        let setup = makeSetup()
        let (task, id) = try await startAndSend(setup, hold())
        let first = setup.rig.transport.sendData("device_act_perri_queue")

        await setup.rig.setConnected(false)
        setup.rig.time.advance(seconds: 30)
        await setup.rig.setConnected(true)

        let all = setup.rig.transport.sendData("device_act_perri_queue")
        XCTAssertEqual(all.count, 2)
        XCTAssertEqual(all[1], first[0], "the same action id, time and signature")
        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "no second Face ID for a resend")
        setup.rig.transport.frames.send(actResultFrame(id, .answered))
        let outcome = await task.value
        XCTAssertEqual(outcome, .applied)
    }

    func testAChangePastItsMinuteIsGivenUpOnAndNeverSentAgain() async throws {
        let setup = makeSetup()
        let (task, _) = try await startAndSend(setup, hold())

        await setup.rig.setConnected(false)
        setup.rig.time.advance(seconds: 61)
        await setup.rig.setConnected(true)

        let outcome = await task.value
        XCTAssertEqual(outcome, .failed(PerriQueueActWording.noAnswer))
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testAChangeWithNoAnswerAtAMinuteIsAskedAboutOnceAndTheAnswerToThatQuestionIsTaken() async throws {
        let setup = makeSetup()
        let (task, id) = try await startAndSend(setup, hold())

        setup.rig.time.advance(seconds: 61)
        setup.actions.checkExpiry()

        XCTAssertEqual(setup.rig.transport.sends("device_act_status").count, 1, "asked about once")
        XCTAssertEqual(frames(setup).count, 1, "and not sent again")
        XCTAssertTrue(setup.actions.inFlight, "still waiting for the answer to that question")
        setup.rig.transport.frames.send(actResultFrame(id, .answered))
        let outcome = await task.value
        XCTAssertEqual(outcome, .applied)
    }

    func testAChangeThatStillHasNoAnswerAfterItWasAskedAboutIsGivenUpOnAndNeverSentAgain() async throws {
        let setup = makeSetup()
        let (task, _) = try await startAndSend(setup, hold())

        setup.rig.time.advance(seconds: 61)
        setup.actions.checkExpiry()
        setup.actions.checkExpiry()

        let outcome = await task.value
        XCTAssertEqual(outcome, .failed(PerriQueueActWording.noAnswer))
        XCTAssertEqual(setup.rig.transport.sends("device_act_status").count, 1)
        XCTAssertEqual(frames(setup).count, 1)
        XCTAssertFalse(setup.actions.inFlight)
    }

    func testAHostThatNeverReceivedAChangeAfterItsMinuteMeansItIsGivenUpOn() async throws {
        let setup = makeSetup()
        let (task, id) = try await startAndSend(setup, hold())

        setup.rig.time.advance(seconds: 61)
        setup.rig.transport.frames.send(actResultFrame(id, .neverReceived))

        let outcome = await task.value
        XCTAssertEqual(outcome, .failed(PerriQueueActWording.noAnswer))
        XCTAssertEqual(frames(setup).count, 1, "past its minute it is not sent again")
    }

    func testAChangeTheHostNeverReceivedGoesAgainInsideTheMinute() async throws {
        let setup = makeSetup()
        let (task, id) = try await startAndSend(setup, hold())
        let first = setup.rig.transport.sendData("device_act_perri_queue")

        setup.rig.transport.frames.send(actResultFrame(id, .neverReceived))
        await actEventually("it goes again") { self.frames(setup).count == 2 }

        XCTAssertEqual(setup.rig.transport.sendData("device_act_perri_queue")[1], first[0])
        setup.rig.transport.frames.send(actResultFrame(id, .answered))
        let outcome = await task.value
        XCTAssertEqual(outcome, .applied)
    }

    func testWipingEverythingTellsAWaitingChangeItDidNotHappen() async throws {
        let setup = makeSetup()
        let (task, _) = try await startAndSend(setup, hold())

        setup.actions.wipe()

        let outcome = await task.value
        XCTAssertEqual(outcome, .failed(PerriQueueActWording.notAvailable))
        XCTAssertFalse(setup.actions.inFlight)
    }

    // MARK: - Through the store

    private struct StoreRig {
        let store: DaemonStore
        let transport: ActFakeTransport
        let authenticator: FakeAuthenticator
        let key: P256.Signing.PrivateKey
    }

    private func makeStoreRig() throws -> StoreRig {
        let suite = "PerriQueueActionsTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let transport = ActFakeTransport()
        transport.primaryHostName = Self.primary
        let key = P256.Signing.PrivateKey()
        let authenticator = FakeAuthenticator()
        let credential = DeviceCredential(token: "tok_test", deviceId: "dev_0000000000000000000000",
                                          serverId: "srv-1", name: "Ada's iPhone")
        let store = DaemonStore(client: transport, cache: nil, chatCache: nil, scopeDefaults: defaults,
                                actKeyStore: SoftwareActKeyStore(key: key), actAuthenticator: authenticator,
                                actCredential: { credential })
        store.scenePhaseChanged(to: .active)
        return StoreRig(store: store, transport: transport, authenticator: authenticator, key: key)
    }

    func testTheStoreOffersChangesOnlyOnceThePrimarySaysThisDeviceHoldsAct() async throws {
        let rig = try makeStoreRig()
        XCTAssertFalse(rig.store.perriQueueActionsAvailable, "a device that has not been granted Act")

        rig.transport.features = ["act", Self.feature]
        XCTAssertFalse(rig.store.perriQueueActionsAvailable, "the primary has not said this device holds Act")

        let keyId = ActFingerprint.keyId(rig.key.publicKey.x963Representation)
        rig.transport.frames.send(HostedServerMsg(host: nil, msg: .deviceActState(
            DeviceActStateWire(tier: .act, keyId: keyId, hostsAccepted: [], serverTimeMs: ActRig.serverTimeMs,
                               alert: nil))))
        await actPump()

        XCTAssertTrue(rig.store.perriQueueActionsAvailable)
    }

    func testTheStoreRefusesAChangeItCannotSendWithoutAskingForFaceID() async throws {
        let rig = try makeStoreRig()

        let outcome = await rig.store.perriQueueAct(op: .hold, repo: "example-org/app", number: 102, reason: "later")

        XCTAssertEqual(outcome, .failed(PerriQueueActWording.notAvailable))
        XCTAssertEqual(rig.authenticator.callCount, 0)
        XCTAssertTrue(rig.transport.sends("device_act_perri_queue").isEmpty)
    }

    func testTheStoreSendsAChangeForThePrimaryAndReportsItApplied() async throws {
        let rig = try makeStoreRig()
        rig.transport.features = ["act", Self.feature]
        let keyId = ActFingerprint.keyId(rig.key.publicKey.x963Representation)
        rig.transport.frames.send(HostedServerMsg(host: nil, msg: .deviceActState(
            DeviceActStateWire(tier: .act, keyId: keyId, hostsAccepted: [], serverTimeMs: ActRig.serverTimeMs,
                               alert: nil))))
        await actPump()

        let store = rig.store
        let task = Task { await store.perriQueueAct(op: .hold, repo: "example-org/app", number: 102, reason: "later") }
        await actEventually("the change is sent") { rig.transport.sends("device_act_perri_queue").count == 1 }
        let frame = try XCTUnwrap(rig.transport.sends("device_act_perri_queue").first)
        XCTAssertEqual(frame["host"] as? String, "studio")
        XCTAssertEqual(frame["op"] as? String, "hold")
        let wire = try XCTUnwrap(frame["proof"] as? [String: Any])
        rig.transport.frames.send(actResultFrame(try XCTUnwrap(wire["action_id"] as? String), .answered))

        let outcome = await task.value
        XCTAssertEqual(outcome, .applied)
        XCTAssertEqual(rig.authenticator.callCount, 1)
    }
}
