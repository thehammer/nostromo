import XCTest
import Foundation
import NostromoKit

// A job's `depends_on` and `dep_wait` come off disk written by other tools, so they are untrusted: every
// shape decodes quietly, never costs the job, and what is kept is bounded and printable.
final class MotherDependencyDecodeTests: XCTestCase {

    private func decode(_ extra: String) throws -> MotherJob {
        let json = #"{"id":"j9","state":"queued","repo":"r","isolation":"worktree","title":"t"\#(extra)}"#
        return try JSONDecoder().decode(MotherJobSlim.self, from: Data(json.utf8)).toMotherJob()
    }

    private let realWait = """
        {"dep_id":"20261113T221332Z-afae98a4","status":"wait","reason":"pr_open",\
        "pr_url":"https://github.com/o/r/pull/6233","checked_at":"2026-11-13T22:20:00Z"}
        """

    // MARK: - Hostile titles

    private let hostileTitle = "a\u{1B}[31mb\u{0}c\u{85}d\u{2028}e\u{2029}f\u{202E}g\u{2066}h\u{200E}i\u{200B}j\u{200C}k\u{200D}l\u{FEFF}m\nn\tp"

    private func assertClean(_ s: String, file: StaticString = #filePath, line: UInt = #line) {
        for scalar in s.unicodeScalars {
            let v = scalar.value
            let bad = v <= 0x1F || (0x7F...0x9F).contains(v) || v == 0x2028 || v == 0x2029 || v == 0x200E || v == 0x200F
                || (0x202A...0x202E).contains(v) || (0x2066...0x2069).contains(v)
                || (0x200B...0x200D).contains(v) || v == 0xFEFF
            XCTAssertFalse(bad, "U+\(String(v, radix: 16, uppercase: true)) survived in \(s)", file: file, line: line)
        }
    }

    func testATitleLosesControlBidiAndZeroWidthCharactersWhenDecoded() throws {
        let json = #"{"id":"j9","state":"queued","repo":"r","isolation":"worktree","title":"\#(hostileTitle.unicodeScalars.map { String(format: "\\u%04x", $0.value) }.joined())"}"#
        let job = try JSONDecoder().decode(MotherJobSlim.self, from: Data(json.utf8)).toMotherJob()
        assertClean(job.title)
        XCTAssertTrue(job.title.hasPrefix("a"), job.title)
    }

    func testABoundedDependencyTitleLosesThemToo() {
        assertClean(MotherDependencyPresentation.boundedTitle(hostileTitle))
    }

    func testANormalTitleIsUnchanged() throws {
        let title = "Mother pane: DEPENDS ON section (PR #460) – déjà vu 日本語 🙂"
        XCTAssertEqual(MotherDependencyPresentation.boundedTitle(title), title)
        let json = #"{"id":"j9","state":"queued","repo":"r","isolation":"worktree","title":"\#(title)"}"#
        XCTAssertEqual(try JSONDecoder().decode(MotherJobSlim.self, from: Data(json.utf8)).toMotherJob().title, title)
    }

    // MARK: - Real shapes

    func testDependsOnAndTheRealDepWaitShapeBothDecode() throws {
        let job = try decode(#","depends_on":["20261113T221332Z-afae98a4","j-2"],"dep_wait":\#(realWait)"#)
        XCTAssertEqual(job.dependsOn, ["20261113T221332Z-afae98a4", "j-2"])
        let wait = try XCTUnwrap(job.depWait)
        XCTAssertEqual(wait.depId, "20261113T221332Z-afae98a4")
        XCTAssertEqual(wait.reason, "pr_open")
        XCTAssertEqual(wait.prURL, "https://github.com/o/r/pull/6233")
        XCTAssertFalse(wait.blocked, "status \"wait\" is waiting, not blocked")
    }

    func testStatusBlockedDecodesAsBlocked() throws {
        let job = try decode(#","dep_wait":{"dep_id":"d1","status":"blocked","reason":"dep_failed"}"#)
        let wait = try XCTUnwrap(job.depWait)
        XCTAssertTrue(wait.blocked)
        XCTAssertEqual(wait.reason, "dep_failed")
        XCTAssertNil(wait.prURL)
    }

    func testAbsentKeysGiveNoDependencies() throws {
        let job = try decode("")
        XCTAssertEqual(job.dependsOn, [])
        XCTAssertNil(job.depWait)
    }

    // MARK: - Malformed input never costs the job

    func testMalformedDependencyDataDecodesQuietlyAndTheJobStillDecodes() throws {
        let cases: [(String, [String], Bool)] = [
            (#","depends_on":"x""#, [], false),
            (#","depends_on":null"#, [], false),
            (#","depends_on":{"a":1}"#, [], false),
            (#","depends_on":[1,null,"a"]"#, ["a"], false),
            (#","depends_on":[["nested"],true,"b"]"#, ["b"], false),
            (#","dep_wait":"x""#, [], false),
            (#","dep_wait":null"#, [], false),
            (#","dep_wait":{}"#, [], false),
            (#","dep_wait":[]"#, [], false),
            (#","dep_wait":{"dep_id":7}"#, [], false),
            (#","dep_wait":{"dep_id":""}"#, [], false),
        ]
        for (extra, expectedIds, hasWait) in cases {
            let job = try decode(extra)
            XCTAssertEqual(job.id, "j9", extra)
            XCTAssertEqual(job.dependsOn, expectedIds, extra)
            XCTAssertEqual(job.depWait != nil, hasWait, extra)
        }
    }

    func testADepWaitWithWrongTypedFieldsKeepsTheIdAndDropsTheRest() throws {
        let job = try decode(#","dep_wait":{"dep_id":"d1","status":3,"reason":[1],"pr_url":false}"#)
        let wait = try XCTUnwrap(job.depWait)
        XCTAssertEqual(wait.depId, "d1")
        XCTAssertFalse(wait.blocked)
        XCTAssertEqual(wait.reason, "")
        XCTAssertNil(wait.prURL)
    }

    // MARK: - Bounds and cleaning

    func testOverLongIdReasonAndUrlAreBounded() throws {
        let longId = String(repeating: "a", count: 200)
        let longReason = String(repeating: "r", count: 200)
        let longURL = "https://github.com/o/r/pull/1" + String(repeating: "9", count: 600)
        let job = try decode(#","depends_on":["\#(longId)"],"dep_wait":{"dep_id":"\#(longId)","reason":"\#(longReason)","pr_url":"\#(longURL)"}"#)
        XCTAssertEqual(job.dependsOn.first?.count, 64)
        let wait = try XCTUnwrap(job.depWait)
        XCTAssertEqual(wait.depId.count, 64)
        XCTAssertEqual(wait.reason.count, 64)
        XCTAssertEqual(wait.prURL?.count, 300)
    }

    func testControlCharactersAreRemovedFromEveryKeptString() throws {
        let job = try decode(#","depends_on":["a\u0007b\nc\u001b[31m"],"dep_wait":{"dep_id":"x\ty\u0000z","reason":"pr\u0007_open","pr_url":"https://h/pull/1\n2"}"#)
        func clean(_ s: String) -> Bool { !s.unicodeScalars.contains { CharacterSet.controlCharacters.contains($0) } }
        XCTAssertTrue(job.dependsOn.allSatisfy(clean), "\(job.dependsOn)")
        XCTAssertFalse(job.dependsOn.isEmpty)
        let wait = try XCTUnwrap(job.depWait)
        XCTAssertTrue(clean(wait.depId) && clean(wait.reason) && clean(wait.prURL ?? ""), "\(wait)")
        XCTAssertEqual(wait.reason, "pr_open")
    }

    func testSixtyIdsKeepFifty() throws {
        let ids = (0..<60).map { "\"dep-\($0)\"" }.joined(separator: ",")
        let job = try decode(#","depends_on":[\#(ids)]"#)
        XCTAssertEqual(job.dependsOn.count, 50)
        XCTAssertEqual(job.dependsOn.first, "dep-0", "the first ones are kept, in order")
        XCTAssertEqual(job.dependsOn.last, "dep-49")
    }

    func testIdsAreTrimmedAndDuplicatesCollapsed() throws {
        let job = try decode(#","depends_on":["  a ","a","b","","   ","b ","c"]"#)
        XCTAssertEqual(job.dependsOn, ["a", "b", "c"])
    }

    // MARK: - Event fold

    func testAStateChangeAwayFromQueuedKeepsDependsOnAndDropsDepWait() throws {
        let store = AppStore.shared
        addTeardownBlock { store.applyBrokerEventForTesting(.snapshot([])) }
        var queued = MotherJob(id: "fold-1", state: "queued", repo: "r", isolation: "none", title: "t",
                               createdAt: Date(), startedAt: nil, finishedAt: nil, planPath: nil,
                               question: nil, pausedReason: nil, adherenceStatus: nil, currentTier: nil)
        queued.dependsOn = ["dep-a", "dep-b"]
        queued.depWait = MotherDepWait(depId: "dep-a", blocked: false, reason: "pr_open", prURL: nil)

        func current() -> MotherJob? { store.motherJobs.first { $0.id == "fold-1" } }
        func settle(_ done: () -> Bool) {
            let deadline = Date().addingTimeInterval(3)
            while !done(), Date() < deadline { RunLoop.main.run(until: Date().addingTimeInterval(0.02)) }
        }

        store.applyBrokerEventForTesting(.snapshot([queued]))
        settle { current() != nil }
        XCTAssertEqual(current()?.depWait?.depId, "dep-a", "precondition: a queued job keeps its dep_wait")

        store.applyBrokerEventForTesting(.stateChange(jobId: "fold-1", eventKind: "running",
                                                      question: nil, pausedReason: nil, toState: nil))
        settle { current()?.state == "running" }
        XCTAssertEqual(current()?.state, "running")
        XCTAssertEqual(current()?.dependsOn, ["dep-a", "dep-b"], "the dependencies stay")
        XCTAssertNil(current()?.depWait, "nothing waits once the job has left the queue")
    }
}

// MARK: - Mother's status_line and the newer wait codes

// A job's `status_line` is one line another program wrote: any wrong type decodes as no line and never costs
// the job; a string is one clean line of at most 160 characters. `status_facts` (Mother's whole status object,
// whose `text` is this line) is not read.
final class MotherStatusLineDecodeTests: XCTestCase {

    private func decode(_ extra: [String: Any], state: String = "running") throws -> MotherJob {
        var object: [String: Any] = ["id": "j9", "state": state, "repo": "r", "isolation": "worktree", "title": "t"]
        object.merge(extra) { _, new in new }
        let data = try JSONSerialization.data(withJSONObject: object)
        return try JSONDecoder().decode(MotherJobSlim.self, from: data).toMotherJob()
    }

    private func assertOneCleanLine(_ s: String, file: StaticString = #filePath, line: UInt = #line) {
        for scalar in s.unicodeScalars {
            let v = scalar.value
            let bad = v <= 0x1F || (0x7F...0x9F).contains(v) || v == 0x2028 || v == 0x2029 || v == 0x200E || v == 0x200F
                || (0x202A...0x202E).contains(v) || (0x2066...0x2069).contains(v)
                || (0x200B...0x200D).contains(v) || v == 0xFEFF
            XCTAssertFalse(bad, "U+\(String(v, radix: 16, uppercase: true)) survived in \(s)", file: file, line: line)
        }
    }

    // MARK: Decode tolerance

    func testAStringLineIsKept() throws {
        let job = try decode(["status_line": "running: gate swift-ci (attempt 1/2), 14 min"])
        XCTAssertEqual(job.statusLine, "running: gate swift-ci (attempt 1/2), 14 min")
        XCTAssertEqual(job.id, "j9")
        XCTAssertEqual(job.state, "running")
    }

    func testAbsentNullAndWrongTypedLinesAreNoLineAndTheJobStillDecodes() throws {
        let cases: [(String, [String: Any])] = [
            ("absent", [:]),
            ("null", ["status_line": NSNull()]),
            ("number", ["status_line": 42]),
            ("float", ["status_line": 1.5]),
            ("bool", ["status_line": true]),
            ("object", ["status_line": ["text": "held: cost cap"]]),
            ("array", ["status_line": ["held: cost cap"]]),
        ]
        for (name, extra) in cases {
            var withOthers = extra
            withOthers["question"] = "Proceed?"
            let job = try decode(withOthers, state: "awaiting")
            XCTAssertNil(job.statusLine, name)
            XCTAssertEqual(job.id, "j9", name)
            XCTAssertEqual(job.state, "awaiting", name)
            XCTAssertEqual(job.title, "t", name)
            XCTAssertEqual(job.question, "Proceed?", name)
        }
    }

    func testAnEmptyOrBlankOrInvisibleLineIsNoLine() throws {
        for raw in ["", "   ", " \t\n\r\n ", "\u{0007}", "\u{200B}\u{202E}\u{0007}"] {
            XCTAssertNil(try decode(["status_line": raw]).statusLine, raw.debugDescription)
        }
    }

    func testStatusFactsIsNotReadAndIsNotAFallbackForTheLine() throws {
        let facts: [String: Any] = ["text": "held: cost cap since 14:02", "phase": "held", "gate": NSNull()]
        XCTAssertNil(try decode(["status_facts": facts]).statusLine)
        let both = try decode(["status_line": "running: gate lint", "status_facts": facts])
        XCTAssertEqual(both.statusLine, "running: gate lint")
        let odd: [Any] = ["a string", 7, ["a", 5] as [Any], NSNull()]
        for shape in odd {
            let job = try decode(["status_facts": shape])
            XCTAssertNil(job.statusLine)
            XCTAssertEqual(job.id, "j9")
        }
    }

    // MARK: Bounded and clean

    func testALongLineIsCappedAt160CharactersEndingInAnEllipsis() throws {
        XCTAssertEqual(MotherJobSlim.statusLineLimit, 160)
        let job = try decode(["status_line": String(repeating: "x", count: 500)])
        XCTAssertEqual(job.statusLine, String(repeating: "x", count: 159) + "…")
        XCTAssertEqual(job.statusLine?.count, 160)
    }

    func testALineOfExactlyTheCapIsKeptWholeAndOneOverIsCut() throws {
        let exact = String(repeating: "y", count: 160)
        XCTAssertEqual(try decode(["status_line": exact]).statusLine, exact)
        XCTAssertEqual(try decode(["status_line": exact + "y"]).statusLine, String(repeating: "y", count: 159) + "…")
    }

    func testAMultiLineLineWithControlCharactersBecomesOneCleanLine() throws {
        let raw = "running: gate a\ngate b\r\ngate c\tgate d\u{0007}\u{1B}[31m red\u{202E}\u{200B} end"
        let line = try XCTUnwrap(try decode(["status_line": raw]).statusLine)
        XCTAssertFalse(line.contains("\n") || line.contains("\r") || line.contains("\t"), line)
        assertOneCleanLine(line)
        XCTAssertTrue(line.hasPrefix("running: gate a"), line)
        XCTAssertTrue(line.contains("gate b") && line.contains("gate c") && line.contains("gate d"), line)
    }

    func testTheLineIsTrimmed() throws {
        XCTAssertEqual(try decode(["status_line": "  held: cost cap since 14:02 \n"]).statusLine,
                       "held: cost cap since 14:02")
    }

    func testTheDecoderTakesAnyAndNeverThrows() {
        XCTAssertNil(MotherJobSlim.decodeStatusLine(nil))
        XCTAssertNil(MotherJobSlim.decodeStatusLine(NSNull()))
        XCTAssertNil(MotherJobSlim.decodeStatusLine(3))
        XCTAssertNil(MotherJobSlim.decodeStatusLine(["a": 1]))
        XCTAssertEqual(MotherJobSlim.decodeStatusLine("held"), "held")
    }

    // MARK: The slim job carries it into the app's job

    func testTheAppsJobCarriesTheLineForEveryState() throws {
        for state in ["queued", "ready", "running", "awaiting", "succeeded", "failed", "cancelled"] {
            XCTAssertEqual(try decode(["status_line": "held: cost cap since 14:02"], state: state).statusLine,
                           "held: cost cap since 14:02", state)
        }
    }

    // MARK: Newer wait codes

    // The app has no code-to-label mapping: `code` is an opaque string and the words shown are Mother's own
    // `reason`, so a code this build has never seen still decodes.
    func testTheSupervisorWaitAndDrainedCodesDecodeInsideALimiterWait() throws {
        for (code, reason) in [("supervisor_wait", "supervisor still running, 14 min"),
                               ("drained", "queue is draining, nothing new starts")] {
            let wait: [String: Any] = ["code": code, "reason": reason, "source": "supervisor", "advisory": false,
                                       "since": "2026-11-28T14:02:11Z"]
            let job = try decode(["limiter": ["wait": wait]], state: "queued")
            let decoded = try XCTUnwrap(job.limiterWait, code)
            XCTAssertEqual(decoded.code, code)
            XCTAssertEqual(decoded.reason, reason)
            XCTAssertEqual(decoded.source, "supervisor")
            XCTAssertFalse(decoded.advisory)
            XCTAssertEqual(MotherLimiterPresentation.waitText(decoded), "Waiting: \(reason)", code)
        }
    }

    func testAJobWithBothALineAndAWaitDecodesBoth() throws {
        let wait: [String: Any] = ["code": "supervisor_wait", "reason": "supervisor still running", "advisory": false]
        let job = try decode(["status_line": "held: supervisor still running", "limiter": ["wait": wait]],
                             state: "queued")
        XCTAssertEqual(job.statusLine, "held: supervisor still running")
        XCTAssertEqual(job.limiterWait?.code, "supervisor_wait")
    }
}
