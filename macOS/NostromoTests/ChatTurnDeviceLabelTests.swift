import XCTest
import AppKit
import Combine

// A message a phone or iPad sent to a session reads as that device's, never as the operator's own (M5-5): a
// "from <device>" caption on the bubble, VoiceOver saying so, the transcript model carrying the device, and
// the scroll estimate leaving room for the caption. A typed message whose text happens to be "from iPhone"
// gets no caption: only the daemon's `sent_from` makes one.

final class ChatTurnDeviceLabelTests: XCTestCase {

    private let iphone = DeviceSentFrom(deviceName: "iPhone", deviceKind: "iphone")

    // MARK: The bubble

    func testADeviceMessageHasAFromDeviceCaption() {
        let bubble = UserBubbleView(text: "hello", sentFrom: iphone)
        XCTAssertEqual(bubble.captionText, "from iPhone")
        XCTAssertEqual(bubble.shownText, "hello")
    }

    func testVoiceOverReadsADeviceMessageAsFromTheDevice() {
        let bubble = UserBubbleView(text: "hello", sentFrom: iphone)
        XCTAssertEqual(bubble.accessibilityLabel(), "Message from iPhone: hello")
    }

    func testAMessageTypedHereHasNoCaptionAndNoDeviceLabel() {
        let bubble = UserBubbleView(text: "hello")
        XCTAssertNil(bubble.captionText)
        XCTAssertFalse(bubble.accessibilityLabel()?.hasPrefix("Message from") ?? false)
    }

    func testTypedTextThatSaysFromIPhoneIsNotADeviceMessage() {
        let bubble = UserBubbleView(text: "from iPhone")
        XCTAssertNil(bubble.captionText)
    }

    func testAnIPadAndASatelliteAreNamedByTheirOwnName() {
        XCTAssertEqual(UserBubbleView(text: "x", sentFrom: DeviceSentFrom(deviceName: "Ada's iPad", deviceKind: "ipad")).captionText,
                       "from Ada's iPad")
        XCTAssertEqual(UserBubbleView(text: "x", sentFrom: DeviceSentFrom(deviceName: "sendai", deviceKind: "satellite")).captionText,
                       "from sendai")
    }

    // MARK: The turn view

    private func chatTurn(_ text: String, sentFrom: DeviceSentFrom? = nil) -> ChatTurn {
        ChatTurn(userInput: text, timestamp: Date(timeIntervalSince1970: 1_800_000_000),
                 timestampRaw: "2026-12-02T12:00:00.0000Z", blocks: [], isComplete: true, daemonId: "t0", epoch: 0,
                 sentFrom: sentFrom)
    }

    func testTheTurnViewShowsTheCaptionOnlyForADeviceTurn() {
        let device = ChatTurnView(turn: chatTurn("hello", sentFrom: iphone), contentAvailable: true,
                                  interaction: TurnInteractionState())
        device.setIslandWidth(900)
        XCTAssertEqual(device.userBubbleCaption, "from iPhone")

        let typed = ChatTurnView(turn: chatTurn("from iPhone"), contentAvailable: true, interaction: TurnInteractionState())
        typed.setIslandWidth(900)
        XCTAssertNil(typed.userBubbleCaption)
    }

    // MARK: The scroll estimate

    func testADeviceTurnIsEstimatedExactlyOneCaptionTallerThanTheSameTurnWithout() {
        let plain = TurnHeightEstimator.estimate(chatTurn("hello"), width: 800)
        let device = TurnHeightEstimator.estimate(chatTurn("hello", sentFrom: iphone), width: 800)
        XCTAssertEqual(device - plain, UserBubbleView.captionHeight)
    }

    // MARK: The session's turn mapping

    private let tag = "test"
    private var daemon: FakeDaemon!
    private var client: NostromodClient!
    private var session: ChatSession!
    private var bag = Set<AnyCancellable>()

    override func tearDown() {
        bag = []
        session = nil
        client = nil
        daemon?.stop()
        daemon = nil
        super.tearDown()
    }

    private func connect() throws {
        daemon = FakeDaemon(scripts: [.init(features: [sessionQueueFeature, mergedTurnsFeature], end: .never, operatorNonce: nil)])
        try daemon.start()
        client = NostromodClient(socketPath: daemon.path)
        client.start()
        session = ChatSession(tag: tag, agentName: "cody", displayName: "Cody", workingDirectory: nil, client: client)
        let deadline = Date().addingTimeInterval(5)
        while Date() < deadline, !(client.connected.value && session.attachCount >= 1) {
            RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.02))
        }
        XCTAssertTrue(client.connected.value && session.attachCount >= 1, "the session never attached to the fake daemon")
    }

    private func deliver(_ msg: ServerMsg) {
        client.messages.send(msg)
        modelFlushMain()
    }

    private func daemonTurn(_ id: String, _ text: String, second: Int, sentFrom: DeviceSentFrom? = nil) -> DaemonTurn {
        DaemonTurn(id: id, userInput: text, timestamp: String(format: "2026-11-22T12:00:%02d.000000Z", second),
                   blocks: [], isComplete: false, sentFrom: sentFrom)
    }

    func testATurnTheDaemonSaysCameFromADeviceCarriesTheDevice() throws {
        try connect()
        deliver(.sessionTurnDelta(tag: tag, delta: .turnStarted(daemonTurn("t0", "run the tests", second: 1, sentFrom: iphone))))

        let turn = try XCTUnwrap(session.turns.first { $0.marker == nil })
        XCTAssertEqual(turn.sentFrom, iphone)
        XCTAssertEqual(turn.userInput, "run the tests")
    }

    func testATurnInTheAttachSnapshotKeepsItsDeviceToo() throws {
        try connect()
        deliver(.sessionTurns(tag: tag, turns: [daemonTurn("t0", "run the tests", second: 1, sentFrom: iphone)]))
        XCTAssertEqual(session.turns.first { $0.marker == nil }?.sentFrom, iphone)
    }

    func testATurnWithoutSentFromCarriesNoDeviceWhateverItsTextSays() throws {
        try connect()
        deliver(.sessionTurnDelta(tag: tag, delta: .turnStarted(daemonTurn("t0", "from iPhone", second: 1))))

        let turn = try XCTUnwrap(session.turns.first { $0.marker == nil })
        XCTAssertNil(turn.sentFrom)
    }

    // MARK: A device turn never takes over the Mac's own echo

    /// The operator types "yes" on an idle session while a phone's "yes" is written first (Perri's repro).
    /// The phone's turn must not adopt the Mac's echo (which would drop its label and leave the Mac's own
    /// turn as a second plain bubble).
    func testADeviceTurnNeverAdoptsTheMacsEcho() throws {
        for deviceFirst in [true, false] {
            try connect()
            defer { bag = []; session = nil; client = nil; daemon?.stop(); daemon = nil }
            session.send("yes")   // the Mac's own echo, not yet bound to a daemon turn
            XCTAssertEqual(session.turns.filter { $0.marker == nil }.count, 1, "the Mac's echo is shown")

            let device = daemonTurn("t-device", "yes", second: 1, sentFrom: iphone)
            let mac = daemonTurn("t-mac", "yes", second: 2)
            for t in (deviceFirst ? [device, mac] : [mac, device]) {
                deliver(.sessionTurnDelta(tag: tag, delta: .turnStarted(t)))
            }

            let turns = session.turns.filter { $0.marker == nil }
            XCTAssertEqual(turns.count, 2, "deviceFirst=\(deviceFirst): exactly two turns")
            XCTAssertEqual(turns.first { $0.daemonId == "t-device" }?.sentFrom, iphone,
                           "deviceFirst=\(deviceFirst): the device turn keeps its label")
            XCTAssertNil(turns.first { $0.daemonId == "t-mac" }?.sentFrom,
                         "deviceFirst=\(deviceFirst): the Mac's turn has none")
            XCTAssertEqual(turns.filter { $0.daemonId == nil }.count, 0, "no echo is left unbound")
        }
    }

    // MARK: Who stopped it, as the session learns it

    func testADeviceStopsTheSessionThenTheDroppedMessagesArriveWithTheDevicesName() throws {
        try connect()
        var returns: [SessionQueueDeviceReturn] = []
        session.queue.deviceStopReturned.sink { returns.append($0) }.store(in: &bag)

        deliver(.sessionTurnDelta(tag: tag, delta: .note(
            turnId: nil, block: .note(kind: "stopped_from_device", text: "Stopped from Ada's iPhone", ts: nil))))
        let frame: [String: Any] = ["type": "session_queue_returned", "tag": tag, "reason": "stopped_from_device",
                                    "entries": [["id": "q-1", "text": "held message"]]]
        let data = try JSONSerialization.data(withJSONObject: frame)
        deliver(.sessionQueueReturned(try JSONDecoder().decode(SessionQueueReturnedWire.self, from: data)))

        XCTAssertEqual(returns.count, 1)
        XCTAssertEqual(returns.first?.deviceName, "Ada's iPhone")
        XCTAssertEqual(returns.first?.entries.map(\.text), ["held message"])
    }

    // MARK: The name on the Stop toast is used once, and only soon after its note

    private func stopNote(_ text: String = "Stopped from Ada's iPhone") {
        deliver(.sessionTurnDelta(tag: tag, delta: .note(
            turnId: nil, block: .note(kind: "stopped_from_device", text: text, ts: nil))))
    }

    private func returnedFrame(reason: String = "stopped_from_device", _ texts: [String] = ["held message"]) throws {
        let frame: [String: Any] = ["type": "session_queue_returned", "tag": tag, "reason": reason,
                                    "entries": texts.enumerated().map { ["id": "q-\($0.offset)", "text": $0.element] }]
        let data = try JSONSerialization.data(withJSONObject: frame)
        deliver(.sessionQueueReturned(try JSONDecoder().decode(SessionQueueReturnedWire.self, from: data)))
    }

    private func collectDeviceReturns() -> Box<[SessionQueueDeviceReturn]> {
        let box = Box<[SessionQueueDeviceReturn]>([])
        session.queue.deviceStopReturned.sink { box.value.append($0) }.store(in: &bag)
        return box
    }

    private final class Box<T> {
        var value: T
        init(_ value: T) { self.value = value }
    }

    func testTheDevicesNameIsUsedOnceASecondReturnedFrameDoesNotBorrowIt() throws {
        try connect()
        let returns = collectDeviceReturns()

        stopNote()
        try returnedFrame(["first"])
        try returnedFrame(["second"])   // a Stop that found nothing running is also followed by one of these

        XCTAssertEqual(returns.value.count, 2)
        XCTAssertEqual(returns.value.first?.deviceName, "Ada's iPhone")
        XCTAssertNil(returns.value.last?.deviceName, "the name was used by the first frame and is gone")
    }

    func testAReturnedFrameWithNoNoteBeforeItNamesNoDevice() throws {
        try connect()
        let returns = collectDeviceReturns()

        try returnedFrame()

        XCTAssertEqual(returns.value.count, 1)
        XCTAssertNil(returns.value.first?.deviceName)
    }

    func testANoteThatIsOlderThanFiveSecondsIsNotUsedForALaterReturnedFrame() throws {
        try connect()
        var now = Date(timeIntervalSince1970: 1_800_000_000)
        session.deviceStopClock = { now }
        let returns = collectDeviceReturns()

        stopNote()
        now = now.addingTimeInterval(6)
        try returnedFrame()

        XCTAssertEqual(returns.value.count, 1)
        XCTAssertNil(returns.value.first?.deviceName, "6 seconds after its note, the name is stale")
    }

    func testAReturnedFrameWithinFiveSecondsOfTheNoteStillGetsTheName() throws {
        try connect()
        var now = Date(timeIntervalSince1970: 1_800_000_000)
        session.deviceStopClock = { now }
        let returns = collectDeviceReturns()

        stopNote()
        now = now.addingTimeInterval(4)
        try returnedFrame()

        XCTAssertEqual(returns.value.first?.deviceName, "Ada's iPhone")
    }

    func testAReturnedFrameForAnotherReasonIsNotADeviceStop() throws {
        try connect()
        let returns = collectDeviceReturns()

        stopNote()
        try returnedFrame(reason: "stopped")

        XCTAssertTrue(returns.value.isEmpty, "only a device's Stop makes a device return")
    }
}
