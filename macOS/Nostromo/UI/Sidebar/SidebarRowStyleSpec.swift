import AppKit

// What each sidebar row style draws, as plain values: no views, no layers. `SidebarRowStyleRenderer` turns a
// `Row` into layers; tests read it directly.
//
// Coordinates are the row view's own (AppKit, not flipped): y grows upward, so "top" is `maxY`. A bar's shape
// is in its own bar view's coordinates. Gradients use unit points in the same y-up space: `top` is
// (0.5, 1) and `bottom` is (0.5, 0).
//
// The treatments come from the operator's mock; the colours are `Theme`'s. Some of the mock's alphas fail the
// app's contrast floors, so these differ (contrast is pinned by `SidebarRowStyleSpecTests`, over `Theme.bgBar`,
// by raw-component arithmetic):
//   - Bar bodies. The mock's rod is α 0.95 / 0.6 / 0.85 (B and C), which leaves the red bar (`needsYouNow`) at
//     about 2.0:1 against the 3:1 floor for non-text. Now α 1.0 / 0.95 / 0.95: the red bar keeps 3.04:1 at worst
//     (over A's blocked fill at its top), the others 3.3:1 or more. A's body ends at α 1.0, not the mock's 0.75.
//   - Fills. The mock's sheen starts at α 0.30 and A's tint at 0.26: `fgMuted` over the blocked (red) row fell
//     to about 4.4:1, against 4.5:1. Now B and C's sheen starts at the flat alpha less 0.02 (0.14 blocked, 0.10
//     active), A's tint at the flat alpha plus 0.03 (0.19, 0.15: `fgMuted` on a built-in's second line, over the active row, needs 0.155 or less). C's glow is drawn behind a translucent
//     capsule, so it shows inside it as well: it is α 0.06, not the mock's 0.35.
//   - The top highlight is a short sheen, at most 2.5 pt deep (the mock fades it over the whole height; the
//     plan's 35% would reach the text).
// Over the blocked row: `navRepoColor` 7.1:1 or more, `fgMuted` 4.6:1 or more, white 15:1 or more.
enum SidebarRowStyleSpec {

    /// White highlights, rims and speculars are drawn at this fraction of their alpha in the light (Aqua)
    /// appearance, where the glass sits over a brighter system material. Colours and black lines are not scaled.
    static let lightAppearanceHighlightScale: CGFloat = 0.7

    // MARK: Values

    /// sRGB components, as the colour itself holds them (no colour-space conversion).
    struct RGBA: Equatable {
        var r: Double, g: Double, b: Double, a: Double

        init(r: Double, g: Double, b: Double, a: Double) {
            (self.r, self.g, self.b, self.a) = (r, g, b, a)
        }

        init(_ color: NSColor, alpha: Double = 1) {
            let rgb = AppearanceRGB(color)
            self.init(r: rgb.r, g: rgb.g, b: rgb.b, a: alpha)
        }

        func withAlpha(_ alpha: Double) -> RGBA { RGBA(r: r, g: g, b: b, a: alpha) }

        var cgColor: CGColor { CGColor(srgbRed: r, green: g, blue: b, alpha: a) }
    }

    struct Stop: Equatable {
        var location: CGFloat
        var color: RGBA
    }

    struct Gradient: Equatable {
        var stops: [Stop]
        var start: CGPoint
        var end: CGPoint

        static let top = CGPoint(x: 0.5, y: 1)
        static let bottom = CGPoint(x: 0.5, y: 0)
        static let leading = CGPoint(x: 0, y: 0.5)
        static let trailing = CGPoint(x: 1, y: 0.5)

        static func vertical(_ stops: [Stop]) -> Gradient { Gradient(stops: stops, start: top, end: bottom) }
        static func horizontal(_ stops: [Stop]) -> Gradient { Gradient(stops: stops, start: leading, end: trailing) }
    }

    /// A layer shadow. Always drawn from the shape's own path (`shadowPath`).
    struct Glow: Equatable {
        var color: RGBA
        var opacity: Float
        var radius: CGFloat
        var offset: CGSize
    }

    /// A stroked outline, filled by a gradient (a solid rim has equal stops).
    struct Rim: Equatable {
        var rect: CGRect
        var cornerRadius: CGFloat
        var width: CGFloat
        var gradient: Gradient
    }

    /// A small filled shape: a hairline, a highlight strip, a specular dot, a top or bottom line.
    struct Part: Equatable {
        enum Shape: Equatable { case roundedRect(CGFloat), ellipse }
        var rect: CGRect
        var shape: Shape
        var color: RGBA
    }

    /// A stroked curve with round caps (C's specular band).
    struct Band: Equatable {
        var from: CGPoint
        var control: CGPoint
        var to: CGPoint
        var width: CGFloat
        var color: RGBA
    }

    struct BarSpec: Equatable {
        /// The bar view's frame in the row (the same as `NavTabItem.barFrames`; the spec never moves it).
        var frame: CGRect
        /// The body, in the bar view's own coordinates.
        var shape: CGRect
        var cornerRadius: CGFloat
        var body: Gradient
        var glow: Glow
        var rim: Rim?
        /// The hairline, the highlight strip or the specular dot.
        var parts: [Part]
    }

    struct FillSpec: Equatable {
        var shape: CGRect
        var cornerRadius: CGFloat
        var body: Gradient
        /// A white gradient over the shape's top.
        var highlight: Gradient?
        var rim: Rim?
        /// A's top and bottom lines.
        var lines: [Part]
        var glow: Glow?
        var specularBand: Band?
    }

    struct Row: Equatable {
        var fill: FillSpec?
        /// One per slot; `nil` for an empty slot.
        var bars: [BarSpec?]

        var isEmpty: Bool { fill == nil && bars.allSatisfy { $0 == nil } }
    }

    // MARK: Constants

    static let flatBlockedFillAlpha: Double = 0.16
    static let flatActiveFillAlpha: Double = 0.12

    static let capsuleMaxRadius: CGFloat = 11
    static let capsuleVerticalInset: CGFloat = 3
    static let pillTrailingInset: CGFloat = 4
    static let pillRadius: CGFloat = 7
    static let capsuleTrailingInset: CGFloat = 6
    static let barInsetC: CGFloat = 3
    static let highlightMaxDepth: CGFloat = 2.5

    // MARK: Row

    /// What `style` draws for `highlight` in a row of `bounds`. `nil` for Flat.
    static func row(style: SidebarRowStyle, highlight: NavRowHighlight, bounds: CGRect, isDark: Bool) -> Row? {
        guard style != .flat else { return nil }
        let k = isDark ? 1 : Double(lightAppearanceHighlightScale)
        let empty = Row(fill: nil, bars: Array(repeating: nil, count: NavRowHighlight.slotCount))
        guard bounds.width > 0, bounds.height > 0 else { return empty }

        var bars: [BarSpec?] = []
        for slot in 0..<NavRowHighlight.slotCount {
            guard let color = highlight.slots[slot] else { bars.append(nil); continue }
            let frame = barFrame(slot: slot, bounds: bounds, extent: highlight.activityExtent)
            let c = RGBA(color)
            switch style {
            case .flat:          bars.append(nil)
            case .softGloss:     bars.append(softGlossBar(frame: frame, c: c, k: k))
            case .frostedPill:   bars.append(frostedPillBar(frame: frame, c: c, k: k))
            case .liquidCapsule: bars.append(liquidCapsuleBar(frame: frame, c: c, k: k))
            }
        }

        var fill: FillSpec?
        if let flatFill = highlight.fill {
            let isBlocked = flatFill.isEqual(Theme.blockingRowFill)
            let base = RGBA(isBlocked ? Theme.needsYouNow : Theme.cornflower)
            let flatAlpha = isBlocked ? flatBlockedFillAlpha : flatActiveFillAlpha
            switch style {
            case .flat:          break
            case .softGloss:     fill = softGlossFill(bounds: bounds, base: base, flatAlpha: flatAlpha, k: k)
            case .frostedPill:   fill = frostedPillFill(bounds: bounds, base: base, flatAlpha: flatAlpha, k: k)
            case .liquidCapsule: fill = liquidCapsuleFill(bounds: bounds, base: base, flatAlpha: flatAlpha, k: k)
            }
        }
        return Row(fill: fill, bars: bars)
    }

    /// The bar view's frame in the row: the slot's full frame, or (slot 3 on activity) half its height, centred.
    static func barFrame(slot: Int, bounds: CGRect, extent: NavRowHighlight.ActivityExtent?) -> CGRect {
        let full = CGRect(x: CGFloat(slot) * NavTabItem.barWidth, y: 0, width: NavTabItem.barWidth, height: bounds.height)
        guard slot == NavRowHighlight.slotCount - 1, extent == .half else { return full }
        return CGRect(x: full.minX, y: bounds.height / 4, width: full.width, height: bounds.height / 2)
    }

    // MARK: A: Soft gloss

    private static func softGlossBar(frame: CGRect, c: RGBA, k: Double) -> BarSpec {
        let shape = CGRect(origin: .zero, size: frame.size)
        return BarSpec(
            frame: frame, shape: shape, cornerRadius: 0,
            body: .horizontal([Stop(location: 0, color: white(0.85, k)), Stop(location: 0.35, color: c), Stop(location: 1, color: c)]),
            glow: Glow(color: c, opacity: 0.45, radius: 1.6, offset: .zero),
            rim: nil,
            parts: [Part(rect: CGRect(x: 0, y: 0, width: 0.6, height: shape.height), shape: .roundedRect(0), color: white(0.55, k))])
    }

    private static func softGlossFill(bounds: CGRect, base: RGBA, flatAlpha: Double, k: Double) -> FillSpec {
        let top = flatAlpha + 0.03, bottom = max(flatAlpha - 0.06, 0.02)
        return FillSpec(
            shape: bounds, cornerRadius: 0,
            body: .vertical([Stop(location: 0, color: base.withAlpha(top)), Stop(location: 1, color: base.withAlpha(bottom))]),
            highlight: nil, rim: nil,
            lines: [Part(rect: CGRect(x: 0, y: bounds.height - 0.6, width: bounds.width, height: 0.6), shape: .roundedRect(0), color: white(0.28, k)),
                    Part(rect: CGRect(x: 0, y: 0, width: bounds.width, height: 0.6), shape: .roundedRect(0), color: RGBA(r: 0, g: 0, b: 0, a: 0.25))],
            glow: nil, specularBand: nil)
    }

    // MARK: B: Frosted pill

    /// The rod body shared by B and C. See the header for why it is more opaque than the mock's.
    private static func rodBody(_ c: RGBA) -> Gradient {
        .vertical([Stop(location: 0, color: c.withAlpha(1.0)), Stop(location: 0.5, color: c.withAlpha(0.95)),
                   Stop(location: 1, color: c.withAlpha(0.95))])
    }

    private static func frostedPillBar(frame: CGRect, c: RGBA, k: Double) -> BarSpec {
        let shape = CGRect(origin: .zero, size: frame.size)
        let radius: CGFloat = 0.8
        let strip = CGRect(x: 0.3, y: 1, width: 0.7, height: max(shape.height - 2, 0))
        return BarSpec(
            frame: frame, shape: shape, cornerRadius: radius, body: rodBody(c),
            glow: Glow(color: c, opacity: 0.35, radius: 1.6, offset: CGSize(width: 0, height: -1.5)),
            rim: solidRim(rect: shape.insetBy(dx: 0.2, dy: 0.2), cornerRadius: radius - 0.2, width: 0.4, color: white(0.35, k)),
            parts: [Part(rect: strip, shape: .roundedRect(0.35), color: white(0.5, k))])
    }

    private static func frostedPillFill(bounds: CGRect, base: RGBA, flatAlpha: Double, k: Double) -> FillSpec {
        let shape = CGRect(x: 0, y: 0, width: max(bounds.width - pillTrailingInset, 0), height: bounds.height)
        return glassFill(shape: shape, radius: pillRadius, rimWidth: 0.6, base: base, flatAlpha: flatAlpha, k: k,
                         glow: nil, band: nil)
    }

    // MARK: C: Liquid capsule

    private static func liquidCapsuleBar(frame: CGRect, c: RGBA, k: Double) -> BarSpec {
        let height = max(frame.height - 2 * barInsetC, 2)
        let shape = CGRect(x: 0, y: (frame.height - height) / 2, width: frame.width, height: height)
        var parts: [Part] = []
        if shape.height >= 5.2 {
            parts.append(Part(rect: CGRect(x: 1.1 - 0.55, y: shape.maxY - 2.6 - 1.3, width: 1.1, height: 2.6), shape: .ellipse, color: white(0.8, k)))
        }
        return BarSpec(
            frame: frame, shape: shape, cornerRadius: 1.5, body: rodBody(c),
            glow: Glow(color: c, opacity: 0.5, radius: 1.6, offset: CGSize(width: 0, height: -1)),
            rim: solidRim(rect: shape.insetBy(dx: 0.175, dy: 0.175), cornerRadius: 1.5 - 0.175, width: 0.35, color: white(0.45, k)),
            parts: parts)
    }

    private static func liquidCapsuleFill(bounds: CGRect, base: RGBA, flatAlpha: Double, k: Double) -> FillSpec? {
        let minX = NavTabItem.barsWidth + 1, maxX = bounds.width - capsuleTrailingInset
        let shape = CGRect(x: minX, y: capsuleVerticalInset, width: maxX - minX, height: bounds.height - 2 * capsuleVerticalInset)
        guard shape.width > 0, shape.height > 0 else { return nil }
        let radius = capsuleRadius(height: shape.height)
        let band: Band? = shape.width > 24
            ? Band(from: CGPoint(x: shape.minX + 12, y: shape.maxY - 2.2), control: CGPoint(x: shape.midX, y: shape.maxY - 0.6),
                   to: CGPoint(x: shape.maxX - 12, y: shape.maxY - 2.2), width: 0.8, color: white(0.38, k))
            : nil
        return glassFill(shape: shape, radius: radius, rimWidth: 0.7, base: base, flatAlpha: flatAlpha, k: k,
                         glow: Glow(color: base, opacity: 0.06, radius: 4, offset: .zero), band: band)
    }

    /// C's corner radius: half the height, capped so the curve stays clear of the text.
    static func capsuleRadius(height: CGFloat) -> CGFloat { min(height / 2, capsuleMaxRadius) }

    // MARK: Shared

    /// B's and C's fill: a horizontal sheen, a short white highlight on top, and a gradient rim.
    private static func glassFill(shape: CGRect, radius: CGFloat, rimWidth: CGFloat, base: RGBA, flatAlpha: Double, k: Double,
                                  glow: Glow?, band: Band?) -> FillSpec {
        let peak = flatAlpha - 0.02
        let depth = min(0.35, highlightMaxDepth / max(shape.height, 1))
        return FillSpec(
            shape: shape, cornerRadius: radius,
            body: .horizontal([Stop(location: 0, color: base.withAlpha(peak)), Stop(location: 0.6, color: base.withAlpha(0.04)),
                               Stop(location: 1, color: base.withAlpha(0.01))]),
            highlight: .vertical([Stop(location: 0, color: white(0.08, k)), Stop(location: depth, color: white(0, k)),
                                  Stop(location: 1, color: white(0, k))]),
            rim: Rim(rect: shape.insetBy(dx: 0.3, dy: 0.3), cornerRadius: radius - 0.3, width: rimWidth,
                     gradient: .vertical([Stop(location: 0, color: white(0.55, k)), Stop(location: 0.3, color: white(0.12, k)),
                                          Stop(location: 1, color: white(0.04, k))])),
            lines: [], glow: glow, specularBand: band)
    }

    private static func solidRim(rect: CGRect, cornerRadius: CGFloat, width: CGFloat, color: RGBA) -> Rim {
        Rim(rect: rect, cornerRadius: cornerRadius, width: width,
            gradient: .vertical([Stop(location: 0, color: color), Stop(location: 1, color: color)]))
    }

    private static func white(_ alpha: Double, _ k: Double) -> RGBA { RGBA(r: 1, g: 1, b: 1, a: alpha * k) }
}
