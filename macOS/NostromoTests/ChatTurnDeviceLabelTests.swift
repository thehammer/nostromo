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
}
