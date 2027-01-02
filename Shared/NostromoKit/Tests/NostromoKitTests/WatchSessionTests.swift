// NostromoKit — WatchSessionTests.swift
//
// The watch app's life across wakes. Its credential cannot be read while the watch is locked, and a
// background wake can happen then. What these guard:
//
//   * "cannot read now" deletes, writes, reloads, sends and cancels nothing, and a background refresh
//     still ends;
//   * the next wake or activation reads again, and the pairing comes back with no second pairing;
//   * only "definitely not paired" (or removed) clears the list's files and redraws the complication;
//   * a wake message from the iPhone causes one fetch, however many arrive together;
//   * the connectivity background task is not over before what it delivered is applied and written down,
//     or its time limit passes.
//
// The iPhone and the credential store are fakes; the clock and the directory are injected.

import XCTest
@testable import NostromoKit

private final class SessionRelay: WatchRelaying, @unchecked Sendable {
    private let lock = NSLock()
    private var _response = WatchRelayResponse(status: 500, body: Data())
    private var _reachable = true
    private var _sent: [WatchRelayRequest] = []
    private var _queued: [WatchRelayRequest] = []
    private var _cancels = 0
    private var _probes = 0
    private var _gate: TvGate?
    private var _contentPending = false
    private var _onContentSettled: (@MainActor () -> Void)?

    /// While set, every request waits here for its answer.
    var gate: TvGate? {
        get { lock.withLock { _gate } }
        set { lock.withLock { _gate = newValue } }
    }

    /// The first time it reads false after this is set, the delivery is put on the main queue, as the app's
    /// delegate does at about the moment WatchConnectivity stops having content pending: whoever saw
    /// "nothing pending" must still let the main queue run.
    var onContentSettled: (@MainActor () -> Void)? {
        get { lock.withLock { _onContentSettled } }
        set { lock.withLock { _onContentSettled = newValue } }
    }

    var hasContentPending: Bool {
        get {
            let (pending, deliver) = lock.withLock { () -> (Bool, (@MainActor () -> Void)?) in
                let deliver = _contentPending ? nil : _onContentSettled
                if deliver != nil { _onContentSettled = nil }
                return (_contentPending, deliver)
            }
            if let deliver { DispatchQueue.main.async { MainActor.assumeIsolated { deliver() } } }
            return pending
        }
        set { lock.withLock { _contentPending = newValue } }
    }

    var response: WatchRelayResponse {
        get { lock.withLock { _response } }
        set { lock.withLock { _response = newValue } }
    }
    var isReachable: Bool {
        get { lock.withLock { _reachable } }
        set { lock.withLock { _reachable = newValue } }
    }
    var sent: [WatchRelayRequest] { lock.withLock { _sent } }
    var queued: [WatchRelayRequest] { lock.withLock { _queued } }
    var cancels: Int { lock.withLock { _cancels } }
    var probes: Int { lock.withLock { _probes } }

    func send(_ request: WatchRelayRequest) async -> Result<WatchRelayResponse, WatchRelayFailure> {
        let gate = lock.withLock { () -> TvGate? in
            _sent.append(request)
            return _gate
        }
        await gate?.wait()
        return .success(response)
    }

    func probeServerKey() async -> Result<String, WatchRelayFailure> {
        lock.withLock { _probes += 1 }
        return .failure(.unreachable)
    }

    func queue(_ request: WatchRelayRequest) { lock.withLock { _queued.append(request) } }
    func cancelQueued() { lock.withLock { _cancels += 1 } }
}

private final class LockableStore: WatchCredentialStoring {
    var credential: WatchCredential?
    var locked = false
    private(set) var saves = 0
    private(set) var clears = 0

    init(_ credential: WatchCredential?) { self.credential = credential }

    func read() -> WatchCredentialRead {
        if locked { return .unavailable }
        return credential.map { .found($0) } ?? .notFound
    }
    func save(_ credential: WatchCredential) throws { saves += 1; self.credential = credential }
    func clear() { clears += 1; credential = nil }
}

@MainActor
final class WatchSessionTests: XCTestCase {

    private let asOfMs: Int64 = 1_733_400_001_000
    private var now: Date { Date(timeIntervalSince1970: Double(asOfMs) / 1000) }
    private let credential = WatchCredential(deviceId: "dev_original", token: "watch-token", primaryName: "Tokyo")

    @MainActor
    private final class Rig {
        let relay = SessionRelay()
        let store: LockableStore
        let directory: URL
        var activated = true
        var reloads = 0
        let now: Date

        init(_ credential: WatchCredential?, directory: URL, now: Date) {
            store = LockableStore(credential)
            self.directory = directory
            self.now = now
        }

        func reloader() -> ComplicationReloader {
            ComplicationReloader(directory: directory, now: { [now] in now },
                                 reload: { MainActor.assumeIsolated { self.reloads += 1 } })
        }

        /// A new launch of the app over this rig's store and directory.
        func launch(contentWait: Duration = .seconds(5)) -> WatchSession {
            WatchSession(relay: relay, store: store, directory: directory, complication: reloader(),
                         relayActivated: { MainActor.assumeIsolated { self.activated } },
                         contentWait: contentWait)
        }
    }

    @MainActor
    private final class Flag {
        var done = false
    }

    private func makeRig(paired: Bool) throws -> Rig {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("watch-session-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: directory) }
        let rig = Rig(paired ? credential : nil, directory: directory, now: now)
        rig.relay.response = WatchRelayResponse(status: 200, body: try goldenWatchSnapshot())
        return rig
    }

    /// What an earlier run left: a summary, a roster, and a complication already drawn from the summary.
    private func seed(_ rig: Rig) throws {
        try JSONEncoder().encode(WidgetSummary(count: 7, state: .red, asOfMs: asOfMs))
            .write(to: rig.directory.appendingPathComponent(WidgetSummary.fileName))
        try Data("{}".utf8).write(to: rig.directory.appendingPathComponent("roster.json"))
        rig.reloader().update()
        XCTAssertEqual(rig.reloads, 1, "the face was drawn from the seeded summary")
        rig.reloads = 0
    }

    private struct Kept: Equatable {
        let data: Data
        let modified: Date?
    }

    private func files(_ rig: Rig) throws -> [String: Kept] {
        var found: [String: Kept] = [:]
        for name in try FileManager.default.contentsOfDirectory(atPath: rig.directory.path) {
            let url = rig.directory.appendingPathComponent(name)
            let modified = try FileManager.default.attributesOfItem(atPath: url.path)[.modificationDate] as? Date
            found[name] = Kept(data: try Data(contentsOf: url), modified: modified)
        }
        return found
    }

    private func exists(_ rig: Rig, _ name: String) -> Bool {
        FileManager.default.fileExists(atPath: rig.directory.appendingPathComponent(name).path)
    }

    private func backgroundRefresh(_ session: WatchSession) -> (Flag, Task<Void, Never>) {
        let flag = Flag()
        let task = Task { @MainActor in
            await session.backgroundRefresh()
            flag.done = true
        }
        return (flag, task)
    }

    private func assertFetched(_ rig: Rig, _ session: WatchSession, _ message: String,
                               file: StaticString = #filePath, line: UInt = #line) async {
        await assertEventually("\(message): the snapshot is shown", file: file, line: line) {
            session.transport?.status == .fresh && WidgetSummary.read(from: rig.directory)?.count == 2
        }
        XCTAssertEqual(session.pairing.state, .paired(primaryName: "Tokyo"), message, file: file, line: line)
        XCTAssertNotNil(session.list, message, file: file, line: line)
        XCTAssertFalse(rig.relay.sent.isEmpty, message, file: file, line: line)
        XCTAssertTrue(rig.relay.sent.allSatisfy { $0 == WatchRelayTransport.snapshotRequest(token: "watch-token") },
                      "\(message): only snapshots, never a pairing", file: file, line: line)
        XCTAssertEqual(rig.store.saves, 0, message, file: file, line: line)
        XCTAssertEqual(rig.store.clears, 0, message, file: file, line: line)
    }

    // MARK: - Locked

    func testALockedBackgroundRefreshTouchesNothingAndEndsEvenIfTheRelayNeverActivates() async throws {
        let rig = try makeRig(paired: true)
        try seed(rig)
        rig.store.locked = true
        rig.activated = false
        let before = try files(rig)

        let session = rig.launch()
        let (flag, task) = backgroundRefresh(session)
        await assertEventually("the background task ends at once", timeout: 1.5) { flag.done }
        await task.value

        XCTAssertEqual(session.pairing.state, .unknown)
        XCTAssertNil(session.transport)
        XCTAssertNil(session.list)
        XCTAssertEqual(try files(rig), before, "nothing written, nothing deleted")
        XCTAssertEqual(rig.reloads, 0)
        XCTAssertTrue(rig.relay.sent.isEmpty)
        XCTAssertTrue(rig.relay.queued.isEmpty)
        XCTAssertEqual(rig.relay.cancels, 0)
        XCTAssertEqual(rig.store.clears, 0)
    }

    func testNothingThatWakesALockedWatchTouchesAnything() async throws {
        let rig = try makeRig(paired: true)
        try seed(rig)
        rig.store.locked = true
        let before = try files(rig)

        let session = rig.launch()
        session.becameActive()
        session.reachabilityChanged()
        rig.relay.isReachable = false
        session.reachabilityChanged()
        rig.relay.isReachable = true
        await session.backgroundRefresh()
        await session.pairing.receivedPhonePairing(code: "483920", expiresAtMs: UInt64.max)
        await session.pairing.checkServerKey()
        await observationWindow(0.2)

        XCTAssertEqual(session.pairing.state, .unknown)
        XCTAssertNil(session.transport)
        XCTAssertEqual(try files(rig), before, "nothing written, nothing deleted")
        XCTAssertEqual(rig.reloads, 0)
        XCTAssertTrue(rig.relay.sent.isEmpty, "a locked watch spends no code and asks for nothing")
        XCTAssertTrue(rig.relay.queued.isEmpty)
        XCTAssertEqual(rig.relay.cancels, 0)
        XCTAssertEqual(rig.relay.probes, 0)
        XCTAssertEqual(rig.store.saves, 0)
        XCTAssertEqual(rig.store.clears, 0)
    }

    // MARK: - Unlocked again

    func testAWatchLaunchedLockedRecoversWhenItBecomesActive() async throws {
        let rig = try makeRig(paired: true)
        try seed(rig)
        rig.store.locked = true
        let session = rig.launch()

        rig.store.locked = false
        session.becameActive()

        await assertFetched(rig, session, "became active")
    }

    func testAWatchLaunchedLockedRecoversWhenReachabilityChanges() async throws {
        let rig = try makeRig(paired: true)
        try seed(rig)
        rig.store.locked = true
        let session = rig.launch()

        rig.store.locked = false
        session.reachabilityChanged()

        await assertFetched(rig, session, "reachability changed")
        XCTAssertEqual(rig.relay.cancels, 0)
    }

    func testABackgroundWakeAfterALockedOneWaitsForTheRelayAndFetches() async throws {
        let rig = try makeRig(paired: true)
        try seed(rig)
        rig.store.locked = true
        rig.activated = false
        let session = rig.launch()
        await session.backgroundRefresh()

        rig.store.locked = false
        let (flag, task) = backgroundRefresh(session)
        await observationWindow(0.2)
        XCTAssertFalse(flag.done, "waits for the relay to activate")
        XCTAssertTrue(rig.relay.sent.isEmpty, "nothing is sent before activation")

        rig.activated = true
        await assertEventually("the background task ends", timeout: 5) { flag.done }
        await task.value

        XCTAssertEqual(session.transport?.status, .fresh, "the task ends only with the answer in")
        await assertFetched(rig, session, "background wake")
    }

    func testAPhoneCodeAfterUnlockDoesNotPairASecondTime() async throws {
        let rig = try makeRig(paired: true)
        rig.store.locked = true
        let session = rig.launch()

        rig.store.locked = false
        await session.pairing.receivedPhonePairing(code: "483920", expiresAtMs: UInt64.max)

        await assertFetched(rig, session, "phone code after unlock")
    }

    func testAPairedLaunchFetches() async throws {
        let rig = try makeRig(paired: true)

        let session = rig.launch()

        await assertFetched(rig, session, "paired launch")
    }

    // MARK: - Definitely not paired

    private func assertClearedAndRedrawnOnce(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertFalse(exists(rig, WidgetSummary.fileName), "summary.json goes", file: file, line: line)
        XCTAssertFalse(exists(rig, "roster.json"), "roster.json goes", file: file, line: line)
        XCTAssertEqual(rig.reloads, 1, "the complication is redrawn once", file: file, line: line)
    }

    func testAWatchWithNoCredentialClearsWhatAnEarlierRunKept() async throws {
        let rig = try makeRig(paired: false)
        try seed(rig)

        let session = rig.launch()

        XCTAssertEqual(session.pairing.state, .notPaired)
        XCTAssertNil(session.transport)
        XCTAssertNil(session.list)
        assertClearedAndRedrawnOnce(rig)

        session.becameActive()
        await session.backgroundRefresh()
        XCTAssertEqual(rig.reloads, 1)
        XCTAssertTrue(rig.relay.sent.isEmpty)
    }

    func testALockedWatchThatTurnsOutNotToBePairedClearsOnlyThen() async throws {
        let rig = try makeRig(paired: false)
        try seed(rig)
        rig.store.locked = true
        let session = rig.launch()
        XCTAssertTrue(exists(rig, WidgetSummary.fileName))

        rig.store.locked = false
        session.becameActive()

        XCTAssertEqual(session.pairing.state, .notPaired)
        assertClearedAndRedrawnOnce(rig)
    }

    func testAnUnpairedWatchWithdrawsAQueuedRequestOnceTheRelayIsActivated() async throws {
        let rig = try makeRig(paired: false)
        rig.activated = false
        let session = rig.launch()

        session.reachabilityChanged()
        XCTAssertEqual(rig.relay.cancels, 0, "not before activation")

        rig.activated = true
        session.reachabilityChanged()
        XCTAssertGreaterThanOrEqual(rig.relay.cancels, 1)
        XCTAssertTrue(rig.relay.sent.isEmpty)
    }

    func testAWatchThePrimaryRemovedForgetsItsCredentialAndList() async throws {
        let rig = try makeRig(paired: true)
        try seed(rig)
        rig.relay.response = WatchRelayResponse(status: 401, body: Data(#"{"error":"revoked"}"#.utf8))

        let session = rig.launch()

        await assertEventually("removed") { session.pairing.state == .removed && session.transport == nil }
        XCTAssertNil(session.list)
        XCTAssertNil(rig.store.credential)
        assertClearedAndRedrawnOnce(rig)
    }

    // MARK: - A wake from the iPhone

    /// A later snapshot than the golden one, with `badge` waiting.
    private func laterSnapshot(badge: Int) throws -> Data {
        var object = try tvBodyObject(goldenWatchSnapshot())
        var frames = try XCTUnwrap(object["frames"] as? [[String: Any]])
        let index = try XCTUnwrap(frames.firstIndex { $0["type"] as? String == "push_waiting" })
        frames[index]["badge"] = badge
        object["frames"] = frames
        object["as_of_ms"] = asOfMs + 60_000
        return try JSONSerialization.data(withJSONObject: object)
    }

    private func summaryCount(_ rig: Rig) -> Int? { WidgetSummary.read(from: rig.directory)?.count }

    /// A paired, running watch app whose first snapshot (2 waiting) is shown.
    private func shownSession(_ rig: Rig, contentWait: Duration = .seconds(5)) async -> WatchSession {
        let session = rig.launch(contentWait: contentWait)
        await assertFetched(rig, session, "first snapshot")
        XCTAssertEqual(rig.relay.sent.count, 1)
        return session
    }

    func testAWakeFetchesOnceAndWritesWhatItGot() async throws {
        let rig = try makeRig(paired: true)
        let session = await shownSession(rig)
        rig.relay.response = WatchRelayResponse(status: 200, body: try laterSnapshot(badge: 5))

        await session.woken().value

        XCTAssertEqual(rig.relay.sent.count, 2)
        XCTAssertEqual(rig.relay.sent.last, WatchRelayTransport.snapshotRequest(token: "watch-token"))
        XCTAssertEqual(summaryCount(rig), 5, "the wake is over only with the answer written down")
    }

    func testThreeWakesAtOnceMakeOneFetchAndALaterOneFetchesAgain() async throws {
        let rig = try makeRig(paired: true)
        let session = await shownSession(rig)
        let gate = TvGate()
        rig.relay.gate = gate

        let first = session.woken()
        let second = session.woken()
        await assertEventually("the wake's request is sent") { rig.relay.sent.count == 2 }
        let third = session.woken()
        await observationWindow(0.2)

        XCTAssertEqual(rig.relay.sent.count, 2)
        XCTAssertEqual(first, second, "the one that is running")
        XCTAssertEqual(first, third)

        await gate.open()
        await first.value
        XCTAssertEqual(rig.relay.sent.count, 2)

        await session.woken().value
        XCTAssertEqual(rig.relay.sent.count, 3, "the last one is over, so this is a new wake")
    }

    func testAWakeThatLaunchesTheAppMakesNoSecondFetch() async throws {
        let rig = try makeRig(paired: true)
        let gate = TvGate()
        rig.relay.gate = gate
        let session = rig.launch()

        let wake = session.woken()
        await observationWindow(0.2)
        await gate.open()
        await wake.value
        await observationWindow(0.2)

        XCTAssertEqual(rig.relay.sent.count, 1)
        XCTAssertEqual(summaryCount(rig), 2)
    }

    func testAWakeOnALockedWatchFetchesNothingAndChangesNoFile() async throws {
        let rig = try makeRig(paired: true)
        try seed(rig)
        rig.store.locked = true
        rig.activated = false
        let before = try files(rig)
        let session = rig.launch()

        let flag = Flag()
        let wake = session.woken()
        Task { @MainActor in
            await wake.value
            flag.done = true
        }
        await assertEventually("the wake ends at once", timeout: 1.5) { flag.done }

        XCTAssertEqual(try files(rig), before)
        XCTAssertEqual(rig.reloads, 0)
        XCTAssertTrue(rig.relay.sent.isEmpty)
        XCTAssertTrue(rig.relay.queued.isEmpty)
        XCTAssertEqual(rig.relay.cancels, 0)
        XCTAssertEqual(rig.store.saves, 0)
        XCTAssertEqual(rig.store.clears, 0)
    }

    func testAWakeOnAnUnpairedWatchFetchesNothingAndChangesNoFile() async throws {
        let rig = try makeRig(paired: false)
        let session = rig.launch()
        let before = try files(rig)
        let reloads = rig.reloads

        await session.woken().value
        await observationWindow(0.2)

        XCTAssertEqual(try files(rig), before)
        XCTAssertEqual(rig.reloads, reloads)
        XCTAssertTrue(rig.relay.sent.isEmpty)
        XCTAssertTrue(rig.relay.queued.isEmpty)
        XCTAssertEqual(rig.store.saves, 0)
    }

    // MARK: - The connectivity background task

    @MainActor
    private final class Ending {
        var done = false
        /// The complication's count at the moment the task ended.
        var count: Int?
    }

    private func connectivityWake(_ session: WatchSession, _ rig: Rig) -> Ending {
        let ending = Ending()
        let directory = rig.directory
        Task { @MainActor in
            await session.connectivityWake()
            ending.count = WidgetSummary.read(from: directory)?.count
            ending.done = true
        }
        return ending
    }

    /// What the app does with the phone's application context.
    private func deliversContext(_ body: Data, to session: WatchSession) -> @MainActor () -> Void {
        return { session.transport?.receivedApplicationContext([WatchRelay.snapshotContextKey: body]) }
    }

    func testTheConnectivityTaskIsNotOverUntilTheDeliveredSnapshotIsWrittenDown() async throws {
        let rig = try makeRig(paired: true)
        let session = await shownSession(rig, contentWait: .seconds(30))
        let later = try laterSnapshot(badge: 5)
        rig.relay.hasContentPending = true

        let ending = connectivityWake(session, rig)
        await observationWindow(0.2)
        XCTAssertFalse(ending.done, "content is still pending")

        rig.relay.onContentSettled = deliversContext(later, to: session)
        rig.relay.hasContentPending = false
        await assertEventually("the task ends", timeout: 5) { ending.done }

        XCTAssertEqual(ending.count, 5, "written before the task ended, not after")
        XCTAssertEqual(rig.relay.sent.count, 1, "the task starts no fetch of its own")
    }

    func testABackgroundLaunchWaitsForActivationAndThenForWhatItDelivers() async throws {
        let rig = try makeRig(paired: true)
        rig.activated = false
        let later = try laterSnapshot(badge: 5)
        let session = rig.launch(contentWait: .seconds(30))

        let ending = connectivityWake(session, rig)
        await observationWindow(0.2)
        XCTAssertFalse(ending.done, "before activation, nothing pending means nothing yet")

        rig.relay.hasContentPending = true
        rig.activated = true
        await observationWindow(0.2)
        XCTAssertFalse(ending.done)

        rig.relay.onContentSettled = deliversContext(later, to: session)
        rig.relay.hasContentPending = false
        await assertEventually("the task ends", timeout: 5) { ending.done }

        XCTAssertEqual(ending.count, 5)
        XCTAssertTrue(rig.relay.sent.isEmpty, "the task starts no fetch of its own")
    }

    func testTheConnectivityTaskGivesUpAtItsTimeLimit() async throws {
        let rig = try makeRig(paired: true)
        let session = await shownSession(rig, contentWait: .seconds(1))
        rig.relay.hasContentPending = true   // and it stays so

        let ending = connectivityWake(session, rig)
        await observationWindow(0.2)
        XCTAssertFalse(ending.done)

        await assertEventually("the task ends at its limit", timeout: 5) { ending.done }
        XCTAssertEqual(rig.relay.sent.count, 1)
    }

    func testTheConnectivityTaskWaitsForTheFetchOfAWakeItDelivers() async throws {
        let rig = try makeRig(paired: true)
        let session = await shownSession(rig, contentWait: .seconds(30))
        rig.relay.response = WatchRelayResponse(status: 200, body: try laterSnapshot(badge: 5))
        let gate = TvGate()
        rig.relay.gate = gate
        rig.relay.hasContentPending = true

        let ending = connectivityWake(session, rig)
        rig.relay.onContentSettled = { _ = session.woken() }
        rig.relay.hasContentPending = false
        await assertEventually("the wake's request is sent") { rig.relay.sent.count == 2 }
        await observationWindow(0.2)
        XCTAssertFalse(ending.done, "its answer is not in yet")

        await gate.open()
        await assertEventually("the task ends") { ending.done }

        XCTAssertEqual(ending.count, 5)
        XCTAssertEqual(rig.relay.sent.count, 2)
    }

    func testTheConnectivityTaskWaitsForARequestAlreadyInFlight() async throws {
        let rig = try makeRig(paired: true)
        let gate = TvGate()
        rig.relay.gate = gate
        let session = rig.launch()
        await assertEventually("the launch's request is sent") { rig.relay.sent.count == 1 }

        let ending = connectivityWake(session, rig)
        await observationWindow(0.2)
        XCTAssertFalse(ending.done)

        await gate.open()
        await assertEventually("the task ends") { ending.done }

        XCTAssertEqual(ending.count, 2)
        XCTAssertEqual(rig.relay.sent.count, 1)
    }

    func testTheConnectivityTaskOnALockedWatchEndsAtOnceAndTouchesNothing() async throws {
        let rig = try makeRig(paired: true)
        try seed(rig)
        rig.store.locked = true
        rig.activated = false
        rig.relay.hasContentPending = true
        let before = try files(rig)
        let session = rig.launch(contentWait: .seconds(30))

        let ending = connectivityWake(session, rig)
        await assertEventually("the task ends at once", timeout: 1.5) { ending.done }

        XCTAssertEqual(try files(rig), before)
        XCTAssertEqual(rig.reloads, 0)
        XCTAssertTrue(rig.relay.sent.isEmpty)
        XCTAssertTrue(rig.relay.queued.isEmpty)
        XCTAssertEqual(rig.relay.cancels, 0)
        XCTAssertEqual(rig.store.clears, 0)
    }
}
