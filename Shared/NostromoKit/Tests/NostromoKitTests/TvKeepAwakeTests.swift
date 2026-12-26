// NostromoKit — TvKeepAwakeTests.swift
//
// The wall keeps the Apple TV awake while it is on screen (plan TA3, TA3-7): the idle timer is disabled only
// when the wall is in front AND the person's setting is on, and the setting defaults to on. The one place the
// wall stores anything is this switch (`tv.keep-awake` in UserDefaults).

import XCTest
@testable import NostromoKit

final class TvKeepAwakeTests: XCTestCase {

    private var suites: [String] = []

    override func tearDown() {
        for suite in suites { UserDefaults().removePersistentDomain(forName: suite) }
        suites = []
        super.tearDown()
    }

    private func throwawayDefaults() throws -> UserDefaults {
        let suite = "tv-keep-awake-tests-\(UUID().uuidString)"
        suites.append(suite)
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defaults.removePersistentDomain(forName: suite)
        return defaults
    }

    // MARK: Policy

    func testTheIdleTimerIsDisabledOnlyWhenTheSettingIsOnAndTheWallIsInFront() {
        XCTAssertTrue(TvKeepAwake.idleTimerDisabled(settingOn: true, inFront: true))
        XCTAssertFalse(TvKeepAwake.idleTimerDisabled(settingOn: true, inFront: false), "never in the background")
        XCTAssertFalse(TvKeepAwake.idleTimerDisabled(settingOn: false, inFront: true), "the person turned it off")
        XCTAssertFalse(TvKeepAwake.idleTimerDisabled(settingOn: false, inFront: false))
    }

    // MARK: Setting

    func testKeepAwakeIsOnByDefault() throws {
        let setting = TvKeepAwakeSetting(defaults: try throwawayDefaults())
        XCTAssertTrue(setting.isOn)
    }

    func testTheSettingIsStoredUnderTheDocumentedKey() throws {
        XCTAssertEqual(TvKeepAwakeSetting.key, "tv.keep-awake")
        let defaults = try throwawayDefaults()
        let setting = TvKeepAwakeSetting(defaults: defaults)
        setting.isOn = false
        XCTAssertEqual(defaults.object(forKey: "tv.keep-awake") as? Bool, false)
    }

    func testTurningItOffSticksAndTurningItBackOnWorks() throws {
        let defaults = try throwawayDefaults()
        let setting = TvKeepAwakeSetting(defaults: defaults)

        setting.isOn = false
        XCTAssertFalse(setting.isOn)
        XCTAssertFalse(TvKeepAwakeSetting(defaults: defaults).isOn, "a new launch reads the saved choice")

        setting.isOn = true
        XCTAssertTrue(setting.isOn)
        XCTAssertTrue(TvKeepAwakeSetting(defaults: defaults).isOn)
    }

    func testTheSettingDoesNotLeakBetweenStores() throws {
        let one = TvKeepAwakeSetting(defaults: try throwawayDefaults())
        let two = TvKeepAwakeSetting(defaults: try throwawayDefaults())
        one.isOn = false
        XCTAssertTrue(two.isOn)
    }
}
