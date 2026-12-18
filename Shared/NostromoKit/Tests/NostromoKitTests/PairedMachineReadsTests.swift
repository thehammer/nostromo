// NostromoKit — PairedMachineReadsTests.swift
//
// Decision 24 of docs/prds/one-focus-screen.md: on a focus the paired machine hosts, replies may be
// copied and tool rows expanded only while the paired machine announced `device_read_safe_v1` and the
// phone is connected to it. A focus on another Mac is unaffected.

import XCTest
@testable import NostromoKit

final class PairedMachineReadsTests: XCTestCase {

    private let rows: [(paired: Bool, safe: Bool, allowed: Bool)] = [
        (paired: true,  safe: true,  allowed: true),
        (paired: true,  safe: false, allowed: false),
        (paired: false, safe: true,  allowed: true),
        (paired: false, safe: false, allowed: true),
    ]

    func testMayCopyRepliesFollowsTheTruthTable() {
        for row in rows {
            XCTAssertEqual(
                PairedMachineReads.mayCopyReplies(hostIsPairedMachine: row.paired, pairedReadsAreSafe: row.safe),
                row.allowed, "paired: \(row.paired), safe: \(row.safe)")
        }
    }

    func testMayExpandToolRowsFollowsTheTruthTable() {
        for row in rows {
            XCTAssertEqual(
                PairedMachineReads.mayExpandToolRows(hostIsPairedMachine: row.paired, pairedReadsAreSafe: row.safe),
                row.allowed, "paired: \(row.paired), safe: \(row.safe)")
        }
    }

    func testTheTwoRulesAgreeOnEveryInput() {
        for paired in [true, false] {
            for safe in [true, false] {
                XCTAssertEqual(
                    PairedMachineReads.mayCopyReplies(hostIsPairedMachine: paired, pairedReadsAreSafe: safe),
                    PairedMachineReads.mayExpandToolRows(hostIsPairedMachine: paired, pairedReadsAreSafe: safe))
            }
        }
    }
}
