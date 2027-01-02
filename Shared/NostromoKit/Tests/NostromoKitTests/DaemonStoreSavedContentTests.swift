// NostromoKit — DaemonStoreSavedContentTests.swift
//
// The phone opens showing the last data and badges: what a `DaemonStore` leaves on disk when the app
// goes to the background, what a relaunch shows with no connection, and that a revoke leaves nothing.

import XCTest
import Combine
import SwiftUI
@testable import NostromoKit

@MainActor
private final class SavedContentTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(false)
    let frames = PassthroughSubject<HostedServerMsg, Never>()

    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }
    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> {
        Just(ConnectionState.connecting).eraseToAnyPublisher()
    }
    var quietReconnectPublisher: AnyPublisher<Bool, Never> { Just(false).eraseToAnyPublisher() }
    func retryNow() {}
    func start() {}
    func stop() {}
    func refreshNow() {}
    func resetResume() {}
    func send(_ msg: some Encodable) {}
}

private final class StoreClock {
    var now: Date
    init(_ now: Date) { self.now = now }
}

@MainActor
private func letMainLoopTurn() async {
    for _ in 0..<3 {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            RunLoop.main.perform { continuation.resume() }
        }
    }
}

@MainActor
final class DaemonStoreSavedContentTests: XCTestCase {

    // 2027-01-15T08:00:00Z: a whole second, because the snapshot is stored as ISO-8601.
    private let start = Date(timeIntervalSince1970: 1_800_000_000)

    private let motherJobs = #"{"type":"mother_jobs","jobs":[{"id":"j1","state":"running","title":"T"}]}"#
    private let waiting: String = #"{"type":"push_waiting","badge":3,"items":["#
        + #"{"item_ref":"dec-1","kind":"decision","host":"mac-a","since":"2027-01-15T07:00:00Z","request_id":"req-1","may_answer":true},"#
        + #"{"item_ref":"app-1","kind":"approval","host":"mac-a","tag":"f-1","may_answer":true},"#
        + #"{"item_ref":"job-1","kind":"mother","host":"mac-b","ref":"Job 0000aaaa"}]}"#

    private var directory: URL!
    private var url: URL { directory.appendingPathComponent("content-cache.json") }
    private var fileExists: Bool { FileManager.default.fileExists(atPath: url.path) }

    override func setUpWithError() throws {
        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("DaemonStoreSavedContentTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let dir = directory!
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
    }

    // MARK: Helpers

    /// `cacheClock` times the cache's writes, `storeClock` the store's own events.
    private func makeStore(cacheClock: StoreClock? = nil, storeClock: StoreClock? = nil) async
        -> (store: DaemonStore, transport: SavedContentTransport) {
        let cacheClock = cacheClock ?? StoreClock(start)
        let storeClock = storeClock ?? StoreClock(start)
        let transport = SavedContentTransport()
        let cache = ContentCache(url: url, debounce: 60, now: { cacheClock.now })
        let store = DaemonStore(client: transport, cache: cache, now: { storeClock.now })
        await letMainLoopTurn()   // the transport's initial "disconnected" is delivered first
        return (store, transport)
    }

    private func setLink(_ up: Bool, _ transport: SavedContentTransport) async {
        transport.connectedSubject.send(up)
        await letMainLoopTurn()
    }

    private func deliver(_ json: String, via transport: SavedContentTransport) async {
        transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await letMainLoopTurn()
    }

    private func savedTime() throws -> Date {
        try XCTUnwrap(ContentCache(url: url).load()).savedAt
    }

    /// An earlier run of the app: connect, hear `frames`, go to the background.
    private func earlierRun(_ frames: [String]) async {
        let (store, transport) = await makeStore()
        await setLink(true, transport)
        for frame in frames { await deliver(frame, via: transport) }
        store.scenePhaseChanged(to: .background)
    }

    // MARK: - Saved on the way to the background

    func testGoingToTheBackgroundSavesWhatArrivedSoARelaunchShowsItWithNoConnection() async throws {
        let (store, transport) = await makeStore()
        await setLink(true, transport)
        await deliver(motherJobs, via: transport)
        XCTAssertFalse(fileExists, "still inside the debounce window")

        store.scenePhaseChanged(to: .background)
        XCTAssertTrue(fileExists, "on disk by the time the call returns")

        let (relaunched, _) = await makeStore()
        XCTAssertEqual(relaunched.motherJobs.map(\.id), ["j1"])
        XCTAssertFalse(relaunched.connected)
        XCTAssertTrue(relaunched.isStale)
    }

    func testARelaunchHasTheSavedWaitingRowsAndBadgeWithNothingToAnswerWith() async throws {
        await earlierRun([waiting])

        let (relaunched, _) = await makeStore()

        let since = start.addingTimeInterval(-3600)
        XCTAssertEqual(relaunched.savedWaiting, SavedWaiting(items: [
            PushWaitingItemWire(itemRef: "dec-1", kind: .decision, host: "mac-a", ref: nil, since: since),
            PushWaitingItemWire(itemRef: "job-1", kind: .mother, host: "mac-b", ref: "Job 0000aaaa"),
        ], badge: 2))
    }

    // MARK: - The age of what is shown

    func testBackgroundingAfterTheLinkDroppedSavesTheDropTimeAndAFrameAfterAReconnectSavesItsArrivalTime() async throws {
        let cacheClock = StoreClock(start)
        let storeClock = StoreClock(start)
        let (store, transport) = await makeStore(cacheClock: cacheClock, storeClock: storeClock)
        await setLink(true, transport)
        await deliver(motherJobs, via: transport)

        storeClock.now = start.addingTimeInterval(60)
        await setLink(false, transport)
        cacheClock.now = start.addingTimeInterval(3600)
        store.scenePhaseChanged(to: .background)
        XCTAssertEqual(try savedTime(), start.addingTimeInterval(60))

        storeClock.now = start.addingTimeInterval(3600)
        await setLink(true, transport)
        await deliver(motherJobs, via: transport)
        store.scenePhaseChanged(to: .background)
        XCTAssertEqual(try savedTime(), start.addingTimeInterval(3600))
    }

    func testADropNoticedOnResumeAfterSuspensionKeepsTheTimeOfGoingToTheBackground() async throws {
        let clock = StoreClock(start)
        let (store, transport) = await makeStore(cacheClock: clock, storeClock: clock)
        await setLink(true, transport)
        await deliver(motherJobs, via: transport)
        store.scenePhaseChanged(to: .background)

        clock.now = start.addingTimeInterval(8 * 3600)   // suspended all this time
        store.scenePhaseChanged(to: .active)
        await setLink(false, transport)
        XCTAssertEqual(store.lastKnownAt, start)

        store.scenePhaseChanged(to: .background)
        XCTAssertEqual(try savedTime(), start)
    }

    func testAFrameArrivingInTheBackgroundMovesTheSavedTimeToItsArrivalNotToTheResume() async throws {
        let clock = StoreClock(start)
        let (store, transport) = await makeStore(cacheClock: clock, storeClock: clock)
        await setLink(true, transport)
        await deliver(motherJobs, via: transport)
        store.scenePhaseChanged(to: .background)

        let arrival = start.addingTimeInterval(20)
        clock.now = arrival
        await deliver(motherJobs, via: transport)   // not yet suspended

        clock.now = start.addingTimeInterval(8 * 3600)
        store.scenePhaseChanged(to: .active)
        await setLink(false, transport)
        XCTAssertEqual(store.lastKnownAt, arrival)

        store.scenePhaseChanged(to: .background)
        XCTAssertEqual(try savedTime(), arrival)
    }

    func testAReconnectThatHearsNothingDoesNotMakeTheContentLookNewer() async throws {
        let clock = StoreClock(start)
        let (store, transport) = await makeStore(cacheClock: clock, storeClock: clock)
        await setLink(true, transport)
        await deliver(motherJobs, via: transport)
        let dropped = start.addingTimeInterval(60)
        clock.now = dropped
        await setLink(false, transport)

        clock.now = start.addingTimeInterval(3600)
        await setLink(true, transport)   // no snapshot follows
        clock.now = start.addingTimeInterval(4 * 3600)
        store.scenePhaseChanged(to: .background)
        XCTAssertEqual(try savedTime(), dropped)

        store.scenePhaseChanged(to: .active)
        await setLink(false, transport)
        XCTAssertEqual(store.lastKnownAt, dropped)
        store.scenePhaseChanged(to: .background)
        XCTAssertEqual(try savedTime(), dropped)
    }

    func testARelaunchThatConnectsButHearsNothingKeepsTheSavedTime() async throws {
        await earlierRun([motherJobs])

        let later = StoreClock(start.addingTimeInterval(86_400))
        let (relaunched, transport) = await makeStore(cacheClock: later, storeClock: later)
        await setLink(true, transport)
        relaunched.scenePhaseChanged(to: .background)
        XCTAssertEqual(try savedTime(), start)

        await setLink(false, transport)
        XCTAssertEqual(relaunched.lastKnownAt, start)
    }

    func testARelaunchThatNeverConnectsDoesNotMakeTheContentLookNewer() async throws {
        await earlierRun([motherJobs])

        let later = StoreClock(start.addingTimeInterval(86_400))
        let (relaunched, _) = await makeStore(cacheClock: later, storeClock: later)
        relaunched.scenePhaseChanged(to: .background)

        XCTAssertEqual(try savedTime(), start)
        let (again, _) = await makeStore(cacheClock: later, storeClock: later)
        XCTAssertEqual(again.lastKnownAt, start)
    }

    // MARK: - Revoke

    func testWipeAllDeletesTheSavedRowsAndNoLaterFrameOrBackgroundBringsThemBack() async throws {
        await earlierRun([waiting])
        let (store, transport) = await makeStore()
        XCTAssertNotNil(store.savedWaiting)
        await setLink(true, transport)
        await deliver(waiting, via: transport)   // recorded, write still pending

        store.wipeAll()
        XCTAssertNil(store.savedWaiting)
        XCTAssertFalse(fileExists)

        await deliver(waiting, via: transport)   // already in flight
        store.scenePhaseChanged(to: .background)
        XCTAssertFalse(fileExists)

        let (relaunched, _) = await makeStore()
        XCTAssertNil(relaunched.savedWaiting)
    }

    // MARK: - A file from an older build

    func testACacheFileWithNoWaitingRowsLoadsAsBefore() async throws {
        let older = #"{"savedAt":"2027-01-15T08:00:00Z","frames":[{"type":"mother_jobs","json":"{\"type\":\"mother_jobs\",\"jobs\":[{\"id\":\"j1\",\"state\":\"running\",\"title\":\"T\"}]}"}]}"#
        try Data(older.utf8).write(to: url)

        let (store, _) = await makeStore()

        XCTAssertNil(store.savedWaiting)
        XCTAssertEqual(store.motherJobs.map(\.id), ["j1"])
        XCTAssertEqual(store.lastKnownAt, start)
        XCTAssertTrue(store.isStale)
    }
}
