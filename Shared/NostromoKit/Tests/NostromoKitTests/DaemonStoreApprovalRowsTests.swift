// NostromoKit — DaemonStoreApprovalRowsTests.swift
//
// Device approvals slice 0: `approval_pending` counts for the primary and for a personal satellite
// show as Queue rows and through `approvalCount`, and vanish on the frame that says count 0.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class DaemonStoreApprovalRowsTests: XCTestCase {

    private func approval(_ host: String?, _ count: Int) -> String {
        let h = host.map { #","host":"\#($0)""# } ?? ""
        return #"{"type":"approval_pending"\#(h),"tag":"f-1","count":\#(count)}"#
    }

    func testPrimaryAndSatelliteCountsMakeRowsAndClearAtZero() async throws {
        let transport = FakeDaemonTransport()
        let defaults = UserDefaults(suiteName: "approval-rows-\(UUID().uuidString)")!
        let store = DaemonStore(client: transport, cache: nil, scopeDefaults: defaults)
        func deliver(_ json: String) async {
            transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
            try? await Task.sleep(nanoseconds: 50_000_000)
        }
        transport.connectedSubject.send(true)
        await deliver(#"{"type":"hosts","hosts":[{"name":"kobe","egress":"personal"}]}"#)
        await deliver(approval(nil, 1))
        await deliver(approval("kobe", 1))

        let rows = store.mergedQueue(primaryName: "Sendai").filter { $0.kind == .approval }
        XCTAssertEqual(Set(rows.map(\.host)), [nil, "kobe"])
        XCTAssertEqual(store.approvalCount(host: nil, tag: "f-1"), 1)
        XCTAssertEqual(store.approvalCount(host: "", tag: "f-1"), 1)
        XCTAssertEqual(store.approvalCount(host: "kobe", tag: "f-1"), 1)

        await deliver(approval(nil, 0))
        await deliver(approval("kobe", 0))
        XCTAssertTrue(store.mergedQueue(primaryName: "Sendai").filter { $0.kind == .approval }.isEmpty)
        XCTAssertEqual(store.approvalCount(host: nil, tag: "f-1"), 0)
        XCTAssertEqual(store.approvalCount(host: "kobe", tag: "f-1"), 0)
    }
}
