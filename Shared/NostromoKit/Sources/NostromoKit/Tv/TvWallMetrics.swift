// NostromoKit — TvWallMetrics.swift
//
// What the wall must stay readable from across a living room: the type sizes (named, so a test can pin
// them: wall text at least 29 pt, the summary sentence at least 76 pt) and the dark palette with every
// text-on-colour pair it draws, checked at 3:1 or better by `TvThemeContrastTests`. The views read these
// through `TvTheme` (iOS/NostromoTV/Wall) and use no literal size or colour of their own.

import Foundation

public enum TvWallMetrics {
    /// No wall text is smaller than this.
    public static let minimumTextSize: Double = 29
    /// The summary sentence in the pill.
    public static let summarySentenceSize: Double = 76
    /// The second line under the sentence ("4 waiting on you").
    public static let summarySecondarySize: Double = 44
    public static let hostNameSize: Double = 44
    public static let tileNameSize: Double = 36
    public static let bodySize: Double = 32
    /// Section titles, state words, times, chips.
    public static let fineSize: Double = minimumTextSize

    public static let allTextSizes: [Double] = [
        summarySentenceSize, summarySecondarySize, hostNameSize, tileNameSize, bodySize, fineSize, minimumTextSize,
    ]
}

public struct TvRGB: Equatable, Sendable {
    public let r: Int
    public let g: Int
    public let b: Int
    public init(r: Int, g: Int, b: Int) { self.r = r; self.g = g; self.b = b }
}

public enum TvPalette {
    public static let background = TvRGB(r: 8, g: 8, b: 10)
    /// A tile's card.
    public static let card = TvRGB(r: 26, g: 26, b: 30)

    public static let textPrimary = TvRGB(r: 245, g: 245, b: 247)
    public static let textSecondary = TvRGB(r: 165, g: 165, b: 172)
    /// The "Updated" time once 30 s have passed without an answer.
    public static let textStale = TvRGB(r: 176, g: 160, b: 110)
    /// The dimmed "All clear · 9:47".
    public static let textDim = TvRGB(r: 120, g: 120, b: 128)

    /// The Mac's red bar (`Theme.needsYouNow`), amber (`Theme.waitingPillText`), cornflower (`Theme.cornflower`)
    /// and sage (`Theme.sage`).
    public static let red = TvRGB(r: 214, g: 52, b: 52)
    public static let amber = TvRGB(r: 234, g: 179, b: 8)
    public static let green = TvRGB(r: 34, g: 197, b: 94)
    public static let blue = TvRGB(r: 100, g: 149, b: 237)
    /// Nothing known: the TV's own colour for a wall it cannot vouch for.
    public static let grey = TvRGB(r: 128, g: 128, b: 136)

    /// Text on a filled pill: white on the red (4.8:1, as on the Mac), the background's near-black on the rest.
    public static let onRed = TvRGB(r: 255, g: 255, b: 255)
    public static let onAmber = background
    public static let onGreen = background
    public static let onGrey = background

    /// Every text or glyph colour pair the wall draws.
    public static let textPairs: [(name: String, foreground: TvRGB, background: TvRGB)] = [
        ("primary text on the background", textPrimary, background),
        ("secondary text on the background", textSecondary, background),
        ("stale \"Updated\" time on the background", textStale, background),
        ("dimmed text on the background", textDim, background),
        ("red on the background", red, background),
        ("amber on the background", amber, background),
        ("green on the background", green, background),
        ("blue on the background", blue, background),
        ("grey on the background", grey, background),
        ("primary text on a tile", textPrimary, card),
        ("secondary text on a tile", textSecondary, card),
        ("red state word on a tile", red, card),
        ("amber state word on a tile", amber, card),
        ("blue state word on a tile", blue, card),
        ("grey state word on a tile", grey, card),
        ("text on the red pill", onRed, red),
        ("text on the amber pill", onAmber, amber),
        ("text on the green pill", onGreen, green),
        ("text on the grey pill", onGrey, grey),
    ]
}
