// NostromoKit — VoiceJobsReviewsTests.swift
//
// "What jobs are running?" and "Any reviews waiting on me?": two more spoken answers from the same
// `POST /v1/voice/summary` (docs/device-voice.md; golden `tests/fixtures/voice/summary-response.json`).
// Counts only. The primary sends at most 12 `items` across the three groups, so a review count is exact
// only when `waiting.items.count == waiting.count`; a cut list is never given an exact number or a zero.
// The transport is `FakeTvTransport` (TvTestSupport.swift): nothing touches the network.

import Foundation
import XCTest
@testable import NostromoKit

private enum SpokenBodies {
    static let golden: URL = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()   // NostromoKitTests
        .deletingLastPathComponent()   // Tests
        .deletingLastPathComponent()   // NostromoKit
        .deletingLastPathComponent()   // Shared
        .deletingLastPathComponent()   // repo root
        .appendingPathComponent("tests/fixtures/voice/summary-response.json")

    static func data(_ object: Any) -> Data {
        // A literal dictionary of strings, numbers, arrays and NSNull always serialises.
        try! JSONSerialization.data(withJSONObject: object)
    }

    /// `reviews` review items among `sent` waiting items, of `total` waiting (the rest are Mother jobs).
    static func object(running: Int = 0, queued: Int = 0, held: Int = 0, failed: Int = 0,
                       reviews: Int = 0, sent: Int? = nil, total: Int? = nil, stale: Int = 0) -> [String: Any] {
        let sentCount = sent ?? reviews
        let items: [[String: Any]] = (0..<sentCount).map { ["kind": $0 < reviews ? "review" : "mother_job"] }
        func group(_ count: Int) -> [String: Any] { ["count": count, "items": [Any]()] }
        return [
            "v": 1, "profile": "voice", "badge": total ?? sentCount, "complete": true,
            "now": group(0), "decisions": group(0),
            "waiting": ["count": total ?? sentCount, "items": items] as [String: Any],
            "mother": ["running": running, "queued": queued, "held": group(held), "failed_today": group(failed)] as [String: Any],
            "stale_hosts": (0..<stale).map { _ in [String: Any]() },
            "jobs_current": true, "reviews_current": true,
        ]
    }

    /// A summary with nothing to report, with some top-level keys replaced (nil removes the key).
    static func quiet(_ changes: [String: Any?] = [:]) -> Data {
        var body = object()
        for (key, value) in changes { body[key] = value }
        return data(body)
    }

    /// `mother` with some keys replaced (nil removes the key).
    static func mother(_ changes: [String: Any?]) -> Data {
        var mother = object()["mother"] as! [String: Any]
        for (key, value) in changes { mother[key] = value }
        return quiet(["mother": mother])
    }

    /// `waiting` with exactly these keys.
    static func waiting(_ group: Any) -> Data { quiet(["waiting": group]) }

    /// Every way a `..._current` flag can fail to be a yes (nil removes the key).
    static var notCurrent: [(String, Any?)] {
        [("false", false), ("missing", nil), ("null", NSNull()), ("a number", 1), ("a string", "true")]
    }
}

private func jobs(_ running: Int, _ queued: Int, held: Int = 0, failed: Int = 0, notConnected: Int = 0) -> String {
    VoiceJobsAnswer.jobs(running: running, queued: queued, held: held, failedToday: failed,
                         macsNotConnected: notConnected).spoken
}

private let switchedOffSentence =
    "Review notifications are off on this iPhone, so I can't count reviews. Open Nostromo to see them."
private let cutNoneSentence = "I can't tell how many reviews are waiting. Open Nostromo to see."

/// No digit and no word that could be heard as a count or an all clear.
private func assertNoNumberAndNothingLikeZero(_ sentence: String, _ label: String,
                                              file: StaticString = #filePath, line: UInt = #line) {
    XCTAssertNil(sentence.rangeOfCharacter(from: .decimalDigits), "\(label): \(sentence)", file: file, line: line)
    let words = Set(sentence.lowercased().components(separatedBy: CharacterSet.letters.inverted))
    let forbidden: Set<String> = ["no", "none", "nothing", "zero", "one", "two", "three", "four", "five",
                                  "six", "seven", "eight", "nine", "ten"]
    XCTAssertEqual(words.intersection(forbidden), [], "\(label): \(sentence)", file: file, line: line)
}

// MARK: - Jobs sentences

final class VoiceJobsSentenceTests: XCTestCase {

    func test_running_and_queued_for_each_shape() {
        let table: [(Int, Int, String)] = [
            (3, 2, "Three jobs are running and two are queued."),
            (1, 1, "One job is running and one is queued."),
            (3, 0, "Three jobs are running."),
            (1, 0, "One job is running."),
            (0, 2, "No jobs are running and two are queued."),
            (0, 1, "No jobs are running and one is queued."),
            (0, 0, "No jobs are running or queued."),
            (10, 10, "Ten jobs are running and ten are queued."),
            (11, 12, "11 jobs are running and 12 are queued."),
            (42, 0, "42 jobs are running."),
        ]
        for (running, queued, sentence) in table {
            XCTAssertEqual(jobs(running, queued), sentence, "running \(running) queued \(queued)")
        }
    }

    func test_held_jobs_need_you() {
        XCTAssertEqual(jobs(0, 0, held: 1), "No jobs are running or queued. One needs you.")
        XCTAssertEqual(jobs(3, 0, held: 2), "Three jobs are running. Two need you.")
        XCTAssertEqual(jobs(1, 1, held: 11), "One job is running and one is queued. 11 need you.")
    }

    func test_jobs_that_failed_today() {
        XCTAssertEqual(jobs(0, 0, failed: 1), "No jobs are running or queued. One failed today.")
        XCTAssertEqual(jobs(3, 2, failed: 2), "Three jobs are running and two are queued. Two failed today.")
        XCTAssertEqual(jobs(0, 2, failed: 11), "No jobs are running and two are queued. 11 failed today.")
    }

    func test_held_comes_before_failed() {
        XCTAssertEqual(jobs(1, 2, held: 1, failed: 1),
                       "One job is running and two are queued. One needs you. One failed today.")
    }

    func test_a_mac_not_connected_qualifies_the_whole_answer() {
        XCTAssertEqual(jobs(3, 2, notConnected: 1),
                       "On the Macs that are connected, three jobs are running and two are queued. "
                       + "One Mac isn't connected.")
        XCTAssertEqual(jobs(3, 2, held: 2, failed: 1, notConnected: 2),
                       "On the Macs that are connected, three jobs are running and two are queued. "
                       + "Two need you. One failed today. Two Macs aren't connected.")
        XCTAssertEqual(jobs(0, 0, notConnected: 11),
                       "On the Macs that are connected, no jobs are running or queued. 11 Macs aren't connected.")
    }
}

// MARK: - Reviews sentences

final class VoiceReviewsSentenceTests: XCTestCase {

    func test_a_complete_list_gives_the_number() {
        let table: [(Int, String)] = [
            (0, "No reviews are waiting on you."),
            (1, "One review is waiting on you."),
            (3, "Three reviews are waiting on you."),
            (10, "Ten reviews are waiting on you."),
            (11, "11 reviews are waiting on you."),
        ]
        for (count, sentence) in table {
            XCTAssertEqual(VoiceReviewsAnswer.reviews(count: count, macsNotConnected: 0).spoken, sentence)
        }
    }

    func test_a_cut_list_gives_a_lower_bound() {
        let table: [(Int, String)] = [
            (1, "At least one review is waiting on you."),
            (3, "At least three reviews are waiting on you."),
            (11, "At least 11 reviews are waiting on you."),
        ]
        for (count, sentence) in table {
            XCTAssertEqual(VoiceReviewsAnswer.atLeast(count: count, macsNotConnected: 0).spoken, sentence)
        }
    }

    func test_a_mac_not_connected_qualifies_every_numbered_sentence() {
        XCTAssertEqual(VoiceReviewsAnswer.reviews(count: 0, macsNotConnected: 1).spoken,
                       "No reviews are waiting on you on the Macs that are connected. One Mac isn't connected.")
        XCTAssertEqual(VoiceReviewsAnswer.reviews(count: 1, macsNotConnected: 2).spoken,
                       "One review is waiting on you on the Macs that are connected. Two Macs aren't connected.")
        XCTAssertEqual(VoiceReviewsAnswer.atLeast(count: 3, macsNotConnected: 11).spoken,
                       "At least three reviews are waiting on you on the Macs that are connected. "
                       + "11 Macs aren't connected.")
    }

    func test_a_cut_list_with_no_review_seen_gives_no_number() {
        XCTAssertEqual(VoiceReviewsAnswer.cutNoneSeen.spoken, cutNoneSentence)
    }

    func test_the_switch_being_off_says_why_there_is_no_count() {
        XCTAssertEqual(VoiceReviewsAnswer.switchedOff.spoken, switchedOffSentence)
    }
}

// MARK: - Failures

final class VoiceJobsReviewsFailureTests: XCTestCase {

    func test_each_jobs_failure_has_its_own_sentence_with_no_number() {
        let table: [(VoiceJobsAnswer, String)] = [
            (.cantTell, "Your Mac can't tell you about your jobs right now."),
            (.unreachable, "Nostromo can't reach your Macs. Check your VPN."),
            (.notPaired, "This iPhone isn't paired with Nostromo."),
            (.needsSecuring, "Open Nostromo and secure this iPhone first."),
            (.tooOld, "Your Mac's Nostromo needs an update to answer by voice."),
        ]
        for (answer, sentence) in table {
            XCTAssertEqual(answer.spoken, sentence)
            assertNoNumberAndNothingLikeZero(answer.spoken, "\(answer)")
        }
    }

    func test_each_reviews_failure_has_its_own_sentence_with_no_number() {
        let table: [(VoiceReviewsAnswer, String)] = [
            (.cantTell, "Your Mac can't tell how many reviews are waiting right now."),
            (.unreachable, "Nostromo can't reach your Macs. Check your VPN."),
            (.notPaired, "This iPhone isn't paired with Nostromo."),
            (.needsSecuring, "Open Nostromo and secure this iPhone first."),
            (.tooOld, "Your Mac's Nostromo needs an update to answer by voice."),
            (.cutNoneSeen, cutNoneSentence),
            (.switchedOff, switchedOffSentence),
        ]
        for (answer, sentence) in table {
            XCTAssertEqual(answer.spoken, sentence)
            assertNoNumberAndNothingLikeZero(answer.spoken, "\(answer)")
        }
    }

    func test_the_status_decides_the_failure_whatever_the_body_and_the_switch_say() {
        // A body that would read as an all clear at 200.
        let body = SpokenBodies.quiet()
        for status in [201, 204, 400, 403, 405, 426, 429, 500, 502, 503] {
            XCTAssertEqual(VoiceJobsAnswer(status: status, body: body), .cantTell, "status \(status)")
            for off in [false, true, nil] as [Bool?] {
                XCTAssertEqual(VoiceReviewsAnswer(status: status, body: body, reviewsOff: off), .cantTell,
                               "status \(status)")
            }
        }
        XCTAssertEqual(VoiceJobsAnswer(status: 401, body: body), .notPaired)
        XCTAssertEqual(VoiceJobsAnswer(status: 404, body: body), .tooOld)
        for off in [false, true, nil] as [Bool?] {
            XCTAssertEqual(VoiceReviewsAnswer(status: 401, body: body, reviewsOff: off), .notPaired)
            XCTAssertEqual(VoiceReviewsAnswer(status: 404, body: body, reviewsOff: off), .tooOld)
        }
    }

    func test_a_200_that_is_not_a_summary_cannot_tell() {
        for text in ["", "{}", "[]", "null", "<html>", #"{"error":"summary_unavailable"}"#] {
            XCTAssertEqual(VoiceJobsAnswer(status: 200, body: Data(text.utf8)), .cantTell, "body \(text)")
            for off in [false, true, nil] as [Bool?] {
                XCTAssertEqual(VoiceReviewsAnswer(status: 200, body: Data(text.utf8), reviewsOff: off), .cantTell,
                               "body \(text)")
            }
        }
    }
}

// MARK: - Reading jobs from the primary's answer

final class VoiceJobsResponseTests: XCTestCase {

    private func answer(_ body: Data) -> VoiceJobsAnswer { VoiceJobsAnswer(status: 200, body: body) }

    func test_the_golden_response() throws {
        let result = answer(try Data(contentsOf: SpokenBodies.golden))
        XCTAssertEqual(result, .jobs(running: 1, queued: 2, held: 1, failedToday: 1, macsNotConnected: 2))
        XCTAssertEqual(result.spoken, "On the Macs that are connected, one job is running and two are queued. "
                       + "One needs you. One failed today. Two Macs aren't connected.")
    }

    func test_held_and_failed_are_the_true_counts_not_the_items_sent() {
        let body = SpokenBodies.data(SpokenBodies.object(running: 4, queued: 6, held: 20, failed: 13))
        XCTAssertEqual(answer(body), .jobs(running: 4, queued: 6, held: 20, failedToday: 13, macsNotConnected: 0))
    }

    func test_completeness_and_badge_do_not_matter_to_jobs() {
        let expected = VoiceJobsAnswer.jobs(running: 0, queued: 0, held: 0, failedToday: 0, macsNotConnected: 0)
        let changes: [[String: Any?]] = [["complete": false], ["badge": NSNull()], ["badge": nil], ["complete": nil],
                                         ["complete": false, "badge": NSNull()]]
        for change in changes {
            XCTAssertEqual(answer(SpokenBodies.quiet(change)), expected, "\(change)")
        }
    }

    func test_unless_jobs_are_current_it_cannot_tell_whatever_the_counts() {
        for (running, held) in [(0, 0), (3, 2)] {
            for (label, value) in SpokenBodies.notCurrent {
                var body = SpokenBodies.object(running: running, held: held)
                body["jobs_current"] = value
                XCTAssertEqual(answer(SpokenBodies.data(body)), .cantTell, "\(label), running \(running)")
            }
        }
    }

    func test_jobs_do_not_depend_on_reviews_being_current() {
        let expected = VoiceJobsAnswer.jobs(running: 0, queued: 0, held: 0, failedToday: 0, macsNotConnected: 0)
        for (label, value) in SpokenBodies.notCurrent {
            XCTAssertEqual(answer(SpokenBodies.quiet(["reviews_current": value])), expected, label)
        }
    }

    func test_an_older_mac_that_says_neither_cannot_tell() {
        XCTAssertEqual(answer(SpokenBodies.quiet(["jobs_current": nil, "reviews_current": nil])), .cantTell)
    }

    func test_a_missing_field_the_answer_needs_cannot_tell() {
        XCTAssertEqual(answer(SpokenBodies.quiet(["mother": nil])), .cantTell)
        XCTAssertEqual(answer(SpokenBodies.quiet(["stale_hosts": nil])), .cantTell)
        for key in ["running", "queued", "held", "failed_today"] {
            XCTAssertEqual(answer(SpokenBodies.mother([key: nil])), .cantTell, "without mother.\(key)")
        }
        for key in ["held", "failed_today"] {
            XCTAssertEqual(answer(SpokenBodies.mother([key: ["items": [Any]()]])), .cantTell, "\(key) without count")
        }
    }

    func test_a_malformed_field_the_answer_needs_cannot_tell() {
        let bad: [Any] = [NSNull(), "1", 1.5, [Any]()]
        for value in bad {
            for key in ["running", "queued"] {
                XCTAssertEqual(answer(SpokenBodies.mother([key: value])), .cantTell, "\(key) \(value)")
            }
            for key in ["held", "failed_today"] {
                XCTAssertEqual(answer(SpokenBodies.mother([key: ["count": value]])), .cantTell, "\(key) \(value)")
            }
            XCTAssertEqual(answer(SpokenBodies.quiet(["stale_hosts": value is [Any] ? ("oslo" as Any) : value])), .cantTell,
                           "stale_hosts \(value)")
        }
    }
}

// MARK: - Reading reviews from the primary's answer

final class VoiceReviewsResponseTests: XCTestCase {

    private func answer(_ body: Data, off: Bool? = false) -> VoiceReviewsAnswer {
        VoiceReviewsAnswer(status: 200, body: body, reviewsOff: off)
    }

    private func body(reviews: Int, sent: Int? = nil, total: Int? = nil, stale: Int = 0) -> Data {
        SpokenBodies.data(SpokenBodies.object(reviews: reviews, sent: sent, total: total, stale: stale))
    }

    func test_the_golden_response() throws {
        let result = answer(try Data(contentsOf: SpokenBodies.golden))
        XCTAssertEqual(result, .reviews(count: 1, macsNotConnected: 2))
        XCTAssertEqual(result.spoken, "One review is waiting on you on the Macs that are connected. "
                       + "Two Macs aren't connected.")
    }

    func test_only_review_items_are_counted_when_the_list_is_complete() {
        XCTAssertEqual(answer(body(reviews: 3, sent: 7)), .reviews(count: 3, macsNotConnected: 0))
        XCTAssertEqual(answer(body(reviews: 0, sent: 5)), .reviews(count: 0, macsNotConnected: 0))
        XCTAssertEqual(answer(body(reviews: 0)), .reviews(count: 0, macsNotConnected: 0))
        XCTAssertEqual(answer(body(reviews: 11, stale: 1)), .reviews(count: 11, macsNotConnected: 1))
    }

    func test_a_cut_list_never_gives_an_exact_number_or_zero() {
        for total in [13, 20, 100] {
            for sent in [0, 1, 12] {
                for seen in Set([0, min(1, sent), sent]) {
                    let label = "total \(total) sent \(sent) reviews \(seen)"
                    let result = answer(body(reviews: seen, sent: sent, total: total))
                    if seen == 0 {
                        XCTAssertEqual(result, .cutNoneSeen, label)
                    } else {
                        XCTAssertEqual(result, .atLeast(count: seen, macsNotConnected: 0), label)
                        XCTAssertTrue(result.spoken.hasPrefix("At least "), "\(label): \(result.spoken)")
                    }
                }
            }
        }
    }

    func test_a_list_cut_by_one_is_still_cut() {
        XCTAssertEqual(answer(body(reviews: 2, sent: 2, total: 3)), .atLeast(count: 2, macsNotConnected: 0))
        XCTAssertEqual(answer(body(reviews: 0, sent: 2, total: 3)), .cutNoneSeen)
        XCTAssertEqual(answer(body(reviews: 2, sent: 2, total: 3, stale: 2)), .atLeast(count: 2, macsNotConnected: 2))
    }

    func test_with_the_switch_off_and_no_review_seen_it_says_why() {
        XCTAssertEqual(answer(body(reviews: 0), off: true), .switchedOff, "complete, empty")
        XCTAssertEqual(answer(body(reviews: 0, sent: 3), off: true), .switchedOff, "complete, other items")
        XCTAssertEqual(answer(body(reviews: 0, sent: 12, total: 20), off: true), .switchedOff, "cut")
        XCTAssertEqual(answer(body(reviews: 0, stale: 1), off: true), .switchedOff, "a Mac away")
    }

    func test_with_the_switch_off_reviews_that_are_seen_are_answered_normally() {
        XCTAssertEqual(answer(body(reviews: 2), off: true), .reviews(count: 2, macsNotConnected: 0))
        XCTAssertEqual(answer(body(reviews: 2, sent: 12, total: 20), off: true),
                       .atLeast(count: 2, macsNotConnected: 0))
    }

    func test_unless_reviews_are_current_it_cannot_tell_seen_or_not_and_whatever_the_switch_says() {
        for (reviews, total) in [(0, 0), (2, 2), (2, 20)] {
            for (label, value) in SpokenBodies.notCurrent {
                var object = SpokenBodies.object(reviews: reviews, total: total)
                object["reviews_current"] = value
                for off in [false, true, nil] as [Bool?] {
                    XCTAssertEqual(answer(SpokenBodies.data(object), off: off), .cantTell,
                                   "\(label) reviews \(reviews)/\(total) off \(String(describing: off))")
                }
            }
        }
    }

    func test_reviews_do_not_depend_on_jobs_being_current() {
        for (label, value) in SpokenBodies.notCurrent {
            XCTAssertEqual(answer(SpokenBodies.quiet(["jobs_current": value])),
                           .reviews(count: 0, macsNotConnected: 0), label)
        }
    }

    func test_an_older_mac_that_says_neither_cannot_tell() {
        let body = SpokenBodies.quiet(["jobs_current": nil, "reviews_current": nil])
        for off in [false, true, nil] as [Bool?] {
            XCTAssertEqual(answer(body, off: off), .cantTell, "off \(String(describing: off))")
        }
    }

    func test_when_the_phone_never_heard_the_switch_no_review_seen_is_not_an_all_clear() {
        XCTAssertEqual(answer(body(reviews: 0), off: nil), .cantTell, "complete, empty")
        XCTAssertEqual(answer(body(reviews: 0, sent: 3), off: nil), .cantTell, "complete, other items")
        XCTAssertEqual(answer(body(reviews: 0, stale: 1), off: nil), .cantTell, "a Mac away")
        XCTAssertEqual(answer(body(reviews: 0, sent: 12, total: 20), off: nil), .cutNoneSeen, "cut")
    }

    func test_when_the_phone_never_heard_the_switch_reviews_that_are_seen_are_answered_normally() {
        XCTAssertEqual(answer(body(reviews: 2), off: nil), .reviews(count: 2, macsNotConnected: 0))
        XCTAssertEqual(answer(body(reviews: 2, sent: 12, total: 20, stale: 1), off: nil),
                       .atLeast(count: 2, macsNotConnected: 1))
    }

    func test_an_incomplete_summary_or_no_badge_cannot_tell() {
        let changes: [[String: Any?]] = [["complete": false], ["badge": NSNull()], ["badge": nil],
                                         ["complete": false, "badge": NSNull()]]
        for change in changes {
            for off in [false, true, nil] as [Bool?] {
                XCTAssertEqual(answer(SpokenBodies.quiet(change), off: off), .cantTell, "\(change) off \(off)")
            }
        }
    }

    func test_more_items_than_the_count_cannot_tell() {
        XCTAssertEqual(answer(body(reviews: 2, sent: 2, total: 1)), .cantTell)
        XCTAssertEqual(answer(body(reviews: 1, sent: 1, total: 0)), .cantTell)
    }

    func test_a_missing_or_malformed_field_the_answer_needs_cannot_tell() {
        for key in ["waiting", "complete", "stale_hosts"] {
            XCTAssertEqual(answer(SpokenBodies.quiet([key: nil])), .cantTell, "without \(key)")
        }
        XCTAssertEqual(answer(SpokenBodies.quiet(["stale_hosts": "oslo"])), .cantTell)
        let groups: [Any] = [
            NSNull(),
            ["items": [Any]()],
            ["count": 0],
            ["count": "0", "items": [Any]()] as [String: Any],
            ["count": 0, "items": NSNull()] as [String: Any],
            ["count": 1, "items": [[String: Any]()]] as [String: Any],
            ["count": 1, "items": [["kind": 7]]] as [String: Any],
            ["count": 1, "items": ["review"]] as [String: Any],
        ]
        for group in groups {
            XCTAssertEqual(answer(SpokenBodies.waiting(group)), .cantTell, "waiting \(group)")
        }
    }

    func test_nothing_but_the_kind_of_an_item_is_read_or_spoken() {
        let item: [String: Any] = ["kind": "review", "host": 7, "work": "yes", "name": "Fix the billing export",
                                   "repo": "acme/widgets", "title": "Quarterly secrets", "number": 4321]
        let result = answer(SpokenBodies.waiting(["count": 1, "items": [item]] as [String: Any]))
        XCTAssertEqual(result, .reviews(count: 1, macsNotConnected: 0))
        XCTAssertEqual(result.spoken, "One review is waiting on you.")
    }

    func test_no_host_or_name_from_the_golden_response_is_spoken() throws {
        let data = try Data(contentsOf: SpokenBodies.golden)
        var secrets = [String]()
        func collect(_ value: Any) {
            if let object = value as? [String: Any] {
                for (key, child) in object {
                    if ["host", "name", "agent", "repo", "title"].contains(key), let text = child as? String {
                        secrets.append(text)
                    }
                    collect(child)
                }
            } else if let array = value as? [Any] {
                array.forEach(collect)
            }
        }
        collect(try JSONSerialization.jsonObject(with: data))
        XCTAssertTrue(Set(secrets).isSuperset(of: ["kobe", "oslo", "PORT-12", "Port the exporter"]),
                      "the golden no longer holds the text to leak")

        let sentences = [VoiceJobsAnswer(status: 200, body: data).spoken, answer(data).spoken,
                         answer(data, off: true).spoken]
        for sentence in sentences {
            for text in secrets {
                XCTAssertFalse(sentence.localizedCaseInsensitiveContains(text), "spoke \(text): \(sentence)")
            }
        }
    }
}

// MARK: - Asking

/// Answers an all clear, but only after `seconds`, and takes no notice of cancellation.
private struct SlowSpokenTransport: TvTransport {
    let seconds: Double

    func send(_ request: TvRequest) async throws -> TvResponse {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            DispatchQueue.global().asyncAfter(deadline: .now() + seconds) { continuation.resume() }
        }
        return TvResponse(status: 200, body: SpokenBodies.quiet())
    }
}

final class VoiceJobsReviewsClientTests: XCTestCase {

    private func pin() throws -> ServerPin {
        try XCTUnwrap(ServerPin(fp: String(repeating: "A", count: 43)))
    }

    private func credential(pinned: Bool = true) throws -> DeviceCredential {
        let serverPin = try pin()
        return DeviceCredential(token: "current-token", deviceId: "dev_1", serverId: "srv_1", name: "Phone",
                                serverPin: pinned ? serverPin : nil, tokenSecured: pinned,
                                previousToken: "previous-token")
    }

    private func transport(_ status: Int = 200, _ body: Data = SpokenBodies.quiet()) -> FakeTvTransport {
        FakeTvTransport([.respond(TvResponse(status: status, body: body))])
    }

    private func calendar(_ zone: String) throws -> Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = try XCTUnwrap(TimeZone(identifier: zone))
        return calendar
    }

    private func assertPinnedPost(_ fake: FakeTvTransport, file: StaticString = #filePath,
                                  line: UInt = #line) throws -> TvRequest {
        XCTAssertEqual(fake.requests.count, 1, file: file, line: line)
        let request = try XCTUnwrap(fake.requests.first, file: file, line: line)
        XCTAssertEqual(request.server, TvServer(host: "primary.test", port: 4242), file: file, line: line)
        XCTAssertEqual(request.path, "/v1/voice/summary", file: file, line: line)
        XCTAssertEqual(request.bearer, "current-token", file: file, line: line)
        XCTAssertEqual(request.pin, .pinned(try pin()), file: file, line: line)
        return request
    }

    func test_the_jobs_question_sends_the_local_midnight_of_the_phone() async throws {
        // (zone, now in epoch seconds, that zone's midnight that day in epoch ms)
        let table: [(String, TimeInterval, Int64)] = [
            // 2026-01-15 03:00Z is still the 14th in Chicago and already noon on the 15th in Tokyo.
            ("America/Chicago", 1_768_446_000, 1_768_370_400_000),
            ("Asia/Tokyo", 1_768_446_000, 1_768_402_800_000),
            // Noon on the spring-forward day: midnight was still on standard time (11 hours ago).
            ("America/Chicago", 1_772_989_200, 1_772_949_600_000),
            // Noon on the fall-back day: midnight was still on daylight time (13 hours ago).
            ("America/Chicago", 1_793_556_000, 1_793_509_200_000),
            // Exactly midnight is its own day start.
            ("America/Chicago", 1_768_456_800, 1_768_456_800_000),
        ]
        for (zone, now, midnight) in table {
            let fake = transport()
            _ = await VoiceSummaryClient(transport: fake)
                .askJobs(credential: try credential(), host: "primary.test", port: 4242,
                         now: Date(timeIntervalSince1970: now), calendar: try calendar(zone))
            let request = try assertPinnedPost(fake)
            let body = try tvBodyObject(request.body)
            XCTAssertEqual(body as NSDictionary, ["v": 1, "day_start_ms": NSNumber(value: midnight)] as NSDictionary, "\(zone) \(now)")
            XCTAssertFalse(String(decoding: request.body, as: UTF8.self).contains("."), "milliseconds are whole")
        }
    }

    func test_the_reviews_question_posts_only_the_version() async throws {
        let fake = transport()
        _ = await VoiceSummaryClient(transport: fake)
            .askReviews(credential: try credential(), host: "primary.test", port: 4242, reviewsOff: false)
        let request = try assertPinnedPost(fake)
        XCTAssertEqual(try tvBodyObject(request.body) as NSDictionary, ["v": 1] as NSDictionary)
    }

    func test_both_questions_answer_with_what_the_primary_said() async throws {
        let body = SpokenBodies.data(SpokenBodies.object(running: 3, queued: 2, reviews: 1))
        let jobsResult = await VoiceSummaryClient(transport: transport(200, body))
            .askJobs(credential: try credential(), host: "primary.test", port: 4242,
                     now: Date(timeIntervalSince1970: 1_768_446_000), calendar: try calendar("UTC"))
        XCTAssertEqual(jobsResult, .jobs(running: 3, queued: 2, held: 0, failedToday: 0, macsNotConnected: 0))

        let reviewsResult = await VoiceSummaryClient(transport: transport(200, body))
            .askReviews(credential: try credential(), host: "primary.test", port: 4242, reviewsOff: false)
        XCTAssertEqual(reviewsResult, .reviews(count: 1, macsNotConnected: 0))

        let offResult = await VoiceSummaryClient(transport: transport())
            .askReviews(credential: try credential(), host: "primary.test", port: 4242, reviewsOff: true)
        XCTAssertEqual(offResult, .switchedOff)

        let unheardResult = await VoiceSummaryClient(transport: transport())
            .askReviews(credential: try credential(), host: "primary.test", port: 4242, reviewsOff: nil)
        XCTAssertEqual(unheardResult, .cantTell)
    }

    func test_a_refused_token_is_not_paired_and_nothing_is_retried() async throws {
        let refused = Data(#"{"error":"unknown"}"#.utf8)
        let jobsFake = transport(401, refused)
        let jobsResult = await VoiceSummaryClient(transport: jobsFake)
            .askJobs(credential: try credential(), host: "primary.test", port: 4242,
                     now: Date(timeIntervalSince1970: 1_768_446_000), calendar: try calendar("UTC"))
        XCTAssertEqual(jobsResult, .notPaired)
        XCTAssertEqual(jobsFake.requests.map(\.bearer), ["current-token"])

        let reviewsFake = transport(401, refused)
        let reviewsResult = await VoiceSummaryClient(transport: reviewsFake)
            .askReviews(credential: try credential(), host: "primary.test", port: 4242, reviewsOff: false)
        XCTAssertEqual(reviewsResult, .notPaired)
        XCTAssertEqual(reviewsFake.requests.map(\.bearer), ["current-token"])
    }

    func test_without_a_pairing_an_address_or_a_pin_nothing_is_sent() async throws {
        let paired = try credential()
        let unpinned = try credential(pinned: false)
        let utc = try calendar("UTC")
        let now = Date(timeIntervalSince1970: 1_768_446_000)
        let cases: [(String, DeviceCredential?, String?, VoiceJobsAnswer, VoiceReviewsAnswer)] = [
            ("no credential", nil, "primary.test", .notPaired, .notPaired),
            ("no address", paired, nil, .notPaired, .notPaired),
            ("empty address", paired, "", .notPaired, .notPaired),
            ("no pin", unpinned, "primary.test", .needsSecuring, .needsSecuring),
        ]
        for (label, credential, host, expectedJobs, expectedReviews) in cases {
            let fake = transport()
            let client = VoiceSummaryClient(transport: fake)
            let jobsResult = await client.askJobs(credential: credential, host: host, port: 4242,
                                                  now: now, calendar: utc)
            let reviewsResult = await client.askReviews(credential: credential, host: host, port: 4242,
                                                        reviewsOff: true)
            XCTAssertEqual(jobsResult, expectedJobs, label)
            XCTAssertEqual(reviewsResult, expectedReviews, label)
            XCTAssertTrue(fake.requests.isEmpty, label)
        }
    }

    func test_every_connection_failure_is_unreachable_and_is_not_retried() async throws {
        for error in [TvTransportError.unreachable, .keyChanged, .notP256] {
            let jobsFake = FakeTvTransport([.fail(error)])
            let jobsResult = await VoiceSummaryClient(transport: jobsFake)
                .askJobs(credential: try credential(), host: "primary.test", port: 4242,
                         now: Date(timeIntervalSince1970: 1_768_446_000), calendar: try calendar("UTC"))
            XCTAssertEqual(jobsResult, .unreachable, "\(error)")
            XCTAssertEqual(jobsFake.requests.count, 1, "\(error)")

            let reviewsFake = FakeTvTransport([.fail(error)])
            let reviewsResult = await VoiceSummaryClient(transport: reviewsFake)
                .askReviews(credential: try credential(), host: "primary.test", port: 4242, reviewsOff: true)
            XCTAssertEqual(reviewsResult, .unreachable, "\(error)")
            XCTAssertEqual(reviewsFake.requests.count, 1, "\(error)")
        }
    }

    func test_past_the_deadline_both_say_unreachable_without_waiting_for_the_transport() async throws {
        let client = VoiceSummaryClient(transport: SlowSpokenTransport(seconds: 5), deadline: .milliseconds(100))
        let paired = try credential()
        let utc = try calendar("UTC")
        let clock = ContinuousClock()

        var start = clock.now
        let jobsResult = await client.askJobs(credential: paired, host: "primary.test", port: 4242,
                                              now: Date(timeIntervalSince1970: 1_768_446_000), calendar: utc)
        XCTAssertEqual(jobsResult, .unreachable)
        XCTAssertLessThan(start.duration(to: clock.now), .seconds(3))

        start = clock.now
        let reviewsResult = await client.askReviews(credential: paired, host: "primary.test", port: 4242,
                                                    reviewsOff: false)
        XCTAssertEqual(reviewsResult, .unreachable)
        XCTAssertLessThan(start.duration(to: clock.now), .seconds(3))
    }
}
