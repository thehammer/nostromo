import AppKit
import NostromoKit

// The appearance model: what the operator chose (`AppearanceSettings`), what the app does with it
// (`LegibilityFloor`, `ResolvedAppearance`). Pure: no views, no defaults, no notifications. Every colour
// computation uses a colour's own components with no colour-space conversion, so the figures are the same
// on every machine (see `SidebarGlassContrastTests`).

enum BackdropSource: String, Codable {
    case systemMaterial
    case customColor
}

/// How the Mac sidebar draws a focus row's fill and leading bars. Four whole styles, never mixed.
enum SidebarRowStyle: String, Codable, CaseIterable {
    case flat, softGloss, frostedPill, liquidCapsule

    var title: String {
        switch self {
        case .flat:          return "Flat"
        case .softGloss:     return "Soft gloss"
        case .frostedPill:   return "Frosted pill"
        case .liquidCapsule: return "Liquid capsule"
        }
    }
}

/// sRGB components 0...1, always opaque.
struct AppearanceRGB: Codable, Equatable {
    var r: Double
    var g: Double
    var b: Double

    var nsColor: NSColor { NSColor(srgbRed: CGFloat(r), green: CGFloat(g), blue: CGFloat(b), alpha: 1) }

    /// A colour's own components (alpha dropped), with no colour-space conversion. A grey has one.
    init(_ color: NSColor) {
        let c = (color.cgColor.components ?? []).map(Double.init)
        switch c.count {
        case 0:  self.init(r: 0, g: 0, b: 0)
        case 1, 2: self.init(r: c[0], g: c[0], b: c[0])   // grey (+ alpha)
        default: self.init(r: c[0], g: c[1], b: c[2])
        }
    }

    init(r: Double, g: Double, b: Double) {
        self.r = r
        self.g = g
        self.b = b
    }

    fileprivate func clamped() -> AppearanceRGB {
        AppearanceRGB(r: min(max(r, 0), 1), g: min(max(g, 0), 1), b: min(max(b, 0), 1))
    }
}

struct AppearanceSettings: Codable, Equatable {
    /// 0.50...1.00. How opaque each pane's own background is over the backdrop.
    var paneOpacity: Double
    /// 0.00...1.00. How far the backdrop is darkened (black at this alpha over it).
    var backdropDim: Double
    var backdrop: BackdropSource
    var customColor: AppearanceRGB
    var sidebarRowStyle: SidebarRowStyle = .flat

    static let paneOpacityRange = 0.50...1.00
    static let backdropDimRange = 0.00...1.00

    /// The scratch app's warm grey is the custom colour, so switching source for the first time looks close
    /// to what the operator judged.
    static let defaults = AppearanceSettings(paneOpacity: 0.70, backdropDim: 0.70, backdrop: .systemMaterial,
                                             customColor: AppearanceRGB(r: 0.16, g: 0.13, b: 0.11),
                                             sidebarRowStyle: .flat)

    init(paneOpacity: Double, backdropDim: Double, backdrop: BackdropSource, customColor: AppearanceRGB,
         sidebarRowStyle: SidebarRowStyle = .flat) {
        self.paneOpacity = paneOpacity
        self.backdropDim = backdropDim
        self.backdrop = backdrop
        self.customColor = customColor
        self.sidebarRowStyle = sidebarRowStyle
    }

    private enum CodingKeys: String, CodingKey {
        case paneOpacity, backdropDim, backdrop, customColor, sidebarRowStyle
    }

    /// Tolerant of the style: JSON saved before it existed, or by a later build with a style this one does not
    /// know, decodes as Flat and keeps every other field.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        paneOpacity = try c.decode(Double.self, forKey: .paneOpacity)
        backdropDim = try c.decode(Double.self, forKey: .backdropDim)
        backdrop = try c.decode(BackdropSource.self, forKey: .backdrop)
        customColor = try c.decode(AppearanceRGB.self, forKey: .customColor)
        let raw = try? c.decodeIfPresent(String.self, forKey: .sidebarRowStyle)
        sidebarRowStyle = raw.flatMap { SidebarRowStyle(rawValue: $0) } ?? .flat
    }

    func clamped() -> AppearanceSettings {
        AppearanceSettings(paneOpacity: min(max(paneOpacity, Self.paneOpacityRange.lowerBound), Self.paneOpacityRange.upperBound),
                           backdropDim: min(max(backdropDim, Self.backdropDimRange.lowerBound), Self.backdropDimRange.upperBound),
                           backdrop: backdrop,
                           customColor: customColor.clamped(),
                           sidebarRowStyle: sidebarRowStyle)
    }
}

/// What a surface is, for its base colour and the per-type speed fallback.
enum PaneKind: String, CaseIterable, Codable {
    case terminal, transcript, list, document, reviewSide, chrome

    /// Today's opaque body colour: drawing at pane opacity 100% looks exactly like today.
    var base: NSColor {
        switch self {
        case .terminal, .transcript, .list, .chrome: return Theme.bg
        case .document:                              return NSColor.black
        case .reviewSide:                            return NSColor(white: 0.11, alpha: 1)
        }
    }

    /// For the Settings note, e.g. "Terminals are drawn opaque for speed."
    var pluralName: String {
        switch self {
        case .terminal:   return "Terminals"
        case .transcript: return "Transcripts"
        case .list:       return "Lists"
        case .document:   return "Code, diff and document panes"
        case .reviewSide: return "The review side pane"
        case .chrome:     return "Bars"
        }
    }
}

// MARK: - Legibility floor

/// Keeps text readable whatever the four settings say, by drawing the backdrop darker than asked.
/// Arithmetic, on raw components: the drawn backdrop is `B = C × (1 − d)` (black at alpha `d` over the
/// backdrop colour `C`); a pane's wash is `W = base × op + B × (1 − op)`; each text colour's WCAG contrast
/// is taken against each wash that is drawn translucently.
enum LegibilityFloor {
    /// Body text (and the diff's added and removed lines, and syntax colours) keeps this against the wash.
    static let bodyTarget: Double = 4.5

    /// Secondary text (`Theme.fgMuted`) keeps this against the wash. The PRD says "at least the contrast it
    /// has today at the opaque setting, and never below 3:1"; today's figure (about 5.8:1) would make the
    /// default settings (about 5.7:1) show "Dimmed further to keep text readable", which contradicts the
    /// slice's own checks 1 and 6. So this is one constant, 4.5:1 (the operator's decision, 2026-12-03);
    /// changing it is a one-line edit.
    static let secondaryTarget: Double = 4.5

    /// The colour the system material is assumed to draw. Its real colour cannot be read, so the floor
    /// assumes a mid grey. An assumption the operator may change.
    static let systemMaterialAssumed = AppearanceRGB(r: 0.30, g: 0.30, b: 0.30)

    /// Text that sits directly on the wash, with its target.
    static var texts: [(color: AppearanceRGB, target: Double)] {
        var out: [(color: AppearanceRGB, target: Double)] = [(AppearanceRGB(Theme.fg), bodyTarget), (AppearanceRGB(Theme.sage), bodyTarget),
                                                   (AppearanceRGB(Theme.redSweater), bodyTarget)]
        for kind in SyntaxTokenKind.allCases { out.append((AppearanceRGB(Theme.syntaxColor(kind, dimmed: false)), bodyTarget)) }
        out.append((AppearanceRGB(Theme.fgMuted), secondaryTarget))
        return out
    }

    /// The backdrop colour the floor reasons about.
    static func backdropColor(for settings: AppearanceSettings) -> AppearanceRGB {
        settings.backdrop == .customColor ? settings.customColor : systemMaterialAssumed
    }

    /// The smallest backdrop dim, not below `settings.backdropDim`, at which every text colour meets its
    /// target on every wash in `kinds`. 1 if even 1 fails (it cannot with today's palette).
    static func drawnDim(for settings: AppearanceSettings, kinds: [PaneKind], backdropColor: AppearanceRGB) -> Double {
        let stored = settings.backdropDim
        let bases = kinds.map { AppearanceRGB($0.base) }
        let texts = Self.texts
        func passes(_ dim: Double) -> Bool {
            let backdrop = scaled(backdropColor, by: 1 - dim)
            for base in bases {
                let wash = mixed(base, over: backdrop, opacity: settings.paneOpacity)
                for text in texts where contrast(text.color, wash) < text.target { return false }
            }
            return true
        }
        if passes(stored) { return stored }
        if !passes(1) { return 1 }
        var lo = stored, hi = 1.0   // contrast is monotone in the dim: lo fails, hi passes
        while hi - lo > 1e-4 {
            let mid = (lo + hi) / 2
            if passes(mid) { hi = mid } else { lo = mid }
        }
        return hi
    }

    // MARK: Arithmetic

    private static func scaled(_ c: AppearanceRGB, by k: Double) -> AppearanceRGB { AppearanceRGB(r: c.r * k, g: c.g * k, b: c.b * k) }

    private static func mixed(_ base: AppearanceRGB, over backdrop: AppearanceRGB, opacity op: Double) -> AppearanceRGB {
        AppearanceRGB(r: base.r * op + backdrop.r * (1 - op), g: base.g * op + backdrop.g * (1 - op),
            b: base.b * op + backdrop.b * (1 - op))
    }

    /// WCAG contrast ratio (1...21).
    private static func contrast(_ a: AppearanceRGB, _ b: AppearanceRGB) -> Double {
        let (la, lb) = (luminance(a), luminance(b))
        return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)
    }

    private static func luminance(_ c: AppearanceRGB) -> Double {
        func lin(_ v: Double) -> Double { v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
        return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }
}

// MARK: - Resolved appearance

enum OpaqueReason: Equatable {
    case none
    case reduceTransparency
    case increaseContrast
}

/// The settings with the accessibility overrides, the speed fallback and the legibility floor applied:
/// what views draw.
struct ResolvedAppearance: Equatable {
    /// As stored.
    let settings: AppearanceSettings
    /// Reduce Transparency wins if both are on.
    let opaqueReason: OpaqueReason
    /// Kinds drawn opaque whenever pane opacity is below 100% (the per-type performance fallback).
    let opaqueForSpeed: Set<PaneKind>
    /// The backdrop dim actually drawn, after the floor.
    let drawnDim: Double
    let dimmedFurther: Bool
    /// The sidebar row style actually drawn: Flat whenever Reduce Transparency or Increase Contrast is on,
    /// else the stored choice.
    let sidebarRowStyle: SidebarRowStyle

    var isOpaque: Bool { opaqueReason != .none }

    func opacity(for kind: PaneKind) -> Double {
        isOpaque || opaqueForSpeed.contains(kind) ? 1 : settings.paneOpacity
    }

    /// At opacity 1 this is the kind's base colour object itself: today's colour.
    func washColor(for kind: PaneKind) -> NSColor {
        let opacity = opacity(for: kind)
        return opacity >= 1 ? kind.base : kind.base.withAlphaComponent(CGFloat(opacity))
    }

    static func resolve(_ s: AppearanceSettings, reduceTransparency: Bool, increaseContrast: Bool,
                        opaqueForSpeed: Set<PaneKind>) -> ResolvedAppearance {
        let reason: OpaqueReason = reduceTransparency ? .reduceTransparency : (increaseContrast ? .increaseContrast : .none)
        guard reason == .none else {
            return ResolvedAppearance(settings: s, opaqueReason: reason, opaqueForSpeed: opaqueForSpeed,
                                      drawnDim: s.backdropDim, dimmedFurther: false, sidebarRowStyle: .flat)
        }
        let translucent = PaneKind.allCases.filter { !opaqueForSpeed.contains($0) }
        let drawn = LegibilityFloor.drawnDim(for: s, kinds: translucent, backdropColor: LegibilityFloor.backdropColor(for: s))
        return ResolvedAppearance(settings: s, opaqueReason: .none, opaqueForSpeed: opaqueForSpeed,
                                  drawnDim: drawn, dimmedFurther: drawn > s.backdropDim + 1e-6,
                                  sidebarRowStyle: s.sidebarRowStyle)
    }
}
