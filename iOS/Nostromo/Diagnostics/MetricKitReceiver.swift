// Nostromo iOS — MetricKitReceiver.swift
//
// MetricKit delivers a day's numbers about once a day. This receiver reads numbers out of the payloads and
// hands them to `MetricKitMapping`, a pure function of primitive values. It never touches a call stack tree
// (`callStackTree`), a bundle id, or any other text.

import Foundation
import NostromoKit
#if canImport(MetricKit)
import MetricKit
#endif

/// One histogram bucket, in milliseconds.
struct MetricKitBucket: Equatable {
    var startMs: Double
    var endMs: Double
    var count: Int
}

/// Everything the summary needs, as plain numbers.
struct MetricKitInputs: Equatable {
    var periodHours: Double?
    var cpuTimeSeconds: Double?
    var launch: [MetricKitBucket] = []
    var resume: [MetricKitBucket] = []
    var hangTime: [MetricKitBucket] = []
    var scrollHitchMsPerS: Double?
    /// `MXHangDiagnostic.hangDuration` of each hang, in ms (durations only).
    var hangDurationsMs: [Double] = []
}

enum MetricKitMapping {
    /// Hang numbers come from the diagnostics when any arrived, else from the payload's hang-time histogram.
    static func summary(_ i: MetricKitInputs) -> DiagMetricKitSummary {
        var s = DiagMetricKitSummary(
            periodH: whole(i.periodHours),
            cpuTimeS: whole(i.cpuTimeSeconds),
            launchP50Ms: medianBucketEnd(i.launch),
            resumeP50Ms: medianBucketEnd(i.resume),
            scrollHitchMsPerS: whole(i.scrollHitchMsPerS))
        if !i.hangDurationsMs.isEmpty {
            s.hangCount = UInt32(clamping: i.hangDurationsMs.count)
            s.hangMaxMs = whole(i.hangDurationsMs.max())
            s.hangTotalMs = whole(i.hangDurationsMs.reduce(0, +))
        } else if i.hangTime.contains(where: { $0.count > 0 }) {
            s.hangCount = UInt32(clamping: i.hangTime.reduce(0) { $0 + max(0, $1.count) })
            s.hangMaxMs = whole(i.hangTime.filter { $0.count > 0 }.map(\.endMs).max())
        }
        return s
    }

    /// The top of the bucket that holds the middle sample; nil for an empty histogram.
    static func medianBucketEnd(_ buckets: [MetricKitBucket]) -> UInt32? {
        let total = buckets.reduce(0) { $0 + max(0, $1.count) }
        guard total > 0 else { return nil }
        var seen = 0
        for b in buckets.sorted(by: { $0.startMs < $1.startMs }) where b.count > 0 {
            seen += b.count
            if seen * 2 >= total { return whole(b.endMs) }
        }
        return nil
    }

    private static func whole(_ v: Double?) -> UInt32? {
        guard let v, v.isFinite else { return nil }
        return UInt32(clamping: Int(max(0, v).rounded()))
    }
}

#if canImport(MetricKit) && !os(tvOS)
final class MetricKitReceiver: NSObject, DiagRunnable, MXMetricManagerSubscriber, @unchecked Sendable {
    private let recorder: DiagRecorder
    private let lock = NSLock()
    private var inputs = MetricKitInputs()
    private var started = false

    init(recorder: DiagRecorder) {
        self.recorder = recorder
    }

    func start() {
        lock.lock(); defer { lock.unlock() }
        guard !started else { return }
        started = true
        MXMetricManager.shared.add(self)
    }

    func stop() {
        lock.lock(); defer { lock.unlock() }
        guard started else { return }
        started = false
        MXMetricManager.shared.remove(self)
    }

    func didReceive(_ payloads: [MXMetricPayload]) {
        guard let p = payloads.last else { return }
        update {
            $0.periodHours = p.timeStampEnd.timeIntervalSince(p.timeStampBegin) / 3600
            $0.cpuTimeSeconds = p.cpuMetrics?.cumulativeCPUTime.converted(to: .seconds).value
            $0.launch = Self.buckets(p.applicationLaunchMetrics?.histogrammedTimeToFirstDraw)
            $0.resume = Self.buckets(p.applicationLaunchMetrics?.histogrammedApplicationResumeTime)
            $0.hangTime = Self.buckets(p.applicationResponsivenessMetrics?.histogrammedApplicationHangTime)
            $0.scrollHitchMsPerS = p.animationMetrics.map { $0.scrollHitchTimeRatio.value * 1000 }
        }
    }

    func didReceive(_ payloads: [MXDiagnosticPayload]) {
        // Durations only: the hang diagnostics' call stacks are never read.
        let durations = payloads.flatMap { $0.hangDiagnostics ?? [] }
            .map { $0.hangDuration.converted(to: .milliseconds).value }
        guard !durations.isEmpty else { return }
        update { $0.hangDurationsMs = durations }
    }

    private func update(_ change: (inout MetricKitInputs) -> Void) {
        lock.lock()
        guard started else { lock.unlock(); return }
        change(&inputs)
        let summary = MetricKitMapping.summary(inputs)
        lock.unlock()
        recorder.setMetricKit(summary)
    }

    private static func buckets(_ histogram: MXHistogram<UnitDuration>?) -> [MetricKitBucket] {
        guard let histogram else { return [] }
        return histogram.bucketEnumerator.compactMap { ($0 as? MXHistogramBucket<UnitDuration>) }.map {
            MetricKitBucket(startMs: $0.bucketStart.converted(to: .milliseconds).value,
                            endMs: $0.bucketEnd.converted(to: .milliseconds).value,
                            count: $0.bucketCount)
        }
    }
}
#endif
