// NostromoKit — DecisionActionsTests.swift
//
// Answering a decision from this device, with the real stack and the fakes at the edges (software
// key, fake authenticator, fake transport, hand-moved clocks). What these guard:
//   * a confirmed choice (or Dismiss) asks for Face ID afresh, signs what the card DREW and sends one
//     `device_act_decide`; the signature verifies under the device's key over the decide bytes;
//   * Face ID cancelled: nothing is sent and the card stays answerable;
//   * after Face ID the decision is checked again: ended, gone, changed (a different digest) or past
//     its deadline sends nothing and says why;
//   * each result the host can send becomes a state with its own words;
//   * an answer is good for 60 s from its signature: a reconnect inside the minute sends the same
//     bytes, one after it says Expired and sends nothing.

import XCTest
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class DecisionActionsTests: XCTestCase {

    private static let requestId = "7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11"

    /// What the store holds now: the decision as it is, and how it ended, if it did.
    private final class Source {
        var card: DecisionCard?
        var ending: DecisionEndingRecord?
    }

    private struct Setup {
        let rig: ActRig
        let actions: DecisionActions
        let source: Source
    }

    private func makeCard(prompt: String = "Ship it?", deadlineMs: UInt64? = nil, host: String? = "studio",
                          youMayAnswer: Bool = true, staysOnHost: DecisionStaysOnHost? = nil) -> DecisionCard {
        DecisionCard(host: host, tag: "cody-1", requestId: Self.requestId, prompt: prompt, detail: nil,
                     choices: [DecisionChoice(id: "yes", label: "Yes", detail: nil),
                               DecisionChoice(id: "no", label: "No", detail: "stay as we are")],
                     deadlineMs: deadlineMs ?? ActRig.serverTimeMs + 600_000, youMayAnswer: youMayAnswer,
                     staysOnHost: staysOnHost)
    }

    private func makeSetup(features: Set<String> = ["act", "act_decide_v1"]) -> Setup {
        let rig = ActRig(features: features)
        rig.putAtAct(hostsAccepted: ["studio"])
        let actions = DecisionActions(transport: rig.transport, client: rig.client, store: rig.store,
                                      session: rig.session, clock: rig.clock)
        let source = Source()
        actions.cardSource = { _, _ in source.card }
        actions.endingSource = { _, _ in source.ending }
        return Setup(rig: rig, actions: actions, source: source)
    }

    private func model(_ setup: Setup, _ card: DecisionCard, confirming: DecisionSelection? = nil) -> DecisionCardModel {
        setup.source.card = card
        return DecisionCardModel(card: card, agent: "cody", deviceName: setup.rig.credential.name,
                                 canSendAnswers: setup.actions.canSendAnswers,
                                 progress: setup.actions.progress(host: card.host, requestId: card.requestId),
                                 ending: nil, confirming: confirming, nowMs: setup.actions.primaryNowMs)
            .gated(true)
    }

    private func frames(_ setup: Setup) -> [[String: Any]] { setup.rig.transport.sends("device_act_decide") }

    private func proof(_ frame: [String: Any]) throws -> (id: String, at: UInt64, sig: String) {
        let wire = try XCTUnwrap(frame["proof"] as? [String: Any])
        return (try XCTUnwrap(wire["action_id"] as? String),
                try XCTUnwrap((wire["created_at_ms"] as? NSNumber)?.uint64Value),
                try XCTUnwrap(wire["sig"] as? String))
    }

    private func progress(_ setup: Setup, _ card: DecisionCard) -> DecisionProgress? {
        setup.actions.progress(host: card.host, requestId: card.requestId)
    }

    private func waitUntilSent(_ setup: Setup, _ card: DecisionCard, file: StaticString = #filePath,
                               line: UInt = #line) async {
        await actEventually("the answer is sent", file: file, line: line) {
            if case .sent? = self.progress(setup, card) { return true }
            return false
        }
    }

    // MARK: - A confirmed answer

    func testAConfirmedChoiceIsSignedOverWhatTheCardDrewAndSentOnce() async throws {
        let setup = makeSetup()
        let card = makeCard()
        let drawn = model(setup, card, confirming: .choice("yes"))

        XCTAssertEqual(setup.actions.answer(card: drawn, choice: card.choices[0]), .started)
        await waitUntilSent(setup, card)

        let sent = frames(setup)
        XCTAssertEqual(sent.count, 1)
        let frame = try XCTUnwrap(sent.first)
        XCTAssertEqual(frame["host"] as? String, "studio")
        XCTAssertEqual(frame["tag"] as? String, "cody-1")
        XCTAssertEqual(frame["request_id"] as? String, Self.requestId)
        XCTAssertEqual(frame["card_digest"] as? String, drawn.localDigest)
        XCTAssertEqual(frame["answer"] as? [String: String], ["kind": "choice", "choice_id": "yes"])
        let proof = try proof(frame)
        let bytes = try ActProof.actionBytes(
            kind: .decide, deviceId: setup.rig.credential.deviceId, host: "studio", tag: "cody-1",
            actionId: proof.id, createdAtMs: proof.at,
            body: ActProof.decideBody(requestId: Self.requestId, cardDigest: drawn.localDigest, answer: .choice("yes")))
        XCTAssertTrue(actVerifies(signature: proof.sig, over: bytes, publicKeyX963: setup.rig.publicKeyX963))
        XCTAssertTrue(actIsLowercaseUUIDv4(proof.id))
    }

    func testDismissIsSignedAndSentTheSameWay() async throws {
        let setup = makeSetup()
        let card = makeCard()
        let drawn = model(setup, card, confirming: .dismiss)

        XCTAssertEqual(setup.actions.dismiss(card: drawn), .started)
        await waitUntilSent(setup, card)

        let frame = try XCTUnwrap(frames(setup).first)
        XCTAssertEqual(frame["answer"] as? [String: String], ["kind": "dismiss"])
        let proof = try proof(frame)
        let bytes = try ActProof.actionBytes(
            kind: .decide, deviceId: setup.rig.credential.deviceId, host: "studio", tag: "cody-1",
            actionId: proof.id, createdAtMs: proof.at,
            body: ActProof.decideBody(requestId: Self.requestId, cardDigest: drawn.localDigest, answer: .dismiss))
        XCTAssertTrue(actVerifies(signature: proof.sig, over: bytes, publicKeyX963: setup.rig.publicKeyX963))
        XCTAssertEqual(setup.rig.authenticator.callCount, 1, "Dismiss asks for Face ID too")
    }

    func testFaceIDIsAskedAfreshEveryTimeAndEachContextIsInvalidated() async throws {
        let setup = makeSetup()
        let card = makeCard()
        let drawn = model(setup, card)
        setup.actions.answer(card: drawn, choice: card.choices[0])
        await waitUntilSent(setup, card)
        setup.rig.transport.frames.send(actResultFrame(try proof(try XCTUnwrap(frames(setup).first)).id, .refused,
                                                       reason: .timedOut))
        await actEventually("the refusal lands") { self.progress(setup, card) == .refused(.timedOut) }

        // A second decision, answered from a session that is still open: Face ID is asked again.
        let other = DecisionCard(host: "studio", tag: "cody-1", requestId: "other-request", prompt: "Again?",
                                 detail: nil, choices: card.choices, deadlineMs: nil, youMayAnswer: true)
        setup.source.card = other
        let drawnOther = DecisionCardModel(card: other, agent: nil, deviceName: "x", canSendAnswers: true,
                                           progress: nil, ending: nil, confirming: nil, nowMs: 0).gated(true)
        setup.actions.answer(card: drawnOther, choice: card.choices[1])
        await actEventually("the second answer is sent") { self.frames(setup).count == 2 }

        XCTAssertEqual(setup.rig.authenticator.callCount, 2)
        XCTAssertEqual(setup.rig.authenticator.contexts.count, 2)
        XCTAssertTrue(setup.rig.authenticator.contexts.allSatisfy { $0.invalidateCount == 1 })
        XCTAssertTrue(setup.rig.authenticator.contexts[0] !== setup.rig.authenticator.contexts[1])
        XCTAssertFalse(setup.rig.session.isUnlocked, "the Act session is not what proved it")
    }

    func testTheFaceIDSheetSaysWhatIsBeingSent() async {
        let setup = makeSetup()
        let card = makeCard()
        setup.actions.answer(card: model(setup, card), choice: card.choices[0])
        await waitUntilSent(setup, card)

        XCTAssertEqual(setup.rig.authenticator.reasons.first, "Send 'Yes' to the session on studio")
    }

    // MARK: - Face ID cancelled

    func testCancellingFaceIDSendsNothingAndTheCardStaysAnswerable() async {
        let setup = makeSetup()
        setup.rig.authenticator.mode = .fail
        let card = makeCard()
        let drawn = model(setup, card, confirming: .choice("yes"))

        XCTAssertEqual(setup.actions.answer(card: drawn, choice: card.choices[0]), .started)
        await actEventually("Face ID was asked") { setup.rig.authenticator.callCount == 1 }
        await actEventually("the answer is no longer authenticating") { self.progress(setup, card) == nil }
        await actSettle()

        XCTAssertTrue(frames(setup).isEmpty)
        XCTAssertTrue(model(setup, card).isAnswerable)
        // And it can be answered again once Face ID passes.
        setup.rig.authenticator.mode = .succeed
        XCTAssertEqual(setup.actions.answer(card: model(setup, card), choice: card.choices[0]), .started)
        await waitUntilSent(setup, card)
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testASecondTapWhileFaceIDIsUpIsBusy() async {
        let setup = makeSetup()
        setup.rig.authenticator.mode = .suspend
        let card = makeCard()
        let drawn = model(setup, card)

        XCTAssertEqual(setup.actions.answer(card: drawn, choice: card.choices[0]), .started)
        await actEventually("Face ID is up") { setup.rig.authenticator.pendingCount == 1 }
        XCTAssertEqual(setup.actions.answer(card: drawn, choice: card.choices[1]), .busy)
        XCTAssertEqual(setup.actions.dismiss(card: drawn), .busy)
        setup.rig.authenticator.resumePending(with: nil)
        await actEventually("cancelled") { self.progress(setup, card) == nil }
        XCTAssertTrue(frames(setup).isEmpty)
    }

    // MARK: - Checked again after Face ID

    private func answerWithFaceIDHeld(_ setup: Setup, _ card: DecisionCard) async -> DecisionCardModel {
        setup.rig.authenticator.mode = .suspend
        let drawn = model(setup, card)
        setup.actions.answer(card: drawn, choice: card.choices[0])
        await actEventually("Face ID is up") { setup.rig.authenticator.pendingCount == 1 }
        return drawn
    }

    func testADecisionThatChangedWhileFaceIDWasUpIsNotSent() async {
        let setup = makeSetup()
        let card = makeCard()
        _ = await answerWithFaceIDHeld(setup, card)

        setup.source.card = makeCard(prompt: "Ship it, really?")
        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("the change is noticed") { self.progress(setup, card) == .refused(.requestChanged) }

        XCTAssertTrue(frames(setup).isEmpty)
        let line = DecisionCardModel(card: card, agent: nil, deviceName: "x", canSendAnswers: true,
                                     progress: progress(setup, card), ending: nil, confirming: nil, nowMs: 0).statusLine
        XCTAssertEqual(line, "This decision changed: look again")
    }

    func testADecisionThatLeftTheQueueDuringFaceIDIsNotSent() async {
        let setup = makeSetup()
        let card = makeCard()
        _ = await answerWithFaceIDHeld(setup, card)

        setup.source.card = nil
        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("it is gone") { self.progress(setup, card) == .refused(.notPending) }

        XCTAssertTrue(frames(setup).isEmpty)
    }

    func testADecisionThatEndedDuringFaceIDIsNotSentAndSaysHowItEnded() async {
        let setup = makeSetup()
        let card = makeCard()
        _ = await answerWithFaceIDHeld(setup, card)

        setup.source.ending = DecisionEndingRecord(kind: .answered(byDevice: "Sample iPad"), at: Date(timeIntervalSince1970: 0))
        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("someone else won") { self.progress(setup, card) == .answeredElsewhere(by: "Sample iPad", atMs: nil) }
        XCTAssertTrue(frames(setup).isEmpty)

        let timedOut = makeSetup()
        _ = await answerWithFaceIDHeld(timedOut, card)
        timedOut.source.ending = DecisionEndingRecord(kind: .timedOut, at: Date(timeIntervalSince1970: 0))
        timedOut.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("it timed out") { self.progress(timedOut, card) == .refused(.timedOut) }
        XCTAssertTrue(frames(timedOut).isEmpty)
    }

    func testADecisionPastItsDeadlineOnThePrimarysClockIsNotSent() async {
        let setup = makeSetup()
        let card = makeCard(deadlineMs: ActRig.serverTimeMs + 5_000)
        _ = await answerWithFaceIDHeld(setup, card)

        setup.rig.time.wallMs += 10_000
        setup.rig.time.advance(seconds: 10)
        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("it is past its deadline") { self.progress(setup, card) == .refused(.timedOut) }

        XCTAssertTrue(frames(setup).isEmpty)
    }

    func testADecisionThatStoppedBeingAnswerableDuringFaceIDIsNotSent() async {
        let setup = makeSetup()
        let card = makeCard()
        _ = await answerWithFaceIDHeld(setup, card)

        setup.source.card = makeCard(youMayAnswer: false)
        setup.rig.authenticator.resumePending(with: SpyContext())
        await actEventually("it is refused") { self.progress(setup, card) == .refused(.notAnswerable) }

        XCTAssertTrue(frames(setup).isEmpty)
    }

    // MARK: - What cannot be answered

    func testNothingIsSignedWhenTheCardIsReadOnlyOrTheChoiceWasNotOffered() async {
        let setup = makeSetup()
        for card in [makeCard(youMayAnswer: false), makeCard(staysOnHost: .tooLong), makeCard(host: nil)] {
            let drawn = model(setup, card)
            XCTAssertEqual(setup.actions.answer(card: drawn, choice: card.choices[0]), .unavailable)
            XCTAssertEqual(setup.actions.dismiss(card: drawn), .unavailable)
        }
        let open = makeCard()
        XCTAssertEqual(setup.actions.answer(card: model(setup, open), choice: DecisionChoice(id: "maybe", label: "Maybe", detail: nil)),
                       .unavailable)
        await actSettle()

        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        XCTAssertTrue(frames(setup).isEmpty)
    }

    func testAPrimaryWithoutTheDecideFeatureOrAPhoneWithoutActCannotAnswer() async {
        let old = makeSetup(features: ["act"])
        let card = makeCard()
        XCTAssertFalse(old.actions.canSendAnswers)
        XCTAssertEqual(old.actions.answer(card: model(old, card), choice: card.choices[0]), .unavailable)

        let watching = makeSetup()
        watching.rig.feedState(tier: .watch)
        XCTAssertFalse(watching.actions.canSendAnswers)
        XCTAssertEqual(watching.actions.dismiss(card: model(watching, card)), .unavailable)
        await actSettle()
        XCTAssertEqual(old.rig.authenticator.callCount + watching.rig.authenticator.callCount, 0)
    }

    // MARK: - Results

    private func sendAndGetId(_ setup: Setup, _ card: DecisionCard) async throws -> String {
        setup.actions.answer(card: model(setup, card), choice: card.choices[0])
        await waitUntilSent(setup, card)
        return try proof(try XCTUnwrap(frames(setup).first)).id
    }

    func testAnsweredBecomesAnsweredFromThisDevice() async throws {
        let setup = makeSetup()
        let card = makeCard()
        let id = try await sendAndGetId(setup, card)

        setup.rig.transport.frames.send(actResultFrame(id, .answered, by: "Sample iPhone", choice: "yes"))
        await actEventually("answered") {
            if case .answered(.choice("yes"), _)? = self.progress(setup, card) { return true }
            return false
        }
    }

    func testEachRefusalAndTheElsewhereResultBecomesItsState() async throws {
        let cases: [(ActResultState, ActRefusalReason?, String?, DecisionProgress)] = [
            (.answeredElsewhere, nil, "Sample iPad", .answeredElsewhere(by: "Sample iPad", atMs: 0, dismissed: true)),
            (.refused, .timedOut, nil, .refused(.timedOut)),
            (.refused, .requestChanged, nil, .refused(.requestChanged)),
            (.refused, .expired, nil, .refused(.expired)),
            (.refused, .notPending, nil, .refused(.notPending)),
            (.refused, .decisionsOff, nil, .refused(.decisionsOff)),
            (.lost, .mayHaveReached, nil, .notSent(.mayHaveReached)),
        ]
        for (state, reason, by, expected) in cases {
            let setup = makeSetup()
            let card = makeCard()
            let id = try await sendAndGetId(setup, card)
            setup.rig.transport.frames.send(actResultFrame(id, state, reason: reason, by: by))
            await actEventually("\(state) \(String(describing: reason)) lands") { self.progress(setup, card) == expected }
        }
    }

    func testTheWordsOfEachOutcomeAreThePhrasesTheOperatorReads() {
        func line(_ progress: DecisionProgress) -> String? {
            DecisionCardModel(card: makeCard(), agent: nil, deviceName: "Sample iPhone", canSendAnswers: true,
                              progress: progress, ending: nil, confirming: nil, nowMs: 0,
                              timeText: { _ in "2:47 pm" }).statusLine
        }
        let at: UInt64 = 1_733_400_002_000
        let host = ApprovalBidi.forced("studio")
        XCTAssertEqual(line(.answered(.choice("yes"), atMs: at)), "Answered from Sample iPhone · 2:47 pm")
        XCTAssertEqual(line(.answered(.dismiss, atMs: at)), "Dismissed from Sample iPhone · 2:47 pm")
        XCTAssertEqual(line(.answeredElsewhere(by: "studio", atMs: at)), "Answered on \(host)")
        XCTAssertEqual(line(.answeredElsewhere(by: "Sample iPad", atMs: at)), "Answered from Sample iPad · 2:47 pm")
        XCTAssertEqual(line(.refused(.requestChanged)), "This decision changed: look again")
        XCTAssertEqual(line(.refused(.timedOut)), "Timed out on \(host)")
        XCTAssertEqual(line(.refused(.expired)), "Expired: not sent within 1 minute")
        XCTAssertEqual(line(.expired), "Expired: not sent within 1 minute")
        XCTAssertEqual(line(.refused(.decisionsOff)), "Answers from devices are off on \(host)")
        XCTAssertEqual(line(.refused(.notPending)), "This decision is no longer waiting")
        for reason in [ActRefusalReason.unknown, .malformed, .decisionsOff, .notAnswerable, .clockSkew, .rateLimited] {
            let text = line(.refused(reason)) ?? ""
            XCTAssertFalse(text.isEmpty)
            XCTAssertFalse(text.contains("_"), "no raw reason word reaches the screen: \(text)")
        }
    }

    // MARK: - The minute

    func testAnAnswerThatWasNotDeliveredIsSentAgainInsideItsMinuteWithTheSameBytes() async throws {
        let setup = makeSetup()
        let card = makeCard()
        _ = try await sendAndGetId(setup, card)
        let first = setup.rig.transport.sendData("device_act_decide")

        await setup.rig.setConnected(false)
        setup.rig.time.advance(seconds: 30)
        await setup.rig.setConnected(true)

        let all = setup.rig.transport.sendData("device_act_decide")
        XCTAssertEqual(all.count, 2)
        XCTAssertEqual(all[1], first[0], "the same action id, time and signature")
    }

    func testAnAnswerPastItsMinuteIsExpiredAndNeverSentAgain() async throws {
        let setup = makeSetup()
        let card = makeCard()
        _ = try await sendAndGetId(setup, card)

        await setup.rig.setConnected(false)
        setup.rig.time.advance(seconds: 61)
        await setup.rig.setConnected(true)

        XCTAssertEqual(progress(setup, card), .expired)
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testAnAnswerWithNoResultIsAwaitedOnlyWhileItCanStillBeSent() async throws {
        let setup = makeSetup()
        XCTAssertFalse(setup.actions.awaitsHost)

        _ = try await sendAndGetId(setup, makeCard())
        XCTAssertTrue(setup.actions.awaitsHost)

        setup.rig.time.advance(seconds: 61)
        XCTAssertFalse(setup.actions.awaitsHost)
    }

    func testAnAnswerWithNoResultAtAMinuteIsAskedAboutOnceNotResent() async throws {
        let setup = makeSetup()
        let card = makeCard()
        let id = try await sendAndGetId(setup, card)

        setup.rig.time.advance(seconds: 61)
        setup.actions.checkExpiry()
        setup.actions.checkExpiry()

        XCTAssertEqual(setup.rig.transport.sends("device_act_status").count, 1)
        XCTAssertEqual(frames(setup).count, 1)
        setup.rig.transport.frames.send(actResultFrame(id, .neverReceived))
        await actEventually("it is Expired") { self.progress(setup, card) == .expired }
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testNeverReceivedInsideTheMinuteSendsTheSameBytesAgain() async throws {
        let setup = makeSetup()
        let card = makeCard()
        let id = try await sendAndGetId(setup, card)
        let first = setup.rig.transport.sendData("device_act_decide")

        setup.rig.transport.frames.send(actResultFrame(id, .neverReceived))
        await actEventually("it goes again") { self.frames(setup).count == 2 }

        XCTAssertEqual(setup.rig.transport.sendData("device_act_decide")[1], first[0])
    }

    func testWithNoLinkNothingIsSentAndTheCardSaysSo() async {
        let setup = makeSetup()
        let card = makeCard()
        await setup.rig.setConnected(false)

        setup.actions.answer(card: model(setup, card), choice: card.choices[0])
        await actEventually("not sent") { self.progress(setup, card) == .notSent(.noConnection) }

        XCTAssertTrue(frames(setup).isEmpty)
    }

    // MARK: - A failed send never locks the card

    func testAfterNoConnectionANewTapLeadsToConfirmingAndASendGoesOut() async throws {
        let setup = makeSetup()
        let card = makeCard()
        await setup.rig.setConnected(false)
        setup.actions.answer(card: model(setup, card), choice: card.choices[0])
        await actEventually("not sent") { self.progress(setup, card) == .notSent(.noConnection) }
        XCTAssertTrue(frames(setup).isEmpty)

        await setup.rig.setConnected(true)
        // The sheet is closed and opened again: nothing was tapped yet, the card still takes a tap.
        let reopened = model(setup, card)
        XCTAssertTrue(reopened.isAnswerable)
        XCTAssertEqual(reopened.state, .notSent("No connection"))
        // A tap on the other choice leads to the confirm box, with the failure kept as a note.
        let tapped = model(setup, card, confirming: .choice("no"))
        XCTAssertEqual(tapped.state, .confirming(.choice("no")))
        XCTAssertEqual(tapped.failureLine, "No connection")

        XCTAssertEqual(setup.actions.answer(card: tapped, choice: card.choices[1]), .started)
        await waitUntilSent(setup, card)
        XCTAssertEqual(frames(setup).count, 1, "the retry went out")
        XCTAssertEqual(frames(setup).first?["answer"] as? [String: String], ["kind": "choice", "choice_id": "no"])
        XCTAssertEqual(model(setup, card).failureLine, nil, "the failure was cleared by the new attempt")
    }

    func testAfterNoConnectionDismissCanBeSentToo() async throws {
        let setup = makeSetup()
        let card = makeCard()
        await setup.rig.setConnected(false)
        setup.actions.dismiss(card: model(setup, card))
        await actEventually("not sent") { self.progress(setup, card) == .notSent(.noConnection) }
        await setup.rig.setConnected(true)

        XCTAssertEqual(setup.actions.dismiss(card: model(setup, card, confirming: .dismiss)), .started)
        await waitUntilSent(setup, card)
        XCTAssertEqual(frames(setup).count, 1)
    }

    func testAfterMayHaveReachedTheCardCanBeAnsweredAgainAndTheHostsReplayIsTheFirstResult() async throws {
        let setup = makeSetup()
        let card = makeCard()
        let id = try await sendAndGetId(setup, card)
        setup.rig.transport.frames.send(actResultFrame(id, .lost, reason: .mayHaveReached))
        await actEventually("may have reached") { self.progress(setup, card) == .notSent(.mayHaveReached) }

        let retry = model(setup, card, confirming: .choice("yes"))
        XCTAssertEqual(retry.state, .confirming(.choice("yes")))
        XCTAssertEqual(setup.actions.answer(card: retry, choice: card.choices[0]), .started)
        await waitUntilSent(setup, card)
        XCTAssertEqual(frames(setup).count, 2, "sent again: safe, the host answers a replay with the first result")
    }

    // MARK: - Not before the card has been shown, not past its deadline

    func testNothingIsSignedWhileTheOnScreenGateIsShut() async {
        let setup = makeSetup()
        let card = makeCard()
        setup.source.card = card
        let shut = DecisionCardModel(card: card, agent: nil, deviceName: "d", canSendAnswers: setup.actions.canSendAnswers,
                                     progress: nil, ending: nil, confirming: .choice("yes"),
                                     nowMs: setup.actions.primaryNowMs)

        XCTAssertEqual(setup.actions.answer(card: shut, choice: card.choices[0]), .unavailable)
        XCTAssertEqual(setup.actions.dismiss(card: shut), .unavailable)
        XCTAssertEqual(setup.actions.answer(card: shut.gated(false), choice: card.choices[0]), .unavailable)
        await actPump()

        XCTAssertEqual(setup.rig.authenticator.callCount, 0, "not even Face ID is asked")
        XCTAssertTrue(frames(setup).isEmpty)
        XCTAssertNil(progress(setup, card))
        XCTAssertEqual(setup.actions.answer(card: shut.gated(true), choice: card.choices[0]), .started)
    }

    func testACardAlreadyPastItsDeadlineIsNotOfferedToFaceID() async {
        let setup = makeSetup()
        let card = makeCard(deadlineMs: ActRig.serverTimeMs - 1_000)
        setup.source.card = card
        let late = model(setup, card, confirming: .choice("yes"))
        XCTAssertFalse(late.isAnswerable)

        XCTAssertEqual(setup.actions.answer(card: late, choice: card.choices[0]), .unavailable)
        XCTAssertEqual(setup.rig.authenticator.callCount, 0)
        XCTAssertTrue(frames(setup).isEmpty)
    }
}
