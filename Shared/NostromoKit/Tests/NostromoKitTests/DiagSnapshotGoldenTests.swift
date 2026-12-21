// DiagSnapshotGoldenTests — the snapshot and its frame against `tests/fixtures/client_diag/` (the files the
// Rust daemon decodes in CD1), and the 16 KiB bound.

import XCTest
@testable import NostromoKit

final class DiagSnapshotGoldenTests: XCTestCase {
    private static func fixtureURL(_ file: String, from filePath: String = #filePath) -> URL {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url.appendingPathComponent("tests/fixtures/client_diag", isDirectory: true).appendingPathComponent(file)
    }

    /// Reads a fixture; with `DIAG_WRITE_FIXTURES=1` writes `actual` there first (to regenerate).
    private func fixture(_ file: String, writing actual: Data) throws -> Data {
        let url = Self.fixtureURL(file)
        if ProcessInfo.processInfo.environment["DIAG_WRITE_FIXTURES"] == "1" { try actual.write(to: url) }
        return try Data(contentsOf: url)
    }

    private func assertGolden(_ actual: Data, _ file: String, line: UInt = #line) throws {
        let expected = try fixture(file, writing: actual)
        XCTAssertEqual(String(decoding: actual, as: UTF8.self), String(decoding: expected, as: UTF8.self), line: line)
    }

    static func fullSnapshot() -> ClientDiagSnapshot {
        ClientDiagSnapshot(
            schema: 1, reason: .manual, windowS: 300, bucketS: 5,
            app: diagTestIdentity.app, os: diagTestIdentity.os, device: diagTestIdentity.device,
            state: .init(thermal: .serious, lowPower: true, memoryFootprintMb: 412, memoryAvailableMb: 1830, foregroundS: 287),
            mainThread: .init(probes: 2870, hangs100ms: 14, hangs250ms: 3, maxMs: 612, p50Ms: 8, p95Ms: 128),
            composer: .init(keystrokes: 143, frameP50Ms: 16, frameP95Ms: 64, frameMaxMs: 128, updateP95Ms: 8, updateMaxMs: 32),
            renders: [
                .init(view: .chatContent, count: 1500, peakPerS: 30, meanPerSX10: 52),
                .init(view: .transcriptRows, count: 800, peakPerS: 12, meanPerSX10: 28),
                .init(view: .composer, count: 143, peakPerS: 9, meanPerSX10: 5),
            ],
            series: .init(
                hangs100ms: (0..<60).map { $0 % 5 == 0 ? 1 : 0 },
                mainMaxMs: (0..<60).map { UInt16(($0 * 7) % 130) },
                keystrokes: (0..<60).map { UInt16($0 % 6) },
                keyFrameMaxMs: (0..<60).map { UInt16(($0 * 3) % 70) },
                renders: (0..<60).map { UInt16(20 + $0 % 11) }),
            metrickit: DiagMetricKitSummary(
                periodH: 24, hangCount: 5, hangMaxMs: 2300, hangTotalMs: 6100, cpuTimeS: 840,
                launchP50Ms: 1100, resumeP50Ms: nil, scrollHitchMsPerS: 7))
    }

    /// What a recorder that has seen nothing says.
    private func minimalSnapshot() -> ClientDiagSnapshot {
        DiagRecorder(clock: ManualDiagClock(), isEnabled: true).snapshot(reason: .periodic, identity: diagTestIdentity)
    }

    func testFullSnapshotMatchesFixtureAndRoundTrips() throws {
        let snapshot = Self.fullSnapshot()
        try assertGolden(snapshot.encodedJSON(), "snapshot-v1.json")
        let decoded = try JSONDecoder().decode(ClientDiagSnapshot.self, from: try Data(contentsOf: Self.fixtureURL("snapshot-v1.json")))
        XCTAssertEqual(decoded, snapshot)
    }

    func testMinimalSnapshotMatchesFixtureAndRoundTrips() throws {
        let snapshot = minimalSnapshot()
        try assertGolden(snapshot.encodedJSON(), "snapshot-v1-minimal.json")
        let decoded = try JSONDecoder().decode(ClientDiagSnapshot.self, from: try Data(contentsOf: Self.fixtureURL("snapshot-v1-minimal.json")))
        XCTAssertEqual(decoded, snapshot)
        XCTAssertNil(decoded.metrickit)
        XCTAssertTrue(decoded.renders.isEmpty)
        XCTAssertEqual(decoded.composer.keystrokes, 0)
    }

    func testFrameMatchesFixture() throws {
        let frame = ClientDiagnosticsReport(seq: 7, snapshot: Self.fullSnapshot())
        try assertGolden(frame.encodedJSON(), "client-diagnostics-report.json")
        let object = try JSONSerialization.jsonObject(with: frame.encodedJSON()) as? [String: Any]
        XCTAssertEqual(object?["type"] as? String, "client_diagnostics_report")
    }

    func testScriptedScenarioFillsTheSchema() {
        let clock = ManualDiagClock()
        let r = DiagRecorder(clock: clock, isEnabled: true)
        r.setForeground(true)
        r.setPhoneState(thermal: .fair, lowPower: false, footprintMB: 300, availableMB: 1200)
        r.recordMainProbe(delayMs: 120)
        r.recordKeystroke(updateMs: 2, frameMs: 20)
        r.recordRender(.root_tabs_fallback)
        clock.advance(seconds: 10)
        let s = r.snapshot(reason: .periodic, identity: diagTestIdentity)
        XCTAssertEqual(s.schema, 1)
        XCTAssertEqual(s.bucketS, 5)
        XCTAssertEqual(s.windowS, 10)
        XCTAssertEqual(s.mainThread.hangs100ms, 1)
        XCTAssertEqual(s.renders.map(\.view), [.other])
    }

    func testUnknownViewDecodesAsOther() throws {
        let row = #"{"view":"from_a_newer_app","count":1,"peak_per_s":1,"mean_per_s_x10":10}"#
        let decoded = try JSONDecoder().decode(ClientDiagSnapshot.RenderRow.self, from: Data(row.utf8))
        XCTAssertEqual(decoded.view, .other)
    }

    func testWorstCaseSnapshotFitsSixteenKiB() {
        let max = UInt32.max
        let long = BuildIdentity(commit: String(repeating: "f", count: 40), date: "2026-12-31", dirty: true)
        let identity = DiagIdentity(
            appVersion: "9999.9999.9999.9999", build: "999999.9999.9999", buildIdentity: long,
            osFamily: "ipados", osVersion: "9999.9999.9999.9999", deviceModel: "iPhone999,99")
        let column = [UInt16](repeating: .max, count: 300)
        let worst = ClientDiagSnapshot(
            schema: 1, reason: .periodic, windowS: 300, bucketS: 5,
            app: identity.app, os: identity.os, device: identity.device,
            state: .init(thermal: .critical, lowPower: true, memoryFootprintMb: max, memoryAvailableMb: max, foregroundS: max),
            mainThread: .init(probes: max, hangs100ms: max, hangs250ms: max, maxMs: max, p50Ms: max, p95Ms: max),
            composer: .init(keystrokes: max, frameP50Ms: max, frameP95Ms: max, frameMaxMs: max, updateP95Ms: max, updateMaxMs: max),
            renders: (0..<16).map { _ in .init(view: .transcriptRows, count: max, peakPerS: max, meanPerSX10: max) },
            series: .init(hangs100ms: column, mainMaxMs: column, keystrokes: column, keyFrameMaxMs: column, renders: column),
            metrickit: DiagMetricKitSummary(
                periodH: max, hangCount: max, hangMaxMs: max, hangTotalMs: max, cpuTimeS: max,
                launchP50Ms: max, resumeP50Ms: max, scrollHitchMsPerS: max))
        let bytes = worst.encodedJSON().count
        XCTAssertGreaterThan(bytes, 10_000)  // the case really is large
        XCTAssertLessThanOrEqual(bytes, ClientDiagSnapshot.maxEncodedBytes)
    }
}
