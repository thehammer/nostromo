import XCTest
import AppKit

// The appearance model, with no views and no defaults (docs/prds/sidebar-appearance.md, "B. Appearance":
// the four settings, the legibility floor, the Reduce Transparency / Increase Contrast overrides, and the
// per-type speed fallback).
//
// Contrast is computed here from each colour's raw components (`AppearanceTestSupport`), not through
// `LegibilityFloor`, so the floor is checked against the PRD's promise (body text >= 4.5:1 on what is drawn
// behind it) and not against itself. The arithmetic: backdrop B = C * (1 - d); a pane's wash is its base
// colour at pane opacity over B.

final class PaneAppearanceTests: XCTestCase {

    private typealias S = AppearanceTestSupport

    private func resolve(_ s: AppearanceSettings, reduceTransparency: Bool = false, increaseContrast: Bool = false,
                         opaqueForSpeed: Set<PaneKind> = []) -> ResolvedAppearance {
        ResolvedAppearance.resolve(s, reduceTransparency: reduceTransparency, increaseContrast: increaseContrast,
                                   opaqueForSpeed: opaqueForSpeed)
    }

    // MARK: Defaults and ranges

    func testTheDefaultsArePaneOpacity70BackdropDim70SystemMaterialAndTheWarmGrey() {
        let d = AppearanceSettings.defaults
        XCTAssertEqual(d.paneOpacity, 0.70, accuracy: 1e-9)
        XCTAssertEqual(d.backdropDim, 0.70, accuracy: 1e-9)
        XCTAssertEqual(d.backdrop, .systemMaterial)
        XCTAssertEqual(d.customColor, AppearanceRGB(r: 0.16, g: 0.13, b: 0.11))
    }

    func testClampingPinsPaneOpacityToFiftyToOneHundredPercent() {
        func clamped(_ v: Double) -> Double {
            var s = AppearanceSettings.defaults
            s.paneOpacity = v
            return s.clamped().paneOpacity
        }
        XCTAssertEqual(clamped(0.50), 0.50, accuracy: 1e-9, "the low end is allowed")
        XCTAssertEqual(clamped(0.49), 0.50, accuracy: 1e-9)
        XCTAssertEqual(clamped(-3), 0.50, accuracy: 1e-9)
        XCTAssertEqual(clamped(0.75), 0.75, accuracy: 1e-9, "a value in range is untouched")
        XCTAssertEqual(clamped(1.00), 1.00, accuracy: 1e-9, "the high end is allowed")
        XCTAssertEqual(clamped(1.01), 1.00, accuracy: 1e-9)
        XCTAssertEqual(clamped(40), 1.00, accuracy: 1e-9)
    }

    func testClampingPinsBackdropDimToZeroToOneHundredPercent() {
        func clamped(_ v: Double) -> Double {
            var s = AppearanceSettings.defaults
            s.backdropDim = v
            return s.clamped().backdropDim
        }
        XCTAssertEqual(clamped(0), 0, accuracy: 1e-9, "the low end is allowed")
        XCTAssertEqual(clamped(-0.01), 0, accuracy: 1e-9)
        XCTAssertEqual(clamped(-5), 0, accuracy: 1e-9)
        XCTAssertEqual(clamped(0.4), 0.4, accuracy: 1e-9)
        XCTAssertEqual(clamped(1), 1, accuracy: 1e-9, "the high end is allowed")
        XCTAssertEqual(clamped(1.01), 1, accuracy: 1e-9)
        XCTAssertEqual(clamped(9), 1, accuracy: 1e-9)
    }

    func testClampingLeavesTheBackdropChoiceAndColourAlone() {
        var s = AppearanceSettings.defaults
        s.backdrop = .customColor
        s.customColor = AppearanceRGB(r: 0.2, g: 0.4, b: 0.6)
        s.paneOpacity = 9
        let clamped = s.clamped()
        XCTAssertEqual(clamped.backdrop, .customColor)
        XCTAssertEqual(clamped.customColor, AppearanceRGB(r: 0.2, g: 0.4, b: 0.6))
    }

    func testSettingsSurviveAJSONRoundTrip() throws {
        var s = AppearanceSettings.defaults
        s.paneOpacity = 0.55
        s.backdropDim = 0.2
        s.backdrop = .customColor
        s.customColor = AppearanceRGB(r: 0.25, g: 0.5, b: 0.75)
        let back = try JSONDecoder().decode(AppearanceSettings.self, from: JSONEncoder().encode(s))
        XCTAssertEqual(back, s)
    }

    func testPaneKindsHaveStableRawValuesAndNamesForTheSpeedFallbackSetting() {
        XCTAssertEqual(PaneKind.allCases.map(\.rawValue),
                       ["terminal", "transcript", "list", "document", "reviewSide", "chrome"])
        XCTAssertEqual(PaneKind.terminal.pluralName, "Terminals")
        XCTAssertEqual(PaneKind.transcript.pluralName, "Transcripts")
        XCTAssertEqual(PaneKind.list.pluralName, "Lists")
        XCTAssertEqual(PaneKind.document.pluralName, "Code, diff and document panes")
        XCTAssertEqual(PaneKind.reviewSide.pluralName, "The review side pane")
        XCTAssertEqual(PaneKind.chrome.pluralName, "Bars")
    }

    func testEachKindsBaseIsTodaysOpaqueBodyColour() {
        for kind in [PaneKind.terminal, .transcript, .list, .chrome] {
            XCTAssertTrue(S.sameComponents(kind.base, Theme.bg), "\(kind) draws on Theme.bg")
        }
        XCTAssertTrue(S.sameComponents(PaneKind.document.base, NSColor.black), "code, diff and documents are black")
        XCTAssertTrue(S.sameComponents(PaneKind.reviewSide.base, NSColor(white: 0.11, alpha: 1)))
    }

    func testTheFloorsTargetsAreFourPointFiveAndTheSystemMaterialIsAssumedMidDarkGrey() {
        XCTAssertEqual(LegibilityFloor.bodyTarget, 4.5, accuracy: 1e-9)
        XCTAssertEqual(LegibilityFloor.secondaryTarget, 4.5, accuracy: 1e-9)
        XCTAssertEqual(LegibilityFloor.systemMaterialAssumed, AppearanceRGB(r: 0.30, g: 0.30, b: 0.30))
    }

    // MARK: Pane opacity is the wash's alpha

    func testAtOneHundredPercentEveryWashIsItsKindsOpaqueBaseExactly() {
        var s = AppearanceSettings.defaults
        s.paneOpacity = 1
        let resolved = resolve(s)
        for kind in PaneKind.allCases {
            let wash = resolved.washColor(for: kind)
            XCTAssertEqual(S.rgb(wash).3, 1, accuracy: 1e-9, "\(kind) alpha")
            XCTAssertTrue(S.sameComponents(wash, kind.base, accuracy: 1e-9), "\(kind): \(S.rgb(wash)) vs \(S.rgb(kind.base))")
        }
    }

    func testBelowOneHundredPercentTheWashIsTheBaseAtThePaneOpacity() {
        var s = AppearanceSettings.defaults
        s.paneOpacity = 0.55
        let resolved = resolve(s)
        for kind in PaneKind.allCases {
            XCTAssertEqual(resolved.opacity(for: kind), 0.55, accuracy: 1e-9, "\(kind)")
            let wash = S.rgb(resolved.washColor(for: kind)), base = S.rgb(kind.base)
            XCTAssertEqual(wash.3, 0.55, accuracy: 1e-6, "\(kind) alpha")
            XCTAssertEqual(wash.0, base.0, accuracy: 1e-9, "\(kind) keeps its base colour")
            XCTAssertEqual(wash.1, base.1, accuracy: 1e-9)
            XCTAssertEqual(wash.2, base.2, accuracy: 1e-9)
        }
    }

    // MARK: The legibility floor

    func testTheDefaultsNeedNoExtraDimmingAndSayNothing() {
        let resolved = resolve(.defaults)
        XCTAssertFalse(resolved.dimmedFurther)
        XCTAssertEqual(resolved.drawnDim, AppearanceSettings.defaults.backdropDim, accuracy: 1e-6)
        XCTAssertFalse(resolved.isOpaque)
        XCTAssertEqual(resolved.opaqueReason, .none)
        XCTAssertEqual(S.floorFailures(resolved, dim: resolved.drawnDim), [])
    }

    func testAPaleCustomColourWithNoDimAndHalfOpaquePanesIsDimmedFurtherUntilEveryTextColourIsReadable() {
        let resolved = resolve(S.paleCustom)

        XCTAssertTrue(resolved.dimmedFurther, "the combination breaks the floor, so the app draws a darker backdrop")
        XCTAssertGreaterThan(resolved.drawnDim, 0)
        XCTAssertEqual(resolved.settings, S.paleCustom, "the stored values stay what the operator chose")
        XCTAssertEqual(S.floorFailures(resolved, dim: resolved.drawnDim), [],
                       "body text >= 4.5:1 and secondary text >= its target on every pane kind's wash")
    }

    func testTheDimmingIsAsLittleAsItTakesNotJustEnough() {
        let resolved = resolve(S.paleCustom)
        let stored = resolved.settings.backdropDim
        XCTAssertGreaterThan(resolved.drawnDim - 0.01, stored, "precondition: there is room below the drawn dim")
        XCTAssertNotEqual(S.floorFailures(resolved, dim: resolved.drawnDim - 0.01), [],
                          "a backdrop 1 percentage point lighter than drawn breaks the floor somewhere")
    }

    func testTheFloorHoldsAcrossAGridOfSettingsAndNeverDrawsLighterThanAsked() {
        for source in [BackdropSource.systemMaterial, .customColor] {
            for colour in [AppearanceRGB(r: 1, g: 1, b: 1), AppearanceRGB(r: 0.9, g: 0.8, b: 0.2), AppearanceRGB(r: 0.16, g: 0.13, b: 0.11), AppearanceRGB(r: 0, g: 0, b: 0)] {
                for opacity in [0.5, 0.6, 0.75, 0.9, 1.0] {
                    for dim in [0.0, 0.25, 0.5, 0.7, 0.9, 1.0] {
                        let s = AppearanceSettings(paneOpacity: opacity, backdropDim: dim, backdrop: source, customColor: colour)
                        let resolved = resolve(s)
                        let label = "\(source) \(colour) opacity \(opacity) dim \(dim)"
                        XCTAssertGreaterThanOrEqual(resolved.drawnDim, dim - 1e-9, "never lighter than asked: \(label)")
                        XCTAssertLessThanOrEqual(resolved.drawnDim, 1 + 1e-9, label)
                        XCTAssertEqual(S.floorFailures(resolved, dim: resolved.drawnDim), [], label)
                        XCTAssertEqual(resolved.dimmedFurther, resolved.drawnDim > dim + 1e-6, label)
                    }
                }
            }
        }
    }

    func testAtFullDimEveryPairingPassesForEveryKindWhateverTheColourAndOpacity() {
        for colour in [AppearanceRGB(r: 1, g: 1, b: 1), AppearanceRGB(r: 0.16, g: 0.13, b: 0.11)] {
            for opacity in [0.5, 0.7, 1.0] {
                let s = AppearanceSettings(paneOpacity: opacity, backdropDim: 1, backdrop: .customColor, customColor: colour)
                let resolved = resolve(s)
                XCTAssertLessThanOrEqual(resolved.drawnDim, 1 + 1e-9)
                XCTAssertEqual(S.floorFailures(resolved, dim: 1), [],
                               "the floor is always satisfiable: nothing of the backdrop is left at dim 100% (colour \(colour), opacity \(opacity))")
                XCTAssertEqual(S.floorFailures(resolved, dim: resolved.drawnDim), [])
            }
        }
    }

    func testAKindDrawnOpaqueForSpeedIsLeftOutOfTheFloor() {
        let s = S.paleCustom
        let everything = resolve(s)
        // Only code/diff/document panes (black base: the easiest to read on) stay translucent.
        let opaqueKinds = Set(PaneKind.allCases).subtracting([.document])
        let documentsAlone = resolve(s, opaqueForSpeed: opaqueKinds)

        XCTAssertLessThan(documentsAlone.drawnDim, everything.drawnDim,
                          "the kinds drawn opaque no longer hold the backdrop darker than the one kind that is translucent needs")
        XCTAssertEqual(documentsAlone.drawnDim,
                       LegibilityFloor.drawnDim(for: s, kinds: [.document], backdropColor: s.customColor), accuracy: 1e-6)
        XCTAssertEqual(S.floorFailures(documentsAlone, kinds: [.document], dim: documentsAlone.drawnDim), [])
    }

    func testTheFloorMatchesTheFloorFunctionForTheKindsDrawnTranslucent() {
        let s = S.paleCustom
        let withoutTerminals = resolve(s, opaqueForSpeed: [.terminal])
        let kinds = PaneKind.allCases.filter { $0 != .terminal }
        XCTAssertEqual(withoutTerminals.drawnDim,
                       LegibilityFloor.drawnDim(for: s, kinds: kinds, backdropColor: s.customColor), accuracy: 1e-6)
        XCTAssertEqual(S.floorFailures(withoutTerminals, kinds: kinds, dim: withoutTerminals.drawnDim), [])
    }

    func testTheSystemMaterialIsJudgedAgainstItsAssumedColour() {
        var s = AppearanceSettings.defaults
        s.paneOpacity = 0.5
        s.backdropDim = 0
        let resolved = resolve(s)
        XCTAssertEqual(resolved.drawnDim,
                       LegibilityFloor.drawnDim(for: s, kinds: PaneKind.allCases, backdropColor: LegibilityFloor.systemMaterialAssumed),
                       accuracy: 1e-6)
        XCTAssertEqual(S.floorFailures(resolved, dim: resolved.drawnDim), [])
    }

    // MARK: Accessibility overrides

    func testReduceTransparencyDrawsEveryPaneOpaqueAndChangesNothingStored() {
        let resolved = resolve(S.paleCustom, reduceTransparency: true)
        assertOpaque(resolved, reason: .reduceTransparency)
    }

    func testIncreaseContrastDrawsEveryPaneOpaqueAndChangesNothingStored() {
        let resolved = resolve(S.paleCustom, increaseContrast: true)
        assertOpaque(resolved, reason: .increaseContrast)
    }

    func testReduceTransparencyWinsWhenBothAreOn() {
        let resolved = resolve(S.paleCustom, reduceTransparency: true, increaseContrast: true)
        assertOpaque(resolved, reason: .reduceTransparency)
    }

    func testNeitherOverrideMeansNoOpaqueReason() {
        XCTAssertEqual(resolve(.defaults).opaqueReason, .none)
        XCTAssertFalse(resolve(.defaults).isOpaque)
    }

    private func assertOpaque(_ resolved: ResolvedAppearance, reason: OpaqueReason,
                              file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(resolved.isOpaque, file: file, line: line)
        XCTAssertEqual(resolved.opaqueReason, reason, file: file, line: line)
        XCTAssertFalse(resolved.dimmedFurther, "an opaque pane needs no extra dimming", file: file, line: line)
        XCTAssertEqual(resolved.settings, S.paleCustom, "the stored values are kept for when the override is off", file: file, line: line)
        XCTAssertEqual(resolved.drawnDim, S.paleCustom.backdropDim, accuracy: 1e-9, file: file, line: line)
        for kind in PaneKind.allCases {
            XCTAssertEqual(resolved.opacity(for: kind), 1, accuracy: 1e-9, "\(kind)", file: file, line: line)
            XCTAssertTrue(S.sameComponents(resolved.washColor(for: kind), kind.base, accuracy: 1e-9),
                          "\(kind) is its opaque base", file: file, line: line)
        }
    }

    // MARK: The per-type speed fallback

    func testAKindDrawnOpaqueForSpeedIsOpaqueAndTheOthersFollowTheSetting() {
        var s = AppearanceSettings.defaults
        s.paneOpacity = 0.6
        let resolved = resolve(s, opaqueForSpeed: [.terminal])

        XCTAssertEqual(resolved.opacity(for: .terminal), 1, accuracy: 1e-9)
        XCTAssertTrue(S.sameComponents(resolved.washColor(for: .terminal), Theme.bg, accuracy: 1e-9),
                      "a terminal drawn opaque is Theme.bg at alpha 1")
        XCTAssertEqual(resolved.opaqueForSpeed, [.terminal])
        for kind in PaneKind.allCases where kind != .terminal {
            XCTAssertEqual(resolved.opacity(for: kind), 0.6, accuracy: 1e-9, "\(kind)")
        }
        XCTAssertFalse(resolved.isOpaque, "the fallback is per kind; the app is not in an accessibility override")
        XCTAssertEqual(resolved.opaqueReason, .none)
    }

    func testTheSpeedFallbackChangesNothingWhenPanesAreAlreadyOpaque() {
        var s = AppearanceSettings.defaults
        s.paneOpacity = 1
        let resolved = resolve(s, opaqueForSpeed: [.terminal, .reviewSide])
        for kind in PaneKind.allCases {
            XCTAssertEqual(resolved.opacity(for: kind), 1, accuracy: 1e-9, "\(kind)")
        }
    }
}
