// NostromoKit — DescribedInterfaceFixtureTests.swift
//
// E-1: every golden `json_snapshot_*` frame the daemon wrote (tests/fixtures/a2ui) processes through the
// pinned A2UI processor with our catalogs, with zero errors, and draws its rows in order. Also home to
// the helpers the other DescribedInterface tests share.

import XCTest
import A2UICore
import A2UISwiftUI
@testable import NostromoKit

enum DescribedFixtures {
    static let directory: URL = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()   // NostromoKitTests
        .deletingLastPathComponent()   // Tests
        .deletingLastPathComponent()   // NostromoKit
        .deletingLastPathComponent()   // Shared
        .deletingLastPathComponent()   // <repo>
        .appendingPathComponent("tests/fixtures/a2ui")

    static func frameNames() throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: directory.path)
            .filter { $0.hasPrefix("json_snapshot_") && $0.hasSuffix(".json") }
            .sorted()
    }

    static func payload(named name: String) throws -> DescribedInterfacePayload {
        let data = try Data(contentsOf: directory.appendingPathComponent(name))
        let frame = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let content = try XCTUnwrap(frame["content"] as? [String: Any])
        return try XCTUnwrap(DescribedInterfacePayload(jsonObject: try XCTUnwrap(content["interface"])), name)
    }

    /// The `key` / `value` pairs of the payload's `updateDataModel` message, in order.
    static func rows(of payload: DescribedInterfacePayload) throws -> [[String]] {
        let data = Data(payload.messages[2].utf8)
        let message = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        let update = try XCTUnwrap(message["updateDataModel"] as? [String: Any])
        let value = try XCTUnwrap(update["value"] as? [String: Any])
        let rows = try XCTUnwrap(value["rows"] as? [[String: String]])
        return rows.map { [$0["key"] ?? "", $0["value"] ?? ""] }
    }

    /// A payload in the daemon's shape for the given rows (version 1, surface id `pane-test`).
    static func makePayload(version: UInt64 = 1, rows: [[String]], componentsJSON: String? = nil) throws -> DescribedInterfacePayload {
        let rowObjects = rows.map { ["key": $0[0], "value": $0[1]] }
        let model = try JSONSerialization.data(withJSONObject: ["rows": rowObjects], options: [.sortedKeys])
        let modelText = String(decoding: model, as: UTF8.self)
        let basic = InterfaceCatalogsIDs.basic
        let instruments = InterfaceCatalogsIDs.instruments
        let components = componentsJSON ?? """
        [{"children":{"componentId":"row","path":"/rows"},"component":"List","id":"root"},\
        {"@catalogId":"\(instruments)","component":"KeyValueRow","id":"row","key":{"@path":"key"},"value":{"@path":"value"}}]
        """
        return DescribedInterfacePayload(version: version, messages: [
            #"{"createSurface":{"catalogId":"\#(basic)","surfaceId":"pane-test"},"version":"1.0"}"#,
            #"{"updateComponents":{"components":\#(components),"surfaceId":"pane-test"},"version":"1.0"}"#,
            #"{"updateDataModel":{"surfaceId":"pane-test","value":\#(modelText)},"version":"1.0"}"#,
        ])
    }

    /// The `KeyValueRow` nodes of a model, as `[key: nodeID]`.
    @MainActor
    static func rowNodeIDs(of model: DescribedInterfaceModel) -> [String: String] {
        var result: [String: String] = [:]
        for node in model.viewModel?.rootNode?.allChildNodes ?? [] where node.type == "KeyValueRow" {
            result[node.string(for: "key") ?? ""] = node.id
        }
        return result
    }
}

/// The two catalog ids as literals, so tests do not take them from the code under test.
enum InterfaceCatalogsIDs {
    static let basic = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"
    static let instruments = "https://github.com/thehammer/hudson/catalogs/instruments/v1/catalog.json"
}

@MainActor
final class DescribedInterfaceFixtureTests: XCTestCase {

    func testAllElevenGoldenFramesArePresent() throws {
        XCTAssertEqual(try DescribedFixtures.frameNames().count, 11)
    }

    func testEveryGoldenFrameProcessesWithZeroErrorsAndDrawsItsRowsInOrder() throws {
        for name in try DescribedFixtures.frameNames() {
            let payload = try DescribedFixtures.payload(named: name)
            let model = DescribedInterfaceModel()

            model.apply(payload)

            XCTAssertEqual(model.errorCount, 0, "\(name): errors")
            XCTAssertFalse(model.failed, name)
            let root = try XCTUnwrap(model.viewModel?.rootNode, "\(name): root")
            XCTAssertEqual(root.type, "List", name)
            let drawn = root.allChildNodes.filter { $0.type == "KeyValueRow" }
                .map { [$0.string(for: "key") ?? "<nil>", $0.string(for: "value") ?? "<nil>"] }
            XCTAssertEqual(drawn, try DescribedFixtures.rows(of: payload), "\(name): rows")
        }
    }

    func testThePayloadDecodesTheFrameInterfaceVersion() throws {
        XCTAssertEqual(try DescribedFixtures.payload(named: "json_snapshot_forty_rows.json").version, 1)
        XCTAssertEqual(try DescribedFixtures.payload(named: "json_snapshot_forty_rows_one_changed.json").version, 2)
    }
}
