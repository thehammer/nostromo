#if !os(tvOS)
// NostromoKit — DiagRecorder.swift
//
// The one thread-safe sink for performance numbers. Its API takes numbers and enums only: there is no
// `String` parameter, so no text can get in. While `isEnabled` is false every `record*` call returns at
// once. The window is 300 one-second buckets; a snapshot folds it into 60 five-second buckets plus totals.

import Foundation

public final class DiagRecorder: @unchecked Sendable {
    /// The app's one recorder (the iPhone's `DiagProbe.recorder`), so Kit stores can count into it too.
    /// Off until the operator turns measuring on.
    public static let shared = DiagRecorder()

    private let clock: DiagClock
    private let lock = NSLock()

    private var enabled: Bool
    private var buckets: RollingBuckets<DiagBucket>
    private var windowStartMs: UInt64
    private var isForeground = false
    private var foregroundMarkMs: UInt64
    private var thermal = DiagThermal.unknown
    private var lowPower = false
    private var footprintMB: UInt32 = 0
    private var availableMB: UInt32 = 0
    private var metricKit: DiagMetricKitSummary?

    public init(clock: DiagClock = SystemDiagClock(), isEnabled: Bool = false) {
        self.clock = clock
        let now = clock.nowMs
        enabled = isEnabled
        buckets = RollingBuckets(startSecond: now / 1000)
        windowStartMs = now
        foregroundMarkMs = now
    }

    /// Measuring is off until the operator turns it on. Turning it on starts a fresh window.
    public var isEnabled: Bool {
        get { locked { enabled } }
        set {
            locked {
                let now = clock.nowMs
                flushForeground(now)
                if newValue && !enabled { restartWindow(now) }
                enabled = newValue
            }
        }
    }

    // MARK: - Recording

    /// How long the main queue took to run a stamp put on it (the watchdog).
    public func recordMainProbe(delayMs: Int) {
        let ms = Self.clamp(delayMs)
        mutate { $0.recordMainProbe(ms) }
    }

    public func recordKeystroke(updateMs: Int, frameMs: Int) {
        let update = Self.clamp(updateMs), frame = Self.clamp(frameMs)
        mutate { $0.recordKeystroke(update: update, frame: frame) }
    }

    public func recordRender(_ view: DiagView) {
        mutate { $0.recordRender(view) }
    }

    public func setPhoneState(thermal: DiagThermal, lowPower: Bool, footprintMB: Int, availableMB: Int) {
        locked {
            self.thermal = thermal
            self.lowPower = lowPower
            self.footprintMB = Self.clamp(footprintMB)
            self.availableMB = Self.clamp(availableMB)
        }
    }

    /// Foreground time accumulates only while measuring is on.
    public func setForeground(_ isForeground: Bool) {
        locked {
            flushForeground(clock.nowMs)
            self.isForeground = isForeground
        }
    }

    public func setMetricKit(_ summary: DiagMetricKitSummary?) {
        locked { metricKit = summary }
    }

    /// Clears the window and MetricKit's numbers; keeps `isEnabled`, the foreground flag and the phone state.
    public func reset() {
        locked {
            restartWindow(clock.nowMs)
            metricKit = nil
        }
    }

    // MARK: - Snapshot

    public func snapshot(reason: DiagReason, identity: DiagIdentity) -> ClientDiagSnapshot {
        locked {
            let now = clock.nowMs
            flushForeground(now)
            buckets.advance(to: now / 1000)
            let total = buckets.total()
            let foregroundMs = total.foregroundMs
            let folded = buckets.folded(groupSeconds: Int(ClientDiagSnapshot.bucketSeconds))
            return ClientDiagSnapshot(
                schema: ClientDiagSnapshot.schemaVersion,
                reason: reason,
                windowS: UInt32(min(UInt64(RollingBuckets<DiagBucket>.capacity), (now > windowStartMs ? now - windowStartMs : 0) / 1000)),
                bucketS: ClientDiagSnapshot.bucketSeconds,
                app: identity.app,
                os: identity.os,
                device: identity.device,
                state: .init(
                    thermal: thermal, lowPower: lowPower,
                    memoryFootprintMb: footprintMB, memoryAvailableMb: availableMB,
                    foregroundS: UInt32(clamping: (foregroundMs + 500) / 1000)),
                mainThread: .init(
                    probes: total.main.count, hangs100ms: total.hangs100ms, hangs250ms: total.hangs250ms,
                    maxMs: total.main.max, p50Ms: total.main.percentile(50), p95Ms: total.main.percentile(95)),
                composer: .init(
                    keystrokes: total.frame.count,
                    frameP50Ms: total.frame.percentile(50), frameP95Ms: total.frame.percentile(95),
                    frameMaxMs: total.frame.max,
                    updateP95Ms: total.update.percentile(95), updateMaxMs: total.update.max),
                renders: DiagView.allCases.enumerated().compactMap { (i, view) -> ClientDiagSnapshot.RenderRow? in
                    let count = total.renders[i]
                    guard count > 0 else { return nil }
                    return .init(
                        view: view, count: count,
                        peakPerS: total.peakRenders[i],
                        meanPerSX10: Self.meanPerSecondX10(count: count, foregroundMs: foregroundMs))
                },
                series: .init(
                    hangs100ms: folded.map { Self.saturate($0.hangs100ms) },
                    mainMaxMs: folded.map { Self.saturate($0.main.max) },
                    keystrokes: folded.map { Self.saturate($0.frame.count) },
                    keyFrameMaxMs: folded.map { Self.saturate($0.frame.max) },
                    renders: folded.map { Self.saturate($0.renders.reduce(0, LatencyHistogram.saturatingSum)) }),
                metrickit: metricKit)
        }
    }

    // MARK: - Private

    private func locked<T>(_ body: () -> T) -> T {
        lock.lock()
        defer { lock.unlock() }
        return body()
    }

    private func mutate(_ body: (inout DiagBucket) -> Void) {
        locked {
            guard enabled else { return }
            let now = clock.nowMs
            flushForeground(now)
            buckets.advance(to: now / 1000)
            buckets.update(second: now / 1000, body)
        }
    }

    private func restartWindow(_ now: UInt64) {
        buckets = RollingBuckets(startSecond: now / 1000)
        windowStartMs = now
        foregroundMarkMs = now
    }

    /// Credits the time since the last mark to the seconds it fell in, if measuring and in the foreground.
    private func flushForeground(_ now: UInt64) {
        defer { foregroundMarkMs = now }
        guard enabled, isForeground, now > foregroundMarkMs else { return }
        buckets.advance(to: now / 1000)
        var t = max(foregroundMarkMs, (now / 1000 + 1 > 300 ? (now / 1000 - 299) * 1000 : 0))
        while t < now {
            let second = t / 1000
            let end = min(now, (second + 1) * 1000)
            let slice = end - t
            buckets.update(second: second) { $0.foregroundMs += slice }
            t = end
        }
    }

    private static func meanPerSecondX10(count: UInt32, foregroundMs: UInt64) -> UInt32 {
        guard foregroundMs > 0 else { return 0 }
        return UInt32(clamping: (UInt64(count) * 10_000 + foregroundMs / 2) / foregroundMs)
    }

    private static func clamp(_ v: Int) -> UInt32 { UInt32(clamping: max(0, v)) }
    private static func saturate(_ v: UInt32) -> UInt16 { UInt16(clamping: v) }
}

/// One second of measurements.
struct DiagBucket: RollingBucket {
    var main = LatencyHistogram()
    var frame = LatencyHistogram()
    var update = LatencyHistogram()
    var hangs100ms: UInt32 = 0
    var hangs250ms: UInt32 = 0
    /// Per `DiagView.allCases` index.
    var renders = [UInt32](repeating: 0, count: DiagView.allCases.count)
    /// The most renders of one view in one second (for a merged bucket, the largest of its seconds).
    var peakRenders = [UInt32](repeating: 0, count: DiagView.allCases.count)
    var foregroundMs: UInt64 = 0

    static var empty: DiagBucket { DiagBucket() }

    mutating func recordMainProbe(_ ms: UInt32) {
        main.record(ms)
        if ms > 100 { hangs100ms = LatencyHistogram.saturatingSum(hangs100ms, 1) }
        if ms > 250 { hangs250ms = LatencyHistogram.saturatingSum(hangs250ms, 1) }
    }

    mutating func recordKeystroke(update updateMs: UInt32, frame frameMs: UInt32) {
        update.record(updateMs)
        frame.record(frameMs)
    }

    mutating func recordRender(_ view: DiagView) {
        guard let i = DiagView.allCases.firstIndex(of: view) else { return }
        renders[i] = LatencyHistogram.saturatingSum(renders[i], 1)
        peakRenders[i] = max(peakRenders[i], renders[i])
    }

    mutating func merge(_ other: DiagBucket) {
        main.merge(other.main)
        frame.merge(other.frame)
        update.merge(other.update)
        hangs100ms = LatencyHistogram.saturatingSum(hangs100ms, other.hangs100ms)
        hangs250ms = LatencyHistogram.saturatingSum(hangs250ms, other.hangs250ms)
        for i in renders.indices {
            renders[i] = LatencyHistogram.saturatingSum(renders[i], other.renders[i])
            peakRenders[i] = max(peakRenders[i], other.peakRenders[i])
        }
        foregroundMs += other.foregroundMs
    }
}
#endif
