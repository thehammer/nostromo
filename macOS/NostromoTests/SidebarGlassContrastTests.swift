import XCTest
import AppKit

// The unpinned panel is glass under a dark scrim. Whatever the panes beneath draw, row labels must keep
// 4.5:1 and the leading bars 3:1. The worst case is the brightest backdrop a pane draws
// (`SidebarGlass.worstCaseBackdrop`); the scrim (`Theme.bgBar` at `scrimAlpha`) sits over it, then the
// row's own fill over that. `scrimAlpha` must be the smallest step of 0.50...0.95 (steps of 0.05) that passes.

final class SidebarGlassContrastTests: XCTestCase {

    private func rgb(_ c: NSColor) -> (Double, Double, Double, Double) {
        let s = c.usingColorSpace(.sRGB) ?? c
        return (Double(s.redComponent), Double(s.greenComponent), Double(s.blueComponent), Double(s.alphaComponent))
    }

    /// `top` (with its own alpha) over opaque `bottom`.
    private func over(_ top: NSColor, _ bottom: NSColor) -> NSColor {
        let t = rgb(top), b = rgb(bottom)
        let a = t.3
        return NSColor(srgbRed: t.0 * a + b.0 * (1 - a), green: t.1 * a + b.1 * (1 - a),
                       blue: t.2 * a + b.2 * (1 - a), alpha: 1)
    }

    private func surface(scrimAlpha: Double, fill: NSColor?) -> NSColor {
        let scrim = over(Theme.bgBar.withAlphaComponent(CGFloat(scrimAlpha)), SidebarGlass.worstCaseBackdrop)
        guard let fill else { return scrim }
        return over(fill, scrim)
    }

    private struct Row { let name: String; let fill: NSColor? }

    private var plain: Row { Row(name: "plain", fill: NavRowHighlight.style(isActive: false, isBlocking: false).fill) }
    private var active: Row { Row(name: "active", fill: NavRowHighlight.style(isActive: true, isBlocking: false).fill) }
    private var blocking: Row { Row(name: "blocking", fill: NavRowHighlight.style(isActive: false, isBlocking: true).fill) }

    /// Every (description, ratio, required) at `alpha`.
    private func checks(at alpha: Double) -> [(String, Double, Double)] {
        var out: [(String, Double, Double)] = []
        func add(_ what: String, _ fg: NSColor, _ row: Row, _ need: Double) {
            let bg = surface(scrimAlpha: alpha, fill: row.fill)
            out.append(("\(what) on \(row.name) row", TerminalChromeModel.contrastRatio(fg, bg), need))
        }
        add("white label", .white, active, 4.5)
        for row in [plain, blocking] {
            add("navRepoColor", Theme.navRepoColor, row, 4.5)
            add("fgMuted", Theme.fgMuted, row, 4.5)
        }
        let bars: [(String, NSColor)] = [("cornflower bar", Theme.cornflower), ("waitingPillText bar", Theme.waitingPillText),
                                         ("focusMark", Theme.focusMark), ("focusMarkProblem", Theme.focusMarkProblem)]
        for (name, color) in bars {
            for row in [plain, active, blocking] { add(name, color, row, 3.0) }
        }
        add("needsYouNow bar", Theme.needsYouNow, blocking, 3.0)
        return out
    }

    private func failures(at alpha: Double) -> [String] {
        checks(at: alpha).filter { $0.1 < $0.2 }.map { "\($0.0): \(String(format: "%.2f", $0.1)) < \($0.2)" }
    }

    func testEveryLabelAndBarKeepsItsContrastOverTheWorstBackdropAtTheShippedScrim() {
        let alpha = Double(SidebarGlass.scrimAlpha)
        XCTAssertEqual(failures(at: alpha), [])
    }

    func testTheShippedScrimIsTheSmallestStepThatPasses() {
        XCTAssertEqual(Double(SidebarGlass.scrimAlpha), 0.95, accuracy: 0.0001)
        let steps = stride(from: 50, through: 95, by: 5).map { Double($0) / 100 }
        let passing = steps.filter { failures(at: $0).isEmpty }
        XCTAssertEqual(passing.first, 0.95, "the smallest passing step; passing steps: \(passing)")
        for lower in steps where lower < 0.95 {
            XCTAssertFalse(failures(at: lower).isEmpty, "scrim \(lower) should fail at least one pairing")
        }
    }
}
