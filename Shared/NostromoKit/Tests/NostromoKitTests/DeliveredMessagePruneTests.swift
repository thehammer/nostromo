// NostromoKit — DeliveredMessagePruneTests.swift
//
// A message the operator sent from this phone and the host delivered must not outlive its own turn:
// once the host's transcript shows it (or, if it never will, once the transcript has moved on) the
// pending row goes away, and it never comes back when the turns window later shifts. What these guard:
//   * the repro: delivered, then its turn is seen -> gone from `messages`; later windows (a different
//     one, one that no longer holds the turn) bring nothing back;
//   * re-attach with an empty or shorter snapshot, and compaction replacing the window;
//   * two identical texts pair one-to-one with turns, oldest message first, and an old turn already
//     paired cannot answer a later message; a merged turn answers each of its parts;
//   * another device name never matches; a message whose turn never shows goes once the window has
//     moved past or three newer turns have arrived, and not before;
//   * sending, queued and not-sent messages are never touched;
//   * removing a finished message is silent (no haptic), and nothing persists across a fresh start.

import XCTest
@testable import NostromoKit

@MainActor
final class DeliveredMessagePruneTests: XCTestCase {

    private struct Setup {
        let rig: ActRig
        let actions: HostedChatActions
    }

    private let me = "Ada's iPhone"

    private func makeSetup() async -> Setup {
        let rig = ActRig(hasKey: true, deviceName: me)
        rig.putAtAct(hostsAccepted: ["studio"])
        return Setup(rig: rig, actions: await rig.makeActions())
    }

    private func sendOne(_ setup: Setup, _ body: String) async throws -> String {
        let before = setup.actions.messages.count
        XCTAssertEqual(setup.actions.send(text: body), .started)
        await actEventually("the message appears") { setup.actions.messages.count == before + 1 }
        return try XCTUnwrap(setup.actions.messages.last?.id)
    }

    private func feed(_ setup: Setup, _ id: String, _ state: ActResultState, reason: ActRefusalReason? = nil) {
        setup.actions.handle(actResultFrame(id, state, reason: reason))
    }

    /// Sends `body` and has the host report it delivered.
    private func sendAndDeliver(_ setup: Setup, _ body: String) async throws -> String {
        let id = try await sendOne(setup, body)
        feed(setup, id, .delivered)
        return id
    }

    private func mine(_ id: String, _ body: String, device: String? = nil) -> DaemonTurn {
        DaemonTurn(id: id, userInput: body, timestamp: nil, blocks: [], isComplete: true,
                   sentFrom: SentFrom(deviceName: device ?? me, deviceKind: .iphone))
    }

    private func merged(_ id: String, _ parts: [String]) -> DaemonTurn {
        DaemonTurn(id: id, userInput: parts.joined(separator: "\n\n"), timestamp: nil, blocks: [],
                   isComplete: true, userParts: parts,
                   sentFrom: SentFrom(deviceName: me, deviceKind: .iphone))
    }

    private func host(_ id: String, _ body: String = "typed on the host") -> DaemonTurn {
        DaemonTurn(id: id, userInput: body, timestamp: nil, blocks: [], isComplete: true)
    }

    private func ids(_ setup: Setup) -> [String] { setup.actions.messages.map(\.id) }

    // MARK: - The repro

    func testADeliveredMessageLeavesOnceItsTurnIsSeenAndStaysGoneWhenTheWindowMoves() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("t1")])
        let id = try await sendAndDeliver(s, "Fix the build")
        XCTAssertEqual(try XCTUnwrap(s.actions.messages.first).state, .delivered)
        XCTAssertEqual(ids(s), [id], "delivered but not yet seen in the transcript: still shown")

        s.actions.reconcile(turns: [host("t1"), mine("t2", "Fix the build")])
        XCTAssertEqual(ids(s), [], "its turn is in the window: the pending row is gone")

        s.actions.reconcile(turns: [host("t3"), host("t4"), host("t5"), host("t6")])
        XCTAssertEqual(ids(s), [], "the turn left the window: nothing reappears")
        s.actions.reconcile(turns: [host("t2"), host("t3")])
        XCTAssertEqual(ids(s), [], "a different window again: still nothing")
        s.actions.reconcile(turns: [])
        XCTAssertEqual(ids(s), [])
    }

    func testAMessageDeliveredWhileItsTurnIsAlreadyInTheWindowIsGoneAtOnce() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("t1"), mine("t2", "Ship it")])

        _ = try await sendAndDeliver(s, "Ship it")

        XCTAssertEqual(ids(s), [])
    }

    // MARK: - Re-attach and compaction

    func testAfterAReattachWithAnEmptyWindowAMessageStaysUntilItsTurnOrThreeNewerTurnsShow() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [])
        let id = try await sendAndDeliver(s, "Hello again")

        s.actions.reconcile(turns: [host("a"), host("b")])
        XCTAssertEqual(ids(s), [id], "two newer turns are not enough")
        s.actions.reconcile(turns: [])
        XCTAssertEqual(ids(s), [id], "an empty snapshot says nothing")

        s.actions.reconcile(turns: [host("a"), host("b"), host("c")])
        XCTAssertEqual(ids(s), [], "three turns that were not there at delivery")
    }

    func testAReattachSnapshotThatLacksTheMessageButSharesNothingWithTheOldWindowFinishesIt() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("t1"), host("t2")])
        _ = try await sendAndDeliver(s, "Where did I go")

        s.actions.reconcile(turns: [host("t9")])

        XCTAssertEqual(ids(s), [], "the window moved past what it held at delivery")
    }

    func testCompactionReplacingTheWindowWithNewerTurnsFinishesTheMessage() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("t1"), host("t2"), host("t3")])
        _ = try await sendAndDeliver(s, "Compact me")

        s.actions.reconcile(turns: [host("t4"), host("t5")])

        XCTAssertEqual(ids(s), [])
    }

    // MARK: - Pairing

    func testTwoIdenticalMessagesEachConsumeOneTurnAndTheSecondStaysUntilItsOwnTurnAppears() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let first = try await sendAndDeliver(s, "Yes")
        let second = try await sendAndDeliver(s, "Yes")

        s.actions.reconcile(turns: [host("h1"), mine("y1", "Yes")])
        XCTAssertEqual(ids(s), [second], "one turn answers the older message only")

        s.actions.reconcile(turns: [host("h1"), mine("y1", "Yes"), mine("y2", "Yes")])
        XCTAssertEqual(ids(s), [])
        XCTAssertNotEqual(first, second)
    }

    func testAnOldTurnAlreadyPairedWithAFinishedMessageCannotAnswerALaterMessage() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        _ = try await sendAndDeliver(s, "Yes")
        s.actions.reconcile(turns: [host("h1"), mine("y1", "Yes")])
        XCTAssertEqual(ids(s), [])

        let later = try await sendAndDeliver(s, "Yes")
        s.actions.reconcile(turns: [host("h1"), mine("y1", "Yes")])
        XCTAssertEqual(ids(s), [later], "y1 already belongs to the first message")

        s.actions.reconcile(turns: [host("h1"), mine("y1", "Yes"), mine("y2", "Yes")])
        XCTAssertEqual(ids(s), [])
    }

    func testAMergedTurnAnswersEachOfItsPartsAndNothingElse() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        _ = try await sendAndDeliver(s, "Run the tests")
        _ = try await sendAndDeliver(s, "Then commit")
        let other = try await sendAndDeliver(s, "Unrelated")

        s.actions.reconcile(turns: [host("h1"), merged("m1", ["Run the tests", "Then commit"])])

        XCTAssertEqual(ids(s), [other], "both parts consumed, the third message is not part of the turn")
    }

    // MARK: - Never matched

    func testATurnFromAnotherDeviceNameNeverMatchesAndTheMessageGoesWhenTheWindowMovesPast() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let id = try await sendAndDeliver(s, "Sent before the rename")

        s.actions.reconcile(turns: [host("h1"), mine("t2", "Sent before the rename", device: "Old iPhone")])
        XCTAssertEqual(ids(s), [id], "a turn from another device is not this message's turn")

        s.actions.reconcile(turns: [host("x1"), host("x2")])
        XCTAssertEqual(ids(s), [], "the window moved past it")
    }

    func testAMessageWhoseTurnNeverShowsStaysUntilThreeNewTurnsArriveThenGoes() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1"), host("h2")])
        let id = try await sendAndDeliver(s, "Lost in the window")

        s.actions.reconcile(turns: [host("h1"), host("h2"), host("h3")])
        XCTAssertEqual(ids(s), [id])
        s.actions.reconcile(turns: [host("h1"), host("h2"), host("h3"), host("h4")])
        XCTAssertEqual(ids(s), [id])
        s.actions.reconcile(turns: [host("h1"), host("h2"), host("h3"), host("h4"), host("h5")])
        XCTAssertEqual(ids(s), [], "three turns started after delivery and none was this message")
    }

    func testTurnsTypedOnTheHostWithTheSameTextDoNotMatch() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let id = try await sendAndDeliver(s, "Same words")

        s.actions.reconcile(turns: [host("h1"), host("h2", "Same words")])

        XCTAssertEqual(ids(s), [id])
    }

    // MARK: - Messages that are not delivered

    func testSendingQueuedAndNotSentMessagesAreNeverPruned() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let sending = try await sendOne(s, "still sending")
        let queued = try await sendOne(s, "queued one")
        feed(s, queued, .queued)
        let refused = try await sendOne(s, "refused one")
        feed(s, refused, .refused, reason: .hostUnreachable)

        s.actions.reconcile(turns: [host("h1"), mine("t1", "still sending"), mine("t2", "queued one"),
                                    mine("t3", "refused one")])
        s.actions.reconcile(turns: [host("n1"), host("n2"), host("n3"), host("n4")])
        s.actions.reconcile(turns: [])

        XCTAssertEqual(ids(s), [sending, queued, refused])
        XCTAssertEqual(try XCTUnwrap(s.actions.messages.first { $0.id == sending }).state, .sending)
        XCTAssertEqual(try XCTUnwrap(s.actions.messages.first { $0.id == queued }).state, .queued)
        guard case .notSent = try XCTUnwrap(s.actions.messages.first { $0.id == refused }).state else {
            return XCTFail("the refused message must stay Not sent")
        }
    }

    // MARK: - Silence and persistence

    func testPruningADeliveredMessageFiresNoHaptic() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        _ = try await sendAndDeliver(s, "Quiet please")
        let before = ChatFeedback.Snapshot(messages: s.actions.messages, stop: nil, answers: [:])

        s.actions.reconcile(turns: [host("h1"), mine("t2", "Quiet please")])

        let after = ChatFeedback.Snapshot(messages: s.actions.messages, stop: nil, answers: [:])
        XCTAssertTrue(s.actions.messages.isEmpty)
        XCTAssertNil(ChatFeedback.event(from: before, to: after))
    }

    func testAFreshSessionStartsWithNoMessagesBecauseNothingIsPersisted() async throws {
        let s = await makeSetup()
        _ = try await sendAndDeliver(s, "Gone with the session")
        XCTAssertFalse(s.actions.messages.isEmpty)

        let fresh = await s.rig.makeActions()

        XCTAssertTrue(fresh.messages.isEmpty)
    }
}
