// NostromoKit — DescribedInterfaceWireDecodeTests.swift
//
// A `json_snapshot` frame's `content` decodes to `.describedInterface` when it carries a well-formed
// `interface`, and to `.jsonSnapshot` (as before) when it carries none or a garbled one.

import XCTest
@testable import NostromoKit

final class DescribedInterfaceWireDecodeTests: XCTestCase {

    private func content(named name: String, mutate: (inout [String: Any]) -> Void = { _ in }) throws -> PaneContentWire {
        let data = try Data(contentsOf: DescribedFixtures.directory.appendingPathComponent(name))
        let frame = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        var content = try XCTUnwrap(frame["content"] as? [String: Any])
        mutate(&content)
        let bytes = try JSONSerialization.data(withJSONObject: content)
        return try JSONDecoder().decode(PaneContentWire.self, from: bytes)
    }

    func testEveryFixtureFrameDecodesToADescribedInterfaceWithTheFramesVersion() throws {
        let names = try DescribedFixtures.frameNames()
        XCTAssertFalse(names.isEmpty)
        for name in names {
            let expected = try DescribedFixtures.payload(named: name)
            guard case .describedInterface(let payload, _) = try content(named: name) else {
                return XCTFail("\(name) did not decode to .describedInterface")
            }
            XCTAssertEqual(payload.version, expected.version, name)
            XCTAssertEqual(payload, expected, name)
        }
    }

    func testWithoutInterfaceItDecodesToTheNativeListWithAnEqualValue() throws {
        for name in try DescribedFixtures.frameNames() {
            guard case .describedInterface(_, let value) = try content(named: name) else {
                return XCTFail("\(name) did not decode to .describedInterface")
            }
            let plain = try content(named: name) { $0.removeValue(forKey: "interface") }
            guard case .jsonSnapshot(let plainValue) = plain else {
                return XCTFail("\(name) without interface did not decode to .jsonSnapshot")
            }
            XCTAssertEqual(PaneContentWire.jsonSnapshot(plainValue), .jsonSnapshot(value), name)
        }
    }

    func testAGarbledInterfaceFallsBackToTheNativeList() throws {
        let garbled: [Any] = ["nope", 7, ["version": "x"], ["version": 1], ["version": 1, "messages": "no"],
                              ["messages": []], NSNull()]
        for bad in garbled {
            let decoded = try content(named: "json_snapshot_object.json") { $0["interface"] = bad }
            guard case .jsonSnapshot = decoded else {
                return XCTFail("interface \(bad) did not fall back to .jsonSnapshot")
            }
        }
    }

    func testEqualityDistinguishesVersions() throws {
        let a = try DescribedFixtures.payload(named: "json_snapshot_object.json")
        let b = DescribedInterfacePayload(version: a.version + 1, messages: a.messages)
        XCTAssertEqual(PaneContentWire.describedInterface(a, value: "x"), .describedInterface(a, value: "x"))
        XCTAssertNotEqual(PaneContentWire.describedInterface(a, value: "x"), .describedInterface(b, value: "x"))
        XCTAssertNotEqual(PaneContentWire.describedInterface(a, value: "x"), .jsonSnapshot("x"))
    }

    func testTheTabLabelIsInterface() throws {
        let payload = try DescribedFixtures.payload(named: "json_snapshot_object.json")
        XCTAssertEqual(
            TabPlan.fallbackLabel(paneId: "notes", content: .describedInterface(payload, value: "x")), "Interface")
    }
}
