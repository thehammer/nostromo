import XCTest

// RunMarker.swift is compiled into this target directly. Only temp directories are touched. The signal handler is
// never installed and no real signal is raised: `record(signal:)` is called directly, which is the handler's body.

final class RunMarkerTests: XCTestCase {

    private let realBundleID = "com.hammer.nostromo"
    private let qaBundleID = "com.hammer.nostromo.qa"

    private var dir: URL!
    private var started: [RunMarker] = []

    private let t1 = Date(timeIntervalSince1970: 1_700_000_000)
    private let t2 = Date(timeIntervalSince1970: 1_700_100_000)
    private let t3 = Date(timeIntervalSince1970: 1_700_200_000)

    override func setUpWithError() throws {
        try super.setUpWithError()
        dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("RunMarkerTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws {
        for marker in started { marker.end() }   // closes the global slot descriptor
        started = []
        try? FileManager.default.removeItem(at: dir)
        dir = nil
        try super.tearDownWithError()
    }

    private func marker(_ bundleID: String? = nil) -> RunMarker {
        let m = RunMarker(directory: dir, bundleID: bundleID ?? realBundleID)
        started.append(m)
        return m
    }

    private func files() -> [String] {
        ((try? FileManager.default.contentsOfDirectory(atPath: dir.path)) ?? []).sorted()
    }

    private func iso(_ date: Date) -> String {
        let f = ISO8601DateFormatter()
        f.timeZone = TimeZone(identifier: "UTC")
        return f.string(from: date)
    }

    // MARK: - Lifecycle

    func testFirstLaunchReportsNoPreviousRun() {
        XCTAssertNil(marker().begin(now: t1, pid: 111, version: "1.0 (1)"))
    }

    func testACleanRunLeavesNothingBehindAndTheNextLaunchReportsNothing() {
        let first = marker()
        _ = first.begin(now: t1, pid: 111, version: "1.0 (1)")
        first.end()
        XCTAssertEqual(files(), [])
        XCTAssertNil(marker().begin(now: t2, pid: 222, version: "2.0 (2)"))
    }

    func testEndingTwiceIsHarmless() {
        let m = marker()
        _ = m.begin(now: t1, pid: 111, version: "1.0 (1)")
        m.end()
        m.end()
        XCTAssertEqual(files(), [])
    }

    func testAnUnfinishedRunIsReportedWithItsOwnStartTimeVersionAndPid() {
        _ = marker().begin(now: t1, pid: 111, version: "1.0 (1)")
        let previous = marker().begin(now: t2, pid: 222, version: "2.0 (2)")
        XCTAssertEqual(previous, PreviousRun(startedAt: t1, pid: 111, version: "1.0 (1)", signal: nil))

        let third = marker().begin(now: t3, pid: 333, version: "3.0 (3)")
        XCTAssertEqual(third?.startedAt, t2, "the third launch reports the second run, not the first")
        XCTAssertEqual(third?.pid, 222)
        XCTAssertEqual(third?.version, "2.0 (2)")
    }

    // MARK: - Signal slot

    func testARecordedTerminationSignalIsReportedOnTheNextLaunch() {
        for sig in [SIGTERM, SIGHUP, SIGINT, SIGQUIT] {
            _ = marker().begin(now: t1, pid: 111, version: "1.0 (1)")
            RunMarker.record(signal: sig)
            XCTAssertEqual(marker().begin(now: t2, pid: 222, version: "2.0 (2)")?.signal, sig, "signal \(sig)")
            marker().end()
        }
    }

    func testNoRecordedSignalMeansNilSignal() {
        _ = marker().begin(now: t1, pid: 111, version: "1.0 (1)")
        XCTAssertNil(marker().begin(now: t2, pid: 222, version: "2.0 (2)")?.signal)
    }

    func testASignalFromAnEarlierRunIsNotCarriedForwardPastAnUnrecordedRun() {
        _ = marker().begin(now: t1, pid: 111, version: "1.0 (1)")
        RunMarker.record(signal: SIGTERM)
        XCTAssertEqual(marker().begin(now: t2, pid: 222, version: "2.0 (2)")?.signal, SIGTERM)
        // Run 2 dies without recording anything.
        let third = marker().begin(now: t3, pid: 333, version: "3.0 (3)")
        XCTAssertNotNil(third)
        XCTAssertNil(third?.signal, "the slot is truncated at begin, so run 1's signal is gone")
    }

    func testASignalRecordedInARunThatEndedCleanlyIsNotReported() {
        _ = marker().begin(now: t1, pid: 111, version: "1.0 (1)")
        let second = marker()
        _ = second.begin(now: t2, pid: 222, version: "2.0 (2)")
        RunMarker.record(signal: SIGINT)
        second.end()
        XCTAssertNil(marker().begin(now: t3, pid: 333, version: "3.0 (3)"))
    }

    // MARK: - Corrupt marker

    func testACorruptMarkerIsReportedWithUnknownDetailsAndReplaced() throws {
        let file = dir.appendingPathComponent("run-marker.\(realBundleID).json")
        try Data([0x00, 0xFF, 0x7B, 0x22, 0xDE, 0xAD]).write(to: file)

        let previous = marker().begin(now: t1, pid: 111, version: "1.0 (1)")
        XCTAssertEqual(previous, PreviousRun(startedAt: nil, pid: nil, version: nil, signal: nil))

        let next = marker().begin(now: t2, pid: 222, version: "2.0 (2)")
        XCTAssertEqual(next?.pid, 111, "the corrupt marker was replaced with this run's real one")
        XCTAssertEqual(next?.version, "1.0 (1)")
        XCTAssertEqual(next?.startedAt, t1)
    }

    // MARK: - Bundle isolation

    func testTheQAAndRealAppsDoNotSeeEachOthersUnfinishedRuns() {
        _ = marker(qaBundleID).begin(now: t1, pid: 111, version: "1.0 (1)")
        XCTAssertNil(marker(realBundleID).begin(now: t2, pid: 222, version: "2.0 (2)"),
                     "the real app must not report the QA clone's unfinished run")
        XCTAssertNil(marker(qaBundleID).begin(now: t3, pid: 333, version: "3.0 (3)")?.signal)
    }

    func testEndingOneBundleLeavesTheOthersMarker() {
        let qa = marker(qaBundleID)
        let real = marker(realBundleID)
        _ = qa.begin(now: t1, pid: 111, version: "1.0 (1)")
        _ = real.begin(now: t2, pid: 222, version: "2.0 (2)")
        qa.end()
        XCTAssertFalse(files().contains { $0.contains(".qa.") }, "the QA clone's files are gone")
        XCTAssertFalse(files().isEmpty, "the real app's files remain")
        let previous = marker(realBundleID).begin(now: t3, pid: 333, version: "3.0 (3)")
        XCTAssertEqual(previous?.pid, 222)
    }

    // MARK: - Log line

    func testTheLogLineNamesTimeVersionPidAndSignal() {
        let line = RunMarker.logLine(for: PreviousRun(startedAt: t1, pid: 4242, version: "1.2 (34)", signal: SIGTERM))
        XCTAssertEqual(line, "previous run did not exit cleanly (started \(iso(t1)), version 1.2 (34), pid 4242, signal SIGTERM)")
    }

    func testTheLogLineNamesEachRecordedSignal() {
        for (sig, name) in [(SIGHUP, "SIGHUP"), (SIGINT, "SIGINT"), (SIGQUIT, "SIGQUIT")] {
            XCTAssertTrue(RunMarker.logLine(for: PreviousRun(startedAt: t1, pid: 1, version: "1.0", signal: sig))
                .hasSuffix("signal \(name))"))
        }
    }

    func testTheLogLineSaysNoSignalWasRecorded() {
        let line = RunMarker.logLine(for: PreviousRun(startedAt: t1, pid: 4242, version: "1.2 (34)", signal: nil))
        XCTAssertEqual(line, "previous run did not exit cleanly (started \(iso(t1)), version 1.2 (34), pid 4242, signal none recorded)")
    }

    func testTheLogLineForAnUnreadableMarkerSaysEverythingIsUnknown() {
        let line = RunMarker.logLine(for: PreviousRun(startedAt: nil, pid: nil, version: nil, signal: nil))
        XCTAssertEqual(line, "previous run did not exit cleanly (started unknown, version unknown, pid unknown, signal none recorded)")
    }

    func testATamperedOrOversizedVersionIsReportedAsUnknown() {
        for version in ["/Users/someone/Library/App.app", "1.0/../../etc", "1.0\n2.0", String(repeating: "9", count: 500), ""] {
            let line = RunMarker.logLine(for: PreviousRun(startedAt: t1, pid: 1, version: version, signal: nil))
            XCTAssertTrue(line.contains("version unknown,"), "version \(version.prefix(30)) leaked into: \(line.prefix(120))")
        }
    }

    func testTheLogLineNeverCarriesAPathOrAnIdentity() {
        let versions: [String?] = [nil, "1.2 (34)", "/Users/someone/Library/App.app", "1.0 \(dir.path)",
                                   Bundle.main.bundlePath, NSHomeDirectory(), String(repeating: "x", count: 500)]
        let forbidden: [String] = ["/", NostromoHome.userHome.path, NSUserName(), NSHomeDirectory(),
                                   Bundle.main.bundlePath, dir.path, dir.lastPathComponent]
        for version in versions {
            for signal in [nil, SIGTERM] as [Int32?] {
                let line = RunMarker.logLine(for: PreviousRun(startedAt: t1, pid: 99, version: version, signal: signal))
                for bad in forbidden where !bad.isEmpty {
                    XCTAssertFalse(line.contains(bad), "log line contains \(bad.prefix(20)): \(line.prefix(120))")
                }
            }
        }
    }

    // MARK: - Source guard

    func testTheRunMarkerLineIsLoggedOnlyByTheAppDelegateAndRunMarkerNeverLogsItself() throws {
        let app = try Self.repoSource("macOS/Nostromo/AppDelegate.swift")
        let call = "appLog.error(\"\\(RunMarker.logLine(for: previous), privacy: .public)\")"
        XCTAssertEqual(app.components(separatedBy: call).count - 1, 1, "the run-marker line is logged exactly once, as a public closed value")
        XCTAssertEqual(app.components(separatedBy: "RunMarker.logLine").count - 1, 1,
                       "the run-marker line is not logged anywhere else")

        let marker = try Self.repoSource("macOS/Nostromo/Data/RunMarker.swift")
        for needle in ["privacy: .public", "Logger", "os_log", "NSLog", "print(", "debugPrint(", "appLog", "import os"] {
            XCTAssertFalse(marker.contains(needle), "RunMarker.swift must not log by itself (found \(needle))")
        }
    }

    private static func repoSource(_ relativePath: String, file: StaticString = #filePath) throws -> String {
        var root = URL(fileURLWithPath: "\(file)")
        for _ in 0..<3 { root.deleteLastPathComponent() }   // NostromoTests, macOS, repo root
        let text = try String(contentsOf: root.appendingPathComponent(relativePath), encoding: .utf8)
        return text.split(separator: "\n", omittingEmptySubsequences: false)
            .filter { !$0.trimmingCharacters(in: .whitespaces).hasPrefix("//") }
            .joined(separator: "\n")
    }
}
