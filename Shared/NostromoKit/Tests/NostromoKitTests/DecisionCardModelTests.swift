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
}
