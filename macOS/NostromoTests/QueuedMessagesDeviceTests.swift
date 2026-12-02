import XCTest
import AppKit
import Combine

// A message a phone or iPad sent that waits in a session's queue (M5-5): how it decodes, what its chip says
// and offers, and what happens to the Mac's own typed messages when a device's Stop drops them
// (`session_queue_returned` with reason `stopped_from_device`): they go back to a composer, once, or into
// history if no composer takes them.

final class QueuedMessagesDeviceTests: MouseQueueTestCase {

    // MARK: Builders

    private func wire(_ id: String, text: String = "hello", kind: String = "device", device: String? = "iPhone",
                      canTakeBack: Bool = true, command: Bool = false) throws -> SessionQueueEntryWire {
        var json: [String: Any] = ["id": id, "kind": kind, "text": text, "image_count": 0, "command": command,
                                   "can_take_back": canTakeBack]
        if let device { json["device_name"] = device }
        return try JSONDecoder().decode(SessionQueueEntryWire.self, from: JSONSerialization.data(withJSONObject: json))
    }

    private func entry(_ id: String, text: String = "hello", kind: String = "device", device: String? = "iPhone",
                       canTakeBack: Bool = true) throws -> QueuedMessage {
        QueuedMessage(try wire(id, text: text, kind: kind, device: device, canTakeBack: canTakeBack))
    }

    private func makeView(_ entries: [QueuedMessage]) -> QueuedMessagesView {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 420, height: 600))
        addTeardownBlock { window.close() }
        let view = QueuedMessagesView(frame: NSRect(x: 0, y: 0, width: 420, height: 10))
        window.contentView!.addSubview(view)
        view.permit = { _ in .human(sourcePid: nil, sourceState: nil) }
        view.setContent(entries: entries, displayName: "Cody", waitingForSignIn: false)
        view.frame.size.height = max(view.preferredHeight, 1)
        view.layoutSubtreeIfNeeded()
        return view
    }

    // MARK: Wire

    func testADeviceEntryDecodesWithItsDeviceNameAndTakeBackFlag() throws {
        let e = try wire("q-1", text: "run the tests", device: "iPhone", canTakeBack: true)
        XCTAssertEqual(e.kind, "device")
        XCTAssertEqual(e.deviceName, "iPhone")
        XCTAssertTrue(e.canTakeBack)
    }

    func testADeviceMessageKnowsWhichDeviceSentIt() throws {
        XCTAssertEqual(try entry("q-1", device: "iPhone").deviceName, "iPhone")
    }

    func testATypedMessageHasNoDevice() throws {
        let typed = try entry("q-1", kind: "typed", device: nil)
        XCTAssertNil(typed.deviceName)
    }

    // MARK: Words

    func testADeviceMessageIsLabelledFromItsDevice() throws {
        XCTAssertEqual(QueuedMessageText.originLabel(try entry("q-1")), "from iPhone")
    }

    func testTheSummaryLeadsWithWhereItCameFromThenTheMessage() throws {
        XCTAssertEqual(QueuedMessageText.summary(try entry("q-1", text: "run the tests")), "from iPhone: run the tests")
    }

    func testVoiceOverSaysTheMessageCameFromTheDevice() throws {
        let label = QueuedMessageText.accessibilityLabel(try entry("q-1", text: "run the tests"), index: 1, total: 2)
        XCTAssertTrue(label.contains("from iPhone"), label)
        XCTAssertTrue(label.contains("run the tests"), label)
        XCTAssertTrue(label.hasPrefix("Queued message 1 of 2"), label)
    }

    func testATypedMessageReadsAsBefore() throws {
        let typed = try entry("q-1", text: "hello", kind: "typed", device: nil)
        XCTAssertNil(QueuedMessageText.originLabel(typed))
        XCTAssertEqual(QueuedMessageText.summary(typed), "hello")
        XCTAssertEqual(QueuedMessageText.accessibilityLabel(typed, index: 1, total: 1), "Queued message 1 of 1: hello")
    }

    // MARK: Chip

    func testADeviceChipThatCanBeTakenBackOffersEditAndRemove() throws {
        let view = makeView([try entry("q-1", canTakeBack: true)])
        let chip = view.chips[0]
        XCTAssertFalse(chip.editButton.isHidden)
        XCTAssertFalse(chip.removeButton.isHidden)
    }

    func testADeviceChipThatCannotBeTakenBackOffersNeither() throws {
        let view = makeView([try entry("q-1", canTakeBack: false)])
        let chip = view.chips[0]
        XCTAssertTrue(chip.editButton.isHidden)
        XCTAssertTrue(chip.removeButton.isHidden)
    }

    func testATypedChipStillOffersEditAndRemove() throws {
        let view = makeView([try entry("q-1", kind: "typed", device: nil)])
        XCTAssertFalse(view.chips[0].editButton.isHidden)
        XCTAssertFalse(view.chips[0].removeButton.isHidden)
    }

    func testAnAppChipStillOffersNeither() throws {
        let app = QueuedMessage(try wire("q-1", kind: "app", device: nil, canTakeBack: false))
        let view = makeView([app])
        XCTAssertTrue(view.chips[0].editButton.isHidden)
        XCTAssertTrue(view.chips[0].removeButton.isHidden)
    }

    // MARK: A device's Stop returns the Mac's typed messages

    private final class Rig {
        var model: SessionQueueModel!
        var deviceReturns: [SessionQueueDeviceReturn] = []
        var claims: [Bool] = []
        var late: [[String]] = []
        var stopReturns: [SessionQueueReturn] = []
        private var bag = Set<AnyCancellable>()

        init(claimers: Int) {
            model = SessionQueueModel(tag: "cody-1", sendTakeBack: { _, _ in true }, sendRemove: { _, _ in true },
                                      after: { _, _ in }, now: { Date(timeIntervalSince1970: 1_800_000_000) },
                                      newRequestId: { "req" })
            model.deviceStopReturned.sink { [unowned self] in
                deviceReturns.append($0)
            }.store(in: &bag)
            for _ in 0..<claimers {
                model.deviceStopReturned.sink { [unowned self] _ in claims.append(model.claimDeviceReturn()) }.store(in: &bag)
            }
            model.recoveredLate.sink { [unowned self] in late.append($0) }.store(in: &bag)
            model.returned.sink { [unowned self] in stopReturns.append($0); model.claimReturn() }.store(in: &bag)
        }
    }

    private func returned(_ reason: String, _ texts: [String]) throws -> SessionQueueReturnedWire {
        let json: [String: Any] = ["type": "session_queue_returned", "tag": "cody-1", "reason": reason,
                                   "entries": texts.enumerated().map { ["id": "q-\($0.offset)", "text": $0.element] }]
        return try JSONDecoder().decode(SessionQueueReturnedWire.self, from: JSONSerialization.data(withJSONObject: json))
    }

    func testAStopFromADeviceHandsTheTypedMessagesToTheComposersWithTheDevicesName() throws {
        let rig = Rig(claimers: 1)
        rig.model.handle(try returned("stopped_from_device", ["first", "second"]), deviceName: "Ada's iPhone")

        XCTAssertEqual(rig.deviceReturns.count, 1)
        XCTAssertEqual(rig.deviceReturns[0].deviceName, "Ada's iPhone")
        XCTAssertEqual(rig.deviceReturns[0].entries.map(\.text), ["first", "second"])
    }

    func testAStopFromADeviceNeedsNoStopPressedHere() throws {
        let rig = Rig(claimers: 1)
        rig.model.handle(try returned("stopped_from_device", ["held"]))
        XCTAssertEqual(rig.deviceReturns.count, 1)
        XCTAssertNil(rig.deviceReturns[0].deviceName)
        XCTAssertTrue(rig.stopReturns.isEmpty, "it is not the Mac's own Stop")
    }

    func testOnlyTheFirstComposerToClaimGetsTheMessages() throws {
        let rig = Rig(claimers: 2)
        rig.model.handle(try returned("stopped_from_device", ["held"]), deviceName: "iPhone")
        XCTAssertEqual(rig.claims, [true, false])
    }

    func testAClaimWithNothingReturnedGetsFalse() {
        let rig = Rig(claimers: 0)
        XCTAssertFalse(rig.model.claimDeviceReturn())
    }

    func testTheClaimIsGoneOnceTaken() throws {
        let rig = Rig(claimers: 0)
        var firstClaim: Bool?
        let subscription = rig.model.deviceStopReturned.sink { _ in firstClaim = rig.model.claimDeviceReturn() }
        rig.model.handle(try returned("stopped_from_device", ["held"]))
        XCTAssertEqual(firstClaim, true)
        XCTAssertFalse(rig.model.claimDeviceReturn())
        subscription.cancel()
    }

    func testMessagesNobodyClaimsGoToHistoryInsteadOfBeingLost() throws {
        let rig = Rig(claimers: 0)
        rig.model.handle(try returned("stopped_from_device", ["held", "also held"]), deviceName: "iPhone")
        XCTAssertEqual(rig.late, [["held", "also held"]])
    }

    func testMessagesThatAComposerClaimedAreNotAlsoSavedToHistory() throws {
        let rig = Rig(claimers: 1)
        rig.model.handle(try returned("stopped_from_device", ["held"]), deviceName: "iPhone")
        XCTAssertTrue(rig.late.isEmpty)
    }

    func testAStopFromADeviceThatDroppedNothingSaysNothing() throws {
        let rig = Rig(claimers: 1)
        rig.model.handle(try returned("stopped_from_device", []), deviceName: "iPhone")
        XCTAssertTrue(rig.deviceReturns.isEmpty)
        XCTAssertTrue(rig.late.isEmpty)
    }

    func testAnOrdinaryStopIsUnchangedAndStillNeedsStopPressedHere() throws {
        let rig = Rig(claimers: 1)
        rig.model.handle(try returned("stopped", ["held"]))
        XCTAssertTrue(rig.stopReturns.isEmpty, "no Stop was pressed here")
        XCTAssertTrue(rig.deviceReturns.isEmpty)

        rig.model.noteStop(requester: ObjectIdentifier(rig))
        rig.model.handle(try returned("stopped", ["held"]))
        XCTAssertEqual(rig.stopReturns.map { $0.entries.map(\.text) }, [["held"]])
        XCTAssertTrue(rig.deviceReturns.isEmpty, "an ordinary Stop is not a device's")
    }

    // MARK: Who stopped it

    func testTheStopNoteNamesTheDevice() {
        XCTAssertEqual(ChatSession.deviceName(inStopNote: "Stopped from Ada's iPhone"), "Ada's iPhone")
    }

    func testAnyOtherNoteNamesNoDevice() {
        XCTAssertNil(ChatSession.deviceName(inStopNote: "Model changed to Opus (from Sonnet) by you."))
        XCTAssertNil(ChatSession.deviceName(inStopNote: "Stopped"))
        XCTAssertNil(ChatSession.deviceName(inStopNote: "Stopped from "))
        XCTAssertNil(ChatSession.deviceName(inStopNote: ""))
    }
}

// The line above a focus's composer, as the pane wires it: it follows what the device model says about THIS
// focus (who can send here), and goes when they cannot.

final class ReplDeviceLineTests: XCTestCase {

    private var tag = ""
    private var repl: ReplView!
    private var window: NSWindow!

    override func setUp() {
        super.setUp()
        tag = "devline-\(UUID().uuidString)"
        let world = FV4StoreWorld(self)
        repl = ReplView(tag: tag, foldStore: world.store)
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 700, height: 500), styleMask: [.titled],
                          backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.animationBehavior = .none
        repl.frame = NSRect(x: 0, y: 0, width: 700, height: 500)
        window.contentView = repl
        repl.layoutSubtreeIfNeeded()
        modelFlushMain()
    }

    override func tearDown() {
        window.orderOut(nil)
        window.contentView = nil
        AppStore.shared.session(for: tag).detach()
        repl = nil
        window = nil
        super.tearDown()
    }

    func testTheLineAppearsWhenADeviceAttachesToThisFocusAndGoesWhenItLeaves() {
        let model = DeviceAdminModel(transport: nil)
        repl.bindDeviceLine(to: model)
        modelFlushMain()
        XCTAssertNil(repl.queuedView.deviceLineText)

        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: tag, devices: ["iPhone"])))
        modelFlushMain()
        XCTAssertEqual(repl.queuedView.deviceLineText, "iPhone can send here")
        XCTAssertGreaterThan(repl.queuedView.preferredHeight, 0)

        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: tag, devices: [])))
        modelFlushMain()
        XCTAssertNil(repl.queuedView.deviceLineText)
        XCTAssertEqual(repl.queuedView.preferredHeight, 0)
    }

    func testAnotherFocusesDeviceDoesNotShowHere() {
        let model = DeviceAdminModel(transport: nil)
        repl.bindDeviceLine(to: model)
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: "someone-else-1", devices: ["iPhone"])))
        modelFlushMain()
        XCTAssertNil(repl.queuedView.deviceLineText)
    }

    func testSwitchingDeviceMessagesOffForThisFocusTakesTheLineAway() {
        let model = DeviceAdminModel(transport: nil)
        repl.bindDeviceLine(to: model)
        model.handle(.focusDevicePresence(FocusDevicePresenceWire(tag: tag, devices: ["iPhone"])))
        modelFlushMain()
        XCTAssertNotNil(repl.queuedView.deviceLineText)

        model.handle(.focusDeviceGates(FocusDeviceGatesWire(closed: [tag])))
        modelFlushMain()
        XCTAssertNil(repl.queuedView.deviceLineText, "they cannot send here while it is switched off")
    }
}
