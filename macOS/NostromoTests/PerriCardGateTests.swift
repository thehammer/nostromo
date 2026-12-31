import XCTest
import AppKit

// Perri's cards on this Mac: the store that holds what the daemon said, and the person-only gate on the AppKit
// views that answer it.
//
//   1. The store follows the daemon. What it shows is what the daemon last said (lists, the run, the result of an
//      answer); a connection with neither feature sends nothing; a start that was refused or lost leaves a notice;
//      an answer that lost a race is remembered until the decision is no longer open.
//   2. Start Review needs a person (the same rule as Run Command and the sharing switch): a synthetic or app-control
//      event, a stale event and an Accessibility press with VoiceOver off send nothing. It has no confirmation step.
//      Stop Review is a tightening, so anything may press it.
//   3. Answering a decision posts a review to GitHub as the operator, which cannot be taken back. A person's click on an
//      answer only opens an inline confirmation (nothing is sent); the confirmation's Post is armed after
//      `PersonGate.armDelay`, ignores the second click of a double-click, and closes once it has sent. No posting
//      control has a Return or default-action shortcut.
//   4. The draft is plain text: what Perri wrote is shown character for character, never as markdown or links.
//   5. Every request that changes anything carries the operator nonce; without one nothing is sent.
//   6. An answer in flight shows as "Sending…" with no buttons; a send that failed and every refusal is visible.
//   7. Not connected and not verified as the operator are said, never silently hidden.
//   8. The pane keeps each decision's confirmation to itself and closes one whose decision changed.
//   9. Only what was shown is answered: if the store no longer holds the decision exactly as the card shows it (the
//      list arrives before the pane rebuilds), Post sends nothing and the card says to look again.
//
// Harness notes. As in `DevicesSettingsSwitchTests`: a rig hosts the view in an offscreen window; a person is
// `button.whileHandling(<mouse event>) { button.performClick(nil) }` (`DSS.humanClick`), an Accessibility press is
// `accessibilityPerformPress()` after a person's click was made genuinely current, and the gate reads a clock turned
// by hand (`DSSClock`), so "0.6 s later" is `clock.passArmDelay()`. The store talks to a recording fake transport.

// MARK: - Fake transport and builders

private final class PerriFakeTransport: PerriDecisionsTransport {
    struct Answer: Equatable {
        let request: String
        let decision: String
        let answer: PerriAnswer
    }

    var supportsPerriDecisions = true
    var supportsPerriRun = true
    var isOperatorVerified = true
    /// What each verb reports: false pretends nothing was written.
    var accepts = true

    private(set) var decisionGets: [String] = []
    private(set) var runGets: [String] = []
    private(set) var answers: [Answer] = []
    private(set) var starts: [String] = []
    private(set) var stops: [String] = []

    var sentNothing: Bool { decisionGets.isEmpty && runGets.isEmpty && answers.isEmpty && starts.isEmpty && stops.isEmpty }
    var sentNothingButGets: Bool { answers.isEmpty && starts.isEmpty && stops.isEmpty }

    func clear() { decisionGets = []; runGets = []; answers = []; starts = []; stops = [] }

    func perriDecisionsGet(requestId: String) -> Bool { decisionGets.append(requestId); return accepts }
    func perriRunGet(requestId: String) -> Bool { runGets.append(requestId); return accepts }
    func perriRunStart(requestId: String) -> Bool { starts.append(requestId); return accepts }
    func perriRunStop(requestId: String) -> Bool { stops.append(requestId); return accepts }
    func perriDecisionAnswer(requestId: String, decisionId: String, answer: PerriAnswer) -> Bool {
        answers.append(Answer(request: requestId, decision: decisionId, answer: answer))
        return accepts
    }
}

private let testZone = TimeZone(secondsFromGMT: -6 * 3600)!
private let phoneActor = PerriActorWire(kind: .device, name: "Sample iPhone")
private let macActor = PerriActorWire(kind: .mac, name: "sample-mac")

private func instant(_ hour: Int, _ minute: Int) -> Date {
    var calendar = Calendar(identifier: .gregorian)
    calendar.timeZone = testZone
    return calendar.date(from: DateComponents(year: 2026, month: 12, day: 1, hour: hour, minute: minute))!
}

private func ms(_ hour: Int, _ minute: Int) -> Int64 { Int64(instant(hour, minute).timeIntervalSince1970 * 1000) }

private func runWire(_ state: PerriRunState, by: PerriActorWire = macActor, total: Int = 27, reviewed: Int = 6,
                     waiting: Int = 0) -> PerriRunWire {
    PerriRunWire(runId: "run-1", state: state, startedBy: by, startedAtMs: ms(7, 12), updatedAtMs: ms(7, 30),
                 endedAtMs: (state == .done || state == .failed) ? ms(7, 42) : nil, total: total, reviewed: reviewed,
                 decided: 21, leftForHost: 6, waiting: waiting)
}

private func decisionWire(_ id: String = "d1", kind: PerriDecisionKind = .single, prs: [PerriDecisionPrWire]? = nil,
                          recommendation: PerriRecommendation = .requestChanges, state: PerriDecisionState = .open,
                          draft: PerriDraftWire? = nil, answered: PerriAnsweredWire? = nil,
                          answers: [PerriAnswer] = [.requestChanges, .approve, .leave], reasoning: String = "",
                          offeredAtMs: Int64 = 0) -> PerriDecisionWire {
    let single = PerriDecisionPrWire(repo: "sample-org/sample-app", number: 6463, title: "Fix referral status filter",
                                     author: "sample-author", changedLines: 418, ci: .success)
    return PerriDecisionWire(id: id, kind: kind, prs: prs ?? [single], recommendation: recommendation,
                             reasoning: reasoning, draft: draft, state: state, answered: answered, answers: answers,
                             offeredAtMs: offeredAtMs)
}

private func batchWire(_ id: String = "batch", count: Int = 3) -> PerriDecisionWire {
    let members = (0 ..< count).map {
        PerriDecisionPrWire(repo: "sample-org/sample-app", number: 7000 + $0, title: "Bump package \($0)", author: "bot")
    }
    return decisionWire(id, kind: .batch, prs: members, recommendation: .approve, answers: [.approve, .leave])
}

/// One PR with a draft: each argument is one thing a later list can change under a card that is on screen.
private func reviewWire(headSha: String = "aaaaaaa", body: String = "Please add a test.",
                        recommendation: PerriRecommendation = .requestChanges) -> PerriDecisionWire {
    let pr = PerriDecisionPrWire(repo: "sample-org/sample-app", number: 6463, headSha: headSha,
                                 title: "Fix referral status filter", author: "sample-author")
    return decisionWire("d1", prs: [pr], recommendation: recommendation,
                        draft: PerriDraftWire(event: .requestChanges, body: body))
}

/// A batch with one member per head.
private func headedBatch(_ heads: [String]) -> PerriDecisionWire {
    let members = heads.indices.map { i in
        PerriDecisionPrWire(repo: "sample-org/sample-app", number: 7000 + i, headSha: heads[i],
                            title: "Bump package \(i)", author: "bot")
    }
    return decisionWire("batch", kind: .batch, prs: members, recommendation: .approve, answers: [.approve, .leave])
}

private let changedLine = "This review changed. Look at it again before posting."

private func listFrame(_ decisions: [PerriDecisionWire]) -> ServerMsg {
    .perriDecisions(PerriDecisionsFrame(decisions: decisions))
}

private func runFrame(_ run: PerriRunWire?) -> ServerMsg { .perriRunState(PerriRunStateFrame(run: run)) }

private func startResultFrame(_ request: String, _ result: PerriRunStartResult) -> ServerMsg {
    .perriRunStartResult(PerriRunStartResultWire(requestId: request, result: result))
}

private func answerResultFrame(_ request: String, _ decision: String, _ result: PerriAnswerResult) -> ServerMsg {
    .perriDecisionAnswerResult(PerriDecisionAnswerResultWire(requestId: request, decisionId: decision, result: result))
}

// MARK: - The store

final class PerriDecisionsStoreTests: XCTestCase {

    private var transport = PerriFakeTransport()
    private var store: PerriDecisionsStore!
    private var idCounter = 0

    override func setUp() {
        super.setUp()
        transport = PerriFakeTransport()
        idCounter = 0
        store = PerriDecisionsStore(transport: transport, makeId: { [unowned self] in
            idCounter += 1
            return "r\(idCounter)"
        })
    }

    private func connect(decisions: Bool = true, run: Bool = true) {
        store.connectionChanged(connected: true, decisionsSupported: decisions, runSupported: run)
    }

    // MARK: Connecting

    func testConnectingToADaemonWithBothFeaturesAsksForTheListAndTheRun() {
        connect()
        XCTAssertEqual(transport.decisionGets.count, 1)
        XCTAssertEqual(transport.runGets.count, 1)
        XCTAssertFalse(transport.decisionGets[0].isEmpty)
        XCTAssertFalse(transport.runGets[0].isEmpty)
        XCTAssertTrue(transport.sentNothingButGets, "asking is not answering")
        XCTAssertTrue(store.decisionsSupported)
        XCTAssertTrue(store.runSupported)
    }

    func testConnectingAsksOnlyForTheFeaturesTheDaemonAdvertised() {
        connect(decisions: true, run: false)
        XCTAssertEqual(transport.decisionGets.count, 1)
        XCTAssertTrue(transport.runGets.isEmpty)
        XCTAssertTrue(store.decisionsSupported)
        XCTAssertFalse(store.runSupported)

        transport.clear()
        store.connectionChanged(connected: false, decisionsSupported: false, runSupported: false)
        store.connectionChanged(connected: true, decisionsSupported: false, runSupported: true)
        XCTAssertTrue(transport.decisionGets.isEmpty)
        XCTAssertEqual(transport.runGets.count, 1)
        XCTAssertFalse(store.decisionsSupported)
        XCTAssertTrue(store.runSupported)
    }

    func testConnectingToADaemonWithNeitherFeatureAsksNothing() {
        connect(decisions: false, run: false)
        XCTAssertTrue(transport.sentNothing)
        XCTAssertFalse(store.decisionsSupported)
        XCTAssertFalse(store.runSupported)
    }

    // MARK: What the daemon says

    func testAListReplacesWhatTheStoreHeld() {
        connect()
        store.handle(listFrame([decisionWire("a"), decisionWire("b")]))
        XCTAssertEqual(store.decisions.map(\.id), ["a", "b"])
        store.handle(listFrame([decisionWire("c")]))
        XCTAssertEqual(store.decisions.map(\.id), ["c"])
        store.handle(listFrame([]))
        XCTAssertTrue(store.decisions.isEmpty)
    }

    func testTheListIsHeldInTheOrderTheCardsShowIt() {
        connect()
        store.handle(listFrame([
            decisionWire("posted", state: .posted, answers: []), decisionWire("open1"), decisionWire("posting", state: .posting, answers: []),
            decisionWire("left", state: .left), decisionWire("stale", state: .stale, answers: []),
        ]))
        XCTAssertEqual(store.decisions.map(\.id), ["open1", "left", "posting", "posted", "stale"])
    }

    func testARunFrameSetsTheRunAndAnIdleOneClearsIt() {
        connect()
        XCTAssertNil(store.run)
        store.handle(runFrame(runWire(.running)))
        XCTAssertEqual(store.run, runWire(.running))
        store.handle(runFrame(runWire(.done)))
        XCTAssertEqual(store.run?.state, .done)
        store.handle(runFrame(nil))
        XCTAssertNil(store.run)
    }

    // MARK: Starting a review

    func testStartingWithAPersonAsksTheDaemonOnce() {
        connect()
        transport.clear()
        store.startReview(gesture: .click)
        XCTAssertEqual(transport.starts.count, 1)
        XCTAssertFalse(transport.starts[0].isEmpty)
    }

    func testStartingWithoutAPersonSendsNothing() {
        connect()
        transport.clear()
        store.startReview(gesture: nil)
        XCTAssertTrue(transport.sentNothing)
    }

    func testTheRunShowsFromTheRunFrameNotFromTheStartResult() {
        connect()
        store.startReview(gesture: .key)
        store.handle(startResultFrame(transport.starts[0], .started(runId: "run-1")))
        XCTAssertNil(store.run, "the daemon says what is running with a run frame")
        store.handle(runFrame(runWire(.queued)))
        XCTAssertEqual(store.run?.state, .queued)
    }

    func testAStartThatWasRefusedOrNotSavedLeavesATryAgainNotice() {
        for result in [PerriRunStartResult.notOperatorApp, .saveFailed] {
            let t = PerriFakeTransport()
            let s = PerriDecisionsStore(transport: t, makeId: { "r" })
            s.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
            s.startReview(gesture: .click)
            s.handle(startResultFrame(t.starts[0], result))
            XCTAssertEqual(s.startNotice, .tryAgain, "\(result)")
        }
    }

    func testAStartThatFailedLeavesANoticeSayingWhy() {
        for failure in [PerriRunFailure.githubUnreachable, .claudeUnavailable, .perriDisabled, .perriStopped, .unknown] {
            let t = PerriFakeTransport()
            let s = PerriDecisionsStore(transport: t, makeId: { "r" })
            s.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
            s.startReview(gesture: .click)
            s.handle(startResultFrame(t.starts[0], .failed(failure)))
            XCTAssertEqual(s.startNotice, .failed(failure), "\(failure)")
        }
    }

    func testAStartThatTookOrWasAlreadyRunningClearsTheNotice() {
        connect()
        store.startReview(gesture: .click)
        store.handle(startResultFrame(transport.starts[0], .saveFailed))
        XCTAssertEqual(store.startNotice, .tryAgain, "harness")

        store.startReview(gesture: .click)
        store.handle(startResultFrame(transport.starts[1], .started(runId: "run-1")))
        XCTAssertNil(store.startNotice)

        store.startReview(gesture: .click)
        store.handle(startResultFrame(transport.starts[2], .failed(.githubUnreachable)))
        XCTAssertNotNil(store.startNotice, "harness")
        store.startReview(gesture: .click)
        store.handle(startResultFrame(transport.starts[3], .alreadyRunning(runId: "run-1")))
        XCTAssertNil(store.startNotice)
    }

    // MARK: Stopping a review

    func testStoppingNeedsNoPerson() {
        connect()
        transport.clear()
        store.stopReview()
        XCTAssertEqual(transport.stops.count, 1)
        XCTAssertFalse(transport.stops[0].isEmpty)
        XCTAssertTrue(transport.starts.isEmpty)
    }

    // MARK: Answering a decision

    func testAnAnswerWithAPersonIsSentForThatDecision() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        transport.clear()
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        XCTAssertEqual(transport.answers.count, 1)
        XCTAssertEqual(transport.answers.first?.decision, "d1")
        XCTAssertEqual(transport.answers.first?.answer, .approve)
        XCTAssertFalse(transport.answers.first?.request.isEmpty ?? true)
    }

    func testAnAnswerWithoutAPersonSendsNothing() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        transport.clear()
        store.answer(decisionWire("d1"), answer: .approve, gesture: nil)
        store.answer(decisionWire("d1"), answer: .requestChanges, gesture: nil)
        XCTAssertTrue(transport.sentNothing)
    }

    func testLeaveAndAnAnswerNobodyKnowsAreNeverSentFromThisMac() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        transport.clear()
        for gesture in [SharingGesture.click, .key, .voiceover] {
            store.answer(decisionWire("d1"), answer: .leave, gesture: gesture)
            store.answer(decisionWire("d1"), answer: .unknown, gesture: gesture)
        }
        XCTAssertTrue(transport.sentNothing)
    }

    func testAnAnswerResultLandsAgainstItsDecision() {
        connect()
        store.handle(listFrame([decisionWire("d1"), decisionWire("d2")]))
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        let lost = PerriAnswerResult.answeredElsewhere(by: phoneActor, answer: .requestChanges)
        store.handle(answerResultFrame(transport.answers[0].request, "d1", lost))
        XCTAssertEqual(store.lastResults["d1"], lost)
        XCTAssertNil(store.lastResults["d2"])
    }

    func testAResultStaysWhileTheDecisionIsStillOpenOrLeft() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        store.handle(answerResultFrame(transport.answers[0].request, "d1", .saveFailed))

        store.handle(listFrame([decisionWire("d1", state: .open)]))
        XCTAssertEqual(store.lastResults["d1"], .saveFailed)
        store.handle(listFrame([decisionWire("d1", state: .left)]))
        XCTAssertEqual(store.lastResults["d1"], .saveFailed)
    }

    func testAResultIsClearedWhenALaterListShowsTheDecisionIsNoLongerOpenOrLeft() {
        let later: [PerriDecisionState] = [.posting, .posted, .notPosted, .stale, .answeredOnGithub]
        for state in later {
            let t = PerriFakeTransport()
            let s = PerriDecisionsStore(transport: t, makeId: { "r" })
            s.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
            s.handle(listFrame([decisionWire("d1")]))
            s.answer(decisionWire("d1"), answer: .approve, gesture: .click)
            s.handle(answerResultFrame(t.answers[0].request, "d1", .answeredElsewhere(by: phoneActor, answer: .approve)))
            XCTAssertNotNil(s.lastResults["d1"], "harness")

            s.handle(listFrame([decisionWire("d1", state: state, answers: [])]))
            XCTAssertNil(s.lastResults["d1"], "\(state)")
        }
    }

    func testANewAnswerAttemptClearsThePreviousResult() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        store.handle(answerResultFrame(transport.answers[0].request, "d1", .saveFailed))
        XCTAssertEqual(store.lastResults["d1"], .saveFailed, "harness")

        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        XCTAssertNil(store.lastResults["d1"])
        XCTAssertEqual(transport.answers.count, 2)
    }

    // MARK: Only what was shown is answered

    func testAnAnswerToAReviewThatIsNoLongerWhatWasShownIsRefused() {
        let shown = reviewWire()
        let later: [(String, [PerriDecisionWire])] = [
            ("another draft", [reviewWire(body: "Rewritten since.")]),
            ("another verdict", [reviewWire(recommendation: .approve)]),
            ("another head", [reviewWire(headSha: "bbbbbbb")]),
            ("gone", []),
        ]
        for (what, list) in later {
            let t = PerriFakeTransport()
            let s = PerriDecisionsStore(transport: t, makeId: { "r" })
            s.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
            s.handle(listFrame([shown]))
            s.handle(listFrame(list))
            t.clear()

            s.answer(shown, answer: .approve, gesture: .click)

            XCTAssertTrue(t.sentNothing, what)
            XCTAssertFalse(s.isSending("d1"), what)
            XCTAssertEqual(s.lastResults["d1"], .changedSinceShown, what)
        }
    }

    func testAfterThatRefusalTheNewlyShownReviewCanBeAnswered() {
        let newer = reviewWire(body: "Rewritten since.")
        connect()
        store.handle(listFrame([reviewWire()]))
        store.handle(listFrame([newer]))
        transport.clear()
        store.answer(reviewWire(), answer: .requestChanges, gesture: .click)
        XCTAssertEqual(store.lastResults["d1"], .changedSinceShown, "harness")

        store.answer(newer, answer: .requestChanges, gesture: .click)
        XCTAssertEqual(transport.answers.map(\.decision), ["d1"])
        XCTAssertTrue(store.isSending("d1"))
        XCTAssertNil(store.lastResults["d1"])
    }

    // MARK: A send that did not go

    func testAStartThatCouldNotBeSentLeavesATryAgainNotice() {
        connect()
        transport.accepts = false
        store.startReview(gesture: .click)
        XCTAssertEqual(store.startNotice, .tryAgain)
    }

    func testAnAnswerThatCouldNotBeSentIsRememberedAsNotSentAndCanBeTriedAgain() {
        connect()
        store.handle(listFrame([decisionWire("d1"), decisionWire("d2")]))
        transport.accepts = false
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        XCTAssertFalse(store.isSending("d1"))
        XCTAssertEqual(store.lastResults["d1"], .notSent)
        XCTAssertNil(store.lastResults["d2"])

        transport.accepts = true
        transport.clear()
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        XCTAssertEqual(transport.answers.count, 1)
        XCTAssertTrue(store.isSending("d1"))
        XCTAssertNil(store.lastResults["d1"])
    }

    // MARK: Sending

    /// Lists `d1` and `d2`, answers `d1`, and returns the request id that answer went with.
    private func answerD1() -> String {
        connect()
        store.handle(listFrame([decisionWire("d1"), decisionWire("d2")]))
        transport.clear()
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        return transport.answers.first?.request ?? ""
    }

    func testASecondAnswerWhileOneIsBeingSentSendsNothing() {
        _ = answerD1()
        XCTAssertTrue(store.isSending("d1"))
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        store.answer(decisionWire("d1"), answer: .requestChanges, gesture: .key)
        XCTAssertEqual(transport.answers.count, 1)
        XCTAssertTrue(store.isSending("d1"))
    }

    func testSendingOneDecisionDoesNotHoldUpAnother() {
        _ = answerD1()
        XCTAssertFalse(store.isSending("d2"))
        store.answer(decisionWire("d2"), answer: .approve, gesture: .click)
        XCTAssertEqual(transport.answers.map(\.decision), ["d1", "d2"])
    }

    func testAnAnswerNoPersonMadeIsNotSending() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        store.answer(decisionWire("d1"), answer: .approve, gesture: nil)
        XCTAssertFalse(store.isSending("d1"))
    }

    func testEveryRefusalOfThisAnswerEndsSendingAndIsKept() {
        let refusals: [PerriAnswerResult] = [
            .notOffered, .stale, .notOpen, .unknown, .saveFailed, .notOperatorApp,
            .answeredElsewhere(by: phoneActor, answer: .approve),
        ]
        for refusal in refusals {
            let t = PerriFakeTransport()
            var counter = 0
            let s = PerriDecisionsStore(transport: t, makeId: { counter += 1; return "r\(counter)" })
            s.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
            s.handle(listFrame([decisionWire("d1")]))
            s.answer(decisionWire("d1"), answer: .approve, gesture: .click)
            XCTAssertTrue(s.isSending("d1"), "harness: \(refusal)")

            s.handle(answerResultFrame(t.answers[0].request, "d1", refusal))
            XCTAssertFalse(s.isSending("d1"), "\(refusal)")
            XCTAssertEqual(s.lastResults["d1"], refusal)
        }
    }

    /// The daemon does not order its reply against the list that shows the post.
    func testAnAcceptedReplyDoesNotEndSending() {
        let request = answerD1()
        store.handle(answerResultFrame(request, "d1", .accepted))
        XCTAssertTrue(store.isSending("d1"))
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        XCTAssertEqual(transport.answers.count, 1)
    }

    func testAReplyToSomeOtherRequestDoesNotEndSending() {
        _ = answerD1()
        store.handle(answerResultFrame("some-other-request", "d1", .stale))
        XCTAssertTrue(store.isSending("d1"))
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        XCTAssertEqual(transport.answers.count, 1)
    }

    func testAListThatStillOffersTheSameThingKeepsItSending() {
        _ = answerD1()
        store.handle(listFrame([decisionWire("d1"), decisionWire("d2", state: .posted, answers: [])]))
        XCTAssertTrue(store.isSending("d1"))
    }

    func testAListThatShowsTheDecisionMovedOnEndsSending() {
        let later: [(String, [PerriDecisionWire])] = [
            ("gone", [decisionWire("d2")]),
            ("posting", [decisionWire("d1", state: .posting, answers: [])]),
            ("posted", [decisionWire("d1", state: .posted, answers: [])]),
            ("not posted", [decisionWire("d1", state: .notPosted, answers: [])]),
            ("stale", [decisionWire("d1", state: .stale, answers: [])]),
            ("answered on GitHub", [decisionWire("d1", state: .answeredOnGithub, answers: [])]),
            ("offered again", [decisionWire("d1", offeredAtMs: 1)]),
        ]
        for (what, list) in later {
            let t = PerriFakeTransport()
            let s = PerriDecisionsStore(transport: t, makeId: { "r" })
            s.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
            s.handle(listFrame([decisionWire("d1")]))
            s.answer(decisionWire("d1"), answer: .approve, gesture: .click)
            XCTAssertTrue(s.isSending("d1"), "harness: \(what)")

            s.handle(listFrame(list))
            XCTAssertFalse(s.isSending("d1"), what)
        }
    }

    func testAChangedConnectionEndsSending() {
        _ = answerD1()
        store.connectionChanged(connected: false, decisionsSupported: false, runSupported: false)
        XCTAssertFalse(store.isSending("d1"), "disconnected")

        _ = answerD1()
        XCTAssertTrue(store.isSending("d1"), "harness")
        connect()
        XCTAssertFalse(store.isSending("d1"), "a new connection")
    }

    // MARK: Offline, and verified

    private func disconnect() {
        store.connectionChanged(connected: false, decisionsSupported: false, runSupported: false)
    }

    func testLosingADaemonThatOfferedPerriSaysOfflineAndKeepsTheSection() {
        for (decisions, run) in [(true, true), (true, false), (false, true)] {
            connect(decisions: decisions, run: run)
            XCTAssertFalse(store.offline)
            XCTAssertTrue(store.available)

            disconnect()
            XCTAssertTrue(store.offline, "decisions \(decisions), run \(run)")
            XCTAssertTrue(store.available, "decisions \(decisions), run \(run)")

            disconnect()
            XCTAssertTrue(store.offline, "a second report of the same drop")
            XCTAssertTrue(store.available)

            connect(decisions: decisions, run: run)
            XCTAssertFalse(store.offline, "reconnected")
        }
    }

    func testADaemonThatNeverOfferedPerriIsNeverShownAsOffline() {
        XCTAssertFalse(store.available, "before any connection")
        disconnect()
        XCTAssertFalse(store.offline)
        XCTAssertFalse(store.available)

        connect(decisions: false, run: false)
        disconnect()
        XCTAssertFalse(store.offline)
        XCTAssertFalse(store.available)
    }

    func testTheStoreSaysWhetherTheDaemonVerifiedThisAppOnThisConnection() {
        transport.isOperatorVerified = false
        connect()
        XCTAssertFalse(store.operatorVerified)

        disconnect()
        transport.isOperatorVerified = true
        connect()
        XCTAssertTrue(store.operatorVerified)
    }

    // MARK: Losing the connection

    func testLosingTheConnectionEmptiesEverything() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        store.handle(runFrame(runWire(.running)))
        store.startReview(gesture: .click)
        store.handle(startResultFrame(transport.starts[0], .saveFailed))
        store.answer(decisionWire("d1"), answer: .approve, gesture: .click)
        store.handle(answerResultFrame(transport.answers[0].request, "d1", .saveFailed))
        XCTAssertFalse(store.decisions.isEmpty, "harness")
        XCTAssertNotNil(store.run, "harness")
        XCTAssertNotNil(store.startNotice, "harness")
        XCTAssertFalse(store.lastResults.isEmpty, "harness")

        store.connectionChanged(connected: false, decisionsSupported: false, runSupported: false)

        XCTAssertTrue(store.decisions.isEmpty)
        XCTAssertNil(store.run)
        XCTAssertNil(store.startNotice)
        XCTAssertTrue(store.lastResults.isEmpty)
        XCTAssertFalse(store.decisionsSupported)
        XCTAssertFalse(store.runSupported)
    }

    func testReconnectingDoesNotKeepTheLastConnectionsAnswersAndAsksAgain() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        store.connectionChanged(connected: false, decisionsSupported: false, runSupported: false)
        transport.clear()
        connect()
        XCTAssertTrue(store.decisions.isEmpty, "empty until the new connection's daemon says")
        XCTAssertEqual(transport.decisionGets.count, 1)
        XCTAssertEqual(transport.runGets.count, 1)
    }
}

// MARK: - The review card (Start and Stop)

final class PerriReviewCardGateTests: MouseQueueTestCase {

    private var windows: [NSWindow] = []
    private var keepAlive: [AnyObject] = []

    override func tearDown() {
        for window in windows {
            window.contentView = nil
            window.close()
        }
        windows = []
        keepAlive = []
        super.tearDown()
    }

    private struct Rig {
        let card: PerriReviewCardView
        let store: PerriDecisionsStore
        let transport: PerriFakeTransport
        let window: NSWindow
        let clock: DSSClock
    }

    /// The review card on a connected store, in an offscreen window. VoiceOver and the QA instance are answered by
    /// the arguments (the machine's own settings must not matter). `run` is what the daemon has said so far.
    private func makeRig(voiceOver: Bool = false, allowsSynthetic: Bool = false, run: PerriRunWire? = nil,
                         queueWaiting: Int = 27, verified: Bool = true) -> Rig {
        let window = GestureFixtures.offscreenWindow()
        windows.append(window)
        let transport = PerriFakeTransport()
        transport.isOperatorVerified = verified
        var counter = 0
        let store = PerriDecisionsStore(transport: transport, makeId: { counter += 1; return "r\(counter)" })
        store.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
        if let run { store.handle(runFrame(run)) }
        transport.clear()
        let clock = DSSClock()
        let card = PerriReviewCardView(store: store, gate: DSS.gate(voiceOver: voiceOver, allowsSynthetic: allowsSynthetic, clock: clock),
                                       host: "kobe", queueWaiting: queueWaiting, timeZone: testZone)
        DSS.host(card, in: window)
        card.layoutSubtreeIfNeeded()
        card.render()
        keepAlive += [transport, store]
        return Rig(card: card, store: store, transport: transport, window: window, clock: clock)
    }

    private func makeCurrent(_ event: NSEvent, file: StaticString = #filePath, line: UInt = #line) {
        _ = NSApplication.shared
        NSApp.postEvent(event, atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)
        XCTAssertEqual(NSApp.currentEvent?.type, event.type, "could not make the event current", file: file, line: line)
    }

    private func pressThroughAccessibility(_ button: NSButton, in window: NSWindow, file: StaticString = #filePath,
                                           line: UInt = #line) {
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: window), file: file, line: line)
        _ = button.accessibilityPerformPress()
    }

    // MARK: What it shows

    func testWithNoRunItShowsTheQueueAndStart() {
        let rig = makeRig(queueWaiting: 27)
        XCTAssertEqual(rig.card.headlineLabel.stringValue, "Perri on kobe \u{00B7} 27 PRs waiting")
        XCTAssertEqual(rig.card.startButton.title, "Start review")
        XCTAssertFalse(rig.card.startButton.isHidden)
        XCTAssertTrue(rig.card.stopButton.isHidden)
        XCTAssertTrue(rig.card.progressBar.isHidden)
        XCTAssertTrue(rig.card.noticeLabel.isHidden || rig.card.noticeLabel.stringValue.isEmpty)
    }

    func testTheQueueCountFollowsTheCaller() {
        let rig = makeRig(queueWaiting: 27)
        rig.card.queueWaiting = 1
        rig.card.render()
        XCTAssertEqual(rig.card.headlineLabel.stringValue, "Perri on kobe \u{00B7} 1 PR waiting")
    }

    func testARunningReviewShowsItsProgressAndStopInsteadOfStart() {
        let rig = makeRig()
        rig.store.handle(runFrame(runWire(.running, total: 27, reviewed: 6, waiting: 3)))
        rig.card.render()
        XCTAssertEqual(rig.card.headlineLabel.stringValue, "Reviewing \u{00B7} 6 of 27 \u{00B7} 3 decisions waiting")
        XCTAssertEqual(rig.card.detailLabel.stringValue, "Started on this Mac \u{00B7} 7:12 am")
        XCTAssertEqual(rig.card.stopButton.title, "Stop review")
        XCTAssertFalse(rig.card.stopButton.isHidden)
        XCTAssertTrue(rig.card.startButton.isHidden)
        XCTAssertFalse(rig.card.progressBar.isHidden)
        XCTAssertFalse(rig.card.progressBar.isIndeterminate, "progress is determinate while it runs")
    }

    func testAQueuedReviewShowsStopOnly() {
        let rig = makeRig()
        rig.store.handle(runFrame(runWire(.queued)))
        rig.card.render()
        XCTAssertEqual(rig.card.headlineLabel.stringValue, "Starting Perri\u{2026}")
        XCTAssertFalse(rig.card.stopButton.isHidden)
        XCTAssertTrue(rig.card.startButton.isHidden)
    }

    func testAReviewThatEndedShowsStartAndWhatItDid() {
        let rig = makeRig(queueWaiting: 27)
        rig.store.handle(runFrame(runWire(.done)))
        rig.card.render()
        XCTAssertEqual(rig.card.headlineLabel.stringValue, "Perri on kobe \u{00B7} 27 PRs waiting")
        XCTAssertEqual(rig.card.detailLabel.stringValue, "Last review: Done \u{00B7} 21 decided, 6 left for kobe \u{00B7} 7:42 am")
        XCTAssertFalse(rig.card.startButton.isHidden)
        XCTAssertTrue(rig.card.stopButton.isHidden)
        XCTAssertTrue(rig.card.progressBar.isHidden)
    }

    func testAStartThatWasRefusedShowsTheNoteUnderTheButton() {
        let rig = makeRig()
        DSS.humanClick(rig.card.startButton, in: rig.window, clock: rig.clock)
        XCTAssertEqual(rig.transport.starts.count, 1, "harness: the start went")
        rig.store.handle(startResultFrame(rig.transport.starts[0], .notOperatorApp))
        rig.card.render()
        XCTAssertEqual(rig.card.noticeLabel.stringValue, "Could not start: try again")
        XCTAssertFalse(rig.card.noticeLabel.isHidden)
    }

    func testWithNothingWaitingThereIsNoStartButtonUntilSomethingIs() {
        let rig = makeRig(queueWaiting: 0)
        XCTAssertEqual(rig.card.headlineLabel.stringValue, "Perri on kobe \u{00B7} Nothing waiting")
        XCTAssertTrue(rig.card.startButton.isHidden)

        rig.card.queueWaiting = 2
        rig.card.render()
        XCTAssertEqual(rig.card.headlineLabel.stringValue, "Perri on kobe \u{00B7} 2 PRs waiting")
        XCTAssertFalse(rig.card.startButton.isHidden)
    }

    // MARK: When it cannot start

    func testAVerifiedAppCanPressStart() {
        let rig = makeRig()
        XCTAssertTrue(rig.card.startButton.isEnabled)
    }

    func testAnUnverifiedBuildSaysWhyAndItsStartIsDisabledNotHidden() {
        let rig = makeRig(verified: false)
        XCTAssertFalse(rig.card.isHidden)
        XCTAssertFalse(rig.card.startButton.isHidden)
        XCTAssertFalse(rig.card.startButton.isEnabled)
        XCTAssertFalse(rig.card.detailLabel.isHidden)
        XCTAssertEqual(rig.card.detailLabel.stringValue,
                       "This Nostromo build is not verified as the operator, so it cannot start or answer reviews")

        DSS.humanClick(rig.card.startButton, in: rig.window, clock: rig.clock)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testARunStateThisBuildDoesNotKnowDisablesStartUntilAStateItDoes() {
        let rig = makeRig(run: runWire(.unknown))
        XCTAssertEqual(rig.card.headlineLabel.stringValue, "Unknown state on kobe")
        XCTAssertFalse(rig.card.startButton.isHidden)
        XCTAssertFalse(rig.card.startButton.isEnabled)
        XCTAssertTrue(rig.card.stopButton.isHidden)
        DSS.humanClick(rig.card.startButton, in: rig.window, clock: rig.clock)
        XCTAssertTrue(rig.transport.sentNothing)

        rig.store.handle(runFrame(runWire(.done)))
        rig.card.render()
        XCTAssertTrue(rig.card.startButton.isEnabled)
    }

    func testLosingTheDaemonSaysNotConnectedAndReconnectingBringsStartBack() {
        let rig = makeRig(run: runWire(.running))
        rig.store.connectionChanged(connected: false, decisionsSupported: false, runSupported: false)
        rig.card.render()
        XCTAssertEqual(rig.card.headlineLabel.stringValue, "Perri on kobe \u{00B7} Not connected")
        XCTAssertTrue(rig.card.startButton.isHidden)
        XCTAssertTrue(rig.card.stopButton.isHidden)
        XCTAssertTrue(rig.card.progressBar.isHidden)

        rig.store.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
        rig.card.render()
        XCTAssertEqual(rig.card.headlineLabel.stringValue, "Perri on kobe \u{00B7} 27 PRs waiting")
        XCTAssertFalse(rig.card.startButton.isHidden)
        XCTAssertTrue(rig.card.startButton.isEnabled)
    }

    func testAStartThatCouldNotBeSentSaysSo() {
        let rig = makeRig()
        rig.transport.accepts = false
        DSS.humanClick(rig.card.startButton, in: rig.window, clock: rig.clock)
        rig.card.render()
        XCTAssertEqual(rig.card.noticeLabel.stringValue, "Could not start: try again")
        XCTAssertFalse(rig.card.noticeLabel.isHidden)
    }

    // MARK: Start needs a person

    func testAPersonsClickOnStartAsksForExactlyOneReview() {
        let rig = makeRig()
        DSS.humanClick(rig.card.startButton, in: rig.window, clock: rig.clock)
        XCTAssertEqual(rig.transport.starts.count, 1)
        XCTAssertTrue(rig.transport.stops.isEmpty)
        XCTAssertTrue(rig.transport.answers.isEmpty)
    }

    func testAPersonsKeyPressOnStartAsksForOneReview() {
        let rig = makeRig()
        rig.card.startButton.whileHandling(DSS.space(in: rig.window, clock: rig.clock)) {
            rig.card.startButton.performClick(nil)
        }
        XCTAssertEqual(rig.transport.starts.count, 1)
    }

    func testStartHasNoConfirmationStep() {
        let rig = makeRig()
        DSS.humanClick(rig.card.startButton, in: rig.window, clock: rig.clock)
        XCTAssertEqual(rig.transport.starts.count, 1, "the first click already asks")
    }

    func testAnAppControlClickOnStartDoesNothing() throws {
        let rig = makeRig()
        let marked = try GestureFixtures.marked(DSS.click(in: rig.window, clock: rig.clock))
        XCTAssertTrue(SyntheticInputGate.isSynthetic(marked), "harness: app-control marked it")
        rig.card.startButton.whileHandling(marked) { rig.card.startButton.performClick(nil) }
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAClickThatLooksHumanWhileAppControlRunsARequestDoesNothing() {
        let rig = makeRig(voiceOver: true)
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        DSS.humanClick(rig.card.startButton, in: rig.window, clock: rig.clock)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAStaleClickOnStartDoesNothing() {
        let rig = makeRig()
        let old = GestureFixtures.mouse(.leftMouseUp, in: rig.window, timestamp: rig.clock.now - 10)
        rig.card.startButton.whileHandling(old) { rig.card.startButton.performClick(nil) }
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAProgrammaticClickOnStartDoesNothingEvenRightAfterAPersonClickedInTheWindow() {
        let rig = makeRig(voiceOver: false)
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
        rig.card.startButton.performClick(nil)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAnAccessibilityPressOnStartWithVoiceOverOffDoesNothing() {
        let rig = makeRig(voiceOver: false)
        pressThroughAccessibility(rig.card.startButton, in: rig.window)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAnAccessibilityPressOnStartWithVoiceOverOnAsksForAReview() {
        let rig = makeRig(voiceOver: true)
        pressThroughAccessibility(rig.card.startButton, in: rig.window)
        XCTAssertEqual(rig.transport.starts.count, 1)
    }

    func testTheQAInstanceLetsAnAppControlClickStartAReview() throws {
        let rig = makeRig(allowsSynthetic: true)
        let marked = try GestureFixtures.marked(DSS.click(in: rig.window, clock: rig.clock))
        rig.card.startButton.whileHandling(marked) { rig.card.startButton.performClick(nil) }
        XCTAssertEqual(rig.transport.starts.count, 1)
    }

    func testARefusedPressDoesNotStopAPersonsNextClickFromWorking() {
        let rig = makeRig()
        pressThroughAccessibility(rig.card.startButton, in: rig.window)
        XCTAssertTrue(rig.transport.sentNothing, "harness: the press was refused")
        DSS.humanClick(rig.card.startButton, in: rig.window, clock: rig.clock)
        XCTAssertEqual(rig.transport.starts.count, 1)
    }

    // MARK: Stop needs no person

    func testStopIsSentForAnyPressIncludingOneNoPersonMade() {
        let rig = makeRig(run: runWire(.running))
        XCTAssertFalse(rig.card.stopButton.isHidden, "harness")
        rig.card.stopButton.performClick(nil)
        XCTAssertEqual(rig.transport.stops.count, 1, "a programmatic click")
    }

    func testStopIsSentForAnAppControlEvent() {
        let rig = makeRig(run: runWire(.running))
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        rig.card.stopButton.performClick(nil)
        XCTAssertEqual(rig.transport.stops.count, 1)
    }

    func testStopIsSentForAnAccessibilityPressWithVoiceOverOff() {
        let rig = makeRig(voiceOver: false, run: runWire(.running))
        pressThroughAccessibility(rig.card.stopButton, in: rig.window)
        XCTAssertEqual(rig.transport.stops.count, 1)
        XCTAssertTrue(rig.transport.starts.isEmpty)
    }

    func testStopIsSentForAPersonsClick() {
        let rig = makeRig(run: runWire(.queued))
        rig.card.stopButton.performClick(nil)
        XCTAssertEqual(rig.transport.stops.count, 1)
    }

    func testStopIsShownOnlyWhileAReviewIsQueuedOrRunning() {
        let rig = makeRig()
        XCTAssertTrue(rig.card.stopButton.isHidden, "no run")
        let shown: [(PerriRunState, Bool)] = [(.queued, true), (.running, true), (.done, false), (.failed, false), (.unknown, false)]
        for (state, stopShown) in shown {
            rig.store.handle(runFrame(runWire(state)))
            rig.card.render()
            XCTAssertEqual(!rig.card.stopButton.isHidden, stopShown, "\(state): Stop")
            XCTAssertEqual(!rig.card.startButton.isHidden, !stopShown, "\(state): Start")
        }
        rig.store.handle(runFrame(nil))
        rig.card.render()
        XCTAssertTrue(rig.card.stopButton.isHidden, "run cleared")
    }
}

// MARK: - A decision card (answering needs a person, twice)

final class PerriDecisionCardGateTests: MouseQueueTestCase {

    private var windows: [NSWindow] = []
    private var keepAlive: [AnyObject] = []

    override func tearDown() {
        for window in windows {
            window.contentView = nil
            window.close()
        }
        windows = []
        keepAlive = []
        super.tearDown()
    }

    private struct Rig {
        let card: PerriDecisionCardView
        let store: PerriDecisionsStore
        let transport: PerriFakeTransport
        let window: NSWindow
        let clock: DSSClock
    }

    private func makeRig(_ decision: PerriDecisionWire, voiceOver: Bool = false, allowsSynthetic: Bool = false,
                         lastResult: PerriAnswerResult? = nil) -> Rig {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 640, height: 520))
        windows.append(window)
        let transport = PerriFakeTransport()
        var counter = 0
        let store = PerriDecisionsStore(transport: transport, makeId: { counter += 1; return "r\(counter)" })
        store.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
        store.handle(listFrame([decision]))
        transport.clear()
        let clock = DSSClock()
        let card = PerriDecisionCardView(decision: decision, host: "kobe", lastResult: lastResult, store: store,
                                         gate: DSS.gate(voiceOver: voiceOver, allowsSynthetic: allowsSynthetic, clock: clock),
                                         timeZone: testZone)
        DSS.host(card, in: window)
        card.layoutSubtreeIfNeeded()
        keepAlive += [transport, store]
        return Rig(card: card, store: store, transport: transport, window: window, clock: clock)
    }

    private func makeCurrent(_ event: NSEvent, file: StaticString = #filePath, line: UInt = #line) {
        _ = NSApplication.shared
        NSApp.postEvent(event, atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)
        XCTAssertEqual(NSApp.currentEvent?.type, event.type, "could not make the event current", file: file, line: line)
    }

    private func pressThroughAccessibility(_ button: NSButton, in window: NSWindow, file: StaticString = #filePath,
                                           line: UInt = #line) {
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: window), file: file, line: line)
        _ = button.accessibilityPerformPress()
    }

    /// A person clicks the card's `index`th answer button now.
    private func clickAnswer(_ rig: Rig, _ index: Int = 0, file: StaticString = #filePath, line: UInt = #line) {
        guard rig.card.answerButtons.indices.contains(index) else {
            return XCTFail("no answer button \(index)", file: file, line: line)
        }
        DSS.humanClick(rig.card.answerButtons[index], in: rig.window, clock: rig.clock)
    }

    /// A person clicks the answer and the confirmation appears; returns its Post button.
    private func openConfirmation(_ rig: Rig, _ index: Int = 0, file: StaticString = #filePath, line: UInt = #line) throws -> PersonPressButton {
        clickAnswer(rig, index, file: file, line: line)
        return try XCTUnwrap(rig.card.postButton, "a person's click shows the confirmation", file: file, line: line)
    }

    /// The default open decision: Perri recommends changes, so the buttons are Request changes then Approve.
    private func openDecision() -> PerriDecisionWire { decisionWire("open-1") }

    private func allButtonTitles(in view: NSView) -> [String] {
        var titles: [String] = []
        for sub in view.subviews {
            if let button = sub as? NSButton { titles.append(button.title) }
            titles += allButtonTitles(in: sub)
        }
        return titles
    }

    // MARK: The buttons

    func testTheButtonsAreTheModelsInTheModelsOrder() {
        let rig = makeRig(openDecision())
        XCTAssertEqual(rig.card.answerButtons.map(\.title), ["Request changes", "Approve without her comments"])
    }

    // MARK: No key shortcut on anything that posts

    private func returnKey(_ rig: Rig) -> NSEvent {
        GestureFixtures.key(in: rig.window, characters: "\r", keyCode: 36, timestamp: rig.clock.now)
    }

    func testNoButtonOnTheCardHasAKeyShortcut() throws {
        let rig = makeRig(openDecision())
        XCTAssertEqual(rig.card.answerButtons.map(\.keyEquivalent), ["", ""])
        let post = try openConfirmation(rig, 0)
        XCTAssertEqual(post.keyEquivalent, "")
        XCTAssertEqual(try XCTUnwrap(rig.card.cancelButton).keyEquivalent, "")
    }

    func testReturnOpensNoConfirmationAndSendsNothing() {
        let rig = makeRig(openDecision())
        XCTAssertFalse(rig.card.performKeyEquivalent(with: returnKey(rig)), "nothing on the card claims Return")
        for button in rig.card.answerButtons {
            XCTAssertFalse(button.performKeyEquivalent(with: returnKey(rig)), button.title)
        }
        XCTAssertNil(rig.card.postButton)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testReturnOnAnArmedConfirmationPostsNothing() throws {
        let rig = makeRig(openDecision())
        let post = try openConfirmation(rig, 0)
        rig.clock.passArmDelay()
        _ = rig.card.performKeyEquivalent(with: returnKey(rig))
        _ = post.performKeyEquivalent(with: returnKey(rig))
        XCTAssertTrue(rig.transport.sentNothing)
        XCTAssertTrue(rig.card.postButton === post, "the confirmation is still waiting for a person")
    }

    // MARK: Sending, and what did not go

    /// A person confirms the card's first answer (Request changes, on the default open decision).
    private func post(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) throws {
        let button = try openConfirmation(rig, 0, file: file, line: line)
        rig.clock.passArmDelay()
        DSS.humanClick(button, in: rig.window, clock: rig.clock)
    }

    func testAfterPostTheCardSaysSendingAndOffersNothingToPressAgain() throws {
        let rig = makeRig(openDecision())
        XCTAssertFalse(rig.card.isSending)
        try post(rig)
        XCTAssertEqual(rig.transport.answers.count, 1, "harness: it went")
        XCTAssertTrue(rig.card.isSending)
        XCTAssertTrue(rig.card.answerButtons.isEmpty)
        XCTAssertNil(rig.card.postButton)
        XCTAssertNil(rig.card.cancelButton)
        XCTAssertEqual(rig.card.statusLabel.stringValue, "Sending\u{2026}")
        XCTAssertFalse(rig.card.statusLabel.isHidden)
        let titles = allButtonTitles(in: rig.card)
        for gone in ["Request changes", "Approve without her comments", "Post"] {
            XCTAssertFalse(titles.contains(gone), "\(gone) in \(titles)")
        }
    }

    func testAnotherCardForADecisionBeingSentHasNoButtonsEither() throws {
        let rig = makeRig(openDecision())
        try post(rig)
        let again = PerriDecisionCardView(decision: openDecision(), host: "kobe", lastResult: nil, store: rig.store,
                                          gate: DSS.gate(clock: rig.clock), timeZone: testZone)
        XCTAssertTrue(again.isSending)
        XCTAssertTrue(again.answerButtons.isEmpty)
        XCTAssertEqual(again.statusLabel.stringValue, "Sending\u{2026}")
    }

    func testAPostThatCouldNotBeSentSaysSoAndBringsTheButtonsBack() throws {
        let rig = makeRig(openDecision())
        rig.transport.accepts = false
        try post(rig)
        XCTAssertFalse(rig.card.isSending)
        XCTAssertEqual(rig.card.statusLabel.stringValue, "Not sent: try again")
        XCTAssertFalse(rig.card.statusLabel.isHidden)
        XCTAssertEqual(rig.card.answerButtons.map(\.title), ["Request changes", "Approve without her comments"])

        rig.transport.accepts = true
        rig.transport.clear()
        try post(rig)
        XCTAssertEqual(rig.transport.answers.count, 1, "the second try goes")
        XCTAssertTrue(rig.card.isSending)
    }

    // MARK: The head

    func testTheCardShowsTheHeadPerriRead() {
        let single = PerriDecisionPrWire(repo: "sample-org/sample-app", number: 6463,
                                         headSha: "1a2b3c4d5e6f7a8b9c0d1a2b3c4d5e6f7a8b9c0d",
                                         title: "Fix referral status filter", author: "sample-author",
                                         changedLines: 418, ci: .success)
        let rig = makeRig(decisionWire("head", prs: [single]))
        let texts = DSS.texts(in: rig.card)
        XCTAssertTrue(texts.contains("418 lines \u{00B7} CI passed \u{00B7} head 1a2b3c4"), "\(texts)")
    }

    func testTheButtonsEqualTheModelsButtonsForOtherDecisionsToo() {
        let decisions = [
            decisionWire("a", recommendation: .approve, answers: [.requestChanges, .approve, .leave]),
            decisionWire("b", recommendation: .comment, answers: [.approve, .leave]),
            decisionWire("c", state: .left, answers: [.requestChanges, .approve]),
            batchWire(),
        ]
        for d in decisions {
            let expected = PerriDecisionCardModel(decision: d, host: "kobe", timeZone: testZone).buttons.map(\.label)
            let rig = makeRig(d)
            XCTAssertEqual(rig.card.answerButtons.map(\.title), expected, d.id)
            XCTAssertFalse(expected.isEmpty, "harness: \(d.id) offers an answer")
        }
    }

    func testThereIsNeverALeaveButton() {
        let rig = makeRig(decisionWire("d", recommendation: .approve, answers: [.approve, .leave]))
        XCTAssertEqual(rig.card.answerButtons.map(\.title), ["Approve"])
        XCTAssertFalse(allButtonTitles(in: rig.card).contains { $0.lowercased().contains("leave") })

        let onlyLeave = makeRig(decisionWire("e", state: .left, answers: [.leave]))
        XCTAssertTrue(onlyLeave.card.answerButtons.isEmpty)
        XCTAssertFalse(allButtonTitles(in: onlyLeave.card).contains { $0.lowercased().contains("leave") })
    }

    func testADecisionNothingCanBeSaidAboutHasNoButtons() {
        let none: [PerriDecisionWire] = [
            decisionWire("discuss", recommendation: .discuss, answers: [.approve, .requestChanges, .leave]),
            decisionWire("skip", recommendation: .skip, answers: [.approve, .requestChanges, .leave]),
            decisionWire("stale", recommendation: .comment, state: .stale, answers: []),
            decisionWire("posting", recommendation: .approve, state: .posting, answered: PerriAnsweredWire(by: macActor, answer: .approve), answers: []),
            decisionWire("posted", recommendation: .approve, state: .posted, answered: PerriAnsweredWire(by: macActor, answer: .approve), answers: []),
        ]
        for d in none {
            XCTAssertTrue(makeRig(d).card.answerButtons.isEmpty, d.id)
        }
    }

    func testALeftDecisionWithAnswersKeepsItsButtons() {
        let rig = makeRig(decisionWire("left", state: .left, answers: [.requestChanges, .approve]))
        XCTAssertEqual(rig.card.answerButtons.map(\.title), ["Request changes", "Approve without her comments"])
    }

    // MARK: What it says

    func testTheStatusLineIsTheModelsStatus() {
        let lost = PerriAnswerResult.answeredElsewhere(by: phoneActor, answer: .approve)
        let rig = makeRig(openDecision(), lastResult: lost)
        XCTAssertEqual(rig.card.statusLabel.stringValue, "Already approved from Sample iPhone")
        XCTAssertFalse(rig.card.statusLabel.isHidden)
    }

    func testAPostedReviewSaysWhoPostedItAndWhen() {
        let posted = decisionWire("p", recommendation: .approve, state: .posted,
                                  answered: PerriAnsweredWire(by: phoneActor, answer: .approve, at: instant(7, 42)), answers: [])
        let rig = makeRig(posted)
        XCTAssertEqual(rig.card.statusLabel.stringValue, "Approved from Sample iPhone \u{00B7} 7:42 am")
    }

    func testWithNothingToSayTheStatusLineIsEmpty() {
        let rig = makeRig(openDecision())
        XCTAssertTrue(rig.card.statusLabel.stringValue.isEmpty || rig.card.statusLabel.isHidden)
    }

    // MARK: Clicking an answer only asks

    func testAPersonsClickOnAnAnswerShowsTheConfirmationAndSendsNothingYet() throws {
        let rig = makeRig(openDecision())
        XCTAssertNil(rig.card.postButton)
        XCTAssertNil(rig.card.confirmationLabel)
        XCTAssertNil(rig.card.cancelButton)

        _ = try openConfirmation(rig, 0)

        XCTAssertNotNil(rig.card.confirmationLabel)
        XCTAssertNotNil(rig.card.cancelButton)
        XCTAssertEqual(rig.card.confirmationLabel?.stringValue, "Request changes on sample-org/sample-app #6463?")
        XCTAssertTrue(rig.transport.sentNothing, "an answer posts to GitHub only once it is confirmed")
    }

    func testTheConfirmationIsTheModelsForThatAnswer() throws {
        let d = openDecision()
        let model = PerriDecisionCardModel(decision: d, host: "kobe", timeZone: testZone)
        for (index, button) in model.buttons.enumerated() {
            let rig = makeRig(d)
            _ = try openConfirmation(rig, index)
            XCTAssertEqual(rig.card.confirmationLabel?.stringValue, model.confirmation(for: button.answer), "\(button.answer)")
        }
    }

    func testApprovingAgainstThePerrisRecommendationAsksAboutThat() throws {
        let rig = makeRig(openDecision())
        _ = try openConfirmation(rig, 1)
        XCTAssertEqual(rig.card.confirmationLabel?.stringValue,
                       "Approve sample-org/sample-app #6463 against Perri's recommendation?")
    }

    func testPostTellsAssistiveTechnologyWhatItWillPost() throws {
        let cases: [(Int, String)] = [
            (0, "Post: Request changes on sample-org/sample-app #6463?"),
            (1, "Post: Approve sample-org/sample-app #6463 against Perri's recommendation?"),
        ]
        for (index, label) in cases {
            let post = try openConfirmation(makeRig(openDecision()), index)
            XCTAssertEqual(post.accessibilityLabel(), label)
        }
    }

    func testABatchConfirmsApprovingThemAll() throws {
        let rig = makeRig(batchWire(count: 3))
        _ = try openConfirmation(rig, 0)
        XCTAssertEqual(rig.card.confirmationLabel?.stringValue, "Approve these 3 PRs on GitHub as you?")
    }

    func testAKeyPressOnAnAnswerAlsoShowsTheConfirmation() throws {
        let rig = makeRig(openDecision())
        let button = rig.card.answerButtons[0]
        button.whileHandling(DSS.space(in: rig.window, clock: rig.clock)) { button.performClick(nil) }
        XCTAssertNotNil(rig.card.postButton)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAnAccessibilityPressWithVoiceOverOnShowsTheConfirmation() {
        let rig = makeRig(openDecision(), voiceOver: true)
        pressThroughAccessibility(rig.card.answerButtons[0], in: rig.window)
        XCTAssertNotNil(rig.card.postButton)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAnAppControlClickOnAnAnswerShowsNoConfirmation() throws {
        let rig = makeRig(openDecision(), voiceOver: true)
        let marked = try GestureFixtures.marked(DSS.click(in: rig.window, clock: rig.clock))
        XCTAssertTrue(SyntheticInputGate.isSynthetic(marked), "harness: app-control marked it")
        let button = rig.card.answerButtons[0]
        button.whileHandling(marked) { button.performClick(nil) }
        XCTAssertNil(rig.card.postButton)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAClickThatLooksHumanWhileAppControlRunsARequestShowsNoConfirmation() {
        let rig = makeRig(openDecision(), voiceOver: true)
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        clickAnswer(rig, 0)
        XCTAssertNil(rig.card.postButton)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAStaleClickOnAnAnswerShowsNoConfirmation() {
        let rig = makeRig(openDecision())
        let old = GestureFixtures.mouse(.leftMouseUp, in: rig.window, timestamp: rig.clock.now - 10)
        let button = rig.card.answerButtons[0]
        button.whileHandling(old) { button.performClick(nil) }
        XCTAssertNil(rig.card.postButton)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAnAccessibilityPressOnAnAnswerWithVoiceOverOffShowsNoConfirmation() {
        let rig = makeRig(openDecision(), voiceOver: false)
        pressThroughAccessibility(rig.card.answerButtons[0], in: rig.window)
        XCTAssertNil(rig.card.postButton)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAProgrammaticClickOnAnAnswerShowsNoConfirmationEvenRightAfterAPersonClickedInTheWindow() {
        let rig = makeRig(openDecision())
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
        rig.card.answerButtons[0].performClick(nil)
        XCTAssertNil(rig.card.postButton)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    // MARK: The confirmation's Post

    func testPostAfterTheArmDelaySendsExactlyOneAnswerForThatDecisionAndAnswer() throws {
        let rig = makeRig(openDecision())
        let post = try openConfirmation(rig, 0)   // Request changes
        rig.clock.passArmDelay()
        DSS.humanClick(post, in: rig.window, clock: rig.clock)
        XCTAssertEqual(rig.transport.answers.count, 1)
        XCTAssertEqual(rig.transport.answers.first?.decision, "open-1")
        XCTAssertEqual(rig.transport.answers.first?.answer, .requestChanges)
    }

    func testPostSendsTheAnswerOfTheButtonThatWasClicked() throws {
        let rig = makeRig(openDecision())
        let post = try openConfirmation(rig, 1)   // Approve (without her comments)
        rig.clock.passArmDelay()
        DSS.humanClick(post, in: rig.window, clock: rig.clock)
        XCTAssertEqual(rig.transport.answers.map(\.answer), [.approve])
        XCTAssertEqual(rig.transport.answers.map(\.decision), ["open-1"])
    }

    func testPostForABatchSendsApproveForTheBatch() throws {
        let rig = makeRig(batchWire("batch-1"))
        let post = try openConfirmation(rig, 0)
        rig.clock.passArmDelay()
        DSS.humanClick(post, in: rig.window, clock: rig.clock)
        XCTAssertEqual(rig.transport.answers.map(\.decision), ["batch-1"])
        XCTAssertEqual(rig.transport.answers.map(\.answer), [.approve])
    }

    func testAPostBeforeTheArmDelaySendsNothing() throws {
        let rig = makeRig(openDecision())
        let post = try openConfirmation(rig, 0)
        DSS.humanClick(post, in: rig.window, clock: rig.clock)
        rig.clock.advance(PersonGate.armDelay - 0.1)
        DSS.humanClick(post, in: rig.window, clock: rig.clock)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testTheSecondClickOfADoubleClickDoesNotPostEvenAfterTheDelay() throws {
        let rig = makeRig(openDecision())
        let post = try openConfirmation(rig, 0)
        rig.clock.passArmDelay()
        DSS.humanClick(post, in: rig.window, clickCount: 2, clock: rig.clock)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAnAppControlClickOnPostDoesNothing() throws {
        let rig = makeRig(openDecision(), voiceOver: true)
        let post = try openConfirmation(rig, 0)
        rig.clock.passArmDelay()
        let marked = try GestureFixtures.marked(DSS.click(in: rig.window, clock: rig.clock))
        post.whileHandling(marked) { post.performClick(nil) }
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAnAccessibilityPressOnPostWithVoiceOverOffDoesNothing() throws {
        let rig = makeRig(openDecision(), voiceOver: false)
        let post = try openConfirmation(rig, 0)
        rig.clock.passArmDelay()
        pressThroughAccessibility(post, in: rig.window)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAnAccessibilityPressOnPostWithVoiceOverOnPostsOnceItIsArmed() throws {
        let rig = makeRig(openDecision(), voiceOver: true)
        let post = try openConfirmation(rig, 0)
        rig.clock.passArmDelay()
        pressThroughAccessibility(post, in: rig.window)
        XCTAssertEqual(rig.transport.answers.count, 1)
    }

    func testAClickThatLooksHumanWhileAppControlRunsARequestDoesNotPost() throws {
        let rig = makeRig(openDecision(), voiceOver: true)
        let post = try openConfirmation(rig, 0)
        rig.clock.passArmDelay()
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        DSS.humanClick(post, in: rig.window, clock: rig.clock)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAStaleClickOnPostDoesNothing() throws {
        let rig = makeRig(openDecision())
        let post = try openConfirmation(rig, 0)
        rig.clock.passArmDelay()
        let old = GestureFixtures.mouse(.leftMouseUp, in: rig.window, timestamp: rig.clock.now - 10)
        post.whileHandling(old) { post.performClick(nil) }
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testTheSamePostClickedTwiceSendsOnceAndTheConfirmationCloses() throws {
        let rig = makeRig(openDecision())
        let post = try openConfirmation(rig, 0)
        rig.clock.passArmDelay()
        DSS.humanClick(post, in: rig.window, clock: rig.clock)
        DSS.humanClick(post, in: rig.window, clock: rig.clock)
        XCTAssertEqual(rig.transport.answers.count, 1)
        XCTAssertNil(rig.card.postButton, "the confirmation closes after sending")
        XCTAssertNil(rig.card.confirmationLabel)
        XCTAssertNil(rig.card.cancelButton)
    }

    func testCancelClosesTheConfirmationAndSendsNothing() throws {
        let rig = makeRig(openDecision())
        _ = try openConfirmation(rig, 0)
        let cancel = try XCTUnwrap(rig.card.cancelButton)
        rig.clock.passArmDelay()
        cancel.performClick(nil)
        XCTAssertNil(rig.card.postButton)
        XCTAssertNil(rig.card.confirmationLabel)
        XCTAssertNil(rig.card.cancelButton)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAfterCancellingAnotherAnswerCanBeConfirmed() throws {
        let rig = makeRig(openDecision())
        _ = try openConfirmation(rig, 0)
        try XCTUnwrap(rig.card.cancelButton).performClick(nil)
        let post = try openConfirmation(rig, 1)
        rig.clock.passArmDelay()
        DSS.humanClick(post, in: rig.window, clock: rig.clock)
        XCTAssertEqual(rig.transport.answers.map(\.answer), [.approve])
    }

    // MARK: The draft is plain text

    private let markdownDraft = PerriDraftWire(
        event: .approve, body: "See [link](https://example.com/x) and <b>bold</b>.",
        comments: [PerriDraftCommentWire(path: "app/A.php", line: 3, side: "right", body: "<i>x</i> and [y](z)")])

    func testTheDraftIsShownAsThePlainTextTheModelGives() {
        let d = decisionWire("draft", draft: markdownDraft)
        let expected = PerriDecisionCardModel(decision: d, host: "kobe", timeZone: testZone).draftText
        let rig = makeRig(d)
        XCTAssertNotNil(expected, "harness")
        XCTAssertEqual(rig.card.draftTextView.string, expected)
    }

    func testTheDraftCanBeSelectedAndCopiedButNotEdited() {
        let rig = makeRig(decisionWire("draft", draft: markdownDraft))
        XCTAssertFalse(rig.card.draftTextView.isEditable)
        XCTAssertTrue(rig.card.draftTextView.isSelectable)
    }

    func testTheDraftIsInAMonospacedFont() throws {
        let rig = makeRig(decisionWire("draft", draft: markdownDraft))
        let font = try XCTUnwrap(rig.card.draftTextView.font)
        XCTAssertTrue(font.isFixedPitch || font.fontDescriptor.symbolicTraits.contains(.monoSpace), "\(font)")
    }

    func testMarkdownAndHTMLInTheDraftAreShownAsTheCharactersThemselves() {
        let rig = makeRig(decisionWire("draft", draft: markdownDraft))
        let text = rig.card.draftTextView.string
        XCTAssertTrue(text.contains("[link](https://example.com/x)"), text)
        XCTAssertTrue(text.contains("<b>bold</b>"), text)
        XCTAssertTrue(text.contains("<i>x</i> and [y](z)"), text)
    }

    func testNothingInTheDraftIsALinkAndNoLinkIsCreatedLater() throws {
        let rig = makeRig(decisionWire("draft", draft: markdownDraft))
        let storage = try XCTUnwrap(rig.card.draftTextView.textStorage)
        XCTAssertGreaterThan(storage.length, 0, "harness: there is text")
        var links = 0
        storage.enumerateAttribute(.link, in: NSRange(location: 0, length: storage.length)) { value, _, _ in
            if value != nil { links += 1 }
        }
        XCTAssertEqual(links, 0)
    }

    func testHiddenCommentsMentionsAndImagesAreShownAsTypedWithNoLinkOrAttachment() throws {
        let body = "Looks fine.\n<!-- secret -->\n@sample-reviewer please look.\n![x](https://example.com/y.png)"
        let rig = makeRig(decisionWire("draft", draft: PerriDraftWire(event: .approve, body: body)))
        XCTAssertEqual(rig.card.draftTextView.string, body)
        let storage = try XCTUnwrap(rig.card.draftTextView.textStorage)
        let whole = NSRange(location: 0, length: storage.length)
        for key in [NSAttributedString.Key.link, .attachment] {
            var found = 0
            storage.enumerateAttribute(key, in: whole) { value, _, _ in
                if value != nil { found += 1 }
            }
            XCTAssertEqual(found, 0, key.rawValue)
        }
    }
}

// MARK: - The pane (one card per decision)

final class PerriDecisionsPaneGateTests: MouseQueueTestCase {

    private var windows: [NSWindow] = []
    private var keepAlive: [AnyObject] = []

    override func tearDown() {
        for window in windows {
            window.contentView = nil
            window.close()
        }
        windows = []
        keepAlive = []
        super.tearDown()
    }

    private struct Rig {
        let pane: PerriDecisionsPaneView
        let store: PerriDecisionsStore
        let transport: PerriFakeTransport
        let window: NSWindow
        let clock: DSSClock
        let doneExpanded: PerriDoneExpanded
    }

    private func makeRig(_ decisions: [PerriDecisionWire],
                         doneExpanded: PerriDoneExpanded = PerriDoneExpanded()) -> Rig {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 640, height: 900))
        windows.append(window)
        let transport = PerriFakeTransport()
        var counter = 0
        let store = PerriDecisionsStore(transport: transport, makeId: { counter += 1; return "r\(counter)" })
        store.connectionChanged(connected: true, decisionsSupported: true, runSupported: true)
        store.handle(listFrame(decisions))
        transport.clear()
        let clock = DSSClock()
        let pane = PerriDecisionsPaneView(store: store, gate: DSS.gate(clock: clock), host: "kobe", queueWaiting: 3,
                                          timeZone: testZone, doneExpanded: doneExpanded)
        DSS.host(pane, in: window)
        pane.layoutSubtreeIfNeeded()
        DSS.pump()
        keepAlive += [transport, store]
        return Rig(pane: pane, store: store, transport: transport, window: window, clock: clock,
                   doneExpanded: doneExpanded)
    }

    /// The decisions whose cards can be seen in the pane, top to bottom.
    private func onScreen(_ rig: Rig) -> [String] {
        func cards(in view: NSView) -> [PerriDecisionCardView] {
            if let card = view as? PerriDecisionCardView { return card.isHiddenOrHasHiddenAncestor ? [] : [card] }
            let subviews = (view as? NSStackView)?.arrangedSubviews ?? view.subviews
            return subviews.flatMap { cards(in: $0) }
        }
        return cards(in: rig.pane).map(\.decision.id)
    }

    private func clickDone(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertFalse(rig.pane.doneButton.isHiddenOrHasHiddenAncestor, "there is a Done button to click",
                       file: file, line: line)
        rig.pane.doneButton.performClick(nil)
        DSS.pump()
        rig.pane.layoutSubtreeIfNeeded()
    }

    /// One decision in each state that is finished.
    private var finished: [PerriDecisionWire] {
        [decisionOn("posted", 201, state: .posted, answers: []),
         decisionOn("github", 202, state: .answeredOnGithub, answers: []),
         decisionOn("stale", 203, state: .stale, answers: [])]
    }

    /// Two open decisions on different PRs, "a" (#101) and "b" (#102).
    private func decisionOn(_ id: String, _ number: Int, reasoning: String = "", state: PerriDecisionState = .open,
                            answers: [PerriAnswer] = [.requestChanges, .approve, .leave],
                            offeredAtMs: Int64 = 0) -> PerriDecisionWire {
        let pr = PerriDecisionPrWire(repo: "sample-org/sample-app", number: number, title: "Sample change \(number)",
                                     author: "sample-author")
        return decisionWire(id, prs: [pr], state: state, answers: answers, reasoning: reasoning, offeredAtMs: offeredAtMs)
    }

    private var a: PerriDecisionWire { decisionOn("a", 101) }
    private var b: PerriDecisionWire { decisionOn("b", 102) }

    private func list(_ rig: Rig, _ decisions: [PerriDecisionWire]) {
        rig.store.handle(listFrame(decisions))
        DSS.pump()
    }

    /// The card on screen now for the decision `id`.
    private func card(_ rig: Rig, _ id: String, file: StaticString = #filePath,
                      line: UInt = #line) throws -> PerriDecisionCardView {
        let card = try XCTUnwrap(rig.pane.decisionCards.first { $0.decision.id == id }, "no card for \(id)",
                                 file: file, line: line)
        XCTAssertTrue(card.window === rig.window, "the card for \(id) is on screen", file: file, line: line)
        return card
    }

    private func openConfirmation(_ rig: Rig, _ id: String, _ index: Int = 0, file: StaticString = #filePath,
                                  line: UInt = #line) throws -> PersonPressButton {
        let shown = try card(rig, id, file: file, line: line)
        let answer = try XCTUnwrap(shown.answerButtons.indices.contains(index) ? shown.answerButtons[index] : nil,
                                   "no answer button \(index) on \(id)", file: file, line: line)
        DSS.humanClick(answer, in: rig.window, clock: rig.clock)
        return try XCTUnwrap(shown.postButton, "a confirmation on \(id)", file: file, line: line)
    }

    private func press(_ post: PersonPressButton, _ rig: Rig) {
        rig.clock.passArmDelay()
        DSS.humanClick(post, in: rig.window, clock: rig.clock)
        DSS.pump()
    }

    /// A person's click on `post` whose action runs at once: no highlight and no run-loop turn, so the pane cannot
    /// rebuild between a list the store has just taken and the action.
    private func pressAtOnce(_ post: PersonPressButton, _ rig: Rig) {
        post.whileHandling(DSS.click(in: rig.window, clock: rig.clock)) {
            _ = post.sendAction(post.action, to: post.target)
        }
    }

    func testThereIsACardPerDecisionInTheOrderShown() {
        let rig = makeRig([decisionOn("done", 100, state: .posted, answers: []), a, b])
        clickDone(rig)
        XCTAssertEqual(rig.pane.decisionCards.map(\.decision.id), ["a", "b", "done"])
        list(rig, [b])
        XCTAssertEqual(rig.pane.decisionCards.map(\.decision.id), ["b"])
    }

    // MARK: Finished decisions fold into "Done (N)"

    func testFinishedDecisionsStartFoldedBehindADoneButtonThatCountsThem() {
        let rig = makeRig(finished + [a, b])

        XCTAssertEqual(rig.pane.decisionCards.map(\.decision.id), ["a", "b"])
        XCTAssertEqual(onScreen(rig), ["a", "b"])
        XCTAssertFalse(rig.pane.doneButton.isHiddenOrHasHiddenAncestor)
        XCTAssertTrue(rig.pane.doneButton.window === rig.window)
        XCTAssertEqual(rig.pane.doneButton.title, "Done (3)")
    }

    func testWithOnlyFinishedDecisionsTheDoneButtonIsStillThere() {
        let rig = makeRig(finished)

        XCTAssertEqual(onScreen(rig), [])
        XCTAssertFalse(rig.pane.doneButton.isHiddenOrHasHiddenAncestor)
        XCTAssertEqual(rig.pane.doneButton.title, "Done (3)")
    }

    func testClickingDoneShowsTheFinishedCardsAfterTheOthersAndClickingAgainHidesThem() {
        let rig = makeRig(finished + [a, b])
        let done = rig.store.decisions.map(\.id).filter { $0 != "a" && $0 != "b" }

        clickDone(rig)
        XCTAssertEqual(rig.pane.decisionCards.map(\.decision.id), ["a", "b"] + done)
        XCTAssertEqual(onScreen(rig), ["a", "b"] + done)
        XCTAssertEqual(rig.pane.doneButton.title, "Done (3)")

        clickDone(rig)
        XCTAssertEqual(rig.pane.decisionCards.map(\.decision.id), ["a", "b"])
        XCTAssertEqual(onScreen(rig), ["a", "b"])
    }

    func testWithNothingFinishedThereIsNoDoneButton() {
        let rig = makeRig([a, b])
        XCTAssertTrue(rig.pane.doneButton.isHidden)

        list(rig, [a, decisionOn("b", 102, state: .posted, answers: [])])
        XCTAssertFalse(rig.pane.doneButton.isHidden)
        XCTAssertEqual(rig.pane.doneButton.title, "Done (1)")

        list(rig, [a])
        XCTAssertTrue(rig.pane.doneButton.isHidden)
    }

    func testDecisionsThatAreNotFinishedStayShown() {
        let rig = makeRig([a, decisionOn("posting", 301, state: .posting, answers: []),
                           decisionOn("notPosted", 302, state: .notPosted), decisionOn("left", 303, state: .left),
                           decisionOn("unknown", 304, state: .unknown, answers: [])])

        XCTAssertEqual(onScreen(rig), rig.store.decisions.map(\.id))
        XCTAssertEqual(rig.pane.decisionCards.count, 5)
        XCTAssertTrue(rig.pane.doneButton.isHidden)
    }

    func testADecisionThatFinishesFoldsAway() {
        let rig = makeRig([a, b])
        list(rig, [a, decisionOn("b", 102, state: .posted, answers: [])])

        XCTAssertEqual(onScreen(rig), ["a"])
        XCTAssertEqual(rig.pane.doneButton.title, "Done (1)")
    }

    func testDoneStaysOpenWhenTheListChanges() {
        let rig = makeRig(finished + [a, b])
        clickDone(rig)

        list(rig, finished + [a, decisionOn("b", 102, state: .posted, answers: [])])

        XCTAssertEqual(rig.pane.doneButton.title, "Done (4)")
        XCTAssertEqual(rig.pane.decisionCards.count, 5)
        XCTAssertEqual(onScreen(rig).count, 5)
        XCTAssertEqual(onScreen(rig).first, "a")
    }

    func testAPaneMadeAgainOpensAsDoneWasLeft() {
        let first = makeRig(finished + [a])
        clickDone(first)

        let second = makeRig(finished + [a], doneExpanded: first.doneExpanded)
        XCTAssertEqual(onScreen(second).count, 4)

        clickDone(second)
        let third = makeRig(finished + [a], doneExpanded: first.doneExpanded)
        XCTAssertEqual(onScreen(third), ["a"])
    }

    // MARK: A confirmation belongs to its decision

    func testAnOpenConfirmationClosesWhenItsDecisionChanges() throws {
        let rig = makeRig([a, b])
        let stalePost = try openConfirmation(rig, "a")
        list(rig, [decisionOn("a", 101, reasoning: "Read again."), b])

        let now = try card(rig, "a")
        XCTAssertNil(now.postButton)
        XCTAssertNil(now.confirmationLabel)
        XCTAssertFalse(now.answerButtons.isEmpty, "it can be answered afresh")
        press(stalePost, rig)
        XCTAssertTrue(rig.transport.sentNothing, "the old confirmation posts nothing")
    }

    func testAnOpenConfirmationClosesWhenItsDecisionGoesStale() throws {
        let rig = makeRig([a, b])
        let stalePost = try openConfirmation(rig, "a")
        list(rig, [decisionOn("a", 101, state: .stale, answers: []), b])
        clickDone(rig)

        let now = try card(rig, "a")
        XCTAssertNil(now.postButton)
        XCTAssertNil(now.confirmationLabel)
        XCTAssertTrue(now.answerButtons.isEmpty)
        XCTAssertEqual(now.statusLabel.stringValue, "Changed since Perri read it")
        press(stalePost, rig)
        XCTAssertTrue(rig.transport.sentNothing)
    }

    func testAnOpenConfirmationStaysWhileAnotherDecisionChanges() throws {
        let rig = makeRig([a, b])
        _ = try openConfirmation(rig, "a")
        list(rig, [a, decisionOn("b", 102, reasoning: "Read again.")])
        list(rig, [a])

        let post = try XCTUnwrap(try card(rig, "a").postButton)
        press(post, rig)
        XCTAssertEqual(rig.transport.answers.map(\.decision), ["a"])
    }

    func testTwoDecisionsKeepTheirOwnConfirmations() throws {
        let rig = makeRig([a, b])
        let postA = try openConfirmation(rig, "a", 0)
        XCTAssertNil(try card(rig, "b").postButton, "b was not asked")
        _ = try openConfirmation(rig, "b", 1)

        XCTAssertEqual(try card(rig, "a").confirmationLabel?.stringValue,
                       "Request changes on sample-org/sample-app #101?")
        XCTAssertEqual(try card(rig, "b").confirmationLabel?.stringValue,
                       "Approve sample-org/sample-app #102 against Perri's recommendation?")

        press(postA, rig)
        XCTAssertEqual(rig.transport.answers.map(\.decision), ["a"])
        XCTAssertEqual(rig.transport.answers.map(\.answer), [.requestChanges])

        let postB = try XCTUnwrap(try card(rig, "b").postButton, "b's confirmation is still open")
        press(postB, rig)
        XCTAssertEqual(rig.transport.answers.map(\.decision), ["a", "b"])
        XCTAssertEqual(rig.transport.answers.map(\.answer), [.requestChanges, .approve])
    }

    // MARK: Post answers only what is on screen

    func testPostOnAReviewThatChangedBeforeTheCardWasRebuiltSendsNothingAndSaysSo() throws {
        let rig = makeRig([reviewWire(), b])
        let post = try openConfirmation(rig, "d1")
        let shown = try card(rig, "d1")
        rig.clock.passArmDelay()

        rig.store.handle(listFrame([reviewWire(body: "Rewritten since."), b]))
        XCTAssertTrue(try card(rig, "d1") === shown, "harness: the pane has not rebuilt yet")
        XCTAssertTrue(shown.postButton === post, "harness: the confirmation is still on screen")
        pressAtOnce(post, rig)

        XCTAssertTrue(rig.transport.sentNothing, "the operator never saw this review")
        XCTAssertNil(shown.postButton)
        XCTAssertNil(shown.confirmationLabel)
        XCTAssertEqual(shown.statusLabel.stringValue, changedLine)
        XCTAssertFalse(shown.statusLabel.isHidden)

        DSS.pump()
        let now = try card(rig, "d1")
        XCTAssertTrue(now.draftTextView.string.contains("Rewritten since."), now.draftTextView.string)
        XCTAssertEqual(now.statusLabel.stringValue, changedLine)
        XCTAssertFalse(now.statusLabel.isHidden)
        XCTAssertNil(now.postButton, "it has to be asked again")

        press(try openConfirmation(rig, "d1"), rig)
        XCTAssertEqual(rig.transport.answers.map(\.decision), ["d1"], "what is now shown can be posted")
    }

    func testPostOnAnUnchangedReviewSendsEvenIfAListHasJustArrived() throws {
        let lists: [(String, [PerriDecisionWire])] = [
            ("the same list again", [reviewWire(), b]),
            ("another decision changed", [reviewWire(), decisionOn("b", 102, reasoning: "Read again.")]),
            ("another decision gone", [reviewWire()]),
        ]
        for (what, list) in lists {
            let rig = makeRig([reviewWire(), b])
            let post = try openConfirmation(rig, "d1")
            rig.clock.passArmDelay()
            rig.store.handle(listFrame(list))
            pressAtOnce(post, rig)

            XCTAssertEqual(rig.transport.answers.map(\.decision), ["d1"], what)
            XCTAssertEqual(try card(rig, "d1").statusLabel.stringValue, "Sending\u{2026}", what)
        }
    }

    func testPostForABatchSendsNothingIfAnyOneMemberChanged() throws {
        let heads = ["aaaaaaa", "bbbbbbb", "ccccccc"]
        for changed in heads.indices {
            var moved = heads
            moved[changed] = "ddddddd"
            let rig = makeRig([headedBatch(heads)])
            let post = try openConfirmation(rig, "batch")
            rig.clock.passArmDelay()
            rig.store.handle(listFrame([headedBatch(moved)]))
            pressAtOnce(post, rig)

            XCTAssertTrue(rig.transport.sentNothing, "member \(changed)")
            XCTAssertEqual(try card(rig, "batch").statusLabel.stringValue, changedLine, "member \(changed)")
        }

        let rig = makeRig([headedBatch(heads)])
        let post = try openConfirmation(rig, "batch")
        rig.clock.passArmDelay()
        rig.store.handle(listFrame([headedBatch(heads)]))
        pressAtOnce(post, rig)
        XCTAssertEqual(rig.transport.answers.map(\.decision), ["batch"], "an unchanged batch posts")
    }

    // MARK: Sending and its replies

    func testACardBeingSentHasNoButtonsEvenWhenItIsRebuiltUntilTheListSaysPosting() throws {
        let rig = makeRig([a, b])
        press(try openConfirmation(rig, "a"), rig)

        XCTAssertTrue(try card(rig, "a").isSending)
        XCTAssertTrue(try card(rig, "a").answerButtons.isEmpty)
        XCTAssertNil(try card(rig, "a").postButton)
        XCTAssertFalse(try card(rig, "b").answerButtons.isEmpty, "the other can still be answered")

        list(rig, [decisionOn("a", 101, reasoning: "Read again."), b])
        XCTAssertTrue(try card(rig, "a").answerButtons.isEmpty)
        XCTAssertEqual(try card(rig, "a").statusLabel.stringValue, "Sending\u{2026}")

        rig.store.handle(answerResultFrame(rig.transport.answers[0].request, "a", .accepted))
        DSS.pump()
        XCTAssertTrue(try card(rig, "a").answerButtons.isEmpty, "accepted is not yet posted")
        XCTAssertEqual(try card(rig, "a").statusLabel.stringValue, "Sending\u{2026}")

        list(rig, [decisionOn("a", 101, state: .posting, answers: []), b])
        XCTAssertEqual(try card(rig, "a").statusLabel.stringValue, "Posting\u{2026}")
    }

    func testEachRefusalShowsItsLineAndBringsTheButtonsBack() throws {
        let cases: [(PerriAnswerResult, String)] = [
            (.notOffered, "Not posted: that answer is no longer offered"),
            (.stale, "Not posted: changed since Perri read it"),
            (.notOpen, "Not posted: this decision is no longer open"),
            (.unknown, "Unknown reply: check it on GitHub"),
            (.saveFailed, "Could not post: try again"),
            (.notOperatorApp, "Could not post: try again"),
            (.answeredElsewhere(by: phoneActor, answer: .approve), "Already approved from Sample iPhone"),
        ]
        for (refusal, words) in cases {
            let rig = makeRig([a])
            press(try openConfirmation(rig, "a"), rig)
            rig.store.handle(answerResultFrame(rig.transport.answers[0].request, "a", refusal))
            DSS.pump()

            let now = try card(rig, "a")
            XCTAssertFalse(now.isSending, "\(refusal)")
            XCTAssertEqual(now.statusLabel.stringValue, words, "\(refusal)")
            XCTAssertFalse(now.statusLabel.isHidden, "\(refusal)")
            XCTAssertFalse(now.answerButtons.isEmpty, "\(refusal)")
        }
    }

    func testTheSameRefusalTwiceRunningStillEndsSendingTheSecondTime() throws {
        let rig = makeRig([a])
        for attempt in 0 ..< 2 {
            press(try openConfirmation(rig, "a"), rig)
            XCTAssertEqual(rig.transport.answers.count, attempt + 1, "attempt \(attempt) went")
            rig.store.handle(answerResultFrame(rig.transport.answers[attempt].request, "a", .saveFailed))
            DSS.pump()
            XCTAssertEqual(try card(rig, "a").statusLabel.stringValue, "Could not post: try again", "attempt \(attempt)")
            XCTAssertFalse(try card(rig, "a").answerButtons.isEmpty, "attempt \(attempt)")
        }
    }

    // MARK: Losing the daemon

    func testAfterADisconnectThePaneSaysNotConnectedAndShowsNoDecisions() {
        let rig = makeRig([a, b])
        rig.store.connectionChanged(connected: false, decisionsSupported: false, runSupported: false)
        DSS.pump()
        XCTAssertEqual(rig.pane.reviewCard.headlineLabel.stringValue, "Perri on kobe \u{00B7} Not connected")
        XCTAssertTrue(rig.pane.reviewCard.startButton.isHidden)
        XCTAssertTrue(rig.pane.decisionCards.isEmpty)
    }
}

// MARK: - No key shortcut anywhere in Perri's cards

/// A fitness function beside the behaviour tests above: Return must never reach a control that posts, including one
/// added later, so the Perri views declare no key handling of their own at all.
final class PerriNoKeyShortcutScanTests: XCTestCase {

    /// A key equivalent given anything but the empty string, or any other way of taking a key.
    private static let pattern = [
        #"keyEquivalent *(=(?!=)|:) *(?!"")[^ ]"#, "performKeyEquivalent", #"\.keyboardShortcut\("#,
        "defaultAction", "defaultButtonCell", "keyDown",
    ].joined(separator: "|")

    private func matches(_ text: String) throws -> Bool {
        let regex = try NSRegularExpression(pattern: Self.pattern)
        return regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) != nil
    }

    func testTheScanSeesAShortcutAndNotAnEmptyOne() throws {
        XCTAssertTrue(try matches(#"b.keyEquivalent = "\r""#))
        XCTAssertTrue(try matches(#"b.keyEquivalent = isFirst ? "\r" : """#))
        XCTAssertTrue(try matches(#"override func performKeyEquivalent(with event: NSEvent) -> Bool {"#))
        XCTAssertFalse(try matches(#"b.keyEquivalent = """#))
        XCTAssertFalse(try matches(#"if b.keyEquivalent == "x" {"#))
    }

    func testNoPerriViewDeclaresAKeyShortcut() throws {
        // …/macOS/NostromoTests/PerriCardGateTests.swift -> …/macOS/Nostromo/UI/Perri
        let folder = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Nostromo/UI/Perri")
        let files = try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil)
            .filter { $0.pathExtension == "swift" }
        let names = Set(files.map(\.lastPathComponent))
        XCTAssertTrue(names.isSuperset(of: ["PerriDecisionCardView.swift", "PerriDecisionsPaneView.swift",
                                            "PerriReviewCardView.swift"]), "the scan must see the views: \(names)")
        for file in files {
            let lines = try String(contentsOf: file, encoding: .utf8).components(separatedBy: "\n")
            for (index, line) in lines.enumerated() {
                guard try matches(line) else { continue }
                XCTFail("\(file.lastPathComponent):\(index + 1) takes a key: \(line.trimmingCharacters(in: .whitespaces))")
            }
        }
    }
}

// MARK: - Every request carries the operator nonce

final class PerriOperatorNonceTests: XCTestCase {

    func testAnAnswerCarriesTheOperatorNonce() throws {
        let sent = try PerriGoldenFiles.encoded(
            ClientPerriDecisionAnswer(requestId: "r1", decisionId: "d1", answer: .approve, operatorNonce: "nonce-9"))
        XCTAssertEqual(sent["operator_nonce"] as? String, "nonce-9")
        XCTAssertEqual(sent["type"] as? String, "perri_decision_answer")
        XCTAssertEqual(sent["decision_id"] as? String, "d1")
        XCTAssertEqual(sent["answer"] as? String, "approve")
    }

    func testAStartCarriesTheOperatorNonce() throws {
        let sent = try PerriGoldenFiles.encoded(ClientPerriRunStart(requestId: "r1", operatorNonce: "nonce-9"))
        XCTAssertEqual(sent["operator_nonce"] as? String, "nonce-9")
        XCTAssertEqual(sent["type"] as? String, "perri_run_start")
    }

    func testWithNoConnectionAndSoNoNonceNothingIsSent() {
        let client = NostromodClient(socketPath: "/dev/null")
        XCTAssertFalse(client.perriDecisionAnswer(requestId: "r1", decisionId: "d1", answer: .approve))
        XCTAssertFalse(client.perriRunStart(requestId: "r1"))
    }
}
