// NostromoKit — WatchListModelTests.swift
//
// What the watch screen and its complication are told over time:
//
//   - "as of" whenever the data is over a minute old OR anything is wrong, so a kept list is never passed off
//     as current; an unreachable iPhone is said apart from an unreachable primary.
//   - There is no list before a snapshot (never "nothing waiting" before one).
//   - `summary.json` follows each successful refresh and no failed one, holds a count, a state and a time and
//     nothing else, and goes away with the watch. It never says "quiet" when the waiting list is unknown or
//     an approval is held.
//   - A host the watch has heard of is remembered across launches, until the watch is cleared.
//
// The iPhone is a scripted fake; the clock and the directory are injected.

import XCTest
@testable import NostromoKit

private final class ListWatchRelay: WatchRelaying, @unchecked Sendable {
    private let lock = NSLock()
    private var answers: [Result<WatchRelayResponse, WatchRelayFailure>] = []

    func answer(_ result: Result<WatchRelayResponse, WatchRelayFailure>) { lock.withLock { answers.append(result) } }

    var isReachable: Bool { true }

    func send(_ request: WatchRelayRequest) async -> Result<WatchRelayResponse, WatchRelayFailure> {
        lock.withLock { () -> Result<WatchRelayResponse, WatchRelayFailure> in
            answers.isEmpty ? .failure(.unreachable) : answers.removeFirst()
        }
    }

    func probeServerKey() async -> Result<String, WatchRelayFailure> { .failure(.unreachable) }
    func queue(_ request: WatchRelayRequest) {}
    func cancelQueued() {}
}

@MainActor
final class WatchListModelTests: XCTestCase {

    private typealias F = WatchFrames

    private let asOfMs: Int64 = 1_733_400_001_000
    private var now: Date { Date(timeIntervalSince1970: Double(asOfMs) / 1000) }

    @MainActor
    private final class Rig {
        let relay: ListWatchRelay
        let transport: WatchRelayTransport
        let model: WatchListModel

        init(directory: URL?) {
            let relay = ListWatchRelay()
            self.relay = relay
            transport = WatchRelayTransport(relay: relay, token: "watch-token")
            model = WatchListModel(transport: transport, primaryName: "tokyo", directory: directory)
        }

        func refresh(_ body: Data) async {
            relay.answer(.success(WatchRelayResponse(status: 200, body: body)))
            await transport.refresh()
        }

        func refresh(status: Int, _ body: Data = Data()) async {
            relay.answer(.success(WatchRelayResponse(status: status, body: body)))
            await transport.refresh()
        }

        func fail(_ failure: WatchRelayFailure) async {
            relay.answer(.failure(failure))
            await transport.refresh()
        }
    }

    private func makeDirectory() throws -> URL {
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("watch-list-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: url) }
        return url
    }

    private func body(asOfMs: Int64, _ frames: [[String: Any]]) throws -> Data {
        try JSONSerialization.data(withJSONObject: ["v": 1, "as_of_ms": asOfMs, "frames": frames] as [String: Any])
    }

    private func summaryURL(_ directory: URL) -> URL { directory.appendingPathComponent(WidgetSummary.fileName) }

    private func hasSummary(_ directory: URL) -> Bool {
        FileManager.default.fileExists(atPath: summaryURL(directory).path)
    }

    private func assertSummary(_ directory: URL, count: Int?, state: NeedsYouState, asOfMs: Int64,
                               file: StaticString = #filePath, line: UInt = #line) async {
        let matched = await waitUntil {
            guard let summary = WidgetSummary.read(from: directory) else { return false }
            return summary.count == count && summary.state == state && summary.asOfMs == asOfMs
        }
        XCTAssertTrue(matched, "summary is \(String(describing: WidgetSummary.read(from: directory)))",
                      file: file, line: line)
    }

    private func list(_ rig: Rig) -> WatchNeedsYou? { rig.model.needsYou(redacted: false, now: now) }

    // MARK: - Freshness

    private func freshness(age: TimeInterval?, phoneReachable: Bool = true,
                           status: WatchRelayTransport.Status = .fresh) -> WatchFreshness {
        WatchFreshness.make(lastSuccess: age.map { now.addingTimeInterval(-$0) }, phoneReachable: phoneReachable,
                            status: status, now: now)
    }

    func testCurrentDataNeedsNoCaveat() {
        let cases: [(age: TimeInterval, status: WatchRelayTransport.Status)] = [(5, .fresh), (60, .fresh), (5, .loading)]
        for c in cases {
            let found = freshness(age: c.age, status: c.status)
            XCTAssertNil(found.asOf, "\(c.age) \(c.status)")
            XCTAssertNil(found.problem, "\(c.age) \(c.status)")
        }
    }

    func testDataOverAMinuteOldSaysWhenItIsFrom() {
        let found = freshness(age: 61)

        XCTAssertEqual(found.asOf, now.addingTimeInterval(-61))
        XCTAssertNil(found.problem)
    }

    func testAnythingWrongSaysWhatAndAlsoWhenTheKeptListIsFrom() {
        let cases: [(reachable: Bool, status: WatchRelayTransport.Status, problem: String)] = [
            (false, .fresh, "iPhone not reachable"),
            (true, .phoneUnreachable, "iPhone not reachable"),
            (true, .cantReachNostromo, "Can't reach Nostromo"),
            (true, .secureConnectionNeeded, "Secure connection needed"),
            (true, .snapshotTooLarge, "Too much to show here yet"),
        ]
        for c in cases {
            let found = freshness(age: 5, phoneReachable: c.reachable, status: c.status)
            XCTAssertEqual(found.problem, c.problem, "\(c.status)")
            XCTAssertEqual(found.asOf, now.addingTimeInterval(-5), "\(c.status): a kept list is dated")
        }
    }

    func testWithNothingEverFetchedThereIsOnlyTheProblem() {
        let found = freshness(age: nil, status: .cantReachNostromo)

        XCTAssertNil(found.asOf)
        XCTAssertEqual(found.problem, "Can't reach Nostromo")
    }

    // MARK: - The summary file's shape

    func testTheSummaryReadsItsWireShapeWithAnUnknownCountAsUnknown() throws {
        let directory = try makeDirectory()
        try Data(#"{"count":2,"state":"amber","as_of_ms":1733400001000}"#.utf8).write(to: summaryURL(directory))

        let known = try XCTUnwrap(WidgetSummary.read(from: directory))
        XCTAssertEqual(known.count, 2)
        XCTAssertEqual(known.state, .amber)
        XCTAssertEqual(known.asOfMs, asOfMs)

        try Data(#"{"state":"quiet","as_of_ms":1733400001000}"#.utf8).write(to: summaryURL(directory))
        let unknown = try XCTUnwrap(WidgetSummary.read(from: directory))
        XCTAssertNil(unknown.count)

        try Data(#"{"state":"unknown","as_of_ms":1733400001000}"#.utf8).write(to: summaryURL(directory))
        let unheard = try XCTUnwrap(WidgetSummary.read(from: directory))
        XCTAssertEqual(unheard.state, .unknown)
        XCTAssertNil(unheard.count)
    }

    func testAMissingOrUnreadableSummaryReadsAsNothing() throws {
        let directory = try makeDirectory()
        XCTAssertNil(WidgetSummary.read(from: directory))

        try Data("junk".utf8).write(to: summaryURL(directory))
        XCTAssertNil(WidgetSummary.read(from: directory))
    }

    // MARK: - Before a snapshot

    func testThereIsNoListAndNoSummaryBeforeASnapshot() async throws {
        let directory = try makeDirectory()
        let rig = Rig(directory: directory)

        XCTAssertNil(list(rig))
        await rig.fail(.unreachable)
        await rig.fail(.phoneUnreachable)
        await rig.refresh(status: 500)
        await rig.refresh(Data("junk".utf8))
        await observationWindow(0.2)

        XCTAssertNil(list(rig), "never \"nothing waiting\" before a snapshot")
        XCTAssertFalse(hasSummary(directory))
    }

    // MARK: - Refreshing

    func testASuccessfulRefreshShowsTheListAndWritesTheSummary() async throws {
        let directory = try makeDirectory()
        let rig = Rig(directory: directory)

        try await rig.refresh(goldenWatchSnapshot())

        await assertSummary(directory, count: 2, state: .red, asOfMs: asOfMs)
        XCTAssertEqual(list(rig)?.count, 2)
        XCTAssertEqual(rig.model.needsYou(redacted: true, now: now)?.sections.flatMap(\.rows).compactMap(\.label), [])
        let written = try tvBodyObject(Data(contentsOf: summaryURL(directory)))
        XCTAssertEqual(Set(written.keys), ["count", "state", "as_of_ms"], "no names on the face, ever")
    }

    func testEachNewSnapshotReplacesTheSummary() async throws {
        let directory = try makeDirectory()
        let rig = Rig(directory: directory)
        try await rig.refresh(goldenWatchSnapshot())
        await assertSummary(directory, count: 2, state: .red, asOfMs: asOfMs)

        try await rig.refresh(body(asOfMs: asOfMs + 30_000, [F.waiting([])]))

        await assertSummary(directory, count: 0, state: .quiet, asOfMs: asOfMs + 30_000)
    }

    func testASnapshotThePhonePushesUpdatesTheSummaryToo() async throws {
        let directory = try makeDirectory()
        let rig = Rig(directory: directory)
        try await rig.refresh(goldenWatchSnapshot())
        await assertSummary(directory, count: 2, state: .red, asOfMs: asOfMs)

        let pushed = try body(asOfMs: asOfMs + 30_000, [F.waiting([F.item("d", "decision", host: "tokyo")])])
        rig.transport.receivedApplicationContext([WatchRelay.snapshotContextKey: pushed])

        await assertSummary(directory, count: 1, state: .amber, asOfMs: asOfMs + 30_000)
    }

    func testASnapshotWithNoWaitingListWritesAnUnknownCountNeverZero() async throws {
        let directory = try makeDirectory()
        let rig = Rig(directory: directory)

        try await rig.refresh(body(asOfMs: asOfMs, [F.hosts([])]))

        await assertSummary(directory, count: nil, state: .unknown, asOfMs: asOfMs)
        XCTAssertEqual(list(rig)?.state, NeedsYouState.unknown)
        let written = try tvBodyObject(Data(contentsOf: summaryURL(directory)))
        XCTAssertEqual(written["state"] as? String, "unknown")
        XCTAssertNil(written["count"])
    }

    func testWithNoWaitingListAHeldApprovalOrASessionProblemIsStillRed() async throws {
        let cases: [(name: String, frame: [String: Any])] = [
            ("held approval", F.approvalPending("cody-1", count: 1, host: "kobe")),
            ("session problem", F.sessions([F.session("cody-1", problems: 1)])),
        ]
        for c in cases {
            let directory = try makeDirectory()
            let rig = Rig(directory: directory)

            try await rig.refresh(body(asOfMs: asOfMs, [F.hosts([F.host("kobe")]), c.frame]))

            await assertSummary(directory, count: nil, state: .red, asOfMs: asOfMs)
            XCTAssertEqual(list(rig)?.state, .red, c.name)
        }
    }

    func testAHeldApprovalOffThePhonesListWritesARedSummaryNeverQuiet() async throws {
        let directory = try makeDirectory()
        let rig = Rig(directory: directory)

        try await rig.refresh(heldSnapshot())

        await assertSummary(directory, count: 0, state: .red, asOfMs: asOfMs)
        XCTAssertEqual(list(rig)?.state, .red)
        let written = try tvBodyObject(Data(contentsOf: summaryURL(directory)))
        XCTAssertEqual(Set(written.keys), ["count", "state", "as_of_ms"], "no names on the face, ever")
    }

    func testAFailedRefreshAfterAHeldApprovalKeepsItAndWritesNothing() async throws {
        let directory = try makeDirectory()
        let rig = Rig(directory: directory)
        try await rig.refresh(heldSnapshot())
        await assertSummary(directory, count: 0, state: .red, asOfMs: asOfMs)
        await observationWindow(0.2)
        try FileManager.default.removeItem(at: summaryURL(directory))

        await rig.fail(.tooLarge)
        await rig.fail(.unreachable)
        await rig.refresh(status: 500)
        await observationWindow(0.2)

        XCTAssertFalse(hasSummary(directory), "a failed refresh writes nothing")
        XCTAssertEqual(list(rig)?.state, .red, "the last list is kept")
        XCTAssertEqual(list(rig)?.sections.first { $0.id == "kobe" }?.line, "kobe: approval waiting, see iPhone")
    }

    private func heldSnapshot() throws -> Data {
        try body(asOfMs: asOfMs, [F.hosts([F.host("kobe")]),
                                  F.approvalPending("cody-1", count: 2, host: "kobe"),
                                  F.waiting([])])
    }

    func testAFailedRefreshWritesNothingAndKeepsTheList() async throws {
        let directory = try makeDirectory()
        let rig = Rig(directory: directory)
        try await rig.refresh(goldenWatchSnapshot())
        await assertSummary(directory, count: 2, state: .red, asOfMs: asOfMs)
        await observationWindow(0.2)
        try FileManager.default.removeItem(at: summaryURL(directory))

        await rig.fail(.unreachable)
        await rig.refresh(status: 500)
        await rig.fail(.tooLarge)
        await rig.fail(.phoneUnreachable)
        await observationWindow(0.2)

        XCTAssertFalse(hasSummary(directory), "a failed refresh writes nothing")
        XCTAssertEqual(list(rig)?.count, 2, "the last list is kept")
    }

    func testWithoutADirectoryThereIsStillAList() async throws {
        let rig = Rig(directory: nil)

        try await rig.refresh(goldenWatchSnapshot())

        let shown = await waitUntil { self.list(rig)?.count == 2 }
        XCTAssertTrue(shown)
        rig.model.clear()
    }

    // MARK: - Hosts heard of

    private func hostsSnapshot(_ names: [String], asOfMs: Int64) throws -> Data {
        try body(asOfMs: asOfMs, [F.hosts(names.map { F.host($0) }), F.waiting([])])
    }

    private func sendai(_ rig: Rig) -> WatchNeedsYou.Section? { list(rig)?.sections.first { $0.id == "sendai" } }

    func testAHostThatDropsOffIsStillNamedIncludingAfterARelaunch() async throws {
        let directory = try makeDirectory()
        let first = Rig(directory: directory)
        try await first.refresh(hostsSnapshot(["kobe", "sendai"], asOfMs: asOfMs))
        await assertSummary(directory, count: 0, state: .quiet, asOfMs: asOfMs)

        try await first.refresh(hostsSnapshot(["kobe"], asOfMs: asOfMs + 1000))
        let dropped = await waitUntil { self.sendai(first)?.isUnheard == true }
        XCTAssertTrue(dropped)
        await observationWindow(0.2)

        let relaunched = Rig(directory: directory)
        try await relaunched.refresh(hostsSnapshot(["kobe"], asOfMs: asOfMs + 2000))
        let remembered = await waitUntil { self.sendai(relaunched)?.line == "sendai: not heard from" }
        XCTAssertTrue(remembered)
    }

    // MARK: - Removed

    func testClearRemovesTheSummaryAndForgetsTheHostsButNothingElse() async throws {
        let directory = try makeDirectory()
        let other = directory.appendingPathComponent("other.txt")
        try Data("keep".utf8).write(to: other)
        let rig = Rig(directory: directory)
        try await rig.refresh(hostsSnapshot(["kobe", "sendai"], asOfMs: asOfMs))
        await assertSummary(directory, count: 0, state: .quiet, asOfMs: asOfMs)
        await observationWindow(0.2)

        rig.model.clear()
        await observationWindow(0.2)

        XCTAssertFalse(hasSummary(directory))
        XCTAssertTrue(FileManager.default.fileExists(atPath: other.path), "only what the model wrote is removed")

        let relaunched = Rig(directory: directory)
        try await relaunched.refresh(hostsSnapshot(["kobe"], asOfMs: asOfMs + 1000))
        let listed = await waitUntil { self.list(relaunched) != nil }
        XCTAssertTrue(listed)
        XCTAssertNil(sendai(relaunched), "the roster went with the watch")

        try await rig.refresh(hostsSnapshot(["kobe"], asOfMs: asOfMs + 2000))
        await observationWindow(0.2)
        XCTAssertNil(sendai(rig), "nor is it kept in memory")
    }

    func testARevokedWatchShowsNoListAndClearingLeavesNoSummaryBehind() async throws {
        let directory = try makeDirectory()
        let rig = Rig(directory: directory)
        try await rig.refresh(goldenWatchSnapshot())
        await assertSummary(directory, count: 2, state: .red, asOfMs: asOfMs)

        await rig.refresh(status: 401, Data(#"{"error":"revoked"}"#.utf8))
        XCTAssertEqual(rig.transport.status, .removed)
        rig.model.clear()
        await observationWindow(0.2)

        XCTAssertNil(list(rig))
        XCTAssertFalse(hasSummary(directory))
    }
}
