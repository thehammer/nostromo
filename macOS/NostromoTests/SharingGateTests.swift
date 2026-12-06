import XCTest
import AppKit

// The person-only gate for every control that loosens who can reach a session (`SharingGate`), and the two
// places it guards on the session surface: the popover's Share with My Devices... and its confirmation's Share.
// (Settings > Devices' controls are guarded the same way: see DevicesSettingsTests.)
//
// A control acts only for a person: a synthetic click or key (an event the app-control socket marked), a stale
// event and an Accessibility press with VoiceOver off all send nothing. What is allowed maps to the gesture
// the daemon records: mouse -> click, key -> key, Accessibility press with VoiceOver on -> voiceover.
// Keep on This Mac is a tightening: a plain button, no gate, no confirmation.
//
// Mutations (to be run by hand), and the tests that fail for each:
//   G1 Share button is a plain NSButton (not a PersonPressButton)           -> testTheSessionSurfacesLooseningControlsArePersonPressButtons
//   G2 the confirmation's Share is a plain NSButton                          -> testTheSessionSurfacesLooseningControlsArePersonPressButtons, testAnAccessibilityPressOnTheConfirmationsShareWithVoiceOverOffSendsNothing
//   G3 confirmation skipped (Share sends at once)                            -> testAPersonsClickOnShareOpensTheConfirmationAndSendsNothing
//   G4 Keep gated (a press with no event is refused) or given a confirmation -> testKeepSendsAtOnceWithNoGestureAndNoConfirmation
//   G5 gate lets a marked (synthetic) event through                          -> testASyntheticEventIsRefused, testASyntheticClickOnShareDoesNothing
//   G6 AX press allowed with VoiceOver off                                   -> testAnAccessibilityPressWithVoiceOverOffIsRefused, testAnAccessibilityPressOnShareWithVoiceOverOffDoesNothing
//   G7 gesture mapping wrong (key sent as click, AX as click)                -> testARealKeyIsAKeyGesture, testAnAccessibilityPressWithVoiceOverOnIsAVoiceoverGesture
//   G8 stale event accepted                                                  -> testAStaleEventIsRefused
//   G9 confirmation sends the wrong gesture                                  -> testAPersonsClickOnTheConfirmationsShareSendsShareWithClick
final class SharingGateTests: MouseQueueTestCase {

    private var windows: [NSWindow] = []

    override func tearDown() {
        windows.forEach { $0.close() }
        windows = []
        super.tearDown()
    }

    private func makeWindow() -> NSWindow {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 480, height: 400))
        windows.append(window)
        return window
    }

    // MARK: SharingGate.permit

    private func permit(_ event: NSEvent?, voiceOver: Bool = false, allowsSynthetic: Bool = false,
                        now: TimeInterval = 1000, window: NSWindow) -> SharingGesture? {
        let control = GestureFixtures.control(in: window)
        return DSS.gate(voiceOver: voiceOver, allowsSynthetic: allowsSynthetic, now: { now })
            .permit(event: event, control: control)
    }

    func testARealMouseClickIsAClickGesture() {
        let window = makeWindow()
        XCTAssertEqual(permit(GestureFixtures.mouse(.leftMouseUp, in: window, timestamp: 1000), window: window), .click)
        XCTAssertEqual(permit(GestureFixtures.mouse(.leftMouseDown, in: window, timestamp: 1000), window: window), .click)
    }

    func testARealKeyIsAKeyGesture() {
        let window = makeWindow()
        XCTAssertEqual(permit(GestureFixtures.key(in: window, characters: " ", keyCode: 49, timestamp: 1000), window: window), .key)
    }

    func testASyntheticEventIsRefused() throws {
        let window = makeWindow()
        let click = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: window, timestamp: 1000))
        let key = try GestureFixtures.marked(GestureFixtures.key(in: window, characters: " ", keyCode: 49, timestamp: 1000))
        XCTAssertNil(permit(click, window: window), "an app-control click is not a person's")
        XCTAssertNil(permit(key, window: window), "nor is an app-control key")
        XCTAssertNil(permit(click, voiceOver: true, window: window), "VoiceOver being on does not excuse a synthetic event")
    }

    func testAnAccessibilityPressWithVoiceOverOffIsRefused() {
        let window = makeWindow()
        XCTAssertNil(permit(nil, voiceOver: false, window: window))
    }

    func testAnAccessibilityPressWithVoiceOverOnIsAVoiceoverGesture() {
        let window = makeWindow()
        XCTAssertEqual(permit(nil, voiceOver: true, window: window), .voiceover)
    }

    func testAStaleEventIsRefused() {
        let window = makeWindow()
        XCTAssertNil(permit(GestureFixtures.mouse(.leftMouseUp, in: window, timestamp: 990), window: window),
                     "ten seconds old is not the click behind this action")
        XCTAssertNil(permit(GestureFixtures.mouse(.leftMouseUp, in: window, timestamp: 1010), window: window),
                     "an event stamped in the future is not a person's")
    }

    func testAnEventFromAnotherWindowIsRefused() {
        let window = makeWindow()
        let other = makeWindow()
        XCTAssertNil(permit(GestureFixtures.mouse(.leftMouseUp, in: other, timestamp: 1000), window: window))
    }

    func testAMouseMoveIsNotAGesture() {
        let window = makeWindow()
        let moved = GestureFixtures.mouse(.mouseMoved, in: window, timestamp: 1000)
        XCTAssertNil(permit(moved, window: window))
    }

    // MARK: PersonPressButton through the gate

    func testAPersonPressButtonHandsTheGateItsRealEventAndNothingForAnAccessibilityPress() {
        let window = makeWindow()
        let button = PersonPressButton(frame: NSRect(x: 10, y: 10, width: 120, height: 30))
        window.contentView!.addSubview(button)
        var gestures: [SharingGesture?] = []
        let target = ActionRecorder { gestures.append(DSS.gate(now: { 1000 }).permit(button: button)) }
        button.target = target
        button.action = #selector(ActionRecorder.fire)

        button.whileHandling(GestureFixtures.mouse(.leftMouseUp, in: window, timestamp: 1000)) { button.performClick(nil) }
        _ = button.accessibilityPerformPress()

        XCTAssertEqual(gestures, [.click, nil], "a click is a click; an Accessibility press with VoiceOver off is refused")
    }

    // MARK: The popover's controls

    private struct Rig {
        let controller: AccessPopoverController
        let transport: DSSTransport
        let store: DeviceSharingStore
        let window: NSWindow
    }

    private func makeRig(_ session: SessionSharingWire, voiceOver: Bool = false) -> Rig {
        let window = makeWindow()
        let transport = DSSTransport()
        let store = DSS.connectedStore(transport, state: DSS.state([session]))
        let controller = AccessPopoverController(tag: session.tag, store: store, presence: { [] },
                                                 gate: DSS.gate(voiceOver: voiceOver), now: { DSS.now })
        DSS.host(controller.view, in: window)
        return Rig(controller: controller, transport: transport, store: store, window: window)
    }

    private let shareable = DSS.session("gate", access: .macOnly, action: .share, blockers: [.init(code: .keptByYou)])

    func testTheSessionSurfacesLooseningControlsArePersonPressButtons() throws {
        let rig = makeRig(shareable)
        XCTAssertTrue(rig.controller.actionButton is PersonPressButton, "Share with My Devices... must see the real event")
        let share = try XCTUnwrap(rig.controller.actionButton as? PersonPressButton)
        DSS.humanClick(share, in: rig.window)
        XCTAssertTrue(rig.controller.confirmShareButton is PersonPressButton, "the confirmation's Share must see the real event")
    }

    func testAPersonsClickOnShareOpensTheConfirmationAndSendsNothing() throws {
        let rig = makeRig(shareable)
        let share = try XCTUnwrap(rig.controller.actionButton as? PersonPressButton)
        XCTAssertEqual(share.title, "Share with My Devices\u{2026}")

        DSS.humanClick(share, in: rig.window)

        XCTAssertTrue(rig.controller.isConfirming)
        XCTAssertTrue(rig.transport.sentNothingButGets, "opening the confirmation sends nothing")
        XCTAssertNotNil(rig.controller.confirmShareButton)
        XCTAssertNotNil(rig.controller.cancelButton)
    }

    func testASyntheticClickOnShareDoesNothing() throws {
        let rig = makeRig(shareable)
        let share = try XCTUnwrap(rig.controller.actionButton as? PersonPressButton)
        let synthetic = try GestureFixtures.marked(DSS.click(in: rig.window))

        share.whileHandling(synthetic) { share.performClick(nil) }

        XCTAssertFalse(rig.controller.isConfirming)
        XCTAssertTrue(rig.transport.sentNothingButGets)
    }

    func testAnAccessibilityPressOnShareWithVoiceOverOffDoesNothing() throws {
        let rig = makeRig(shareable, voiceOver: false)
        let share = try XCTUnwrap(rig.controller.actionButton as? PersonPressButton)

        XCTAssertTrue(share.accessibilityPerformPress())

        XCTAssertFalse(rig.controller.isConfirming, "an agent pressing through Accessibility cannot open the way to sharing")
        XCTAssertTrue(rig.transport.sentNothingButGets)
    }

    func testAnAccessibilityPressOnShareWithVoiceOverOnOpensTheConfirmation() throws {
        let rig = makeRig(shareable, voiceOver: true)
        let share = try XCTUnwrap(rig.controller.actionButton as? PersonPressButton)

        XCTAssertTrue(share.accessibilityPerformPress())

        XCTAssertTrue(rig.controller.isConfirming)
        XCTAssertTrue(rig.transport.sentNothingButGets, "still only the confirmation")
    }

    func testAPersonsClickOnTheConfirmationsShareSendsShareWithClick() throws {
        let rig = makeRig(shareable)
        DSS.humanClick(try XCTUnwrap(rig.controller.actionButton as? PersonPressButton), in: rig.window)
        let confirm = try XCTUnwrap(rig.controller.confirmShareButton)
        XCTAssertEqual(confirm.title, "Share")

        DSS.humanClick(confirm, in: rig.window)

        XCTAssertEqual(rig.transport.sessions, [.init(tag: "gate", action: .share, gesture: .click)])
        XCTAssertFalse(rig.controller.isConfirming)
    }

    func testAKeyPressOnTheConfirmationsShareSendsShareWithKey() throws {
        let rig = makeRig(shareable)
        DSS.humanClick(try XCTUnwrap(rig.controller.actionButton as? PersonPressButton), in: rig.window)
        let confirm = try XCTUnwrap(rig.controller.confirmShareButton)

        confirm.whileHandling(DSS.space(in: rig.window)) { confirm.performClick(nil) }

        XCTAssertEqual(rig.transport.sessions, [.init(tag: "gate", action: .share, gesture: .key)])
    }

    func testAnAccessibilityPressOnTheConfirmationsShareWithVoiceOverOffSendsNothing() throws {
        let rig = makeRig(shareable, voiceOver: false)
        DSS.humanClick(try XCTUnwrap(rig.controller.actionButton as? PersonPressButton), in: rig.window)
        let confirm = try XCTUnwrap(rig.controller.confirmShareButton)

        XCTAssertTrue(confirm.accessibilityPerformPress())

        XCTAssertTrue(rig.transport.sentNothingButGets)
        XCTAssertTrue(rig.controller.isConfirming, "the confirmation is still waiting for a person")
    }

    func testAnAccessibilityPressOnTheConfirmationsShareWithVoiceOverOnSendsAVoiceoverGesture() throws {
        let rig = makeRig(shareable, voiceOver: true)
        _ = try XCTUnwrap(rig.controller.actionButton as? PersonPressButton).accessibilityPerformPress()
        let confirm = try XCTUnwrap(rig.controller.confirmShareButton)

        XCTAssertTrue(confirm.accessibilityPerformPress())

        XCTAssertEqual(rig.transport.sessions, [.init(tag: "gate", action: .share, gesture: .voiceover)])
    }

    func testASyntheticClickOnTheConfirmationsShareSendsNothing() throws {
        let rig = makeRig(shareable)
        DSS.humanClick(try XCTUnwrap(rig.controller.actionButton as? PersonPressButton), in: rig.window)
        let confirm = try XCTUnwrap(rig.controller.confirmShareButton)
        let synthetic = try GestureFixtures.marked(DSS.click(in: rig.window))

        confirm.whileHandling(synthetic) { confirm.performClick(nil) }

        XCTAssertTrue(rig.transport.sentNothingButGets)
    }

    func testCancelLeavesTheConfirmationAndSendsNothing() throws {
        let rig = makeRig(shareable)
        DSS.humanClick(try XCTUnwrap(rig.controller.actionButton as? PersonPressButton), in: rig.window)
        let cancel = try XCTUnwrap(rig.controller.cancelButton)

        cancel.performClick(nil)

        XCTAssertFalse(rig.controller.isConfirming)
        XCTAssertTrue(rig.transport.sentNothingButGets)
        XCTAssertTrue(rig.controller.actionButton is PersonPressButton, "the Share with My Devices... button is back")
    }

    func testKeepSendsAtOnceWithNoGestureAndNoConfirmation() throws {
        let rig = makeRig(DSS.session("gate", access: .read, shared: .byYou, action: .keep))
        let keep = try XCTUnwrap(rig.controller.actionButton)
        XCTAssertEqual(keep.title, "Keep on This Mac")
        XCTAssertFalse(keep is PersonPressButton, "Keep is a tightening: it needs no person")

        keep.performClick(nil)   // no event behind it at all, VoiceOver off: Keep still works

        XCTAssertEqual(rig.transport.sessions, [.init(tag: "gate", action: .keep, gesture: nil)])
        XCTAssertFalse(rig.controller.isConfirming)
    }

    func testTheConfirmationClosesWhenTheDaemonStopsOfferingShare() throws {
        // The daemon takes the Share offer away while the confirmation is open: it closes by itself.
        let rig = makeRig(shareable)
        DSS.humanClick(try XCTUnwrap(rig.controller.actionButton as? PersonPressButton), in: rig.window)
        XCTAssertTrue(rig.controller.isConfirming, "precondition")

        DSS.push(DSS.state([DSS.session("gate", access: .macOnly, action: .none)]), to: rig.store)
        rig.controller.rebuild()

        XCTAssertFalse(rig.controller.isConfirming)
        XCTAssertNil(rig.controller.confirmShareButton)
    }
}

/// A target object for a button's action.
private final class ActionRecorder: NSObject {
    private let body: () -> Void
    init(_ body: @escaping () -> Void) { self.body = body }
    @objc func fire() { body() }
}
