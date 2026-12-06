import XCTest

// What Copy puts on the pasteboard for a stand-up item, section and report, and the id Send to agent uses for
// an item. Pure: every report is one of the daemon's goldens (`StandupFixtures`), optionally mutated through
// JSON. The expected text is checked in under `tests/fixtures/standup/copy/`: the three item files are the
// daemon's own (`item_plain_text`); the section and report files were written by hand from the F1 report and
// the format rules in `docs/standup-reports.md`, never from the Mac's output.

final class StandupCopyTextTests: XCTestCase {
    private typealias F = StandupFixtures

    // MARK: Fixtures

    private static var copyDirectory: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()   // NostromoTests
            .deletingLastPathComponent()   // macOS
            .deletingLastPathComponent()   // repo root
            .appendingPathComponent("tests/fixtures/standup/copy")
    }

    /// The exact bytes of a checked-in expectation.
    private func expectedBytes(_ name: String) throws -> Data {
        try Data(contentsOf: Self.copyDirectory.appendingPathComponent(name))
    }

    private func assertMatchesFile(_ text: String, _ name: String, file: StaticString = #filePath, line: UInt = #line) throws {
        let bytes = try expectedBytes(name)
        XCTAssertEqual(text, String(decoding: bytes, as: UTF8.self), name, file: file, line: line)
        XCTAssertEqual(Data(text.utf8), bytes, "\(name): byte for byte", file: file, line: line)
    }

    private func f1() throws -> StandupState { try F.state("state-f1-today") }

    private func report(_ state: StandupState) throws -> StandupReport { try XCTUnwrap(state.latest?.report) }

    private func sections(_ sections: [StandupSection]) -> [StandupSection] {
        sections.flatMap { [$0] + self.sections($0.sections) }
    }

    private func section(_ path: String, in report: StandupReport) throws -> StandupSection {
        try XCTUnwrap(sections(report.sections).first { $0.path == path }, path)
    }

    private func item(_ id: String, in report: StandupReport) throws -> StandupItem {
        try XCTUnwrap(sections(report.sections).flatMap(\.items).first { $0.id == id }, id)
    }

    // MARK: Item

    func testCopyItemIsTheDaemonsItemTextByteForByteForAnItemWithRelatedTicketsAndAFlag() throws {
        try assertMatchesFile(StandupCopyText.item(try item("rm-1221", in: try report(try f1()))), "item-rm-1221.txt")
    }

    func testCopyItemIsTheDaemonsItemTextByteForByteForNestedMultiLineAndPlainDetails() throws {
        try assertMatchesFile(StandupCopyText.item(try item("rm-1244", in: try report(try f1()))), "item-rm-1244.txt")
    }

    func testCopyItemIsTheDaemonsItemTextByteForByteForAnItemWithOnlyAPullRequest() throws {
        try assertMatchesFile(StandupCopyText.item(try item("p-1", in: try report(try f1()))), "item-p-1.txt")
    }

    func testAnItemWithNoTicketShowsItsPullRequestsOnlyOnTheTicketLineNeverUnderPRs() throws {
        let text = StandupCopyText.item(try item("nt-1", in: try report(try f1())))
        XCTAssertEqual(text, "Synthetic: tidied the staging seed script; no ticket yet. [Needs a ticket]\nreferral-monitor#923")
        XCTAssertFalse(text.contains("PRs:"))
    }

    func testAnItemCopyHasNoTrailingNewlineAndNeverShowsARawFlagCode() throws {
        let report = try report(try f1())
        let codes = ["needs_ticket", "changes_requested", "multi_pr_series", "security_sensitive",
                     "phi_sensitive_change", "touches_my_ticket"]
        for item in sections(report.sections).flatMap(\.items) {
            let text = StandupCopyText.item(item)
            XCTAssertFalse(text.hasSuffix("\n"), item.id)
            for code in codes { XCTAssertFalse(text.contains(code), "\(item.id) shows \(code)") }
        }
    }

    func testCopyKeepsTheModelsRawStringsEvenWhenTheyHoldInvisibleCharacters() throws {
        let headline = "Head\u{202E}line\u{200B}end"
        let detail = "de\u{202E}tail\u{200B}text"
        let text = try copy { $0["headline"] = headline; $0["details"] = [["text": detail]] }
        XCTAssertEqual(Data(text.utf8), Data("\(headline)\n- \(detail)".utf8))
        XCTAssertTrue(text.unicodeScalars.contains("\u{202E}"))
        XCTAssertTrue(text.unicodeScalars.contains("\u{200B}"))
    }

    // MARK: Flags

    private func copy(ofItem id: String = "ops-1", edit: @escaping (inout F.JSON) -> Void) throws -> String {
        let frame = try F.editItem(try F.json("state-f1-today"), id: id, edit)
        return StandupCopyText.item(try item(id, in: try report(try F.decodeState(frame))))
    }

    func testEveryDocumentedFlagIsShownByItsDisplayNameInBracketsInTheOrderGiven() throws {
        let text = try copy { $0["headline"] = "H"; $0["flags"] = [
            "needs_ticket", "changes_requested", "multi_pr_series", "security_sensitive",
            "phi_sensitive_change", "touches_my_ticket",
        ] }
        XCTAssertEqual(text, "H [Needs a ticket] [Changes requested] [Series] [Security] [PHI-sensitive change] [Your ticket]")
    }

    func testAnUnknownFlagIsNeverCopied() throws {
        let text = try copy { $0["headline"] = "H"; $0["flags"] = ["bogus_flag", "security_sensitive", "also_bogus"] }
        XCTAssertEqual(text, "H [Security]")
        XCTAssertFalse(text.contains("bogus"))
        XCTAssertEqual(try copy { $0["headline"] = "H"; $0["flags"] = ["only_bogus"] }, "H")
    }

    // MARK: Details (ported from the daemon's `standup_copy_text` cases)

    private func node(_ label: String?, _ text: String, _ children: [F.JSON] = []) -> F.JSON {
        var node: F.JSON = ["text": text, "children": children]
        if let label { node["label"] = label }
        return node
    }

    private func detailsCopy(_ details: [F.JSON]) throws -> String {
        try copy { $0["headline"] = "H"; $0["details"] = details }
    }

    func testAOneLineDetailIsAPlainBullet() throws {
        XCTAssertEqual(try detailsCopy([node(nil, "one line")]), "H\n- one line")
    }

    func testAMultiLineDetailContinuesUnderItsBulletText() throws {
        XCTAssertEqual(try detailsCopy([node(nil, "first\nsecond\nthird")]), "H\n- first\n  second\n  third")
    }

    func testALabelIsTitleCasedWithAColonAndContinuationLinesAlignToTheTextNotTheLabel() throws {
        XCTAssertEqual(try detailsCopy([node("cause", "first\nsecond")]), "H\n- Cause: first\n  second")
    }

    func testABlankLineInsideADetailStaysInsideTheBulletAndIsIndentedToo() throws {
        XCTAssertEqual(try detailsCopy([node(nil, "first\n\nthird")]), "H\n- first\n  \n  third")
        XCTAssertEqual(try detailsCopy([node(nil, "p", [node("note", "a\n\nb")])]), "H\n- p\n  - Note: a\n    \n    b")
    }

    func testAChildDetailIsTwoSpacesDeeperAndItsContinuationLinesAreTwoPastItsBullet() throws {
        XCTAssertEqual(try detailsCopy([node(nil, "parent", [node(nil, "child one\nchild two")])]),
                       "H\n- parent\n  - child one\n    child two")
        XCTAssertEqual(try detailsCopy([node("decision", "parent", [node("fix", "child one\nchild two")])]),
                       "H\n- Decision: parent\n  - Fix: child one\n    child two")
    }

    func testAMultiLineDetailFourLevelsDownIsIndentedToItsTextColumn() throws {
        let deep = node(nil, "d3 first\nd3 second")
        XCTAssertEqual(try detailsCopy([node(nil, "d0", [node(nil, "d1", [node(nil, "d2", [deep])])])]),
                       "H\n- d0\n  - d1\n    - d2\n      - d3 first\n        d3 second")
        let labelled = node("next", "d3 first\n\nd3 third")
        XCTAssertEqual(try detailsCopy([node(nil, "d0", [node(nil, "d1", [node(nil, "d2", [labelled])])])]),
                       "H\n- d0\n  - d1\n    - d2\n      - Next: d3 first\n        \n        d3 third")
    }

    func testAMultiLineParentKeepsItsChildrenAfterItsOwnContinuationLines() throws {
        XCTAssertEqual(try detailsCopy([node(nil, "p1\np2", [node(nil, "c"), node(nil, "c2\nc3")])]),
                       "H\n- p1\n  p2\n  - c\n  - c2\n    c3")
    }

    // MARK: Section

    func testCopySectionOnReviewsStartsWithItsTitleAndSummaryAndMatchesTheFileByteForByte() throws {
        let reviews = try section("carefeed/reviews", in: try report(try f1()))
        let text = StandupCopyText.section(reviews)
        XCTAssertTrue(text.hasPrefix("Reviews · Reviewed 14 PRs from 6 people"))
        try assertMatchesFile(text, "section-reviews.txt")
    }

    func testCopySectionOnCarefeedNestsEverySubsectionAndNeverIncludesAPersonalSection() throws {
        let report = try report(try f1())
        let text = StandupCopyText.section(try section("carefeed", in: report))
        try assertMatchesFile(text, "section-carefeed.txt")
        for sub in sections(try section("carefeed", in: report).sections) {
            XCTAssertTrue(text.contains(sub.title), "\(sub.title) is in the Carefeed copy")
        }
        for personal in sections([try section("personal", in: report)]) {
            XCTAssertFalse(text.contains(personal.title), "\(personal.title) must not be in the Carefeed copy")
        }
        XCTAssertFalse(text.contains("thehammer"))
    }

    func testASectionsFlagsAreShownInBracketsAfterItsTitleAndSummary() throws {
        let frame = try F.editSection(try F.json("state-f1-today"), path: "carefeed/reviews") {
            $0["flags"] = ["security_sensitive", "bogus_flag"]
        }
        let reviews = try section("carefeed/reviews", in: try report(try F.decodeState(frame)))
        XCTAssertEqual(StandupCopyText.section(reviews).components(separatedBy: "\n").first,
                       "Reviews · Reviewed 14 PRs from 6 people [Security]")
    }

    // MARK: Report

    func testCopyReportStartsWithTheWindowLineAndMatchesTheFileByteForByte() throws {
        let report = try report(try f1())
        let text = StandupCopyText.report(report)
        XCTAssertEqual(text.components(separatedBy: "\n").first, try XCTUnwrap(report.windowLine))
        XCTAssertFalse(text.hasSuffix("\n"))
        try assertMatchesFile(text, "report-f01.txt")
    }

    func testCopyReportWithNoWindowLineStartsAtTheFirstSection() throws {
        let frame = try F.editReport(try F.json("state-f1-today")) { $0.removeValue(forKey: "window_line") }
        let text = StandupCopyText.report(try report(try F.decodeState(frame)))
        XCTAssertTrue(text.hasPrefix("Carefeed\n  Referrals (RM)\n"), String(text.prefix(60)))
    }

    // MARK: The id Send to agent uses

    func testTheKeptCharactersOfAnItemIdAreNotEscaped() {
        let kept = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-:/@+=,~"
        XCTAssertEqual(StandupItemID.escape(kept), kept)
    }

    func testEveryOtherByteIsEscapedAsUppercasePercentHexPerUtf8Byte() {
        XCTAssertEqual(StandupItemID.escape("a b"), "a%20b")
        XCTAssertEqual(StandupItemID.escape("100%"), "100%25")
        XCTAssertEqual(StandupItemID.escape("é"), "%C3%A9")
        XCTAssertEqual(StandupItemID.escape("😀"), "%F0%9F%98%80")
        XCTAssertEqual(StandupItemID.escape("a\nb"), "a%0Ab")
        for ch in "#?&\"'()*!$;<>|\\^`{}[] " {
            let escaped = StandupItemID.escape(String(ch))
            XCTAssertTrue(escaped.hasPrefix("%"), "\(ch) is escaped")
            XCTAssertEqual(escaped, escaped.uppercased(), "\(ch): hex digits are uppercase")
        }
    }

    func testTheWireFormIsStandupDateAndTheEscapedItemId() {
        XCTAssertEqual(StandupItemID.wire(date: "2026-12-02", itemId: "rm-1221"), "standup:2026-12-02:rm-1221")
        XCTAssertEqual(StandupItemID.wire(date: "2026-12-02", itemId: "weird id/é%"),
                       "standup:2026-12-02:weird%20id/%C3%A9%25")
    }
}
