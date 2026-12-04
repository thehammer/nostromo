// NostromoKit — KeyValueRowTests.swift
//
// E-3: `KeyValueRow` draws what it is given as typed: markdown, links and images are data. The view
// receives the exact strings, and its source uses only `Text(verbatim:)`.

import XCTest
@testable import NostromoKit

@MainActor
final class KeyValueRowTests: XCTestCase {

    func testValuesReachTheRowExactlyAsTyped() throws {
        let rows = [
            ["**bold**", "**bold** and _italic_"],
            ["link", "[a link](https://example.com)"],
            ["image", "![img](https://example.com/p.png)"],
            ["heading", "# not a heading\n- not a list"],
        ]
        let model = DescribedInterfaceModel()

        model.apply(try DescribedFixtures.makePayload(rows: rows))

        XCTAssertEqual(model.errorCount, 0)
        let drawn = (model.viewModel?.rootNode?.allChildNodes ?? []).filter { $0.type == "KeyValueRow" }
            .map { [$0.string(for: "key") ?? "<nil>", $0.string(for: "value") ?? "<nil>"] }
        XCTAssertEqual(drawn, rows)
    }

    func testTheSourceDrawsOnlyVerbatimText() throws {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()   // NostromoKitTests
            .deletingLastPathComponent()   // Tests
            .deletingLastPathComponent()   // package root
            .appendingPathComponent("Sources/NostromoKit/DescribedInterface/KeyValueRow.swift")
        let code = try String(contentsOf: url, encoding: .utf8)
            .split(separator: "\n", omittingEmptySubsequences: false)
            .filter { !$0.trimmingCharacters(in: .whitespaces).hasPrefix("//") }
            .joined(separator: "\n")

        XCTAssertTrue(code.contains("Text(verbatim:"))
        XCTAssertNil(code.range(of: #"\bText\((?!verbatim:)"#, options: .regularExpression), "a Text( without verbatim")
        for forbidden in ["AttributedString", "Link", "openURL", "LocalizedStringKey", "Markdown"] {
            XCTAssertFalse(code.contains(forbidden), forbidden)
        }
    }

    func testTheMetricsMatchTodaysLook() {
        XCTAssertEqual(KeyValueRowMetrics.mac,
                       KeyValueRowMetrics(fontSize: 11, verticalPadding: 2, horizontalPadding: 8, keyMinWidth: 80, scalesWithTextSize: false))
        XCTAssertEqual(KeyValueRowMetrics.iOS,
                       KeyValueRowMetrics(fontSize: 12, verticalPadding: 4, horizontalPadding: 12, keyMinWidth: 80, scalesWithTextSize: true))
    }
}
