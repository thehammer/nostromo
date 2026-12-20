import XCTest
import AppKit
import NostromoKit

// What each sidebar row style draws, read straight from `SidebarRowStyleSpec` (plain values: no views, no
// layers). Real rows are only used where a figure depends on a laid-out label (S-11).
//
//   Flat       draws nothing of its own: the spec is nil
//   S-9        bars: every bar keeps its slot, stays inside its 3 pt width; Liquid capsule insets it 3 pt
//   S-10       Liquid capsule's fill clears the four bar slots and has a capped radius (the curved edge against
//              the name is checked on real rows in `SidebarRowStyleLayoutTests`)
//   S-11       contrast, over `Theme.bgBar`, by raw-component arithmetic (as `SidebarGlassContrastTests`):
//              bars 3:1 against what they sit on, labels 4.5:1 over the most opaque point of the fill; and the
//              light appearance scales white highlights by 0.7 and nothing else
//   S-12       a row with no fill and no bar draws nothing
//
// All arithmetic uses each colour's own components with no colour-space conversion, so the figures are the
// same on every machine. The figures are printed as data (grep "SidebarRowStyleSpecTests").

private typealias Spec = SidebarRowStyleSpec

private let glassStyles: [SidebarRowStyle] = [.softGloss, .frostedPill, .liquidCapsule]
private let rowHeights: [CGFloat] = [Theme.navItemHeight, Theme.navItemSubtitleHeight]
private let rowWidth: CGFloat = 240

private func bounds(_ height: CGFloat, width: CGFloat = rowWidth) -> CGRect { CGRect(x: 0, y: 0, width: width, height: height) }

private struct Situation {
    let name: String
    let highlight: NavRowHighlight
}

/// Every highlight state, alone and combined.
private let situations: [Situation] = [
    Situation(name: "plain", highlight: .style(isActive: false, isBlocking: false)),
    Situation(name: "active", highlight: .style(isActive: true, isBlocking: false)),
    Situation(name: "blocked", highlight: .style(isActive: false, isBlocking: true)),
    Situation(name: "waiting", highlight: .style(isActive: false, isBlocking: false, isWaiting: true)),
    Situation(name: "unread", highlight: .style(isActive: false, isBlocking: false, activity: .unread(count: 3))),
    Situation(name: "activity", highlight: .style(isActive: false, isBlocking: false, activity: .activity)),
    Situation(name: "problem", highlight: .style(isActive: false, isBlocking: false, activity: .problem(nil))),
    Situation(name: "active and blocked", highlight: .style(isActive: true, isBlocking: true)),
    Situation(name: "active, waiting, activity", highlight: .style(isActive: true, isBlocking: false, isWaiting: true, activity: .activity)),
    Situation(name: "blocked, waiting, unread", highlight: .style(isActive: false, isBlocking: true, isWaiting: true, activity: .unread(count: 3))),
    Situation(name: "everything, unread", highlight: .style(isActive: true, isBlocking: true, isWaiting: true, activity: .unread(count: 3))),
    Situation(name: "everything, activity", highlight: .style(isActive: true, isBlocking: true, isWaiting: true, activity: .activity)),
]

private let activeOnly = NavRowHighlight.style(isActive: true, isBlocking: false)
private let blockedOnly = NavRowHighlight.style(isActive: false, isBlocking: true)
private let allFourBars = NavRowHighlight.style(isActive: true, isBlocking: true, isWaiting: true, activity: .unread(count: 3))

private func assertSameRect(_ a: CGRect, _ b: CGRect, _ message: @autoclosure () -> String,
                            file: StaticString = #filePath, line: UInt = #line) {
    XCTAssertEqual(a.origin.x, b.origin.x, accuracy: 0.001, "x: \(message())", file: file, line: line)
    XCTAssertEqual(a.origin.y, b.origin.y, accuracy: 0.001, "y: \(message())", file: file, line: line)
    XCTAssertEqual(a.size.width, b.size.width, accuracy: 0.001, "width: \(message())", file: file, line: line)
    XCTAssertEqual(a.size.height, b.size.height, accuracy: 0.001, "height: \(message())", file: file, line: line)
}

// MARK: - Raw-component colour arithmetic

private struct RGB {
    var r: Double, g: Double, b: Double

    init(r: Double, g: Double, b: Double) { (self.r, self.g, self.b) = (r, g, b) }
    init(_ color: NSColor) {
        let c = Spec.RGBA(color)
        self.init(r: c.r, g: c.g, b: c.b)
    }

    static let white = RGB(r: 1, g: 1, b: 1)

    /// `top` at its own alpha over this opaque colour.
    func under(_ top: Spec.RGBA) -> RGB { under(top, alpha: top.a) }

    func under(_ top: Spec.RGBA, alpha a: Double) -> RGB {
        RGB(r: top.r * a + r * (1 - a), g: top.g * a + g * (1 - a), b: top.b * a + b * (1 - a))
    }

    var luminance: Double {
        func lin(_ v: Double) -> Double { v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
        return 0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    /// WCAG contrast ratio (1...21).
    func contrast(with other: RGB) -> Double {
        let (hi, lo) = (max(luminance, other.luminance), min(luminance, other.luminance))
        return (hi + 0.05) / (lo + 0.05)
    }
}

private let bgBar = RGB(Theme.bgBar)

private func f2(_ v: Double) -> String { String(format: "%.2f", v) }

/// The alpha of a vertical gradient `t` of the way down from its top (0 at the top, 1 at the bottom), between
/// its stops.
private func alpha(of gradient: Spec.Gradient, at t: Double) -> Double {
    let stops = gradient.stops.sorted { $0.location < $1.location }
    guard let first = stops.first, let last = stops.last else { return 0 }
    if t <= Double(first.location) { return first.color.a }
    if t >= Double(last.location) { return last.color.a }
    for (lower, upper) in zip(stops, stops.dropFirst()) where t <= Double(upper.location) {
        let span = Double(upper.location - lower.location)
        let along = span > 0 ? (t - Double(lower.location)) / span : 1
        return lower.color.a + (upper.color.a - lower.color.a) * along
    }
    return last.color.a
}

/// Every colour a row draws, in a fixed order, so a dark and a light spec can be compared one to one.
private func colours(of row: Spec.Row) -> [Spec.RGBA] {
    var out: [Spec.RGBA] = []
    func add(_ gradient: Spec.Gradient?) { out += gradient?.stops.map(\.color) ?? [] }
    if let fill = row.fill {
        add(fill.body)
        add(fill.highlight)
        add(fill.rim?.gradient)
        out += fill.lines.map(\.color)
        if let glow = fill.glow { out.append(glow.color) }
        if let band = fill.specularBand { out.append(band.color) }
    }
    for case let bar? in row.bars {
        add(bar.body)
        out.append(bar.glow.color)
        add(bar.rim?.gradient)
        out += bar.parts.map(\.color)
    }
    return out
}

private func isWhite(_ c: Spec.RGBA) -> Bool { c.r == 1 && c.g == 1 && c.b == 1 }

// MARK: - Tests

final class SidebarRowStyleSpecTests: XCTestCase {

    // MARK: Flat

    func testFlatDrawsNothingOfItsOwn() {
        for situation in situations {
            for height in rowHeights {
                for isDark in [true, false] {
                    XCTAssertNil(Spec.row(style: .flat, highlight: situation.highlight, bounds: bounds(height), isDark: isDark),
                                 "\(situation.name), \(height) pt, dark \(isDark)")
                }
            }
        }
    }

    // MARK: S-9 Bars

    /// The bar view's frame the row's constraints give a slot: the slot, or (activity) half its height, centred.
    private func slotFrame(_ slot: Int, height: CGFloat, extent: NavRowHighlight.ActivityExtent?) -> CGRect {
        if slot == NavRowHighlight.slotCount - 1, extent == .half {
            return CGRect(x: 9, y: height / 4, width: 3, height: height / 2)
        }
        return CGRect(x: CGFloat(slot) * 3, y: 0, width: 3, height: height)
    }

    func testEveryBarKeepsItsSlotFrameAndItsShapeStaysInsideTheBar() throws {
        let tolerance: CGFloat = 0.0001
        for style in glassStyles {
            for isDark in [true, false] {
                for height in rowHeights {
                    for situation in situations {
                        let at = "\(style.rawValue), \(situation.name), \(height) pt, dark \(isDark)"
                        let row = try XCTUnwrap(Spec.row(style: style, highlight: situation.highlight, bounds: bounds(height), isDark: isDark), at)
                        XCTAssertEqual(row.bars.count, NavRowHighlight.slotCount, at)
                        for slot in 0..<NavRowHighlight.slotCount {
                            XCTAssertEqual(row.bars[slot] != nil, situation.highlight.slots[slot] != nil, "bar \(slot) only where a bar shows: \(at)")
                            guard let bar = row.bars[slot] else { continue }
                            let frame = slotFrame(slot, height: height, extent: situation.highlight.activityExtent)
                            assertSameRect(bar.frame, frame, "bar \(slot) frame: \(at)")
                            let inside = CGRect(origin: .zero, size: frame.size).insetBy(dx: -tolerance, dy: -tolerance)
                            XCTAssertTrue(inside.contains(bar.shape), "bar \(slot) shape \(bar.shape) stays inside \(frame.size): \(at)")
                            XCTAssertLessThanOrEqual(bar.shape.width, NavTabItem.barWidth + tolerance, "bar \(slot) within 3 pt: \(at)")
                        }
                    }
                }
            }
        }
    }

    func testLiquidCapsuleInsetsEachBarThreePointsTopAndBottomAndTheHalfBarStaysInsideItsHalfFrame() throws {
        let tolerance: CGFloat = 0.0001
        for isDark in [true, false] {
            for height in rowHeights {
                for situation in situations {
                    let at = "\(situation.name), \(height) pt, dark \(isDark)"
                    let row = try XCTUnwrap(Spec.row(style: .liquidCapsule, highlight: situation.highlight, bounds: bounds(height), isDark: isDark), at)
                    for slot in 0..<NavRowHighlight.slotCount {
                        guard let bar = row.bars[slot] else { continue }
                        XCTAssertGreaterThanOrEqual(bar.shape.minY, 3 - tolerance, "bar \(slot) is inset 3 pt at the bottom: \(at)")
                        XCTAssertGreaterThanOrEqual(bar.frame.height - bar.shape.maxY, 3 - tolerance, "bar \(slot) is inset 3 pt at the top: \(at)")
                        XCTAssertEqual(bar.shape.height, bar.frame.height - 6, accuracy: tolerance, "bar \(slot): \(at)")
                    }
                    if situation.highlight.activityExtent == .half, let half = row.bars[3] {
                        let halfFrame = CGRect(x: 9, y: height / 4, width: 3, height: height / 2)
                        XCTAssertTrue(CGRect(origin: .zero, size: halfFrame.size).contains(half.shape), "the half bar's body stays inside its half frame: \(at)")
                        XCTAssertEqual(half.shape.height, height / 2 - 6, accuracy: tolerance, "half bar: \(at)")
                    }
                }
            }
        }
    }

    func testLiquidCapsuleBarsNeverShrinkBelowTwoPoints() throws {
        for height in [CGFloat(4), 6, 7.9] {
            let row = try XCTUnwrap(Spec.row(style: .liquidCapsule, highlight: allFourBars, bounds: bounds(height), isDark: true))
            for slot in 0..<NavRowHighlight.slotCount {
                let bar = try XCTUnwrap(row.bars[slot], "bar \(slot), \(height) pt")
                XCTAssertGreaterThanOrEqual(bar.shape.height, 2 - 0.0001, "bar \(slot), \(height) pt")
                XCTAssertTrue(CGRect(origin: .zero, size: bar.frame.size).insetBy(dx: -0.0001, dy: -0.0001).contains(bar.shape),
                              "bar \(slot) stays inside its frame, \(height) pt")
            }
        }
    }

    // MARK: S-10 Liquid capsule's fill

    func testLiquidCapsuleFillClearsTheBarSlotsAndItsRadiusIsHalfItsHeightCappedAtEleven() throws {
        for isDark in [true, false] {
            for height in rowHeights {
                for width in [Theme.sidebarWidth, rowWidth] {
                    for (name, highlight) in [("active", activeOnly), ("blocked", blockedOnly)] {
                        let at = "\(name), \(height) x \(width) pt, dark \(isDark)"
                        let row = try XCTUnwrap(Spec.row(style: .liquidCapsule, highlight: highlight, bounds: bounds(height, width: width), isDark: isDark), at)
                        let fill = try XCTUnwrap(row.fill, "a shaded row has a fill: \(at)")
                        XCTAssertGreaterThanOrEqual(fill.shape.minX, NavTabItem.barsWidth, "clear of the four bar slots: \(at)")
                        XCTAssertEqual(fill.cornerRadius, min(fill.shape.height / 2, 11), accuracy: 1e-6, "radius: \(at)")
                        XCTAssertLessThanOrEqual(fill.cornerRadius, 11, at)
                        XCTAssertTrue(bounds(height, width: width).contains(fill.shape), "inside the row: \(at)")
                    }
                }
            }
        }
    }

    // MARK: S-12 Nothing to draw

    func testARowWithNoFillAndNoBarDrawsNothing() throws {
        for style in glassStyles {
            for height in rowHeights {
                for isDark in [true, false] {
                    let at = "\(style.rawValue), \(height) pt, dark \(isDark)"
                    let plain = try XCTUnwrap(Spec.row(style: style, highlight: situations[0].highlight, bounds: bounds(height), isDark: isDark), at)
                    XCTAssertTrue(plain.isEmpty, "plain: \(at)")
                    XCTAssertNil(plain.fill, at)
                    XCTAssertTrue(plain.bars.allSatisfy { $0 == nil }, at)
                }
            }
            for situation in situations.dropFirst() {
                let row = try XCTUnwrap(Spec.row(style: style, highlight: situation.highlight, bounds: bounds(28), isDark: true))
                XCTAssertFalse(row.isEmpty, "something to draw: \(style.rawValue), \(situation.name)")
            }
        }
    }

    // MARK: S-11 Light appearance

    func testTheLightAppearanceScalesEveryWhiteAlphaByPointSevenAndNothingElse() throws {
        XCTAssertEqual(Spec.lightAppearanceHighlightScale, 0.7, accuracy: 1e-9)
        let scale = Double(Spec.lightAppearanceHighlightScale)
        var sawBlackLine = false

        for style in glassStyles {
            for height in rowHeights {
                for situation in situations where situation.name != "plain" {
                    let at = "\(style.rawValue), \(situation.name), \(height) pt"
                    let dark = try XCTUnwrap(Spec.row(style: style, highlight: situation.highlight, bounds: bounds(height), isDark: true), at)
                    let light = try XCTUnwrap(Spec.row(style: style, highlight: situation.highlight, bounds: bounds(height), isDark: false), at)
                    let (d, l) = (colours(of: dark), colours(of: light))
                    XCTAssertEqual(d.count, l.count, "the same colours in both appearances: \(at)")
                    for (index, pair) in zip(d, l).enumerated() {
                        if isWhite(pair.0) {
                            XCTAssertTrue(isWhite(pair.1), "colour \(index) stays white: \(at)")
                            XCTAssertEqual(pair.1.a, pair.0.a * scale, accuracy: 1e-12, "white colour \(index) is 0.7x in light: \(at)")
                        } else {
                            XCTAssertEqual(pair.1, pair.0, "colour \(index) is not white, so it is not scaled: \(at)")
                            if pair.0.r == 0, pair.0.g == 0, pair.0.b == 0 { sawBlackLine = true }
                        }
                    }
                    // The shapes do not depend on the appearance.
                    XCTAssertEqual(dark.fill?.shape, light.fill?.shape, "fill shape: \(at)")
                    XCTAssertEqual(dark.bars.map { $0?.shape }, light.bars.map { $0?.shape }, "bar shapes: \(at)")
                }
            }
        }
        XCTAssertTrue(sawBlackLine, "precondition: a black line was among the colours checked (Soft gloss's bottom line)")
    }

    func testSoftGlossBlackBottomLineIsTheSameInBothAppearances() throws {
        // Black lines are not highlights: the light appearance leaves them alone.
        for isDark in [true, false] {
            let row = try XCTUnwrap(Spec.row(style: .softGloss, highlight: activeOnly, bounds: bounds(28), isDark: isDark))
            let line = try XCTUnwrap(row.fill?.lines.first { $0.color.r == 0 && $0.color.g == 0 && $0.color.b == 0 }, "dark \(isDark)")
            XCTAssertEqual(line.color.a, 0.25, accuracy: 1e-12, "dark \(isDark)")
        }
    }

    // MARK: S-11 Contrast: the bars

    private let barNames = ["cornflower", "needsYouNow", "waitingPillText", "focusActivityBar"]

    func testEveryBarKeepsThreeToOneAgainstWhatItSitsOn() throws {
        var figures: [String] = []
        for style in glassStyles {
            for isDark in [true, false] {
                let barsRow = try XCTUnwrap(Spec.row(style: style, highlight: allFourBars, bounds: bounds(28), isDark: isDark))
                // What a bar can sit on: the bar of the sidebar alone, or under a row's fill at its most opaque.
                var backgrounds: [(String, RGB)] = [("bgBar", bgBar)]
                for (name, highlight) in [("blocked fill", blockedOnly), ("active fill", activeOnly)] {
                    let fill = try XCTUnwrap(Spec.row(style: style, highlight: highlight, bounds: bounds(28), isDark: isDark)?.fill, name)
                    let stop = try XCTUnwrap(fill.body.stops.max { $0.color.a < $1.color.a }, name)
                    backgrounds.append((name, bgBar.under(stop.color)))
                }

                for (slot, name) in barNames.enumerated() {
                    let bar = try XCTUnwrap(barsRow.bars[slot], "\(name) bar")
                    for (backgroundName, background) in backgrounds {
                        // Every body stop, which includes the least opaque one.
                        let ratios = bar.body.stops.map { stop in background.under(stop.color).contrast(with: background) }
                        let worst = try XCTUnwrap(ratios.min())
                        let leastOpaque = try XCTUnwrap(bar.body.stops.min { $0.color.a < $1.color.a })
                        figures.append("\(style.rawValue) \(isDark ? "dark" : "light") \(name) bar over \(backgroundName): \(f2(worst)):1 (least opaque stop alpha \(f2(leastOpaque.color.a)))")
                        XCTAssertGreaterThanOrEqual(worst, 3.0, "\(style.rawValue) \(isDark ? "dark" : "light"): \(name) bar over \(backgroundName) is \(f2(worst)):1")
                    }
                }
            }
        }
        figures.forEach { print("SidebarRowStyleSpecTests bar contrast: \($0)") }
    }

    // MARK: S-11 Contrast: the labels

    func testTheLabelsKeepFourPointFiveToOneOverTheMostOpaquePointOfEachFillInTheLabelBand() throws {
        // Real laid-out rows give the label's top: a 28 pt regular and indented row, a 40 pt built-in row.
        let rig = SidebarRowStyleRig(test: self)
        var bands: [String: (height: CGFloat, labelTop: CGFloat, size: CGSize)] = [:]
        for item in rig.rows {
            let key = "\(item.bounds.height) pt, label top \(item.labelFrame.maxY)"
            bands[key] = (item.bounds.height, item.labelFrame.maxY, item.bounds.size)
        }
        XCTAssertTrue(bands.values.contains { $0.height == Theme.navItemHeight }, "precondition: 28 pt rows laid out")
        XCTAssertTrue(bands.values.contains { $0.height == Theme.navItemSubtitleHeight }, "precondition: 40 pt rows laid out")

        let texts: [(String, RGB)] = [("navRepoColor", RGB(Theme.navRepoColor)), ("fgMuted", RGB(Theme.fgMuted)), ("white", .white)]
        var figures: [String] = []
        for style in glassStyles {
            for isDark in [true, false] {
                for (bandName, band) in bands.sorted(by: { $0.key < $1.key }) {
                    let area = CGRect(origin: .zero, size: band.size)
                    for (fillName, highlight) in [("blocked", blockedOnly), ("active", activeOnly)] {
                        let at = "\(style.rawValue) \(isDark ? "dark" : "light"), \(fillName) fill, \(bandName)"
                        let fill = try XCTUnwrap(Spec.row(style: style, highlight: highlight, bounds: area, isDark: isDark)?.fill, at)

                        // bgBar, then the fill's body at its most opaque stop (any location).
                        let stop = try XCTUnwrap(fill.body.stops.max { $0.color.a < $1.color.a }, at)
                        var surface = bgBar.under(stop.color)
                        // Then C's glow interior: a shadow of the base colour at the glow's opacity, as another layer of that colour.
                        if let glow = fill.glow { surface = surface.under(glow.color, alpha: Double(glow.opacity)) }
                        // Then the white highlight, where the label's top edge is, measured down from the fill's top.
                        var highlightAlpha = 0.0
                        if let sheen = fill.highlight {
                            // The text band, as in S-10: the label frame inset 4 pt (cap-height), since the frame itself reaches the
                            // row's top edge on a built-in row.
                            let down = Double(fill.shape.maxY - (band.labelTop - 4))
                            highlightAlpha = alpha(of: sheen, at: min(max(down / Double(fill.shape.height), 0), 1))
                            surface = surface.under(Spec.RGBA(r: 1, g: 1, b: 1, a: highlightAlpha))
                        }

                        for (name, colour) in texts {
                            let ratio = colour.contrast(with: surface)
                            figures.append("\(at): \(name) \(f2(ratio)):1 (highlight alpha \(String(format: "%.3f", highlightAlpha)) at the text band's top)")
                            XCTAssertGreaterThanOrEqual(ratio, 4.5, "\(name) is \(f2(ratio)):1: \(at)")
                        }
                    }
                }
            }
        }
        figures.forEach { print("SidebarRowStyleSpecTests label contrast: \($0)") }
    }
}
