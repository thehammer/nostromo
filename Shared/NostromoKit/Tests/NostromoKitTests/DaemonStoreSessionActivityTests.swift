// NostromoKit — DaemonStoreSessionActivityTests.swift
//
// The store's side of the Sessions tab's new-content markers: the gate, live-only ingestion, the routed
// session-list requests for personal satellites, the refresh triggers and the wipe.
//
// Driven through a fake transport (no socket) and a manual refresh schedule (no timers, no clock).

import XCTest
import Combine
import SwiftUI
@testable import NostromoKit

@MainActor
private final class RecordingTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(false)
    let stateSubject = CurrentValueSubject<ConnectionState, Never>(.connecting)
    let frames = PassthroughSubject<HostedServerMsg, Never>()
    let quietSubject = CurrentValueSubject<Bool, Never>(false)
    var features: Set<String> = []
    private(set) var sent: [[String: Any]] = []

    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }
    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> { stateSubject.eraseToAnyPublisher() }
    var quietReconnectPublisher: AnyPublisher<Bool, Never> { quietSubject.eraseToAnyPublisher() }
    func retryNow() {}
    func start() {}
    func stop() {}
    func refreshNow() {}
    func resetResume() {}
    func send(_ msg: some Encodable) {
        if let data = try? JSONEncoder().encode(msg),
           let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
            sent.append(json)
        }
    }

    /// The `host` of every `session_list` sent so far (`""` for the primary's own), in order.
    var sessionListHosts: [String] {
        sent.filter { $0["type"] as? String == "session_list" }.map { $0["host"] as? String ?? "" }
    }
}

/// A `SessionListRefresher.Schedule` that records what was scheduled and fires only on demand.
@MainActor
private final class ManualSchedule {
    final class Timer {
        let after: TimeInterval
        let repeating: Bool
        let fire: () -> Void
        var cancelled = false
        init(after: TimeInterval, repeating: Bool, fire: @escaping () -> Void) {
            self.after = after
            self.repeating = repeating
            self.fire = fire
        }
    }

    private(set) var timers: [Timer] = []
    var live: [Timer] { timers.filter { !$0.cancelled } }

    var schedule: SessionListRefresher.Schedule {
        { [unowned self] after, repeating, fire in
            let timer = Timer(after: after, repeating: repeating, fire: fire)
            self.timers.append(timer)
            return { timer.cancelled = true }
        }
    }
}

@MainActor
private func letMainLoopTurn() async {
    for _ in 0..<3 {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            RunLoop.main.perform { continuation.resume() }
        }
    }
}

private final class TestClock {
    var date = Date(timeIntervalSince1970: 1_800_000_000)
    func advance(_ seconds: TimeInterval) { date = date.addingTimeInterval(seconds) }
}

private enum Frame {
    static func list(_ counters: (turns: Int, messages: Int, problems: Int)? = (0, 0, 0), host: String? = nil,
                     tag: String = "a") -> String {
        let hostKey = host.map { #","host":"\#($0)""# } ?? ""
        let activity = counters.map {
            #","agent_turns":\#($0.turns),"agent_messages":\#($0.messages),"agent_problems":\#($0.problems),"activity_epoch":"e1""#
        } ?? ""
        return #"{"type":"session_list_resp"\#(hostKey),"sessions":[{"tag":"\#(tag)","agent_name":"x","view_name":"v","#
            + #""session_id":"s","alive":true,"remote_control":false,"state":"idle"\#(activity)}]}"#
    }

    static func state(_ state: String, host: String? = nil, tag: String = "a") -> String {
        let hostKey = host.map { #","host":"\#($0)""# } ?? ""
        return #"{"type":"session_state"\#(hostKey),"tag":"\#(tag)","state":"\#(state)"}"#
    }

    static func unavailable(_ host: String) -> String {
        #"{"type":"host_unavailable","host":"\#(host)","reason":"busy"}"#
    }

    static let error = #"{"type":"error","message":"nope"}"#

    static func hosts(_ entries: [(String, String)]) -> String {
        let list = entries.map { #"{"name":"\#($0.0)","egress":"\#($0.1)"}"# }.joined(separator: ",")
        return #"{"type":"hosts","hosts":[\#(list)]}"#
    }
}

@MainActor
final class DaemonStoreSessionActivityTests: XCTestCase {
    private var suite = ""
    private var defaults: UserDefaults!
    private var directory: URL!

    override func setUpWithError() throws {
        suite = UUID().uuidString
        defaults = UserDefaults(suiteName: suite)!
        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("DaemonStoreSessionActivityTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
        try? FileManager.default.removeItem(at: directory)
        super.tearDown()
    }

    private struct Rig {
        let store: DaemonStore
        let transport: RecordingTransport
        let schedule: ManualSchedule
        let clock: TestClock
    }

    private func makeRig(cache: ContentCache? = nil, features: Set<String> = [DaemonStore.focusActivityFeature]) async -> Rig {
        let transport = RecordingTransport()
        transport.features = features
        let schedule = ManualSchedule()
        let clock = TestClock()
        let store = DaemonStore(client: transport, cache: cache, scopeDefaults: defaults,
                                now: { clock.date }, refreshSchedule: schedule.schedule)
        await letMainLoopTurn()
        return Rig(store: store, transport: transport, schedule: schedule, clock: clock)
    }

    private func connect(_ rig: Rig) async {
        rig.transport.connectedSubject.send(true)
        await letMainLoopTurn()
    }

    private func deliver(_ json: String, _ rig: Rig) async {
        rig.transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await letMainLoopTurn()
    }

    private let primary = SessionKey(host: "", tag: "a")

    // MARK: - The gate

    func testMarkersNeedTheFeatureAndAConnection() async {
        let without = await makeRig(features: [])
        await connect(without)
        XCTAssertFalse(without.store.sessionMarkersAvailable)

        let disconnected = await makeRig()
        XCTAssertFalse(disconnected.store.sessionMarkersAvailable)

        let both = await makeRig()
        await connect(both)
        XCTAssertTrue(both.store.sessionMarkersAvailable)
        both.transport.connectedSubject.send(false)
        await letMainLoopTurn()
        XCTAssertFalse(both.store.sessionMarkersAvailable)
    }

    // MARK: - Ingestion

    func testALiveListThenMoreMessagesIsUnread() async {
        let rig = await makeRig()
        await connect(rig)
        await deliver(Frame.list((0, 1, 0)), rig)
        XCTAssertEqual(rig.store.sessionActivityState(host: "", tag: "a"), .none)
        await deliver(Frame.list((1, 3, 0)), rig)
        XCTAssertEqual(rig.store.sessionActivityState(host: "", tag: "a"), .unread(count: 2))
        XCTAssertEqual(rig.store.sessionActivityStates[primary], .unread(count: 2))
    }

    func testAListReplayedFromTheCacheDoesNotMoveMarks() async {
        let url = directory.appendingPathComponent("content-cache.json")
        let earlier = ContentCache(url: url, debounce: 60, now: { Date(timeIntervalSince1970: 1_800_000_000) })
        earlier.record(host: nil, raw: Data(Frame.list((0, 5, 0)).utf8))
        earlier.flush()
        let rig = await makeRig(cache: ContentCache(url: url, debounce: 60, now: { Date(timeIntervalSince1970: 1_800_000_000) }))
        XCTAssertNotNil(rig.store.sessions["a"], "the cached list is shown")
        XCTAssertTrue(rig.store.sessionActivityStates.isEmpty)
        XCTAssertTrue(SessionSeenStore(defaults: defaults).keys.isEmpty, "and moved no marks")
    }

    func testASatellitesListIsIngestedUnderItsHost() async {
        let rig = await makeRig()
        await connect(rig)
        await deliver(Frame.list((0, 0, 0), host: "studio"), rig)
        await deliver(Frame.list((0, 2, 0), host: "studio"), rig)
        XCTAssertEqual(rig.store.sessionActivityState(host: "studio", tag: "a"), .unread(count: 2))
        XCTAssertEqual(rig.store.sessionActivityState(host: "", tag: "a"), .none)
    }

    // MARK: - Requests

    func testConnectSendsOnePrimarySessionList() async {
        let rig = await makeRig()
        await connect(rig)
        XCTAssertEqual(rig.transport.sessionListHosts, [""])
    }

    func testAHostsFrameAsksOnlyConnectedPersonalSatellites() async {
        let rig = await makeRig()
        await connect(rig)
        await deliver(Frame.hosts([("studio", "personal"), ("office", "work")]), rig)
        XCTAssertEqual(rig.transport.sessionListHosts, ["", "studio"])
        await deliver(Frame.hosts([("studio", "personal"), ("office", "work")]), rig)
        XCTAssertEqual(rig.transport.sessionListHosts, ["", "studio"], "already connected: not asked again")
    }

    func testAStateChangeSchedulesOneDebouncedRequestThatSendsTheLists() async {
        let rig = await makeRig()
        await connect(rig)
        await deliver(Frame.hosts([("studio", "personal")]), rig)
        // The connect round is answered, so the guard has nothing outstanding.
        await deliver(Frame.list(), rig)
        await deliver(Frame.list(host: "studio"), rig)
        let before = rig.transport.sessionListHosts.count
        await deliver(Frame.state("mid_turn"), rig)
        await deliver(Frame.state("mid_turn"), rig)
        await deliver(Frame.state("mid_turn", host: "studio"), rig)
        XCTAssertEqual(rig.schedule.live.filter { !$0.repeating }.count, 1)
        XCTAssertEqual(rig.schedule.live.first?.after, SessionListRefresher.debounceInterval)
        XCTAssertEqual(rig.transport.sessionListHosts.count, before)
        rig.schedule.live.first { !$0.repeating }?.fire()
        XCTAssertEqual(Array(rig.transport.sessionListHosts.dropFirst(before)), ["", "studio"])
    }

    func testTheBackstopRunsOnlyWhileTheListIsShownAndTheSceneIsActive() async {
        let rig = await makeRig()
        await connect(rig)
        rig.store.scenePhaseChanged(to: .active)
        await deliver(Frame.list(), rig)   // the connect round is answered
        let before = rig.transport.sessionListHosts.count
        rig.store.sessionListShown(true)
        XCTAssertEqual(rig.transport.sessionListHosts.count, before + 1, "asks now")
        let backstop = rig.schedule.live.filter { $0.repeating }
        XCTAssertEqual(backstop.count, 1)
        XCTAssertEqual(backstop.first?.after, SessionListRefresher.backstopInterval)

        rig.store.sessionListShown(false)
        XCTAssertTrue(rig.schedule.live.filter { $0.repeating }.isEmpty)

        rig.store.sessionListShown(true)
        XCTAssertEqual(rig.schedule.live.filter { $0.repeating }.count, 1)
        rig.store.scenePhaseChanged(to: .background)
        XCTAssertTrue(rig.schedule.live.filter { $0.repeating }.isEmpty)
        rig.store.scenePhaseChanged(to: .active)
        XCTAssertEqual(rig.schedule.live.filter { $0.repeating }.count, 1)
    }

    func testNothingSentIsOutsideTheAllowedTypes() async {
        let rig = await makeRig()
        await connect(rig)
        await deliver(Frame.hosts([("studio", "personal"), ("office", "work")]), rig)
        await deliver(Frame.state("mid_turn"), rig)
        rig.schedule.live.first { !$0.repeating }?.fire()
        rig.store.scenePhaseChanged(to: .active)
        rig.store.sessionListShown(true)
        for message in rig.transport.sent {
            let type = message["type"] as? String ?? ""
            XCTAssertTrue(OutboundPolicy.allowedTypes.contains(type), "\(type) is not an allowed read")
        }
    }

    // MARK: - Wipe

    func testWipeAllEmptiesTheMarksAndTheSeenStore() async {
        let rig = await makeRig()
        await connect(rig)
        await deliver(Frame.list((0, 1, 0)), rig)
        await deliver(Frame.list((0, 2, 0)), rig)
        XCTAssertFalse(rig.store.sessionActivityStates.isEmpty)
        XCTAssertNotNil(defaults.data(forKey: SessionSeenStore.defaultsKey))
        rig.store.wipeAll()
        XCTAssertTrue(rig.store.sessionActivityStates.isEmpty)
        XCTAssertTrue(rig.store.sessionActivity.states.isEmpty)
        XCTAssertNil(defaults.object(forKey: SessionSeenStore.defaultsKey))
    }

    // MARK: - The in-flight guard

    private func rigWithSatellites(_ names: [String]) async -> Rig {
        let rig = await makeRig()
        await connect(rig)
        await deliver(Frame.hosts(names.map { ($0, "personal") }), rig)
        for name in [""] + names { await answer(name, rig) }
        return rig
    }

    private func answer(_ host: String, _ rig: Rig) async {
        await deliver(Frame.list((0, 0, 0), host: host.isEmpty ? nil : host), rig)
    }

    private func asked(_ rig: Rig, since before: Int) -> [String] {
        Array(rig.transport.sessionListHosts.dropFirst(before))
    }

    func testAHostWithAPendingRequestIsSkippedWhileTheOthersAreAsked() async {
        let rig = await rigWithSatellites(["studio", "attic"])
        rig.store.refreshSessionListsNow()
        let before = rig.transport.sessionListHosts.count
        await answer("", rig)
        await answer("attic", rig)
        rig.store.refreshSessionListsNow()
        XCTAssertEqual(asked(rig, since: before), ["", "attic"], "studio still owes its answer")
    }

    func testAReplyClearsTheGuard() async {
        let rig = await rigWithSatellites(["studio"])
        rig.store.refreshSessionListsNow()
        await answer("studio", rig)
        let before = rig.transport.sessionListHosts.count
        rig.store.refreshSessionListsNow()
        XCTAssertTrue(asked(rig, since: before).contains("studio"))
    }

    func testARefusalClearsTheGuard() async {
        let rig = await rigWithSatellites(["studio"])
        rig.store.refreshSessionListsNow()
        await deliver(Frame.unavailable("studio"), rig)
        await deliver(Frame.error, rig)
        let before = rig.transport.sessionListHosts.count
        rig.store.refreshSessionListsNow()
        XCTAssertEqual(asked(rig, since: before), ["", "studio"])
    }

    func testADisconnectClearsTheGuard() async {
        let rig = await rigWithSatellites(["studio"])
        rig.store.refreshSessionListsNow()
        let before = rig.transport.sessionListHosts.count
        rig.transport.connectedSubject.send(false)
        await letMainLoopTurn()
        await connect(rig)
        XCTAssertEqual(asked(rig, since: before).first, "", "asked again at once: the old request died with the connection")
    }

    func testTheGuardExpiresAfterTenSeconds() async {
        let rig = await rigWithSatellites(["studio"])
        rig.store.refreshSessionListsNow()
        let before = rig.transport.sessionListHosts.count
        rig.clock.advance(9.9)
        rig.store.refreshSessionListsNow()
        XCTAssertEqual(asked(rig, since: before), [])
        rig.clock.advance(0.1)
        rig.store.refreshSessionListsNow()
        XCTAssertEqual(asked(rig, since: before), ["", "studio"])
    }

    func testASilentSatelliteGetsAtMostOneOutstandingRequestInTenRounds() async {
        let rig = await rigWithSatellites(["studio", "attic", "loft"])
        let before = rig.transport.sessionListHosts.count
        for _ in 0..<10 {
            rig.store.refreshSessionListsNow()
            await answer("", rig)
            await answer("studio", rig)
            await answer("attic", rig)   // loft never answers
            rig.clock.advance(0.5)
        }
        XCTAssertEqual(asked(rig, since: before).filter { $0 == "loft" }.count, 1)
        XCTAssertEqual(asked(rig, since: before).filter { $0 == "studio" }.count, 10)
    }

    // MARK: - Coalescing and who triggers

    func testSeenTogglesInsideTheWindowSendOneRound() async {
        let rig = await rigWithSatellites(["studio"])
        let viewer = UUID()
        let key = SessionKey(host: "", tag: "a")
        await deliver(Frame.list((0, 0, 0)), rig)
        let before = rig.transport.sessionListHosts.count
        for _ in 0..<4 {
            rig.store.sessionActivity.setLooking(viewer: viewer, at: key)
            rig.store.sessionActivity.setLooking(viewer: viewer, at: nil)
        }
        XCTAssertEqual(rig.transport.sessionListHosts.count, before, "nothing goes out inside the window")
        XCTAssertEqual(rig.schedule.live.filter { !$0.repeating }.count, 1)
        rig.schedule.live.first { !$0.repeating }?.fire()
        XCTAssertEqual(asked(rig, since: before), ["", "studio"], "one round")
    }

    func testAWorkSatellitesStateChangeAsksNothing() async {
        let rig = await makeRig()
        await connect(rig)
        await deliver(Frame.hosts([("office", "work"), ("studio", "personal")]), rig)
        await deliver(Frame.state("mid_turn", host: "office"), rig)
        XCTAssertTrue(rig.schedule.live.filter { !$0.repeating }.isEmpty)
        await deliver(Frame.state("mid_turn", host: "studio"), rig)
        XCTAssertEqual(rig.schedule.live.filter { !$0.repeating }.count, 1)
    }

    // MARK: - refreshSessionListsNow

    func testRefreshNowAsksEveryoneAndLeavesTheListShownStateAlone() async {
        let rig = await rigWithSatellites(["studio"])
        rig.store.scenePhaseChanged(to: .active)
        let before = rig.transport.sessionListHosts.count
        await answer("", rig)
        await answer("studio", rig)
        rig.store.refreshSessionListsNow()
        XCTAssertEqual(asked(rig, since: before), ["", "studio"])
        XCTAssertTrue(rig.schedule.live.filter { $0.repeating }.isEmpty, "no backstop: the list is not shown")
        rig.store.sessionListShown(true)
        XCTAssertEqual(rig.schedule.live.filter { $0.repeating }.count, 1)
        rig.store.sessionListShown(false)
        rig.store.refreshSessionListsNow()
        XCTAssertTrue(rig.schedule.live.filter { $0.repeating }.isEmpty, "and it never starts or stops one")
    }

    // MARK: - A failed request keeps what is known

    func testARefusedRequestKeepsTheLastCountersAndMarkers() async {
        let rig = await rigWithSatellites(["studio"])
        await deliver(Frame.list((1, 3, 0), host: "studio"), rig)
        XCTAssertEqual(rig.store.sessionActivityState(host: "studio", tag: "a"), .unread(count: 3))
        rig.store.refreshSessionListsNow()
        await deliver(Frame.unavailable("studio"), rig)
        await deliver(Frame.error, rig)
        XCTAssertEqual(rig.store.sessionActivityState(host: "studio", tag: "a"), .unread(count: 3))
        XCTAssertNotNil(rig.store.hostedSessions["studio"])
    }

    // MARK: - The Queue tab's host badge

    private func queueJob(_ id: String) -> MotherJob {
        MotherJob(id: id, state: "running", title: "T", repo: nil, branch: nil, createdAt: nil,
                  question: nil, crew: MotherCrewState(activity: nil), pausedReason: nil)
    }

    private func queueSession(_ tag: String) -> SessionInfo {
        SessionInfo(tag: tag, agentName: "cody", viewName: "v", sessionId: nil, alive: true,
                    remoteControl: false, state: .idle, stopReason: nil, mcpBridgeConnected: nil)
    }

    func testQueueRowsCarryNoHostBadgeBecauseOfASatellitesSessions() {
        func rows(includeSessions: Bool) -> [MergedQueueRow] {
            MergedQueue.rows(primaryJobs: [queueJob("j1")], primarySessions: [],
                             hostedJobs: [:], hostedSessions: ["studio": [queueSession("s")]],
                             egress: ["studio": .personal], primaryName: "Sendai",
                             includeSessions: includeSessions)
        }
        let queue = rows(includeSessions: false)
        XCTAssertEqual(queue.map(\.kind), [.job])
        XCTAssertNil(queue.first?.hostBadge, "one Mac's jobs: no badge, whatever sessions other Macs have")
        XCTAssertTrue(rows(includeSessions: true).allSatisfy { $0.hostBadge != nil }, "the Sessions side is unchanged")
    }

    func testQueueRowsFromTwoMacsAreBadged() {
        let queue = MergedQueue.rows(primaryJobs: [queueJob("j1")], primarySessions: [],
                                     hostedJobs: ["studio": [queueJob("j2")]],
                                     hostedSessions: ["studio": [queueSession("s")]],
                                     egress: ["studio": .personal], primaryName: "Sendai",
                                     includeSessions: false)
        XCTAssertEqual(queue.count, 2)
        XCTAssertTrue(queue.allSatisfy { $0.hostBadge != nil })
    }
}
