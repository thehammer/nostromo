// NostromoKit — DescribedInterfaceRefusalTests.swift
//
// E-2: an interface naming anything outside the two registered catalogs counts an error and the view
// draws its fallback. Schema validation runs (a row missing `key` is an error).

import XCTest
import SwiftUI
@testable import NostromoKit

@MainActor
final class DescribedInterfaceRefusalTests: XCTestCase {

    private func objectPayload() throws -> DescribedInterfacePayload {
        try DescribedFixtures.payload(named: "json_snapshot_object.json")
    }

    private func replacing(_ target: String, with replacement: String, in payload: DescribedInterfacePayload) -> DescribedInterfacePayload {
        var messages = payload.messages
        XCTAssertTrue(messages[1].contains(target), "fixture no longer contains \(target)")
        messages[1] = messages[1].replacingOccurrences(of: target, with: replacement)
        return DescribedInterfacePayload(version: payload.version, messages: messages)
    }

    private func assertRefused(_ payload: DescribedInterfacePayload, file: StaticString = #filePath, line: UInt = #line) {
        let model = DescribedInterfaceModel()
        model.apply(payload)
        XCTAssertGreaterThanOrEqual(model.errorCount, 1, file: file, line: line)
        XCTAssertTrue(model.failed, file: file, line: line)
        XCTAssertTrue(DescribedInterfaceView<EmptyView>.drawsFallback(model), file: file, line: line)
    }

    func testAnImageInPlaceOfTheRowIsRefused() throws {
        assertRefused(replacing(#""component":"KeyValueRow""#, with: #""component":"Image""#, in: try objectPayload()))
    }

    func testABasicTextInPlaceOfTheRowIsRefused() throws {
        assertRefused(replacing(#""component":"KeyValueRow""#, with: #""component":"Text""#, in: try objectPayload()))
    }

    func testABasicTextRoutedToTheBasicCatalogIsRefused() throws {
        let noRoute = replacing(#""@catalogId":"\#(InterfaceCatalogsIDs.instruments)","#, with: "", in: try objectPayload())
        assertRefused(replacing(#""component":"KeyValueRow""#, with: #""component":"Text""#, in: noRoute))
    }

    func testARowMissingItsKeyIsRefused() throws {
        assertRefused(replacing(#""key":{"@path":"key"},"#, with: "", in: try objectPayload()))
    }

    func testAMessageThatDoesNotParseIsOneErrorAndTheFallback() {
        let model = DescribedInterfaceModel()
        model.apply(DescribedInterfacePayload(version: 1, messages: ["{", "{}", "{}"]))
        XCTAssertGreaterThanOrEqual(model.errorCount, 1)
        XCTAssertTrue(DescribedInterfaceView<EmptyView>.drawsFallback(model))
    }

    func testAPayloadWithTheWrongNumberOfMessagesIsOneErrorAndTheFallback() {
        let model = DescribedInterfaceModel()
        model.apply(DescribedInterfacePayload(version: 1, messages: []))
        XCTAssertEqual(model.errorCount, 1)
        XCTAssertTrue(DescribedInterfaceView<EmptyView>.drawsFallback(model))
    }

    func testAGoodInterfaceDrawsNoFallbackAndNothingYetDrawsTheFallback() throws {
        let model = DescribedInterfaceModel()
        XCTAssertTrue(DescribedInterfaceView<EmptyView>.drawsFallback(model), "never blank before the first version")
        model.apply(try objectPayload())
        XCTAssertFalse(DescribedInterfaceView<EmptyView>.drawsFallback(model))
    }
}
