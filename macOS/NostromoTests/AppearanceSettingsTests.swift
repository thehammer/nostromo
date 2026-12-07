import XCTest
import AppKit

// Settings > Appearance (docs/prds/sidebar-appearance.md, "Settings" and slice 2 items 2, 3, 6, 10, 12):
// four controls and Restore Defaults, all live (each action reaches the store at once, there is no Apply),
// and the notes that say when what is drawn is not what was asked: "Dimmed further to keep text readable.",
// the Reduce Transparency / Increase Contrast overrides, and a pane type that falls back to opaque for speed.
//
// The controls are driven the way a person drives them (a slider's value changed and its action sent, a
// radio clicked, the colour well's colour changed and its action sent). Each test has its own store over a
// throwaway defaults suite and an injected accessibility environment. The Settings panel is only ever
// ordered in at alpha 0 and is put back as it was.

@MainActor
final class AppearanceSettingsTests: XCTestCase {

    private typealias S = AppearanceTestSupport

    private final class Flags {
        var reduceTransparency = false
        var increaseContrast = false
    }

    private var flags = Flags()
    private var store: AppearanceStore!
    private var vc: AppearanceSettingsViewController!
    private var restorePanel: (() -> Void)?

    override func setUp() {
        super.setUp()
        flags = Flags()
        store = nil
        vc = nil
    }

    override func tearDown() {
        restorePanel?()
        restorePanel = nil
        vc = nil
        store = nil
        super.tearDown()
    }

    @discardableResult
    private func openSettings(defaults: UserDefaults? = nil, settings: ((AppearanceStore) -> Void)? = nil) -> AppearanceSettingsViewController {
        let f = flags
        let s = AppearanceStore(defaults: defaults ?? appearanceThrowawayDefaults(),
                                environment: .init(reduceTransparency: { f.reduceTransparency },
                                                   increaseContrast: { f.increaseContrast }))
        settings?(s)
        store = s
        let controller = AppearanceSettingsViewController(store: s, colourPanel: FakeColourPanel())
        controller.loadViewIfNeeded()
        controller.view.layoutSubtreeIfNeeded()
        vc = controller
        return controller
    }

    private func move(_ slider: NSSlider, to value: Double) {
        slider.doubleValue = value
        slider.sendAction(slider.action, to: slider.target)
    }

    private func notes() -> [String] {
        let text = vc.notesLabel.stringValue
        return text.isEmpty ? [] : text.components(separatedBy: "\n")
    }

    private func waitUntil(_ condition: @escaping () -> Bool, timeout: TimeInterval = 5) {
        let expectation = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in condition() }, object: nil)
        wait(for: [expectation], timeout: timeout)
    }

    // MARK: The window's sections

    func testTheSectionsAreBackedByTheKeyboardAndAppearanceControllers() {
        let sections = SettingsWindowController.makeSections()
        XCTAssertEqual(sections.map(\.label), ["Keyboard", "Appearance", "Daemon", "Devices"])
        XCTAssertTrue(sections[0].viewController is KeyboardSettingsViewController)
        XCTAssertTrue(sections[1].viewController is AppearanceSettingsViewController)
    }

    func testTheAppearanceSectionIsTitledAppearance() {
        openSettings()
        XCTAssertEqual(vc.title, "Appearance")
    }

    func testTheSettingsPanelOpensKeyboardFirstAndHasRoomForTheAppearanceSection() throws {
        let panel = SettingsWindowController.shared.panel
        let tabs = try XCTUnwrap(panel.contentViewController as? NSTabViewController)
        let wasVisible = panel.isVisible, wasAlpha = panel.alphaValue, wasIndex = tabs.selectedTabViewItemIndex
        restorePanel = {
            tabs.selectedTabViewItemIndex = wasIndex
            panel.alphaValue = wasAlpha
            if !wasVisible { panel.orderOut(nil) }
        }
        XCTAssertEqual(tabs.tabViewItems.map(\.label), ["Keyboard", "Appearance", "Daemon", "Devices"])
        XCTAssertEqual(tabs.selectedTabViewItemIndex, 0, "Keyboard is the first section")

        panel.alphaValue = 0          // never visible: off-screen in effect
        panel.orderFront(nil)
        tabs.selectedTabViewItemIndex = 1
        let section = try XCTUnwrap(tabs.tabViewItems[1].viewController).view
        section.layoutSubtreeIfNeeded()
        let needed = section.fittingSize
        XCTAssertGreaterThan(needed.height, 0, "precondition: the section lays out to a size of its own")

        func content() -> NSSize { panel.contentRect(forFrameRect: panel.frame).size }
        waitUntil { content().width >= needed.width - 0.5 && content().height >= needed.height - 0.5 }
        XCTAssertGreaterThanOrEqual(content().width, needed.width - 0.5, "nothing of the Appearance section is cut off")
        XCTAssertGreaterThanOrEqual(content().height, needed.height - 0.5, "nothing of the Appearance section is cut off")
    }

    // MARK: What the controls show

    func testTheControlsShowTheDefaults() {
        openSettings()
        XCTAssertEqual(vc.paneOpacitySlider.doubleValue, 70, accuracy: 0.01)
        XCTAssertEqual(vc.backdropDimSlider.doubleValue, 70, accuracy: 0.01)
        XCTAssertEqual(vc.paneOpacityLabel.stringValue, "70%")
        XCTAssertEqual(vc.backdropDimLabel.stringValue, "70%")
        XCTAssertEqual(vc.systemMaterialButton.state, .on)
        XCTAssertEqual(vc.customColourButton.state, .off)
        XCTAssertFalse(vc.colorWell.isEnabled, "the colour well is for Custom colour only")
        XCTAssertEqual(vc.restoreButton.title, "Restore Defaults")
    }

    func testTheSlidersHaveThePRDsRangesAndAreContinuousSoTheWindowsChangeWhileDragging() {
        openSettings()
        XCTAssertEqual(vc.paneOpacitySlider.minValue, 50, accuracy: 0.01)
        XCTAssertEqual(vc.paneOpacitySlider.maxValue, 100, accuracy: 0.01)
        XCTAssertEqual(vc.backdropDimSlider.minValue, 0, accuracy: 0.01)
        XCTAssertEqual(vc.backdropDimSlider.maxValue, 100, accuracy: 0.01)
        XCTAssertTrue(vc.paneOpacitySlider.isContinuous)
        XCTAssertTrue(vc.backdropDimSlider.isContinuous)
        XCTAssertTrue(vc.colorWell.isContinuous, "dragging in the colour picker changes the windows as it goes")
    }

    func testControlsStartFromWhatIsStored() {
        openSettings { s in
            s.setPaneOpacity(0.85)
            s.setBackdropDim(0.15)
            s.setBackdrop(.customColor)
        }
        XCTAssertEqual(vc.paneOpacitySlider.doubleValue, 85, accuracy: 0.01)
        XCTAssertEqual(vc.backdropDimSlider.doubleValue, 15, accuracy: 0.01)
        XCTAssertEqual(vc.paneOpacityLabel.stringValue, "85%")
        XCTAssertEqual(vc.backdropDimLabel.stringValue, "15%")
        XCTAssertEqual(vc.customColourButton.state, .on)
        XCTAssertEqual(vc.systemMaterialButton.state, .off)
        XCTAssertTrue(vc.colorWell.isEnabled)
    }

    func testAChangeMadeElsewhereMovesTheControls() {
        openSettings()
        store.setPaneOpacity(0.9)
        store.setBackdropDim(0.25)
        XCTAssertEqual(vc.paneOpacitySlider.doubleValue, 90, accuracy: 0.01)
        XCTAssertEqual(vc.paneOpacityLabel.stringValue, "90%")
        XCTAssertEqual(vc.backdropDimSlider.doubleValue, 25, accuracy: 0.01)
        XCTAssertEqual(vc.backdropDimLabel.stringValue, "25%")
    }

    // MARK: Each control acts at once

    func testMovingThePaneOpacitySliderChangesTheStoreAtOnceAndUpdatesItsLabel() {
        openSettings()
        move(vc.paneOpacitySlider, to: 60)
        XCTAssertEqual(store.settings.paneOpacity, 0.60, accuracy: 1e-6)
        XCTAssertEqual(vc.paneOpacityLabel.stringValue, "60%")
        move(vc.paneOpacitySlider, to: 100)
        XCTAssertEqual(store.settings.paneOpacity, 1.0, accuracy: 1e-6)
        XCTAssertEqual(vc.paneOpacityLabel.stringValue, "100%")
    }

    func testMovingTheBackdropDimSliderChangesTheStoreAtOnceAndUpdatesItsLabel() {
        openSettings()
        move(vc.backdropDimSlider, to: 20)
        XCTAssertEqual(store.settings.backdropDim, 0.20, accuracy: 1e-6)
        XCTAssertEqual(vc.backdropDimLabel.stringValue, "20%")
        move(vc.backdropDimSlider, to: 0)
        XCTAssertEqual(store.settings.backdropDim, 0, accuracy: 1e-6)
        XCTAssertEqual(vc.backdropDimLabel.stringValue, "0%")
    }

    func testChoosingCustomColourSwitchesTheBackdropAndEnablesTheWellAndSystemMaterialUndoesBoth() {
        openSettings()
        vc.customColourButton.performClick(nil)
        XCTAssertEqual(store.settings.backdrop, .customColor)
        XCTAssertTrue(vc.colorWell.isEnabled)
        XCTAssertEqual(vc.customColourButton.state, .on)
        XCTAssertEqual(vc.systemMaterialButton.state, .off, "the two are one radio group")

        vc.systemMaterialButton.performClick(nil)
        XCTAssertEqual(store.settings.backdrop, .systemMaterial)
        XCTAssertFalse(vc.colorWell.isEnabled)
        XCTAssertEqual(vc.systemMaterialButton.state, .on)
        XCTAssertEqual(vc.customColourButton.state, .off)
    }

    func testThePickedColourIsStoredAsItsComponentsWithNoAlpha() {
        openSettings()
        vc.customColourButton.performClick(nil)
        vc.colorWellActivated()

        vc.colorWell.color = NSColor(srgbRed: 0.2, green: 0.4, blue: 0.6, alpha: 0.35)
        vc.colorWell.sendAction(vc.colorWell.action, to: vc.colorWell.target)

        XCTAssertEqual(store.settings.customColor.r, 0.2, accuracy: 1e-3)
        XCTAssertEqual(store.settings.customColor.g, 0.4, accuracy: 1e-3)
        XCTAssertEqual(store.settings.customColor.b, 0.6, accuracy: 1e-3)
        XCTAssertEqual(S.rgb(store.settings.customColor.nsColor).3, 1, accuracy: 1e-9, "the colour is opaque: there is nowhere to keep an alpha")
    }

    // MARK: Restore Defaults

    func testRestoreDefaultsResetsAllFourSettingsAndEveryControl() {
        openSettings { s in
            s.setPaneOpacity(0.55)
            s.setBackdropDim(0.15)
            s.setBackdrop(.customColor)
            s.setCustomColor(NSColor(srgbRed: 0.9, green: 0.8, blue: 0.1, alpha: 1))
        }
        XCTAssertNotEqual(store.settings, .defaults, "precondition")

        vc.restoreButton.performClick(nil)

        XCTAssertEqual(store.settings, .defaults)
        XCTAssertEqual(vc.paneOpacitySlider.doubleValue, 70, accuracy: 0.01)
        XCTAssertEqual(vc.backdropDimSlider.doubleValue, 70, accuracy: 0.01)
        XCTAssertEqual(vc.paneOpacityLabel.stringValue, "70%")
        XCTAssertEqual(vc.backdropDimLabel.stringValue, "70%")
        XCTAssertEqual(vc.systemMaterialButton.state, .on)
        XCTAssertEqual(vc.customColourButton.state, .off)
        XCTAssertFalse(vc.colorWell.isEnabled)
        let well = S.rgb(vc.colorWell.color)
        XCTAssertEqual(well.0, 0.16, accuracy: 1e-3, "the well shows the default colour again")
        XCTAssertEqual(well.1, 0.13, accuracy: 1e-3)
        XCTAssertEqual(well.2, 0.11, accuracy: 1e-3)
    }

    // MARK: "Dimmed further to keep text readable."

    func testNoNoteAtTheDefaults() {
        openSettings()
        XCTAssertEqual(notes(), [])
        XCTAssertTrue(vc.notesLabel.isHidden, "no empty gap where a note would be")
    }

    func testAPaleCustomColourWithNoDimAtHalfOpacityIsSaidToBeDimmedFurther() {
        openSettings()
        vc.customColourButton.performClick(nil)
        vc.colorWellActivated()
        vc.colorWell.color = S.white
        vc.colorWell.sendAction(vc.colorWell.action, to: vc.colorWell.target)
        move(vc.backdropDimSlider, to: 0)
        move(vc.paneOpacitySlider, to: 50)

        XCTAssertTrue(store.resolved.dimmedFurther, "precondition: this combination breaks the floor")
        XCTAssertTrue(notes().contains("Dimmed further to keep text readable."), "\(notes())")
        XCTAssertFalse(vc.notesLabel.isHidden)
        XCTAssertEqual(vc.backdropDimSlider.doubleValue, 0, accuracy: 0.01, "the slider still shows what the operator chose")
        XCTAssertEqual(store.settings.backdropDim, 0, accuracy: 1e-9, "and the stored value is untouched")
    }

    func testTheDimmedFurtherNoteIsThereWhenSettingsOpenOnSuchACombinationAndGoesWhenItIsFixed() {
        openSettings { s in
            s.setBackdrop(.customColor)
            s.setCustomColor(S.white)
            s.setBackdropDim(0)
            s.setPaneOpacity(0.5)
        }
        XCTAssertTrue(notes().contains("Dimmed further to keep text readable."))

        move(vc.paneOpacitySlider, to: 100)
        XCTAssertFalse(notes().contains("Dimmed further to keep text readable."), "opaque panes need no extra dimming")
        XCTAssertTrue(vc.notesLabel.isHidden)
    }

    // MARK: Reduce Transparency and Increase Contrast

    func testReduceTransparencyIsSaidAndTheSlidersStayMovable() {
        flags.reduceTransparency = true
        openSettings()

        XCTAssertTrue(notes().contains("Reduce Transparency is on: panes are drawn opaque."), "\(notes())")
        XCTAssertTrue(vc.paneOpacitySlider.isEnabled)
        XCTAssertTrue(vc.backdropDimSlider.isEnabled)

        move(vc.paneOpacitySlider, to: 60)
        XCTAssertEqual(store.settings.paneOpacity, 0.6, accuracy: 1e-6, "the value is kept for when the override is turned off")
    }

    func testIncreaseContrastIsSaidTheSameWay() {
        flags.increaseContrast = true
        openSettings()

        XCTAssertTrue(notes().contains("Increase Contrast is on: panes are drawn opaque."), "\(notes())")
        XCTAssertFalse(notes().contains { $0.hasPrefix("Reduce Transparency") })
        XCTAssertTrue(vc.paneOpacitySlider.isEnabled)
        XCTAssertTrue(vc.backdropDimSlider.isEnabled)
    }

    func testTheOverrideNoteAppearsAndGoesWhenTheSystemSwitchChangesWhileSettingsIsOpen() {
        openSettings()
        XCTAssertEqual(notes(), [])

        flags.reduceTransparency = true
        NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
        waitUntil { self.notes().contains("Reduce Transparency is on: panes are drawn opaque.") }
        XCTAssertTrue(notes().contains("Reduce Transparency is on: panes are drawn opaque."))

        flags.reduceTransparency = false
        NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
        waitUntil { self.notes().isEmpty }
        XCTAssertEqual(notes(), [])
        XCTAssertTrue(vc.notesLabel.isHidden)
    }

    // MARK: A pane type that fell back to opaque for speed

    func testAPaneTypeDrawnOpaqueForSpeedSaysSoBelowOneHundredPercentAndNotAt100() {
        let defaults = appearanceThrowawayDefaults()
        defaults.set(["terminal"], forKey: AppearanceStore.opaqueForSpeedKey)
        openSettings(defaults: defaults)

        XCTAssertTrue(notes().contains("Terminals are drawn opaque for speed."), "\(notes())")
        XCTAssertFalse(vc.notesLabel.isHidden)

        move(vc.paneOpacitySlider, to: 100)
        XCTAssertFalse(notes().contains("Terminals are drawn opaque for speed."), "at 100% every pane is opaque anyway")
        XCTAssertEqual(notes(), [])

        move(vc.paneOpacitySlider, to: 90)
        XCTAssertTrue(notes().contains("Terminals are drawn opaque for speed."), "it comes back as soon as panes are translucent again")
    }

    func testEachSpeedFallbackKindGetsItsOwnLine() {
        let defaults = appearanceThrowawayDefaults()
        defaults.set(["terminal", "reviewSide"], forKey: AppearanceStore.opaqueForSpeedKey)
        openSettings(defaults: defaults)

        XCTAssertTrue(notes().contains("Terminals are drawn opaque for speed."), "\(notes())")
        XCTAssertTrue(notes().contains("The review side pane is drawn opaque for speed."), "\(notes())")
    }

    func testNoSpeedNoteWhenNothingFellBack() {
        openSettings()
        XCTAssertFalse(notes().contains { $0.hasSuffix("opaque for speed.") })
    }
}
