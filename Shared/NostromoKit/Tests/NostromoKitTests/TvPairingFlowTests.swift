// NostromoKit — TvPairingFlowTests.swift
//
// The Apple TV's pairing as a state machine (docs/device-tv.md T2, T8; D3). A scripted transport plays
// the primary; the flow is wrapped around a real `TvHttpClient`. What is guarded:
//
//   - the TV shows the server's code AND the fingerprint of the key it captured on first contact;
//   - an approved answer pairs within one poll, and the credential carries the key the TV CAPTURED,
//     never the `pin` the answer happens to carry (information only);
//   - denied, expired (410 or a vanished request), rate-limited and changed-key each end the attempt
//     without saving anything; a missed poll does not;
//   - a save that fails is not a pairing: nothing is paired and no address is kept;
//   - the start request captures the key and carries no bearer; every poll is pinned to the captured key
//     and carries no bearer;
//   - "Try again" / "New code" asks the same server for a new code; "back" returns to the list.
//
// The flow is driven through its public `start(server:)` with a 1 ms poll interval and scripted answers,
// never a fixed sleep.

import XCTest
@testable import NostromoKit

@MainActor
final class TvPairingFlowTests: XCTestCase {

    private let startPath = "/v1/tv/pair/start"
    private let pollPath = "/v1/tv/pair/poll"

    // MARK: - Rig

    /// The flow's clock: a moment before the golden `expires_at_ms` (1795000300000), moved by a test.
    final class TestClock: @unchecked Sendable {
        private let lock = NSLock()
        private var _now = Date(timeIntervalSince1970: 1_795_000_000)
        var now: Date { get { lock.withLock { _now } } set { lock.withLock { _now = newValue } } }
    }

    private final class Rig {
        let transport: FakeTvTransport
        let credentials: RecordingCredentialStore
        let addresses: InMemoryTvServerAddressStore
        let flow: TvPairingFlow
        let server = TvServer(host: "kobe.local", port: 47200)
        let deviceName = "Living Room TV"
        let capturedPin: ServerPin

        @MainActor
        init(_ script: [FakeTvTransport.Step], failSaves: Bool = false, maxMissedPolls: Int = 10_000,
             clock: TestClock = TestClock()) throws {
            let transport = FakeTvTransport(script)
            let credentials = RecordingCredentialStore(nil, failSaves: failSaves)
            let addresses = InMemoryTvServerAddressStore()
            self.transport = transport
            self.credentials = credentials
            self.addresses = addresses
            self.capturedPin = try TLSFixtures.vectorPin()
            self.flow = TvPairingFlow(client: TvHttpClient(transport: transport), credentials: credentials,
                                      addresses: addresses, deviceName: "Living Room TV", pollInterval: .milliseconds(1),
                                      now: { clock.now }, retryDelays: [.milliseconds(1), .milliseconds(2)],
                                      maxMissedPolls: maxMissedPolls)
        }

        @MainActor
        func launch(_ action: @escaping @MainActor () async -> Void) -> Task<Void, Never> {
            Task { @MainActor in await action() }
        }

        /// True once `condition` holds; false after five seconds.
        @MainActor
        func waitUntil(_ condition: @MainActor () -> Bool) async -> Bool {
            let deadline = Date().addingTimeInterval(5)
            while !condition() {
                if Date() > deadline { return false }
                try? await Task.sleep(for: .milliseconds(2))
            }
            return true
        }

        static func isVerdict(_ state: TvPairingState) -> Bool {
            switch state {
            case .browsing, .requesting, .showingCode: return false
            default: return true
            }
        }

        /// Runs `action` and returns the state once `done` holds (default: a verdict).
        @MainActor
        func drive(_ action: @escaping @MainActor () async -> Void,
                   until done: (@MainActor () -> Bool)? = nil,
                   file: StaticString = #filePath, line: UInt = #line) async -> TvPairingState {
            let running = launch(action)
            let reached = await waitUntil { done?() ?? Self.isVerdict(self.flow.state) }
            if !reached { XCTFail("the flow never reached the expected point; state: \(flow.state)", file: file, line: line) }
            let state = flow.state
            // A verdict ends the action by itself (leave `reset()` out: "New code" still needs the server);
            // anything else is still polling, and is ended here.
            if !Self.isVerdict(state) { flow.reset() }
            await running.value
            return state
        }

        @MainActor
        func start(until done: (@MainActor () -> Bool)? = nil,
                   file: StaticString = #filePath, line: UInt = #line) async -> TvPairingState {
            await drive({ await self.flow.start(server: self.server) }, until: done, file: file, line: line)
        }
    }

    private func startAnswer() throws -> Data { try TvFixtures.data(TvFixtures.pairStart) }
    private func vectorFingerprint() throws -> String {
        try TLSFixtures.string(TLSFixtures.wireJSON("pin-vector.json"), "fingerprint")
    }

    // MARK: - Showing the code

    func testItShowsTheServersCodeAndTheFingerprintOfTheKeyItCaptured() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin())])
        // The script ends after pair/start: every poll then misses, and the code stays up.
        let state = await rig.start(until: { rig.transport.requests.count >= 3 })

        let golden = try TvFixtures.json(TvFixtures.pairStart)
        let expiresMs = try XCTUnwrap((golden["expires_at_ms"] as? NSNumber)?.int64Value)
        XCTAssertEqual(state, .showingCode(code: try TLSFixtures.string(golden, "code"),
                                           fingerprint: try vectorFingerprint(),
                                           expiresAt: Date(timeIntervalSince1970: Double(expiresMs) / 1000)))
    }

    func testTheStartRequestCapturesTheKeyAndCarriesNoBearer() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin())])
        _ = await rig.start(until: { rig.transport.requests.count >= 2 })

        let first = try XCTUnwrap(rig.transport.requests.first)
        XCTAssertEqual(first.path, startPath)
        XCTAssertEqual(first.pin, .captureFirstUse)
        XCTAssertNil(first.bearer, "the pairing routes carry no token")
        XCTAssertEqual(first.server, rig.server)
        XCTAssertEqual(try tvBodyObject(first.body)["name"] as? String, rig.deviceName)
    }

    func testEveryPollIsPinnedToTheCapturedKeyAndCarriesNoBearer() async throws {
        let golden = try TvFixtures.json(TvFixtures.pairStart)
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()),
                           .ok(TvFixtures.pollPending), .ok(TvFixtures.pollPending)])
        _ = await rig.start(until: { rig.transport.requests.count >= 4 })

        let polls = rig.transport.requests.dropFirst()
        XCTAssertGreaterThanOrEqual(polls.count, 3)
        for poll in polls {
            XCTAssertEqual(poll.path, pollPath)
            XCTAssertEqual(poll.pin, .pinned(rig.capturedPin), "polls trust only the key captured by pair/start")
            XCTAssertNil(poll.bearer)
            XCTAssertEqual(poll.server, rig.server)
            let body = try tvBodyObject(poll.body)
            XCTAssertEqual(body["request_id"] as? String, golden["request_id"] as? String)
            XCTAssertEqual(body["poll_secret"] as? String, golden["poll_secret"] as? String)
        }
    }

    func testAPendingPollKeepsTheCodeOnScreenAndSavesNothing() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()),
                           .ok(TvFixtures.pollPending), .ok(TvFixtures.pollPending), .ok(TvFixtures.pollPending)])
        let state = await rig.start(until: { rig.transport.requests.count >= 4 })

        guard case .showingCode(let code, _, _) = state else { return XCTFail("expected the code to stay up, got \(state)") }
        XCTAssertEqual(code, "123456")
        XCTAssertNil(rig.credentials.load())
        XCTAssertNil(rig.addresses.load())
    }

    // MARK: - Approved

    func testAnApprovedAnswerPairsWithinOnePollAndSavesTheKeyItCapturedNotTheOneTheAnswerCarries() async throws {
        let approved = try TvFixtures.data(TvFixtures.pollApproved)
        let golden = try TvFixtures.json(TvFixtures.pollApproved)
        let answerPin = try TLSFixtures.string(golden, "pin")
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()), .ok(approved)])
        XCTAssertNotEqual(answerPin, rig.capturedPin.value, "the test needs the answer's pin to differ from the captured one")

        let state = await rig.start()

        XCTAssertEqual(state, .approved)
        XCTAssertEqual(rig.transport.paths, [startPath, pollPath], "approval arrives in the first poll; no second one is sent")
        let saved = try XCTUnwrap(rig.credentials.load())
        XCTAssertEqual(saved.serverPin, rig.capturedPin, "the TV keeps the key it captured")
        XCTAssertNotEqual(saved.serverPin?.value, answerPin)
        XCTAssertEqual(saved.token, try TLSFixtures.string(golden, "token"))
        XCTAssertEqual(saved.deviceId, try TLSFixtures.string(golden, "device_id"))
        XCTAssertTrue(saved.tokenSecured, "the token was minted over TLS")
        XCTAssertTrue(saved.isSecure)
        XCTAssertEqual(rig.credentials.saves.count, 1)
    }

    func testAnApprovedAnswerWithNoPinPairsTheSameWayWithTheCapturedKey() async throws {
        let golden = try TvFixtures.json(TvFixtures.pollApprovedNoPin)
        XCTAssertNil(golden["pin"], "precondition: this golden has no pin")
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()),
                           .ok(try TvFixtures.data(TvFixtures.pollApprovedNoPin))])

        let state = await rig.start()

        XCTAssertEqual(state, .approved)
        XCTAssertEqual(rig.transport.paths, [startPath, pollPath])
        let saved = try XCTUnwrap(rig.credentials.load())
        XCTAssertEqual(saved.serverPin, rig.capturedPin)
        XCTAssertEqual(saved.token, try TLSFixtures.string(golden, "token"))
        XCTAssertTrue(saved.tokenSecured)
    }

    func testAnApprovedAnswerStoresWhereThePrimaryIsSoALaunchNeedsNoBonjour() async throws {
        let golden = try TvFixtures.json(TvFixtures.pollApproved)
        let primary = try XCTUnwrap(golden["primary"] as? [String: Any])
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()),
                           .ok(try TvFixtures.data(TvFixtures.pollApproved))])

        _ = await rig.start()

        let address = try XCTUnwrap(rig.addresses.load())
        XCTAssertEqual(address.host, rig.server.host, "the host the TV paired at")
        XCTAssertEqual(address.port, UInt16(try XCTUnwrap(primary["port"] as? Int)), "the port the primary reported")
        XCTAssertEqual(address.addresses, primary["addresses"] as? [String])
        XCTAssertEqual(address.primaryName, primary["name"] as? String)
        XCTAssertEqual(try XCTUnwrap(rig.credentials.load()).name, primary["name"] as? String)
    }

    func testAMissedPollDoesNotEndThePairing() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()),
                           .fail(.unreachable), .fail(.unreachable),
                           .ok(try TvFixtures.data(TvFixtures.pollApproved))])

        let state = await rig.start()

        XCTAssertEqual(state, .approved)
        XCTAssertEqual(rig.transport.paths, [startPath, pollPath, pollPath, pollPath])
    }

    // MARK: - Verdicts that save nothing

    func testADeniedPairingEndsWithNothingSaved() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()), .ok(TvFixtures.pollDenied)])

        let state = await rig.start()

        XCTAssertEqual(state, .denied)
        XCTAssertNil(rig.credentials.load())
        XCTAssertTrue(rig.credentials.saves.isEmpty)
        XCTAssertNil(rig.addresses.load())
    }

    func testAnExpiredCodeEndsTheAttemptWhenThePollAnswers410() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()), .status(410, "expired")])

        let state = await rig.start()

        XCTAssertEqual(state, .expired)
        XCTAssertNil(rig.credentials.load())
        XCTAssertNil(rig.addresses.load())
    }

    func testARequestThePrimaryNoLongerKnowsCountsAsExpired() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()), .status(404)])

        let state = await rig.start()

        XCTAssertEqual(state, .expired)
        XCTAssertNil(rig.credentials.load())
    }

    func testATooBusyPrimaryAtStartShowsHowLongToWait() async throws {
        let rig = try Rig([.status(429, "rate_limited", retryAfter: 17)])

        let state = await rig.start()

        XCTAssertEqual(state, .rateLimited(seconds: 17))
        XCTAssertEqual(rig.transport.paths, [startPath], "no poll without a code")
    }

    func testATooBusyAnswerWithNoRetryAfterStillShowsAWait() async throws {
        let rig = try Rig([.status(429)])

        let state = await rig.start()

        XCTAssertEqual(state, .rateLimited(seconds: 1))
    }

    func testAChangedKeyOnAPollEndsThePairingAndSavesNothing() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()), .fail(.keyChanged)])

        let state = await rig.start()

        XCTAssertEqual(state, .keyChanged)
        XCTAssertNil(rig.credentials.load())
        XCTAssertTrue(rig.credentials.saves.isEmpty)
        XCTAssertNil(rig.addresses.load())
    }

    func testAServerThatIsNotP256IsNotNostromoAndGetsNoPoll() async throws {
        let rig = try Rig([.fail(.notP256)])

        let state = await rig.start()

        XCTAssertEqual(state, .failed(.notNostromo))
        XCTAssertEqual(rig.transport.paths, [startPath])
    }

    func testAnUnreachableServerAtStartFails() async throws {
        let rig = try Rig([.fail(.unreachable)])

        let state = await rig.start()

        XCTAssertEqual(state, .failed(.unreachable))
        XCTAssertEqual(rig.transport.paths, [startPath])
    }

    func testAStartAnswerWithNoCapturedKeyNeverShowsACode() async throws {
        // A code with no fingerprint beside it cannot be compared with the primary's: it must not be shown.
        let rig = try Rig([.ok(try startAnswer(), captured: nil)])

        let state = await rig.start()

        if case .showingCode = state { XCTFail("showed a code with no captured key") }
        XCTAssertEqual(rig.transport.paths, [startPath], "no poll is sent without a key to pin it to")
    }

    // MARK: - A failed save is not a pairing

    func testWhenTheCredentialCannotBeSavedNothingIsPairedAndNoAddressIsKept() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()),
                           .ok(try TvFixtures.data(TvFixtures.pollApproved))], failSaves: true)

        let state = await rig.start()

        XCTAssertEqual(state, .failed(.notSaved))
        XCTAssertNil(rig.credentials.load())
        XCTAssertNil(rig.addresses.load(), "an address with no credential would be an orphan")
    }

    // MARK: - New code, and back

    func testNewCodeAsksTheSameServerForAnotherCode() async throws {
        let pin = try TLSFixtures.vectorPin()
        let rig = try Rig([.ok(try startAnswer(), captured: pin), .status(410, "expired"),
                           .ok(TvFixtures.secondStart, captured: pin)])

        let first = await rig.start()
        XCTAssertEqual(first, .expired)

        let second = await rig.drive({ await rig.flow.restart() },
                                     until: { rig.transport.requests.count >= 4 })

        guard case .showingCode(let code, let fingerprint, _) = second else {
            return XCTFail("expected a new code, got \(second)")
        }
        XCTAssertEqual(code, "654321")
        XCTAssertEqual(fingerprint, pin.fingerprint)
        let starts = rig.transport.requests.filter { $0.path == startPath }
        XCTAssertEqual(starts.count, 2)
        XCTAssertTrue(starts.allSatisfy { $0.server == rig.server && $0.pin == .captureFirstUse })
        // The new code is polled with ITS secret, not the expired request's.
        let secondPoll = try XCTUnwrap(rig.transport.requests.last(where: { $0.path == pollPath }))
        XCTAssertEqual(try tvBodyObject(secondPoll.body)["request_id"] as? String, "pair_second00000")
    }

    func testNewCodeBeforeAnyServerWasChosenReturnsToTheList() async throws {
        let rig = try Rig([])

        await rig.flow.restart()

        XCTAssertEqual(rig.flow.state, .browsing)
        XCTAssertTrue(rig.transport.requests.isEmpty)
    }

    func testGoingBackReturnsToTheServerListAndStopsPolling() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin())])
        let running = rig.launch { await rig.flow.start(server: rig.server) }
        let reached = await rig.waitUntil { rig.transport.requests.count >= 2 }
        XCTAssertTrue(reached)

        rig.flow.reset()
        await running.value
        XCTAssertEqual(rig.flow.state, .browsing)

        let settled = rig.transport.requests.count
        try await Task.sleep(for: .milliseconds(50))
        XCTAssertEqual(rig.transport.requests.count, settled, "nothing polls after the TV went back")
    }

    func testAnApprovalThatArrivesAfterGoingBackIsNotApplied() async throws {
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin()),
                           .ok(try TvFixtures.data(TvFixtures.pollApproved))])
        let gate = TvGate()
        let poll = pollPath
        rig.transport.hook = { request in if request.path == poll { await gate.wait() } }

        let running = rig.launch { await rig.flow.start(server: rig.server) }
        let inFlight = await rig.waitUntil { rig.transport.requests.count >= 2 }
        XCTAssertTrue(inFlight, "the poll is on the wire")

        rig.flow.reset()
        await gate.open()
        await running.value

        XCTAssertEqual(rig.flow.state, .browsing)
        XCTAssertNil(rig.credentials.load(), "a pairing the person walked away from is not completed")
        XCTAssertTrue(rig.credentials.saves.isEmpty)
        XCTAssertNil(rig.addresses.load())
    }

    // MARK: - A stale answer is never applied to a newer request

    /// Poll 1 is held on the wire; a second request is started and shows its own code; then poll 1 is released
    /// with `firstPoll`. The second screen and the credential store must not move.
    private func assertStalePollIsDiscarded(_ firstPoll: FakeTvTransport.Step, file: StaticString = #filePath, line: UInt = #line) async throws {
        let pin = try TLSFixtures.vectorPin()
        let rig = try Rig([.ok(try startAnswer(), captured: pin), firstPoll,
                           .ok(TvFixtures.secondStart, captured: pin)])
        let gate = TvGate()
        let poll = pollPath
        let held = HeldOnce()
        rig.transport.hook = { request in if request.path == poll, await held.take() { await gate.wait() } }

        let first = rig.launch { await rig.flow.start(server: rig.server) }
        let inFlight = await rig.waitUntil { rig.transport.requests.count >= 2 }
        XCTAssertTrue(inFlight, "poll 1 is on the wire", file: file, line: line)

        let second = rig.launch { await rig.flow.restart() }
        let showing = await rig.waitUntil {
            if case .showingCode(let code, _, _) = rig.flow.state { return code == "654321" }
            return false
        }
        XCTAssertTrue(showing, "the second request shows its code", file: file, line: line)

        await gate.open()
        // The first request's task ends only once poll 1 has been handled (and discarded), so the checks below
        // run after the stale answer, not before it.
        await first.value

        guard case .showingCode(let code, let fingerprint, _) = rig.flow.state else {
            return XCTFail("the second screen was replaced by \(rig.flow.state)", file: file, line: line)
        }
        XCTAssertEqual(code, "654321", file: file, line: line)
        XCTAssertEqual(fingerprint, pin.fingerprint, file: file, line: line)
        XCTAssertNil(rig.credentials.load(), file: file, line: line)
        XCTAssertTrue(rig.credentials.saves.isEmpty, file: file, line: line)
        XCTAssertNil(rig.addresses.load(), file: file, line: line)

        rig.flow.reset()
        await second.value
    }

    func testAnApprovedAnswerToAnOlderRequestIsNotAppliedToTheNewOne() async throws {
        try await assertStalePollIsDiscarded(.ok(try TvFixtures.data(TvFixtures.pollApproved)))
    }

    func testADeniedAnswerToAnOlderRequestIsNotAppliedToTheNewOne() async throws {
        try await assertStalePollIsDiscarded(.ok(TvFixtures.pollDenied))
    }

    func testAnExpiredAnswerToAnOlderRequestIsNotAppliedToTheNewOne() async throws {
        try await assertStalePollIsDiscarded(.status(410, "expired"))
    }

    func testAKeyChangedAnswerToAnOlderRequestIsNotAppliedToTheNewOne() async throws {
        try await assertStalePollIsDiscarded(.fail(.keyChanged))
    }

    // MARK: - Expiry and back-off

    func testACodeThatHasExpiredLocallyEndsAsExpiredWithoutAnotherPoll() async throws {
        let clock = TestClock()
        let rig = try Rig([.ok(try startAnswer(), captured: try TLSFixtures.vectorPin())], clock: clock)
        let running = rig.launch { await rig.flow.start(server: rig.server) }
        let polling = await rig.waitUntil { rig.transport.requests.count >= 3 }
        XCTAssertTrue(polling)

        clock.now = Date(timeIntervalSince1970: 1_795_000_301)
        await running.value

        XCTAssertEqual(rig.flow.state, .expired)
        let settled = rig.transport.requests.count
        try await Task.sleep(for: .milliseconds(30))
        XCTAssertEqual(rig.transport.requests.count, settled)
    }

    func testPollsThatKeepFailingUnexpectedlyEndWithCantReachTheServer() async throws {
        let pin = try TLSFixtures.vectorPin()
        let rig = try Rig([.ok(try startAnswer(), captured: pin), .status(403), .status(400), .status(426),
                           .status(418), .status(403), .status(403)], maxMissedPolls: 6)

        let state = await rig.start()

        XCTAssertEqual(state, .failed(.unreachable))
        XCTAssertEqual(rig.transport.requests.filter { $0.path == pollPath }.count, 6)
        XCTAssertTrue(rig.credentials.saves.isEmpty)
    }

    func testASuccessfulPollResetsTheMissedPollCount() async throws {
        let pin = try TLSFixtures.vectorPin()
        let rig = try Rig([.ok(try startAnswer(), captured: pin), .status(403), .status(403),
                           .ok(TvFixtures.pollPending), .status(403), .status(403),
                           .ok(try TvFixtures.data(TvFixtures.pollApproved))], maxMissedPolls: 3)

        let state = await rig.start()

        XCTAssertEqual(state, .approved)
    }
}

/// True for the first caller only: holds poll 1 and lets the rest through.
private actor HeldOnce {
    private var taken = false
    func take() -> Bool { defer { taken = true }; return !taken }
}
