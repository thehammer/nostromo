import XCTest
import AppKit
import NostromoKit

// What a pane does with a described interface: holds the renderer state at the frame's version,
// applies each version once, fails visibly on an interface it cannot draw, never takes keyboard
// focus, and lets go when the pane stops being a described interface.

@MainActor
final class DescribedInterfacePaneTests: XCTestCase {

    private func push(_ pane: PaneContentNSView, _ content: PaneContentWire) {
        pane.update(content: content, freshness: nil)
    }

    private func makePane() -> (PaneContentNSView, () -> [(UInt64, Int)]) {
        let pane = PaneContentNSView()
        var applied: [(UInt64, Int)] = []
        pane.describedInterfaceModel.onApplied = { applied.append(($0, $1)) }
        return (pane, { applied })
    }

    func testPaneHoldsTheInterfaceAtTheFramesVersion() throws {
        let (pane, applied) = makePane()
        push(pane, try A2UIFixture.wire("json_snapshot_object.json"))
        let version = try A2UIFixture.version("json_snapshot_object.json")
        XCTAssertEqual(pane.describedInterfaceModel.appliedVersion, version)
        XCTAssertFalse(pane.describedInterfaceModel.failed)
        XCTAssertEqual(applied().count, 1)
    }

    func testTheSameFrameTwiceAppliesOnce() throws {
        let (pane, applied) = makePane()
        push(pane, try A2UIFixture.wire("json_snapshot_object.json"))
        push(pane, try A2UIFixture.wire("json_snapshot_object.json"))
        XCTAssertEqual(applied().count, 1)
    }

    func testANewVersionWithTheSameStructureIsApplied() throws {
        let (pane, applied) = makePane()
        push(pane, try A2UIFixture.wire("json_snapshot_forty_rows.json"))
        push(pane, try A2UIFixture.wire("json_snapshot_forty_rows_one_changed.json"))
        XCTAssertEqual(applied().count, 2)
        XCTAssertEqual(pane.describedInterfaceModel.appliedVersion,
                       try A2UIFixture.version("json_snapshot_forty_rows_one_changed.json"))
        XCTAssertFalse(pane.describedInterfaceModel.failed)
    }

    func testAComponentTheCatalogDoesNotKnowFailsVisibly() throws {
        let good = try A2UIFixture.payload("json_snapshot_object.json")
        var messages = good.messages
        messages[1] = messages[1]
            .replacingOccurrences(of: "\"component\":\"KeyValueRow\"", with: "\"component\":\"Image\"")
            .replacingOccurrences(of: "\"component\":\"List\"", with: "\"component\":\"Image\"")
        XCTAssertNotEqual(messages[1], good.messages[1], "the fixture's component types were replaced")
        let bad = DescribedInterfacePayload(version: good.version, messages: messages)

        let (pane, _) = makePane()
        push(pane, .describedInterface(bad, value: .object([:])))
        XCTAssertTrue(pane.describedInterfaceModel.failed)
        XCTAssertGreaterThan(pane.describedInterfaceModel.errorCount, 0)
    }

    func testUpdatingTheContentDoesNotMakeTheInterfaceFirstResponder() throws {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 300, height: 200),
                              styleMask: [.borderless], backing: .buffered, defer: true)
        let pane = PaneContentNSView()
        window.contentView = pane
        let before = window.firstResponder
        push(pane, try A2UIFixture.wire("json_snapshot_object.json"))
        push(pane, try A2UIFixture.wire("json_snapshot_forty_rows.json"))
        XCTAssertTrue(window.firstResponder === before, "a described interface never takes keyboard focus")
    }

    func testMovingToAPlainSnapshotClearsTheInterface() throws {
        let (pane, _) = makePane()
        push(pane, try A2UIFixture.wire("json_snapshot_object.json"))
        XCTAssertNotNil(pane.describedInterfaceModel.appliedVersion)

        var plain = try A2UIFixture.content("json_snapshot_object.json")
        plain.removeValue(forKey: "interface")
        push(pane, try A2UIFixture.decode(plain))
        XCTAssertNil(pane.describedInterfaceModel.appliedVersion)
        XCTAssertNil(pane.describedInterfaceModel.viewModel)
    }
}
