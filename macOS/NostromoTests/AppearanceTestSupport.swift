import XCTest
import AppKit
import NostromoKit

// Shared helpers for the appearance tests (PaneAppearanceTests, AppearanceStoreTests, AppearanceLayoutTests,
// AppearanceSettingsTests, TabRegionViewTests). Every colour computation uses a colour's own components with
// no colour-space conversion, so the figures are the same on every machine (see `SidebarGlassContrastTests`).

enum AppearanceTestSupport {

    // MARK: Raw colour arithmetic

    /// A colour's own components (red, green, blue, alpha); a grey has one component (plus alpha).
    static func rgb(_ c: NSColor) -> (Double, Double, Double, Double) { rgb(c.cgColor) }

    static func rgb(_ c: CGColor) -> (Double, Double, Double, Double) {
        let comps = (c.components ?? []).map(Double.init)
        if comps.count >= 4 { return (comps[0], comps[1], comps[2], comps[3]) }
        if comps.count == 2 { return (comps[0], comps[0], comps[0], comps[1]) }   // grey + alpha
        if comps.count == 1 { return (comps[0], comps[0], comps[0], 1) }
        return (0, 0, 0, 1)
    }

    /// `top` (with its own alpha) over opaque `bottom`.
    static func over(_ top: NSColor, _ bottom: NSColor) -> NSColor {
        let t = rgb(top), b = rgb(bottom)
        let a = t.3
        return NSColor(srgbRed: t.0 * a + b.0 * (1 - a), green: t.1 * a + b.1 * (1 - a),
                       blue: t.2 * a + b.2 * (1 - a), alpha: 1)
    }

    /// WCAG contrast ratio (1...21) of two opaque colours' raw components.
    static func contrast(_ a: NSColor, _ b: NSColor) -> Double {
        func luminance(_ c: NSColor) -> Double {
            func lin(_ v: Double) -> Double { v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
            let v = rgb(c)
            return 0.2126 * lin(v.0) + 0.7152 * lin(v.1) + 0.0722 * lin(v.2)
        }
        let (hi, lo) = (max(luminance(a), luminance(b)), min(luminance(a), luminance(b)))
        return (hi + 0.05) / (lo + 0.05)
    }

    static func sameComponents(_ a: NSColor, _ b: NSColor, accuracy: Double = 1e-6) -> Bool {
        sameComponents(a.cgColor, b.cgColor, accuracy: accuracy)
    }

    static func sameComponents(_ a: CGColor?, _ b: CGColor?, accuracy: Double = 1e-6) -> Bool {
        guard let a, let b else { return false }
        let (x, y) = (rgb(a), rgb(b))
        return abs(x.0 - y.0) <= accuracy && abs(x.1 - y.1) <= accuracy
            && abs(x.2 - y.2) <= accuracy && abs(x.3 - y.3) <= accuracy
    }

    /// Nothing is drawn: no fill, or a fill with no alpha.
    static func isClear(_ c: CGColor?) -> Bool { c == nil || c!.alpha == 0 }

    // MARK: The floor, computed independently of `LegibilityFloor`

    /// Body text: what every pane's prose and code uses. Names are for failure messages.
    static var bodyText: [(name: String, colour: NSColor)] {
        var out: [(String, NSColor)] = [("fg", Theme.fg), ("sage", Theme.sage), ("redSweater", Theme.redSweater)]
        for kind in SyntaxTokenKind.allCases {
            out.append(("syntax.\(kind.rawValue)", Theme.syntaxColor(kind, dimmed: false)))
        }
        return out
    }

    static var secondaryText: [(name: String, colour: NSColor)] { [("fgMuted", Theme.fgMuted)] }

    /// The colour the floor takes for the backdrop of these settings (before any dim).
    static func backdropColour(for settings: AppearanceSettings) -> AppearanceRGB {
        settings.backdrop == .customColor ? settings.customColor : LegibilityFloor.systemMaterialAssumed
    }

    /// The backdrop as drawn at `dim`: B = C * (1 - d).
    static func drawnBackdrop(_ colour: AppearanceRGB, dim: Double) -> NSColor {
        NSColor(srgbRed: colour.r * (1 - dim), green: colour.g * (1 - dim), blue: colour.b * (1 - dim), alpha: 1)
    }

    /// What a pane of `kind` shows behind its text when the backdrop is drawn at `dim`.
    static func wash(of kind: PaneKind, in resolved: ResolvedAppearance, backdrop: AppearanceRGB, dim: Double) -> NSColor {
        over(resolved.washColor(for: kind), drawnBackdrop(backdrop, dim: dim))
    }

    /// Every (text, kind) pairing under its target, for the kinds given, at backdrop dim `dim`.
    static func floorFailures(_ resolved: ResolvedAppearance, kinds: [PaneKind] = PaneKind.allCases,
                              dim: Double) -> [String] {
        let backdrop = backdropColour(for: resolved.settings)
        var out: [String] = []
        for kind in kinds {
            let wash = wash(of: kind, in: resolved, backdrop: backdrop, dim: dim)
            for (name, colour) in bodyText {
                let ratio = contrast(colour, wash)
                if ratio < LegibilityFloor.bodyTarget - 1e-9 {
                    out.append("\(name) on \(kind.rawValue): \(String(format: "%.2f", ratio)) < \(LegibilityFloor.bodyTarget)")
                }
            }
            for (name, colour) in secondaryText {
                let ratio = contrast(colour, wash)
                if ratio < LegibilityFloor.secondaryTarget - 1e-9 {
                    out.append("\(name) on \(kind.rawValue): \(String(format: "%.2f", ratio)) < \(LegibilityFloor.secondaryTarget)")
                }
            }
        }
        return out
    }

    // MARK: Settings

    static let white = NSColor(srgbRed: 1, green: 1, blue: 1, alpha: 1)

    /// The worst case the PRD names: a pale custom colour, no dim, 50% panes.
    static var paleCustom: AppearanceSettings {
        AppearanceSettings(paneOpacity: 0.50, backdropDim: 0, backdrop: .customColor, customColor: AppearanceRGB(r: 1, g: 1, b: 1))
    }
}

extension XCTestCase {
    /// A throwaway defaults suite, removed when the test ends. Never `.standard`.
    func appearanceThrowawayDefaults(_ function: String = #function) -> UserDefaults {
        let name = "AppearanceTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name)!
        addTeardownBlock { defaults.removePersistentDomain(forName: name) }
        return defaults
    }
}
