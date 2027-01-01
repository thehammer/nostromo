// NostromoKit — WebSocketClientTests.swift
//
// The phone's WebSocket transport against an in-process loopback server (`TestWebSocketServer`).
// What the daemon sees (handshake order, the bearer header, no Origin, which verbs arrive) and what
// the app is told (`state`, `connected`, `messages`, `hostedMessages`).
//
// The rule these tests guard above all (PRD-AC22 / W11-6): only the server saying "you are not
// paired" (an `Unauthorized` frame or close code 4001) moves the client to `.notPaired`, and it then
// stops. Every other way a connection can end is `.unreachable` (or `.localNetworkDenied`) and keeps
// retrying.
//
// The request path ("/") cannot be asserted: the loopback server API does not expose it.

import XCTest
import Combine
import Network
@testable import NostromoKit

private let secretToken = "tok_Zm9vYmFyLXRlc3QtdG9rZW4"
private let welcomeFrame = #"{"type":"welcome","protocol_version":4,"daemon_pid":4242,"features":["ws","pair","hosts"]}"#
private let unauthorizedFrame = #"{"type":"unauthorized","reason":"revoked"}"#

/// A hand-made `Encodable` with a chosen wire `type`, for verbs that have no Kit type on iOS.
private struct WireStandIn: Encodable { let type: String }

/// Collects what a client publishes, in order.
@MainActor
private final class ClientRecorder {
    private(set) var states: [ConnectionState] = []
    private(set) var messages: [ServerMsg] = []
    private(set) var hosted: [HostedServerMsg] = []
    private var bag: [AnyCancellable] = []

    init(_ client: WebSocketClient) {
        client.$state.sink { [weak self] in self?.states.append($0) }.store(in: &bag)
        client.messages.sink { [weak self] in self?.messages.append($0) }.store(in: &bag)
        client.hostedMessages.sink { [weak self] in self?.hosted.append($0) }.store(in: &bag)
    }
}

@MainActor
final class WebSocketClientTests: XCTestCase {

    private var servers: [TestWebSocketServer] = []
    private var clients: [WebSocketClient] = []

    override func tearDown() async throws {
        for client in clients { client.stop() }
        for server in servers { server.stop() }
        clients = []
        servers = []
        try await super.tearDown()
    }

    // MARK: Helpers

    /// A server that greets every client with a welcome frame unless told otherwise.
    private func startServer(
        onReady: (@Sendable (TestWebSocketServer.Connection) -> Void)? = { $0.send(welcomeFrame) },
        onText: (@Sendable (TestWebSocketServer.Connection, String) -> Void)? = nil
    ) async throws -> TestWebSocketServer {
        let server = try await TestWebSocketServer.start(onReady: onReady, onText: onText)
        servers.append(server)
        return server
    }

    private func makeClient(port: UInt16, host: String = "127.0.0.1",
                            probe: FakeLocalNetworkProbe = FakeLocalNetworkProbe(),
                            handshakeTimeout: TimeInterval = 5,
                            initialBackoff: TimeInterval = 0.05,
                            maxBackoff: TimeInterval = 0.2) -> WebSocketClient {
        let credential = DeviceCredential(token: secretToken, deviceId: "dev-1", serverId: "srv-1", name: "Test Phone")
        let client = WebSocketClient(host: host, port: port, credential: credential, probe: probe,
                                     initialBackoff: initialBackoff, maxBackoff: maxBackoff,
                                     pingInterval: 30, handshakeTimeout: handshakeTimeout)
        clients.append(client)
        return client
    }

    private func texts(of server: TestWebSocketServer, connection index: Int = 0) -> [String] {
        server.connection(at: index)?.receivedTexts ?? []
    }

    private func notPairedReason(_ state: ConnectionState) -> String? {
        if case .notPaired(let reason) = state { return reason }
        return nil
    }

    private func encodedType(_ data: Data?) -> String? {
        guard let data,
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        return object["type"] as? String
    }

    // MARK: - Handshake

    func testTheClientSendsHelloThenSubscribeOnConnect() async throws {
        let server = try await startServer()
        let client = makeClient(port: server.port)
        client.start()

        await assertEventually("hello and subscribe reach the server") { self.texts(of: server).count >= 2 }
        let frames = texts(of: server).map(parseWireJSON)
        XCTAssertEqual(frames[0]["type"] as? String, "hello", "Hello must be the first frame")
        XCTAssertEqual(frames[1]["type"] as? String, "subscribe", "Subscribe must follow Hello")

        // W11-15: protocol 4, and the one capability this client can render.
        XCTAssertEqual(frames[0]["protocol_version"] as? Int, 4)
        XCTAssertEqual(frames[0]["capabilities"] as? [String], ["merged_turns_v1"])
        XCTAssertFalse((frames[0]["client_id"] as? String ?? "").isEmpty)

        // Every topic, decisions rendered, and never a claim to render approvals.
        XCTAssertEqual(frames[1]["topics"] as? [String], [])
        XCTAssertEqual(frames[1]["renders_decisions"] as? Bool, true)
        XCTAssertEqual(frames[1]["renders_approvals"] as? Bool, false)
    }

    func testTheTokenGoesOnlyInAnExactBearerAuthorizationHeaderAndNoOriginIsSent() async throws {
        let capture = try await RawUpgradeCapture.start()
        defer { capture.stop() }
        let client = makeClient(port: capture.port)
        client.start()
        defer { client.stop() }

        await assertEventually("the upgrade arrives") { capture.request != nil }
        XCTAssertEqual(capture.header("Authorization"), "Bearer \(secretToken)")
        XCTAssertNil(capture.header("Origin"), "The daemon refuses an upgrade that carries an Origin header")
        XCTAssertEqual(capture.requestLine?.hasPrefix("GET / HTTP/1.1"), true)
        XCTAssertFalse(capture.requestLine?.contains(secretToken) ?? true, "the token is never in the URL")
    }

    // MARK: - State

    func testTheClientIsConnectingUntilTheServersFirstFrameThenConnected() async throws {
        let server = try await startServer(onReady: nil)
        let client = makeClient(port: server.port)
        let recorder = ClientRecorder(client)
        client.start()

        // The server has accepted the upgrade and heard Hello, but has said nothing yet.
        await assertEventually("hello reaches the server") { self.texts(of: server).count >= 1 }
        await observationWindow(0.2)
        XCTAssertEqual(client.state, .connecting)
        XCTAssertFalse(client.connected)

        server.connection(at: 0)?.send(welcomeFrame)
        await assertEventually("the client connects after the first frame") { client.state == .connected }
        XCTAssertTrue(client.connected)
        XCTAssertEqual(client.serverFeatures, ["ws", "pair", "hosts"])
        XCTAssertEqual(recorder.states, [.connecting, .connected])
    }

    func testFramesArePublishedOnMessagesAndOnHostedMessagesWithTheirHost() async throws {
        let primaryJobs = #"{"type":"mother_jobs","jobs":[{"id":"j1","state":"running","title":"Primary job"}]}"#
        let kobeJobs = #"{"type":"mother_jobs","host":"kobe","jobs":[{"id":"j2","state":"queued","title":"Kobe job"}]}"#
        let server = try await startServer(onReady: { connection in
            connection.send(welcomeFrame)
            connection.send(primaryJobs)
            connection.send(kobeJobs)
        })
        let client = makeClient(port: server.port)
        let recorder = ClientRecorder(client)
        client.start()

        await assertEventually("three frames are published") {
            recorder.messages.count >= 3 && recorder.hosted.count >= 3
        }
        XCTAssertEqual(recorder.hosted.map(\.host), [nil, nil, "kobe"])

        let jobIds: [[String]] = recorder.messages.compactMap {
            if case .motherJobs(let jobs) = $0 { return jobs.map(\.id) }
            return nil
        }
        XCTAssertEqual(jobIds, [["j1"], ["j2"]])

        let hostedJobIds: [[String]] = recorder.hosted.compactMap {
            if case .motherJobs(let jobs) = $0.msg { return jobs.map(\.id) }
            return nil
        }
        XCTAssertEqual(hostedJobIds, [["j1"], ["j2"]])
    }

    // MARK: - W11-6 / AC22: only the server can say "not paired"

    func testAnUnauthorizedFrameMeansNotPairedAndTheClientDoesNotReconnect() async throws {
        let server = try await startServer(onReady: { connection in
            connection.send(unauthorizedFrame)
            connection.close(code: .applicationCode(4001))
        })
        let client = makeClient(port: server.port)
        let recorder = ClientRecorder(client)
        client.start()

        await assertEventually("the client reports notPaired") { self.notPairedReason(client.state) != nil }
        XCTAssertEqual(client.state, .notPaired(reason: "revoked"))
        XCTAssertFalse(client.connected)
        XCTAssertFalse(recorder.states.contains(.connected), "An unauthorized first frame is never a connection")

        // Three initial backoffs (0.05 s each) would have produced a retry if it were going to.
        await observationWindow(0.6)
        XCTAssertEqual(server.acceptedConnectionCount, 1, "A revoked token must not be retried")
        XCTAssertEqual(client.state, .notPaired(reason: "revoked"))
    }

    func testCloseCode4001WithoutAFrameMeansNotPairedAndTheClientDoesNotReconnect() async throws {
        let server = try await startServer(onReady: { $0.close(code: .applicationCode(4001)) })
        let client = makeClient(port: server.port)
        client.start()

        await assertEventually("the client reports notPaired") { self.notPairedReason(client.state) != nil }
        XCTAssertFalse(client.connected)

        await observationWindow(0.6)
        XCTAssertEqual(server.acceptedConnectionCount, 1, "Close code 4001 must not be retried")
        XCTAssertNotNil(notPairedReason(client.state))
    }

    func testAnUnreachableServerIsUnreachableNeverNotPairedAndTheClientKeepsRetrying() async throws {
        let port = try await TestWebSocketServer.unusedPort()
        let probe = FakeLocalNetworkProbe(denied: false)
        let client = makeClient(port: port, probe: probe)
        let recorder = ClientRecorder(client)
        client.start()

        await assertEventually("the client reports unreachable") { client.state == .unreachable }
        // Each failed attempt asks the probe once, so several calls mean several attempts.
        await assertEventually("the client retries") { probe.calls.count >= 3 }
        XCTAssertEqual(client.state, .unreachable)
        XCTAssertFalse(client.connected)
        XCTAssertNil(recorder.states.compactMap(notPairedReason).first, "A refused connection is never notPaired")
    }

    func testTheClientConnectsOnceAServerAppearsAtTheAddressItWasRetrying() async throws {
        let port = try await TestWebSocketServer.unusedPort()
        let client = makeClient(port: port)
        client.start()
        await assertEventually("the client reports unreachable") { client.state == .unreachable }

        let server = try await TestWebSocketServer.start(port: port, onReady: { $0.send(welcomeFrame) })
        servers.append(server)

        await assertEventually("the client connects to the server that appeared") { client.state == .connected }
        XCTAssertTrue(client.connected)
    }

    func testAServerThatClosesWith1001IsUnreachableAndTheClientReconnects() async throws {
        let server = try await startServer(onReady: { connection in
            connection.send(welcomeFrame)
            if connection.index == 0 { connection.close(code: .protocolCode(.goingAway)) }
        })
        let client = makeClient(port: server.port)
        let recorder = ClientRecorder(client)
        client.start()

        await assertEventually("the client reconnects after the close") {
            server.acceptedConnectionCount >= 2 && client.state == .connected
        }
        let states = recorder.states
        let unreachableAt = try XCTUnwrap(states.firstIndex(of: .unreachable), "1001 must read as unreachable: \(states)")
        let firstConnectedAt = try XCTUnwrap(states.firstIndex(of: .connected))
        XCTAssertLessThan(firstConnectedAt, unreachableAt)
        XCTAssertNil(states.compactMap(notPairedReason).first, "A 1001 close is never notPaired")
        XCTAssertEqual(states.last, .connected)
    }

    // MARK: - Resume (W12)

    private let seqWelcome = #"{"type":"welcome","protocol_version":4,"daemon_pid":1,"features":["ws","pair","seq"]}"#

    private func subscribeFrame(of server: TestWebSocketServer, connection index: Int) -> [String: Any]? {
        texts(of: server, connection: index).map(parseWireJSON).first { $0["type"] as? String == "subscribe" }
    }

    func testAReconnectSendsTheLastSeqPerTopicInSubscribeWhenTheDaemonListsSeq() async throws {
        let welcome = seqWelcome
        let server = try await startServer(onReady: { connection in
            connection.send(welcome)
            if connection.index == 0 {
                connection.send(#"{"type":"perri_state","tag":"perri","queue":[],"seq":4}"#)
                connection.send(#"{"type":"mother_jobs","jobs":[],"seq":9}"#)
                connection.send(#"{"type":"perri_state","tag":"perri","queue":[],"seq":5}"#)
                connection.send(#"{"type":"session_state","tag":"a","state":"idle","seq":99}"#)
            }
        })
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("the frames were seen") { client.resumePoints["perri"] == 5 }
        XCTAssertEqual(client.resumePoints, ["perri": 5, "mother_jobs": 9], "a topic-less frame is not tracked")
        // The first connection had nothing to resume from: a plain Subscribe.
        await assertEventually("first subscribe") { self.subscribeFrame(of: server, connection: 0) != nil }
        XCTAssertNil(subscribeFrame(of: server, connection: 0)?["resume"])

        server.connection(at: 0)?.close(code: .protocolCode(.goingAway))
        await assertEventually("the client reconnects and subscribes again") {
            self.subscribeFrame(of: server, connection: 1) != nil
        }
        let resume = subscribeFrame(of: server, connection: 1)?["resume"] as? [String: Int]
        XCTAssertEqual(resume, ["perri": 5, "mother_jobs": 9])
        XCTAssertNil(subscribeFrame(of: server, connection: 1)?["seq_epoch"],
                     "a daemon that named no epoch is not sent one")
    }

    private func seqWelcomeFrame(epoch: Int) -> String {
        #"{"type":"welcome","protocol_version":4,"daemon_pid":1,"features":["ws","pair","seq"],"seq_epoch":\#(epoch)}"#
    }

    func testAReconnectToTheSameDaemonRunResumesAndNamesItsEpoch() async throws {
        let welcome = seqWelcomeFrame(epoch: 7)
        let server = try await startServer(onReady: { connection in
            connection.send(welcome)
            if connection.index == 0 { connection.send(#"{"type":"perri_state","tag":"perri","queue":[],"seq":4}"#) }
        })
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("a number was seen") { client.resumePoints["perri"] == 4 }
        await assertEventually("first subscribe") { self.subscribeFrame(of: server, connection: 0) != nil }
        XCTAssertNil(subscribeFrame(of: server, connection: 0)?["resume"])
        XCTAssertNil(subscribeFrame(of: server, connection: 0)?["seq_epoch"], "no resume: no epoch either")

        server.connection(at: 0)?.close(code: .protocolCode(.goingAway))
        await assertEventually("subscribed again") { self.subscribeFrame(of: server, connection: 1) != nil }
        let again = try XCTUnwrap(subscribeFrame(of: server, connection: 1))
        XCTAssertEqual(again["resume"] as? [String: Int], ["perri": 4])
        XCTAssertEqual(again["seq_epoch"] as? Int, 7, "the numbers are offered together with the run they came from")
    }

    func testAReconnectToARestartedDaemonSubscribesWithNoResumeAndFollowsTheNewRun() async throws {
        let first = seqWelcomeFrame(epoch: 7)
        let second = seqWelcomeFrame(epoch: 8)
        let server = try await startServer(onReady: { connection in
            connection.send(connection.index == 0 ? first : second)
            if connection.index == 0 { connection.send(#"{"type":"perri_state","tag":"perri","queue":[],"seq":40}"#) }
            if connection.index == 1 { connection.send(#"{"type":"perri_state","tag":"perri","queue":[],"seq":1}"#) }
        })
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("a number of the first run was seen") { client.resumePoints["perri"] == 40 }

        // The daemon restarted: another epoch, numbers from 1.
        server.connection(at: 0)?.close(code: .protocolCode(.goingAway))
        await assertEventually("subscribed again") { self.subscribeFrame(of: server, connection: 1) != nil }
        let again = try XCTUnwrap(subscribeFrame(of: server, connection: 1))
        XCTAssertNil(again["resume"], "the old numbers are the old run's: a plain Subscribe gets the snapshots")
        XCTAssertNil(again["seq_epoch"])
        XCTAssertEqual(again["renders_decisions"] as? Bool, true)

        // The new run is followed from its own numbers, under its own epoch.
        await assertEventually("the new run's number was seen") { client.resumePoints == ["perri": 1] }
        server.connection(at: 1)?.close(code: .protocolCode(.goingAway))
        await assertEventually("subscribed a third time") { self.subscribeFrame(of: server, connection: 2) != nil }
        let third = try XCTUnwrap(subscribeFrame(of: server, connection: 2))
        XCTAssertEqual(third["resume"] as? [String: Int], ["perri": 1])
        XCTAssertEqual(third["seq_epoch"] as? Int, 8)
    }

    func testAfterResetResumeTheNextConnectionSubscribesWithNoResume() async throws {
        let welcome = seqWelcomeFrame(epoch: 7)
        let server = try await startServer(onReady: { connection in
            connection.send(welcome)
            if connection.index == 0 { connection.send(#"{"type":"perri_state","tag":"perri","queue":[],"seq":4}"#) }
        })
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("a number was seen") { client.resumePoints["perri"] == 4 }

        client.resetResume()
        XCTAssertTrue(client.resumePoints.isEmpty)

        server.connection(at: 0)?.close(code: .protocolCode(.goingAway))
        await assertEventually("subscribed again") { self.subscribeFrame(of: server, connection: 1) != nil }
        let again = try XCTUnwrap(subscribeFrame(of: server, connection: 1))
        XCTAssertNil(again["resume"], "what the numbers stood for was wiped: nothing may be resumed")
        XCTAssertNil(again["seq_epoch"])
    }

    // MARK: Skipped numbers (W12)

    private func isFocusFrame(_ msg: ServerMsg) -> Bool {
        if case .focusRegistryUpdated = msg { return true }
        return false
    }

    func testASkippedNumberOnFocusesIsPublishedAsANumberJumpGapBeforeTheFrameThatRevealedIt() async throws {
        let welcome = seqWelcome
        let server = try await startServer(onReady: { connection in
            connection.send(welcome)
            connection.send(#"{"type":"focus_registry_updated","focuses":[],"seq":3}"#)
            connection.send(#"{"type":"focus_registry_updated","focuses":[],"seq":5}"#)
        })
        let client = makeClient(port: server.port)
        let recorder = ClientRecorder(client)
        client.start()
        await assertEventually("both frames arrive") { recorder.messages.filter(self.isFocusFrame).count == 2 }

        let gaps = recorder.messages.enumerated().compactMap { index, msg -> (Int, String, UInt64, UInt64, GapReason)? in
            if case .gap(let topic, _, let from, let to, let reason) = msg { return (index, topic, from, to, reason) }
            return nil
        }
        XCTAssertEqual(gaps.count, 1, "exactly one skip")
        let gap = try XCTUnwrap(gaps.first)
        XCTAssertEqual(gap.1, "focuses")
        XCTAssertEqual(gap.2, 4)
        XCTAssertEqual(gap.3, 4)
        XCTAssertEqual(gap.4, .numberJump)
        let focusIndexes = recorder.messages.enumerated().filter { isFocusFrame($0.element) }.map(\.offset)
        XCTAssertEqual(focusIndexes.count, 2)
        XCTAssertLessThan(gap.0, focusIndexes[1], "the loss is told before the frame that follows it")
        XCTAssertGreaterThan(gap.0, focusIndexes[0])
        XCTAssertTrue(recorder.hosted.contains { if case .gap(_, _, _, _, .numberJump) = $0.msg { return true } else { return false } },
                      "the hosted stream the store listens to carries it too")
        XCTAssertEqual(client.resumePoints["focuses"], 5)
    }

    func testASkippedNumberOnATopicWhereNumbersLegitimatelySkipPublishesNoGap() async throws {
        let welcome = seqWelcome
        let server = try await startServer(onReady: { connection in
            connection.send(welcome)
            connection.send(#"{"type":"mother_jobs","jobs":[],"seq":1}"#)
            connection.send(#"{"type":"mother_jobs","jobs":[],"seq":3}"#)
            connection.send(#"{"type":"mother_jobs","jobs":[],"seq":9}"#)
        })
        let client = makeClient(port: server.port)
        let recorder = ClientRecorder(client)
        client.start()
        await assertEventually("all three frames arrive") {
            recorder.messages.filter { if case .motherJobs = $0 { return true } else { return false } }.count == 3
        }
        XCTAssertFalse(recorder.messages.contains { if case .gap = $0 { return true } else { return false } },
                       "the phone is not sent every mother_jobs frame: a skip there is not a loss")
    }

    func testADaemonWithoutSeqIsSubscribedToExactlyAsBefore() async throws {
        // Welcome has no "seq": even a client that holds numbers must send none.
        let server = try await startServer(onReady: { connection in
            connection.send(welcomeFrame)
            if connection.index == 0 { connection.send(#"{"type":"perri_state","tag":"perri","queue":[],"seq":4}"#) }
        })
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("a number was seen") { client.resumePoints["perri"] == 4 }
        server.connection(at: 0)?.close(code: .protocolCode(.goingAway))
        await assertEventually("subscribed again") { self.subscribeFrame(of: server, connection: 1) != nil }
        let again = try XCTUnwrap(subscribeFrame(of: server, connection: 1))
        XCTAssertNil(again["resume"], "no resume to a daemon that did not list seq")
        XCTAssertEqual(again["topics"] as? [String], [])
        XCTAssertEqual(again["renders_decisions"] as? Bool, true)
    }

    func testRefreshNowStartsOverWithoutResume() async throws {
        let welcome = seqWelcome
        let server = try await startServer(onReady: { connection in
            connection.send(welcome)
            if connection.index == 0 { connection.send(#"{"type":"perri_state","tag":"perri","queue":[],"seq":4}"#) }
        })
        let client = makeClient(port: server.port)
        let recorder = ClientRecorder(client)
        client.start()
        await assertEventually("a number was seen") { client.resumePoints["perri"] == 4 }
        client.refreshNow()
        XCTAssertTrue(client.resumePoints.isEmpty)
        await assertEventually("subscribed again") { self.subscribeFrame(of: server, connection: 1) != nil }
        XCTAssertNil(subscribeFrame(of: server, connection: 1)?["resume"])
        XCTAssertFalse(recorder.states.contains(.unreachable), "an app-made refresh never looks like a failure")
    }

    func testAForegroundAfterALongAbsenceReconnectsWithResumeAndAShortOneDoesNot() async throws {
        let welcome = seqWelcome
        let server = try await startServer(onReady: { connection in
            connection.send(welcome)
            if connection.index == 0 { connection.send(#"{"type":"perri_state","tag":"perri","queue":[],"seq":4}"#) }
        })
        let client = makeClient(port: server.port)
        let recorder = ClientRecorder(client)
        client.start()
        await assertEventually("connected with a number") { client.connected && client.resumePoints["perri"] == 4 }

        client.foreground(backgroundedFor: 2)
        await observationWindow(0.4)
        XCTAssertEqual(server.acceptedConnectionCount, 1, "a short absence changes nothing")

        client.foreground(backgroundedFor: 60)
        await assertEventually("a long absence reconnects") { self.subscribeFrame(of: server, connection: 1) != nil }
        XCTAssertEqual(subscribeFrame(of: server, connection: 1)?["resume"] as? [String: Int], ["perri": 4])
        await assertEventually("connected again") { client.connected }
        XCTAssertFalse(recorder.states.contains(.unreachable), "an app-made reconnect never looks like a failure")
    }

    func testTryNowConnectsAtOnceInsteadOfWaitingOutAnHourLongBackoff() async throws {
        let port = try await TestWebSocketServer.unusedPort()
        let client = makeClient(port: port, initialBackoff: 3600, maxBackoff: 3600)
        client.start()
        await assertEventually("the first attempt fails") { client.state == .unreachable }

        let server = try await TestWebSocketServer.start(port: port, onReady: { $0.send(welcomeFrame) })
        servers.append(server)
        client.retryNow()

        await assertEventually("the client connects without waiting out the backoff") { client.state == .connected }
        XCTAssertTrue(client.connected)
    }

    func testTryNowDoesNotReconnectAfterTheServerSaidNotPaired() async throws {
        let server = try await startServer(onReady: { connection in
            connection.send(unauthorizedFrame)
            connection.close(code: .applicationCode(4001))
        })
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("the client reports notPaired") { self.notPairedReason(client.state) != nil }

        client.retryNow()
        await observationWindow(0.6)
        XCTAssertEqual(server.acceptedConnectionCount, 1, "a revoked device must not hammer the daemon")
        XCTAssertNotNil(notPairedReason(client.state))
    }

    func testAGapFromTheDaemonIsPublishedToTheApp() async throws {
        let welcome = seqWelcome
        let server = try await startServer(onReady: { connection in
            connection.send(welcome)
            connection.send(#"{"type":"gap","topic":"mother_jobs","from":3,"to":8,"reason":"replay_window_exceeded"}"#)
        })
        let client = makeClient(port: server.port)
        let recorder = ClientRecorder(client)
        client.start()
        await assertEventually("the gap arrives") {
            recorder.messages.contains { if case .gap = $0 { return true } else { return false } }
        }
        XCTAssertEqual(client.resumePoints["mother_jobs"], 8)
    }

    // MARK: - Local Network permission

    func testWhenTheProbeSaysTheLocalNetworkIsDeniedTheStateIsLocalNetworkDenied() async throws {
        let port = try await TestWebSocketServer.unusedPort()
        let probe = FakeLocalNetworkProbe(denied: true)
        let client = makeClient(port: port, probe: probe)
        let recorder = ClientRecorder(client)
        client.start()

        await assertEventually("the client reports localNetworkDenied") { client.state == .localNetworkDenied }
        await assertEventually("the client keeps retrying") { probe.calls.count >= 2 }
        XCTAssertEqual(client.state, .localNetworkDenied)
        XCTAssertFalse(recorder.states.contains(.unreachable), "A denial is never reported as unreachable")
        XCTAssertNil(recorder.states.compactMap(notPairedReason).first, "A denial is never notPaired")
    }

    func testWhenTheProbeSaysTheLocalNetworkIsNotDeniedAFailureIsUnreachable() async throws {
        let port = try await TestWebSocketServer.unusedPort()
        let probe = FakeLocalNetworkProbe(denied: false)
        let client = makeClient(port: port, probe: probe)
        client.start()

        await assertEventually("the client reports unreachable") { client.state == .unreachable }
        XCTAssertNotEqual(client.state, .localNetworkDenied)
        let call = try XCTUnwrap(probe.calls.first, "The probe is asked about the address that failed")
        XCTAssertEqual(call.host, "127.0.0.1")
        XCTAssertEqual(call.port, port)
    }

    // MARK: - Handshake timeout

    func testAServerThatAcceptsTheUpgradeButNeverSpeaksIsUnreachableAfterTheHandshakeTimeoutAndRetried() async throws {
        let server = try await startServer(onReady: nil)
        let client = makeClient(port: server.port, handshakeTimeout: 0.3)
        client.start()

        XCTAssertEqual(client.state, .connecting)
        await assertEventually("the client gives up on the silent socket") { client.state == .unreachable }
        XCTAssertFalse(client.connected)
        await assertEventually("the client retries with a fresh socket") { server.acceptedConnectionCount >= 2 }
    }

    // MARK: - W11-2: what the phone never sends

    func testTheRefusedVerbsAreNeverEncodedForSending() throws {
        let client = makeClient(port: 1)
        XCTAssertNil(client.encodeForSend(ClientDecisionAnswer(requestId: "r1", choiceId: "yes")))
        XCTAssertNil(client.encodeForSend(ClientMotherResume(jobId: "j1", answer: "go")))
        XCTAssertNil(client.encodeForSend(ClientMotherAction(jobId: "j1", action: "cancel")))
        for type in ["approval_answer", "session_queue_watch", "session_queue_take_back", "session_queue_remove"] {
            XCTAssertNil(client.encodeForSend(WireStandIn(type: type)), "\(type) must be refused")
        }
    }

    func testTheReadOnlyVerbsAreEncodedForSending() throws {
        let client = makeClient(port: 1)
        XCTAssertEqual(encodedType(client.encodeForSend(ClientSessionList())), "session_list")
        XCTAssertEqual(encodedType(client.encodeForSend(ClientFocusList())), "focus_list")
        XCTAssertEqual(encodedType(client.encodeForSend(ClientSessionAttach(tag: "cody-1"))), "session_attach")
        XCTAssertEqual(encodedType(client.encodeForSend(ClientActivitySnapshotRequest(tag: "cody-1"))),
                       "activity_snapshot_request")
    }

    func testTheOutboundPolicyRefusesTheMessageQueueVerbs() {
        for type in ["session_queue_watch", "session_queue_take_back", "session_queue_remove"] {
            XCTAssertFalse(OutboundPolicy.allowedTypes.contains(type), "\(type) must be refused (W11-16)")
            XCTAssertFalse(OutboundPolicy.allows(type: type))
        }
    }

    func testAHostIsEncodedWhenGivenAndTheKeyIsAbsentWhenNot() throws {
        func object<T: Encodable>(_ value: T) throws -> [String: Any] {
            try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(value)) as? [String: Any])
        }
        XCTAssertEqual(try object(ClientSessionList(host: "kobe"))["host"] as? String, "kobe")
        XCTAssertFalse(try object(ClientSessionList()).keys.contains("host"), "A nil host is omitted, not null")
        XCTAssertFalse(try object(ClientSessionList(host: nil)).keys.contains("host"))
    }

    func testSendingARefusedVerbPutsNothingOnTheWireAndAnAllowedVerbFollowsTheHandshake() async throws {
        let server = try await startServer()
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("the client is connected and has sent its handshake") {
            client.connected && self.texts(of: server).count >= 2
        }

        client.send(ClientDecisionAnswer(requestId: "r1", choiceId: "yes"))
        client.send(ClientMotherResume(jobId: "j1", answer: "go"))
        client.send(ClientMotherAction(jobId: "j1", action: "cancel"))
        client.send(WireStandIn(type: "approval_answer"))
        client.send(WireStandIn(type: "session_queue_watch"))
        client.send(WireStandIn(type: "session_queue_take_back"))
        client.send(WireStandIn(type: "session_queue_remove"))
        client.send(ClientSessionList())

        await assertEventually("the allowed frame arrives") { self.texts(of: server).count >= 3 }
        await observationWindow(0.2)
        let types = texts(of: server).map { wireType($0) }
        XCTAssertEqual(types, ["hello", "subscribe", "session_list"],
                       "Only the allowed verb may reach the server after the handshake")
    }

    // MARK: - The allow-list: a network peer is read-only

    /// The verbs the daemon's `NETWORK_ALLOWED` list lets a network peer send; nothing else leaves the phone.
    private let allowedWireTypes = [
        "activity_snapshot_request", "focus_list", "hello", "model_catalog_request", "model_defaults_request",
        "ping", "pty_detach", "pty_list", "session_attach", "session_detach", "session_list",
        "session_model_get", "subscribe",
    ]

    /// Every state-changing verb the phone has a button for, the pairing verbs (never sent on this
    /// socket), and a verb nobody has invented yet: an allow-list refuses all of them.
    private let refusedWireTypes = [
        "perri_action", "session_send", "session_interrupt", "close_pane", "session_model_set",
        "session_control", "session_spawn", "approval_answer", "decision_answer", "mother_action",
        "mother_resume", "session_queue_watch", "session_queue_take_back", "session_queue_remove",
        "device_unpair_self", "pair", "pair_check", "some_future_verb",
    ]

    func testOnlyTheThirteenReadOnlyVerbsAreAllowed() {
        XCTAssertEqual(OutboundPolicy.allowedTypes, Set(allowedWireTypes))
        XCTAssertEqual(OutboundPolicy.allowedTypes.count, 13)
        for type in allowedWireTypes {
            XCTAssertTrue(OutboundPolicy.allows(type: type), "\(type) is read-only and must be allowed")
        }
    }

    func testEveryOtherVerbIsRefusedByThePolicyAndNeverEncodedForSending() {
        let client = makeClient(port: 1)
        for type in refusedWireTypes {
            XCTAssertFalse(OutboundPolicy.allows(type: type), "\(type) must be refused")
            XCTAssertNil(client.encodeForSend(WireStandIn(type: type)), "\(type) must not be encoded for the socket")
        }
    }

    func testAnUnknownOrEmptyVerbIsRefused() {
        for type in ["", " ", "SESSION_LIST", "session_list ", "perri_action2"] {
            XCTAssertFalse(OutboundPolicy.allows(type: type), "\"\(type)\" is not an allowed verb")
        }
    }

    func testEveryAllowedVerbIsEncodedForSendingWithItsType() {
        let client = makeClient(port: 1)
        for type in allowedWireTypes {
            XCTAssertEqual(encodedType(client.encodeForSend(WireStandIn(type: type))), type)
        }
    }

    func testPerriActionsAndSessionSendsAreNeverEncodedForSending() {
        let client = makeClient(port: 1)
        XCTAssertNil(client.encodeForSend(ClientPerriAction(action: "approve", prNumber: 1, repo: "r")))
        XCTAssertNil(client.encodeForSend(ClientPerriAction(action: "load_pr", prNumber: 1, repo: "r", tag: "perri")))
        XCTAssertNil(client.encodeForSend(ClientSessionSend(tag: "t", text: "x", images: [])))
    }

    func testSendingAMutatingOrUnknownVerbPutsNothingOnTheWire() async throws {
        let server = try await startServer()
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("the client is connected and has sent its handshake") {
            client.connected && self.texts(of: server).count >= 2
        }

        client.send(ClientPerriAction(action: "approve", prNumber: 1, repo: "r"))
        client.send(ClientSessionSend(tag: "t", text: "x", images: []))
        client.send(WireStandIn(type: "session_interrupt"))
        client.send(WireStandIn(type: "close_pane"))
        client.send(WireStandIn(type: "session_model_set"))
        client.send(WireStandIn(type: "pair"))
        client.send(WireStandIn(type: "some_future_verb"))
        client.send(ClientSessionList())

        await assertEventually("the allowed frame arrives") { self.texts(of: server).count >= 3 }
        await observationWindow(0.2)
        XCTAssertEqual(texts(of: server).map { wireType($0) }, ["hello", "subscribe", "session_list"],
                       "Only the allowed verb may reach the server after the handshake")
    }

    func testTheWebSocketTransportCannotMutate() {
        let client = makeClient(port: 1)
        XCTAssertFalse(client.canMutate)
        XCTAssertFalse((client as any DaemonTransport).canMutate, "Through the protocol too, not just the concrete type")
    }

    // MARK: - The Act verbs (slice 4)

    /// The sixteen verbs a paired device holding Act may send. Not network verbs: they are not in
    /// `allowedTypes`, which stays the daemon's thirteen.
    private let actWireTypes = [
        "device_act_confirm", "device_act_send", "device_act_answer", "device_act_approve", "device_act_decide",
        "device_act_perri_queue", "device_act_stop", "device_act_status", "device_act_pair_watch",
        "device_act_perri_start", "device_act_perri_decide", "perri_review_read", "device_act_perri_auto",
        "device_perri_auto_off", "device_act_session_create", "new_session_options_get",
    ]

    func testTheActVerbsAreExactlyTheSixteenTheDaemonHandlesForAPairedDevice() {
        XCTAssertEqual(OutboundPolicy.actDeviceTypes, Set(actWireTypes))
        XCTAssertEqual(OutboundPolicy.actDeviceTypes.count, 16)
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("device_act_perri_queue"))
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("device_act_pair_watch"))
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("device_act_perri_start"))
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("device_act_perri_decide"))
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("perri_review_read"))
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("device_act_perri_auto"))
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.contains("device_perri_auto_off"))
    }

    func testTheActVerbsAreApartFromTheNetworkVerbsAndThePushVerbs() {
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.isDisjoint(with: OutboundPolicy.allowedTypes))
        XCTAssertTrue(OutboundPolicy.actDeviceTypes.isDisjoint(with: OutboundPolicy.pairedDeviceTypes))
        XCTAssertEqual(OutboundPolicy.allowedTypes, Set(allowedWireTypes), "the network list did not move")
        XCTAssertEqual(OutboundPolicy.allowedTypes.count, 13)
    }

    func testThePolicyAllowsEachActVerb() {
        for type in actWireTypes {
            XCTAssertTrue(OutboundPolicy.allows(type: type), "\(type)")
        }
    }

    func testThePolicyStillRefusesEveryOtherStateChangingVerbAndTheActVerbsTheDeviceNeverSends() {
        let stillRefused = [
            "session_send", "session_interrupt", "approval_answer", "session_answer_permission", "perri_action",
            "mother_resume", "device_act_accept", "device_act_roster",
        ]
        let client = makeClient(port: 1)
        for type in stillRefused {
            XCTAssertFalse(OutboundPolicy.allows(type: type), "\(type) must be refused")
            XCTAssertNil(client.encodeForSend(WireStandIn(type: type)), "\(type) must not be encoded for the socket")
        }
    }

    func testEveryActVerbIsEncodedForSendingWithItsType() {
        let client = makeClient(port: 1)
        let proof = ActProofWire(actionId: "6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a11", createdAtMs: 1, sig: "sig")

        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDeviceActStatus(host: "studio", actionIds: ["6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a11"]))),
                       "device_act_status")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDeviceActConfirm(grantId: "g", publicKey: "k", signature: "s"))), "device_act_confirm")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDeviceActSend(host: "studio", tag: "cody-1", text: "hi", proof: proof))), "device_act_send")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDeviceActStop(host: "studio", tag: "cody-1", turnId: "t7", proof: proof))), "device_act_stop")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDeviceActAnswer(host: "studio", tag: "cody-1", toolUseId: nil, turnId: "t7", blockIndex: 0,
                                  optionIndex: 0, optionLabel: "Yes", proof: proof))), "device_act_answer")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDeviceActPerriQueue(host: "studio", op: .hold, repo: "example-org/app", number: 102,
                                      reason: "parked", deferredTo: nil, until: nil, resurfaceOnNewHead: nil,
                                      untilHeadChanges: nil, proof: proof))), "device_act_perri_queue")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDeviceActPairWatch(nonce: "AAECAwQFBgcICQoLDA0ODw", proof: proof))), "device_act_pair_watch")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDeviceActPerriStart(host: "studio", proof: proof))), "device_act_perri_start")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDeviceActPerriDecide(host: "studio", decisionId: "d", cardDigest: "c", reviewDigest: "r",
                                       nonce: "n", answer: .leave, proof: proof))), "device_act_perri_decide")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientPerriReviewRead(host: "studio", decisionId: "d"))), "perri_review_read")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDeviceActPerriAuto(host: "studio", op: .arm, scopeDigest: "d", proof: proof))),
                       "device_act_perri_auto")
        XCTAssertEqual(encodedType(client.encodeForSend(
            ClientDevicePerriAutoOff(host: "studio", actionId: "6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a11"))),
                       "device_perri_auto_off")
    }

    func testTheTransportReportsTheFeaturesOfTheWelcomeIncludingAct() async throws {
        let actWelcome = #"{"type":"welcome","protocol_version":4,"daemon_pid":4242,"features":["ws","pair","hosts","act"]}"#
        let server = try await startServer(onReady: { $0.send(actWelcome) })
        let client = makeClient(port: server.port)
        XCTAssertTrue((client as any DaemonTransport).features.isEmpty, "none before the first Welcome")

        client.start()

        await assertEventually("the client connects") { client.state == .connected }
        XCTAssertEqual((client as any DaemonTransport).features, ["ws", "pair", "hosts", "act"])
        XCTAssertTrue((client as any DaemonTransport).features.contains("act"))
    }

    func testAPrimaryThatDoesNotListActIsNotReportedAsServingIt() async throws {
        let server = try await startServer()
        let client = makeClient(port: server.port)

        client.start()

        await assertEventually("the client connects") { client.state == .connected }
        XCTAssertFalse((client as any DaemonTransport).features.contains("act"))
    }

    func testAnEncodedActStatusCarriesItsHostAndIds() throws {
        let client = makeClient(port: 1)

        let body = try XCTUnwrap(client.encodeForSend(ClientDeviceActStatus(host: "studio", actionIds: ["a", "b"])))

        let object = try XCTUnwrap(JSONSerialization.jsonObject(with: body) as? [String: Any])
        XCTAssertEqual(object["host"] as? String, "studio")
        XCTAssertEqual(object["action_ids"] as? [String], ["a", "b"])
    }

    // MARK: - Reconfiguration

    func testChangingThePortWhileRunningReconnectsToTheNewAddress() async throws {
        let first = try await startServer()
        let second = try await startServer()
        let client = makeClient(port: first.port)
        client.start()
        await assertEventually("connected to the first server") { client.connected && first.acceptedConnectionCount == 1 }

        client.port = second.port

        await assertEventually("connected to the second server") {
            client.state == .connected && second.acceptedConnectionCount >= 1
        }
        await assertEventually("the second server hears the handshake") { self.texts(of: second).count >= 2 }
        XCTAssertEqual(first.acceptedConnectionCount, 1, "The old address is not retried")
    }

    func testChangingTheHostWhileRunningReconnects() async throws {
        let server = try await startServer()
        let client = makeClient(port: server.port, host: "127.0.0.1")
        client.start()
        await assertEventually("connected") { client.connected && server.acceptedConnectionCount == 1 }

        client.host = "localhost"

        await assertEventually("reconnected through the new host name") {
            server.acceptedConnectionCount >= 2 && client.state == .connected
        }
    }
}
