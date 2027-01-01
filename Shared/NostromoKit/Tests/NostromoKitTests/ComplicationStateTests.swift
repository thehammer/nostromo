// NostromoKit — ComplicationStateTests.swift
//
// The Apple Watch complication answers "does anything need me, how badly":
//
//   - A count and red (filled) / amber (outline) / quiet (dashed), never a name.
//   - Marked stale once the data is 30 minutes old; "–" with no data or once it is an hour old. An unknown
//     count is never "0".
//   - The number is the list's number.
//   - The widget is reloaded only when what it would draw has changed, including across a relaunch.
//   - A background refresh can wait for the request that is already on its way.
//
// The iPhone is a scripted fake; the clock and the directory are injected.

import XCTest
@testable import NostromoKit

/// Answers every request with `body`, once `gate` (when there is one) has opened.
private final class ComplicationRelay: WatchRelaying, @unchecked Sendable {
    private let lock = NSLock()
    private var _body = Data()
    private var _status = 200
    private var _sent = 0
    let gate: TvGate?

    init(gate: TvGate? = nil) { self.gate = gate }

    func answer(_ body: Data, status: Int = 200) { lock.withLock { _body = body; _status = status } }
    var sent: Int { lock.withLock { _sent } }
    var isReachable: Bool { true }

    func send(_ request: WatchRelayRequest) async -> Result<WatchRelayResponse, WatchRelayFailure> {
        lock.withLock { _sent += 1 }
        await gate?.wait()
        return lock.withLock { .success(WatchRelayResponse(status: _status, body: _body)) }
    }

    func probeServerKey() async -> Result<String, WatchRelayFailure> { .failure(.unreachable) }
    func queue(_ request: WatchRelayRequest) {}
    func cancelQueued() {}
}

@MainActor
final class ComplicationStateTests: XCTestCase {

    private typealias F = WatchFrames

    private let asOfMs: Int64 = 1_733_400_001_000
    private var asOf: Date { Date(timeIntervalSince1970: Double(asOfMs) / 1000) }

    private func summary(_ count: Int?, _ state: NeedsYouState, at seconds: TimeInterval = 0) -> WidgetSummary {
        WidgetSummary(count: count, state: state, asOfMs: asOfMs + Int64(seconds * 1000))
    }

    /// What is drawn `age` seconds after the data was taken.
    private func made(_ count: Int?, _ state: NeedsYouState, age: TimeInterval = 5) -> ComplicationState {
        ComplicationState.make(summary(count, state), now: asOf.addingTimeInterval(age))
    }

    private func assertUnknown(_ found: ComplicationState, _ message: String = "",
                               file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(found, .unknown, message, file: file, line: line)
        XCTAssertEqual(found.text, "\u{2013}", message, file: file, line: line)
        XCTAssertNil(found.shape, message, file: file, line: line)
        XCTAssertNil(found.phrase, message, file: file, line: line)
        XCTAssertFalse(found.isStale, message, file: file, line: line)
        XCTAssertEqual(found.accessibilityLabel, "Nostromo: not checked recently", message, file: file, line: line)
    }

    // MARK: - What is drawn

    func testWaitingApprovalsDrawACountWithAFilledRedShape() {
        let found = made(2, .red)

        XCTAssertEqual(found, .value(count: 2, state: .red, stale: false))
        XCTAssertEqual(found.text, "2")
        XCTAssertEqual(found.shape, .filled)
        XCTAssertEqual(found.phrase, "Needs you")
    }

    func testOtherWaitingItemsDrawACountWithAnOutlineShape() {
        let found = made(1, .amber)

        XCTAssertEqual(found, .value(count: 1, state: .amber, stale: false))
        XCTAssertEqual(found.text, "1")
        XCTAssertEqual(found.shape, .outline)
        XCTAssertEqual(found.phrase, "Waiting")
    }

    func testARecentlyCheckedQuietDrawsZeroWithADashedShape() {
        let found = made(0, .quiet)

        XCTAssertEqual(found, .value(count: 0, state: .quiet, stale: false))
        XCTAssertEqual(found.text, "0")
        XCTAssertEqual(found.shape, .dashed)
        XCTAssertEqual(found.phrase, "Nothing waiting")
    }

    func testRedAndAmberWithNoNumberToSayNeverDrawZero() {
        let cases: [(state: NeedsYouState, shape: ComplicationShape)] = [(.red, .filled), (.amber, .outline)]
        for c in cases {
            for count in [nil, 0] as [Int?] {
                let found = made(count, c.state)
                XCTAssertEqual(found, .value(count: nil, state: c.state, stale: false), "\(c.state) \(String(describing: count))")
                XCTAssertNil(found.text, "\(c.state) \(String(describing: count))")
                XCTAssertEqual(found.shape, c.shape)
            }
        }
    }

    // MARK: - Unknown

    func testWithNoDataNothingIsClaimed() {
        assertUnknown(ComplicationState.make(nil, now: asOf))
    }

    func testAnUnknownWaitingListIsUnknownHoweverFresh() {
        assertUnknown(made(nil, .unknown, age: 0))
        assertUnknown(made(0, .unknown, age: 0))
        assertUnknown(made(3, .unknown, age: 0))
    }

    func testQuietWithoutACountIsUnknownNeverZero() {
        assertUnknown(made(nil, .quiet, age: 0))
    }

    func testDataAnHourOldIsNotShownAtAll() {
        XCTAssertEqual(ComplicationState.unknownAfter, 3600)
        XCTAssertNotEqual(made(2, .red, age: 3599), .unknown)
        for (count, state) in [(2, NeedsYouState.red), (1, .amber), (0, .quiet)] {
            assertUnknown(made(count, state, age: 3600), "\(state)")
            assertUnknown(made(count, state, age: 86_400), "\(state)")
        }
    }

    // MARK: - Stale

    func testDataIsMarkedStaleFromThirtyMinutesOld() {
        XCTAssertEqual(ComplicationState.staleAfter, 1800)
        XCTAssertFalse(made(2, .red, age: 1799).isStale)
        XCTAssertTrue(made(2, .red, age: 1800).isStale)
        XCTAssertEqual(made(2, .red, age: 1800), .value(count: 2, state: .red, stale: true))
        XCTAssertEqual(made(2, .red, age: 3599), .value(count: 2, state: .red, stale: true))
        XCTAssertEqual(made(0, .quiet, age: 1800), .value(count: 0, state: .quiet, stale: true))
    }

    func testStaleDataKeepsItsNumberAndShape() {
        let found = made(2, .red, age: 2400)

        XCTAssertEqual(found.text, "2")
        XCTAssertEqual(found.shape, .filled)
        XCTAssertEqual(found.phrase, "Needs you")
    }

    func testDataDatedSlightlyAheadOfTheWatchsClockIsCurrent() {
        XCTAssertEqual(made(2, .red, age: -30), .value(count: 2, state: .red, stale: false))
    }

    // MARK: - VoiceOver

    func testTheAccessibilityLabelSaysWhatNeedsYou() {
        let cases: [(count: Int?, state: NeedsYouState, label: String)] = [
            (2, .red, "Nostromo: 2 need you"),
            (1, .red, "Nostromo: 1 needs you"),
            (nil, .red, "Nostromo: needs you"),
            (0, .red, "Nostromo: needs you"),
            (1, .amber, "Nostromo: 1 waiting"),
            (3, .amber, "Nostromo: 3 waiting"),
            (nil, .amber, "Nostromo: waiting"),
            (0, .quiet, "Nostromo: nothing needs you"),
        ]
        for c in cases {
            XCTAssertEqual(made(c.count, c.state).accessibilityLabel, c.label)
            XCTAssertEqual(made(c.count, c.state, age: 1800).accessibilityLabel, c.label + ", may be out of date")
        }
    }

    // MARK: - Smart Stack

    func testRedOutranksAmberOutranksQuietOutranksUnknown() {
        let red = made(1, .red).relevance
        let amber = made(5, .amber).relevance
        let quiet = made(0, .quiet).relevance
        let unknown = ComplicationState.unknown.relevance

        XCTAssertGreaterThan(red, amber)
        XCTAssertGreaterThan(amber, quiet)
        XCTAssertGreaterThan(quiet, unknown)
        XCTAssertEqual(unknown, 0)
    }

    // MARK: - No names

    func testWhatIsDrawnFromHoldsNoText() {
        var leaves: [Any] = []
        func walk(_ value: Any) {
            let children = Mirror(reflecting: value).children
            if children.isEmpty { leaves.append(value) }
            for child in children { walk(child.value) }
        }
        for found in [made(2, .red), made(nil, .amber), made(0, .quiet, age: 700), .unknown] { walk(found) }

        XCTAssertTrue(leaves.contains { $0 is Int }, "the walk reaches the values: \(leaves)")
        XCTAssertTrue(leaves.contains { $0 is Bool }, "the walk reaches the values: \(leaves)")
        for leaf in leaves {
            XCTAssertTrue(type(of: leaf) == Int?.self || leaf is Int || leaf is Bool || leaf is NeedsYouState || leaf is ComplicationState,
                          "\(type(of: leaf)) \(leaf): only a number, a state and a flag")
        }
    }

    // MARK: - Over time

    func testTheFaceChangesThirtyMinutesAndAnHourAfterTheData() {
        XCTAssertEqual(ComplicationState.timelineDates(asOf: asOf),
                       [asOf.addingTimeInterval(1800), asOf.addingTimeInterval(3600)])
    }

    private func assertTimeline(age: TimeInterval, is expected: [(age: TimeInterval, state: ComplicationState)],
                                file: StaticString = #filePath, line: UInt = #line) {
        let found = ComplicationState.timeline(summary(2, .red), now: asOf.addingTimeInterval(age))
        XCTAssertEqual(found.map { $0.date }, expected.map { asOf.addingTimeInterval($0.age) }, file: file, line: line)
        XCTAssertEqual(found.map { $0.state }, expected.map { $0.state }, file: file, line: line)
    }

    func testTheTimelineGoesStaleThenUnknownWithoutTheAppRunning() {
        let fresh = ComplicationState.value(count: 2, state: .red, stale: false)
        let stale = ComplicationState.value(count: 2, state: .red, stale: true)

        assertTimeline(age: 10, is: [(10, fresh), (1800, stale), (3600, .unknown)])
        assertTimeline(age: 1800, is: [(1800, stale), (3600, .unknown)])
        assertTimeline(age: 1900, is: [(1900, stale), (3600, .unknown)])
        assertTimeline(age: 3600, is: [(3600, .unknown)])
        assertTimeline(age: 7200, is: [(7200, .unknown)])
    }

    func testWithNothingToShowTheTimelineIsOneUnknownEntry() {
        let found = ComplicationState.timeline(nil, now: asOf)

        XCTAssertEqual(found.map { $0.date }, [asOf])
        XCTAssertEqual(found.map { $0.state }, [.unknown])
    }

    func testAnUnknownWaitingListNeverTurnsIntoAValueLater() {
        let found = ComplicationState.timeline(summary(nil, .unknown), now: asOf)

        XCTAssertEqual(found.first?.date, asOf)
        XCTAssertTrue(found.allSatisfy { $0.state == .unknown })
    }

    // MARK: - The list's number

    private func makeDirectory() throws -> URL {
        let url = FileManager.default.temporaryDirectory
            .appendingPathComponent("complication-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: url) }
        return url
    }

    private func body(asOfMs: Int64, _ frames: [[String: Any]]) throws -> Data {
        try JSONSerialization.data(withJSONObject: ["v": 1, "as_of_ms": asOfMs, "frames": frames] as [String: Any])
    }

    func testTheFaceSaysTheSameNumberAsTheList() async throws {
        let directory = try makeDirectory()
        let relay = ComplicationRelay()
        let transport = WatchRelayTransport(relay: relay, token: "watch-token")
        let model = WatchListModel(transport: transport, primaryName: "tokyo", directory: directory)

        let cases: [(body: Data, count: Int?, text: String)] = [
            (try goldenWatchSnapshot(), 2, "2"),
            (try body(asOfMs: asOfMs + 1000, [F.waiting([F.item("d", "decision", host: "tokyo")])]), 1, "1"),
            (try body(asOfMs: asOfMs + 2000, [F.waiting([])]), 0, "0"),
            (try body(asOfMs: asOfMs + 3000, [F.hosts([])]), nil, "\u{2013}"),
        ]
        for c in cases {
            relay.answer(c.body)
            await transport.refresh()
            let now = try XCTUnwrap(transport.lastSuccess)
            let list = try XCTUnwrap(model.needsYou(redacted: false, now: now))
            XCTAssertEqual(list.count, c.count)

            let drawn = ComplicationState.make(WidgetSummary.read(from: directory), now: now)
            XCTAssertEqual(drawn.text, c.text)
        }
    }

    // MARK: - The model says when the summary was written

    @MainActor
    private final class Written {
        var summaries: [WidgetSummary?] = []
    }

    func testEachSummaryWrittenIsAnnouncedAndAFailedRefreshIsNot() async throws {
        let directory = try makeDirectory()
        let relay = ComplicationRelay()
        let transport = WatchRelayTransport(relay: relay, token: "watch-token")
        let written = Written()
        let model = WatchListModel(transport: transport, primaryName: "tokyo", directory: directory,
                                   onSummaryWritten: { MainActor.assumeIsolated {
                                       written.summaries.append(WidgetSummary.read(from: directory))
                                   } })
        XCTAssertEqual(written.summaries.count, 0, "nothing is written before a snapshot")

        relay.answer(try goldenWatchSnapshot())
        await transport.refresh()
        await assertEventually("the first write announced") { written.summaries.count == 1 }

        relay.answer(try body(asOfMs: asOfMs + 30_000, [F.waiting([])]))
        await transport.refresh()
        await assertEventually("the second write announced") { written.summaries.count == 2 }
        XCTAssertEqual(written.summaries.map { $0?.count }, [2, 0], "the file is already there when announced")

        relay.answer(Data(), status: 500)
        await transport.refresh()
        await observationWindow(0.2)
        XCTAssertEqual(written.summaries.count, 2, "a failed refresh writes and announces nothing")
        withExtendedLifetime(model) {}
    }

    // MARK: - Reloading the widget

    @MainActor
    private final class Face {
        var now: Date
        var reloads = 0
        init(now: Date) { self.now = now }

        func reloader(_ directory: URL?) -> ComplicationReloader {
            ComplicationReloader(directory: directory, now: { MainActor.assumeIsolated { self.now } },
                                 reload: { MainActor.assumeIsolated { self.reloads += 1 } })
        }
    }

    private func put(_ summary: WidgetSummary, in directory: URL) throws {
        try JSONEncoder().encode(summary)
            .write(to: directory.appendingPathComponent(WidgetSummary.fileName), options: .atomic)
    }

    func testWithNothingThereAndNothingBeforeThereIsNoReload() throws {
        let face = Face(now: asOf)

        face.reloader(try makeDirectory()).update()
        face.reloader(nil).update()

        XCTAssertEqual(face.reloads, 0)
    }

    func testTheFirstSummaryReloadsOnce() throws {
        let directory = try makeDirectory()
        let face = Face(now: asOf)
        let reloader = face.reloader(directory)
        try put(summary(2, .red), in: directory)

        reloader.update()
        reloader.update()

        XCTAssertEqual(face.reloads, 1)
    }

    func testNewerDataThatLooksTheSameDoesNotReload() throws {
        let directory = try makeDirectory()
        let face = Face(now: asOf)
        let reloader = face.reloader(directory)
        try put(summary(2, .red), in: directory)
        reloader.update()

        face.now = asOf.addingTimeInterval(300)
        try put(summary(2, .red, at: 300), in: directory)
        reloader.update()

        XCTAssertEqual(face.reloads, 1)
    }

    func testAChangedCountOrStateReloads() throws {
        let directory = try makeDirectory()
        let face = Face(now: asOf)
        let reloader = face.reloader(directory)

        for (index, next) in [summary(2, .red), summary(3, .red), summary(3, .amber), summary(0, .quiet),
                              summary(nil, .unknown)].enumerated() {
            try put(next, in: directory)
            reloader.update()
            XCTAssertEqual(face.reloads, index + 1, "\(next)")
        }
    }

    func testAgeingAloneDoesNotReloadTheTimelineAlreadyCoversIt() throws {
        let directory = try makeDirectory()
        let face = Face(now: asOf)
        let reloader = face.reloader(directory)
        try put(summary(2, .red), in: directory)
        reloader.update()

        for age in [1900.0, 4000.0] {
            face.now = asOf.addingTimeInterval(age)
            reloader.update()
        }

        XCTAssertEqual(face.reloads, 1)
    }

    /// The face was built from the summary it was last reloaded with, not from the newest one seen since.
    func testNewDataReloadsOnceWhatTheFaceWasBuiltFromHasGoneStale() throws {
        let directory = try makeDirectory()
        let face = Face(now: asOf)
        let reloader = face.reloader(directory)
        try put(summary(2, .red), in: directory)
        reloader.update()
        face.now = asOf.addingTimeInterval(300)
        try put(summary(2, .red, at: 300), in: directory)
        reloader.update()

        face.now = asOf.addingTimeInterval(1900)
        reloader.update()

        XCTAssertEqual(face.reloads, 2, "the face says stale, the data is under thirty minutes old")
    }

    func testARemovedSummaryReloadsOnceIncludingAfterTheModelsOwnCleanUp() throws {
        let directory = try makeDirectory()
        let face = Face(now: asOf)
        let reloader = face.reloader(directory)
        try put(summary(2, .red), in: directory)
        reloader.update()

        WatchListModel.removeFiles(in: directory)
        reloader.update()
        reloader.update()

        XCTAssertEqual(face.reloads, 2, "an unpaired watch must not keep its old number")
    }

    func testWhatWasLastShownIsRememberedAcrossARelaunch() throws {
        let directory = try makeDirectory()
        let face = Face(now: asOf)
        try put(summary(2, .red), in: directory)
        face.reloader(directory).update()

        face.reloader(directory).update()
        XCTAssertEqual(face.reloads, 1, "nothing changed")

        WatchListModel.removeFiles(in: directory)
        face.reloader(directory).update()
        XCTAssertEqual(face.reloads, 2, "removed while the app was away")
    }

    // MARK: - A background refresh

    @MainActor
    private final class Outcome {
        var finished = false
        var status: WatchRelayTransport.Status?
    }

    func testRefreshToCompletionRefreshesWhenNothingIsInFlight() async throws {
        let relay = ComplicationRelay()
        relay.answer(try goldenWatchSnapshot())
        let transport = WatchRelayTransport(relay: relay, token: "watch-token")

        await transport.refreshToCompletion()
        XCTAssertEqual(transport.status, .fresh)
        XCTAssertEqual(relay.sent, 1)

        await transport.refreshToCompletion()
        XCTAssertEqual(relay.sent, 2, "a finished refresh is not waited on again")
    }

    func testRefreshToCompletionWaitsForTheRefreshAlreadyInFlight() async throws {
        let gate = TvGate()
        let relay = ComplicationRelay(gate: gate)
        relay.answer(try goldenWatchSnapshot())
        let transport = WatchRelayTransport(relay: relay, token: "watch-token")
        let first = Task { @MainActor in await transport.refresh() }
        await assertEventually("the first request sent") { relay.sent == 1 }

        let outcomes = [Outcome(), Outcome()]
        let waiters = outcomes.map { outcome in
            Task { @MainActor in
                await transport.refreshToCompletion()
                outcome.status = transport.status
                outcome.finished = true
            }
        }
        await observationWindow(0.2)
        XCTAssertFalse(outcomes.contains { $0.finished }, "returned before the request was answered")

        await gate.open()
        await assertEventually("both waiters returned") { outcomes.allSatisfy { $0.finished } }
        XCTAssertEqual(outcomes.map(\.status), [.fresh, .fresh])
        XCTAssertEqual(relay.sent, 1, "no second request")
        await first.value
        for waiter in waiters { await waiter.value }
    }
}
