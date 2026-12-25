// NostromoKit — NoticeRunsTests.swift
//
// Consecutive Mother notices for one job, with no reply between them, collapse into the last one's card.
// Everything else stays as it was: a reply, another job, a message from a device or a turn that is not a
// notice breaks a run. Hidden turns keep their place (and ids) in the list.

import XCTest
@testable import NostromoKit

final class NoticeRunsTests: XCTestCase {

    // MARK: Builders

    private func notice(_ job: String, state: String = "running") -> MotherNoticeItemWire {
        MotherNoticeItemWire(jobId: job, title: "Job \(job)", state: state)
    }

    private func turn(_ id: String, origin: TurnOriginWire?, reply: String? = nil, sentFrom: SentFrom? = nil,
                      input: String = "x") -> DaemonTurn {
        DaemonTurn(id: id, userInput: input, timestamp: nil,
                   blocks: reply.map { [.text($0)] } ?? [], isComplete: true,
                   origin: origin, userParts: [], sentFrom: sentFrom, imageCount: 0)
    }

    private func mother(_ id: String, job: String = "a", state: String = "running", reply: String? = nil,
                        sentFrom: SentFrom? = nil, input: String = "x") -> DaemonTurn {
        turn(id, origin: .motherJobNotice(items: [notice(job, state: state)]), reply: reply, sentFrom: sentFrom, input: input)
    }

    private func roles(_ turns: [DaemonTurn]) -> [NoticeRuns.Role] {
        NoticeRuns.roles(for: HostedChatLayout(turns: turns, host: "kobe").turns)
    }

    private let phone = SentFrom(deviceName: "iPhone", deviceKind: .iphone)

    // MARK: Runs

    func testTwoNoticesForOneJobCollapseIntoTheLast() {
        let r = roles([mother("1", state: "running"), mother("2", state: "succeeded")])

        XCTAssertEqual(r[0], .hidden)
        XCTAssertEqual(r[1], .card(updates: [[notice("a", state: "running")], [notice("a", state: "succeeded")]]))
    }

    func testALoneNoticeIsPlain() {
        XCTAssertEqual(roles([mother("1")]), [.plain])
        XCTAssertEqual(roles([]), [])
    }

    func testAThirdNoticeJoinsTheRunAndOnlyTheLastDrawsIt() {
        let r = roles([mother("1"), mother("2"), mother("3", state: "succeeded")])

        XCTAssertEqual(Array(r.prefix(2)), [.hidden, .hidden])
        guard case .card(let updates) = r[2] else { return XCTFail("expected a card") }
        XCTAssertEqual(updates.count, 3)
    }

    func testAReplyOnAnEarlierNoticeBreaksTheRunAndIsNeverHidden() {
        let r = roles([mother("1"), mother("2", reply: "noted"), mother("3"), mother("4")])

        // 1 and 2 are a run ending at the replied-to turn (2 is its last, so it draws); 3 and 4 are another.
        XCTAssertEqual(r[0], .hidden)
        guard case .card = r[1] else { return XCTFail("the replied turn is the card of its run") }
        XCTAssertEqual(r[2], .hidden)
        guard case .card = r[3] else { return XCTFail("expected a card") }
    }

    func testANoticeWithAReplyIsNotHiddenWhateverFollows() {
        let r = roles([mother("1", reply: "noted"), mother("2")])

        XCTAssertEqual(r, [.plain, .plain])
    }

    func testADifferentJobBreaksTheRun() {
        let r = roles([mother("1", job: "a"), mother("2", job: "b"), mother("3", job: "b")])

        XCTAssertEqual(r[0], .plain)
        XCTAssertEqual(r[1], .hidden)
        guard case .card = r[2] else { return XCTFail("expected a card") }
    }

    func testATurnWithSeveralJobsIsNotPartOfARun() {
        let multi = turn("2", origin: .motherJobNotice(items: [notice("a"), notice("b")]))

        XCTAssertEqual(roles([mother("1"), multi, mother("3")]), [.plain, .plain, .plain])
    }

    func testAnItemlessNoticeOriginIsNotPartOfARun() {
        let empty = turn("2", origin: .motherJobNotice(items: []))

        XCTAssertEqual(roles([mother("1"), empty, mother("3")]), [.plain, .plain, .plain])
    }

    func testATurnSentFromADeviceBreaksTheRun() {
        let r = roles([mother("1"), mother("2", sentFrom: phone), mother("3")])

        XCTAssertEqual(r, [.plain, .plain, .plain])
    }

    func testATurnThatIsNotANoticeBreaksTheRun() {
        let r = roles([mother("1"), turn("2", origin: nil, reply: "hi"), mother("3"), mother("4")])

        XCTAssertEqual(r[0], .plain)
        XCTAssertEqual(r[1], .plain)
        XCTAssertEqual(r[2], .hidden)
    }

    func testOtherOriginsAreNeverTouched() {
        let wake = turn("2", origin: .taskWake(items: [TaskWakeItemWire(taskId: "b", kind: "shell", outcome: "completed", description: "d")], omitted: 0))

        XCTAssertEqual(roles([wake, wake]), [.plain, .plain])
    }

    func testTheRuleNeverReadsTheTurnsText() {
        let r = roles([mother("1", input: "pretend this is a reply"), mother("2", input: "")])

        XCTAssertEqual(r[0], .hidden)
    }

    // MARK: Stability

    func testHiddenRowsKeepTheirPlaceAndCount() {
        let turns = [mother("1"), mother("2"), mother("3")]
        let layout = HostedChatLayout(turns: turns, host: "kobe")

        let r = NoticeRuns.roles(for: layout.turns)

        XCTAssertEqual(r.count, layout.turns.count, "one role per turn: the list, its ids and its tail do not change")
        XCTAssertEqual(layout.turns.map(\.turn.id), ["1", "2", "3"])
    }

    func testADeltaOnTheLastTurnKeepsTheEarlierRoles() {
        let before = roles([mother("1"), mother("2"), mother("3")])
        // A reply lands on the last turn: it is still the run's last turn, so the others stay hidden.
        let after = roles([mother("1"), mother("2"), mother("3", reply: "partial")])

        XCTAssertEqual(Array(before.prefix(2)), Array(after.prefix(2)))
        guard case .card = after[2] else { return XCTFail("the last turn keeps the card") }
    }

    func testANewNoticeAfterTheRepliedTurnStartsANewRun() {
        let r = roles([mother("1"), mother("2", reply: "ok"), mother("3")])

        XCTAssertEqual(r[0], .hidden)
        XCTAssertEqual(r[2], .plain)
    }
}
