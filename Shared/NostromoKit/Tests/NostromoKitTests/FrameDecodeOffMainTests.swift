// NostromoKit — FrameDecodeOffMainTests.swift
//
// The phone's receive loop used to decode every frame on the main actor, twice over the same bytes
// (once for the message, once more for the sequence tracker and the welcome). A long session's stream
// made the UI stutter. The frame is now decoded once, off the main actor (`WebSocketClient.decodeFrame`,
// run through a `FrameDecodeExecutor`), and the main actor only folds in what that produced. What these
// guard:
//   * the sequence tracker folded from pre-parsed fields (`SeqFrame`) ends exactly where folding the
//     bytes ends: the same observations, the same tracker;
//   * `decodeFrame` gives what the separate decoders always gave (message, host, raw bytes, welcome
//     features and host, sequence fields), whichever executor ran it;
//   * through a scripted socket the client publishes the same messages in the same order whether the
//     frames are decoded inline or on the detached executor: welcome first, a skipped number on a
//     contiguous topic gets its synthesised gap, an `unauthorized` frame ends the loop at once with
//     `.notPaired` and nothing after it is published, a reconnect resumes from the last numbers;
//   * the loop goes through the executor, once per frame, and feeds the tracker and the welcome what
//     the executor handed back, never a second parse of the bytes.
//
// Nothing here sleeps or reads the clock: waits are bounded loops of `Task.yield()`.

import XCTest
import Combine
@testable import NostromoKit

// MARK: - Frames

private enum FDFrame {
    static func welcome(epoch: Int? = 5, features: String = #"["ws","seq","hosts"]"#, host: String? = "studio") -> String {
        let epochPart = epoch.map { #","seq_epoch":\#($0)"# } ?? ""
        let hostPart = host.map { #","host":"\#($0)""# } ?? ""
        return #"{"type":"welcome","protocol_version":4,"daemon_pid":4242,"features":\#(features)\#(hostPart)\#(epochPart)}"#
    }
    static func focuses(_ seq: Int) -> String { #"{"type":"focus_registry_updated","seq":\#(seq)}"# }
    static func statusline(_ seq: Int) -> String { #"{"type":"mother_statusline","seq":\#(seq)}"# }
    static func state(_ tag: String, host: String? = nil) -> String {
        let hostPart = host.map { #","host":"\#($0)""# } ?? ""
        return #"{"type":"session_state","tag":"\#(tag)"\#(hostPart),"state":"idle"}"#
    }
    static func gap(topic: String? = "focuses", to: Int? = 9, reason: String = "replay_window_exceeded") -> String {
        let topicPart = topic.map { #""topic":"\#($0)","# } ?? ""
        let toPart = to.map { #""to":\#($0),"# } ?? ""
        return #"{"type":"gap",\#(topicPart)\#(toPart)"from":1,"reason":"\#(reason)"}"#
    }
    static let unauthorized = #"{"type":"unauthorized","reason":"revoked"}"#
}

/// Frames of every kind the tracker and the decoders treat differently.
private let fdVariedFrames: [String] = [
    FDFrame.welcome(epoch: 11),
    FDFrame.focuses(1),
    FDFrame.focuses(2),
    FDFrame.focuses(5),                                              // 3 and 4 skipped: a jump
    #"{"type":"activity","kind":"tool_use","seq":3,"topic_seq":41}"#,   // the topic number is topic_seq
    #"{"type":"activity","kind":"tool_use","seq":3}"#,                  // no topic number at all
    FDFrame.gap(topic: "focuses", to: 9, reason: "replay_window_exceeded"),
    FDFrame.gap(topic: "mother_jobs", to: 3, reason: "daemon_restarted"),
    FDFrame.gap(topic: "mother_jobs", to: 2, reason: "client_slow"),     // never moves a number back
    FDFrame.gap(topic: "perri", to: 7, reason: "a_reason_from_a_newer_daemon"),
    FDFrame.gap(topic: "perri", to: nil),                                  // no end: nothing to fold
    FDFrame.gap(topic: nil, to: 4),                                        // no topic: nothing to fold
    FDFrame.welcome(epoch: nil),                                            // a daemon that predates the epoch
    FDFrame.welcome(epoch: 12, features: #"["ws"]"#, host: nil),            // another daemon run
    FDFrame.focuses(1),
    FDFrame.statusline(3),
    FDFrame.statusline(6),                                                  // a jump on the other contiguous topic
    FDFrame.state("a", host: "kobe"),                                       // no topic: carries no number
    #"{"type":"session_state","tag":"a","state":"idle","seq":9}"#,         // a stray seq on a topic-less frame
    #"{"type":"perri_state","tag":"perri","queue":[],"seq":12}"#,
    #"{"type":"hosts","hosts":[]}"#,
    #"{"type":"pong"}"#,
    FDFrame.unauthorized,
    "not json at all",
    "[1,2,3]",
    "",
]

private func fdDescribe(_ frame: DecodedFrame) -> String {
    let raw = frame.hosted.raw.map { String(decoding: $0, as: UTF8.self) } ?? "nil"
    return "host=\(frame.hosted.host ?? "nil") raw=\(raw) msg=\(String(describing: frame.hosted.msg)) "
        + "features=\(frame.welcomeFeatures) welcomeHost=\(frame.welcomeHost ?? "nil") seq=\(frame.seq)"
}

/// Yields until `condition` holds or `maxHops` hops passed (a bound, not a timeout): the main actor
/// runs whatever the receive loop and the detached decodes have ready in between.
@MainActor
private func fdSpin(maxHops: Int = 300_000, until condition: () -> Bool) async -> Bool {
    var hops = 0
    while !condition(), hops < maxHops {
        await Task.yield()
        hops += 1
    }
    return condition()
}

/// Counts calls from any thread.
private final class FDCounter: @unchecked Sendable {
    private let lock = NSLock()
    private var value = 0
    var count: Int { lock.lock(); defer { lock.unlock() }; return value }
    func bump() { lock.lock(); value += 1; lock.unlock() }
}

// MARK: - The sequence tracker, folded from parsed fields

final class SeqFrameTests: XCTestCase {

    func testFoldingTheParsedFrameGivesTheObservationsAndTrackerFoldingTheBytesGives() {
        var byBytes = SeqTracker()
        var byFrame = SeqTracker()
        var observations: [SeqTracker.Observation] = []

        for (n, text) in fdVariedFrames.enumerated() {
            let data = Data(text.utf8)
            let fromBytes = byBytes.observe(data)
            let fromFrame = byFrame.observe(SeqFrame(data: data))
            XCTAssertEqual(fromFrame, fromBytes, "frame \(n): \(text)")
            XCTAssertEqual(byFrame, byBytes, "tracker after frame \(n): \(text)")
            observations.append(fromFrame)
        }

        XCTAssertTrue(observations.contains(.epochChanged), "sanity: the list changes the daemon run")
        XCTAssertTrue(observations.contains(.jumped(topic: "focuses", from: 3, to: 4)), "sanity: the list skips numbers")
        XCTAssertTrue(observations.contains(.jumped(topic: "mother_statusline", from: 4, to: 5)))
        XCTAssertFalse(byFrame.resume.isEmpty, "sanity: the list leaves numbers behind")
    }

    func testTheParsedFieldsOfEachKindOfFrame() {
        func parsed(_ text: String) -> SeqFrame { SeqFrame(data: Data(text.utf8)) }

        XCTAssertEqual(parsed(FDFrame.welcome(epoch: 11)), .welcome(epoch: 11))
        XCTAssertEqual(parsed(FDFrame.welcome(epoch: nil)), .welcome(epoch: nil), "no seq_epoch: a welcome that names none")
        XCTAssertEqual(parsed(FDFrame.gap(topic: "focuses", to: 9, reason: "replay_window_exceeded")),
                       .gap(topic: "focuses", to: 9, reason: .replayWindowExceeded))
        XCTAssertEqual(parsed(FDFrame.gap(topic: "mother_jobs", to: 3, reason: "daemon_restarted")),
                       .gap(topic: "mother_jobs", to: 3, reason: .daemonRestarted))
        XCTAssertEqual(parsed(FDFrame.gap(topic: "mother_jobs", to: 2, reason: "client_slow")),
                       .gap(topic: "mother_jobs", to: 2, reason: .clientSlow))
        XCTAssertEqual(parsed(FDFrame.gap(topic: "perri", to: 7, reason: "something_new")),
                       .gap(topic: "perri", to: 7, reason: .unknown))
        XCTAssertEqual(parsed(FDFrame.gap(topic: "perri", to: nil)), .none, "a gap with no end is not usable")
        XCTAssertEqual(parsed(FDFrame.gap(topic: nil, to: 4)), .none, "a gap with no topic is not usable")
        XCTAssertEqual(parsed(FDFrame.focuses(5)), .numbered(topic: "focuses", seq: 5))
        XCTAssertEqual(parsed(#"{"type":"activity","kind":"tool_use","seq":3,"topic_seq":41}"#),
                       .numbered(topic: "activity", seq: 41), "an activity frame's topic number is topic_seq")
        XCTAssertEqual(parsed(#"{"type":"activity","kind":"tool_use","seq":3}"#), .none)
        XCTAssertEqual(parsed(FDFrame.state("a")), .none, "a frame with no topic has no number")
        XCTAssertEqual(parsed(#"{"type":"session_state","tag":"a","state":"idle","seq":9}"#), .none)
        XCTAssertEqual(parsed("not json at all"), .none)
        XCTAssertEqual(parsed("[1,2,3]"), .none)
        XCTAssertEqual(parsed(""), .none)
    }
}

// MARK: - decodeFrame and the executors

@MainActor
final class FrameDecodeTests: XCTestCase {

    func testDecodeFrameGivesWhatTheSeparateDecodersGave() {
        for text in fdVariedFrames + [
            FDFrame.welcome(epoch: 3, features: #"["ws","pair"]"#, host: "kobe"),
            FDFrame.welcome(epoch: 3, features: #"["ws"]"#, host: ""),
            #"{"type":"welcome","protocol_version":4,"daemon_pid":1}"#,
            ChatFrames.snapshot(turns: [ChatFrames.turn("t1", blocks: [ChatFrames.text("hi")])]),
            ChatFrames.hosts(["studio", "kobe"]),
        ] {
            let data = Data(text.utf8)

            let decoded = WebSocketClient.decodeFrame(data)

            let old = ServerMsg.decodeHosted(from: data)
            XCTAssertEqual(decoded.hosted.host, old.host, text)
            XCTAssertEqual(decoded.hosted.raw, old.raw, text)
            XCTAssertEqual(decoded.hosted.raw, data, "the frame's bytes are kept as they came: \(text)")
            XCTAssertEqual(String(describing: decoded.hosted.msg), String(describing: old.msg), text)
            XCTAssertEqual(decoded.welcomeFeatures, ServerMsg.welcomeFeatures(from: data), text)
            XCTAssertEqual(decoded.welcomeHost, ServerMsg.welcomeHost(from: data), text)
            XCTAssertEqual(decoded.seq, SeqFrame(data: data), text)
        }
    }

    func testAWelcomeCarriesItsFeaturesItsHostAndItsEpoch() {
        let decoded = WebSocketClient.decodeFrame(Data(FDFrame.welcome(epoch: 7, features: #"["ws","seq"]"#, host: "studio").utf8))

        XCTAssertEqual(decoded.welcomeFeatures, ["ws", "seq"])
        XCTAssertEqual(decoded.welcomeHost, "studio")
        XCTAssertEqual(decoded.seq, .welcome(epoch: 7))
        guard case .welcome = decoded.hosted.msg else { return XCTFail("not a welcome: \(decoded.hosted.msg)") }
    }

    func testAFrameThatIsNotAWelcomeHasNoFeaturesAndNoHost() {
        let decoded = WebSocketClient.decodeFrame(Data(FDFrame.state("a", host: "kobe").utf8))

        XCTAssertTrue(decoded.welcomeFeatures.isEmpty)
        XCTAssertNil(decoded.welcomeHost)
        XCTAssertEqual(decoded.hosted.host, "kobe")
    }

    func testDecodeFrameCanRunOffTheMainActor() async {
        let data = Data(FDFrame.welcome().utf8)
        let onMain = WebSocketClient.decodeFrame(data)

        let off = await Task.detached { WebSocketClient.decodeFrame(data) }.value

        XCTAssertEqual(fdDescribe(off), fdDescribe(onMain))
    }

    func testBothExecutorsGiveExactlyWhatDecodeFrameGives() async {
        for text in fdVariedFrames {
            let data = Data(text.utf8)
            let expected = fdDescribe(WebSocketClient.decodeFrame(data))

            let inline = await FrameDecodeExecutor.inline.run(data)
            let detached = await FrameDecodeExecutor.detached.run(data)

            XCTAssertEqual(fdDescribe(inline), expected, "inline: \(text)")
            XCTAssertEqual(fdDescribe(detached), expected, "detached: \(text)")
        }
    }

    func testAnExecutorKeepsTheOrderOfFramesAwaitedOneAtATime() async {
        let frames = (0..<60).map { FDFrame.state("tag\($0)") }
        for executor in [FrameDecodeExecutor.inline, FrameDecodeExecutor.detached] {
            var tags: [String] = []
            for text in frames {
                let decoded = await executor.run(Data(text.utf8))
                if case .sessionState(let tag, _) = decoded.hosted.msg { tags.append(tag) }
            }
            XCTAssertEqual(tags, (0..<60).map { "tag\($0)" })
        }
    }
}

// MARK: - The client's receive loop

@MainActor
final class FrameDecodeClientTests: XCTestCase {

    private var clients: [WebSocketClient] = []
    private var bags: [AnyCancellable] = []

    override func tearDown() async throws {
        for client in clients { client.stop() }
        clients = []
        bags = []
        try await super.tearDown()
    }

    /// What a client published, in order.
    private final class Recorder {
        var states: [ConnectionState] = []
        var messages: [ServerMsg] = []
        var hosted: [HostedServerMsg] = []
    }

    private func makeClient(_ factory: ScriptedChannelFactory, executor: FrameDecodeExecutor? = nil)
        -> (client: WebSocketClient, recorder: Recorder) {
        let credential = DeviceCredential(token: "tok_Zm9vYmFyLXRlc3QtdG9rZW4", deviceId: "dev-1",
                                          serverId: "srv-1", name: "Test Phone")
        let client = WebSocketClient(host: "192.168.1.20", port: 47101, credential: credential,
                                     probe: FakeLocalNetworkProbe(), initialBackoff: 1, maxBackoff: 1,
                                     pingInterval: 3600, handshakeTimeout: 3600,
                                     sleep: { _ in await Task.yield() })
        client.makeChannel = factory.make
        if let executor { client.decodeExecutor = executor }
        let recorder = Recorder()
        client.$state.sink { recorder.states.append($0) }.store(in: &bags)
        client.messages.sink { recorder.messages.append($0) }.store(in: &bags)
        client.hostedMessages.sink { recorder.hosted.append($0) }.store(in: &bags)
        clients.append(client)
        return (client, recorder)
    }

    private func isNotPaired(_ state: ConnectionState) -> Bool {
        if case .notPaired = state { return true }
        return false
    }

    private func rawText(_ frame: HostedServerMsg) -> String {
        frame.raw.map { String(decoding: $0, as: UTF8.self) } ?? "<made by the client>"
    }

    // MARK: Order, welcome, the gap, unauthorized

    /// Welcome, two numbered frames, forty topic-less ones, a skipped number, then `unauthorized` with
    /// a frame behind it.
    private var scripted: (frames: [String], published: [String]) {
        let fillers = (0..<40).map { FDFrame.state("tag\($0)", host: $0 % 2 == 0 ? "kobe" : nil) }
        let before = [FDFrame.welcome(), FDFrame.focuses(1), FDFrame.focuses(2)] + fillers
        let published = before + ["<made by the client>", FDFrame.focuses(4)]
        return (published.filter { $0 != "<made by the client>" } + [FDFrame.unauthorized, FDFrame.state("after")], published)
    }

    private func assertTheScriptedStream(executor: FrameDecodeExecutor?, file: StaticString = #filePath,
                                         line: UInt = #line) async {
        let (frames, published) = scripted
        let factory = ScriptedChannelFactory { _, channel in frames.forEach { channel.push($0) } }
        let (client, recorder) = makeClient(factory, executor: executor)

        client.start()
        let ended = await fdSpin { recorder.states.contains(where: isNotPaired) }

        XCTAssertTrue(ended, "the unauthorized frame ends the connection with .notPaired", file: file, line: line)
        XCTAssertEqual(recorder.hosted.map(rawText), published, "hostedMessages: in order, the gap just before the frame that skipped",
                       file: file, line: line)
        let expectedMessages = published.map { text -> String in
            if text == "<made by the client>" {
                return String(describing: ServerMsg.gap(topic: "focuses", host: nil, from: 3, to: 3, reason: .numberJump))
            }
            return String(describing: ServerMsg.decode(from: Data(text.utf8)))
        }
        XCTAssertEqual(recorder.messages.map { String(describing: $0) }, expectedMessages, "messages: the same frames, same order",
                       file: file, line: line)
        XCTAssertEqual(recorder.hosted.first.map(rawText), FDFrame.welcome(), "the welcome is first", file: file, line: line)
        guard recorder.hosted.count > 4 else { return XCTFail("too few frames published", file: file, line: line) }
        XCTAssertEqual(recorder.hosted[0].host, "studio", "a frame's own host is kept", file: file, line: line)
        XCTAssertEqual(recorder.hosted[3].host, "kobe", "tag0 names kobe", file: file, line: line)
        XCTAssertNil(recorder.hosted[4].host, "tag1 names none", file: file, line: line)
        XCTAssertEqual(client.serverFeatures, ["ws", "seq", "hosts"], "the welcome's features", file: file, line: line)
        XCTAssertEqual(client.welcomeHost, "studio", "the welcome's host", file: file, line: line)
        XCTAssertEqual(client.resumePoints, ["focuses": 4], file: file, line: line)
        XCTAssertFalse(client.connected, file: file, line: line)
        XCTAssertEqual(factory.opens.count, 1, "a revoked token is not retried", file: file, line: line)

        let seen = recorder.hosted.count
        _ = await fdSpin(maxHops: 2_000) { false }
        XCTAssertEqual(recorder.hosted.count, seen, "nothing after the unauthorized frame is published", file: file, line: line)
        XCTAssertFalse(recorder.hosted.map(rawText).contains(FDFrame.state("after")), file: file, line: line)
        XCTAssertFalse(recorder.hosted.map(rawText).contains(FDFrame.unauthorized), "the unauthorized frame itself ends the loop",
                       file: file, line: line)
    }

    func testTheStreamIsPublishedInOrderAndEndsAtUnauthorizedWhenDecodedInline() async {
        await assertTheScriptedStream(executor: .inline)
    }

    func testTheStreamIsPublishedInOrderAndEndsAtUnauthorizedWhenDecodedOnTheDefaultExecutor() async {
        await assertTheScriptedStream(executor: nil)
    }

    func testTheStreamIsPublishedInOrderAndEndsAtUnauthorizedWhenDecodedOnTheDetachedExecutor() async {
        await assertTheScriptedStream(executor: .detached)
    }

    // MARK: A reconnect resumes from the numbers seen

    private func assertTheReconnectResumes(executor: FrameDecodeExecutor?, file: StaticString = #filePath,
                                           line: UInt = #line) async {
        let factory = ScriptedChannelFactory { index, channel in
            channel.push(FDFrame.welcome(epoch: 5))
            if index == 0 {
                channel.push(FDFrame.focuses(1))
                channel.push(FDFrame.focuses(2))
                channel.end(with: .transport(.networkConnectionLost))
            }
        }
        let (client, recorder) = makeClient(factory, executor: executor)

        client.start()
        let resubscribed = await fdSpin {
            factory.channel(1)?.sentTypes.contains("subscribe") == true
        }

        XCTAssertTrue(resubscribed, "the second connection subscribes after its welcome", file: file, line: line)
        let second = (factory.channel(1)?.sent ?? []).first { wireType($0) == "subscribe" }.map(parseWireJSON) ?? [:]
        XCTAssertEqual(second["resume"] as? [String: Int], ["focuses": 2], file: file, line: line)
        XCTAssertEqual(second["seq_epoch"] as? Int, 5, file: file, line: line)
        XCTAssertEqual(client.resumePoints, ["focuses": 2], file: file, line: line)
        XCTAssertEqual(recorder.hosted.prefix(3).map(rawText), [FDFrame.welcome(epoch: 5), FDFrame.focuses(1), FDFrame.focuses(2)],
                       file: file, line: line)
    }

    func testAReconnectResumesFromTheLastNumbersWhenDecodedInline() async {
        await assertTheReconnectResumes(executor: .inline)
    }

    func testAReconnectResumesFromTheLastNumbersWhenDecodedOnTheDefaultExecutor() async {
        await assertTheReconnectResumes(executor: nil)
    }

    func testAnotherDaemonRunsWelcomeDropsTheNumbersAndTheSubscribeAsksForNothing() async {
        let factory = ScriptedChannelFactory { index, channel in
            if index == 0 {
                channel.push(FDFrame.welcome(epoch: 5))
                channel.push(FDFrame.focuses(40))
                channel.end(with: .transport(.networkConnectionLost))
            } else {
                channel.push(FDFrame.welcome(epoch: 6))   // the daemon restarted
            }
        }
        let (client, _) = makeClient(factory, executor: nil)

        client.start()
        let resubscribed = await fdSpin { factory.channel(1)?.sentTypes.contains("subscribe") == true }

        XCTAssertTrue(resubscribed)
        let second = (factory.channel(1)?.sent ?? []).first { wireType($0) == "subscribe" }.map(parseWireJSON) ?? [:]
        XCTAssertNil(second["resume"], "the old run's numbers mean nothing to the new one")
        XCTAssertTrue(client.resumePoints.isEmpty)
    }

    // MARK: The loop goes through the executor and uses what it returns

    func testTheLoopDecodesEachFrameThroughTheExecutorOnceAndFeedsTheTrackerItsParsedFields() async {
        let numberless = FDFrame.state("quiet")
        let calls = FDCounter()
        let doctored = FrameDecodeExecutor { data in
            calls.bump()
            let real = WebSocketClient.decodeFrame(data)
            // The bytes of this frame carry no number: only the executor's answer says it has one.
            guard String(decoding: data, as: UTF8.self) == numberless else { return real }
            return DecodedFrame(hosted: real.hosted, seq: .numbered(topic: "focuses", seq: 41),
                                welcomeFeatures: real.welcomeFeatures, welcomeHost: real.welcomeHost)
        }
        let received = [FDFrame.welcome(), numberless, FDFrame.state("other"), FDFrame.unauthorized]
        let factory = ScriptedChannelFactory { _, channel in received.forEach { channel.push($0) } }
        let (client, recorder) = makeClient(factory, executor: doctored)

        client.start()
        let ended = await fdSpin { recorder.states.contains(where: isNotPaired) }

        XCTAssertTrue(ended)
        XCTAssertEqual(client.resumePoints["focuses"], 41, "the tracker took the executor's fields, not a second parse of the bytes")
        XCTAssertEqual(client.resumePoints, ["focuses": 41])
        XCTAssertEqual(calls.count, received.count, "one executor call per frame received, the unauthorized one included")
        XCTAssertEqual(recorder.hosted.map(rawText), [FDFrame.welcome(), numberless, FDFrame.state("other")],
                       "what is published is the executor's hosted frame")
    }

    func testTheWelcomeFeaturesAndHostAreTheOnesTheExecutorReturned() async {
        let doctored = FrameDecodeExecutor { data in
            let real = WebSocketClient.decodeFrame(data)
            guard case .welcome = real.hosted.msg else { return real }
            return DecodedFrame(hosted: real.hosted, seq: real.seq,
                                welcomeFeatures: ["ws", "from-the-executor"], welcomeHost: "named-by-the-executor")
        }
        let factory = ScriptedChannelFactory { _, channel in
            channel.push(FDFrame.welcome(features: #"["ws","seq"]"#, host: "studio"))
        }
        let (client, _) = makeClient(factory, executor: doctored)

        client.start()
        let connected = await fdSpin { client.connected }

        XCTAssertTrue(connected)
        XCTAssertEqual(client.serverFeatures, ["ws", "from-the-executor"])
        XCTAssertEqual(client.welcomeHost, "named-by-the-executor")
    }

    func testAFrameTheExecutorSaysIsAGapMovesTheResumePointWithoutTheBytesSayingSo() async {
        let numberless = FDFrame.state("quiet")
        let doctored = FrameDecodeExecutor { data in
            let real = WebSocketClient.decodeFrame(data)
            guard String(decoding: data, as: UTF8.self) == numberless else { return real }
            return DecodedFrame(hosted: real.hosted, seq: .gap(topic: "perri", to: 17, reason: .replayWindowExceeded),
                                welcomeFeatures: [], welcomeHost: nil)
        }
        let factory = ScriptedChannelFactory { _, channel in
            [FDFrame.welcome(), numberless, FDFrame.unauthorized].forEach { channel.push($0) }
        }
        let (client, recorder) = makeClient(factory, executor: doctored)

        client.start()
        let ended = await fdSpin { recorder.states.contains(where: isNotPaired) }

        XCTAssertTrue(ended)
        XCTAssertEqual(client.resumePoints, ["perri": 17])
    }
}
