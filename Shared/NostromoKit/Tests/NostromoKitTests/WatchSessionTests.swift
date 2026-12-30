// NostromoKit — WatchSessionTests.swift
//
// The watch app's life across wakes. Its credential cannot be read while the watch is locked, and a
// background wake can happen then. What these guard:
//
//   * "cannot read now" deletes, writes, reloads, sends and cancels nothing, and a background refresh
//     still ends;
//   * the next wake or activation reads again, and the pairing comes back with no second pairing;
//   * only "definitely not paired" (or removed) clears the list's files and redraws the complication.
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
        lock.withLock { () -> Result<WatchRelayResponse, WatchRelayFailure> in
            _sent.append(request)
            return .success(_response)
        }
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
        func launch() -> WatchSession {
            WatchSession(relay: relay, store: store, directory: directory, complication: reloader(),
                         relayActivated: { MainActor.assumeIsolated { self.activated } })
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
}
