// NostromoKit — BuildIdentity.swift
//
// Which build an app is: the short commit it was compiled from, that commit's date (UTC) and
// whether the tree had uncommitted edits. Generated at build time by `scripts/build-identity.sh`
// (an Xcode Run Script phase writes it into the app's Info.plist; no git means `unknown`, never a
// failed build). The app reads its own Info.plist and passes the result in with `BuildIdentity.report`;
// the Kit itself never runs git (it also builds for watchOS).
//
// The daemon puts this in the agent's note for a message from a phone (`Hello.client_build`,
// `docs/message-queue.md`), so the validator is strict: a commit is 7–40 lowercase hex characters,
// a date is `YYYY-MM-DD` (a real month and day), and either may be `unknown`. Anything else is
// `unknown`. Nothing else, no free text, no version name, ever travels.

import Foundation

public struct BuildIdentity: Equatable, Sendable, Codable {
    public static let unknownValue = "unknown"

    public let commit: String
    public let date: String
    public let dirty: Bool

    /// What a build without git says.
    public static let unknown = BuildIdentity(commit: unknownValue, date: unknownValue, dirty: false)

    /// The identity if `commit` and `date` are in their strict forms; otherwise `unknown`.
    public init(commit: String, date: String, dirty: Bool) {
        let okCommit = Self.isValidCommit(commit)
        self.commit = okCommit ? commit : Self.unknownValue
        self.date = Self.isValidDate(date) ? date : Self.unknownValue
        // With no commit there is nothing to be dirty against.
        self.dirty = okCommit && commit != Self.unknownValue ? dirty : false
    }

    /// From an app's Info.plist (`NostromoBuildCommit`, `NostromoBuildDate`, `NostromoBuildDirty`, as
    /// `scripts/build-identity.sh` writes them). Absent or malformed values read as `unknown`.
    public init(infoDictionary: [String: Any]?) {
        let info = infoDictionary ?? [:]
        self.init(
            commit: info["NostromoBuildCommit"] as? String ?? Self.unknownValue,
            date: info["NostromoBuildDate"] as? String ?? Self.unknownValue,
            dirty: (info["NostromoBuildDirty"] as? String) == "1")
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.init(
            commit: (try? c.decode(String.self, forKey: .commit)) ?? Self.unknownValue,
            date: (try? c.decode(String.self, forKey: .date)) ?? Self.unknownValue,
            dirty: (try? c.decode(Bool.self, forKey: .dirty)) ?? false)
    }

    /// 7–40 lowercase hex characters, or `unknown`.
    public static func isValidCommit(_ s: String) -> Bool {
        if s == unknownValue { return true }
        guard (7...40).contains(s.utf8.count) else { return false }
        return s.utf8.allSatisfy { ($0 >= 0x30 && $0 <= 0x39) || ($0 >= 0x61 && $0 <= 0x66) }
    }

    /// `YYYY-MM-DD` with a month 01–12 and a day 01–31, or `unknown`.
    public static func isValidDate(_ s: String) -> Bool {
        if s == unknownValue { return true }
        let b = Array(s.utf8)
        guard b.count == 10, b[4] == 0x2D, b[7] == 0x2D else { return false }
        let digits = [0, 1, 2, 3, 5, 6, 8, 9]
        guard digits.allSatisfy({ b[$0] >= 0x30 && b[$0] <= 0x39 }) else { return false }
        let month = Int(b[5] - 0x30) * 10 + Int(b[6] - 0x30)
        let day = Int(b[8] - 0x30) * 10 + Int(b[9] - 0x30)
        return (1...12).contains(month) && (1...31).contains(day)
    }

    /// Whether this names a commit.
    public var isKnown: Bool { commit != Self.unknownValue }

    /// `81f40b076db1` or `81f40b076db1+local`; the commit shown is at most 12 characters.
    public var shortCommit: String {
        let c = String(commit.prefix(12))
        return dirty ? "\(c)+local" : c
    }

    /// Plain text for Settings and About: `Build 81f40b076db1 · 2026-12-10`.
    public var displayLine: String {
        guard isKnown else { return "Build unknown" }
        return date == Self.unknownValue ? "Build \(shortCommit)" : "Build \(shortCommit) · \(date)"
    }

    // MARK: - What this process reports in its Hello

    private final class Reported: @unchecked Sendable {
        private let lock = NSLock()
        private var value = BuildIdentity.unknown
        func get() -> BuildIdentity { lock.lock(); defer { lock.unlock() }; return value }
        func set(_ v: BuildIdentity) { lock.lock(); defer { lock.unlock() }; value = v }
    }
    private static let reportedBox = Reported()

    /// The identity this process reports in its `Hello` (`unknown` until the app calls `report`).
    public static var reported: BuildIdentity { reportedBox.get() }

    /// Set once at launch by the app, from its own Info.plist.
    public static func report(_ identity: BuildIdentity) { reportedBox.set(identity) }

    /// The `client_build` object for a Hello: nil unless this names a commit.
    var helloPayload: HelloBuild? {
        isKnown ? HelloBuild(commit: commit, date: date, dirty: dirty) : nil
    }
}

/// `Hello.client_build` on the wire.
struct HelloBuild: Encodable, Equatable {
    let commit: String
    let date: String
    let dirty: Bool
}
