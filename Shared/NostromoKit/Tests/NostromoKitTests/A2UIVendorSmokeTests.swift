// NostromoKit — A2UIVendorSmokeTests.swift
//
// Proof that the vendored A2UI package (Shared/A2UI) is linked and works: a basic-catalog surface
// processes, its bound text resolves, schema validation runs (so the `JSONSchema` resource bundle
// loaded) and, on macOS, `Surface` lays out. Upstream's own tests are not vendored; this is ours.

import XCTest
import SwiftUI
import A2UICore
import A2UISwiftUI
import BasicCatalogSwiftUI
#if os(macOS)
import AppKit
#endif
@testable import NostromoKit

private final class ErrorCollector: ActionHandling, @unchecked Sendable {
    private let lock = NSLock()
    private var collected: [String] = []

    var errors: [String] {
        lock.lock()
        defer { lock.unlock() }
        return collected
    }

    func handle(action: ResolvedAction, from surfaceID: String) {}

    func handle(error: RendererError, from surfaceID: String) {
        lock.lock()
        collected.append("\(surfaceID): \(error)")
        lock.unlock()
    }
}

@MainActor
final class A2UIVendorSmokeTests: XCTestCase {

    private let surfaceID = "s1"

    func testPinMatchesTheProtocolVersionTheBasicCatalogSpeaks() {
        XCTAssertEqual(A2UIPin.protocolVersion, A2UIProtocolVersion.v10.rawValue)
    }

    func testFixtureProcessesWithARootNodeAndNoErrors() throws {
        let rig = try process(lines: try fixtureLines())

        XCTAssertEqual(rig.errors.errors, [])
        let surface = try XCTUnwrap(rig.processor.surfaceGroupModel[surfaceID])
        XCTAssertNotNil(surface.rootNode)
    }

    func testBoundTextResolvesFromTheDataModel() throws {
        let rig = try process(lines: try fixtureLines())

        let surface = try XCTUnwrap(rig.processor.surfaceGroupModel[surfaceID])
        let root = try XCTUnwrap(surface.rootNode)
        XCTAssertEqual(root.type, "Column")
        let text = try XCTUnwrap(root.allChildNodes.first { $0.type == "Text" })
        XCTAssertEqual(text.string(for: "text"), "hello")
    }

    func testUnknownComponentIsReportedAsAnError() throws {
        var lines = try fixtureLines()
        lines[1] = update(components: #"[{"id": "root", "component": "NoSuchThing"}]"#)

        let rig = try process(lines: lines)

        XCTAssertGreaterThanOrEqual(rig.errors.errors.count, 1)
    }

    func testTextWithoutItsRequiredTextPropertyIsReportedAsAnError() throws {
        var lines = try fixtureLines()
        lines[1] = update(components: #"[{"id": "root", "component": "Text"}]"#)

        let rig = try process(lines: lines)

        XCTAssertGreaterThanOrEqual(rig.errors.errors.count, 1)
    }

    #if os(macOS)
    func testSurfaceHostedInAViewLaysOutWithNonzeroHeight() throws {
        let rig = try process(lines: try fixtureLines())
        let surface = try XCTUnwrap(rig.processor.surfaceGroupModel[surfaceID])

        let host = NSHostingView(rootView: Surface.makeWithBasicCatalogs(viewModel: surface))
        host.frame = NSRect(x: 0, y: 0, width: 300, height: 200)
        host.layoutSubtreeIfNeeded()

        XCTAssertGreaterThan(host.fittingSize.height, 0)
    }
    #endif

    // MARK: - Helpers

    private struct Rig {
        let processor: MessageProcessor
        let errors: ErrorCollector
    }

    private func process(lines: [String]) throws -> Rig {
        let errors = ErrorCollector()
        let processor = A2UIPin.makeBasicProcessor(actionHandler: errors)
        let parser = MessageParser()
        for line in lines {
            processor.process(message: try parser.parse(jsonString: line))
        }
        // `errors` is held by the returned rig: the processor keeps its handler weakly.
        return Rig(processor: processor, errors: errors)
    }

    private func fixtureLines() throws -> [String] {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .appendingPathComponent("Fixtures/A2UI/basic_text.jsonl")
        let text = try String(contentsOf: url, encoding: .utf8)
        let lines = text.split(separator: "\n").map(String.init)
        XCTAssertEqual(lines.count, 3, "createSurface, updateComponents, updateDataModel")
        return lines
    }

    private func update(components: String) -> String {
        #"{"version": "1.0", "updateComponents": {"surfaceId": "\#(surfaceID)", "components": \#(components)}}"#
    }
}
