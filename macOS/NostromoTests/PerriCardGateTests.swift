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
//      `PersonGate.armDelay`, ignores the second click of a double-click, and closes once it has sent.
//   4. The draft is plain text: what Perri wrote is shown character for character, never as markdown or links.
//   5. Every request that changes anything carries the operator nonce; without one nothing is sent.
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
                          answers: [PerriAnswer] = [.requestChanges, .approve, .leave]) -> PerriDecisionWire {
    let single = PerriDecisionPrWire(repo: "sample-org/sample-app", number: 6463, title: "Fix referral status filter",
                                     author: "sample-author", changedLines: 418, ci: .success)
    return PerriDecisionWire(id: id, kind: kind, prs: prs ?? [single], recommendation: recommendation, draft: draft,
                             state: state, answered: answered, answers: answers)
}

private func batchWire(_ id: String = "batch", count: Int = 3) -> PerriDecisionWire {
    let members = (0 ..< count).map {
        PerriDecisionPrWire(repo: "sample-org/sample-app", number: 7000 + $0, title: "Bump package \($0)", author: "bot")
    }
    return decisionWire(id, kind: .batch, prs: members, recommendation: .approve, answers: [.approve, .leave])
}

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
        store.answer(decisionId: "d1", answer: .approve, gesture: .click)
        XCTAssertEqual(transport.answers.count, 1)
        XCTAssertEqual(transport.answers.first?.decision, "d1")
        XCTAssertEqual(transport.answers.first?.answer, .approve)
        XCTAssertFalse(transport.answers.first?.request.isEmpty ?? true)
    }

    func testAnAnswerWithoutAPersonSendsNothing() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        transport.clear()
        store.answer(decisionId: "d1", answer: .approve, gesture: nil)
        store.answer(decisionId: "d1", answer: .requestChanges, gesture: nil)
        XCTAssertTrue(transport.sentNothing)
    }

    func testLeaveAndAnAnswerNobodyKnowsAreNeverSentFromThisMac() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        transport.clear()
        for gesture in [SharingGesture.click, .key, .voiceover] {
            store.answer(decisionId: "d1", answer: .leave, gesture: gesture)
            store.answer(decisionId: "d1", answer: .unknown, gesture: gesture)
        }
        XCTAssertTrue(transport.sentNothing)
    }

    func testAnAnswerResultLandsAgainstItsDecision() {
        connect()
        store.handle(listFrame([decisionWire("d1"), decisionWire("d2")]))
        store.answer(decisionId: "d1", answer: .approve, gesture: .click)
        let lost = PerriAnswerResult.answeredElsewhere(by: phoneActor, answer: .requestChanges)
        store.handle(answerResultFrame(transport.answers[0].request, "d1", lost))
        XCTAssertEqual(store.lastResults["d1"], lost)
        XCTAssertNil(store.lastResults["d2"])
    }

    func testAResultStaysWhileTheDecisionIsStillOpenOrLeft() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        store.answer(decisionId: "d1", answer: .approve, gesture: .click)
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
            s.answer(decisionId: "d1", answer: .approve, gesture: .click)
            s.handle(answerResultFrame(t.answers[0].request, "d1", .answeredElsewhere(by: phoneActor, answer: .approve)))
            XCTAssertNotNil(s.lastResults["d1"], "harness")

            s.handle(listFrame([decisionWire("d1", state: state, answers: [])]))
            XCTAssertNil(s.lastResults["d1"], "\(state)")
        }
    }

    func testANewAnswerAttemptClearsThePreviousResult() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        store.answer(decisionId: "d1", answer: .approve, gesture: .click)
        store.handle(answerResultFrame(transport.answers[0].request, "d1", .saveFailed))
        XCTAssertEqual(store.lastResults["d1"], .saveFailed, "harness")

        store.answer(decisionId: "d1", answer: .approve, gesture: .click)
        XCTAssertNil(store.lastResults["d1"])
        XCTAssertEqual(transport.answers.count, 2)
    }

    // MARK: Losing the connection

    func testLosingTheConnectionEmptiesEverything() {
        connect()
        store.handle(listFrame([decisionWire("d1")]))
        store.handle(runFrame(runWire(.running)))
        store.startReview(gesture: .click)
        store.handle(startResultFrame(transport.starts[0], .saveFailed))
        store.answer(decisionId: "d1", answer: .approve, gesture: .click)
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
                         queueWaiting: Int = 27) -> Rig {
        let window = GestureFixtures.offscreenWindow()
        windows.append(window)
        let transport = PerriFakeTransport()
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

    func testTheFirstButtonIsTheDefaultAndTheOthersAreNot() {
        let rig = makeRig(openDecision())
        XCTAssertEqual(rig.card.answerButtons.map(\.keyEquivalent), ["\r", ""])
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
        XCTAssertEqual(rig.card.confirmationLabel?.stringValue, "Post this review to sample-org/sample-app #6463 on GitHub as you?")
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
        XCTAssertEqual(rig.card.confirmationLabel?.stringValue, "Approve against Perri's recommendation?")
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
