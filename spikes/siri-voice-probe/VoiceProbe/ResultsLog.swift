// The results log: a line when a check starts and one when it ends, so a run iOS kills still shows.
// Only fixed words, numbers and error codes go in. Never dictated text or a typed name.

import Foundation
import UIKit

@MainActor
final class ResultsLog: ObservableObject {
    static let shared = ResultsLog()

    @Published private(set) var lines: [String] = []

    private let file = ProbeFiles.url("results.log")

    private init() { reload() }

    func reload() {
        guard let text = try? String(contentsOf: file, encoding: .utf8) else { return }
        lines = text.split(separator: "\n").map(String.init)
    }

    func append(check: String, run: String, took: TimeInterval?, outcome: String) {
        let formatter = ISO8601DateFormatter()
        formatter.timeZone = .current
        let state = ProbeState.shared
        let sinceArm = state.armedAt.map { "\(Int(Date().timeIntervalSince($0)))s after Arm" } ?? "no Arm"
        let launch = state.armLaunch.map { $0 == ProbeState.launchID ? "same launch as Arm" : "new launch" } ?? "-"
        let line = [
            "\(check) #\(run)",
            formatter.string(from: Date()),
            sinceArm,
            UIApplication.shared.isProtectedDataAvailable ? "unlocked" : "locked",
            launch,
            took.map { String(format: "took %.1fs", $0) } ?? "started",
            outcome,
        ].joined(separator: " | ")
        // A file that exists but cannot be read must not be overwritten.
        if FileManager.default.fileExists(atPath: file.path) {
            guard (try? String(contentsOf: file, encoding: .utf8)) != nil else { return }
            reload()
        }
        lines.append(line)
        ProbeFiles.write(lines.joined(separator: "\n") + "\n", to: file)
    }

    func clear() {
        lines = []
        try? FileManager.default.removeItem(at: file)
    }
}

/// One run of one check.
@MainActor
struct ProbeRun {
    let check: String
    let id = String(UUID().uuidString.prefix(4))
    let started = Date()

    static func begin(_ check: String, _ note: String = "start") -> ProbeRun {
        let run = ProbeRun(check: check)
        ResultsLog.shared.append(check: check, run: run.id, took: nil, outcome: note)
        return run
    }

    /// A line part way through, so a killed run shows how far it got.
    func note(_ stage: String) {
        end(stage)
    }

    func end(_ outcome: String) {
        ResultsLog.shared.append(check: check, run: id,
                                 took: Date().timeIntervalSince(started), outcome: outcome)
    }
}

enum ProbeFiles {
    static func url(_ name: String) -> URL {
        let folder = URL.applicationSupportDirectory
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        return folder.appending(path: name)
    }

    /// Readable after the first unlock, and left out of backups: it stays on this phone.
    static func write(_ text: String, to file: URL) {
        try? Data(text.utf8).write(to: file, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
        var target = file
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? target.setResourceValues(values)
    }
}
