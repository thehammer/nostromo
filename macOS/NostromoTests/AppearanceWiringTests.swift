import XCTest
import AppKit

// Which wash each pane body gets (docs/prds/sidebar-appearance.md, slice 2 item 7 and "What every pane owes
// under translucency"). The REPL is a transcript; the Mother queue, Teri, Fred and the tracker are lists;
// everything else (diffs, code, markdown, tickets, the PR overview and other daemon-pushed content) is a
// document; a terminal host installs its own wash. Every leaf gets exactly one.

final class AppearanceWiringTests: XCTestCase {

    private func focusView() -> DynamicFocusView {
        let focus = Focus(id: "1a2b3c4d-aaaa", agentTag: "cody", projectPath: "/tmp/appearance-wiring", isBuiltIn: false)
        return DynamicFocusView(focus: focus, windowId: "appearance-wiring-\(UUID().uuidString.prefix(6))")
    }

    func testTheReplIsATranscript() {
        XCTAssertEqual(DynamicFocusView.washKind(forPaneId: "repl"), .transcript)
    }

    func testTheNativeListPanesAreLists() {
        for id in ["mother_queue", "teri_surface", "fred_hud", "tracker"] {
            XCTAssertEqual(DynamicFocusView.washKind(forPaneId: id), .list, id)
        }
    }

    func testEverythingElseIsADocument() {
        for id in ["queue-test", "diff-1", "doc", "ticket", "pr_list", "unknown"] {
            XCTAssertEqual(DynamicFocusView.washKind(forPaneId: id), .document, id)
        }
    }

    func testALeafGetsOneWashAtItsBack() throws {
        let leaf = try XCTUnwrap(focusView().makeLeafView(paneId: "queue-test", reusing: nil) as? PaneContentNSView)
        let washes = leaf.subviews.compactMap { $0 as? PaneWashView }
        XCTAssertEqual(washes.count, 1)
        XCTAssertTrue(leaf.subviews.first === washes.first, "the wash is the back-most subview")
        XCTAssertEqual(washes.first?.kind, .document)
    }

    func testAReusedLeafIsNotGivenASecondWash() throws {
        let view = focusView()
        let first = try XCTUnwrap(view.makeLeafView(paneId: "queue-test", reusing: nil) as? PaneContentNSView)
        let again = view.makeLeafView(paneId: "queue-test", reusing: first)
        XCTAssertTrue(again === first)
        XCTAssertEqual(first.subviews.compactMap { $0 as? PaneWashView }.count, 1)
    }
}
