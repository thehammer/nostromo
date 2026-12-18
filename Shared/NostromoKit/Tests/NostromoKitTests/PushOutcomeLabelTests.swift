import XCTest
@testable import NostromoKit

final class PushOutcomeLabelTests: XCTestCase {
    func testRelayUnreachableWordKeepsItsWireValueAndReadsAppleUnreachable() {
        XCTAssertEqual(PushOutcomeWire(rawValue: "relay_unreachable"), .relayUnreachable)
        XCTAssertEqual(PushOutcomeWire.relayUnreachable.label, "Apple unreachable")
    }

    func testEveryOutcomeWordStillDecodes() {
        let words: [(String, PushOutcomeWire)] = [
            ("delivered_to_apple", .deliveredToApple), ("rejected_by_apple", .rejectedByApple),
            ("relay_unreachable", .relayUnreachable), ("held_quiet_hours", .heldQuietHours),
            ("coalesced", .coalesced), ("withdrawn", .withdrawn),
            ("skipped_resolved_in_grace", .skippedResolvedInGrace),
        ]
        for (word, outcome) in words { XCTAssertEqual(PushOutcomeWire(rawValue: word), outcome) }
    }
}
