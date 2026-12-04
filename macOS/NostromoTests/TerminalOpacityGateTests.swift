import XCTest

// A terminal's `backgroundOpacity` setter does a full SwiftTerm refresh, and the pane wash publishes on every
// appearance change. The host asks `TerminalOpacityGate` before setting it, so only a real change of the
// translucent / opaque state reaches the terminal. (The test bundle cannot link SwiftTerm, so the gate is a
// pure type; the host's use of it is checked in `TerminalWashTests`.)
final class TerminalOpacityGateTests: XCTestCase {

    private func applications(for paneOpacities: [Double]) -> [Double] {
        var gate = TerminalOpacityGate()
        return paneOpacities.compactMap { gate.valueToApply(forPaneOpacity: $0) }
    }

    func testTheFirstPublicationIsApplied() {
        XCTAssertEqual(applications(for: [0.7]), [0])
        XCTAssertEqual(applications(for: [1]), [1])
    }

    func testADragOfPaneOpacityOrBackdropDimAppliesNothingAfterTheFirst() {
        // Backdrop dim publishes the same pane opacity again and again; a pane-opacity drag stays below 1.
        let dimDrag = Array(repeating: 0.7, count: 50)
        XCTAssertEqual(applications(for: dimDrag), [0])
        let opacityDrag = stride(from: 0.5, to: 0.99, by: 0.01).map { $0 }
        XCTAssertEqual(applications(for: opacityDrag), [0])
    }

    func testTheOpaqueStateChangingAppliesExactlyOnceEachWay() {
        // translucent ... Reduce Transparency on (opaque) ... off again
        XCTAssertEqual(applications(for: [0.7, 0.7, 1, 1, 1, 0.7, 0.7]), [0, 1, 0])
    }

    func testPaneOpacityReachingOneIsOpaqueForTheTerminal() {
        XCTAssertEqual(TerminalOpacityGate.terminalOpacity(forPaneOpacity: 0.99), 0)
        XCTAssertEqual(TerminalOpacityGate.terminalOpacity(forPaneOpacity: 1), 1)
    }
}
