// The auto-mode goldens as the tests of Perri's auto mode use them: one status card or result of a golden,
// with fields changed. The files are found by `PerriDecisionFixtures`.

import XCTest
@testable import NostromoKit

enum PerriAutoFixtures {
    static let host = "mac-b"
    static let digestV1 = "k5nVUsVTtgA7Q3sFJnhrx8mGjVkMF2wyDbI9jXzH8_M"
    static let digestV2 = "nPFYcS8dBR7Ex_duawU1bUkaa6US-inMU9N4u5nyQdg"

    static func statuses() throws -> [String: Any] {
        try PerriDecisionFixtures.object("server-perri-auto-status.json")
    }

    /// The frame of the golden `entry`, sent by `host`, with fields of its `auto` changed.
    static func frame(_ entry: String, host: String = PerriAutoFixtures.host,
                      _ edit: (inout [String: Any]) -> Void = { _ in }) throws -> [String: Any] {
        var frame = try XCTUnwrap(try statuses()[entry] as? [String: Any], entry)
        var auto = try XCTUnwrap(frame["auto"] as? [String: Any], entry)
        edit(&auto)
        frame["auto"] = auto
        frame["host"] = host
        return frame
    }

    static func hosted(_ object: [String: Any]) throws -> HostedServerMsg {
        ServerMsg.decodeHosted(from: try JSONSerialization.data(withJSONObject: object))
    }

    static func card(_ entry: String, _ edit: (inout [String: Any]) -> Void = { _ in }) throws
        -> PerriDeviceAutoCard {
        let decoded = try hosted(try frame(entry, host: host, edit))
        guard case .perriAutoStatus(let card) = decoded.msg else {
            XCTFail("\(entry) decoded as \(decoded.msg)")
            throw ActFixtureError.missing
        }
        return card
    }

    /// The golden result `name`, as the answer to `actionId`.
    static func result(_ name: String, answering actionId: String) throws -> HostedServerMsg {
        let all = try PerriDecisionFixtures.object("server-device-act-result-perri-auto.json")
        var object = try XCTUnwrap(all[name] as? [String: Any], name)
        object["action_id"] = actionId
        return try hosted(object)
    }
}
