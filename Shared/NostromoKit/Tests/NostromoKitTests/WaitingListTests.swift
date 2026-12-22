// NostromoKit — WaitingListTests.swift
//
// "Waiting on you": the list that heads the Queue tab. What the operator must be able to rely on:
//
//   - The rows are exactly what the app icon's badge counts: both come from the primary's one
//     `push_waiting`, so the list can never say 3 while the icon says 4.
//   - A decision or an approval this phone may answer is answered here; everything else says where to go.
//   - Newest first.
//   - An item that was answered anywhere leaves the list at once and stays under "Just answered" for
//     10 minutes, saying how it ended (and where, or from which device).
//   - Nothing here depends on which notifications were delivered: the list is built from what the primary
//     and the hosts said, plus an injected clock.

import XCTest
@testable import NostromoKit

/// An ending line as the list draws it: `prefix` then the host or device name, forced left to right.
func named(_ prefix: String, _ name: String) -> String { prefix + ApprovalBidi.forced(name) }

final class WaitingListTests: XCTestCase {

    // MARK: Fixtures

    private let t0 = Date(timeIntervalSince1970: 1_800_000_000)

    private func at(_ seconds: TimeInterval) -> Date { t0.addingTimeInterval(seconds) }

    private func decision(_ ref: String, host: String = "tokyo", mayAnswer: Bool = true, since: Date? = nil,
                          requestId: String? = nil, agent: String? = "claudia",
                          deadline: Date? = nil) -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: ref, kind: .decision, host: host, ref: nil, mayAnswer: mayAnswer,
                            agentClass: agent, since: since, deadline: deadline,
                            requestId: requestId ?? "req-\(ref)")
    }

    private func approval(_ ref: String, host: String = "sendai", mayAnswer: Bool = true, since: Date? = nil,
                          tag: String = "claudia-7f3a9c") -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: ref, kind: .approval, host: host, ref: nil, mayAnswer: mayAnswer,
                            agentClass: "fred", since: since, tag: tag)
    }

    private func job(_ ref: String, host: String = "kobe", since: Date? = nil) -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: ref, kind: .mother, host: host, ref: "Job 3f9a1c2e", since: since)
    }

    private func review(_ ref: String, host: String = "kobe") -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: ref, kind: .review, host: host, ref: "PR #4821")
    }

    private func left(_ item: PushWaitingItemWire, at when: Date, ended: PushEndedWire? = nil) -> PushDepartedItem {
        PushDepartedItem(item: item, at: when, ended: ended)
    }

    private func ended(_ how: PushEndedWire.How, device: String? = nil, host: String? = nil,
                       at when: Date) -> PushEndedWire {
        PushEndedWire(how: how, byDevice: device, byHost: host, at: when)
    }

    private func frame(_ items: [[String: Any]], badge: Int) throws -> ServerMsg {
        let json: [String: Any] = ["type": "push_waiting", "badge": badge, "items": items]
        return ServerMsg.decode(from: try JSONSerialization.data(withJSONObject: json))
    }

    // MARK: - The list is the badge

    func testTheRowsAreExactlyWhatTheBadgeCountsForMixedKinds() throws {
        // Two decisions this phone may answer (one on the paired Mac itself), an approval it may answer, and
        // a Mother job that waits on the operator at a Mac.
        let message = try frame([
            ["item_ref": "d1", "kind": "decision", "host": "tokyo", "may_answer": true, "request_id": "r1"],
            ["item_ref": "d2", "kind": "decision", "host": "kobe", "may_answer": true, "request_id": "r2"],
            ["item_ref": "a1", "kind": "approval", "host": "sendai", "may_answer": true, "tag": "claudia-7f3a9c"],
            ["item_ref": "j1", "kind": "mother", "host": "kobe", "ref": "Job 3f9a1c2e"],
        ], badge: 4)
        guard case .pushWaiting(let items, let badge) = message else { return XCTFail("push_waiting did not decode") }

        let list = WaitingList.make(waiting: items, departed: [], display: .init(primaryAddress: "tokyo"), now: t0)

        XCTAssertEqual(list.answerHere.count, 3)
        XCTAssertEqual(list.needsMac.count, 1)
        XCTAssertEqual(list.count, 4)
        XCTAssertEqual(list.count, badge, "the list and the app icon count the same items")
        XCTAssertEqual(list.bannerText, "4 waiting on you")
    }

    func testEveryKindOfWaitingItemShowsUpInTheListOnce() {
        let waiting = [decision("d"), approval("a"), job("j"), review("r"), decision("d2", mayAnswer: false)]
        let list = WaitingList.make(waiting: waiting, departed: [], now: t0)
        let shown = (list.answerHere + list.needsMac).map(\.itemRef)
        XCTAssertEqual(Set(shown), Set(waiting.map(\.itemRef)))
        XCTAssertEqual(shown.count, waiting.count)
        XCTAssertEqual(list.count, waiting.count)
    }

    func testNothingWaitingIsAnEmptyListWithNoBanner() {
        let list = WaitingList.make(waiting: [], departed: [], now: t0)
        XCTAssertTrue(list.isEmpty)
        XCTAssertEqual(list.count, 0)
        XCTAssertNil(list.bannerText)
    }

    // MARK: - Grouping by what this phone may answer

    func testADecisionThisPhoneMayAnswerIsAnsweredHereWithNoFootnote() {
        let list = WaitingList.make(waiting: [decision("d")], departed: [], now: t0)
        XCTAssertEqual(list.answerHere.map(\.itemRef), ["d"])
        XCTAssertTrue(list.needsMac.isEmpty)
        XCTAssertNil(list.answerHere.first?.footnote)
    }

    func testADecisionThisPhoneMayNotAnswerWaitsForItsMacAndNamesIt() throws {
        let list = WaitingList.make(waiting: [decision("d", host: "tokyo", mayAnswer: false)], departed: [], now: t0)
        XCTAssertTrue(list.answerHere.isEmpty)
        let row = try XCTUnwrap(list.needsMac.first)
        let note = try XCTUnwrap(row.footnote)
        XCTAssertTrue(note.hasPrefix("Answer it on "), note)
        XCTAssertTrue(note.contains("tokyo"), note)
    }

    func testAnApprovalThisPhoneMayNotAnswerWaitsForItsMac() throws {
        let list = WaitingList.make(waiting: [approval("a", host: "sendai", mayAnswer: false)], departed: [], now: t0)
        XCTAssertTrue(list.answerHere.isEmpty)
        let note = try XCTUnwrap(list.needsMac.first?.footnote)
        XCTAssertTrue(note.contains("sendai"), note)
    }

    func testAnApprovalThisPhoneMayAnswerIsAnsweredHere() {
        let list = WaitingList.make(waiting: [approval("a")], departed: [], now: t0)
        XCTAssertEqual(list.answerHere.map(\.itemRef), ["a"])
    }

    func testAMotherJobAndAReviewNeedYourMacEvenIfTheWireSaysMayAnswer() {
        // Only a decision or an approval can be answered from the phone.
        let waiting = [
            PushWaitingItemWire(itemRef: "j", kind: .mother, host: "kobe", ref: "Job 3f9a1c2e", mayAnswer: true),
            PushWaitingItemWire(itemRef: "r", kind: .review, host: "kobe", ref: "PR #4821", mayAnswer: true),
        ]
        let list = WaitingList.make(waiting: waiting, departed: [], now: t0)
        XCTAssertTrue(list.answerHere.isEmpty)
        XCTAssertEqual(Set(list.needsMac.map(\.itemRef)), ["j", "r"])
    }

    func testAnItemOnThePairedMacItselfSaysYourMacRatherThanItsName() throws {
        let list = WaitingList.make(waiting: [decision("d", host: "tokyo", mayAnswer: false)], departed: [],
                                    display: .init(primaryAddress: "tokyo.local"), now: t0)
        let note = try XCTUnwrap(list.needsMac.first?.footnote)
        XCTAssertEqual(note, ReasonPhrases.answerOnYourMac)
    }

    // MARK: - Order

    func testNewestWaitingItemComesFirstWithinAGroup() {
        let waiting = [decision("old", since: at(-600)), decision("new", since: at(-5)), decision("mid", since: at(-120))]
        let list = WaitingList.make(waiting: waiting, departed: [], now: t0)
        XCTAssertEqual(list.answerHere.map(\.itemRef), ["new", "mid", "old"])
    }

    func testAnItemWithNoStartTimeSortsAfterOnesThatHaveOne() {
        let waiting = [decision("unknown"), decision("known", since: at(-3600))]
        let list = WaitingList.make(waiting: waiting, departed: [], now: t0)
        XCTAssertEqual(list.answerHere.map(\.itemRef), ["known", "unknown"])
    }

    func testTheSameFrameAlwaysMakesTheSameOrder() {
        let waiting = [decision("b"), decision("a"), decision("c")]
        let first = WaitingList.make(waiting: waiting, departed: [], now: t0).answerHere.map(\.itemRef)
        let second = WaitingList.make(waiting: waiting.reversed(), departed: [], now: t0).answerHere.map(\.itemRef)
        XCTAssertEqual(first, second)
    }

    // MARK: - What a row says

    func testARowCarriesTheFactsThePrimarySent() throws {
        let item = decision("d", host: "tokyo", since: at(-300), requestId: "r-9", agent: "claudia", deadline: at(180))
        let row = try XCTUnwrap(WaitingList.make(waiting: [item], departed: [], now: t0).answerHere.first)
        XCTAssertEqual(row.kind, .decision)
        XCTAssertEqual(row.host, "tokyo")
        XCTAssertEqual(row.agent, "claudia")
        XCTAssertEqual(row.requestId, "r-9")
        XCTAssertEqual(row.age(now: t0), "5 min ago")
        XCTAssertEqual(row.timeLeft(now: t0), "3 min left")
    }

    func testARowWithNoStartTimeOrDeadlineSaysNothingAboutTime() throws {
        let row = try XCTUnwrap(WaitingList.make(waiting: [job("j")], departed: [], now: t0).needsMac.first)
        XCTAssertNil(row.age(now: t0))
        XCTAssertNil(row.timeLeft(now: t0))
    }

    func testADecisionShowsItsQuestionAndAnApprovalItsSessionLabelWhenTheStoreKnowsThem() throws {
        let display = WaitingList.Display(
            decisionPrompt: { host, id in host == "tokyo" && id == "req-d" ? "Ship the retry budget tonight?" : nil },
            approvalLabel: { host, tag in host == "sendai" && tag == "claudia-7f3a9c" ? "Allow Bash in claudia" : nil })
        let list = WaitingList.make(waiting: [decision("d"), approval("a")], departed: [], display: display, now: t0)
        XCTAssertEqual(list.answerHere.first { $0.itemRef == "d" }?.title, "Ship the retry budget tonight?")
        XCTAssertEqual(list.answerHere.first { $0.itemRef == "a" }?.title, "Allow Bash in claudia")
    }

    func testARowWhoseTextHasNotArrivedStillShowsItsKindAndHost() throws {
        let waiting = [decision("d", host: "tokyo"), approval("a", host: "sendai"), job("j", host: "kobe"),
                       review("r", host: "kobe")]
        let list = WaitingList.make(waiting: waiting, departed: [], now: t0)
        for row in list.answerHere + list.needsMac {
            let source = try XCTUnwrap(waiting.first { $0.itemRef == row.itemRef })
            XCTAssertEqual(row.kind, source.kind, row.itemRef)
            XCTAssertEqual(row.host, source.host, row.itemRef)
            XCTAssertFalse(row.title.isEmpty, "\(row.itemRef) still has a line to read")
        }
    }

    // MARK: - Just answered: it leaves at once, and stays for 10 minutes

    func testAnItemThatLeftIsNotAWaitingRowButIsUnderJustAnswered() {
        let gone = decision("d")
        let list = WaitingList.make(waiting: [], departed: [left(gone, at: t0)], now: at(30))
        XCTAssertEqual(list.count, 0, "it no longer counts toward the badge")
        XCTAssertNil(list.bannerText)
        XCTAssertEqual(list.ended.map(\.itemRef), ["d"])
        XCTAssertFalse(list.isEmpty, "there is still something to show under Just answered")
    }

    func testJustAnsweredKeepsAnItemJustUnderTenMinutesAndDropsItAtTen() {
        let departed = [left(decision("d"), at: t0)]
        XCTAssertEqual(WaitingList.make(waiting: [], departed: departed, now: at(599)).ended.map(\.itemRef), ["d"])
        XCTAssertEqual(WaitingList.make(waiting: [], departed: departed, now: at(600)).ended.map(\.itemRef), [])
        XCTAssertEqual(WaitingList.make(waiting: [], departed: departed, now: at(3600)).ended.map(\.itemRef), [])
        XCTAssertTrue(WaitingList.make(waiting: [], departed: departed, now: at(600)).isEmpty)
    }

    func testAnItemThatIsWaitingAgainIsNotAlsoUnderJustAnswered() {
        let again = decision("d")
        let list = WaitingList.make(waiting: [again], departed: [left(again, at: t0)], now: at(30))
        XCTAssertEqual(list.answerHere.map(\.itemRef), ["d"])
        XCTAssertTrue(list.ended.isEmpty)
    }

    func testJustAnsweredListsTheMostRecentlyEndedFirst() {
        let departed = [left(decision("first"), at: at(0)), left(decision("last"), at: at(120)),
                        left(decision("middle"), at: at(60))]
        let list = WaitingList.make(waiting: [], departed: departed, now: at(200))
        XCTAssertEqual(list.ended.map(\.itemRef), ["last", "middle", "first"])
    }

    // MARK: - Just answered: how it ended

    private func line(for item: PushWaitingItemWire, ended wire: PushEndedWire? = nil,
                      display: WaitingList.Display = .init()) throws -> String {
        let list = WaitingList.make(waiting: [], departed: [left(item, at: t0, ended: wire)], display: display, now: at(30))
        return try XCTUnwrap(list.ended.first, "\(item.itemRef) is under Just answered").how
    }

    func testAnAnswerAtTheMacSaysWhichMac() throws {
        let wire = ended(.answered, host: "tokyo", at: t0)
        XCTAssertEqual(try line(for: decision("d", host: "tokyo"), ended: wire), named("Answered on ", "tokyo"))
    }

    func testAnAnswerFromAnotherDeviceSaysWhichDevice() throws {
        let wire = ended(.answered, device: "Ada's iPad", at: t0)
        XCTAssertEqual(try line(for: decision("d"), ended: wire), named("Answered from ", "Ada's iPad"))
    }

    func testAnAnswerThatNamesNeitherMacNorDeviceSaysTheItemsHost() throws {
        XCTAssertEqual(try line(for: decision("d", host: "tokyo"), ended: ended(.answered, at: t0)),
                       named("Answered on ", "tokyo"))
    }

    func testATimeoutAndACancellationSayTheyWereNotAnswered() throws {
        XCTAssertEqual(try line(for: decision("d"), ended: ended(.timedOut, at: t0)), "Timed out")
        XCTAssertEqual(try line(for: decision("d"), ended: ended(.cancelled, at: t0)), "Cancelled")
    }

    func testADismissalSaysWhoDismissedIt() throws {
        XCTAssertEqual(try line(for: decision("d", host: "tokyo"), ended: ended(.dismissed, host: "tokyo", at: t0)),
                       named("Dismissed on ", "tokyo"))
        XCTAssertEqual(try line(for: decision("d"), ended: ended(.dismissed, device: "Ada's iPad", at: t0)),
                       named("Dismissed from ", "Ada's iPad"))
    }

    func testAnApprovalTheSessionAnsweredItselfSaysItEndedOnItsHost() throws {
        let wire = ended(.ended, host: "sendai", at: t0)
        XCTAssertEqual(try line(for: approval("a", host: "sendai"), ended: wire), named("Ended on ", "sendai"))
    }

    func testAnApprovalWithNoInformationSaysItEndedOnItsHost() throws {
        XCTAssertEqual(try line(for: approval("a", host: "sendai")), named("Ended on ", "sendai"))
    }

    func testAnythingElseWithNoInformationSaysItIsNoLongerWaiting() throws {
        XCTAssertEqual(try line(for: decision("d")), "No longer waiting")
        XCTAssertEqual(try line(for: job("j")), "No longer waiting")
        XCTAssertEqual(try line(for: review("r")), "No longer waiting")
    }

    func testWhatTheHostSaidAboutADecisionWinsOverWhatTheListGuessed() throws {
        let record = DecisionEndingRecord(kind: .answered(byDevice: "Ada's iPad"), at: t0)
        let display = WaitingList.Display(decisionEnding: { $0 == "req-d" ? record : nil })
        // Even against what the primary's own `push_detail` said, the host's `decision_resolved` is the word.
        let contradicting = ended(.timedOut, at: t0)
        XCTAssertEqual(try line(for: decision("d"), ended: contradicting, display: display), named("Answered from ", "Ada's iPad"))
        XCTAssertEqual(try line(for: decision("d"), display: display), named("Answered from ", "Ada's iPad"))
    }

    func testAHostsEndingOfADecisionIsPhrasedForEveryWayItEnds() throws {
        func phrase(_ kind: DecisionEndingRecord.Kind) throws -> String {
            let record = DecisionEndingRecord(kind: kind, at: t0)
            return try line(for: decision("d", host: "tokyo"), display: .init(decisionEnding: { _ in record }))
        }
        XCTAssertEqual(try phrase(.answered(byDevice: nil)), named("Answered on ", "tokyo"))
        XCTAssertEqual(try phrase(.answered(byDevice: "Ada's iPad")), named("Answered from ", "Ada's iPad"))
        XCTAssertEqual(try phrase(.dismissed(byDevice: nil)), named("Dismissed on ", "tokyo"))
        XCTAssertEqual(try phrase(.dismissed(byDevice: "Ada's iPad")), named("Dismissed from ", "Ada's iPad"))
        XCTAssertEqual(try phrase(.timedOut), "Timed out")
        XCTAssertEqual(try phrase(.cancelled), "Cancelled")
    }

    func testAnEndedRowKeepsItsKindHostAndTheQuestionItAsked() throws {
        let display = WaitingList.Display(decisionPrompt: { _, _ in "Ship the retry budget tonight?" })
        let list = WaitingList.make(waiting: [], departed: [left(decision("d", host: "tokyo"), at: t0)],
                                    display: display, now: at(30))
        let row = try XCTUnwrap(list.ended.first)
        XCTAssertEqual(row.kind, .decision)
        XCTAssertEqual(row.host, "tokyo")
        XCTAssertEqual(row.title, "Ship the retry budget tonight?")
    }

    // MARK: - The banner

    func testTheBannerReadsTheCountAndIsAbsentAtZero() {
        XCTAssertNil(WaitingList.bannerText(count: 0))
        XCTAssertEqual(WaitingList.bannerText(count: 1), "1 waiting on you")
        XCTAssertEqual(WaitingList.bannerText(count: 2), "2 waiting on you")
        XCTAssertEqual(WaitingList.bannerText(count: 12), "12 waiting on you")
    }

    func testTheListsBannerFollowsItsCount() {
        XCTAssertEqual(WaitingList.make(waiting: [decision("d")], departed: [], now: t0).bannerText, "1 waiting on you")
        XCTAssertEqual(WaitingList.make(waiting: [decision("d"), job("j")], departed: [], now: t0).bannerText,
                       "2 waiting on you")
        XCTAssertNil(WaitingList.make(waiting: [], departed: [left(decision("d"), at: t0)], now: at(5)).bannerText,
                     "something just answered is not something waiting")
    }

    // MARK: - Age and time left

    func testAgeReadsInTheLargestWholeUnit() {
        XCTAssertEqual(WaitingList.ageText(since: at(-0), now: t0), "just now")
        XCTAssertEqual(WaitingList.ageText(since: at(-59), now: t0), "just now")
        XCTAssertEqual(WaitingList.ageText(since: at(-60), now: t0), "1 min ago")
        XCTAssertEqual(WaitingList.ageText(since: at(-300), now: t0), "5 min ago")
        XCTAssertEqual(WaitingList.ageText(since: at(-3599), now: t0), "59 min ago")
        XCTAssertEqual(WaitingList.ageText(since: at(-3600), now: t0), "1 h ago")
        XCTAssertEqual(WaitingList.ageText(since: at(-2 * 3600), now: t0), "2 h ago")
        XCTAssertEqual(WaitingList.ageText(since: at(-86_400), now: t0), "1 d ago")
        XCTAssertEqual(WaitingList.ageText(since: at(-3 * 86_400), now: t0), "3 d ago")
    }

    func testAStartTimeAheadOfThisPhonesClockReadsJustNowNotNegative() {
        XCTAssertEqual(WaitingList.ageText(since: at(90), now: t0), "just now")
    }

    func testTimeLeftReadsDownToTimingOut() {
        XCTAssertEqual(WaitingList.timeLeftText(deadline: at(2 * 3600), now: t0), "2 h left")
        XCTAssertEqual(WaitingList.timeLeftText(deadline: at(180), now: t0), "3 min left")
        XCTAssertEqual(WaitingList.timeLeftText(deadline: at(30), now: t0), "under 1 min left")
        XCTAssertEqual(WaitingList.timeLeftText(deadline: at(0), now: t0), "Timing out")
        XCTAssertEqual(WaitingList.timeLeftText(deadline: at(-45), now: t0), "Timing out")
    }

    func testARowsAgeAndTimeLeftFollowTheClockItIsGiven() throws {
        let item = decision("d", since: at(0), deadline: at(600))
        let row = try XCTUnwrap(WaitingList.make(waiting: [item], departed: [], now: t0).answerHere.first)
        XCTAssertEqual(row.age(now: at(0)), "just now")
        XCTAssertEqual(row.age(now: at(120)), "2 min ago")
        XCTAssertEqual(row.timeLeft(now: at(120)), "8 min left")
        XCTAssertEqual(row.timeLeft(now: at(600)), "Timing out")
    }

    // MARK: - Just answered is keyed on the item, not on the row's id

    func testAnItemLiveUnderARequestIdIsNotAlsoJustAnsweredUnderTheSameItemRefWithout() {
        // A departed entry built from a notification has no request id yet; the live row has one.
        let early = PushWaitingItemWire(itemRef: "dec-new", kind: .decision, host: "tokyo", ref: nil)
        let live = decision("dec-new", requestId: "req-new")
        XCTAssertNotEqual(early.id, live.id, "the row ids differ, the item is the same")
        let list = WaitingList.make(waiting: [live], departed: [left(early, at: t0)], now: at(30))
        XCTAssertEqual(list.answerHere.map(\.itemRef), ["dec-new"])
        XCTAssertTrue(list.ended.isEmpty, "live and ended at once")
    }

    func testTwoEndedEntriesForOneItemShowOnce() {
        let a = PushWaitingItemWire(itemRef: "d", kind: .decision, host: "tokyo", ref: nil)
        let b = decision("d", requestId: "req-d")
        let list = WaitingList.make(waiting: [], departed: [left(a, at: t0), left(b, at: at(5))], now: at(30))
        XCTAssertEqual(list.ended.map(\.itemRef), ["d"])
    }

    // MARK: - A hostile host or device name is drawn as plain text

    func testAnEndingLineDropsControlAndBidiCharactersFromANameAndForcesItLeftToRight() throws {
        let hostile = "ev\u{202E}il\u{0007}\u{2066}box"
        let wire = ended(.answered, device: hostile, at: t0)
        let how = try line(for: decision("d"), ended: wire)
        XCTAssertEqual(how, "Answered from " + ApprovalBidi.forced("evilbox"))
        let onHost = try line(for: decision("d"), ended: ended(.ended, host: hostile, at: t0))
        XCTAssertEqual(onHost, "Ended on " + ApprovalBidi.forced("evilbox"))
        let approvalHost = try line(for: approval("a", host: hostile))
        XCTAssertEqual(approvalHost, "Ended on " + ApprovalBidi.forced("evilbox"))
    }

    func testAnEndingLineNeverCarriesAnOverlongNameOrAnEmptyOne() throws {
        let long = String(repeating: "x", count: 200)
        XCTAssertEqual(try line(for: decision("d"), ended: ended(.answered, device: long, host: "tokyo", at: t0)),
                       named("Answered on ", "tokyo"), "an unreadable device name falls back to the host")
        XCTAssertEqual(try line(for: decision("d", host: long), ended: ended(.answered, at: t0)),
                       "Answered on your Mac")
    }

    // MARK: - What a tap on a row opens

    func testADecisionRowWithARequestIdOpensItsCardAndAnApprovalRowItsSession() throws {
        let list = WaitingList.make(waiting: [decision("d", host: "tokyo", requestId: "r1"), approval("a")],
                                    departed: [], now: t0)
        XCTAssertEqual(try XCTUnwrap(list.answerHere.first { $0.itemRef == "d" }).target,
                       .decision(host: "tokyo", requestId: "r1"))
        XCTAssertEqual(try XCTUnwrap(list.answerHere.first { $0.itemRef == "a" }).target, .approval)
    }

    func testADecisionRowWithoutARequestIdOpensNothingAndIsNeverTakenForAnApproval() throws {
        let item = PushWaitingItemWire(itemRef: "d", kind: .decision, host: "tokyo", ref: nil, mayAnswer: true)
        let row = try XCTUnwrap(WaitingList.make(waiting: [item], departed: [], now: t0).answerHere.first)
        XCTAssertEqual(row.target, .nothing)
    }

    // MARK: - hasContent(now:): the section emits nothing when this is false

    func testNothingWaitingMeansNoContentSoNoBlankCard() {
        XCTAssertFalse(WaitingList.hasContent(home: .queue, waiting: [], departed: [], now: t0))
    }

    func testOnlyOtherHomesItemsMeansNoContentOnTheQueueHome() {
        XCTAssertFalse(WaitingList.hasContent(home: .queue, waiting: [decision("d"), review("r")], departed: [], now: t0))
    }

    func testAWaitingQueueItemIsContent() {
        XCTAssertTrue(WaitingList.hasContent(home: .queue, waiting: [job("j")], departed: [], now: t0))
    }

    func testAnEndedItemIsContentUntilItExpiresBetweenFrames() {
        let gone = [left(job("j"), at: t0)]
        XCTAssertTrue(WaitingList.hasContent(home: .queue, waiting: [], departed: gone,
                                             now: at(WaitingList.endedRetention - 1)))
        XCTAssertFalse(WaitingList.hasContent(home: .queue, waiting: [], departed: gone,
                                              now: at(WaitingList.endedRetention + 1)))
    }
}
