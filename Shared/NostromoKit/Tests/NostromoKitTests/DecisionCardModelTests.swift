// NostromoKit — DecisionCardModelTests.swift
//
// What the decision card shows and may do, with no view and no transport: the header, the choices as
// drawn (labels forced left to right), the confirm line that repeats the exact label and host, the
// read-only reasons, the time left on an injected clock, and the state each combination of progress and
// ending produces. No test reads the wall clock or the locale.

import XCTest
@testable import NostromoKit

final class DecisionCardModelTests: XCTestCase {

    private let now: UInt64 = 1_733_400_000_000

    private func card(host: String? = "studio", detail: String? = "The migration runs tonight.",
                      deadlineMs: UInt64? = 1_733_400_900_000, youMayAnswer: Bool = true,
                      staysOnHost: DecisionStaysOnHost? = nil) -> DecisionCard {
        DecisionCard(host: host, tag: "cody-1", requestId: "req-1", prompt: "Which database?", detail: detail,
                     choices: [DecisionChoice(id: "pg", label: "Postgres", detail: "the default"),
                               DecisionChoice(id: "my", label: "MySQL", detail: nil)],
                     deadlineMs: deadlineMs, youMayAnswer: youMayAnswer, staysOnHost: staysOnHost)
    }

    private func model(_ card: DecisionCard, canSend: Bool = true, progress: DecisionProgress? = nil,
                       ending: DecisionEndingRecord? = nil, confirming: DecisionSelection? = nil,
                       nowMs: UInt64? = nil) -> DecisionCardModel {
        DecisionCardModel(card: card, agent: "cody", deviceName: "Sample iPhone", canSendAnswers: canSend,
                          progress: progress, ending: ending, confirming: confirming, nowMs: nowMs ?? now,
                          timeText: { _ in "2:47 pm" })
    }

    // MARK: - What is drawn

    func testAnAnswerableCardDrawsEverythingTheOperatorNeeds() {
        let drawn = model(card())

        XCTAssertNil(drawn.readOnlyReason)
        XCTAssertTrue(drawn.isAnswerable)
        XCTAssertEqual(drawn.state, .open)
        XCTAssertEqual(drawn.header, "cody on \(ApprovalBidi.forced("studio"))")
        XCTAssertEqual(drawn.prompt, "Which database?")
        XCTAssertEqual(drawn.detail, "The migration runs tonight.")
        XCTAssertEqual(drawn.choices.map(\.id), ["pg", "my"])
        XCTAssertEqual(drawn.choices.map(\.label), [ApprovalBidi.forced("Postgres"), ApprovalBidi.forced("MySQL")])
        XCTAssertEqual(drawn.choices[0].detail, ApprovalBidi.forced("the default"))
        XCTAssertNil(drawn.choices[1].detail)
        XCTAssertEqual(drawn.timeLeft, "15 min left")
        XCTAssertNil(drawn.statusLine)
    }

    func testTheHeaderNamesNoAgentAsASession() {
        let drawn = DecisionCardModel(card: card(host: nil), agent: nil, deviceName: "d", canSendAnswers: true,
                                      progress: nil, ending: nil, confirming: nil, nowMs: now)
        XCTAssertEqual(drawn.header, "A session")
    }

    func testAnEmptyDetailIsNotDrawn() {
        XCTAssertNil(model(card(detail: "")).detail)
        XCTAssertNil(model(card(detail: nil)).detail)
    }

    func testTheDigestIsOfTheOriginalsNotTheForcedLabels() {
        let drawn = model(card())
        let expected = DecisionCardDigest.digest(requestId: "req-1", deadlineMs: 1_733_400_900_000,
                                                 prompt: "Which database?", detail: "The migration runs tonight.",
                                                 choices: card().choices)
        XCTAssertEqual(drawn.localDigest, expected)
        XCTAssertFalse(drawn.choices[0].label == card().choices[0].label)
    }

    // MARK: - The confirm line

    func testTheConfirmLineRepeatsTheExactLabelAndHost() {
        let drawn = model(card(), confirming: .choice("pg"))

        XCTAssertEqual(drawn.state, .confirming(.choice("pg")))
        XCTAssertEqual(drawn.confirmLine(for: .choice("pg")),
                       "Send '\(ApprovalBidi.forced("Postgres"))' to the session on \(ApprovalBidi.forced("studio"))?")
        XCTAssertEqual(drawn.confirmLine(for: .dismiss),
                       "Send Dismiss to the session on \(ApprovalBidi.forced("studio"))?")
        XCTAssertNil(drawn.confirmLine(for: .choice("not-offered")))
    }

    func testALabelThatTriesToCloseTheOverrideCannotReorderTheConfirmLine() {
        let tricky = DecisionCard(host: "studio", tag: "t", requestId: "r", prompt: "p", detail: nil,
                                  choices: [DecisionChoice(id: "a", label: "Yes\u{202C}?", detail: nil)],
                                  youMayAnswer: true)
        let line = model(tricky).confirmLine(for: .choice("a"))
        XCTAssertTrue(line?.hasPrefix("Send '\(ApprovalBidi.lro)") == true)
    }

    // MARK: - Read-only

    func testAReadOnlyCardSaysWhereToAnswerAndWhy() {
        let cases: [(DecisionStaysOnHost, String)] = [
            (.tooManyChoices, "More than 4 choices"),
            (.hiddenCharacters, "Hidden characters in the text"),
            (.tooLong, "Too long for this device"),
        ]
        for (why, line) in cases {
            let drawn = model(card(staysOnHost: why))
            XCTAssertEqual(drawn.readOnlyReason, .staysOnHost(why))
            XCTAssertEqual(drawn.readOnlyReasonLine, line)
            XCTAssertEqual(drawn.answerOnLine, "Answer it on \(ApprovalBidi.forced("studio"))")
            XCTAssertFalse(drawn.isAnswerable)
        }
        XCTAssertFalse(model(card(staysOnHost: .unknown)).readOnlyReasonLine?.isEmpty ?? true)
    }

    func testWithoutYouMayAnswerOrWithoutActTheCardIsReadOnly() {
        let notOffered = model(card(youMayAnswer: false))
        XCTAssertEqual(notOffered.readOnlyReason, .notOffered)
        XCTAssertEqual(notOffered.answerOnLine, "Answer it on \(ApprovalBidi.forced("studio"))")
        XCTAssertNotNil(notOffered.readOnlyReasonLine)
        XCTAssertFalse(notOffered.isAnswerable)

        let noAct = model(card(), canSend: false)
        XCTAssertEqual(noAct.readOnlyReason, .needsAct)
        XCTAssertFalse(noAct.isAnswerable)

        let unknownHost = model(card(host: nil))
        XCTAssertEqual(unknownHost.readOnlyReason, .needsAct)
        XCTAssertEqual(unknownHost.answerOnLine, "Answer it on your Mac")
    }

    func testStaysOnHostWinsOverTheOtherReasons() {
        XCTAssertEqual(model(card(youMayAnswer: false, staysOnHost: .tooLong), canSend: false).readOnlyReason,
                       .staysOnHost(.tooLong))
    }

    // MARK: - Time left

    func testTimeLeftFollowsTheInjectedClock() {
        let deadline: UInt64 = 1_733_400_900_000
        func left(_ elapsedMs: UInt64) -> String? { model(card(deadlineMs: deadline), nowMs: deadline - elapsedMs).timeLeft }

        XCTAssertEqual(left(7_200_000), "2 h left")
        XCTAssertEqual(left(5_400_000), "1 h 30 min left")
        XCTAssertEqual(left(300_000), "5 min left")
        XCTAssertEqual(left(61_000), "2 min left")
        XCTAssertEqual(left(59_000), "59 s left")
        XCTAssertEqual(left(1), "1 s left")
        XCTAssertEqual(left(0), "Timed out")
        XCTAssertNil(model(card(deadlineMs: nil)).timeLeft)
        XCTAssertEqual(model(card(deadlineMs: deadline), nowMs: deadline + 5_000).timeLeft, "Timed out")
    }

    // MARK: - States

    func testStatesFollowProgressAndEnding() {
        let c = card()
        XCTAssertEqual(model(c, progress: .authenticating, confirming: .choice("pg")).state, .sending(.choice("pg")))
        XCTAssertEqual(model(c, progress: .sent(.dismiss)).state, .sending(.dismiss))
        XCTAssertEqual(model(c, progress: .sent(.dismiss)).statusLine, "Sending…")
        XCTAssertFalse(model(c, progress: .sent(.choice("pg"))).isAnswerable)

        let answered = model(c, progress: .answered(.choice("pg"), atMs: 1_733_400_002_000))
        guard case .answered(.choice("pg"), let at?) = answered.state else { return XCTFail("\(answered.state)") }
        XCTAssertEqual(at, Date(timeIntervalSince1970: 1_733_400_002))
        XCTAssertEqual(answered.statusLine, "Answered from Sample iPhone · 2:47 pm")
        XCTAssertTrue(answered.isResolved)
        XCTAssertFalse(answered.isAnswerable)

        let refused = model(c, progress: .refused(.requestChanged))
        XCTAssertEqual(refused.state, .refused("This decision changed: look again"))
        XCTAssertFalse(refused.isAnswerable)

        let notSent = model(c, progress: .notSent(.noConnection))
        XCTAssertEqual(notSent.statusLine, "No connection")
        XCTAssertTrue(notSent.isAnswerable, "nothing was sent, so it can be answered again")
    }

    func testHowTheHostSaidItEndedIsWhatAResolvedCardReads() {
        let at = Date(timeIntervalSince1970: 1_733_400_002)
        func line(_ kind: DecisionEndingRecord.Kind, host: String? = "studio") -> String? {
            model(card(host: host), ending: DecisionEndingRecord(kind: kind, at: at)).statusLine
        }
        XCTAssertEqual(line(.answered(byDevice: nil)), "Answered on \(ApprovalBidi.forced("studio"))")
        XCTAssertEqual(line(.answered(byDevice: "Sample iPad")), "Answered from Sample iPad · 2:47 pm")
        XCTAssertEqual(line(.dismissed(byDevice: nil)), "Dismissed on \(ApprovalBidi.forced("studio"))")
        XCTAssertEqual(line(.dismissed(byDevice: "Sample iPad")), "Dismissed from Sample iPad · 2:47 pm")
        XCTAssertEqual(line(.timedOut), "Timed out on \(ApprovalBidi.forced("studio"))")
        XCTAssertEqual(line(.cancelled), "Cancelled on \(ApprovalBidi.forced("studio"))")
        XCTAssertEqual(line(.answered(byDevice: nil), host: nil), "Answered on your Mac")
        XCTAssertTrue(model(card(), ending: DecisionEndingRecord(kind: .timedOut, at: at)).isResolved)
        XCTAssertFalse(model(card(), ending: DecisionEndingRecord(kind: .timedOut, at: at)).isAnswerable)
    }

    func testThisPhonesOwnAppliedAnswerOutranksTheHostsEnding() {
        let ended = DecisionEndingRecord(kind: .answered(byDevice: "Sample iPhone"), at: Date(timeIntervalSince1970: 1))
        let drawn = model(card(), progress: .answered(.choice("pg"), atMs: 1_733_400_002_000), ending: ended)
        XCTAssertEqual(drawn.statusLine, "Answered from Sample iPhone · 2:47 pm")
    }

    func testEndingRecordsReadTheFramesWords() {
        let at = Date(timeIntervalSince1970: 0)
        XCTAssertEqual(DecisionEndingRecord(resolution: "answered", byDevice: "d", at: at).kind, .answered(byDevice: "d"))
        XCTAssertEqual(DecisionEndingRecord(resolution: "dismissed", byDevice: nil, at: at).kind, .dismissed(byDevice: nil))
        XCTAssertEqual(DecisionEndingRecord(resolution: "timeout", byDevice: nil, at: at).kind, .timedOut)
        XCTAssertEqual(DecisionEndingRecord(resolution: "cancelled", byDevice: nil, at: at).kind, .cancelled)
        XCTAssertEqual(DecisionEndingRecord(resolution: "from_the_future", byDevice: nil, at: at).kind, .cancelled)
    }

    // MARK: - Hosts in sentences

    func testAHostNameCannotCloseTheOverrideItIsWrappedIn() {
        XCTAssertEqual(ReasonPhrases.hostText("stu\u{202C}dio"), ApprovalBidi.forced("studio"))
        XCTAssertNil(ReasonPhrases.hostText(""))
        XCTAssertNil(ReasonPhrases.hostText(String(repeating: "a", count: ReasonPhrases.maxHostNameLength + 1)))
        XCTAssertEqual(ReasonPhrases.answerOn(host: nil), "Answer it on your Mac")
    }

    // MARK: - A failed send never locks the card

    func testAFailedSendLeavesTheCardAnswerableAndANewTapReachesConfirming() {
        for reason in [NotSentReason.noConnection, .mayHaveReached, .couldNotDeliver, .hostUnreachable] {
            let c = card()
            let idle = model(c, progress: .notSent(reason))
            XCTAssertTrue(idle.isAnswerable, "\(reason)")
            guard case .notSent(let phrase) = idle.state else { XCTFail("\(reason): \(idle.state)"); continue }
            XCTAssertEqual(idle.failureLine, phrase)

            for tap in [DecisionSelection.choice("pg"), .choice("my"), .dismiss] {
                let tapped = model(c, progress: .notSent(reason), confirming: tap)
                XCTAssertEqual(tapped.state, .confirming(tap), "\(reason) then \(tap)")
                XCTAssertTrue(tapped.isAnswerable)
                XCTAssertEqual(tapped.failureLine, phrase, "the failure stays as a note, it never blocks the retry")
                XCTAssertNotNil(tapped.confirmLine(for: tap))
            }
        }
    }

    func testTheFailureLineIsOnlyForAFailureTheCardCanStillRetry() {
        XCTAssertNil(model(card()).failureLine)
        XCTAssertNil(model(card(), confirming: .choice("pg")).failureLine)
        XCTAssertNil(model(card(), progress: .refused(.timedOut)).failureLine)
        let ended = DecisionEndingRecord(kind: .timedOut, at: Date(timeIntervalSince1970: 0))
        XCTAssertNil(model(card(), progress: .notSent(.noConnection), ending: ended).failureLine)
    }

    // MARK: - Past its deadline

    func testACardAtOrPastItsDeadlineIsNotAnswerable() {
        let deadline: UInt64 = 1_733_400_900_000
        let c = card(deadlineMs: deadline)
        XCTAssertTrue(model(c, nowMs: deadline - 1).isAnswerable)
        XCTAssertFalse(model(c, nowMs: deadline).isAnswerable)
        XCTAssertFalse(model(c, nowMs: deadline + 60_000).isAnswerable)
        XCTAssertFalse(model(c, confirming: .choice("pg"), nowMs: deadline).isAnswerable)
        XCTAssertFalse(model(c, nowMs: deadline + 1).gated(true).canTap)
        XCTAssertEqual(model(c, nowMs: deadline).timeLeft, "Timed out")
        XCTAssertTrue(model(card(deadlineMs: nil), nowMs: UInt64.max - 1).isAnswerable, "no deadline, no timeout")
    }

    // MARK: - The phone's own checks

    private func custom(prompt: String = "Which?", detail: String? = nil, choices: [DecisionChoice]? = nil,
                        staysOnHost: DecisionStaysOnHost? = nil) -> DecisionCard {
        DecisionCard(host: "studio", tag: "t", requestId: "r", prompt: prompt, detail: detail,
                     choices: choices ?? [DecisionChoice(id: "a", label: "A", detail: nil)],
                     deadlineMs: nil, youMayAnswer: true, staysOnHost: staysOnHost)
    }

    private func choices(_ count: Int) -> [DecisionChoice] {
        (0..<count).map { DecisionChoice(id: "c\($0)", label: "Choice \($0)", detail: nil) }
    }

    func testMoreThanFourChoicesIsReadOnlyEvenWhenTheDaemonSaidNothing() {
        XCTAssertNil(model(custom(choices: choices(4))).readOnlyReason)
        XCTAssertTrue(model(custom(choices: choices(4))).isAnswerable)
        let five = model(custom(choices: choices(5)))
        XCTAssertEqual(five.readOnlyReason, .staysOnHost(.tooManyChoices))
        XCTAssertFalse(five.isAnswerable)
        XCTAssertFalse(five.gated(true).canTap)
        XCTAssertEqual(five.readOnlyReasonLine, "More than 4 choices")
        XCTAssertEqual(five.answerOnLine, "Answer it on \(ApprovalBidi.forced("studio"))")
    }

    func testAHiddenOrControlCharacterAnywhereInTheTextIsReadOnlyEvenWhenTheDaemonSaidNothing() {
        let hidden = ["\u{200B}", "\u{202E}", "\u{2066}", "\u{FEFF}", "\u{FE0F}", "\u{0007}", "\u{000D}", "\u{0000}", "\u{2028}"]
        for mark in hidden {
            let name = String(format: "U+%04X", mark.unicodeScalars.first!.value)
            let places: [(String, DecisionCard)] = [
                ("prompt", custom(prompt: "Ship\(mark) it?")),
                ("detail", custom(detail: "Soon\(mark)")),
                ("label", custom(choices: [DecisionChoice(id: "a", label: "Y\(mark)es", detail: nil)])),
                ("choice detail", custom(choices: [DecisionChoice(id: "a", label: "Yes", detail: "x\(mark)")])),
                ("choice id", custom(choices: [DecisionChoice(id: "a\(mark)", label: "Yes", detail: nil)])),
            ]
            for (place, c) in places {
                if place == "choice id", !["\u{0007}", "\u{000D}", "\u{0000}"].contains(mark) { continue }
                let drawn = model(c)
                XCTAssertEqual(drawn.readOnlyReason, .staysOnHost(.hiddenCharacters), "\(name) in the \(place)")
                XCTAssertFalse(drawn.isAnswerable)
            }
        }
    }

    func testATabAndALineFeedInTheTextAreAllowedAsTheApprovalCardAllowsThem() {
        let drawn = model(custom(prompt: "Line one\nLine two\twith a tab", detail: "More\nlines"))
        XCTAssertNil(drawn.readOnlyReason)
        XCTAssertTrue(drawn.isAnswerable)
    }

    func testTheDaemonsReasonWinsOverThePhonesOwn() {
        XCTAssertEqual(model(custom(prompt: "a\u{200B}", choices: choices(6), staysOnHost: .tooLong)).readOnlyReason,
                       .staysOnHost(.tooLong))
        XCTAssertEqual(model(custom(prompt: "a\u{200B}", choices: choices(6))).readOnlyReason, .staysOnHost(.tooManyChoices))
    }

    func testChoiceIdsAreMatchedByBytesAndCanonicallyEqualIdsAreReadOnly() {
        let composed = "\u{00E9}", decomposed = "e\u{0301}"
        XCTAssertTrue(composed == decomposed, "Swift's == treats them as equal: the premise of the check")
        let one = custom(choices: [DecisionChoice(id: composed, label: "Composed", detail: nil)])
        XCTAssertEqual(one.choice(withId: composed)?.label, "Composed")
        XCTAssertNil(one.choice(withId: decomposed), "not the same bytes, not the same choice")
        XCTAssertNil(model(one).confirmLine(for: .choice(decomposed)))
        XCTAssertNil(model(one).faceIDReason(for: .choice(decomposed)))
        XCTAssertNotNil(model(one).confirmLine(for: .choice(composed)))

        let both = custom(choices: [DecisionChoice(id: composed, label: "One", detail: nil),
                                    DecisionChoice(id: decomposed, label: "Two", detail: nil)])
        XCTAssertNotNil(model(both).readOnlyReason, "a tap could not say which was meant")
        XCTAssertFalse(model(both).isAnswerable)
        let same = custom(choices: [DecisionChoice(id: "a", label: "One", detail: nil),
                                    DecisionChoice(id: "a", label: "Two", detail: nil)])
        XCTAssertNotNil(model(same).readOnlyReason)
    }

    // MARK: - The minimum time on screen

    func testNothingCanBeTappedUntilTheCardHasBeenShownLongEnough() {
        let start = ContinuousClock.now
        let c = card()
        let drawn = model(c)
        var gate = ReadToEndGate()
        XCTAssertFalse(drawn.isGateOpen(in: gate, at: start), "never shown")
        gate.cardAppeared(digest: drawn.localDigest, at: start)

        XCTAssertFalse(drawn.isGateOpen(in: gate, at: start))
        XCTAssertFalse(drawn.isGateOpen(in: gate, at: start + ReadToEndGate.readFor - .milliseconds(1)))
        XCTAssertTrue(drawn.isGateOpen(in: gate, at: start + ReadToEndGate.readFor))

        XCTAssertFalse(drawn.canTap, "a card nobody opened the gate of takes no tap")
        XCTAssertFalse(drawn.gated(false).canTap)
        XCTAssertTrue(drawn.gated(true).canTap)
        XCTAssertTrue(drawn.gated(true).isAnswerable)
    }

    func testAChangedDecisionStartsTheWaitAgain() {
        let start = ContinuousClock.now
        let first = model(card())
        let changed = model(DecisionCard(host: "studio", tag: "cody-1", requestId: "req-1", prompt: "Which database, really?",
                                         detail: nil, choices: card().choices, deadlineMs: 1_733_400_900_000,
                                         youMayAnswer: true))
        XCTAssertNotEqual(first.localDigest, changed.localDigest)
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: first.localDigest, at: start)
        XCTAssertTrue(first.isGateOpen(in: gate, at: start + .seconds(5)))

        gate.cardAppeared(digest: changed.localDigest, at: start + .seconds(5))
        XCTAssertFalse(changed.isGateOpen(in: gate, at: start + .seconds(5)))
        XCTAssertFalse(first.isGateOpen(in: gate, at: start + .seconds(30)), "the old card's moment does not carry over")
        XCTAssertTrue(changed.isGateOpen(in: gate, at: start + .seconds(5) + ReadToEndGate.readFor))
    }

    func testALongTextAlsoNeedsItsEndSeenForAFullSecond() {
        let start = ContinuousClock.now
        let long = model(custom(prompt: String(repeating: "word ", count: 80)))
        let short = model(custom())
        XCTAssertTrue(long.requiresEndSeen)
        XCTAssertFalse(short.requiresEndSeen)
        XCTAssertTrue(model(custom(prompt: (1...9).map { "line \($0)" }.joined(separator: "\n"))).requiresEndSeen)

        var gate = ReadToEndGate()
        gate.cardAppeared(digest: long.localDigest, at: start)
        XCTAssertFalse(long.isGateOpen(in: gate, at: start + .seconds(10)), "shown, but its end never seen")

        gate.endBecameVisible(digest: long.localDigest, at: start + .seconds(10))
        XCTAssertFalse(long.isGateOpen(in: gate, at: start + .seconds(10)))
        XCTAssertTrue(long.isGateOpen(in: gate, at: start + .seconds(10) + ReadToEndGate.readFor))
    }

    func testTheEndOfALongTextLeavingTheScreenBeforeASecondIsUpStartsItAgain() {
        let start = ContinuousClock.now
        let long = model(custom(prompt: String(repeating: "word ", count: 80)))
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: long.localDigest, at: start)
        gate.endBecameVisible(digest: long.localDigest, at: start + .seconds(2))
        gate.endLeftScreen(digest: long.localDigest, at: start + .seconds(2) + .milliseconds(300))
        XCTAssertFalse(long.isGateOpen(in: gate, at: start + .seconds(20)))
    }

    // MARK: - Dismissed elsewhere

    func testADismissalByAnotherDeviceOrTheHostIsSaidAsADismissal() {
        let at: UInt64 = 1_733_400_002_000
        let device = model(card(), progress: .answeredElsewhere(by: "Sample iPad", atMs: at, dismissed: true))
        XCTAssertEqual(device.statusLine, "Dismissed from Sample iPad · 2:47 pm")
        let chose = model(card(), progress: .answeredElsewhere(by: "Sample iPad", atMs: at, dismissed: false))
        XCTAssertEqual(chose.statusLine, "Answered from Sample iPad · 2:47 pm")
        let host = model(card(), progress: .answeredElsewhere(by: "studio", atMs: at, dismissed: true))
        XCTAssertEqual(host.statusLine, "Dismissed on \(ApprovalBidi.forced("studio"))")
        let hostChose = model(card(), progress: .answeredElsewhere(by: "studio", atMs: at))
        XCTAssertEqual(hostChose.statusLine, "Answered on \(ApprovalBidi.forced("studio"))")
    }

    // MARK: - The confirm line for every row

    func testEveryRowsConfirmLineAndFaceIDReasonNameItsOwnLabelAndTheHost() {
        let drawn = model(card())
        let host = ApprovalBidi.forced("studio")
        XCTAssertEqual(drawn.confirmLine(for: .choice("pg")), "Send '\(ApprovalBidi.forced("Postgres"))' to the session on \(host)?")
        XCTAssertEqual(drawn.confirmLine(for: .choice("my")), "Send '\(ApprovalBidi.forced("MySQL"))' to the session on \(host)?")
        XCTAssertEqual(drawn.confirmLine(for: .dismiss), "Send Dismiss to the session on \(host)?")
        let reasons = [DecisionSelection.choice("pg"), .choice("my"), .dismiss].map { drawn.faceIDReason(for: $0) }
        XCTAssertEqual(Set(reasons.compactMap { $0 }).count, 3, "three different taps say three different things")
        XCTAssertTrue(reasons[1]?.contains("MySQL") == true)
        XCTAssertFalse(reasons[1]?.contains("Postgres") == true)
    }
}
