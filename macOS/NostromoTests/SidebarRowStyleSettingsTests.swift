import XCTest
import AppKit
import Combine

// The sidebar row style as a setting: a choice of four whole styles (Flat, Soft gloss, Frosted pill, Liquid
// capsule), stored with the other appearance settings, and drawn as Flat whenever Reduce Transparency or
// Increase Contrast is on.
//
//   S-1  the four styles, and Flat as the default
//   S-2  settings saved before the style existed decode as Flat, every other value as stored
//   S-3  a style this build does not know decodes as Flat; every style survives an encode and decode
//   S-4  what is drawn (`ResolvedAppearance`): Flat under either accessibility override, else the stored choice
//   S-5  `AppearanceStore`: kept at once, read back, published once per real change, live under the overrides
//   S-6  Settings > Appearance: the "Sidebar rows" pop-up and the notes that say the rows are drawn flat
//   S-14 none of the changed source files reaches for the system glass APIs (the styles are drawn by hand)
//
// Every store has a throwaway defaults suite and an injected accessibility environment, as in
// `AppearanceStoreTests`: nothing reads or writes the real preferences or the real accessibility switches.

@MainActor
final class SidebarRowStyleSettingsTests: XCTestCase {

    private final class Flags {
        var reduceTransparency = false
        var increaseContrast = false
    }

    private var flags = Flags()
    private var store: AppearanceStore!
    private var vc: AppearanceSettingsViewController!
    private var cancellables: Set<AnyCancellable> = []

    override func setUp() {
        super.setUp()
        flags = Flags()
        store = nil
        vc = nil
    }

    override func tearDown() {
        cancellables = []
        vc = nil
        store = nil
        super.tearDown()
    }

    // MARK: Rigs

    private func makeStore(_ defaults: UserDefaults) -> AppearanceStore {
        let f = flags
        return AppearanceStore(defaults: defaults, environment: .init(reduceTransparency: { f.reduceTransparency },
                                                                      increaseContrast: { f.increaseContrast }))
    }

    @discardableResult
    private func openSettings(_ prepare: ((AppearanceStore) -> Void)? = nil) -> AppearanceSettingsViewController {
        let s = makeStore(appearanceThrowawayDefaults())
        prepare?(s)
        store = s
        let controller = AppearanceSettingsViewController(store: s, colourPanel: FakeColourPanel())
        controller.loadViewIfNeeded()
        controller.view.layoutSubtreeIfNeeded()
        vc = controller
        return controller
    }

    private func waitUntil(_ condition: @escaping () -> Bool, timeout: TimeInterval = 5) {
        let expectation = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in condition() }, object: nil)
        wait(for: [expectation], timeout: timeout)
    }

    private func postAccessibilityChange() {
        NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
    }

    private func decode(_ json: String) throws -> AppearanceSettings {
        try JSONDecoder().decode(AppearanceSettings.self, from: Data(json.utf8))
    }

    private func resolve(_ style: SidebarRowStyle, reduceTransparency: Bool, increaseContrast: Bool) -> ResolvedAppearance {
        var settings = AppearanceSettings.defaults
        settings.sidebarRowStyle = style
        return ResolvedAppearance.resolve(settings, reduceTransparency: reduceTransparency, increaseContrast: increaseContrast,
                                          opaqueForSpeed: [])
    }

    private let reduceTransparencyNote = "Reduce Transparency is on: sidebar rows are drawn flat."
    private let increaseContrastNote = "Increase Contrast is on: sidebar rows are drawn flat."

    // MARK: S-1 The styles

    func testThereAreExactlyFourStylesInTheOrderTheyAreOffered() {
        XCTAssertEqual(SidebarRowStyle.allCases, [.flat, .softGloss, .frostedPill, .liquidCapsule])
        XCTAssertEqual(SidebarRowStyle.allCases.count, 4)
    }

    // The raw values are what is stored on disk: renaming one would orphan every saved choice.
    func testEachStyleIsStoredUnderItsOwnName() {
        XCTAssertEqual(SidebarRowStyle.allCases.map(\.rawValue), ["flat", "softGloss", "frostedPill", "liquidCapsule"])
    }

    func testTheDefaultIsFlat() {
        XCTAssertEqual(AppearanceSettings.defaults.sidebarRowStyle, .flat)
    }

    // MARK: S-2 Settings saved before the style existed

    func testSettingsSavedWithOnlyTheFourOldValuesDecodeAsFlatAndKeepEveryValue() throws {
        let json = #"{"paneOpacity":0.62,"backdropDim":0.35,"backdrop":"customColor","customColor":{"r":0.25,"g":0.5,"b":0.75}}"#
        let decoded = try decode(json)

        XCTAssertEqual(decoded.sidebarRowStyle, .flat)
        XCTAssertEqual(decoded.paneOpacity, 0.62, accuracy: 1e-12)
        XCTAssertEqual(decoded.backdropDim, 0.35, accuracy: 1e-12)
        XCTAssertEqual(decoded.backdrop, .customColor)
        XCTAssertEqual(decoded.customColor.r, 0.25, accuracy: 1e-12)
        XCTAssertEqual(decoded.customColor.g, 0.5, accuracy: 1e-12)
        XCTAssertEqual(decoded.customColor.b, 0.75, accuracy: 1e-12)
    }

    func testAStoreOpenedOnOldSettingsDrawsFlatAndKeepsTheOldValues() {
        let defaults = appearanceThrowawayDefaults()
        let json = #"{"paneOpacity":0.8,"backdropDim":0.4,"backdrop":"systemMaterial","customColor":{"r":0.1,"g":0.2,"b":0.3}}"#
        defaults.set(Data(json.utf8), forKey: AppearanceStore.settingsKey)

        let reopened = makeStore(defaults)

        XCTAssertEqual(reopened.settings.sidebarRowStyle, .flat)
        XCTAssertEqual(reopened.resolved.sidebarRowStyle, .flat)
        XCTAssertEqual(reopened.settings.paneOpacity, 0.8, accuracy: 1e-9, "the saved values were not thrown away")
        XCTAssertEqual(reopened.settings.backdropDim, 0.4, accuracy: 1e-9)
    }

    // MARK: S-3 An unknown style, and the round trip

    func testAnUnknownStyleDecodesAsFlatAndKeepsTheOtherFourValues() throws {
        let json = #"{"paneOpacity":0.9,"backdropDim":0.15,"backdrop":"customColor","customColor":{"r":0.9,"g":0.8,"b":0.7},"sidebarRowStyle":"chrome"}"#
        let decoded = try decode(json)

        XCTAssertEqual(decoded.sidebarRowStyle, .flat)
        XCTAssertEqual(decoded.paneOpacity, 0.9, accuracy: 1e-12)
        XCTAssertEqual(decoded.backdropDim, 0.15, accuracy: 1e-12)
        XCTAssertEqual(decoded.backdrop, .customColor)
        XCTAssertEqual(decoded.customColor, AppearanceRGB(r: 0.9, g: 0.8, b: 0.7))
    }

    func testEveryStyleSurvivesAnEncodeAndDecode() throws {
        for style in SidebarRowStyle.allCases {
            var settings = AppearanceSettings(paneOpacity: 0.55, backdropDim: 0.45, backdrop: .customColor,
                                              customColor: AppearanceRGB(r: 0.3, g: 0.2, b: 0.1))
            settings.sidebarRowStyle = style
            let decoded = try JSONDecoder().decode(AppearanceSettings.self, from: JSONEncoder().encode(settings))
            XCTAssertEqual(decoded, settings, style.rawValue)
            XCTAssertEqual(decoded.sidebarRowStyle, style, style.rawValue)
        }
    }

    // MARK: S-4 What is drawn

    func testUnderReduceTransparencyIncreaseContrastOrBothTheRowsAreDrawnFlatWhateverIsStored() {
        for style in SidebarRowStyle.allCases {
            for (rt, ic) in [(true, false), (false, true), (true, true)] {
                let resolved = resolve(style, reduceTransparency: rt, increaseContrast: ic)
                XCTAssertEqual(resolved.sidebarRowStyle, .flat, "\(style.rawValue), RT \(rt), IC \(ic)")
                XCTAssertEqual(resolved.settings.sidebarRowStyle, style, "the stored choice is kept: \(style.rawValue)")
            }
        }
    }

    func testWithNeitherOverrideTheStoredStyleIsDrawn() {
        for style in SidebarRowStyle.allCases {
            let resolved = resolve(style, reduceTransparency: false, increaseContrast: false)
            XCTAssertEqual(resolved.sidebarRowStyle, style, style.rawValue)
        }
    }

    // MARK: S-5 The store

    func testTheChoiceIsKeptAtOnceAndReadBackByANewStoreOnTheSameDefaults() {
        for style in SidebarRowStyle.allCases {
            let defaults = appearanceThrowawayDefaults()
            makeStore(defaults).setSidebarRowStyle(style)

            let reopened = makeStore(defaults)
            XCTAssertEqual(reopened.settings.sidebarRowStyle, style, style.rawValue)
            XCTAssertEqual(reopened.resolved.sidebarRowStyle, style, style.rawValue)
        }
    }

    func testEachRealChangePublishesOnceAndSettingTheSameStyleAgainPublishesNothing() {
        let store = makeStore(appearanceThrowawayDefaults())
        var seen: [SidebarRowStyle] = []
        store.$resolved.dropFirst().sink { seen.append($0.sidebarRowStyle) }.store(in: &cancellables)

        store.setSidebarRowStyle(.softGloss)
        XCTAssertEqual(seen, [.softGloss])
        store.setSidebarRowStyle(.softGloss)
        XCTAssertEqual(seen, [.softGloss], "the same style again publishes nothing, so an idle app does no work")
        store.setSidebarRowStyle(.liquidCapsule)
        store.setSidebarRowStyle(.flat)
        store.setSidebarRowStyle(.flat)
        XCTAssertEqual(seen, [.softGloss, .liquidCapsule, .flat])
    }

    func testTurningAnOverrideOnAndOffRepublishesFlatAndThenTheStoredStyleWithoutLosingTheChoice() {
        for override in ["Reduce Transparency", "Increase Contrast"] {
            flags = Flags()
            let store = makeStore(appearanceThrowawayDefaults())
            store.setSidebarRowStyle(.frostedPill)
            XCTAssertEqual(store.resolved.sidebarRowStyle, .frostedPill, "precondition: \(override)")

            func setOverride(_ on: Bool) {
                if override == "Reduce Transparency" { flags.reduceTransparency = on } else { flags.increaseContrast = on }
                postAccessibilityChange()
            }

            setOverride(true)
            waitUntil { store.resolved.sidebarRowStyle == .flat }
            XCTAssertEqual(store.resolved.sidebarRowStyle, .flat, "\(override) on: drawn flat")
            XCTAssertEqual(store.settings.sidebarRowStyle, .frostedPill, "\(override) on: the choice is kept")

            setOverride(false)
            waitUntil { store.resolved.sidebarRowStyle == .frostedPill }
            XCTAssertEqual(store.resolved.sidebarRowStyle, .frostedPill, "\(override) off: the style is back without a relaunch")
        }
    }

    func testChangingTheStyleUnderAnOverrideIsKeptButStillDrawnFlat() {
        flags.reduceTransparency = true
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults)

        store.setSidebarRowStyle(.liquidCapsule)

        XCTAssertEqual(store.resolved.sidebarRowStyle, .flat)
        XCTAssertEqual(makeStore(defaults).settings.sidebarRowStyle, .liquidCapsule, "kept for when the override is turned off")
    }

    func testRestoreDefaultsPutsTheRowsBackToFlat() {
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults)
        store.setSidebarRowStyle(.liquidCapsule)
        XCTAssertEqual(store.resolved.sidebarRowStyle, .liquidCapsule, "precondition")

        store.restoreDefaults()

        XCTAssertEqual(store.settings.sidebarRowStyle, .flat)
        XCTAssertEqual(store.resolved.sidebarRowStyle, .flat)
        XCTAssertEqual(makeStore(defaults).settings.sidebarRowStyle, .flat, "and a relaunch agrees")
    }

    // MARK: S-6 Settings > Appearance

    func testTheSidebarRowsPopUpOffersTheFourStylesInOrderAndStartsOnFlat() {
        openSettings()

        XCTAssertEqual(vc.sidebarRowStylePopUp.accessibilityLabel(), "Sidebar rows")
        XCTAssertEqual(vc.sidebarRowStylePopUp.itemTitles, ["Flat", "Soft gloss", "Frosted pill", "Liquid capsule"])
        XCTAssertEqual(vc.sidebarRowStylePopUp.titleOfSelectedItem, "Flat")
    }

    func testChoosingAStyleInThePopUpChangesTheStoreAtOnce() {
        openSettings()
        let popUp = vc.sidebarRowStylePopUp
        let wanted: [(Int, SidebarRowStyle)] = [(1, .softGloss), (3, .liquidCapsule), (2, .frostedPill), (0, .flat)]

        for (index, style) in wanted {
            popUp.selectItem(at: index)
            popUp.sendAction(popUp.action, to: popUp.target)
            XCTAssertEqual(store.settings.sidebarRowStyle, style, popUp.titleOfSelectedItem ?? "")
            XCTAssertEqual(store.resolved.sidebarRowStyle, style, popUp.titleOfSelectedItem ?? "")
        }
    }

    func testAChangeMadeElsewhereMovesThePopUpsSelection() {
        openSettings()

        store.setSidebarRowStyle(.liquidCapsule)
        XCTAssertEqual(vc.sidebarRowStylePopUp.titleOfSelectedItem, "Liquid capsule")
        store.setSidebarRowStyle(.softGloss)
        XCTAssertEqual(vc.sidebarRowStylePopUp.titleOfSelectedItem, "Soft gloss")
        store.restoreDefaults()
        XCTAssertEqual(vc.sidebarRowStylePopUp.titleOfSelectedItem, "Flat")
    }

    func testThePopUpOpensOnTheStoredStyle() {
        openSettings { $0.setSidebarRowStyle(.frostedPill) }
        XCTAssertEqual(vc.sidebarRowStylePopUp.titleOfSelectedItem, "Frosted pill")
    }

    func testUnderAnOverrideThePopUpStillShowsTheStoredStyleAndANoteSaysTheRowsAreFlat() {
        flags.reduceTransparency = true
        openSettings()

        store.setSidebarRowStyle(.softGloss)

        XCTAssertEqual(store.resolved.sidebarRowStyle, .flat, "precondition: the override is in force")
        XCTAssertEqual(vc.sidebarRowStylePopUp.titleOfSelectedItem, "Soft gloss", "the choice, not what is drawn")
        XCTAssertTrue(vc.notesLabel.stringValue.components(separatedBy: "\n").contains(reduceTransparencyNote), vc.notesLabel.stringValue)
    }

    func testTheNoteGoesWhenTheOverrideIsTurnedOffWhileSettingsIsOpen() {
        openSettings { $0.setSidebarRowStyle(.liquidCapsule) }
        XCTAssertFalse(vc.notesLabel.stringValue.contains("sidebar rows"), "no override, no note")

        flags.increaseContrast = true
        postAccessibilityChange()
        waitUntil { self.vc.notesLabel.stringValue.contains(self.increaseContrastNote) }
        XCTAssertTrue(vc.notesLabel.stringValue.contains(increaseContrastNote), vc.notesLabel.stringValue)

        flags.increaseContrast = false
        postAccessibilityChange()
        waitUntil { !self.vc.notesLabel.stringValue.contains("sidebar rows") }
        XCTAssertFalse(vc.notesLabel.stringValue.contains("sidebar rows"))
        XCTAssertEqual(vc.sidebarRowStylePopUp.titleOfSelectedItem, "Liquid capsule")
    }

    func testTheFlatNoteIsOnlyForAnOverrideWithANonFlatStoredStyle() {
        for style in SidebarRowStyle.allCases {
            let rtOnly = AppearanceSettingsViewController.notes(for: resolve(style, reduceTransparency: true, increaseContrast: false))
            let icOnly = AppearanceSettingsViewController.notes(for: resolve(style, reduceTransparency: false, increaseContrast: true))
            let both = AppearanceSettingsViewController.notes(for: resolve(style, reduceTransparency: true, increaseContrast: true))
            let neither = AppearanceSettingsViewController.notes(for: resolve(style, reduceTransparency: false, increaseContrast: false))
            let named = style.rawValue

            XCTAssertEqual(rtOnly.contains(reduceTransparencyNote), style != .flat, "Reduce Transparency, \(named): \(rtOnly)")
            XCTAssertFalse(rtOnly.contains(increaseContrastNote), "Reduce Transparency, \(named): \(rtOnly)")
            XCTAssertEqual(icOnly.contains(increaseContrastNote), style != .flat, "Increase Contrast, \(named): \(icOnly)")
            XCTAssertFalse(icOnly.contains(reduceTransparencyNote), "Increase Contrast, \(named): \(icOnly)")
            XCTAssertEqual(both.contains(reduceTransparencyNote) || both.contains(increaseContrastNote), style != .flat,
                           "both on, \(named): \(both)")
            XCTAssertFalse(neither.contains { $0.contains("sidebar rows") }, "no override, \(named): \(neither)")
        }
    }

    // MARK: S-14 The styles are drawn by hand

    func testNoChangedSourceFileReachesForTheSystemGlassAPIs() {
        // `#filePath` is `<repo>/macOS/NostromoTests/<this file>`; the sources are beside the tests.
        let macOS = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
        let changed = [
            "Nostromo/UI/Appearance/PaneAppearance.swift",
            "Nostromo/UI/Appearance/AppearanceStore.swift",
            "Nostromo/UI/MainLayout.swift",
            "Nostromo/UI/NavTabItem.swift",
            "Nostromo/UI/TabBarView.swift",
            "Nostromo/UI/Settings/AppearanceSettingsViewController.swift",
            "Nostromo/UI/Sidebar/SidebarRowStyleSpec.swift",
            "Nostromo/UI/Sidebar/SidebarRowStyleRenderer.swift",
        ]
        let forbidden = ["NSGlassEffectView", "glassEffect", "@available(macOS 26"]

        for path in changed {
            let url = macOS.appendingPathComponent(path)
            guard let text = try? String(contentsOf: url, encoding: .utf8) else {
                XCTFail("cannot read \(url.path): the check cannot be skipped")
                continue
            }
            for word in forbidden {
                XCTAssertFalse(text.contains(word), "\(path) uses \(word)")
            }
        }
    }
}
