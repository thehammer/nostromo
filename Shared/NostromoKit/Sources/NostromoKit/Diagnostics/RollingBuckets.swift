#if !os(tvOS)
// NostromoKit — RollingBuckets.swift
//
// A ring of 300 one-second buckets keyed by `nowMs / 1000`. When the clock moves on, the seconds it skipped
// are zeroed, so anything older than 300 s is gone. `folded` groups the window into equal N-second buckets,
// oldest first.

import Foundation

protocol RollingBucket {
    static var empty: Self { get }
    mutating func merge(_ other: Self)
}

struct RollingBuckets<B: RollingBucket> {
    static var capacity: Int { 300 }

    private var slots: [B]
    private var headSecond: UInt64

    init(startSecond: UInt64) {
        slots = Array(repeating: B.empty, count: Self.capacity)
        headSecond = startSecond
    }

    /// Moves the head to `second`, zeroing every second it skips. A second in the past does nothing.
    mutating func advance(to second: UInt64) {
        guard second > headSecond else { return }
        let steps = second - headSecond
        if steps >= UInt64(Self.capacity) {
            slots = Array(repeating: B.empty, count: Self.capacity)
        } else {
            for s in (headSecond + 1)...second { slots[Self.slot(s)] = B.empty }
        }
        headSecond = second
    }

    /// Changes the bucket for `second` if it is still inside the window.
    mutating func update(second: UInt64, _ body: (inout B) -> Void) {
        guard second <= headSecond, headSecond - second < UInt64(Self.capacity) else { return }
        body(&slots[Self.slot(second)])
    }

    /// The window, `groupSeconds` at a time (which must divide 300), oldest first, ending with the head second.
    func folded(groupSeconds: Int) -> [B] {
        let groups = Self.capacity / groupSeconds
        let first = Int64(headSecond) - Int64(Self.capacity) + 1
        return (0..<groups).map { g in
            var merged = B.empty
            for k in 0..<groupSeconds {
                let s = first + Int64(g * groupSeconds + k)
                if s >= 0 { merged.merge(slots[Self.slot(UInt64(s))]) }
            }
            return merged
        }
    }

    /// Every bucket in the window merged into one.
    func total() -> B {
        var merged = B.empty
        for s in slots { merged.merge(s) }
        return merged
    }

    private static func slot(_ second: UInt64) -> Int { Int(second % UInt64(capacity)) }
}
#endif
