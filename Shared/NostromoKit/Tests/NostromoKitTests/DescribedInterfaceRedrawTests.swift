// NostromoKit — DescribedInterfaceRedrawTests.swift
//
// E-5: in a 40-row interface, a change to one value redraws only that row, whether the daemon sends a
// whole-model replacement or a path update. The figures are printed (the PR records them), and the
// spike's card is measured the same way with a counting text component.
//
// The hosting view has a set frame and is never shown; layout is driven explicitly.

#if os(macOS)
import XCTest
import SwiftUI
import AppKit
import A2UICore
import A2UIJSON
import A2UISwiftUI
import BasicCatalog
import BasicCatalogSwiftUI
import JSONSchema
@testable import NostromoKit

private final class ErrorLog: ActionHandling, @unchecked Sendable {
    var count = 0
    func handle(action: ResolvedAction, from surfaceID: String) {}
    func handle(error: RendererError, from surfaceID: String) { MainActor.assumeIsolated { count += 1 } }
}

@MainActor
private func settle(_ host: NSView) {
    host.layoutSubtreeIfNeeded()
    host.displayIfNeeded()
    host.layoutSubtreeIfNeeded()
}

@MainActor
private func host<V: View>(_ view: V) -> NSHostingView<V> {
    let host = NSHostingView(rootView: view)
    host.frame = NSRect(x: 0, y: 0, width: 400, height: 2000)   // tall enough for all 40 rows
    settle(host)
    return host
}

@MainActor
final class DescribedInterfaceRedrawTests: XCTestCase {

    override func setUp() {
        KeyValueRowProbe.counts = [:]
        KeyValueRowProbe.enabled = true
    }

    override func tearDown() {
        KeyValueRowProbe.enabled = false
        KeyValueRowProbe.printChanges = false
        KeyValueRowProbe.counts = [:]
    }

    private func countsByKey(_ ids: [String: String]) -> [String: Int] {
        ids.mapValues { KeyValueRowProbe.counts[$0] ?? 0 }
    }

    private func assertOnlyK17Grew(before: [String: Int], after: [String: Int], file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(after.count, 40, file: file, line: line)
        for (key, n0) in before {
            XCTAssertEqual(after[key], key == "k17" ? n0 + 1 : n0, "row \(key)", file: file, line: line)
        }
    }

    func testWholeModelReplacementRedrawsOnlyTheChangedRow() throws {
        let model = DescribedInterfaceModel()
        model.apply(try DescribedFixtures.payload(named: "json_snapshot_forty_rows.json"))
        KeyValueRowProbe.printChanges = true
        let hosting = host(DescribedInterfaceView(model: model, metrics: .mac, fallback: { Text("fallback") }))
        KeyValueRowProbe.printChanges = false
        let ids = DescribedFixtures.rowNodeIDs(of: model)
        XCTAssertEqual(ids.count, 40, "all 40 rows materialised")
        let n0 = countsByKey(ids)
        XCTAssertTrue(n0.values.allSatisfy { $0 >= 1 })
        print("REDRAW first-appearance counts per row (whole-model test): \(n0.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }.joined(separator: " "))")

        let processor = try XCTUnwrap(model.processorIdentity)
        model.apply(try DescribedFixtures.payload(named: "json_snapshot_forty_rows_one_changed.json"))
        settle(hosting)

        XCTAssertEqual(model.processorIdentity, processor)
        XCTAssertEqual(DescribedFixtures.rowNodeIDs(of: model), ids, "row identities are stable")
        let n1 = countsByKey(ids)
        print("REDRAW after whole-model replacement: \(n1.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }.joined(separator: " "))")
        assertOnlyK17Grew(before: n0, after: n1)
    }

    func testAPathUpdateRedrawsOnlyTheChangedRow() throws {
        let payload = try DescribedFixtures.payload(named: "json_snapshot_forty_rows.json")
        let errors = ErrorLog()
        let processor = MessageProcessor(catalogs: InterfaceCatalogs.all, actionHandler: errors)
        let parser = MessageParser()
        for text in payload.messages { processor.process(message: try parser.parse(jsonString: text)) }
        let surface = try XCTUnwrap(processor.surfaceGroupModel.surfacesMap.values.first)
        let hosting = host(Surface(viewModel: surface, catalogs: InterfaceCatalogs.all).environment(\.keyValueRowMetrics, .mac))
        var ids: [String: String] = [:]
        for node in surface.rootNode?.allChildNodes ?? [] where node.type == "KeyValueRow" { ids[node.string(for: "key") ?? ""] = node.id }
        XCTAssertEqual(ids.count, 40)
        let n0 = countsByKey(ids)

        let update = #"{"version":"1.0","updateDataModel":{"surfaceId":"\#(surface.surfaceID)","path":"/rows/17/value","value":"changed"}}"#
        processor.process(message: try parser.parse(jsonString: update))
        settle(hosting)

        XCTAssertEqual(errors.count, 0)
        let n1 = countsByKey(ids)
        print("REDRAW after path update /rows/17/value: \(n1.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }.joined(separator: " "))")
        assertOnlyK17Grew(before: n0, after: n1)
        withExtendedLifetime(processor) {}
    }

    // MARK: - The spike's card

    func testTheSpikeCardCountsOnlyTheChangingValue() throws {
        SpikeProbe.counts = [:]
        let catalog = Self.spikeCatalog()
        let errors = ErrorLog()
        let processor = MessageProcessor(catalogs: [catalog], actionHandler: errors)
        let parser = MessageParser()
        for text in Self.spikeMessages(catalogID: catalog.id) { processor.process(message: try parser.parse(jsonString: text)) }
        let surface = try XCTUnwrap(processor.surfaceGroupModel.surfacesMap["card"])
        XCTAssertNotNil(surface.rootNode)
        let hosting = host(Surface(viewModel: surface, catalogs: [catalog]))
        let n0 = SpikeProbe.counts
        print("SPIKE CARD first-appearance counts: \(n0.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }.joined(separator: " ")) errors=\(errors.count)")
        XCTAssertEqual(Set(n0.keys), ["dl_v", "lat_v", "cl_v", "up_v"])

        for i in 1...60 {
            let update = #"{"version":"1.0","updateDataModel":{"surfaceId":"card","path":"/download","value":\#(220 + i)}}"#
            processor.process(message: try parser.parse(jsonString: update))
            settle(hosting)
        }

        let n1 = SpikeProbe.counts
        print("SPIKE CARD counts after 60 updates of /download: \(n1.sorted { $0.key < $1.key }.map { "\($0.key)=\($0.value)" }.joined(separator: " "))")
        for unchanged in ["lat_v", "cl_v", "up_v"] {
            XCTAssertEqual(n1[unchanged], n0[unchanged], unchanged)
        }
        XCTAssertGreaterThan(n1["dl_v"] ?? 0, n0["dl_v"] ?? 0)
        withExtendedLifetime(processor) {}
    }

    private static func spikeCatalog() -> Catalog<ComponentImplementation> {
        let common = "https://a2ui.org/specification/v1_0/common_types.json#/$defs/"
        let json = """
        {"properties":{"@accessibility":{"$ref":"\(common)AccessibilityAttributes"},"@catalogId":{"type":"string"},
        "component":{"const":"ProbeText"},"id":{"$ref":"\(common)ComponentId"},"weight":{"type":"number"},
        "text":{"$ref":"\(common)DynamicString"}},
        "required":["component","text"],"type":"object","unevaluatedProperties":false}
        """
        let schema = try! Schema(instance: json, remoteSchemas: A2UICommonSchema.allSchemas)
        let probe = ComponentImplementation(api: AnyComponentAPI(name: "ProbeText", schema: schema)) { node in
            SpikeProbeText(node: node)
        }
        let stock = BasicCatalogImplementation.makeCatalog(version: .v10)
        let basics = BasicCatalogImplementation.v10Components.filter { ["Card", "Column", "Row", "Text"].contains($0.name) }
        return Catalog(id: "test://spike-card", protocolVersion: .v10, components: basics + [probe],
                       functions: Array(stock.functions.values))
    }

    private static func spikeMessages(catalogID: String) -> [String] {
        [
            #"{"version":"1.0","createSurface":{"surfaceId":"card","catalogId":"\#(catalogID)"}}"#,
            #"""
            {"version":"1.0","updateComponents":{"surfaceId":"card","components":[{"id":"root","component":"Card","child":"col"},{"id":"col","component":"Column","children":["title","dl_row","lat_row","cl_row","up_row"],"align":"stretch"},{"id":"title","component":"Text","text":"### Network status"},{"id":"dl_row","component":"Row","children":["dl_l","dl_v"],"align":"center","justify":"spaceBetween"},{"id":"dl_l","component":"Text","text":"Download","variant":"caption"},{"id":"dl_v","component":"ProbeText","text":{"@call":"formatString","args":{"value":"${formatNumber(value: ${/download}, decimals: 1)} Mbps"}}},{"id":"lat_row","component":"Row","children":["lat_l","lat_v"],"align":"center","justify":"spaceBetween"},{"id":"lat_l","component":"Text","text":"Latency","variant":"caption"},{"id":"lat_v","component":"ProbeText","text":{"@call":"formatString","args":{"value":"${/latency} ms"}}},{"id":"cl_row","component":"Row","children":["cl_l","cl_v"],"align":"center","justify":"spaceBetween"},{"id":"cl_l","component":"Text","text":"Clients","variant":"caption"},{"id":"cl_v","component":"ProbeText","text":{"@call":"formatString","args":{"value":"${/clients}"}}},{"id":"up_row","component":"Row","children":["up_l","up_v"],"align":"center","justify":"spaceBetween"},{"id":"up_l","component":"Text","text":"Uptime","variant":"caption"},{"id":"up_v","component":"ProbeText","text":{"@call":"formatString","args":{"value":"${/uptime}"}}}]}}
            """#,
            #"{"version":"1.0","updateDataModel":{"surfaceId":"card","value":{"download":220.0,"latency":14,"clients":42,"uptime":"14d 3h"}}}"#,
        ]
    }
}

private enum SpikeProbe {
    nonisolated(unsafe) static var counts: [String: Int] = [:]
    static func hit(_ id: String) { counts[id, default: 0] += 1 }
}

private struct SpikeProbeText: View {
    let node: Node

    var body: some View {
        let _ = SpikeProbe.hit(node.id)
        Text(verbatim: node.string(for: "text") ?? "")
    }
}
#endif
