// L5: the pane wrapper for a described interface runs in a real UIKit window on the phone: it applies a
// payload once per version and reports each applied version once, with the pane's tag and id; and the iOS
// row metrics follow the content size category (UIFontMetrics), which only exists on UIKit.

import XCTest
import SwiftUI
import UIKit
import NostromoKit
@testable import Nostromo

@MainActor
final class DescribedInterfacePaneViewTests: XCTestCase {

    private struct Report: Equatable { let tag: String; let paneId: String; let version: UInt64; let errors: Int }

    private func payload(version: UInt64, rows: [[String]]) -> DescribedInterfacePayload {
        let basic = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json"
        let instruments = "https://github.com/thehammer/hudson/catalogs/instruments/v1/catalog.json"
        let model = rows.map { #"{"key":"\#($0[0])","value":"\#($0[1])"}"# }.joined(separator: ",")
        return DescribedInterfacePayload(version: version, messages: [
            #"{"createSurface":{"catalogId":"\#(basic)","surfaceId":"pane-t"},"version":"1.0"}"#,
            #"{"updateComponents":{"components":[{"children":{"componentId":"row","path":"/rows"},"component":"List","id":"root"},{"@catalogId":"\#(instruments)","component":"KeyValueRow","id":"row","key":{"@path":"key"},"value":{"@path":"value"}}],"surfaceId":"pane-t"},"version":"1.0"}"#,
            #"{"updateDataModel":{"surfaceId":"pane-t","value":{"rows":[\#(model)]}},"version":"1.0"}"#,
        ])
    }

    private final class Box: ObservableObject {
        @Published var payload: DescribedInterfacePayload
        init(_ payload: DescribedInterfacePayload) { self.payload = payload }
    }

    private struct Host: View {
        @ObservedObject var box: Box
        let report: (String, String, UInt64, Int) -> Void
        var body: some View {
            DescribedInterfacePaneView(tag: "notes-1", paneId: "notes", payload: box.payload,
                                       report: report) { Text("native list") }
        }
    }

    private func spin(until condition: () -> Bool) async {
        for _ in 0..<100 where !condition() { try? await Task.sleep(nanoseconds: 50_000_000) }
        try? await Task.sleep(nanoseconds: 100_000_000)
    }

    func testEachAppliedVersionIsReportedOnceWithTheTagAndPaneId() async {
        var reports: [Report] = []
        let box = Box(payload(version: 1, rows: [["a", "1"]]))
        let host = UIHostingController(rootView: Host(box: box) { tag, paneId, version, errors in
            reports.append(Report(tag: tag, paneId: paneId, version: version, errors: errors))
        })
        let window = UIWindow(frame: CGRect(x: 0, y: 0, width: 390, height: 844))
        window.rootViewController = host
        window.makeKeyAndVisible()
        defer { window.isHidden = true }

        await spin { reports.count >= 1 }
        XCTAssertEqual(reports, [Report(tag: "notes-1", paneId: "notes", version: 1, errors: 0)])

        // The same payload again changes nothing and reports nothing.
        box.payload = payload(version: 1, rows: [["a", "1"]])
        await spin { false }
        XCTAssertEqual(reports.count, 1)

        box.payload = payload(version: 2, rows: [["a", "2"]])
        await spin { reports.count >= 2 }
        XCTAssertEqual(reports.last, Report(tag: "notes-1", paneId: "notes", version: 2, errors: 0))
        XCTAssertEqual(reports.count, 2)
    }

    func testTheIOSMetricsFollowTheContentSizeCategory() {
        XCTAssertTrue(KeyValueRowMetrics.iOS.scalesWithTextSize)
        let base = KeyValueRowMetrics.iOS.fontSize
        func scaled(_ category: UIContentSizeCategory) -> CGFloat {
            UIFontMetrics(forTextStyle: .caption1)
                .scaledValue(for: base, compatibleWith: UITraitCollection(preferredContentSizeCategory: category))
        }
        XCTAssertGreaterThan(scaled(.accessibilityExtraLarge), scaled(.large))
    }
}
