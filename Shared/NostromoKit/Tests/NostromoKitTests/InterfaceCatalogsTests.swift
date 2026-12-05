// NostromoKit — InterfaceCatalogsTests.swift
//
// E-2: exactly two catalogs, exactly `List` and `KeyValueRow`. Nothing else can resolve.

import XCTest
@testable import NostromoKit

@MainActor
final class InterfaceCatalogsTests: XCTestCase {

    func testExactlyTheTwoCatalogIDs() {
        XCTAssertEqual(InterfaceCatalogs.all.map(\.id), [InterfaceCatalogsIDs.basic, InterfaceCatalogsIDs.instruments])
    }

    func testTheBasicCatalogHasOnlyList() {
        XCTAssertEqual(Set(InterfaceCatalogs.basic.components.keys), ["List"])
    }

    func testTheInstrumentsCatalogHasOnlyKeyValueRow() {
        XCTAssertEqual(Set(InterfaceCatalogs.instruments.components.keys), ["KeyValueRow"])
    }

    func testNoFunctionsAreRegisteredBeyondTheEngineIndex() {
        for catalog in InterfaceCatalogs.all {
            XCTAssertTrue(Set(catalog.functions.keys).isSubset(of: ["@index"]), "\(catalog.id): \(catalog.functions.keys)")
        }
    }
}
