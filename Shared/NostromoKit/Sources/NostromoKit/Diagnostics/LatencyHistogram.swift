#if !os(tvOS)
// NostromoKit — LatencyHistogram.swift
//
// A fixed, log-spaced millisecond histogram: upper bounds 0, 1, 2, 4, … 4096 and an overflow bin. It gives
// count, percentiles and max without storing samples. A percentile is the upper bound of the bin that holds
// the nearest-rank sample, never above the exact max, so a given set of samples always gives the same answer.

import Foundation

struct LatencyHistogram: Equatable, Sendable {
    /// Upper bounds of the bins `0 ..< bounds.count`; one more bin counts everything above the last.
    static let bounds: [UInt32] = [0] + (0...12).map { UInt32(1) << UInt32($0) }
    private static let overflowIndex = bounds.count

    private(set) var counts = [UInt32](repeating: 0, count: LatencyHistogram.bounds.count + 1)
    private(set) var count: UInt32 = 0
    private(set) var max: UInt32 = 0

    mutating func record(_ ms: UInt32) {
        let i = Self.index(of: ms)
        counts[i] = counts[i] == .max ? .max : counts[i] + 1
        count = count == .max ? .max : count + 1
        if ms > max { max = ms }
    }

    mutating func merge(_ other: LatencyHistogram) {
        for i in counts.indices {
            counts[i] = Self.saturatingSum(counts[i], other.counts[i])
        }
        count = Self.saturatingSum(count, other.count)
        max = Swift.max(max, other.max)
    }

    /// Nearest-rank percentile, `p` in 0...100. Zero when empty.
    func percentile(_ p: Int) -> UInt32 {
        guard count > 0 else { return 0 }
        let rank = Swift.max(1, (UInt64(count) * UInt64(Swift.min(Swift.max(p, 0), 100)) + 99) / 100)
        var seen: UInt64 = 0
        for (i, c) in counts.enumerated() {
            seen += UInt64(c)
            if seen >= rank {
                return i == Self.overflowIndex ? max : Swift.min(Self.bounds[i], max)
            }
        }
        return max
    }

    static func saturatingSum(_ a: UInt32, _ b: UInt32) -> UInt32 {
        let (s, overflow) = a.addingReportingOverflow(b)
        return overflow ? .max : s
    }

    private static func index(of ms: UInt32) -> Int {
        if ms == 0 { return 0 }
        // Smallest bin whose bound is >= ms: ceil(log2(ms)) + 1.
        let i = (UInt32.bitWidth - (ms - 1).leadingZeroBitCount) + 1
        return Swift.min(i, overflowIndex)
    }
}
#endif
