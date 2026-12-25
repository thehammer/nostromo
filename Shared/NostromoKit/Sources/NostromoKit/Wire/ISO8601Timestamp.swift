// NostromoKit — ISO8601Timestamp.swift
//
// The one RFC 3339 timestamp parser the phone and the Kit share. Creating an
// `ISO8601DateFormatter` costs milliseconds (it builds a CFDateFormatter), and a view body that
// parsed a timestamp per row created two of them per call, on the main thread, every redraw. The
// formatters here are built once; a small bounded memo makes a repeat parse a dictionary lookup.

import Foundation

/// Parses and writes RFC 3339 instants (`2026-05-30T09:30:56Z`, with or without a fractional part).
/// The result is `fractional.date(from:) ?? basic.date(from:)`: the two option sets accept disjoint
/// strings (the fractional set requires a fractional part, the basic set forbids one), so the order
/// never changes a result.
public enum ISO8601Timestamp {
    /// The most strings the memo holds. At the bound it is emptied and refilled (no LRU, no timer).
    static let cacheBound = 512

    private static let fractional: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()
    private static let basic: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f
    }()

    private static let memo = Memo(bound: cacheBound)

    /// The instant `text` names, `nil` when it is not an RFC 3339 time. A `nil` is remembered too.
    public static func parse(_ text: String) -> Date? {
        if let remembered = memo.lookup(text) { return remembered }
        let parsed = fractional.date(from: text) ?? basic.date(from: text)
        memo.store(parsed, for: text)
        return parsed
    }

    /// `date` as whole-second UTC, `2026-05-30T09:30:56Z`.
    public static func format(_ date: Date) -> String { basic.string(from: date) }

    // MARK: - Memo

    /// Lookup and store hold the lock; the parse of a miss runs outside it (two threads racing on
    /// one string both parse and store the same answer).
    private final class Memo: @unchecked Sendable {
        private let lock = NSLock()
        private let bound: Int
        /// `Date??`: absent is "never parsed", `.some(nil)` is "parsed, not a timestamp".
        private var entries: [String: Date?] = [:]

        init(bound: Int) { self.bound = bound }

        func lookup(_ text: String) -> Date?? {
            lock.lock()
            defer { lock.unlock() }
            return entries[text]
        }

        func store(_ date: Date?, for text: String) {
            lock.lock()
            defer { lock.unlock() }
            if entries.count >= bound { entries.removeAll(keepingCapacity: true) }
            entries[text] = .some(date)
        }
    }
}
