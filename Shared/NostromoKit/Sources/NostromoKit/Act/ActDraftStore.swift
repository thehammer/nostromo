// NostromoKit — ActDraftStore.swift
//
// Unsent text, kept per `(host, tag)` so a message that did not go (or an app that was closed
// before it did) is not lost. Only unsent text: a message is removed the moment it is sent, a
// draft after 24 hours, and `wipe()` (revoke, un-pair) removes the file. The file is written
// atomically with the `complete` data-protection class (unreadable while the phone is locked) and
// excluded from backup, as the content cache is.
//
// The text of a message that went never lands here; nothing about a send does, only the draft.
//
// Typing changes the draft on every keystroke: the entries live in memory and the file is written
// `writeDelay` after the last change (or at once by `flush()`, which the app calls when it goes to
// the background), so the main thread does not rewrite the file for each character.

import Foundation

public final class ActDraftStore {
    /// How long an unsent draft is kept.
    public static let maxAge: TimeInterval = 24 * 60 * 60

    private struct Entry: Codable {
        let host: String
        let tag: String
        var text: String
        var savedAt: Date
    }

    private struct Contents: Codable {
        var entries: [Entry]
    }

    private let url: URL
    private let now: () -> Date
    private let lock = NSLock()
    /// How long after a change the file is written.
    public static let writeDelay: TimeInterval = 0.5
    /// What is held, nil until the file is first read. The truth between writes.
    private var entries: [Entry]?
    private var dirty = false
    private var writeScheduled = false

    /// `url`: the file (the app puts it in Application Support, as it does the content cache).
    public init(url: URL, now: @escaping () -> Date = Date.init) {
        self.url = url
        self.now = now
    }

    /// How the file is written: atomically, and on iOS with the `complete` data-protection class
    /// (the file is unreadable while the phone is locked). Exposed so a test can pin it.
    public static var writeOptions: Data.WritingOptions { ContentCache.writeOptions }

    /// The draft for `(host, tag)`, nil when there is none or it is older than 24 hours.
    public func load(host: String, tag: String) -> String? {
        lock.lock(); defer { lock.unlock() }
        let kept = prunedEntries()
        return kept.first { $0.host == host && $0.tag == tag }?.text
    }

    /// Keeps `text` as the draft; blank text removes it.
    public func save(host: String, tag: String, text: String) {
        lock.lock(); defer { lock.unlock() }
        var kept = prunedEntries().filter { !($0.host == host && $0.tag == tag) }
        if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            kept.append(Entry(host: host, tag: tag, text: text, savedAt: now()))
        }
        entries = kept
        dirty = true
        scheduleWrite()
    }

    /// Writes what is held now (a change not yet on disk).
    public func flush() {
        lock.lock(); defer { lock.unlock() }
        writeIfDirty()
    }

    public func remove(host: String, tag: String) {
        save(host: host, tag: tag, text: "")
    }

    /// Removes every draft and the file.
    public func wipe() {
        lock.lock(); defer { lock.unlock() }
        entries = []
        dirty = false
        try? FileManager.default.removeItem(at: url)
    }

    // MARK: - Private

    private func prunedEntries() -> [Entry] {
        if entries == nil {
            if let data = try? Data(contentsOf: url),
               let contents = try? JSONDecoder().decode(Contents.self, from: data) {
                entries = contents.entries
            } else {
                entries = []
            }
        }
        let cutoff = now().addingTimeInterval(-Self.maxAge)
        return (entries ?? []).filter { $0.savedAt > cutoff }
    }

    private func scheduleWrite() {
        guard !writeScheduled else { return }
        writeScheduled = true
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + Self.writeDelay) { [weak self] in
            guard let self else { return }
            self.lock.lock(); defer { self.lock.unlock() }
            self.writeScheduled = false
            self.writeIfDirty()
        }
    }

    private func writeIfDirty() {
        guard dirty else { return }
        dirty = false
        write(prunedEntries())
    }

    private func write(_ entries: [Entry]) {
        guard !entries.isEmpty else {
            try? FileManager.default.removeItem(at: url)
            return
        }
        guard let data = try? JSONEncoder().encode(Contents(entries: entries)) else { return }
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(),
                                                    withIntermediateDirectories: true)
            try data.write(to: url, options: Self.writeOptions)
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            var target = url
            try? target.setResourceValues(values)
        } catch {
            // A draft that cannot be kept is only a missed convenience.
        }
    }
}
