// NostromoKit — WatchNeedsYouTests.swift
//
// The Apple Watch's one list, "what needs you". What the operator must be able to rely on:
//
//   - The number is the phone's app-icon badge (`push_waiting.badge`), and it is unknown, never 0, when the
//     snapshot has no `push_waiting`; the state is then "unknown", not "quiet", unless something makes it red.
//   - An approval the phone's list leaves out (the watch holds no Act key) is still said: a host with a held
//     count and no approval row is red and says to see the iPhone, without making a row or changing the count.
//   - Grouped by host; red before amber, oldest first. Red is a waiting approval or a session with a problem;
//     amber is anything else waiting. Red and amber differ in shape as well as colour.
//   - A host with nothing waiting is one line; a host the primary has not heard from says so.
//   - Never more than the phone shows: no prompt, view name, job title, repository or PR reference; a work
//     host gets fixed phrases only; a withheld session is agent and host; redaction keeps the counts.
//
// Frames are built as the wire sends them and decoded by the real decoder; the golden snapshot is read by
// path. The clock is injected.

import XCTest
@testable import NostromoKit

// MARK: - Frames as the wire sends them

/// Snapshot frames as JSON objects (also used by `WatchListModelTests` to build snapshot bodies).
enum WatchFrames {

    /// The `minute`th minute after 10:00 on the day the fixtures wait.
    static func at(_ minute: Int) -> String { String(format: "2026-12-14T10:%02d:00Z", minute) }

    static func date(_ minute: Int) -> Date? { ISO8601Timestamp.parse(at(minute)) }

    /// `object` through the real decoder; a frame that does not decode is a mistake in the test.
    static func hosted(_ object: [String: Any], file: StaticString = #filePath, line: UInt = #line) -> HostedServerMsg {
        let data = (try? JSONSerialization.data(withJSONObject: object)) ?? Data()
        let frame = ServerMsg.decodeHosted(from: data)
        if case .unknown = frame.msg { XCTFail("the fixture frame did not decode: \(object)", file: file, line: line) }
        return frame
    }

    private static func stamped(_ object: [String: Any], _ host: String?) -> [String: Any] {
        var object = object
        if let host { object["host"] = host }
        return object
    }

    static func waiting(_ items: [[String: Any]], badge: Int? = nil) -> [String: Any] {
        ["type": "push_waiting", "badge": badge ?? items.count, "items": items]
    }

    static func item(_ ref: String, _ kind: String, host: String, since: Int? = nil, agent: String? = nil,
                     tag: String? = nil, requestId: String? = nil, ref label: String? = nil) -> [String: Any] {
        var item: [String: Any] = ["item_ref": ref, "kind": kind, "host": host]
        if let since { item["since"] = at(since) }
        if let agent { item["agent_class"] = agent }
        if let tag { item["tag"] = tag }
        if let requestId { item["request_id"] = requestId }
        if let label { item["ref"] = label }
        if kind == "approval" || kind == "decision" { item["may_answer"] = true }
        return item
    }

    static func hosts(_ hosts: [[String: Any]]) -> [String: Any] { ["type": "hosts", "hosts": hosts] }

    static func host(_ name: String, _ egress: String = "personal") -> [String: Any] {
        ["name": name, "egress": egress]
    }

    static func focuses(_ focuses: [[String: Any]], host: String? = nil) -> [String: Any] {
        stamped(["type": "focus_registry_updated", "focuses": focuses], host)
    }

    static func focus(_ tag: String, agent: String = "cody", label: String? = nil,
                      displayName: String = "Display") -> [String: Any] {
        var focus: [String: Any] = ["tag": tag, "agent_name": agent, "display_name": displayName, "is_built_in": false]
        if let label { focus["label"] = label }
        return focus
    }

    static func sessions(_ sessions: [[String: Any]], host: String? = nil) -> [String: Any] {
        stamped(["type": "session_list_resp", "sessions": sessions], host)
    }

    /// `problems` sends all four activity fields; `nil` sends none, as an older daemon does.
    static func session(_ tag: String, agent: String = "cody", viewName: String = "View",
                        problems: Int? = nil) -> [String: Any] {
        var session: [String: Any] = ["tag": tag, "agent_name": agent, "view_name": viewName, "alive": true,
                                      "remote_control": false, "state": "idle"]
        if let problems {
            session["activity_epoch"] = "epoch-1"
            session["agent_turns"] = 3
            session["agent_messages"] = 2
            session["agent_problems"] = problems
        }
        return session
    }

    static func decisionRequest(_ requestId: String, tag: String, host: String? = nil,
                                prompt: String = "Which one?") -> [String: Any] {
        stamped(["type": "decision_request", "request_id": requestId, "tag": tag, "prompt": prompt,
                 "choices": [["id": "a", "label": "A"]]], host)
    }

    static func approvalPending(_ tag: String, count: Int, host: String? = nil) -> [String: Any] {
        stamped(["type": "approval_pending", "tag": tag, "count": count], host)
    }

    static func jobs(_ jobs: [[String: Any]], host: String? = nil) -> [String: Any] {
        stamped(["type": "mother_jobs", "jobs": jobs], host)
    }

    static func job(_ ref: String, pausedReason: String? = nil, activity: String? = nil,
                    title: String = "A job", repo: String = "repo", question: String? = nil) -> [String: Any] {
        var job: [String: Any] = ["id": "20261214T095000Z-\(ref)", "state": "awaiting", "title": title, "repo": repo]
        if let pausedReason { job["paused_reason"] = pausedReason }
        if let activity { job["activity"] = activity }
        if let question { job["question"] = question }
        return job
    }
}

// MARK: - Tests

final class WatchNeedsYouTests: XCTestCase {

    private typealias F = WatchFrames

    private var now: Date { WatchFrames.date(59)! }

    private func make(_ frames: [[String: Any]], primaryName: String = "tokyo", roster: HostRoster = HostRoster(),
                      redacted: Bool = false) -> WatchNeedsYou {
        make(decoded: frames.map { F.hosted($0) }, primaryName: primaryName, roster: roster, redacted: redacted)
    }

    private func make(decoded frames: [HostedServerMsg], primaryName: String = "tokyo",
                      roster: HostRoster = HostRoster(), redacted: Bool = false) -> WatchNeedsYou {
        WatchNeedsYou.make(content: WatchSnapshotContent(frames: frames), primaryName: primaryName,
                           roster: roster, redacted: redacted, now: now)
    }

    private func goldenFrames() throws -> [HostedServerMsg] {
        let object = try tvBodyObject(goldenWatchSnapshot())
        let wire = try XCTUnwrap(object["frames"] as? [[String: Any]])
        return wire.map { F.hosted($0) }
    }

    private func roster(_ hosts: [HostInfoWire]) -> HostRoster {
        var roster = HostRoster()
        roster.apply(hosts)
        return roster
    }

    private func section(_ list: WatchNeedsYou, _ id: String, file: StaticString = #filePath,
                         line: UInt = #line) throws -> WatchNeedsYou.Section {
        try XCTUnwrap(list.sections.first { $0.id == id },
                      "no section \"\(id)\" in \(list.sections.map(\.id))", file: file, line: line)
    }

    private func rows(_ list: WatchNeedsYou) -> [WatchNeedsYou.Row] { list.sections.flatMap(\.rows) }

    private func row(_ list: WatchNeedsYou, _ itemRef: String, file: StaticString = #filePath,
                     line: UInt = #line) throws -> WatchNeedsYou.Row {
        try XCTUnwrap(rows(list).first { $0.itemRefs.contains(itemRef) }, "no row for \(itemRef)",
                      file: file, line: line)
    }

    /// Every string the screen could draw.
    private func shownText(_ list: WatchNeedsYou) -> String {
        var parts: [String?] = []
        for section in list.sections {
            parts += [section.host, section.line, section.lastKnownLabel]
            for row in section.rows { parts += [row.host, row.label, row.why, row.detail] }
        }
        return parts.compactMap { $0 }.joined(separator: "\n")
    }

    private func approvalCopy(_ host: String) -> String {
        "Waiting for approval: answer it on your iPhone or \(ReasonPhrases.hostText(host)!)"
    }

    // MARK: - The golden snapshot

    /// The plan wrote this as `TabBadges.queue(waiting:)`, before the badges were split into homes (#805):
    /// `queue` now counts only Mother items. What it meant is the phone's app-icon badge, which is
    /// Sessions + Queue + Perri == `push_waiting.badge`.
    func testTheGoldensCountIsThePhonesAppIconBadge() throws {
        let content = WatchSnapshotContent(frames: try goldenFrames())
        let waiting = try XCTUnwrap(content.waiting)
        let list = make(decoded: try goldenFrames())

        XCTAssertEqual(content.badge, 2)
        XCTAssertEqual(list.count, 2)
        XCTAssertEqual(list.countText, "2")
        let sessions = TabBadges.sessions(waiting: waiting)
        let queue = TabBadges.queue(waiting: waiting)
        let perri = TabBadges.perri(waiting: waiting)
        XCTAssertEqual(list.count, sessions + queue + perri)
    }

    func testTheGoldenListsKobeInRedAboveThePrimaryWithNothingWaiting() throws {
        let list = make(decoded: try goldenFrames())

        XCTAssertEqual(list.state, .red)
        XCTAssertEqual(list.sections.map(\.id), ["kobe", ""])
        XCTAssertEqual(list.sections.map(\.level), [.red, .quiet])
        let kobe = try section(list, "kobe")
        XCTAssertEqual(kobe.host, "kobe")
        XCTAssertNil(kobe.line)
        XCTAssertFalse(kobe.isUnheard)
        let primary = try section(list, "")
        XCTAssertEqual(primary.host, "tokyo")
        XCTAssertTrue(primary.rows.isEmpty)
        XCTAssertEqual(primary.line, "tokyo: nothing waiting")
    }

    func testTheGoldensRowsAreTheApprovalThenTheDecision() throws {
        let kobe = try section(make(decoded: try goldenFrames()), "kobe")

        XCTAssertEqual(kobe.rows.map(\.itemRefs), [["0123456789abcdef"], ["fedcba9876543210"]])
        XCTAssertEqual(kobe.rows.map(\.level), [.red, .amber])
        XCTAssertEqual(kobe.rows.map(\.shape), [.filled, .outline])
        XCTAssertEqual(kobe.rows.map(\.host), ["kobe", "kobe"])
        // kobe's `cody-1` has no focus entry (the primary's `cody-1` is another session), so the asking
        // agent names it; the decision has no tag and finds `cody-2` through kobe's `decision_request`.
        XCTAssertEqual(kobe.rows.map(\.label), ["Claudia", "Cody"])
        XCTAssertEqual(kobe.rows.map(\.why), [approvalCopy("kobe"), "Asked a question"])
        XCTAssertEqual(kobe.rows.map(\.detail), [nil, nil])
        XCTAssertEqual(kobe.rows.map(\.since),
                       [ISO8601Timestamp.parse("2026-12-14T10:00:00Z"), ISO8601Timestamp.parse("2026-12-14T10:01:00Z")])
    }

    func testTheGoldenShowsNoPromptChoiceJobTitleOrAnotherHostsLabel() throws {
        let text = shownText(make(decoded: try goldenFrames()))

        for hidden in ["Which database?", "Postgres", "Port the importer", "PORT-12"] {
            XCTAssertFalse(text.contains(hidden), "\(hidden) is shown in:\n\(text)")
        }
    }

    // MARK: - The count

    func testTheCountIsTheFramesBadgeNotTheNumberOfRows() {
        let list = make([F.waiting([F.item("a", "decision", host: "tokyo")], badge: 5)])

        XCTAssertEqual(list.count, 5)
        XCTAssertEqual(list.countText, "5")
    }

    func testWithoutAPushWaitingFrameTheCountIsUnknownAndNothingClaimsNothingWaiting() throws {
        let content = WatchSnapshotContent(frames: [F.hosted(F.hosts([F.host("kobe")]))])
        XCTAssertNil(content.waiting)
        XCTAssertNil(content.badge)

        let list = make([F.hosts([F.host("kobe")]),
                         F.decisionRequest("req-1", tag: "cody-2", host: "kobe")])

        XCTAssertNil(list.count, "unknown, never 0")
        XCTAssertNil(list.countText)
        XCTAssertEqual(list.state, .unknown)
        XCTAssertEqual(try section(list, "kobe").line, "kobe: waiting list not available")
        XCTAssertEqual(try section(list, "").line, "tokyo: waiting list not available")
        XCTAssertFalse(shownText(list).contains("nothing waiting"))
    }

    func testAZeroCountHasNoNumberToDrawAndEveryHostSaysNothingWaiting() throws {
        let list = make([F.hosts([F.host("kobe")]), F.waiting([])])

        XCTAssertEqual(list.count, 0)
        XCTAssertNil(list.countText, "\"0\" is never drawn")
        XCTAssertEqual(list.state, .quiet)
        XCTAssertEqual(try section(list, "kobe").line, "kobe: nothing waiting")
        XCTAssertEqual(try section(list, "").line, "tokyo: nothing waiting")
        XCTAssertFalse(try section(list, "kobe").isUnheard)
        XCTAssertNil(try section(list, "kobe").lastKnownLabel)
    }

    // MARK: - Order

    func testSectionsAreRedThenAmberThenQuietAndOldestFirstWithinAColour() {
        let list = make([
            F.hosts([F.host("amber-old"), F.host("amber-new"), F.host("red-new"), F.host("red-old"),
                     F.host("idle")]),
            F.waiting([
                F.item("1", "decision", host: "amber-old", since: 1),
                F.item("2", "approval", host: "red-new", since: 8, tag: "a"),
                F.item("3", "decision", host: "amber-new", since: 5),
                F.item("4", "approval", host: "red-old", since: 6, tag: "b"),
            ]),
        ])

        let withRows = list.sections.filter { !$0.rows.isEmpty }.map(\.id)
        XCTAssertEqual(withRows, ["red-old", "red-new", "amber-old", "amber-new"])
        XCTAssertEqual(list.sections.map(\.level), [.red, .red, .amber, .amber, .quiet, .quiet])
    }

    func testRowsAreRedBeforeAmberThenOldestFirstWithUndatedLast() throws {
        let list = make([F.waiting([
            F.item("undated", "decision", host: "tokyo"),
            F.item("amber-1", "decision", host: "tokyo", since: 1),
            F.item("red-5", "approval", host: "tokyo", since: 5, tag: "a"),
            F.item("amber-0", "mother", host: "tokyo", since: 0, ref: "Job 3f9a1c2e"),
            F.item("red-3", "approval", host: "tokyo", since: 3, tag: "b"),
        ])])

        XCTAssertEqual(try section(list, "").rows.map(\.itemRefs),
                       [["red-3"], ["red-5"], ["amber-0"], ["amber-1"], ["undated"]])
    }

    func testEveryWaitingItemIsOnExactlyOneRowWithItsOwnId() {
        let refs = ["d1", "d2", "a1", "a2", "m1", "r1", "r2", "g1"]
        let list = make([F.hosts([F.host("kobe")]), F.waiting([
            F.item("d1", "decision", host: "tokyo", requestId: "q1"),
            F.item("d2", "decision", host: "kobe", requestId: "q2"),
            F.item("a1", "approval", host: "kobe", tag: "cody-1"),
            F.item("a2", "approval", host: "tokyo", tag: "cody-1"),
            F.item("m1", "mother", host: "kobe", ref: "Job 3f9a1c2e"),
            F.item("r1", "review", host: "kobe", ref: "PR #1"),
            F.item("r2", "review", host: "kobe", ref: "PR #2"),
            F.item("g1", "something_new", host: "tokyo"),
        ])])

        XCTAssertEqual(rows(list).flatMap(\.itemRefs).sorted(), refs.sorted())
        XCTAssertEqual(Set(rows(list).map(\.id)).count, rows(list).count)
    }

    // MARK: - Hosts

    func testAnItemFromNoKnownSatelliteIsThePrimarysUnderItsOwnHostName() throws {
        let list = make([F.waiting([F.item("d", "decision", host: "tokyo")])], primaryName: "tokyo.example")

        XCTAssertEqual(list.sections.map(\.id), [""])
        XCTAssertEqual(try section(list, "").host, "tokyo.example")
        XCTAssertEqual(try section(list, "").rows.count, 1)
        XCTAssertNil(try section(list, "").line)
    }

    func testAnItemFromASatelliteTheWatchNeverHeardOfDoesNotRenameThePrimary() throws {
        let list = make([F.hosts([F.host("kobe")]), F.waiting([F.item("d", "decision", host: "osaka")])])

        XCTAssertEqual(list.sections.map(\.id).sorted(), ["", "kobe"])
        let primary = try section(list, "")
        XCTAssertEqual(primary.host, "tokyo")
        XCTAssertEqual(primary.rows.map(\.itemRefs), [["d"]])
        XCTAssertNil(primary.line)
    }

    func testAPrimaryWithNothingWaitingIsListedUnderThePairingsName() throws {
        let list = make([F.hosts([F.host("kobe")]), F.waiting([F.item("d", "decision", host: "kobe")])],
                        primaryName: "tokyo.example")

        XCTAssertEqual(try section(list, "").host, "tokyo.example")
        XCTAssertEqual(try section(list, "").line, "tokyo.example: nothing waiting")
    }

    func testAHostThePrimaryNoLongerListsSaysNotHeardFromWithItsLastSeenTime() throws {
        let seen = WatchFrames.date(0)!.addingTimeInterval(-7200)
        let known = roster([HostInfoWire(name: "sendai", egress: .personal, lastSeen: seen)])

        let list = make([F.hosts([F.host("kobe")]), F.waiting([])], roster: known)

        let sendai = try section(list, "sendai")
        XCTAssertTrue(sendai.isUnheard)
        XCTAssertEqual(sendai.line, "sendai: not heard from")
        let expected = HostScopeOptions.lastKnownLabel(
            HostEntry(name: "sendai", egress: .personal, isPrimary: false, connected: false, lastSeen: seen),
            now: now)
        XCTAssertNotNil(expected)
        XCTAssertEqual(sendai.lastKnownLabel, expected)
        XCTAssertFalse(try section(list, "kobe").isUnheard)
        XCTAssertFalse(try section(list, "").isUnheard)
    }

    func testAnUnheardHostsWaitingItemsStayOnTheListAndItStillSaysNotHeardFrom() throws {
        let known = roster([HostInfoWire(name: "sendai", egress: .personal)])

        let list = make([F.hosts([]), F.waiting([F.item("d", "decision", host: "sendai")])], roster: known)

        let sendai = try section(list, "sendai")
        XCTAssertEqual(sendai.rows.map(\.itemRefs), [["d"]])
        XCTAssertTrue(sendai.isUnheard)
        XCTAssertEqual(sendai.line, "sendai: not heard from")
    }

    // MARK: - A session with a problem

    func testAProblemSessionWithNothingWaitingIsRedWithNoNumber() throws {
        for host in [String?.none, "kobe"] {
            let list = make([F.hosts([F.host("kobe")]),
                             F.sessions([F.session("cody-1", problems: 1)], host: host),
                             F.waiting([])])

            XCTAssertEqual(list.state, .red, "\(host ?? "primary")")
            XCTAssertEqual(list.count, 0)
            XCTAssertNil(list.countText)
            let troubled = try section(list, host ?? "")
            XCTAssertEqual(troubled.level, .red)
            XCTAssertEqual(troubled.line, "\(host ?? "tokyo"): nothing waiting, a session has a problem")
            XCTAssertEqual(list.sections.first?.id, host ?? "", "red comes first")
        }
    }

    func testAProblemSessionMakesItsHostRedWhileTheWaitingDecisionStaysAmber() throws {
        let list = make([F.hosts([F.host("kobe")]),
                         F.sessions([F.session("cody-9", problems: 2)], host: "kobe"),
                         F.waiting([F.item("d", "decision", host: "kobe")])])

        XCTAssertEqual(list.state, .red)
        XCTAssertEqual(try section(list, "kobe").level, .red)
        XCTAssertEqual(try section(list, "kobe").rows.map(\.level), [.amber])
        XCTAssertEqual(try section(list, "kobe").rows.map(\.shape), [.outline])
        XCTAssertEqual(try section(list, "").level, .quiet)
        XCTAssertEqual(list.count, 1)
    }

    // MARK: - What a row is called (personal hosts and the primary)

    func testAnApprovalIsNamedByItsOwnHostsFocusLabelNeverAnotherHosts() throws {
        let list = make([
            F.hosts([F.host("kobe")]),
            F.focuses([F.focus("cody-1", label: "PORT-12")]),
            F.focuses([F.focus("cody-1", label: "KOBE-7")], host: "kobe"),
            F.waiting([F.item("p", "approval", host: "tokyo", agent: "claudia", tag: "cody-1"),
                       F.item("k", "approval", host: "kobe", agent: "claudia", tag: "cody-1")]),
        ])

        XCTAssertEqual(try row(list, "p").label, "PORT-12")
        XCTAssertEqual(try row(list, "k").label, "KOBE-7")
        XCTAssertEqual(try row(list, "p").why, approvalCopy("tokyo"))
        XCTAssertEqual(try row(list, "k").why, approvalCopy("kobe"))
    }

    func testAFocusLabelIsCleanedAsTheSidebarCleansIt() throws {
        let list = make([F.focuses([F.focus("cody-1", label: "  PORT\n12\u{202E}  ")]),
                         F.waiting([F.item("a", "approval", host: "tokyo", tag: "cody-1")])])

        XCTAssertEqual(try row(list, "a").label, "PORT 12")
    }

    func testADecisionWithNoTagIsNamedThroughItsOwnHostsDecisionRequest() throws {
        let list = make([
            F.hosts([F.host("kobe")]),
            F.focuses([F.focus("cody-2", label: "KOBE-9")], host: "kobe"),
            F.focuses([F.focus("other", label: "WRONG-1")]),
            F.decisionRequest("req-1", tag: "other"),
            F.decisionRequest("req-1", tag: "cody-2", host: "kobe"),
            F.waiting([F.item("d", "decision", host: "kobe", agent: "claudia", requestId: "req-1")]),
        ])

        XCTAssertEqual(try row(list, "d").label, "KOBE-9")
        XCTAssertEqual(try row(list, "d").why, "Asked a question")
    }

    func testWithoutALabelARowFallsBackToTheAgentNameThenTheBuiltInNameThenTheAskingAgent() throws {
        let list = make([
            F.focuses([F.focus("cody-1", agent: "cody")]),
            F.waiting([
                F.item("focus", "approval", host: "tokyo", agent: "claudia", tag: "cody-1"),
                F.item("built-in", "approval", host: "tokyo", agent: "claudia", tag: "huey-run"),
                F.item("asker", "approval", host: "tokyo", agent: "claudia", tag: "mystery-1"),
                F.item("nothing", "decision", host: "tokyo", agent: "someone-else"),
            ]),
        ])

        XCTAssertEqual(try row(list, "focus").label, "Cody")
        XCTAssertEqual(try row(list, "built-in").label, "Huey")
        XCTAssertEqual(try row(list, "asker").label, "Claudia")
        XCTAssertEqual(try row(list, "nothing").label, "A session")
    }

    func testASessionTheSharingRuleWithholdsShowsItsAgentAndHostOnly() throws {
        // The daemon sends it with no label; nothing else about it is a name the watch may use.
        var focus = F.focus("cody-1", agent: "cody", displayName: "SECRET-DISPLAY")
        focus["session_summary"] = "SECRET-SUMMARY"
        focus["project_name"] = "SECRET-PROJECT"
        let list = make([
            F.hosts([F.host("kobe")]),
            F.focuses([focus], host: "kobe"),
            F.sessions([F.session("cody-1", viewName: "SECRET-VIEW")], host: "kobe"),
            F.decisionRequest("req-1", tag: "cody-1", host: "kobe", prompt: "SECRET-PROMPT"),
            F.waiting([F.item("a", "approval", host: "kobe", agent: "claudia", tag: "cody-1"),
                       F.item("d", "decision", host: "kobe", agent: "claudia", requestId: "req-1")]),
        ])

        XCTAssertEqual(try row(list, "a").label, "Cody")
        XCTAssertEqual(try row(list, "d").label, "Cody")
        XCTAssertEqual(try row(list, "a").host, "kobe")
        XCTAssertFalse(shownText(list).uppercased().contains("SECRET"), shownText(list))
    }

    // MARK: - Work hosts

    func testAWorkHostsRowsHoldOnlyFixedWordsAndSayWhereTheDetailsStay() throws {
        let list = make([
            F.hosts([F.host("kobe", "work")]),
            F.focuses([F.focus("secret-1", agent: "secret-agent", label: "SECRET-LABEL")], host: "kobe"),
            F.sessions([F.session("secret-1", viewName: "SECRET-VIEW")], host: "kobe"),
            F.decisionRequest("req-1", tag: "secret-1", host: "kobe", prompt: "SECRET-PROMPT"),
            F.jobs([F.job("3f9a1c2e", pausedReason: "cost_cap", title: "SECRET-TITLE", repo: "SECRET-REPO",
                          question: "SECRET-QUESTION")], host: "kobe"),
            F.waiting([
                F.item("a", "approval", host: "kobe", since: 0, agent: "fred", tag: "secret-1"),
                F.item("d", "decision", host: "kobe", since: 1, agent: "someone", requestId: "req-1"),
                F.item("m", "mother", host: "kobe", since: 2, ref: "Job 3f9a1c2e"),
                F.item("r", "review", host: "kobe", since: 3, ref: "PR #4821"),
                F.item("g", "something_new", host: "kobe", since: 4, agent: "teri"),
            ]),
        ])

        let kobe = try section(list, "kobe")
        XCTAssertEqual(kobe.rows.map(\.label), ["Fred", "A session", "Mother", "Perri", "Teri"])
        XCTAssertEqual(kobe.rows.map(\.why), [approvalCopy("kobe"), "Asked a question", "Paused at its spend cap",
                                              "1 review waiting", "Needs your Mac"])
        XCTAssertEqual(kobe.rows.map(\.detail), Array(repeating: Optional(ReasonPhrases.detailsStayOn("kobe")), count: 5))
        let text = shownText(list)
        XCTAssertFalse(text.uppercased().contains("SECRET"), text)
        XCTAssertFalse(text.contains("4821"), text)
    }

    /// Asserts the one row from `sendai` got the work host's treatment although its focus has a label.
    private func assertTreatedAsWork(_ list: WatchNeedsYou, file: StaticString = #filePath,
                                     line: UInt = #line) throws {
        let found = try row(list, "a", file: file, line: line)
        XCTAssertEqual(found.label, "Claudia", file: file, line: line)
        XCTAssertEqual(found.detail, ReasonPhrases.detailsStayOn("sendai"), file: file, line: line)
        XCTAssertFalse(shownText(list).contains("SECRET"), shownText(list), file: file, line: line)
    }

    private var sendaiApproval: [[String: Any]] {
        [F.focuses([F.focus("cody-1", label: "SECRET-LABEL")], host: "sendai"),
         F.waiting([F.item("a", "approval", host: "sendai", agent: "claudia", tag: "cody-1")])]
    }

    func testASatelliteWhoseEgressIsUnknownIsTreatedAsWork() throws {
        // Stamped on a frame, so it is a satellite; neither the hosts frame nor the roster says which kind.
        try assertTreatedAsWork(make(sendaiApproval))
    }

    func testAnUnheardHostKeepsTheWorkKindTheRosterRemembers() throws {
        let known = roster([HostInfoWire(name: "sendai", egress: .work)])

        try assertTreatedAsWork(make([F.hosts([])] + sendaiApproval, roster: known))
    }

    func testAHostThatIsNowListedAsWorkIsTreatedAsWorkWhateverTheRosterRemembers() throws {
        let known = roster([HostInfoWire(name: "sendai", egress: .personal)])

        try assertTreatedAsWork(make([F.hosts([F.host("sendai", "work")])] + sendaiApproval, roster: known))
    }

    // MARK: - Mother, reviews and unknown kinds

    func testAMotherRowSaysWhyItsJobStopped() throws {
        let cases: [(paused: String?, activity: String?, why: String)] = [
            ("user", nil, "Asked a question"),
            ("adherence_blocked", nil, "Blocked after review"),
            (nil, "pipeline_blocked", "Pipeline blocked"),
            (nil, nil, "Needs you"),
        ]
        for c in cases {
            let list = make([
                F.jobs([F.job("3f9a1c2e", pausedReason: c.paused, activity: c.activity, title: "SECRET-TITLE",
                              repo: "SECRET-REPO")]),
                F.waiting([F.item("m", "mother", host: "tokyo", ref: "Job 3f9a1c2e")]),
            ])

            let found = try row(list, "m")
            XCTAssertEqual(found.label, "Mother", c.why)
            XCTAssertEqual(found.why, c.why)
            XCTAssertEqual(found.level, .amber, c.why)
            XCTAssertEqual(found.shape, .outline, c.why)
            XCTAssertFalse(shownText(list).contains("SECRET"), shownText(list))
        }
    }

    func testAMotherRowNeverTakesAnotherHostsOrAnotherJobsReason() throws {
        let list = make([
            F.hosts([F.host("kobe")]),
            F.jobs([F.job("3f9a1c2e", pausedReason: "user")]),
            F.jobs([F.job("aaaaaaaa", pausedReason: "cost_cap")], host: "kobe"),
            F.waiting([F.item("m", "mother", host: "kobe", ref: "Job 3f9a1c2e")]),
        ])

        XCTAssertEqual(try row(list, "m").why, "Needs you")
    }

    func testReviewsAreOneRowPerHostThatCountsThem() throws {
        let list = make([
            F.hosts([F.host("kobe")]),
            F.waiting([F.item("r1", "review", host: "kobe", since: 7, ref: "PR #1"),
                       F.item("r2", "review", host: "kobe", since: 2, ref: "PR #2"),
                       F.item("r3", "review", host: "kobe", since: 9, ref: "PR #3"),
                       F.item("p1", "review", host: "tokyo", since: 4, ref: "PR #4")]),
        ])

        XCTAssertEqual(list.count, 4, "the count is items, not rows")
        let kobe = try XCTUnwrap(try section(list, "kobe").rows.first)
        XCTAssertEqual(try section(list, "kobe").rows.count, 1)
        XCTAssertEqual(kobe.itemRefs.sorted(), ["r1", "r2", "r3"])
        XCTAssertEqual(kobe.label, "Perri")
        XCTAssertEqual(kobe.why, "3 reviews waiting")
        XCTAssertEqual(kobe.since, WatchFrames.date(2))
        XCTAssertEqual(kobe.level, .amber)
        XCTAssertEqual(try section(list, "").rows.map(\.why), ["1 review waiting"])
        XCTAssertFalse(shownText(list).contains("PR #"), shownText(list))
    }

    func testAKindThisBuildDoesNotKnowIsAnAmberRowThatNeedsTheMac() throws {
        let list = make([F.waiting([F.item("g", "something_new", host: "tokyo", agent: "fred")])])

        let found = try row(list, "g")
        XCTAssertEqual(found.label, "Fred")
        XCTAssertEqual(found.why, "Needs your Mac")
        XCTAssertEqual(found.level, .amber)
        XCTAssertEqual(found.shape, .outline)
        XCTAssertEqual(list.state, .amber)
    }

    func testAHostNameTooLongToDrawNeverCrashesTheApprovalRow() throws {
        let long = String(repeating: "h", count: ReasonPhrases.maxHostNameLength + 1)

        let list = make([F.waiting([F.item("a", "approval", host: long, tag: "cody-1")])])

        XCTAssertTrue(try XCTUnwrap(try row(list, "a").why).hasPrefix("Waiting for approval: answer it on your iPhone"))
    }

    // MARK: - Privacy

    func testRedactionHidesNamesAndReasonsButKeepsCountsHostsColoursAndRows() throws {
        let frames: [[String: Any]] = [
            F.hosts([F.host("kobe", "work"), F.host("osaka")]),
            F.focuses([F.focus("cody-1", label: "PORT-12")]),
            F.sessions([F.session("cody-3", problems: 1)], host: "osaka"),
            F.waiting([F.item("a", "approval", host: "tokyo", since: 1, tag: "cody-1"),
                       F.item("d", "decision", host: "kobe", since: 2, agent: "claudia"),
                       F.item("r", "review", host: "kobe", since: 3, ref: "PR #1")]),
        ]
        let known = roster([HostInfoWire(name: "sendai", egress: .personal)])

        let clear = make(frames, roster: known)
        let hidden = make(frames, roster: known, redacted: true)

        XCTAssertEqual(rows(hidden).count, 3)
        for found in rows(hidden) {
            XCTAssertNil(found.label)
            XCTAssertNil(found.why)
            XCTAssertNil(found.detail)
        }
        XCTAssertTrue(rows(clear).allSatisfy { $0.label != nil && $0.why != nil })
        XCTAssertEqual(hidden.count, 3)
        XCTAssertEqual(hidden.countText, "3")
        XCTAssertEqual(hidden.state, clear.state)
        XCTAssertEqual(rows(hidden).map(\.itemRefs), rows(clear).map(\.itemRefs))
        XCTAssertEqual(rows(hidden).map(\.host), rows(clear).map(\.host))
        XCTAssertEqual(rows(hidden).map(\.level), rows(clear).map(\.level))
        XCTAssertEqual(rows(hidden).map(\.shape), rows(clear).map(\.shape))
        XCTAssertEqual(rows(hidden).map(\.since), rows(clear).map(\.since))
        XCTAssertEqual(hidden.sections.map(\.id), clear.sections.map(\.id))
        XCTAssertEqual(hidden.sections.map(\.host), clear.sections.map(\.host))
        XCTAssertEqual(hidden.sections.map(\.level), clear.sections.map(\.level))
        XCTAssertEqual(hidden.sections.map(\.line), clear.sections.map(\.line))
        XCTAssertFalse(shownText(hidden).contains("PORT-12"))
    }

    // MARK: - Never more than the phone

    func testOnlyWhatThePhonesWaitingListHasMakesARow() throws {
        // The snapshot also carries a held-approval count, a pending decision and a waiting job: none of
        // them is on the phone's list unless `push_waiting` says so.
        let background: [[String: Any]] = [
            F.hosts([F.host("kobe")]),
            ["type": "approval_pending", "host": "kobe", "tag": "cody-1", "count": 2],
            F.decisionRequest("req-9", tag: "cody-2", host: "kobe"),
            F.jobs([F.job("3f9a1c2e", pausedReason: "user")], host: "kobe"),
        ]
        XCTAssertTrue(rows(make(background + [F.waiting([])])).isEmpty)

        let frames = background + [F.waiting([F.item("d", "decision", host: "kobe", requestId: "req-1")])]
        let content = WatchSnapshotContent(frames: frames.map { F.hosted($0) })
        let phone = WaitingList.make(waiting: try XCTUnwrap(content.waiting), departed: [], now: now)

        XCTAssertEqual(Set(rows(make(frames)).flatMap(\.itemRefs)),
                       Set((phone.answerHere + phone.needsMac).map(\.itemRef)))
    }

    // MARK: - An approval held but not on the phone's list

    private func heldLine(_ host: String) -> String { "\(host): approval waiting, see iPhone" }

    func testAHeldApprovalWithNoRowTurnsItsHostRedAndSaysToSeeTheIPhone() throws {
        for host in [String?.none, "kobe"] {
            let id = host ?? ""
            let name = host ?? "tokyo"
            let list = make([F.hosts([F.host("kobe")]), F.approvalPending("cody-1", count: 1, host: host),
                             F.waiting([])])

            let held = try section(list, id)
            XCTAssertEqual(held.line, heldLine(name), name)
            XCTAssertEqual(held.level, .red, name)
            XCTAssertTrue(held.rows.isEmpty, "a count never makes a row")
            XCTAssertEqual(list.state, .red, name)
            XCTAssertEqual(list.count, 0, "the number stays the phone's badge")
            XCTAssertNil(list.countText)
            XCTAssertEqual(list.sections.first?.id, id, "red comes first")
            XCTAssertFalse(shownText(list).contains("\(name): nothing waiting"), shownText(list))
        }
    }

    func testAHeldApprovalIsSaidOverAHostsOtherAmberRows() throws {
        let list = make([F.hosts([F.host("kobe")]),
                         F.approvalPending("cody-1", count: 2, host: "kobe"),
                         F.waiting([F.item("d", "decision", host: "kobe"),
                                    F.item("r", "review", host: "kobe", ref: "PR #1")])])

        let kobe = try section(list, "kobe")
        XCTAssertEqual(kobe.line, heldLine("kobe"))
        XCTAssertEqual(kobe.level, .red)
        XCTAssertEqual(kobe.rows.map(\.level), [.amber, .amber], "the rows themselves are unchanged")
        XCTAssertEqual(rows(list).flatMap(\.itemRefs).sorted(), ["d", "r"])
        XCTAssertEqual(list.state, .red)
        XCTAssertEqual(list.count, 2)
        XCTAssertEqual(list.countText, "2")
    }

    func testAHeldApprovalIsSaidWhenTheWaitingListIsMissing() throws {
        let list = make([F.hosts([F.host("kobe")]), F.approvalPending("cody-1", count: 1, host: "kobe")])

        XCTAssertEqual(try section(list, "kobe").line, heldLine("kobe"))
        XCTAssertEqual(try section(list, "kobe").level, .red)
        XCTAssertEqual(list.state, .red)
        XCTAssertNil(list.count)
        XCTAssertNil(list.countText)
    }

    func testAHeldApprovalIsSaidOverASessionProblemWithNothingWaiting() throws {
        let list = make([F.sessions([F.session("cody-9", problems: 1)]),
                         F.approvalPending("cody-1", count: 1),
                         F.waiting([])])

        XCTAssertEqual(try section(list, "").line, heldLine("tokyo"))
        XCTAssertEqual(try section(list, "").level, .red)
        XCTAssertFalse(shownText(list).contains("nothing waiting"), shownText(list))
    }

    func testAHeldApprovalThatAlreadyHasItsRowIsNotSaidTwice() throws {
        for host in [String?.none, "kobe"] {
            let name = host ?? "tokyo"
            let list = make([F.hosts([F.host("kobe")]),
                             F.approvalPending("cody-1", count: 1, host: host),
                             F.waiting([F.item("a", "approval", host: name, tag: "cody-1")])])

            let held = try section(list, host ?? "")
            XCTAssertNil(held.line, name)
            XCTAssertEqual(held.level, .red, name)
            XCTAssertEqual(held.rows.map(\.itemRefs), [["a"]], name)
            XCTAssertFalse(shownText(list).contains("see iPhone"), shownText(list))
        }
    }

    func testAHeldApprovalOnOneHostLeavesTheOthersAsTheyWere() throws {
        let list = make([F.hosts([F.host("kobe"), F.host("osaka")]),
                         F.approvalPending("cody-1", count: 0),
                         F.approvalPending("cody-1", count: 1, host: "kobe"),
                         F.waiting([])])

        XCTAssertEqual(try section(list, "kobe").line, heldLine("kobe"))
        for (id, name) in [("", "tokyo"), ("osaka", "osaka")] {
            XCTAssertEqual(try section(list, id).line, "\(name): nothing waiting")
            XCTAssertEqual(try section(list, id).level, .quiet, name)
        }
        XCTAssertEqual(list.sections.first?.id, "kobe")
    }

    func testAnotherHostsApprovalRowDoesNotStandInForAHeldOne() throws {
        let list = make([F.hosts([F.host("kobe")]),
                         F.approvalPending("cody-1", count: 1, host: "kobe"),
                         F.waiting([F.item("a", "approval", host: "tokyo", tag: "cody-1")])])

        XCTAssertEqual(try section(list, "kobe").line, heldLine("kobe"))
        XCTAssertEqual(try section(list, "kobe").level, .red)
    }

    func testHeldCountsAreSummedAcrossAHostsFocuses() throws {
        let list = make([F.approvalPending("cody-1", count: 0),
                         F.approvalPending("cody-2", count: 3),
                         F.waiting([])])

        XCTAssertEqual(try section(list, "").line, heldLine("tokyo"))
        XCTAssertEqual(list.state, .red)
    }

    func testAZeroHeldCountChangesNothing() throws {
        let zero = [F.approvalPending("cody-1", count: 0), F.approvalPending("cody-1", count: 0, host: "kobe")]

        let known = make([F.hosts([F.host("kobe")]), F.waiting([])] + zero)
        XCTAssertEqual(known.state, .quiet)
        XCTAssertEqual(try section(known, "").line, "tokyo: nothing waiting")
        XCTAssertEqual(try section(known, "kobe").line, "kobe: nothing waiting")
        XCTAssertEqual(known.sections.map(\.level), [.quiet, .quiet])

        let unknown = make([F.hosts([F.host("kobe")])] + zero)
        XCTAssertEqual(unknown.state, .unknown)
        XCTAssertEqual(try section(unknown, "kobe").line, "kobe: waiting list not available")
    }

    func testALaterZeroForTheSameHostAndFocusClearsTheHeldApproval() throws {
        for host in [String?.none, "kobe"] {
            let name = host ?? "tokyo"
            let list = make([F.hosts([F.host("kobe")]),
                             F.approvalPending("cody-1", count: 2, host: host),
                             F.approvalPending("cody-1", count: 0, host: host),
                             F.waiting([])])

            XCTAssertEqual(try section(list, host ?? "").line, "\(name): nothing waiting")
            XCTAssertEqual(try section(list, host ?? "").level, .quiet, name)
            XCTAssertEqual(list.state, .quiet, name)
        }
    }

    func testAnUnheardHostWithAHeldApprovalStillSaysNotHeardFromButIsNotQuiet() throws {
        let known = roster([HostInfoWire(name: "sendai", egress: .personal)])

        let list = make([F.hosts([]), F.approvalPending("cody-1", count: 1, host: "sendai"), F.waiting([])],
                        roster: known)

        let sendai = try section(list, "sendai")
        XCTAssertTrue(sendai.isUnheard)
        XCTAssertEqual(sendai.line, "sendai: not heard from")
        XCTAssertEqual(sendai.level, .red)
        XCTAssertEqual(list.state, .red)
    }

    func testTheHeldApprovalLineNamesOnlyTheHostAndSurvivesRedaction() throws {
        let frames: [[String: Any]] = [
            F.hosts([F.host("kobe", "work")]),
            F.focuses([F.focus("secret-1", agent: "secret-agent", label: "SECRET-LABEL")], host: "kobe"),
            F.approvalPending("secret-1", count: 1, host: "kobe"),
            F.waiting([]),
        ]

        for redacted in [false, true] {
            let list = make(frames, redacted: redacted)

            XCTAssertEqual(try section(list, "kobe").line, heldLine("kobe"), "redacted: \(redacted)")
            XCTAssertEqual(try section(list, "kobe").level, .red)
            XCTAssertEqual(list.state, .red)
            XCTAssertFalse(shownText(list).uppercased().contains("SECRET"), shownText(list))
        }
    }

    // MARK: - More waiting than the watch was sent

    // A busy primary lists only the items that fit the link; `badge` stays the true total. The watch says how
    // many are only on the phone, and never "nothing waiting" for a host it may not have been told about.

    func testNothingMoreIsSaidWhenEveryWaitingItemIsListed() {
        let one = F.item("a", "decision", host: "tokyo")

        XCTAssertNil(make([F.waiting([one])]).more)
        XCTAssertNil(make([F.waiting([])]).more)
        XCTAssertNil(make([F.waiting([one], badge: 0)]).more, "never a negative number of others")
        XCTAssertNil(make([F.hosts([F.host("kobe")])]).more, "with no badge there is no number of others")
    }

    func testTheItemsLeftOutAreCountedAsBeingOnTheIPhone() {
        let items = [F.item("d", "decision", host: "tokyo"),
                     F.item("a", "approval", host: "tokyo", tag: "cody-1"),
                     F.item("m", "mother", host: "tokyo", ref: "Job 3f9a1c2e")]

        let list = make([F.waiting(items, badge: 40)])

        XCTAssertEqual(list.more, "37 more on your iPhone")
        XCTAssertEqual(list.count, 40, "the number stays the phone's badge")
        XCTAssertEqual(rows(list).count, 3)
        XCTAssertEqual(make([F.waiting(items, badge: 4)]).more, "1 more on your iPhone")
    }

    func testTheNumberLeftOutCountsItemsNotRows() {
        let list = make([F.waiting([F.item("r1", "review", host: "tokyo", ref: "PR #1"),
                                    F.item("r2", "review", host: "tokyo", ref: "PR #2"),
                                    F.item("r3", "review", host: "tokyo", ref: "PR #3")], badge: 5)])

        XCTAssertEqual(rows(list).count, 1)
        XCTAssertEqual(list.more, "2 more on your iPhone")
        XCTAssertEqual(rows(list).first?.why, "At least 3 reviews waiting",
                       "the row does not state a total it was not sent")
    }

    func testAHostWithNoRowsSaysSeeYourIPhoneWhileMoreAreLeftOut() throws {
        let list = make([F.hosts([F.host("kobe")]),
                         F.waiting([F.item("d", "decision", host: "tokyo")], badge: 10)])

        XCTAssertEqual(try section(list, "kobe").line, "kobe: see your iPhone")
        XCTAssertNil(try section(list, "").line, "a host with rows has no line")
        XCTAssertFalse(shownText(list).contains("nothing waiting"), shownText(list))
    }

    func testWithEveryItemLeftOutTheListIsNotQuiet() throws {
        let list = make([F.hosts([F.host("kobe")]), F.waiting([], badge: 5)])

        XCTAssertEqual(list.state, .amber)
        XCTAssertEqual(list.countText, "5")
        XCTAssertEqual(list.more, "5 more on your iPhone")
        XCTAssertEqual(try section(list, "").line, "tokyo: see your iPhone")
        XCTAssertEqual(try section(list, "kobe").line, "kobe: see your iPhone")
    }

    func testASessionProblemIsStillSaidWhileMoreAreLeftOut() throws {
        let list = make([F.hosts([F.host("kobe")]),
                         F.sessions([F.session("cody-1", problems: 1)], host: "kobe"),
                         F.waiting([], badge: 5)])

        XCTAssertEqual(try section(list, "kobe").line, "kobe: a session has a problem")
        XCTAssertEqual(try section(list, "kobe").level, .red)
        XCTAssertEqual(try section(list, "").line, "tokyo: see your iPhone")
        XCTAssertEqual(list.state, .red)
        XCTAssertFalse(shownText(list).contains("nothing waiting"), shownText(list))
    }

    func testUnheardAndHeldApprovalLinesComeBeforeSeeYourIPhone() throws {
        let known = roster([HostInfoWire(name: "sendai", egress: .personal)])

        let list = make([F.hosts([F.host("kobe")]), F.approvalPending("cody-1", count: 1, host: "kobe"),
                         F.waiting([], badge: 5)], roster: known)

        XCTAssertEqual(try section(list, "sendai").line, "sendai: not heard from")
        XCTAssertEqual(try section(list, "kobe").line, "kobe: approval waiting, see iPhone")
        XCTAssertEqual(try section(list, "").line, "tokyo: see your iPhone")
        XCTAssertEqual(list.state, .red)
    }

    func testRedactionKeepsTheNumberLeftOut() throws {
        let list = make([F.waiting([], badge: 5)], redacted: true)

        XCTAssertEqual(list.more, "5 more on your iPhone")
        XCTAssertEqual(try section(list, "").line, "tokyo: see your iPhone")
    }

    // MARK: - The summary rule

    private func item(_ kind: PushKindWire, generic: Bool = false) -> PushWaitingItemWire {
        PushWaitingItemWire(itemRef: "\(kind.rawValue)-\(generic)", kind: kind, host: "kobe", ref: nil,
                            isGeneric: generic)
    }

    private func activity(problems: UInt64?, turns: UInt64? = 1, messages: UInt64? = 1,
                          epoch: String? = "e1", lastProblem: ProblemKind? = nil) -> SessionInfo {
        SessionInfo(tag: "cody-1", agentName: "cody", viewName: "View", sessionId: nil, alive: true,
                    remoteControl: false, state: .idle, stopReason: nil, mcpBridgeConnected: nil,
                    agentTurns: turns, agentMessages: messages, agentProblems: problems,
                    activityEpoch: epoch, lastProblem: lastProblem)
    }

    func testTheSummaryRule() {
        let cases: [(name: String, waiting: [PushWaitingItemWire], sessions: [SessionInfo], state: NeedsYouState)] = [
            ("nothing", [], [], .quiet),
            ("approval", [item(.approval)], [], .red),
            ("approval among others", [item(.decision), item(.approval)], [], .red),
            ("decision", [item(.decision)], [], .amber),
            ("mother job", [item(.mother)], [], .amber),
            ("review", [item(.review)], [], .amber),
            ("unknown kind", [item(.mother, generic: true)], [], .amber),
            ("problem only", [], [activity(problems: 1)], .red),
            ("problem and decision", [item(.decision)], [activity(problems: 4)], .red),
            ("one troubled session of two", [], [activity(problems: 0), activity(problems: 1)], .red),
            ("no problems", [], [activity(problems: 0)], .quiet),
            ("problems unknown", [], [activity(problems: nil, lastProblem: .crashed)], .quiet),
            ("no epoch", [], [activity(problems: 3, epoch: nil)], .quiet),
            ("no turns", [], [activity(problems: 3, turns: nil)], .quiet),
            ("no messages", [], [activity(problems: 3, messages: nil)], .quiet),
        ]
        for c in cases {
            XCTAssertEqual(NeedsYouRule.state(waiting: c.waiting, sessions: c.sessions), c.state, c.name)
        }
    }

    // MARK: - A tapped notification

    func testANotificationsHostFindsItsSection() {
        let frames = [F.hosts([F.host("kobe")]), F.waiting([])]

        let list = make(frames, primaryName: "Tokyo.example")

        XCTAssertEqual(list.sectionID(forHost: "kobe"), "kobe")
        XCTAssertEqual(list.sectionID(forHost: "tokyo"), "", "the primary by its first label, ignoring case")
        XCTAssertEqual(make(frames).sectionID(forHost: "TOKYO"), "")
        XCTAssertNil(list.sectionID(forHost: "osaka"))
        XCTAssertNil(list.sectionID(forHost: nil))
    }
}
