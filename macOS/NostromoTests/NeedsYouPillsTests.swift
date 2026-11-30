import XCTest
import AppKit
import NostromoKit

// The sidebar's two "needs you" markers.
//
// A focus row used to show ONE red count for everything that wanted the operator. It now separates what
// STOPS an agent from what merely WAITS:
//   * BLOCKING (an approval is pending, the agent is stopped until the operator decides): a red filled
//     square in slot 2 of the row's marker cluster, and a red highlight on the whole row;
//   * WAITING (nothing is stalled, something wants the operator: tracker items, Mother holds, flags): a
//     yellow filled triangle in slot 3, and no row highlight;
//   * an open decision is in neither (it keeps the purple attention dot).
// The cluster is three fixed 14 pt slots from x = 6 (slot 1, blue, is the activity mark); each mark is 8 pt and
// only ever shows or hides, so no marker moves when another clears and the name never shifts. The count is not
// drawn: it lives in each marker's tooltip and spoken label. A regular (dynamic) row is one line
// (`Theme.navItemHeight`); a built-in keeps its second line and its own count pill (`Theme.navItemSubtitleHeight`).
// Nothing here reads the clock.
//
// (This file kept its name from the pill era, so the project file and the CI shard list need no change.)
//
// Sections: the classification of every `NeedsYouReason` (a table that is the single source for the
// counting tests too), the projection of the counts onto a row's badge, the real row (markers, highlight,
// fixed slots, heights, clicks, accessibility, built-ins) and the contrast of every colour pair.
//
// Mutations caught here are named in a comment above the test that catches them ("Mutation: ...").

// MARK: - Shared helpers

private struct RGBA {
    var r: Double, g: Double, b: Double, a: Double
}

private func rgba(_ color: NSColor) throws -> RGBA {
    let c = try XCTUnwrap(color.usingColorSpace(.sRGB), "colour has no sRGB form")
    return RGBA(r: Double(c.redComponent), g: Double(c.greenComponent), b: Double(c.blueComponent), a: Double(c.alphaComponent))
}

/// `top` (with its own alpha) painted over `bottom`, as an opaque colour.
private func over(_ top: NSColor, _ bottom: NSColor) throws -> NSColor {
    let t = try rgba(top), b = try rgba(bottom)
    func mix(_ x: Double, _ y: Double) -> CGFloat { CGFloat(x * t.a + y * (1 - t.a)) }
    return NSColor(srgbRed: mix(t.r, b.r), green: mix(t.g, b.g), blue: mix(t.b, b.b), alpha: 1)
}

private func luminance(_ color: NSColor) throws -> Double {
    let c = try rgba(color)
    func lin(_ v: Double) -> Double { v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
    return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG contrast ratio of two opaque colours.
private func contrast(_ a: NSColor, _ b: NSColor) throws -> Double {
    let la = try luminance(a), lb = try luminance(b)
    return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)
}

private func assertSameColor(_ actual: NSColor?, _ expected: NSColor, _ message: String = "",
                             file: StaticString = #filePath, line: UInt = #line) throws {
    let got = try rgba(try XCTUnwrap(actual, "colour is nil. \(message)", file: file, line: line))
    let want = try rgba(expected)
    XCTAssertEqual(got.r, want.r, accuracy: 0.005, "red. \(message)", file: file, line: line)
    XCTAssertEqual(got.g, want.g, accuracy: 0.005, "green. \(message)", file: file, line: line)
    XCTAssertEqual(got.b, want.b, accuracy: 0.005, "blue. \(message)", file: file, line: line)
    XCTAssertEqual(got.a, want.a, accuracy: 0.005, "alpha. \(message)", file: file, line: line)
}

private func assertSameRect(_ a: NSRect, _ b: NSRect, _ message: @autoclosure () -> String,
                            file: StaticString = #filePath, line: UInt = #line) {
    XCTAssertEqual(a.origin.x, b.origin.x, accuracy: 0.01, "x: \(message())", file: file, line: line)
    XCTAssertEqual(a.origin.y, b.origin.y, accuracy: 0.01, "y: \(message())", file: file, line: line)
    XCTAssertEqual(a.size.width, b.size.width, accuracy: 0.01, "width: \(message())", file: file, line: line)
    XCTAssertEqual(a.size.height, b.size.height, accuracy: 0.01, "height: \(message())", file: file, line: line)
}

/// What a counts struct says once zero entries are ignored (a zero is the same as no entry).
private func nonZero(_ counts: NeedsYouCounts) -> NeedsYouCounts {
    NeedsYouCounts(blocking: counts.blocking.filter { $0.value > 0 }, waiting: counts.waiting.filter { $0.value > 0 })
}

// MARK: - Classification

/// One row per kind of reason: where it must land, and how much it adds to the blocking pill.
private struct ReasonCase {
    let name: String
    let reason: NeedsYouReason
    let expected: NeedsYouClass
    var blockingWeight = 1
}

/// The single source for the classification tests: `needsYouClass(of:)` and `needsYouCounts(from:)` are both
/// checked against it, so a reason that moves class fails in several places at once.
private enum ReasonTable {
    static let rows: [ReasonCase] = [
        ReasonCase(name: "approvalPending(1)", reason: .approvalPending(1), expected: .blocking),
        ReasonCase(name: "approvalPending(3)", reason: .approvalPending(3), expected: .blocking, blockingWeight: 3),
        // A producer never raises a zero, but if it did the request still blocks: at least one.
        ReasonCase(name: "approvalPending(0)", reason: .approvalPending(0), expected: .blocking, blockingWeight: 1),

        ReasonCase(name: "trackerWaiting", reason: .trackerWaiting, expected: .waiting),
        ReasonCase(name: "motherHold(gatesExhausted)", reason: .motherHold(.gatesExhausted), expected: .waiting),
        ReasonCase(name: "motherHold(reviewHold)", reason: .motherHold(.reviewHold), expected: .waiting),
        ReasonCase(name: "motherHold(decision)", reason: .motherHold(.decision), expected: .waiting),
        ReasonCase(name: "motherAwaiting", reason: .motherAwaiting, expected: .waiting),
        ReasonCase(name: "motherAttention(progressStalled)", reason: .motherAttention(.progressStalled), expected: .waiting),
        ReasonCase(name: "motherAttention(burnAhead)", reason: .motherAttention(.burnAhead), expected: .waiting),
        ReasonCase(name: "motherAttention(gatesIncomplete)", reason: .motherAttention(.gatesIncomplete), expected: .waiting),
        ReasonCase(name: "motherAttention(decisionAwaiting)", reason: .motherAttention(.decisionAwaiting), expected: .waiting),
        ReasonCase(name: "motherAttention(unknown)", reason: .motherAttention(.unknown("x")), expected: .waiting),
        ReasonCase(name: "other(x)", reason: .other("x"), expected: .waiting),
        // One of the user's open PRs needs them: waiting, never blocking.
        ReasonCase(name: "prAttention(458)", reason: .prAttention(number: 458), expected: .waiting),

        // Open decisions keep the purple attention dot and are in neither pill.
        ReasonCase(name: "decisionOpen", reason: .decisionOpen, expected: .excluded),
    ]

    /// Exhaustive on purpose: adding a `NeedsYouReason` case stops this compiling until the table is revisited.
    static func kind(_ reason: NeedsYouReason) -> String {
        switch reason {
        case .motherHold: return "motherHold"
        case .motherAwaiting: return "motherAwaiting"
        case .motherAttention: return "motherAttention"
        case .decisionOpen: return "decisionOpen"
        case .approvalPending: return "approvalPending"
        case .trackerWaiting: return "trackerWaiting"
        case .prAttention: return "prAttention"
        case .other: return "other"
        }
    }

    static let allKinds: Set<String> = [
        "motherHold", "motherAwaiting", "motherAttention", "decisionOpen", "approvalPending", "trackerWaiting", "prAttention", "other",
    ]
}

final class NeedsYouClassificationTests: XCTestCase {

    private func item(_ reason: NeedsYouReason, _ source: NeedsYouSource = .focus("cody-1"), id: String = "t:1") -> NeedsYouItem {
        NeedsYouItem(id: id, source: source, reason: reason)
    }

    private func counts(_ items: [NeedsYouItem]) -> NeedsYouCounts {
        SidebarBadgeModel.needsYouCounts(from: NeedsYouSnapshot(items: items))
    }

    // MARK: The table

    func testTheTableCoversEveryKindOfReason() {
        XCTAssertEqual(Set(ReasonTable.rows.map { ReasonTable.kind($0.reason) }), ReasonTable.allKinds)
        // and every nested kind: all hold kinds and every attention reason
        for name in ["motherHold(gatesExhausted)", "motherHold(reviewHold)", "motherHold(decision)",
                     "motherAttention(progressStalled)", "motherAttention(burnAhead)",
                     "motherAttention(gatesIncomplete)", "motherAttention(decisionAwaiting)",
                     "motherAttention(unknown)"] {
            XCTAssertTrue(ReasonTable.rows.contains { $0.name == name }, "missing \(name)")
        }
    }

    func testEveryReasonLandsInExactlyItsClass() {
        for row in ReasonTable.rows {
            XCTAssertEqual(SidebarBadgeModel.needsYouClass(of: row.reason), row.expected, row.name)
        }
    }

    func testAPendingApprovalIsTheOnlyThingThatBlocks() {
        let blocking = ReasonTable.rows.filter { SidebarBadgeModel.needsYouClass(of: $0.reason) == .blocking }
        XCTAssertFalse(blocking.isEmpty)
        for row in blocking {
            guard case .approvalPending = row.reason else {
                XCTFail("\(row.name) must not block: only a pending approval stops an agent")
                continue
            }
        }
        for row in ReasonTable.rows {
            if case .approvalPending = row.reason {
                XCTAssertEqual(SidebarBadgeModel.needsYouClass(of: row.reason), .blocking, "\(row.name) stops an agent")
            }
        }
    }

    func testTrackerAndMotherReasonsWaitWithoutBlocking() {
        let reasons: [NeedsYouReason] = [.trackerWaiting, .motherAwaiting, .motherHold(.gatesExhausted), .motherHold(.reviewHold),
                                         .motherHold(.decision), .motherAttention(.burnAhead), .other("anything")]
        for reason in reasons {
            XCTAssertEqual(SidebarBadgeModel.needsYouClass(of: reason), .waiting, "\(reason)")
        }
    }

    func testAnOpenDecisionIsInNeitherMarker() {
        XCTAssertEqual(SidebarBadgeModel.needsYouClass(of: .decisionOpen), .excluded)
        XCTAssertEqual(nonZero(counts([item(.decisionOpen)])), NeedsYouCounts())
    }

    // MARK: Counting agrees with the table

    func testEachReasonOnItsOwnCountsWhereTheTableSaysAndNowhereElse() {
        for row in ReasonTable.rows {
            let got = nonZero(counts([item(row.reason)]))
            let want: NeedsYouCounts
            switch row.expected {
            case .blocking: want = NeedsYouCounts(blocking: ["cody-1": row.blockingWeight], waiting: [:])
            case .waiting: want = NeedsYouCounts(blocking: [:], waiting: ["cody-1": 1])
            case .excluded: want = NeedsYouCounts()
            }
            XCTAssertEqual(got, want, row.name)
        }
    }

    func testEveryReasonOnOneFocusSumsPerTheTable() {
        let items = ReasonTable.rows.enumerated().map { i, row in item(row.reason, id: "t:\(i)") }
        let got = nonZero(counts(items))
        let blocking = ReasonTable.rows.filter { $0.expected == .blocking }.reduce(0) { $0 + $1.blockingWeight }
        let waiting = ReasonTable.rows.filter { $0.expected == .waiting }.count
        XCTAssertEqual(got.blocking, ["cody-1": blocking])
        XCTAssertEqual(got.waiting, ["cody-1": waiting])
    }

    // MARK: Counting rules

    func testOnlyItemsAboutAFocusCount() {
        let items = [
            item(.approvalPending(2), .motherJob("j1"), id: "t:1"),
            item(.trackerWaiting, .motherJob("j1"), id: "t:2"),
            item(.approvalPending(1), .app, id: "t:3"),
            item(.motherAwaiting, .app, id: "t:4"),
        ]
        XCTAssertEqual(counts(items), NeedsYouCounts())
    }

    func testAPendingApprovalCountsItsWeightAndTwoApprovalsAddUp() {
        XCTAssertEqual(nonZero(counts([item(.approvalPending(3))])).blocking, ["cody-1": 3])
        XCTAssertEqual(nonZero(counts([item(.approvalPending(1), id: "t:1"), item(.approvalPending(1), id: "t:2")])).blocking,
                       ["cody-1": 2])
        XCTAssertEqual(nonZero(counts([item(.approvalPending(3), id: "t:1"), item(.approvalPending(1), id: "t:2")])).blocking,
                       ["cody-1": 4])
    }

    func testAFocusWithBothKindsGetsBothCounts() {
        let got = counts([
            item(.approvalPending(1), id: "t:1"), item(.approvalPending(1), id: "t:2"),
            item(.trackerWaiting, id: "t:3"), item(.motherHold(.reviewHold), id: "t:4"), item(.other("x"), id: "t:5"),
            item(.decisionOpen, id: "t:6"),
        ])
        XCTAssertEqual(nonZero(got), NeedsYouCounts(blocking: ["cody-1": 2], waiting: ["cody-1": 3]))
    }

    func testTwoFocusesAreCountedIndependently() {
        let got = counts([
            item(.approvalPending(1), .focus("cody-1"), id: "t:1"),
            item(.trackerWaiting, .focus("cody-1"), id: "t:2"),
            item(.trackerWaiting, .focus("perri-1"), id: "t:3"),
            item(.trackerWaiting, .focus("perri-1"), id: "t:4"),
            item(.approvalPending(1), .focus("fred"), id: "t:5"),
        ])
        XCTAssertEqual(nonZero(got), NeedsYouCounts(
            blocking: ["cody-1": 1, "fred": 1],
            waiting: ["cody-1": 1, "perri-1": 2]))
    }

    func testAnEmptySnapshotHasNoCounts() {
        let got = SidebarBadgeModel.needsYouCounts(from: .empty)
        XCTAssertTrue(got.blocking.isEmpty)
        XCTAssertTrue(got.waiting.isEmpty)
        XCTAssertEqual(got, NeedsYouCounts())
    }
}

// MARK: - Badge projection

final class NeedsYouBadgeProjectionTests: XCTestCase {

    private func own(_ pill: String? = "12", detail: String? = "Next: Eng sync", level: FocusBadge.Level = .attention,
                     label: String = "Fred, 12 unread") -> FocusBadge {
        FocusBadge(pill: pill, detail: detail, level: level, accessibilityLabel: label)
    }

    // MARK: The phrase

    func testThePhraseReadsBlockingFirstAndIsSingularOrPlural() {
        let cases: [(Int, Int, String?)] = [
            (0, 0, nil),
            (1, 0, "1 approval blocking"),
            (2, 0, "2 approvals blocking"),
            (0, 1, "1 item waiting"),
            (0, 7, "7 items waiting"),
            (1, 1, "1 approval blocking, 1 item waiting"),
            (2, 7, "2 approvals blocking, 7 items waiting"),
        ]
        for (blocking, waiting, phrase) in cases {
            XCTAssertEqual(FocusBadge.needsYouPhrase(blocking: blocking, waiting: waiting), phrase, "\(blocking)/\(waiting)")
        }
    }

    func testANeedsYouBadgeCarriesNoPillOrLineAndReadsAsItsPhrase() {
        let both = FocusBadge.needsYou(blocking: 2, waiting: 7)
        XCTAssertNil(both.pill)
        XCTAssertNil(both.detail)
        XCTAssertEqual(both.blocking, 2)
        XCTAssertEqual(both.waiting, 7)
        XCTAssertEqual(both.level, .needsYouNow)
        XCTAssertEqual(both.accessibilityLabel, "2 approvals blocking, 7 items waiting")

        let waitingOnly = FocusBadge.needsYou(blocking: 0, waiting: 3)
        XCTAssertEqual(waitingOnly.level, .info, "nothing is stalled")
        XCTAssertEqual(waitingOnly.accessibilityLabel, "3 items waiting")
        XCTAssertEqual(waitingOnly.blocking, 0)
        XCTAssertEqual(waitingOnly.waiting, 3)
    }

    func testAnOrdinaryBadgeHasNoNeedsYouCounts() {
        let badge = FocusBadge(pill: "1", accessibilityLabel: "x")
        XCTAssertEqual(badge.blocking, 0)
        XCTAssertEqual(badge.waiting, 0)
    }

    // MARK: The registry's projection

    func testTheOwnPillAndLineSurviveAndTheCountsRideAlongInTheLabel() {
        var reg = FocusBadgeRegistry()
        reg.publish(tag: "fred", sourceKey: "fred", badge: own())
        reg.publish(tag: "fred", sourceKey: "needs-you", badge: .needsYou(blocking: 2, waiting: 7))

        let badge = reg.badge(for: "fred")

        XCTAssertEqual(badge?.pill, "12", "the needs-you pills never replace the row's own pill")
        XCTAssertEqual(badge?.detail, "Next: Eng sync")
        XCTAssertEqual(badge?.blocking, 2)
        XCTAssertEqual(badge?.waiting, 7)
        XCTAssertEqual(badge?.level, .needsYouNow)
        XCTAssertEqual(badge?.accessibilityLabel, "Fred, 12 unread, 2 approvals blocking, 7 items waiting")
    }

    func testCountsAreSummedAcrossSourcesForATag() {
        var reg = FocusBadgeRegistry()
        reg.publish(tag: "cody-1", sourceKey: "needs-you-a", badge: .needsYou(blocking: 1, waiting: 2))
        reg.publish(tag: "cody-1", sourceKey: "needs-you-b", badge: .needsYou(blocking: 2, waiting: 3))
        reg.publish(tag: "perri-1", sourceKey: "needs-you-a", badge: .needsYou(blocking: 0, waiting: 4))

        XCTAssertEqual(reg.badge(for: "cody-1")?.blocking, 3)
        XCTAssertEqual(reg.badge(for: "cody-1")?.waiting, 5)
        XCTAssertEqual(reg.badge(for: "perri-1")?.blocking, 0)
        XCTAssertEqual(reg.badge(for: "perri-1")?.waiting, 4)
    }

    func testATagWithOnlyNeedsYouCountsHasNoPillNoLineAndTheSpokenCounts() {
        var reg = FocusBadgeRegistry()
        reg.publish(tag: "cody-1", sourceKey: "needs-you", badge: .needsYou(blocking: 2, waiting: 7))
        let badge = reg.badge(for: "cody-1")
        XCTAssertNil(badge?.pill)
        XCTAssertNil(badge?.detail)
        XCTAssertEqual(badge?.accessibilityLabel, "2 approvals blocking, 7 items waiting")
        XCTAssertEqual(badge?.level, .needsYouNow)
    }

    func testTheLevelRankingBlockingThenAttentionThenInfo() {
        // (own badge level or nil, blocking, waiting) -> projected level
        let cases: [(FocusBadge.Level?, Int, Int, FocusBadge.Level)] = [
            (.info, 0, 5, .info),
            (.attention, 0, 5, .attention),
            (.info, 1, 0, .needsYouNow),
            (.attention, 1, 5, .needsYouNow),
            (nil, 0, 5, .info),
            (nil, 3, 0, .needsYouNow),
            (nil, 3, 5, .needsYouNow),
        ]
        for (ownLevel, blocking, waiting, expected) in cases {
            var reg = FocusBadgeRegistry()
            if let ownLevel { reg.publish(tag: "t", sourceKey: "own", badge: own(level: ownLevel)) }
            reg.publish(tag: "t", sourceKey: "needs-you", badge: .needsYou(blocking: blocking, waiting: waiting))
            XCTAssertEqual(reg.badge(for: "t")?.level, expected,
                           "own \(String(describing: ownLevel)), blocking \(blocking), waiting \(waiting)")
        }
    }

    func testWaitingAloneNeverRaisesTheLevelAboveTheOwnBadges() {
        var reg = FocusBadgeRegistry()
        reg.publish(tag: "t", sourceKey: "own", badge: own(level: .info))
        reg.publish(tag: "t", sourceKey: "needs-you", badge: .needsYou(blocking: 0, waiting: 9))
        XCTAssertEqual(reg.badge(for: "t")?.level, .info)
    }

    func testAttentionTagsStayTheOwnAttentionLevelOnly() {
        var reg = FocusBadgeRegistry()
        reg.publish(tag: "blocked", sourceKey: "needs-you", badge: .needsYou(blocking: 2, waiting: 0))
        reg.publish(tag: "waits", sourceKey: "needs-you", badge: .needsYou(blocking: 0, waiting: 2))
        XCTAssertTrue(reg.attentionTags.isEmpty, "the purple dot is not driven by the needs-you pills")

        reg.publish(tag: "fred", sourceKey: "fred", badge: own(level: .attention))
        reg.publish(tag: "fred", sourceKey: "needs-you", badge: .needsYou(blocking: 1, waiting: 1))
        XCTAssertEqual(reg.attentionTags, ["fred"])

        reg.publish(tag: "teri", sourceKey: "teri", badge: own(level: .info))
        reg.publish(tag: "teri", sourceKey: "needs-you", badge: .needsYou(blocking: 1, waiting: 1))
        XCTAssertEqual(reg.attentionTags, ["fred"])
    }

    func testClearingTheNeedsYouSourceRestoresTheOwnBadgeAlone() {
        var reg = FocusBadgeRegistry()
        reg.publish(tag: "fred", sourceKey: "fred", badge: own())
        reg.publish(tag: "fred", sourceKey: "needs-you", badge: .needsYou(blocking: 2, waiting: 7))
        reg.publish(tag: "fred", sourceKey: "needs-you", badge: nil)
        let badge = reg.badge(for: "fred")
        XCTAssertEqual(badge?.blocking, 0)
        XCTAssertEqual(badge?.waiting, 0)
        XCTAssertEqual(badge?.level, .attention)
        XCTAssertEqual(badge?.accessibilityLabel, "Fred, 12 unread")
    }

    // MARK: The model

    func testTheModelPublishesChangesAndClearsEachTagOnItsOwn() {
        var model = SidebarBadgeModel()
        model.setNeedsYou(NeedsYouCounts(blocking: ["cody-1": 1, "perri-1": 3], waiting: ["cody-1": 4, "teri-1": 2]))
        XCTAssertEqual(model.badge(for: "cody-1")?.blocking, 1)
        XCTAssertEqual(model.badge(for: "cody-1")?.waiting, 4)
        XCTAssertEqual(model.badge(for: "perri-1")?.blocking, 3)
        XCTAssertEqual(model.badge(for: "perri-1")?.waiting, 0)
        XCTAssertEqual(model.badge(for: "perri-1")?.level, .needsYouNow)
        XCTAssertEqual(model.badge(for: "teri-1")?.blocking, 0)
        XCTAssertEqual(model.badge(for: "teri-1")?.waiting, 2)
        XCTAssertEqual(model.badge(for: "teri-1")?.level, .info)

        model.setNeedsYou(NeedsYouCounts(blocking: ["cody-1": 2], waiting: [:]))
        XCTAssertEqual(model.badge(for: "cody-1")?.blocking, 2)
        XCTAssertEqual(model.badge(for: "cody-1")?.waiting, 0, "a tag that lost its waiting count loses that pill")
        XCTAssertNil(model.badge(for: "perri-1"))
        XCTAssertNil(model.badge(for: "teri-1"))

        model.setNeedsYou(NeedsYouCounts())
        XCTAssertNil(model.badge(for: "cody-1"))
    }

    func testAZeroCountIsTheSameAsNoCount() {
        var model = SidebarBadgeModel()
        model.setNeedsYou(NeedsYouCounts(blocking: ["cody-1": 0], waiting: ["cody-1": 0, "perri-1": 2]))
        XCTAssertNil(model.badge(for: "cody-1"))
        XCTAssertEqual(model.badge(for: "perri-1")?.waiting, 2)
    }

    func testTheDecisionDotsTagsAreUntouchedByEitherMarker() {
        var model = SidebarBadgeModel()
        model.setNeedsYou(NeedsYouCounts(blocking: ["cody-1": 1], waiting: ["cody-1": 2]))
        XCTAssertEqual(model.combinedAttentionTags(storeTags: ["cody-1"]), ["cody-1"])
        XCTAssertEqual(model.combinedAttentionTags(storeTags: []), [])
        XCTAssertEqual(model.badge(for: "cody-1")?.blocking, 1)
    }

    func testASnapshotGoesThroughTheModelToTheRightPills() {
        let snapshot = NeedsYouSnapshot(items: [
            NeedsYouItem(id: "approvals:a", source: .focus("cody-1"), reason: .approvalPending(1)),
            NeedsYouItem(id: "approvals:b", source: .focus("cody-1"), reason: .approvalPending(1)),
            NeedsYouItem(id: "tracker:a", source: .focus("cody-1"), reason: .trackerWaiting),
            NeedsYouItem(id: "decisions:cody-1", source: .focus("cody-1"), reason: .decisionOpen),
            NeedsYouItem(id: "tracker:b", source: .focus("perri-1"), reason: .trackerWaiting),
        ])
        var model = SidebarBadgeModel()
        model.setNeedsYou(SidebarBadgeModel.needsYouCounts(from: snapshot))
        XCTAssertEqual(model.badge(for: "cody-1")?.blocking, 2)
        XCTAssertEqual(model.badge(for: "cody-1")?.waiting, 1)
        XCTAssertEqual(model.badge(for: "perri-1")?.blocking, 0)
        XCTAssertEqual(model.badge(for: "perri-1")?.waiting, 1)
    }
}

// MARK: - The row

/// Retired with the count pills, because the behaviour they pinned no longer exists: the pill's fit, 99+ width
/// and padding, its collapse as a row narrows, its second-line placement and right alignment, a built-in's
/// second-line text giving way to it, and the digits' ink being drawn whole inside it. The markers draw no
/// digits (the count is in the tooltip and the spoken label) and live in fixed slots at the row's leading edge,
/// so none of those failure modes is left to test. What replaces them is below, each with the mutation it guards.
final class NeedsYouPillsRowTests: XCTestCase {

    private static let longBranch = "feature/sidebar-blocking-vs-waiting-badges"
    private static let longLabel = "A very long focus label that cannot possibly fit in a narrow sidebar row"

    /// Literal on purpose: the product's numbers (`6 + 14 * slot + 3`, 8 pt marks), so a change to the cluster
    /// constants fails here instead of silently moving every expectation with it.
    private static let expectedSlotX: [CGFloat] = [9, 23, 37]
    private static let expectedHitX: [CGFloat] = [6, 20, 34]

    private var windows: [NSWindow] = []

    override func tearDown() {
        windows.forEach { $0.close() }
        windows = []
        super.tearDown()
    }

    private static func dynamicFocus(agent: String = "cody") -> Focus {
        Focus(id: "11111111-aaaa", agentTag: agent, projectPath: "/Users/hammer/Code/nostromo", isBuiltIn: false, org: "Carefeed")
    }

    private func builtIn(_ tag: String) -> Focus { Focus.builtIns.first { $0.agentTag == tag }! }

    /// A row hosted pinned as `TabBarView` pins one (required width and height, leading and top to its container)
    /// in an off-screen window, so the layout is the real one at any width. A dynamic row is one line
    /// (`Theme.navItemHeight`); a built-in keeps its second line (`Theme.navItemSubtitleHeight`).
    private func makeItem(focus: Focus? = nil, label: String = "Cody in Nostromo", branch: String = "main",
                          width: CGFloat = Theme.sidebarWidth, indented: Bool = false) -> NavTabItem {
        let item = NavTabItem(focus: focus ?? Self.dynamicFocus(), label: label, secondary: branch, indented: indented)
        let height = item.focus.isBuiltIn ? Theme.navItemSubtitleHeight : Theme.navItemHeight
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: width, height: height + 20),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        windows.append(window)
        let host = NSView(frame: NSRect(x: 0, y: 0, width: width, height: height + 20))
        window.contentView = host
        item.translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(item)
        NSLayoutConstraint.activate([
            item.leadingAnchor.constraint(equalTo: host.leadingAnchor),
            item.topAnchor.constraint(equalTo: host.topAnchor),
            item.widthAnchor.constraint(equalToConstant: width),
            item.heightAnchor.constraint(equalToConstant: height),
        ])
        host.layoutSubtreeIfNeeded()
        return item
    }

    private func relayout(_ item: NavTabItem) {
        (item.superview ?? item).layoutSubtreeIfNeeded()
    }

    private func apply(_ item: NavTabItem, blocking: Int = 0, waiting: Int = 0) {
        if blocking == 0 && waiting == 0 {
            item.setBadge(nil)
        } else {
            item.setBadge(FocusBadge.needsYou(blocking: blocking, waiting: waiting))
        }
        relayout(item)
    }

    private func inBounds(_ rect: NSRect, of item: NavTabItem) -> Bool {
        item.bounds.insetBy(dx: -0.5, dy: -0.5).contains(rect)
    }

    /// Same place and size; y gets half a point of slack for pixel rounding of centred constraints.
    private func assertSameSlot(_ a: NSRect, _ b: NSRect, _ message: @autoclosure () -> String,
                                file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(a.minX, b.minX, accuracy: 0.01, "x: \(message())", file: file, line: line)
        XCTAssertEqual(a.minY, b.minY, accuracy: 0.51, "y: \(message())", file: file, line: line)
        XCTAssertEqual(a.width, b.width, accuracy: 0.01, "width: \(message())", file: file, line: line)
        XCTAssertEqual(a.height, b.height, accuracy: 0.01, "height: \(message())", file: file, line: line)
    }

    private func allViews(in view: NSView) -> [NSView] {
        view.subviews.flatMap { [$0] + allViews(in: $0) }
    }

    // MARK: What each situation shows

    func testApprovalsOnlyShowsTheRedMarkerAndHighlightsTheRow() throws {
        let item = makeItem()
        apply(item, blocking: 2)

        XCTAssertEqual(item.blockingPillText, "2")
        XCTAssertNil(item.waitingPillText)
        XCTAssertNil(item.pillText, "the needs-you markers are never the row's own pill")
        XCTAssertNotNil(item.blockingMarkerFrame)
        XCTAssertNil(item.waitingMarkerFrame)
        XCTAssertTrue(item.showsBlockingHighlight)
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: false, isBlocking: true))
    }

    func testTrackerOnlyShowsTheYellowMarkerAndNoHighlight() throws {
        let item = makeItem()
        apply(item, waiting: 7)

        XCTAssertEqual(item.waitingPillText, "7")
        XCTAssertNil(item.blockingPillText)
        XCTAssertNil(item.pillText)
        XCTAssertNotNil(item.waitingMarkerFrame)
        XCTAssertNil(item.blockingMarkerFrame)
        XCTAssertFalse(item.showsBlockingHighlight, "nothing is stalled: the row is not highlighted")
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: false, isBlocking: false))
        XCTAssertNil(item.highlight.fill)
        XCTAssertTrue(item.highlight.bars.isEmpty)
    }

    func testBothShowBothMarkersRedLeftOfYellowAndTheRowIsHighlighted() throws {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)

        XCTAssertEqual(item.blockingPillText, "2")
        XCTAssertEqual(item.waitingPillText, "7")
        let blocking = try XCTUnwrap(item.blockingMarkerFrame), waiting = try XCTUnwrap(item.waitingMarkerFrame)
        XCTAssertLessThan(blocking.maxX, waiting.minX, "red sits left of yellow, not overlapping")
        XCTAssertTrue(item.showsBlockingHighlight)
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: false, isBlocking: true))
    }

    func testClearingTheBadgeTakesBothMarkersAndTheHighlightAway() {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)
        apply(item)

        XCTAssertNil(item.blockingPillText)
        XCTAssertNil(item.waitingPillText)
        XCTAssertNil(item.blockingMarkerFrame)
        XCTAssertNil(item.waitingMarkerFrame)
        XCTAssertNil(item.blockingMarkerHitFrame)
        XCTAssertNil(item.waitingMarkerHitFrame)
        XCTAssertNil(item.blockingMarkerToolTip)
        XCTAssertNil(item.waitingMarkerToolTip)
        XCTAssertNil(item.blockingMarkerAccessibilityLabel)
        XCTAssertNil(item.waitingMarkerAccessibilityLabel)
        XCTAssertFalse(item.showsBlockingHighlight)
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: false, isBlocking: false))
    }

    func testEachMarkerGoesAwayOnItsOwnWhenItsCountDrops() {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)
        apply(item, blocking: 0, waiting: 7)
        XCTAssertNil(item.blockingMarkerFrame)
        XCTAssertNotNil(item.waitingMarkerFrame)
        XCTAssertFalse(item.showsBlockingHighlight)
        apply(item, blocking: 3, waiting: 0)
        XCTAssertNotNil(item.blockingMarkerFrame)
        XCTAssertNil(item.waitingMarkerFrame)
        XCTAssertTrue(item.showsBlockingHighlight)
    }

    func testTheCountTextCapsAt99Plus() {
        let cases: [(Int, String)] = [(1, "1"), (9, "9"), (12, "12"), (99, "99"), (100, "99+"), (150, "99+"), (12345, "99+")]
        for (count, text) in cases {
            let blocking = makeItem()
            apply(blocking, blocking: count)
            XCTAssertEqual(blocking.blockingPillText, text, "blocking \(count)")
            let waiting = makeItem()
            apply(waiting, waiting: count)
            XCTAssertEqual(waiting.waitingPillText, text, "waiting \(count)")
        }
    }

    func testTheCountsFlowFromTheModelThroughTheBadgeToTheRow() {
        var model = SidebarBadgeModel()
        model.setNeedsYou(NeedsYouCounts(blocking: ["cody-1": 2], waiting: ["cody-1": 7]))
        let item = makeItem()
        item.setBadge(model.badge(for: "cody-1"))
        relayout(item)
        XCTAssertEqual(item.blockingPillText, "2")
        XCTAssertEqual(item.waitingPillText, "7")
        XCTAssertNotNil(item.blockingMarkerFrame)
        XCTAssertNotNil(item.waitingMarkerFrame)
        XCTAssertEqual(item.accessibilityLabel(), "2 approvals blocking, 7 items waiting")

        model.setNeedsYou(NeedsYouCounts())
        item.setBadge(model.badge(for: "cody-1"))
        relayout(item)
        XCTAssertNil(item.blockingMarkerFrame)
        XCTAssertNil(item.waitingMarkerFrame)
    }

    // MARK: The shapes

    // Mutation: both markers draw the same outline (yellow made a square too), so colour alone tells them apart.
    func testTheTwoMarkersDifferInShapeNotOnlyInColour() {
        let item = makeItem()
        apply(item, blocking: 1, waiting: 1)
        XCTAssertTrue(item.markerShapesDiffer, "red is a square and yellow a triangle: never colour alone")
    }

    // MARK: Tooltips and spoken labels

    // Mutation: a tooltip that drops the count, or says "1 approvals" (no singular).
    func testTheBlockingMarkerTooltipAndLabelCarryTheCountAndSaySoAgentIsStopped() {
        let cases: [(Int, String)] = [
            (1, "1 approval blocking"),
            (2, "2 approvals blocking"),
            (12, "12 approvals blocking"),
        ]
        for (count, phrase) in cases {
            let item = makeItem()
            apply(item, blocking: count)
            XCTAssertEqual(item.blockingMarkerToolTip, phrase + ": the agent is stopped until you decide")
            XCTAssertEqual(item.blockingMarkerAccessibilityLabel, phrase)
            XCTAssertNil(item.waitingMarkerToolTip)
            XCTAssertNil(item.waitingMarkerAccessibilityLabel)
        }
    }

    // Mutation: the yellow marker's tooltip claims something is stalled, or says "1 items".
    func testTheWaitingMarkerTooltipAndLabelCarryTheCountAndSayNothingIsStalled() {
        let cases: [(Int, String)] = [
            (1, "1 item waiting"),
            (2, "2 items waiting"),
            (7, "7 items waiting"),
        ]
        for (count, phrase) in cases {
            let item = makeItem()
            apply(item, waiting: count)
            XCTAssertEqual(item.waitingMarkerToolTip, phrase + " for you: nothing is stalled")
            XCTAssertEqual(item.waitingMarkerAccessibilityLabel, phrase)
            XCTAssertNil(item.blockingMarkerToolTip)
            XCTAssertNil(item.blockingMarkerAccessibilityLabel)
        }
    }

    // Mutation: each marker speaks the combined phrase (both counts) instead of its own.
    func testWithBothShownEachMarkerNamesOnlyItsOwnCount() {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)
        XCTAssertEqual(item.blockingMarkerAccessibilityLabel, "2 approvals blocking")
        XCTAssertEqual(item.waitingMarkerAccessibilityLabel, "7 items waiting")
        XCTAssertEqual(item.blockingMarkerToolTip, "2 approvals blocking: the agent is stopped until you decide")
        XCTAssertEqual(item.waitingMarkerToolTip, "7 items waiting for you: nothing is stalled")
    }

    // MARK: Accessibility of the row

    func testTheRowReadsTheCountsAndNeverSaysNeedsYouNow() {
        let cases: [(Int, Int, String)] = [
            (2, 0, "2 approvals blocking"),
            (1, 0, "1 approval blocking"),
            (0, 7, "7 items waiting"),
            (0, 1, "1 item waiting"),
            (2, 7, "2 approvals blocking, 7 items waiting"),
        ]
        for (blocking, waiting, words) in cases {
            let item = makeItem()
            apply(item, blocking: blocking, waiting: waiting)
            XCTAssertEqual(item.accessibilityLabel(), words)
            XCTAssertFalse((item.accessibilityLabel() ?? "").contains("needs you now"))
            XCTAssertTrue(item.isAccessibilityElement())
        }
    }

    func testAnOwnAttentionBadgeStillAppendsNeedsYourAttention() {
        var reg = FocusBadgeRegistry()
        reg.publish(tag: "mother", sourceKey: "mother",
                    badge: FocusBadge(pill: "1", detail: "1 awaiting", level: .attention, accessibilityLabel: "Mother, 1 awaiting"))
        reg.publish(tag: "mother", sourceKey: "needs-you", badge: .needsYou(blocking: 0, waiting: 3))
        let item = makeItem(focus: builtIn("mother"))
        item.setBadge(reg.badge(for: "mother"))
        XCTAssertEqual(item.accessibilityLabel(), "Mother, 1 awaiting, 3 items waiting, needs your attention")
    }

    func testClearingTheBadgeRemovesTheSpokenCounts() {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)
        apply(item)
        XCTAssertFalse((item.accessibilityLabel() ?? "").contains("blocking"))
        XCTAssertFalse((item.accessibilityLabel() ?? "").contains("waiting"))
    }

    // MARK: Row highlight

    func testTheFourHighlightStatesAreExactlyAsSpecified() throws {
        let none = NavRowHighlight.style(isActive: false, isBlocking: false)
        XCTAssertNil(none.fill)
        XCTAssertTrue(none.bars.isEmpty)

        let active = NavRowHighlight.style(isActive: true, isBlocking: false)
        try assertSameColor(active.fill, Theme.cornflower.withAlphaComponent(0.12), "active fill")
        XCTAssertEqual(active.bars.count, 1)
        try assertSameColor(active.bars.first, Theme.cornflower, "active bar")

        let blocking = NavRowHighlight.style(isActive: false, isBlocking: true)
        try assertSameColor(blocking.fill, Theme.blockingRowFill, "blocking fill")
        XCTAssertEqual(blocking.bars.count, 1)
        try assertSameColor(blocking.bars.first, Theme.needsYouNow, "blocking bar")

        let both = NavRowHighlight.style(isActive: true, isBlocking: true)
        try assertSameColor(both.fill, Theme.blockingRowFill, "red fill wins when active and blocked")
        XCTAssertEqual(both.bars.count, 2, "active keeps its bar and blocking adds a second one")
        try assertSameColor(both.bars.first, Theme.cornflower, "left bar stays the active cornflower")
        try assertSameColor(both.bars.last, Theme.needsYouNow, "second bar is the blocking red")
    }

    func testTheFourHighlightStatesAreDistinguishable() throws {
        func signature(_ h: NavRowHighlight) throws -> String {
            func text(_ c: NSColor) throws -> String {
                let v = try rgba(c)
                return String(format: "%.3f/%.3f/%.3f/%.3f", v.r, v.g, v.b, v.a)
            }
            let fill = try h.fill.map(text) ?? "none"
            let bars = try h.bars.map(text).joined(separator: ",")
            return fill + " | " + bars
        }
        var seen = Set<String>()
        for active in [false, true] {
            for blocking in [false, true] {
                seen.insert(try signature(NavRowHighlight.style(isActive: active, isBlocking: blocking)))
            }
        }
        XCTAssertEqual(seen.count, 4, "no two of selected / blocked / both / neither may look alike")
    }

    func testTheRowsHighlightIsTheStyleOfItsTwoIndependentInputs() {
        for active in [false, true] {
            for blocked in [false, true] {
                let want = NavRowHighlight.style(isActive: active, isBlocking: blocked)

                let activeFirst = makeItem()
                activeFirst.isActive = active
                apply(activeFirst, blocking: blocked ? 2 : 0, waiting: 5)
                XCTAssertEqual(activeFirst.highlight, want, "active \(active), blocked \(blocked), active set first")
                XCTAssertEqual(activeFirst.showsBlockingHighlight, blocked)

                let badgeFirst = makeItem()
                apply(badgeFirst, blocking: blocked ? 2 : 0, waiting: 5)
                badgeFirst.isActive = active
                XCTAssertEqual(badgeFirst.highlight, want, "active \(active), blocked \(blocked), badge set first")
            }
        }
    }

    func testSelectingOrClearingNeverLosesTheOtherHalfOfTheHighlight() {
        let item = makeItem()
        apply(item, blocking: 1)
        item.isActive = true
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: true, isBlocking: true))
        apply(item)
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: true, isBlocking: false), "still selected")
        apply(item, blocking: 1)
        item.isActive = false
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: false, isBlocking: true), "still blocked")
    }

    func testWaitingAloneNeverHighlightsASelectedOrUnselectedRow() {
        for active in [false, true] {
            let item = makeItem()
            item.isActive = active
            apply(item, waiting: 7)
            XCTAssertFalse(item.showsBlockingHighlight)
            XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: active, isBlocking: false))
        }
    }

    // MARK: No layout shift: the fixed marker slots

    private struct Combo {
        let activity: Bool
        let blocking: Bool
        let waiting: Bool
        var name: String { "activity \(activity), red \(blocking), yellow \(waiting)" }
    }

    /// All eight combinations of (activity, blocking, waiting).
    private static let combos: [Combo] = (0..<8).map { Combo(activity: $0 & 1 != 0, blocking: $0 & 2 != 0, waiting: $0 & 4 != 0) }

    private func set(_ combo: Combo, on item: NavTabItem) {
        item.setActivity(combo.activity ? .unread(count: 2) : .none)
        item.setBadge(combo.blocking || combo.waiting
                      ? FocusBadge.needsYou(blocking: combo.blocking ? 2 : 0, waiting: combo.waiting ? 7 : 0) : nil)
        relayout(item)
    }

    private func assertSlotsAreFixed(_ item: NavTabItem, _ combo: Combo, baselineLabel: NSRect, _ context: String,
                                     file: StaticString = #filePath, line: UInt = #line) throws {
        let at = "\(combo.name), \(context)"
        let slots = item.markerSlotFrames
        XCTAssertEqual(slots.count, 3, "three slots: \(at)", file: file, line: line)
        guard slots.count == 3 else { return }
        for (index, slot) in slots.enumerated() {
            XCTAssertEqual(slot.minX, Self.expectedSlotX[index], accuracy: 0.01, "slot \(index + 1) x = 6 + 14 * \(index) + 3: \(at)", file: file, line: line)
            XCTAssertEqual(slot.width, 8, accuracy: 0.01, "slot \(index + 1) is 8 pt wide: \(at)", file: file, line: line)
            XCTAssertEqual(slot.height, 8, accuracy: 0.01, "slot \(index + 1) is 8 pt tall: \(at)", file: file, line: line)
            XCTAssertEqual(slot.midY, item.labelFrame.midY, accuracy: 0.51, "slot \(index + 1) is on the name's line: \(at)", file: file, line: line)
        }
        // A shown mark is exactly in its slot; a hidden one has no frame (and its slot is not reused).
        if combo.activity {
            assertSameSlot(try XCTUnwrap(item.activityMarkFrame, "activity mark shows: \(at)", file: file, line: line), slots[0], "activity mark: \(at)", file: file, line: line)
        } else {
            XCTAssertNil(item.activityMarkFrame, "activity mark hidden: \(at)", file: file, line: line)
        }
        if combo.blocking {
            assertSameSlot(try XCTUnwrap(item.blockingMarkerFrame, "red marker shows: \(at)", file: file, line: line), slots[1], "red marker: \(at)", file: file, line: line)
            let hit = try XCTUnwrap(item.blockingMarkerHitFrame, at, file: file, line: line)
            XCTAssertEqual(hit.minX, Self.expectedHitX[1], accuracy: 0.01, "red click target x: \(at)", file: file, line: line)
        } else {
            XCTAssertNil(item.blockingMarkerFrame, "red marker hidden: \(at)", file: file, line: line)
        }
        if combo.waiting {
            assertSameSlot(try XCTUnwrap(item.waitingMarkerFrame, "yellow marker shows: \(at)", file: file, line: line), slots[2], "yellow marker: \(at)", file: file, line: line)
            let hit = try XCTUnwrap(item.waitingMarkerHitFrame, at, file: file, line: line)
            XCTAssertEqual(hit.minX, Self.expectedHitX[2], accuracy: 0.01, "yellow click target x: \(at)", file: file, line: line)
        } else {
            XCTAssertNil(item.waitingMarkerFrame, "yellow marker hidden: \(at)", file: file, line: line)
        }
        assertSameRect(item.labelFrame, baselineLabel, "the name did not move: \(at)", file: file, line: line)
    }

    // Mutation: a marker positioned by how many other markers are visible (e.g. the yellow one slides into
    // slot 2 when red clears, or the name's leading depends on the shown count), so one marker shifts when
    // another clears.
    func testMarkerSlotsAreIdenticalInAllEightCombinationsSelectedOrNotNarrowOrWideIndentedOrNot() throws {
        for isBuiltIn in [false, true] {
            for width in [CGFloat(180), 320] {
                for indented in [false, true] {
                    for active in [false, true] {
                        func fresh() -> NavTabItem {
                            let item = isBuiltIn ? makeItem(focus: builtIn("perri"), label: "Perri", branch: "owner/repo#12", width: width, indented: indented)
                                                 : makeItem(width: width, indented: indented)
                            item.isActive = active
                            relayout(item)
                            return item
                        }
                        let context = "built-in \(isBuiltIn), \(Int(width)) pt, indented \(indented), selected \(active)"
                        let baselineLabel = fresh().labelFrame

                        // Each combination on a fresh row...
                        for combo in Self.combos {
                            let item = fresh()
                            set(combo, on: item)
                            try assertSlotsAreFixed(item, combo, baselineLabel: baselineLabel, "fresh row, \(context)")
                        }
                        // ...and walked through on ONE row in an order where every marker clears and returns,
                        // so a layout that remembers its last state would show.
                        let item = fresh()
                        for index in [7, 0, 5, 2, 6, 1, 4, 3, 7, 3, 0] {
                            let combo = Self.combos[index]
                            set(combo, on: item)
                            try assertSlotsAreFixed(item, combo, baselineLabel: baselineLabel, "one row walked through, \(context)")
                        }
                    }
                }
            }
        }
    }

    // Mutation: the click target is positioned from the shape's count-dependent frame, or a marker stays shown at 0.
    func testMarkersStayInsideTheRowAtEveryWidthTheSidebarCanBe() throws {
        for width in stride(from: CGFloat(320), through: 140, by: -20) {
            for indented in [false, true] {
                let item = makeItem(width: width, indented: indented)
                apply(item, blocking: 150, waiting: 150)
                let at = "\(Int(width)) pt, indented \(indented)"
                for frame in [item.blockingMarkerFrame, item.waitingMarkerFrame, item.blockingMarkerHitFrame, item.waitingMarkerHitFrame] {
                    XCTAssertTrue(inBounds(try XCTUnwrap(frame, at), of: item), "inside the row: \(at)")
                }
            }
        }
    }

    // Mutation: a count pill (NeedsYouPillView) is reintroduced as a subview on the row.
    func testNoCountPillViewExistsOnARowWhateverItsState() {
        for combo in Self.combos {
            for focus in [Optional<Focus>.none, Optional(builtIn("fred"))] {
                let item = makeItem(focus: focus)
                set(combo, on: item)
                let names = allViews(in: item).map { String(describing: type(of: $0)) }
                XCTAssertFalse(names.contains { $0.contains("NeedsYouPill") },
                               "a count pill view is on the row (\(combo.name), built-in \(focus != nil)): \(names)")
            }
        }
        // And the markers are not the row's own pill either.
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)
        XCTAssertNil(item.pillFrame)
        XCTAssertNil(item.pillText)
    }

    // MARK: No layout shift: height and name

    private struct Decoration {
        var name: String
        var environments: [String] = []
        var attention = false
    }

    private let decorations: [Decoration] = [
        Decoration(name: "plain"),
        Decoration(name: "environment tag", environments: ["production"]),
        Decoration(name: "attention dot", attention: true),
        Decoration(name: "environment tag and attention dot", environments: ["production"], attention: true),
    ]

    // Mutation: the row's height depends on its summary / branch / PR text (the old `secondary != nil ? subtitle : item`).
    func testADynamicRowIsNavItemHeightWithAndWithoutMarkersSummaryOrPR() {
        let texts = ["", "main", Self.longBranch, "owner/repo#12 \u{00B7} Wiring the sidebar \u{00B7} PR 4242 waiting on review"]
        for width in [Theme.sidebarWidth, 180, 320] {
            for text in texts {
                let baseline = makeItem(branch: text, width: width)
                XCTAssertEqual(baseline.frame.height, Theme.navItemHeight, "no markers, text \(text.prefix(12)), \(Int(width)) pt")
                let fitting = baseline.fittingSize.height
                let states: [(String, Int, Int)] = [
                    ("red only", 2, 0), ("yellow only", 0, 7), ("both", 2, 7), ("both, three digits", 150, 150),
                ]
                for (name, blocking, waiting) in states {
                    for decoration in decorations {
                        let item = makeItem(branch: text, width: width)
                        item.environments = decoration.environments
                        item.needsAttention = decoration.attention
                        apply(item, blocking: blocking, waiting: waiting)
                        let at = "\(name), \(decoration.name), text \(text.prefix(12)), \(Int(width)) pt"
                        XCTAssertEqual(item.frame.height, Theme.navItemHeight, at)
                        XCTAssertEqual(item.fittingSize.height, fitting, at)
                    }
                }
                // And the same row going from markers back to none.
                let item = makeItem(branch: text, width: width)
                apply(item, blocking: 2, waiting: 7)
                apply(item)
                XCTAssertEqual(item.frame.height, Theme.navItemHeight)
                XCTAssertEqual(item.fittingSize.height, fitting)
            }
        }
    }

    // Mutation: a built-in loses its second line (its height collapses to the one-line height) or a marker adds to it.
    func testABuiltInRowIsStillTheSubtitleHeightWithAndWithoutMarkers() {
        for tag in ["fred", "mother", "perri", "teri"] {
            let baseline = makeItem(focus: builtIn(tag), label: tag.capitalized, branch: "owner/repo#12")
            XCTAssertEqual(baseline.frame.height, Theme.navItemSubtitleHeight, tag)
            let fitting = baseline.fittingSize.height
            for (blocking, waiting) in [(2, 0), (0, 7), (2, 7), (150, 150)] {
                let item = makeItem(focus: builtIn(tag), label: tag.capitalized, branch: "owner/repo#12")
                apply(item, blocking: blocking, waiting: waiting)
                XCTAssertEqual(item.frame.height, Theme.navItemSubtitleHeight, "\(tag) \(blocking)/\(waiting)")
                XCTAssertEqual(item.fittingSize.height, fitting, "\(tag) \(blocking)/\(waiting)")
            }
        }
        XCTAssertGreaterThan(Theme.navItemSubtitleHeight, Theme.navItemHeight, "the built-in's second line is real height")
    }

    func testTheTitleNeverMovesWhateverTheMarkersSay() {
        let states: [(String, Int, Int)] = [
            ("red", 2, 0), ("yellow", 0, 7), ("both", 2, 7), ("red 12", 12, 0),
            ("red 99+", 150, 0), ("both 99+", 150, 150),
        ]
        for width in [Theme.sidebarWidth, 180, 320] {
            for indented in [false, true] {
                for label in ["Cody in Nostromo", Self.longLabel] {
                    for decoration in decorations {
                        let baseline = makeItem(label: label, width: width, indented: indented)
                        baseline.environments = decoration.environments
                        baseline.needsAttention = decoration.attention
                        relayout(baseline)
                        for (name, blocking, waiting) in states {
                            let item = makeItem(label: label, width: width, indented: indented)
                            item.environments = decoration.environments
                            item.needsAttention = decoration.attention
                            apply(item, blocking: blocking, waiting: waiting)
                            assertSameRect(item.labelFrame, baseline.labelFrame,
                                           "title with \(name), \(decoration.name), \(Int(width)) pt, indented \(indented)")
                        }
                    }
                }
            }
        }
    }

    func testChangingTheCountsOnOneRowNeverMovesTheTitleOrTheMarkers() throws {
        for label in ["Cody in Nostromo", Self.longLabel] {
            let item = makeItem(label: label)
            apply(item, blocking: 2)
            let title = item.labelFrame
            let marker = try XCTUnwrap(item.blockingMarkerFrame)
            for count in [12, 99, 150, 2] {
                apply(item, blocking: count)
                assertSameRect(item.labelFrame, title, "blocking \(count)")
                assertSameRect(try XCTUnwrap(item.blockingMarkerFrame), marker, "red marker at \(count)")
            }
            apply(item, blocking: 150, waiting: 150)
            assertSameRect(item.labelFrame, title, "both markers")
            assertSameRect(try XCTUnwrap(item.blockingMarkerFrame), marker, "red marker with yellow beside it")
            apply(item)
            assertSameRect(item.labelFrame, title, "no markers")
        }
    }

    func testTheMarkersStayPutWhenTheTitleLinesDecorationsChange() throws {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)
        let blocking = try XCTUnwrap(item.blockingMarkerFrame), waiting = try XCTUnwrap(item.waitingMarkerFrame)

        item.environments = ["production"]
        item.needsAttention = true
        relayout(item)

        assertSameRect(try XCTUnwrap(item.blockingMarkerFrame), blocking, "red marker with an environment tag and the dot")
        assertSameRect(try XCTUnwrap(item.waitingMarkerFrame), waiting, "yellow marker with an environment tag and the dot")
    }

    // MARK: What is actually drawn

    private func assertDrawn(_ item: NavTabItem, active: Bool, blocking: Bool, _ context: String,
                             file: StaticString = #filePath, line: UInt = #line) throws {
        let want = NavRowHighlight.style(isActive: active, isBlocking: blocking)
        let fill = try XCTUnwrap(item.drawnFill, "the row has no layer fill: \(context)", file: file, line: line)
        if let wantFill = want.fill {
            try assertSameColor(NSColor(cgColor: fill), wantFill, "row fill: \(context)", file: file, line: line)
            XCTAssertGreaterThan(fill.alpha, 0.1, "the fill is visible: \(context)", file: file, line: line)
        } else {
            XCTAssertEqual(fill.alpha, 0, accuracy: 0.001, "no fill: \(context)", file: file, line: line)
        }
        let bars = item.drawnBars
        XCTAssertEqual(bars.count, 2, file: file, line: line)
        for (index, bar) in bars.enumerated() {
            if index < want.bars.count {
                XCTAssertFalse(bar.isHidden, "bar \(index) is shown: \(context)", file: file, line: line)
                try assertSameColor(bar.color.flatMap { NSColor(cgColor: $0) }, want.bars[index], "bar \(index): \(context)",
                                    file: file, line: line)
            } else {
                XCTAssertTrue(bar.isHidden, "bar \(index) is hidden: \(context)", file: file, line: line)
            }
        }
    }

    // Mutation: the blocking fill is no longer applied to the row layer (red marker only, no row highlight).
    func testTheHighlightIsActuallyDrawnInAllFourStatesInLightAndDark() throws {
        for name in [NSAppearance.Name.aqua, .darkAqua] {
            let item = makeItem()
            item.appearance = try XCTUnwrap(NSAppearance(named: name))
            let context = name.rawValue

            item.isActive = false; apply(item)
            try assertDrawn(item, active: false, blocking: false, "none, \(context)")

            item.isActive = true
            try assertDrawn(item, active: true, blocking: false, "active, \(context)")

            apply(item, blocking: 2)
            try assertDrawn(item, active: true, blocking: true, "active + blocking, \(context)")

            item.isActive = false
            try assertDrawn(item, active: false, blocking: true, "blocking, \(context)")

            apply(item)
            try assertDrawn(item, active: false, blocking: false, "cleared again, \(context)")
        }
    }

    func testWaitingAloneDrawsNoHighlightSelectedOrNot() throws {
        let item = makeItem()
        apply(item, waiting: 7)
        try assertDrawn(item, active: false, blocking: false, "waiting only")
        item.isActive = true
        try assertDrawn(item, active: true, blocking: false, "waiting only, selected")
        XCTAssertEqual(item.drawnBars.filter { !$0.isHidden }.count, 1, "only the active bar")
    }

    func testTheRedFillAndBarAreTheBlockingRedAndTheActiveBarIsTheFirst() throws {
        let item = makeItem()
        item.isActive = true
        apply(item, blocking: 1)
        let bars = item.drawnBars
        try assertSameColor(bars[0].color.flatMap { NSColor(cgColor: $0) }, Theme.cornflower, "first bar")
        try assertSameColor(bars[1].color.flatMap { NSColor(cgColor: $0) }, Theme.needsYouNow, "second bar")
        try assertSameColor(item.drawnFill.flatMap { NSColor(cgColor: $0) }, Theme.blockingRowFill, "fill")
    }

    // MARK: A regular row has no second line

    // Mutation: a dynamic row draws its summary / branch / PR on a second line again.
    func testARegularRowHasNoSecondLineWhateverItsTextOrCounts() {
        for (blockingCount, waitingCount) in [(0, 0), (2, 0), (0, 7), (2, 7)] {
            for branch in ["main", Self.longBranch, ""] {
                let item = makeItem(branch: branch)
                apply(item, blocking: blockingCount, waiting: waitingCount)
                let at = "blocking \(blockingCount), waiting \(waitingCount), branch \(branch.prefix(12))"
                XCTAssertNil(item.secondaryText, at)
                XCTAssertNil(item.secondaryFrame, at)
                XCTAssertFalse(item.secondaryVisible, at)
            }
        }
    }

    func testARegularRowsSecondaryTextIsItsTooltipAndAccessibilityHelp() {
        for branch in ["main", Self.longBranch] {
            for (blockingCount, waitingCount) in [(0, 0), (2, 7)] {
                let item = makeItem(branch: branch)
                apply(item, blocking: blockingCount, waiting: waitingCount)
                XCTAssertEqual(item.toolTip, branch, "tooltip, blocking \(blockingCount), waiting \(waitingCount)")
                XCTAssertEqual(item.accessibilityHelp(), branch, "accessibility help, blocking \(blockingCount), waiting \(waitingCount)")
            }
        }
        let empty = makeItem(branch: "")
        XCTAssertNil(empty.toolTip, "no text, no tooltip")
    }

    func testARegularRowIsAnAccessibilityElementWithItsBranchEvenWithNoBadge() {
        for branch in ["main", Self.longBranch] {
            for (blockingCount, waitingCount) in [(0, 0), (2, 0), (0, 7), (2, 7), (0, 0)] {
                let item = makeItem(label: "Cody in Nostromo", branch: branch)
                apply(item, blocking: blockingCount, waiting: waitingCount)
                let at = "blocking \(blockingCount), waiting \(waitingCount)"
                XCTAssertTrue(item.isAccessibilityElement(), "reachable: \(at)")
                XCTAssertEqual(item.accessibilityHelp(), branch, "branch is the help: \(at)")
                let spoken = item.accessibilityLabel() ?? ""
                if blockingCount == 0 && waitingCount == 0 {
                    XCTAssertEqual(spoken, "Cody in Nostromo", "the name when there is no badge")
                } else {
                    XCTAssertEqual(spoken, FocusBadge.needsYou(blocking: blockingCount, waiting: waitingCount).accessibilityLabel, at)
                }
            }
        }
    }

    func testABuiltInRowWithNoBadgeIsStillNotAnElement() {
        let item = makeItem(focus: builtIn("mother"), label: "Mother", branch: "idle")
        apply(item)
        XCTAssertFalse(item.isAccessibilityElement())
        XCTAssertNil(item.accessibilityLabel())
    }

    // MARK: Clicks

    func testEachMarkerRoutesItsOwnClickAndNeverTheRowsOrTheOthers() {
        let item = makeItem()
        var row = 0, own = 0, blocking = 0, waiting = 0
        item.onTap = { row += 1 }
        item.onBadgeTap = { own += 1 }
        item.onBlockingMarkerTap = { blocking += 1 }
        item.onWaitingMarkerTap = { waiting += 1 }

        item.simulateBlockingMarkerClick()
        XCTAssertEqual([row, own, blocking, waiting], [0, 0, 1, 0])
        item.simulateWaitingMarkerClick()
        XCTAssertEqual([row, own, blocking, waiting], [0, 0, 1, 1])
        item.simulatePillClick()
        XCTAssertEqual([row, own, blocking, waiting], [0, 1, 1, 1], "the own pill still goes to onBadgeTap")
        item.simulateRowClick()
        XCTAssertEqual([row, own, blocking, waiting], [1, 1, 1, 1])
    }

    // Mutation: the red marker's click is wired to the yellow handler (or the reverse).
    func testAMarkerClickFallsBackToTheRowsTapWhenItHasNoHandlerOfItsOwn() {
        let item = makeItem()
        var row = 0
        item.onTap = { row += 1 }
        item.simulateBlockingMarkerClick()
        XCTAssertEqual(row, 1)
        item.simulateWaitingMarkerClick()
        XCTAssertEqual(row, 2)

        var blocking = 0
        item.onBlockingMarkerTap = { blocking += 1 }
        item.simulateWaitingMarkerClick()
        XCTAssertEqual(row, 3, "setting one marker's handler does not capture the other's clicks")
        item.simulateBlockingMarkerClick()
        XCTAssertEqual([row, blocking], [3, 1])
    }

    private func click(at pointInItem: NSPoint, on item: NavTabItem) throws -> NSEvent {
        let window = try XCTUnwrap(item.window)
        return try XCTUnwrap(NSEvent.mouseEvent(
            with: .leftMouseDown, location: item.convert(pointInItem, to: nil), modifierFlags: [], timestamp: 0,
            windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
    }

    private func center(_ r: NSRect) -> NSPoint { NSPoint(x: r.midX, y: r.midY) }

    // Mutation: the click target shrinks to the 8 pt shape (or to less than the row's height).
    func testEachMarkersClickTargetIsAtLeastFourteenWideAsTallAsTheRowAndHoldsTheShape() throws {
        for indented in [false, true] {
            let item = makeItem(indented: indented)
            apply(item, blocking: 2, waiting: 7)
            for (name, hit, shape) in [("red", item.blockingMarkerHitFrame, item.blockingMarkerFrame),
                                       ("yellow", item.waitingMarkerHitFrame, item.waitingMarkerFrame)] {
                let target = try XCTUnwrap(hit, name), mark = try XCTUnwrap(shape, name)
                XCTAssertGreaterThanOrEqual(target.width, 14 - 0.01, "\(name) target is 14 pt wide")
                XCTAssertEqual(target.height, item.bounds.height, accuracy: 0.01, "\(name) target is as tall as the row")
                XCTAssertTrue(target.insetBy(dx: -0.01, dy: -0.01).contains(mark), "\(name) target holds the 8 pt shape")
            }
        }
    }

    func testTheRowRecognizerStandsDownForAClickAnywhereInEitherMarkersTargetButNotElsewhere() throws {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)
        let blockingHit = try XCTUnwrap(item.blockingMarkerHitFrame), waitingHit = try XCTUnwrap(item.waitingMarkerHitFrame)
        let recognizer = NSClickGestureRecognizer()

        for (name, hit) in [("red", blockingHit), ("yellow", waitingHit)] {
            // The middle, and the corners of the padded target: it is as tall as the row, not just the shape.
            for point in [center(hit), NSPoint(x: hit.minX + 1, y: hit.minY + 1), NSPoint(x: hit.maxX - 1, y: hit.maxY - 1)] {
                XCTAssertFalse(item.gestureRecognizer(recognizer, shouldAttemptToRecognizeWith: try click(at: point, on: item)),
                               "a click on the \(name) marker's target (\(point)) is the marker's, not the row's")
            }
        }

        let title = try click(at: NSPoint(x: item.labelFrame.minX + 4, y: item.labelFrame.midY), on: item)
        XCTAssertTrue(item.gestureRecognizer(recognizer, shouldAttemptToRecognizeWith: title), "the name is the row's")
        let activitySlot = try click(at: center(item.activitySlotFrame), on: item)
        XCTAssertTrue(item.gestureRecognizer(recognizer, shouldAttemptToRecognizeWith: activitySlot), "the activity slot is the row's")
    }

    func testTheRowRecognizerTakesEveryClickOnceTheMarkersAreGone() throws {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)
        let blocking = try XCTUnwrap(item.blockingMarkerHitFrame), waiting = try XCTUnwrap(item.waitingMarkerHitFrame)
        apply(item)
        let recognizer = NSClickGestureRecognizer()
        for frame in [blocking, waiting] {
            XCTAssertTrue(item.gestureRecognizer(recognizer, shouldAttemptToRecognizeWith: try click(at: center(frame), on: item)))
        }
    }

    // MARK: Built-ins keep their own pill and second line

    func testABuiltInKeepsItsOwnPillAndSecondLineAndGainsTheMarkersInTheCluster() throws {
        let item = makeItem(focus: builtIn("fred"), label: "Fred")
        item.setBadge(FocusBadge(pill: "12", detail: "Next: Eng sync", level: .needsYouNow,
                                 accessibilityLabel: "Fred, 12 unread, 2 approvals blocking", blocking: 2))
        relayout(item)

        XCTAssertEqual(item.pillText, "12")
        XCTAssertEqual(item.blockingPillText, "2")
        XCTAssertNil(item.waitingPillText)
        XCTAssertEqual(item.secondaryText, "Next: Eng sync", "the built-in keeps its own second line text")
        XCTAssertTrue(item.secondaryVisible)
        XCTAssertEqual(item.frame.height, Theme.navItemSubtitleHeight)
        let own = try XCTUnwrap(item.pillFrame), marker = try XCTUnwrap(item.blockingMarkerFrame)
        let second = try XCTUnwrap(item.secondaryFrame)
        XCTAssertEqual(own.midY, item.labelFrame.midY, accuracy: 0.51, "the own pill stays on the title line")
        XCTAssertEqual(marker.midY, item.labelFrame.midY, accuracy: 0.51, "the marker is on the title line, in the cluster")
        XCTAssertLessThan(second.midY, item.labelFrame.midY, "the second line is below the title")
        XCTAssertFalse(own.intersects(marker))
        XCTAssertLessThan(marker.maxX, item.labelFrame.minX, "the cluster is left of the name")
        XCTAssertTrue(item.showsBlockingHighlight)
    }

    // Mutation: a marker appearing reflows a built-in's second line (e.g. it is inset by the markers shown).
    func testABuiltInsSecondLineNeverMovesWhenMarkersComeAndGo() throws {
        for branch in ["main", Self.longBranch] {
            let item = makeItem(focus: builtIn("perri"), label: "Perri", branch: branch)
            let before = try XCTUnwrap(item.secondaryFrame)
            for (blocking, waiting) in [(2, 0), (0, 7), (2, 7), (150, 150)] {
                apply(item, blocking: blocking, waiting: waiting)
                assertSameRect(try XCTUnwrap(item.secondaryFrame), before, "second line with \(blocking)/\(waiting), branch \(branch.prefix(12))")
                XCTAssertEqual(item.secondaryText, branch)
            }
            apply(item)
            assertSameRect(try XCTUnwrap(item.secondaryFrame), before, "second line after the markers went away")
        }
    }

    func testTheOwnPillIsExactlyWhereItWasWithoutTheNeedsYouMarkers() throws {
        for tag in ["fred", "mother", "teri", "perri"] {
            let plain = makeItem(focus: builtIn(tag), label: tag.capitalized)
            plain.setBadge(FocusBadge(pill: "12", accessibilityLabel: "\(tag), 12"))
            relayout(plain)

            let busy = makeItem(focus: builtIn(tag), label: tag.capitalized)
            busy.setBadge(FocusBadge(pill: "12", level: .needsYouNow, accessibilityLabel: "\(tag), 12, 2 approvals blocking, 7 items waiting",
                                     blocking: 2, waiting: 7))
            relayout(busy)

            XCTAssertEqual(busy.pillText, "12", tag)
            assertSameRect(try XCTUnwrap(busy.pillFrame), try XCTUnwrap(plain.pillFrame), "own pill of \(tag)")
            assertSameRect(busy.labelFrame, plain.labelFrame, "title of \(tag)")
        }
    }

    func testABuiltInWithoutAnOwnBadgeStillGetsTheMarkersAndKeepsItsBaseLine() {
        let item = makeItem(focus: builtIn("perri"), label: "Perri", branch: "owner/repo#12")
        apply(item, blocking: 1, waiting: 3)
        XCTAssertNil(item.pillText)
        XCTAssertEqual(item.blockingPillText, "1")
        XCTAssertEqual(item.waitingPillText, "3")
        XCTAssertNotNil(item.blockingMarkerFrame)
        XCTAssertNotNil(item.waitingMarkerFrame)
        XCTAssertEqual(item.secondaryText, "owner/repo#12")

        apply(item)
        XCTAssertEqual(item.secondaryText, "owner/repo#12")
    }

    func testTheOwnPillOfABuiltInIsNeverTakenOverByTheNeedsYouCounts() {
        let item = makeItem(focus: builtIn("mother"), label: "Mother")
        item.setBadge(FocusBadge(pill: "5", detail: "5 running", accessibilityLabel: "Mother, 5 running"))
        XCTAssertEqual(item.pillText, "5")
        item.setBadge(FocusBadge(pill: "5", detail: "5 running", level: .needsYouNow,
                                 accessibilityLabel: "Mother, 5 running, 3 approvals blocking", blocking: 3))
        XCTAssertEqual(item.pillText, "5")
        XCTAssertEqual(item.blockingPillText, "3")
        XCTAssertNotNil(item.blockingMarkerFrame)
        item.setBadge(FocusBadge(pill: "5", detail: "5 running", accessibilityLabel: "Mother, 5 running"))
        XCTAssertEqual(item.pillText, "5")
        XCTAssertNil(item.blockingPillText)
        XCTAssertNil(item.blockingMarkerFrame)
    }
}

// MARK: - Contrast

/// The sidebar is always dark: its colours are fixed RGB, so a pair that reads in one appearance reads in
/// the other. Text-like pairs are pinned at WCAG AA (4.5:1), the markers as non-text elements (WCAG 1.4.11:
/// 3:1 for the red square, and the yellow triangle is held to the stricter 4.5:1), and every ratio is compared
/// across `.aqua` and `.darkAqua`. Backdrops: the bar, the selected row (cornflower 12% over the bar) and the
/// blocking row (`blockingRowFill`, needsYouNow 16% over the bar).
final class NeedsYouPillsContrastTests: XCTestCase {

    private static let aa = 4.5
    private static let nonText = 3.0

    private func backdrops() throws -> [(String, NSColor)] {
        let bar = Theme.bgBar
        return [
            ("the bar", bar),
            ("the selected row", try over(Theme.cornflower.withAlphaComponent(0.12), bar)),
            ("the blocking row", try over(Theme.blockingRowFill, bar)),
        ]
    }

    /// Every text-like pair the markers' yellow and the row's labels can meet, by name (4.5:1).
    private func ratios() throws -> [String: Double] {
        var result: [String: Double] = [:]
        for (name, backdrop) in try backdrops() {
            result["yellow marker on \(name)"] = try contrast(Theme.waitingPillText, backdrop)
        }
        let blockingBackdrop = try over(Theme.blockingRowFill, Theme.bgBar)
        result["selected label (white) on the blocking row"] = try contrast(.white, blockingBackdrop)
        result["repo label on the blocking row"] = try contrast(Theme.navRepoColor, blockingBackdrop)
        result["branch and nested label (muted) on the blocking row"] = try contrast(Theme.fgMuted, blockingBackdrop)
        return result
    }

    // Mutation: the yellow is dimmed (or the row fill brightened) until it falls under 4.5:1 on a backdrop.
    func testEveryPairMeetsAA() throws {
        for (name, ratio) in try ratios() {
            XCTAssertGreaterThanOrEqual(ratio, Self.aa, "\(name): \(ratio)")
        }
    }

    func testTheRatiosAreTheSameInLightAndDarkAppearances() throws {
        var perAppearance: [NSAppearance.Name: [String: Double]] = [:]
        for name in [NSAppearance.Name.aqua, .darkAqua] {
            let appearance = try XCTUnwrap(NSAppearance(named: name))
            var computed: [String: Double] = [:]
            var failure: Error?
            appearance.performAsCurrentDrawingAppearance {
                do { computed = try ratios() } catch { failure = error }
            }
            if let failure { throw failure }
            for (pair, ratio) in computed {
                XCTAssertGreaterThanOrEqual(ratio, Self.aa, "\(pair) under \(name.rawValue): \(ratio)")
            }
            perAppearance[name] = computed
        }
        let light = try XCTUnwrap(perAppearance[.aqua]), dark = try XCTUnwrap(perAppearance[.darkAqua])
        XCTAssertEqual(Set(light.keys), Set(dark.keys))
        for (pair, ratio) in light {
            XCTAssertEqual(ratio, try XCTUnwrap(dark[pair]), accuracy: 1e-9, "\(pair) differs between appearances")
        }
    }

    /// The red square (also the red leading bar, the same colour) on each backdrop, as drawn.
    private func nonTextRatios() throws -> [String: Double] {
        var result: [String: Double] = [:]
        // The red marker only shows while a row is blocked, and a blocked row always carries
        // `blockingRowFill` (active or not), so that fill is its only backdrop.
        let blockingBackdrop = try over(Theme.blockingRowFill, Theme.bgBar)
        result["red marker on the blocking row"] = try contrast(Theme.needsYouNow, blockingBackdrop)
        result["red leading bar on the blocking row"] = try contrast(Theme.needsYouNow, blockingBackdrop)
        result["red marker on the bar (before the fill lands)"] = try contrast(Theme.needsYouNow, Theme.bgBar)
        return result
    }

    // Mutation: the red is darkened below 3:1 on a backdrop (most likely the blocking row's own red fill).
    func testTheRedMarkerMeetsThreeToOneOnEveryBackdropInBothAppearances() throws {
        for name in [NSAppearance.Name.aqua, .darkAqua] {
            let appearance = try XCTUnwrap(NSAppearance(named: name))
            var computed: [String: Double] = [:]
            var failure: Error?
            appearance.performAsCurrentDrawingAppearance {
                do { computed = try nonTextRatios() } catch { failure = error }
            }
            if let failure { throw failure }
            XCTAssertEqual(computed.count, 3)
            for (pair, ratio) in computed {
                XCTAssertGreaterThanOrEqual(ratio, Self.nonText, "\(pair) under \(name.rawValue): \(ratio)")
            }
        }
    }

    func testTheBlockingFillIsTheRedAtAboutSixteenPercent() throws {
        let fill = try rgba(Theme.blockingRowFill), red = try rgba(Theme.needsYouNow)
        XCTAssertEqual(fill.a, 0.16, accuracy: 0.04)
        XCTAssertEqual(fill.r, red.r, accuracy: 0.01)
        XCTAssertEqual(fill.g, red.g, accuracy: 0.01)
        XCTAssertEqual(fill.b, red.b, accuracy: 0.01)
    }

    func testTheYellowIsNotTheBlockingRed() throws {
        let waiting = try rgba(Theme.waitingPillText), red = try rgba(Theme.needsYouNow)
        let distance = abs(waiting.r - red.r) + abs(waiting.g - red.g) + abs(waiting.b - red.b)
        XCTAssertGreaterThan(distance, 0.5, "the two markers must not read as the same class")
    }
}


// MARK: - Row height as TabBarView builds it

final class SidebarRowHeightThroughTabBarTests: XCTestCase {

    private func navItems(in v: NSView) -> [NavTabItem] {
        v.subviews.flatMap { ($0 as? NavTabItem).map { [$0] } ?? [] } + v.subviews.flatMap(navItems(in:))
    }

    // Mutation: TabBarView chooses a row's height from its secondary text (`secondary != nil`) instead of
    // `focus.isBuiltIn`, or applies the built-in height to every row.
    func testADynamicRowIsNavItemHeightAndABuiltInIsSubtitleHeightWhateverTheTextOrMarkers() {
        _ = NSApplication.shared
        let withText = Focus(id: "11111111-aaaa", agentTag: "cody", projectPath: "/Users/hammer/Code/nostromo",
                             isBuiltIn: false, org: "Carefeed", sessionSummary: "Wiring the sidebar")
        let noText = Focus(id: "22222222-bbbb", agentTag: "cody", projectPath: nil, isBuiltIn: false, org: "Carefeed")
        let focuses = Focus.builtIns + [withText, noText]
        let rows = buildNavRows(focuses)
        let secondaries: [String?] = rows.compactMap { if case .focus(_, _, let s, _) = $0 { return s } else { return nil } }
        XCTAssertTrue(secondaries.contains(""), "the fixture has a row with no text")
        XCTAssertTrue(secondaries.contains { $0?.contains("Wiring the sidebar") == true }, "and a row with a summary")

        let tabBar = TabBarView(frame: NSRect(x: 0, y: 0, width: Theme.sidebarWidth, height: 900))
        let window = NSWindow(contentRect: tabBar.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window.contentView = tabBar
        defer { window.close() }
        tabBar.setFocuses(focuses)
        tabBar.layoutSubtreeIfNeeded()

        let items = navItems(in: tabBar)
        XCTAssertEqual(items.filter { !$0.focus.isBuiltIn }.count, 2)
        XCTAssertEqual(items.filter { $0.focus.isBuiltIn }.count, Focus.builtIns.count)
        var titleFrames: [Int: [NSRect]] = [:]
        var slotFrames: [Int: [[NSRect]]] = [:]
        for (blockingCount, waitingCount) in [(0, 0), (2, 0), (0, 7), (2, 7)] {
            for (index, item) in items.enumerated() {
                item.setBadge(blockingCount == 0 && waitingCount == 0 ? nil
                              : FocusBadge.needsYou(blocking: blockingCount, waiting: waitingCount))
                tabBar.layoutSubtreeIfNeeded()
                XCTAssertEqual(item.frame.height, item.focus.isBuiltIn ? Theme.navItemSubtitleHeight : Theme.navItemHeight,
                               "row \(index) (\(item.focus.id)), blocking \(blockingCount), waiting \(waitingCount)")
                titleFrames[index, default: []].append(item.labelFrame)
                slotFrames[index, default: []].append(item.markerSlotFrames)
            }
        }
        for (index, frames) in titleFrames {
            XCTAssertEqual(Set(frames.map { "\($0)" }).count, 1, "title frame is identical across states, row \(index): \(frames)")
        }
        for (index, frames) in slotFrames {
            XCTAssertEqual(Set(frames.map { "\($0)" }).count, 1, "marker slots are identical across states, row \(index): \(frames)")
        }
    }
}
