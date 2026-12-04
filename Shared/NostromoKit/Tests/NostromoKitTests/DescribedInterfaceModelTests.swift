// NostromoKit — DescribedInterfaceModelTests.swift
//
// E-6: the model applies only the data model when the structure is unchanged, builds a new processor
// when it is not, and reports (version, errors) once per applied version.

import XCTest
@testable import NostromoKit

@MainActor
final class DescribedInterfaceModelTests: XCTestCase {

    func testAnIdenticalStructureProcessesOnlyTheDataModel() throws {
        let model = DescribedInterfaceModel()
        model.apply(try DescribedFixtures.makePayload(version: 1, rows: [["a", "1"], ["b", "2"]]))
        let processor = try XCTUnwrap(model.processorIdentity)
        let surface = try XCTUnwrap(model.viewModel)

        model.apply(try DescribedFixtures.makePayload(version: 2, rows: [["a", "1"], ["b", "3"]]))

        XCTAssertEqual(model.processorIdentity, processor, "the processor survives")
        XCTAssertTrue(model.viewModel === surface, "the surface survives")
        let values = (model.viewModel?.rootNode?.allChildNodes ?? []).map { $0.string(for: "value") }
        XCTAssertEqual(values, ["1", "3"])
        XCTAssertEqual(model.errorCount, 0)
    }

    func testDifferentComponentsMakeANewProcessor() throws {
        let model = DescribedInterfaceModel()
        model.apply(try DescribedFixtures.makePayload(version: 1, rows: [["a", "1"]]))
        let first = try XCTUnwrap(model.processorIdentity)
        let other = """
        [{"children":{"componentId":"r2","path":"/rows"},"component":"List","id":"root"},\
        {"@catalogId":"\(InterfaceCatalogsIDs.instruments)","component":"KeyValueRow","id":"r2","key":{"@path":"key"},"value":{"@path":"value"}}]
        """

        model.apply(try DescribedFixtures.makePayload(version: 2, rows: [["a", "1"]], componentsJSON: other))

        XCTAssertNotEqual(model.processorIdentity, first)
        XCTAssertEqual(model.errorCount, 0)
        XCTAssertNotNil(model.viewModel?.rootNode)
    }

    func testOnAppliedFiresOncePerVersionWithItsErrorCount() throws {
        let model = DescribedInterfaceModel()
        var applied: [[UInt64]] = []
        model.onApplied = { applied.append([$0, UInt64($1)]) }
        let v1 = try DescribedFixtures.makePayload(version: 1, rows: [["a", "1"]])

        model.apply(v1)
        model.apply(v1)   // the same frame again: nothing new was applied
        model.apply(try DescribedFixtures.makePayload(version: 2, rows: [["a", "2"]]))

        XCTAssertEqual(applied, [[1, 0], [2, 0]])
    }

    func testErrorsAreCountedPerVersionAndClearWhenTheNextVersionIsGood() throws {
        let model = DescribedInterfaceModel()
        let bad = """
        [{"children":{"componentId":"row","path":"/rows"},"component":"List","id":"root"},\
        {"component":"Image","id":"row","url":"https://example.com/x.png"}]
        """
        model.apply(try DescribedFixtures.makePayload(version: 1, rows: [["a", "1"]], componentsJSON: bad))
        XCTAssertTrue(model.failed)

        model.apply(try DescribedFixtures.makePayload(version: 2, rows: [["a", "1"]]))

        XCTAssertFalse(model.failed)
        XCTAssertEqual(model.appliedVersion, 2)
    }
}
