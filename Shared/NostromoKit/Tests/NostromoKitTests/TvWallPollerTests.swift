// NostromoKit — TvWallPollerTests.swift
//
// How the Apple TV asks for the wall (docs/device-tv.md T5, plan TA3):
//   - `POST /v1/tv/wall` with the bearer, pinned to the paired key, body `{}` then `{"after":"<rev>"}`
//     (the rev of the last answer, kept through failures and `unchanged`); never a `privacy` key;
//   - a delay after each poll: 1 s on success, 1/2/5/10/10 s after failures in a row (reset by a success),
//     `Retry-After` on a 429 without advancing the back-off;
//   - `401 revoked` / `401 unknown` end the polling, say so, and (in the store) clear the wall first and then
//     report to the paired session, which goes `.noLongerPaired`;
//   - `stop()` (the app went to the background) sends nothing more; `start()` twice runs one loop.
// A scripted transport answers every request, and a recording sleeper replaces every wait.

import Combine
import XCTest
@testable import NostromoKit

// MARK: - A request body, and what the TV encodes

final class TvWallRequestTests: XCTestCase {
    func testTheBodyOmitsAfterWhenThereIsNoRevAndNeverCarriesPrivacy() throws {
        let empty = try JSONEncoder().encode(TvWallRequest(after: nil))
        XCTAssertEqual(try tvBodyObject(empty).count, 0)
    }

    func testTheBodyCarriesOnlyTheRevWhenThereIsOne() throws {
        let body = try tvBodyObject(try JSONEncoder().encode(TvWallRequest(after: "28d44819066e794d")))
        XCTAssertEqual(Array(body.keys), ["after"])
        XCTAssertEqual(body["after"] as? String, "28d44819066e794d")
    }
}

// MARK: - Poller

@MainActor
final class TvWallPollerTests: XCTestCase {

    private let server = TvServer(host: "kobe.local", port: 8443)
    private let bearer = "tv-token-secret"

    @MainActor
    private final class Log {
        var replies: [(reply: TvWallReply, at: Date)] = []
        var unpaired: [TvApiError] = []
        var onUnpaired: (() -> Void)?
    }

    private struct Rig {
        let poller: TvWallPoller
        let transport: FakeTvTransport
        let log: Log
        let clock: TvTestClock
        let sleeper: TvTestSleeper
        let pin: ServerPin
    }

    private func makeRig(_ script: [FakeTvTransport.Step], parkAfter: Int = .max) throws -> Rig {
        let transport = FakeTvTransport(script)
        let log = Log()
        let clock = TvTestClock()
        let sleeper = TvTestSleeper(parkAfter: parkAfter)
        let pin = try TLSFixtures.vectorPin()
        let poller = TvWallPoller(
            client: TvHttpClient(transport: transport), server: server, bearer: bearer, pin: pin,
            sleep: { await sleeper.sleep($0) }, now: { clock.date },
            onReply: { reply, at in log.replies.append((reply, at)) },
            onUnpaired: { error in log.unpaired.append(error); log.onUnpaired?() })
        return Rig(poller: poller, transport: transport, log: log, clock: clock, sleeper: sleeper, pin: pin)
    }

    private func wallBody(rev: String) throws -> Data { try Wall.bytes(Wall.object(rev: rev)) }

    private func bodies(_ rig: Rig) throws -> [[String: Any]] { try rig.transport.requests.map { try tvBodyObject($0.body) } }

    private func afters(_ rig: Rig) throws -> [String?] { try bodies(rig).map { $0["after"] as? String } }

    // MARK: The request

    func testThePollIsAPinnedBearerPostToTheWallRouteWithAnEmptyFirstBody() async throws {
        let rig = try makeRig([.ok(try wallBody(rev: "r1"))])
        _ = await rig.poller.pollOnce()

        XCTAssertEqual(rig.transport.requests.count, 1)
        let request = try XCTUnwrap(rig.transport.requests.first)
        XCTAssertEqual(request.path, "/v1/tv/wall")
        XCTAssertEqual(request.bearer, bearer)
        XCTAssertEqual(request.pin, .pinned(rig.pin))
        XCTAssertEqual(request.server, server)
        XCTAssertTrue(try tvBodyObject(request.body).isEmpty, "no after yet, and never a privacy key")
    }

    func testTheNextBodyAsksAfterTheLastRevAndNeverSendsPrivacy() async throws {
        let rig = try makeRig([.ok(try wallBody(rev: "r1")), .ok(try wallBody(rev: "r2")), .ok(try wallBody(rev: "r2"))])
        for _ in 0..<3 { _ = await rig.poller.pollOnce() }

        XCTAssertEqual(try afters(rig), [nil, "r1", "r2"])
        for body in try bodies(rig) {
            XCTAssertTrue(Set(body.keys).isSubset(of: ["after"]), "only `after` may be sent: \(body.keys)")
        }
    }

    func testAnUnchangedAnswerKeepsTheSameRevForTheNextPoll() async throws {
        let unchanged = Data(#"{"v":1,"rev":"r1","as_of_ms":1797249601000,"unchanged":true}"#.utf8)
        let rig = try makeRig([.ok(try wallBody(rev: "r1")), .ok(unchanged), .ok(unchanged)])
        for _ in 0..<3 { _ = await rig.poller.pollOnce() }
        XCTAssertEqual(try afters(rig), [nil, "r1", "r1"])
    }

    func testAFailedPollDoesNotForgetTheRev() async throws {
        let rig = try makeRig([.ok(try wallBody(rev: "r1")), .fail(.unreachable), .status(500), .ok(try wallBody(rev: "r1"))])
        for _ in 0..<4 { _ = await rig.poller.pollOnce() }
        XCTAssertEqual(try afters(rig), [nil, "r1", "r1", "r1"])
    }

    // MARK: Replies

    func testAWallReplyReachesTheListenerWithTheTimeItArrived() async throws {
        let rig = try makeRig([.ok(try TvFixtures.data("wall-names.json"))])
        rig.clock.date = Wall.t0 + 42
        _ = await rig.poller.pollOnce()

        XCTAssertEqual(rig.log.replies.count, 1)
        XCTAssertEqual(rig.log.replies[0].reply, try Wall.golden("wall-names.json"))
        XCTAssertEqual(rig.log.replies[0].at, Wall.t0 + 42)
        XCTAssertTrue(rig.log.unpaired.isEmpty)
    }

    func testAnUnchangedReplyAlsoReachesTheListenerSoTheWallStaysFresh() async throws {
        let rig = try makeRig([.ok(try wallBody(rev: "r1")), .ok(try TvFixtures.data("wall-unchanged.json"))])
        _ = await rig.poller.pollOnce()
        rig.clock.date = Wall.t0 + 7
        _ = await rig.poller.pollOnce()

        XCTAssertEqual(rig.log.replies.count, 2)
        XCTAssertEqual(rig.log.replies[1].reply, .unchanged(rev: "15eed7dfa62a1164", asOfMs: 1_797_249_600_000))
        XCTAssertEqual(rig.log.replies[1].at, Wall.t0 + 7)
    }

    func testAFailureNeverReachesTheListenerAsAReply() async throws {
        let rig = try makeRig([.fail(.unreachable), .status(500), .ok(Data("not json".utf8))])
        for _ in 0..<3 { _ = await rig.poller.pollOnce() }
        XCTAssertTrue(rig.log.replies.isEmpty)
        XCTAssertTrue(rig.log.unpaired.isEmpty)
    }

    // MARK: Delays

    func testASuccessWaitsTheIntervalOfOneSecond() async throws {
        let rig = try makeRig([.ok(try wallBody(rev: "r1"))])
        let delay = await rig.poller.pollOnce()
        XCTAssertEqual(delay, .seconds(1))
    }

    func testFailuresBackOffOneTwoFiveTenTenAndASuccessResetsIt() async throws {
        let ok = try wallBody(rev: "r1")
        let rig = try makeRig([
            .fail(.unreachable), .fail(.keyChanged), .status(500), .ok(Data("not json".utf8)), .status(502),
            .ok(ok), .fail(.unreachable),
        ])
        var delays: [Duration] = []
        for _ in 0..<7 { delays.append(await rig.poller.pollOnce()) }
        XCTAssertEqual(delays, [.seconds(1), .seconds(2), .seconds(5), .seconds(10), .seconds(10), .seconds(1), .seconds(1)])
    }

    func testAFailureAfterALongRunOfFailuresStartsAtOneSecondOnceASuccessIntervened() async throws {
        let rig = try makeRig([.fail(.unreachable), .fail(.unreachable), .fail(.unreachable), .ok(try wallBody(rev: "r1")), .fail(.unreachable)])
        var delays: [Duration] = []
        for _ in 0..<5 { delays.append(await rig.poller.pollOnce()) }
        XCTAssertEqual(delays.last, .seconds(1), "the run of failures did not survive the success")
    }

    func testEveryKindOfFailureTakesTheFirstBackOffStepAndKeepsPolling() async throws {
        let failures: [FakeTvTransport.Step] = [
            .fail(.unreachable), .fail(.keyChanged), .status(500), .status(503), .status(502),
            .ok(Data("{}garbage".utf8)),
        ]
        for step in failures {
            let rig = try makeRig([step])
            let delay = await rig.poller.pollOnce()
            XCTAssertEqual(delay, .seconds(1), "\(step)")
            XCTAssertTrue(rig.log.unpaired.isEmpty, "\(step)")
        }
    }

    func testARateLimitWaitsForRetryAfter() async throws {
        let rig = try makeRig([.status(429, retryAfter: 7)])
        let delay = await rig.poller.pollOnce()
        XCTAssertEqual(delay, .seconds(7))
        XCTAssertTrue(rig.log.unpaired.isEmpty)
    }

    func testARateLimitWithoutARealRetryAfterWaitsAtLeastOneSecond() async throws {
        for retryAfter in [0, nil] as [Int?] {
            let rig = try makeRig([.status(429, retryAfter: retryAfter)])
            let delay = await rig.poller.pollOnce()
            XCTAssertEqual(delay, .seconds(1), "Retry-After \(String(describing: retryAfter))")
        }
    }

    func testARateLimitDoesNotAdvanceTheBackOff() async throws {
        let rig = try makeRig([.fail(.unreachable), .status(429, retryAfter: 7), .fail(.unreachable)])
        var delays: [Duration] = []
        for _ in 0..<3 { delays.append(await rig.poller.pollOnce()) }
        XCTAssertEqual(delays, [.seconds(1), .seconds(7), .seconds(2)], "the 429 was not a step of its own")
    }

    // MARK: 401

    func testARevokedOrUnknownTokenEndsThePollingAndSaysSo() async throws {
        let cases: [(String, TvApiError)] = [("revoked", .revoked), ("unknown", .unknown)]
        for (code, expected) in cases {
            let rig = try makeRig([.status(401, code), .ok(try wallBody(rev: "r1"))])
            let delay = await rig.poller.pollOnce()
            XCTAssertEqual(rig.log.unpaired, [expected], code)
            XCTAssertEqual(delay, .zero, code)
            XCTAssertTrue(rig.log.replies.isEmpty, code)

            _ = await rig.poller.pollOnce()
            XCTAssertEqual(rig.transport.requests.count, 1, "\(code): a finished poller sends nothing more")
            XCTAssertEqual(rig.log.unpaired.count, 1, code)
        }
    }

    // MARK: The loop

    func testStartPollsAgainAfterEachDelayItWasGiven() async throws {
        let rig = try makeRig([.ok(try wallBody(rev: "r1")), .fail(.unreachable), .fail(.unreachable), .ok(try wallBody(rev: "r2"))],
                              parkAfter: 4)
        let fourth = expectation(description: "four rounds")
        rig.sleeper.onSleep { if $0 == 4 { fourth.fulfill() } }

        rig.poller.start()
        await fulfillment(of: [fourth], timeout: 10)
        rig.poller.stop()

        XCTAssertEqual(rig.sleeper.delays, [.seconds(1), .seconds(1), .seconds(2), .seconds(1)])
        XCTAssertEqual(try afters(rig), [nil, "r1", "r1", "r1"])
    }

    func testStartingTwiceRunsOneLoop() async throws {
        let rig = try makeRig((0..<10).map { .ok(try wallBody(rev: "r\($0)")) }, parkAfter: 1)
        let first = expectation(description: "first round")
        rig.sleeper.onSleep { if $0 == 1 { first.fulfill() } }

        rig.poller.start()
        rig.poller.start()
        await fulfillment(of: [first], timeout: 10)
        await tvSettle()
        rig.poller.stop()

        XCTAssertEqual(rig.transport.requests.count, 1, "a second loop would have sent a second request")
        XCTAssertEqual(rig.sleeper.delays.count, 1)
    }

    func testStopSendsNothingMore() async throws {
        let rig = try makeRig((0..<10).map { .ok(try wallBody(rev: "r\($0)")) }, parkAfter: 2)
        let second = expectation(description: "second round")
        rig.sleeper.onSleep { if $0 == 2 { second.fulfill() } }
        rig.poller.start()
        await fulfillment(of: [second], timeout: 10)

        rig.poller.stop()
        let sent = rig.transport.requests.count
        XCTAssertEqual(sent, 2)
        await tvSettle()
        XCTAssertEqual(rig.transport.requests.count, sent, "nothing is sent after stop")
        XCTAssertEqual(rig.sleeper.delays.count, 2)
    }

    func testStartingAgainAfterAStopPollsAgain() async throws {
        let rig = try makeRig((0..<10).map { .ok(try wallBody(rev: "r\($0)")) }, parkAfter: 1)
        let first = expectation(description: "first round")
        rig.sleeper.onSleep { if $0 == 1 { first.fulfill() } }
        rig.poller.start()
        await fulfillment(of: [first], timeout: 10)
        rig.poller.stop()
        XCTAssertEqual(rig.transport.requests.count, 1)

        let second = expectation(description: "round after coming back to the front")
        rig.sleeper.onSleep { if $0 == 2 { second.fulfill() } }
        rig.poller.start()
        await fulfillment(of: [second], timeout: 10)
        rig.poller.stop()

        XCTAssertEqual(rig.transport.requests.count, 2, "back in the foreground the wall polls again")
        XCTAssertEqual(try afters(rig), [nil, "r0"], "and carries on from the rev it already had")
    }

    func testTheLoopEndsWhenTheTokenIsRevoked() async throws {
        let rig = try makeRig([.status(401, "revoked"), .ok(try wallBody(rev: "r1")), .ok(try wallBody(rev: "r2"))])
        let said = expectation(description: "unpaired")
        rig.log.onUnpaired = { said.fulfill() }

        rig.poller.start()
        await fulfillment(of: [said], timeout: 10)
        await tvSettle()
        rig.poller.stop()

        XCTAssertEqual(rig.transport.requests.count, 1, "no poll after a 401")
        XCTAssertEqual(rig.log.unpaired, [.revoked])
        XCTAssertTrue(rig.log.replies.isEmpty)
    }
}

// MARK: - Store

@MainActor
final class TvWallStoreTests: XCTestCase {

    private let server = TvServer(host: "kobe.local", port: 8443)

    private struct Rig {
        let store: TvWallStore
        let session: TvPairedSession
        let transport: FakeTvTransport
        let clock: TvTestClock
        let sleeper: TvTestSleeper
        let credentials: RecordingCredentialStore
    }

    private func makeRig(_ script: [FakeTvTransport.Step], parkAfter: Int = .max) throws -> Rig {
        let transport = FakeTvTransport(script)
        let client = TvHttpClient(transport: transport)
        let pin = try TLSFixtures.vectorPin()
        let credential = DeviceCredential(token: "tv-token-secret", deviceId: "dev_abcdefghijkl", serverId: "srv",
                                          name: "Example Mac", serverPin: pin, tokenSecured: true)
        let credentials = RecordingCredentialStore(credential)
        let addresses = InMemoryTvServerAddressStore(
            TvServerAddress(host: server.host, port: server.port, addresses: ["192.0.2.10"], primaryName: "Example Mac"))
        let session = TvPairedSession(client: client, credentials: credentials, addresses: addresses)
        let clock = TvTestClock()
        let sleeper = TvTestSleeper(parkAfter: parkAfter)
        let store = TvWallStore(primaryName: "Example Mac", client: client, server: server, bearer: credential.token,
                                pin: pin, session: session,
                                sleep: { await sleeper.sleep($0) }, now: { clock.date })
        XCTAssertEqual(session.state, .paired(primaryName: "Example Mac"))
        return Rig(store: store, session: session, transport: transport, clock: clock, sleeper: sleeper, credentials: credentials)
    }

    func testAWallAnswerIsAppliedToTheModelWithTheTimeItArrived() async throws {
        let rig = try makeRig([.ok(try TvFixtures.data("wall-details.json"))], parkAfter: 1)
        rig.clock.date = Wall.t0 + 3
        let first = expectation(description: "first round")
        rig.sleeper.onSleep { if $0 == 1 { first.fulfill() } }

        rig.store.start()
        await fulfillment(of: [first], timeout: 10)
        rig.store.stop()

        XCTAssertEqual(rig.store.model.lastAnswerAt, Wall.t0 + 3)
        let screen = rig.store.model.screen(at: Wall.t0 + 3)
        XCTAssertEqual(screen.hosts.map(\.id), ["host-a", "host-b", "host-c", "host-d"])
        XCTAssertEqual(screen.summary.sentence, "3 need you now")
    }

    func testBeforeAnyAnswerTheStoreSaysConnectingAndStillDoesAfterFailedPolls() async throws {
        let rig = try makeRig([], parkAfter: 3)   // every request fails as unreachable
        XCTAssertEqual(rig.store.model.staleness(at: Wall.t0), .connecting)
        let third = expectation(description: "three failed rounds")
        rig.sleeper.onSleep { if $0 == 3 { third.fulfill() } }

        rig.store.start()
        await fulfillment(of: [third], timeout: 10)
        rig.store.stop()

        XCTAssertEqual(rig.transport.requests.count, 3)
        XCTAssertNil(rig.store.model.lastAnswerAt)
        let screen = rig.store.model.screen(at: Wall.t0)
        XCTAssertEqual(screen.staleness, .connecting)
        XCTAssertTrue(screen.hosts.isEmpty, "no tiles")
        XCTAssertEqual(screen.summary.sentence, "Connecting to Example Mac\u{2026}")
        XCTAssertEqual(rig.session.state, .paired(primaryName: "Example Mac"), "unreachable is not a verdict")
    }

    func testA401ClearsTheWallAtOnceAndThenReportsTheRevokedPairing() async throws {
        for code in ["revoked", "unknown"] {
            let rig = try makeRig([.ok(try TvFixtures.data("wall-details.json")), .status(401, code)])

            final class Seen {
                var wallBefore = false
                var lastAnswerAtReport: Date??
                var hostsAtReport: Int?
            }
            let seen = Seen()
            var bag = Set<AnyCancellable>()
            rig.store.$model.sink { if $0.lastAnswerAt != nil { seen.wallBefore = true } }.store(in: &bag)
            let store = rig.store
            let clock = rig.clock
            rig.session.$state.sink { state in
                guard state == .noLongerPaired else { return }
                seen.lastAnswerAtReport = .some(store.model.lastAnswerAt)
                seen.hostsAtReport = store.model.screen(at: clock.date).hosts.count
            }.store(in: &bag)

            rig.store.start()
            guard await tvWaitUntil("the session to hear of the 401 (\(code))", { rig.session.state == .noLongerPaired }) else { return }
            rig.store.stop()

            XCTAssertTrue(seen.wallBefore, "\(code): there was a wall to clear")
            XCTAssertEqual(rig.session.state, .noLongerPaired, code)
            XCTAssertNil(rig.store.model.lastAnswerAt, code)
            let screen = rig.store.model.screen(at: Wall.t0)
            XCTAssertTrue(screen.hosts.isEmpty, code)
            XCTAssertEqual(screen.staleness, .connecting, code)
            // The wall was already empty by the time the session was told.
            XCTAssertEqual(seen.lastAnswerAtReport, .some(nil), "\(code): cleared before the report")
            XCTAssertEqual(seen.hostsAtReport, 0, code)
            XCTAssertEqual(rig.transport.requests.count, 2, "\(code): polling ended")
            XCTAssertNil(rig.credentials.load(), "\(code): the session forgot the token")
        }
    }

    func testStopSendsNothingMore() async throws {
        let ok = try Wall.bytes(Wall.object())
        let rig = try makeRig((0..<10).map { _ in .ok(ok) }, parkAfter: 1)
        let first = expectation(description: "first round")
        rig.sleeper.onSleep { if $0 == 1 { first.fulfill() } }
        rig.store.start()
        await fulfillment(of: [first], timeout: 10)

        rig.store.stop()
        let sent = rig.transport.requests.count
        await tvSettle()
        XCTAssertEqual(rig.transport.requests.count, sent)
        XCTAssertEqual(sent, 1)
    }
}
