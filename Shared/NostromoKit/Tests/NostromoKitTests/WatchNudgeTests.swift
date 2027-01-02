// NostromoKit — WatchNudgeTests.swift
//
// The iPhone wakes the Apple Watch app to refresh. A wake says only "ask again": the watch then reads what
// it may read for itself. What these guard:
//
//   * the message is one key with the value true, and nothing else ever travels with it;
//   * a complication transfer while the system allows one, else an ordinary one, never more than one
//     waiting, and nothing at all without a paired watch that has the app;
//   * no two automatic wakes within 5 minutes; a change inside the gap is sent once at its end, unless the
//     watch has fetched a snapshot since;
//   * the record of wakes holds times, the method and a number, never what was waiting.
//
// The link is a fake; the clock and the sleep are injected; every test has its own defaults suite.

import XCTest
@testable import NostromoKit

private let t0 = Date(timeIntervalSince1970: 1_800_000_000)

@MainActor
private final class FakeWakeLink: WatchWakeLink {
    var isWatchPaired = true
    var isWatchAppInstalled = true
    var isComplicationEnabled = true
    var remainingComplicationTransfers = 50

    private(set) var messages: [[String: Any]] = []
    private(set) var methods: [WatchWakeMethod] = []
    private(set) var cancels = 0
    private(set) var undelivered = 0
    private(set) var mostUndelivered = 0

    var sends: Int { methods.count }

    func cancelUndeliveredWakes() {
        cancels += 1
        undelivered = 0
    }

    func sendWake(_ message: [String: Any], by method: WatchWakeMethod) {
        messages.append(message)
        methods.append(method)
        if method == .complication { remainingComplicationTransfers -= 1 }
        undelivered += 1
        mostUndelivered = max(mostUndelivered, undelivered)
    }
}

private final class WakeTime {
    var now = t0
}

/// Time that moves only when the test says so: a sleep ends when `advance` passes its end.
@MainActor
private final class WakeClock {
    let time = WakeTime()
    var now: Date { time.now }

    private var sleepers: [Int: (due: Date, continuation: CheckedContinuation<Void, Error>)] = [:]
    private var lastId = 0

    func sleep(_ seconds: TimeInterval) async throws {
        try Task.checkCancellation()
        lastId += 1
        let id = lastId
        let due = time.now.addingTimeInterval(seconds)
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
                if Task.isCancelled {
                    continuation.resume(throwing: CancellationError())
                } else {
                    sleepers[id] = (due: due, continuation: continuation)
                }
            }
        } onCancel: {
            Task { @MainActor in self.cancel(id) }
        }
    }

    private func cancel(_ id: Int) {
        sleepers.removeValue(forKey: id)?.continuation.resume(throwing: CancellationError())
    }

    /// Lets whatever was just started run as far as its next sleep.
    func settle() async {
        for _ in 0..<5 { await Task.yield() }
        try? await Task.sleep(nanoseconds: 5_000_000)
        for _ in 0..<5 { await Task.yield() }
    }

    func advance(_ seconds: TimeInterval, file: StaticString = #filePath, line: UInt = #line) async {
        await settle()
        let target = time.now.addingTimeInterval(seconds)
        var woken = 0
        while let next = sleepers.filter({ $0.value.due <= target }).min(by: { $0.value.due < $1.value.due }) {
            woken += 1
            guard woken <= 1000 else {
                return XCTFail("something sleeps again and again without time passing", file: file, line: line)
            }
            sleepers.removeValue(forKey: next.key)
            time.now = max(time.now, next.value.due)
            next.value.continuation.resume()
            await settle()
        }
        time.now = target
        await settle()
    }
}

@MainActor
private final class WakeDone {
    var done = false
}

private func makeSuite(_ test: XCTestCase) -> (name: String, defaults: UserDefaults) {
    let name = "watch-wake-tests-\(UUID().uuidString)"
    test.addTeardownBlock { UserDefaults.standard.removePersistentDomain(forName: name) }
    return (name, UserDefaults(suiteName: name)!)
}

// MARK: - The message

final class WatchWakeMessageTests: XCTestCase {

    func testTheWakeMessageIsExactlyOneKeyWithTheValueTrue() {
        let message = WatchNudge.message()

        XCTAssertEqual(WatchNudge.key, "refresh")
        XCTAssertEqual(Array(message.keys), ["refresh"], "nothing else may travel with a wake")
        XCTAssertEqual(message["refresh"] as? Bool, true)
    }

    func testOnlyAWakeIsReadAsAWake() {
        XCTAssertTrue(WatchNudge.isWake(WatchNudge.message()))

        XCTAssertFalse(WatchNudge.isWake([:]))
        XCTAssertFalse(WatchNudge.isWake(["refresh": false]))
        XCTAssertFalse(WatchNudge.isWake(WatchLinkMessage.pair(code: "483920", expiresAtMs: 1)))
        XCTAssertFalse(WatchNudge.isWake(WatchLinkMessage.probeRequest()))
        XCTAssertFalse(WatchNudge.isWake([WatchRelay.snapshotContextKey: Data()]))
    }

    func testAWakeIsNeverReadAsAPairingCodeOrARequestToForward() {
        XCTAssertNil(WatchLinkMessage.pairPayload(from: WatchNudge.message()))
        XCTAssertFalse(WatchLinkMessage.isProbeRequest(WatchNudge.message()))
        XCTAssertFalse(WatchRelay.isSnapshot(WatchNudge.message()))
    }
}

// MARK: - When and how the watch is woken

@MainActor
final class WatchNudgerTests: XCTestCase {

    private struct Rig {
        let link: FakeWakeLink
        let clock: WakeClock
        let suite: String
        let defaults: UserDefaults
        let nudger: WatchNudger
    }

    private func makeNudger(_ link: FakeWakeLink, _ clock: WakeClock, _ defaults: UserDefaults) -> WatchNudger {
        let time = clock.time
        return WatchNudger(link: link, record: WatchWakeRecord(defaults: defaults), now: { time.now },
                           sleep: { seconds in try await clock.sleep(seconds) })
    }

    private func makeRig(_ configure: @MainActor (FakeWakeLink) -> Void = { _ in }) -> Rig {
        let link = FakeWakeLink()
        configure(link)
        let clock = WakeClock()
        let (suite, defaults) = makeSuite(self)
        return Rig(link: link, clock: clock, suite: suite, defaults: defaults,
                   nudger: makeNudger(link, clock, defaults))
    }

    private func change(_ rig: Rig) async {
        rig.nudger.changed()
        await rig.clock.settle()
    }

    private func startTest(_ rig: Rig) -> WakeDone {
        let flag = WakeDone()
        let nudger = rig.nudger
        Task { @MainActor in
            await nudger.test()
            flag.done = true
        }
        return flag
    }

    // MARK: How

    func testAChangeWakesTheWatchAtOnceWithTheWakeMessageAndNothingElse() async {
        let rig = makeRig()

        await change(rig)

        XCTAssertEqual(rig.link.sends, 1)
        XCTAssertEqual(rig.link.messages.first?.count, 1)
        XCTAssertEqual(rig.link.messages.first?["refresh"] as? Bool, true)
        XCTAssertEqual(rig.nudger.entries.map(\.sentAt), [t0])
    }

    func testAWakeUsesAComplicationTransferOnlyWhenTheComplicationIsEnabledAndTransfersRemain() async {
        let cases: [(enabled: Bool, remaining: Int, method: WatchWakeMethod)] = [
            (true, 3, .complication),
            (true, 1, .complication),
            (true, 0, .userInfo),
            (false, 3, .userInfo),
            (false, 0, .userInfo),
        ]
        for c in cases {
            let rig = makeRig {
                $0.isComplicationEnabled = c.enabled
                $0.remainingComplicationTransfers = c.remaining
            }

            await change(rig)

            XCTAssertEqual(rig.link.methods, [c.method], "complication \(c.enabled), \(c.remaining) left")
            XCTAssertEqual(rig.nudger.entries.map(\.method), [c.method])
        }
    }

    func testTheRecordKeepsTheTransfersLeftAfterSending() async {
        let rig = makeRig { $0.remainingComplicationTransfers = 3 }

        await change(rig)

        XCTAssertEqual(rig.nudger.entries.map(\.transfersLeft), [2])
    }

    func testNothingIsDoneWithoutAPairedWatchThatHasTheApp() async {
        for (paired, installed) in [(false, true), (true, false), (false, false)] {
            let rig = makeRig {
                $0.isWatchPaired = paired
                $0.isWatchAppInstalled = installed
            }

            await change(rig)
            await rig.clock.advance(600)

            XCTAssertEqual(rig.link.sends, 0, "paired \(paired), installed \(installed)")
            XCTAssertEqual(rig.link.cancels, 0)
            XCTAssertTrue(rig.nudger.entries.isEmpty)

            // A wake that never went does not start a gap.
            rig.link.isWatchPaired = true
            rig.link.isWatchAppInstalled = true
            await change(rig)
            XCTAssertEqual(rig.link.sends, 1)
        }
    }

    func testAChangeSeenBeforeTheLinkActivatedIsSentWhenItDoes() async {
        let rig = makeRig { $0.isWatchPaired = false }   // as an inactive session reads
        await change(rig)

        rig.link.isWatchPaired = true
        rig.nudger.linkActivated()
        rig.nudger.linkActivated()

        XCTAssertEqual(rig.link.sends, 1)
    }

    func testNoMoreThanOneWakeIsEverUndelivered() async {
        let rig = makeRig()

        for _ in 0..<3 {
            await change(rig)
            await rig.clock.advance(300)
        }

        XCTAssertEqual(rig.link.sends, 3)
        XCTAssertEqual(rig.link.mostUndelivered, 1, "the waiting one is withdrawn before the next is sent")
    }

    // MARK: Pacing

    func testChangesInsideTheGapAreSentOnceAtItsEnd() async {
        let rig = makeRig()
        await change(rig)

        await rig.clock.advance(60)
        await change(rig)
        await rig.clock.advance(60)
        await change(rig)
        await change(rig)
        await rig.clock.advance(179)
        XCTAssertEqual(rig.link.sends, 1, "4 minutes 59 seconds: still inside the gap")

        await rig.clock.advance(1)
        XCTAssertEqual(rig.link.sends, 2)

        await rig.clock.advance(900)
        XCTAssertEqual(rig.link.sends, 2, "three changes, one wake")
        XCTAssertEqual(rig.nudger.entries.map(\.sentAt), [t0, t0.addingTimeInterval(300)])
    }

    func testAChangeAfterTheGapIsSentAtOnce() async {
        let rig = makeRig()
        await change(rig)

        await rig.clock.advance(300)
        await change(rig)

        XCTAssertEqual(rig.link.sends, 2)
    }

    func testAListThatNeverStopsChangingWakesTheWatchEveryFiveMinutesAtMost() async {
        let rig = makeRig()

        for _ in 0..<40 {
            await change(rig)
            await rig.clock.advance(30)
        }

        XCTAssertEqual(rig.nudger.entries.map { $0.sentAt.timeIntervalSince(t0) }, [0, 300, 600, 900, 1200])
    }

    func testAPendingChangeIsDroppedOnceTheWatchHasFetchedASnapshotSinceIt() async {
        let rig = makeRig()
        await change(rig)
        await rig.clock.advance(60)
        await change(rig)
        await rig.clock.advance(30)

        let asked = rig.nudger.snapshotRequested()
        rig.nudger.snapshotDelivered(askedAt: asked)
        await rig.clock.advance(900)

        XCTAssertEqual(asked, t0.addingTimeInterval(90))
        XCTAssertEqual(rig.link.sends, 1, "the watch already has what changed")
    }

    func testAChangeMadeAtTheMomentTheWatchAskedIsInItsSnapshot() async {
        let rig = makeRig()
        await change(rig)
        await rig.clock.advance(60)
        await change(rig)

        let asked = rig.nudger.snapshotRequested()
        rig.nudger.snapshotDelivered(askedAt: asked)
        await rig.clock.advance(900)

        XCTAssertEqual(rig.link.sends, 1)
    }

    func testAChangeMadeAfterTheWatchAskedIsStillSent() async {
        let rig = makeRig()
        await change(rig)
        await rig.clock.advance(60)
        await change(rig)
        await rig.clock.advance(30)
        let asked = rig.nudger.snapshotRequested()
        await rig.clock.advance(5)
        await change(rig)   // while the snapshot is on its way

        rig.nudger.snapshotDelivered(askedAt: asked)
        await rig.clock.advance(300)

        XCTAssertEqual(rig.link.sends, 2)
    }

    func testARequestThatBroughtNoSnapshotDropsNothing() async {
        let rig = makeRig()
        await change(rig)
        await rig.clock.advance(60)
        await change(rig)

        _ = rig.nudger.snapshotRequested()   // never answered with a snapshot
        await rig.clock.advance(240)

        XCTAssertEqual(rig.link.sends, 2)
    }

    func testTheGapStillCountsAfterTheAppRelaunches() async {
        let rig = makeRig()
        await change(rig)
        await rig.clock.advance(60)

        let relaunched = makeNudger(rig.link, rig.clock, rig.defaults)
        XCTAssertEqual(relaunched.entries.map(\.sentAt), [t0], "the record is read at launch")
        relaunched.changed()
        await rig.clock.advance(239)
        XCTAssertEqual(rig.link.sends, 1)

        await rig.clock.advance(1)
        XCTAssertEqual(rig.link.sends, 2)
    }

    // MARK: How long the watch took

    func testTheWatchsRequestRecordsHowLongItTookToAsk() async {
        let rig = makeRig()
        await change(rig)
        await rig.clock.advance(12)

        let asked = rig.nudger.snapshotRequested()

        XCTAssertEqual(asked, t0.addingTimeInterval(12))
        XCTAssertEqual(rig.nudger.entries.map(\.requestDelay), [12])
        XCTAssertEqual(rig.nudger.entries.first?.outcome(now: rig.clock.now),
                       WatchWakeEntry.Outcome.requested(seconds: 12))
        XCTAssertEqual(WatchWakeRecord(defaults: rig.defaults).entries, rig.nudger.entries, "and it is kept")
    }

    // MARK: Test in 20 seconds

    func testTheTestWakeIsSentAfterTwentySecondsAndNotBefore() async {
        let rig = makeRig()
        XCTAssertFalse(rig.nudger.testPending)

        let test = startTest(rig)
        await rig.clock.advance(19)
        XCTAssertTrue(rig.nudger.testPending)
        XCTAssertEqual(rig.link.sends, 0)

        await rig.clock.advance(1)
        await assertEventually("the test ends") { test.done }

        XCTAssertFalse(rig.nudger.testPending)
        XCTAssertEqual(rig.link.sends, 1)
        XCTAssertEqual(rig.link.messages.first?.count, 1)
        XCTAssertEqual(rig.nudger.entries.map(\.sentAt), [t0.addingTimeInterval(20)])
    }

    func testTheTestWakeIgnoresTheGap() async {
        let rig = makeRig()
        await change(rig)

        let test = startTest(rig)
        await rig.clock.advance(20)
        await assertEventually("the test ends") { test.done }

        XCTAssertEqual(rig.link.sends, 2)
        XCTAssertEqual(rig.link.mostUndelivered, 1)
    }

    func testASecondTestWhileOneIsPendingDoesNothing() async {
        let rig = makeRig()

        let first = startTest(rig)
        let second = startTest(rig)
        await assertEventually("the second returns at once") { second.done }
        XCTAssertFalse(first.done)
        XCTAssertTrue(rig.nudger.testPending)

        await rig.clock.advance(20)
        await assertEventually("the first ends") { first.done }
        await rig.clock.advance(60)

        XCTAssertEqual(rig.link.sends, 1)
    }

    func testATestWakeCountsTowardsTheGap() async {
        let rig = makeRig()
        let test = startTest(rig)
        await rig.clock.advance(20)
        await assertEventually("the test ends") { test.done }
        await rig.clock.advance(10)

        await change(rig)
        await rig.clock.advance(289)
        XCTAssertEqual(rig.link.sends, 1)

        await rig.clock.advance(1)
        XCTAssertEqual(rig.link.sends, 2)
    }

    func testATestWakeWithNoWatchSendsNothing() async {
        let rig = makeRig { $0.isWatchPaired = false }

        let test = startTest(rig)
        await rig.clock.advance(20)
        await assertEventually("the test ends") { test.done }

        XCTAssertEqual(rig.link.sends, 0)
        XCTAssertFalse(rig.nudger.testPending)
        XCTAssertTrue(rig.nudger.entries.isEmpty)
    }

    // MARK: Unpair

    func testUnpairingClearsTheRecordAndForgetsTheGap() async {
        let rig = makeRig()
        await change(rig)
        await rig.clock.advance(10)

        rig.nudger.reset()

        XCTAssertTrue(rig.nudger.entries.isEmpty)
        XCTAssertTrue(WatchWakeRecord(defaults: rig.defaults).entries.isEmpty)
        await change(rig)
        XCTAssertEqual(rig.link.sends, 2, "a new pairing is not held back by the old one's last wake")
    }

    func testUnpairingDropsAPendingChangeAndAPendingTest() async {
        let rig = makeRig()
        await change(rig)
        await rig.clock.advance(60)
        await change(rig)
        let test = startTest(rig)
        await rig.clock.settle()

        rig.nudger.reset()

        XCTAssertFalse(rig.nudger.testPending)
        await rig.clock.advance(900)
        await assertEventually("the test ends") { test.done }
        XCTAssertEqual(rig.link.sends, 1, "only the wake sent before unpairing")
        XCTAssertTrue(rig.nudger.entries.isEmpty)
    }

    // MARK: What is kept

    func testTheDefaultsHoldTheWakeRecordAndNothingElse() async {
        let rig = makeRig()
        await change(rig)
        await rig.clock.advance(60)
        await change(rig)                       // pending
        _ = rig.nudger.snapshotRequested()
        let test = startTest(rig)
        await rig.clock.advance(20)
        await assertEventually("the test ends") { test.done }

        let kept = UserDefaults.standard.persistentDomain(forName: rig.suite) ?? [:]
        XCTAssertEqual(Array(kept.keys), [WatchWakeRecord.defaultsKey])
    }
}

// MARK: - The record

final class WatchWakeRecordTests: XCTestCase {

    private func entry(_ offset: TimeInterval, method: WatchWakeMethod = .complication,
                       transfersLeft: Int = 40) -> WatchWakeEntry {
        WatchWakeEntry(sentAt: t0.addingTimeInterval(offset), method: method, transfersLeft: transfersLeft)
    }

    private func at(_ offset: TimeInterval) -> Date { t0.addingTimeInterval(offset) }

    func testTheRecordKeepsOnlyTheNewestTwentyOldestFirst() {
        let (_, defaults) = makeSuite(self)
        let record = WatchWakeRecord(defaults: defaults)
        XCTAssertEqual(WatchWakeRecord.limit, 20)
        XCTAssertTrue(record.entries.isEmpty)

        for i in 0..<25 { record.add(entry(Double(i) * 300)) }

        let expected = (5..<25).map { at(Double($0) * 300) }
        XCTAssertEqual(record.entries.map(\.sentAt), expected)
        XCTAssertEqual(WatchWakeRecord(defaults: defaults).entries.map(\.sentAt), expected)
    }

    func testTheDelayGoesOnTheNewestWakeOnlyAndOnlyForTheFirstRequest() {
        let (_, defaults) = makeSuite(self)
        let record = WatchWakeRecord(defaults: defaults)
        record.add(entry(0))
        record.add(entry(400))

        record.noteRequest(at: at(410))
        record.noteRequest(at: at(500))

        XCTAssertEqual(record.entries.map(\.requestDelay), [nil, 10])
    }

    func testARequestIsCountedOnlyInTheFifteenMinutesFromSending() {
        XCTAssertEqual(WatchWakeRecord.requestWindow, 900)
        let cases: [(offset: TimeInterval, delay: TimeInterval?)] = [
            (-1, nil), (0, 0), (900, 900), (901, nil),
        ]
        for c in cases {
            let (_, defaults) = makeSuite(self)
            let record = WatchWakeRecord(defaults: defaults)
            record.add(entry(0))

            record.noteRequest(at: at(c.offset))

            XCTAssertEqual(record.entries.map(\.requestDelay), [c.delay], "asked \(c.offset) s after sending")
        }
    }

    func testARequestWithNoWakeRecordedIsIgnored() {
        let (_, defaults) = makeSuite(self)
        let record = WatchWakeRecord(defaults: defaults)

        record.noteRequest(at: t0)

        XCTAssertTrue(record.entries.isEmpty)
    }

    func testAWakeReadsAsWaitingThenAsNoRequestAfterFifteenMinutes() {
        let wake = entry(0)

        XCTAssertEqual(wake.outcome(now: at(0)), .waiting)
        XCTAssertEqual(wake.outcome(now: at(899)), .waiting)
        XCTAssertEqual(wake.outcome(now: at(901)), .noRequest)
        XCTAssertEqual(wake.outcome(now: at(86_400)), .noRequest)
    }

    func testAWakeTheWatchAnsweredKeepsSayingHowLongItTook() {
        var wake = entry(0)
        wake.requestDelay = 12

        XCTAssertEqual(wake.outcome(now: at(12)), .requested(seconds: 12))
        XCTAssertEqual(wake.outcome(now: at(86_400)), .requested(seconds: 12))
    }

    func testTheStoredRecordHoldsOnlyTheSentTimeTheMethodTheTransfersLeftAndTheDelay() throws {
        let (_, defaults) = makeSuite(self)
        let record = WatchWakeRecord(defaults: defaults)
        record.add(entry(0))
        record.noteRequest(at: at(12))

        XCTAssertEqual(WatchWakeRecord.defaultsKey, "watchWakeRecord")
        var stored: Any = try XCTUnwrap(defaults.object(forKey: WatchWakeRecord.defaultsKey))
        if let data = stored as? Data {
            if let json = try? JSONSerialization.jsonObject(with: data) {
                stored = json
            } else {
                stored = try PropertyListSerialization.propertyList(from: data, options: [], format: nil)
            }
        }
        let wakes = try XCTUnwrap(stored as? [[String: Any]], "the record is a list of wakes")
        XCTAssertEqual(wakes.count, 1)
        let fields = try XCTUnwrap(wakes.first)
        XCTAssertEqual(fields.count, 4, "a field was added to the record: \(fields.keys.sorted())")
        XCTAssertEqual(fields.values.compactMap { $0 as? String }, ["complication"], "the only word is the method")
        XCTAssertTrue(fields.values.allSatisfy { $0 is String || $0 is NSNumber || $0 is Date })
    }

    func testClearingTheRecordForgetsItForGood() {
        let (_, defaults) = makeSuite(self)
        let record = WatchWakeRecord(defaults: defaults)
        record.add(entry(0))

        record.clear()

        XCTAssertTrue(record.entries.isEmpty)
        XCTAssertTrue(WatchWakeRecord(defaults: defaults).entries.isEmpty)
    }
}
