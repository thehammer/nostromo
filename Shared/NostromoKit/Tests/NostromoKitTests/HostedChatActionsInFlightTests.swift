// NostromoKit — HostedChatActionsInFlightTests.swift
//
// One in-flight send per chat box and one in-flight answer per question card (Perri's probe: with the
// phone locked and the Face ID prompt held open, two taps on Send made 1 prompt, 2 messages and 2
// signed frames with different action ids; unlocked back-to-back taps did the same; two option taps on
// one question card signed two answers). What these guard:
//   * a second `send` while one is in flight is `.busy`: it mints nothing, signs nothing, transmits
//     nothing and leaves the draft alone; the one send that was started makes exactly one message and
//     one frame; the flag (`sendInFlight`) and `isUnlocking` follow the prompt;
//   * in flight ends when the action ends, whichever way: it ran, or it was dropped (authentication
//     failed, the app went to the background, the session was locked, 110 s passed, the grant went,
//     signing failed); after that a new send is accepted;
//   * `send`'s order: unavailable, then invalid, then busy;
//   * an answer: one per question key, in flight from `.started` until its action ended, and while its
//     progress is `.sending`; another question is independent; the card ends up showing the result of
//     the answer that was sent; after a failure the same question can be answered again;
//   * `canRetry` says whether `retry(id:)` would transmit or restore the text.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class HostedChatActionsInFlightTests: XCTestCase {

    private let text = "Run the tests again, please."
    private let question = QuestionKey(toolUseId: "toolu_01AskDb", turnId: "t7", blockIndex: 1)
    private let otherQuestion = QuestionKey(toolUseId: "toolu_02", turnId: "t8", blockIndex: 0)
    private let sqlite = QuestionOption(index: 1, label: "SQLite")
    private let postgres = QuestionOption(index: 0, label: "Postgres")

    private struct Setup {
        let rig: ActRig
        let actions: HostedChatActions
    }

    private func makeSetup(hostsAccepted: [String]? = ["studio"], hasCredential: Bool = true) async -> Setup {
        let rig = ActRig(hasCredential: hasCredential)
        if let hostsAccepted { rig.putAtAct(hostsAccepted: hostsAccepted) }
        return Setup(rig: rig, actions: await rig.makeActions())
    }

    /// Holds the Face ID prompt open, taps Send once and waits until the prompt is up.
    private func sendHeld(_ setup: Setup, _ body: String? = nil) async {
        setup.rig.authenticator.mode = .suspend
        XCTAssertEqual(setup.actions.send(text: body ?? text), .started)
        await actEventually("the prompt is up") { setup.rig.authenticator.pendingCount == 1 }
    }

    private func answerHeld(_ setup: Setup, _ key: QuestionKey, _ option: QuestionOption) async {
        setup.rig.authenticator.mode = .suspend
        XCTAssertEqual(setup.actions.answer(question: key, option: option), .started)
        await actEventually("the prompt is up") { setup.rig.authenticator.pendingCount == 1 }
    }

    private func sendOne(_ setup: Setup, _ body: String? = nil) async throws -> String {
        let sent = body ?? text
        XCTAssertEqual(setup.actions.send(text: sent), .started)
        await actEventually("the message appears") { setup.actions.messages.contains { $0.text == sent } }
        return try XCTUnwrap(setup.actions.messages.last { $0.text == sent }?.id)
    }

    private func feed(_ setup: Setup, _ id: String, _ state: ActResultState, reason: ActRefusalReason? = nil,
                      by: String? = nil, choice: String? = nil) {
        setup.actions.handle(actResultFrame(id, state, reason: reason, by: by, choice: choice))
    }

    private func sendFrames(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_send") }
    private func answerFrames(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_answer") }

    private func actionId(of frame: [String: Any]) throws -> String {
        let proof = try XCTUnwrap(frame["proof"] as? [String: Any])
        return try XCTUnwrap(proof["action_id"] as? String)
    }

    // MARK: - The probe: Send while the prompt is open

    func testTwoTapsOnSendWhileTheFaceIDPromptIsOpenMakeOneMessageAndOneSignedFrame() async throws {
        let setup = await makeSetup()
        setup.actions.draft = text

        await sendHeld(setup)
        XCTAssertTrue(setup.actions.sendInFlight, "a send is under way")
        XCTAssertTrue(setup.actions.isUnlocking, "the prompt is up")

        XCTAssertEqual(setup.actions.send(text: text), .busy, "the same text again")
        XCTAssertEqual(setup.actions.send(text: "something else entirely"), .busy, "other text too")
        XCTAssertEqual(setup.actions.draft, text, "a busy tap changes no draft")

        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the message appears") { !setup.actions.messages.isEmpty }
        await actEventually("the send is no longer in flight") { !setup.actions.sendInFlight }
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "one prompt")
        XCTAssertEqual(setup.actions.messages.count, 1, "one message")
        XCTAssertEqual(setup.actions.messages[0].text, text)
        XCTAssertEqual(setup.rig.transport.sentTypes, ["device_act_send"], "one frame, nothing else")
        let frame = try XCTUnwrap(sendFrames(setup).first)
        XCTAssertEqual(try actionId(of: frame), setup.actions.messages[0].id, "one action id")
        XCTAssertEqual(setup.actions.draft, "", "the box is cleared once")
        XCTAssertFalse(setup.actions.isUnlocking)
        XCTAssertTrue(setup.rig.session.isUnlocked, "the session is open")
    }

    func testABusyTapNeverQueuesItsTextBehindTheSendInFlight() async throws {
        let setup = await makeSetup()
        await sendHeld(setup, "first text")
        XCTAssertEqual(setup.actions.send(text: "second text"), .busy)

        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the message appears") { !setup.actions.messages.isEmpty }
        await actSettle()

        XCTAssertEqual(setup.actions.messages.map(\.text), ["first text"], "the busy text was never queued")
        XCTAssertEqual(sendFrames(setup).compactMap { $0["text"] as? String }, ["first text"])
    }

    func testTwoTapsOnSendInTheSameTurnOfTheRunLoopWhileUnlockedMakeOneFrame() async throws {
        let setup = await makeSetup()
        await setup.rig.unlock()
        setup.actions.draft = text

        XCTAssertEqual(setup.actions.send(text: text), .started)
        XCTAssertEqual(setup.actions.send(text: text), .busy, "the first has not signed yet")

        await actEventually("the message appears") { !setup.actions.messages.isEmpty }
        await actSettle()
        XCTAssertEqual(sendFrames(setup).count, 1, "one frame")
        XCTAssertEqual(setup.actions.messages.count, 1)
        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "no second prompt")
    }

    func testOnceTheFirstSendHasGoneANewSendIsAcceptedEvenWhileTheFirstIsStillSending() async throws {
        let setup = await makeSetup()
        let first = try await sendOne(setup, "first")
        await actEventually("the send is no longer in flight") { !setup.actions.sendInFlight }
        XCTAssertEqual(setup.actions.messages.first { $0.id == first }?.state, .sending, "no answer yet")

        XCTAssertEqual(setup.actions.send(text: "second"), .started)

        await actEventually("the second goes") { self.sendFrames(setup).count == 2 }
        XCTAssertEqual(setup.actions.messages.map(\.text), ["first", "second"])
    }

    func testSendInFlightAndUnlockingFollowTheSession() async throws {
        let setup = await makeSetup()
        XCTAssertFalse(setup.actions.sendInFlight)
        XCTAssertFalse(setup.actions.isUnlocking)

        setup.rig.authenticator.mode = .suspend
        setup.actions.send(text: text)

        XCTAssertTrue(setup.actions.sendInFlight, "in flight from the tap")
        await actEventually("the prompt is up") { setup.rig.authenticator.pendingCount == 1 }
        XCTAssertTrue(setup.actions.isUnlocking)

        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the send ends") { !setup.actions.sendInFlight }
        XCTAssertFalse(setup.actions.isUnlocking)
    }

    func testIsUnlockingIsTheSessionsUnlockingStateAndAViewIsToldWhenItChanges() async throws {
        let setup = await makeSetup()
        await setup.rig.unlock()
        var told = 0
        let watch = setup.actions.objectWillChange.sink { _ in told += 1 }
        defer { withExtendedLifetime(watch) {} }
        XCTAssertFalse(setup.actions.isUnlocking)

        setup.rig.session.lock()           // unlocked -> locked
        await actPump()
        XCTAssertGreaterThan(told, 0, "the session's state changed, so the view must refresh")
        XCTAssertFalse(setup.actions.isUnlocking)

        setup.rig.authenticator.mode = .suspend
        let before = told
        setup.rig.session.perform { _ in }   // locked -> unlocking, with no send involved
        await actPump()
        XCTAssertTrue(setup.actions.isUnlocking)
        XCTAssertGreaterThan(told, before, "unlocking began: told again")

        setup.rig.authenticator.resumePending(with: nil)
        await actEventually("the session falls back to locked") { setup.rig.session.state == .locked }
        XCTAssertFalse(setup.actions.isUnlocking)
    }

    // MARK: - A send that is dropped is no longer in flight

    func testASendWhoseAuthenticationFailsIsNoLongerInFlightAndALaterSendWorks() async throws {
        let setup = await makeSetup()
        setup.rig.authenticator.mode = .fail
        setup.actions.draft = text

        XCTAssertEqual(setup.actions.send(text: text), .started)
        XCTAssertTrue(setup.actions.sendInFlight)

        await actEventually("the prompt failed and the send ended") {
            setup.rig.authenticator.callCount == 1 && !setup.actions.sendInFlight
        }
        XCTAssertEqual(setup.actions.draft, text, "the text stays in the box")
        XCTAssertTrue(setup.actions.messages.isEmpty)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)

        setup.rig.authenticator.mode = .succeed
        XCTAssertEqual(setup.actions.send(text: text), .started)
        await actEventually("the message goes") { self.sendFrames(setup).count == 1 }
        XCTAssertEqual(setup.rig.authenticator.callCount, 2)
    }

    func testASendDroppedByTheAppGoingToTheBackgroundWhileThePromptIsHeldIsNoLongerInFlight() async throws {
        let setup = await makeSetup()
        setup.actions.draft = text
        await sendHeld(setup)
        XCTAssertEqual(setup.actions.send(text: text), .busy)

        setup.rig.session.scenePhaseChanged(to: .background)
        await actEventually("the dropped send ends") { !setup.actions.sendInFlight }
        XCTAssertFalse(setup.actions.isUnlocking)
        setup.rig.authenticator.resumePending(with: SpyContext())   // the prompt returns late
        await actSettle()
        XCTAssertTrue(setup.actions.messages.isEmpty)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty, "nothing was signed or sent")
        XCTAssertEqual(setup.actions.draft, text)

        setup.rig.session.scenePhaseChanged(to: .active)
        setup.rig.authenticator.mode = .succeed
        XCTAssertEqual(setup.actions.send(text: text), .started, "a new send is accepted")
        await actEventually("the message goes") { self.sendFrames(setup).count == 1 }
        XCTAssertEqual(setup.actions.messages.count, 1)
    }

    func testASendDroppedBecauseTheSessionWasLockedWhileThePromptIsHeldIsNoLongerInFlight() async throws {
        let setup = await makeSetup()
        setup.actions.draft = text
        await sendHeld(setup)
        XCTAssertEqual(setup.actions.send(text: text), .busy)

        setup.rig.session.lock()
        await actEventually("the dropped send ends") { !setup.actions.sendInFlight }
        setup.rig.authenticator.resumePending(with: SpyContext())
        await actSettle()
        XCTAssertTrue(setup.actions.messages.isEmpty)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
        XCTAssertEqual(setup.actions.draft, text)

        setup.rig.authenticator.mode = .succeed
        XCTAssertEqual(setup.actions.send(text: text), .started)
        await actEventually("the message goes") { self.sendFrames(setup).count == 1 }
    }

    func testASendWhosePromptOutlastsOneHundredAndTenSecondsIsDroppedAndNoLongerInFlight() async throws {
        let setup = await makeSetup()
        setup.actions.draft = text
        await sendHeld(setup)

        setup.rig.time.advance(seconds: 111)
        setup.rig.authenticator.resumePending(with: SpyContext())

        await actEventually("the send ends") { !setup.actions.sendInFlight }
        await actSettle()
        XCTAssertTrue(setup.actions.messages.isEmpty, "too late: no message")
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
        XCTAssertEqual(setup.actions.draft, text)
        XCTAssertEqual(setup.actions.send(text: text), .started, "a new send is accepted")
        await actEventually("the message goes") { self.sendFrames(setup).count == 1 }
    }

    func testASendWhoseGrantWentWhileThePromptWasUpIsDroppedAndNoLongerInFlight() async throws {
        let setup = await makeSetup()
        setup.actions.draft = text
        await sendHeld(setup)
        setup.rig.feedState(tier: .act, keyId: setup.rig.keyId, hostsAccepted: [])   // studio no longer accepts
        XCTAssertEqual(setup.actions.canSend, .notAccepted(host: "studio"))

        setup.rig.authenticator.resumePending(with: SpyContext())

        await actEventually("the send ends") { !setup.actions.sendInFlight }
        await actSettle()
        XCTAssertTrue(setup.actions.messages.isEmpty)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)

        setup.rig.putAtAct()
        XCTAssertEqual(setup.actions.send(text: text), .started, "accepted again once the grant is back")
        await actEventually("the message goes") { self.sendFrames(setup).count == 1 }
    }

    func testASendThatCannotBeSignedIsNoLongerInFlight() async throws {
        let setup = await makeSetup(hasCredential: false)   // no device id: signing throws
        setup.actions.draft = text

        XCTAssertEqual(setup.actions.send(text: text), .started)
        XCTAssertTrue(setup.actions.sendInFlight)

        await actEventually("the send ends") { !setup.actions.sendInFlight }
        XCTAssertTrue(setup.actions.messages.isEmpty)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
        XCTAssertEqual(setup.actions.send(text: text), .started, "and the box is not stuck busy")
    }

    // MARK: - send's order: unavailable, invalid, busy

    func testUnavailableBeatsBusy() async throws {
        let setup = await makeSetup()
        await sendHeld(setup)
        setup.actions.update(chatCurrent: false, gateOpen: true)

        XCTAssertEqual(setup.actions.send(text: text), .unavailable(.notCurrent))

        setup.actions.update(chatCurrent: true, gateOpen: true)
        setup.rig.authenticator.resumePending(with: nil)
        await actEventually("the send ends") { !setup.actions.sendInFlight }
    }

    func testInvalidBeatsBusy() async throws {
        let setup = await makeSetup()
        await sendHeld(setup)

        XCTAssertEqual(setup.actions.send(text: "   "), .invalid(.empty))
        XCTAssertEqual(setup.actions.send(text: "/help"), .invalid(.slashCommand))
        XCTAssertEqual(setup.actions.send(text: String(repeating: "a", count: 8_001)), .invalid(.tooLong))
        XCTAssertEqual(setup.actions.send(text: text), .busy, "valid text is busy")

        setup.rig.authenticator.resumePending(with: nil)
        await actEventually("the send ends") { !setup.actions.sendInFlight }
    }

    func testARejectedSendIsNeverInFlightAndDoesNotBlockTheNext() async throws {
        let setup = await makeSetup(hostsAccepted: [])

        XCTAssertEqual(setup.actions.send(text: text), .unavailable(.notAccepted(host: "studio")))
        XCTAssertFalse(setup.actions.sendInFlight, "an unavailable send is not in flight")
        setup.rig.putAtAct()
        XCTAssertEqual(setup.actions.send(text: "  "), .invalid(.empty))
        XCTAssertFalse(setup.actions.sendInFlight, "an invalid send is not in flight")
        XCTAssertEqual(setup.actions.send(text: text), .started, "and neither blocked the next one")
        await actEventually("the message goes") { self.sendFrames(setup).count == 1 }
    }

    // MARK: - The probe: answers

    func testTwoOptionTapsOnOneQuestionWhileThePromptIsOpenSignOneAnswerTheFirstOne() async throws {
        let setup = await makeSetup()

        await answerHeld(setup, question, sqlite)
        XCTAssertTrue(setup.actions.answerInFlight(question))
        XCTAssertEqual(setup.actions.answer(question: question, option: postgres), .busy)
        XCTAssertEqual(setup.actions.answer(question: question, option: sqlite), .busy, "even the same option")

        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the answer goes out") { setup.actions.answerProgress[self.question] != nil }
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "one prompt")
        XCTAssertEqual(setup.rig.transport.sentTypes, ["device_act_answer"], "one frame, nothing else")
        let frame = try XCTUnwrap(answerFrames(setup).first)
        XCTAssertEqual(frame["option_label"] as? String, "SQLite", "the option tapped first")
        XCTAssertEqual(frame["option_index"] as? Int, 1)
        XCTAssertEqual(setup.actions.answerProgress.count, 1)
        XCTAssertEqual(setup.actions.answerProgress[question],
                       ControlProgress(actionId: try actionId(of: frame), state: .sending))
    }

    func testTwoOptionTapsInTheSameTurnOfTheRunLoopWhileUnlockedSignOneAnswer() async throws {
        let setup = await makeSetup()
        await setup.rig.unlock()

        XCTAssertEqual(setup.actions.answer(question: question, option: sqlite), .started)
        XCTAssertEqual(setup.actions.answer(question: question, option: postgres), .busy)

        await actEventually("the answer goes out") { setup.actions.answerProgress[self.question] != nil }
        await actSettle()
        XCTAssertEqual(answerFrames(setup).count, 1)
        XCTAssertEqual(answerFrames(setup).first?["option_label"] as? String, "SQLite")
        XCTAssertEqual(setup.rig.authenticator.callCount, 1)
    }

    func testAnAnswerWhoseActionHasEndedIsStillBusyWhileItsProgressIsSending() async throws {
        let setup = await makeSetup()
        setup.actions.answer(question: question, option: sqlite)
        await actEventually("the answer goes out") { setup.actions.answerProgress[self.question] != nil }
        await actSettle()
        XCTAssertEqual(setup.actions.answerProgress[question]?.state, .sending)

        XCTAssertTrue(setup.actions.answerInFlight(question))
        XCTAssertEqual(setup.actions.answer(question: question, option: postgres), .busy)

        await actSettle()
        XCTAssertEqual(answerFrames(setup).count, 1, "nothing more was signed")
    }

    func testAnotherQuestionIsNotBlocked() async throws {
        let setup = await makeSetup()
        await answerHeld(setup, question, sqlite)

        XCTAssertFalse(setup.actions.answerInFlight(otherQuestion))
        XCTAssertEqual(setup.actions.answer(question: otherQuestion, option: postgres), .started)
        XCTAssertTrue(setup.actions.answerInFlight(otherQuestion))

        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("both answers go out") { self.answerFrames(setup).count == 2 }
        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "one prompt for both")
        XCTAssertEqual(Set(answerFrames(setup).compactMap { $0["option_label"] as? String }), ["SQLite", "Postgres"])
        XCTAssertNotNil(setup.actions.answerProgress[question])
        XCTAssertNotNil(setup.actions.answerProgress[otherQuestion])
    }

    func testTheCardShowsTheResultOfTheAnswerThatWasSent() async throws {
        let results: [(state: ActResultState, by: String, choice: String, expected: ControlState)] = [
            (.answeredElsewhere, "studio", "Postgres", .answeredElsewhere(by: "studio", choice: "Postgres")),
            (.answered, "Ada's iPhone", "SQLite", .answered(by: "Ada's iPhone", choice: "SQLite")),
        ]
        for item in results {
            let setup = await makeSetup()
            await answerHeld(setup, question, sqlite)
            XCTAssertEqual(setup.actions.answer(question: question, option: postgres), .busy)
            setup.rig.authenticator.resumePending(with: SpyContext())
            await actEventually("the answer goes out") { setup.actions.answerProgress[self.question] != nil }
            let id = try XCTUnwrap(setup.actions.answerProgress[question]?.actionId)
            XCTAssertEqual(try actionId(of: XCTUnwrap(answerFrames(setup).first)), id)

            feed(setup, id, item.state, by: item.by, choice: item.choice)

            XCTAssertEqual(setup.actions.answerProgress[question]?.state, item.expected, "\(item.state)")
            XCTAssertEqual(answerFrames(setup).count, 1, "only the one answer was ever signed")
            XCTAssertFalse(setup.actions.answerInFlight(question), "it has its result")
        }
    }

    func testAfterARefusedAnswerTheSameQuestionCanBeAnsweredAgain() async throws {
        let setup = await makeSetup()
        XCTAssertEqual(setup.actions.answer(question: question, option: sqlite), .started)
        await actEventually("the answer goes out") { setup.actions.answerProgress[self.question] != nil }
        let firstId = try XCTUnwrap(setup.actions.answerProgress[question]?.actionId)

        feed(setup, firstId, .refused, reason: .rateLimited)
        XCTAssertEqual(setup.actions.answerProgress[question]?.state, .failed(.rateLimited))
        XCTAssertFalse(setup.actions.answerInFlight(question))

        XCTAssertEqual(setup.actions.answer(question: question, option: postgres), .started)
        await actEventually("the second answer goes out") { self.answerFrames(setup).count == 2 }
        await actEventually("its progress is sending") {
            setup.actions.answerProgress[self.question]?.state == .sending
        }
        XCTAssertNotEqual(setup.actions.answerProgress[question]?.actionId, firstId, "a new action")
        XCTAssertEqual(answerFrames(setup).last?["option_label"] as? String, "Postgres")
    }

    func testALostAnswerCanBeAnsweredAgainToo() async throws {
        let setup = await makeSetup()
        setup.actions.answer(question: question, option: sqlite)
        await actEventually("the answer goes out") { setup.actions.answerProgress[self.question] != nil }
        let id = try XCTUnwrap(setup.actions.answerProgress[question]?.actionId)

        feed(setup, id, .lost)

        XCTAssertEqual(setup.actions.answerProgress[question]?.state, .failed(.couldNotDeliver))
        XCTAssertEqual(setup.actions.answer(question: question, option: sqlite), .started)
    }

    func testAnAnswerWhoseAuthenticationFailsIsNoLongerInFlightAndCanBeTappedAgain() async throws {
        let setup = await makeSetup()
        setup.rig.authenticator.mode = .fail

        XCTAssertEqual(setup.actions.answer(question: question, option: sqlite), .started)
        XCTAssertTrue(setup.actions.answerInFlight(question))

        await actEventually("the prompt failed and the answer ended") {
            setup.rig.authenticator.callCount == 1 && !setup.actions.answerInFlight(self.question)
        }
        XCTAssertNil(setup.actions.answerProgress[question])
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)

        setup.rig.authenticator.mode = .succeed
        XCTAssertEqual(setup.actions.answer(question: question, option: sqlite), .started)
        await actEventually("the answer goes out") { setup.actions.answerProgress[self.question] != nil }
    }

    func testAnAnswerThatEndsWithoutAResultTellsTheViewItIsNoLongerInFlight() async throws {
        let setup = await makeSetup(hasCredential: false)   // no device id: signing throws
        await setup.rig.unlock()
        var told = 0
        let watch = setup.actions.objectWillChange.sink { _ in told += 1 }
        defer { withExtendedLifetime(watch) {} }

        XCTAssertEqual(setup.actions.answer(question: question, option: sqlite), .started)
        XCTAssertTrue(setup.actions.answerInFlight(question))
        let atTap = told

        await actEventually("the answer ends") { !setup.actions.answerInFlight(self.question) }
        XCTAssertGreaterThan(told, atTap, "the card compares a snapshot, so it must hear the answer ended")
        XCTAssertNil(setup.actions.answerProgress[question])
    }

    func testAnAnswerDroppedBecauseTheSessionWasLockedIsNoLongerInFlight() async throws {
        let setup = await makeSetup()
        await answerHeld(setup, question, sqlite)

        setup.rig.session.lock()
        await actEventually("the dropped answer ends") { !setup.actions.answerInFlight(self.question) }
        setup.rig.authenticator.resumePending(with: SpyContext())
        await actSettle()
        XCTAssertNil(setup.actions.answerProgress[question])
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)

        setup.rig.authenticator.mode = .succeed
        XCTAssertEqual(setup.actions.answer(question: question, option: sqlite), .started)
        await actEventually("the answer goes out") { self.answerFrames(setup).count == 1 }
    }

    func testAnAnswerWhileTheBoxIsNotOkIsUnavailableAndDoesNothing() async throws {
        let setup = await makeSetup(hostsAccepted: [])

        XCTAssertEqual(setup.actions.answer(question: question, option: sqlite),
                       .unavailable(.notAccepted(host: "studio")))

        await actSettle()
        XCTAssertFalse(setup.actions.answerInFlight(question))
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        XCTAssertTrue(setup.actions.answerProgress.isEmpty)
        XCTAssertTrue(setup.rig.transport.sent.isEmpty)
    }

    func testUnavailableBeatsBusyForAnAnswer() async throws {
        let setup = await makeSetup()
        await answerHeld(setup, question, sqlite)
        setup.actions.update(chatCurrent: false, gateOpen: true)

        XCTAssertEqual(setup.actions.answer(question: question, option: postgres), .unavailable(.notCurrent))

        setup.actions.update(chatCurrent: true, gateOpen: true)
        setup.rig.authenticator.resumePending(with: nil)
        await actEventually("the answer ends") { !setup.actions.answerInFlight(self.question) }
    }

    // MARK: - canRetry

    /// Sends one message and has the host say it is not sent for `reason` (a `.lost` with
    /// `.mayHaveReached` for that one).
    private func notSent(_ setup: Setup, refusal: ActRefusalReason) async throws -> OutgoingMessage {
        let id = try await sendOne(setup)
        if refusal == .mayHaveReached {
            feed(setup, id, .lost, reason: .mayHaveReached)
        } else {
            feed(setup, id, .refused, reason: refusal)
        }
        return try XCTUnwrap(setup.actions.messages.first { $0.id == id })
    }

    func testAMayHaveReachedMessageCanBeRetriedWithinOneHundredAndTenSecondsOfTheTap() async throws {
        let setup = await makeSetup()
        let message = try await notSent(setup, refusal: .mayHaveReached)
        XCTAssertEqual(message.state, .notSent(.mayHaveReached))
        setup.rig.time.advance(milliseconds: 109_000)

        XCTAssertTrue(setup.actions.canRetry(message))

        setup.actions.retry(id: message.id)
        await actEventually("the same envelope goes again") { self.sendFrames(setup).count == 2 }
    }

    func testAMayHaveReachedMessageCannotBeRetriedOnceOneHundredAndTenSecondsHavePassed() async throws {
        let setup = await makeSetup()
        let message = try await notSent(setup, refusal: .mayHaveReached)
        setup.rig.time.advance(seconds: 111)

        XCTAssertFalse(setup.actions.canRetry(message), "Retry would do nothing, so it is not offered")

        setup.actions.retry(id: message.id)
        await actSettle()
        XCTAssertEqual(sendFrames(setup).count, 1, "and indeed nothing is transmitted")
        XCTAssertEqual(setup.actions.draft, "", "and the text is not put back in the box")
    }

    func testEveryOtherNotSentReasonCanBeRetriedWithinTheWindowAndAfterIt() async throws {
        let refusals: [ActRefusalReason] = [.rateLimited, .badProof, .focusClosed, .expired, .clockSkew,
                                            .egressMetadata, .stoppedOnHost, .slashCommand, .hostUnreachable]
        for refusal in refusals {
            let within = await makeSetup()
            let early = try await notSent(within, refusal: refusal)
            XCTAssertTrue(within.actions.canRetry(early), "\(refusal) within 110 s")

            let after = await makeSetup()
            let late = try await notSent(after, refusal: refusal)
            after.rig.time.advance(seconds: 111)
            XCTAssertTrue(after.actions.canRetry(late), "\(refusal) after 110 s: the text comes back")
        }
    }

    func testRetryingAfterOneHundredAndTenSecondsPutsTheTextBackWhenCanRetryIsTrue() async throws {
        let setup = await makeSetup()
        let message = try await notSent(setup, refusal: .rateLimited)
        setup.rig.time.advance(seconds: 111)
        setup.actions.draft = ""
        XCTAssertTrue(setup.actions.canRetry(message))

        setup.actions.retry(id: message.id)

        XCTAssertEqual(setup.actions.draft, text)
        XCTAssertEqual(sendFrames(setup).count, 1, "nothing was transmitted")
    }

    func testNoMessageThatIsNotNotSentCanBeRetried() async throws {
        let states: [(ActResultState, SendState)] = [(.received, .sending), (.queued, .queued),
                                                     (.delivered, .delivered), (.takenBack, .takenBack)]
        for (result, expected) in states {
            let setup = await makeSetup()
            let id = try await sendOne(setup)
            feed(setup, id, result)
            let message = try XCTUnwrap(setup.actions.messages.first { $0.id == id })
            XCTAssertEqual(message.state, expected)

            XCTAssertFalse(setup.actions.canRetry(message), "\(expected)")
        }
    }

    func testANotSentMessageCannotBeRetriedWhileTheBoxIsNotOk() async throws {
        let setup = await makeSetup()
        let message = try await notSent(setup, refusal: .rateLimited)
        XCTAssertTrue(setup.actions.canRetry(message))

        setup.rig.feedState(tier: .act, keyId: setup.rig.keyId, hostsAccepted: [])
        XCTAssertNotEqual(setup.actions.canSend, .ok)
        XCTAssertFalse(setup.actions.canRetry(message), "host no longer accepts")
        setup.actions.retry(id: message.id)
        await actSettle()
        XCTAssertEqual(sendFrames(setup).count, 1, "and Retry indeed does nothing")

        setup.rig.putAtAct()
        XCTAssertTrue(setup.actions.canRetry(message))
        setup.actions.update(chatCurrent: false, gateOpen: true)
        XCTAssertFalse(setup.actions.canRetry(message), "what is shown is not current")
        setup.actions.update(chatCurrent: true, gateOpen: false)
        XCTAssertFalse(setup.actions.canRetry(message), "the focus is closed")
    }

    func testAMayHaveReachedMessageCannotBeRetriedWhileTheBoxIsNotOkEvenWithinTheWindow() async throws {
        let setup = await makeSetup()
        let message = try await notSent(setup, refusal: .mayHaveReached)

        setup.actions.update(chatCurrent: false, gateOpen: true)

        XCTAssertFalse(setup.actions.canRetry(message))
    }
}
