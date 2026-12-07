// NostromoKit — WebSocketClientReconnectTests.swift
//
// The client's quiet reconnect (rules R1-R5, `ReconnectGrace`) and its backoff bookkeeping, driven
// with an injected clock and injected sleeps: nothing here waits for a timer.
//
//   - `FakeClock` is the `now` the client reads; a test moves it.
//   - `ControlledSleep` is the backoff `sleep` and the handshake `deadlineSleep` (the client's
//     `deadlineSleep` parameter is the seam added for these tests; it defaults to a real sleep). A
//     call records its duration and waits until the test releases it (or the client cancels it).
//     In auto mode it moves the fake clock by the duration and returns at once.
//   - The server side is the loopback `TestWebSocketServer`. Its `onReady` is swapped while the
//     client is connected, to make the next attempt fail fast (drop the socket), hang (say nothing)
//     or answer "not paired". Attempts are counted from the server's accepted connections.
//
// `assertEventually` polls for the client's asynchronous steps; it is not what decides any outcome.

import XCTest
import Combine
@testable import NostromoKit

private let welcome = #"{"type":"welcome","protocol_version":4,"daemon_pid":4242,"features":["ws","pair","hosts"]}"#
private let unauthorized = #"{"type":"unauthorized","reason":"revoked"}"#

final class FakeClock: @unchecked Sendable {
    private let lock = NSLock()
    private let start = Date(timeIntervalSinceReferenceDate: 800_000_000)
    private var elapsed: TimeInterval = 0

    var now: Date { lock.lock(); defer { lock.unlock() }; return start.addingTimeInterval(elapsed) }
    var seconds: TimeInterval { lock.lock(); defer { lock.unlock() }; return elapsed }
    func advance(by seconds: TimeInterval) { lock.lock(); elapsed += seconds; lock.unlock() }
}

/// A `sleep` the test controls. Call `n` (0-based) waits until `release(n)` / `releaseAll()` or until
/// its task is cancelled, except the first `ignoringCancelFor` calls, which only `release` ends.
final class ControlledSleep: @unchecked Sendable {
    private let lock = NSLock()
    private let clock: FakeClock?
    private let ignoringCancelFor: Int
    private var recorded: [TimeInterval] = []
    private var pending: [Int: CheckedContinuation<Void, Never>] = [:]
    private var released: Set<Int> = []
    private var resumed: Set<Int> = []

    /// `clock` set: auto mode, each sleep advances it and returns.
    init(autoAdvancing clock: FakeClock? = nil, ignoringCancelFor: Int = 0) {
        self.clock = clock
        self.ignoringCancelFor = ignoringCancelFor
    }

    var durations: [TimeInterval] { lock.lock(); defer { lock.unlock() }; return recorded }
    var calls: Int { durations.count }
    /// Calls that have started and not yet returned.
    var waiting: Int { lock.lock(); defer { lock.unlock() }; return pending.count }
    func hasResumed(_ index: Int) -> Bool { lock.lock(); defer { lock.unlock() }; return resumed.contains(index) }

    func sleep(_ seconds: TimeInterval) async {
        lock.lock()
        recorded.append(seconds)
        let index = recorded.count - 1
        lock.unlock()
        if let clock {
            clock.advance(by: seconds)
            await Task.yield()
            return
        }
        await withTaskCancellationHandler {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                lock.lock()
                if released.contains(index) {
                    lock.unlock()
                    continuation.resume()
                } else {
                    pending[index] = continuation
                    lock.unlock()
                }
            }
        } onCancel: {
            guard index >= ignoringCancelFor else { return }
            self.release(index)
        }
        lock.lock(); resumed.insert(index); lock.unlock()
    }

    func release(_ index: Int) {
        lock.lock()
        let continuation = pending.removeValue(forKey: index)
        if continuation == nil { released.insert(index) }
        lock.unlock()
        continuation?.resume()
    }

    func releaseAll() {
        lock.lock()
        let all = Array(pending.values)
        pending = [:]
        lock.unlock()
        all.forEach { $0.resume() }
    }
}

@MainActor
final class WebSocketClientReconnectTests: XCTestCase {

    private struct Event { let state: ConnectionState; let at: TimeInterval; let sleeps: Int; let quiet: Bool }

    private var servers: [TestWebSocketServer] = []
    private var clients: [WebSocketClient] = []
    private var bag: [AnyCancellable] = []

    private let clock = FakeClock()
    private var backoff = ControlledSleep()
    private let deadline = ControlledSleep()
    private var events: [Event] = []
    private var quietEver = false

    override func tearDown() async throws {
        for client in clients { client.stop() }
        for server in servers { server.stop() }
        backoff.releaseAll()
        deadline.releaseAll()
        clients = []; servers = []; bag = []; events = []
        try await super.tearDown()
    }

    // MARK: Helpers

    private func startServer() async throws -> TestWebSocketServer {
        let server = try await TestWebSocketServer.start(onReady: { $0.send(welcome) })
        servers.append(server)
        return server
    }

    private func makeClient(port: UInt16, probe: FakeLocalNetworkProbe = FakeLocalNetworkProbe()) -> WebSocketClient {
        let credential = DeviceCredential(token: "tok_Zm9vYmFyLXRlc3QtdG9rZW4", deviceId: "dev-1",
                                          serverId: "srv-1", name: "Test Phone")
        let clock = self.clock, backoff = self.backoff, deadline = self.deadline
        let client = WebSocketClient(host: "127.0.0.1", port: port, credential: credential, probe: probe,
                                     initialBackoff: 1, maxBackoff: 30, pingInterval: 30, handshakeTimeout: 10,
                                     now: { clock.now },
                                     sleep: { await backoff.sleep($0) },
                                     deadlineSleep: { await deadline.sleep($0) })
        clients.append(client)
        client.$state.sink { [weak self, weak client] state in
            guard let self, let client else { return }
            self.events.append(Event(state: state, at: self.clock.seconds, sleeps: self.backoff.calls,
                                     quiet: client.isReconnectingQuietly))
        }.store(in: &bag)
        client.$isReconnectingQuietly.sink { [weak self] in if $0 { self?.quietEver = true } }.store(in: &bag)
        return client
    }

    /// A client that is connected to a server (and has recorded that).
    private func connectedClient() async throws -> (WebSocketClient, TestWebSocketServer) {
        let server = try await startServer()
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("connected", timeout: 5) { client.connected }
        return (client, server)
    }

    private func failFast(_ server: TestWebSocketServer) { server.onReady = { $0.cancel() } }
    private func hang(_ server: TestWebSocketServer) { server.onReady = nil }
    private func refuse(_ server: TestWebSocketServer) {
        server.onReady = { connection in
            connection.send(unauthorized)
            connection.close(code: .applicationCode(4001))
        }
    }

    private func settle() async { for _ in 0..<50 { await Task.yield() } }

    private func unreachableEvents() -> [Event] { events.filter { $0.state == .unreachable } }

    // MARK: - The window (R1, R2)

    func testQuietReconnectAgainstAFailingEndpointStaysConnectingUntilTheWindowEndsThenPublishes() async throws {
        backoff = ControlledSleep(autoAdvancing: clock)
        let (client, server) = try await connectedClient()
        failFast(server)

        client.foreground(backgroundedFor: 60)
        XCTAssertTrue(client.isReconnectingQuietly)
        XCTAssertEqual(client.state, .connecting)

        await assertEventually("unreachable is published", timeout: 10) { client.state == .unreachable }
        client.stop()

        let first = try XCTUnwrap(unreachableEvents().first)
        XCTAssertEqual(first.at, ReconnectGrace.window, "the first failure at or after 8 s is the one published")
        XCTAssertEqual(first.sleeps, 8, "every earlier failure waited the backoff and stayed connecting")
        XCTAssertFalse(first.quiet, "quiet is off once the result is published")
        XCTAssertTrue(backoff.durations.prefix(8).allSatisfy { $0 == 1 }, "inside the window the backoff stays at its start")
    }

    func testAHangingHandshakeInsideTheWindowIsEndedByTheTenSecondDeadlineThenPublished() async throws {
        let (client, server) = try await connectedClient()
        hang(server)

        client.foreground(backgroundedFor: 60)
        await assertEventually("the attempt is waiting on its deadline", timeout: 5) { self.deadline.waiting == 1 }
        XCTAssertEqual(self.deadline.durations.last, 10, "every attempt is bounded by the handshake deadline")
        XCTAssertEqual(client.state, .connecting)
        XCTAssertTrue(client.isReconnectingQuietly)

        clock.advance(by: 10)
        deadline.releaseAll()

        await assertEventually("the deadline ends the attempt and unreachable is published", timeout: 5) {
            client.state == .unreachable
        }
        XCTAssertFalse(client.isReconnectingQuietly)
        XCTAssertEqual(unreachableEvents().first?.at, 10)
    }

    func testAFastFailingRetryLoopInsideTheWindowNeverPublishesEarlyAndAlwaysAwaitsTheBackoff() async throws {
        let (client, server) = try await connectedClient()
        failFast(server)
        client.foreground(backgroundedFor: 60)

        for round in 0..<5 {
            await assertEventually("sleep \(round) is awaited", timeout: 5) {
                self.backoff.calls == round + 1 && self.backoff.waiting == 1
            }
            // The initial connection plus one attempt per awaited backoff plus the first attempt.
            XCTAssertEqual(server.acceptedConnectionCount, 2 + round)
            await settle()
            XCTAssertEqual(server.acceptedConnectionCount, 2 + round, "no attempt starts before the sleep returns")
            XCTAssertEqual(client.state, .connecting)
            XCTAssertTrue(client.isReconnectingQuietly)
            backoff.release(round)
        }
        XCTAssertTrue(unreachableEvents().isEmpty, "the window never ended, so nothing was published")
    }

    func testNotPairedInsideTheWindowIsPublishedAtOnceAndEndsIt() async throws {
        let (client, server) = try await connectedClient()
        refuse(server)

        client.foreground(backgroundedFor: 60)
        await assertEventually("notPaired is published", timeout: 5) {
            if case .notPaired = client.state { return true } else { return false }
        }
        XCTAssertFalse(client.isReconnectingQuietly)
        XCTAssertEqual(client.state, .notPaired(reason: "revoked"))
        XCTAssertEqual(backoff.calls, 0, "no backoff, no retry")
        XCTAssertEqual(events.last?.at, 0, "no time had to pass")
    }

    func testLocalNetworkDeniedInsideTheWindowIsPublishedAtOnceAndEndsIt() async throws {
        let probe = FakeLocalNetworkProbe(denied: false)
        let server = try await startServer()
        let client = makeClient(port: server.port, probe: probe)
        client.start()
        await assertEventually("connected", timeout: 5) { client.connected }
        failFast(server)
        probe.denied = true

        client.foreground(backgroundedFor: 60)
        await assertEventually("localNetworkDenied is published", timeout: 5) { client.state == .localNetworkDenied }
        XCTAssertFalse(client.isReconnectingQuietly)
        XCTAssertEqual(events.last?.at, 0, "no time had to pass")
        XCTAssertTrue(unreachableEvents().isEmpty)
    }

    // MARK: - R5: a natural drop is not a deliberate one

    func testANaturalDropNeverOpensAWindow() async throws {
        let (client, server) = try await connectedClient()
        failFast(server)

        server.connection(at: 0)?.cancel()
        await assertEventually("the drop is published as unreachable", timeout: 5) { client.state == .unreachable }
        XCTAssertFalse(quietEver)
        XCTAssertFalse(client.isReconnectingQuietly)
    }

    func testANaturalDropThenAForegroundBeforeRunResumesIsStillANaturalDrop() async throws {
        let (client, server) = try await connectedClient()
        failFast(server)

        client.failCurrentChannel()           // what a failed ping does
        client.foreground(backgroundedFor: 60) // arrives before run() has noticed
        XCTAssertFalse(client.isReconnectingQuietly, "the app did not end that link")

        await assertEventually("the failure is published as classified", timeout: 5) { client.state == .unreachable }
        XCTAssertFalse(quietEver)
        XCTAssertEqual(unreachableEvents().first?.at, 0)
    }

    // MARK: - Refresh when not connected

    func testRefreshWhileUnreachableMakesOneAttemptAndKeepsTheBanner() async throws {
        let probe = FakeLocalNetworkProbe(denied: false)
        let port = try await TestWebSocketServer.unusedPort()
        let client = makeClient(port: port, probe: probe)
        client.start()
        await assertEventually("unreachable and waiting out the backoff", timeout: 5) {
            client.state == .unreachable && self.backoff.waiting == 1
        }
        let before = events.count
        XCTAssertEqual(probe.calls.count, 1)

        client.refreshNow()

        await assertEventually("exactly one more attempt", timeout: 5) {
            probe.calls.count == 2 && self.backoff.calls == 2
        }
        await settle()
        XCTAssertEqual(probe.calls.count, 2)
        XCTAssertEqual(client.state, .unreachable)
        XCTAssertFalse(events.dropFirst(before).contains { $0.state == .connecting }, "the banner never went away")
        XCTAssertFalse(quietEver, "Refresh does not open a window when not connected")
    }

    func testRefreshInsideAnOpenWindowDoesNotExtendIt() async throws {
        let (client, server) = try await connectedClient()
        hang(server)
        client.foreground(backgroundedFor: 60)
        await assertEventually("the attempt is waiting on its deadline", timeout: 5) { self.deadline.waiting == 1 }

        clock.advance(by: 5)
        client.refreshNow()
        await settle()
        XCTAssertEqual(server.acceptedConnectionCount, 2, "the attempt in flight is not killed and restarted")
        XCTAssertTrue(client.isReconnectingQuietly)

        clock.advance(by: 3)                    // t = 8: the original window's end
        deadline.releaseAll()
        await assertEventually("published at the original end", timeout: 5) { client.state == .unreachable }
        XCTAssertEqual(unreachableEvents().first?.at, 8)
        XCTAssertFalse(client.isReconnectingQuietly)
    }

    // MARK: - stop() and the wait handle

    func testStopThenStartPublishesTheFirstFailureAndAwaitsTheFirstBackoff() async throws {
        let (client, server) = try await connectedClient()
        failFast(server)

        client.foreground(backgroundedFor: 60)  // marks the channel as dropped on purpose
        client.stop()
        client.start()

        await assertEventually("the first failure is published and its backoff awaited", timeout: 5) {
            self.backoff.waiting == 1
        }
        XCTAssertEqual(server.acceptedConnectionCount, 2, "one attempt, not a swallowed one and a second")
        XCTAssertEqual(client.state, .unreachable)
        XCTAssertFalse(client.isReconnectingQuietly)
    }

    func testAPendingRetryDoesNotSurviveStopThenStart() async throws {
        let server = try await TestWebSocketServer.start(onReady: nil)
        servers.append(server)
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("the first attempt waits on its deadline", timeout: 5) { self.deadline.waiting == 1 }

        client.retryNow()                       // during the attempt: retryPending
        client.stop()
        failFast(server)
        client.start()

        await assertEventually("the first backoff is awaited", timeout: 5) { self.backoff.waiting == 1 }
        XCTAssertEqual(server.acceptedConnectionCount, 2, "the stale retry did not skip the first backoff")
    }

    func testTryNowAfterStopThenStartWakesTheNewRunsWait() async throws {
        // The first run's wait ignores cancellation until released, so it ends AFTER the new run
        // has made its own handle.
        backoff = ControlledSleep(ignoringCancelFor: 1)
        let port = try await TestWebSocketServer.unusedPort()
        let client = makeClient(port: port)
        client.start()
        await assertEventually("first run waits", timeout: 5) { self.backoff.calls == 1 }

        client.stop()
        client.start()
        await assertEventually("second run waits", timeout: 5) { self.backoff.calls == 2 }

        backoff.release(0)                      // the old run resumes and must leave the new handle alone
        for _ in 0..<1000 where !backoff.hasResumed(0) { await Task.yield() }
        await settle()

        client.retryNow()
        await assertEventually("the new run's wait was woken: a third attempt, a third sleep", timeout: 5) {
            self.backoff.calls == 3
        }
    }

    // MARK: - retryPending

    func testARetryRequestedDuringAnAttemptThatSucceedsDoesNotSkipTheNextBackoff() async throws {
        let server = try await TestWebSocketServer.start(onReady: nil)
        servers.append(server)
        let client = makeClient(port: server.port)
        client.start()
        await assertEventually("the attempt waits on its deadline", timeout: 5) { self.deadline.waiting == 1 }

        client.retryNow()
        server.connection(at: 0)?.send(welcome)
        await assertEventually("connected", timeout: 5) { client.connected }

        failFast(server)
        server.connection(at: 0)?.cancel()      // a natural drop
        await assertEventually("the next backoff is awaited", timeout: 5) { self.backoff.waiting == 1 }
        XCTAssertEqual(server.acceptedConnectionCount, 1, "the drop is followed by the wait, not by an attempt at once")
        XCTAssertEqual(client.state, .unreachable)
    }
}
