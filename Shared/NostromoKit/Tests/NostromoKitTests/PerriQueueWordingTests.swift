// NostromoKit — PerriQueueWordingTests.swift
//
// The one wording table for the curated Perri queue. Every enum case is worded, an unknown value is
// worded neutrally, and no output is a raw enum word. The clock and the zone are injected:
// `now` is fixed and the zone is America/Chicago, so nothing here depends on the hour the suite runs.

import XCTest
@testable import NostromoKit

final class PerriQueueWordingTests: XCTestCase {

    // 2026-12-15 12:00:00 UTC is 06:00 on Tuesday 15 December in Chicago.
    private let now = Date(timeIntervalSince1970: 1_797_336_000)
    private let zone = TimeZone(identifier: "America/Chicago")!

    private func ago(_ seconds: TimeInterval) -> Date { now.addingTimeInterval(-seconds) }

    private func row(
        group: QueueGroup = .needsYou, chip: QueueReason = .reviewRequested,
        alsoReviewed: AlsoReviewed = AlsoReviewed.none
    ) -> PerriQueueRowFacts {
        PerriQueueRowFacts(
            repo: "example-org/app", number: 102, title: "Tidy the parser", author: "alice",
            group: group, chip: chip, alsoReviewed: alsoReviewed)
    }

    // MARK: - Header

    func test_headerLineMatchesTheSpecExample() {
        let counts = QueueCounts(needsYou: 2, bumpsReady: 3, awaitingAuthor: 5, held: 5, deferred: 0, ignored: 0, ciNotReady: 1)
        XCTAssertEqual(
            PerriQueueWording.headerLine(counts),
            "2 need you · 3 bumps ready · 5 waiting on author · 5 held · 1 checks failing")
    }

    func test_headerLineAndSpokenHeaderMentionApprovedWithRepliesOnlyAboveZero() {
        XCTAssertEqual(
            PerriQueueWording.headerLine(QueueCounts(needsYou: 1, awaitingAuthor: 2, approvedReplies: 1, held: 3)),
            "1 needs you · 2 waiting on author · 1 approved with replies · 3 held")
        XCTAssertEqual(
            PerriQueueWording.headerLine(QueueCounts(approvedReplies: 4)), "0 need you · 4 approved with replies")
        XCTAssertFalse(PerriQueueWording.headerLine(QueueCounts(needsYou: 1)).contains("approved"))
        XCTAssertEqual(
            PerriQueueWording.headerSpoken(QueueCounts(needsYou: 1, awaitingAuthor: 2, approvedReplies: 2), revision: 1),
            "1 pull request needs you, 2 waiting on the author and 2 approved with replies since.")
        XCTAssertFalse(PerriQueueWording.headerSpoken(QueueCounts(needsYou: 1), revision: 1).contains("approved"))
    }

    func test_anApprovedRepliesRowSaysItWasApprovedAtThisCommitAndWhatBringsItBack() {
        let want = "Approved at this commit · comes back on a new commit, a mention or a new review request"
        let noHidden = row(group: .approvedReplies, chip: .authorReplied)
        XCTAssertNil(noHidden.setBy)
        XCTAssertEqual(PerriQueueWording.hiddenLine(noHidden, now: now, zone: zone), want)
        var byRule = noHidden
        byRule.setBy = PerriSetBy(kind: .rule)
        byRule.setAt = ago(3_600)
        XCTAssertEqual(PerriQueueWording.hiddenLine(byRule, now: now, zone: zone), want)
    }

    func test_anApprovedRepliesChipStaysAuthorRepliedWithTheAlsoReviewedSuffix() {
        XCTAssertEqual(
            PerriQueueWording.chip(row(group: .approvedReplies, chip: .authorReplied), now: now), "Author replied")
        XCTAssertEqual(
            PerriQueueWording.chip(row(group: .approvedReplies, chip: .authorReplied, alsoReviewed: .reviewed), now: now),
            "Author replied + also reviewed by someone else")
    }

    func test_headerLineLeavesOutZeroGroupsButAlwaysShowsNeedsYou() {
        XCTAssertEqual(PerriQueueWording.headerLine(QueueCounts()), "0 need you")
        XCTAssertEqual(PerriQueueWording.headerLine(QueueCounts(held: 2)), "0 need you · 2 held")
    }

    func test_headerLineUsesSingularAndPluralForms() {
        XCTAssertEqual(PerriQueueWording.headerLine(QueueCounts(needsYou: 1)), "1 needs you")
        XCTAssertEqual(PerriQueueWording.headerLine(QueueCounts(needsYou: 2)), "2 need you")
        XCTAssertEqual(PerriQueueWording.headerLine(QueueCounts(bumpsReady: 1)), "0 need you · 1 bump ready")
        XCTAssertEqual(PerriQueueWording.headerLine(QueueCounts(bumpsReady: 4)), "0 need you · 4 bumps ready")
    }

    func test_headerLineAddsDeferredAndIgnoredTogether() {
        XCTAssertEqual(
            PerriQueueWording.headerLine(QueueCounts(needsYou: 1, deferred: 2, ignored: 3)),
            "1 needs you · 5 deferred or ignored")
        XCTAssertEqual(
            PerriQueueWording.headerLine(QueueCounts(deferred: 0, ignored: 1)),
            "0 need you · 1 deferred or ignored")
    }

    func test_headerSpokenIsOneSentence() {
        let counts = QueueCounts(needsYou: 2, bumpsReady: 3, awaitingAuthor: 5, held: 5, deferred: 1, ignored: 1, ciNotReady: 1)
        let spoken = PerriQueueWording.headerSpoken(counts, revision: 4)
        XCTAssertEqual(
            spoken,
            "2 pull requests need you, 3 bumps are ready to approve together, 5 waiting on the author, "
                + "5 held, 2 deferred or ignored and 1 with checks failing or pending.")
        XCTAssertEqual(spoken.filter { $0 == "." }.count, 1, "one sentence")
    }

    func test_headerSpokenForASingleRowAndForAnEmptyQueue() {
        XCTAssertEqual(
            PerriQueueWording.headerSpoken(QueueCounts(needsYou: 1), revision: 1), "1 pull request needs you.")
        XCTAssertEqual(
            PerriQueueWording.headerSpoken(QueueCounts(), revision: 1), "0 pull requests need you.")
    }

    func test_headerSpokenBeforeTheQueueHasPublishedSaysSoRatherThanZero() {
        XCTAssertEqual(
            PerriQueueWording.headerSpoken(QueueCounts(), revision: nil), "The review queue has not loaded yet.")
    }

    // MARK: - Group titles

    func test_groupTitlesCoverEveryGroup() {
        let want: [QueueGroup: String] = [
            .needsYou: "Needs you",
            .bumpsReady: "Bumps ready to approve together",
            .awaitingAuthor: "Waiting on author",
            .approvedReplies: "Approved, replies",
            .held: "Held",
            .deferred: "Deferred / ignored",
            .ignored: "Deferred / ignored",
            .ciNotReady: "Checks failing or pending",
            .unknown: "In another group",
        ]
        XCTAssertEqual(Set(want.keys), Set(QueueGroup.allCases), "a group was added without wording")
        for (group, title) in want { XCTAssertEqual(PerriQueueWording.groupTitle(group), title, "\(group)") }
    }

    // MARK: - Chips

    func test_everyChipHasItsWording() {
        let want: [QueueReason: String] = [
            .reviewRequested: "Review requested",
            .reviewRequestedAgain: "Review requested again",
            .newPr: "New PR",
            .authorReplied: "Author replied",
            .newCommits: "New commits",
            .reviewDismissed: "Your review was dismissed",
            .mentionedYou: "Mentioned you",
            .readyAgain: "Ready for review again",
            .bumpReady: "Bump ready",
            .waitingChangesRequested: "Changes requested",
            .waitingCommented: "Commented",
            .heldRuleMajor: "Major bump · held by rule",
            .heldRuleActions: "GitHub Actions bump · held by rule",
            .heldRuleOurCommits: "Has our commits: needs someone else's approval",
            .heldRuleUnknownUpdate: "Unknown update · held by rule",
            .newTargetVersion: "New version since it was held",
            .checksFailing: "Checks failing",
            .checksRunning: "Checks running",
            .factsMissing: "Details not loaded yet",
            .manualHold: "Held",
            .manualDefer: "Deferred",
            .manualIgnore: "Ignored",
            .shownByHand: "Shown by you",
            .unknown: "Other",
        ]
        XCTAssertEqual(Set(want.keys), Set(QueueReason.allCases), "a reason was added without wording")
        for (chip, text) in want {
            XCTAssertEqual(PerriQueueWording.chip(row(chip: chip), now: now), text, "\(chip)")
        }
    }

    func test_changesRequestedIsRelativeToTheInjectedNow() {
        var r = row(chip: .waitingChangesRequested)
        r.reviewedAt = ago(2 * 86_400 + 3_600)
        XCTAssertEqual(PerriQueueWording.chip(r, now: now), "Changes requested 2 days ago")
        r.reviewedAt = ago(30)
        XCTAssertEqual(PerriQueueWording.chip(r, now: now), "Changes requested just now")
        r.reviewedAt = ago(5 * 3_600)
        XCTAssertEqual(PerriQueueWording.chip(r, now: now), "Changes requested 5 hours ago")
        r.reviewedAt = ago(86_400)
        XCTAssertEqual(PerriQueueWording.chip(r, now: now), "Changes requested 1 day ago")
        r.reviewedAt = ago(21 * 86_400)
        XCTAssertEqual(PerriQueueWording.chip(r, now: now), "Changes requested 3 weeks ago")
    }

    func test_aReviewInTheFutureIsJustNow() {
        var r = row(chip: .waitingChangesRequested)
        r.reviewedAt = now.addingTimeInterval(600)
        XCTAssertEqual(PerriQueueWording.chip(r, now: now), "Changes requested just now")
    }

    func test_anotherReviewerAddsItsSuffix() {
        XCTAssertEqual(
            PerriQueueWording.chip(row(chip: .reviewRequested, alsoReviewed: .reviewed), now: now),
            "Review requested + also reviewed by someone else")
        XCTAssertEqual(
            PerriQueueWording.chip(row(chip: .newCommits, alsoReviewed: .changesRequested), now: now),
            "New commits + also changes requested by someone else")
        XCTAssertEqual(
            PerriQueueWording.chip(row(chip: .newCommits, alsoReviewed: .unknown), now: now), "New commits",
            "an unknown value adds nothing rather than a raw word")
    }

    // MARK: - Hidden rows

    private func hidden(
        by kind: SetByKind, label: String = "", at: Date?, until: Date? = nil, back: [Resurface],
        group: QueueGroup = .deferred
    ) -> PerriQueueRowFacts {
        var r = row(group: group, chip: .manualDefer)
        r.setBy = PerriSetBy(kind: kind, label: label)
        r.setAt = at
        r.until = until
        r.resurfaceOn = back
        return r
    }

    func test_perriYesterdayWithinTheWeekIsTheWeekday() {
        // 3 days before Tuesday 15 December 06:00 Chicago is Saturday 12 December.
        let r = hidden(by: .perri, label: "perri", at: ago(3 * 86_400), back: [.newHead])
        XCTAssertEqual(PerriQueueWording.hiddenLine(r, now: now, zone: zone), "Perri, Sat · comes back on a new commit")
    }

    func test_theWeekdayIsTheOneInTheGivenZone() {
        // 04:00 UTC on Sunday 13 Dec is still Saturday 12 Dec in Chicago, and Sunday in UTC.
        let when = Date(timeIntervalSince1970: 1_797_134_400)
        let r = hidden(by: .perri, at: when, back: [.newHead])
        XCTAssertEqual(PerriQueueWording.hiddenLine(r, now: now, zone: zone), "Perri, Sat · comes back on a new commit")
        XCTAssertEqual(
            PerriQueueWording.hiddenLine(r, now: now, zone: TimeZone(identifier: "UTC")!),
            "Perri, Sun · comes back on a new commit")
    }

    func test_theOperatorOnADeviceJustNow() {
        let r = hidden(by: .operator, label: "iPhone", at: ago(20), until: untilDate(2026, 12, 22), back: [.until])
        XCTAssertEqual(
            PerriQueueWording.hiddenLine(r, now: now, zone: zone), "you on iPhone just now · comes back 22 Dec")
    }

    func test_anOperatorWithNoDeviceNameIsJustYou() {
        let r = hidden(by: .operator, at: ago(3 * 3_600), back: [.newHead])
        XCTAssertEqual(
            PerriQueueWording.hiddenLine(r, now: now, zone: zone), "you 3 hours ago · comes back on a new commit")
    }

    func test_aStateOlderThanAWeekIsTheDayAndMonth() {
        let r = hidden(by: .perri, at: ago(20 * 86_400), back: [.newHead])
        XCTAssertEqual(PerriQueueWording.hiddenLine(r, now: now, zone: zone), "Perri, 25 Nov · comes back on a new commit")
    }

    func test_theBumpsVersionAndTheReRequestPhrases() {
        var rule = hidden(by: .rule, at: nil, back: [.targetVersion], group: .held)
        rule.chip = .heldRuleMajor
        XCTAssertEqual(
            PerriQueueWording.hiddenLine(rule, now: now, zone: zone),
            "Held by rule · comes back when the bump's version changes")
        let asked = hidden(by: .perri, at: ago(30), back: [.rerequested])
        XCTAssertEqual(
            PerriQueueWording.hiddenLine(asked, now: now, zone: zone),
            "Perri just now · comes back when someone asks you again")
    }

    func test_severalWaysBackAreJoined() {
        let r = hidden(by: .perri, at: ago(30), until: untilDate(2026, 12, 22), back: [.rerequested, .until, .newHead])
        XCTAssertEqual(
            PerriQueueWording.hiddenLine(r, now: now, zone: zone),
            "Perri just now · comes back on a new commit, 22 Dec or when someone asks you again")
    }

    func test_anAutomaticWaitingRowSaysWhatBringsItBack() {
        var waiting = row(group: .awaitingAuthor, chip: .waitingChangesRequested)
        XCTAssertEqual(PerriQueueWording.hiddenLine(waiting, now: now, zone: zone), "Comes back when the author replies")
        waiting.group = .ciNotReady
        XCTAssertEqual(PerriQueueWording.hiddenLine(waiting, now: now, zone: zone), "Comes back when checks pass")
        waiting.group = .held
        XCTAssertEqual(PerriQueueWording.hiddenLine(waiting, now: now, zone: zone), "")
    }

    func test_everyWhoHasItsWording() {
        let wants: [SetByKind: String] = [
            .operator: "you on Studio just now",
            .perri: "Perri just now",
            .rule: "Placed by rule",
            .import: "Imported from Perri's notes just now",
            .unknown: "Someone just now",
        ]
        XCTAssertEqual(Set(wants.keys), Set(SetByKind.allCases), "a setter was added without wording")
        for (kind, text) in wants {
            let r = hidden(by: kind, label: kind == .operator ? "Studio" : "", at: ago(10), back: [])
            XCTAssertEqual(PerriQueueWording.hiddenLine(r, now: now, zone: zone), text, "\(kind)")
        }
    }

    func test_aRuleSaysWhatItDidAndNeverWhen() {
        func line(_ group: QueueGroup) -> String {
            let r = hidden(by: .rule, at: ago(10), back: [], group: group)
            return PerriQueueWording.hiddenLine(r, now: now, zone: zone)
        }
        XCTAssertEqual(line(.held), "Held by rule")
        XCTAssertEqual(line(.awaitingAuthor), "Waiting on the author · comes back when the author replies")
        XCTAssertEqual(line(.ciNotReady), "Checks not ready · comes back when checks pass")
        XCTAssertEqual(line(.deferred), "Placed by rule")
    }

    func test_everyResurfaceHasItsWording() {
        let wants: [Resurface: String] = [
            .newHead: "comes back on a new commit",
            .until: "comes back 22 Dec",
            .rerequested: "comes back when someone asks you again",
            .targetVersion: "comes back when the bump's version changes",
            .authorActivity: "comes back when the author replies",
            .checksGreen: "comes back when checks pass",
        ]
        XCTAssertEqual(Set(wants.keys).union([.unknown]), Set(Resurface.allCases), "a way back was added without wording")
        for (way, text) in wants {
            let r = hidden(by: .perri, at: ago(10), until: untilDate(2026, 12, 22), back: [way])
            XCTAssertEqual(PerriQueueWording.hiddenLine(r, now: now, zone: zone), "Perri just now · \(text)", "\(way)")
        }
        let unknown = hidden(by: .perri, at: ago(10), back: [.unknown])
        XCTAssertEqual(PerriQueueWording.hiddenLine(unknown, now: now, zone: zone), "Perri just now")
    }

    func test_aUntilWithNoDateSaysNothingRatherThanGuessing() {
        let r = hidden(by: .perri, at: ago(10), until: nil, back: [.until])
        XCTAssertEqual(PerriQueueWording.hiddenLine(r, now: now, zone: zone), "Perri just now")
    }

    func test_theNoteIsOnlyThereWhenSomeoneTypedOne() {
        var r = row(group: .held)
        XCTAssertNil(PerriQueueWording.note(r))
        r.note = "waiting on the schema review"
        XCTAssertEqual(PerriQueueWording.note(r), "waiting on the schema review")
    }

    // MARK: - Bumps

    func test_bumpNamesTheSizeAndTheEcosystem() {
        func bump(_ size: UpdateType?, _ eco: Ecosystem?) -> String? {
            var r = row()
            r.isDependabot = true
            r.updateType = size
            r.ecosystem = eco
            return PerriQueueWording.bump(r)
        }
        XCTAssertEqual(bump(.patch, .npm), "Patch · npm")
        XCTAssertEqual(bump(.minor, .composer), "Minor · Composer")
        XCTAssertEqual(bump(.major, .actions), "Major · GitHub Actions")
        XCTAssertEqual(bump(.major, .other), "Major · Other")
        XCTAssertEqual(bump(nil, .npm), "Update · npm", "a group update names no size")
        XCTAssertEqual(bump(.patch, nil), "Patch")
        XCTAssertEqual(bump(.unknown, .unknown), "Other · Other")
        XCTAssertNil(PerriQueueWording.bump(row()), "a person's PR is not a bump")
    }

    func test_everyUpdateTypeAndEcosystemIsWorded() {
        for size in UpdateType.allCases {
            for eco in Ecosystem.allCases {
                var r = row()
                r.isDependabot = true
                r.updateType = size
                r.ecosystem = eco
                let text = PerriQueueWording.bump(r)
                XCTAssertNotNil(text)
                assertNeutral(text ?? "", "\(size) \(eco)")
            }
        }
    }

    // MARK: - Spoken rows and actions

    func test_spokenRowForARowThatNeedsYou() {
        var r = row(chip: .reviewRequested, alsoReviewed: .reviewed)
        r.ciState = .success
        XCTAssertEqual(
            PerriQueueWording.spokenRow(r, now: now, zone: zone),
            "Pull request 102, Tidy the parser, in example-org/app by alice. "
                + "Review requested + also reviewed by someone else. checks passing.")
    }

    func test_spokenRowForAHiddenBump() {
        var r = hidden(by: .rule, at: nil, back: [.targetVersion], group: .held)
        r.chip = .heldRuleMajor
        r.isDependabot = true
        r.updateType = .major
        r.ecosystem = .npm
        r.ciState = .failure
        XCTAssertEqual(
            PerriQueueWording.spokenRow(r, now: now, zone: zone),
            "Pull request 102, Tidy the parser, in example-org/app by alice. Major bump · held by rule. "
                + "Major · npm. checks failing. Held. Held by rule · comes back when the bump's version changes.")
    }

    func test_actionNamesAreTheFiveMenuItems() {
        XCTAssertEqual(
            PerriQueueWording.actionNames, ["Defer…", "Ignore…", "Hold…", "Show in Needs you", "History"])
        XCTAssertEqual(PerriQueueAction.allCases.count, 5)
    }

    // MARK: - Never a raw word

    private let rawWords: Set<String> = {
        var words = Set<String>()
        words.formUnion(QueueGroup.allCases.map(\.rawValue))
        words.formUnion(QueueReason.allCases.map(\.rawValue))
        words.formUnion(AlsoReviewed.allCases.map(\.rawValue))
        words.formUnion(MyVerdict.allCases.map(\.rawValue))
        words.formUnion(UpdateType.allCases.map(\.rawValue))
        words.formUnion(Ecosystem.allCases.map(\.rawValue))
        words.formUnion(ManualState.allCases.map(\.rawValue))
        words.formUnion(SetByKind.allCases.map(\.rawValue))
        words.formUnion(Resurface.allCases.map(\.rawValue))
        words.formUnion(["success", "failure", "pending"])
        return words
    }()

    private func assertNeutral(_ text: String, _ context: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertFalse(text.contains("_"), "\(context): \"\(text)\" has an underscore", file: file, line: line)
        XCTAssertFalse(rawWords.contains(text), "\(context): \"\(text)\" is a raw enum word", file: file, line: line)
        for word in rawWords where word.contains("_") {
            XCTAssertFalse(text.contains(word), "\(context): \"\(text)\" contains the raw word \(word)", file: file, line: line)
        }
    }

    func test_noWordAnyCaseProducesIsARawEnumWord() {
        for group in QueueGroup.allCases {
            assertNeutral(PerriQueueWording.groupTitle(group), "title \(group)")
            for chip in QueueReason.allCases {
                for also in AlsoReviewed.allCases {
                    for ci in [CiState.unknown, .pending, .success, .failure] {
                        var r = row(group: group, chip: chip, alsoReviewed: also)
                        r.ciState = ci
                        r.reviewedAt = ago(2 * 86_400)
                        r.note = ""
                        r.isDependabot = true
                        r.updateType = .unknown
                        r.ecosystem = .unknown
                        r.setBy = PerriSetBy(kind: .unknown)
                        r.setAt = ago(60)
                        r.resurfaceOn = Resurface.allCases
                        r.until = ago(-86_400)
                        let context = "\(group)/\(chip)/\(also)/\(ci)"
                        assertNeutral(PerriQueueWording.chip(r, now: now), "chip \(context)")
                        assertNeutral(PerriQueueWording.hiddenLine(r, now: now, zone: zone), "line \(context)")
                        assertNeutral(PerriQueueWording.spokenRow(r, now: now, zone: zone), "spoken \(context)")
                    }
                }
            }
        }
        for kind in SetByKind.allCases {
            var r = row(group: .held)
            r.setBy = PerriSetBy(kind: kind)
            r.setAt = ago(60)
            assertNeutral(PerriQueueWording.hiddenLine(r, now: now, zone: zone), "who \(kind)")
        }
        for action in PerriQueueAction.allCases {
            assertNeutral(PerriQueueWording.actionName(action), "action \(action)")
        }
    }

    func test_anUnknownValueOfEachEnumIsWordedNeutrally() {
        XCTAssertEqual(PerriQueueWording.groupTitle(.unknown), "In another group")
        XCTAssertEqual(PerriQueueWording.chip(row(chip: .unknown), now: now), "Other")
        XCTAssertEqual(PerriQueueWording.chip(row(chip: .reviewRequested, alsoReviewed: .unknown), now: now), "Review requested")
        var r = row()
        r.isDependabot = true
        r.updateType = .unknown
        r.ecosystem = .unknown
        XCTAssertEqual(PerriQueueWording.bump(r), "Other · Other")
        r.setBy = PerriSetBy(kind: .unknown)
        r.setAt = ago(10)
        XCTAssertEqual(PerriQueueWording.hiddenLine(r, now: now, zone: zone), "Someone just now")
    }

    func test_wordingDoesNotDependOnTheCallersLocale() {
        // The weekday and month come from a fixed locale, not the device's.
        let r = hidden(by: .perri, at: ago(3 * 86_400), until: untilDate(2026, 12, 22), back: [.until])
        XCTAssertEqual(PerriQueueWording.hiddenLine(r, now: now, zone: zone), "Perri, Sat · comes back 22 Dec")
    }

    // MARK: - Helpers

    /// Midnight Chicago of the given day, as the daemon stores an `until` given as a date.
    private func untilDate(_ year: Int, _ month: Int, _ day: Int) -> Date {
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = zone
        return cal.date(from: DateComponents(year: year, month: month, day: day, hour: 0))!
    }
}
