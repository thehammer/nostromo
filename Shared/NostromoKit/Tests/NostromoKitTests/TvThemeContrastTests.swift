// NostromoKit — TvThemeContrastTests.swift
//
// What the wall must stay readable from across a living room (plan TA3, TA3-6):
//   - every text size is at least 29 pt and the summary sentence at least 76 pt (named constants, pinned);
//   - every text or glyph colour pair the wall draws has a contrast ratio of at least 3:1 (WCAG relative
//     luminance, computed here, not by a Kit helper), and so does every tone colour on the background;
//   - the brand colours are the Mac's.
// The size and "writes nothing" rules are also checked on the SOURCE of the Apple TV app, since a view that
// hard-codes a small font or a file write would not show in a model test. The folders may not exist yet: a
// missing folder FAILS here instead of passing with nothing to check.

import XCTest
@testable import NostromoKit

final class TvThemeContrastTests: XCTestCase {

    // MARK: WCAG

    private func linear(_ channel: Int) -> Double {
        let s = Double(channel) / 255
        return s <= 0.03928 ? s / 12.92 : pow((s + 0.055) / 1.055, 2.4)
    }

    private func luminance(_ c: TvRGB) -> Double {
        0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
    }

    private func contrast(_ a: TvRGB, _ b: TvRGB) -> Double {
        let (la, lb) = (luminance(a), luminance(b))
        return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)
    }

    func testTheContrastFormulaHereIsTheWCAGOne() {
        XCTAssertEqual(contrast(TvRGB(r: 255, g: 255, b: 255), TvRGB(r: 0, g: 0, b: 0)), 21, accuracy: 0.001)
        XCTAssertEqual(contrast(TvRGB(r: 119, g: 119, b: 119), TvRGB(r: 255, g: 255, b: 255)), 4.48, accuracy: 0.02)
        XCTAssertEqual(contrast(TvRGB(r: 90, g: 90, b: 90), TvRGB(r: 90, g: 90, b: 90)), 1, accuracy: 0.0001)
    }

    // MARK: Palette

    func testEveryTextAndGlyphColourPairHasAtLeastThreeToOneContrast() {
        XCTAssertGreaterThanOrEqual(TvPalette.textPairs.count, 8, "the list must cover everything the wall draws")
        for pair in TvPalette.textPairs {
            for channel in [pair.foreground.r, pair.foreground.g, pair.foreground.b,
                            pair.background.r, pair.background.g, pair.background.b] {
                XCTAssertTrue((0...255).contains(channel), "\(pair.name) has a channel outside 0...255")
            }
            let ratio = contrast(pair.foreground, pair.background)
            XCTAssertGreaterThanOrEqual(ratio, 3.0, "\(pair.name): \(String(format: "%.2f", ratio)):1")
        }
    }

    func testEveryToneColourReadsAgainstTheBackground() {
        let tones: [(String, TvRGB)] = [("red", TvPalette.red), ("amber", TvPalette.amber), ("green", TvPalette.green),
                                        ("blue", TvPalette.blue), ("grey", TvPalette.grey)]
        for (name, colour) in tones {
            let ratio = contrast(colour, TvPalette.background)
            XCTAssertGreaterThanOrEqual(ratio, 3.0, "\(name) on the background: \(String(format: "%.2f", ratio)):1")
        }
    }

    func testTheStatusColoursAreTheMacsAndTheTonesAreAllDistinct() {
        XCTAssertEqual(TvPalette.red, TvRGB(r: 214, g: 52, b: 52), "Theme.needsYouNow")
        XCTAssertEqual(TvPalette.amber, TvRGB(r: 234, g: 179, b: 8), "Theme.waitingPillText")
        XCTAssertEqual(TvPalette.blue, TvRGB(r: 100, g: 149, b: 237), "cornflower")
        let tones = [TvPalette.red, TvPalette.amber, TvPalette.green, TvPalette.blue, TvPalette.grey]
        for (i, a) in tones.enumerated() {
            for b in tones[(i + 1)...] { XCTAssertNotEqual(a, b, "two tones share one colour") }
            XCTAssertNotEqual(a, TvPalette.background, "a tone is invisible on the background")
        }
    }

    // MARK: Sizes

    func testTheTextSizeConstantsArePinned() {
        XCTAssertEqual(TvWallMetrics.minimumTextSize, 29)
        XCTAssertEqual(TvWallMetrics.summarySentenceSize, 76)
    }

    func testNoTextSizeTheWallUsesIsBelowTheMinimum() {
        let sizes = TvWallMetrics.allTextSizes
        XCTAssertFalse(sizes.isEmpty)
        for size in sizes { XCTAssertGreaterThanOrEqual(size, 29, "a \(size) pt text") }
        XCTAssertTrue(sizes.contains(TvWallMetrics.summarySentenceSize))
        XCTAssertTrue(sizes.contains(TvWallMetrics.minimumTextSize))
        XCTAssertGreaterThanOrEqual(TvWallMetrics.summarySentenceSize, 76)
    }

    // MARK: Source of the Apple TV wall

    private let wallFolder = "iOS/NostromoTV/Wall"

    private func wallSources() throws -> [(name: String, code: String)] {
        let files = TvRepo.swiftFiles(under: wallFolder)
        XCTAssertGreaterThanOrEqual(files.count, 1, "\(wallFolder) must hold the wall's views")
        return try files.map { (name: $0.lastPathComponent, code: try TvRepo.code($0)) }
    }

    private func matches(_ pattern: String, in text: String) throws -> [NSTextCheckingResult] {
        let regex = try NSRegularExpression(pattern: pattern)
        return regex.matches(in: text, range: NSRange(text.startIndex..., in: text))
    }

    func testEveryLiteralFontSizeInTheWallViewsIsAtLeast29Points() throws {
        for (name, code) in try wallSources() {
            for match in try matches(#"\.system\(\s*size:\s*([0-9]+(?:\.[0-9]+)?)"#, in: code) {
                let text = String(code[Range(match.range(at: 1), in: code)!])
                XCTAssertGreaterThanOrEqual(Double(text) ?? 0, 29, "\(name): a \(text) pt font")
            }
        }
    }

    func testTheWallViewsUseNoSemanticTextStyles() throws {
        let styles = "largeTitle|title|title2|title3|headline|subheadline|body|callout|footnote|caption|caption2"
        for (name, code) in try wallSources() {
            XCTAssertTrue(try matches(#"\.font\(\s*(?:Font)?\.(?:\#(styles))\b"#, in: code).isEmpty,
                          "\(name) uses a semantic text style (tvOS sizes them by its own scale)")
            XCTAssertTrue(try matches(#"Font\.(?:\#(styles))\b"#, in: code).isEmpty, "\(name) uses Font.<style>")
            XCTAssertTrue(try matches(#"\.system\(\s*\."#, in: code).isEmpty, "\(name) uses .system(<text style>)")
        }
    }

    func testTheWallViewsNeverShrinkTextToFit() throws {
        for (name, code) in try wallSources() {
            XCTAssertFalse(code.contains("minimumScaleFactor"), "\(name): shrunk text can end below 29 pt")
        }
    }

    // MARK: The wall writes nothing

    func testTheWallWritesNothingToDisk() throws {
        let folders = ["Shared/NostromoKit/Sources/NostromoKit/Tv", wallFolder]
        let forbidden = ["FileManager", ".write(to", "NSKeyedArchiver", "UserDefaults", "URLCache", "sqlite", "Keychain", "fopen"]
        for folder in folders {
            let files = TvRepo.swiftFiles(under: folder)
            XCTAssertGreaterThanOrEqual(files.count, 1, "\(folder) must hold the wall's code")
            for file in files {
                let code = try TvRepo.code(file)
                for token in forbidden {
                    // The keep-awake switch is the one setting the wall stores.
                    if token == "UserDefaults", file.lastPathComponent == "TvKeepAwake.swift" { continue }
                    let found = token == "sqlite" ? code.lowercased().contains(token) : code.contains(token)
                    XCTAssertFalse(found, "\(folder)/\(file.lastPathComponent) mentions \(token)")
                }
            }
        }
    }

    func testOnlyKeepAwakeSwiftTouchesTheIdleTimer() throws {
        let files = TvRepo.swiftFiles(under: "iOS/NostromoTV")
        XCTAssertGreaterThanOrEqual(files.count, 1, "iOS/NostromoTV has no Swift files")
        let keepAwake = TvRepo.root.appendingPathComponent("iOS/NostromoTV/Wall/KeepAwake.swift")
        XCTAssertTrue(FileManager.default.fileExists(atPath: keepAwake.path), "Wall/KeepAwake.swift is missing")
        for file in files {
            let mentions = try TvRepo.code(file).contains("isIdleTimerDisabled")
            if file.standardizedFileURL == keepAwake.standardizedFileURL {
                XCTAssertTrue(mentions, "KeepAwake.swift is where the idle timer is set")
            } else {
                XCTAssertFalse(mentions, "\(file.lastPathComponent) must not touch isIdleTimerDisabled")
            }
        }
    }
}
