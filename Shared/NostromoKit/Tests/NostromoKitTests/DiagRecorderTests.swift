// DiagRecorderTests — the aggregators, against a manual clock (nothing here reads the real time).

import XCTest
@testable import NostromoKit

final class ManualDiagClock: DiagClock, @unchecked Sendable {
    private let lock = NSLock()
    private var ms: UInt64
    init(_ start: UInt64 = 1_000_000) { ms = start }
    var nowMs: UInt64 { lock.lock(); defer { lock.unlock() }; return ms }
    func advance(seconds: UInt64) { advance(ms: seconds * 1000) }
    func rewind(ms delta: UInt64) { lock.lock(); ms -= delta; lock.unlock() }
    func advance(ms delta: UInt64) { lock.lock(); ms += delta; lock.unlock() }
}

let diagTestIdentity = DiagIdentity(
    appVersion: "1.4", build: "212",
    buildIdentity: BuildIdentity(commit: "81f40b076db1", date: "2026-12-10", dirty: false),
    osFamily: "ios", osVersion: "18.2", deviceModel: "iPhone17,2")

final class DiagRecorderTests: XCTestCase {
    private var clock: ManualDiagClock!
    private var recorder: DiagRecorder!

    override func setUp() {
        clock = ManualDiagClock()
        recorder = DiagRecorder(clock: clock, isEnabled: true)
    }

    private func snap() -> ClientDiagSnapshot { recorder.snapshot(reason: .manual, identity: diagTestIdentity) }

    func testAClockThatStepsBackDoesNotTrapAndReadsAsAnEmptyWindow() {
        clock.advance(seconds: 10)
        recorder.recordMainProbe(delayMs: 5)
        clock.rewind(ms: 60_000)
        let s = snap()
        XCTAssertEqual(s.windowS, 0)
        XCTAssertEqual(s.mainThread.probes, 1)
    }

    func testMainProbeCountsHangsAndPercentiles() {
        for ms in [50, 120, 300, 90] { recorder.recordMainProbe(delayMs: ms) }
        let m = snap().mainThread
        XCTAssertEqual(m.probes, 4)
        XCTAssertEqual(m.hangs100ms, 2)
        XCTAssertEqual(m.hangs250ms, 1)
        XCTAssertEqual(m.maxMs, 300)
        XCTAssertEqual(m.p50Ms, 128)  // second of four samples, in the 65...128 bin
        XCTAssertEqual(m.p95Ms, 300)  // the 257...512 bin, capped at the exact max
    }

    func testKeystrokePercentiles() {
        let frames = [10, 20, 30, 40, 100], updates = [1, 2, 3, 4, 50]
        for (f, u) in zip(frames, updates) { recorder.recordKeystroke(updateMs: u, frameMs: f) }
        let c = snap().composer
        XCTAssertEqual(c.keystrokes, 5)
        XCTAssertEqual(c.frameP50Ms, 32)
        XCTAssertEqual(c.frameP95Ms, 100)
        XCTAssertEqual(c.frameMaxMs, 100)
        XCTAssertEqual(c.updateP95Ms, 50)
        XCTAssertEqual(c.updateMaxMs, 50)
    }

    func testRendersPeakAndMeanOverForegroundSeconds() {
        recorder.setForeground(true)
        for _ in 0..<30 { recorder.recordRender(.chatContent) }
        for _ in 0..<10 {
            clock.advance(seconds: 1)
            recorder.recordRender(.chatContent)
            recorder.recordRender(.chatContent)
        }
        let s = snap()
        XCTAssertEqual(s.renders.count, 1)
        XCTAssertEqual(s.renders[0], .init(view: .chatContent, count: 50, peakPerS: 30, meanPerSX10: 50))
        XCTAssertEqual(s.state.foregroundS, 10)
    }

    func testWindowDropsEventsOlderThan300Seconds() {
        recorder.recordMainProbe(delayMs: 200)
        clock.advance(seconds: 299)
        XCTAssertEqual(snap().mainThread.probes, 1)
        clock.advance(seconds: 1)
        XCTAssertEqual(snap().mainThread.probes, 0)
    }

    func testLongIdleZeroesEverything() {
        recorder.setForeground(true)
        recorder.recordMainProbe(delayMs: 500)
        recorder.recordKeystroke(updateMs: 5, frameMs: 40)
        recorder.recordRender(.composer)
        clock.advance(seconds: 400)
        let s = snap()
        XCTAssertEqual(s.mainThread.probes, 0)
        XCTAssertEqual(s.composer.keystrokes, 0)
        XCTAssertEqual(s.renders, [])
        XCTAssertEqual(s.windowS, 300)
        XCTAssertEqual(s.state.foregroundS, 299)  // idle foreground time counts, capped at the window (the head second has not run yet)
        XCTAssertEqual(s.series.mainMaxMs, [UInt16](repeating: 0, count: 60))
    }

    func testSeriesIsSixtyEqualBucketsOldestFirst() {
        recorder.recordKeystroke(updateMs: 1, frameMs: 33)
        clock.advance(seconds: 5)
        recorder.recordKeystroke(updateMs: 1, frameMs: 44)
        let series = snap().series
        for column in [series.hangs100ms, series.mainMaxMs, series.keystrokes, series.keyFrameMaxMs, series.renders] {
            XCTAssertEqual(column.count, 60)
        }
        XCTAssertEqual(series.keystrokes[59], 1)
        XCTAssertEqual(series.keyFrameMaxMs[59], 44)
        XCTAssertEqual(series.keystrokes[58], 1)
        XCTAssertEqual(series.keyFrameMaxMs[58], 33)
        XCTAssertEqual(series.keystrokes.reduce(0, { $0 + Int($1) }), 2)
    }

    func testDisabledRecorderRecordsNothing() {
        let off = DiagRecorder(clock: clock, isEnabled: false)
        let empty = off.snapshot(reason: .manual, identity: diagTestIdentity)
        off.setForeground(true)
        off.recordMainProbe(delayMs: 900)
        off.recordKeystroke(updateMs: 9, frameMs: 90)
        off.recordRender(.chatContent)
        clock.advance(seconds: 20)
        var after = off.snapshot(reason: .manual, identity: diagTestIdentity)
        XCTAssertFalse(off.isEnabled)
        after.windowS = empty.windowS  // the window length is the clock's, not a measurement
        XCTAssertEqual(after, empty)
    }

    func testOnlyForegroundSecondsCount() {
        recorder.setForeground(true)
        clock.advance(seconds: 10)
        recorder.setForeground(false)
        for _ in 0..<20 { recorder.recordRender(.chatContent) }  // in the background: counted, but not in the divisor
        clock.advance(seconds: 20)
        recorder.setForeground(true)
        clock.advance(seconds: 5)
        let s = snap()
        XCTAssertEqual(s.state.foregroundS, 15)
        XCTAssertEqual(s.renders[0].meanPerSX10, 13)  // 20 renders / 15 s = 1.33 per second, times ten, rounded
    }

    func testTurningMeasuringOnStartsAFreshWindow() {
        let r = DiagRecorder(clock: clock, isEnabled: false)
        r.setForeground(true)
        clock.advance(seconds: 100)
        r.isEnabled = true
        clock.advance(seconds: 7)
        let s = r.snapshot(reason: .periodic, identity: diagTestIdentity)
        XCTAssertEqual(s.windowS, 7)
        XCTAssertEqual(s.state.foregroundS, 7)
    }

    func testResetClearsWindowAndMetricKitButKeepsEnabled() {
        recorder.recordMainProbe(delayMs: 300)
        recorder.setMetricKit(DiagMetricKitSummary(hangCount: 2))
        recorder.reset()
        let s = snap()
        XCTAssertEqual(s.mainThread.probes, 0)
        XCTAssertNil(s.metrickit)
        XCTAssertTrue(recorder.isEnabled)
    }

    func testPhoneStateAndNegativeInputs() {
        recorder.setPhoneState(thermal: .serious, lowPower: true, footprintMB: 400, availableMB: -5)
        recorder.recordMainProbe(delayMs: -10)
        let s = snap()
        XCTAssertEqual(s.state.thermal, .serious)
        XCTAssertTrue(s.state.lowPower)
        XCTAssertEqual(s.state.memoryFootprintMb, 400)
        XCTAssertEqual(s.state.memoryAvailableMb, 0)
        XCTAssertEqual(s.mainThread.maxMs, 0)
    }

    func testHistogramBinsAreDeterministic() {
        var h = LatencyHistogram()
        for v: UInt32 in [0, 1, 2, 3, 4, 5, 4096, 4097, 1_000_000] { h.record(v) }
        XCTAssertEqual(h.count, 9)
        XCTAssertEqual(h.max, 1_000_000)
        XCTAssertEqual(h.percentile(100), 1_000_000)  // overflow bin reports the exact max
        XCTAssertEqual(h.percentile(0), 0)
        XCTAssertEqual(LatencyHistogram().percentile(95), 0)
    }
}
