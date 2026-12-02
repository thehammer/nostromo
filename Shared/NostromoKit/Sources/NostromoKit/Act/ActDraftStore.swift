// NostromoKit — ActDraftStore.swift
//
// Unsent text, kept per `(host, tag)` so a message that did not go (or an app that was closed
// before it did) is not lost. Only unsent text: a message is removed the moment it is sent, a
// draft after 24 hours, and `wipe()` (revoke, un-pair) removes the file. The file is written
// atomically with the `complete` data-protection class (unreadable while the phone is locked) and
// excluded from backup, as the content cache is.
//
// The text of a message that went never lands here; nothing about a send does, only the draft.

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

    public init(url: URL, now: @escaping () -> Date = Date.init) {
        self.url = url
        self.now = now
    }

    /// How the file is written: atomically, and on iOS with the `complete` data-protection class
    /// (the file is unreadable while the phone is locked). Exposed so a test can pin it.
    public static var writeOptions: Data.WritingOptions { ContentCache.writeOptions }

    /// `Application Support/Nostromo/act-drafts.json`.
    public static func defaultURL() -> URL {
        let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? FileManager.default.temporaryDirectory
        return base.appendingPathComponent("Nostromo", isDirectory: true)
            .appendingPathComponent("act-drafts.json")
    }

    /// The draft for `(host, tag)`, nil when there is none or it is older than 24 hours.
    public func load(host: String, tag: String) -> String? {
        lock.lock(); defer { lock.unlock() }
        let kept = prunedEntries()
        return kept.first { $0.host == host && $0.tag == tag }?.text
    }

    /// Keeps `text` as the draft; blank text removes it.
    public func save(host: String, tag: String, text: String) {
        lock.lock(); defer { lock.unlock() }
        var entries = prunedEntries().filter { !($0.host == host && $0.tag == tag) }
        if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            entries.append(Entry(host: host, tag: tag, text: text, savedAt: now()))
        }
        write(entries)
    }

    public func remove(host: String, tag: String) {
        save(host: host, tag: tag, text: "")
    }

    /// Removes every draft and the file.
    public func wipe() {
        lock.lock(); defer { lock.unlock() }
        try? FileManager.default.removeItem(at: url)
    }

    // MARK: - Private

    private func prunedEntries() -> [Entry] {
        guard let data = try? Data(contentsOf: url),
              let contents = try? JSONDecoder().decode(Contents.self, from: data) else { return [] }
        let cutoff = now().addingTimeInterval(-Self.maxAge)
        return contents.entries.filter { $0.savedAt > cutoff }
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
