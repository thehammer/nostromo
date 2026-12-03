import XCTest
import AppKit
import Combine

// `AppearanceStore`: the one app-wide appearance. The four settings are kept the moment they change (so a
// quit or crash straight after still brings them back), a stored value that cannot be read falls back to the
// defaults, and what the windows draw (`resolved`) is republished only when it changes, including when
// Reduce Transparency / Increase Contrast is turned on or off in System Settings.
//
// Every store here has a throwaway defaults suite and an injected environment: no test reads or writes the
// real preferences or the real accessibility switches.

final class AppearanceStoreTests: XCTestCase {

    private typealias S = AppearanceTestSupport

    private final class Flags {
        var reduceTransparency = false
        var increaseContrast = false
    }

    private var cancellables: Set<AnyCancellable> = []

    override func tearDown() {
        cancellables = []
        super.tearDown()
    }

    private func makeStore(_ defaults: UserDefaults, flags: Flags = Flags()) -> AppearanceStore {
        AppearanceStore(defaults: defaults, environment: .init(reduceTransparency: { flags.reduceTransparency },
                                                               increaseContrast: { flags.increaseContrast }))
    }

    private func storedSettings(_ defaults: UserDefaults) -> AppearanceSettings? {
        guard let data = defaults.data(forKey: AppearanceStore.settingsKey) else { return nil }
        return try? JSONDecoder().decode(AppearanceSettings.self, from: data)
    }

    /// Runs the main run loop until `condition` holds (the accessibility notification is delivered on the main queue).
    private func waitUntil(_ condition: @escaping () -> Bool, timeout: TimeInterval = 5) {
        let expectation = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in condition() }, object: nil)
        wait(for: [expectation], timeout: timeout)
    }

    private func postAccessibilityChange() {
        NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
    }

    // MARK: Start-up

    func testWithNothingStoredTheStoreHoldsTheDefaults() {
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults)
        XCTAssertEqual(store.settings, .defaults)
        XCTAssertEqual(store.resolved.settings, .defaults)
        XCTAssertNil(defaults.object(forKey: AppearanceStore.settingsKey), "reading stores nothing")
    }

    func testUnreadableStoredValuesFallBackToTheDefaults() {
        let unreadable: [Any] = ["not json at all", Data([0xFF, 0x00, 0x13]), 42, Data("{\"paneOpacity\": \"lots\"}".utf8), Data()]
        for value in unreadable {
            let defaults = appearanceThrowawayDefaults()
            defaults.set(value, forKey: AppearanceStore.settingsKey)
            let store = makeStore(defaults)
            XCTAssertEqual(store.settings, .defaults, "\(value)")
            XCTAssertEqual(store.resolved.settings, .defaults, "\(value)")
        }
    }

    func testAStoredValueOutOfRangeIsClampedWhenRead() throws {
        let defaults = appearanceThrowawayDefaults()
        var wild = AppearanceSettings.defaults
        wild.paneOpacity = 0.1
        wild.backdropDim = 4
        defaults.set(try JSONEncoder().encode(wild), forKey: AppearanceStore.settingsKey)

        let store = makeStore(defaults)
        XCTAssertEqual(store.settings.paneOpacity, 0.5, accuracy: 1e-9)
        XCTAssertEqual(store.settings.backdropDim, 1, accuracy: 1e-9)
    }

    // MARK: Each setter persists, and a new store reads it back

    func testPaneOpacityIsKeptAtOnceAndReadBackByANewStore() {
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults)
        store.setPaneOpacity(0.55)

        XCTAssertEqual(store.settings.paneOpacity, 0.55, accuracy: 1e-9)
        XCTAssertEqual(storedSettings(defaults)?.paneOpacity ?? 0, 0.55, accuracy: 1e-9, "written the moment it changed")
        XCTAssertEqual(makeStore(defaults).settings.paneOpacity, 0.55, accuracy: 1e-9)
    }

    func testBackdropDimIsKeptAtOnceAndReadBackByANewStore() {
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults)
        store.setBackdropDim(0.2)

        XCTAssertEqual(store.settings.backdropDim, 0.2, accuracy: 1e-9)
        XCTAssertEqual(storedSettings(defaults)?.backdropDim ?? -1, 0.2, accuracy: 1e-9)
        XCTAssertEqual(makeStore(defaults).settings.backdropDim, 0.2, accuracy: 1e-9)
    }

    func testTheBackdropChoiceIsKeptAndReadBack() {
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults)
        store.setBackdrop(.customColor)

        XCTAssertEqual(store.settings.backdrop, .customColor)
        XCTAssertEqual(makeStore(defaults).settings.backdrop, .customColor)
        store.setBackdrop(.systemMaterial)
        XCTAssertEqual(makeStore(defaults).settings.backdrop, .systemMaterial)
    }

    func testTheCustomColourIsKeptAsItsOwnComponentsWithNoAlphaAndReadBack() {
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults)
        store.setCustomColor(NSColor(srgbRed: 0.2, green: 0.4, blue: 0.6, alpha: 0.3))

        XCTAssertEqual(store.settings.customColor.r, 0.2, accuracy: 1e-6)
        XCTAssertEqual(store.settings.customColor.g, 0.4, accuracy: 1e-6)
        XCTAssertEqual(store.settings.customColor.b, 0.6, accuracy: 1e-6)
        let reopened = makeStore(defaults).settings.customColor
        XCTAssertEqual(reopened.r, 0.2, accuracy: 1e-6)
        XCTAssertEqual(reopened.g, 0.4, accuracy: 1e-6)
        XCTAssertEqual(reopened.b, 0.6, accuracy: 1e-6)
    }

    func testAllFourSettingsTogetherSurviveARelaunch() {
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults)
        store.setPaneOpacity(0.8)
        store.setBackdropDim(0.35)
        store.setBackdrop(.customColor)
        store.setCustomColor(NSColor(srgbRed: 0.5, green: 0.25, blue: 0.125, alpha: 1))

        let reopened = makeStore(defaults)
        XCTAssertEqual(reopened.settings, store.settings)
        XCTAssertEqual(reopened.resolved, store.resolved)
    }

    // MARK: Clamping

    func testValuesOutsideTheRangesAreClampedBeforeTheyAreKept() {
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults)

        store.setPaneOpacity(0.2)
        XCTAssertEqual(store.settings.paneOpacity, 0.5, accuracy: 1e-9)
        store.setPaneOpacity(7)
        XCTAssertEqual(store.settings.paneOpacity, 1, accuracy: 1e-9)
        store.setBackdropDim(-2)
        XCTAssertEqual(store.settings.backdropDim, 0, accuracy: 1e-9)
        store.setBackdropDim(3)
        XCTAssertEqual(store.settings.backdropDim, 1, accuracy: 1e-9)

        XCTAssertEqual(storedSettings(defaults)?.paneOpacity ?? 0, 1, accuracy: 1e-9, "what is kept is the clamped value")
        XCTAssertEqual(storedSettings(defaults)?.backdropDim ?? -1, 1, accuracy: 1e-9)
    }

    // MARK: Restore Defaults

    func testRestoreDefaultsForgetsTheChoiceAndPublishesTheDefaults() {
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults)
        store.setPaneOpacity(0.55)
        store.setBackdropDim(0.1)
        store.setBackdrop(.customColor)
        store.setCustomColor(NSColor(srgbRed: 0.9, green: 0.9, blue: 0.1, alpha: 1))

        store.restoreDefaults()

        XCTAssertEqual(store.settings, .defaults)
        XCTAssertEqual(store.resolved.settings, .defaults)
        XCTAssertNil(defaults.object(forKey: AppearanceStore.settingsKey), "the key is removed, not overwritten")
        XCTAssertEqual(makeStore(defaults).settings, .defaults)
    }

    func testRestoreDefaultsPublishesWhatTheWindowsDraw() {
        let store = makeStore(appearanceThrowawayDefaults())
        store.setPaneOpacity(0.55)
        var seen: [ResolvedAppearance] = []
        store.$resolved.dropFirst().sink { seen.append($0) }.store(in: &cancellables)

        store.restoreDefaults()

        XCTAssertEqual(seen.last?.settings, .defaults)
    }

    // MARK: Publishing

    func testSettingTheSameValueTwicePublishesTheResolvedAppearanceOnce() {
        let store = makeStore(appearanceThrowawayDefaults())
        var count = 0
        store.$resolved.dropFirst().sink { _ in count += 1 }.store(in: &cancellables)

        store.setBackdropDim(0.4)
        store.setBackdropDim(0.4)

        XCTAssertEqual(count, 1, "an unchanged value publishes nothing, so an idle app does no work")
    }

    func testSettingAValueThatClampsToWhatIsAlreadyThereAlsoPublishesNothing() {
        let store = makeStore(appearanceThrowawayDefaults())
        store.setPaneOpacity(0.5)
        var count = 0
        store.$resolved.dropFirst().sink { _ in count += 1 }.store(in: &cancellables)

        store.setPaneOpacity(0.1)

        XCTAssertEqual(count, 0)
    }

    func testEachChangeOfASettingPublishesTheNewResolvedAppearance() {
        let store = makeStore(appearanceThrowawayDefaults())
        var seen: [ResolvedAppearance] = []
        store.$resolved.dropFirst().sink { seen.append($0) }.store(in: &cancellables)

        store.setPaneOpacity(0.9)
        store.setBackdropDim(0.3)
        store.setBackdrop(.customColor)
        store.setCustomColor(NSColor(srgbRed: 0.1, green: 0.2, blue: 0.3, alpha: 1))

        XCTAssertEqual(seen.count, 4)
        XCTAssertEqual(seen.map { $0.settings.paneOpacity }.first ?? 0, 0.9, accuracy: 1e-9)
        XCTAssertEqual(seen.last?.settings, store.settings)
        XCTAssertEqual(store.resolved, seen.last)
    }

    // MARK: Reduce Transparency and Increase Contrast, live

    func testTurningReduceTransparencyOnAndOffInSystemSettingsRepublishesLive() {
        let flags = Flags()
        let store = makeStore(appearanceThrowawayDefaults(), flags: flags)
        XCTAssertFalse(store.resolved.isOpaque)

        flags.reduceTransparency = true
        postAccessibilityChange()
        waitUntil { store.resolved.isOpaque }
        XCTAssertTrue(store.resolved.isOpaque)
        XCTAssertEqual(store.resolved.opaqueReason, .reduceTransparency)
        XCTAssertEqual(store.settings, .defaults, "the operator's values are kept")

        flags.reduceTransparency = false
        postAccessibilityChange()
        waitUntil { !store.resolved.isOpaque }
        XCTAssertFalse(store.resolved.isOpaque, "turning it off brings the operator's look back without a relaunch")
        XCTAssertEqual(store.resolved.opaqueReason, .none)
    }

    func testTurningIncreaseContrastOnRepublishesOpaqueForThatReason() {
        let flags = Flags()
        let store = makeStore(appearanceThrowawayDefaults(), flags: flags)

        flags.increaseContrast = true
        postAccessibilityChange()
        waitUntil { store.resolved.isOpaque }
        XCTAssertEqual(store.resolved.opaqueReason, .increaseContrast)
    }

    func testAnAccessibilityNotificationThatChangesNothingPublishesNothing() {
        let flags = Flags()
        let store = makeStore(appearanceThrowawayDefaults(), flags: flags)
        var count = 0
        store.$resolved.dropFirst().sink { _ in count += 1 }.store(in: &cancellables)

        postAccessibilityChange()           // nothing changed
        flags.reduceTransparency = true
        postAccessibilityChange()           // observers run in order: once this one has landed the first has too
        waitUntil { store.resolved.isOpaque }

        XCTAssertEqual(count, 1, "only the real change republished")
    }

    func testAStoreStartedWithReduceTransparencyAlreadyOnIsOpaqueFromTheStart() {
        let flags = Flags()
        flags.reduceTransparency = true
        let store = makeStore(appearanceThrowawayDefaults(), flags: flags)
        XCTAssertTrue(store.resolved.isOpaque)
        XCTAssertEqual(store.resolved.opaqueReason, .reduceTransparency)
    }

    func testChangingASettingWhileReduceTransparencyIsOnKeepsThePanesOpaque() {
        let flags = Flags()
        flags.reduceTransparency = true
        let defaults = appearanceThrowawayDefaults()
        let store = makeStore(defaults, flags: flags)

        store.setPaneOpacity(0.6)

        XCTAssertEqual(store.settings.paneOpacity, 0.6, accuracy: 1e-9, "the slider still works and its value is kept")
        XCTAssertEqual(store.resolved.opacity(for: .terminal), 1, accuracy: 1e-9)
        XCTAssertEqual(makeStore(defaults).settings.paneOpacity, 0.6, accuracy: 1e-9)
    }

    // MARK: The per-type speed fallback (hidden setting)

    func testKindsNamedInTheHiddenSpeedSettingAreDrawnOpaqueAndUnknownNamesAreIgnored() {
        let defaults = appearanceThrowawayDefaults()
        defaults.set(["terminal", "reviewSide", "no-such-kind"], forKey: AppearanceStore.opaqueForSpeedKey)
        let store = makeStore(defaults)

        XCTAssertEqual(store.resolved.opaqueForSpeed, [.terminal, .reviewSide])
        XCTAssertEqual(store.resolved.opacity(for: .terminal), 1, accuracy: 1e-9)
        XCTAssertEqual(store.resolved.opacity(for: .reviewSide), 1, accuracy: 1e-9)
        XCTAssertEqual(store.resolved.opacity(for: .transcript), store.settings.paneOpacity, accuracy: 1e-9)
    }

    func testWithNoSpeedSettingNoKindIsDrawnOpaqueForSpeed() {
        let store = makeStore(appearanceThrowawayDefaults())
        XCTAssertEqual(store.resolved.opaqueForSpeed, [])
    }

    func testAnUnreadableSpeedSettingIsIgnored() {
        let defaults = appearanceThrowawayDefaults()
        defaults.set("terminal", forKey: AppearanceStore.opaqueForSpeedKey)   // not an array
        XCTAssertEqual(makeStore(defaults).resolved.opaqueForSpeed, [])
    }
}
