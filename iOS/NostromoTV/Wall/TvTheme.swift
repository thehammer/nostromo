// The wall's dark palette and type, from NostromoKit's `TvPalette` / `TvWallMetrics` (the Mac's red, amber and
// cornflower; every text pair checked at 3:1 or better by TvThemeContrastTests). Views use only these: no
// literal colour and no literal size.

import NostromoKit
import SwiftUI

enum TvTheme {
    static func color(_ rgb: TvRGB) -> Color {
        Color(.sRGB, red: Double(rgb.r) / 255, green: Double(rgb.g) / 255, blue: Double(rgb.b) / 255, opacity: 1)
    }

    static let background = color(TvPalette.background)
    static let card = color(TvPalette.card)
    static let textPrimary = color(TvPalette.textPrimary)
    static let textSecondary = color(TvPalette.textSecondary)
    static let textStale = color(TvPalette.textStale)
    static let textDim = color(TvPalette.textDim)

    /// A tone's colour. Grey is the only one a stale wall draws.
    static func tone(_ tone: TvTone) -> Color {
        switch tone {
        case .red: return color(TvPalette.red)
        case .amber: return color(TvPalette.amber)
        case .green: return color(TvPalette.green)
        case .blue: return color(TvPalette.blue)
        case .grey: return color(TvPalette.grey)
        }
    }

    /// Text on a pill filled with `tone`.
    static func onTone(_ tone: TvTone) -> Color {
        switch tone {
        case .red: return color(TvPalette.onRed)
        case .amber: return color(TvPalette.onAmber)
        case .green: return color(TvPalette.onGreen)
        case .blue, .grey: return color(TvPalette.onGrey)
        }
    }

    static func font(_ size: Double, _ weight: Font.Weight = .regular) -> Font {
        .system(size: size, weight: weight)
    }
}
