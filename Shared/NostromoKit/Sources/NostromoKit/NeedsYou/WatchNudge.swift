// NostromoKit — WatchNudge.swift
//
// The iPhone wakes the Apple Watch app to refresh (`docs/device-watch.md`, "The iPhone's wake"). A wake
// carries no data: it only says "ask again", and the watch then reads what it may read for itself.
//
// Here: the message, when and how it may be sent (`WatchNudger`, which a later push job reuses), and the
// record of what happened to each wake, which holds times and numbers only. The phone's WatchConnectivity
// end is behind `WatchWakeLink`, so all of it runs on a fake link and clock.

import Foundation
import Combine

/// The wake message, the whole of it: `{"refresh": true}`.
public enum WatchNudge {
    public static let key = "refresh"

    public static func message() -> [String: Any] { [key: true] }

    public static func isWake(_ message: [String: Any]) -> Bool { message[key] as? Bool == true }
}

/// Which WatchConnectivity transfer carried a wake.
public enum WatchWakeMethod: String, Codable, Sendable {
    /// `transferCurrentComplicationUserInfo`: wakes the watch app at once, a limited number of times a day.
    case complication
    /// `transferUserInfo`: delivered when the system chooses.
    case userInfo
}

/// The phone's WatchConnectivity end of a wake.
@MainActor
public protocol WatchWakeLink: AnyObject {
    var isWatchPaired: Bool { get }
    var isWatchAppInstalled: Bool { get }
    /// The complication is on the active watch face.
    var isComplicationEnabled: Bool { get }
    /// Complication transfers left today.
    var remainingComplicationTransfers: Int { get }
    /// Withdraws every wake not yet delivered.
    func cancelUndeliveredWakes()
    func sendWake(_ message: [String: Any], by method: WatchWakeMethod)
}

/// One wake, as it is remembered.
public struct WatchWakeEntry: Codable, Equatable, Sendable {
    public let sentAt: Date
    public let method: WatchWakeMethod
    /// Complication transfers left after this one was sent.
    public let transfersLeft: Int
    /// Seconds until the watch asked for a snapshot; nil while it has not.
    public var requestDelay: TimeInterval?

    public init(sentAt: Date, method: WatchWakeMethod, transfersLeft: Int, requestDelay: TimeInterval? = nil) {
        self.sentAt = sentAt
        self.method = method
        self.transfersLeft = transfersLeft
        self.requestDelay = requestDelay
    }

    public enum Outcome: Equatable {
        case requested(seconds: Int)
        case waiting
        case noRequest
    }

    public func outcome(now: Date) -> Outcome {
        if let requestDelay { return .requested(seconds: Int(requestDelay.rounded())) }
        return now.timeIntervalSince(sentAt) > WatchWakeRecord.requestWindow ? .noRequest : .waiting
    }
}

/// The last `limit` wakes, oldest first, kept in `UserDefaults`.
public struct WatchWakeRecord {
    public static let limit = 20
    /// A request later than this after a wake is not counted as its answer.
    public static let requestWindow: TimeInterval = 15 * 60
    public static let defaultsKey = "watchWakeRecord"

    private let defaults: UserDefaults

    public init(defaults: UserDefaults = .standard) {
        self.defaults = defaults
    }

    public var entries: [WatchWakeEntry] {
        guard let data = defaults.data(forKey: Self.defaultsKey),
              let entries = try? JSONDecoder().decode([WatchWakeEntry].self, from: data) else { return [] }
        return entries
    }

    public func add(_ entry: WatchWakeEntry) {
        save((entries + [entry]).suffix(Self.limit))
    }

    /// The watch asked for a snapshot: the newest wake's delay, if it has none and is recent enough.
    public func noteRequest(at date: Date) {
        var all = entries
        guard let newest = all.indices.last, all[newest].requestDelay == nil else { return }
        let delay = date.timeIntervalSince(all[newest].sentAt)
        guard (0...Self.requestWindow).contains(delay) else { return }
        all[newest].requestDelay = delay
        save(all[...])
    }

    public func clear() {
        defaults.removeObject(forKey: Self.defaultsKey)
    }

    private func save(_ entries: ArraySlice<WatchWakeEntry>) {
        guard let data = try? JSONEncoder().encode(Array(entries)) else { return }
        defaults.set(data, forKey: Self.defaultsKey)
    }
}

/// When the watch is woken. At most one wake every `minimumGap`: a change inside the gap is remembered
/// and sent once at its end (if the app is still running then), unless the watch has fetched a snapshot
/// since. `test()` is the one way round the gap.
@MainActor
public final class WatchNudger: ObservableObject {
    public static let minimumGap: TimeInterval = 5 * 60
    public static let testDelay: TimeInterval = 20

    @Published public private(set) var entries: [WatchWakeEntry]
    /// A test wake is waiting out its delay.
    @Published public private(set) var testPending = false

    private let link: any WatchWakeLink
    private let record: WatchWakeRecord
    private let now: () -> Date
    private let sleep: @MainActor (TimeInterval) async throws -> Void
    /// The last wake sent, which may have been by an earlier run of the app.
    private var lastSent: Date?
    /// The latest change not yet sent.
    private var pendingChange: Date?
    /// Waits out the gap for `pendingChange`.
    private var timer: Task<Void, Never>?
    /// Bumped by `reset()`, so a test in flight sends nothing.
    private var generation = 0

    public init(link: any WatchWakeLink, record: WatchWakeRecord,
                now: @escaping () -> Date = { Date() },
                sleep: @escaping @MainActor (TimeInterval) async throws -> Void = {
                    try await Task.sleep(for: .seconds($0))
                }) {
        self.link = link
        self.record = record
        self.now = now
        self.sleep = sleep
        let kept = record.entries
        entries = kept
        lastSent = kept.last?.sentAt
    }

    /// A live waiting list changed.
    public func changed() {
        pendingChange = now()
        sendWhenDue()
    }

    /// WatchConnectivity activated: a change seen before it could send is still waiting.
    public func linkActivated() {
        sendWhenDue()
    }

    /// The watch's snapshot request arrived. Returns the time, for `snapshotDelivered`.
    @discardableResult
    public func snapshotRequested() -> Date {
        let asked = now()
        record.noteRequest(at: asked)
        entries = record.entries
        return asked
    }

    /// The request made at `askedAt` was answered with a snapshot: a change seen by then is in it.
    public func snapshotDelivered(askedAt: Date) {
        if let pendingChange, pendingChange <= askedAt { self.pendingChange = nil }
    }

    /// "Test in 20 seconds": one wake after a delay, whatever the gap. Nothing while one is pending.
    public func test() async {
        guard !testPending else { return }
        testPending = true
        let asked = generation
        do {
            try await sleep(Self.testDelay)
        } catch {
            if asked == generation { testPending = false }
            return
        }
        guard asked == generation else { return }
        testPending = false
        send()
    }

    /// The phone unpaired: forget every wake, and send none that was waiting.
    public func reset() {
        generation += 1
        timer?.cancel()
        timer = nil
        pendingChange = nil
        lastSent = nil
        testPending = false
        record.clear()
        entries = []
    }

    private func sendWhenDue() {
        guard timer == nil, pendingChange != nil else { return }
        // Never longer than one gap, whatever the clock has done since the last wake.
        let wait = lastSent.map { min(Self.minimumGap - now().timeIntervalSince($0), Self.minimumGap) } ?? 0
        guard wait > 0 else {
            if send() { pendingChange = nil }
            return
        }
        timer = Task { [weak self, sleep] in
            do { try await sleep(wait) } catch { return }
            guard !Task.isCancelled else { return }
            self?.timer = nil
            self?.sendWhenDue()
        }
    }

    /// False when there is no watch to send to (or WatchConnectivity has not activated yet).
    @discardableResult
    private func send() -> Bool {
        guard link.isWatchPaired, link.isWatchAppInstalled else { return false }
        let method: WatchWakeMethod =
            link.isComplicationEnabled && link.remainingComplicationTransfers > 0 ? .complication : .userInfo
        link.cancelUndeliveredWakes()
        link.sendWake(WatchNudge.message(), by: method)
        let sentAt = now()
        lastSent = sentAt
        record.add(WatchWakeEntry(sentAt: sentAt, method: method,
                                  transfersLeft: link.remainingComplicationTransfers))
        entries = record.entries
        return true
    }
}
