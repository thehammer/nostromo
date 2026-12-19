// NostromoKit — PerriQueueModelTests.swift
//
// What the curated Perri queue says and offers, written once for the Mac pane and the phone and iPad
// tab. What these guard:
//   * a row the daemon placed by a rule has no typed note (the chip says why), while a note a person
//     or Perri typed is kept; the reason is read once in the spoken row;
//   * a row with no group, or one this build does not know, needs the operator: it is in Needs you,
//     worded "In another group" when the word was unknown, and never in a collapsed block;
//   * the blocks, their fixed order, their spoken headers;
//   * what a row offers: no write on a Checks row or on a Mac whose store is off, and Defer, Ignore and
//     Hold only where the operator can still park a PR;
//   * the Defer, Ignore and Hold sheet follows the daemon's own note rules (140 scalars, no control or
//     hidden characters, a person that is a plain login) and builds exactly the request to be signed.
//
// `now` and the zone are injected everywhere: nothing here depends on the hour the suite runs.

import XCTest
@testable import NostromoKit

final class PerriQueueModelTests: XCTestCase {

    // 2026-12-15 12:00:00 UTC is 06:00 on Tuesday 15 December in Chicago.
    private let now = Date(timeIntervalSince1970: 1_797_336_000)
    private let chicago = TimeZone(identifier: "America/Chicago")!

    private var calendar: Calendar {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = chicago
        return calendar
    }

    private let repo = "example-org/app"

    // MARK: - Builders

    private func queueItem(_ number: Int = 102, group: QueueGroup? = nil, chip: QueueReason? = nil,
                           ci: CiState = .success, dependabot: PerriDependabotFacts? = nil,
                           hidden: PerriHiddenFacts? = nil) -> PrQueueItem {
        PrQueueItem(repo: repo, number: number, title: "Tidy the parser", author: "alice", bucket: "needs_review",
                    newActivity: false, url: "https://github.com/\(repo)/pull/\(number)", ciState: ci,
                    headSha: "sha-\(number)", group: group, chip: chip, dependabot: dependabot, hidden: hidden)
    }

    private func listItem(_ number: Int = 102, group: QueueGroup? = nil, chip: QueueReason? = nil,
                          state: ManualState? = nil, reason: String? = nil, setBy: PerriSetBy? = nil,
                          updateType: UpdateType? = nil, ecosystem: Ecosystem? = nil) -> PrListItemModel {
        PrListItemModel(repo: repo, number: number, title: "Tidy the parser", author: "alice", bucket: "needs_review",
                        ciState: .success, newActivity: false, url: "https://github.com/\(repo)/pull/\(number)",
                        headSha: "sha-\(number)", group: group, chip: chip, state: state, reason: reason,
                        setBy: setBy, updateType: updateType, ecosystem: ecosystem)
    }

    private let rule = PerriSetBy(kind: .rule)

    private func rowText(_ item: PrQueueItem) -> PerriQueueRowText { PerriQueueRowText(item, now: now, zone: chicago) }
    private func rowText(_ item: PrListItemModel) -> PerriQueueRowText { PerriQueueRowText(item, now: now, zone: chicago) }

    private func occurrences(of needle: String, in text: String) -> Int {
        text.components(separatedBy: needle).count - 1
    }

    private func newDraft(_ kind: PerriQueueActionDraft.Kind) -> PerriQueueActionDraft {
        PerriQueueActionDraft(kind: kind, now: now, calendar: calendar)
    }

    // MARK: - A rule's note is not a typed note

    func test_aRowARulePlacedHasNoNoteOnEitherWireShapeAndTheChipIsTheOnlyReason() {
        let written = "Written by the daemon for the rule"
        let held = queueItem(121, group: .held, chip: .heldRuleMajor,
                             hidden: PerriHiddenFacts(state: .held, reason: written, setBy: rule,
                                                      resurfaceOn: [.targetVersion]))
        let listed = listItem(121, group: .held, chip: .heldRuleMajor, state: .held, reason: written, setBy: rule)

        for facts in [held.queueFacts, listed.queueFacts] {
            XCTAssertEqual(facts.note, "")
            XCTAssertNil(PerriQueueWording.note(facts))
        }
        for row in [rowText(held), rowText(listed)] {
            XCTAssertNil(row.note)
            XCTAssertEqual(row.chip, "Major bump · held by rule")
            XCTAssertFalse(row.spoken.contains(written), row.spoken)
            XCTAssertEqual(occurrences(of: row.chip, in: row.spoken), 1, "the reason is read once: \(row.spoken)")
        }
    }

    func test_aRuleRowWhoseNoteRepeatsTheChipDoesNotSayItTwice() {
        let row = rowText(listItem(111, group: .awaitingAuthor, chip: .waitingChangesRequested,
                                   reason: "Changes requested", setBy: rule))

        XCTAssertNil(row.note)
        XCTAssertEqual(occurrences(of: "Changes requested", in: row.spoken), 1, row.spoken)
    }

    func test_aNoteAPersonOrPerriTypedIsKeptAndReadOnce() {
        let typed = "waiting on the schema review"
        for setBy in [PerriSetBy(kind: .operator, label: "test-mac"), PerriSetBy(kind: .perri, label: "perri")] {
            let queued = queueItem(131, group: .deferred, chip: .manualDefer,
                                   hidden: PerriHiddenFacts(state: .deferred, reason: typed, deferredTo: "dave",
                                                            setBy: setBy, setAt: now.addingTimeInterval(-3_600)))
            let listed = listItem(131, group: .deferred, chip: .manualDefer, state: .deferred, reason: typed,
                                  setBy: setBy)

            XCTAssertEqual(queued.queueFacts.note, typed, "\(setBy.kind)")
            XCTAssertEqual(listed.queueFacts.note, typed, "\(setBy.kind)")
            for row in [rowText(queued), rowText(listed)] {
                XCTAssertEqual(row.note, typed)
                XCTAssertEqual(occurrences(of: typed, in: row.spoken), 1, row.spoken)
            }
        }
    }

    func test_aNoteOnARowInNeedsYouIsNotShownAsAHiddenRowsNote() {
        let row = rowText(queueItem(5, group: .needsYou, chip: .shownByHand,
                                    hidden: PerriHiddenFacts(state: .shownByHand, reason: "shown on purpose",
                                                             setBy: PerriSetBy(kind: .operator, label: "test-mac"))))

        XCTAssertNil(row.note)
        XCTAssertNil(row.hiddenLine)
    }

    // MARK: - An unknown or missing group needs the operator

    func test_aMissingGroupIsNeedsYouAndWasNotUnknownOnEitherWireShape() {
        let missing = [queueItem(1, group: nil, chip: .newPr).queueFacts, listItem(1, group: nil, chip: .newPr).queueFacts]
        for facts in missing {
            XCTAssertEqual(facts.group, .needsYou)
            XCTAssertFalse(facts.groupWasUnknown)
        }
    }

    func test_anUnknownGroupIsNeedsYouAndSaysItWasUnknownOnEitherWireShape() {
        for facts in [queueItem(1, group: .unknown).queueFacts, listItem(1, group: .unknown).queueFacts] {
            XCTAssertEqual(facts.group, .needsYou)
            XCTAssertTrue(facts.groupWasUnknown)
        }
    }

    func test_aKnownGroupIsKeptAsItIs() {
        for group in QueueGroup.allCases where group != .unknown {
            XCTAssertEqual(queueItem(1, group: group).queueFacts.group, group)
            XCTAssertEqual(listItem(1, group: group).queueFacts.group, group)
            XCTAssertFalse(queueItem(1, group: group).queueFacts.groupWasUnknown)
        }
    }

    func test_anUnknownGroupRowSaysInAnotherGroupAndIsNeverInACollapsedBlock() {
        let rows = [rowText(queueItem(1, group: .unknown, chip: .reviewRequested)),
                    rowText(listItem(1, group: .unknown, chip: .reviewRequested))]
        for row in rows {
            XCTAssertEqual(row.chip, "In another group")
            XCTAssertEqual(PerriQueueRowText.unknownGroupChip, "In another group")
            XCTAssertEqual(row.section, .needsYou)
            XCTAssertFalse(row.section.isCollapsible)
            XCTAssertNil(row.hiddenLine)
            XCTAssertNil(row.note)
            XCTAssertTrue(row.spoken.contains("In another group"), row.spoken)
        }
    }

    func test_aMissingGroupRowKeepsItsOwnChipWordsAndIsInNeedsYou() {
        let row = rowText(queueItem(1, group: nil, chip: .reviewRequested))

        XCTAssertEqual(row.chip, "Review requested")
        XCTAssertEqual(row.section, .needsYou)
    }

    func test_theHiddenStateOfAListedRowIsTheStateTheFrameSaid() {
        XCTAssertEqual(listItem(1, group: .deferred, state: .deferred).queueFacts.hiddenState, .deferred)
        XCTAssertEqual(listItem(1, group: .held, state: .held).queueFacts.hiddenState, .held)
        XCTAssertNil(listItem(1, group: .needsYou).queueFacts.hiddenState)
    }

    func test_aQueueRowsHiddenStateIsTheOneItsHiddenFactsSay() {
        let row = queueItem(1, group: .ignored, hidden: PerriHiddenFacts(state: .ignored, reason: "no",
                                                                         setBy: PerriSetBy(kind: .operator)))
        XCTAssertEqual(row.queueFacts.hiddenState, .ignored)
        XCTAssertNil(queueItem(2, group: .needsYou).queueFacts.hiddenState)
    }

    func test_aRowTextHasTheTitleTheSubtitleAndTheBumpWords() {
        let bump = rowText(listItem(141, group: .bumpsReady, chip: .bumpReady, updateType: .patch, ecosystem: .npm))
        let plain = rowText(listItem(102, group: .needsYou, chip: .newPr))

        XCTAssertEqual(bump.bump, "Patch · npm")
        XCTAssertNil(plain.bump)
        XCTAssertEqual(plain.title, "Tidy the parser")
        XCTAssertEqual(plain.subtitle, "example-org/app #102 • alice")
        XCTAssertEqual(bump.section, .bumpsReady)
    }

    // MARK: - Sections

    func test_everyGroupGoesInItsBlockAndDeferredAndIgnoredShareOne() {
        let expected: [(QueueGroup?, PerriQueueSection)] = [
            (.needsYou, .needsYou), (.bumpsReady, .bumpsReady), (.awaitingAuthor, .awaitingAuthor), (.approvedReplies, .approvedReplies), (.held, .held),
            (.deferred, .parked), (.ignored, .parked), (.ciNotReady, .checks),
            (.unknown, .needsYou), (nil, .needsYou),
        ]
        for (group, section) in expected {
            XCTAssertEqual(PerriQueueSection.of(group), section, "\(String(describing: group))")
        }
    }

    func test_theGroupARowIsWordedAsIsItsOwnOrNeedsYou() {
        XCTAssertEqual(PerriQueueSection.group(of: nil), .needsYou)
        XCTAssertEqual(PerriQueueSection.group(of: .unknown), .needsYou)
        for group in QueueGroup.allCases where group != .unknown {
            XCTAssertEqual(PerriQueueSection.group(of: group), group)
        }
    }

    func test_theBlocksAreDrawnInTheFixedOrder() {
        XCTAssertEqual(PerriQueueSection.order, [.needsYou, .bumpsReady, .awaitingAuthor, .approvedReplies, .held, .parked, .checks])
        XCTAssertEqual(Set(PerriQueueSection.order), Set(PerriQueueSection.allCases), "no block is left out of the order")
    }

    func test_onlyNeedsYouIsNotCollapsible() {
        for section in PerriQueueSection.allCases {
            XCTAssertEqual(section.isCollapsible, section != .needsYou, "\(section)")
        }
    }

    func test_theBlockTitlesAreTheWordingTablesTitles() {
        XCTAssertEqual(PerriQueueSection.needsYou.title, "Needs you")
        XCTAssertEqual(PerriQueueSection.bumpsReady.title, "Bumps ready to approve together")
        XCTAssertEqual(PerriQueueSection.awaitingAuthor.title, "Waiting on author")
        XCTAssertEqual(PerriQueueSection.approvedReplies.title, "Approved, replies")
        XCTAssertEqual(PerriQueueSection.held.title, "Held")
        XCTAssertEqual(PerriQueueSection.parked.title, "Deferred / ignored")
        XCTAssertEqual(PerriQueueSection.checks.title, "Checks failing or pending")
        XCTAssertEqual(PerriQueueSection.emptyNeedsYou, "Nothing needs you")
    }

    func test_aBlocksSpokenHeaderSaysItsCountAndWhetherItIsOpen() {
        XCTAssertEqual(PerriQueueSection.awaitingAuthor.spokenHeader(count: 5, open: false),
                       "Waiting on author, 5 pull requests, collapsed")
        XCTAssertEqual(PerriQueueSection.approvedReplies.spokenHeader(count: 2, open: false),
                       "Approved, replies, 2 pull requests, collapsed")
        XCTAssertEqual(PerriQueueSection.held.spokenHeader(count: 1, open: true), "Held, 1 pull request, expanded")
        XCTAssertEqual(PerriQueueSection.checks.spokenHeader(count: 0, open: false),
                       "Checks failing or pending, 0 pull requests, collapsed")
        XCTAssertEqual(PerriQueueSection.awaitingAuthor.headingWithCount(5), "Waiting on author, 5")
    }

    // MARK: - What a row offers

    func test_needsYouAndBumpsReadyOfferDeferIgnoreAndHoldAndHistory() {
        for section in [PerriQueueSection.needsYou, .bumpsReady] {
            for store in [PerriQueueStore.home, .replica] {
                XCTAssertEqual(PerriQueueActionPolicy.writes(in: section, store: store), [.deferPR, .ignore, .hold])
                XCTAssertEqual(PerriQueueActionPolicy.actions(in: section, store: store),
                               [.deferPR, .ignore, .hold, .history])
            }
        }
    }

    func test_anApprovedRepliesRowOffersDeferIgnoreHoldAndHistoryButNeverShowInNeedsYou() {
        for store in [PerriQueueStore.home, .replica] {
            XCTAssertEqual(PerriQueueActionPolicy.writes(in: .approvedReplies, store: store), [.deferPR, .ignore, .hold])
            XCTAssertEqual(PerriQueueActionPolicy.actions(in: .approvedReplies, store: store),
                           [.deferPR, .ignore, .hold, .history])
        }
        XCTAssertEqual(PerriQueueActionPolicy.writes(in: .approvedReplies, store: .off), [])
        XCTAssertEqual(PerriQueueActionPolicy.actions(in: .approvedReplies, store: .off), [.history])
        XCTAssertFalse(PerriQueueSection.approvedReplies.allowsShowInNeedsYou)
        XCTAssertTrue(PerriQueueSection.approvedReplies.isHidden)
        XCTAssertTrue(PerriQueueSection.approvedReplies.isCollapsible)
    }

    func test_awaitingHeldAndParkedRowsOfferShowInNeedsYou() {
        for section in [PerriQueueSection.awaitingAuthor, .held, .parked] {
            XCTAssertEqual(PerriQueueActionPolicy.writes(in: section, store: .home), [.showInNeedsYou])
            XCTAssertEqual(PerriQueueActionPolicy.writes(in: section, store: .replica), [.showInNeedsYou])
            XCTAssertEqual(PerriQueueActionPolicy.actions(in: section, store: .home), [.showInNeedsYou, .history])
        }
    }

    func test_aChecksRowOffersNoWriteOnlyHistory() {
        for store in [PerriQueueStore.home, .replica, .off] {
            XCTAssertEqual(PerriQueueActionPolicy.writes(in: .checks, store: store), [])
            XCTAssertEqual(PerriQueueActionPolicy.actions(in: .checks, store: store), [.history])
        }
    }

    func test_aMacWhoseStoreIsOffOffersNoWriteInAnyBlockAndStillOffersHistory() {
        for section in PerriQueueSection.allCases {
            XCTAssertEqual(PerriQueueActionPolicy.writes(in: section, store: .off), [], "\(section)")
            XCTAssertEqual(PerriQueueActionPolicy.actions(in: section, store: .off), [.history], "\(section)")
        }
        XCTAssertEqual(PerriQueueActionPolicy.workMacFooter, "This is a work Mac: hidden states live on your main Mac.")
    }

    // MARK: - The sheet's note

    func test_aNoteIsCappedAtOneHundredFortyUnicodeScalarsNotGraphemes() {
        var plain = newDraft(.hold)
        plain.setReason(String(repeating: "a", count: 150))
        XCTAssertEqual(plain.reason.unicodeScalars.count, 140)
        XCTAssertEqual(plain.counter, "140/140")

        // "é" typed as e plus a combining accent is two scalars and one character.
        var combined = newDraft(.hold)
        combined.setReason(String(repeating: "e\u{0301}", count: 100))
        XCTAssertEqual(combined.reason.unicodeScalars.count, 140, "140 scalars, not 140 characters")
        XCTAssertEqual(combined.reason.count, 70)
        XCTAssertEqual(combined.counter, "140/140")
    }

    func test_aNoteAtTheLimitIsKeptWhole() {
        var draft = newDraft(.hold)
        let note = String(repeating: "b", count: 140)
        draft.setReason(note)
        XCTAssertEqual(draft.reason, note)
        XCTAssertTrue(draft.canSubmit)
    }

    func test_theCounterCountsScalars() {
        var draft = newDraft(.hold)
        draft.setReason("waiting on the schema")
        XCTAssertEqual(draft.counter, "21/140")
    }

    func test_aLineBreakOrATabIsDroppedAndTheNoteIsMarkedCleaned() {
        for control in ["\n", "\r", "\t", "\r\n"] {
            var draft = newDraft(.hold)
            draft.setReason("one\(control)two")
            XCTAssertEqual(draft.reason, "onetwo", "\(control.unicodeScalars.map(\.value))")
            XCTAssertTrue(draft.reasonWasCleaned)
        }
    }

    func test_zeroWidthBidiAndTagCharactersAreDropped() {
        let hidden: [(String, UInt32)] = [
            ("zero width space", 0x200B), ("zero width joiner", 0x200D), ("left-to-right mark", 0x200E),
            ("right-to-left override", 0x202E), ("left-to-right isolate", 0x2066), ("word joiner", 0x2060),
            ("byte order mark", 0xFEFF), ("soft hyphen", 0x00AD), ("variation selector", 0xFE0F),
            ("tag letter a", 0xE0061), ("hangul filler", 0x3164), ("braille blank", 0x2800),
        ]
        for (name, value) in hidden {
            var draft = newDraft(.hold)
            draft.setReason("a\(String(Unicode.Scalar(value)!))b")
            XCTAssertEqual(draft.reason, "ab", name)
            XCTAssertTrue(draft.reasonWasCleaned, name)
        }
    }

    func test_aNoBreakSpaceAndTheOtherUnusualSpacesAreDropped() {
        for value in [0x00A0, 0x2003, 0x202F, 0x3000] as [UInt32] {
            var draft = newDraft(.hold)
            draft.setReason("a\(String(Unicode.Scalar(value)!))b")
            XCTAssertEqual(draft.reason, "ab", String(value, radix: 16))
            XCTAssertTrue(draft.reasonWasCleaned)
        }
    }

    func test_anOrdinaryNoteIsUntouchedAndNotMarkedCleaned() {
        var draft = newDraft(.hold)
        draft.setReason("caf\u{00E9} is fine, 2 > 1 \u{1F642}")

        XCTAssertEqual(draft.reason, "caf\u{00E9} is fine, 2 > 1 \u{1F642}")
        XCTAssertFalse(draft.reasonWasCleaned)
    }

    func test_aNoteNeedsSomethingBesideBlanks() {
        var draft = newDraft(.hold)
        XCTAssertFalse(draft.canSubmit, "nothing typed yet")
        draft.setReason("   ")
        XCTAssertFalse(draft.canSubmit, "blank spaces are not a note")
        draft.setReason("\u{00A0}\u{00A0}")
        XCTAssertFalse(draft.canSubmit, "unusual spaces are dropped, which leaves nothing")
        draft.setReason("ok")
        XCTAssertTrue(draft.canSubmit)
    }

    // MARK: - The sheet's person

    func test_aPersonIsALoginAndALeadingAtIsDropped() {
        var draft = newDraft(.deferPR)
        draft.setPerson("@dave")
        XCTAssertEqual(draft.person, "dave")
        draft.setPerson("Dave-2")
        XCTAssertEqual(draft.person, "Dave-2")
        draft.setPerson("da ve!_/x")
        XCTAssertEqual(draft.person, "davex", "only ASCII letters, digits and hyphens")
        draft.setPerson("d\u{00E4}v\u{00E9}")
        XCTAssertEqual(draft.person, "dv", "an accented letter is not an ASCII letter")
        draft.setPerson("")
        XCTAssertEqual(draft.person, "")
    }

    func test_aPersonIsAtMostThirtyNineCharacters() {
        var draft = newDraft(.deferPR)
        draft.setPerson(String(repeating: "a", count: 50))
        XCTAssertEqual(draft.person.count, 39)
        draft.setPerson("@" + String(repeating: "b", count: 39))
        XCTAssertEqual(draft.person, String(repeating: "b", count: 39))
    }

    // MARK: - The day

    func test_aNewDeferStartsAWeekAheadAndAHoldOrIgnoreStartsWithNoDate() {
        let deferred = newDraft(.deferPR)
        XCTAssertTrue(deferred.hasUntil)
        XCTAssertEqual(PerriQueueActionDraft.dayString(deferred.until, calendar: calendar), "2026-12-22")
        XCTAssertFalse(newDraft(.hold).hasUntil)
        XCTAssertFalse(newDraft(.ignore).hasUntil)
        XCTAssertTrue(newDraft(.ignore).comesBackOnNewCode)
    }

    func test_theDateCanBeTomorrowThroughThirtyDaysAhead() {
        let range = PerriQueueActionDraft.untilRange(now: now, calendar: calendar)

        XCTAssertEqual(PerriQueueActionDraft.dayString(range.lowerBound, calendar: calendar), "2026-12-16")
        XCTAssertEqual(PerriQueueActionDraft.dayString(range.upperBound, calendar: calendar), "2027-01-14")
    }

    func test_theDayStringIsTheDayInTheCallersZone() {
        // 2026-12-16 03:00 UTC is still the 15th in Chicago.
        let late = Date(timeIntervalSince1970: 1_797_336_000 + 15 * 3_600)
        XCTAssertEqual(PerriQueueActionDraft.dayString(late, calendar: calendar), "2026-12-15")
        var utc = Calendar(identifier: .gregorian)
        utc.timeZone = TimeZone(identifier: "UTC")!
        XCTAssertEqual(PerriQueueActionDraft.dayString(late, calendar: utc), "2026-12-16")
    }

    // MARK: - The request

    func test_aDeferRequestCarriesTheNoteThePersonAndTheDay() {
        var draft = newDraft(.deferPR)
        draft.setReason("  waiting on the schema review ")
        draft.setPerson("@dave")

        let request = draft.request(repo: repo, number: 102, calendar: calendar, now: now)

        XCTAssertEqual(request, PerriQueueActRequest(
            op: .deferPR, repo: "example-org/app", number: 102, reason: "waiting on the schema review",
            deferredTo: "dave", until: "2026-12-22", flags: PerriQueueFlags()))
    }

    func test_aDeferWithNoPersonSendsNoPerson() {
        var draft = newDraft(.deferPR)
        draft.setReason("later")

        let request = draft.request(repo: repo, number: 1, calendar: calendar, now: now)

        XCTAssertNil(request.deferredTo)
        XCTAssertEqual(request.until, "2026-12-22")
    }

    func test_aDeferWithTheDateSwitchedOffSendsNoDate() {
        var draft = newDraft(.deferPR)
        draft.setReason("later")
        draft.hasUntil = false

        XCTAssertNil(draft.request(repo: repo, number: 1, calendar: calendar, now: now).until)
    }

    func test_aDateOutsideTheRangeIsPulledIntoIt() {
        var draft = newDraft(.deferPR)
        draft.setReason("later")

        draft.until = now.addingTimeInterval(90 * 86_400)
        XCTAssertEqual(draft.request(repo: repo, number: 1, calendar: calendar, now: now).until, "2027-01-14",
                       "more than 30 days ahead is 30 days ahead")
        draft.until = now.addingTimeInterval(-3 * 86_400)
        XCTAssertEqual(draft.request(repo: repo, number: 1, calendar: calendar, now: now).until, "2026-12-16",
                       "a day that is not in the future is tomorrow")
        draft.until = now.addingTimeInterval(3_600)
        XCTAssertEqual(draft.request(repo: repo, number: 1, calendar: calendar, now: now).until, "2026-12-16",
                       "later today is not a future day")
    }

    func test_anIgnoreRequestCarriesWhetherItComesBackOnNewCode() {
        var comes = newDraft(.ignore)
        comes.setReason("not mine to review")
        var stays = newDraft(.ignore)
        stays.setReason("not mine to review")
        stays.comesBackOnNewCode = false

        let back = comes.request(repo: repo, number: 102, calendar: calendar, now: now)
        let gone = stays.request(repo: repo, number: 102, calendar: calendar, now: now)

        XCTAssertEqual(back, PerriQueueActRequest(op: .ignore, repo: repo, number: 102, reason: "not mine to review",
                                                  flags: PerriQueueFlags(untilHeadChanges: true)))
        XCTAssertEqual(gone, PerriQueueActRequest(op: .ignore, repo: repo, number: 102, reason: "not mine to review",
                                                  flags: PerriQueueFlags(untilHeadChanges: false)))
    }

    func test_anIgnoreNeverCarriesADateOrAPerson() {
        var draft = newDraft(.ignore)
        draft.setReason("no")
        draft.setPerson("dave")
        draft.hasUntil = true

        let request = draft.request(repo: repo, number: 1, calendar: calendar, now: now)

        XCTAssertNil(request.until)
        XCTAssertNil(request.deferredTo)
    }

    func test_aHoldRequestHasNoDateByDefaultAndTakesOneWhenAsked() {
        var draft = newDraft(.hold)
        draft.setReason("parked until the schema lands")

        let open = draft.request(repo: repo, number: 102, calendar: calendar, now: now)
        XCTAssertEqual(open, PerriQueueActRequest(op: .hold, repo: repo, number: 102,
                                                  reason: "parked until the schema lands"))
        XCTAssertNil(open.until)

        draft.hasUntil = true
        XCTAssertEqual(draft.request(repo: repo, number: 102, calendar: calendar, now: now).until, "2026-12-22")
    }

    func test_aHoldNeverCarriesAPerson() {
        var draft = newDraft(.hold)
        draft.setReason("parked")
        draft.setPerson("dave")

        XCTAssertNil(draft.request(repo: repo, number: 1, calendar: calendar, now: now).deferredTo)
    }

    func test_aRequestIsTheOneChangeTheSheetAsksFor() {
        let kinds: [(PerriQueueActionDraft.Kind, PerriQueueVerb)] = [(.deferPR, .deferPR), (.ignore, .ignore), (.hold, .hold)]
        for (kind, verb) in kinds {
            var draft = newDraft(kind)
            draft.setReason("because")
            let request = draft.request(repo: "example-org/web", number: 7, calendar: calendar, now: now)
            XCTAssertEqual(request.op, verb)
            XCTAssertEqual(request.repo, "example-org/web")
            XCTAssertEqual(request.number, 7)
            XCTAssertEqual(request.reason, "because")
        }
    }
}
