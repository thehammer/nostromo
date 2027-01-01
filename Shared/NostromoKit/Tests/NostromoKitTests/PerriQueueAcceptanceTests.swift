// NostromoKit — PerriQueueAcceptanceTests.swift
//
// The curated Perri queue on a phone, end to end through the Kit's pure pieces, on the synthetic
// 2026-12-15 queue (the same rows the Mac's pane tests use): two PRs that need the operator (101, 102),
// five waiting on the author (111-115), five held (121-125) and one with checks failing (131).
//
// The operator's day, as the tab shows it:
//   1. the header says "2 need you · 5 waiting on author · 5 held · 1 checks failing" and the Perri tab
//      badge says 2;
//   2. a bump (a dependabot PR) turns green and joins Bumps ready: the header gains "1 bump ready", the
//      row says "Patch · npm", and the badge is still 2 (a bump never counts);
//   3. once both PRs are approved they leave Needs you and the badge is 0.
//
// The same rows are drawn as the primary's own queue and as a personal satellite's section; both give
// the same badge and the same header. `now` and the zone are injected.

import XCTest
@testable import NostromoKit

final class PerriQueueAcceptanceTests: XCTestCase {

    // 2026-12-15 12:00:00 UTC, 06:00 on Tuesday in Chicago.
    private let now = Date(timeIntervalSince1970: 1_797_336_000)
    private let chicago = TimeZone(identifier: "America/Chicago")!
    private let repo = "example-org/app"
    private let rule = PerriSetBy(kind: .rule)

    // MARK: - The synthetic frame

    private func row(_ number: Int, group: QueueGroup, chip: QueueReason, ci: CiState = .success,
                     author: String = "alice", isBot: Bool = false, dependabot: PerriDependabotFacts? = nil,
                     hidden: PerriHiddenFacts? = nil) -> PrQueueItem {
        PrQueueItem(repo: repo, number: number, title: "PR \(number)", author: author, bucket: "needs_review",
                    newActivity: false, url: "https://github.com/\(repo)/pull/\(number)", ciState: ci,
                    headSha: "sha-\(number)", isBot: isBot, group: group, chip: chip, dependabot: dependabot,
                    hidden: hidden)
    }

    private var needsYou: [PrQueueItem] {
        [row(101, group: .needsYou, chip: .reviewRequested), row(102, group: .needsYou, chip: .newCommits)]
    }

    private var waitingOnAuthor: [PrQueueItem] {
        (111...115).map { row($0, group: .awaitingAuthor, chip: .waitingChangesRequested) }
    }

    /// Approved at this head, and the author has replied since: the daemon's `approved_replies` group.
    private var approvedReplies: [PrQueueItem] {
        [row(151, group: .approvedReplies, chip: .authorReplied)]
    }

    private var held: [PrQueueItem] {
        let chips: [QueueReason] = [.heldRuleMajor, .heldRuleActions, .heldRuleOurCommits, .heldRuleUnknownUpdate]
        var rows = chips.enumerated().map { index, chip in
            row(121 + index, group: .held, chip: chip,
                hidden: PerriHiddenFacts(state: .held, reason: "Major bump · held by rule", setBy: rule,
                                         resurfaceOn: [.targetVersion]))
        }
        rows.append(row(125, group: .held, chip: .manualHold,
                        hidden: PerriHiddenFacts(state: .held, reason: "Waiting on the vendor fix",
                                                 setBy: PerriSetBy(kind: .perri, label: "perri"),
                                                 setAt: now.addingTimeInterval(-2 * 86_400),
                                                 resurfaceOn: [.rerequested])))
        return rows
    }

    private var checksFailing: PrQueueItem {
        row(131, group: .ciNotReady, chip: .checksFailing, ci: .failure)
    }

    /// R1: a dependabot PR. Its checks still run, then it is green and ready.
    private func bump(green: Bool) -> PrQueueItem {
        row(141, group: green ? .bumpsReady : .ciNotReady, chip: green ? .bumpReady : .checksRunning,
            ci: green ? .success : .pending, author: "dependabot[bot]", isBot: true,
            dependabot: PerriDependabotFacts(updateType: .patch, ecosystem: .npm, batchReady: green))
    }

    // MARK: - Two ways to draw the same rows

    /// What the primary sends in `queue`: Needs you and Bumps ready only.
    private func primaryQueue(_ rows: [PrQueueItem]) -> [PrQueueItem] {
        rows.filter { [.needsYou, .bumpsReady].contains(PerriQueueSection.group(of: $0.group)) }
    }

    /// A personal satellite's section: `queue` as above and the rest in `hidden`.
    private func satelliteSection(_ rows: [PrQueueItem]) throws -> PerriHostSection {
        let visible = primaryQueue(rows)
        let visibleIds = Set(visible.map(\.id))
        let hosts = [HostEntry(name: "Sendai", egress: .personal, isPrimary: true, connected: true),
                     HostEntry(name: "studio", egress: .personal, isPrimary: false, connected: true)]
        let state = HostedPerriState(queue: visible, hidden: rows.filter { !visibleIds.contains($0.id) })
        let sections = HostedPerri.sections(hostedPerri: ["studio": state], hosts: hosts, scope: .all,
                                            includePrimary: true, now: now)
        return try XCTUnwrap(sections.first)
    }

    private func assertBadge(_ expected: Int, _ rows: [PrQueueItem], file: StaticString = #filePath,
                             line: UInt = #line) throws {
        XCTAssertEqual(TabBadges.perri(primaryQueue: primaryQueue(rows), sections: []), expected,
                       "the primary's own queue", file: file, line: line)
        XCTAssertEqual(TabBadges.perri(primaryQueue: nil, sections: [try satelliteSection(rows)]), expected,
                       "a personal satellite's section", file: file, line: line)
    }

    private func assertHeader(_ expected: String, _ rows: [PrQueueItem], file: StaticString = #filePath,
                              line: UInt = #line) throws {
        XCTAssertEqual(try satelliteSection(rows).headerLine, expected, file: file, line: line)
    }

    // MARK: - The day

    func testTheFirstFrameSaysTwoNeedYouAndTheBadgeSaysTwo() throws {
        let rows = needsYou + waitingOnAuthor + approvedReplies + held + [checksFailing]

        try assertHeader("2 need you · 5 waiting on author · 1 approved with replies · 5 held · 1 checks failing", rows)
        try assertBadge(2, rows)
        XCTAssertEqual(TabBadges.perriLabel(count: 2), "Reviews: 2 pull requests need your review")
    }

    func testTheRowsAreBlockedInTheDaemonsOrderAndTheCollapsedOnesCarryTheirSpokenHeaders() throws {
        let rows = needsYou + waitingOnAuthor + approvedReplies + held + [checksFailing]

        let section = try satelliteSection(rows)

        XCTAssertEqual(section.groups.map(\.section), [.needsYou, .awaitingAuthor, .approvedReplies, .held, .checks])
        XCTAssertEqual(section.groups.map { $0.rows.map(\.item.number) },
                       [[101, 102], [111, 112, 113, 114, 115], [151], [121, 122, 123, 124, 125], [131]])
        let waiting = try XCTUnwrap(section.groups.first { $0.section == .awaitingAuthor })
        XCTAssertEqual(waiting.section.spokenHeader(count: waiting.rows.count, open: false),
                       "Waiting on author, 5 pull requests, collapsed")
    }

    func testARulePlacedRowReadsItsReasonOnceAndShowsNoTypedNote() throws {
        let rows = needsYou + waitingOnAuthor + held + [checksFailing]

        for item in rows where item.hidden?.setBy.kind == .rule {
            XCTAssertNil(PerriQueueRowText(item, now: now, zone: chicago).note, "#\(item.number)")
        }
        let major = try XCTUnwrap(rows.first { $0.number == 121 })
        let spoken = PerriQueueRowText(major, now: now, zone: chicago).spoken
        XCTAssertEqual(spoken.components(separatedBy: "Major bump · held by rule").count - 1, 1,
                       "the daemon's reason is the chip, and it is read once: \(spoken)")
        let vendor = try XCTUnwrap(rows.first { $0.number == 125 })
        XCTAssertEqual(PerriQueueRowText(vendor, now: now, zone: chicago).note, "Waiting on the vendor fix",
                       "what Perri typed is kept")
    }

    func testABumpThatTurnsGreenJoinsBumpsReadyAndTheBadgeStaysTwo() throws {
        let running = needsYou + waitingOnAuthor + held + [checksFailing, bump(green: false)]
        try assertHeader("2 need you · 5 waiting on author · 5 held · 2 checks failing", running)
        try assertBadge(2, running)

        let green = needsYou + [bump(green: true)] + waitingOnAuthor + approvedReplies + held + [checksFailing]

        try assertHeader(
            "2 need you · 1 bump ready · 5 waiting on author · 1 approved with replies · 5 held · 1 checks failing", green)
        try assertBadge(2, green)
        let r1 = try XCTUnwrap(green.first { $0.number == 141 })
        XCTAssertEqual(PerriQueueWording.bump(r1.queueFacts), "Patch · npm")
        let text = PerriQueueRowText(r1, now: now, zone: chicago)
        XCTAssertEqual(text.bump, "Patch · npm")
        XCTAssertEqual(text.section, .bumpsReady)
        XCTAssertEqual(text.chip, "Bump ready")
        XCTAssertEqual(try satelliteSection(green).groups.map(\.section),
                       [.needsYou, .bumpsReady, .awaitingAuthor, .approvedReplies, .held, .checks])
    }

    func testOnceBothPrsAreApprovedTheyLeaveNeedsYouAndTheBadgeIsZero() throws {
        let afterApproval = [bump(green: true)] + waitingOnAuthor + held + [checksFailing]

        try assertBadge(0, afterApproval)
        try assertHeader("0 need you · 1 bump ready · 5 waiting on author · 5 held · 1 checks failing", afterApproval)
        XCTAssertEqual(TabBadges.perriLabel(count: 0), "Reviews: no pull requests need your review")
        XCTAssertTrue(try satelliteSection(afterApproval).needsYou.isEmpty)
    }

    func testTheBadgeMovesOnlyWithNeedsYouThroughTheWholeDay() throws {
        let steps: [(rows: [PrQueueItem], badge: Int)] = [
            (needsYou + waitingOnAuthor + held + [checksFailing], 2),
            (needsYou + waitingOnAuthor + held + [checksFailing, bump(green: false)], 2),
            (needsYou + [bump(green: true)] + waitingOnAuthor + held + [checksFailing], 2),
            ([needsYou[1], bump(green: true)] + waitingOnAuthor + held + [checksFailing], 1),
            ([bump(green: true)] + waitingOnAuthor + held + [checksFailing], 0),
        ]
        for (index, step) in steps.enumerated() {
            XCTAssertEqual(TabBadges.perri(primaryQueue: primaryQueue(step.rows), sections: []), step.badge,
                           "step \(index)")
        }
    }
}
