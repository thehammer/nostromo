import AppKit
import XCTest

// The keep-awake section of Settings: the daemon's `keep_awake_state` frame decodes (the golden is the
// Rust serialiser's output, tests/fixtures/keep_awake/frame-keep-awake-state.json), every reason has a
// line, an unknown reason is tolerated, and the switch follows the daemon rather than its own click.

final class KeepAwakeSettingsTests: XCTestCase {

    /// Copied from tests/fixtures/keep_awake/frame-keep-awake-state.json.
    private let golden = """
{
  "type": "keep_awake_state",
  "state": {
    "enabled": true,
    "status": "holding",
    "reason": "holding",
    "power": "battery",
    "battery_percent": 72
  }
}
"""

    private func frame(_ json: String) throws -> [String: Any] {
        try XCTUnwrap(JSONSerialization.jsonObject(with: Data(json.utf8)) as? [String: Any])
    }

    private func state(_ reason: KeepAwakeState.Reason, power: KeepAwakeState.Power = .mains,
                       percent: Int? = nil, enabled: Bool = true) -> KeepAwakeState {
        KeepAwakeState(enabled: enabled, status: reason == .holding ? .holding : .notHolding,
                       reason: reason, power: power, batteryPercent: percent)
    }

    // MARK: Decoding

    func testTheRustGoldenDecodes() throws {
        let decoded = try XCTUnwrap(KeepAwakeState.decode(frame: frame(golden)))
        XCTAssertEqual(decoded, KeepAwakeState(enabled: true, status: .holding, reason: .holding,
                                               power: .battery, batteryPercent: 72))
    }

    func testAFrameWithoutBatteryPercentDecodes() throws {
        let json = #"{"type":"keep_awake_state","state":{"enabled":false,"status":"not_holding","reason":"switched_off","power":"mains"}}"#
        let decoded = try XCTUnwrap(KeepAwakeState.decode(frame: frame(json)))
        XCTAssertEqual(decoded.reason, .switchedOff)
        XCTAssertEqual(decoded.status, .notHolding)
        XCTAssertNil(decoded.batteryPercent)
        XCTAssertFalse(decoded.enabled)
    }

    func testAnUnknownReasonAndPowerDecodeToUnknownAndNeverFailTheFrame() throws {
        let json = #"{"type":"keep_awake_state","state":{"enabled":true,"status":"not_holding","reason":"something_new","power":"solar"}}"#
        let decoded = try XCTUnwrap(KeepAwakeState.decode(frame: frame(json)))
        XCTAssertEqual(decoded.reason, .unknown)
        XCTAssertEqual(decoded.power, .unknown)
        XCTAssertEqual(keepAwakeLine(decoded), "Not keeping awake")
    }

    func testAFrameWithoutAStateIsRejected() throws {
        XCTAssertNil(KeepAwakeState.decode(frame: try frame(#"{"type":"keep_awake_state"}"#)))
    }

    func testEveryDaemonReasonWireValueIsKnown() {
        let wire = ["holding", "switched_off", "unsupported", "no_device_paired", "lid_closed",
                    "battery_low", "facts_unavailable", "assertion_failed", "lid_unknown", "stopped"]
        for value in wire { XCTAssertNotEqual(KeepAwakeState.Reason(wire: value), .unknown, value) }
    }

    // MARK: The line

    func testTheLineForEveryReason() {
        XCTAssertEqual(keepAwakeLine(state(.holding)), "Keeping this Mac awake (on mains power)")
        XCTAssertEqual(keepAwakeLine(state(.holding, power: .battery, percent: 72)),
                       "Keeping this Mac awake (on battery, 72%)")
        XCTAssertEqual(keepAwakeLine(state(.switchedOff, enabled: false)), "Off: this Mac sleeps as usual")
        XCTAssertEqual(keepAwakeLine(state(.noDevicePaired)),
                       "Not keeping awake: no paired device can reach this Mac")
        XCTAssertEqual(keepAwakeLine(state(.lidClosed)),
                       "Not keeping awake: lid closed and no display attached")
        XCTAssertEqual(keepAwakeLine(state(.unsupported)), "Not available on this daemon")
        XCTAssertEqual(keepAwakeLine(state(.factsUnavailable)), "Not keeping awake: power state unreadable")
        XCTAssertEqual(keepAwakeLine(state(.assertionFailed)), "Not keeping awake: macOS refused the request")
        XCTAssertEqual(keepAwakeLine(state(.unknown)), "Not keeping awake")
        XCTAssertEqual(keepAwakeLine(state(.lidUnknown)), "Not keeping awake: the lid state could not be read")
        XCTAssertEqual(keepAwakeLine(state(.stopped)),
                       "Not keeping awake: the keep-awake service stopped (it restarts itself; restart Nostromo if this stays)")
    }

    func testARefusedReleaseSaysItIsStillKeepingAwakeButARefusedTakeSaysItIsNot() {
        let stillHolding = KeepAwakeState(enabled: true, status: .holding, reason: .assertionFailed,
                                          power: .mains, batteryPercent: nil)
        XCTAssertEqual(keepAwakeLine(stillHolding),
                       "Still keeping awake: macOS would not release it (trying again)")
        let notHolding = KeepAwakeState(enabled: true, status: .notHolding, reason: .assertionFailed,
                                        power: .mains, batteryPercent: nil)
        XCTAssertEqual(keepAwakeLine(notHolding), "Not keeping awake: macOS refused the request")
    }

    func testTheStoppedAndLidUnknownWireValuesDecodeFromAFrame() throws {
        for (wire, reason) in [("lid_unknown", KeepAwakeState.Reason.lidUnknown), ("stopped", .stopped)] {
            let json = #"{"type":"keep_awake_state","state":{"enabled":true,"status":"not_holding","reason":"\#(wire)","power":"mains"}}"#
            XCTAssertEqual(try XCTUnwrap(KeepAwakeState.decode(frame: frame(json))).reason, reason, wire)
        }
    }

    func testTheBatteryLowLineCarriesTheResumeHint() {
        XCTAssertEqual(keepAwakeLine(state(.batteryLow, power: .battery, percent: 42)),
                       "Not keeping awake: battery 42% (resumes at 55% or on power)")
    }

    // MARK: The switch follows the daemon

    func testTheSwitchIsDisabledWithAnExplanationWhenTheDaemonIsOldOrDisconnected() {
        let old = KeepAwakePresentation.make(link: .oldDaemon, state: nil)
        XCTAssertFalse(old.switchEnabled)
        XCTAssertEqual(old.line, "Needs a newer Nostromo daemon")
        let gone = KeepAwakePresentation.make(link: .disconnected, state: nil)
        XCTAssertFalse(gone.switchEnabled)
        XCTAssertEqual(gone.line, "Daemon not connected")
    }

    func testTheSwitchShowsTheDaemonsEnabledNotItsOwnClick() {
        let on = KeepAwakePresentation.make(link: .available, state: state(.holding))
        XCTAssertTrue(on.switchEnabled)
        XCTAssertTrue(on.switchOn)
        let off = KeepAwakePresentation.make(link: .available, state: state(.switchedOff, enabled: false))
        XCTAssertFalse(off.switchOn)
        XCTAssertEqual(off.line, "Off: this Mac sleeps as usual")
    }

    func testTheSectionSitsInSettingsAsDaemon() {
        let sections = SettingsWindowController.makeSections()
        XCTAssertTrue(sections.contains { $0.label == "Daemon" && $0.viewController is DaemonSettingsViewController })
    }

    // MARK: The save-failed line

    func testTheSaveFailedLineShowsOnlyWhenTheLinkIsAvailableAndTheDaemonHasAState() {
        let ok = KeepAwakePresentation.make(link: .available, state: state(.holding), saveFailed: false)
        XCTAssertNil(ok.errorLine)
        let failed = KeepAwakePresentation.make(link: .available, state: state(.holding), saveFailed: true)
        XCTAssertEqual(failed.errorLine, KeepAwakePresentation.saveFailedLine)
        XCTAssertEqual(failed.line, "Keeping this Mac awake (on mains power)", "the status line is unchanged")
        XCTAssertNil(KeepAwakePresentation.make(link: .disconnected, state: nil, saveFailed: true).errorLine)
        XCTAssertNil(KeepAwakePresentation.make(link: .oldDaemon, state: nil, saveFailed: true).errorLine)
        XCTAssertNil(KeepAwakePresentation.make(link: .available, state: nil, saveFailed: true).errorLine)
    }

    // MARK: The store

    /// `AppStore.shared` is the only store there is; leave it as found.
    override func setUp() {
        super.setUp()
        AppStore.shared.daemonDisconnectedForTesting()
    }

    override func tearDown() {
        AppStore.shared.daemonDisconnectedForTesting()
        super.tearDown()
    }

    func testASaveFailedErrorFromTheDaemonRaisesTheFlag() {
        let store = AppStore.shared
        store.applyForTesting(.keepAwakeState(state(.holding, enabled: true)))
        XCTAssertFalse(store.keepAwakeSaveFailed)
        store.applyForTesting(.error("keep_awake_save_failed"))
        XCTAssertTrue(store.keepAwakeSaveFailed)
    }

    func testAStateFrameWithTheSameSwitchValueKeepsTheSaveFailedFlag() {
        let store = AppStore.shared
        store.applyForTesting(.keepAwakeState(state(.holding, enabled: true)))
        store.applyForTesting(.error("keep_awake_save_failed"))
        store.applyForTesting(.keepAwakeState(state(.batteryLow, power: .battery, percent: 40, enabled: true)))
        XCTAssertTrue(store.keepAwakeSaveFailed, "the switch is still where it was: the save did not happen")
    }

    func testAStateFrameWithTheOtherSwitchValueClearsTheSaveFailedFlag() {
        let store = AppStore.shared
        store.applyForTesting(.keepAwakeState(state(.holding, enabled: true)))
        store.applyForTesting(.error("keep_awake_save_failed"))
        store.applyForTesting(.keepAwakeState(state(.switchedOff, enabled: false)))
        XCTAssertFalse(store.keepAwakeSaveFailed)
    }

    func testADisconnectClearsTheSaveFailedFlag() {
        let store = AppStore.shared
        store.applyForTesting(.keepAwakeState(state(.holding, enabled: true)))
        store.applyForTesting(.error("keep_awake_save_failed"))
        store.daemonDisconnectedForTesting()
        XCTAssertFalse(store.keepAwakeSaveFailed)
    }

    func testAnUnrelatedDaemonErrorDoesNotRaiseTheSaveFailedFlag() {
        let store = AppStore.shared
        store.applyForTesting(.keepAwakeState(state(.holding, enabled: true)))
        store.applyForTesting(.error("something_else"))
        XCTAssertFalse(store.keepAwakeSaveFailed)
    }

    // MARK: The view controller

    /// A controller that has rendered what the (disconnected) store holds, with `announce` recorded.
    private func loadedController(_ spoken: @escaping (String) -> Void) -> DaemonSettingsViewController {
        let controller = DaemonSettingsViewController(store: .shared)
        controller.announce = spoken
        _ = controller.view
        // The store's publishers deliver on the main queue: let the first render land.
        RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        return controller
    }

    func testTheFirstRenderDoesNotAnnounce() {
        var spoken: [String] = []
        _ = loadedController { spoken.append($0) }
        XCTAssertEqual(spoken, [])
    }

    func testARenderWithAChangedLineAnnouncesItOnceAndAnIdenticalRenderDoesNot() {
        var spoken: [String] = []
        let controller = loadedController { spoken.append($0) }
        let holding = state(.holding)
        controller.render(link: .available, state: holding)
        XCTAssertEqual(spoken, ["Keeping this Mac awake (on mains power)"])
        controller.render(link: .available, state: holding)
        XCTAssertEqual(spoken, ["Keeping this Mac awake (on mains power)"], "same line, nothing said")
        controller.render(link: .available, state: state(.lidClosed))
        XCTAssertEqual(spoken.count, 2)
        XCTAssertEqual(spoken.last, "Not keeping awake: lid closed and no display attached")
    }

    func testTheSwitchsAccessibilityHelpIsTheStatusLine() {
        let controller = loadedController { _ in }
        controller.render(link: .available, state: state(.noDevicePaired))
        XCTAssertEqual(controller.keepAwakeSwitch.accessibilityHelp(), controller.statusLabel.stringValue)
        XCTAssertEqual(controller.keepAwakeSwitch.accessibilityHelp(),
                       "Not keeping awake: no paired device can reach this Mac")
    }
}
