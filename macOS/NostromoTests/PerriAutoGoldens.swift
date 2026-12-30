import XCTest

// The daemon's goldens for Perri's auto mode (the Rust tests read the same files), and the builders the auto-mode
// tests share. Every frame is decoded the way the client decodes it off the socket, so a test never builds a wire
// value by hand.
//
// This file derives the repo root, so the CI path policy reads each of its path literals as a repo path: keep
// only fixture paths here.

enum PerriAutoGoldens {
    static let states = "tests/fixtures/perri_decisions/server-perri-auto-state.json"
    static let logRows = "tests/fixtures/perri_decisions/server-perri-auto-log-rows.json"
    static let clientVerbs = "tests/fixtures/perri_decisions/client-perri-auto.json"
    static let skipVocabulary = "tests/fixtures/perri_decisions/auto-skip-vocabulary.json"
    static let digestV1 = "tests/fixtures/act/perri-auto-scope-digest-v1.json"
    static let digestV2 = "tests/fixtures/act/perri-auto-scope-digest-v2.json"

    private static var repoRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()   // NostromoTests
            .deletingLastPathComponent()   // macOS
            .deletingLastPathComponent()   // <repo>
    }

    /// A golden that is one JSON object which is not a set of named frames.
    static func object(at path: String) throws -> [String: Any] {
        let data = try Data(contentsOf: repoRoot.appendingPathComponent(path))
        return try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any], path)
    }

    static func decode(_ object: [String: Any]) throws -> ServerMsg {
        NostromodClient(socketPath: "/dev/null")
            .decode(type_: object["type"] as? String ?? "", json: object, raw: try PerriGoldenFiles.raw(object))
    }

    /// The `perri_auto_state` golden frame `name`, as the reply to `requestId` (nil: pushed) with `error`, and its
    /// `auto` object changed by `mutate`.
    static func frame(_ name: String, requestId: String? = nil, error: String? = nil,
                      _ mutate: (inout [String: Any]) -> Void = { _ in }) throws -> ServerMsg {
        var object = try XCTUnwrap(try PerriGoldenFiles.frames(at: states)[name], "no state golden named \(name)")
        object.removeValue(forKey: "request_id")
        object.removeValue(forKey: "error")
        if let requestId { object["request_id"] = requestId }
        if let error { object["error"] = error }
        if var auto = object["auto"] as? [String: Any] {
            mutate(&auto)
            object["auto"] = auto
        }
        return try decode(object)
    }

    /// The state inside the golden frame `name`, changed by `mutate`.
    static func state(_ name: String, _ mutate: (inout [String: Any]) -> Void = { _ in }) throws -> PerriAutoStateWire {
        guard case .perriAutoState(let wire) = try frame(name, mutate) else {
            throw NSError(domain: "PerriAutoGoldens: \(name) is not a perri_auto_state", code: 1)
        }
        return try XCTUnwrap(wire.auto, "\(name) holds no state")
    }

    /// One audit row, as the daemon writes it.
    static func row(_ object: [String: Any]) throws -> PerriAutoLogRowWire {
        try JSONDecoder().decode(PerriAutoLogRowWire.self, from: try PerriGoldenFiles.raw(object))
    }

    /// The rows of the log golden, oldest first.
    static func goldenRows() throws -> [[String: Any]] {
        let frame = try XCTUnwrap(try PerriGoldenFiles.frames(at: logRows)["rows"])
        return try XCTUnwrap(frame["rows"] as? [[String: Any]])
    }

    static func rowsFrame(_ rows: [[String: Any]], requestId: String = "req-log") throws -> ServerMsg {
        try decode(["type": "perri_auto_log_rows", "request_id": requestId, "rows": rows])
    }

    static func milliseconds(_ date: Date) -> Int64 { Int64(date.timeIntervalSince1970 * 1000) }
}
