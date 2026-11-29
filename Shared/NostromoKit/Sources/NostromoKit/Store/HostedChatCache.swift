// NostromoKit — HostedChatCache.swift
//
// The phone's copy of the last few hosted conversations it opened, so a focus opens at once (marked
// "Not current") instead of blank. PRD D5 recommended default, behind `defaultPolicy`: the last 5
// focuses opened, kept at most 24 h since last opened.
//
// Kept apart from `ContentCache` on purpose: that one is an allow-list of queue and registry frames
// and must never grow to hold transcripts. Same file discipline: one JSON file in Application
// Support, written atomically with `complete` file protection on iOS, excluded from backup; writes
// are debounced; `wipe()` deletes the file synchronously and a pending write cannot bring it back.
// The turns are the already chat-safe ones the primary sent, tool input and output text included
// (redacted and capped at the source); they get the same protection, expiry and wipe as the rest.

import Foundation

public final class HostedChatCache: @unchecked Sendable {

    public struct Policy: Equatable {
        public var maxFocuses: Int
        public var maxAge: TimeInterval
        public init(maxFocuses: Int, maxAge: TimeInterval) {
            self.maxFocuses = maxFocuses
            self.maxAge = maxAge
        }
    }

    /// PRD D5 recommended default: last 5 focuses opened, 24 h since last opened. Change only with
    /// an operator decision.
    public static let defaultPolicy = Policy(maxFocuses: 5, maxAge: 24 * 3600)

    /// The most one focus's entry may take on disk (encoded); the oldest turns go first.
    public static let maxEntryBytes = 512 * 1024

    public struct Entry: Codable, Equatable {
        public var host: String
        public var tag: String
        public var turns: [DaemonTurn]
        public var savedAt: Date
        public var lastOpenedAt: Date

        public static func == (a: Entry, b: Entry) -> Bool {
            a.host == b.host && a.tag == b.tag && a.savedAt == b.savedAt && a.lastOpenedAt == b.lastOpenedAt
                && a.turns.count == b.turns.count
        }
    }

    private struct FileContents: Codable { var entries: [Entry] }

    private let url: URL
    private let policy: Policy
    private let now: () -> Date
    private let debounce: TimeInterval
    private let queue = DispatchQueue(label: "com.hammer.nostromo.hostedchatcache")

    // Touched only on `queue`.
    private var entries: [String: Entry] = [:]
    private var loaded = false
    private var pendingWrite: DispatchWorkItem?

    public init(url: URL, policy: Policy = HostedChatCache.defaultPolicy, debounce: TimeInterval = 5,
                now: @escaping () -> Date = Date.init) {
        self.url = url
        self.policy = policy
        self.debounce = debounce
        self.now = now
    }

    /// `Application Support/Nostromo/chat-cache.json`.
    public static func defaultURL() -> URL {
        ContentCache.cacheDirectory().appendingPathComponent("chat-cache.json")
    }

    // MARK: - Read

    /// The saved conversation, or `nil` when there is none or it is older than `maxAge` since it
    /// was last opened (an expired entry is removed from disk before this returns).
    public func load(host: String, tag: String) -> Entry? {
        queue.sync {
            ensureLoaded()
            let key = Self.key(host, tag)
            guard let entry = entries[key] else { return nil }
            if isExpired(entry) {
                entries.removeValue(forKey: key)
                persistRemoval()
                return nil
            }
            return entry
        }
    }

    // MARK: - Write

    /// Notes that the focus was opened just now (it becomes the most recent).
    public func markOpened(host: String, tag: String) {
        queue.async { [self] in
            ensureLoaded()
            guard var entry = entries[Self.key(host, tag)] else { return }
            entry.lastOpenedAt = now()
            entries[Self.key(host, tag)] = entry
            scheduleWrite()
        }
    }

    /// Remembers `turns` as the focus's conversation and schedules a write.
    public func store(host: String, tag: String, turns: [DaemonTurn]) {
        queue.async { [self] in
            ensureLoaded()
            let key = Self.key(host, tag)
            let stamp = now()
            let entry = Entry(host: host, tag: tag, turns: turns, savedAt: stamp,
                              lastOpenedAt: entries[key]?.lastOpenedAt ?? stamp)
            entries[key] = entry
            scheduleWrite()
        }
    }

    /// Deletes the focus's conversation from memory and disk, now (waits for it).
    public func remove(host: String, tag: String) {
        queue.sync {
            ensureLoaded()
            guard entries.removeValue(forKey: Self.key(host, tag)) != nil else { return }
            persistRemoval()
        }
    }

    /// Drops every expired entry and rewrites the file when any went. Called on launch and on
    /// foreground so old transcripts do not sit on disk when no chat is opened.
    public func pruneExpired() {
        queue.sync {
            ensureLoaded()
            dropExpiredPersisting()
        }
    }

    /// Writes now (waits for it). The app calls this when it goes to the background.
    public func flush() {
        queue.sync {
            pendingWrite?.cancel()
            pendingWrite = nil
            write()
        }
    }

    /// Deletes the file, synchronously, and forgets everything held. A pending write is cancelled
    /// and nothing is left to write, so nothing can resurrect the content.
    public func wipe() {
        queue.sync {
            pendingWrite?.cancel()
            pendingWrite = nil
            entries = [:]
            loaded = true
            try? FileManager.default.removeItem(at: url)
        }
    }

    /// How the file is written: atomically, and on iOS with the `complete` data-protection class.
    /// Exposed so the iOS-hosted test can check the iOS build asks for it.
    public static var writeOptions: Data.WritingOptions { ContentCache.writeOptions }

    // MARK: - Private (all on `queue`)

    private func ensureLoaded() {
        guard !loaded else { return }
        loaded = true
        guard let data = try? Data(contentsOf: url),
              let contents = try? Self.decoder.decode(FileContents.self, from: data) else { return }
        entries = Dictionary(contents.entries.map { (Self.key($0.host, $0.tag), $0) }, uniquingKeysWith: { _, last in last })
        dropExpiredPersisting()
    }

    private func dropExpiredPersisting() {
        let before = entries.count
        entries = entries.filter { !isExpired($0.value) }
        if entries.count != before { persistRemoval() }
    }

    private func isExpired(_ entry: Entry) -> Bool {
        now().timeIntervalSince(entry.lastOpenedAt) > policy.maxAge
    }

    /// Past `maxAge` goes; then only the `maxFocuses` most recently opened stay.
    private func prune() {
        entries = entries.filter { !isExpired($0.value) }
        let keep = entries.values.sorted { $0.lastOpenedAt > $1.lastOpenedAt }.prefix(policy.maxFocuses)
        entries = Dictionary(uniqueKeysWithValues: keep.map { (Self.key($0.host, $0.tag), $0) })
    }

    /// The file must not outlive what was removed: rewrite it now.
    private func persistRemoval() {
        pendingWrite?.cancel()
        pendingWrite = nil
        write()
    }

    private func scheduleWrite() {
        guard pendingWrite == nil else { return }
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.pendingWrite = nil
            self.write()
        }
        pendingWrite = item
        queue.asyncAfter(deadline: .now() + debounce, execute: item)
    }

    private func write() {
        prune()
        guard !entries.isEmpty else {
            try? FileManager.default.removeItem(at: url)
            return
        }
        let contents = FileContents(entries: entries.values.map(Self.capped).sorted { Self.key($0.host, $0.tag) < Self.key($1.host, $1.tag) })
        guard let data = try? Self.encoder.encode(contents) else { return }
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try data.write(to: url, options: Self.writeOptions)
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            var target = url
            try? target.setResourceValues(values)
        } catch {
            // A cache that cannot be written is only a missed optimisation.
        }
    }

    /// The entry with the oldest turns dropped until it encodes within `maxEntryBytes`.
    private static func capped(_ source: Entry) -> Entry {
        var entry = source
        while !entry.turns.isEmpty, (try? encoder.encode(entry))?.count ?? 0 > maxEntryBytes {
            entry.turns.removeFirst()
        }
        return entry
    }

    private static func key(_ host: String, _ tag: String) -> String { "\(host)|\(tag)" }

    private static let encoder: JSONEncoder = {
        let e = JSONEncoder()
        e.dateEncodingStrategy = .iso8601
        return e
    }()
    private static let decoder: JSONDecoder = {
        let d = JSONDecoder()
        d.dateDecodingStrategy = .iso8601
        return d
    }()
}
