// NostromoKit — SessionSeenStore.swift
//
// What this phone last saw of each session, kept on the phone only.
//
// The phone's copy of the Mac's `FocusSeenStore` rules, keyed by (host, tag) instead of by tag: a
// satellite's tag may equal the primary's. At most `capacity` sessions are kept; the least recently
// SAVED goes first. A dropped entry is a first sight again, and `FocusActivityModel` baselines a
// first sight silently, so dropping never raises a marker. Nothing here reads a clock or leaves
// the device.

import Foundation

/// One session on one Mac. `host` is `HostEntry.id`: "" for the primary, the satellite's name
/// otherwise. Never a display label ("This Mac").
public struct SessionKey: Hashable, Codable, Sendable {
    public let host: String
    public let tag: String

    public init(host: String, tag: String) {
        self.host = host
        self.tag = tag
    }
}

public final class SessionSeenStore {
    public static let defaultsKey = "nostromo.sessionSeen"
    public static let capacity = 200

    private struct Entry: Codable {
        var host: String
        var tag: String
        var epoch: String
        var turns: UInt64
        var messages: UInt64
        var problems: UInt64
        var order: UInt64
    }

    private struct Stored: Codable {
        var next: UInt64
        var entries: [Entry]
    }

    private let defaults: UserDefaults
    private var entries: [SessionKey: Entry] = [:]
    private var next: UInt64 = 0

    public init(defaults: UserDefaults) {
        self.defaults = defaults
        load()
    }

    public var keys: Set<SessionKey> { Set(entries.keys) }

    /// What was last saved for `key`. A read is not a use: it does not protect the entry from trimming.
    public func marks(for key: SessionKey) -> FocusSeenMarks? {
        guard let e = entries[key] else { return nil }
        return FocusSeenMarks(epoch: e.epoch, turns: e.turns, messages: e.messages, problems: e.problems)
    }

    /// Saves `marks` for `key`, makes it the most recently used, trims past `capacity`, persists.
    public func save(_ marks: FocusSeenMarks, for key: SessionKey) {
        entries[key] = Entry(host: key.host, tag: key.tag, epoch: marks.epoch, turns: marks.turns,
                             messages: marks.messages, problems: marks.problems, order: next)
        next += 1
        trim()
        persist()
    }

    public func forget(_ key: SessionKey) {
        guard entries.removeValue(forKey: key) != nil else { return }
        persist()
    }

    /// Drops every entry of `host` whose tag is not in `tags`; other hosts are untouched.
    public func prune(host: String, keeping tags: Set<String>) {
        let gone = entries.keys.filter { $0.host == host && !tags.contains($0.tag) }
        guard !gone.isEmpty else { return }
        for key in gone { entries.removeValue(forKey: key) }
        persist()
    }

    public func removeAll() {
        entries = [:]
        next = 0
        defaults.removeObject(forKey: Self.defaultsKey)
    }

    // MARK: - Private

    private func trim() {
        let excess = entries.count - Self.capacity
        guard excess > 0 else { return }
        for (key, _) in entries.sorted(by: { $0.value.order < $1.value.order }).prefix(excess) {
            entries.removeValue(forKey: key)
        }
    }

    private func persist() {
        let stored = Stored(next: next, entries: Array(entries.values))
        if let data = try? JSONEncoder().encode(stored) {
            defaults.set(data, forKey: Self.defaultsKey)
        }
    }

    /// Unreadable or malformed data loads as empty; an entry with a field missing is skipped.
    private func load() {
        guard let data = defaults.data(forKey: Self.defaultsKey),
              let root = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let list = root["entries"] as? [Any] else { return }
        let decoder = JSONDecoder()
        var loaded: [SessionKey: Entry] = [:]
        for item in list {
            guard let raw = try? JSONSerialization.data(withJSONObject: item),
                  let e = try? decoder.decode(Entry.self, from: raw) else { continue }
            loaded[SessionKey(host: e.host, tag: e.tag)] = e
        }
        entries = loaded
        let highest = loaded.values.map(\.order).max().map { $0 + 1 } ?? 0
        let stored = (root["next"] as? NSNumber)?.uint64Value ?? 0
        next = max(stored, highest)
        trim()
    }
}
