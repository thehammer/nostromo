// NostromoKit — DescribedInterfaceDrawnMessageTests.swift
//
// The drawn report equals the golden client frame, the WebSocket transport may send it, and the store
// sends the latest report per pane again after a reconnect.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
private final class RecordingTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(false)
    let frames = PassthroughSubject<HostedServerMsg, Never>()
    var sent: [ClientDescribedInterfaceDrawn] = []
    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }
    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> {
        Just(ConnectionState.connecting).eraseToAnyPublisher()
    }
    func start() {}
    func stop() {}
    func send(_ msg: some Encodable) {
        if let report = msg as? ClientDescribedInterfaceDrawn { sent.append(report) }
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

@MainActor
final class DescribedInterfaceDrawnMessageTests: XCTestCase {

    func testTheEncodedReportEqualsTheGoldenFrame() throws {
        let golden = try Data(contentsOf: DescribedFixtures.directory
            .appendingPathComponent("client-described-interface-drawn.json"))
        let expected = try XCTUnwrap(JSONSerialization.jsonObject(with: golden) as? NSDictionary)
        let report = ClientDescribedInterfaceDrawn(
            tag: "notes-1", paneId: "notes", windowId: "0", version: 12, errors: 0)
        let encoded = try JSONSerialization.jsonObject(with: JSONEncoder().encode(report)) as? NSDictionary
        XCTAssertEqual(encoded, expected)
    }

    func testTheWebSocketTransportMayCarryIt() {
        XCTAssertTrue(OutboundPolicy.allows(type: "described_interface_drawn"))
        XCTAssertFalse(OutboundPolicy.allowedTypes.contains("described_interface_drawn"))
    }

    func testTheStoreSendsTheLatestReportPerPaneAgainAfterAReconnect() async {
        let transport = RecordingTransport()
        let store = DaemonStore(client: transport)
        await letMainLoopTurn()
        transport.connectedSubject.send(true)
        await letMainLoopTurn()

        store.reportDescribedInterfaceDrawn(tag: "notes-1", paneId: "notes", version: 3, errors: 0)
        store.reportDescribedInterfaceDrawn(tag: "notes-1", paneId: "notes", version: 4, errors: 1)
        store.reportDescribedInterfaceDrawn(tag: "notes-1", paneId: "other", version: 9, errors: 0)
        XCTAssertEqual(transport.sent.count, 3)
        XCTAssertTrue(transport.sent.allSatisfy { $0.windowId == DaemonStore.describedInterfaceWindowId })

        transport.sent = []
        transport.connectedSubject.send(false)
        await letMainLoopTurn()
        XCTAssertTrue(transport.sent.isEmpty, "nothing is sent while the link is down")
        transport.connectedSubject.send(true)
        await letMainLoopTurn()

        let again = Dictionary(uniqueKeysWithValues: transport.sent.map { ($0.paneId, $0) })
        XCTAssertEqual(transport.sent.count, 2)
        XCTAssertEqual(again["notes"]?.version, 4)
        XCTAssertEqual(again["notes"]?.errors, 1)
        XCTAssertEqual(again["other"]?.version, 9)
    }

    func testAWipedStoreSendsNothingAfterTheNextConnection() async {
        let transport = RecordingTransport()
        let store = DaemonStore(client: transport)
        await letMainLoopTurn()
        transport.connectedSubject.send(true)
        await letMainLoopTurn()
        store.reportDescribedInterfaceDrawn(tag: "t", paneId: "p", version: 1, errors: 0)
        store.wipeAll()
        transport.sent = []
        transport.connectedSubject.send(false)
        await letMainLoopTurn()
        transport.connectedSubject.send(true)
        await letMainLoopTurn()
        XCTAssertTrue(transport.sent.isEmpty)
    }
}
