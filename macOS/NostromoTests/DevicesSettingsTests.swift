import XCTest
import AppKit

// Settings > Devices: "Share sessions with my devices" and, under it, "Also share sessions that have shown
// remote-shell output".
//
// Two rules decide everything: LOOSENING needs a deliberate, informed, single gesture by the person; TIGHTENING
// is always available.
//
// Contract:
//   * the checkboxes show only what the daemon last said, never their own click;
//   * turning either ON is a loosening: a real click (or key, or VoiceOver press) shows a confirmation and sends
//     NOTHING; the confirmation's Turn On / Share Them sends the setting with the person's gesture, and only
//     (a) after the confirmation has been on screen for `SharingGate.armDelay` and (b) for a single click: a
//     double-click on the checkbox, or a press straight after it opens, sends nothing. Turn On / Share Them do
//     not sit where the checkbox that opened them is. A synthetic click or an Accessibility press with
//     VoiceOver off does nothing at either step;
//   * Turn On always sends (share on, remote-shell option OFF): the remote-shell option is turned on only by
//     its own checkbox and confirmation (Share Them sends (current main, on)), and that confirmation says
//     production shell output may be in those sessions. When the daemon reports the remote-shell option on
//     while the setting is off (a hand-edited config), the Turn On text says so;
//   * turning one OFF is a tightening: it sends at once with no gesture and no confirmation; turning the main
//     setting off sends the remote-shell option off with it. A checkbox that shows ON can be turned OFF in
//     every state except "the daemon has no feature" and "not connected", whatever the health or availability
//     (the daemon's rule, `gesture_required` for a request that turns something on without a gesture, is
//     modelled by a tiny fake and no turn-off request trips it);
//   * a checkbox that shows OFF is disabled, with the reason in a line, while the daemon is not well; the sub
//     checkbox cannot be turned ON while the main one is off;
//   * a read-only line says older unreasoned marks are shared only when the daemon says so;
//   * the Devices tab is a shell of sections: a section added later is drawn under the sharing section and
//     resizes the window when its size changes; a confirmation that opens is inside the Settings window;
//   * Settings has a Devices section after Daemon.
//
// Mutations (to be run by hand), and the tests that fail for each:
//   D1 Settings ON sent without the gate (no permit check in mainClicked/turnOnPressed) -> testAnAccessibilityPressOnTheMainCheckboxWithVoiceOverOffDoesNothing, testATurnOnPressedWithoutAPersonSendsNothing
//   D2 confirmation skipped (ON sends at once)                       -> testClickingTheMainCheckboxOnShowsTheConfirmationAndSendsNothing
//   D3 checkbox shows its own click instead of the daemon state       -> testClickingTheMainCheckboxOnShowsTheConfirmationAndSendsNothing, testTheCheckboxesShowOnlyWhatTheDaemonSaid
//   D4 OFF gated or given a gesture                                   -> testClickingTheMainCheckboxOffSendsAtOnceWithNoGestureAndNoConfirmation, testClickingTheSubCheckboxOffSendsAtOnce
//   D5 Turn On sends the wrong share/sub/gesture                      -> testTurnOnAlwaysSendsTheSettingOnAndTheRemoteShellOptionOffWithAClickGesture
//   D6 Share Them sends the wrong flags                               -> testTheSubCheckboxNeedsAConfirmationAndShareThemSendsTheFlagWithAGesture, testTheWholePathOffThenOnNeverSendsTheRemoteShellOptionOnWithoutItsOwnConfirmation
//   D7 sub enabled while main off (and sub off)                       -> testTheSubCheckboxIsDisabledWhileTheMainOneIsOff, testPresentationEnabledStates
//   D8 unreasoned line shown regardless of the flag                   -> testTheUnreasonedLineShowsOnlyWhenTheDaemonSaysSo, testPresentationEnabledStates
//   D9 presentation text for a disabled state wrong                   -> testPresentationDisabledStates
//   D10 Devices section missing or not after Daemon                    -> testSettingsHasADevicesSectionAfterDaemon
//   D11 confirmation armed immediately (no arm delay)                  -> testTurnOnIsArmedOnlyAfterTheArmDelayAndOnlyForASingleClick, testShareThemIsArmedOnlyAfterTheArmDelayAndOnlyForASingleClick
//   D12 double-click confirms (no clickCount check)                    -> testTurnOnIsArmedOnlyAfterTheArmDelayAndOnlyForASingleClick, testShareThemIsArmedOnlyAfterTheArmDelayAndOnlyForASingleClick
//   D13 main ON sends the remote-shell option true (the daemon's value) -> testTurnOnAlwaysSendsTheSettingOnAndTheRemoteShellOptionOffWithAClickGesture, testTheWholePathOffThenOnNeverSendsTheRemoteShellOptionOnWithoutItsOwnConfirmation
//   D14 turn-off blocked by health/availability                        -> testACheckboxShowingOnCanAlwaysBeTurnedOffAtOnce, testPresentationAnOnCheckboxStaysEnabledToTurnItOff, testEveryTurnOffPathIsAcceptedByTheDaemonsRule
//   D15 main off leaves the remote-shell option as it was              -> testTheWholePathOffThenOnNeverSendsTheRemoteShellOptionOnWithoutItsOwnConfirmation, testEveryTurnOffPathIsAcceptedByTheDaemonsRule, testClickingTheMainCheckboxOffSendsAtOnceWithNoGestureAndNoConfirmation
//   D16 Turn On / Share Them sit where the checkbox was                -> testTheConfirmationsButtonsDoNotSitOnTheCheckboxThatOpenedThem
//   D17 confirmation text ignores the daemon's remote-shell option / drops "does not open" -> testAStaleRemoteShellOptionIsNamedInTheTurnOnText
//   D18 the window does not follow a confirmation that opens          -> testTheConfirmationsOpenInsideTheSettingsWindow
//   D19 a second section is not drawn / does not resize the window    -> testASecondSectionIsDrawnUnderTheSharingSectionAndResizesTheWindow
final class DevicesSettingsTests: MouseQueueTestCase {

    private var windows: [NSWindow] = []
    private var keepAlive: [AnyObject] = []

    override func tearDown() {
        windows.forEach { $0.close() }
        windows = []
        keepAlive = []
        super.tearDown()
    }

    private static let allHealths: [SharingHealth] = [.ok, .sensitiveListUnreadable, .sharingChoicesUnreadable, .notSaved, .unknown]
    private static let allAvailable: [SharingAvailable] = [.yes, .workEgress, .noUplink, .unknown]

    // MARK: DevicesPresentation

    private func make(feature: Bool = true, connected: Bool = true, _ state: DeviceSharingStateWire?) -> DevicesPresentation {
        DevicesPresentation.make(featurePresent: feature, connected: connected, state: state)
    }

    private func unwell(_ health: SharingHealth, _ available: SharingAvailable) -> Bool { health != .ok || available != .yes }

    private func assertDisabled(_ p: DevicesPresentation, line: String, _ name: String, file: StaticString = #filePath, lineNo: UInt = #line) {
        XCTAssertFalse(p.mainEnabled, "\(name): the main checkbox is disabled", file: file, line: lineNo)
        XCTAssertFalse(p.subEnabled, "\(name): and the sub checkbox", file: file, line: lineNo)
        XCTAssertEqual(p.disabledLine, line, "\(name): says why", file: file, line: lineNo)
        XCTAssertFalse(p.showsUnreasonedLine, "\(name): no unreasoned line while disabled", file: file, line: lineNo)
    }

    func testPresentationDisabledStates() {
        // Both checkboxes show OFF here, so nothing can be turned on: disabled, with the reason.
        assertDisabled(make(feature: false, connected: true, nil), line: "Needs a newer Nostromo daemon", "feature absent")
        assertDisabled(make(feature: false, connected: false, nil), line: "Needs a newer Nostromo daemon", "feature absent, disconnected")
        assertDisabled(make(connected: false, DSS.state(share: true, unreasoned: true)), line: "Daemon not connected", "disconnected")
        assertDisabled(make(nil), line: "Daemon not connected", "no state yet")
        assertDisabled(make(DSS.state(available: .workEgress)), line: "This Mac sends only metadata to Tokyo, so devices can't open its sessions.", "work egress")
        assertDisabled(make(DSS.state(available: .noUplink)), line: "This Mac isn't connected to a primary.", "no uplink")
        assertDisabled(make(DSS.state(available: .unknown)), line: "Sharing isn't available right now.", "unknown availability")
        assertDisabled(make(DSS.state(health: .sensitiveListUnreadable)),
                       line: "Nostromo can't read its list of sensitive sessions, so everything is kept on this Mac.", "sensitive list unreadable")
        assertDisabled(make(DSS.state(health: .sharingChoicesUnreadable)),
                       line: "Nostromo can't read its list of sharing choices, so everything is kept on this Mac.", "sharing choices unreadable")
        assertDisabled(make(DSS.state(health: .notSaved)),
                       line: "Nostromo couldn't save its sharing choices, so they hold only until it restarts.", "not saved")
        assertDisabled(make(DSS.state(health: .unknown)), line: "Sharing isn't available right now.", "unknown health")
    }

    func testPresentationAnOnCheckboxStillShowsOnWhileTheDaemonCannotTurnThingsOn() {
        let p = make(DSS.state(share: true, available: .workEgress))
        XCTAssertTrue(p.mainOn, "the box shows the daemon's setting even while sharing is unavailable")
        let disconnected = make(connected: false, DSS.state(share: true, remoteShell: true))
        XCTAssertTrue(disconnected.mainOn)
        XCTAssertTrue(disconnected.subOn)
    }

    func testPresentationAnOnCheckboxStaysEnabledToTurnItOff() {
        for health in Self.allHealths {
            for available in Self.allAvailable {
                let name = "health \(health), available \(available)"
                let both = make(DSS.state(share: true, remoteShell: true, available: available, health: health))
                XCTAssertTrue(both.mainEnabled, "\(name): main is ON, so it can be turned off")
                XCTAssertTrue(both.subEnabled, "\(name): sub is ON, so it can be turned off")
                XCTAssertEqual(both.disabledLine == nil, !unwell(health, available), "\(name): the line says why it cannot be turned on")

                let mainOnly = make(DSS.state(share: true, remoteShell: false, available: available, health: health))
                XCTAssertTrue(mainOnly.mainEnabled, name)
                XCTAssertEqual(mainOnly.subEnabled, !unwell(health, available), "\(name): an OFF sub waits for a well daemon")

                let stale = make(DSS.state(share: false, remoteShell: true, available: available, health: health))
                XCTAssertTrue(stale.subOn, name)
                XCTAssertTrue(stale.subEnabled, "\(name): a sub that shows ON with the main off can still be turned off")
                XCTAssertEqual(stale.mainEnabled, !unwell(health, available), "\(name): an OFF main waits for a well daemon")

                let off = make(DSS.state(share: false, remoteShell: false, available: available, health: health))
                XCTAssertEqual(off.mainEnabled, !unwell(health, available), name)
                XCTAssertFalse(off.subEnabled, name)
            }
        }
    }

    func testPresentationNothingCanBeTurnedOffWithoutTheFeatureOrAConnection() {
        let on = DSS.state(share: true, remoteShell: true)
        for p in [make(feature: false, on), make(connected: false, on), make(nil), make(feature: false, connected: false, nil)] {
            XCTAssertFalse(p.mainEnabled)
            XCTAssertFalse(p.subEnabled)
            XCTAssertNotNil(p.disabledLine)
        }
    }

    func testPresentationEnabledStates() {
        let off = make(DSS.state(share: false))
        XCTAssertTrue(off.mainEnabled)
        XCTAssertFalse(off.mainOn)
        XCTAssertFalse(off.subEnabled, "the sub checkbox waits for the main one")
        XCTAssertNil(off.disabledLine)

        let on = make(DSS.state(share: true))
        XCTAssertTrue(on.mainEnabled)
        XCTAssertTrue(on.mainOn)
        XCTAssertTrue(on.subEnabled)
        XCTAssertFalse(on.subOn)
        XCTAssertNil(on.disabledLine)

        let both = make(DSS.state(share: true, remoteShell: true))
        XCTAssertTrue(both.mainOn)
        XCTAssertTrue(both.subOn)
        XCTAssertTrue(both.subEnabled)

        XCTAssertFalse(make(DSS.state(share: true, unreasoned: false)).showsUnreasonedLine)
        XCTAssertTrue(make(DSS.state(share: true, unreasoned: true)).showsUnreasonedLine)
    }

    // MARK: The view controller

    private struct Rig {
        let vc: DevicesSettingsViewController
        let transport: DSSTransport
        let store: DeviceSharingStore
        let window: NSWindow
        let clock: DSSClock
    }

    /// The Devices tab on a store holding `state`, in `window` (a fresh offscreen one unless given). The gate
    /// reads `clock`: a confirmation's button is armed only after `clock.passArmDelay()`.
    private func makeRig(_ state: DeviceSharingStateWire?, voiceOver: Bool = false, supported: Bool = true,
                         connected: Bool = true, in shared: NSWindow? = nil) -> Rig {
        let window = shared ?? GestureFixtures.offscreenWindow(size: NSSize(width: 640, height: 520))
        if shared == nil { windows.append(window) }
        let transport = DSSTransport()
        let store: DeviceSharingStore
        if supported && connected {
            store = DSS.connectedStore(transport, state: state)
        } else {
            store = DeviceSharingStore(transport: transport)
            store.connectionChanged(connected: connected, supported: supported)
            if let state { store.handle(.deviceSharingState(state)) }
        }
        let clock = DSSClock()
        let vc = DevicesSettingsViewController(sharing: store, gate: DSS.gate(voiceOver: voiceOver, clock: clock))
        DSS.host(vc.view, in: window)
        vc.render()
        keepAlive += [transport, store, vc]
        return Rig(vc: vc, transport: transport, store: store, window: window, clock: clock)
    }

    /// A person's click on `button` now (`clickCount` 2: the second click of a double-click).
    private func click(_ button: PersonPressButton, _ rig: Rig, clickCount: Int = 1) {
        DSS.humanClick(button, in: rig.window, clickCount: clickCount, clock: rig.clock)
    }

    /// The person waits for the confirmation to arm, then clicks `button` once.
    private func confirm(_ button: PersonPressButton, _ rig: Rig) {
        rig.clock.passArmDelay()
        click(button, rig)
    }

    /// The pushed state has reached the checkboxes.
    private func waitForBoxes(_ rig: Rig, main: Bool, sub: Bool) {
        let wantMain: NSControl.StateValue = main ? .on : .off
        let wantSub: NSControl.StateValue = sub ? .on : .off
        DSS.waitUntil { rig.vc.mainCheckbox.state == wantMain && rig.vc.subCheckbox.state == wantSub }
    }

    func testTheControlsAreDisabledWithTheReasonWhenTheDaemonIsTooOld() {
        let rig = makeRig(DSS.state(share: true), supported: false)
        XCTAssertFalse(rig.vc.mainCheckbox.isEnabled)
        XCTAssertFalse(rig.vc.subCheckbox.isEnabled)
        XCTAssertFalse(rig.vc.statusLabel.isHidden)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, "Needs a newer Nostromo daemon")
    }

    func testTheControlsAreDisabledWithTheReasonWhenTheDaemonIsNotConnected() {
        // The connection dropped on a daemon that had the feature (the app does not know the next daemon's
        // version yet): the line is about the connection, not about the daemon being too old.
        let rig = makeRig(DSS.state(share: true), supported: true, connected: false)
        XCTAssertFalse(rig.vc.mainCheckbox.isEnabled)
        XCTAssertFalse(rig.vc.subCheckbox.isEnabled)
        XCTAssertEqual(rig.vc.statusLabel.stringValue, "Daemon not connected")
        rig.vc.mainCheckbox.performClick(nil)
        XCTAssertTrue(rig.transport.sentNothingButGets, "even an ON checkbox cannot be turned off with no daemon to tell")
    }

    func testTheControlsWaitWhenConnectedButTheDaemonHasNotSentItsState() {
        let rig = makeRig(nil, supported: true, connected: true)
        XCTAssertFalse(rig.vc.mainCheckbox.isEnabled, "nothing to show until the daemon says")
        XCTAssertEqual(rig.vc.statusLabel.stringValue, "Daemon not connected")
    }

    func testTheControlsWorkWhenTheDaemonIsHealthy() {
        let rig = makeRig(DSS.state(share: false))
        XCTAssertTrue(rig.vc.mainCheckbox.isEnabled)
        XCTAssertTrue(rig.vc.statusLabel.isHidden)
        XCTAssertEqual(rig.vc.mainCheckbox.title, "Share sessions with my devices")
        XCTAssertEqual(rig.vc.subCheckbox.title, "Also share sessions that have shown remote-shell output")
    }

    func testTheSubCheckboxIsDisabledWhileTheMainOneIsOff() {
        let off = makeRig(DSS.state(share: false))
        XCTAssertFalse(off.vc.subCheckbox.isEnabled)
        off.vc.subCheckbox.performClick(nil)
        XCTAssertTrue(off.transport.sentNothingButGets, "a disabled checkbox sends nothing")
        XCTAssertNil(off.vc.confirmation)

        let on = makeRig(DSS.state(share: true))
        XCTAssertTrue(on.vc.subCheckbox.isEnabled)
    }

    func testACheckboxThatShowsOffStaysDisabledWithTheReasonWhenTheDaemonIsNotWell() {
        let shared = GestureFixtures.offscreenWindow(size: NSSize(width: 640, height: 520))
        windows.append(shared)
        for health in Self.allHealths {
            for available in Self.allAvailable where unwell(health, available) {
                let name = "health \(health), available \(available)"
                let state = DSS.state(share: false, available: available, health: health)
                let off = makeRig(state, in: shared)
                XCTAssertFalse(off.vc.mainCheckbox.isEnabled, "\(name): main is OFF and the daemon is not well")
                XCTAssertFalse(off.vc.subCheckbox.isEnabled, name)
                XCTAssertFalse(off.vc.statusLabel.isHidden, "\(name): the reason is on screen")
                XCTAssertEqual(off.vc.statusLabel.stringValue,
                               AccessCopy.settingsDisabledReason(featurePresent: true, connected: true, state: state), name)
                click(off.vc.mainCheckbox, off)
                XCTAssertNil(off.vc.confirmation, "\(name): nothing to confirm")
                XCTAssertTrue(off.transport.sentNothingButGets, name)

                let mainOnly = makeRig(DSS.state(share: true, available: available, health: health), in: shared)
                XCTAssertTrue(mainOnly.vc.mainCheckbox.isEnabled, "\(name): main is ON, so it can go OFF")
                XCTAssertFalse(mainOnly.vc.subCheckbox.isEnabled, "\(name): sub is OFF and the daemon is not well")
                XCTAssertFalse(mainOnly.vc.statusLabel.isHidden, "\(name): the reason is on screen")
            }
        }
    }

    func testACheckboxShowingOnCanAlwaysBeTurnedOffAtOnce() {
        let shared = GestureFixtures.offscreenWindow(size: NSSize(width: 640, height: 520))
        windows.append(shared)
        for health in Self.allHealths {
            for available in Self.allAvailable {
                let name = "health \(health), available \(available)"
                let both = makeRig(DSS.state(share: true, remoteShell: true, available: available, health: health), in: shared)
                XCTAssertTrue(both.vc.mainCheckbox.isEnabled, "\(name): main ON is clickable")
                XCTAssertTrue(both.vc.subCheckbox.isEnabled, "\(name): sub ON is clickable")

                both.vc.subCheckbox.performClick(nil)
                XCTAssertEqual(both.transport.settings, [.init(share: true, alsoShareRemoteShell: false, gesture: nil)],
                               "\(name): sub OFF at once, no gesture")
                both.transport.clear()
                both.vc.mainCheckbox.performClick(nil)
                XCTAssertEqual(both.transport.settings, [.init(share: false, alsoShareRemoteShell: false, gesture: nil)],
                               "\(name): main OFF at once, no gesture, the sub option off with it")

                let mainOnly = makeRig(DSS.state(share: true, remoteShell: false, available: available, health: health), in: shared)
                mainOnly.vc.mainCheckbox.performClick(nil)
                XCTAssertEqual(mainOnly.transport.settings, [.init(share: false, alsoShareRemoteShell: false, gesture: nil)], name)
            }
        }
    }

    // MARK: Turning the main checkbox ON

    func testClickingTheMainCheckboxOnShowsTheConfirmationAndSendsNothing() {
        let rig = makeRig(DSS.state(share: false))

        click(rig.vc.mainCheckbox, rig)

        XCTAssertEqual(rig.vc.confirmation, .main)
        XCTAssertFalse(rig.vc.mainConfirmBox.isHidden, "the confirmation is on screen")
        XCTAssertTrue(rig.transport.sentNothingButGets, "turning it on sends nothing until the confirmation is confirmed")
        XCTAssertEqual(rig.vc.mainCheckbox.state, .off, "the box shows the daemon's answer, not this click")
        XCTAssertEqual(rig.vc.turnOnButton.title, "Turn On")
        let texts = DSS.texts(in: rig.vc.mainConfirmBox)
        XCTAssertTrue(texts.contains("Share sessions with your devices?"))
        XCTAssertTrue(texts.contains(AccessCopy.confirmSettingBody))
    }

    func testAKeyPressOnTheMainCheckboxAlsoShowsTheConfirmation() {
        let rig = makeRig(DSS.state(share: false))
        rig.vc.mainCheckbox.whileHandling(DSS.space(in: rig.window, clock: rig.clock)) { rig.vc.mainCheckbox.performClick(nil) }
        XCTAssertEqual(rig.vc.confirmation, .main)
        XCTAssertTrue(rig.transport.sentNothingButGets)
    }

    func testASyntheticClickOnTheMainCheckboxDoesNothing() throws {
        let rig = makeRig(DSS.state(share: false))
        let synthetic = try GestureFixtures.marked(DSS.click(in: rig.window, clock: rig.clock))

        rig.vc.mainCheckbox.whileHandling(synthetic) { rig.vc.mainCheckbox.performClick(nil) }

        XCTAssertNil(rig.vc.confirmation)
        XCTAssertEqual(rig.vc.mainCheckbox.state, .off)
        XCTAssertTrue(rig.transport.sentNothingButGets)
    }

    func testAnAccessibilityPressOnTheMainCheckboxWithVoiceOverOffDoesNothing() {
        let rig = makeRig(DSS.state(share: false), voiceOver: false)

        XCTAssertTrue(rig.vc.mainCheckbox.accessibilityPerformPress())

        XCTAssertNil(rig.vc.confirmation, "an agent pressing through Accessibility cannot start turning sharing on")
        XCTAssertEqual(rig.vc.mainCheckbox.state, .off)
        XCTAssertTrue(rig.transport.sentNothingButGets)
    }

    func testAnAccessibilityPressOnTheMainCheckboxWithVoiceOverOnShowsTheConfirmation() {
        let rig = makeRig(DSS.state(share: false), voiceOver: true)
        XCTAssertTrue(rig.vc.mainCheckbox.accessibilityPerformPress())
        XCTAssertEqual(rig.vc.confirmation, .main)
        XCTAssertTrue(rig.transport.sentNothingButGets)
    }

    func testTurnOnAlwaysSendsTheSettingOnAndTheRemoteShellOptionOffWithAClickGesture() {
        // The daemon says the remote-shell option is on while the setting is off (a hand-edited config): Turn On
        // still does not carry it. Only its own checkbox and confirmation turn it on.
        for staleSub in [true, false] {
            let rig = makeRig(DSS.state(share: false, remoteShell: staleSub))
            click(rig.vc.mainCheckbox, rig)
            XCTAssertEqual(rig.vc.confirmation, .main, "precondition (daemon sub \(staleSub))")

            confirm(rig.vc.turnOnButton, rig)

            XCTAssertEqual(rig.transport.settings, [.init(share: true, alsoShareRemoteShell: false, gesture: .click)],
                           "daemon sub \(staleSub)")
            XCTAssertTrue(rig.transport.sessions.isEmpty)
            XCTAssertNil(rig.vc.confirmation, "the confirmation is done")
            XCTAssertEqual(rig.vc.mainCheckbox.state, .off, "the box turns on when the daemon says so, not before")
        }
    }

    func testTurnOnWithAKeySendsAKeyGesture() {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        rig.clock.passArmDelay()
        rig.vc.turnOnButton.whileHandling(DSS.space(in: rig.window, clock: rig.clock)) { rig.vc.turnOnButton.performClick(nil) }
        XCTAssertEqual(rig.transport.settings, [.init(share: true, alsoShareRemoteShell: false, gesture: .key)])
    }

    func testATurnOnPressedWithoutAPersonSendsNothing() throws {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        rig.clock.passArmDelay()

        XCTAssertTrue(rig.vc.turnOnButton.accessibilityPerformPress(), "an Accessibility press with VoiceOver off")
        let synthetic = try GestureFixtures.marked(DSS.click(in: rig.window, clock: rig.clock))
        rig.vc.turnOnButton.whileHandling(synthetic) { rig.vc.turnOnButton.performClick(nil) }

        XCTAssertTrue(rig.transport.sentNothingButGets)
        XCTAssertEqual(rig.vc.confirmation, .main, "still waiting for a person")
    }

    func testTurnOnThroughVoiceOverSendsAVoiceoverGesture() {
        let rig = makeRig(DSS.state(share: false), voiceOver: true)
        _ = rig.vc.mainCheckbox.accessibilityPerformPress()
        rig.clock.passArmDelay()
        XCTAssertTrue(rig.vc.turnOnButton.accessibilityPerformPress())
        XCTAssertEqual(rig.transport.settings, [.init(share: true, alsoShareRemoteShell: false, gesture: .voiceover)])
    }

    func testCancelClosesTheConfirmationAndSendsNothing() {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        rig.vc.mainCancelButton.performClick(nil)
        XCTAssertNil(rig.vc.confirmation)
        XCTAssertTrue(rig.vc.mainConfirmBox.isHidden)
        XCTAssertTrue(rig.transport.sentNothingButGets)
        XCTAssertEqual(rig.vc.mainCheckbox.state, .off)
    }

    // MARK: Arming: a decision, not a reflex

    func testTurnOnIsArmedOnlyAfterTheArmDelayAndOnlyForASingleClick() {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        XCTAssertEqual(rig.vc.confirmation, .main, "precondition")

        click(rig.vc.turnOnButton, rig)
        rig.clock.advance(SharingGate.armDelay - 0.1)
        click(rig.vc.turnOnButton, rig)
        XCTAssertTrue(rig.transport.sentNothingButGets, "a press before the arm delay sends nothing")
        XCTAssertEqual(rig.vc.confirmation, .main)

        rig.clock.passArmDelay()
        click(rig.vc.turnOnButton, rig, clickCount: 2)
        XCTAssertTrue(rig.transport.sentNothingButGets, "the second click of a double-click sends nothing, even after the delay")
        XCTAssertEqual(rig.vc.confirmation, .main, "and the confirmation stays")

        click(rig.vc.turnOnButton, rig)
        XCTAssertEqual(rig.transport.settings, [.init(share: true, alsoShareRemoteShell: false, gesture: .click)],
                       "one deliberate single click sends it, once")
    }

    func testShareThemIsArmedOnlyAfterTheArmDelayAndOnlyForASingleClick() {
        let rig = makeRig(DSS.state(share: true, remoteShell: false))
        click(rig.vc.subCheckbox, rig)
        XCTAssertEqual(rig.vc.confirmation, .sub, "precondition")

        click(rig.vc.shareThemButton, rig)
        rig.clock.advance(SharingGate.armDelay - 0.1)
        click(rig.vc.shareThemButton, rig)
        XCTAssertTrue(rig.transport.sentNothingButGets, "a press before the arm delay sends nothing")
        XCTAssertEqual(rig.vc.confirmation, .sub)

        rig.clock.passArmDelay()
        click(rig.vc.shareThemButton, rig, clickCount: 2)
        XCTAssertTrue(rig.transport.sentNothingButGets, "the second click of a double-click sends nothing, even after the delay")
        XCTAssertEqual(rig.vc.confirmation, .sub)

        click(rig.vc.shareThemButton, rig)
        XCTAssertEqual(rig.transport.settings, [.init(share: true, alsoShareRemoteShell: true, gesture: .click)])
    }

    func testAVoiceOverPressBeforeTheArmDelayDoesNotConfirm() {
        let rig = makeRig(DSS.state(share: false), voiceOver: true)
        _ = rig.vc.mainCheckbox.accessibilityPerformPress()
        XCTAssertEqual(rig.vc.confirmation, .main, "precondition")

        XCTAssertTrue(rig.vc.turnOnButton.accessibilityPerformPress())

        XCTAssertTrue(rig.transport.sentNothingButGets)
        XCTAssertEqual(rig.vc.confirmation, .main)
    }

    func testADoubleClickOnACheckboxOpensTheConfirmationAndSendsNothing() {
        let main = makeRig(DSS.state(share: false))
        click(main.vc.mainCheckbox, main)
        click(main.vc.mainCheckbox, main, clickCount: 2)
        XCTAssertEqual(main.vc.confirmation, .main)
        XCTAssertTrue(main.transport.sentNothingButGets, "a double-click on the main checkbox turns nothing on")

        let sub = makeRig(DSS.state(share: true, remoteShell: false))
        click(sub.vc.subCheckbox, sub)
        click(sub.vc.subCheckbox, sub, clickCount: 2)
        XCTAssertEqual(sub.vc.confirmation, .sub)
        XCTAssertTrue(sub.transport.sentNothingButGets, "nor does one on the sub checkbox")
    }

    func testTheConfirmationsButtonsDoNotSitOnTheCheckboxThatOpenedThem() {
        let main = makeRig(DSS.state(share: false))
        main.window.contentView!.layoutSubtreeIfNeeded()
        let mainBefore = DSS.windowFrame(main.vc.mainCheckbox)
        click(main.vc.mainCheckbox, main)
        main.window.contentView!.layoutSubtreeIfNeeded()
        let turnOn = DSS.windowFrame(main.vc.turnOnButton)
        XCTAssertFalse(turnOn.isEmpty, "precondition: Turn On has been laid out")
        XCTAssertFalse(turnOn.intersects(mainBefore), "Turn On is not where the checkbox was")
        XCTAssertFalse(turnOn.intersects(DSS.windowFrame(main.vc.mainCheckbox)), "nor where it is")

        let sub = makeRig(DSS.state(share: true, remoteShell: false))
        sub.window.contentView!.layoutSubtreeIfNeeded()
        let subBefore = DSS.windowFrame(sub.vc.subCheckbox)
        click(sub.vc.subCheckbox, sub)
        sub.window.contentView!.layoutSubtreeIfNeeded()
        let shareThem = DSS.windowFrame(sub.vc.shareThemButton)
        XCTAssertFalse(shareThem.isEmpty, "precondition: Share Them has been laid out")
        XCTAssertFalse(shareThem.intersects(subBefore), "Share Them is not where the checkbox was")
        XCTAssertFalse(shareThem.intersects(DSS.windowFrame(sub.vc.subCheckbox)), "nor where it is")
    }

    // MARK: The text of the confirmations

    func testTheTurnOnTextIsTheNormalOneWhenTheDaemonReportsNoRemoteShellOption() {
        let rig = makeRig(DSS.state(share: false, remoteShell: false))
        click(rig.vc.mainCheckbox, rig)
        XCTAssertEqual(rig.vc.mainConfirmBodyText, AccessCopy.confirmSettingBody)
        XCTAssertTrue(DSS.texts(in: rig.vc.mainConfirmBox).contains(AccessCopy.confirmSettingBody))
    }

    func testAStaleRemoteShellOptionIsNamedInTheTurnOnText() {
        // Main off, remote-shell option on (a hand-edited config): the checkbox shows ON and can be turned
        // off at once; the Turn On text says production shell sessions are set to be shared too.
        let rig = makeRig(DSS.state(share: false, remoteShell: true))
        XCTAssertEqual(rig.vc.subCheckbox.state, .on)
        XCTAssertTrue(rig.vc.subCheckbox.isEnabled, "a checkbox that shows ON can be turned off")

        click(rig.vc.mainCheckbox, rig)

        XCTAssertEqual(rig.vc.mainConfirmBodyText, AccessCopy.confirmSettingBodyWithShell)
        XCTAssertTrue(rig.vc.mainConfirmBodyText.contains("production shell"))
        XCTAssertFalse(rig.vc.mainConfirmBodyText.contains("It does not open sessions that showed remote-shell output"),
                       "the text does not claim they stay closed")
        XCTAssertTrue(DSS.texts(in: rig.vc.mainConfirmBox).contains(AccessCopy.confirmSettingBodyWithShell),
                      "and the label on screen is that text")
        XCTAssertTrue(rig.vc.mainConfirmBodyText.contains("It does not open"), "the rest of what stays closed is still said")
    }

    func testTurningOffAStaleRemoteShellOptionSendsBothOff() {
        let rig = makeRig(DSS.state(share: false, remoteShell: true))

        rig.vc.subCheckbox.performClick(nil)

        XCTAssertEqual(rig.transport.settings, [.init(share: false, alsoShareRemoteShell: false, gesture: nil)],
                       "no gesture, and it does not claim the main setting is on")
        XCTAssertNil(rig.vc.confirmation)
    }

    func testTheSubConfirmationSaysProductionShellOutputMayBeInThoseSessions() {
        XCTAssertTrue(AccessCopy.confirmSubBody.contains("Production shell output may be in those sessions"))
        let rig = makeRig(DSS.state(share: true, remoteShell: false))
        click(rig.vc.subCheckbox, rig)
        XCTAssertTrue(DSS.texts(in: rig.vc.subConfirmBox).contains(AccessCopy.confirmSubBody))
    }

    // MARK: Turning OFF

    func testClickingTheMainCheckboxOffSendsAtOnceWithNoGestureAndNoConfirmation() {
        let rig = makeRig(DSS.state(share: true, remoteShell: false))

        rig.vc.mainCheckbox.performClick(nil)   // no event at all, VoiceOver off: a tightening needs no person

        XCTAssertEqual(rig.transport.settings, [.init(share: false, alsoShareRemoteShell: false, gesture: nil)])
        XCTAssertNil(rig.vc.confirmation)
        XCTAssertTrue(rig.vc.mainConfirmBox.isHidden)
        XCTAssertEqual(rig.vc.mainCheckbox.state, .on, "still on until the daemon says it is off")
    }

    func testClickingTheMainCheckboxOffWithTheSubOptionOnSendsBothOffInOneRequest() {
        let rig = makeRig(DSS.state(share: true, remoteShell: true))

        rig.vc.mainCheckbox.performClick(nil)

        XCTAssertEqual(rig.transport.settings, [.init(share: false, alsoShareRemoteShell: false, gesture: nil)],
                       "one request: the remote-shell option does not stay on behind a switched-off setting")
    }

    func testClickingTheSubCheckboxOffSendsAtOnce() {
        let rig = makeRig(DSS.state(share: true, remoteShell: true))

        rig.vc.subCheckbox.performClick(nil)

        XCTAssertEqual(rig.transport.settings, [.init(share: true, alsoShareRemoteShell: false, gesture: nil)])
        XCTAssertNil(rig.vc.confirmation)
        XCTAssertEqual(rig.vc.subCheckbox.state, .on, "still on until the daemon says it is off")
    }

    // MARK: The sub checkbox ON

    func testTheSubCheckboxNeedsAConfirmationAndShareThemSendsTheFlagWithAGesture() {
        let rig = makeRig(DSS.state(share: true, remoteShell: false))

        click(rig.vc.subCheckbox, rig)

        XCTAssertEqual(rig.vc.confirmation, .sub)
        XCTAssertFalse(rig.vc.subConfirmBox.isHidden)
        XCTAssertTrue(rig.transport.sentNothingButGets, "nothing is sent by the checkbox")
        XCTAssertEqual(rig.vc.subCheckbox.state, .off)
        XCTAssertEqual(rig.vc.shareThemButton.title, "Share Them")
        XCTAssertTrue(DSS.texts(in: rig.vc.subConfirmBox).contains("Also share sessions with production shell output?"))

        confirm(rig.vc.shareThemButton, rig)

        XCTAssertEqual(rig.transport.settings, [.init(share: true, alsoShareRemoteShell: true, gesture: .click)])
        XCTAssertNil(rig.vc.confirmation)
        XCTAssertEqual(rig.vc.subCheckbox.state, .off, "on only when the daemon says so")
    }

    func testTheSubCheckboxIsGatedLikeTheMainOne() throws {
        let rig = makeRig(DSS.state(share: true))

        XCTAssertTrue(rig.vc.subCheckbox.accessibilityPerformPress())
        XCTAssertNil(rig.vc.confirmation, "VoiceOver off: an Accessibility press does nothing")
        let synthetic = try GestureFixtures.marked(DSS.click(in: rig.window, clock: rig.clock))
        rig.vc.subCheckbox.whileHandling(synthetic) { rig.vc.subCheckbox.performClick(nil) }
        XCTAssertNil(rig.vc.confirmation, "a synthetic click does nothing")

        click(rig.vc.subCheckbox, rig)
        XCTAssertEqual(rig.vc.confirmation, .sub)
        rig.clock.passArmDelay()
        XCTAssertTrue(rig.vc.shareThemButton.accessibilityPerformPress())
        XCTAssertTrue(rig.transport.sentNothingButGets, "Share Them needs a person too")
    }

    func testShareThemKeepsTheMainSettingAsItIs() {
        let rig = makeRig(DSS.state(share: true, remoteShell: false))
        click(rig.vc.subCheckbox, rig)
        confirm(rig.vc.shareThemButton, rig)
        XCTAssertEqual(rig.transport.settings.first?.share, true, "turning on the sub setting does not turn the main one off")
    }

    // MARK: The whole path, against the daemon's rule

    /// The daemon's rule, as a fake: a request that turns something on (the setting or the remote-shell option,
    /// relative to what the daemon last reported) is refused `gesture_required` without a gesture.
    private struct FakeDaemon {
        let main: Bool
        let sub: Bool
        func refuses(_ request: DSSTransport.SettingSent) -> Bool {
            request.gesture == nil && ((request.share && !main) || (request.alsoShareRemoteShell && !sub))
        }
        /// Whether the request turns on something the daemon did not report on.
        func loosens(_ request: DSSTransport.SettingSent) -> Bool {
            (request.share && !main) || (request.alsoShareRemoteShell && !sub)
        }
    }

    func testTheWholePathOffThenOnNeverSendsTheRemoteShellOptionOnWithoutItsOwnConfirmation() {
        let rig = makeRig(DSS.state(share: true, remoteShell: true))

        // Main OFF: one request, nothing left on behind it, no gesture.
        rig.vc.mainCheckbox.performClick(nil)
        XCTAssertEqual(rig.transport.settings, [.init(share: false, alsoShareRemoteShell: false, gesture: nil)])

        // The daemon says so.
        DSS.push(DSS.state(share: false, remoteShell: false), to: rig.store)
        waitForBoxes(rig, main: false, sub: false)

        // Main ON: confirmation, then Turn On, never carrying the sub option.
        click(rig.vc.mainCheckbox, rig)
        XCTAssertEqual(rig.vc.confirmation, .main)
        XCTAssertEqual(rig.vc.mainConfirmBodyText, AccessCopy.confirmSettingBody)
        confirm(rig.vc.turnOnButton, rig)
        XCTAssertEqual(rig.transport.settings.last, .init(share: true, alsoShareRemoteShell: false, gesture: .click))
        XCTAssertEqual(rig.transport.settings.count, 2)

        DSS.push(DSS.state(share: true, remoteShell: false), to: rig.store)
        waitForBoxes(rig, main: true, sub: false)

        // Sub ON: its own confirmation, which keeps the main setting as the daemon has it.
        click(rig.vc.subCheckbox, rig)
        XCTAssertEqual(rig.vc.confirmation, .sub)
        XCTAssertTrue(DSS.texts(in: rig.vc.subConfirmBox).contains(AccessCopy.confirmSubBody))
        confirm(rig.vc.shareThemButton, rig)
        XCTAssertEqual(rig.transport.settings.last, .init(share: true, alsoShareRemoteShell: true, gesture: .click))
        XCTAssertEqual(rig.transport.settings.count, 3)
    }

    func testEveryTurnOffPathIsAcceptedByTheDaemonsRule() {
        let shared = GestureFixtures.offscreenWindow(size: NSSize(width: 640, height: 520))
        windows.append(shared)
        // (daemon main, daemon sub, which checkbox the person turns off)
        let paths: [(String, Bool, Bool, Bool)] = [
            ("main off, sub on", true, true, true),
            ("main off, sub off", true, false, true),
            ("sub off, main on", true, true, false),
            ("stale sub on, main off: sub off", false, true, false),
        ]
        for health in Self.allHealths {
            for available in Self.allAvailable {
                for (path, main, sub, clickMain) in paths {
                    let name = "\(path), health \(health), available \(available)"
                    // The daemon's state arrives as a push (not the initial state).
                    let rig = makeRig(DSS.state(share: !main, remoteShell: !sub), in: shared)
                    DSS.push(DSS.state(share: main, remoteShell: sub, available: available, health: health), to: rig.store)
                    waitForBoxes(rig, main: main, sub: sub)
                    let daemon = FakeDaemon(main: main, sub: sub)

                    (clickMain ? rig.vc.mainCheckbox : rig.vc.subCheckbox).performClick(nil)

                    XCTAssertEqual(rig.transport.settings.count, 1, "\(name): one request")
                    guard let request = rig.transport.settings.first else { continue }
                    XCTAssertFalse(daemon.refuses(request), "\(name): the daemon would not refuse it")
                    XCTAssertNil(request.gesture, "\(name): a turn-off carries no gesture")
                    XCTAssertFalse(daemon.loosens(request), "\(name): it turns on nothing the daemon did not report on")
                    if clickMain {
                        XCTAssertEqual(request, .init(share: false, alsoShareRemoteShell: false, gesture: nil),
                                       "\(name): main off takes the remote-shell option with it")
                    } else {
                        XCTAssertFalse(request.alsoShareRemoteShell, name)
                        XCTAssertEqual(request.share, main, "\(name): the main setting is left as the daemon has it")
                    }
                }
            }
        }
    }

    func testEveryTurnOnRequestCarriesAGestureAndOnlyShareThemTurnsTheRemoteShellOptionOn() {
        for (main, sub) in [(false, false), (false, true)] {
            let rig = makeRig(DSS.state(share: main, remoteShell: sub))
            click(rig.vc.mainCheckbox, rig)
            confirm(rig.vc.turnOnButton, rig)
            guard let request = rig.transport.settings.first else { return XCTFail("Turn On sent nothing") }
            let daemon = FakeDaemon(main: main, sub: sub)
            XCTAssertNotNil(request.gesture, "a loosening carries the person's gesture (daemon sub \(sub))")
            XCTAssertFalse(daemon.refuses(request))
            XCTAssertFalse(request.alsoShareRemoteShell, "Turn On does not turn the remote-shell option on (daemon sub \(sub))")
        }
        let rig = makeRig(DSS.state(share: true, remoteShell: false))
        click(rig.vc.subCheckbox, rig)
        confirm(rig.vc.shareThemButton, rig)
        guard let request = rig.transport.settings.first else { return XCTFail("Share Them sent nothing") }
        XCTAssertNotNil(request.gesture)
        XCTAssertFalse(FakeDaemon(main: true, sub: false).refuses(request))
        XCTAssertTrue(request.alsoShareRemoteShell)
    }

    // MARK: The checkboxes show the daemon, not themselves

    func testTheCheckboxesShowOnlyWhatTheDaemonSaid() {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        confirm(rig.vc.turnOnButton, rig)
        XCTAssertEqual(rig.vc.mainCheckbox.state, .off, "sent, not yet confirmed by the daemon")

        DSS.push(DSS.state(share: true), to: rig.store)
        DSS.waitUntil { rig.vc.mainCheckbox.state == .on }
        XCTAssertTrue(rig.vc.subCheckbox.isEnabled, "and the sub checkbox wakes with it")

        DSS.push(DSS.state(share: true, remoteShell: true), to: rig.store)
        DSS.waitUntil { rig.vc.subCheckbox.state == .on }

        DSS.push(DSS.state(share: false, remoteShell: true), to: rig.store)
        DSS.waitUntil { rig.vc.mainCheckbox.state == .off }
        XCTAssertEqual(rig.vc.subCheckbox.state, .on, "the daemon says the sub option is still on")
        XCTAssertTrue(rig.vc.subCheckbox.isEnabled, "so it can be turned off")

        DSS.push(DSS.state(share: false, remoteShell: false), to: rig.store)
        DSS.waitUntil { rig.vc.subCheckbox.state == .off }
        XCTAssertFalse(rig.vc.subCheckbox.isEnabled, "main off and sub off: the sub checkbox is disabled again")
    }

    func testARefusedChangeLeavesTheBoxWhereTheDaemonIsAndSaysWhy() throws {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        confirm(rig.vc.turnOnButton, rig)
        rig.store.handle(DSS.result(try XCTUnwrap(rig.transport.lastRequestId), ok: false, code: "not_saved"))

        DSS.waitUntil { !rig.vc.noticeLabel.isHidden }

        XCTAssertEqual(rig.vc.noticeLabel.stringValue, "Couldn't save, so the setting did not change.")
        XCTAssertEqual(rig.vc.mainCheckbox.state, .off)
    }

    func testAConfirmationClosesWhenTheDaemonSaysItIsOn() {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        XCTAssertEqual(rig.vc.confirmation, .main, "precondition")

        DSS.push(DSS.state(share: true), to: rig.store)
        DSS.waitUntil { rig.vc.confirmation == nil }

        XCTAssertTrue(rig.vc.mainConfirmBox.isHidden)
    }

    func testAConfirmationClosesWhenTheControlsStopWorking() {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        XCTAssertEqual(rig.vc.confirmation, .main, "precondition")

        rig.store.connectionChanged(connected: false, supported: false)
        DSS.waitUntil { rig.vc.confirmation == nil }

        XCTAssertTrue(rig.vc.mainConfirmBox.isHidden)
        XCTAssertFalse(rig.vc.mainCheckbox.isEnabled)
    }

    // MARK: The read-only unreasoned line

    func testTheUnreasonedLineShowsOnlyWhenTheDaemonSaysSo() {
        let without = makeRig(DSS.state(share: true, unreasoned: false))
        XCTAssertTrue(without.vc.unreasonedLabel.isHidden)

        let with = makeRig(DSS.state(share: true, unreasoned: true))
        XCTAssertFalse(with.vc.unreasonedLabel.isHidden)
        XCTAssertEqual(with.vc.unreasonedLabel.stringValue,
                       "Older marks with no recorded reason are also shared (set in this Mac's config).")

        DSS.push(DSS.state(share: true, unreasoned: false), to: with.store)
        DSS.waitUntil { with.vc.unreasonedLabel.isHidden }
    }

    // MARK: The Settings window

    private struct TabRig {
        let vc: DevicesSettingsViewController
        let tabs: SettingsTabViewController
        let panel: SettingsPanel
        let transport: DSSTransport
        let store: DeviceSharingStore
        let clock: DSSClock
    }

    /// The Devices tab in a Settings panel built the way the real one is (toolbar tabs, 520 x 220 to begin
    /// with, the panel fitted to the selected tab).
    private func makeTabRig(_ state: DeviceSharingStateWire) -> TabRig {
        _ = NSApplication.shared
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: state)
        let clock = DSSClock()
        let vc = DevicesSettingsViewController(sharing: store, gate: DSS.gate(clock: clock))
        let tabs = SettingsTabViewController()
        tabs.tabStyle = .toolbar
        tabs.addTabViewItem(NSTabViewItem(viewController: vc))
        let panel = SettingsPanel(contentRect: NSRect(x: 0, y: 0, width: 520, height: 220),
                                  styleMask: [.titled, .closable], backing: .buffered, defer: false)
        panel.toolbarStyle = .preference
        panel.isReleasedWhenClosed = false
        panel.animationBehavior = .none
        panel.contentViewController = tabs
        panel.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        panel.orderFrontRegardless()
        tabs.fitWindowToSelection()
        panel.contentView?.layoutSubtreeIfNeeded()
        windows.append(panel)
        keepAlive += [transport, store, vc, tabs]
        return TabRig(vc: vc, tabs: tabs, panel: panel, transport: transport, store: store, clock: clock)
    }

    private func assertInside(_ view: NSView, _ rig: TabRig, _ name: String, file: StaticString = #filePath, line: UInt = #line) {
        rig.panel.contentView?.layoutSubtreeIfNeeded()
        guard let content = rig.panel.contentView else { return XCTFail("no content view", file: file, line: line) }
        let frame = view.convert(view.bounds, to: content)
        XCTAssertFalse(frame.isEmpty, "\(name) is laid out", file: file, line: line)
        XCTAssertTrue(content.bounds.contains(frame), "\(name) \(frame) is inside the window's content \(content.bounds)",
                      file: file, line: line)
    }

    func testTheConfirmationsOpenInsideTheSettingsWindow() {
        let rig = makeTabRig(DSS.state(share: false))
        let closedSize = rig.vc.preferredContentSize

        DSS.humanClick(rig.vc.mainCheckbox, in: rig.panel, clock: rig.clock)

        XCTAssertEqual(rig.vc.confirmation, .main, "precondition")
        XCTAssertGreaterThan(rig.vc.preferredContentSize.height, closedSize.height,
                             "the tab's size is recomputed larger when the confirmation opens")
        assertInside(rig.vc.mainConfirmBox, rig, "the Turn On confirmation")
        assertInside(rig.vc.turnOnButton, rig, "Turn On")
        assertInside(rig.vc.mainCancelButton, rig, "Cancel")
    }

    func testTheSubConfirmationOpensInsideTheSettingsWindow() {
        let rig = makeTabRig(DSS.state(share: true, remoteShell: false))
        let closedSize = rig.vc.preferredContentSize

        DSS.humanClick(rig.vc.subCheckbox, in: rig.panel, clock: rig.clock)

        XCTAssertEqual(rig.vc.confirmation, .sub, "precondition")
        XCTAssertGreaterThan(rig.vc.preferredContentSize.height, closedSize.height)
        assertInside(rig.vc.subConfirmBox, rig, "the Share Them confirmation")
        assertInside(rig.vc.shareThemButton, rig, "Share Them")
        assertInside(rig.vc.subCancelButton, rig, "Cancel")
    }

    func testTheStaleRemoteShellTextAlsoOpensInsideTheSettingsWindow() {
        let rig = makeTabRig(DSS.state(share: false, remoteShell: true))

        DSS.humanClick(rig.vc.mainCheckbox, in: rig.panel, clock: rig.clock)

        XCTAssertEqual(rig.vc.confirmation, .main, "precondition")
        assertInside(rig.vc.mainConfirmBox, rig, "the longer Turn On confirmation")
        assertInside(rig.vc.turnOnButton, rig, "Turn On")
    }

    // MARK: Sections

    private final class TrivialSection: NSView, DevicesSettingsSection {
        var onSizeChange: (() -> Void)?
        private(set) var renders = 0
        private var height: CGFloat

        init(height: CGFloat) {
            self.height = height
            super.init(frame: .zero)
        }

        required init?(coder: NSCoder) { fatalError() }

        override var intrinsicContentSize: NSSize { NSSize(width: 200, height: height) }

        func render() { renders += 1 }

        func grow(to newHeight: CGFloat) {
            height = newHeight
            invalidateIntrinsicContentSize()
            onSizeChange?()
        }
    }

    func testASecondSectionIsDrawnUnderTheSharingSectionAndResizesTheWindow() {
        let rig = makeRig(DSS.state(share: false))
        let before = rig.vc.preferredContentSize
        let section = TrivialSection(height: 40)

        rig.vc.addSection(section)
        rig.vc.view.layoutSubtreeIfNeeded()

        XCTAssertTrue(rig.vc.sections.last === section, "it is the last section")
        XCTAssertTrue(section.isDescendant(of: rig.vc.view), "it is on screen")
        XCTAssertGreaterThan(section.renders, 0, "it is drawn when added")
        let sharing = rig.vc.sharingSection.convert(rig.vc.sharingSection.bounds, to: rig.vc.view)
        let added = section.convert(section.bounds, to: rig.vc.view)
        XCTAssertFalse(added.isEmpty)
        if rig.vc.view.isFlipped {
            XCTAssertGreaterThanOrEqual(added.minY, sharing.maxY - 0.5, "under the sharing section")
        } else {
            XCTAssertLessThanOrEqual(added.maxY, sharing.minY + 0.5, "under the sharing section")
        }
        XCTAssertGreaterThanOrEqual(rig.vc.preferredContentSize.height, before.height + 40 - 1, "the tab grew to hold it")

        let withSection = rig.vc.preferredContentSize
        section.grow(to: 140)
        XCTAssertGreaterThanOrEqual(rig.vc.preferredContentSize.height, withSection.height + 100 - 1,
                                    "a section that says its size changed resizes the tab")

        let renders = section.renders
        rig.vc.render()
        XCTAssertGreaterThan(section.renders, renders, "the tab renders every section")
    }

    func testASectionAddedToTheTabInTheSettingsWindowResizesThePanel() {
        let rig = makeTabRig(DSS.state(share: false))
        let section = TrivialSection(height: 40)
        rig.vc.addSection(section)
        rig.panel.contentView?.layoutSubtreeIfNeeded()
        let before = rig.panel.frame.height

        section.grow(to: 200)

        XCTAssertGreaterThan(rig.panel.frame.height, before + 100, "the window follows a section that grew")
        assertInside(section, rig, "the added section")
    }

    // MARK: The Settings sections

    func testSettingsHasADevicesSectionAfterDaemon() throws {
        let sections = SettingsWindowController.makeSections()
        let labels = sections.map(\.label)
        for existing in ["Keyboard", "Appearance", "Daemon"] {
            XCTAssertTrue(labels.contains(existing), "\(existing) is still there: \(labels)")
        }
        XCTAssertEqual(labels.first, "Keyboard", "Keyboard stays first")
        let daemon = try XCTUnwrap(labels.firstIndex(of: "Daemon"))
        let devices = try XCTUnwrap(labels.firstIndex(of: "Devices"), "there is a Devices section: \(labels)")
        XCTAssertEqual(devices, daemon + 1, "Devices comes right after Daemon")
        XCTAssertTrue(sections[devices].viewController is DevicesSettingsViewController)
        XCTAssertNotNil(sections[devices].image, "with its icon (ipad.and.iphone)")
        XCTAssertNotNil(NSImage(systemSymbolName: "ipad.and.iphone", accessibilityDescription: nil))
    }
}
