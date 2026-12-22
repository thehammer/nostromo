// L5: the app target's MetricKit receiver source (the file the no-call-stack check reads).
// MetricKit's numbers become a summary through a pure mapping over primitives (no MetricKit types), and
// the receiver never reads a call stack.

import XCTest
import NostromoKit
@testable import Nostromo

final class MetricKitMappingTests: XCTestCase {
    private func b(_ start: Double, _ end: Double, _ count: Int) -> MetricKitBucket {
        MetricKitBucket(startMs: start, endMs: end, count: count)
    }

    func testLaunchAndResumeUseTheMedianBucketEnd() {
        var i = MetricKitInputs()
        i.launch = [b(0, 100, 1), b(100, 200, 1), b(200, 400, 1)]
        i.resume = [b(0, 50, 3), b(50, 100, 1)]
        let s = MetricKitMapping.summary(i)
        XCTAssertEqual(s.launchP50Ms, 200)
        XCTAssertEqual(s.resumeP50Ms, 50)
    }

    func testMedianIgnoresBucketOrderAndEmptyHistogramsAreNil() {
        XCTAssertEqual(MetricKitMapping.medianBucketEnd([b(200, 400, 1), b(0, 100, 1), b(100, 200, 1)]), 200)
        XCTAssertNil(MetricKitMapping.medianBucketEnd([]))
        XCTAssertNil(MetricKitMapping.medianBucketEnd([b(0, 100, 0)]))
        let s = MetricKitMapping.summary(MetricKitInputs())
        XCTAssertNil(s.launchP50Ms)
        XCTAssertNil(s.hangCount)
        XCTAssertNil(s.periodH)
    }

    func testHangDiagnosticDurationsGiveCountMaxAndTotalAndOverrideTheHistogram() {
        var i = MetricKitInputs()
        i.hangTime = [b(0, 1000, 9)]
        i.hangDurationsMs = [300, 700.4, 1000]
        let s = MetricKitMapping.summary(i)
        XCTAssertEqual(s.hangCount, 3)
        XCTAssertEqual(s.hangMaxMs, 1000)
        XCTAssertEqual(s.hangTotalMs, 2000)
    }

    func testHangHistogramAloneGivesCountAndMaxButNoTotal() {
        var i = MetricKitInputs()
        i.hangTime = [b(100, 250, 2), b(250, 500, 1), b(500, 1000, 0)]
        let s = MetricKitMapping.summary(i)
        XCTAssertEqual(s.hangCount, 3)
        XCTAssertEqual(s.hangMaxMs, 500)
        XCTAssertNil(s.hangTotalMs)
    }

    func testScrollHitchCpuAndPeriodAreRoundedToWholeNumbers() {
        var i = MetricKitInputs()
        i.scrollHitchMsPerS = 4.6
        i.cpuTimeSeconds = 120.4
        i.periodHours = 23.5
        let s = MetricKitMapping.summary(i)
        XCTAssertEqual(s.scrollHitchMsPerS, 5)
        XCTAssertEqual(s.cpuTimeS, 120)
        XCTAssertEqual(s.periodH, 24)
    }

    func testNaNInfiniteAndNegativeInputsNeverCrash() {
        var i = MetricKitInputs()
        i.periodHours = .nan
        i.cpuTimeSeconds = .infinity
        i.scrollHitchMsPerS = -3
        i.launch = [b(.nan, .nan, 1)]
        i.hangDurationsMs = [.nan, -5]
        let s = MetricKitMapping.summary(i)
        XCTAssertNil(s.periodH)
        XCTAssertNil(s.cpuTimeS)
        XCTAssertEqual(s.scrollHitchMsPerS, 0)
        XCTAssertNil(s.launchP50Ms)
        XCTAssertEqual(s.hangCount, 2)
    }

    func testReceiverNeverReadsCallStacks() throws {
        let root = #filePath.replacingOccurrences(of: "iOS/NostromoTests/MetricKitMappingTests.swift", with: "")
        let source = try String(contentsOfFile: root + "iOS/Nostromo/Diagnostics/MetricKitReceiver.swift", encoding: .utf8)
        let code = source.split(separator: "\n", omittingEmptySubsequences: false)
            .filter { !$0.trimmingCharacters(in: .whitespaces).hasPrefix("//") }
            .joined(separator: "\n")
        XCTAssertTrue(code.contains("MXMetricManager"), "the check read the real source")
        XCTAssertFalse(code.contains("callStackTree"))
        XCTAssertFalse(code.contains("MXCallStack"))
    }
}
