// NostromoKit — WatchRelayTransportTests.swift
//
// The Apple Watch reads the primary through the iPhone. What these guard:
//   * one snapshot request, and its frames reach the app in order with their host, dated by the primary;
//   * a failure publishes nothing and keeps the last frames (an unknown count is never shown as zero), and
//     an unreachable iPhone is said apart from an unreachable primary;
//   * with the iPhone away, at most one request a minute is queued, and only one copy of the token at a time;
//   * no reply in time is an unreachable iPhone, and the late reply changes nothing;
//   * a revoked watch empties itself and never asks again;
//   * a rate limit is honoured;
//   * a snapshot too large for the watch link is said as that, keeping the last frames;
//   * the phone's application context is taken only when newer than what the watch has;
//   * the watch can change nothing.
// The iPhone is a scripted fake; the snapshot is the committed wire golden, read by path.

import Combine
import XCTest
@testable import NostromoKit

/// `tests/fixtures/watch/http-snapshot-response.json`, byte for byte (five levels up is the repository root).
func goldenWatchSnapshot(from filePath: String = #filePath) throws -> Data {
    var url = URL(fileURLWithPath: filePath)
    for _ in 0..<5 { url.deleteLastPathComponent() }
    url = url.appendingPathComponent("tests/fixtures/watch/http-snapshot-response.json")
    guard FileManager.default.fileExists(atPath: url.path) else {
        XCTFail("fixture not found at \(url.path)")
        throw ActFixtureError.missing
    }
    return try Data(contentsOf: url)
}

/// Answers each request with the next scripted step (a step with a gate answers when the gate opens), and
/// records what was sent, queued and cancelled. Once the script is used up the primary is unreachable.
private final class ScriptedWatchRelay: WatchRelaying, @unchecked Sendable {
    struct Step {
        var gate: TvGate?
        let result: Result<WatchRelayResponse, WatchRelayFailure>

        static func status(_ status: Int, _ body: Data = Data(), retryAfter: String? = nil) -> Step {
            let headers = retryAfter.map { ["Retry-After": $0] } ?? [:]
            return Step(result: .success(WatchRelayResponse(status: status, headers: headers, body: body)))
        }
        static func ok(_ body: Data) -> Step { status(200, body) }
        static func error(_ status: Int, _ word: String) -> Step {
            self.status(status, Data(#"{"error":"\#(word)"}"#.utf8))
        }
        static func fail(_ failure: WatchRelayFailure) -> Step { Step(result: .failure(failure)) }

        func held(by gate: TvGate) -> Step { Step(gate: gate, result: result) }
    }

    enum QueueEvent: Equatable {
        case queued(WatchRelayRequest)
        case cancelled
    }

    private let lock = NSLock()
    private var script: [Step]
    private var _reachable = true
    private var _sent: [WatchRelayRequest] = []
    private var _events: [QueueEvent] = []

    init(_ script: [Step]) { self.script = script }

    var isReachable: Bool {
        get { lock.withLock { _reachable } }
        set { lock.withLock { _reachable = newValue } }
    }
    var sent: [WatchRelayRequest] { lock.withLock { _sent } }
    var events: [QueueEvent] { lock.withLock { _events } }
    var queued: [WatchRelayRequest] {
        events.compactMap { if case .queued(let request) = $0 { return request } else { return nil } }
    }

    func send(_ request: WatchRelayRequest) async -> Result<WatchRelayResponse, WatchRelayFailure> {
        let step: Step? = lock.withLock {
            _sent.append(request)
            return script.isEmpty ? nil : script.removeFirst()
        }
        await step?.gate?.wait()
        return step?.result ?? .failure(.unreachable)
    }

    func probeServerKey() async -> Result<String, WatchRelayFailure> { .failure(.unreachable) }

    func queue(_ request: WatchRelayRequest) { lock.withLock { _events.append(.queued(request)) } }
    func cancelQueued() { lock.withLock { _events.append(.cancelled) } }
}

@MainActor
final class WatchRelayTransportTests: XCTestCase {

    private let token = "watch-token"
    /// The golden's `as_of_ms`, on the primary's clock.
    private let goldenAsOfMs = 1_733_400_001_000

    /// The watch's own clock: deliberately nowhere near the primary's.
    private final class Clock {
        var now = Date(timeIntervalSince1970: 1_800_000_000)
    }

    private final class Rig {
        let relay: ScriptedWatchRelay
        let transport: WatchRelayTransport
        let clock = Clock()
        var published: [HostedServerMsg] = []
        var connected: [Bool] = []
        var states: [ConnectionState] = []
        private var bag = Set<AnyCancellable>()

        @MainActor
        init(_ relay: ScriptedWatchRelay, token: String, replyTimeout: Duration) {
            self.relay = relay
            transport = WatchRelayTransport(relay: relay, token: token, now: { [clock] in clock.now },
                                            replyTimeout: replyTimeout)
            transport.framePublisher.sink { [unowned self] in self.published.append($0) }.store(in: &bag)
            transport.connectedPublisher.sink { [unowned self] in self.connected.append($0) }.store(in: &bag)
            transport.connectionStatePublisher.sink { [unowned self] in self.states.append($0) }.store(in: &bag)
        }

        func advance(_ seconds: TimeInterval) { clock.now = clock.now.addingTimeInterval(seconds) }
    }

    private func makeRig(_ script: [ScriptedWatchRelay.Step] = [], replyTimeout: Duration = .seconds(5)) -> Rig {
        Rig(ScriptedWatchRelay(script), token: token, replyTimeout: replyTimeout)
    }

    /// The golden with another `as_of_ms`, keeping only its first `frames` frames.
    private func snapshot(asOfMs: Int, frames: Int) throws -> Data {
        var object = try tvBodyObject(goldenWatchSnapshot())
        let all = try XCTUnwrap(object["frames"] as? [Any])
        object["as_of_ms"] = asOfMs
        object["frames"] = Array(all.prefix(frames))
        return try JSONSerialization.data(withJSONObject: object)
    }

    private func wireType(_ msg: ServerMsg) -> String {
        switch msg {
        case .motherJobs: return "mother_jobs"
        case .sessionListResp: return "session_list_resp"
        case .focusListResp: return "focus_list_resp"
        case .focusRegistryUpdated: return "focus_registry_updated"
        case .approvalPending: return "approval_pending"
        case .decisionRequest: return "decision_request"
        case .decisionResolved: return "decision_resolved"
        case .hosts: return "hosts"
        case .deviceActState: return "device_act_state"
        case .deviceActOffer: return "device_act_offer"
        case .pushWaiting: return "push_waiting"
        default: return "not decoded as a snapshot frame"
        }
    }

    private func assertDate(_ date: Date?, isMs ms: Int, file: StaticString = #filePath, line: UInt = #line) {
        guard let date else { return XCTFail("no date", file: file, line: line) }
        XCTAssertEqual(date.timeIntervalSince1970, Double(ms) / 1000, accuracy: 0.001, file: file, line: line)
    }

    private func assertNothingPublished(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(rig.published.isEmpty, "nothing is published, so no count reads as zero", file: file, line: line)
        XCTAssertTrue(rig.transport.frames.isEmpty, file: file, line: line)
        XCTAssertNil(rig.transport.lastSuccess, file: file, line: line)
    }

    /// A rig holding the golden snapshot, followed by `script`.
    private func makeFreshRig(then script: [ScriptedWatchRelay.Step]) async throws -> Rig {
        let rig = makeRig([.ok(try goldenWatchSnapshot())] + script)
        await rig.transport.refresh()
        XCTAssertEqual(rig.transport.status, .fresh)
        return rig
    }

    private func assertStillHoldsTheGolden(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(rig.transport.frames.count, 11, "the last frames are kept", file: file, line: line)
        XCTAssertEqual(rig.published.count, 11, "nothing more is published", file: file, line: line)
        assertDate(rig.transport.lastSuccess, isMs: goldenAsOfMs, file: file, line: line)
    }

    // MARK: - The request

    func testTheSnapshotRequestCarriesTheWatchsTokenAndIsOneThePhoneRelays() throws {
        let request = WatchRelayTransport.snapshotRequest(token: token)

        XCTAssertEqual(request.method, "POST")
        XCTAssertEqual(request.path, "/v1/watch/snapshot")
        XCTAssertEqual(request.headers, ["Authorization": "Bearer watch-token",
                                         "Content-Type": "application/json",
                                         "Accept": "application/json"])
        XCTAssertEqual(request.body, Data("{}".utf8))
        XCTAssertNoThrow(try WatchRelay.validate(request))
    }

    func testARefreshSendsExactlyTheSnapshotRequest() async throws {
        let rig = try await makeFreshRig(then: [])

        XCTAssertEqual(rig.relay.sent, [WatchRelayTransport.snapshotRequest(token: token)])
        XCTAssertTrue(rig.relay.queued.isEmpty)
    }

    // MARK: - A good answer

    func testAFreshTransportHasAskedNothingAndShowsNothing() {
        let rig = makeRig()

        XCTAssertEqual(rig.transport.status, .idle)
        XCTAssertFalse(rig.transport.connected)
        XCTAssertEqual(rig.states.last, .connecting)
        XCTAssertTrue(rig.relay.sent.isEmpty)
        assertNothingPublished(rig)
    }

    func testASnapshotsFramesArePublishedInOrderWithTheirHosts() async throws {
        let rig = try await makeFreshRig(then: [])
        let wire = try XCTUnwrap(try tvBodyObject(goldenWatchSnapshot())["frames"] as? [[String: Any]])
        let types = wire.map { $0["type"] as? String ?? "" }
        let hosts = wire.map { $0["host"] as? String }

        XCTAssertEqual(rig.published.map { wireType($0.msg) }, types)
        XCTAssertEqual(rig.published.map(\.host), hosts)
        XCTAssertEqual(rig.transport.frames.map { wireType($0.msg) }, types)
        XCTAssertEqual(rig.transport.frames.map(\.host), hosts)
    }

    func testASnapshotIsDatedByThePrimarysClockAndMakesTheLinkConnected() async throws {
        let rig = try await makeFreshRig(then: [])

        assertDate(rig.transport.lastSuccess, isMs: goldenAsOfMs)
        XCTAssertTrue(rig.transport.connected)
        XCTAssertEqual(rig.connected.last, true)
        XCTAssertEqual(rig.states.last, .connected)
    }

    func testAnOkAnswerThatIsNotASnapshotIsCantReachAndKeepsTheLastFrames() async throws {
        for body in ["not json", "{}"] {
            let rig = try await makeFreshRig(then: [.ok(Data(body.utf8))])

            await rig.transport.refresh()

            XCTAssertEqual(rig.transport.status, .cantReachNostromo, body)
            assertStillHoldsTheGolden(rig)
        }
    }

    // MARK: - Starting, stopping, one at a time

    func testStartingFetchesASnapshot() async throws {
        let rig = makeRig([.ok(try goldenWatchSnapshot())])

        rig.transport.start()
        let fetched = await waitUntil { rig.transport.status == .fresh }

        XCTAssertTrue(fetched)
        XCTAssertEqual(rig.relay.sent.count, 1)
    }

    func testRefreshNowAndRetryNowEachFetchAgain() async throws {
        let golden = try goldenWatchSnapshot()
        let rig = try await makeFreshRig(then: [.ok(golden), .ok(golden)])

        rig.transport.refreshNow()
        let second = await waitUntil { rig.relay.sent.count == 2 && rig.transport.status == .fresh }
        rig.transport.retryNow()
        let third = await waitUntil { rig.relay.sent.count == 3 && rig.transport.status == .fresh }

        XCTAssertTrue(second)
        XCTAssertTrue(third)
    }

    func testARefreshWhileOneIsInFlightSendsNothingMore() async throws {
        let golden = try goldenWatchSnapshot()
        let gate = TvGate()
        let rig = makeRig([ScriptedWatchRelay.Step.ok(golden).held(by: gate), .ok(golden)])
        let first = Task { await rig.transport.refresh() }
        let inFlight = await waitUntil { rig.relay.sent.count == 1 }
        XCTAssertTrue(inFlight)
        XCTAssertEqual(rig.transport.status, .loading)
        XCTAssertFalse(rig.transport.connected)
        XCTAssertEqual(rig.states.last, .connecting)

        await rig.transport.refresh()

        XCTAssertEqual(rig.relay.sent.count, 1)
        await gate.open()
        await first.value
        XCTAssertEqual(rig.transport.status, .fresh)
    }

    func testAStoppedTransportAsksNothingAndCancelsWhatItQueuedUntilStartedAgain() async throws {
        let rig = makeRig([.ok(try goldenWatchSnapshot())])
        rig.relay.isReachable = false
        await rig.transport.refresh()

        rig.transport.stop()

        XCTAssertEqual(rig.relay.events.last, .cancelled)
        rig.relay.isReachable = true
        rig.advance(120)
        await rig.transport.refresh()
        XCTAssertTrue(rig.relay.sent.isEmpty)
        XCTAssertEqual(rig.relay.queued.count, 1)

        rig.transport.start()
        let fetched = await waitUntil { rig.transport.status == .fresh }
        XCTAssertTrue(fetched)
    }

    // MARK: - The iPhone is away

    func testAnUnreachableIPhoneSendsNothingSaysSoAndKeepsTheLastFrames() async throws {
        let rig = try await makeFreshRig(then: [])
        rig.relay.isReachable = false

        await rig.transport.refresh()

        XCTAssertEqual(rig.relay.sent.count, 1, "only the first, reachable, request")
        XCTAssertEqual(rig.transport.status, .phoneUnreachable)
        XCTAssertFalse(rig.transport.connected)
        XCTAssertEqual(rig.connected.last, false)
        XCTAssertEqual(rig.states.last, .unreachable)
        assertStillHoldsTheGolden(rig)
    }

    func testAtMostOneRequestAMinuteIsQueuedAndOnlyOneCopyIsEverWaiting() async {
        let rig = makeRig()
        rig.relay.isReachable = false
        let request = WatchRelayTransport.snapshotRequest(token: token)

        await rig.transport.refresh()
        rig.advance(1)
        await rig.transport.refresh()
        rig.advance(58)
        await rig.transport.refresh()
        XCTAssertEqual(rig.relay.queued, [request], "one in the first minute")

        rig.advance(2)
        await rig.transport.refresh()

        XCTAssertEqual(rig.relay.queued, [request, request])
        let events = rig.relay.events
        for (index, event) in events.enumerated() where event != .cancelled {
            XCTAssertEqual(index > 0 ? events[index - 1] : nil, .cancelled,
                           "the older token copy is cancelled before another is queued")
        }
        assertNothingPublished(rig)
    }

    func testAPhoneThatSaysItIsUnreachableIsReportedAndTheRequestQueued() async throws {
        let rig = try await makeFreshRig(then: [.fail(.phoneUnreachable)])

        await rig.transport.refresh()

        XCTAssertEqual(rig.transport.status, .phoneUnreachable)
        XCTAssertEqual(rig.relay.queued, [WatchRelayTransport.snapshotRequest(token: token)])
        assertStillHoldsTheGolden(rig)
    }

    func testNoReplyInTimeIsAnUnreachableIPhoneAndTheLateReplyIsIgnored() async throws {
        let golden = try goldenWatchSnapshot()
        let gate = TvGate()
        let rig = makeRig([ScriptedWatchRelay.Step.ok(golden).held(by: gate)], replyTimeout: .milliseconds(50))
        // So a transport that waits for the reply fails here instead of hanging the suite.
        let watchdog = Task { try? await Task.sleep(for: .seconds(5)); await gate.open() }
        let started = ContinuousClock().now

        await rig.transport.refresh()

        XCTAssertLessThan(started.duration(to: ContinuousClock().now), .seconds(3), "it gives up without the reply")
        XCTAssertEqual(rig.transport.status, .phoneUnreachable)
        XCTAssertEqual(rig.relay.queued, [WatchRelayTransport.snapshotRequest(token: token)])

        await gate.open()
        try await Task.sleep(for: .milliseconds(100))

        XCTAssertEqual(rig.transport.status, .phoneUnreachable)
        assertNothingPublished(rig)
        watchdog.cancel()
    }

    func testALateRefusalDoesNotUndoANewerSnapshot() async throws {
        let gate = TvGate()
        let rig = makeRig([ScriptedWatchRelay.Step.error(401, "revoked").held(by: gate),
                           .ok(try goldenWatchSnapshot())], replyTimeout: .milliseconds(250))
        let watchdog = Task { try? await Task.sleep(for: .seconds(5)); await gate.open() }
        await rig.transport.refresh()
        await rig.transport.refresh()
        XCTAssertEqual(rig.transport.status, .fresh)

        await gate.open()
        try await Task.sleep(for: .milliseconds(100))

        XCTAssertEqual(rig.transport.status, .fresh)
        assertStillHoldsTheGolden(rig)
        watchdog.cancel()
    }

    // MARK: - The primary does not answer well

    func testAPhoneThatCannotGetAnAnswerIsCantReachNostromoNotAnUnreachablePhone() async throws {
        for failure in [WatchRelayFailure.refused, .notPaired, .keyChanged, .unreachable] {
            let rig = try await makeFreshRig(then: [.fail(failure)])

            await rig.transport.refresh()

            XCTAssertEqual(rig.transport.status, .cantReachNostromo, "\(failure)")
            XCTAssertTrue(rig.relay.queued.isEmpty, "\(failure)")
            XCTAssertEqual(rig.states.last, .unreachable, "\(failure)")
            assertStillHoldsTheGolden(rig)
        }
    }

    func testEveryOtherStatusIsCantReachNostromoAndKeepsTheLastFrames() async throws {
        let answers: [ScriptedWatchRelay.Step] = [
            .status(204), .error(400, "invalid"), .error(403, "not_a_watch"), .status(404),
            .status(500), .error(503, "snapshot_unavailable"),
            // A 401 that does not say the watch is gone must not wipe it.
            .error(401, "not_a_watch"), .status(401), .status(401, Data("{}".utf8)),
        ]
        for (index, answer) in answers.enumerated() {
            let rig = try await makeFreshRig(then: [answer])

            await rig.transport.refresh()

            XCTAssertEqual(rig.transport.status, .cantReachNostromo, "answer \(index)")
            assertStillHoldsTheGolden(rig)
            await rig.transport.refresh()
            XCTAssertEqual(rig.relay.sent.count, 3, "answer \(index): it keeps asking")
        }
    }

    func testAFirstRequestThatFailsPublishesNothing() async {
        let steps: [ScriptedWatchRelay.Step] = [
            .fail(.unreachable), .fail(.phoneUnreachable), .status(500), .status(426),
            .status(429), .ok(Data("junk".utf8)), .error(401, "revoked"),
        ]
        for step in steps {
            let rig = makeRig([step])

            await rig.transport.refresh()

            XCTAssertEqual(rig.relay.sent.count, 1)
            XCTAssertFalse(rig.transport.connected)
            assertNothingPublished(rig)
        }
    }

    func testAPrimaryThatRequiresTLSIsSaidAsSecureConnectionNeeded() async throws {
        let rig = try await makeFreshRig(then: [.status(426)])

        await rig.transport.refresh()

        XCTAssertEqual(rig.transport.status, .secureConnectionNeeded)
        XCTAssertEqual(rig.states.last, .secureConnectionNeeded)
        assertStillHoldsTheGolden(rig)
    }

    // MARK: - Too large for the watch link

    func testASnapshotTooLargeToRelayIsSaidSoAndKeepsTheLastFrames() async throws {
        let rig = try await makeFreshRig(then: [.fail(.tooLarge)])

        await rig.transport.refresh()

        XCTAssertEqual(rig.transport.status, .snapshotTooLarge)
        XCTAssertFalse(rig.transport.connected)
        XCTAssertEqual(rig.connected.last, false)
        XCTAssertTrue(rig.relay.queued.isEmpty)
        assertStillHoldsTheGolden(rig)
    }

    func testTheContextCanSayTheSnapshotIsTooLargeAndKeepsTheLastFrames() async throws {
        let rig = try await makeFreshRig(then: [])

        rig.transport.receivedApplicationContext([WatchRelay.failureKey: "tooLarge"])

        XCTAssertEqual(rig.transport.status, .snapshotTooLarge)
        XCTAssertFalse(rig.transport.connected)
        assertStillHoldsTheGolden(rig)
    }

    func testAStoppedOrRemovedTransportIgnoresATooLargeContext() async {
        let stopped = makeRig()
        stopped.transport.stop()
        stopped.transport.receivedApplicationContext([WatchRelay.failureKey: "tooLarge"])
        XCTAssertNotEqual(stopped.transport.status, .snapshotTooLarge)

        let removed = makeRig([.error(401, "revoked")])
        await removed.transport.refresh()
        removed.transport.receivedApplicationContext([WatchRelay.failureKey: "tooLarge"])
        XCTAssertEqual(removed.transport.status, .removed)
    }

    // MARK: - Removed

    func testARevokedOrUnknownWatchEmptiesItselfAndNeverAsksAgain() async throws {
        for word in ["revoked", "unknown"] {
            let golden = try goldenWatchSnapshot()
            let rig = try await makeFreshRig(then: [.error(401, word), .ok(golden)])

            await rig.transport.refresh()

            XCTAssertEqual(rig.transport.status, .removed, word)
            XCTAssertTrue(rig.transport.frames.isEmpty, word)
            XCTAssertEqual(rig.published.count, 11, "\(word): nothing more is published")
            XCTAssertEqual(rig.relay.events.last, .cancelled, "\(word): no queued copy of the token is left")
            XCTAssertFalse(rig.transport.connected, word)
            guard case .notPaired? = rig.states.last else {
                return XCTFail("\(word): expected notPaired, got \(String(describing: rig.states.last))")
            }

            rig.advance(3600)
            await rig.transport.refresh()
            rig.transport.start()
            rig.transport.refreshNow()
            rig.transport.retryNow()
            try await Task.sleep(for: .milliseconds(100))
            rig.relay.isReachable = false
            await rig.transport.refresh()

            XCTAssertEqual(rig.relay.sent.count, 2, word)
            XCTAssertTrue(rig.relay.queued.isEmpty, word)
            XCTAssertEqual(rig.transport.status, .removed, word)

            rig.transport.receivedApplicationContext(
                ["watch_snapshot": try snapshot(asOfMs: goldenAsOfMs + 60_000, frames: 11)])
            XCTAssertTrue(rig.transport.frames.isEmpty, "\(word): a snapshot held by the phone is not shown")
            XCTAssertEqual(rig.published.count, 11, word)
        }
    }

    // MARK: - Rate limit

    func testARateLimitLeavesTheStatusAloneAndIsHonouredForRetryAfter() async throws {
        let golden = try goldenWatchSnapshot()
        let rig = try await makeFreshRig(then: [.status(429, retryAfter: "30"), .ok(golden)])

        await rig.transport.refresh()

        XCTAssertEqual(rig.transport.status, .fresh)
        assertStillHoldsTheGolden(rig)
        rig.advance(29)
        await rig.transport.refresh()
        XCTAssertEqual(rig.relay.sent.count, 2, "no request before Retry-After has passed")
        XCTAssertEqual(rig.transport.status, .fresh)

        rig.advance(2)
        await rig.transport.refresh()
        XCTAssertEqual(rig.relay.sent.count, 3)
    }

    func testARateLimitAfterTheIPhoneWasAwayDoesNotStillSayItIsAway() async {
        let rig = makeRig([.status(429)])
        rig.relay.isReachable = false
        await rig.transport.refresh()
        XCTAssertEqual(rig.transport.status, .phoneUnreachable)

        rig.relay.isReachable = true
        await rig.transport.refresh()

        XCTAssertEqual(rig.transport.status, .idle, "the phone relayed the answer")
    }

    func testARateLimitWithNoRetryAfterWaitsAMinute() async {
        let rig = makeRig([.status(429)])

        await rig.transport.refresh()

        XCTAssertEqual(rig.transport.status, .idle, "unchanged from before the attempt")
        rig.advance(59)
        await rig.transport.refresh()
        XCTAssertEqual(rig.relay.sent.count, 1)

        rig.advance(2)
        await rig.transport.refresh()
        XCTAssertEqual(rig.relay.sent.count, 2)
    }

    // MARK: - The phone's application context

    func testASnapshotHeldByThePhoneIsShownWithoutChangingTheStatus() throws {
        let rig = makeRig()

        rig.transport.receivedApplicationContext(["watch_snapshot": try goldenWatchSnapshot()])

        XCTAssertEqual(rig.published.count, 11)
        XCTAssertEqual(rig.transport.frames.count, 11)
        assertDate(rig.transport.lastSuccess, isMs: goldenAsOfMs)
        XCTAssertEqual(rig.transport.status, .idle)
        XCTAssertFalse(rig.transport.connected, "an old copy is not a live link")
        XCTAssertTrue(rig.relay.sent.isEmpty)
    }

    func testOnlyASnapshotStrictlyNewerThanTheLastOneIsTaken() async throws {
        let rig = try await makeFreshRig(then: [.fail(.unreachable)])
        await rig.transport.refresh()

        for asOfMs in [goldenAsOfMs - 1000, goldenAsOfMs] {
            rig.transport.receivedApplicationContext(["watch_snapshot": try snapshot(asOfMs: asOfMs, frames: 2)])
            assertStillHoldsTheGolden(rig)
        }

        rig.transport.receivedApplicationContext(
            ["watch_snapshot": try snapshot(asOfMs: goldenAsOfMs + 1000, frames: 2)])

        XCTAssertEqual(rig.transport.frames.map { wireType($0.msg) }, ["mother_jobs", "session_list_resp"])
        XCTAssertEqual(rig.published.count, 13)
        assertDate(rig.transport.lastSuccess, isMs: goldenAsOfMs + 1000)
        XCTAssertEqual(rig.transport.status, .cantReachNostromo)
    }

    func testAContextWithNoReadableSnapshotIsIgnored() async throws {
        let rig = try await makeFreshRig(then: [])

        rig.transport.receivedApplicationContext([:])
        rig.transport.receivedApplicationContext(["watch_snapshot": "not data"])
        rig.transport.receivedApplicationContext(["watch_snapshot": Data("junk".utf8)])

        assertStillHoldsTheGolden(rig)
        XCTAssertEqual(rig.transport.status, .fresh)
    }

    func testAStoppedTransportIgnoresTheApplicationContext() throws {
        let rig = makeRig()
        rig.transport.stop()

        rig.transport.receivedApplicationContext(["watch_snapshot": try goldenWatchSnapshot()])

        assertNothingPublished(rig)
    }

    // MARK: - View tier

    func testTheWatchCannotChangeAnything() {
        let rig = makeRig()

        rig.transport.send(["type": "session_input"] as [String: String])

        XCTAssertFalse(rig.transport.canMutate)
        XCTAssertTrue(rig.relay.sent.isEmpty)
        XCTAssertTrue(rig.relay.events.isEmpty)
    }

    // MARK: - What the screen says

    func testAnUnreachableIPhoneIsTheOnlyProblemSaidWhenItIsOne() {
        let line = WatchPairingCopy.phoneNotReachable
        for status: WatchRelayTransport.Status in [.idle, .loading, .fresh, .phoneUnreachable,
                                                   .cantReachNostromo, .secureConnectionNeeded] {
            XCTAssertEqual(WatchRelayTransport.problemLine(phoneReachable: false, status: status), line, "\(status)")
        }
        XCTAssertEqual(WatchRelayTransport.problemLine(phoneReachable: true, status: .phoneUnreachable), line)
    }

    func testAPrimaryProblemIsSaidApartFromAPhoneProblem() {
        XCTAssertEqual(WatchRelayTransport.problemLine(phoneReachable: true, status: .cantReachNostromo),
                       WatchPairingCopy.cantReachNostromo)
        XCTAssertEqual(WatchRelayTransport.problemLine(phoneReachable: true, status: .secureConnectionNeeded),
                       WatchPairingCopy.secureConnectionNeeded)
        XCTAssertEqual(WatchPairingCopy.secureConnectionNeeded, "Secure connection needed")
        for status: WatchRelayTransport.Status in [.idle, .loading, .fresh, .removed] {
            XCTAssertNil(WatchRelayTransport.problemLine(phoneReachable: true, status: status), "\(status)")
        }
    }

    func testASnapshotTooLargeForTheWatchIsSaidUnlessTheIPhoneIsAway() {
        XCTAssertEqual(WatchPairingCopy.snapshotTooLarge, "Too much to show here yet")
        XCTAssertEqual(WatchRelayTransport.problemLine(phoneReachable: true, status: .snapshotTooLarge),
                       WatchPairingCopy.snapshotTooLarge)
        XCTAssertEqual(WatchRelayTransport.problemLine(phoneReachable: false, status: .snapshotTooLarge),
                       WatchPairingCopy.phoneNotReachable)
    }

    func testTheAgeOfTheDataIsShownOnlyWhenItIsOverAMinuteOld() {
        let last = Date(timeIntervalSince1970: 1_733_400_001)

        XCTAssertNil(WatchRelayTransport.asOf(lastSuccess: nil, now: last))
        XCTAssertNil(WatchRelayTransport.asOf(lastSuccess: last, now: last.addingTimeInterval(10)))
        XCTAssertNil(WatchRelayTransport.asOf(lastSuccess: last, now: last.addingTimeInterval(60)))
        XCTAssertEqual(WatchRelayTransport.asOf(lastSuccess: last, now: last.addingTimeInterval(61)), last)
    }
}
