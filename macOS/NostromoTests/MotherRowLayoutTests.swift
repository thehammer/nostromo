import XCTest
import AppKit
import SwiftUI
import NostromoKit

// MotherJobListViewModel, MotherJobListSwiftUI and MotherJob are compiled into this target directly.
//
// MF5: every condensed Mother job row is two lines and exactly one height.
//
//   - A row's height is MotherRowMetrics.rowHeight whatever the state, the progress, the badges, the
//     title, the origin or the column width (220 to 700 pt).
//   - Twelve jobs in two groups fit a 280 x 600 list column without scrolling.
//   - The row's age text is `12m` / `4m ago` / `2h ago` / `3d`, from an injected clock.
//   - A PR number is read from a PR URL.

final class MotherRowLayoutTests: XCTestCase {

    // MARK: - Helpers

    private let widths: [CGFloat] = [220, 259, 260, 339, 340, 700]

    // Hostile strings, copied from NostromoKit's HostileContent (which the Mac target cannot see).
    private let hostile: [String] = [
        "echo " + String(repeating: "x", count: 4_000),
        "\u{1B}[31mred text\u{1B}[0m and \u{1B}[1;32mgreen\u{1B}[0m",
        "safe\u{202E}evil\u{2066}iso\u{2067}rtl\u{2068}fsi\u{2069}\u{200E}\u{200F}tail",
        "one\ntwo\r\nthree\tfour\u{7F}five",
        "before\u{0}after",
        String(repeating: "W", count: 300),
        "a\u{034F}b\u{115F}c\u{1160}d\u{2800}e",
    ]

    private var tempDirs: [URL] = []

    override func tearDown() {
        for d in tempDirs { try? FileManager.default.removeItem(at: d) }
        tempDirs = []
        super.tearDown()
    }

    private func makeStore() throws -> FocusStore {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("mother-row-layout-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        tempDirs.append(dir)
        return FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
    }

    private func origin(_ name: String) -> MotherOriginDisplay {
        MotherOriginDisplay.make(
            annotation: MotherJobAnnotation(origin: MotherOriginView(
                kind: .focus, focusTag: "claudia-ABCDEF12", nameSnapshot: name, focusName: nil)),
            currentName: { _ in nil })
    }

    private func model(
        state: String, title: String = "Fix the login flow", origin: MotherOriginDisplay? = nil,
        question: String? = nil, progress: String? = nil, badges: [String] = [],
        pr: Int? = nil, reason: String? = nil, cost: String? = nil
    ) -> MotherJobRowModel {
        MotherJobRowModel(
            id: "job-1", state: state, title: title, repo: "nostromo", question: question,
            relativeTimestamp: "12m", progressLine: progress, attentionBadges: badges,
            showsProgressLine: true, origin: origin ?? .unknown,
            prNumber: pr, failureReason: reason, cost: cost)
    }

    /// The hosted condensed row's own height at `width`.
    private func height(_ m: MotherJobRowModel, width: CGFloat) -> CGFloat {
        let host = NSHostingView(rootView:
            NostromoKit.MotherJobRow(model: m, style: .condensed).frame(width: width))
        host.frame = NSRect(x: 0, y: 0, width: width, height: 400)
        host.layoutSubtreeIfNeeded()
        return host.fittingSize.height
    }

    private var statesWithBadges: [MotherJobRowModel] {
        [
            model(state: "running", progress: "≈60% · gates 2/3 · ETA ~5-15 min", badges: ["Stalled"], cost: "$2.14"),
            model(state: "awaiting", question: "Which branch should I target?", badges: ["Needs decision", "Burning"]),
            model(state: "succeeded", pr: 907, cost: "$2.14"),
            model(state: "failed", reason: "gate 2 failed: tests", cost: "$1.00"),
            model(state: "cancelled"),
        ]
    }

    // MARK: - One height

    func testARowIsExactlyTheMetricsHeightForEveryStateAtEveryWidth() {
        for m in statesWithBadges {
            for w in widths {
                XCTAssertEqual(height(m, width: w), MotherRowMetrics.rowHeight, accuracy: 0.5,
                               "\(m.state) @\(w)")
            }
        }
    }

    func testBadgesDoNotChangeARowsHeight() {
        for state in ["running", "awaiting", "succeeded", "failed", "cancelled"] {
            for w in widths {
                let plain = height(model(state: state), width: w)
                let flagged = height(model(state: state, badges: ["Needs decision", "Stalled", "Burning"]), width: w)
                XCTAssertEqual(flagged, plain, accuracy: 0.5, "\(state) @\(w)")
            }
        }
    }

    func testProgressDoesNotChangeARowsHeight() {
        for w in widths {
            let heights = stride(from: 5, through: 95, by: 10).map { pct in
                height(model(state: "running", progress: "≈\(pct)% · gates 1/3 · ETA ~5-15 min"), width: w)
            }
            let first = heights[0]
            for (i, h) in heights.enumerated() {
                XCTAssertEqual(h, first, accuracy: 0.5, "progress step \(i) @\(w)")
            }
            XCTAssertEqual(first, MotherRowMetrics.rowHeight, accuracy: 0.5, "@\(w)")
        }
    }

    func testHostileTitlesAndOriginsKeepTheSameHeight() {
        for text in hostile {
            for w in widths {
                let m = model(state: "awaiting", title: text, origin: origin(text), question: text,
                              badges: [text], pr: nil, reason: text)
                XCTAssertEqual(height(m, width: w), MotherRowMetrics.rowHeight, accuracy: 0.5,
                               "hostile text \(text.prefix(12).debugDescription) @\(w)")
                let failed = model(state: "failed", title: text, origin: origin(text), reason: text)
                XCTAssertEqual(height(failed, width: w), MotherRowMetrics.rowHeight, accuracy: 0.5,
                               "hostile failure \(text.prefix(12).debugDescription) @\(w)")
            }
        }
    }

    func testAnEmptyTitleStillGetsTheSameHeight() {
        for w in widths {
            XCTAssertEqual(height(model(state: "queued", title: ""), width: w), MotherRowMetrics.rowHeight, accuracy: 0.5)
        }
    }

    // MARK: - A list of rows

    private func job(_ i: Int, state: String) -> MotherJob {
        MotherJob(id: "job-\(i)", state: state, repo: "nostromo", isolation: "worktree",
                  title: "Job number \(i) with a title that is rather long for a narrow column",
                  createdAt: Date(timeIntervalSince1970: 1_000), startedAt: Date(timeIntervalSince1970: 2_000),
                  finishedAt: nil, planPath: nil, question: nil, pausedReason: nil,
                  adherenceStatus: nil, currentTier: nil)
    }

    private func tableViews(in view: NSView) -> [NSTableView] {
        var found: [NSTableView] = []
        func walk(_ v: NSView) {
            if let t = v as? NSTableView { found.append(t) }
            for s in v.subviews { walk(s) }
        }
        walk(view)
        return found
    }

    func testTwelveJobsInTwoGroupsFitA280By600ColumnWithoutScrolling() throws {
        let vm = MotherJobListViewModel(focusStore: try makeStore())
        vm.jobs = (0..<6).map { job($0, state: "running") } + (6..<12).map { job($0, state: "queued") }

        let host = NSHostingView(rootView: MotherJobListSwiftUI(vm: vm))
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 280, height: 600),
                              styleMask: [.titled], backing: .buffered, defer: true)
        window.contentView = host
        host.frame = NSRect(x: 0, y: 0, width: 280, height: 600)
        for _ in 0..<3 {
            host.layoutSubtreeIfNeeded()
            RunLoop.main.run(mode: .default, before: .distantPast)
        }
        host.layoutSubtreeIfNeeded()

        let table = try XCTUnwrap(tableViews(in: host).first, "the list has an NSTableView")
        XCTAssertGreaterThanOrEqual(table.numberOfRows, 12, "twelve jobs (plus their group headers) are rows")
        let content = table.rect(ofRow: table.numberOfRows - 1).maxY
        XCTAssertLessThanOrEqual(content, 600, "twelve two-line rows and two headers fit 600 pt")
    }

    // MARK: - The row's age

    private let now = Date(timeIntervalSince1970: 1_800_000_000)

    private func aged(_ state: String, startedAgo: TimeInterval? = nil, finishedAgo: TimeInterval? = nil) -> MotherJob {
        MotherJob(id: "j", state: state, repo: "nostromo", isolation: "worktree", title: "t",
                  createdAt: now.addingTimeInterval(-9_999_999),
                  startedAt: startedAgo.map { now.addingTimeInterval(-$0) },
                  finishedAt: finishedAgo.map { now.addingTimeInterval(-$0) },
                  planPath: nil, question: nil, pausedReason: nil, adherenceStatus: nil, currentTier: nil)
    }

    func testARunningJobShowsHowLongItHasRun() throws {
        let vm = MotherJobListViewModel(focusStore: try makeStore())
        XCTAssertEqual(vm.rowModel(for: aged("running", startedAgo: 12 * 60), now: now).relativeTimestamp, "12m")
        XCTAssertEqual(vm.rowModel(for: aged("running", startedAgo: 45), now: now).relativeTimestamp, "45s")
        XCTAssertEqual(vm.rowModel(for: aged("running", startedAgo: 2 * 3600 + 5 * 60), now: now).relativeTimestamp, "2h5m")
        XCTAssertEqual(vm.rowModel(for: aged("running", startedAgo: 3 * 86_400), now: now).relativeTimestamp, "3d")
    }

    func testAFinishedJobShowsHowLongAgoItMoved() throws {
        let vm = MotherJobListViewModel(focusStore: try makeStore())
        XCTAssertEqual(vm.rowModel(for: aged("succeeded", startedAgo: 9_000, finishedAgo: 4 * 60), now: now).relativeTimestamp, "4m ago")
        XCTAssertEqual(vm.rowModel(for: aged("failed", startedAgo: 90_000, finishedAgo: 2 * 3600), now: now).relativeTimestamp, "2h ago")
        XCTAssertEqual(vm.rowModel(for: aged("cancelled", startedAgo: 900_000, finishedAgo: 3 * 86_400), now: now).relativeTimestamp, "3d")
    }

    func testAnAgeNeverGoesNegativeWhenAJobStartsInTheFuture() throws {
        let vm = MotherJobListViewModel(focusStore: try makeStore())
        // A start in the future (clock skew) reads as zero, not a negative number.
        XCTAssertEqual(vm.rowModel(for: aged("running", startedAgo: -30), now: now).relativeTimestamp, "0s")
    }

    // MARK: - Line-two fields from a job

    func testARowModelCarriesThePullRequestNumberFailureReasonAndCost() throws {
        let vm = MotherJobListViewModel(focusStore: try makeStore())
        var j = aged("failed", startedAgo: 600, finishedAgo: 60)
        j.crew.prUrl = "https://github.com/Carefeed/nostromo/pull/907"
        j.failureReason = "gate 2 failed"
        j.costUsd = 2.14159
        let m = vm.rowModel(for: j, now: now)
        XCTAssertEqual(m.prNumber, 907)
        XCTAssertEqual(m.failureReason, "gate 2 failed")
        XCTAssertEqual(m.cost, "$2.14")
    }

    func testARowModelForAPlainJobHasNoLineTwoExtras() throws {
        let vm = MotherJobListViewModel(focusStore: try makeStore())
        let m = vm.rowModel(for: aged("queued"), now: now)
        XCTAssertNil(m.prNumber)
        XCTAssertNil(m.failureReason)
        XCTAssertNil(m.cost)
    }

    func testANegativeNaNOrInfiniteCostShowsNoCost() throws {
        let vm = MotherJobListViewModel(focusStore: try makeStore())
        for bad in [-0.01, -5, Double.nan, Double.infinity, -Double.infinity] {
            var j = aged("succeeded", startedAgo: 600, finishedAgo: 60)
            j.costUsd = bad
            XCTAssertNil(vm.rowModel(for: j, now: now).cost, "cost \(bad)")
        }
        var zero = aged("succeeded", startedAgo: 600, finishedAgo: 60)
        zero.costUsd = 0
        XCTAssertEqual(vm.rowModel(for: zero, now: now).cost, "$0.00")
    }

    // The row's content is never clipped: see CondensedMotherJobRowNaturalHeightTests in NostromoKit,
    // which hosts the real two lines without a forced height.

    func testAPullRequestNumberIsReadFromItsUrl() {
        XCTAssertEqual(MotherJobListViewModel.prNumber(fromURL: "https://github.com/org/repo/pull/907"), 907)
        XCTAssertEqual(MotherJobListViewModel.prNumber(fromURL: "https://github.com/org/repo/pull/12/files"), 12)
        XCTAssertEqual(MotherJobListViewModel.prNumber(fromURL: "https://github.com/org/repo/pull/5?diff=split"), 5)
        XCTAssertNil(MotherJobListViewModel.prNumber(fromURL: nil))
        XCTAssertNil(MotherJobListViewModel.prNumber(fromURL: ""))
        XCTAssertNil(MotherJobListViewModel.prNumber(fromURL: "https://github.com/org/repo/issues/7"))
        XCTAssertNil(MotherJobListViewModel.prNumber(fromURL: "https://github.com/org/repo/pull/"))
        XCTAssertNil(MotherJobListViewModel.prNumber(fromURL: "https://github.com/org/repo/pull/abc"))
    }
}

// MARK: - Mother's status_line on the row

// `MotherJobListViewModel.rowModel(for:)` hands the job's `status_line` to the row. A job that is not finished
// shows that line as its second-line fact in place of the Waiting text (which stays on the row model for the
// detail and the tooltip); an awaiting job's question and a finished job's PR or failure fact stay; a job with
// no line is exactly what it was.
final class MotherRowStatusLineTests: XCTestCase {

    private let held = "held: cost cap since 14:02"
    private let measure: (String) -> CGFloat = { CGFloat($0.count) * 6 }

    private func makeVM() throws -> MotherJobListViewModel {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("mother-row-status-line-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        return MotherJobListViewModel(focusStore: FocusStore(storageURL: dir.appendingPathComponent("focuses.json")))
    }

    private func wait(_ reason: String = "next to start") throws -> MotherLimiter.Waiting {
        try XCTUnwrap(MotherLimiter.decodeWait(
            ["code": "next", "reason": reason, "source": "dispatch", "advisory": false]))
    }

    private func job(state: String, question: String? = nil, failureReason: String? = nil,
                     wait: MotherLimiter.Waiting? = nil, statusLine: String? = nil) -> MotherJob {
        MotherJob(id: "j1", state: state, repo: "nostromo", isolation: "worktree", title: "title-j1",
                  createdAt: Date(timeIntervalSince1970: 1_000), startedAt: nil, finishedAt: nil,
                  planPath: nil, question: question, pausedReason: nil, adherenceStatus: nil, currentTier: nil,
                  failureReason: failureReason, limiterWait: wait, statusLine: statusLine)
    }

    // MARK: Carried to the row

    func testTheRowModelCarriesTheJobsLineForEveryState() throws {
        let vm = try makeVM()
        for state in ["queued", "ready", "running", "awaiting", "succeeded", "failed", "cancelled"] {
            XCTAssertEqual(vm.rowModel(for: job(state: state, statusLine: held)).statusLine, held, state)
        }
    }

    func testAJobWithoutALineHasNoneOnItsRow() throws {
        let vm = try makeVM()
        for state in ["queued", "ready", "running", "awaiting", "succeeded", "failed", "cancelled"] {
            XCTAssertNil(vm.rowModel(for: job(state: state)).statusLine, state)
        }
    }

    // MARK: What the second line shows

    func testALineSupersedesTheWaitingTextButTheWaitTextStaysOnTheRowModel() throws {
        let vm = try makeVM()
        for state in ["ready", "queued"] {
            let withLine = vm.rowModel(for: job(state: state, wait: try wait(), statusLine: held))
            XCTAssertEqual(withLine.waitText, "Waiting: next to start", "\(state): the wait text is still there")
            XCTAssertEqual(MotherRowLineTwo.stateFact(for: withLine), held, "\(state): the line is the fact")

            let without = vm.rowModel(for: job(state: state, wait: try wait()))
            XCTAssertEqual(MotherRowLineTwo.stateFact(for: without), "Waiting: next to start",
                           "\(state): no line, no change")
        }
    }

    func testARunningRowShowsTheLineInsteadOfItsStateWord() throws {
        let vm = try makeVM()
        XCTAssertEqual(MotherRowLineTwo.stateFact(for: vm.rowModel(for: job(state: "running"))), "running")
        XCTAssertEqual(MotherRowLineTwo.stateFact(for: vm.rowModel(for: job(
            state: "running", statusLine: "running: gate swift-ci (attempt 1/2), 14 min"))),
                       "running: gate swift-ci (attempt 1/2), 14 min")
    }

    func testAnAwaitingRowKeepsItsQuestionAndShowsTheLineWhenItHasNone() throws {
        let vm = try makeVM()
        XCTAssertEqual(MotherRowLineTwo.stateFact(for: vm.rowModel(for: job(
            state: "awaiting", question: "Which branch?", statusLine: held))), "Which branch?")
        XCTAssertEqual(MotherRowLineTwo.stateFact(for: vm.rowModel(for: job(
            state: "awaiting", statusLine: held))), held)
        XCTAssertEqual(MotherRowLineTwo.stateFact(for: vm.rowModel(for: job(state: "awaiting"))), "awaiting")
    }

    func testAFinishedRowKeepsItsFailureFactWhateverTheLineSays() throws {
        let vm = try makeVM()
        let failed = vm.rowModel(for: job(state: "failed", failureReason: "tests red", statusLine: "failed"))
        XCTAssertEqual(MotherRowLineTwo.stateFact(for: failed), "failed: tests red")
        XCTAssertEqual(MotherRowLineTwo.stateFact(for: vm.rowModel(for: job(
            state: "cancelled", statusLine: "cancelled: by you"))), "cancelled")
        XCTAssertEqual(MotherRowLineTwo.stateFact(for: vm.rowModel(for: job(
            state: "succeeded", statusLine: "succeeded"))), "succeeded")
    }

    func testTheComposedLineIsOneLineAtEveryWidthAndTheOriginIsUntouched() throws {
        let vm = try makeVM()
        let long = "running: gate swift-ci (attempt 1/2), 14 min"
        let plain = vm.rowModel(for: job(state: "running"))
        let withLine = vm.rowModel(for: job(state: "running", statusLine: long))
        for w in [220, 259, 260, 339, 340, 700] as [CGFloat] {
            let line = MotherRowLineTwo.compose(model: withLine, availableWidth: w, measure: measure)
            XCTAssertFalse(line.stateFact.contains("\n"), "@\(w)")
            XCTAssertFalse(line.stateFact.isEmpty, "@\(w)")
            XCTAssertEqual(line.origin,
                           MotherRowLineTwo.compose(model: plain, availableWidth: w, measure: measure).origin, "@\(w)")
        }
    }

    func testTheSpokenLabelOfARowWithALineContainsIt() throws {
        let vm = try makeVM()
        let label = MotherRowLineTwo.accessibilityLabel(model: vm.rowModel(for: job(
            state: "queued", wait: try wait(), statusLine: held)))
        XCTAssertTrue(label.contains(held), label)
    }
}
