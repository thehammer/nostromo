// NostromoKit — WaitingPushFixturesTests.swift
//
// The primary's facts for the "Waiting on you" list, read from the fixtures the daemon's own tests pin so
// the phone and the primary cannot drift apart:
//
//   tests/fixtures/push-vocab/push_waiting_facts.json            a `push_waiting` frame with all three kinds of facts
//   tests/fixtures/push-detail/decision_detail_may_answer.json   `push_detail` for a decision: may_answer, request_id
//   tests/fixtures/push-detail/decision_detail_ended_by_device.json  how a decision ended
//   tests/fixtures/push-detail/approval_detail_ended.json        how an approval ended
//   tests/fixtures/push-detail/approval_detail.json              may_answer on an approval's answer
//
// Facts the phone does not know are absent, never guessed: an item with no `may_answer` is not answerable
// here, and a date or id the phone cannot read is simply missing.

import XCTest
@testable import NostromoKit

final class WaitingPushFixturesTests: XCTestCase {

    // MARK: Fixtures

    private func repoRoot() -> URL {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url
    }

    private func load(_ path: String) throws -> [String: Any] {
        let url = repoRoot().appendingPathComponent(path)
        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path), "fixture not found at \(url.path)")
        return try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
    }

    private func data(_ object: [String: Any]) throws -> Data { try JSONSerialization.data(withJSONObject: object) }

    private func section(_ name: String, of fixture: [String: Any]) throws -> [String: Any] {
        try XCTUnwrap(fixture[name] as? [String: Any], "fixture section \(name)")
    }

    private func detail(_ name: String, in file: String) throws -> PushDetailWire {
        let frame = try section(name, of: load("tests/fixtures/push-detail/\(file)"))
        return try XCTUnwrap(PushDetailWire.parse(data(frame)), "\(name) parses")
    }

    /// The fixtures' one clock: 2026-12-14T10:00:00Z.
    private var fixtureTime: Date { Date(timeIntervalSince1970: 1_797_242_400) }

    // MARK: - push_waiting

    func testTheFixtureIsTheTimeTheseTestsAssume() {
        let parsed = ISO8601DateFormatter().date(from: "2026-12-14T10:00:00Z")
        XCTAssertEqual(parsed, fixtureTime)
    }

    func testPushWaitingFactsDecodeWithThreeItemsAndTheirBadge() throws {
        let frame = try load("tests/fixtures/push-vocab/push_waiting_facts.json")
        guard case .pushWaiting(let items, let badge) = ServerMsg.decode(from: try data(frame)) else {
            return XCTFail("push_waiting did not decode")
        }
        XCTAssertEqual(badge, 3)
        XCTAssertEqual(items.count, 3)
        XCTAssertEqual(items.map(\.kind), [.decision, .decision, .approval])
        XCTAssertEqual(items.map(\.host), ["tokyo", "tokyo", "sendai"])
    }

    func testAnAnswerableDecisionCarriesItsAgentDeadlineAndRequestId() throws {
        let items = try waitingFacts()
        let item = try XCTUnwrap(items.first)
        XCTAssertTrue(item.mayAnswer)
        XCTAssertEqual(item.agentClass, "claudia")
        XCTAssertEqual(item.since, fixtureTime)
        XCTAssertEqual(item.deadline, fixtureTime.addingTimeInterval(300))
        XCTAssertEqual(item.requestId, "00000000-0000-4000-8000-000000000001")
        XCTAssertNil(item.tag)
    }

    func testADecisionThatStaysOnItsHostIsNotAnswerableHereAndHasNoDeadline() throws {
        let item = try XCTUnwrap(try waitingFacts().dropFirst().first)
        XCTAssertFalse(item.mayAnswer, "absent on the wire means no")
        XCTAssertEqual(item.agentClass, "perri")
        XCTAssertEqual(item.since, fixtureTime)
        XCTAssertNil(item.deadline)
        XCTAssertEqual(item.requestId, "00000000-0000-4000-8000-000000000002")
    }

    func testAnApprovalCarriesItsFocusTagAndNoRequestId() throws {
        let item = try XCTUnwrap(try waitingFacts().last)
        XCTAssertEqual(item.kind, .approval)
        XCTAssertTrue(item.mayAnswer)
        XCTAssertEqual(item.agentClass, "fred")
        XCTAssertEqual(item.tag, "claudia-7f3a9c")
        XCTAssertNil(item.requestId)
        XCTAssertNil(item.deadline)
    }

    func testTheFixturesThreeItemsAreThreeRowsTheListCountsAgainstTheBadge() throws {
        let frame = try load("tests/fixtures/push-vocab/push_waiting_facts.json")
        guard case .pushWaiting(let items, let badge) = ServerMsg.decode(from: try data(frame)) else {
            return XCTFail("push_waiting did not decode")
        }
        let list = WaitingList.make(waiting: items, departed: [], now: fixtureTime.addingTimeInterval(60))
        XCTAssertEqual(list.count, badge)
        XCTAssertEqual(list.answerHere.count, 2, "the answerable decision and the approval")
        XCTAssertEqual(list.needsMac.count, 1, "the decision that stays on tokyo")
    }

    private func waitingFacts() throws -> [PushWaitingItemWire] {
        let frame = try load("tests/fixtures/push-vocab/push_waiting_facts.json")
        guard case .pushWaiting(let items, _) = ServerMsg.decode(from: try data(frame)) else {
            XCTFail("push_waiting did not decode")
            return []
        }
        return items
    }

    // MARK: - push_waiting, leniently

    private func decodeWaiting(_ items: [[String: Any]]) throws -> [PushWaitingItemWire] {
        guard case .pushWaiting(let decoded, _) = ServerMsg.decode(
            from: try data(["type": "push_waiting", "badge": items.count, "items": items])) else {
            XCTFail("push_waiting did not decode")
            return []
        }
        return decoded
    }

    func testAFactOfTheWrongTypeIsMissingNotAReasonToDropTheItem() throws {
        let items = try decodeWaiting([[
            "item_ref": "x1", "kind": "decision", "host": "tokyo",
            "may_answer": "yes", "since": "last tuesday", "deadline": 12, "request_id": 7, "agent_class": 3, "tag": false,
        ]])
        let item = try XCTUnwrap(items.first, "the item is still on the list")
        XCTAssertFalse(item.mayAnswer, "only a real true opens an answer here")
        XCTAssertNil(item.since)
        XCTAssertNil(item.deadline)
        XCTAssertNil(item.requestId)
        XCTAssertNil(item.agentClass)
        XCTAssertNil(item.tag)
    }

    func testAnOldPrimaryThatSendsNoNewFactsStillDecodes() throws {
        let items = try decodeWaiting([["item_ref": "x1", "kind": "mother", "host": "kobe", "ref": "Job 3f9a1c2e"]])
        let item = try XCTUnwrap(items.first)
        XCTAssertEqual(item.kind, .mother)
        XCTAssertEqual(item.ref, "Job 3f9a1c2e")
        XCTAssertFalse(item.mayAnswer)
        XCTAssertNil(item.since)
        XCTAssertNil(item.deadline)
    }

    func testTimesWithOrWithoutFractionalSecondsBothRead() throws {
        let items = try decodeWaiting([[
            "item_ref": "x1", "kind": "decision", "host": "tokyo",
            "since": "2026-12-14T10:00:00Z", "deadline": "2026-12-14T10:05:00.500Z",
        ]])
        let item = try XCTUnwrap(items.first)
        XCTAssertEqual(item.since, fixtureTime)
        XCTAssertEqual(try XCTUnwrap(item.deadline).timeIntervalSince(fixtureTime), 300.5, accuracy: 0.01)
    }

    func testAnItemMissingItsRefKindOrHostIsDroppedAndTheOthersStay() throws {
        let items = try decodeWaiting([
            ["kind": "decision", "host": "tokyo"],
            ["item_ref": "x3", "kind": "decision"],
            ["item_ref": "x5", "host": "tokyo"],
            ["item_ref": "x4", "kind": "approval", "host": "sendai", "may_answer": true],
        ])
        XCTAssertEqual(items.map(\.itemRef), ["x4"])
    }

    func testAKindThisBuildDoesNotKnowIsKeptSoTheListCountsWhatTheBadgeCounts() throws {
        let frame = try data(["type": "push_waiting", "badge": 2, "items": [
            ["item_ref": "x1", "kind": "decision", "host": "tokyo", "may_answer": true, "request_id": "r1"],
            ["item_ref": "x2", "kind": "brand-new-kind", "host": "tokyo", "may_answer": true],
        ]])
        guard case .pushWaiting(let items, let badge)? = ServerMsg.decodePushFrame(type_: "push_waiting", data: frame) else {
            return XCTFail("push_waiting did not decode")
        }
        let list = WaitingList.make(waiting: items, departed: [], now: fixtureTime)
        XCTAssertEqual(list.count, badge, "list == badge, whatever the kind")
        let generic = try XCTUnwrap(list.needsMac.first { $0.itemRef == "x2" })
        XCTAssertEqual(generic.title, "Needs your Mac")
        XCTAssertNotNil(generic.footnote, "an unknown kind is never answered here")
        XCTAssertEqual(generic.target, .nothing)
    }

    // MARK: - push_detail: may_answer and request_id

    func testADecisionAnswerSaysThisPhoneMayAnswerAndNamesTheRequest() throws {
        let answer = try detail("may_answer", in: "decision_detail_may_answer.json")
        XCTAssertTrue(answer.waiting)
        XCTAssertTrue(answer.mayAnswer)
        XCTAssertEqual(answer.host, "tokyo")
        XCTAssertEqual(answer.requestId, "00000000-0000-4000-8000-000000000001")
        XCTAssertNil(answer.ended)
    }

    func testADecisionAnswerThatSaysNothingOfMayAnswerMeansNo() throws {
        let answer = try detail("stays_on_host", in: "decision_detail_may_answer.json")
        XCTAssertTrue(answer.waiting)
        XCTAssertFalse(answer.mayAnswer)
        XCTAssertEqual(answer.requestId, "00000000-0000-4000-8000-000000000002")
    }

    func testAnApprovalAnswerCarriesMayAnswerOnlyWhenTheWireSaysSo() throws {
        XCTAssertTrue(try detail("waiting_with_tag", in: "approval_detail.json").mayAnswer)
        XCTAssertFalse(try detail("waiting_without_tag", in: "approval_detail.json").mayAnswer)
        let gone = try detail("not_waiting", in: "approval_detail.json")
        XCTAssertFalse(gone.mayAnswer)
        XCTAssertNil(gone.requestId)
        XCTAssertNil(gone.ended)
    }

    func testAMayAnswerThatIsNotABooleanMeansNo() throws {
        let frame: [String: Any] = ["type": "push_detail", "item_ref": "x1", "waiting": true, "host": "tokyo",
                                    "may_answer": "yes", "request_id": 12]
        let answer = try XCTUnwrap(PushDetailWire.parse(data(frame)))
        XCTAssertFalse(answer.mayAnswer)
        XCTAssertNil(answer.requestId)
        XCTAssertTrue(answer.waiting)
    }

    // MARK: - push_detail: how it ended

    func testAnAnswerAtTheMacSaysWhichMac() throws {
        let ended = try XCTUnwrap(detail("answered_at_the_mac", in: "decision_detail_ended_by_device.json").ended)
        XCTAssertEqual(ended, PushEndedWire(how: .answered, byDevice: nil, byHost: "tokyo", at: fixtureTime))
    }

    func testAnAnswerFromADeviceSaysWhichDevice() throws {
        let answer = try detail("answered_by_device", in: "decision_detail_ended_by_device.json")
        XCTAssertFalse(answer.waiting)
        XCTAssertEqual(answer.ended, PushEndedWire(how: .answered, byDevice: "Ada's iPad", byHost: nil, at: fixtureTime))
    }

    func testATimeoutAndACancellationNameNeitherDeviceNorHost() throws {
        let timedOut = try XCTUnwrap(detail("timed_out", in: "decision_detail_ended_by_device.json").ended)
        XCTAssertEqual(timedOut, PushEndedWire(how: .timedOut, at: fixtureTime))
        let cancelled = try XCTUnwrap(detail("cancelled", in: "decision_detail_ended_by_device.json").ended)
        XCTAssertEqual(cancelled, PushEndedWire(how: .cancelled, at: fixtureTime))
    }

    func testADismissalAtTheMacSaysWhichMac() throws {
        let ended = try XCTUnwrap(detail("dismissed_at_the_mac", in: "decision_detail_ended_by_device.json").ended)
        XCTAssertEqual(ended, PushEndedWire(how: .dismissed, byDevice: nil, byHost: "sendai", at: fixtureTime))
    }

    func testAnApprovalTheSessionAnsweredItselfEndedOnItsHost() throws {
        let answer = try detail("session_answered", in: "approval_detail_ended.json")
        XCTAssertFalse(answer.waiting)
        XCTAssertEqual(answer.ended, PushEndedWire(how: .ended, byDevice: nil, byHost: "sendai", at: fixtureTime))
    }

    func testEveryHowTheFixturesNameIsOneThePhoneKnows() throws {
        let fixture = try load("tests/fixtures/push-detail/decision_detail_ended_by_device.json")
        var seen = Set<PushEndedWire.How>()
        for name in fixture.keys {
            let wire = try XCTUnwrap(PushDetailWire.parse(data(section(name, of: fixture))), name)
            seen.insert(try XCTUnwrap(wire.ended, "\(name) has an ending").how)
        }
        XCTAssertEqual(seen, [.answered, .dismissed, .timedOut, .cancelled])
    }

    func testAHowThePhoneDoesNotKnowIsNoEndingButTheAnswerStillParses() throws {
        let frame: [String: Any] = ["type": "push_detail", "item_ref": "x1", "waiting": false,
                                    "ended": ["how": "teleported", "at": "2026-12-14T10:00:00Z"]]
        let answer = try XCTUnwrap(PushDetailWire.parse(data(frame)))
        XCTAssertEqual(answer.itemRef, "x1")
        XCTAssertFalse(answer.waiting)
        XCTAssertNil(answer.ended)
    }

    func testAnEndingWithNoReadableTimeOrNotAnObjectIsNoEnding() throws {
        for ended in [["how": "answered"], ["how": "answered", "at": "yesterday"]] as [[String: Any]] {
            let frame: [String: Any] = ["type": "push_detail", "item_ref": "x1", "waiting": false, "ended": ended]
            XCTAssertNil(try XCTUnwrap(PushDetailWire.parse(data(frame))).ended, "\(ended)")
        }
        let frame: [String: Any] = ["type": "push_detail", "item_ref": "x1", "waiting": false, "ended": "answered"]
        XCTAssertNil(try XCTUnwrap(PushDetailWire.parse(data(frame))).ended)
    }

    func testAnEndingFromTheFixturesReadsAsTheLineTheOperatorSees() throws {
        let answer = try detail("answered_by_device", in: "decision_detail_ended_by_device.json")
        let item = PushWaitingItemWire(itemRef: answer.itemRef, kind: .decision, host: "tokyo", ref: nil)
        let list = WaitingList.make(waiting: [], departed: [PushDepartedItem(item: item, at: fixtureTime, ended: answer.ended)],
                                    now: fixtureTime.addingTimeInterval(120))
        XCTAssertEqual(list.ended.first?.how, named("Answered from ", "Ada's iPad"))
    }
}
