// NostromoKit — DeliveredPicturePairingTests.swift
//
// A message with pictures that the host delivered must leave the phone's list once its own turn is in
// the host transcript, exactly as a plain message does. The daemon trims the text of a message that
// has pictures, so the turn's text can differ from what was typed (a trailing newline, a leading
// space), and the turn says how many pictures it carried. What these guard:
//   * the repro: text plus a picture, typed with trailing whitespace -> finished when its turn
//     arrives, and drawn once (not twice) while the turn is on screen;
//   * pictures only ("(image attached)"), and text plus the screenshot source line, finish too;
//   * two messages with the same text, one with a picture and one without, each pair with their own
//     turn by picture count; a lone plain turn never finishes the picture message;
//   * a merged turn answers a picture message that is one of its parts;
//   * a "may have reached" picture message finishes when its turn appears and is left alone otherwise;
//   * plain text messages still match exactly, and sending/queued/not-sent ones are never touched,
//     and finishing one is silent.

import XCTest
@testable import NostromoKit

@MainActor
final class DeliveredPicturePairingTests: XCTestCase {

    private static let gate = ImageLimitsWire(maxImages: 3, maxImageBytes: 1_048_576, maxTotalBytes: 1_572_864,
                                              maxEdgePx: 2048)
    private static let capable: Set<String> = ["act", "device_act_images_v1"]
    private let me = "Ada's iPhone"

    private struct Setup {
        let rig: ActRig
        let actions: HostedChatActions
    }

    private func makeSetup() async -> Setup {
        let rig = ActRig(features: Self.capable, deviceName: me)
        rig.putAtAct(hostsAccepted: ["studio"])
        let actions = await rig.makeActions()
        actions.update(imageLimits: Self.gate)
        return Setup(rig: rig, actions: actions)
    }

    private func pasted(_ fill: UInt8 = 1) -> PreparedImage {
        ImageFixtures.prepared(bytes: 2_000, fill: fill, source: .pasted)
    }

    private func screen(_ fill: UInt8 = 1) -> PreparedImage {
        ImageFixtures.prepared(bytes: 2_000, fill: fill, source: .appScreen)
            .withShownHosts([.satellite("kobe")])
    }

    /// Attaches `pictures`, sends `text`, returns the message id (state: sending).
    private func send(_ s: Setup, _ text: String, pictures: [PreparedImage] = []) async throws -> String {
        for picture in pictures { XCTAssertEqual(s.actions.attach(picture), .attached) }
        let before = s.actions.messages.count
        XCTAssertEqual(s.actions.send(text: text), .started)
        await actEventually("the message appears") { s.actions.messages.count == before + 1 }
        return try XCTUnwrap(s.actions.messages.last?.id)
    }

    private func feed(_ s: Setup, _ id: String, _ state: ActResultState, reason: ActRefusalReason? = nil) {
        s.actions.handle(actResultFrame(id, state, reason: reason))
    }

    private func sendAndDeliver(_ s: Setup, _ text: String, pictures: [PreparedImage] = []) async throws -> String {
        let id = try await send(s, text, pictures: pictures)
        feed(s, id, .delivered)
        return id
    }

    private func message(_ s: Setup, _ id: String) throws -> OutgoingMessage {
        try XCTUnwrap(s.actions.messages.first { $0.id == id }, "no message \(id)")
    }

    private func ids(_ s: Setup) -> [String] { s.actions.messages.map(\.id) }

    private func turn(_ id: String, _ input: String, pictures: Int = 0, parts: [String] = [],
                      device: String? = nil) -> DaemonTurn {
        DaemonTurn(id: id, userInput: input, timestamp: nil, blocks: [], isComplete: true, userParts: parts,
                   sentFrom: SentFrom(deviceName: device ?? me, deviceKind: .iphone), imageCount: pictures)
    }

    private func host(_ id: String) -> DaemonTurn {
        DaemonTurn(id: id, userInput: "typed on the host", timestamp: nil, blocks: [], isComplete: true)
    }

    private func trimmed(_ text: String) -> String { text.trimmingCharacters(in: .whitespacesAndNewlines) }

    // MARK: - The repro

    func testAPictureMessageTypedWithTrailingWhitespaceIsFinishedWhenItsTrimmedTurnArrives() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let id = try await sendAndDeliver(s, "Look at this\n ", pictures: [pasted()])
        let sent = try message(s, id)
        XCTAssertNotEqual(sent.text, trimmed(sent.text), "the premise: what was typed differs from what the daemon stores")
        XCTAssertEqual(sent.images.count, 1)
        XCTAssertEqual(ids(s), [id], "delivered, turn not seen yet: still shown")

        s.actions.reconcile(turns: [host("h1"), turn("t2", trimmed(sent.text), pictures: 1)])

        XCTAssertEqual(ids(s), [], "its turn is in the window: the pending row is gone")
        s.actions.reconcile(turns: [host("h1")])
        XCTAssertEqual(ids(s), [], "and it does not come back")
    }

    func testAPictureMessageWithLeadingWhitespaceAlsoPairs() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        _ = try await sendAndDeliver(s, "\n  Look at this", pictures: [pasted()])

        s.actions.reconcile(turns: [host("h1"), turn("t2", "Look at this", pictures: 1)])

        XCTAssertEqual(ids(s), [])
    }

    func testTheRowIsDrawnOnceWhileItsTurnIsOnScreen() async throws {
        let s = await makeSetup()
        let id = try await sendAndDeliver(s, "Look at this\n", pictures: [pasted()])
        let sent = try message(s, id)
        let withoutTurn = [host("h1")]
        let withTurn = [host("h1"), turn("t2", trimmed(sent.text), pictures: 1)]

        XCTAssertEqual(OutgoingRow.visible([sent], turns: withoutTurn, deviceName: me).count, 1)
        XCTAssertEqual(OutgoingRow.visible([sent], turns: withTurn, deviceName: me).count, 0,
                       "the transcript shows it now, so the pending row is not drawn as well")
    }

    func testAMessageWithTwoPicturesPairsWithTheFixtureTurnThatCarriesTwo() async throws {
        let s = await makeSetup()
        let frame = ServerMsg.decodeHosted(from: try ApprovalCardFixtures.data("server-turn-image-count.json"))
        guard case let .sessionTurnDelta(_, delta) = frame.msg, case let .turnStarted(real) = delta else {
            return XCTFail("decoded as \(frame.msg)")
        }
        XCTAssertEqual(real.imageCount, 2)
        let fromMe = turn(real.id, real.userInput, pictures: real.imageCount)
        _ = try await sendAndDeliver(s, "Compare these two\n", pictures: [pasted(1), pasted(2)])

        s.actions.reconcile(turns: [fromMe])

        XCTAssertEqual(ids(s), [])
    }

    func testAPicturesOnlyMessageIsFinishedByItsTurn() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let id = try await sendAndDeliver(s, "", pictures: [pasted()])
        XCTAssertEqual(try message(s, id).text, "(image attached)")

        s.actions.reconcile(turns: [host("h1"), turn("t2", "(image attached)", pictures: 1)])

        XCTAssertEqual(ids(s), [])
    }

    func testATextPlusPictureMessageWithTheSourceLineIsFinishedByItsTurn() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let id = try await sendAndDeliver(s, "compare", pictures: [screen()])
        let text = try message(s, id).text
        XCTAssertEqual(text, "compare\nThe screenshot shows content from kobe.")

        s.actions.reconcile(turns: [host("h1"), turn("t2", text, pictures: 1)])

        XCTAssertEqual(ids(s), [])
    }

    // MARK: - Same text, with and without a picture

    func testTwoMessagesWithTheSameTextPairWithTheirOwnTurnsByPictureCount() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let withPicture = try await sendAndDeliver(s, "Same words\n", pictures: [pasted()])
        let plain = try await sendAndDeliver(s, "Same words")

        // The plain turn arrives first: it answers the plain message, though that was sent second.
        s.actions.reconcile(turns: [host("h1"), turn("p1", "Same words", pictures: 0)])
        XCTAssertEqual(ids(s), [withPicture], "a turn with no picture is not the picture message's turn")

        s.actions.reconcile(turns: [host("h1"), turn("p1", "Same words", pictures: 0),
                                    turn("i1", "Same words", pictures: 1)])
        XCTAssertEqual(ids(s), [], "each message found its own turn")
        XCTAssertNotEqual(withPicture, plain)
    }

    func testTheOrderOfTheTurnsDoesNotChangeWhichMessageEachOneAnswers() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let plain = try await sendAndDeliver(s, "Same words")
        let withPicture = try await sendAndDeliver(s, "Same words\n", pictures: [pasted()])

        s.actions.reconcile(turns: [host("h1"), turn("i1", "Same words", pictures: 1)])
        XCTAssertEqual(ids(s), [plain], "the picture turn answers the picture message, not the older plain one")

        s.actions.reconcile(turns: [host("h1"), turn("i1", "Same words", pictures: 1),
                                    turn("p1", "Same words", pictures: 0)])
        XCTAssertEqual(ids(s), [])
        XCTAssertNotEqual(withPicture, plain)
    }

    func testATurnWithMorePicturesThanTheMessageHasIsNotItsTurn() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let id = try await sendAndDeliver(s, "Look", pictures: [pasted()])

        s.actions.reconcile(turns: [host("h1"), turn("t2", "Look", pictures: 2)])
        XCTAssertEqual(ids(s), [id])

        s.actions.reconcile(turns: [host("h1"), turn("t2", "Look", pictures: 2), turn("t3", "Look", pictures: 1)])
        XCTAssertEqual(ids(s), [])
    }

    // MARK: - Merged turns

    func testAMergedTurnWhoseSecondPartCarriedThePictureFinishesThatMessage() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        _ = try await sendAndDeliver(s, "Run the tests")
        _ = try await sendAndDeliver(s, "Then see this\n", pictures: [pasted()])

        s.actions.reconcile(turns: [host("h1"),
                                    turn("m1", "Run the tests\n\nThen see this", pictures: 1,
                                         parts: ["Run the tests", "Then see this"])])

        XCTAssertEqual(ids(s), [], "both parts consumed, the picture counted for the message that had it")
    }

    func testAMergedTurnWithNoPictureDoesNotFinishAPictureMessage() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let id = try await sendAndDeliver(s, "Then see this", pictures: [pasted()])
        _ = try await sendAndDeliver(s, "Run the tests")

        s.actions.reconcile(turns: [host("h1"),
                                    turn("m1", "Run the tests\n\nThen see this", pictures: 0,
                                         parts: ["Run the tests", "Then see this"])])

        XCTAssertEqual(ids(s), [id])
    }

    // MARK: - May have reached

    private func mayHaveReached(_ s: Setup, _ text: String, pictures: [PreparedImage]) async throws -> String {
        let id = try await send(s, text, pictures: pictures)
        feed(s, id, .lost, reason: .mayHaveReached)
        XCTAssertEqual(try message(s, id).state, .notSent(.mayHaveReached))
        return id
    }

    func testAMayHaveReachedPictureMessageIsFinishedWhenItsTurnAppears() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let id = try await mayHaveReached(s, "Did this get there\n", pictures: [pasted()])
        XCTAssertEqual(ids(s), [id])

        s.actions.reconcile(turns: [host("h1"), turn("t2", "Did this get there", pictures: 1)])

        XCTAssertEqual(ids(s), [])
    }

    func testAMayHaveReachedPictureMessageWithNoTurnIsUntouchedHoweverTheWindowMoves() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let id = try await mayHaveReached(s, "Did this get there", pictures: [pasted()])

        s.actions.reconcile(turns: [host("h1"), host("h2")])
        s.actions.reconcile(turns: [host("n1"), host("n2"), host("n3"), host("n4"), host("n5")])
        s.actions.reconcile(turns: [])

        XCTAssertEqual(ids(s), [id])
        XCTAssertEqual(try message(s, id).state, .notSent(.mayHaveReached))
    }

    // MARK: - Plain messages are unchanged

    func testAPlainMessageStillFinishesOnAnExactMatch() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        _ = try await sendAndDeliver(s, "Fix the build")

        s.actions.reconcile(turns: [host("h1"), turn("t2", "Fix the build")])

        XCTAssertEqual(ids(s), [])
    }

    func testSendingQueuedAndRefusedMessagesAreNeverFinishedByAMatchingTurn() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        let sending = try await send(s, "still sending", pictures: [pasted(1)])
        let queued = try await send(s, "queued one", pictures: [pasted(2)])
        feed(s, queued, .queued)
        let refused = try await send(s, "refused one")
        feed(s, refused, .refused, reason: .hostUnreachable)

        s.actions.reconcile(turns: [host("h1"), turn("t1", "still sending", pictures: 1),
                                    turn("t2", "queued one", pictures: 1), turn("t3", "refused one")])

        XCTAssertEqual(ids(s), [sending, queued, refused])
        XCTAssertEqual(try message(s, sending).state, .sending)
        XCTAssertEqual(try message(s, queued).state, .queued)
        guard case .notSent = try message(s, refused).state else { return XCTFail("must stay Not sent") }
    }

    func testFinishingAPictureMessageFiresNoHaptic() async throws {
        let s = await makeSetup()
        s.actions.reconcile(turns: [host("h1")])
        _ = try await sendAndDeliver(s, "Quiet please\n", pictures: [pasted()])
        let before = ChatFeedback.Snapshot(messages: s.actions.messages, stop: nil, answers: [:])

        s.actions.reconcile(turns: [host("h1"), turn("t2", "Quiet please", pictures: 1)])

        let after = ChatFeedback.Snapshot(messages: s.actions.messages, stop: nil, answers: [:])
        XCTAssertTrue(s.actions.messages.isEmpty)
        XCTAssertNil(ChatFeedback.event(from: before, to: after))
    }
}
