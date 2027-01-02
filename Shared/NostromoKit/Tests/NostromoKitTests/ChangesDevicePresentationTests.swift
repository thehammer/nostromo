// NostromoKit — ChangesDevicePresentationTests.swift
//
// A phone is sent a projection of each PR row (`changes_device_state`), with the base branch, the
// failing check names, job ids, who was told and hidden sessions' names left out. The Mac's
// presentation code reads that projection unchanged, so it must still put every row in the same
// group, in the same order, with the same badge and the same reason the Merge button is off.
//
// Both files are written from the daemon's own types (`tests/changes_device_projection.rs`).

import XCTest
@testable import NostromoKit

private let chicago = TimeZone(identifier: "America/Chicago")!
private let now = ISO8601DateFormatter().date(from: "2026-11-14T12:00:00Z")!

private typealias P = AuthoredPrsPresentation

final class ChangesDevicePresentationTests: XCTestCase {

    private static func rows(_ name: String) throws -> [AuthoredPr] {
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()   // NostromoKitTests
            .deletingLastPathComponent()   // Tests
            .deletingLastPathComponent()   // NostromoKit
            .deletingLastPathComponent()   // Shared
            .deletingLastPathComponent()   // <repo>
        let data = try Data(contentsOf: root.appendingPathComponent("tests/fixtures/authored_prs/\(name)"))
        return try JSONDecoder().decode([AuthoredPr].self, from: data)
    }

    private func pairs() throws -> [(full: AuthoredPr, device: AuthoredPr)] {
        let full = try Self.rows("changes-full-rows.json")
        let device = try Self.rows("changes-device-rows.json")
        XCTAssertEqual(full.count, 6)
        XCTAssertEqual(device.map(\.id), full.map(\.id))
        return Array(zip(full, device)).map { (full: $0.0, device: $0.1) }
    }

    func testEveryRowIsInTheSameGroupInTheSameOrder() throws {
        func shape(_ prs: [AuthoredPr]) -> [String] {
            P.groups(prs, now: now, timeZone: chicago).map { group in
                "\(group.title) \(group.count): " + group.rows.map(\.id).joined(separator: ",")
            }
        }
        let full = try Self.rows("changes-full-rows.json")
        let device = try Self.rows("changes-device-rows.json")
        XCTAssertEqual(shape(full).count, 4, "the fixtures should cover every group")
        XCTAssertEqual(shape(device), shape(full))
    }

    func testEveryRowCarriesTheSameStatus() throws {
        for (full, device) in try pairs() {
            let a = P.row(full, now: now, perri: true, merge: true, mergeQueue: true)
            let b = P.row(device, now: now, perri: true, merge: true, mergeQueue: true)
            XCTAssertEqual(b.statusKind, a.statusKind, full.id)
            XCTAssertEqual(b.statusGlyph, a.statusGlyph, full.id)
            XCTAssertEqual(b.statusWord, a.statusWord, full.id)
        }
    }

    func testPerrisBadgeSaysTheSameIncludingWhenItsRecorderIsHidden() throws {
        var badges = 0
        for (full, device) in try pairs() {
            let a = P.perriBadge(full, now: now)
            let b = P.perriBadge(device, now: now)
            XCTAssertEqual(b?.kind, a?.kind, full.id)
            XCTAssertEqual(b?.text, a?.text, full.id)
            XCTAssertEqual(b?.accessibilityLabel, a?.accessibilityLabel, full.id)
            XCTAssertEqual(b?.isMuted, a?.isMuted, full.id)
            if a != nil { badges += 1 }
        }
        XCTAssertGreaterThanOrEqual(badges, 4)
    }

    func testTheConflictsBadgeIsStillThere() throws {
        for (full, device) in try pairs() {
            XCTAssertEqual(device.conflicts, full.conflicts, full.id)
            guard full.conflicts else { continue }
            let a = P.conflictsBadge(full, timeZone: chicago)
            let b = P.conflictsBadge(device, timeZone: chicago)
            XCTAssertEqual(b.text, a.text, full.id)
            XCTAssertEqual(b.accessibilityLabel, a.accessibilityLabel, full.id)
        }
    }

    func testTheReasonARowCannotBeMergedIsTheSame() throws {
        for (full, device) in try pairs() {
            for queue in [false, true] {
                XCTAssertEqual(P.mergeReadiness(device, queueSupported: queue),
                               P.mergeReadiness(full, queueSupported: queue), full.id)
                let a = P.mergeButton(full, queueSupported: queue)
                let b = P.mergeButton(device, queueSupported: queue)
                XCTAssertEqual(b?.state, a?.state, full.id)
                XCTAssertEqual(b?.title, a?.title, full.id)
                XCTAssertEqual(b?.reason, a?.reason, full.id)
                XCTAssertEqual(b?.isQueue, a?.isQueue, full.id)
            }
        }
    }

    func testAHiddenOwnerDecodesWithoutATagOrName() throws {
        let hidden = try XCTUnwrap(try Self.rows("changes-device-rows.json").first { $0.number == 11 })
        // "owned" is a kind this build decodes leniently.
        XCTAssertEqual(hidden.owner.kind, .unknown)
        XCTAssertNil(hidden.owner.tag)
        XCTAssertNil(hidden.owner.name)
        XCTAssertNil(hidden.baseRef)
        XCTAssertTrue(hidden.checks.failingNames.isEmpty)
        XCTAssertNil(hidden.told)
        XCTAssertFalse(hidden.pill)
    }
}
