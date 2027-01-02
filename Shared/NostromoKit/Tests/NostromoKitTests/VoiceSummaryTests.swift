// NostromoKit — VoiceSummaryTests.swift
//
// "Does anything need me in Nostromo?": the spoken answer built from `POST /v1/voice/summary`
// (docs/device-voice.md; golden `tests/fixtures/voice/summary-response.json`). Siri speaks to whoever is
// in earshot, so the sentence holds counts only, and it never says "nothing needs you" unless the Mac
// said it can tell. While `stale_hosts` lists Macs that are not connected, every count is qualified.
// The transport is `FakeTvTransport` (TvTestSupport.swift): nothing touches the network.

import Foundation
import XCTest
@testable import NostromoKit

private enum VoiceBodies {
    static let golden: URL = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()   // NostromoKitTests
        .deletingLastPathComponent()   // Tests
        .deletingLastPathComponent()   // NostromoKit
        .deletingLastPathComponent()   // Shared
        .deletingLastPathComponent()   // repo root
        .appendingPathComponent("tests/fixtures/voice/summary-response.json")

    static func object(now: Int = 0, waiting: Int = 0, decisions: Int = 0, running: Int = 0) -> [String: Any] {
        func group(_ count: Int) -> [String: Any] { ["count": count, "items": [Any]()] }
        return [
            "v": 1, "profile": "voice", "badge": now + waiting + decisions, "complete": true,
            "now": group(now), "waiting": group(waiting), "decisions": group(decisions),
            "mother": ["running": running, "queued": 0],
            "stale_hosts": [Any](),
            "jobs_current": true, "reviews_current": true,
        ]
    }

    static func data(_ object: [String: Any]) -> Data {
        // A literal dictionary of strings, numbers, arrays and NSNull always serialises.
        try! JSONSerialization.data(withJSONObject: object)
    }

    /// A summary with nothing to report, with some top-level keys replaced (nil removes the key).
    static func quiet(_ changes: [String: Any?] = [:]) -> Data {
        var body = object()
        for (key, value) in changes { body[key] = value }
        return data(body)
    }
}

private func spoken(_ needsYou: Int, _ motherRunning: Int, notConnected: Int = 0) -> String {
    VoiceAnswer.counts(needsYou: needsYou, motherRunning: motherRunning, macsNotConnected: notConnected).spoken
}

/// Every answer that is not a count.
private let failures: [VoiceAnswer] = [.cantTell, .unreachable, .notPaired, .needsSecuring, .tooOld]

// MARK: - The sentence

final class VoiceAnswerSentenceTests: XCTestCase {

    func test_the_needs_you_sentence_for_each_count() {
        let table: [(Int, String)] = [
            (0, "Nothing needs you."),
            (1, "One thing needs you."),
            (2, "Two things need you."),
            (3, "Three things need you."),
            (4, "Four things need you."),
            (5, "Five things need you."),
            (6, "Six things need you."),
            (7, "Seven things need you."),
            (8, "Eight things need you."),
            (9, "Nine things need you."),
            (10, "Ten things need you."),
            (11, "11 things need you."),
            (42, "42 things need you."),
        ]
        for (count, sentence) in table {
            XCTAssertEqual(spoken(count, 0), "\(sentence) Mother isn't running any jobs.", "needsYou \(count)")
        }
    }

    func test_the_mother_sentence_for_each_count() {
        let table: [(Int, String)] = [
            (0, "Mother isn't running any jobs."),
            (1, "Mother is running one job."),
            (2, "Mother is running two jobs."),
            (3, "Mother is running three jobs."),
            (10, "Mother is running ten jobs."),
            (11, "Mother is running 11 jobs."),
        ]
        for (count, sentence) in table {
            XCTAssertEqual(spoken(0, count), "Nothing needs you. \(sentence)", "motherRunning \(count)")
        }
    }

    func test_both_counts_are_spoken_as_one_pair_of_sentences() {
        XCTAssertEqual(spoken(2, 3), "Two things need you. Mother is running three jobs.")
    }

    func test_one_mac_not_connected_means_nothing_needs_you_is_said_only_of_the_connected_ones() {
        XCTAssertEqual(spoken(0, 0, notConnected: 1),
                       "Nothing needs you on the Macs that are connected. "
                       + "Mother isn't running any jobs on them. One Mac isn't connected.")
    }

    func test_one_mac_not_connected_qualifies_both_non_zero_counts() {
        XCTAssertEqual(spoken(2, 3, notConnected: 1),
                       "Two things need you on the Macs that are connected. "
                       + "Mother is running three jobs on them. One Mac isn't connected.")
        XCTAssertEqual(spoken(1, 1, notConnected: 1),
                       "One thing needs you on the Macs that are connected. "
                       + "Mother is running one job on them. One Mac isn't connected.")
    }

    func test_the_not_connected_sentence_for_two_or_more_macs() {
        let table: [(Int, String)] = [
            (2, "Two Macs aren't connected."),
            (3, "Three Macs aren't connected."),
            (10, "Ten Macs aren't connected."),
            (11, "11 Macs aren't connected."),
        ]
        for (count, sentence) in table {
            XCTAssertEqual(spoken(0, 0, notConnected: count),
                           "Nothing needs you on the Macs that are connected. "
                           + "Mother isn't running any jobs on them. \(sentence)", "notConnected \(count)")
        }
    }

    func test_each_failure_has_its_own_sentence() {
        XCTAssertEqual(VoiceAnswer.cantTell.spoken, "Your Mac can't tell what needs you right now.")
        XCTAssertEqual(VoiceAnswer.unreachable.spoken, "Nostromo can't reach your Macs. Check your VPN.")
        XCTAssertEqual(VoiceAnswer.notPaired.spoken, "This iPhone isn't paired with Nostromo.")
        XCTAssertEqual(VoiceAnswer.needsSecuring.spoken, "Open Nostromo and secure this iPhone first.")
        XCTAssertEqual(VoiceAnswer.tooOld.spoken, "Your Mac's Nostromo needs an update to answer by voice.")
    }

    func test_a_failure_never_sounds_like_an_all_clear_and_never_holds_a_number() {
        for answer in failures {
            XCTAssertFalse(answer.spoken.localizedCaseInsensitiveContains("nothing needs you"), "\(answer)")
            XCTAssertNil(answer.spoken.rangeOfCharacter(from: .decimalDigits), "\(answer)")
        }
    }
}

// MARK: - Reading the primary's answer

final class VoiceAnswerResponseTests: XCTestCase {

    private func answer(_ body: Data, status: Int = 200) -> VoiceAnswer {
        VoiceAnswer(status: status, body: body)
    }

    func test_the_golden_response_says_five_things_need_you_and_mother_runs_one_job() throws {
        let result = answer(try Data(contentsOf: VoiceBodies.golden))
        XCTAssertEqual(result, .counts(needsYou: 5, motherRunning: 1, macsNotConnected: 2))
        XCTAssertEqual(result.spoken, "Five things need you on the Macs that are connected. "
                       + "Mother is running one job on them. Two Macs aren't connected.")
    }

    func test_no_host_or_name_from_the_golden_response_is_spoken() throws {
        let data = try Data(contentsOf: VoiceBodies.golden)
        var private_ = [String]()
        func collect(_ value: Any) {
            if let object = value as? [String: Any] {
                for (key, child) in object {
                    if key == "host" || key == "name", let text = child as? String { private_.append(text) }
                    collect(child)
                }
            } else if let array = value as? [Any] {
                array.forEach(collect)
            }
        }
        collect(try JSONSerialization.jsonObject(with: data))
        XCTAssertTrue(Set(private_).isSuperset(of: ["oslo", "wk-old"]),
                      "the golden no longer holds the not-connected hosts to leak")

        let sentence = answer(data).spoken
        for text in private_ {
            XCTAssertFalse(sentence.localizedCaseInsensitiveContains(text), "spoke \(text)")
        }
    }

    func test_needs_you_adds_the_true_counts_of_all_three_groups_not_the_items_sent() {
        // `items` is capped (12 across the groups); `count` is always the true number.
        let body = VoiceBodies.data(VoiceBodies.object(now: 20, waiting: 7, decisions: 3, running: 2))
        XCTAssertEqual(answer(body), .counts(needsYou: 30, motherRunning: 2, macsNotConnected: 0))
    }

    func test_the_counts_come_from_the_groups_and_mother_not_from_badge_or_activity() {
        var body = VoiceBodies.object(now: 1, waiting: 1, decisions: 1, running: 4)
        body["badge"] = 99
        body["activity"] = ["sessions_working": 7, "mother_running": 8]
        body["mother"] = ["running": 4, "queued": 6, "held": ["count": 5, "items": [Any]()]]
        XCTAssertEqual(answer(VoiceBodies.data(body)), .counts(needsYou: 3, motherRunning: 4, macsNotConnected: 0))
    }

    func test_a_complete_summary_with_nothing_in_it_is_an_all_clear() {
        XCTAssertEqual(answer(VoiceBodies.quiet()), .counts(needsYou: 0, motherRunning: 0, macsNotConnected: 0))
    }

    func test_every_entry_in_stale_hosts_is_one_mac_not_connected_whatever_it_holds() {
        // Only the number of entries is used; nothing inside one is read.
        let entries: [Any] = [["host": "oslo", "work": false, "last_seen_ms": 1],
                              [String: Any](), ["host": 7, "work": "yes"], NSNull(), "odd"]
        for count in [1, entries.count] {
            let body = VoiceBodies.quiet(["stale_hosts": Array(entries.prefix(count))])
            XCTAssertEqual(answer(body), .counts(needsYou: 0, motherRunning: 0, macsNotConnected: count))
        }
    }

    func test_a_stale_hosts_that_is_not_an_array_cannot_tell() {
        let malformed: [Any] = [NSNull(), [String: Any](), ["host": "oslo"], "", "oslo", 0, 2, false]
        for value in malformed {
            XCTAssertEqual(answer(VoiceBodies.quiet(["stale_hosts": value])), .cantTell, "stale_hosts \(value)")
        }
    }

    func test_an_incomplete_summary_cannot_tell_even_with_zero_counts() {
        XCTAssertEqual(answer(VoiceBodies.quiet(["complete": false])), .cantTell)
        XCTAssertEqual(answer(VoiceBodies.quiet(["complete": false, "badge": NSNull()])), .cantTell)
    }

    func test_a_null_or_missing_badge_cannot_tell_even_with_zero_counts() {
        XCTAssertEqual(answer(VoiceBodies.quiet(["badge": NSNull()])), .cantTell)
        XCTAssertEqual(answer(VoiceBodies.quiet(["badge": nil])), .cantTell)
    }

    func test_unless_jobs_and_reviews_are_both_current_it_cannot_tell_whatever_the_counts() {
        // nil removes the key. A number or a string is not a yes.
        let unknown: [(String, Any?)] = [("false", false), ("missing", nil), ("null", NSNull()),
                                         ("a number", 1), ("a string", "true")]
        for (now, running) in [(0, 0), (3, 2)] {
            for flag in ["jobs_current", "reviews_current"] {
                for (label, value) in unknown {
                    var body = VoiceBodies.object(now: now, running: running)
                    body[flag] = value
                    XCTAssertEqual(answer(VoiceBodies.data(body)), .cantTell, "\(flag) \(label), now \(now)")
                }
            }
        }
    }

    func test_an_older_mac_that_says_neither_cannot_tell() {
        XCTAssertEqual(answer(VoiceBodies.quiet(["jobs_current": nil, "reviews_current": nil])), .cantTell)
    }

    func test_a_200_missing_what_the_answer_needs_cannot_tell() {
        for key in ["now", "waiting", "decisions", "mother", "complete", "stale_hosts"] {
            XCTAssertEqual(answer(VoiceBodies.quiet([key: nil])), .cantTell, "without \(key)")
        }
        XCTAssertEqual(answer(VoiceBodies.quiet(["now": ["items": [Any]()]])), .cantTell, "a group without count")
        XCTAssertEqual(answer(VoiceBodies.quiet(["mother": ["queued": 0]])), .cantTell, "mother without running")
    }

    func test_a_200_that_is_not_a_summary_cannot_tell() {
        for text in ["", "{}", "[]", "null", "<html>", #"{"error":"summary_unavailable"}"#] {
            XCTAssertEqual(answer(Data(text.utf8)), .cantTell, "body \(text)")
        }
    }

    func test_401_means_this_phone_is_not_paired() {
        for code in ["unknown", "revoked"] {
            XCTAssertEqual(answer(Data(#"{"error":"\#(code)"}"#.utf8), status: 401), .notPaired, code)
        }
    }

    func test_404_means_the_mac_is_too_old() {
        XCTAssertEqual(answer(Data(#"{"error":"not_found"}"#.utf8), status: 404), .tooOld)
    }

    func test_any_other_status_cannot_tell_whatever_the_body_says() {
        // A body that would read as an all clear at 200.
        for status in [201, 204, 400, 403, 405, 426, 429, 500, 502, 503] {
            XCTAssertEqual(answer(VoiceBodies.quiet(), status: status), .cantTell, "status \(status)")
        }
    }
}

// MARK: - Asking

/// Answers an all clear, but only after `seconds`, and takes no notice of cancellation.
private struct DeafTvTransport: TvTransport {
    let seconds: Double

    func send(_ request: TvRequest) async throws -> TvResponse {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            DispatchQueue.global().asyncAfter(deadline: .now() + seconds) { continuation.resume() }
        }
        return TvResponse(status: 200, body: VoiceBodies.quiet())
    }
}

final class VoiceSummaryClientTests: XCTestCase {

    private func pin() throws -> ServerPin {
        try XCTUnwrap(ServerPin(fp: String(repeating: "A", count: 43)))
    }

    private func credential(pinned: Bool = true) throws -> DeviceCredential {
        let serverPin = try pin()
        return DeviceCredential(token: "current-token", deviceId: "dev_1", serverId: "srv_1", name: "Phone",
                                serverPin: pinned ? serverPin : nil, tokenSecured: pinned,
                                previousToken: "previous-token")
    }

    private func transport(_ status: Int = 200, _ body: Data = VoiceBodies.quiet()) -> FakeTvTransport {
        FakeTvTransport([.respond(TvResponse(status: status, body: body))])
    }

    func test_it_posts_the_voice_summary_once_with_the_current_token_and_the_pin() async throws {
        let fake = transport()
        _ = await VoiceSummaryClient(transport: fake)
            .ask(credential: try credential(), host: "primary.test", port: 4242)

        XCTAssertEqual(fake.requests.count, 1)
        let request = try XCTUnwrap(fake.requests.first)
        XCTAssertEqual(request.server, TvServer(host: "primary.test", port: 4242))
        XCTAssertEqual(request.path, "/v1/voice/summary")
        XCTAssertEqual(request.bearer, "current-token")
        XCTAssertEqual(request.pin, .pinned(try pin()))
        let body = try XCTUnwrap(try JSONSerialization.jsonObject(with: request.body) as? [String: Any])
        XCTAssertEqual(body as NSDictionary, ["v": 1] as NSDictionary)
    }

    func test_it_answers_with_what_the_primary_said() async throws {
        let fake = transport(200, VoiceBodies.data(VoiceBodies.object(now: 2, running: 3)))
        let result = await VoiceSummaryClient(transport: fake)
            .ask(credential: try credential(), host: "primary.test", port: 4242)
        XCTAssertEqual(result, .counts(needsYou: 2, motherRunning: 3, macsNotConnected: 0))
    }

    func test_a_refused_token_is_not_paired_and_the_previous_token_is_never_tried() async throws {
        let fake = transport(401, Data(#"{"error":"unknown"}"#.utf8))
        let result = await VoiceSummaryClient(transport: fake)
            .ask(credential: try credential(), host: "primary.test", port: 4242)
        XCTAssertEqual(result, .notPaired)
        XCTAssertEqual(fake.requests.map(\.bearer), ["current-token"])
    }

    func test_without_a_credential_or_an_address_it_is_not_paired_and_sends_nothing() async throws {
        let paired = try credential()
        let cases: [(String, DeviceCredential?, String?)] = [
            ("no credential", nil, "primary.test"),
            ("no address", paired, nil),
            ("empty address", paired, ""),
            ("neither", nil, nil),
        ]
        for (label, credential, host) in cases {
            let fake = transport()
            let result = await VoiceSummaryClient(transport: fake).ask(credential: credential, host: host, port: 4242)
            XCTAssertEqual(result, .notPaired, label)
            XCTAssertTrue(fake.requests.isEmpty, label)
        }
    }

    func test_a_pairing_with_no_server_pin_needs_securing_and_sends_nothing() async throws {
        let fake = transport()
        let result = await VoiceSummaryClient(transport: fake)
            .ask(credential: try credential(pinned: false), host: "primary.test", port: 4242)
        XCTAssertEqual(result, .needsSecuring)
        XCTAssertTrue(fake.requests.isEmpty, "a token must never go out unpinned")
    }

    func test_every_connection_failure_is_unreachable() async throws {
        for error in [TvTransportError.unreachable, .keyChanged, .notP256] {
            let fake = FakeTvTransport([.fail(error)])
            let result = await VoiceSummaryClient(transport: fake)
                .ask(credential: try credential(), host: "primary.test", port: 4242)
            XCTAssertEqual(result, .unreachable, "\(error)")
        }
    }

    func test_past_the_deadline_it_says_unreachable_without_waiting_for_the_transport() async throws {
        let client = VoiceSummaryClient(transport: DeafTvTransport(seconds: 5), deadline: .milliseconds(100))
        let paired = try credential()
        let clock = ContinuousClock()
        let start = clock.now
        let result = await client.ask(credential: paired, host: "primary.test", port: 4242)
        let elapsed = start.duration(to: clock.now)

        XCTAssertEqual(result, .unreachable)
        XCTAssertLessThan(elapsed, .seconds(3), "Siri was kept waiting for a transport that ignores cancellation")
    }
}
