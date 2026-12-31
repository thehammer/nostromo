// NostromoKit — HostedChatActionsTests.swift
//
// What the operator sends into one hosted focus from this device and where each message stands
// (operator decisions A10-A12), the Stop and the answer, the validation of a message, whether the box
// is offered at all, and the unsent draft (K4-9). The whole stack is real except the edges: a software
// key, a fake authenticator, a fake transport that logs every frame, and clocks the test moves by
// hand (the monotonic one and the wall one apart). What these guard:
//   * A10, the states: Send prompts once and shows the message Sending with exactly one signed frame
//     on the wire; then Queued on <host>, Delivered, Taken back on <host>, or Not sent with the
//     reason's exact words (the device's own name where the sentence names it); a Not sent message
//     puts its text back in the box when the box is blank and never over what was typed; every
//     message ends in exactly ONE terminal state, and results for unknown ids change nothing;
//   * A10, Retry: re-sends the IDENTICAL envelope under 110 s of monotonic time since the tap, and
//     after that transmits nothing and says Expired; a wall-clock jump changes neither the 110 s
//     decision nor `created_at_ms`; a Retry after the session ended prompts again;
//   * A11, in doubt: a message sent when the link drops is in doubt; on reconnect exactly one status
//     read lists the in-doubt ids and nothing is re-sent; the answer settles it (Delivered, or "never
//     received" which allows a Retry tap under 110 s and says Expired after);
//   * A12, only on a tap: nothing is transmitted without one, nothing while the app is not active,
//     a send whose authentication fails creates no message and leaves the draft, a message that never
//     went out stays Not sent after the app comes back;
//   * validation in Unicode scalars (8,000), blank, and slash commands staying on the host;
//     `canSend`'s reasons in order; `send` returning why it did nothing;
//   * Stop and answer: through the session, the right frame, and their progress following the results;
//   * the draft: kept per (host, tag), blank removes it, a sent message removes it, 24 hours at most,
//     `wipe` removes the file, the file is excluded from backup and written like the content cache.

import XCTest
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class HostedChatActionsTests: XCTestCase {

    private let text = "Run the tests again, please."

    private struct Setup {
        let rig: ActRig
        let actions: HostedChatActions
    }

    /// An Act device at tier Act under its own key, accepted by `hostsAccepted` (nil: no state frame
    /// yet, so Watch), with a `HostedChatActions` for studio / cody-1.
    private func makeSetup(hostsAccepted: [String]? = ["studio"], hasKey: Bool = true,
                           deviceName: String = "Ada's iPhone") async -> Setup {
        let rig = ActRig(hasKey: hasKey, deviceName: deviceName)
        if let hostsAccepted { rig.putAtAct(hostsAccepted: hostsAccepted) }
        return Setup(rig: rig, actions: await rig.makeActions())
    }

    /// Taps Send, waits for the message to appear (the prompt passes and the frame goes), returns its id.
    private func sendOne(_ setup: Setup, _ body: String? = nil) async throws -> String {
        let sent = body ?? text
        XCTAssertEqual(setup.actions.send(text: sent), .started)
        await actEventually("the message appears") { setup.actions.messages.contains { $0.text == sent } }
        return try XCTUnwrap(setup.actions.messages.last { $0.text == sent }?.id)
    }

    private func message(_ setup: Setup, _ id: String) throws -> OutgoingMessage {
        try XCTUnwrap(setup.actions.messages.first { $0.id == id }, "no message \(id)")
    }

    private func state(_ setup: Setup, _ id: String) throws -> SendState { try message(setup, id).state }

    private func status(_ setup: Setup, _ id: String) throws -> String {
        setup.actions.statusText(for: try message(setup, id))
    }

    private func feed(_ setup: Setup, _ id: String, _ state: ActResultState, reason: ActRefusalReason? = nil,
                      by: String? = nil, choice: String? = nil) {
        setup.actions.handle(actResultFrame(id, state, reason: reason, by: by, choice: choice))
    }

    private func sendFrames(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_send") }

    private func actionId(of frame: [String: Any]) throws -> String {
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        return try XCTUnwrap(proof["action_id"] as? String)
    }

    // MARK: - A10: Send

    func testSendingPromptsOnceShowsTheMessageSendingAndPutsOneSignedFrameOnTheWire() async throws {
        let setup = await makeSetup()

        let id = try await sendOne(setup)

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "one prompt")
        let sent = try message(setup, id)
        XCTAssertEqual(sent.state, .sending)
        XCTAssertEqual(setup.actions.statusText(for: sent), "Sending")
        XCTAssertTrue(sent.transmitted)
        XCTAssertEqual(sent.text, text)
        XCTAssertTrue(actIsLowercaseUUIDv4(id))

        XCTAssertEqual(setup.rig.transport.sentTypes, ["device_act_send"], "exactly one frame, nothing else")
        let frame = try XCTUnwrap(sendFrames(setup).first)
        XCTAssertEqual(frame["text"] as? String, text)
        XCTAssertEqual(frame["host"] as? String, "studio")
        XCTAssertEqual(frame["tag"] as? String, "cody-1")
        XCTAssertEqual(try actionId(of: frame), id)
        XCTAssertNotNil(frame["proof"])
    }

    func testTheSignedFrameOfASendVerifiesUnderTheDevicesKey() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)

        let frame = try XCTUnwrap(sendFrames(setup).first)
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        let at = try XCTUnwrap((proof["created_at_ms"] as? NSNumber)?.uint64Value)
        let bytes = try ActProof.actionBytes(kind: .send, deviceId: setup.rig.credential.deviceId, host: "studio",
                                             tag: "cody-1", actionId: id, createdAtMs: at,
                                             body: ActProof.sendBody(text: text))
        XCTAssertTrue(actVerifies(signature: try XCTUnwrap(proof["sig"] as? String), over: bytes,
                                  publicKeyX963: setup.rig.publicKeyX963))
    }

    func testAMessageIsStampedWithThePrimarysTimeNotTheDevicesWallClock() async throws {
        let setup = await makeSetup()      // synced to 1_795_000_000_000 by the state frame
        setup.rig.time.advance(seconds: 5)

        let id = try await sendOne(setup)

        XCTAssertEqual(try message(setup, id).envelope.createdAtMs, 1_795_000_005_000)
    }

    func testSendingTwiceInASessionPromptsOnlyOnce() async throws {
        let setup = await makeSetup()

        _ = try await sendOne(setup, "first")
        _ = try await sendOne(setup, "second")

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "the session is unlocked for the second")
        XCTAssertEqual(sendFrames(setup).count, 2)
    }

    func testAResultReachesTheMessageThroughTheTransportsFrames() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)

        setup.rig.transport.frames.send(actResultFrame(id, .delivered))
        await actPump()

        XCTAssertEqual(try state(setup, id), .delivered)
    }

    // MARK: - A10: the states

    func testQueuedThenDeliveredThenTheWordsOfEach() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)

        feed(setup, id, .queued)
        XCTAssertEqual(try state(setup, id), .queued)
        XCTAssertEqual(try status(setup, id), "Queued on studio")

        feed(setup, id, .delivered)
        XCTAssertEqual(try state(setup, id), .delivered)
        XCTAssertEqual(try status(setup, id), "Delivered")
    }

    func testTakenBackSaysSoOnTheHost() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .queued)

        feed(setup, id, .takenBack)

        XCTAssertEqual(try state(setup, id), .takenBack)
        XCTAssertEqual(try status(setup, id), "Taken back on studio")
    }

    func testReceivedKeepsTheMessageSending() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)

        feed(setup, id, .received)

        XCTAssertEqual(try state(setup, id), .sending)
    }

    func testEveryRefusalIsSaidInItsExactWordsWithTheHostAndTheDevicesOwnName() async throws {
        let table: [(state: ActResultState, reason: ActRefusalReason?, words: String)] = [
            (.refused, .hostUnreachable, "studio is not reachable"),
            (.refused, .revoked, "Revoked on this device"),
            (.refused, .notAct, "Revoked on this device"),
            (.refused, .notAccepted, "studio has not accepted this Ada's iPhone"),
            (.refused, .badProof, "studio has not accepted this Ada's iPhone"),
            (.refused, .focusClosed, "This focus no longer accepts messages from devices"),
            (.refused, .rateLimited, "Too many messages, wait a moment"),
            (.refused, .expired, "Expired, send again"),
            (.refused, .clockSkew, "Expired, send again"),
            (.refused, .egressMetadata, "This focus stays on studio."),
            (.refused, .stoppedOnHost, "Stopped on studio before it was sent"),
            (.refused, .sessionEnded, "studio could not deliver it"),
            (.refused, .slashCommand, "Slash commands stay on studio"),
            (.lost, nil, "studio could not deliver it"),
            // A deliberate decision of the implementation, as the daemon's docs put it: pending Ada.
            (.lost, .mayHaveReached, "It may have reached studio. Check there before sending again."),
        ]
        for item in table {
            let setup = await makeSetup()
            let id = try await sendOne(setup)

            feed(setup, id, item.state, reason: item.reason)

            guard case .notSent = try state(setup, id) else {
                XCTFail("\(item.state) \(String(describing: item.reason)) must be Not sent")
                continue
            }
            XCTAssertEqual(try status(setup, id), item.words, "\(item.state) \(String(describing: item.reason))")
        }
    }

    func testTheDevicesOwnNameIsInTheNotAcceptedSentence() async throws {
        let setup = await makeSetup(deviceName: "Ada's iPad")
        let id = try await sendOne(setup)

        feed(setup, id, .refused, reason: .notAccepted)

        XCTAssertEqual(try status(setup, id), "studio has not accepted this Ada's iPad")
    }

    func testASendWhoseLinkDropsWhileThePromptIsUpIsNotSentWithNoConnectionAndNothingGoesOut() async throws {
        let setup = await makeSetup()
        setup.rig.authenticator.mode = .suspend
        XCTAssertEqual(setup.actions.send(text: text), .started)
        await actEventually("the prompt is up") { setup.rig.authenticator.pendingCount == 1 }
        await setup.rig.setConnected(false)

        setup.rig.authenticator.resumePending(with: SpyContext())

        await actEventually("the message appears") { !setup.actions.messages.isEmpty }
        let id = setup.actions.messages[0].id
        XCTAssertEqual(try state(setup, id), .notSent(.noConnection))
        XCTAssertEqual(try status(setup, id), "No connection")
        XCTAssertFalse(try message(setup, id).transmitted)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty, "nothing reached the socket")
        XCTAssertEqual(setup.actions.draft, text, "the text is back in the box")
    }

    func testANotSentMessagePutsItsTextBackInABlankBox() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        XCTAssertEqual(setup.actions.draft, "")

        feed(setup, id, .refused, reason: .rateLimited)

        XCTAssertEqual(setup.actions.draft, text)
    }

    func testANotSentMessageDoesNotOverwriteWhatTheOperatorTypedSince() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        setup.actions.draft = "something else I started typing"

        feed(setup, id, .refused, reason: .rateLimited)

        XCTAssertEqual(setup.actions.draft, "something else I started typing")
    }

    func testSendingClearsTheDraftThatHeldTheSameText() async throws {
        let setup = await makeSetup()
        setup.actions.draft = text

        _ = try await sendOne(setup)

        XCTAssertEqual(setup.actions.draft, "")
    }

    func testAMessageEndsInExactlyOneTerminalStateAfterDelivered() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .delivered)
        let later: [(ActResultState, ActRefusalReason?)] = [
            (.queued, nil), (.takenBack, nil), (.refused, .rateLimited), (.lost, nil), (.lost, .mayHaveReached),
            (.neverReceived, nil), (.unrecognized, nil),
        ]

        for (next, reason) in later {
            feed(setup, id, next, reason: reason)
            XCTAssertEqual(try state(setup, id), .delivered, "\(next) after delivered is ignored")
        }
        XCTAssertEqual(try status(setup, id), "Delivered")
    }

    func testAMessageEndsInExactlyOneTerminalStateAfterRefused() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .refused, reason: .rateLimited)

        feed(setup, id, .delivered)
        feed(setup, id, .queued)
        feed(setup, id, .takenBack)
        feed(setup, id, .refused, reason: .expired)

        XCTAssertEqual(try state(setup, id), .notSent(.rateLimited))
    }

    func testAMessageEndsInExactlyOneTerminalStateAfterTakenBack() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .takenBack)

        feed(setup, id, .delivered)
        feed(setup, id, .refused, reason: .expired)

        XCTAssertEqual(try state(setup, id), .takenBack)
    }

    func testAResultForAnUnknownIdChangesNothing() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)

        feed(setup, "00000000-0000-4000-8000-000000000000", .delivered)
        feed(setup, "00000000-0000-4000-8000-000000000000", .refused, reason: .rateLimited)

        XCTAssertEqual(setup.actions.messages.map(\.id), [id])
        XCTAssertEqual(try state(setup, id), .sending)
        XCTAssertEqual(setup.actions.draft, "")
    }

    func testDiscardingAMessageRemovesItFromTheList() async throws {
        let setup = await makeSetup()
        let first = try await sendOne(setup, "first")
        let second = try await sendOne(setup, "second")

        setup.actions.discard(id: first)

        XCTAssertEqual(setup.actions.messages.map(\.id), [second])
    }

    // MARK: - A10: Retry

    func testRetryUnderOneHundredAndTenSecondsSendsTheIdenticalEnvelope() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        let original = try message(setup, id).envelope
        feed(setup, id, .refused, reason: .rateLimited)
        setup.rig.time.advance(seconds: 60)

        setup.actions.retry(id: id)

        await actEventually("the envelope goes again") { self.sendFrames(setup).count == 2 }
        let frames = setup.rig.transport.sendData("device_act_send")
        XCTAssertEqual(frames[0], frames[1], "same action id, same created_at_ms, same signature, same text bytes")
        XCTAssertEqual(try message(setup, id).envelope, original)
        XCTAssertEqual(try state(setup, id), .sending)
        XCTAssertEqual(setup.actions.messages.count, 1, "it is the same message, not a new one")

        feed(setup, id, .delivered)
        XCTAssertEqual(try state(setup, id), .delivered)
    }

    /// The automatic refresh after a gap waits for `awaitsHost`: an unanswered action must let go of
    /// it once it can no longer be sent, or one lost result would hold the refresh for good.
    func testAMessageWithNoResultIsAwaitedOnlyWhileItCanStillBeSent() async throws {
        let setup = await makeSetup()
        XCTAssertFalse(setup.actions.awaitsHost)

        _ = try await sendOne(setup)
        XCTAssertTrue(setup.actions.awaitsHost)

        setup.rig.time.advance(seconds: 111)
        XCTAssertFalse(setup.actions.awaitsHost)
    }

    func testRetryAt109Point9SecondsStillSendsAndAt110DoesNot() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .refused, reason: .rateLimited)
        setup.rig.time.advance(milliseconds: 109_900)

        setup.actions.retry(id: id)
        await actEventually("the envelope goes again at 109.9 s") { self.sendFrames(setup).count == 2 }

        feed(setup, id, .refused, reason: .rateLimited)
        setup.rig.time.advance(milliseconds: 100)
        setup.actions.retry(id: id)
        await actSettle()

        XCTAssertEqual(sendFrames(setup).count, 2, "at 110 s nothing is transmitted")
        XCTAssertEqual(try state(setup, id), .notSent(.expired))
    }

    func testRetryAfterOneHundredAndTenSecondsTransmitsNothingPutsTheTextBackAndSaysExpired() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .refused, reason: .rateLimited)
        setup.actions.draft = ""
        setup.rig.time.advance(seconds: 111)

        setup.actions.retry(id: id)

        XCTAssertEqual(try state(setup, id), .notSent(.expired))
        XCTAssertEqual(try status(setup, id), "Expired, send again")
        XCTAssertEqual(setup.actions.draft, text, "the text comes back as a new draft")
        await actSettle()
        XCTAssertEqual(sendFrames(setup).count, 1, "no second device_act_send, ever")
    }

    func testAWallClockJumpChangesNeitherTheRetryDecisionNorTheStampOnTheEnvelope() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        let original = try message(setup, id).envelope
        feed(setup, id, .refused, reason: .rateLimited)

        // Three hours forward on the wall clock, one minute on the monotonic one: still sendable.
        setup.rig.time.wallMs += 3 * 3_600_000
        setup.rig.time.advance(seconds: 60)
        setup.actions.retry(id: id)
        await actEventually("the envelope goes again") { self.sendFrames(setup).count == 2 }
        let frames = setup.rig.transport.sendData("device_act_send")
        XCTAssertEqual(frames[0], frames[1], "the same created_at_ms")
        XCTAssertEqual(try message(setup, id).envelope.createdAtMs, original.createdAtMs)

        // A message made after the jump is stamped with the primary's time, not the wall clock's.
        let second = try await sendOne(setup, "after the jump")
        XCTAssertEqual(try message(setup, second).envelope.createdAtMs, 1_795_000_060_000)

        // Back to 1970 on the wall clock, two minutes on the monotonic one: expired.
        feed(setup, id, .refused, reason: .rateLimited)
        setup.rig.time.wallMs = 0
        setup.rig.time.advance(seconds: 51)
        setup.actions.retry(id: id)
        await actSettle()
        XCTAssertEqual(try state(setup, id), .notSent(.expired))
        XCTAssertEqual(sendFrames(setup).count, 3, "the original, its one retry and the later message: nothing for the expired retry")
    }

    func testRetryAfterTheSessionEndedPromptsAgain() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .refused, reason: .rateLimited)
        setup.rig.session.scenePhaseChanged(to: .background)
        setup.rig.session.scenePhaseChanged(to: .active)
        XCTAssertFalse(setup.rig.session.isUnlocked)

        setup.actions.retry(id: id)

        await actEventually("the envelope goes again after a second prompt") { self.sendFrames(setup).count == 2 }
        XCTAssertEqual(setup.rig.authenticator.callCount, 2)
        let frames = setup.rig.transport.sendData("device_act_send")
        XCTAssertEqual(frames[0], frames[1])
    }

    func testRetryOfAMessageThatIsNotNotSentDoesNothing() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)

        setup.actions.retry(id: id)
        setup.actions.retry(id: "no-such-id")
        await actSettle()

        XCTAssertEqual(sendFrames(setup).count, 1)
        XCTAssertEqual(try state(setup, id), .sending)
    }

    // MARK: - A11: in doubt

    func testAMessageSentWhenTheLinkDropsIsInDoubtAndOnReconnectExactlyOneStatusReadListsIt() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        let other = try await sendOne(setup, "second one")

        await setup.rig.setConnected(false)
        XCTAssertTrue(try message(setup, id).inDoubt)
        XCTAssertTrue(try message(setup, other).inDoubt)

        await setup.rig.setConnected(true)

        let reads = setup.rig.transport.sends("device_act_status")
        XCTAssertEqual(reads.count, 1, "exactly one status read")
        XCTAssertEqual(Set(reads[0]["action_ids"] as? [String] ?? []), [id, other])
        XCTAssertEqual(reads[0]["host"] as? String, "studio")
        XCTAssertEqual(sendFrames(setup).count, 2, "nothing is re-sent for a message in doubt")
    }

    func testAMessageThatIsNotInDoubtIsNotAskedAbout() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .delivered)

        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)

        XCTAssertTrue(setup.rig.transport.sends("device_act_status").isEmpty)
    }

    func testAStatusAnswerOfDeliveredSettlesAMessageInDoubtWithStillOneSendEver() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)

        feed(setup, id, .delivered)

        XCTAssertEqual(try state(setup, id), .delivered)
        XCTAssertFalse(try message(setup, id).inDoubt)
        XCTAssertEqual(sendFrames(setup).count, 1, "still exactly one device_act_send ever sent")
    }

    func testAStatusAnswerOfNeverReceivedUnderOneHundredAndTenSecondsAllowsARetryTapOfTheSameBytes() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        setup.rig.time.advance(seconds: 30)

        feed(setup, id, .neverReceived)

        XCTAssertEqual(try state(setup, id), .notSent(.noConnection))
        XCTAssertEqual(sendFrames(setup).count, 1, "nothing is re-sent without a tap")

        setup.actions.retry(id: id)
        await actEventually("the Retry tap sends it again") { self.sendFrames(setup).count == 2 }
        let frames = setup.rig.transport.sendData("device_act_send")
        XCTAssertEqual(frames[0], frames[1], "identical bytes")
    }

    func testAStatusAnswerOfNeverReceivedAfterOneHundredAndTenSecondsSaysExpired() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        setup.rig.time.advance(seconds: 111)

        feed(setup, id, .neverReceived)

        XCTAssertEqual(try state(setup, id), .notSent(.expired))
        XCTAssertEqual(try status(setup, id), "Expired, send again")

        setup.actions.retry(id: id)
        await actSettle()
        XCTAssertEqual(sendFrames(setup).count, 1, "an expired message is never transmitted again")
    }

    func testAStatusAnswerOfNeverReceivedForAMessageNotInDoubtIsIgnored() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)

        feed(setup, id, .neverReceived)

        XCTAssertEqual(try state(setup, id), .sending)
    }

    func testAStatusAnswerOfQueuedAndTakenBackSettleAMessageInDoubt() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)

        feed(setup, id, .queued)
        XCTAssertEqual(try state(setup, id), .queued)
        XCTAssertFalse(try message(setup, id).inDoubt)

        feed(setup, id, .takenBack)
        XCTAssertEqual(try state(setup, id), .takenBack)
    }

    // MARK: - A12: only on a tap

    func testNothingIsTransmittedWithoutATapAcrossReconnectsBackgroundingAndStatusAnswers() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)

        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        setup.rig.session.scenePhaseChanged(to: .inactive)
        setup.rig.session.scenePhaseChanged(to: .background)
        setup.rig.session.scenePhaseChanged(to: .active)
        setup.actions.didBecomeActive()
        feed(setup, id, .neverReceived)
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        await actSettle()

        XCTAssertEqual(sendFrames(setup).count, 1, "the one tap, and nothing since")
        XCTAssertTrue(setup.rig.transport.sends("device_act_stop").isEmpty)
        XCTAssertTrue(setup.rig.transport.sends("device_act_answer").isEmpty)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "and no prompt without a tap either")
    }

    /// The Face ID sheet that unlocks the session leaves the app `.inactive` until it is gone, so a
    /// send waits for `.active`: nothing is signed or sent while the app is not in the foreground,
    /// and it goes once the app is back.
    func testASendWaitsForTheAppToBeActiveAndNothingIsTransmittedBefore() async throws {
        let setup = await makeSetup()
        await setup.rig.unlock()
        setup.rig.session.scenePhaseChanged(to: .inactive)
        setup.actions.draft = text

        XCTAssertEqual(setup.actions.send(text: text), .started)
        await actSettle()

        XCTAssertTrue(setup.actions.messages.isEmpty, "nothing is signed while the app is inactive")
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
        XCTAssertEqual(setup.actions.draft, text)

        setup.rig.session.scenePhaseChanged(to: .active)
        await actEventually("it goes once the app is active") { self.sendFrames(setup).count == 1 }
        XCTAssertEqual(setup.actions.messages.count, 1)
    }

    func testASendWaitingForTheAppIsDroppedWhenTheAppGoesToTheBackground() async throws {
        let setup = await makeSetup()
        await setup.rig.unlock()
        setup.rig.session.scenePhaseChanged(to: .inactive)
        setup.actions.draft = text
        XCTAssertEqual(setup.actions.send(text: text), .started)
        await actSettle()

        setup.rig.session.scenePhaseChanged(to: .background)
        await actSettle()
        setup.rig.session.scenePhaseChanged(to: .active)
        await actSettle()

        XCTAssertTrue(setup.actions.messages.isEmpty)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty, "never sent, not even when the app is back")
        XCTAssertEqual(setup.actions.draft, text)
    }

    func testAfterTheAppWasInTheBackgroundASendMustPromptAgainAndWhenThatFailsNothingIsCreated() async throws {
        let setup = await makeSetup()
        await setup.rig.unlock()
        setup.rig.session.scenePhaseChanged(to: .background)
        setup.rig.session.scenePhaseChanged(to: .active)
        setup.rig.authenticator.mode = .fail
        setup.actions.draft = text
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)

        XCTAssertEqual(setup.actions.send(text: text), .started)

        await actEventually("the prompt was asked and failed") {
            setup.rig.authenticator.callCount == 2 && setup.rig.session.state == .locked
        }
        await actSettle()
        XCTAssertTrue(setup.actions.messages.isEmpty, "a failed authentication creates no message")
        XCTAssertEqual(setup.actions.draft, text, "and leaves the box as it was")
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
    }

    func testASendWhoseAuthenticationIsCancelledCreatesNoMessageAndLeavesTheDraft() async throws {
        let setup = await makeSetup()
        setup.rig.authenticator.mode = .fail
        setup.actions.draft = text

        XCTAssertEqual(setup.actions.send(text: text), .started)

        await actEventually("the prompt was asked and failed") {
            setup.rig.authenticator.callCount == 1 && setup.rig.session.state == .locked
        }
        await actSettle()
        XCTAssertTrue(setup.actions.messages.isEmpty)
        XCTAssertEqual(setup.actions.draft, text)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
        XCTAssertFalse(setup.rig.session.isUnlocked)
    }

    func testAMessageThatNeverWentOutStaysNotSentAfterTheAppComesBackAndNothingIsSentForIt() async throws {
        let setup = await makeSetup()
        setup.rig.authenticator.mode = .suspend
        XCTAssertEqual(setup.actions.send(text: text), .started)
        await actEventually("the prompt is up") { setup.rig.authenticator.pendingCount == 1 }
        await setup.rig.setConnected(false)
        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the message appears") { !setup.actions.messages.isEmpty }
        let id = setup.actions.messages[0].id
        XCTAssertEqual(try state(setup, id), .notSent(.noConnection))

        setup.rig.session.scenePhaseChanged(to: .background)
        setup.rig.session.scenePhaseChanged(to: .active)
        setup.actions.didBecomeActive()
        await setup.rig.setConnected(true)
        await actSettle()

        XCTAssertEqual(try state(setup, id), .notSent(.noConnection), "it stays Not sent")
        XCTAssertTrue(setup.rig.transport.sent.isEmpty, "nothing is sent automatically")
        XCTAssertEqual(setup.actions.draft, text)
    }

    // MARK: - Validation

    func testAMessageOfEightThousandScalarsIsFineAndEightThousandAndOneIsTooLong() {
        XCTAssertNil(HostedChatActions.problem(with: String(repeating: "a", count: 8_000)))
        XCTAssertEqual(HostedChatActions.problem(with: String(repeating: "a", count: 8_001)), .tooLong)
        XCTAssertEqual(HostedChatActions.maxScalars, 8_000)
    }

    func testLengthIsCountedInUnicodeScalarsNotCharacters() {
        // One Character, two scalars: a thumbs up with a skin tone.
        let thumbs = "\u{1F44D}\u{1F3FD}"
        XCTAssertEqual(thumbs.count, 1)
        XCTAssertEqual(thumbs.unicodeScalars.count, 2)
        XCTAssertNil(HostedChatActions.problem(with: String(repeating: thumbs, count: 4_000)),
                     "4,000 of them is exactly 8,000 scalars")
        XCTAssertEqual(HostedChatActions.problem(with: String(repeating: thumbs, count: 4_001)), .tooLong)

        // One Character, seven scalars: a family joined with zero-width joiners.
        let family = "\u{1F469}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}"
        let crowd = String(repeating: family, count: 1_200)
        XCTAssertLessThan(crowd.count, 8_000, "under 8,000 Characters")
        XCTAssertGreaterThan(crowd.unicodeScalars.count, 8_000, "over 8,000 scalars")
        XCTAssertEqual(HostedChatActions.problem(with: crowd), .tooLong)
    }

    func testABlankOrWhitespaceOnlyMessageIsEmpty() {
        for blank in ["", " ", "   ", "\n", "\t \n  "] {
            XCTAssertEqual(HostedChatActions.problem(with: blank), .empty, "\"\(blank)\"")
        }
    }

    func testAMessageWhoseFirstNonBlankCharacterIsASlashIsASlashCommand() {
        for command in ["/help", "  /help", "\n/compact", "/"] {
            XCTAssertEqual(HostedChatActions.problem(with: command), .slashCommand, "\"\(command)\"")
        }
        XCTAssertNil(HostedChatActions.problem(with: "a/b"))
        XCTAssertNil(HostedChatActions.problem(with: "see /tmp/x"))
        XCTAssertNil(HostedChatActions.problem(with: text))
    }

    func testSendingAnInvalidTextSaysWhyAndNeitherPromptsNorSends() async {
        let setup = await makeSetup()

        XCTAssertEqual(setup.actions.send(text: "   "), .invalid(.empty))
        XCTAssertEqual(setup.actions.send(text: "/help"), .invalid(.slashCommand))
        XCTAssertEqual(setup.actions.send(text: String(repeating: "a", count: 8_001)), .invalid(.tooLong))

        await actSettle()
        XCTAssertEqual(setup.rig.authenticator.callCount, 0, "no prompt")
        XCTAssertTrue(setup.rig.transport.sent.isEmpty, "no frame")
        XCTAssertTrue(setup.actions.messages.isEmpty)
    }

    func testTheNotSentWordsOfTheValidationReasons() {
        XCTAssertEqual(ActCopy.text(for: .slashCommand, host: "studio", device: "Ada's iPhone"),
                       "Slash commands stay on studio")
    }

    // MARK: - canSend

    func testTheBoxIsWatchWhenTheDeviceHoldsWatch() async {
        let setup = await makeSetup(hostsAccepted: nil)

        XCTAssertEqual(setup.actions.canSend, .watch)
    }

    func testTheBoxIsNoActWhenActIsHeldUnderAnotherKey() async {
        let setup = await makeSetup(hostsAccepted: nil)

        setup.rig.feedState(tier: .act, keyId: "someoneElsesKey01", hostsAccepted: ["studio"])

        XCTAssertEqual(setup.actions.canSend, .noAct)
    }

    func testTheBoxIsNoActWhenThisDeviceHoldsNoKey() async {
        let setup = await makeSetup(hasKey: false)

        XCTAssertEqual(setup.rig.store.tier, .act)
        XCTAssertEqual(setup.actions.canSend, .noAct)
    }

    func testTheBoxIsNoActWhenThePrimaryDoesNotListAct() async {
        let setup = await makeSetup()
        XCTAssertEqual(setup.actions.canSend, .ok)

        setup.rig.transport.features = ["ws", "pair", "hosts"]

        XCTAssertEqual(setup.actions.canSend, .noAct)
    }

    func testTheBoxIsNotAcceptedWhenTheHostHasNotAcceptedTheKey() async {
        let none = await makeSetup(hostsAccepted: [])
        XCTAssertEqual(none.actions.canSend, .notAccepted(host: "studio"))

        let other = await makeSetup(hostsAccepted: ["kobe"])
        XCTAssertEqual(other.actions.canSend, .notAccepted(host: "studio"))
    }

    func testTheBoxIsFocusClosedWhenTheMacSwitchedDeviceMessagesOffForTheFocus() async {
        let setup = await makeSetup()

        setup.actions.update(chatCurrent: true, gateOpen: false)

        XCTAssertEqual(setup.actions.canSend, .focusClosed)
    }

    func testTheBoxIsNotCurrentWhenWhatIsShownIsNotCurrent() async {
        let setup = await makeSetup()

        setup.actions.update(chatCurrent: false, gateOpen: true)

        XCTAssertEqual(setup.actions.canSend, .notCurrent)
    }

    func testTheBoxIsOkWhenEverythingHolds() async {
        let setup = await makeSetup()

        setup.actions.update(chatCurrent: true, gateOpen: true)

        XCTAssertEqual(setup.actions.canSend, .ok)
    }

    func testSendingWhileTheBoxIsNotOkSaysWhyAndPromptsNothing() async {
        let watch = await makeSetup(hostsAccepted: nil)
        XCTAssertEqual(watch.actions.send(text: text), .unavailable(.watch))
        let none = await makeSetup(hostsAccepted: [])
        XCTAssertEqual(none.actions.send(text: text), .unavailable(.notAccepted(host: "studio")))
        await actSettle()
        XCTAssertEqual(watch.rig.authenticator.callCount + none.rig.authenticator.callCount, 0, "nothing prompted")
        XCTAssertTrue(watch.actions.messages.isEmpty)
        XCTAssertTrue(none.actions.messages.isEmpty)
        XCTAssertTrue(watch.rig.transport.sent.isEmpty)
        XCTAssertTrue(none.rig.transport.sent.isEmpty)

        let closed = await makeSetup()
        closed.actions.update(chatCurrent: true, gateOpen: false)
        XCTAssertEqual(closed.actions.send(text: text), .unavailable(.focusClosed))
        let notCurrent = await makeSetup()
        notCurrent.actions.update(chatCurrent: false, gateOpen: true)
        XCTAssertEqual(notCurrent.actions.send(text: text), .unavailable(.notCurrent))
        await actSettle()
        XCTAssertEqual(closed.rig.authenticator.callCount + notCurrent.rig.authenticator.callCount, 0)
    }

    // MARK: - Stop

    func testStopPromptsOnceSendsASignedStopAndFollowsTheHostsAnswer() async throws {
        let setup = await makeSetup()

        setup.actions.stop(turnId: "t7")

        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        XCTAssertEqual(setup.rig.transport.sentTypes, ["device_act_stop"])
        let frame = try XCTUnwrap(setup.rig.transport.sends("device_act_stop").first)
        XCTAssertEqual(frame["host"] as? String, "studio")
        XCTAssertEqual(frame["tag"] as? String, "cody-1")
        XCTAssertEqual(frame["turn_id"] as? String, "t7")
        let id = try actionId(of: frame)
        XCTAssertEqual(setup.actions.stopProgress, ControlProgress(actionId: id, state: .sending))
        XCTAssertTrue(setup.actions.messages.isEmpty, "a stop is not a message")

        feed(setup, id, .stopped)

        XCTAssertEqual(setup.actions.stopProgress?.state, .stopped)
    }

    func testAStopFollowsEachKindOfAnswer() async throws {
        let cases: [(state: ActResultState, reason: ActRefusalReason?, expected: ControlState)] = [
            (.stopped, nil, .stopped),
            (.notRunning, nil, .notRunning),
            (.refused, .rateLimited, .failed(.rateLimited)),
            (.refused, .notAccepted, .failed(.notAccepted)),
            (.lost, .mayHaveReached, .failed(.mayHaveReached)),
        ]
        for item in cases {
            let setup = await makeSetup()
            setup.actions.stop(turnId: "t7")
            await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
            let id = try XCTUnwrap(setup.actions.stopProgress?.actionId)

            feed(setup, id, item.state, reason: item.reason)

            XCTAssertEqual(setup.actions.stopProgress?.state, item.expected, "\(item.state)")
        }
    }

    func testAStopThatHasHadItsAnswerIgnoresALaterOne() async throws {
        let setup = await makeSetup()
        setup.actions.stop(turnId: "t7")
        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        let id = try XCTUnwrap(setup.actions.stopProgress?.actionId)
        feed(setup, id, .stopped)

        feed(setup, id, .refused, reason: .rateLimited)

        XCTAssertEqual(setup.actions.stopProgress?.state, .stopped)
    }

    func testAStopWithNoTurnIdIsSentWithoutOne() async throws {
        let setup = await makeSetup()

        setup.actions.stop(turnId: nil)

        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        let frame = try XCTUnwrap(setup.rig.transport.sends("device_act_stop").first)
        XCTAssertNil(frame["turn_id"] as? String)
    }

    func testAStopWhileTheBoxIsNotOkDoesNothing() async {
        let setup = await makeSetup(hostsAccepted: nil)

        setup.actions.stop(turnId: "t7")

        await actSettle()
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        XCTAssertNil(setup.actions.stopProgress)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
    }

    func testAStopWhoseAuthenticationFailsSendsNothing() async {
        let setup = await makeSetup()
        setup.rig.authenticator.mode = .fail

        setup.actions.stop(turnId: "t7")

        await actEventually("the prompt failed") {
            setup.rig.authenticator.callCount == 1 && setup.rig.session.state == .locked
        }
        await actSettle()
        XCTAssertNil(setup.actions.stopProgress)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
    }

    // MARK: - Answer

    private let question = QuestionKey(toolUseId: "toolu_01AskDb", turnId: "t7", blockIndex: 1)
    private let sqlite = QuestionOption(index: 1, label: "SQLite")

    func testAnAnswerPromptsOnceSendsASignedAnswerAndFollowsTheHostsWord() async throws {
        let setup = await makeSetup()

        setup.actions.answer(question: question, option: sqlite)

        await actEventually("the answer goes out") { setup.actions.answerProgress[self.question] != nil }
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
        XCTAssertEqual(setup.rig.transport.sentTypes, ["device_act_answer"])
        let frame = try XCTUnwrap(setup.rig.transport.sends("device_act_answer").first)
        XCTAssertEqual(frame["host"] as? String, "studio")
        XCTAssertEqual(frame["tag"] as? String, "cody-1")
        XCTAssertEqual(frame["tool_use_id"] as? String, "toolu_01AskDb")
        XCTAssertEqual(frame["turn_id"] as? String, "t7")
        XCTAssertEqual(frame["block_index"] as? Int, 1)
        XCTAssertEqual(frame["option_index"] as? Int, 1)
        XCTAssertEqual(frame["option_label"] as? String, "SQLite")
        let id = try actionId(of: frame)
        XCTAssertEqual(setup.actions.answerProgress[question], ControlProgress(actionId: id, state: .sending))

        feed(setup, id, .answered, by: "Ada's iPhone", choice: "SQLite")

        XCTAssertEqual(setup.actions.answerProgress[question]?.state, .answered(by: "Ada's iPhone", choice: "SQLite"))
    }

    func testAnAnswerFollowsEachKindOfAnswer() async throws {
        let cases: [(state: ActResultState, reason: ActRefusalReason?, by: String?, choice: String?, expected: ControlState)] = [
            (.answeredElsewhere, nil, "studio", "Postgres", .answeredElsewhere(by: "studio", choice: "Postgres")),
            (.refused, .notAnswerable, nil, nil, .failed(.couldNotDeliver)),
            (.refused, .focusClosed, nil, nil, .failed(.focusClosed)),
            (.lost, nil, nil, nil, .failed(.couldNotDeliver)),
        ]
        for item in cases {
            let setup = await makeSetup()
            setup.actions.answer(question: question, option: sqlite)
            await actEventually("the answer goes out") { setup.actions.answerProgress[self.question] != nil }
            let id = try XCTUnwrap(setup.actions.answerProgress[question]?.actionId)

            feed(setup, id, item.state, reason: item.reason, by: item.by, choice: item.choice)

            XCTAssertEqual(setup.actions.answerProgress[question]?.state, item.expected, "\(item.state)")
        }
    }

    func testAnAnswerForOneQuestionDoesNotTouchAnother() async throws {
        let setup = await makeSetup()
        let other = QuestionKey(toolUseId: "toolu_02", turnId: "t8", blockIndex: 0)
        setup.actions.answer(question: question, option: sqlite)
        await actEventually("the first answer goes out") { setup.actions.answerProgress[self.question] != nil }
        setup.actions.answer(question: other, option: QuestionOption(index: 0, label: "Yes"))
        await actEventually("the second answer goes out") { setup.actions.answerProgress[other] != nil }
        let firstId = try XCTUnwrap(setup.actions.answerProgress[question]?.actionId)

        feed(setup, firstId, .answered, by: "Ada's iPhone", choice: "SQLite")

        XCTAssertEqual(setup.actions.answerProgress[other]?.state, .sending)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "one session, one prompt")
    }

    func testAnAnswerWhileTheBoxIsNotOkDoesNothing() async {
        let setup = await makeSetup(hostsAccepted: [])

        setup.actions.answer(question: question, option: sqlite)

        await actSettle()
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        XCTAssertTrue(setup.actions.answerProgress.isEmpty)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
    }

    // MARK: - Wipe and retire

    func testWipeBlanksTheDraftTheMessagesAndTheProgress() async throws {
        let setup = await makeSetup()
        _ = try await sendOne(setup)
        setup.actions.stop(turnId: "t7")
        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        setup.actions.draft = "unsent"

        setup.actions.wipe()

        XCTAssertEqual(setup.actions.draft, "")
        XCTAssertTrue(setup.actions.messages.isEmpty)
        XCTAssertNil(setup.actions.stopProgress)
        XCTAssertTrue(setup.actions.answerProgress.isEmpty)
    }

    func testARetiredObjectHearsNothingMore() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)

        setup.actions.retire()
        feed(setup, id, .delivered)
        await setup.rig.setConnected(false)

        XCTAssertEqual(try state(setup, id), .sending)
        XCTAssertFalse(try message(setup, id).inDoubt)
    }

    // MARK: - Drafts (K4-9)

    private func makeDrafts(_ rig: ActRig, in directory: URL) -> ActDraftStore {
        ActDraftStore(url: directory.appendingPathComponent("act-drafts.json"), now: { [time = rig.time] in time.date })
    }

    private func draftSetup(_ test: HostedChatActionsTests) async throws -> (setup: Setup, drafts: ActDraftStore, url: URL) {
        let directory = try actTemporaryDirectory(for: test)
        let rig = ActRig()
        rig.putAtAct()
        let drafts = makeDrafts(rig, in: directory)
        let actions = await rig.makeActions(drafts: drafts)
        return (Setup(rig: rig, actions: actions), drafts, directory.appendingPathComponent("act-drafts.json"))
    }

    func testADraftIsKeptPerHostAndTagAndANewObjectForTheSameFocusLoadsIt() async throws {
        let (setup, drafts, _) = try await draftSetup(self)

        setup.actions.draft = "half a thought"

        XCTAssertEqual(drafts.load(host: "studio", tag: "cody-1"), "half a thought")
        let again = await setup.rig.makeActions(drafts: drafts)
        XCTAssertEqual(again.draft, "half a thought")
        let otherTag = await setup.rig.makeActions(tag: "cody-2", drafts: drafts)
        XCTAssertEqual(otherTag.draft, "", "another tag does not get it")
        let otherHost = await setup.rig.makeActions(host: "kobe", drafts: drafts)
        XCTAssertEqual(otherHost.draft, "", "neither does another host")
    }

    func testABlankDraftRemovesTheStoredOne() async throws {
        let (setup, drafts, url) = try await draftSetup(self)
        setup.actions.draft = "half a thought"
        drafts.flush()
        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path))

        setup.actions.draft = "   \n"
        drafts.flush()

        XCTAssertNil(drafts.load(host: "studio", tag: "cody-1"))
        let again = await setup.rig.makeActions(drafts: drafts)
        XCTAssertEqual(again.draft, "")
    }

    func testTheDraftIsRemovedWhenTheMessageIsSent() async throws {
        let (setup, drafts, _) = try await draftSetup(self)
        setup.actions.draft = text
        XCTAssertEqual(drafts.load(host: "studio", tag: "cody-1"), text)

        _ = try await sendOne(setup)

        XCTAssertNil(drafts.load(host: "studio", tag: "cody-1"), "the text of a message that went is not kept")
        XCTAssertEqual(setup.actions.draft, "")
    }

    func testAMessageThatWasNotSentIsKeptAsTheDraft() async throws {
        let (setup, drafts, _) = try await draftSetup(self)
        let id = try await sendOne(setup)
        XCTAssertNil(drafts.load(host: "studio", tag: "cody-1"))

        feed(setup, id, .refused, reason: .rateLimited)

        XCTAssertEqual(drafts.load(host: "studio", tag: "cody-1"), text)
    }

    func testADraftOlderThanTwentyFourHoursIsNotLoaded() async throws {
        let (setup, drafts, _) = try await draftSetup(self)
        setup.actions.draft = "old news"

        setup.rig.time.date = setup.rig.time.date.addingTimeInterval(24 * 3_600 - 60)
        XCTAssertEqual(drafts.load(host: "studio", tag: "cody-1"), "old news", "23 h 59 min is kept")

        setup.rig.time.date = setup.rig.time.date.addingTimeInterval(120)
        XCTAssertNil(drafts.load(host: "studio", tag: "cody-1"), "24 h 1 min is not")
        let again = await setup.rig.makeActions(drafts: drafts)
        XCTAssertEqual(again.draft, "")
    }

    func testWipingTheDraftStoreRemovesTheFile() async throws {
        let (setup, drafts, url) = try await draftSetup(self)
        setup.actions.draft = "something"
        drafts.flush()
        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path))

        drafts.wipe()

        XCTAssertFalse(FileManager.default.fileExists(atPath: url.path))
        XCTAssertNil(drafts.load(host: "studio", tag: "cody-1"))
    }

    func testTheDraftFileIsExcludedFromBackup() async throws {
        let (setup, drafts, url) = try await draftSetup(self)

        setup.actions.draft = "something"
        drafts.flush()

        let values = try url.resourceValues(forKeys: [.isExcludedFromBackupKey])
        XCTAssertEqual(values.isExcludedFromBackup, true)
    }

    func testTheDraftFileIsWrittenLikeTheContentCache() {
        XCTAssertEqual(ActDraftStore.writeOptions, ContentCache.writeOptions)
        XCTAssertTrue(ActDraftStore.writeOptions.contains(.atomic))
    }

    func testDraftsAreKeptForSeveralFocusesAtOnce() async throws {
        let (setup, drafts, _) = try await draftSetup(self)
        let other = await setup.rig.makeActions(tag: "cody-2", drafts: drafts)

        setup.actions.draft = "for cody-1"
        other.draft = "for cody-2"

        XCTAssertEqual(drafts.load(host: "studio", tag: "cody-1"), "for cody-1")
        XCTAssertEqual(drafts.load(host: "studio", tag: "cody-2"), "for cody-2")
    }

    func testWipingTheActionsBlanksTheDraftAndRemovesItFromTheStore() async throws {
        let (setup, drafts, _) = try await draftSetup(self)
        setup.actions.draft = "something"

        setup.actions.wipe()

        XCTAssertEqual(setup.actions.draft, "")
        XCTAssertNil(drafts.load(host: "studio", tag: "cody-1"))
    }

    // MARK: - Review fixes: Retry is held to canSend

    func testRetryTransmitsNothingAndPromptsNothingWhenAnotherKeyHasBeenConfirmed() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .refused, reason: .rateLimited)
        let prompts = setup.rig.authenticator.callCount

        setup.rig.feedState(tier: .act, keyId: "someoneElsesKey01", hostsAccepted: ["studio"])
        XCTAssertEqual(setup.rig.store.alert, .keyMismatch)
        XCTAssertEqual(setup.actions.canSend, .noAct)
        setup.actions.retry(id: id)
        await actSettle()

        XCTAssertEqual(sendFrames(setup).count, 1, "no second device_act_send")
        XCTAssertEqual(setup.rig.authenticator.callCount, prompts, "no prompt")
        XCTAssertEqual(try state(setup, id), .notSent(.rateLimited), "the message stays Not sent")
    }

    func testRetryTransmitsNothingAndPromptsNothingWhenTheFocusIsClosedToDevices() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .refused, reason: .rateLimited)
        let prompts = setup.rig.authenticator.callCount

        setup.actions.update(chatCurrent: true, gateOpen: false)
        XCTAssertEqual(setup.actions.canSend, .focusClosed)
        setup.actions.retry(id: id)
        await actSettle()

        XCTAssertEqual(sendFrames(setup).count, 1)
        XCTAssertEqual(setup.rig.authenticator.callCount, prompts)
        XCTAssertEqual(try state(setup, id), .notSent(.rateLimited))
    }

    func testRetryWorksAgainOnceTheBoxIsOkAgain() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .refused, reason: .rateLimited)
        setup.actions.update(chatCurrent: true, gateOpen: false)
        setup.actions.retry(id: id)
        await actSettle()
        XCTAssertEqual(sendFrames(setup).count, 1)

        setup.actions.update(chatCurrent: true, gateOpen: true)
        setup.actions.retry(id: id)

        await actEventually("the envelope goes again") { self.sendFrames(setup).count == 2 }
    }

    // MARK: - Review fixes: Retry clears the box

    func testASuccessfulRetryClearsTheTextItPutBackInTheBox() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .refused, reason: .rateLimited)
        XCTAssertEqual(setup.actions.draft, text, "Not sent put the text back")

        setup.actions.retry(id: id)

        await actEventually("the envelope goes again") { self.sendFrames(setup).count == 2 }
        XCTAssertEqual(setup.actions.draft, "", "it is going again: it cannot be sent twice from the box")
    }

    func testARetryDoesNotClearADifferentDraft() async throws {
        let setup = await makeSetup()
        let id = try await sendOne(setup)
        feed(setup, id, .refused, reason: .rateLimited)
        setup.actions.draft = "something new"

        setup.actions.retry(id: id)

        await actEventually("the envelope goes again") { self.sendFrames(setup).count == 2 }
        XCTAssertEqual(setup.actions.draft, "something new")
    }

    // MARK: - Review fixes: Stop and answer are bounded by 110 s from the tap

    func testAStopWhosePromptOutlastsOneHundredAndTenSecondsIsNotSent() async throws {
        let setup = await makeSetup()
        setup.rig.authenticator.mode = .suspend

        setup.actions.stop(turnId: "t7")
        await actEventually("the prompt is up") { setup.rig.authenticator.pendingCount == 1 }
        setup.rig.time.advance(seconds: 111)
        setup.rig.authenticator.resumePending(with: SpyContext())

        await actEventually("the session opens") { setup.rig.session.isUnlocked }
        await actSettle()
        XCTAssertTrue(setup.rig.transport.sends("device_act_stop").isEmpty, "too late: nothing goes")
        XCTAssertNil(setup.actions.stopProgress)
    }

    func testAStopWhosePromptTakesUnderOneHundredAndTenSecondsGoes() async throws {
        let setup = await makeSetup()
        setup.rig.authenticator.mode = .suspend

        setup.actions.stop(turnId: "t7")
        await actEventually("the prompt is up") { setup.rig.authenticator.pendingCount == 1 }
        setup.rig.time.advance(milliseconds: 109_000)
        setup.rig.authenticator.resumePending(with: SpyContext())

        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        XCTAssertEqual(setup.rig.transport.sends("device_act_stop").count, 1)
    }

    func testAnAnswerWhosePromptOutlastsOneHundredAndTenSecondsIsNotSentAndOneUnderGoes() async throws {
        let late = await makeSetup()
        late.rig.authenticator.mode = .suspend
        late.actions.answer(question: question, option: sqlite)
        await actEventually("the prompt is up") { late.rig.authenticator.pendingCount == 1 }
        late.rig.time.advance(seconds: 111)
        late.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the session opens") { late.rig.session.isUnlocked }
        await actSettle()
        XCTAssertTrue(late.rig.transport.sends("device_act_answer").isEmpty)
        XCTAssertNil(late.actions.answerProgress[question])

        let prompt = await makeSetup()
        prompt.rig.authenticator.mode = .suspend
        prompt.actions.answer(question: question, option: sqlite)
        await actEventually("the prompt is up") { prompt.rig.authenticator.pendingCount == 1 }
        prompt.rig.time.advance(milliseconds: 109_000)
        prompt.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the answer goes out") { prompt.actions.answerProgress[self.question] != nil }
        XCTAssertEqual(prompt.rig.transport.sends("device_act_answer").count, 1)
    }

    // MARK: - Review fixes: Stop and answer in doubt

    func testAStopSentWhenTheLinkDropsIsAskedAboutOnReconnectAndNeverReSent() async throws {
        let setup = await makeSetup()
        setup.actions.stop(turnId: "t7")
        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        let id = try XCTUnwrap(setup.actions.stopProgress?.actionId)

        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)

        let reads = setup.rig.transport.sends("device_act_status")
        XCTAssertEqual(reads.count, 1, "exactly one status read")
        XCTAssertEqual(reads[0]["action_ids"] as? [String], [id], "listing the stop's action id")
        XCTAssertEqual(reads[0]["host"] as? String, "studio")
        XCTAssertEqual(setup.rig.transport.sends("device_act_stop").count, 1, "the stop is never re-sent")
    }

    func testAStatusAnswerOfNeverReceivedFailsAStopThatWasInDoubtWithNoConnection() async throws {
        let setup = await makeSetup()
        setup.actions.stop(turnId: "t7")
        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        let id = try XCTUnwrap(setup.actions.stopProgress?.actionId)
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)

        feed(setup, id, .neverReceived)

        XCTAssertEqual(setup.actions.stopProgress?.state, .failed(.noConnection))
    }

    func testAStatusAnswerOfStoppedSettlesAStopThatWasInDoubt() async throws {
        let setup = await makeSetup()
        setup.actions.stop(turnId: "t7")
        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        let id = try XCTUnwrap(setup.actions.stopProgress?.actionId)
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)

        feed(setup, id, .stopped)

        XCTAssertEqual(setup.actions.stopProgress?.state, .stopped)
    }

    func testAfterAFinalStateALaterResultForAStopIsIgnored() async throws {
        let setup = await makeSetup()
        setup.actions.stop(turnId: "t7")
        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        let id = try XCTUnwrap(setup.actions.stopProgress?.actionId)
        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)
        feed(setup, id, .neverReceived)
        XCTAssertEqual(setup.actions.stopProgress?.state, .failed(.noConnection))

        feed(setup, id, .stopped)
        feed(setup, id, .refused, reason: .rateLimited)

        XCTAssertEqual(setup.actions.stopProgress?.state, .failed(.noConnection))
    }

    func testAStatusAnswerOfNeverReceivedForAStopThatWasNotInDoubtIsIgnored() async throws {
        let setup = await makeSetup()
        setup.actions.stop(turnId: "t7")
        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        let id = try XCTUnwrap(setup.actions.stopProgress?.actionId)

        feed(setup, id, .neverReceived)

        XCTAssertEqual(setup.actions.stopProgress?.state, .sending)
    }

    func testAnAnswerSentWhenTheLinkDropsIsAskedAboutAndSettledByTheStatusAnswer() async throws {
        let setup = await makeSetup()
        setup.actions.answer(question: question, option: sqlite)
        await actEventually("the answer goes out") { setup.actions.answerProgress[self.question] != nil }
        let id = try XCTUnwrap(setup.actions.answerProgress[question]?.actionId)

        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)

        let reads = setup.rig.transport.sends("device_act_status")
        XCTAssertEqual(reads.count, 1)
        XCTAssertEqual(reads[0]["action_ids"] as? [String], [id])
        XCTAssertEqual(setup.rig.transport.sends("device_act_answer").count, 1, "never re-sent")

        feed(setup, id, .neverReceived)
        XCTAssertEqual(setup.actions.answerProgress[question]?.state, .failed(.noConnection))
    }

    func testAMessageAndAStopInDoubtAreAskedAboutInOneRead() async throws {
        let setup = await makeSetup()
        let messageId = try await sendOne(setup)
        setup.actions.stop(turnId: "t7")
        await actEventually("the stop goes out") { setup.actions.stopProgress != nil }
        let stopId = try XCTUnwrap(setup.actions.stopProgress?.actionId)

        await setup.rig.setConnected(false)
        await setup.rig.setConnected(true)

        let reads = setup.rig.transport.sends("device_act_status")
        XCTAssertEqual(reads.count, 1)
        XCTAssertEqual(Set(reads[0]["action_ids"] as? [String] ?? []), [messageId, stopId])
    }
}
