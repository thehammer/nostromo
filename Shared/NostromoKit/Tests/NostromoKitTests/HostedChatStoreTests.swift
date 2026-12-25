// NostromoKit — HostedChatStoreTests.swift
//
// The read-only view of one Claude conversation hosted on a personal satellite (read-only hosted
// chat, slice 2). The store is driven through a fake `DaemonTransport` that logs everything sent
// and publishes the frames a paired phone receives, with a manual clock and a manual scheduler
// for the 10 s deadline. What these guard:
//   * opening attaches once, naming the host; frames for another host, tag or the primary's own are
//     ignored; a snapshot replaces, deltas append in order and only after a snapshot;
//   * a `stays_on_host` refusal (or a host that answers `egress_metadata`, or a reason this client
//     does not know) clears the chat and its cache entry and is never asked again, link or no link;
//   * `busy` keeps what is shown; `resync` asks again at once, at most three times a rolling minute;
//   * a dropped link or a host leaving the roster keeps the turns, says why they are not current,
//     and re-attaches exactly once when it comes back; silence for 10 s says "did not answer",
//     never an endless spinner; "try again" is rate-limited;
//   * closing detaches once, but not while another view still wants the chat (iPad rebuild);
//   * the chat is bounded: 20 turns, 400 blocks a turn;
//   * through `DaemonStore`: one chat attached at a time, the roster and link are fed to it;
//   * and across ALL of it the phone sends only `session_attach` and `session_detach`, each naming
//     the host. A read-only chat never writes into the session.
//
// The store's sink hops to the main run loop, so each helper lets the main loop turn before the
// test reads the store.

import XCTest
import Combine
@testable import NostromoKit

// MARK: - Shared test doubles (also used by HostedChatCacheTests)

/// A transport that logs every message sent, as the JSON object it encodes to.
@MainActor
final class ChatFakeTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(false)
    let stateSubject = CurrentValueSubject<ConnectionState, Never>(.connecting)
    let frames = PassthroughSubject<HostedServerMsg, Never>()
    private(set) var sent: [[String: Any]] = []

    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }
    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> { stateSubject.eraseToAnyPublisher() }

    func start() {}
    func stop() {}
    func send(_ msg: some Encodable) {
        guard let data = try? JSONEncoder().encode(msg),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return }
        sent.append(object)
    }

    func clearSent() { sent = [] }
    var sentTypes: [String] { sent.compactMap { $0["type"] as? String } }
    func sends(_ type: String) -> [[String: Any]] { sent.filter { ($0["type"] as? String) == type } }
}

/// A clock the test moves by hand.
final class ChatTestClock {
    var date: Date
    init(_ date: Date = Date(timeIntervalSince1970: 1_800_000_000)) { self.date = date }   // a whole second
    func advance(_ seconds: TimeInterval) { date = date.addingTimeInterval(seconds) }
    var now: () -> Date { { [self] in self.date } }
}

/// The scheduler the store is given: nothing fires until the test says so.
final class ChatTestScheduler {
    private final class Item {
        let delay: TimeInterval
        let action: @MainActor () -> Void
        var cancelled = false
        var fired = false
        init(delay: TimeInterval, action: @escaping @MainActor () -> Void) { self.delay = delay; self.action = action }
    }
    private var items: [Item] = []

    func schedule(_ delay: TimeInterval, _ action: @escaping @MainActor () -> Void) -> AnyCancellable {
        let item = Item(delay: delay, action: action)
        items.append(item)
        return AnyCancellable { item.cancelled = true }
    }

    /// The delays of everything scheduled and neither cancelled nor fired.
    var pendingDelays: [TimeInterval] { items.filter { !$0.cancelled && !$0.fired }.map(\.delay) }

    @MainActor func fire() {
        for item in items where !item.cancelled && !item.fired {
            item.fired = true
            item.action()
        }
    }

    /// Fires only what was scheduled with exactly `delay` (the publish window), so the 10 s answer
    /// deadline and the 30 s stall expiry are not fired by accident.
    @MainActor func fire(delay: TimeInterval) {
        for item in items where !item.cancelled && !item.fired && item.delay == delay {
            item.fired = true
            item.action()
        }
    }
}

/// The wire frames of a hosted chat, as the primary sends them.
enum ChatFrames {
    private static func hostPart(_ host: String?) -> String { host.map { #","host":"\#($0)""# } ?? "" }

    static func text(_ text: String) -> String { #"{"kind":"text","text":"\#(text)"}"# }

    static func toolCall(id: String, name: String = "Bash", input: String) -> String {
        #"{"kind":"tool_call","tool_name":"\#(name)","input_summary":"\#(name)","input_full":"\#(input)","tool_use_id":"\#(id)"}"#
    }

    static func toolResult(id: String, content: String) -> String {
        #"{"kind":"tool_result","content":"\#(content)","is_error":false,"tool_use_id":"\#(id)"}"#
    }

    static func turn(_ id: String, input: String = "hi", blocks: [String] = [], complete: Bool = true) -> String {
        #"{"id":"\#(id)","user_input":"\#(input)","blocks":[\#(blocks.joined(separator: ","))],"is_complete":\#(complete)}"#
    }

    static func snapshot(host: String? = "studio", tag: String = "cody-1", turns: [String]) -> String {
        #"{"type":"session_turns","tag":"\#(tag)"\#(hostPart(host)),"turns":[\#(turns.joined(separator: ","))]}"#
    }

    private static func delta(host: String?, tag: String, _ body: String) -> String {
        #"{"type":"session_turn_delta","tag":"\#(tag)"\#(hostPart(host)),"delta":\#(body)}"#
    }

    static func turnStarted(host: String? = "studio", tag: String = "cody-1", turn: String) -> String {
        delta(host: host, tag: tag, #"{"delta":"turn_started","turn":\#(turn)}"#)
    }

    static func blockAppended(host: String? = "studio", tag: String = "cody-1", turnId: String, block: String) -> String {
        delta(host: host, tag: tag, #"{"delta":"block_appended","turn_id":"\#(turnId)","block":\#(block)}"#)
    }

    static func turnCompleted(host: String? = "studio", tag: String = "cody-1", turnId: String) -> String {
        delta(host: host, tag: tag,
              #"{"delta":"turn_completed","turn_id":"\#(turnId)","summary":{"duration_ms":1,"cost_usd":0.1,"is_error":false,"interrupted":false}}"#)
    }

    static func refused(host: String? = "studio", tag: String = "cody-1", reason: String) -> String {
        #"{"type":"session_attach_refused","tag":"\#(tag)"\#(hostPart(host)),"reason":"\#(reason)"}"#
    }

    static func hostUnavailable(host: String, reason: String) -> String {
        #"{"type":"host_unavailable","host":"\#(host)","reason":"\#(reason)"}"#
    }

    static func sessionState(host: String? = "studio", tag: String = "cody-1", state: String) -> String {
        #"{"type":"session_state","tag":"\#(tag)"\#(hostPart(host)),"state":"\#(state)"}"#
    }

    static func origin(host: String? = "studio", tag: String = "cody-1", turnId: String, command: String) -> String {
        #"{"type":"session_turn_origin","tag":"\#(tag)"\#(hostPart(host)),"turn_id":"\#(turnId)","origin":{"type":"local_command","command":"\#(command)","args":"","output":"ok","stream":"stdout"}}"#
    }

    static func hosts(_ names: [String]) -> String {
        let list = names.map { #"{"name":"\#($0)","egress":"personal"}"# }.joined(separator: ",")
        return #"{"type":"hosts","hosts":[\#(list)]}"#
    }
}

// MARK: - Tests

@MainActor
final class HostedChatStoreTests: XCTestCase {

    private struct Rig {
        let store: HostedChatStore
        let transport: ChatFakeTransport
        let scheduler: ChatTestScheduler
        let clock: ChatTestClock
    }

    private var transports: [ChatFakeTransport] = []
    private var directory: URL!
    private var defaults: UserDefaults!

    override func setUpWithError() throws {
        transports = []
        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("HostedChatStoreTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let suite = "HostedChatStoreTests-\(UUID().uuidString)"
        defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        let dir = directory!
        addTeardownBlock {
            try? FileManager.default.removeItem(at: dir)
            UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite)
        }
    }

    /// The read-only guarantee, checked on every transport every test used: whatever else happened,
    /// the chat sent only attaches and detaches, each naming a host.
    override func tearDownWithError() throws {
        for transport in transports {
            for message in transport.sent {
                let type = message["type"] as? String ?? "<none>"
                XCTAssertTrue(["session_attach", "session_detach"].contains(type), "sent \(type)")
                XCTAssertFalse((message["host"] as? String ?? "").isEmpty, "\(type) did not name the host")
            }
        }
        transports = []
    }

    // MARK: Helpers

    private func makeRig(host: String = "studio", tag: String = "cody-1", connected: Bool = true,
                         hostPresent: Bool = true, cache: HostedChatCache? = nil) -> Rig {
        let transport = ChatFakeTransport()
        transports.append(transport)
        let scheduler = ChatTestScheduler()
        let clock = ChatTestClock()
        let store = HostedChatStore(host: host, tag: tag, client: transport, cache: cache,
                                    connected: connected, hostPresent: hostPresent,
                                    now: clock.now,
                                    schedule: { delay, action in scheduler.schedule(delay, action) },
                                    layoutExecutor: .inline)
        return Rig(store: store, transport: transport, scheduler: scheduler, clock: clock)
    }

    private func makeCache(clock: ChatTestClock) -> HostedChatCache {
        HostedChatCache(url: directory.appendingPathComponent("chat-cache.json"), debounce: 60, now: clock.now)
    }

    private func pump() async {
        for _ in 0..<3 {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                RunLoop.main.perform { continuation.resume() }
            }
        }
    }

    /// Lets the main-actor hop `close()` waits for happen, then the run loop turn.
    private func hop() async {
        for _ in 0..<3 { await Task { @MainActor in }.value }
        await pump()
    }

    /// Delivers a frame, then lets the publish window close: deltas reach `turns` only when it does
    /// (`HostedChatRenderStormTests` holds the coalescing itself; these tests are about what the chat
    /// shows once it has caught up).
    private func deliver(_ json: String, _ rig: Rig) async {
        rig.transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await pump()
        rig.scheduler.fire(delay: HostedChatStore.publishInterval)
    }

    private func fixtureFrame(_ file: String) throws -> HostedServerMsg {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url.appendPathComponent("tests/fixtures/hosts/chat/\(file)")
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw CocoaError(.fileNoSuchFile)
        }
        return ServerMsg.decodeHosted(from: try Data(contentsOf: url))
    }

    private func attaches(_ rig: Rig) -> [[String: Any]] { rig.transport.sends("session_attach") }
    private func detaches(_ rig: Rig) -> [[String: Any]] { rig.transport.sends("session_detach") }

    private func texts(_ turn: DaemonTurn) -> [String] {
        turn.blocks.compactMap { block -> String? in
            if case let .text(text, _) = block { return text }
            return nil
        }
    }

    // MARK: - Opening

    func testOpeningSendsExactlyOneSessionAttachNamingTheHostAndTag() {
        let rig = makeRig()

        rig.store.open()

        XCTAssertEqual(rig.transport.sentTypes, ["session_attach"])
        XCTAssertEqual(attaches(rig).first?["host"] as? String, "studio")
        XCTAssertEqual(attaches(rig).first?["tag"] as? String, "cody-1")
        XCTAssertEqual(rig.store.phase, .loading)
        XCTAssertTrue(rig.store.turns.isEmpty)
    }

    func testTwoViewsOpeningTheSameChatAttachOnce() {
        let rig = makeRig()

        rig.store.open()
        rig.store.open()

        XCTAssertEqual(attaches(rig).count, 1)
    }

    func testNothingIsSentWhileTheLinkIsDownAndTheChatSaysSo() {
        let rig = makeRig(connected: false, hostPresent: true)

        rig.store.open()

        XCTAssertTrue(rig.transport.sent.isEmpty)
        XCTAssertEqual(rig.store.phase, .notCurrent(.noConnection))
    }

    func testNothingIsSentWhileTheHostIsNotInTheRosterAndTheChatSaysSo() {
        let rig = makeRig(connected: true, hostPresent: false)

        rig.store.open()

        XCTAssertTrue(rig.transport.sent.isEmpty)
        XCTAssertEqual(rig.store.phase, .notCurrent(.hostUnreachable))
    }

    // MARK: - Which frames count

    func testFramesForAnotherHostAnotherTagOrThePrimaryAreIgnored() async {
        // The very same tag can live on three Macs: this chat is sendai's cody-1 and nobody else's.
        let rig = makeRig(host: "sendai", tag: "cody-1")
        rig.store.open()
        let foreign = ChatFrames.turn("x1", blocks: [ChatFrames.text("not mine")])

        await deliver(ChatFrames.snapshot(host: "kobe", tag: "cody-1", turns: [foreign]), rig)
        await deliver(ChatFrames.snapshot(host: nil, tag: "cody-1", turns: [foreign]), rig)
        await deliver(ChatFrames.snapshot(host: "sendai", tag: "cody-2", turns: [foreign]), rig)
        XCTAssertTrue(rig.store.turns.isEmpty)
        XCTAssertEqual(rig.store.phase, .loading, "nothing that was not for this chat ends the wait")

        await deliver(ChatFrames.snapshot(host: "sendai", tag: "cody-1", turns: [ChatFrames.turn("s1")]), rig)
        XCTAssertEqual(rig.store.turns.map(\.id), ["s1"])

        await deliver(ChatFrames.turnStarted(host: "kobe", tag: "cody-1", turn: ChatFrames.turn("x2")), rig)
        await deliver(ChatFrames.turnStarted(host: nil, tag: "cody-1", turn: ChatFrames.turn("x3")), rig)
        await deliver(ChatFrames.turnStarted(host: "sendai", tag: "cody-2", turn: ChatFrames.turn("x4")), rig)
        await deliver(ChatFrames.blockAppended(host: "kobe", tag: "cody-1", turnId: "s1", block: ChatFrames.text("no")), rig)
        XCTAssertEqual(rig.store.turns.map(\.id), ["s1"])
        XCTAssertTrue(texts(rig.store.turns[0]).isEmpty)

        await deliver(ChatFrames.sessionState(host: "kobe", tag: "cody-1", state: "mid_turn"), rig)
        await deliver(ChatFrames.sessionState(host: nil, tag: "cody-1", state: "mid_turn"), rig)
        XCTAssertNil(rig.store.sessionState)
        await deliver(ChatFrames.sessionState(host: "sendai", tag: "cody-1", state: "mid_turn"), rig)
        XCTAssertEqual(rig.store.sessionState, .midTurn)
    }

    func testARefusalForAnotherHostOrTagDoesNotEndThisChat() async {
        let rig = makeRig(host: "sendai", tag: "cody-1")
        rig.store.open()
        await deliver(ChatFrames.snapshot(host: "sendai", tag: "cody-1", turns: [ChatFrames.turn("s1")]), rig)

        await deliver(ChatFrames.refused(host: "kobe", tag: "cody-1", reason: "stays_on_host"), rig)
        await deliver(ChatFrames.refused(host: nil, tag: "cody-1", reason: "stays_on_host"), rig)
        await deliver(ChatFrames.refused(host: "sendai", tag: "cody-2", reason: "stays_on_host"), rig)
        await deliver(ChatFrames.hostUnavailable(host: "kobe", reason: "egress_metadata"), rig)

        XCTAssertEqual(rig.store.phase, .live)
        XCTAssertEqual(rig.store.turns.map(\.id), ["s1"])
    }

    // MARK: - Snapshot and deltas

    func testASnapshotShowsTheTurnsAndTheChatIsLive() async {
        let rig = makeRig()
        rig.store.open()

        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1", blocks: [ChatFrames.text("hello")])]), rig)

        XCTAssertEqual(rig.store.phase, .live)
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"])
        XCTAssertEqual(texts(rig.store.turns[0]), ["hello"])
        XCTAssertEqual(rig.store.lastUpdated, rig.clock.date)
    }

    func testANewSnapshotReplacesTheTurnsRatherThanAddingToThem() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)

        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t2"), ChatFrames.turn("t3")]), rig)

        XCTAssertEqual(rig.store.turns.map(\.id), ["t2", "t3"])
    }

    func testDeltasAppendInTheOrderTheyArrive() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)

        await deliver(ChatFrames.turnStarted(turn: ChatFrames.turn("t2", input: "next", complete: false)), rig)
        await deliver(ChatFrames.blockAppended(turnId: "t2", block: ChatFrames.text("a")), rig)
        await deliver(ChatFrames.blockAppended(turnId: "t2", block: ChatFrames.text("b")), rig)
        await deliver(ChatFrames.blockAppended(turnId: "t2", block: ChatFrames.text("c")), rig)

        XCTAssertEqual(rig.store.turns.map(\.id), ["t1", "t2"])
        XCTAssertEqual(texts(rig.store.turns[1]), ["a", "b", "c"])
        XCTAssertFalse(rig.store.turns[1].isComplete)

        await deliver(ChatFrames.turnCompleted(turnId: "t2"), rig)
        XCTAssertTrue(rig.store.turns[1].isComplete)
        XCTAssertEqual(rig.store.lastUpdated, rig.clock.date)
    }

    func testATurnStartedTwiceIsShownOnce() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: []), rig)

        await deliver(ChatFrames.turnStarted(turn: ChatFrames.turn("t1", complete: false)), rig)
        await deliver(ChatFrames.turnStarted(turn: ChatFrames.turn("t1", complete: false)), rig)

        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"])
    }

    func testABlockForATurnTheChatDoesNotHaveChangesNothing() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)

        await deliver(ChatFrames.blockAppended(turnId: "nope", block: ChatFrames.text("lost")), rig)

        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"])
        XCTAssertTrue(texts(rig.store.turns[0]).isEmpty)
    }

    func testADeltaBeforeTheSnapshotIsIgnored() async {
        let rig = makeRig()
        rig.store.open()

        await deliver(ChatFrames.turnStarted(turn: ChatFrames.turn("early", complete: false)), rig)
        await deliver(ChatFrames.blockAppended(turnId: "early", block: ChatFrames.text("x")), rig)

        XCTAssertTrue(rig.store.turns.isEmpty, "a delta has nothing to apply to until the snapshot arrives")
        XCTAssertEqual(rig.store.phase, .loading)

        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)
        await deliver(ChatFrames.turnStarted(turn: ChatFrames.turn("t2", complete: false)), rig)
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1", "t2"])
    }

    func testAnOriginFrameChangesThatTurnInPlace() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1"), ChatFrames.turn("t2")]), rig)

        await deliver(ChatFrames.origin(turnId: "t2", command: "/compact"), rig)

        XCTAssertEqual(rig.store.turns.map(\.id), ["t1", "t2"])
        XCTAssertNil(rig.store.turns[0].origin)
        guard case let .localCommand(command, _, _, _, _, _)? = rig.store.turns[1].origin else {
            return XCTFail("expected a local command origin, got \(String(describing: rig.store.turns[1].origin))")
        }
        XCTAssertEqual(command, "/compact")
    }

    func testTheSessionStateIsKeptForTheStatusLine() async {
        let rig = makeRig()
        rig.store.open()

        await deliver(ChatFrames.sessionState(state: "awaiting_permission"), rig)

        XCTAssertEqual(rig.store.sessionState, .awaitingPermission)
    }

    // MARK: - Refusals: stays on the host

    private func assertStaysOnHost(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(rig.store.phase, .staysOnHost(nil), file: file, line: line)
        XCTAssertTrue(rig.store.turns.isEmpty, file: file, line: line)
        XCTAssertNil(rig.store.lastUpdated, file: file, line: line)
    }

    /// Nothing re-attaches, whatever the link and roster do, however often the view asks.
    private func assertNeverAsksAgain(_ rig: Rig, attachesBefore: Int,
                                      file: StaticString = #filePath, line: UInt = #line) async {
        rig.store.update(connected: false, hostPresent: true)
        rig.store.update(connected: true, hostPresent: false)
        rig.store.update(connected: true, hostPresent: true)
        rig.clock.advance(60)
        rig.store.retry()
        rig.clock.advance(60)
        rig.store.retry()
        await pump()
        XCTAssertEqual(attaches(rig).count, attachesBefore, "no further session_attach", file: file, line: line)
        XCTAssertEqual(rig.store.phase, .staysOnHost(nil), file: file, line: line)
        XCTAssertTrue(rig.scheduler.pendingDelays.isEmpty, "no deadline is armed", file: file, line: line)
    }

    func testAStaysOnHostRefusalClearsTheChatAndItsCacheEntryAndNeverAsksAgain() async {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        let rig = makeRig(cache: cache)
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1", blocks: [ChatFrames.text("hello")])]), rig)
        cache.flush()
        XCTAssertNotNil(cache.load(host: "studio", tag: "cody-1"), "sanity: the chat was cached")
        let before = attaches(rig).count

        await deliver(ChatFrames.refused(reason: "stays_on_host"), rig)

        assertStaysOnHost(rig)
        XCTAssertNil(cache.load(host: "studio", tag: "cody-1"), "the cache entry is removed")
        await assertNeverAsksAgain(rig, attachesBefore: before)
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t9")]), rig)
        XCTAssertTrue(rig.store.turns.isEmpty, "a late snapshot is not shown either")
    }

    func testAStaysOnHostRefusalCarriesWhyTheMacKeepsIt() async {
        let rig = makeRig()
        rig.store.open()

        let json = #"{"type":"session_attach_refused","tag":"cody-1","host":"studio","reason":"stays_on_host","kept":{"reason":"kept_by_you","shareable":true}}"#
        await deliver(json, rig)

        XCTAssertEqual(rig.store.phase, .staysOnHost(AttachKept(reason: .keptByYou, shareable: true)))
    }

    func testAStaysOnHostRefusalFromAnOlderHostCarriesNoKept() async {
        let rig = makeRig()
        rig.store.open()

        await deliver(ChatFrames.refused(reason: "stays_on_host"), rig)

        XCTAssertEqual(rig.store.phase, .staysOnHost(nil))
    }

    func testAStaysOnHostRefusalWhileStillLoadingEndsTheWaitAtOnce() async {
        let rig = makeRig()
        rig.store.open()

        await deliver(ChatFrames.refused(reason: "stays_on_host"), rig)

        assertStaysOnHost(rig)
        await assertNeverAsksAgain(rig, attachesBefore: 1)
    }

    func testAnEgressMetadataHostUnavailableIsTheSameAsStaysOnHost() async throws {
        let rig = makeRig(host: "kobe", tag: "f-48a0007a")
        rig.store.open()

        rig.transport.frames.send(try fixtureFrame("host_unavailable.egress_metadata.json"))
        await pump()

        assertStaysOnHost(rig)
        await assertNeverAsksAgain(rig, attachesBefore: 1)
    }

    func testEgressMetadataClearsAChatThatWasShowingTurnsAndItsCacheEntry() async {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        let rig = makeRig(host: "kobe", tag: "f-48a0007a", cache: cache)
        rig.store.open()
        await deliver(ChatFrames.snapshot(host: "kobe", tag: "f-48a0007a", turns: [ChatFrames.turn("t1")]), rig)
        cache.flush()
        XCTAssertNotNil(cache.load(host: "kobe", tag: "f-48a0007a"))

        await deliver(ChatFrames.hostUnavailable(host: "kobe", reason: "egress_metadata"), rig)

        assertStaysOnHost(rig)
        XCTAssertNil(cache.load(host: "kobe", tag: "f-48a0007a"))
    }

    func testARefusalReasonThisPhoneDoesNotKnowIsTreatedAsStaysOnHost() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)

        await deliver(ChatFrames.refused(reason: "future_thing"), rig)

        assertStaysOnHost(rig)
        await assertNeverAsksAgain(rig, attachesBefore: 1)
    }

    func testTheRealStaysOnHostFixtureEndsTheChat() async throws {
        let rig = makeRig()
        rig.store.open()

        rig.transport.frames.send(try fixtureFrame("session_attach_refused.stays_on_host.json"))
        await pump()

        assertStaysOnHost(rig)
    }

    // MARK: - Refusals: busy and resync

    func testBusyKeepsWhatWasShownAndSaysTheHostIsBusy() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)
        let updatedAt = rig.store.lastUpdated
        rig.clock.advance(30)

        await deliver(ChatFrames.refused(reason: "busy"), rig)

        XCTAssertEqual(rig.store.phase, .notCurrent(.busy))
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"])
        XCTAssertEqual(rig.store.lastUpdated, updatedAt)
        XCTAssertEqual(attaches(rig).count, 1, "busy does not retry by itself")
    }

    func testTryAgainAfterBusyAttachesAgain() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.refused(reason: "busy"), rig)

        rig.store.retry()

        XCTAssertEqual(attaches(rig).count, 2)
        XCTAssertEqual(rig.store.phase, .loading)
    }

    func testAHostUnavailableForThisHostIsShownAsNotCurrent() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)

        await deliver(ChatFrames.hostUnavailable(host: "studio", reason: "not_connected"), rig)
        XCTAssertEqual(rig.store.phase, .notCurrent(.hostUnreachable))
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"])

        rig.store.retry()
        await deliver(ChatFrames.hostUnavailable(host: "studio", reason: "busy"), rig)
        XCTAssertEqual(rig.store.phase, .notCurrent(.busy))
    }

    func testResyncAttachesAgainAtOnce() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)

        await deliver(ChatFrames.refused(reason: "resync"), rig)

        XCTAssertEqual(attaches(rig).count, 2)
        XCTAssertEqual(rig.store.phase, .loading)

        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1"), ChatFrames.turn("t2")]), rig)
        XCTAssertEqual(rig.store.phase, .live)
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1", "t2"])
    }

    func testResyncAsksAtMostThreeTimesInAMinuteThenSaysNoAnswer() async {
        let rig = makeRig()
        rig.store.open()
        XCTAssertEqual(attaches(rig).count, 1)

        for asked in 1...3 {
            await deliver(ChatFrames.refused(reason: "resync"), rig)
            XCTAssertEqual(attaches(rig).count, 1 + asked, "resync \(asked) is answered")
            XCTAssertEqual(rig.store.phase, .loading)
            rig.clock.advance(10)
        }

        await deliver(ChatFrames.refused(reason: "resync"), rig)
        XCTAssertEqual(attaches(rig).count, 4, "a fourth resync inside the minute is not answered")
        XCTAssertEqual(rig.store.phase, .notCurrent(.noAnswer))

        rig.clock.advance(61)
        await deliver(ChatFrames.refused(reason: "resync"), rig)
        XCTAssertEqual(attaches(rig).count, 5, "the minute is rolling: a later resync is answered again")
        XCTAssertEqual(rig.store.phase, .loading)
    }

    func testTheRealResyncAndBusyFixturesDriveTheStore() async throws {
        let rig = makeRig()
        rig.store.open()

        rig.transport.frames.send(try fixtureFrame("session_attach_refused.resync.json"))
        await pump()
        XCTAssertEqual(attaches(rig).count, 2)

        rig.transport.frames.send(try fixtureFrame("session_attach_refused.busy.json"))
        await pump()
        XCTAssertEqual(rig.store.phase, .notCurrent(.busy))
    }

    // MARK: - Link and roster

    func testADroppedLinkKeepsTheTurnsAndSaysNoConnectionThenReattachesOnceOnReturn() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)
        let updatedAt = rig.clock.date
        rig.clock.advance(120)

        rig.store.update(connected: false, hostPresent: true)

        XCTAssertEqual(rig.store.phase, .notCurrent(.noConnection))
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"])
        XCTAssertEqual(rig.store.lastUpdated, updatedAt, "last updated is when the chat last changed, not now")
        XCTAssertEqual(attaches(rig).count, 1)

        rig.store.update(connected: true, hostPresent: true)
        XCTAssertEqual(attaches(rig).count, 2, "exactly one re-attach when the link returns")
        XCTAssertEqual(rig.store.phase, .loading)

        rig.store.update(connected: true, hostPresent: true)
        XCTAssertEqual(attaches(rig).count, 2, "a state that did not change asks nothing")
    }

    func testAHostLeavingTheRosterSaysHostUnreachableAndItsReturnReattachesOnce() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)

        rig.store.update(connected: true, hostPresent: false)
        XCTAssertEqual(rig.store.phase, .notCurrent(.hostUnreachable))
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"])
        XCTAssertEqual(attaches(rig).count, 1)

        rig.store.update(connected: true, hostPresent: true)
        XCTAssertEqual(attaches(rig).count, 2)
        XCTAssertEqual(rig.store.phase, .loading)
        rig.store.update(connected: true, hostPresent: true)
        XCTAssertEqual(attaches(rig).count, 2)
    }

    func testWhenTheLinkAndTheHostAreBothGoneTheLinkIsWhatIsReportedAndOnlyBothBackReattaches() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)

        rig.store.update(connected: false, hostPresent: false)
        XCTAssertEqual(rig.store.phase, .notCurrent(.noConnection))

        rig.store.update(connected: true, hostPresent: false)
        XCTAssertEqual(rig.store.phase, .notCurrent(.hostUnreachable))
        XCTAssertEqual(attaches(rig).count, 1)

        rig.store.update(connected: true, hostPresent: true)
        XCTAssertEqual(attaches(rig).count, 2)
    }

    func testOpeningWhileOfflineShowsTheCachedChatAndAttachesWhenTheLinkComes() async {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        cache.store(host: "studio", tag: "cody-1", turns: [decoded(ChatFrames.turn("t1"))])
        cache.flush()
        let rig = makeRig(connected: false, cache: cache)

        rig.store.open()

        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"])
        XCTAssertEqual(rig.store.phase, .notCurrent(.noConnection))
        XCTAssertEqual(rig.store.lastUpdated, clock.date)
        XCTAssertTrue(rig.transport.sent.isEmpty)

        rig.store.update(connected: true, hostPresent: true)
        XCTAssertEqual(attaches(rig).count, 1)
    }

    func testAChatWithACachedCopyShowsItAtOnceWhileItAsksForTheLiveOne() async {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        cache.store(host: "studio", tag: "cody-1", turns: [decoded(ChatFrames.turn("old", blocks: [ChatFrames.text("before")]))])
        cache.flush()
        clock.advance(600)
        let rig = makeRig(cache: cache)

        rig.store.open()

        XCTAssertEqual(rig.store.turns.map(\.id), ["old"], "shown before any frame arrives")
        XCTAssertEqual(rig.store.phase, .loading)
        XCTAssertEqual(rig.store.lastUpdated, Date(timeIntervalSince1970: 1_800_000_000))
        XCTAssertEqual(attaches(rig).count, 1)

        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("new")]), rig)
        XCTAssertEqual(rig.store.turns.map(\.id), ["new"])
        XCTAssertEqual(rig.store.phase, .live)
    }

    private func decoded(_ turnJSON: String) -> DaemonTurn {
        // swiftlint:disable:next force_try
        try! JSONDecoder().decode(DaemonTurn.self, from: Data(turnJSON.utf8))
    }

    // MARK: - Silence

    func testTenSecondsWithoutASnapshotSaysTheHostDidNotAnswerAndNeverStaysLoading() async {
        let rig = makeRig()
        rig.store.open()
        XCTAssertEqual(rig.scheduler.pendingDelays, [10])
        XCTAssertEqual(rig.store.phase, .loading)

        rig.scheduler.fire()

        XCTAssertEqual(rig.store.phase, .notCurrent(.noAnswer))
    }

    func testTheSilenceDeadlineKeepsWhatWasCachedOnScreen() async {
        let clock = ChatTestClock()
        let cache = makeCache(clock: clock)
        cache.store(host: "studio", tag: "cody-1", turns: [decoded(ChatFrames.turn("old"))])
        cache.flush()
        let rig = makeRig(cache: cache)
        rig.store.open()

        rig.scheduler.fire()

        XCTAssertEqual(rig.store.phase, .notCurrent(.noAnswer))
        XCTAssertEqual(rig.store.turns.map(\.id), ["old"])
    }

    func testASnapshotBeforeTheDeadlineCancelsIt() async {
        let rig = makeRig()
        rig.store.open()

        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)
        XCTAssertTrue(rig.scheduler.pendingDelays.isEmpty)
        rig.scheduler.fire()

        XCTAssertEqual(rig.store.phase, .live)
    }

    func testEveryAttachArmsItsOwnDeadline() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)

        rig.store.update(connected: false, hostPresent: true)
        XCTAssertTrue(rig.scheduler.pendingDelays.isEmpty, "nothing was asked, so nothing is waited for")
        rig.store.update(connected: true, hostPresent: true)
        XCTAssertEqual(rig.scheduler.pendingDelays, [10])

        rig.scheduler.fire()
        XCTAssertEqual(rig.store.phase, .notCurrent(.noAnswer))
        XCTAssertEqual(rig.store.turns.map(\.id), ["t1"])
    }

    func testTryAgainAfterNoAnswerAsksAgainAndWaitsAgain() async {
        let rig = makeRig()
        rig.store.open()
        rig.scheduler.fire()
        XCTAssertEqual(rig.store.phase, .notCurrent(.noAnswer))

        rig.store.retry()

        XCTAssertEqual(attaches(rig).count, 2)
        XCTAssertEqual(rig.store.phase, .loading)
        XCTAssertEqual(rig.scheduler.pendingDelays, [10])
    }

    // MARK: - Try again is rate-limited

    func testTryAgainIsLimitedToOneAskPerTwoSeconds() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.refused(reason: "busy"), rig)

        rig.store.retry()
        XCTAssertEqual(attaches(rig).count, 2)

        rig.store.retry()
        rig.store.retry()
        XCTAssertEqual(attaches(rig).count, 2, "taps in the same instant ask once")

        rig.clock.advance(1.5)
        rig.store.retry()
        XCTAssertEqual(attaches(rig).count, 2, "still inside the two seconds")

        rig.clock.advance(1.0)
        rig.store.retry()
        XCTAssertEqual(attaches(rig).count, 3)
    }

    func testTryAgainWithTheLinkDownAsksNothing() async {
        let rig = makeRig()
        rig.store.open()
        rig.store.update(connected: false, hostPresent: true)

        rig.store.retry()

        XCTAssertEqual(attaches(rig).count, 1)
        XCTAssertEqual(rig.store.phase, .notCurrent(.noConnection))
    }

    // MARK: - Closing

    func testClosingDetachesOnceNamingTheHost() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)

        rig.store.close()
        await hop()

        XCTAssertEqual(rig.transport.sentTypes, ["session_attach", "session_detach"])
        XCTAssertEqual(detaches(rig).first?["host"] as? String, "studio")
        XCTAssertEqual(detaches(rig).first?["tag"] as? String, "cody-1")

        rig.store.close()
        await hop()
        XCTAssertEqual(detaches(rig).count, 1, "closing again detaches nothing more")
    }

    func testAClosedChatHearsNothingMore() async {
        let rig = makeRig()
        rig.store.open()
        rig.store.close()
        await hop()

        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("late")]), rig)

        XCTAssertTrue(rig.store.turns.isEmpty)
    }

    func testOpeningAgainAfterClosingAttachesAgain() async {
        let rig = makeRig()
        rig.store.open()
        rig.store.close()
        await hop()

        rig.store.open()

        XCTAssertEqual(rig.transport.sentTypes, ["session_attach", "session_detach", "session_attach"])
    }

    func testTheChatStaysAttachedUntilTheLastViewCloses() async {
        let rig = makeRig()
        rig.store.open()
        rig.store.open()

        rig.store.close()
        await hop()
        XCTAssertTrue(detaches(rig).isEmpty, "one view is still looking")

        rig.store.close()
        await hop()
        XCTAssertEqual(detaches(rig).count, 1)
    }

    func testAViewRebuildThatClosesThenOpensAgainNeitherDetachesNorReattaches() async {
        let rig = makeRig()
        rig.store.open()

        rig.store.close()
        rig.store.open()
        await hop()

        XCTAssertEqual(rig.transport.sentTypes, ["session_attach"])
        XCTAssertEqual(rig.store.phase, .loading)
    }

    // MARK: - Bounds

    func testTurnsAreCappedAtTwentyTheOldestGoFirst() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: (0..<20).map { ChatFrames.turn("t\($0)") }), rig)
        XCTAssertEqual(rig.store.turns.count, 20)

        for n in 20..<23 {
            await deliver(ChatFrames.turnStarted(turn: ChatFrames.turn("t\(n)", complete: false)), rig)
        }

        XCTAssertEqual(rig.store.turns.count, 20)
        XCTAssertEqual(rig.store.turns.first?.id, "t3")
        XCTAssertEqual(rig.store.turns.last?.id, "t22")
    }

    func testBlocksPerTurnAreCappedAtFourHundredTheOldestGoFirst() async {
        let rig = makeRig()
        rig.store.open()
        let blocks = (0..<399).map { ChatFrames.text("b\($0)") }
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1", blocks: blocks, complete: false)]), rig)

        for n in 399..<402 {
            await deliver(ChatFrames.blockAppended(turnId: "t1", block: ChatFrames.text("b\(n)")), rig)
        }

        let kept = texts(rig.store.turns[0])
        XCTAssertEqual(kept.count, 400)
        XCTAssertEqual(kept.first, "b2")
        XCTAssertEqual(kept.last, "b401")
    }

    // MARK: - Retirement

    func testARetiredStoreShowsNothingAndOpenAndRetryDoNothing() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]), rig)
        XCTAssertEqual(rig.store.turns.count, 1)
        rig.transport.clearSent()

        rig.store.retire()
        XCTAssertTrue(rig.store.turns.isEmpty)
        XCTAssertNil(rig.store.lastUpdated)
        XCTAssertNil(rig.store.sessionState)
        XCTAssertEqual(detaches(rig).count, 1)

        rig.store.open()
        rig.store.retry()
        await deliver(ChatFrames.snapshot(turns: [ChatFrames.turn("late")]), rig)

        XCTAssertTrue(attaches(rig).isEmpty, "a retired store never attaches again")
        XCTAssertTrue(rig.store.turns.isEmpty)
    }

    func testAReplacedChatIsRetiredSoAViewHoldingItCannotAttachOrWriteTheCache() async {
        let cache = makeCache(clock: ChatTestClock())
        let (store, transport) = await makeDaemonStore(chatCache: cache)
        let first = store.hostedChatStore(host: "studio", tag: "cody-1")
        first.open()
        _ = store.hostedChatStore(host: "kobe", tag: "f-48a0007a")
        await hop()
        transport.clearSent()

        first.open()
        await pump()

        XCTAssertTrue(transport.sends("session_attach").isEmpty)
        XCTAssertTrue(first.turns.isEmpty)
    }

    func testAWipeRetiresTheChatToo() async {
        let (store, transport) = await makeDaemonStore()
        let chat = store.hostedChatStore(host: "studio", tag: "cody-1")
        chat.open()
        store.wipeAll()
        transport.clearSent()

        chat.open()
        await pump()

        XCTAssertTrue(transport.sends("session_attach").isEmpty)
        XCTAssertTrue(chat.turns.isEmpty)
    }

    /// Guards the endless spinner: dropping `isRetired`, or leaving a retired store's `.loading`
    /// phase in place, lets a view that kept a retired store spin with no turns and no deadline.
    func testARetiredStoreSaysSoAndIsNeverLeftLoading() async {
        let rig = makeRig()
        rig.store.open()
        XCTAssertEqual(rig.store.phase, .loading)
        XCTAssertFalse(rig.store.isRetired)

        rig.store.retire()

        XCTAssertTrue(rig.store.isRetired)
        XCTAssertNotEqual(rig.store.phase, .loading, "a retired store has no deadline: it must not claim to be loading")
        XCTAssertNotEqual(rig.store.phase, .live)
    }

    /// Guards the view's loop: removing the wait, or retire not signalling it, never re-resolves.
    func testWaitingForRetirementReturnsWhenTheStoreIsRetired() async {
        let rig = makeRig()
        let waited = expectation(description: "returned")
        Task { @MainActor in
            await rig.store.waitUntilRetired()
            waited.fulfill()
        }
        await pump()
        rig.store.retire()
        await fulfillment(of: [waited], timeout: 2)
    }

    /// The view's recovery after a wipe underneath it: ask `DaemonStore` again, open the result.
    /// Guards "asked but never opened" (a fresh store left at `.loading` with no attach and no deadline).
    func testAfterAWipeTheNextStoreForTheSameChatOpensAndAttaches() async {
        let (store, transport) = await makeDaemonStore()
        let first = store.hostedChatStore(host: "studio", tag: "cody-1")
        first.open()
        store.wipeAll()
        await first.waitUntilRetired()
        // a wipe forgets the roster and ignores frames until the link comes back; then the primary
        // lists the hosts again
        transport.connectedSubject.send(false)
        await pump()
        transport.connectedSubject.send(true)
        await pump()
        transport.frames.send(ServerMsg.decodeHosted(from: Data(ChatFrames.hosts(["studio", "kobe"]).utf8)))
        await pump()
        transport.clearSent()

        let next = store.hostedChatStore(host: "studio", tag: "cody-1")
        XCTAssertFalse(next === first)
        XCTAssertFalse(next.isRetired)
        next.open()

        XCTAssertEqual(transport.sends("session_attach").count, 1)
        XCTAssertEqual(next.phase, .loading)
    }

    func testAChatReplacedByAnotherWindowIsRetiredAndAskingAgainGivesAnOpenableStore() async {
        let (store, transport) = await makeDaemonStore()
        let first = store.hostedChatStore(host: "studio", tag: "cody-1")
        first.open()
        _ = store.hostedChatStore(host: "kobe", tag: "f-48a0007a")
        XCTAssertTrue(first.isRetired)
        transport.clearSent()

        let again = store.hostedChatStore(host: "studio", tag: "cody-1")
        again.open()

        XCTAssertFalse(again.isRetired)
        XCTAssertEqual(transport.sends("session_attach").count, 1)
    }

    // MARK: - Through DaemonStore

    private func makeDaemonStore(hosts: [String] = ["studio", "kobe"], chatCache: HostedChatCache? = nil) async
        -> (store: DaemonStore, transport: ChatFakeTransport) {
        let transport = ChatFakeTransport()
        let store = DaemonStore(client: transport, cache: nil, chatCache: chatCache, scopeDefaults: defaults)
        await pump()
        transport.connectedSubject.send(true)
        await pump()
        transport.frames.send(ServerMsg.decodeHosted(from: Data(ChatFrames.hosts(hosts).utf8)))
        await pump()
        transport.clearSent()
        return (store, transport)
    }

    /// What the chat itself may send. (`DaemonStore` sends its own `session_list` and `focus_list` on
    /// connecting; those are not the chat's and are cleared before each test acts.)
    private func assertOnlyReads(_ transport: ChatFakeTransport, file: StaticString = #filePath, line: UInt = #line) {
        for message in transport.sent {
            let type = message["type"] as? String ?? "<none>"
            if ["session_list", "focus_list"].contains(type) { continue }
            XCTAssertTrue(["session_attach", "session_detach"].contains(type), "sent \(type)", file: file, line: line)
            XCTAssertFalse((message["host"] as? String ?? "").isEmpty, file: file, line: line)
        }
    }

    func testAskingForAnotherChatDetachesTheFirstAndTheSameChatIsTheSameStore() async {
        let (store, transport) = await makeDaemonStore()
        let first = store.hostedChatStore(host: "studio", tag: "cody-1")
        first.open()
        XCTAssertEqual(transport.sends("session_attach").count, 1)

        XCTAssertTrue(store.hostedChatStore(host: "studio", tag: "cody-1") === first)
        XCTAssertEqual(transport.sends("session_attach").count, 1)
        XCTAssertTrue(transport.sends("session_detach").isEmpty)

        let second = store.hostedChatStore(host: "kobe", tag: "f-48a0007a")
        await hop()

        XCTAssertFalse(second === first)
        XCTAssertEqual(transport.sends("session_detach").count, 1, "the first chat was closed")
        XCTAssertEqual(transport.sends("session_detach").first?["host"] as? String, "studio")
        XCTAssertEqual(transport.sends("session_detach").first?["tag"] as? String, "cody-1")

        second.open()
        XCTAssertEqual(transport.sends("session_attach").count, 2)
        XCTAssertEqual(transport.sends("session_attach").last?["host"] as? String, "kobe")

        transport.frames.send(ServerMsg.decodeHosted(
            from: Data(ChatFrames.snapshot(host: "studio", turns: [ChatFrames.turn("t1")]).utf8)))
        await pump()
        XCTAssertTrue(first.turns.isEmpty, "the replaced chat hears nothing more")
        assertOnlyReads(transport)
    }

    func testTheRosterAndTheLinkAreFedToTheChat() async {
        let (store, transport) = await makeDaemonStore()
        let chat = store.hostedChatStore(host: "studio", tag: "cody-1")
        chat.open()
        transport.frames.send(ServerMsg.decodeHosted(
            from: Data(ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]).utf8)))
        await pump()
        XCTAssertEqual(chat.phase, .live)

        transport.frames.send(ServerMsg.decodeHosted(from: Data(ChatFrames.hosts(["kobe"]).utf8)))
        await pump()
        XCTAssertEqual(chat.phase, .notCurrent(.hostUnreachable))
        XCTAssertEqual(chat.turns.map(\.id), ["t1"])

        transport.frames.send(ServerMsg.decodeHosted(from: Data(ChatFrames.hosts(["kobe", "studio"]).utf8)))
        await pump()
        XCTAssertEqual(transport.sends("session_attach").count, 2, "exactly one re-attach when the host returns")
        XCTAssertEqual(chat.phase, .loading)

        transport.connectedSubject.send(false)
        await pump()
        XCTAssertEqual(chat.phase, .notCurrent(.noConnection))
        XCTAssertEqual(chat.turns.map(\.id), ["t1"])

        // A drop without a cache clears the roster; the primary lists its satellites again on
        // reconnect, and only then is the host present (and the chat re-attached).
        transport.connectedSubject.send(true)
        await pump()
        XCTAssertEqual(transport.sends("session_attach").count, 2, "no attach while the host is not listed")
        transport.frames.send(ServerMsg.decodeHosted(from: Data(ChatFrames.hosts(["kobe", "studio"]).utf8)))
        await pump()
        XCTAssertEqual(transport.sends("session_attach").count, 3, "exactly one re-attach when the link returns")
        XCTAssertEqual(chat.phase, .loading)
        assertOnlyReads(transport)
    }

    func testAChatForAHostNotInTheRosterWaitsWithoutAskingUntilItIsListed() async {
        let (store, transport) = await makeDaemonStore(hosts: ["kobe"])
        let chat = store.hostedChatStore(host: "studio", tag: "cody-1")

        chat.open()
        await pump()

        XCTAssertEqual(chat.phase, .notCurrent(.hostUnreachable))
        XCTAssertTrue(transport.sends("session_attach").isEmpty)

        transport.frames.send(ServerMsg.decodeHosted(from: Data(ChatFrames.hosts(["kobe", "studio"]).utf8)))
        await pump()
        XCTAssertEqual(transport.sends("session_attach").count, 1)
        XCTAssertEqual(chat.phase, .loading)
    }

    // MARK: - Act tier: questions, stalls and the device gate (slice 4, K4-7)
    //
    // The same read-only store learns where the focus's questions and approval stalls stand and whether
    // it takes device messages. It still sends only `session_attach` and `session_detach` (the
    // `tearDownWithError` check above covers every rig these tests make).

    /// One of the Rust daemon's own frames about the Act tier.
    private func actFrame(_ file: String) throws -> HostedServerMsg {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url.appendPathComponent("tests/fixtures/hosts/act/\(file)")
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw CocoaError(.fileNoSuchFile)
        }
        return ServerMsg.decodeHosted(from: try Data(contentsOf: url))
    }

    private func deliver(_ frame: HostedServerMsg, _ rig: Rig) async {
        rig.transport.frames.send(frame)
        await pump()
        rig.scheduler.fire(delay: HostedChatStore.publishInterval)
    }

    private func stallFrame(host: String? = "studio", tag: String = "cody-1", id: String,
                            state: StallState) -> HostedServerMsg {
        HostedServerMsg(host: host, msg: .sessionApprovalStall(
            SessionApprovalStallWire(tag: tag, host: host, stallId: id, tool: "Bash", target: "git", state: state)))
    }

    private func questionFrame(host: String? = "studio", tag: String = "cody-1",
                               state: QuestionState) -> HostedServerMsg {
        HostedServerMsg(host: host, msg: .sessionQuestionState(
            SessionQuestionStateWire(tag: tag, host: host,
                                     key: QuestionKey(toolUseId: "toolu_01AskDb", turnId: "t7", blockIndex: 1),
                                     state: state)))
    }

    private let askDb = QuestionKey(toolUseId: "toolu_01AskDb", turnId: "t7", blockIndex: 1)

    func testAQuestionIsOpenAndAnswerableThenAnsweredByTheDeviceThatAnsweredIt() async throws {
        let rig = makeRig()
        rig.store.open()
        XCTAssertTrue(rig.store.questionStates.isEmpty)

        await deliver(try actFrame("session_question_state.open.json"), rig)
        XCTAssertEqual(rig.store.questionStates[askDb], .open(answerable: true))

        await deliver(try actFrame("session_question_state.answered.json"), rig)
        XCTAssertEqual(rig.store.questionStates[askDb], .answered(by: "Ada's iPhone", choice: "SQLite"))
        XCTAssertEqual(rig.store.questionStates.count, 1)
        XCTAssertEqual(rig.transport.sentTypes, ["session_attach"], "it only reads")
    }

    func testAQuestionThatIsClosedOrNotAnswerableIsSaidSo() async {
        let rig = makeRig()
        rig.store.open()

        await deliver(questionFrame(state: .open(answerable: false)), rig)
        XCTAssertEqual(rig.store.questionStates[askDb], .open(answerable: false))

        await deliver(questionFrame(state: .closed), rig)
        XCTAssertEqual(rig.store.questionStates[askDb], .closed)
    }

    func testWaitingStallsAreListedNewestFirst() async {
        let rig = makeRig()
        rig.store.open()

        await deliver(stallFrame(id: "stall-a", state: .waiting), rig)
        rig.clock.advance(1)
        await deliver(stallFrame(id: "stall-b", state: .waiting), rig)
        rig.clock.advance(1)
        await deliver(stallFrame(id: "stall-c", state: .waiting), rig)

        XCTAssertEqual(rig.store.stalls.map(\.stallId), ["stall-c", "stall-b", "stall-a"])
        XCTAssertEqual(rig.store.stalls.map(\.state), [.waiting, .waiting, .waiting])
        XCTAssertEqual(rig.store.stalls.first?.tool, "Bash")
        XCTAssertEqual(rig.store.stalls.first?.target, "git")
    }

    func testTheGoldenStallFramesWaitThenApproveThenDeny() async throws {
        let rig = makeRig()
        rig.store.open()

        await deliver(try actFrame("session_approval_stall.waiting.json"), rig)
        XCTAssertEqual(rig.store.stalls.map(\.stallId), ["dmb6pXEgaNHPuwj8"])
        XCTAssertEqual(rig.store.stalls.map(\.state), [.waiting])

        rig.clock.advance(1)
        await deliver(try actFrame("session_approval_stall.approved.json"), rig)
        rig.clock.advance(1)
        await deliver(try actFrame("session_approval_stall.denied.json"), rig)

        let byId = Dictionary(uniqueKeysWithValues: rig.store.stalls.map { ($0.stallId, $0.state) })
        XCTAssertEqual(byId["dmb6pXEgaNHPuwj8"], .waiting, "still waiting: no outcome for it")
        XCTAssertEqual(byId["oLpl9ZWImEffii_5"], .denied, "the newest outcome is kept")
    }

    func testAnApprovedOrDeniedOutcomeStaysForThirtySecondsAndThenGoes() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: []).asHostedFrame, rig)   // a snapshot: the answer deadline is cancelled
        await deliver(stallFrame(id: "stall-a", state: .approved), rig)
        XCTAssertEqual(rig.store.stalls.map(\.state), [.approved])

        rig.clock.advance(29)
        rig.scheduler.fire()
        XCTAssertEqual(rig.store.stalls.map(\.stallId), ["stall-a"], "29 s: still there")

        rig.clock.advance(1)
        rig.scheduler.fire()
        XCTAssertTrue(rig.store.stalls.isEmpty, "30 s: gone")
    }

    func testADeniedOutcomeGoesAtThirtySecondsToo() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: []).asHostedFrame, rig)
        await deliver(stallFrame(id: "stall-a", state: .denied), rig)

        rig.clock.advance(29)
        rig.scheduler.fire()
        XCTAssertEqual(rig.store.stalls.map(\.state), [.denied])

        rig.clock.advance(1)
        rig.scheduler.fire()
        XCTAssertTrue(rig.store.stalls.isEmpty)
    }

    func testAWaitingStallStaysUntilItsOutcomeAndTheOutcomeReplacesIt() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: []).asHostedFrame, rig)
        await deliver(stallFrame(id: "stall-a", state: .waiting), rig)

        rig.clock.advance(3_600)
        rig.scheduler.fire()
        XCTAssertEqual(rig.store.stalls.map(\.state), [.waiting], "an hour on, it is still waiting")

        await deliver(stallFrame(id: "stall-a", state: .approved), rig)
        XCTAssertEqual(rig.store.stalls.map(\.stallId), ["stall-a"], "one row, not two")
        XCTAssertEqual(rig.store.stalls.map(\.state), [.approved])

        rig.clock.advance(30)
        rig.scheduler.fire()
        XCTAssertTrue(rig.store.stalls.isEmpty)
    }

    func testAWaitingStallSurvivesAnotherStallsOutcomeExpiring() async {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: []).asHostedFrame, rig)
        await deliver(stallFrame(id: "stall-waits", state: .waiting), rig)
        await deliver(stallFrame(id: "stall-done", state: .approved), rig)

        rig.clock.advance(30)
        rig.scheduler.fire()

        XCTAssertEqual(rig.store.stalls.map(\.stallId), ["stall-waits"])
    }

    func testTheDeviceGateIsOpenByDefaultAndClosesWhenTheHostSaysSo() async throws {
        let rig = makeRig()
        XCTAssertTrue(rig.store.deviceGateOpen, "open until the host says otherwise")
        rig.store.open()
        XCTAssertTrue(rig.store.deviceGateOpen)

        await deliver(try actFrame("session_device_gate.closed.json"), rig)
        XCTAssertFalse(rig.store.deviceGateOpen)

        await deliver(HostedServerMsg(host: "studio", msg: .sessionDeviceGate(tag: "cody-1", open: true)), rig)
        XCTAssertTrue(rig.store.deviceGateOpen)
    }

    func testActFramesForAnotherHostOrTagOrThePrimaryAreIgnored() async {
        let rig = makeRig(host: "studio", tag: "cody-1")
        rig.store.open()

        await deliver(questionFrame(host: "kobe", state: .open(answerable: true)), rig)
        await deliver(questionFrame(host: nil, state: .open(answerable: true)), rig)
        await deliver(questionFrame(tag: "cody-2", state: .open(answerable: true)), rig)
        await deliver(stallFrame(host: "kobe", id: "x1", state: .waiting), rig)
        await deliver(stallFrame(host: nil, id: "x2", state: .waiting), rig)
        await deliver(stallFrame(tag: "cody-2", id: "x3", state: .waiting), rig)
        await deliver(HostedServerMsg(host: "kobe", msg: .sessionDeviceGate(tag: "cody-1", open: false)), rig)
        await deliver(HostedServerMsg(host: nil, msg: .sessionDeviceGate(tag: "cody-1", open: false)), rig)
        await deliver(HostedServerMsg(host: "studio", msg: .sessionDeviceGate(tag: "cody-2", open: false)), rig)

        XCTAssertTrue(rig.store.questionStates.isEmpty)
        XCTAssertTrue(rig.store.stalls.isEmpty)
        XCTAssertTrue(rig.store.deviceGateOpen)
    }

    func testAnUnknownStallStateIsNotListed() async {
        let rig = makeRig()
        rig.store.open()

        await deliver(stallFrame(id: "stall-a", state: .unknown), rig)

        XCTAssertTrue(rig.store.stalls.isEmpty)
    }

    /// Opens a store that holds a question, a waiting stall and a closed gate.
    private func makeRigHoldingActState() async throws -> Rig {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: []).asHostedFrame, rig)
        await deliver(try actFrame("session_question_state.open.json"), rig)
        await deliver(try actFrame("session_approval_stall.waiting.json"), rig)
        await deliver(try actFrame("session_device_gate.closed.json"), rig)
        XCTAssertEqual(rig.store.questionStates.count, 1)
        XCTAssertEqual(rig.store.stalls.count, 1)
        XCTAssertFalse(rig.store.deviceGateOpen)
        return rig
    }

    private func assertActStateReset(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(rig.store.questionStates.isEmpty, "questions are forgotten", file: file, line: line)
        XCTAssertTrue(rig.store.stalls.isEmpty, "stalls are forgotten", file: file, line: line)
        XCTAssertTrue(rig.store.deviceGateOpen, "the gate is open again until the host says otherwise",
                      file: file, line: line)
    }

    func testAReAttachResetsQuestionsStallsAndTheGate() async throws {
        let rig = try await makeRigHoldingActState()

        rig.store.retry()   // asks again: a fresh attach

        XCTAssertEqual(rig.transport.sends("session_attach").count, 2)
        assertActStateReset(rig)
    }

    func testALinkThatDropsAndComesBackResetsQuestionsStallsAndTheGate() async throws {
        let rig = try await makeRigHoldingActState()

        rig.store.update(connected: false, hostPresent: true)
        rig.store.update(connected: true, hostPresent: true)

        XCTAssertEqual(rig.transport.sends("session_attach").count, 2)
        assertActStateReset(rig)
    }

    func testAFocusThatStaysOnTheHostResetsQuestionsStallsAndTheGate() async throws {
        let rig = try await makeRigHoldingActState()

        await deliver(ServerMsg.decodeHosted(from: Data(ChatFrames.refused(reason: "stays_on_host").utf8)), rig)

        XCTAssertEqual(rig.store.phase, .staysOnHost(nil))
        assertActStateReset(rig)
    }

    func testRetiringTheStoreResetsQuestionsStallsAndTheGate() async throws {
        let rig = try await makeRigHoldingActState()

        rig.store.retire()

        assertActStateReset(rig)
    }

    func testAcrossAllOfTheActFramesTheStoreSendsOnlyAttachAndDetach() async throws {
        let rig = try await makeRigHoldingActState()
        await deliver(try actFrame("session_approval_stall.approved.json"), rig)
        await deliver(try actFrame("session_question_state.answered.json"), rig)
        await deliver(try actFrame("session_turn_delta.turn_started.sent_from.json"), rig)
        await deliver(try actFrame("session_turn_delta.note.stopped_from_device.json"), rig)
        await deliver(try actFrame("device_act_result.delivered.json"), rig)
        await deliver(try actFrame("device_act_state.act.json"), rig)
        rig.store.retry()
        rig.store.close()
        await hop()

        XCTAssertFalse(rig.transport.sentTypes.isEmpty)
        XCTAssertTrue(Set(rig.transport.sentTypes).isSubset(of: ["session_attach", "session_detach"]),
                      "sent \(rig.transport.sentTypes)")
    }

    func testATurnSentFromADeviceKeepsItsSentFromInTheStore() async throws {
        let rig = makeRig()
        rig.store.open()
        await deliver(ChatFrames.snapshot(turns: []).asHostedFrame, rig)

        await deliver(try actFrame("session_turn_delta.turn_started.sent_from.json"), rig)

        XCTAssertEqual(rig.store.turns.map(\.id), ["t7"])
        XCTAssertEqual(rig.store.turns.first?.sentFrom, SentFrom(deviceName: "Ada's iPhone", deviceKind: .iphone))

        await deliver(try actFrame("session_turn_delta.note.stopped_from_device.json"), rig)
        let notes = rig.store.turns[0].blocks.compactMap { block -> String? in
            if case let .note(kind, text, _) = block, kind == ActNoteKind.stoppedFromDevice { return text }
            return nil
        }
        XCTAssertEqual(notes, ["Stopped from Ada's iPhone"])
    }
}

private extension String {
    /// A JSON frame as the hosted frame the transport publishes.
    var asHostedFrame: HostedServerMsg { ServerMsg.decodeHosted(from: Data(self.utf8)) }
}
