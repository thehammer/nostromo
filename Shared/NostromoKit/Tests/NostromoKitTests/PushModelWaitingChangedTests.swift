// NostromoKit — PushModelWaitingChangedTests.swift
//
// What may wake the Apple Watch: only a change in the primary's LIVE waiting list (its items or its
// badge). The phone's saved list never does, and neither does a live answer that says what was already
// known. A fake transport delivers the frames.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
private final class ChangeTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(false)
    let frames = PassthroughSubject<HostedServerMsg, Never>()

    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }
    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> {
        Just(ConnectionState.connecting).eraseToAnyPublisher()
    }
    func start() {}
    func stop() {}
    func send(_ msg: some Encodable) {}
}

@MainActor
private final class Changes {
    var count = 0
    var watching: AnyCancellable?
    /// Held for the whole test: the model's subscriptions do not keep it alive.
    var model: PushModel?
}

@MainActor
private func turnMainLoop() async {
    for _ in 0..<3 {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            RunLoop.main.perform { continuation.resume() }
        }
    }
}

private let since = Date(timeIntervalSince1970: 1_800_000_000)

private func decision(_ ref: String = "dec-1", requestId: String = "req-1") -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .decision, host: "mac-a", ref: nil, mayAnswer: true,
                        agentClass: "claudia", since: since, requestId: requestId)
}

private func job(_ ref: String = "job-1") -> PushWaitingItemWire {
    PushWaitingItemWire(itemRef: ref, kind: .mother, host: "mac-b", ref: "Job 3f9a1c2e")
}

@MainActor
final class PushModelWaitingChangedTests: XCTestCase {

    private func make(saved: SavedWaiting? = nil) async -> (PushModel, ChangeTransport, Changes) {
        let transport = ChangeTransport()
        let model = PushModel(transport: transport, reconcileTimeout: 5, saved: saved)
        let changes = Changes()
        changes.model = model
        changes.watching = model.waitingChanged.sink { _ in MainActor.assumeIsolated { changes.count += 1 } }
        await turnMainLoop()
        return (model, transport, changes)
    }

    private func deliver(_ items: [PushWaitingItemWire], badge: Int? = nil, host: String? = nil,
                         via transport: ChangeTransport) async {
        transport.frames.send(HostedServerMsg(host: host,
                                              msg: .pushWaiting(items: items, badge: badge ?? items.count)))
        await turnMainLoop()
    }

    private func setConnected(_ up: Bool, _ transport: ChangeTransport) async {
        transport.connectedSubject.send(up)
        await turnMainLoop()
    }

    // MARK: - The saved list

    func testSavedDataNeverReportsAChange() async {
        let (_, transport, changes) = await make(saved: SavedWaiting(items: [decision()], badge: 1))

        await setConnected(true, transport)
        await setConnected(false, transport)

        XCTAssertEqual(changes.count, 0)
    }

    func testAFirstLiveAnswerEqualToTheSavedListIsNotAChange() async {
        let (_, transport, changes) = await make(saved: SavedWaiting(items: [decision(), job()], badge: 2))

        await deliver([job(), decision()], via: transport)

        XCTAssertEqual(changes.count, 0, "the order of the items does not matter")
    }

    func testAFirstLiveAnswerWithOtherItemsThanTheSavedListIsAChange() async {
        let (_, transport, changes) = await make(saved: SavedWaiting(items: [decision()], badge: 1))

        await deliver([job()], via: transport)

        XCTAssertEqual(changes.count, 1)
    }

    func testAFirstLiveAnswerWithAnotherBadgeThanTheSavedListIsAChange() async {
        let (_, transport, changes) = await make(saved: SavedWaiting(items: [decision()], badge: 1))

        await deliver([decision()], badge: 4, via: transport)

        XCTAssertEqual(changes.count, 1)
    }

    func testWithNoSavedListTheFirstLiveAnswerIsAChange() async {
        let (_, transport, changes) = await make()

        await deliver([decision()], via: transport)

        XCTAssertEqual(changes.count, 1)
    }

    // MARK: - One live answer against the last

    func testTheSameListAgainInAnyOrderIsNotAChange() async {
        let (_, transport, changes) = await make()
        await deliver([decision(), job()], via: transport)

        await deliver([decision(), job()], via: transport)
        await deliver([job(), decision()], via: transport)

        XCTAssertEqual(changes.count, 1)
    }

    func testAnItemArrivingOrLeavingIsAChange() async {
        let (_, transport, changes) = await make()
        await deliver([decision()], via: transport)

        await deliver([decision(), job()], via: transport)
        XCTAssertEqual(changes.count, 2)

        await deliver([job()], via: transport)
        XCTAssertEqual(changes.count, 3)

        await deliver([], via: transport)
        XCTAssertEqual(changes.count, 4)
    }

    func testAnotherQuestionFromTheSameItemIsAChange() async {
        let (_, transport, changes) = await make()
        await deliver([decision(requestId: "req-1")], via: transport)

        await deliver([decision(requestId: "req-2")], via: transport)

        XCTAssertEqual(changes.count, 2)
    }

    func testABadgeThatChangesOnItsOwnIsAChange() async {
        let (_, transport, changes) = await make()
        await deliver([decision()], badge: 1, via: transport)

        await deliver([decision()], badge: 3, via: transport)

        XCTAssertEqual(changes.count, 2)
    }

    func testReconnectingToTheSameListIsNotAChange() async {
        let (_, transport, changes) = await make()
        await setConnected(true, transport)
        await deliver([decision()], via: transport)

        await setConnected(false, transport)
        await setConnected(true, transport)
        await deliver([decision()], via: transport)

        XCTAssertEqual(changes.count, 1)
    }

    func testAnotherHostsListIsNeitherAChangeNorWhatTheNextOneIsComparedWith() async {
        let (_, transport, changes) = await make()
        await deliver([decision()], via: transport)

        await deliver([job()], host: "mac-b", via: transport)
        await deliver([decision()], via: transport)

        XCTAssertEqual(changes.count, 1)
    }
}
