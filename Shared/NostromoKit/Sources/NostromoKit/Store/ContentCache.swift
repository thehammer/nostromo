// NostromoKit — ContentCache.swift
//
// The phone's last-known content, kept on disk so "can't reach Nostromo" still shows something
// across a relaunch (PRD-AC22). It holds the raw JSON of an ALLOW-LISTED handful of frames: the
// Mother queue, the Perri queue and current PRs, the focus registry, the session list and a cut-down
// `push_waiting` (`reducedWaiting`). It never
// holds mail, calendar or todos: Fred and Teri frames are not on the list, so they cannot reach disk
// (Q2, W11-8) however the caller is written.
//
// One JSON file in Application Support, written atomically with `FileProtectionType.complete` on
// iOS and excluded from backup. Writes are debounced; `wipe()` deletes the file synchronously and
// cancels any pending write, so a late write can never bring the content back after a revoke.

import Foundation

public final class ContentCache: @unchecked Sendable {

    /// Wire `type`s the cache accepts. Everything else is dropped without being looked at.
    public static let cachedTypes: Set<String> = [
        "mother_jobs", "perri_state", "focus_list_resp", "focus_registry_updated", "session_list_resp", "hosts",
    ]

    /// Wire `type`s the cache accepts ONLY when they name a satellite host: its approval counts. The
    /// primary's own are never kept.
    public static let hostedOnlyTypes: Set<String> = ["approval_pending"]

    /// Wire `type`s the cache accepts ONLY from the primary (no host), and only cut down.
    public static let primaryOnlyTypes: Set<String> = ["push_waiting"]

    /// Wire `type`s that are NEVER written to disk, whichever host sent them: a decision's prompt, detail
    /// and choice labels are held in memory only (a work host's text must not be persisted). Judged by the
    /// message type, not by the kind of host. `load()` also drops any such frame an older build wrote.
    public static let neverCachedTypes: Set<String> = ["decision_request", "decision_resolved"]

    public struct Frame: Codable, Equatable {
        public let type: String
        public let host: String?
        /// `tag` for `perri_state` and `approval_pending` (one per focus), `nil` for the single-instance frames.
        public let key: String?
        public let json: String
    }

    public struct Snapshot: Codable, Equatable {
        public var savedAt: Date
        public var frames: [Frame]
    }

    private let url: URL
    private let now: () -> Date
    private let debounce: TimeInterval
    private let queue = DispatchQueue(label: "com.hammer.nostromo.contentcache")

    // All four below are touched only on `queue`.
    private var frames: [String: Frame] = [:]
    private var pendingWrite: DispatchWorkItem?
    private var generation = 0
    /// When the content stopped being live; `nil` while it is current.
    private var droppedAt: Date?

    public init(url: URL, debounce: TimeInterval = 5, now: @escaping () -> Date = Date.init) {
        self.url = url
        self.debounce = debounce
        self.now = now
    }

    /// `Application Support/Nostromo/content-cache.json`.
    public static func defaultURL() -> URL {
        cacheDirectory().appendingPathComponent("content-cache.json")
    }

    /// `Application Support/Nostromo`, inside the iOS app sandbox container (never the
    /// user's real `~/` state). Shared by every Kit cache so the state-path policy has one
    /// allow-listed call site.
    static func cacheDirectory() -> URL {
        let base = (try? FileManager.default.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                                 appropriateFor: nil, create: true))
            ?? FileManager.default.temporaryDirectory
        return base.appendingPathComponent("Nostromo", isDirectory: true)
    }

    // MARK: - Read

    /// The saved snapshot, or `nil` when there is none (or it is unreadable).
    public func load() -> Snapshot? {
        queue.sync {
            guard let data = try? Data(contentsOf: url),
                  var snapshot = try? Self.decoder.decode(Snapshot.self, from: data) else { return nil }
            // Until a link says otherwise, what was loaded is as old as the file says.
            droppedAt = snapshot.savedAt
            // A decision frame an older build wrote: gone from what is returned and from disk.
            let kept = snapshot.frames.filter { !Self.neverCachedTypes.contains($0.type) }
            if kept.count != snapshot.frames.count {
                snapshot.frames = kept
                frames = Dictionary(kept.map { (Self.slot($0), $0) }, uniquingKeysWith: { _, last in last })
                persistRemoval()
                if kept.isEmpty { return nil }
                return snapshot
            }
            // Take the saved frames as the live set, so a later write extends them.
            frames = Dictionary(snapshot.frames.map { (Self.slot($0), $0) }, uniquingKeysWith: { _, last in last })
            return snapshot
        }
    }

    // MARK: - Write

    /// Remembers `raw` (one frame about `host`) if its type is on the allow-list, and schedules a
    /// write. Anything else is ignored. Returns whether the frame was one the cache keeps.
    @discardableResult
    public func record(host: String?, raw: Data) -> Bool {
        guard let json = try? JSONSerialization.jsonObject(with: raw) as? [String: Any],
              let type = json["type"] as? String,
              let text = String(data: raw, encoding: .utf8) else { return false }
        if Self.neverCachedTypes.contains(type) { return false }
        guard Self.cachedTypes.contains(type)
                || (host != nil && Self.hostedOnlyTypes.contains(type))
                || (host == nil && Self.primaryOnlyTypes.contains(type)) else { return false }
        var stored = text
        if Self.primaryOnlyTypes.contains(type) {
            guard let reduced = Self.reducedWaiting(json) else { return false }
            stored = reduced
        }
        // A registry update replaces the list, so they share a slot.
        let canonical = type == "focus_registry_updated" ? "focus_list_resp" : type
        let frame = Frame(type: canonical, host: host, key: Self.key(type: type, json: json), json: stored)
        queue.async { [self] in
            frames[Self.slot(frame)] = frame
            scheduleWrite()
        }
        return true
    }

    /// The content was last known live at `date`: from now on a write says it is that old.
    public func linkDropped(at date: Date) {
        queue.async { [self] in droppedAt = date }
    }

    /// A live frame arrived: what is held is current again.
    public func linkRestored() {
        queue.async { [self] in droppedAt = nil }
    }

    /// Writes now (waits for it). The app calls this when it goes to the background.
    public func flush() {
        queue.sync {
            pendingWrite?.cancel()
            pendingWrite = nil
            write()
        }
    }

    /// Deletes the file, synchronously, and forgets everything held. Nothing written after this
    /// returns can resurrect the content: a pending write is cancelled and the held frames are gone.
    public func wipe() {
        queue.sync {
            pendingWrite?.cancel()
            pendingWrite = nil
            generation += 1
            frames = [:]
            droppedAt = nil
            try? FileManager.default.removeItem(at: url)
        }
    }

    // MARK: - Private

    /// Called after `frames` lost something: the file must not outlive it, so rewrite it now (or
    /// delete it when nothing remains, since `write()` keeps the file when there is nothing to write).
    /// Must run on `queue`.
    private func persistRemoval() {
        pendingWrite?.cancel()
        pendingWrite = nil
        if frames.isEmpty {
            try? FileManager.default.removeItem(at: url)
        } else {
            write()
        }
    }

    /// What of a `push_waiting` may reach disk: which items wait, and nothing that could answer one.
    /// Approvals are left out (they live for minutes, and a cached one is never shown as live), and the
    /// badge counts the rows kept.
    private static func reducedWaiting(_ json: [String: Any]) -> String? {
        let keys: Set<String> = ["item_ref", "kind", "host", "ref", "since"]
        let items = (json["items"] as? [[String: Any]] ?? [])
            .filter { $0["kind"] as? String != "approval" }
            .map { item in item.filter { keys.contains($0.key) } }
        let reduced: [String: Any] = ["type": "push_waiting", "items": items, "badge": items.count]
        guard let data = try? JSONSerialization.data(withJSONObject: reduced, options: [.sortedKeys]) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    private static func key(type: String, json: [String: Any]) -> String? {
        switch type {
        case "perri_state", "approval_pending": return json["tag"] as? String
        default:                                return nil
        }
    }

    private func scheduleWrite() {
        guard pendingWrite == nil else { return }   // one write per debounce window
        let item = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.pendingWrite = nil
            self.write()
        }
        pendingWrite = item
        queue.asyncAfter(deadline: .now() + debounce, execute: item)
    }

    /// Must run on `queue`.
    private func write() {
        guard !frames.isEmpty else { return }
        let snapshot = Snapshot(savedAt: droppedAt ?? now(), frames: frames.values.sorted { Self.slot($0) < Self.slot($1) })
        guard let data = try? Self.encoder.encode(snapshot) else { return }
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(),
                                                    withIntermediateDirectories: true)
            try data.write(to: url, options: Self.writeOptions)
            var values = URLResourceValues()
            values.isExcludedFromBackup = true
            var target = url
            try? target.setResourceValues(values)
        } catch {
            // A cache that cannot be written is only a missed optimisation; the live data is unaffected.
        }
    }

    /// How the file is written: atomically, and on iOS with the `complete` data-protection class (the
    /// file is unreadable while the phone is locked). Exposed so the iOS-hosted test can check that
    /// the iOS build asks for it, since the Simulator does not report the class back.
    public static var writeOptions: Data.WritingOptions {
        var options: Data.WritingOptions = [.atomic]
        #if os(iOS)
        options.insert(.completeFileProtection)
        #endif
        return options
    }

    private static func slot(_ frame: Frame) -> String {
        "\(frame.type)|\(frame.host ?? "")|\(frame.key ?? "")"
    }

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
