import XCTest
import NostromoKit

// A `json_snapshot` frame that carries the daemon's described interface decodes to
// `.describedInterface`; without a usable `interface` it stays a plain `.jsonSnapshot`.
// Fixtures: tests/fixtures/a2ui (golden frames written by the daemon's own builder).

enum A2UIFixture {
    static var directory: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()  // NostromoTests
            .deletingLastPathComponent()  // macOS
            .deletingLastPathComponent()  // repo root
            .appendingPathComponent("tests/fixtures/a2ui")
    }

    static func names() throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: directory.path)
            .filter { $0.hasPrefix("json_snapshot_") && $0.hasSuffix(".json") }
            .sorted()
    }

    /// The frame's `content` object as a mutable dictionary.
    static func content(_ name: String) throws -> [String: Any] {
        let data = try Data(contentsOf: directory.appendingPathComponent(name))
        let frame = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        return try XCTUnwrap(frame["content"] as? [String: Any])
    }

    static func decode(_ content: [String: Any]) throws -> PaneContentWire {
        let data = try JSONSerialization.data(withJSONObject: content)
        return try JSONDecoder().decode(PaneContentWire.self, from: data)
    }

    static func wire(_ name: String) throws -> PaneContentWire {
        try decode(try content(name))
    }

    /// The frame's interface version.
    static func version(_ name: String) throws -> UInt64 {
        let interface = try XCTUnwrap(try content(name)["interface"] as? [String: Any])
        return try XCTUnwrap((interface["version"] as? NSNumber)?.uint64Value)
    }

    static func payload(_ name: String) throws -> DescribedInterfacePayload {
        let interface = try XCTUnwrap(try content(name)["interface"])
        let data = try JSONSerialization.data(withJSONObject: interface)
        return try JSONDecoder().decode(DescribedInterfacePayload.self, from: data)
    }
}

final class DescribedInterfaceDecodeTests: XCTestCase {

    func testEveryGoldenFrameDecodesToADescribedInterfaceAtTheFramesVersion() throws {
        let names = try A2UIFixture.names()
        XCTAssertGreaterThanOrEqual(names.count, 11, "the golden frames are present")
        for name in names {
            guard case .describedInterface(let payload, _) = try A2UIFixture.wire(name) else {
                XCTFail("\(name) did not decode to .describedInterface")
                continue
            }
            XCTAssertEqual(payload.version, try A2UIFixture.version(name), name)
            XCTAssertEqual(payload.messages.count, 3, name)
        }
    }

    func testTheSameContentWithoutAnInterfaceDecodesToAJsonSnapshotWithTheSameValue() throws {
        for name in try A2UIFixture.names() {
            guard case .describedInterface(_, let value) = try A2UIFixture.wire(name) else {
                XCTFail("\(name) did not decode to .describedInterface")
                continue
            }
            var stripped = try A2UIFixture.content(name)
            stripped.removeValue(forKey: "interface")
            guard case .jsonSnapshot(let plain) = try A2UIFixture.decode(stripped) else {
                XCTFail("\(name) without interface did not decode to .jsonSnapshot")
                continue
            }
            XCTAssertEqual(plain, value, name)
        }
    }

    func testAGarbledInterfaceFallsBackToTheNativeJsonSnapshot() throws {
        let garbled: [(String, Any)] = [
            ("a string", "not an interface"),
            ("missing messages", ["version": 1]),
            ("missing version", ["messages": [String]()]),
            ("messages not an array", ["version": 1, "messages": "nope"]),
            ("null", NSNull()),
        ]
        for (label, interface) in garbled {
            var content = try A2UIFixture.content("json_snapshot_object.json")
            content["interface"] = interface
            guard case .jsonSnapshot = try A2UIFixture.decode(content) else {
                XCTFail("interface that is \(label) did not fall back to .jsonSnapshot")
                continue
            }
        }
    }

    func testDescribedInterfacesAtDifferentVersionsAreNotEqual() throws {
        let v1 = try A2UIFixture.wire("json_snapshot_forty_rows.json")
        let v2 = try A2UIFixture.wire("json_snapshot_forty_rows_one_changed.json")
        XCTAssertNotEqual(v1, v2)
        XCTAssertEqual(v1, try A2UIFixture.wire("json_snapshot_forty_rows.json"))
    }
}
