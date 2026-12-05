import XCTest

// Source scan: the described interface draws on the pane's own background (or the host's wash).
// The `.describedInterface` branch of PaneContentView must not paint a fill of its own.

final class DescribedInterfaceNoPaneFillSourceTests: XCTestCase {

    private func branchBody() throws -> String {
        let url = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()  // NostromoTests
            .deletingLastPathComponent()  // macOS
            .appendingPathComponent("Nostromo/UI/Views/PaneContentView.swift")
        let source = try String(contentsOf: url, encoding: .utf8)
        let start = try XCTUnwrap(source.range(of: "case .describedInterface"), "the branch exists")
        let rest = source[start.upperBound...]
        // The branch ends where the next sibling `case .` begins.
        let end = rest.range(of: "case .")?.lowerBound ?? rest.endIndex
        return String(rest[..<end])
    }

    func testDescribedInterfaceBranchPaintsNoBackgroundOrColorFill() throws {
        let body = try branchBody()
        XCTAssertFalse(body.isEmpty)
        XCTAssertFalse(body.contains(".background("), "no background on the described interface")
        XCTAssertFalse(body.contains("Color("), "no Color fill")
        XCTAssertFalse(body.contains("Color.black"), "no black fill")
        XCTAssertFalse(body.contains("Color.white"), "no white fill")
    }
}
