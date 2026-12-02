import XCTest
import AppKit
import NostromoKit

// The sidebar's "needs you" bars.
//
// A focus row separates what STOPS an agent from what merely WAITS, and from which row is selected, with three
// fixed 3 pt full-height bars down its leading edge (x = 0, 3, 6):
//   * ACTIVE (selected): a cornflower bar in slot 0;
//   * BLOCKING (an approval is pending, the agent is stopped until the operator decides): a red bar in slot 1,
//     and a red fill on the whole row (active or not);
//   * WAITING (nothing is stalled, something wants the operator: tracker items, Mother holds, flags): an amber
//     bar in slot 2, and no fill;
//   * an open decision is in none of them (it keeps the purple attention dot).
// A bar's place depends only on its slot, never on which others show; the bars overlay the leading inset, so
// the name (at `NavTabItem.nameLeading`, plus the child indent) never shifts and the height never changes. The
// count is not drawn: it lives in the row's tooltip and spoken label. A regular (dynamic) row is one line
// (`Theme.navItemHeight`); a built-in keeps its second line (`Theme.navItemSubtitleHeight`) and its own pill.
// Nothing here reads the clock.
//
// (This file kept its name from the pill era, so the project file and the CI shard list need no change.)
//
// Sections: the classification of every `NeedsYouReason` (a table that is the single source for the
// counting tests too), the projection of the counts onto a row's badge, the real row (bars, fill, fixed slots,
// heights, clicks, tooltip and accessibility, built-ins) and the contrast of every bar on every backdrop.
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

    func testAnOpenDecisionIsInNeitherBar() {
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

/// The row's needs-you look is three fixed 3 pt full-height bars down its leading edge (slot 0, x = 0: blue,
/// active; slot 1, x = 3: red, blocking; slot 2, x = 6: amber, waiting), plus a fill that is red only when
/// blocked (else cornflower 12% when active, else none, and never anything for waiting). A bar's place depends
/// only on its slot: an absent bar leaves its slot empty. The bars overlay the leading inset, so they never move
/// the name or change the height. There is no count pill and no marker cluster on a row: the counts are in the
/// tooltip and the spoken label. A built-in keeps its own pill and second line. (Retired with the count pills
/// and the marker cluster, because the behaviour no longer exists: pill fit and 99+ width, the dot / square /
/// triangle marks and their click targets.)
final class NeedsYouBarsRowTests: XCTestCase {

    private static let longBranch = "feature/sidebar-blocking-vs-waiting-badges"
    private static let longLabel = "A very long focus label that cannot possibly fit in a narrow sidebar row"

    /// Literal on purpose: the product's numbers, so a change to the slot constants fails here instead of
    /// silently moving every expectation with it.
    private static let slotX: [CGFloat] = [0, 3, 6, 9]
    private static let barWidth: CGFloat = 3
    private static let nameLeading: CGFloat = 18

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

    private func allViews(in view: NSView) -> [NSView] {
        view.subviews.flatMap { [$0] + allViews(in: $0) }
    }

    private func expectedHeight(_ item: NavTabItem) -> CGFloat {
        item.focus.isBuiltIn ? 40 : 28
    }

    // MARK: What each situation shows

    func testApprovalsOnlyShowsTheRedBarAndHighlightsTheRow() throws {
        let item = makeItem()
        apply(item, blocking: 2)

        XCTAssertEqual(item.blockingPillText, "2")
        XCTAssertNil(item.waitingPillText)
        XCTAssertNil(item.pillText, "the needs-you counts are never the row's own pill")
        XCTAssertNil(item.barFrames[0])
        XCTAssertNotNil(item.barFrames[1])
        XCTAssertNil(item.barFrames[2])
        XCTAssertTrue(item.showsBlockingHighlight)
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: false, isBlocking: true, isWaiting: false))
    }

    func testTrackerOnlyShowsTheAmberBarAndNoHighlight() throws {
        let item = makeItem()
        apply(item, waiting: 7)

        XCTAssertEqual(item.waitingPillText, "7")
        XCTAssertNil(item.blockingPillText)
        XCTAssertNil(item.pillText)
        XCTAssertNil(item.barFrames[0])
        XCTAssertNil(item.barFrames[1])
        XCTAssertNotNil(item.barFrames[2])
        XCTAssertFalse(item.showsBlockingHighlight, "nothing is stalled: the row is not highlighted")
        XCTAssertNil(item.highlight.fill)
        XCTAssertNil(item.drawnFill.flatMap { $0.alpha > 0.001 ? $0 : nil }, "and nothing is drawn behind it")
    }

    func testBothShowBothBarsRedLeftOfAmberAndTheRowIsHighlighted() throws {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)

        let red = try XCTUnwrap(item.barFrames[1]), amber = try XCTUnwrap(item.barFrames[2])
        XCTAssertLessThanOrEqual(red.maxX, amber.minX, "red sits left of amber, not overlapping")
        XCTAssertTrue(item.showsBlockingHighlight)
    }

    func testClearingTheBadgeTakesEveryNeedsYouBarAndTheHighlightAway() {
        let item = makeItem()
        item.isActive = true
        apply(item, blocking: 2, waiting: 7)
        apply(item)

        XCTAssertNil(item.blockingPillText)
        XCTAssertNil(item.waitingPillText)
        XCTAssertNotNil(item.barFrames[0], "the active bar stays: the row is still selected")
        XCTAssertNil(item.barFrames[1])
        XCTAssertNil(item.barFrames[2])
        XCTAssertFalse(item.showsBlockingHighlight)
        XCTAssertEqual(item.rowToolTip, "main", "only the branch is left in the tooltip")
    }

    func testEachBarGoesAwayOnItsOwnWhenItsCountDrops() {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)
        apply(item, blocking: 0, waiting: 7)
        XCTAssertNil(item.barFrames[1])
        XCTAssertNotNil(item.barFrames[2])
        XCTAssertFalse(item.showsBlockingHighlight)
        apply(item, blocking: 3, waiting: 0)
        XCTAssertNotNil(item.barFrames[1])
        XCTAssertNil(item.barFrames[2])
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
        XCTAssertNotNil(item.barFrames[1])
        XCTAssertNotNil(item.barFrames[2])
        XCTAssertEqual(item.accessibilityLabel(), "2 approvals blocking, 7 items waiting")

        model.setNeedsYou(NeedsYouCounts())
        item.setBadge(model.badge(for: "cody-1"))
        relayout(item)
        XCTAssertNil(item.barFrames[1])
        XCTAssertNil(item.barFrames[2])
    }

    // MARK: (a) The fixed bar slots, in all eight combinations of the three needs-you bars (slot 3, the activity bar, has its own table in FocusActivityRowTests)

    private struct Combo {
        let active: Bool
        let blocking: Bool
        let waiting: Bool
        var name: String { "active \(active), red \(blocking), amber \(waiting)" }
        var shown: [Bool] { [active, blocking, waiting] }
    }

    /// All eight combinations of (active, blocking, waiting).
    private static let combos: [Combo] = (0..<8).map { Combo(active: $0 & 1 != 0, blocking: $0 & 2 != 0, waiting: $0 & 4 != 0) }

    private func set(_ combo: Combo, on item: NavTabItem) {
        item.isActive = combo.active
        item.setBadge(combo.blocking || combo.waiting
                      ? FocusBadge.needsYou(blocking: combo.blocking ? 2 : 0, waiting: combo.waiting ? 7 : 0) : nil)
        relayout(item)
    }

    private func assertBarsInTheirSlots(_ item: NavTabItem, _ combo: Combo, _ context: String,
                                        file: StaticString = #filePath, line: UInt = #line) throws {
        let at = "\(combo.name), \(context)"
        let height = expectedHeight(item)
        let slots = item.barSlotFrames
        XCTAssertEqual(slots.count, 4, "four slots: \(at)", file: file, line: line)
        XCTAssertEqual(item.barFrames.count, 4, "four bars: \(at)", file: file, line: line)
        XCTAssertEqual(item.drawnBars.count, 4, "four bar views: \(at)", file: file, line: line)
        guard slots.count == 4, item.barFrames.count == 4, item.drawnBars.count == 4 else { return }
        let colors: [NSColor] = [Theme.cornflower, Theme.needsYouNow, Theme.waitingPillText]
        // Slot 3 (the activity bar) is empty here: these rows have no activity.
        XCTAssertNil(item.barFrames[3], "the activity slot is empty without activity: \(at)", file: file, line: line)
        XCTAssertTrue(item.drawnBars[3].isHidden, "the activity bar is hidden without activity: \(at)", file: file, line: line)
        for index in 0..<4 {
            // The slot itself is a fixed 3 pt full-height column at x = 0 / 3 / 6 / 9, whatever shows.
            assertSameRect(slots[index], NSRect(x: Self.slotX[index], y: 0, width: Self.barWidth, height: height),
                           "slot \(index): \(at)", file: file, line: line)
            if index < 3 && combo.shown[index] {
                let frame = try XCTUnwrap(item.barFrames[index], "bar \(index) shows: \(at)", file: file, line: line)
                assertSameRect(frame, slots[index], "bar \(index) is exactly in its slot: \(at)", file: file, line: line)
                XCTAssertEqual(frame.minX, Self.slotX[index], accuracy: 0.01, "bar \(index) x: \(at)", file: file, line: line)
                XCTAssertEqual(frame.width, Self.barWidth, accuracy: 0.01, "bar \(index) width: \(at)", file: file, line: line)
                XCTAssertEqual(frame.minY, 0, accuracy: 0.01, "bar \(index) from the row's bottom: \(at)", file: file, line: line)
                XCTAssertEqual(frame.height, item.bounds.height, accuracy: 0.01, "bar \(index) full height: \(at)", file: file, line: line)
                XCTAssertFalse(item.drawnBars[index].isHidden, "bar \(index) is shown: \(at)", file: file, line: line)
                try assertSameColor(item.drawnBars[index].color.flatMap { NSColor(cgColor: $0) }, colors[index],
                                    "bar \(index) colour: \(at)", file: file, line: line)
            } else if index < 3 {
                XCTAssertNil(item.barFrames[index], "bar \(index) is absent and its slot stays empty: \(at)", file: file, line: line)
                XCTAssertTrue(item.drawnBars[index].isHidden, "bar \(index) is hidden: \(at)", file: file, line: line)
            }
        }
        // Nothing else sits in the 12 pt the bars own: no pill, no marker cluster, no stray mark.
        let inTheBarStrip = item.subviews.filter { !$0.isHidden && $0.frame.minX < 12 - 0.01 }
        XCTAssertEqual(inTheBarStrip.count, combo.shown.filter { $0 }.count,
                       "only the shown bars are in the leading 12 pt: \(at) \(inTheBarStrip.map { String(describing: type(of: $0)) })",
                       file: file, line: line)
    }

    // Mutation: a bar positioned by how many other bars show (red slides into slot 0 when blue is absent, amber
    // into slot 1 when red clears), or a bar that never shows (amber missing), or the wrong colour in a slot.
    func testEveryBarIsInItsOwnFixedSlotInAllEightCombinationsBuiltInOrDynamicIndentedOrNot() throws {
        for isBuiltIn in [false, true] {
            for indented in [false, true] {
                for width in [CGFloat(180), 320] {
                    func fresh() -> NavTabItem {
                        isBuiltIn ? makeItem(focus: builtIn("perri"), label: "Perri", branch: "owner/repo#12", width: width, indented: indented)
                                  : makeItem(width: width, indented: indented)
                    }
                    let context = "built-in \(isBuiltIn), indented \(indented), \(Int(width)) pt"
                    // The label's width is its text's width, and an active row's name is semibold (wider), so the
                    // baseline is per active state; its x, y and height must match across every combination.
                    let baselines = [false, true].map { active -> NSRect in
                        let row = fresh()
                        row.isActive = active
                        relayout(row)
                        return row.labelFrame
                    }
                    // Each combination on a fresh row...
                    for combo in Self.combos {
                        let item = fresh()
                        set(combo, on: item)
                        try assertBarsInTheirSlots(item, combo, "fresh row, \(context)")
                        assertSameRect(item.labelFrame, baselines[combo.active ? 1 : 0], "the name did not move: \(combo.name), \(context)")
                    }
                    // ...and walked through on ONE row in an order where every bar clears and returns, so a
                    // layout that remembers its last state would show.
                    let item = fresh()
                    for index in [7, 0, 5, 2, 6, 1, 4, 3, 7, 3, 0] {
                        let combo = Self.combos[index]
                        set(combo, on: item)
                        try assertBarsInTheirSlots(item, combo, "one row walked through, \(context)")
                        assertSameRect(item.labelFrame, baselines[combo.active ? 1 : 0], "the name did not move: \(combo.name), walked, \(context)")
                    }
                }
            }
        }
    }

    // Mutation: the name's leading depends on which bars show (it shifts when a bar appears), or is not the
    // fixed `nameLeading` (+ child indent).
    func testTheNameStartsAtTheSameXInEveryCombinationForAKindAndIndent() throws {
        for isBuiltIn in [false, true] {
            for indented in [false, true] {
                let expected = Self.nameLeading + (indented ? Theme.navChildIndent : 0)
                XCTAssertEqual(NavTabItem.nameLeading, Self.nameLeading, "the constant is 18")
                // Per active state: an active row's name is semibold, so its text is wider.
                let baselines = [false, true].map { active -> NSRect in
                    let row = isBuiltIn ? makeItem(focus: builtIn("perri"), label: "Perri", indented: indented) : makeItem(indented: indented)
                    row.isActive = active
                    relayout(row)
                    return row.labelFrame
                }
                for combo in Self.combos {
                    let item = isBuiltIn ? makeItem(focus: builtIn("perri"), label: "Perri", indented: indented) : makeItem(indented: indented)
                    set(combo, on: item)
                    let at = "\(combo.name), built-in \(isBuiltIn), indented \(indented)"
                    XCTAssertEqual(item.nameAlignmentFrame.minX, expected, accuracy: 0.01, "name x: \(at)")
                    assertSameRect(item.labelFrame, baselines[combo.active ? 1 : 0], "label frame: \(at)")
                    if let second = item.secondaryFrame {
                        XCTAssertEqual(second.minX, item.labelFrame.minX, accuracy: 0.01, "second line lines up with the name: \(at)")
                    }
                }
            }
        }
    }

    // Mutation: a count pill or a marker cluster view is reintroduced on a row.
    func testNoCountPillViewAndNoMarkerClusterViewExistsOnARowWhateverItsState() {
        for combo in Self.combos {
            for focus in [Optional<Focus>.none, Optional(builtIn("fred"))] {
                let item = makeItem(focus: focus)
                set(combo, on: item)
                let names = allViews(in: item).map { String(describing: type(of: $0)) }
                XCTAssertFalse(names.contains { $0.contains("NeedsYou") || $0.contains("Cluster") || $0.contains("Pill") },
                               "a pill or marker view is on the row (\(combo.name), built-in \(focus != nil)): \(names)")
                if focus == nil {
                    XCTAssertNil(item.pillFrame, "a dynamic row has no pill: \(combo.name)")
                    XCTAssertNil(item.pillText, "a dynamic row has no pill: \(combo.name)")
                }
            }
        }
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

    // Mutation: the row's height depends on its summary / branch / PR text or on the bars.
    func testADynamicRowIsNavItemHeightWithAndWithoutBarsSummaryOrPR() {
        XCTAssertEqual(Theme.navItemHeight, 28)
        let texts = ["", "main", Self.longBranch, "owner/repo#12 \u{00B7} Wiring the sidebar \u{00B7} PR 4242 waiting on review"]
        for width in [Theme.sidebarWidth, 180, 320] {
            for text in texts {
                let baseline = makeItem(branch: text, width: width)
                XCTAssertEqual(baseline.frame.height, 28, "no bars, text \(text.prefix(12)), \(Int(width)) pt")
                let fitting = baseline.fittingSize.height
                for combo in Self.combos {
                    for decoration in decorations {
                        let item = makeItem(branch: text, width: width)
                        item.environments = decoration.environments
                        item.needsAttention = decoration.attention
                        set(combo, on: item)
                        let at = "\(combo.name), \(decoration.name), text \(text.prefix(12)), \(Int(width)) pt"
                        XCTAssertEqual(item.frame.height, 28, at)
                        XCTAssertEqual(item.fittingSize.height, fitting, at)
                    }
                }
            }
        }
    }

    // Mutation: a built-in loses its second line (its height collapses to the one-line height) or a bar adds to it.
    func testABuiltInRowIsStillFortyPointsWithAndWithoutBars() {
        XCTAssertEqual(Theme.navItemSubtitleHeight, 40)
        for tag in ["fred", "mother", "perri", "teri"] {
            let baseline = makeItem(focus: builtIn(tag), label: tag.capitalized, branch: "owner/repo#12")
            XCTAssertEqual(baseline.frame.height, 40, tag)
            let fitting = baseline.fittingSize.height
            for combo in Self.combos {
                let item = makeItem(focus: builtIn(tag), label: tag.capitalized, branch: "owner/repo#12")
                set(combo, on: item)
                XCTAssertEqual(item.frame.height, 40, "\(tag) \(combo.name)")
                XCTAssertEqual(item.fittingSize.height, fitting, "\(tag) \(combo.name)")
            }
        }
    }

    func testTheTitleNeverMovesWhateverTheBarsSayAtAnyWidthOrDecoration() {
        for width in [Theme.sidebarWidth, 180, 320] {
            for indented in [false, true] {
                for label in ["Cody in Nostromo", Self.longLabel] {
                    for decoration in decorations {
                        // Per active state: an active row's name is semibold, so its text is wider.
                        let baselines = [false, true].map { active -> NSRect in
                            let row = makeItem(label: label, width: width, indented: indented)
                            row.environments = decoration.environments
                            row.needsAttention = decoration.attention
                            row.isActive = active
                            relayout(row)
                            return row.labelFrame
                        }
                        for combo in Self.combos {
                            let item = makeItem(label: label, width: width, indented: indented)
                            item.environments = decoration.environments
                            item.needsAttention = decoration.attention
                            set(combo, on: item)
                            assertSameRect(item.labelFrame, baselines[combo.active ? 1 : 0],
                                           "title with \(combo.name), \(decoration.name), \(Int(width)) pt, indented \(indented)")
                        }
                    }
                }
            }
        }
    }

    func testChangingTheCountsOnOneRowNeverMovesTheTitleOrTheBars() throws {
        for label in ["Cody in Nostromo", Self.longLabel] {
            let item = makeItem(label: label)
            apply(item, blocking: 2)
            let title = item.labelFrame
            let bar = try XCTUnwrap(item.barFrames[1])
            for count in [12, 99, 150, 2] {
                apply(item, blocking: count)
                assertSameRect(item.labelFrame, title, "blocking \(count)")
                assertSameRect(try XCTUnwrap(item.barFrames[1]), bar, "red bar at \(count)")
            }
            apply(item, blocking: 150, waiting: 150)
            assertSameRect(item.labelFrame, title, "both bars")
            assertSameRect(try XCTUnwrap(item.barFrames[1]), bar, "red bar with amber beside it")
            apply(item)
            assertSameRect(item.labelFrame, title, "no bars")
        }
    }

    func testTheBarsStayPutWhenTheTitleLinesDecorationsChange() throws {
        let item = makeItem()
        apply(item, blocking: 2, waiting: 7)
        let red = try XCTUnwrap(item.barFrames[1]), amber = try XCTUnwrap(item.barFrames[2])

        item.environments = ["production"]
        item.needsAttention = true
        relayout(item)

        assertSameRect(try XCTUnwrap(item.barFrames[1]), red, "red bar with an environment tag and the dot")
        assertSameRect(try XCTUnwrap(item.barFrames[2]), amber, "amber bar with an environment tag and the dot")
    }

    // The dot, the sweater dot and the built-in pill are where they were before the bars existed: same
    // trailing geometry, and the name does not move with the bars or an activity bar.
    func testTheTrailingAndLeadingFurnitureDoesNotDependOnTheBars() throws {
        for focus in [Optional<Focus>.none, Optional(builtIn("fred"))] {
            func fresh(_ combo: Combo?) -> NavTabItem {
                let item = makeItem(focus: focus, label: "Fred")
                item.needsAttention = true
                item.isActive = combo?.active ?? false
                let blocking = (combo?.blocking ?? false) ? 2 : 0, waiting = (combo?.waiting ?? false) ? 7 : 0
                if focus != nil {
                    item.setBadge(FocusBadge(pill: "12", level: .attention, accessibilityLabel: "Fred, 12", blocking: blocking, waiting: waiting))
                } else {
                    item.setBadge(blocking + waiting == 0 ? nil : FocusBadge.needsYou(blocking: blocking, waiting: waiting))
                }
                item.setActivity(.unread(count: 2))
                relayout(item)
                return item
            }
            let plain = fresh(nil)
            for combo in Self.combos {
                let item = fresh(combo)
                let at = "\(combo.name), built-in \(focus != nil)"
                XCTAssertEqual(item.nameAlignmentFrame.minX, plain.nameAlignmentFrame.minX, accuracy: 0.01, "name x: \(at)")
                assertSameRect(try XCTUnwrap(item.attentionDotFrame), try XCTUnwrap(plain.attentionDotFrame), "attention dot: \(at)")
                if focus != nil {
                    assertSameRect(try XCTUnwrap(item.pillFrame), try XCTUnwrap(plain.pillFrame), "own pill: \(at)")
                }
            }
        }
    }

    // MARK: (b) The fill

    private let cornflowerFill = Theme.cornflower.withAlphaComponent(0.12)

    private func expectedFill(active: Bool, blocking: Bool) -> NSColor? {
        blocking ? Theme.blockingRowFill : (active ? cornflowerFill : nil)
    }

    // Mutation: an amber (or any) fill for waiting; the fill following waiting at all; blocking not winning
    // over active.
    func testTheFillIsOneOfExactlyThreeAndFollowsOnlyActiveAndBlockingNeverWaiting() throws {
        var seen: [String] = []
        for active in [false, true] {
            for blocking in [false, true] {
                for waiting in [false, true] {
                    let style = NavRowHighlight.style(isActive: active, isBlocking: blocking, isWaiting: waiting)
                    let at = "active \(active), blocking \(blocking), waiting \(waiting)"
                    if let want = expectedFill(active: active, blocking: blocking) {
                        try assertSameColor(style.fill, want, "fill: \(at)")
                    } else {
                        XCTAssertNil(style.fill, "no fill: \(at)")
                    }
                    let allowed: [NSColor?] = [nil, cornflowerFill, Theme.blockingRowFill]
                    var matches = 0
                    for candidate in allowed {
                        switch (style.fill, candidate) {
                        case (nil, nil):
                            matches += 1
                        case (let a?, let b?):
                            let x = try rgba(a), y = try rgba(b)
                            if abs(x.r - y.r) + abs(x.g - y.g) + abs(x.b - y.b) + abs(x.a - y.a) < 0.02 { matches += 1 }
                        default:
                            break
                        }
                    }
                    XCTAssertEqual(matches, 1, "the fill is exactly one of {none, cornflower 12%, blocking fill}: \(at)")
                    if let fill = style.fill {
                        let v = try rgba(fill)
                        seen.append(String(format: "%.3f/%.3f/%.3f/%.3f", v.r, v.g, v.b, v.a))
                    } else {
                        seen.append("none")
                    }
                    XCTAssertEqual(style.slots.count, 4, "four slots: \(at)")
                }
            }
        }
        XCTAssertEqual(Set(seen).count, 3, "all three fills occur, no fourth one")
    }

    func testTheSlotsOfTheStyleAreBlueRedAmberByActiveBlockingWaiting() throws {
        for active in [false, true] {
            for blocking in [false, true] {
                for waiting in [false, true] {
                    let style = NavRowHighlight.style(isActive: active, isBlocking: blocking, isWaiting: waiting)
                    let at = "active \(active), blocking \(blocking), waiting \(waiting)"
                    XCTAssertEqual(style.slots.count, 4, at)
                    XCTAssertNil(style.slots[3], "slot 3 is empty without activity: \(at)")
                    XCTAssertNil(style.activityExtent, at)
                    for (index, (on, color)) in zip([active, blocking, waiting], [Theme.cornflower, Theme.needsYouNow, Theme.waitingPillText]).enumerated() {
                        if on { try assertSameColor(style.slots[index], color, "slot \(index): \(at)") }
                        else { XCTAssertNil(style.slots[index], "slot \(index) is empty: \(at)") }
                    }
                }
            }
        }
    }

    func testTheRowsHighlightIsTheStyleOfItsIndependentInputsInEitherOrder() {
        for active in [false, true] {
            for blocked in [false, true] {
                for waiting in [false, true] {
                    let want = NavRowHighlight.style(isActive: active, isBlocking: blocked, isWaiting: waiting)

                    let activeFirst = makeItem()
                    activeFirst.isActive = active
                    apply(activeFirst, blocking: blocked ? 2 : 0, waiting: waiting ? 5 : 0)
                    XCTAssertEqual(activeFirst.highlight, want, "active \(active), blocked \(blocked), waiting \(waiting), active set first")
                    XCTAssertEqual(activeFirst.showsBlockingHighlight, blocked)

                    let badgeFirst = makeItem()
                    apply(badgeFirst, blocking: blocked ? 2 : 0, waiting: waiting ? 5 : 0)
                    badgeFirst.isActive = active
                    XCTAssertEqual(badgeFirst.highlight, want, "active \(active), blocked \(blocked), waiting \(waiting), badge set first")
                }
            }
        }
    }

    func testSelectingOrClearingNeverLosesTheOtherHalfOfTheHighlight() {
        let item = makeItem()
        apply(item, blocking: 1)
        item.isActive = true
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: true, isBlocking: true, isWaiting: false))
        apply(item)
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: true, isBlocking: false, isWaiting: false), "still selected")
        apply(item, blocking: 1)
        item.isActive = false
        XCTAssertEqual(item.highlight, NavRowHighlight.style(isActive: false, isBlocking: true, isWaiting: false), "still blocked")
    }

    // MARK: What is actually drawn

    // Mutation: the fill is no longer applied to the row layer, or waiting tints the drawn row.
    func testTheFillIsActuallyDrawnForEveryCombinationInLightAndDark() throws {
        for name in [NSAppearance.Name.aqua, .darkAqua] {
            for combo in Self.combos {
                let item = makeItem()
                item.appearance = try XCTUnwrap(NSAppearance(named: name))
                set(combo, on: item)
                let at = "\(combo.name), \(name.rawValue)"
                let fill = try XCTUnwrap(item.drawnFill, "the row has a layer fill: \(at)")
                if let want = expectedFill(active: combo.active, blocking: combo.blocking) {
                    try assertSameColor(NSColor(cgColor: fill), want, "row fill: \(at)")
                    XCTAssertGreaterThan(fill.alpha, 0.1, "the fill is visible: \(at)")
                } else {
                    XCTAssertEqual(fill.alpha, 0, accuracy: 0.001, "no fill: \(at)")
                }
            }
        }
    }

    func testWaitingAloneDrawsNoFillSelectedOrNotAndOnlyItsOwnBar() throws {
        for active in [false, true] {
            let item = makeItem()
            item.isActive = active
            apply(item, waiting: 7)
            XCTAssertEqual(try XCTUnwrap(item.drawnFill).alpha, active ? 0.12 : 0, accuracy: 0.005, "waiting never adds to the fill (active \(active))")
            XCTAssertEqual(item.drawnBars.filter { !$0.isHidden }.count, active ? 2 : 1)
        }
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

    func testARegularRowIsAnAccessibilityElementWithItsBranchEvenWithNoBadge() {
        for branch in ["main", Self.longBranch] {
            for (blockingCount, waitingCount) in [(0, 0), (2, 0), (0, 7), (2, 7), (0, 0)] {
                let item = makeItem(label: "Cody in Nostromo", branch: branch)
                apply(item, blocking: blockingCount, waiting: waitingCount)
                let at = "blocking \(blockingCount), waiting \(waitingCount)"
                XCTAssertTrue(item.isAccessibilityElement(), "reachable: \(at)")
                XCTAssertEqual(item.rowAccessibilityHelp, branch, "branch is the help: \(at)")
                let spoken = item.rowAccessibilityLabel ?? ""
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

    // MARK: (c) Tooltip and accessibility carry the counts

    // Mutation: a tooltip that drops the count, says "1 approvals" (no singular), or drops the secondary text.
    func testTheTooltipIsTheCountsPhraseThenTheSecondaryTextOnItsOwnLine() {
        let cases: [(Int, Int, String)] = [
            (1, 0, "1 approval blocking"),
            (2, 0, "2 approvals blocking"),
            (0, 1, "1 item waiting"),
            (0, 2, "2 items waiting"),
            (1, 2, "1 approval blocking, 2 items waiting"),
            (12, 7, "12 approvals blocking, 7 items waiting"),
        ]
        for (blocking, waiting, phrase) in cases {
            for branch in ["main", Self.longBranch] {
                for active in [false, true] {
                    let item = makeItem(branch: branch)
                    item.isActive = active
                    apply(item, blocking: blocking, waiting: waiting)
                    XCTAssertEqual(item.rowToolTip, phrase + "\n" + branch, "\(blocking)/\(waiting), active \(active)")
                    XCTAssertEqual(item.rowAccessibilityLabel, phrase, "VoiceOver says the counts: \(blocking)/\(waiting)")
                    XCTAssertEqual(item.rowAccessibilityHelp, branch, "and the secondary text is the help: \(blocking)/\(waiting)")
                    XCTAssertFalse((item.rowAccessibilityLabel ?? "").contains("needs you now"))
                }
            }
            let bare = makeItem(branch: "")
            apply(bare, blocking: blocking, waiting: waiting)
            XCTAssertEqual(bare.rowToolTip, phrase, "no secondary text, just the counts: \(blocking)/\(waiting)")
        }
    }

    func testWithNoCountsTheTooltipIsJustTheSecondaryTextAndNilWhenThereIsNone() {
        for branch in ["main", Self.longBranch] {
            let item = makeItem(branch: branch)
            XCTAssertEqual(item.rowToolTip, branch, "tooltip, no counts")
            XCTAssertEqual(item.rowAccessibilityHelp, branch, "accessibility help, no counts")
            apply(item, blocking: 2, waiting: 7)
            apply(item)
            XCTAssertEqual(item.rowToolTip, branch, "back to the secondary text alone once the counts clear")
        }
        XCTAssertNil(makeItem(branch: "").rowToolTip, "no text, no tooltip")
    }

    func testABuiltInsTooltipIsTheCountsAloneBecauseItDrawsItsSecondLine() {
        let item = makeItem(focus: builtIn("perri"), label: "Perri", branch: "owner/repo#12")
        apply(item, blocking: 1, waiting: 2)
        XCTAssertEqual(item.rowToolTip, "1 approval blocking, 2 items waiting")
        XCTAssertEqual(item.rowAccessibilityLabel, "1 approval blocking, 2 items waiting")
        XCTAssertEqual(item.secondaryText, "owner/repo#12")
        apply(item)
        XCTAssertNil(item.rowToolTip)
    }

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

    // MARK: (d) Clicks

    private func click(at pointInItem: NSPoint, on item: NavTabItem) throws -> NSEvent {
        let window = try XCTUnwrap(item.window)
        return try XCTUnwrap(NSEvent.mouseEvent(
            with: .leftMouseDown, location: item.convert(pointInItem, to: nil), modifierFlags: [], timestamp: 0,
            windowNumber: window.windowNumber, context: nil, eventNumber: 0, clickCount: 1, pressure: 1))
    }

    // Mutation: a built-in row with something waiting stops deep-linking (its click goes to onTap), or a built-in
    // with nothing waiting starts to.
    func testABuiltInRowClickWithSomethingWaitingOpensItsDeepLinkOtherwiseItsTap() {
        for tag in ["fred", "mother", "perri", "teri"] {
            for (blocking, waiting, deepLink) in [(0, 0, false), (2, 0, false), (0, 3, true), (2, 3, true)] {
                let item = makeItem(focus: builtIn(tag), label: tag.capitalized)
                var tap = 0, badge = 0
                item.onTap = { tap += 1 }
                item.onBadgeTap = { badge += 1 }
                apply(item, blocking: blocking, waiting: waiting)
                item.simulateRowClick()
                XCTAssertEqual([tap, badge], deepLink ? [0, 1] : [1, 0], "\(tag), blocking \(blocking), waiting \(waiting)")
            }
        }
    }

    func testABuiltInRowWithSomethingWaitingFallsBackToTapWhenItHasNoDeepLink() {
        let item = makeItem(focus: builtIn("mother"), label: "Mother")
        var tap = 0
        item.onTap = { tap += 1 }
        apply(item, waiting: 2)
        item.simulateRowClick()
        XCTAssertEqual(tap, 1)
    }

    func testADynamicRowClickIsAlwaysItsTapWhateverIsWaiting() {
        for (blocking, waiting) in [(0, 0), (2, 0), (0, 3), (2, 3)] {
            let item = makeItem()
            var tap = 0, badge = 0
            item.onTap = { tap += 1 }
            item.onBadgeTap = { badge += 1 }
            apply(item, blocking: blocking, waiting: waiting)
            item.simulateRowClick()
            XCTAssertEqual([tap, badge], [1, 0], "dynamic, blocking \(blocking), waiting \(waiting)")
        }
    }

    // The bars are not click targets of their own: a click anywhere on them is the row's.
    func testTheRowRecognizerTakesAClickOnAnyBarAndOnTheName() throws {
        let item = makeItem()
        item.isActive = true
        apply(item, blocking: 2, waiting: 7)
        let recognizer = NSClickGestureRecognizer()
        for (index, slot) in item.barSlotFrames.enumerated() {
            let event = try click(at: NSPoint(x: slot.midX, y: slot.midY), on: item)
            XCTAssertTrue(item.gestureRecognizer(recognizer, shouldAttemptToRecognizeWith: event), "bar \(index) is the row's")
        }
        let title = try click(at: NSPoint(x: item.labelFrame.minX + 4, y: item.labelFrame.midY), on: item)
        XCTAssertTrue(item.gestureRecognizer(recognizer, shouldAttemptToRecognizeWith: title), "the name is the row's")
    }

    // MARK: Built-ins keep their own pill and second line

    func testABuiltInKeepsItsOwnPillAndSecondLineAndGainsTheBars() throws {
        let item = makeItem(focus: builtIn("fred"), label: "Fred")
        item.setBadge(FocusBadge(pill: "12", detail: "Next: Eng sync", level: .needsYouNow,
                                 accessibilityLabel: "Fred, 12 unread, 2 approvals blocking", blocking: 2))
        relayout(item)

        XCTAssertEqual(item.pillText, "12")
        XCTAssertEqual(item.blockingPillText, "2")
        XCTAssertNil(item.waitingPillText)
        XCTAssertEqual(item.secondaryText, "Next: Eng sync", "the built-in keeps its own second line text")
        XCTAssertTrue(item.secondaryVisible)
        XCTAssertEqual(item.frame.height, 40)
        let own = try XCTUnwrap(item.pillFrame), bar = try XCTUnwrap(item.barFrames[1])
        let second = try XCTUnwrap(item.secondaryFrame)
        XCTAssertEqual(own.midY, item.labelFrame.midY, accuracy: 0.51, "the own pill stays on the title line")
        XCTAssertLessThan(second.midY, item.labelFrame.midY, "the second line is below the title")
        XCTAssertFalse(own.intersects(bar))
        XCTAssertLessThan(bar.maxX, item.labelFrame.minX, "the bars are left of the name")
        XCTAssertTrue(item.showsBlockingHighlight)
    }

    // Mutation: a bar appearing reflows a built-in's second line.
    func testABuiltInsSecondLineNeverMovesWhenBarsComeAndGo() throws {
        for branch in ["main", Self.longBranch] {
            let item = makeItem(focus: builtIn("perri"), label: "Perri", branch: branch)
            let before = try XCTUnwrap(item.secondaryFrame)
            for combo in Self.combos {
                set(combo, on: item)
                assertSameRect(try XCTUnwrap(item.secondaryFrame), before, "second line with \(combo.name), branch \(branch.prefix(12))")
                XCTAssertEqual(item.secondaryText, branch)
            }
            apply(item)
            assertSameRect(try XCTUnwrap(item.secondaryFrame), before, "second line after the bars went away")
        }
    }

    func testTheOwnPillIsExactlyWhereItWasWithoutTheNeedsYouBars() throws {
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

    func testABuiltInWithoutAnOwnBadgeStillGetsTheBarsAndKeepsItsBaseLine() {
        let item = makeItem(focus: builtIn("perri"), label: "Perri", branch: "owner/repo#12")
        apply(item, blocking: 1, waiting: 3)
        XCTAssertNil(item.pillText)
        XCTAssertEqual(item.blockingPillText, "1")
        XCTAssertEqual(item.waitingPillText, "3")
        XCTAssertNotNil(item.barFrames[1])
        XCTAssertNotNil(item.barFrames[2])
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
        XCTAssertNotNil(item.barFrames[1])
        item.setBadge(FocusBadge(pill: "5", detail: "5 running", accessibilityLabel: "Mother, 5 running"))
        XCTAssertEqual(item.pillText, "5")
        XCTAssertNil(item.blockingPillText)
        XCTAssertNil(item.barFrames[1])
    }
}

// MARK: - (e) Contrast

/// The sidebar is always dark: its colours are fixed RGB, so a pair that reads in one appearance reads in
/// the other. The four bars are non-text elements (WCAG 1.4.11: 3:1) and are checked on every backdrop each can
/// actually sit on, derived from `NavRowHighlight.style` over all eight (active, blocking, waiting) combinations and every activity state:
/// the bar (`Theme.bgBar`), the active fill over it and the blocking fill over it. Text-like pairs stay at AA (4.5:1).
final class NeedsYouBarsContrastTests: XCTestCase {

    private static let aa = 4.5
    private static let nonText = 3.0

    private func opaque(_ fill: NSColor?) throws -> NSColor {
        try fill.map { try over($0, Theme.bgBar) } ?? Theme.bgBar
    }

    /// Every (slot, backdrop) pair a row can draw, found by asking the style, not by a hand-kept list.
    private func occurring() throws -> [String: (bar: NSColor, backdrop: NSColor)] {
        let slotNames = ["blue active bar", "red blocking bar", "amber waiting bar", "activity bar"]
        var pairs: [String: (bar: NSColor, backdrop: NSColor)] = [:]
        for active in [false, true] {
            for blocking in [false, true] {
                for waiting in [false, true] {
                    for activity in [FocusActivityState.none, .activity, .unread(count: 1), .problem(nil)] {
                        let style = NavRowHighlight.style(isActive: active, isBlocking: blocking, isWaiting: waiting, activity: activity)
                        let backdrop = try opaque(style.fill)
                        let fillName = style.fill == nil ? "the bar" : (blocking ? "the blocking row" : "the active row")
                        for (index, color) in style.slots.enumerated() {
                            guard let color else { continue }
                            pairs["\(slotNames[index]) on \(fillName)"] = (color, backdrop)
                        }
                    }
                }
            }
        }
        return pairs
    }

    private func nonTextRatios() throws -> [String: Double] {
        try occurring().mapValues { try contrast($0.bar, $0.backdrop) }
    }

    func testTheBackdropsEachBarCanSitOnAreTheExpectedOnes() throws {
        XCTAssertEqual(Set(try occurring().keys), [
            "blue active bar on the active row", "blue active bar on the blocking row",
            "red blocking bar on the blocking row",
            "red blocking bar on the bar", "red blocking bar on the active row",   // a problem alone: the bar, no fill
            "activity bar on the bar", "activity bar on the active row", "activity bar on the blocking row",
            "amber waiting bar on the bar", "amber waiting bar on the active row", "amber waiting bar on the blocking row",
        ])
    }

    // Mutation: a bar colour is darkened (or a row fill brightened) until a bar falls under 3:1 on some backdrop.
    func testEveryBarMeetsThreeToOneOnEveryBackdropItCanSitOnInBothAppearances() throws {
        for name in [NSAppearance.Name.aqua, .darkAqua] {
            let appearance = try XCTUnwrap(NSAppearance(named: name))
            var computed: [String: Double] = [:]
            var failure: Error?
            appearance.performAsCurrentDrawingAppearance {
                do { computed = try nonTextRatios() } catch { failure = error }
            }
            if let failure { throw failure }
            XCTAssertEqual(computed.count, 11)
            for (pair, ratio) in computed {
                XCTAssertGreaterThanOrEqual(ratio, Self.nonText, "\(pair) under \(name.rawValue): \(String(format: "%.2f", ratio)):1")
            }
        }
    }

    func testTheRatiosAreTheSameInLightAndDarkAppearances() throws {
        var perAppearance: [NSAppearance.Name: [String: Double]] = [:]
        for name in [NSAppearance.Name.aqua, .darkAqua] {
            let appearance = try XCTUnwrap(NSAppearance(named: name))
            var computed: [String: Double] = [:]
            var failure: Error?
            appearance.performAsCurrentDrawingAppearance {
                do { computed = try nonTextRatios() } catch { failure = error }
            }
            if let failure { throw failure }
            perAppearance[name] = computed
        }
        let light = try XCTUnwrap(perAppearance[.aqua]), dark = try XCTUnwrap(perAppearance[.darkAqua])
        XCTAssertEqual(Set(light.keys), Set(dark.keys))
        for (pair, ratio) in light {
            XCTAssertEqual(ratio, try XCTUnwrap(dark[pair]), accuracy: 1e-9, "\(pair) differs between appearances")
        }
    }

    /// The row's labels on the blocking row (text, 4.5:1).
    func testTheLabelsMeetAAOnTheBlockingRow() throws {
        let backdrop = try over(Theme.blockingRowFill, Theme.bgBar)
        let pairs: [String: Double] = [
            "selected label (white) on the blocking row": try contrast(.white, backdrop),
            "repo label on the blocking row": try contrast(Theme.navRepoColor, backdrop),
            "branch and nested label (muted) on the blocking row": try contrast(Theme.fgMuted, backdrop),
        ]
        for (name, ratio) in pairs {
            XCTAssertGreaterThanOrEqual(ratio, Self.aa, "\(name): \(ratio)")
        }
    }

    func testTheBlockingFillIsTheRedAtAboutSixteenPercent() throws {
        let fill = try rgba(Theme.blockingRowFill), red = try rgba(Theme.needsYouNow)
        XCTAssertEqual(fill.a, 0.16, accuracy: 0.04)
        XCTAssertEqual(fill.r, red.r, accuracy: 0.01)
        XCTAssertEqual(fill.g, red.g, accuracy: 0.01)
        XCTAssertEqual(fill.b, red.b, accuracy: 0.01)
    }

    func testTheAmberIsNotTheBlockingRed() throws {
        let waiting = try rgba(Theme.waitingPillText), red = try rgba(Theme.needsYouNow)
        let distance = abs(waiting.r - red.r) + abs(waiting.g - red.g) + abs(waiting.b - red.b)
        XCTAssertGreaterThan(distance, 0.5, "the two bars must not read as the same class")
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
                slotFrames[index, default: []].append(item.barSlotFrames)
            }
        }
        for (index, frames) in titleFrames {
            XCTAssertEqual(Set(frames.map { "\($0)" }).count, 1, "title frame is identical across states, row \(index): \(frames)")
        }
        for (index, frames) in slotFrames {
            XCTAssertEqual(Set(frames.map { "\($0)" }).count, 1, "bar slots are identical across states, row \(index): \(frames)")
        }
    }
}
