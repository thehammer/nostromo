// NostromoKit — ChatFeedbackTests.swift
//
// "A haptic only for what the operator did, and only once." What these guard (`ChatFeedback`):
//   * a message of this phone's that first becomes Queued or Delivered earns .success; Queued and then
//     Delivered is ONE success (the second step earns nothing);
//   * a message that becomes Not sent earns .error; a Stop that becomes failed earns .error; an answer
//     that becomes failed earns .error;
//   * Sending, Taken back, Stopped, Not running, Answered and Answered elsewhere earn nothing;
//   * a state the snapshot was already in earns nothing (a re-render, a repeated snapshot), and a
//     message that first appears already Sending earns nothing;
//   * when several things change at once, .error wins;
//   * something ARRIVING (a new turn, a stall, a question card, an approval) can never buzz: the
//     snapshot has no field for any of them, so two snapshots built from the same inputs are equal and
//     the event between them is nil.
//
// Nothing sleeps and nothing depends on the clock beyond the instant a row was tapped at.

import XCTest
@testable import NostromoKit

@MainActor
final class ChatFeedbackTests: XCTestCase {

    private let t0 = ContinuousClock.now
    private let question = QuestionKey(toolUseId: "toolu_01AskDb", turnId: "t7", blockIndex: 1)
    private let otherQuestion = QuestionKey(toolUseId: "toolu_02", turnId: "t8", blockIndex: 0)

    /// One signed envelope to hang rows on; a row's `id` is independent of it.
    private lazy var envelope: ActEnvelope = {
        let rig = ActRig()
        return try! rig.client.signSend(host: "studio", tag: "cody-1", text: "Run the tests again.", signer: rig.ownSigner)
    }()

    private func message(_ id: String, _ state: SendState) -> OutgoingMessage {
        OutgoingMessage(id: id, text: "text of \(id)", tappedAt: t0, envelope: envelope,
                        state: state, transmitted: true, inDoubt: false)
    }

    private func snapshot(_ messages: [OutgoingMessage] = [], stop: ControlProgress? = nil,
                          answers: [QuestionKey: ControlProgress] = [:]) -> ChatFeedback.Snapshot {
        ChatFeedback.Snapshot(messages: messages, stop: stop, answers: answers)
    }

    private func progress(_ id: String, _ state: ControlState) -> ControlProgress {
        ControlProgress(actionId: id, state: state)
    }

    // MARK: - Messages: success

    func testAMessageThatIsQueuedEarnsASuccess() {
        let old = snapshot([message("m1", .sending)])
        let new = snapshot([message("m1", .queued)])

        XCTAssertEqual(ChatFeedback.event(from: old, to: new), .success)
    }

    func testAMessageThatIsDeliveredWithoutQueueingEarnsASuccess() {
        let old = snapshot([message("m1", .sending)])
        let new = snapshot([message("m1", .delivered)])

        XCTAssertEqual(ChatFeedback.event(from: old, to: new), .success)
    }

    func testQueuedThenDeliveredIsOneSuccessNotTwo() {
        let sending = snapshot([message("m1", .sending)])
        let queued = snapshot([message("m1", .queued)])
        let delivered = snapshot([message("m1", .delivered)])

        XCTAssertEqual(ChatFeedback.event(from: sending, to: queued), .success)
        XCTAssertNil(ChatFeedback.event(from: queued, to: delivered), "the second step of one acceptance is silent")
    }

    // MARK: - Messages: error

    func testAMessageThatIsNotSentEarnsAnError() {
        let old = snapshot([message("m1", .sending)])
        let new = snapshot([message("m1", .notSent(.hostUnreachable))])

        XCTAssertEqual(ChatFeedback.event(from: old, to: new), .error)
    }

    func testAMessageTakenBackByTheMacEarnsNothing() {
        let old = snapshot([message("m1", .queued)])
        let new = snapshot([message("m1", .takenBack)])

        XCTAssertNil(ChatFeedback.event(from: old, to: new))
    }

    func testAMessageStillSendingEarnsNothing() {
        let old = snapshot()
        let new = snapshot([message("m1", .sending)])

        XCTAssertNil(ChatFeedback.event(from: old, to: new), "a message that first appears already Sending is silent")
        XCTAssertNil(ChatFeedback.event(from: new, to: new))
    }

    // MARK: - Stop and answers

    func testAStopThatFailsEarnsAnError() {
        let old = snapshot(stop: progress("s1", .sending))
        let new = snapshot(stop: progress("s1", .failed(.hostUnreachable)))

        XCTAssertEqual(ChatFeedback.event(from: old, to: new), .error)
    }

    func testAStopThatEndsAnyOtherWayEarnsNothing() {
        let sending = snapshot(stop: progress("s1", .sending))

        XCTAssertNil(ChatFeedback.event(from: sending, to: snapshot(stop: progress("s1", .stopped))))
        XCTAssertNil(ChatFeedback.event(from: sending, to: snapshot(stop: progress("s1", .notRunning))))
    }

    func testAnAnswerThatFailsEarnsAnError() {
        let old = snapshot(answers: [question: progress("a1", .sending)])
        let new = snapshot(answers: [question: progress("a1", .failed(.rateLimited))])

        XCTAssertEqual(ChatFeedback.event(from: old, to: new), .error)
    }

    func testAnAnswerThatIsAnsweredOrAnsweredElsewhereEarnsNothing() {
        let sending = snapshot(answers: [question: progress("a1", .sending)])
        let answered = snapshot(answers: [question: progress("a1", .answered(by: "Ada's iPhone", choice: "SQLite"))])
        let elsewhere = snapshot(answers: [question: progress("a1", .answeredElsewhere(by: "Studio", choice: nil))])

        XCTAssertNil(ChatFeedback.event(from: sending, to: answered))
        XCTAssertNil(ChatFeedback.event(from: sending, to: elsewhere))
    }

    // MARK: - Repeats

    func testAStateTheSnapshotWasAlreadyInEarnsNothing() {
        let delivered = snapshot([message("m1", .delivered)])
        let notSent = snapshot([message("m1", .notSent(.noConnection))])
        let stopFailed = snapshot(stop: progress("s1", .failed(.noConnection)))
        let answerFailed = snapshot(answers: [question: progress("a1", .failed(.noConnection))])

        XCTAssertNil(ChatFeedback.event(from: delivered, to: delivered))
        XCTAssertNil(ChatFeedback.event(from: notSent, to: notSent))
        XCTAssertNil(ChatFeedback.event(from: stopFailed, to: stopFailed))
        XCTAssertNil(ChatFeedback.event(from: answerFailed, to: answerFailed))
    }

    func testAnOldMessageStayingDeliveredWhileAnotherIsAddedSendingEarnsNothing() {
        let old = snapshot([message("m1", .delivered)])
        let new = snapshot([message("m1", .delivered), message("m2", .sending)])

        XCTAssertNil(ChatFeedback.event(from: old, to: new))
    }

    func testASecondMessageBeingAcceptedEarnsItsOwnSuccess() {
        let old = snapshot([message("m1", .delivered), message("m2", .sending)])
        let new = snapshot([message("m1", .delivered), message("m2", .queued)])

        XCTAssertEqual(ChatFeedback.event(from: old, to: new), .success)
    }

    // MARK: - Several at once

    func testAnErrorWinsOverASuccessInTheSameChange() {
        let old = snapshot([message("m1", .sending), message("m2", .sending)])
        let new = snapshot([message("m1", .delivered), message("m2", .notSent(.hostUnreachable))])

        XCTAssertEqual(ChatFeedback.event(from: old, to: new), .error)
    }

    func testAFailedStopWinsOverADeliveredMessage() {
        let old = snapshot([message("m1", .sending)], stop: progress("s1", .sending))
        let new = snapshot([message("m1", .delivered)], stop: progress("s1", .failed(.noConnection)))

        XCTAssertEqual(ChatFeedback.event(from: old, to: new), .error)
    }

    func testAFailedAnswerAmongOthersStillEarnsAnError() {
        let old = snapshot(answers: [question: progress("a1", .sending), otherQuestion: progress("a2", .sending)])
        let new = snapshot(answers: [question: progress("a1", .answered(by: "Ada's iPhone", choice: nil)),
                                     otherQuestion: progress("a2", .failed(.expired))])

        XCTAssertEqual(ChatFeedback.event(from: old, to: new), .error)
    }

    // MARK: - Arrivals never buzz

    /// A new turn, a stall, a question card or an approval card arriving is not something this phone
    /// did. The snapshot has no turn, stall, card or approval-progress field at all, so there is nothing
    /// to carry them: the same sent messages, Stop and answers make equal snapshots whatever else is on
    /// the chat, and the event between them is nil. (If someone adds such a field, this test is where
    /// that conversation starts.)
    func testANewTurnStallOrCardChangesNoSnapshotField() {
        let messages = [message("m1", .delivered), message("m2", .queued)]
        let stop = progress("s1", .stopped)
        let answers = [question: progress("a1", .answered(by: "Ada's iPhone", choice: "SQLite"))]

        let before = snapshot(messages, stop: stop, answers: answers)
        let afterANewTurnStallAndCardAppeared = snapshot(messages, stop: stop, answers: answers)

        XCTAssertEqual(before, afterANewTurnStallAndCardAppeared)
        XCTAssertNil(ChatFeedback.event(from: before, to: afterANewTurnStallAndCardAppeared))
    }
}
