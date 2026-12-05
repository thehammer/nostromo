import XCTest

// The Stand-up tab's wire contract, from the Mac's side. The fixtures are the daemon's own golden frames
// (`tests/fixtures/standup/wire/`, written by the real serialisation path and checked by the Rust tests);
// every state without a golden is one of them mutated through JSONSerialization and re-encoded, never a
// hand-written frame. The Mac only renders what the daemon already validated, so the contract here is:
// everything the daemon can send decodes, anything this build does not know degrades without dropping a
// section or an item, one bad list entry costs only itself, and no link is ever built from report text.

// MARK: - Fixtures (shared with TeriStandupTabTests)

enum StandupFixtures {
    typealias JSON = [String: Any]

    struct FixtureError: Error, CustomStringConvertible {
        let description: String
        init(_ description: String) { self.description = description }
    }

    static var wireDirectory: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()   // NostromoTests
            .deletingLastPathComponent()   // macOS
            .deletingLastPathComponent()   // repo root
            .appendingPathComponent("tests/fixtures/standup/wire")
    }

    /// The golden names (file name without `.json`) that start with `prefix`.
    static func goldenNames(prefix: String) throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: wireDirectory.path)
            .filter { $0.hasPrefix(prefix) && $0.hasSuffix(".json") }
            .map { String($0.dropLast(".json".count)) }
            .sorted()
    }

    static func data(_ name: String) throws -> Data {
        try Data(contentsOf: wireDirectory.appendingPathComponent("\(name).json"))
    }

    static func json(_ name: String) throws -> JSON {
        guard let object = try JSONSerialization.jsonObject(with: data(name)) as? JSON else {
            throw FixtureError("\(name).json is not a JSON object")
        }
        return object
    }

    static func decodeState(_ frame: JSON) throws -> StandupState {
        let data = try JSONSerialization.data(withJSONObject: frame)
        return try JSONDecoder().decode(StandupStateFrame.self, from: data).state
    }

    static func state(_ name: String) throws -> StandupState { try decodeState(json(name)) }

    static func decodeDayReply(_ frame: JSON) throws -> StandupDayReply {
        let data = try JSONSerialization.data(withJSONObject: frame)
        return try JSONDecoder().decode(StandupDayReply.self, from: data)
    }

    static func dayReply(_ name: String) throws -> StandupDayReply { try decodeDayReply(json(name)) }

    /// A day golden's `result.value` as a decoded day (the daemon's `standup_day` reply, unwrapped).
    static func day(_ name: String) throws -> StandupDay {
        try XCTUnwrap(dayReply(name).day, "\(name) carries no day")
    }

    // MARK: Mutation

    /// `frame` with the object at `path` changed by `change`.
    static func edit(_ frame: JSON, path: [String], _ change: (inout JSON) throws -> Void) throws -> JSON {
        var copy = frame
        guard let key = path.first else {
            try change(&copy)
            return copy
        }
        guard let child = frame[key] as? JSON else { throw FixtureError("no object '\(key)' on the way to \(path)") }
        copy[key] = try edit(child, path: Array(path.dropFirst()), change)
        return copy
    }

    static func editState(_ frame: JSON, _ change: (inout JSON) throws -> Void) throws -> JSON {
        try edit(frame, path: ["state"], change)
    }

    static func editLatest(_ frame: JSON, _ change: (inout JSON) throws -> Void) throws -> JSON {
        try edit(frame, path: ["state", "latest"], change)
    }

    static func editReport(_ frame: JSON, _ change: (inout JSON) throws -> Void) throws -> JSON {
        try edit(frame, path: ["state", "latest", "report"], change)
    }

    /// Every section (any level) through `section` and every item through `item`.
    static func editSections(_ frame: JSON, section: (inout JSON) -> Void = { _ in },
                             item: (inout JSON) -> Void = { _ in }) throws -> JSON {
        try editReport(frame) { report in
            report["sections"] = mapSections(report["sections"] as? [Any] ?? [], section: section, item: item)
        }
    }

    static func editItem(_ frame: JSON, id: String, _ change: (inout JSON) -> Void) throws -> JSON {
        try editSections(frame, item: { item in
            if item["id"] as? String == id { change(&item) }
        })
    }

    static func editSection(_ frame: JSON, path: String, _ change: (inout JSON) -> Void) throws -> JSON {
        try editSections(frame, section: { section in
            if section["path"] as? String == path { change(&section) }
        })
    }

    /// `frame` with a day golden's day installed as the state's `latest`.
    static func installing(day name: String, into frame: JSON) throws -> JSON {
        guard let result = try json(name)["result"] as? JSON, let value = result["value"] as? JSON else {
            throw FixtureError("\(name).json has no result.value")
        }
        return try editState(frame) { $0["latest"] = value }
    }

    private static func mapSections(_ sections: [Any], section: (inout JSON) -> Void,
                                    item: (inout JSON) -> Void) -> [Any] {
        sections.map { raw in
            guard var copy = raw as? JSON else { return raw }
            section(&copy)
            if let subsections = copy["sections"] as? [Any] {
                copy["sections"] = mapSections(subsections, section: section, item: item)
            }
            if let items = copy["items"] as? [Any] {
                copy["items"] = items.map { rawItem -> Any in
                    guard var edited = rawItem as? JSON else { return rawItem }
                    item(&edited)
                    return edited
                }
            }
            return copy
        }
    }

    // MARK: Raw expectations (what the wire says, independent of the Mac's models)

    private static func raw(_ frame: JSON, at path: [String]) -> Any? {
        var current: Any? = frame
        for key in path { current = (current as? JSON)?[key] }
        return current
    }

    /// Every section of the state frame's latest report, depth first.
    static func rawSections(_ frame: JSON, root: [String] = ["state", "latest", "report"]) -> [JSON] {
        func flatten(_ sections: [Any]) -> [JSON] {
            sections.compactMap { $0 as? JSON }.flatMap { section in
                [section] + flatten(section["sections"] as? [Any] ?? [])
            }
        }
        return flatten(raw(frame, at: root + ["sections"]) as? [Any] ?? [])
    }

    /// Every item of the state frame's latest report, in display order.
    static func rawItems(_ frame: JSON, root: [String] = ["state", "latest", "report"]) -> [JSON] {
        rawSections(frame, root: root).flatMap { ($0["items"] as? [Any] ?? []).compactMap { $0 as? JSON } }
    }

    static func rawItem(_ frame: JSON, id: String) throws -> JSON {
        guard let item = rawItems(frame).first(where: { $0["id"] as? String == id }) else {
            throw FixtureError("no item '\(id)' in the frame")
        }
        return item
    }

    static func detailNodeCount(_ nodes: [Any]) -> Int {
        nodes.reduce(0) { total, node in
            total + 1 + detailNodeCount(((node as? JSON)?["children"] as? [Any]) ?? [])
        }
    }

    /// Rows in the default fold: every section and every item, no ticket line, no detail.
    static func defaultRowCount(_ frame: JSON) -> Int {
        rawSections(frame).count + rawItems(frame).count
    }

    /// Rows with every item open: the default rows plus each ticket line and each detail node.
    static func fullRowCount(_ frame: JSON) -> Int {
        let items = rawItems(frame)
        let ticketLines = items.filter { !(($0["ticket_line"] as? String) ?? "").isEmpty }.count
        let details = items.reduce(0) { $0 + detailNodeCount($1["details"] as? [Any] ?? []) }
        return defaultRowCount(frame) + ticketLines + details
    }

    // MARK: Decoded navigation

    static func sections(in state: StandupState) -> [StandupSection] {
        func flatten(_ sections: [StandupSection]) -> [StandupSection] {
            sections.flatMap { [$0] + flatten($0.sections) }
        }
        return flatten(state.latest?.report?.sections ?? [])
    }

    static func items(in state: StandupState) -> [StandupItem] {
        sections(in: state).flatMap(\.items)
    }

    static func item(_ id: String, in state: StandupState) throws -> StandupItem {
        guard let item = items(in: state).first(where: { $0.id == id }) else {
            throw FixtureError("no item '\(id)' in the decoded state")
        }
        return item
    }
}

// MARK: - Decoding

final class StandupWireDecodingTests: XCTestCase {
    private typealias F = StandupFixtures

    private func url(_ string: String) throws -> URL { try XCTUnwrap(URL(string: string), string) }

    // MARK: Goldens

    func testEveryGoldenStateFrameDecodes() throws {
        let names = try F.goldenNames(prefix: "state-")
        XCTAssertGreaterThanOrEqual(names.count, 12, "the goldens were not found under \(F.wireDirectory.path)")
        for name in names {
            let state = try F.state(name)
            XCTAssertNotEqual(state.folder, .unknown, "\(name): the folder is one this build knows")
            XCTAssertFalse(state.today.isEmpty, "\(name): today's date")
        }
    }

    func testEveryGoldenDayReplyDecodes() throws {
        let names = try F.goldenNames(prefix: "day-")
        XCTAssertGreaterThanOrEqual(names.count, 4, "the goldens were not found under \(F.wireDirectory.path)")
        for name in names where name != "day-reply-unknown" {
            let reply = try F.dayReply(name)
            XCTAssertEqual(reply.requestId, "req-1", name)
            XCTAssertNil(reply.errorCode, name)
            let day = try XCTUnwrap(reply.day, "\(name) carries a day")
            XCTAssertEqual(day.outcome, .ok, name)
            XCTAssertFalse((day.report?.sections ?? []).isEmpty, "\(name): the report has its sections")
        }
    }

    func testTheTodayGoldenCarriesTheWholeReportTree() throws {
        let golden = try F.json("state-f1-today")
        let state = try F.decodeState(golden)

        XCTAssertEqual(state.folder, .ready)
        XCTAssertEqual(state.todayState.kind, .ok)
        XCTAssertEqual(state.todayState.count, 14)
        XCTAssertEqual(state.jiraHost, "example.atlassian.net")
        let report = try XCTUnwrap(state.latest?.report)
        XCTAssertEqual(report.sections.map(\.title), ["Carefeed", "Personal"])
        XCTAssertEqual(F.sections(in: state).count, F.rawSections(golden).count, "no section is lost")
        XCTAssertEqual(F.items(in: state).map(\.id), F.rawItems(golden).compactMap { $0["id"] as? String },
                       "every item, in the daemon's order")
        XCTAssertEqual(F.sections(in: state).map(\.level).max(), 3, "three section levels")

        let long = try F.item("rm-1221", in: state)
        XCTAssertEqual(long.headline.count, 280, "the longest headline the contract allows arrives whole")
        XCTAssertEqual(long.flags, [.multiPrSeries])
        XCTAssertEqual(long.ticket, "RM-1221")
        XCTAssertEqual(long.ticketLine, "RM-1221 · Done")
        XCTAssertEqual(long.related.map(\.key), ["RM-1190", "CORE-88"])
        XCTAssertEqual(long.prs.map(\.label), ["referral-monitor#911"])

        let reviews = try XCTUnwrap(F.sections(in: state).first { $0.path == "carefeed/reviews" })
        XCTAssertEqual(reviews.summary, "Reviewed 14 PRs from 6 people")
        let ticketless = try F.item("nt-1", in: state)
        XCTAssertEqual(ticketless.flags, [.needsTicket])
        XCTAssertNil(ticketless.ticket)
    }

    func testDetailsKeepTheirLabelsAndTheirNesting() throws {
        let item = try F.item("rm-1244", in: F.state("state-f1-today"))

        XCTAssertEqual(item.details.count, 5)
        XCTAssertEqual(item.details.map(\.label), [.cause, .decision, .question, .note, nil],
                       "a bare string on the wire is a detail with no label")
        XCTAssertEqual(item.details[4].text, "A plain string detail with no label.")
        var chain: [StandupLabel?] = []
        var node = item.details[0]
        chain.append(node.label)
        while let child = node.children.first {
            chain.append(child.label)
            node = child
        }
        XCTAssertEqual(chain, [.cause, .evidence, .fix, .next], "four levels of nesting survive")
        XCTAssertTrue(item.details[0].children[0].text.contains("\n"), "detail text keeps its line breaks")
    }

    func testTheOutcomeGoldensDecodeTheirKindsAndReasons() throws {
        let skipped = try F.state("state-today-skipped")
        XCTAssertEqual(skipped.todayState.kind, .skipped)
        XCTAssertEqual(skipped.latest?.outcome, .skipped)
        XCTAssertEqual(skipped.latest?.report?.reason, "manual")
        XCTAssertNil(skipped.lastGood)

        let failed = try F.state("state-today-failed")
        XCTAssertEqual(failed.todayState.kind, .failed)
        XCTAssertEqual(failed.latest?.report?.reason, "calendar_unavailable")
        XCTAssertEqual(failed.latest?.report?.reasonText, "The calendar could not be read at 9:45.")
        XCTAssertEqual(failed.latest?.report?.generatedLine, "generated 9:45 am CT")

        let malformed = try F.state("state-today-malformed")
        XCTAssertEqual(malformed.todayState.kind, .unreadable)
        XCTAssertEqual(malformed.latest?.outcome, .malformed)
        XCTAssertEqual(malformed.latest?.malformedCode, "duplicate_id")
        XCTAssertNil(malformed.latest?.report, "a malformed day is never partially rendered")

        XCTAssertEqual(try F.state("state-loading").folder, .loading)
        XCTAssertEqual(try F.state("state-not-set-up").folder, .notSetUp)
    }

    func testEachDerivedGoldenDecodesItsDerivedDay() throws {
        let expected: [(String, StandupDerived, String?)] = [
            ("state-derived-no_meeting", .noMeeting, nil),
            ("state-derived-cancelled", .cancelled, nil),
            ("state-derived-declined", .declined, nil),
            ("state-derived-upcoming", .upcoming, "10:00 am CT"),
            ("state-derived-missed", .missed, "9:30 am CT"),
            ("state-none-unknown", .unknown, nil),
        ]
        for (name, derived, start) in expected {
            let state = try F.state(name)
            XCTAssertEqual(state.todayState.kind, StandupTodayKind.none, name)
            XCTAssertEqual(state.todayState.derived, derived, name)
            XCTAssertEqual(state.todayState.meetingStartLine, start, name)
        }
    }

    // MARK: Unknown values

    func testUnknownEnumValuesBecomeUnknownAndNeverDropASectionOrAnItem() throws {
        let golden = try F.json("state-f1-today")
        let baseline = try F.decodeState(golden)
        var frame = try F.editState(golden) { state in
            state["folder"] = "a_folder_from_the_future"
            state["today_state"] = ["kind": "a_kind_from_the_future", "derived": "a_derived_from_the_future", "count": 14]
            state["days"] = [["date": "2026-12-02", "outcome": "an_outcome_from_the_future", "item_count": 14,
                              "has_json": true, "has_md": false]]
        }
        frame = try F.editLatest(frame) { $0["outcome"] = "an_outcome_from_the_future" }
        frame = try F.editReport(frame) { $0["status"] = "a_status_from_the_future" }
        frame = try F.editItem(frame, id: "rm-1221") { $0["flags"] = ["multi_pr_series", "a_flag_from_the_future"] }
        frame = try F.editItem(frame, id: "rm-1244") { item in
            var details = item["details"] as? [Any] ?? []
            if var second = details[1] as? F.JSON {
                second["label"] = "a_label_from_the_future"
                details[1] = second
            }
            item["details"] = details
        }

        let state = try F.decodeState(frame)

        XCTAssertEqual(state.folder, .unknown)
        XCTAssertEqual(state.todayState.kind, .unknown)
        XCTAssertEqual(state.todayState.derived, .unknown)
        XCTAssertEqual(state.days.first?.outcome, .unknown)
        XCTAssertEqual(state.latest?.outcome, .unknown)
        XCTAssertEqual(state.latest?.report?.status, .unknown)
        XCTAssertEqual(F.sections(in: state).map(\.path), F.sections(in: baseline).map(\.path), "no section is dropped")
        XCTAssertEqual(F.items(in: state).map(\.id), F.items(in: baseline).map(\.id), "no item is dropped")
        let flagged = try F.item("rm-1221", in: state)
        XCTAssertEqual(flagged.flags, [.multiPrSeries, .unknown], "the unknown flag is kept as unknown")
        XCTAssertEqual(flagged.flagWords, ["Series"], "and shows no words")
        let relabelled = try F.item("rm-1244", in: state)
        XCTAssertEqual(relabelled.details.count, 5, "no detail is dropped")
        XCTAssertEqual(relabelled.details[1].text, "Ship behind the existing reconciliation flag.", "the text is kept")
        XCTAssertTrue(relabelled.details[1].label == nil || relabelled.details[1].label == .unknown,
                      "an unknown label renders as plain text")
    }

    func testOptionalFieldsTheDaemonOmitsAreTolerated() throws {
        let golden = try F.json("state-f1-today")
        let baseline = try F.decodeState(golden)
        var frame = try F.editSections(golden, section: { section in
            for key in ["summary", "flags"] { section.removeValue(forKey: key) }
            for key in ["sections", "items"] where (section[key] as? [Any])?.isEmpty == true {
                section.removeValue(forKey: key)
            }
        }, item: { item in
            for key in ["flags", "ticket", "ticket_url", "status", "ticket_line", "related", "prs", "details"] {
                item.removeValue(forKey: key)
            }
        })
        frame = try F.editReport(frame) { report in
            for key in ["warnings", "window_line", "reason", "reason_text"] { report.removeValue(forKey: key) }
        }
        frame = try F.editLatest(frame) { latest in
            for key in ["md_path", "malformed_code"] { latest.removeValue(forKey: key) }
        }
        frame = try F.editState(frame) { state in
            for key in ["last_good", "jira_host", "error_class"] { state.removeValue(forKey: key) }
            state["today_state"] = ["kind": "ok"]
        }

        let state = try F.decodeState(frame)

        XCTAssertEqual(F.sections(in: state).map(\.path), F.sections(in: baseline).map(\.path))
        XCTAssertEqual(F.items(in: state).map(\.headline), F.items(in: baseline).map(\.headline))
        XCTAssertNil(state.jiraHost)
        XCTAssertNil(state.lastGood)
        XCTAssertNil(state.todayState.count)
        XCTAssertEqual(state.latest?.report?.warnings.count, 0)
        XCTAssertNil(state.latest?.report?.windowLine)
        for item in F.items(in: state) {
            XCTAssertNil(item.ticket, item.id)
            XCTAssertTrue(item.prs.isEmpty && item.related.isEmpty && item.details.isEmpty && item.flags.isEmpty, item.id)
        }
        for section in F.sections(in: state) {
            XCTAssertNil(section.summary, section.path)
            XCTAssertTrue(section.flags.isEmpty, section.path)
        }
    }

    // MARK: Links

    func testALinkWithAnHttpSchemeYieldsNoTarget() throws {
        let golden = try F.json("state-f1-today")
        let frame = try F.editItem(golden, id: "rm-1221") { item in
            item["ticket_url"] = "http://example.atlassian.net/browse/RM-1221"
            item["related"] = [["key": "RM-1190", "url": "http://example.atlassian.net/browse/RM-1190"]]
            item["prs"] = [["repo": "Carefeed/referral-monitor", "number": 911, "label": "referral-monitor#911",
                            "url": "http://github.com/Carefeed/referral-monitor/pull/911"]]
        }

        let state = try F.decodeState(frame)
        let item = try F.item("rm-1221", in: state)

        XCTAssertNil(item.ticketURL, "a plain-http ticket link is not a link")
        XCTAssertEqual(item.ticket, "RM-1221", "the ticket text itself stays")
        XCTAssertEqual(item.related.map(\.key), ["RM-1190"])
        XCTAssertNil(item.related[0].url)
        XCTAssertEqual(item.prs.map(\.label), ["referral-monitor#911"], "the PR is still listed")
        XCTAssertNil(item.prs[0].url)
        let untouched = try F.item("rm-1230", in: state)
        XCTAssertNotNil(untouched.ticketURL, "other items keep their https links")
        XCTAssertNotNil(untouched.prs.first?.url)
    }

    func testALinkToAForeignHostYieldsNoTarget() throws {
        let golden = try F.json("state-f1-today")
        let frame = try F.editItem(golden, id: "rm-1221") { item in
            item["ticket_url"] = "https://evil.example.com/browse/RM-1221"
            item["related"] = [
                ["key": "RM-1190", "url": "https://example.atlassian.net.evil.example/browse/RM-1190"],
                ["key": "CORE-88", "url": "https://example.atlassian.net/browse/CORE-88"],
            ]
            item["prs"] = [
                ["repo": "Carefeed/referral-monitor", "number": 911, "label": "referral-monitor#911",
                 "url": "https://github.com.evil.example/Carefeed/referral-monitor/pull/911"],
                ["repo": "Carefeed/referral-monitor", "number": 912, "label": "referral-monitor#912",
                 "url": "https://github.com/Carefeed/referral-monitor/pull/912"],
            ]
        }

        let item = try F.item("rm-1221", in: F.decodeState(frame))

        XCTAssertNil(item.ticketURL)
        XCTAssertNil(item.related[0].url, "a look-alike Jira host is foreign")
        XCTAssertEqual(item.related[1].url, try url("https://example.atlassian.net/browse/CORE-88"))
        XCTAssertNil(item.prs[0].url, "a look-alike GitHub host is foreign")
        XCTAssertEqual(item.prs[1].url, try url("https://github.com/Carefeed/referral-monitor/pull/912"))
    }

    func testWithoutAConfiguredJiraHostNoJiraLinkSurvivesButGitHubOnesDo() throws {
        let golden = try F.json("state-f1-today")
        let frame = try F.editState(golden) { $0.removeValue(forKey: "jira_host") }

        let item = try F.item("rm-1221", in: F.decodeState(frame))

        XCTAssertNil(item.ticketURL)
        XCTAssertTrue(item.related.allSatisfy { $0.url == nil })
        XCTAssertEqual(item.prs.first?.url, try url("https://github.com/Carefeed/referral-monitor/pull/911"))
    }

    func testTheLinkPolicyAllowsOnlyHttpsGitHubAndTheConfiguredJiraHost() throws {
        let host = "example.atlassian.net"
        let allowed = [
            "https://github.com/Carefeed/referral-monitor/pull/911",
            "https://GitHub.com/Carefeed/referral-monitor/pull/911",
            "https://example.atlassian.net/browse/RM-1221",
            "https://Example.Atlassian.net/browse/RM-1221",
        ]
        let refused = [
            "http://github.com/Carefeed/referral-monitor/pull/911",
            "http://example.atlassian.net/browse/RM-1221",
            "https://evil.example.com/browse/RM-1221",
            "https://github.com.evil.example/x",
            "https://example.atlassian.net.evil.example/browse/RM-1221",
            "https://other.atlassian.net/browse/RM-1221",
            "ftp://github.com/x",
            "file:///etc/passwd",
            "javascript:alert(1)",
        ]
        for link in allowed {
            XCTAssertTrue(StandupLinkPolicy.isAllowed(try url(link), jiraHost: host), link)
        }
        for link in refused {
            XCTAssertFalse(StandupLinkPolicy.isAllowed(try url(link), jiraHost: host), link)
        }
        XCTAssertFalse(StandupLinkPolicy.isAllowed(try url("https://example.atlassian.net/browse/RM-1"), jiraHost: nil))
        XCTAssertFalse(StandupLinkPolicy.isAllowed(try url("https://example.atlassian.net/browse/RM-1"), jiraHost: ""))
        XCTAssertTrue(StandupLinkPolicy.isAllowed(try url("https://github.com/a/b/pull/1"), jiraHost: nil))
    }

    func testRestrictingAnItemsLinksDropsOnlyTheOnesThatFailTheAllowlist() throws {
        let item = try F.item("rm-1221", in: F.state("state-f1-today"))
        XCTAssertNotNil(item.ticketURL, "precondition: the golden item has its links")

        XCTAssertEqual(item.restrictingLinks(toJiraHost: "example.atlassian.net"), item, "the right host changes nothing")

        let elsewhere = item.restrictingLinks(toJiraHost: "other.atlassian.net")
        XCTAssertNil(elsewhere.ticketURL)
        XCTAssertTrue(elsewhere.related.allSatisfy { $0.url == nil })
        XCTAssertEqual(elsewhere.prs.map(\.url), item.prs.map(\.url), "GitHub links do not depend on the Jira host")
        XCTAssertEqual(elsewhere.headline, item.headline)
        XCTAssertEqual(elsewhere.ticket, item.ticket)
    }

    // MARK: Numbers and malformed entries

    func testAPullRequestNumberAboveInt64MaxDecodesWithoutLoss() throws {
        let first = 987_654_321_012_345, second = 987_654_321_012_346
        let golden = try F.json("state-f1-today")
        let frame = try F.editItem(golden, id: "rm-1221") { item in
            item["prs"] = [
                ["repo": "Carefeed/referral-monitor", "number": first, "label": "referral-monitor#max"],
                ["repo": "Carefeed/referral-monitor", "number": second, "label": "referral-monitor#over"],
            ]
        }
        var text = String(decoding: try JSONSerialization.data(withJSONObject: frame), as: UTF8.self)
        text = text.replacingOccurrences(of: "\(first)", with: "\(UInt64.max)")
        text = text.replacingOccurrences(of: "\(second)", with: "\(UInt64(Int64.max) + 1)")
        XCTAssertFalse(text.contains("\(first)"), "precondition: the placeholder was swapped for the big number")

        let state = try JSONDecoder().decode(StandupStateFrame.self, from: Data(text.utf8)).state
        let item = try F.item("rm-1221", in: state)

        XCTAssertEqual(item.prs.map(\.number), [UInt64.max, UInt64(Int64.max) + 1])
        XCTAssertEqual(item.prs.map(\.label), ["referral-monitor#max", "referral-monitor#over"])
        XCTAssertEqual(F.items(in: state).count, 14, "the rest of the report decodes")
    }

    func testOneMalformedPullRequestEntryDropsOnlyThatEntryAndNothingElse() throws {
        let golden = try F.json("state-f1-today")
        let baseline = try F.decodeState(golden)
        let good: F.JSON = ["repo": "Carefeed/referral-monitor", "number": 911, "label": "referral-monitor#911",
                            "url": "https://github.com/Carefeed/referral-monitor/pull/911"]
        let malformedEntries: [(String, Any)] = [
            ("repo of the wrong type", ["repo": 7, "number": 911]),
            ("number of the wrong type", ["repo": "Carefeed/referral-monitor", "number": "nine"]),
            ("repo missing", ["number": 5]),
            ("a negative number", ["repo": "Carefeed/referral-monitor", "number": -3]),
            ("not an object", "Carefeed/referral-monitor#5"),
        ]
        for (what, bad) in malformedEntries {
            let frame = try F.editItem(golden, id: "rm-1221") { $0["prs"] = [bad, good] }

            let state = try F.decodeState(frame)   // the whole standup_state frame still decodes

            let item = try F.item("rm-1221", in: state)
            XCTAssertEqual(item.prs.map(\.number), [911], "\(what): only the bad entry is dropped")
            XCTAssertEqual(item.headline, try F.item("rm-1221", in: baseline).headline, what)
            XCTAssertEqual(F.items(in: state).map(\.id), F.items(in: baseline).map(\.id), "\(what): every item remains")
            XCTAssertEqual(F.sections(in: state).map(\.path), F.sections(in: baseline).map(\.path), what)
            for other in F.items(in: state) where other.id != "rm-1221" {
                XCTAssertEqual(other, try F.item(other.id, in: baseline), "\(what): \(other.id) is untouched")
            }
            XCTAssertEqual(state.todayState, baseline.todayState, what)
            XCTAssertEqual(state.latest?.digest, baseline.latest?.digest, what)
        }
    }

    // MARK: Day replies

    func testAReplyForADateWithNoReportCarriesAnErrorCodeAndNoDay() throws {
        let reply = try F.dayReply("day-reply-unknown")

        XCTAssertEqual(reply.requestId, "req-1")
        XCTAssertEqual(reply.errorCode, "unknown_item")
        XCTAssertNil(reply.day)
    }

    func testADayReplyCarriesTheDayAsTypedAndNothingInterpreted() throws {
        let golden = try F.json("day-f13")
        let reply = try F.dayReply("day-f13")
        let day = try XCTUnwrap(reply.day)

        let rawItem = try XCTUnwrap(F.rawItems(golden, root: ["result", "value", "report"]).first)
        let section = try XCTUnwrap(day.report?.sections.first)
        XCTAssertEqual(section.title, "Plain **bold** title second line", "markup characters arrive as typed")
        XCTAssertEqual(section.items.first?.headline, rawItem["headline"] as? String)
        XCTAssertNil(reply.errorCode)
    }

    func testTheDayRequestFrameIsEncodedWithTheWireKeys() throws {
        let data = try JSONEncoder().encode(StandupDayRequestFrame(requestId: "r-1", date: "2026-12-01"))
        let object = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])

        XCTAssertEqual(object["type"] as? String, "standup_day_request")
        XCTAssertEqual(object["request_id"] as? String, "r-1")
        XCTAssertEqual(object["date"] as? String, "2026-12-01")
        XCTAssertEqual(object.count, 3)
    }
}

// MARK: - The store

final class StandupStoreTests: XCTestCase {
    private typealias F = StandupFixtures

    private final class Recorder {
        var frames: [StandupDayRequestFrame] = []
    }

    private func makeStore() -> (store: StandupStore, sent: Recorder) {
        let store = StandupStore()
        let sent = Recorder()
        store.sendFrame = { sent.frames.append($0) }
        return (store, sent)
    }

    func testAskingForTheSameDayTwiceSendsOneRequest() {
        let (store, sent) = makeStore()

        store.requestDay("2026-12-01")
        store.requestDay("2026-12-01")

        XCTAssertEqual(sent.frames.map(\.date), ["2026-12-01"])
    }

    func testAskingForDifferentDaysSendsOneRequestEach() {
        let (store, sent) = makeStore()

        store.requestDay("2026-12-01")
        store.requestDay("2026-11-30")

        XCTAssertEqual(sent.frames.map(\.date), ["2026-12-01", "2026-11-30"])
        XCTAssertEqual(Set(sent.frames.map(\.requestId)).count, 2, "each request has its own id")
    }

    func testAReplyIsCachedByDateAndStopsFurtherRequestsForThatDay() throws {
        let (store, sent) = makeStore()
        let day = try F.day("day-f13")
        store.requestDay(day.date)
        let id = try XCTUnwrap(sent.frames.first?.requestId)

        store.resolve(day: day, requestId: id)

        XCTAssertEqual(store.daysByDate[day.date]?.digest, day.digest)
        XCTAssertEqual(store.day(for: day.date)?.digest, day.digest)
        store.requestDay(day.date)
        XCTAssertEqual(sent.frames.count, 1, "a cached day is not asked for again")
    }

    func testAReplyForAnUnknownRequestIdIsIgnored() throws {
        let (store, sent) = makeStore()
        store.requestDay("2026-12-02")
        let day = try F.day("day-f13")

        store.resolve(day: day, requestId: "not-a-request-we-made")

        XCTAssertTrue(store.daysByDate.isEmpty)
        store.requestDay("2026-12-02")
        XCTAssertEqual(sent.frames.count, 1, "the real request is still waiting for its answer")
    }

    func testAReplyIsUsedOnlyOnce() throws {
        let (store, sent) = makeStore()
        let day = try F.day("day-f13")
        store.requestDay(day.date)
        let id = try XCTUnwrap(sent.frames.first?.requestId)
        store.resolve(day: day, requestId: id)
        let other = try F.day("day-f18")

        store.resolve(day: other, requestId: id)

        XCTAssertEqual(store.daysByDate[day.date]?.digest, day.digest, "a repeated reply does not overwrite")
        XCTAssertNil(store.daysByDate[other.date])
    }

    func testAFailedReplyCachesNothingAndTheDayCanBeAskedForAgain() throws {
        let (store, sent) = makeStore()
        store.requestDay("2026-12-01")
        let id = try XCTUnwrap(sent.frames.first?.requestId)

        store.resolve(day: nil, requestId: id)

        XCTAssertTrue(store.daysByDate.isEmpty)
        XCTAssertTrue(store.requestFailed(date: "2026-12-01"))
        store.requestDay("2026-12-01")
        XCTAssertEqual(sent.frames.count, 2, "asked for again after the failure")
        XCTAssertFalse(store.requestFailed(date: "2026-12-01"), "and waiting again")
    }

    func testALostConnectionForgetsRequestsInFlight() throws {
        let (store, sent) = makeStore()
        store.requestDay("2026-12-01")
        let oldId = try XCTUnwrap(sent.frames.first?.requestId)

        store.connectionLost()
        store.requestDay("2026-12-01")

        XCTAssertEqual(sent.frames.count, 2, "the lost request is asked again")
        store.resolve(day: try F.day("day-f13"), requestId: oldId)
        XCTAssertTrue(store.daysByDate.isEmpty, "an answer to a request from the old connection is ignored")
    }

    func testTheLatestDayIsServedWithoutARequest() throws {
        let (store, sent) = makeStore()
        store.apply(state: try F.state("state-f1-today"))
        let latest = try XCTUnwrap(store.state?.latest)

        XCTAssertEqual(store.day(for: latest.date)?.digest, latest.digest)
        XCTAssertNil(store.day(for: "2026-11-01"))
        XCTAssertTrue(sent.frames.isEmpty)
    }

    func testANewLatestDigestDropsTheCachedCopyOfThatDay() throws {
        let (store, sent) = makeStore()
        let golden = try F.json("state-f1-today")
        store.apply(state: try F.decodeState(golden))
        let latest = try XCTUnwrap(store.state?.latest)
        store.requestDay(latest.date)
        store.resolve(day: latest, requestId: try XCTUnwrap(sent.frames.first?.requestId))
        XCTAssertNotNil(store.daysByDate[latest.date], "precondition: cached")

        store.apply(state: try F.decodeState(golden))
        XCTAssertNotNil(store.daysByDate[latest.date], "the same state again keeps the cached day")

        let newDigest = String(repeating: "f", count: 64)
        store.apply(state: try F.decodeState(try F.editLatest(golden) { $0["digest"] = newDigest }))

        XCTAssertNil(store.daysByDate[latest.date], "the report on disk changed: the cached copy is stale")
        XCTAssertEqual(store.state?.latest?.digest, newDigest)
        store.requestDay(latest.date)
        XCTAssertEqual(sent.frames.count, 2, "so the day is fetched again when asked for")
    }
}

// MARK: - Through the daemon client

/// The frames go through the same decoder the daemon connection uses (see WorkWireDecodingTests).
final class StandupFrameWiringTests: XCTestCase {
    private typealias F = StandupFixtures
    private var client: NostromodClient!

    override func setUp() {
        super.setUp()
        client = NostromodClient(socketPath: "/dev/null")
    }

    private func decode(_ frame: F.JSON) throws -> ServerMsg {
        let raw = try JSONSerialization.data(withJSONObject: frame)
        let type = try XCTUnwrap(frame["type"] as? String)
        return client.decode(type_: type, json: frame, raw: raw)
    }

    func testAStandupStateFrameBecomesAStandupStateMessage() throws {
        for name in try F.goldenNames(prefix: "state-") {
            let golden = try F.json(name)
            guard case .standupState(let state) = try decode(golden) else {
                return XCTFail("\(name) was not decoded as a standup_state message")
            }
            XCTAssertEqual(state, try F.decodeState(golden), name)
        }
    }

    func testAStandupDayFrameBecomesAStandupDayMessageWithItsRequestId() throws {
        guard case .standupDay(let requestId, let day) = try decode(try F.json("day-f13")) else {
            return XCTFail("not decoded as a standup_day message")
        }
        XCTAssertEqual(requestId, "req-1")
        XCTAssertEqual(day?.date, "2026-12-02")
        XCTAssertEqual(day?.report?.sections.first?.items.first?.id, "t-1")
    }

    func testAnErrorReplyBecomesAStandupDayMessageWithNoDay() throws {
        guard case .standupDay(let requestId, let day) = try decode(try F.json("day-reply-unknown")) else {
            return XCTFail("not decoded as a standup_day message")
        }
        XCTAssertEqual(requestId, "req-1", "the reply still reaches the request that asked")
        XCTAssertNil(day)
    }

    func testAStateFrameWithOneMalformedPullRequestStillArrives() throws {
        let frame = try F.editItem(F.json("state-f1-today"), id: "rm-1221") { item in
            item["prs"] = [["repo": 7, "number": 911],
                           ["repo": "Carefeed/referral-monitor", "number": 911, "label": "referral-monitor#911"]]
        }

        guard case .standupState(let state) = try decode(frame) else {
            return XCTFail("one bad pull request entry must not lose the whole frame")
        }
        XCTAssertEqual(F.items(in: state).count, 14)
        XCTAssertEqual(try F.item("rm-1221", in: state).prs.map(\.number), [911])
    }
}
