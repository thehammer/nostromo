import XCTest
import AppKit

// Settings > Devices: "Share sessions with my devices" and, under it, "Also share sessions that have shown
// remote-shell output".
//
// Contract:
//   * the checkboxes show only what the daemon last said, never their own click; they are disabled, with the
//     reason in a line, when the daemon is too old, not connected, sharing is unavailable or its health is not ok;
//   * turning either ON is a loosening: a real click (or key, or VoiceOver press) shows a confirmation and sends
//     NOTHING; the confirmation's Turn On / Share Them sends the setting with the person's gesture. A synthetic
//     click or an Accessibility press with VoiceOver off does nothing at either step;
//   * turning one OFF sends at once, with no gesture and no confirmation;
//   * the sub checkbox is disabled while the main one is off;
//   * a read-only line says older unreasoned marks are shared only when the daemon says so;
//   * Settings has a Devices section after Daemon.
//
// Mutations (to be run by hand), and the tests that fail for each:
//   D1 Settings ON sent without the gate (no permit check in mainClicked/turnOnPressed) -> testAnAccessibilityPressOnTheMainCheckboxWithVoiceOverOffDoesNothing, testATurnOnPressedWithoutAPersonSendsNothing
//   D2 confirmation skipped (ON sends at once)                       -> testClickingTheMainCheckboxOnShowsTheConfirmationAndSendsNothing
//   D3 checkbox shows its own click instead of the daemon state       -> testClickingTheMainCheckboxOnShowsTheConfirmationAndSendsNothing, testTheCheckboxesShowOnlyWhatTheDaemonSaid
//   D4 OFF gated or given a gesture                                   -> testClickingTheMainCheckboxOffSendsAtOnceWithNoGestureAndNoConfirmation, testClickingTheSubCheckboxOffSendsAtOnce
//   D5 Turn On sends the wrong share/sub/gesture                      -> testTurnOnWithARealClickSendsTheSettingWithTheCurrentSubAndAClickGesture
//   D6 Share Them sends the wrong flags                               -> testTheSubCheckboxNeedsAConfirmationAndShareThemSendsTheFlagWithAGesture
//   D7 sub enabled while main off                                     -> testTheSubCheckboxIsDisabledWhileTheMainOneIsOff, testPresentationEnabledStates
//   D8 unreasoned line shown regardless of the flag                   -> testTheUnreasonedLineShowsOnlyWhenTheDaemonSaysSo, testPresentationEnabledStates
//   D9 presentation text for a disabled state wrong                   -> testPresentationDisabledStates
//   D10 Devices section missing or not after Daemon                    -> testSettingsHasADevicesSectionAfterDaemon
final class DevicesSettingsTests: MouseQueueTestCase {

    private var windows: [NSWindow] = []
    private var keepAlive: [AnyObject] = []

    override func tearDown() {
        windows.forEach { $0.close() }
        windows = []
        keepAlive = []
        super.tearDown()
    }

    // MARK: DevicesPresentation

    private func make(feature: Bool = true, connected: Bool = true, _ state: DeviceSharingStateWire?) -> DevicesPresentation {
        DevicesPresentation.make(featurePresent: feature, connected: connected, state: state)
    }

    private func assertDisabled(_ p: DevicesPresentation, line: String, _ name: String, file: StaticString = #filePath, lineNo: UInt = #line) {
        XCTAssertFalse(p.mainEnabled, "\(name): the main checkbox is disabled", file: file, line: lineNo)
        XCTAssertFalse(p.subEnabled, "\(name): and the sub checkbox", file: file, line: lineNo)
        XCTAssertEqual(p.disabledLine, line, "\(name): says why", file: file, line: lineNo)
        XCTAssertFalse(p.showsUnreasonedLine, "\(name): no unreasoned line while disabled", file: file, line: lineNo)
    }

    func testPresentationDisabledStates() {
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

    func testPresentationDisabledStatesStillMirrorTheSettingTheDaemonLastSaid() {
        let p = make(DSS.state(share: true, available: .workEgress))
        XCTAssertTrue(p.mainOn, "the box shows the daemon's setting even while it cannot be changed")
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
    }

    private func makeRig(_ state: DeviceSharingStateWire?, voiceOver: Bool = false, supported: Bool = true,
                         connected: Bool = true) -> Rig {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 640, height: 520))
        windows.append(window)
        let transport = DSSTransport()
        let store: DeviceSharingStore
        if supported && connected {
            store = DSS.connectedStore(transport, state: state)
        } else {
            store = DeviceSharingStore(transport: transport)
            store.connectionChanged(connected: connected, supported: supported)
            if let state { store.handle(.deviceSharingState(state)) }
        }
        let vc = DevicesSettingsViewController(sharing: store, gate: DSS.gate(voiceOver: voiceOver))
        DSS.host(vc.view, in: window)
        vc.render()
        keepAlive += [transport, store, vc]
        return Rig(vc: vc, transport: transport, store: store, window: window)
    }

    private func click(_ button: PersonPressButton, _ rig: Rig) { DSS.humanClick(button, in: rig.window) }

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
        rig.vc.mainCheckbox.whileHandling(DSS.space(in: rig.window)) { rig.vc.mainCheckbox.performClick(nil) }
        XCTAssertEqual(rig.vc.confirmation, .main)
        XCTAssertTrue(rig.transport.sentNothingButGets)
    }

    func testASyntheticClickOnTheMainCheckboxDoesNothing() throws {
        let rig = makeRig(DSS.state(share: false))
        let synthetic = try GestureFixtures.marked(DSS.click(in: rig.window))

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

    func testTurnOnWithARealClickSendsTheSettingWithTheCurrentSubAndAClickGesture() {
        let rig = makeRig(DSS.state(share: false, remoteShell: true))
        click(rig.vc.mainCheckbox, rig)
        XCTAssertEqual(rig.vc.confirmation, .main, "precondition")

        click(rig.vc.turnOnButton, rig)

        XCTAssertEqual(rig.transport.settings, [.init(share: true, alsoShareRemoteShell: true, gesture: .click)])
        XCTAssertTrue(rig.transport.sessions.isEmpty)
        XCTAssertNil(rig.vc.confirmation, "the confirmation is done")
        XCTAssertEqual(rig.vc.mainCheckbox.state, .off, "the box turns on when the daemon says so, not before")
    }

    func testTurnOnWithAKeySendsAKeyGesture() {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        rig.vc.turnOnButton.whileHandling(DSS.space(in: rig.window)) { rig.vc.turnOnButton.performClick(nil) }
        XCTAssertEqual(rig.transport.settings, [.init(share: true, alsoShareRemoteShell: false, gesture: .key)])
    }

    func testATurnOnPressedWithoutAPersonSendsNothing() throws {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)

        XCTAssertTrue(rig.vc.turnOnButton.accessibilityPerformPress(), "an Accessibility press with VoiceOver off")
        let synthetic = try GestureFixtures.marked(DSS.click(in: rig.window))
        rig.vc.turnOnButton.whileHandling(synthetic) { rig.vc.turnOnButton.performClick(nil) }

        XCTAssertTrue(rig.transport.sentNothingButGets)
        XCTAssertEqual(rig.vc.confirmation, .main, "still waiting for a person")
    }

    func testTurnOnThroughVoiceOverSendsAVoiceoverGesture() {
        let rig = makeRig(DSS.state(share: false), voiceOver: true)
        _ = rig.vc.mainCheckbox.accessibilityPerformPress()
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

    // MARK: Turning OFF

    func testClickingTheMainCheckboxOffSendsAtOnceWithNoGestureAndNoConfirmation() {
        let rig = makeRig(DSS.state(share: true, remoteShell: false))

        rig.vc.mainCheckbox.performClick(nil)   // no event at all, VoiceOver off: a tightening needs no person

        XCTAssertEqual(rig.transport.settings.count, 1)
        XCTAssertEqual(rig.transport.settings.first?.share, false)
        XCTAssertNil(rig.transport.settings.first?.gesture, "no gesture for a tightening")
        XCTAssertNil(rig.vc.confirmation)
        XCTAssertTrue(rig.vc.mainConfirmBox.isHidden)
        XCTAssertEqual(rig.vc.mainCheckbox.state, .on, "still on until the daemon says it is off")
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

        click(rig.vc.shareThemButton, rig)

        XCTAssertEqual(rig.transport.settings, [.init(share: true, alsoShareRemoteShell: true, gesture: .click)])
        XCTAssertNil(rig.vc.confirmation)
        XCTAssertEqual(rig.vc.subCheckbox.state, .off, "on only when the daemon says so")
    }

    func testTheSubCheckboxIsGatedLikeTheMainOne() throws {
        let rig = makeRig(DSS.state(share: true))

        XCTAssertTrue(rig.vc.subCheckbox.accessibilityPerformPress())
        XCTAssertNil(rig.vc.confirmation, "VoiceOver off: an Accessibility press does nothing")
        let synthetic = try GestureFixtures.marked(DSS.click(in: rig.window))
        rig.vc.subCheckbox.whileHandling(synthetic) { rig.vc.subCheckbox.performClick(nil) }
        XCTAssertNil(rig.vc.confirmation, "a synthetic click does nothing")

        click(rig.vc.subCheckbox, rig)
        XCTAssertEqual(rig.vc.confirmation, .sub)
        XCTAssertTrue(rig.vc.shareThemButton.accessibilityPerformPress())
        XCTAssertTrue(rig.transport.sentNothingButGets, "Share Them needs a person too")
    }

    func testShareThemKeepsTheMainSettingAsItIs() {
        let rig = makeRig(DSS.state(share: true, remoteShell: false))
        click(rig.vc.subCheckbox, rig)
        click(rig.vc.shareThemButton, rig)
        XCTAssertEqual(rig.transport.settings.first?.share, true, "turning on the sub setting does not turn the main one off")
    }

    // MARK: The checkboxes show the daemon, not themselves

    func testTheCheckboxesShowOnlyWhatTheDaemonSaid() {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        click(rig.vc.turnOnButton, rig)
        XCTAssertEqual(rig.vc.mainCheckbox.state, .off, "sent, not yet confirmed by the daemon")

        DSS.push(DSS.state(share: true), to: rig.store)
        DSS.waitUntil { rig.vc.mainCheckbox.state == .on }
        XCTAssertTrue(rig.vc.subCheckbox.isEnabled, "and the sub checkbox wakes with it")

        DSS.push(DSS.state(share: true, remoteShell: true), to: rig.store)
        DSS.waitUntil { rig.vc.subCheckbox.state == .on }

        DSS.push(DSS.state(share: false, remoteShell: true), to: rig.store)
        DSS.waitUntil { rig.vc.mainCheckbox.state == .off }
        XCTAssertFalse(rig.vc.subCheckbox.isEnabled, "main off: sub disabled again")
    }

    func testARefusedChangeLeavesTheBoxWhereTheDaemonIsAndSaysWhy() throws {
        let rig = makeRig(DSS.state(share: false))
        click(rig.vc.mainCheckbox, rig)
        click(rig.vc.turnOnButton, rig)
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
