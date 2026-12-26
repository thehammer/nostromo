// NostromoKit — TvWallTestSupport.swift
//
// Test support for the Apple TV summary wall (docs/device-tv.md T5, T6; plan TA3): inline wall answers
// built as JSON and decoded through the real decoder, a fixed clock base and time formatter, a sleeper that
// records delays instead of waiting, a wait helper that never sleeps for seconds, and a reader for the
// app's Swift sources (the wall's "writes nothing / no small text" rules are checked on source text).
//
// Nothing here asserts a behaviour of its own.

import Foundation
import XCTest
@testable import NostromoKit

enum TvWallTestError: Error { case notAWallReply, missing(String) }

// MARK: - Answers

enum Wall {
    /// The golden's `as_of_ms` (1797249600000), as the TV's clock saw the answer arrive.
    static let t0 = Date(timeIntervalSince1970: 1_797_249_600)
    static let tz = TimeZone(identifier: "UTC")!
    static let locale = Locale(identifier: "en_US")
    static let primary = "Example Mac"

    static func ms(_ date: Date) -> Int64 { Int64((date.timeIntervalSince1970 * 1000).rounded()) }

    /// "h:mm"-style short time, the way the model formats it (same formatter settings, fixed zone/locale).
    static func time(_ date: Date) -> String {
        let formatter = DateFormatter()
        formatter.locale = locale
        formatter.timeZone = tz
        formatter.dateStyle = .none
        formatter.timeStyle = .short
        return formatter.string(from: date)
    }

    static func model() -> TvWallModel {
        TvWallModel(primaryName: primary, timeZone: tz, locale: locale)
    }

    // MARK: Goldens

    static func golden(_ name: String) throws -> TvWallReply {
        try JSONDecoder().decode(TvWallReply.self, from: TvFixtures.data(name))
    }

    static func answer(_ reply: TvWallReply) throws -> TvWallAnswer {
        guard case .wall(let answer) = reply else { throw TvWallTestError.notAWallReply }
        return answer
    }

    // MARK: Inline JSON

    static func tile(_ id: String, _ section: String = "working", state: String? = nil, name: String? = nil,
                     sinceMs: Int64? = nil, problem: String? = nil, label: String? = nil,
                     summary: String? = nil) -> [String: Any] {
        let derived = ["now": "blocked", "waiting": "waiting", "working": "working"][section] ?? "working"
        var tile: [String: Any] = [
            "id": id, "section": section, "state": state ?? derived, "name": name ?? "Session \(id)",
            "waiting_items": ["approvals": 0, "decisions": 0, "tracker": 0], "focus_level": "names",
        ]
        if let sinceMs { tile["since_ms"] = sinceMs }
        if let problem { tile["problem"] = problem }
        if let label { tile["label"] = label }
        if let summary { tile["summary"] = summary }
        return tile
    }

    static func host(_ name: String, primary: Bool = false, level: String = "names", online: Bool = true,
                     offlineSinceMs: Int64? = nil, dot: String = "green", blocked: Int = 0, problem: Int = 0,
                     waiting: Int = 0, working: Int = 0, idle: Int = 0, tiles: [[String: Any]]? = nil,
                     more: Int? = nil) -> [String: Any] {
        var host: [String: Any] = [
            "host": name, "level": level, "primary": primary, "online": online, "dot": dot,
            "counts": ["blocked": blocked, "problem": problem, "waiting": waiting, "working": working, "idle": idle],
        ]
        if let offlineSinceMs { host["offline_since_ms"] = offlineSinceMs }
        if let tiles { host["tiles"] = tiles }
        if let more { host["more"] = more }
        return host
    }

    static func mother(running: Int = 0, awaiting: Int = 0, failed: Int = 0, jobs: [[String: Any]]? = nil) -> [String: Any] {
        var mother: [String: Any] = ["running": running, "awaiting": awaiting, "failed": failed]
        if let jobs { mother["jobs"] = jobs }
        return mother
    }

    static func job(_ id: String, host: String = "host-a", state: String = "running", name: String? = nil,
                    statusLine: String? = nil) -> [String: Any] {
        var job: [String: Any] = ["id": id, "host": host, "state": state]
        if let name { job["name"] = name }
        if let statusLine { job["status_line"] = statusLine }
        return job
    }

    static func object(rev: String = "rev-1", asOf: Date = t0, privacy: Bool = false, state: String = "green",
                       now: Int = 0, waiting: Int = 0, hosts: [[String: Any]]? = nil,
                       mother: [String: Any]? = nil) -> [String: Any] {
        [
            "v": 1, "rev": rev, "as_of_ms": ms(asOf), "privacy": privacy,
            "summary": ["state": state, "now": now, "waiting": waiting],
            "hosts": hosts ?? [host("host-a", primary: true)],
            "mother": mother ?? Wall.mother(),
        ]
    }

    static func decode(_ object: [String: Any]) throws -> TvWallReply {
        try JSONDecoder().decode(TvWallReply.self, from: bytes(object))
    }

    static func bytes(_ object: [String: Any]) throws -> Data {
        try JSONSerialization.data(withJSONObject: object)
    }

    static func green(rev: String = "g1", asOf: Date = t0) throws -> TvWallReply {
        try decode(object(rev: rev, asOf: asOf, state: "green"))
    }

    static func red(rev: String = "r1", asOf: Date = t0, now: Int = 1) throws -> TvWallReply {
        try decode(object(rev: rev, asOf: asOf, state: "red", now: now,
                          hosts: [host("host-a", primary: true, dot: "red", blocked: now)]))
    }

    static func amber(rev: String = "a1", asOf: Date = t0, waiting: Int = 1) throws -> TvWallReply {
        try decode(object(rev: rev, asOf: asOf, state: "amber", waiting: waiting,
                          hosts: [host("host-a", primary: true, dot: "amber", waiting: waiting)]))
    }

    static func unchanged(rev: String, at date: Date) -> TvWallReply {
        .unchanged(rev: rev, asOfMs: ms(date))
    }

    // MARK: Reading a screen

    /// Every tone the screen draws: the summary, host dots, tiles and the Mother line.
    static func tones(_ screen: TvWallScreen) -> [TvTone] {
        var tones = [screen.summary.tone]
        for host in screen.hosts {
            tones.append(host.dot)
            for section in host.sections { tones += section.tiles.map(\.tone) }
        }
        if let mother = screen.mother { tones.append(mother.tone) }
        return tones
    }

    static func host(_ id: String, in screen: TvWallScreen, file: StaticString = #filePath, line: UInt = #line) throws -> TvHostView {
        try XCTUnwrap(screen.hosts.first { $0.id == id }, "no host \(id) on the screen", file: file, line: line)
    }

    /// The tile ids of one section of a host, in drawn order.
    static func ids(_ host: TvHostView, _ section: String) -> [String] {
        host.sections.first { $0.title == section }?.tiles.map(\.id) ?? []
    }
}

// MARK: - Time and waiting

/// A clock the test moves by hand.
final class TvTestClock {
    var date: Date
    init(_ date: Date = Wall.t0) { self.date = date }
}

/// Suspends until its task is cancelled (a sleep that never wakes by itself).
enum TvPark {
    private final class Box: @unchecked Sendable {
        private let lock = NSLock()
        private var continuation: CheckedContinuation<Void, Never>?
        private var finished = false

        func install(_ continuation: CheckedContinuation<Void, Never>) {
            let resumeNow: Bool = lock.withLock {
                if finished { return true }
                self.continuation = continuation
                return false
            }
            if resumeNow { continuation.resume() }
        }

        func finish() {
            let pending: CheckedContinuation<Void, Never>? = lock.withLock {
                finished = true
                let pending = continuation
                continuation = nil
                return pending
            }
            pending?.resume()
        }
    }

    static func untilCancelled() async {
        let box = Box()
        await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in box.install(continuation) }
        } onCancel: {
            box.finish()
        }
    }
}

/// The poller's `sleep`: records every delay and returns at once, and from the `parkAfter`th sleep on it
/// waits until the loop is cancelled, so a loop test runs a known number of rounds without real waiting.
final class TvTestSleeper: @unchecked Sendable {
    private let lock = NSLock()
    private var recorded: [Duration] = []
    private var hook: (@Sendable (Int) -> Void)?
    private let parkAfter: Int

    init(parkAfter: Int = .max) { self.parkAfter = parkAfter }

    var delays: [Duration] { lock.withLock { recorded } }

    /// Called with the running count of sleeps, after each is recorded.
    func onSleep(_ hook: @escaping @Sendable (Int) -> Void) { lock.withLock { self.hook = hook } }

    func sleep(_ delay: Duration) async {
        let (count, hook): (Int, (@Sendable (Int) -> Void)?) = lock.withLock {
            recorded.append(delay)
            return (recorded.count, self.hook)
        }
        hook?(count)
        if count >= parkAfter {
            await TvPark.untilCancelled()
        } else {
            await Task.yield()
        }
    }
}

/// Polls `condition` (1 ms apart, up to 5 s: only a failure waits that long). False, with a failure
/// recorded, when it never held.
@MainActor
func tvWaitUntil(_ what: String, file: StaticString = #filePath, line: UInt = #line,
                 _ condition: @MainActor () -> Bool) async -> Bool {
    for _ in 0..<5000 {
        if condition() { return true }
        try? await Task.sleep(nanoseconds: 1_000_000)
    }
    XCTFail("timed out waiting for \(what)", file: file, line: line)
    return false
}

/// Lets already-scheduled work run, so "nothing more was sent" is checked after the loop had its chance.
@MainActor
func tvSettle() async {
    for _ in 0..<300 { await Task.yield() }
    try? await Task.sleep(nanoseconds: 20_000_000)
}

// MARK: - Sources

/// The app's Swift sources, read by path (the repo root is five directories above this file).
enum TvRepo {
    static let root: URL = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()   // NostromoKitTests
        .deletingLastPathComponent()   // Tests
        .deletingLastPathComponent()   // NostromoKit
        .deletingLastPathComponent()   // Shared
        .deletingLastPathComponent()   // repo root

    /// Every `.swift` file under `relative` (recursively), sorted by path. Empty when the folder is missing.
    static func swiftFiles(under relative: String) -> [URL] {
        let base = root.appendingPathComponent(relative)
        guard let walker = FileManager.default.enumerator(at: base, includingPropertiesForKeys: nil) else { return [] }
        return (walker.allObjects as? [URL] ?? []).filter { $0.pathExtension == "swift" }.sorted { $0.path < $1.path }
    }

    /// The file's code: comments removed (a comment may talk about what the file never does), strings kept.
    static func code(_ url: URL) throws -> String {
        strippingComments(try String(contentsOf: url, encoding: .utf8))
    }

    static func strippingComments(_ text: String) -> String {
        let chars = Array(text)
        var out = ""
        var i = 0
        var inString = false
        while i < chars.count {
            let c = chars[i]
            let next: Character? = i + 1 < chars.count ? chars[i + 1] : nil
            if inString {
                out.append(c)
                if c == "\\", let next { out.append(next); i += 2; continue }
                if c == "\"" { inString = false }
                i += 1
                continue
            }
            if c == "\"" {
                // A multi-line string literal: copy through its closing delimiter.
                if i + 2 < chars.count, chars[i + 1] == "\"", chars[i + 2] == "\"" {
                    out.append("\"\"\"")
                    i += 3
                    while i < chars.count, !(chars[i] == "\"" && i + 2 < chars.count && chars[i + 1] == "\"" && chars[i + 2] == "\"") {
                        out.append(chars[i]); i += 1
                    }
                    if i < chars.count { out.append("\"\"\""); i += 3 }
                    continue
                }
                inString = true
                out.append(c)
                i += 1
                continue
            }
            if c == "/", next == "/" {
                while i < chars.count, chars[i] != "\n" { i += 1 }
                continue
            }
            if c == "/", next == "*" {
                i += 2
                while i + 1 < chars.count, !(chars[i] == "*" && chars[i + 1] == "/") { i += 1 }
                i += 2
                continue
            }
            out.append(c)
            i += 1
        }
        return out
    }
}
