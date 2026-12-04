import XCTest
import AppKit

// The unpinned panel is glass under a dark scrim (`Theme.bgBar` at `SidebarGlass.scrimAlpha`), then the
// row's own fill over that. Row labels should keep 4.5:1 and the leading bars 3:1.
//
// The scrim is 0.65: the operator's choice. The measurement showed that no even scrim below about 0.92
// holds every target over every bright backdrop, and a scrim that dark would stop being glass. So what is
// guaranteed is narrower: over the app's ordinary pane backgrounds (`Theme.bg`, `Theme.bgBar`, blurred, so
// mixed 10% toward white) every label and bar keeps its target. Over the brighter fills a pane can draw
// (code blocks, a selection, pure white) some pairings fall short; those figures are recorded below as data
// so a change to the scrim, the theme or the row styles shows up as a difference, not as a surprise.
//
// All arithmetic uses each colour's own components with no colour-space conversion, so the figures are the
// same on every machine.

final class SidebarGlassContrastTests: XCTestCase {

    /// A colour's own components, with no colour-space conversion: the arithmetic below is then the same on
    /// every machine (a conversion to sRGB shifts the figures by a few hundredths depending on the host).
    private func rgb(_ c: NSColor) -> (Double, Double, Double, Double) {
        let comps = (c.cgColor.components ?? []).map(Double.init)
        if comps.count >= 4 { return (comps[0], comps[1], comps[2], comps[3]) }
        if comps.count == 2 { return (comps[0], comps[0], comps[0], comps[1]) }   // gray + alpha
        return (0, 0, 0, 1)
    }

    /// What a pane's fill looks like once blurred under the glass: its own components mixed 10% toward white.
    private func backdrop(_ color: NSColor) -> NSColor {
        let c = rgb(color)
        func mixed(_ v: Double) -> CGFloat { CGFloat(v * 0.9 + 0.1) }
        return NSColor(srgbRed: mixed(c.0), green: mixed(c.1), blue: mixed(c.2), alpha: 1)
    }

    private var pureWhite: NSColor { NSColor(srgbRed: 1, green: 1, blue: 1, alpha: 1) }

    /// `top` (with its own alpha) over opaque `bottom`.
    private func over(_ top: NSColor, _ bottom: NSColor) -> NSColor {
        let t = rgb(top), b = rgb(bottom)
        let a = t.3
        return NSColor(srgbRed: t.0 * a + b.0 * (1 - a), green: t.1 * a + b.1 * (1 - a),
                       blue: t.2 * a + b.2 * (1 - a), alpha: 1)
    }

    /// WCAG contrast ratio (1...21) of two colours' raw components.
    private func contrast(_ a: NSColor, _ b: NSColor) -> Double {
        func luminance(_ c: NSColor) -> Double {
            func lin(_ v: Double) -> Double { v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
            let v = rgb(c)
            return 0.2126 * lin(v.0) + 0.7152 * lin(v.1) + 0.0722 * lin(v.2)
        }
        let (hi, lo) = (max(luminance(a), luminance(b)), min(luminance(a), luminance(b)))
        return (hi + 0.05) / (lo + 0.05)
    }

    private func surface(scrimAlpha: Double, fill: NSColor?, over backdrop: NSColor) -> NSColor {
        let scrim = over(Theme.bgBar.withAlphaComponent(CGFloat(scrimAlpha)), backdrop)
        guard let fill else { return scrim }
        return over(fill, scrim)
    }

    private struct Row { let name: String; let fill: NSColor? }

    private var plain: Row { Row(name: "plain", fill: NavRowHighlight.style(isActive: false, isBlocking: false).fill) }
    private var active: Row { Row(name: "active", fill: NavRowHighlight.style(isActive: true, isBlocking: false).fill) }
    private var blocking: Row { Row(name: "blocking", fill: NavRowHighlight.style(isActive: false, isBlocking: true).fill) }

    /// Every (description, ratio, required) at `alpha`, over the given backdrop.
    private func checks(at alpha: Double, over backdrop: NSColor) -> [(String, Double, Double)] {
        var out: [(String, Double, Double)] = []
        func add(_ what: String, _ fg: NSColor, _ row: Row, _ need: Double) {
            let bg = surface(scrimAlpha: alpha, fill: row.fill, over: backdrop)
            out.append(("\(what) on \(row.name) row", contrast(fg, bg), need))
        }
        add("white label", .white, active, 4.5)
        for row in [plain, blocking] {
            add("navRepoColor", Theme.navRepoColor, row, 4.5)
            add("fgMuted", Theme.fgMuted, row, 4.5)
        }
        let bars: [(String, NSColor)] = [("cornflower bar", Theme.cornflower), ("waitingPillText bar", Theme.waitingPillText),
                                         ("focusMark", Theme.focusMark), ("focusActivityBar", Theme.focusActivityBar),
                                         // The red bar is a pending approval (blocking fill) or a session problem, which
                                         // draws it with no fill of its own: on a plain row and on the active row too.
                                         ("needsYouNow bar", Theme.needsYouNow)]
        for (name, color) in bars {
            for row in [plain, active, blocking] { add(name, color, row, 3.0) }
        }
        return out
    }

    private func failures(at alpha: Double, over backdrop: NSColor) -> [String] {
        checks(at: alpha, over: backdrop).filter { $0.1 < $0.2 }.map { "\($0.0): \(String(format: "%.2f", $0.1)) < \($0.2)" }
    }

    private func failingNames(at alpha: Double, over backdrop: NSColor) -> Set<String> {
        Set(checks(at: alpha, over: backdrop).filter { $0.1 < $0.2 }.map { $0.0 })
    }

    // MARK: The guarantee

    func testEveryLabelAndBarKeepsItsContrastOverTheOrdinaryPaneBackgroundsAtTheShippedScrim() {
        let alpha = Double(SidebarGlass.scrimAlpha)
        let panes: [(String, NSColor)] = [("Theme.bg", Theme.bg), ("Theme.bgBar", Theme.bgBar)]
        for (name, color) in panes {
            XCTAssertEqual(failures(at: alpha, over: backdrop(color)), [], "over \(name)")
        }
    }

    // MARK: The recorded data

    /// The ratios of one backdrop's checks, keyed by the check's name, from the figures in the order the
    /// rows are listed: bars are plain / active / blocking, labels as named.
    private func recorded(white: Double, navRepo: (Double, Double), fgMuted: (Double, Double),
                          cornflower: (Double, Double, Double), amber: (Double, Double, Double),
                          focusMark: (Double, Double, Double), focusActivity: (Double, Double, Double),
                          needsYouNow: (Double, Double, Double)) -> [String: Double] {
        var t: [String: Double] = [
            "white label on active row": white,
            "navRepoColor on plain row": navRepo.0, "navRepoColor on blocking row": navRepo.1,
            "fgMuted on plain row": fgMuted.0, "fgMuted on blocking row": fgMuted.1,
        ]
        func bar(_ name: String, _ v: (Double, Double, Double)) {
            t["\(name) on plain row"] = v.0
            t["\(name) on active row"] = v.1
            t["\(name) on blocking row"] = v.2
        }
        bar("cornflower bar", cornflower)
        bar("waitingPillText bar", amber)
        bar("focusMark", focusMark)
        bar("focusActivityBar", focusActivity)
        bar("needsYouNow bar", needsYouNow)
        return t
    }

    private struct Recorded {
        let name: String
        let backdrop: NSColor
        let ratios: [String: Double]
        let failing: Set<String>
    }

    private var recordedAtShippedScrim: [Recorded] {
        [
            Recorded(name: "Theme.bg", backdrop: backdrop(Theme.bg),
                     ratios: recorded(white: 14.90, navRepo: (8.05, 7.07), fgMuted: (5.25, 4.61),
                                      cornflower: (5.94, 5.01, 5.22), amber: (9.21, 7.77, 8.08),
                                      focusMark: (5.93, 5.01, 5.21), focusActivity: (12.81, 10.81, 11.25),
                                      needsYouNow: (3.70, 3.12, 3.25)),
                     failing: []),
            Recorded(name: "Theme.bgBar", backdrop: backdrop(Theme.bgBar),
                     ratios: recorded(white: 14.63, navRepo: (7.92, 6.95), fgMuted: (5.17, 4.54),
                                      cornflower: (5.85, 4.92, 5.13), amber: (9.06, 7.63, 7.95),
                                      focusMark: (5.84, 4.91, 5.12), focusActivity: (12.61, 10.61, 11.06),
                                      needsYouNow: (3.64, 3.06, 3.20)),
                     failing: []),
            Recorded(name: "Theme.codeBlockBackground", backdrop: backdrop(Theme.codeBlockBackground),
                     ratios: recorded(white: 13.40, navRepo: (7.31, 6.43), fgMuted: (4.77, 4.19),
                                      cornflower: (5.39, 4.51, 4.74), amber: (8.36, 6.99, 7.35),
                                      focusMark: (5.39, 4.50, 4.74), focusActivity: (11.63, 9.72, 10.23),
                                      needsYouNow: (3.36, 2.81, 2.95)),
                     failing: ["fgMuted on blocking row", "needsYouNow bar on active row", "needsYouNow bar on blocking row"]),
            Recorded(name: "Theme.selectionBackground", backdrop: backdrop(Theme.selectionBackground),
                     ratios: recorded(white: 9.35, navRepo: (5.04, 4.73), fgMuted: (3.29, 3.09),
                                      cornflower: (3.72, 3.14, 3.49), amber: (5.76, 4.87, 5.42),
                                      focusMark: (3.71, 3.14, 3.49), focusActivity: (8.01, 6.78, 7.54),
                                      needsYouNow: (2.31, 1.96, 2.18)),
                     failing: ["fgMuted on plain row", "fgMuted on blocking row",
                               "needsYouNow bar on plain row", "needsYouNow bar on active row", "needsYouNow bar on blocking row"]),
            Recorded(name: "pure white", backdrop: pureWhite,
                     ratios: recorded(white: 5.39, navRepo: (2.66, 2.73), fgMuted: (1.74, 1.78),
                                      cornflower: (1.97, 1.81, 2.01), amber: (3.05, 2.81, 3.12),
                                      focusMark: (1.96, 1.81, 2.01), focusActivity: (4.24, 3.91, 4.34),
                                      needsYouNow: (1.22, 1.13, 1.25)),
                     failing: ["navRepoColor on plain row", "navRepoColor on blocking row",
                               "fgMuted on plain row", "fgMuted on blocking row",
                               "cornflower bar on plain row", "cornflower bar on active row", "cornflower bar on blocking row",
                               "waitingPillText bar on active row",
                               "focusMark on plain row", "focusMark on active row", "focusMark on blocking row",
                               "needsYouNow bar on plain row", "needsYouNow bar on active row", "needsYouNow bar on blocking row"]),
        ]
    }

    func testTheShippedScrimIs0Point65AndItsMeasuredContrastsAreRecorded() {
        XCTAssertEqual(Double(SidebarGlass.scrimAlpha), 0.65, accuracy: 0.0001)
        let alpha = Double(SidebarGlass.scrimAlpha)
        for entry in recordedAtShippedScrim {
            let measured = checks(at: alpha, over: entry.backdrop)
            XCTAssertEqual(Set(measured.map { $0.0 }), Set(entry.ratios.keys), "the checks measured over \(entry.name)")
            for (name, ratio, _) in measured {
                guard let expected = entry.ratios[name] else { continue }
                XCTAssertEqual(ratio, expected, accuracy: 0.011, "\(name) over \(entry.name)")
            }
            XCTAssertEqual(failingNames(at: alpha, over: entry.backdrop), entry.failing, "the pairings that fall short over \(entry.name)")
        }
    }

    func testTheStatedExceptionsAreRealAtTheShippedScrim() {
        let alpha = Double(SidebarGlass.scrimAlpha)
        XCTAssertFalse(failures(at: alpha, over: pureWhite).isEmpty, "over pure white")
        XCTAssertFalse(failures(at: alpha, over: backdrop(Theme.selectionBackground)).isEmpty, "over the selection colour")
    }
}
