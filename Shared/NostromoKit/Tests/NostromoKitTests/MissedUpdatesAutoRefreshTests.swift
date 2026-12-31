// NostromoKit — MissedUpdatesAutoRefreshTests.swift
//
// When the daemon says (`gap`) that a list may have missed updates, the app refreshes itself. It asks
// the operator to tap (the notice) only when that did not work. Every timer and the time of day come
// from a manual clock, so nothing here depends on the wall clock.

import XCTest
import Combine
import SwiftUI
@testable import NostromoKit

// MARK: - Manual clock

private final class RefreshClock {
    private struct Entry { let id: Int; var due: Date; let every: TimeInterval?; let fire: () -> Void }
    private(set) var now = Date(timeIntervalSince1970: 1_800_000_000)
    private var timers: [Entry] = []
    private var nextId = 0

    func schedule(_ after: TimeInterval, _ repeating: Bool, _ fire: @escaping () -> Void) -> () -> Void {
        nextId += 1
        let id = nextId
        timers.append(Entry(id: id, due: now.addingTimeInterval(after), every: repeating ? after : nil, fire: fire))
        return { [weak self] in self?.timers.removeAll { $0.id == id } }
    }

    /// Moves time on, firing due timers in order, including ones scheduled while firing.
    @MainActor
    func advance(by interval: TimeInterval) async {
        await actPump()
        let target = now.addingTimeInterval(interval)
        while let timer = timers.filter({ $0.due <= target }).min(by: { ($0.due, $0.id) < ($1.due, $1.id) }) {
            now = max(now, timer.due)
            if let every = timer.every, every > 0, let i = timers.firstIndex(where: { $0.id == timer.id }) {
                timers[i].due = timer.due.addingTimeInterval(every)
            } else {
                timers.removeAll { $0.id == timer.id }
            }
            timer.fire()
            await actPump()
        }
        now = target
        await actPump()
    }
}

// MARK: - Fake transport

@MainActor
private final class RefreshFakeTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(false)
    let frames = PassthroughSubject<HostedServerMsg, Never>()
    private(set) var refreshes = 0

    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }

    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> {
        connectedSubject.map { $0 ? .connected : .connecting }.eraseToAnyPublisher()
    }

    func start() {}
    func stop() {}
    func refreshNow() { refreshes += 1 }
    func resetResume() {}
    private(set) var sent: [[String: Any]] = []
    func send(_ msg: some Encodable) {
        guard let data = try? JSONEncoder().encode(msg),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return }
        sent.append(object)
    }
}

// MARK: - Tests

@MainActor
final class MissedUpdatesAutoRefreshTests: XCTestCase {

    private var clock: RefreshClock!
    private var transport: RefreshFakeTransport!
    private var authenticator: FakeAuthenticator!
    private var store: DaemonStore!

    /// A store on a live connection (welcomed), in the foreground unless `active` is false.
    private func start(active: Bool = true) async {
        let clock = RefreshClock()
        self.clock = clock
        transport = RefreshFakeTransport()
        authenticator = FakeAuthenticator()
        authenticator.mode = .suspend
        store = DaemonStore(client: transport, actKeyStore: SoftwareActKeyStore(), actAuthenticator: authenticator,
                            now: { clock.now },
                            autoRefreshSchedule: { clock.schedule($0, $1, $2) })
        await actPump()
        await connect()
        if active { await phase(.active) }
    }

    private func phase(_ phase: ScenePhase) async {
        store.scenePhaseChanged(to: phase)
        await actPump()
    }

    private func deliver(_ json: String) async {
        transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await actPump()
    }

    private func link(_ up: Bool) async {
        transport.connectedSubject.send(up)
        await actPump()
    }

    private func connect() async {
        await link(true)
        await deliver(#"{"type":"welcome","protocol_version":1,"daemon_pid":1}"#)
    }

    private func reconnect() async {
        await link(false)
        await connect()
    }

    private func gap(_ topic: String, to: Int = 8, reason: String = "client_slow") async {
        await deliver(#"{"type":"gap","topic":"\#(topic)","from":3,"to":\#(to),"reason":"\#(reason)"}"#)
    }

    private func perriSnapshot() async {
        await deliver(#"{"type":"perri_state","tag":"perri","queue":[]}"#)
    }

    private func jobsSnapshot(seq: Int? = nil) async {
        let seqKey = seq.map { #","seq":\#($0)"# } ?? ""
        await deliver(#"{"type":"mother_jobs"\#(seqKey),"jobs":[]}"#)
    }

    private func assertRefreshes(_ count: Int, _ message: String = "",
                                 file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(transport.refreshes, count, message, file: file, line: line)
    }

    private func assertNoNotice(_ message: String = "", file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(store.missedUpdatesNotice, [], message, file: file, line: line)
    }

    // MARK: - The automatic refresh

    func testAMarkedListRefreshesItselfOnceAboutTwoSecondsLater() async {
        await start()
        await gap("mother_jobs")
        await clock.advance(by: 1.5)
        assertRefreshes(0, "not before the delay")
        await clock.advance(by: 1)
        assertRefreshes(1)
    }

    func testNoNoticeIsShownWhileTheAutomaticRefreshIsPendingOrInFlight() async {
        await start()
        await gap("perri")
        XCTAssertEqual(store.missedUpdates, ["perri"])
        assertNoNotice("just marked")
        await clock.advance(by: 1.5)
        assertNoNotice("pending")
        await clock.advance(by: 1)
        assertRefreshes(1)
        assertNoNotice("just asked")
        await clock.advance(by: 5)
        assertNoNotice("in flight")
    }

    func testASnapshotThatClearsTheMarkBeforeTheDelayMeansNoRefresh() async {
        await start()
        await gap("mother_jobs")
        await clock.advance(by: 1)
        await jobsSnapshot(seq: 9)
        await clock.advance(by: 30)
        assertRefreshes(0)
        assertNoNotice()
    }

    func testAMarkMadeInTheBackgroundRefreshesShortlyAfterTheAppBecomesActive() async {
        await start(active: false)
        await gap("mother_jobs")
        await clock.advance(by: 30)
        assertRefreshes(0, "not in the foreground yet")
        await phase(.background)
        await clock.advance(by: 30)
        assertRefreshes(0)
        await phase(.active)
        await clock.advance(by: 1.5)
        assertRefreshes(0)
        await clock.advance(by: 1.5)
        assertRefreshes(1)
    }

    func testTheSnapshotsOfTheNewConnectionClearTheMarksAfterARefresh() async {
        await start()
        await gap("perri")
        await gap("mother_jobs")
        await clock.advance(by: 2.5)
        assertRefreshes(1)
        await reconnect()
        await perriSnapshot()
        await jobsSnapshot()
        XCTAssertEqual(store.missedUpdates, [])
        await clock.advance(by: 30)
        assertRefreshes(1)
        assertNoNotice()
    }

    func testARefreshThatClearsNothingWithinTenSecondsShowsTheNoticeAndIsNotRepeated() async {
        await start()
        await gap("mother_jobs")
        await clock.advance(by: 2)
        assertRefreshes(1)
        await clock.advance(by: 9)
        assertNoNotice("still within the ten seconds")
        await clock.advance(by: 1.5)
        XCTAssertEqual(store.missedUpdatesNotice, ["mother_jobs"])
        await clock.advance(by: 600)
        assertRefreshes(1, "never a second refresh without a new gap")
        XCTAssertEqual(store.missedUpdatesNotice, ["mother_jobs"])
    }

    func testATopicMarkedAgainSoonAfterARefreshShowsTheNoticeInsteadOfRefreshing() async {
        await start()
        await gap("perri")
        await clock.advance(by: 2.5)
        await reconnect()
        await perriSnapshot()
        await clock.advance(by: 30)
        await gap("perri", to: 20)
        await clock.advance(by: 3)
        XCTAssertEqual(store.missedUpdatesNotice, ["perri"])
        await clock.advance(by: 15)
        assertRefreshes(1)
    }

    func testATopicMarkedAgainWhileItsRefreshIsInFlightShowsTheNoticeAndIsNotRefreshedAgain() async {
        await start()
        await gap("perri")
        await clock.advance(by: 2.5)
        assertRefreshes(1)
        await gap("perri", to: 20)
        await clock.advance(by: 1)
        XCTAssertEqual(store.missedUpdatesNotice, ["perri"])
        await clock.advance(by: 30)
        assertRefreshes(1)
    }

    func testAGapMoreThanAMinuteAfterARefreshIsRefreshedAgain() async {
        await start()
        await gap("perri")
        await clock.advance(by: 2.5)
        await reconnect()
        await perriSnapshot()
        await clock.advance(by: 61)
        await gap("perri", to: 20)
        assertNoNotice()
        await clock.advance(by: 2.5)
        assertRefreshes(2)
    }

    // MARK: - Holding it

    func testTheRefreshAndItsNoticeWaitUntilEveryHoldIsReleased() async {
        await start()
        store.holdAutoRefresh("sheet", true)
        store.holdAutoRefresh("viewer", true)
        await gap("mother_jobs")
        await clock.advance(by: 120)
        assertRefreshes(0)
        assertNoNotice("held")
        store.holdAutoRefresh("sheet", false)
        await clock.advance(by: 30)
        assertRefreshes(0, "one hold remains")
        assertNoNotice()
        store.holdAutoRefresh("viewer", false)
        await clock.advance(by: 5)
        assertRefreshes(1)
    }

    func testTheRefreshWaitsWhileDisconnected() async {
        await start()
        await gap("mother_jobs")
        await link(false)
        await clock.advance(by: 120)
        assertRefreshes(0)
        assertNoNotice()
        await connect()
        await clock.advance(by: 5)
        assertRefreshes(1)
    }

    func testTheRefreshWaitsWhileAFaceIDUnlockIsInProgress() async {
        await start()
        store.actSession.perform { _ in }
        await actEventually("the Face ID prompt is up") { authenticator.pendingCount == 1 }
        await gap("mother_jobs")
        await clock.advance(by: 120)
        assertRefreshes(0)
        assertNoNotice()
        authenticator.resumePending(with: nil)
        await actEventually("the prompt is gone") { store.actSession.state == .locked }
        await clock.advance(by: 5)
        assertRefreshes(1)
    }

    func testAWaitingApprovalCardInTheOpenChatHoldsTheRefreshUntilTheChatIsClosed() async throws {
        await start()
        let chat = store.hostedChatStore(host: "kobe", tag: "cody-1")
        chat.open()
        await deliver(#"{"type":"session_approval_stall","tag":"cody-1","host":"kobe","stall_id":"stall-1","tool":"Bash","target":"ls","state":"waiting"}"#)
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["stall_id"] = "stall-1"
        transport.frames.send(ServerMsg.decodeHosted(from: try ApprovalCardFixtures.frameData(card)))
        await actPump()
        XCTAssertEqual(chat.waitingApprovalCards.count, 1, "the card must be on screen for this test to mean anything")

        await gap("perri")
        await clock.advance(by: 120)
        assertRefreshes(0)
        assertNoNotice()

        chat.close()
        await actPump()
        await clock.advance(by: 5)
        assertRefreshes(1)
    }

    func testATurnOffOfPerrisAutoModeOnItsWayHoldsTheRefreshUntilItIsAnswered() async throws {
        await start()
        transport.frames.send(try PerriAutoFixtures.hosted(try PerriAutoFixtures.frame("personal_on")))
        await actPump()
        store.perriAutoStore.turnOff(host: PerriAutoFixtures.host)
        let off = try XCTUnwrap(transport.sent.last { $0["type"] as? String == "device_perri_auto_off" })
        let actionId = try XCTUnwrap(off["action_id"] as? String)

        await gap("mother_jobs")
        await clock.advance(by: 120)
        assertRefreshes(0)
        assertNoNotice()

        transport.frames.send(try PerriAutoFixtures.result("off", answering: actionId))
        await actPump()
        await clock.advance(by: 5)
        assertRefreshes(1)
    }

    // MARK: - Cancelling it

    func testAManualRefreshCancelsThePendingAutomaticOne() async {
        await start()
        await gap("mother_jobs")
        await clock.advance(by: 1)
        store.refreshMissedUpdates()
        await clock.advance(by: 120)
        assertRefreshes(1)
        assertNoNotice()
    }

    func testWipeAllCancelsThePendingAutomaticRefresh() async {
        await start()
        await gap("mother_jobs")
        await clock.advance(by: 1)
        store.wipeAll()
        await clock.advance(by: 120)
        assertRefreshes(0)
        assertNoNotice()
    }

    // MARK: - Topics without a list notice

    func testAReplayWindowGapOnATopicWithoutAListNoticeStartsNoRefresh() async {
        await start()
        await gap("activity", reason: "replay_window_exceeded")
        await gap("focuses", reason: "replay_window_exceeded")
        await clock.advance(by: 120)
        assertRefreshes(0, "the connect already re-sent everything")
    }

    func testASlowClientGapOnATopicWithoutAListNoticeIsRefreshed() async {
        await start()
        await gap("focuses")
        await clock.advance(by: 2.5)
        assertRefreshes(1)
    }

    // MARK: - The daemon's frame order on a resume it cannot cover

    func testASnapshotAheadOfAReplayWindowGapOnTheSameConnectionMeansNothingWasMissed() async {
        await start()
        await reconnect()
        await perriSnapshot()
        await gap("perri", reason: "replay_window_exceeded")
        XCTAssertEqual(store.missedUpdates, [])
        await clock.advance(by: 120)
        assertRefreshes(0)
        assertNoNotice()
    }

    func testASlowClientGapAfterASnapshotStillMarks() async {
        await start()
        await reconnect()
        await perriSnapshot()
        await gap("perri", reason: "client_slow")
        XCTAssertEqual(store.missedUpdates, ["perri"])
    }

    func testAReplayWindowGapWithNoSnapshotOnThisConnectionMarksUntilANumberedFrame() async {
        await start()
        await reconnect()
        await perriSnapshot()
        await gap("mother_jobs", reason: "replay_window_exceeded")
        XCTAssertEqual(store.missedUpdates, ["mother_jobs"], "another topic's snapshot proves nothing")
        await jobsSnapshot(seq: 9)
        XCTAssertEqual(store.missedUpdates, [])
    }

    func testASnapshotFromAPreviousConnectionDoesNotAnswerAReplayWindowGap() async {
        await start()
        await perriSnapshot()
        await reconnect()
        await gap("perri", reason: "replay_window_exceeded")
        XCTAssertEqual(store.missedUpdates, ["perri"])
    }

    func testAnUnnumberedSnapshotOnALaterConnectionClearsAnEarlierMark() async {
        await start(active: false)
        await gap("perri")
        await perriSnapshot()
        XCTAssertEqual(store.missedUpdates, ["perri"], "no number, same connection: proves nothing")
        await reconnect()
        await perriSnapshot()
        XCTAssertEqual(store.missedUpdates, [])
    }
}
