import XCTest
import AppKit

// The shared colour panel belongs to Settings only while the Appearance well is driving it: closing Settings,
// losing key to something else, or leaving Custom colour puts it away, restores its `showsAlpha`, and stops a
// colour from reaching the store. A fake stands in for the panel: nothing is shown on screen.

final class FakeColourPanel: ColourPanelControlling {
    var showsAlpha = true
    private(set) var orderOutCount = 0

    func orderOut() { orderOutCount += 1 }
}

@MainActor
final class ColourPanelLifetimeTests: XCTestCase {

    private var store: AppearanceStore!
    private var panel: FakeColourPanel!
    private var vc: AppearanceSettingsViewController!

    override func setUp() {
        super.setUp()
        store = AppearanceStore(defaults: appearanceThrowawayDefaults(),
                                environment: .init(reduceTransparency: { false }, increaseContrast: { false }))
        panel = FakeColourPanel()
        vc = AppearanceSettingsViewController(store: store, colourPanel: panel)
        vc.loadViewIfNeeded()
    }

    override func tearDown() {
        vc = nil; panel = nil; store = nil
        super.tearDown()
    }

    private func pick(_ r: Double) {
        vc.colorWell.color = NSColor(srgbRed: r, green: 0.5, blue: 0.5, alpha: 1)
        vc.colorWell.sendAction(vc.colorWell.action, to: vc.colorWell.target)
    }

    func testActivatingTheWellHidesAlphaAndDeactivatingRestoresIt() {
        panel.showsAlpha = true
        vc.customColourButton.performClick(nil)
        vc.colorWellActivated()
        XCTAssertFalse(panel.showsAlpha)
        vc.colorWellDeactivated()
        XCTAssertTrue(panel.showsAlpha, "the previous value comes back")
    }

    func testClosingSettingsWithTheWellActiveOrdersThePanelOutAndRestoresAlpha() {
        panel.showsAlpha = true
        vc.customColourButton.performClick(nil)
        vc.colorWellActivated()

        vc.settingsDidDismiss()

        XCTAssertFalse(vc.isEditingColour)
        XCTAssertEqual(panel.orderOutCount, 1)
        XCTAssertTrue(panel.showsAlpha)
    }

    func testDismissingWithoutAnActiveWellLeavesAnotherPartsPanelAlone() {
        vc.settingsDidDismiss()
        XCTAssertEqual(panel.orderOutCount, 0)
    }

    func testChoosingSystemMaterialPutsThePanelAway() {
        panel.showsAlpha = true
        vc.customColourButton.performClick(nil)
        vc.colorWellActivated()

        vc.systemMaterialButton.performClick(nil)

        XCTAssertFalse(vc.isEditingColour)
        XCTAssertEqual(panel.orderOutCount, 1)
        XCTAssertTrue(panel.showsAlpha)
    }

    func testAColourDeliveredAfterDeactivationDoesNotChangeTheStore() {
        vc.customColourButton.performClick(nil)
        vc.colorWellActivated()
        vc.settingsDidDismiss()
        let before = store.settings.customColor

        pick(0.9)

        XCTAssertEqual(store.settings.customColor, before)
    }

    func testAColourDeliveredAfterSwitchingToSystemMaterialDoesNotChangeTheStore() {
        vc.customColourButton.performClick(nil)
        vc.colorWellActivated()
        vc.systemMaterialButton.performClick(nil)
        let before = store.settings.customColor

        pick(0.9)

        XCTAssertEqual(store.settings.customColor, before)
    }

    func testAColourDeliveredWhileActiveAndCustomChangesTheStore() {
        vc.customColourButton.performClick(nil)
        vc.colorWellActivated()

        pick(0.9)

        XCTAssertEqual(store.settings.customColor.r, 0.9, accuracy: 1e-3)
    }

    func testTheSettingsPanelTellsItsOwnerWhenItCloses() {
        let panel = SettingsPanel(contentRect: .zero, styleMask: [.titled, .closable], backing: .buffered, defer: true)
        var dismissals = 0
        panel.onDismiss = { dismissals += 1 }
        panel.close()
        XCTAssertEqual(dismissals, 1)
    }
}
