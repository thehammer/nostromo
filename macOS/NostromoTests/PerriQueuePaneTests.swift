import XCTest
import AppKit
import SwiftUI
import NostromoKit

// The curated Perri queue on the Mac (Q4): the pane renders the daemon's `group` in a fixed order and
// never re-groups; the header, chips and hidden lines are Kit's words; the Mac keeps `curation` and
// routes the two verbs' answers by `request_id`. Clock and zone are injected: nothing here depends on
// the hour the suite runs.

// MARK: - Fixtures

/// The synthetic 2026-12-15 frame: two rows that need the operator (A, B) and eleven others, five waiting
/// on the author, five held and one with checks failing. Repository and names are placeholders.
enum PerriQueueFixtures {
    static let repo = "example-org/app"
    /// 2026-12-15 12:00:00 UTC, 06:00 on Tuesday in Chicago.
    static let now = Date(timeIntervalSince1970: 1_797_336_000)
    static let zone = TimeZone(identifier: "America/Chicago")!

    static func row(_ number: Int, group: String?, chip: String?, ci: String = "success",
                    extra: [String: Any] = [:]) -> [String: Any] {
        var row: [String: Any] = [
            "repo": repo, "number": number, "title": "PR \(number)", "author": "alice",
            "bucket": "needs_review", "new_activity": false, "ci_state": ci,
            "url": "https://github.com/\(repo)/pull/\(number)", "head_sha": "sha-\(number)", "tickets": [String](),
        ]
        if let group { row["group"] = group }
        if let chip { row["chip"] = chip }
        for (k, v) in extra { row[k] = v }
        return row
    }

    static let rule: [String: Any] = ["kind": "rule", "label": ""]

    static func frameRows() -> [[String: Any]] {
        var rows = [
            row(101, group: "needs_you", chip: "review_requested"),
            row(102, group: "needs_you", chip: "new_commits"),
        ]
        for n in 111...115 {
            rows.append(row(n, group: "awaiting_author", chip: "waiting_changes_requested",
                            extra: ["reason": "Changes requested", "set_by": rule, "reason_code": "awaiting_author"]))
        }
        // Approved at this head, and the author has replied since: the daemon's `approved_replies` group.
        rows.append(row(141, group: "approved_replies", chip: "author_replied", extra: ["reason_code": "approved_replies"]))
        let held = ["held_rule_major", "held_rule_actions", "held_rule_our_commits", "held_rule_unknown_update"]
        for (i, chip) in held.enumerated() {
            rows.append(row(121 + i, group: "held", chip: chip,
                            extra: ["reason": "Major bump · held by rule", "set_by": rule, "reason_code": "held",
                                    "resurface_on": ["target_version"]]))
        }
        rows.append(row(125, group: "held", chip: "manual_hold", extra: [
            "reason": "Waiting on the vendor fix", "reason_code": "held",
            "set_by": ["kind": "perri", "label": "perri"], "set_at": "2026-12-13T16:10:00Z",
            "resurface_on": ["rerequested"],
        ]))
        rows.append(row(131, group: "ci_not_ready", chip: "checks_failing", ci: "failure",
                        extra: ["reason": "Checks failing", "set_by": rule, "reason_code": "ci_not_ready"]))
        return rows
    }

    static let counts: [String: Any] = [
        "needs_you": 2, "bumps_ready": 0, "awaiting_author": 5, "approved_replies": 1, "held": 5, "deferred": 0, "ignored": 0, "ci_not_ready": 1,
    ]

    static func content(rows: [[String: Any]]? = nil, counts: [String: Any]? = nil, store: String? = nil,
                        importNotice: [String: Any]? = nil, revision: Int = 7) throws -> PaneContentWire {
        var curation: [String: Any] = ["revision": revision, "counts": counts ?? Self.counts]
        if let store { curation["store"] = store }
        if let importNotice { curation["import_notice"] = importNotice }
        let object: [String: Any] = ["kind": "pr_list", "items": rows ?? frameRows(), "curation": curation]
        return try JSONDecoder().decode(PaneContentWire.self, from: JSONSerialization.data(withJSONObject: object))
    }

    static func curated(rows: [[String: Any]]? = nil, counts: [String: Any]? = nil, store: String? = nil,
                        importNotice: [String: Any]? = nil) throws -> PerriQueueContent {
        guard case .curatedPrList(let curated) = try Self.content(rows: rows, counts: counts, store: store,
                                                                    importNotice: importNotice)
        else { throw NSError(domain: "PerriQueueFixtures", code: 1) }
        return curated
    }

    static func repoRoot(_ file: String = #filePath) -> URL {
        URL(fileURLWithPath: file).deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
    }

    static func golden(_ name: String) throws -> Data {
        try Data(contentsOf: repoRoot().appendingPathComponent("tests/fixtures/perri_queue/\(name)"))
    }

    static func ephemeralDefaults() -> UserDefaults {
        let name = "perri-queue-tests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: name)!
        defaults.removePersistentDomain(forName: name)
        return defaults
    }
}

// MARK: - The pane

final class PerriQueuePaneTests: XCTestCase {

    func testTheFrameDecodesAsCuratedContentWithAllRowsAndTheCounts() throws {
        let content = try PerriQueueFixtures.curated()
        XCTAssertEqual(content.items.count, 14)
        XCTAssertEqual(content.info.curation.revision, 7)
        XCTAssertEqual(content.info.curation.counts.needsYou, 2)
        XCTAssertEqual(content.info.store, .home, "a frame with no store is the home store")
    }

    func testAFrameWithNoCurationIsTheOlderBucketList() throws {
        let object: [String: Any] = ["kind": "pr_list", "items": PerriQueueFixtures.frameRows()]
        let wire = try JSONDecoder().decode(PaneContentWire.self, from: JSONSerialization.data(withJSONObject: object))
        guard case .prList(let items) = wire else { return XCTFail("\(wire)") }
        XCTAssertEqual(items.count, 14)
    }

    func testTheStoreWordIsDecodedAndAnUnknownWordIsHome() throws {
        for (word, want) in [("home", PerriQueueStore.home), ("replica", .replica), ("off", .off), ("elsewhere", .home)] {
            XCTAssertEqual(try PerriQueueFixtures.curated(store: word).info.store, want, word)
        }
    }

    // MARK: Q4-1: the groups, from the daemon's `group`

    func testNeedsYouIsExactlyAAndBAndEveryOtherRowIsInExactlyOneGroup() throws {
        let content = try PerriQueueFixtures.curated()
        let layout = PerriQueueLayout(items: content.items)
        XCTAssertEqual(layout.rows(in: .needsYou).map(\.number), [101, 102])
        XCTAssertEqual(layout.blocks.map(\.section), [.needsYou, .awaitingAuthor, .approvedReplies, .held, .checks],
                       "the fixed order; empty groups are not drawn")
        XCTAssertEqual(layout.rows(in: .awaitingAuthor).count, 5)
        XCTAssertEqual(layout.rows(in: .approvedReplies).map(\.number), [141])
        XCTAssertEqual(layout.rows(in: .held).count, 5)
        XCTAssertEqual(layout.rows(in: .checks).map(\.number), [131])
        XCTAssertEqual(layout.blocks.flatMap(\.rows).map(\.number).sorted(), content.items.map(\.number).sorted(),
                       "every row exactly once")
    }

    func testTheHeaderLineReadsTheCounts() throws {
        let counts = try PerriQueueFixtures.curated().info.curation.counts
        XCTAssertEqual(PerriQueueWording.headerLine(counts), "2 need you · 5 waiting on author · 1 approved with replies · 5 held · 1 checks failing")
    }

    func testTheAppDoesNotRegroupWhateverTheBucketSays() throws {
        // A row the daemon put in Held keeps its place whatever its bucket or chip say.
        var rows = PerriQueueFixtures.frameRows()
        rows.append(PerriQueueFixtures.row(140, group: "held", chip: "review_requested", extra: ["bucket": "requested"]))
        let layout = PerriQueueLayout(items: try PerriQueueFixtures.curated(rows: rows).items)
        XCTAssertEqual(layout.rows(in: .held).map(\.number).last, 140)
        XCTAssertFalse(layout.rows(in: .needsYou).map(\.number).contains(140))
    }

    func testBumpsReadyAndParkedGroupsSitInTheirPlaceInTheFixedOrder() throws {
        let rows = [
            PerriQueueFixtures.row(1, group: "ci_not_ready", chip: "checks_running"),
            PerriQueueFixtures.row(2, group: "ignored", chip: "manual_ignore"),
            PerriQueueFixtures.row(3, group: "deferred", chip: "manual_defer"),
            PerriQueueFixtures.row(4, group: "held", chip: "manual_hold"),
            PerriQueueFixtures.row(5, group: "awaiting_author", chip: "waiting_commented"),
            PerriQueueFixtures.row(8, group: "approved_replies", chip: "author_replied"),
            PerriQueueFixtures.row(6, group: "bumps_ready", chip: "bump_ready"),
            PerriQueueFixtures.row(7, group: "needs_you", chip: "new_pr"),
        ]
        let layout = PerriQueueLayout(items: try PerriQueueFixtures.curated(rows: rows).items)
        XCTAssertEqual(layout.blocks.map(\.section), [.needsYou, .bumpsReady, .awaitingAuthor, .approvedReplies, .held, .parked, .checks])
        XCTAssertEqual(layout.rows(in: .parked).map(\.number), [2, 3], "deferred and ignored share one group, in the daemon's order")
    }

    // MARK: An empty Needs you

    func testAnEmptyNeedsYouSaysSoAndTheOtherGroupsStayCollapsedWithTheirCounts() throws {
        let rows = PerriQueueFixtures.frameRows().filter { ($0["group"] as? String) != "needs_you" }
        let layout = PerriQueueLayout(items: try PerriQueueFixtures.curated(rows: rows).items)
        XCTAssertTrue(layout.rows(in: .needsYou).isEmpty)
        XCTAssertEqual(PerriQueueSection.emptyNeedsYou, "Nothing needs you")
        XCTAssertEqual(layout.blocks.map(\.section), [.awaitingAuthor, .approvedReplies, .held, .checks])
    }

    // MARK: Unknown group: shown, never hidden

    func testARowWithAnUnknownOrMissingGroupIsInNeedsYouWithAWordedChip() throws {
        let rows = [
            PerriQueueFixtures.row(1, group: "a_group_from_the_future", chip: "review_requested"),
            PerriQueueFixtures.row(2, group: nil, chip: nil),
        ]
        let items = try PerriQueueFixtures.curated(rows: rows).items
        XCTAssertEqual(PerriQueueLayout(items: items).rows(in: .needsYou).map(\.number), [1, 2])
        XCTAssertEqual(PerriQueueLayout(items: items).blocks.map(\.section), [.needsYou], "never in a collapsed group")
        let unknown = PerriQueueRowText(items[0], now: PerriQueueFixtures.now, zone: PerriQueueFixtures.zone)
        XCTAssertEqual(unknown.chip, "In another group")
        XCTAssertNil(unknown.hiddenLine)
        XCTAssertTrue(unknown.spoken.contains("In another group"), unknown.spoken)
        XCTAssertFalse(unknown.spoken.contains("future"), "no raw word")
        XCTAssertEqual(PerriQueueSection.of(.unknown), .needsYou)
        XCTAssertEqual(PerriQueueSection.of(nil), .needsYou)
    }

    // MARK: Row words

    func testNoRowOfTheFixtureShowsARawEnumWord() throws {
        let content = try PerriQueueFixtures.curated()
        for item in content.items {
            let text = PerriQueueRowText(item, now: PerriQueueFixtures.now, zone: PerriQueueFixtures.zone)
            for string in [text.chip, text.hiddenLine, text.note, text.bump, text.spoken, text.subtitle].compactMap({ $0 }) {
                XCTAssertFalse(string.contains("_"), "#\(item.number): \(string)")
            }
            XCTAssertFalse(text.chip.isEmpty)
        }
    }

    func testAHiddenRowSaysWhoParkedItAndWhenItComesBack() throws {
        let items = try PerriQueueFixtures.curated().items
        let held = try XCTUnwrap(items.first { $0.number == 125 })
        let text = PerriQueueRowText(held, now: PerriQueueFixtures.now, zone: PerriQueueFixtures.zone)
        XCTAssertEqual(text.chip, "Held")
        XCTAssertEqual(text.hiddenLine, "Perri, Sun · comes back when someone asks you again")
        XCTAssertEqual(text.note, "Waiting on the vendor fix")
        XCTAssertEqual(text.section, .held)
    }

    func testARuleHoldsReasonIsNotShownAsIfSomeoneTypedIt() throws {
        // On the pane path a rule's `reason` is the chip in words. It must not appear as a note, and
        // VoiceOver must not read it twice.
        let items = try PerriQueueFixtures.curated().items
        let rule = try XCTUnwrap(items.first { $0.number == 121 })
        let text = PerriQueueRowText(rule, now: PerriQueueFixtures.now, zone: PerriQueueFixtures.zone)
        XCTAssertNil(text.note)
        XCTAssertEqual(text.chip, "Major bump · held by rule")
        XCTAssertEqual(text.spoken.components(separatedBy: "Major bump · held by rule").count - 1, 1,
                       "read once: \(text.spoken)")
        let ci = try XCTUnwrap(items.first { $0.number == 131 })
        let ciText = PerriQueueRowText(ci, now: PerriQueueFixtures.now, zone: PerriQueueFixtures.zone)
        XCTAssertNil(ciText.note)
        XCTAssertEqual(ciText.spoken.components(separatedBy: "Checks failing").count - 1, 1, ciText.spoken)
    }

    func testADependabotRowShowsItsBump() throws {
        let rows = [PerriQueueFixtures.row(9, group: "bumps_ready", chip: "bump_ready",
                                           extra: ["update_type": "patch", "ecosystem": "npm", "batch_ready": true])]
        let item = try XCTUnwrap(PerriQueueFixtures.curated(rows: rows).items.first)
        let text = PerriQueueRowText(item, now: PerriQueueFixtures.now, zone: PerriQueueFixtures.zone)
        XCTAssertEqual(text.bump, "Patch · npm")
        XCTAssertEqual(text.chip, "Bump ready")
    }

    // MARK: Spoken

    func testGroupHeadersAreSpokenWithTheirCountAndState() {
        XCTAssertEqual(PerriQueueSection.awaitingAuthor.spokenHeader(count: 5, open: false),
                       "Waiting on author, 5 pull requests, collapsed")
        XCTAssertEqual(PerriQueueSection.held.spokenHeader(count: 1, open: true), "Held, 1 pull request, expanded")
    }

    func testARowIsSpokenWithTitleRepositoryChipAndHiddenLine() throws {
        let item = try XCTUnwrap(PerriQueueFixtures.curated().items.first { $0.number == 125 })
        let spoken = PerriQueueRowText(item, now: PerriQueueFixtures.now, zone: PerriQueueFixtures.zone).spoken
        XCTAssertTrue(spoken.contains("PR 125"), spoken)
        XCTAssertTrue(spoken.contains("example-org/app"), spoken)
        XCTAssertTrue(spoken.contains("Held"), spoken)
        XCTAssertTrue(spoken.contains("Perri, Sun"), spoken)
    }

    // MARK: Persisted open and closed

    func testEveryCollapsibleGroupStartsClosedAndNeedsYouIsAlwaysOpen() {
        let model = PerriGroupOpenModel(defaults: PerriQueueFixtures.ephemeralDefaults())
        XCTAssertTrue(model.isOpen(.needsYou))
        for section in PerriQueueSection.order where section.isCollapsible { XCTAssertFalse(model.isOpen(section), "\(section)") }
        model.set(.needsYou, open: false)
        XCTAssertTrue(model.isOpen(.needsYou), "Needs you is never collapsed")
    }

    func testOpenAndClosedIsRememberedPerGroupOnThisMac() {
        let defaults = PerriQueueFixtures.ephemeralDefaults()
        let model = PerriGroupOpenModel(defaults: defaults)
        model.set(.held, open: true)
        model.set(.checks, open: true)
        model.set(.checks, open: false)
        let later = PerriGroupOpenModel(defaults: defaults)
        XCTAssertTrue(later.isOpen(.held))
        XCTAssertFalse(later.isOpen(.checks))
        XCTAssertFalse(later.isOpen(.awaitingAuthor))
        XCTAssertTrue(defaults.bool(forKey: "perriQueue.group.open.held"), "one key per group")
    }

    func testShowAllHiddenOpensEveryGroup() {
        let defaults = PerriQueueFixtures.ephemeralDefaults()
        let model = PerriGroupOpenModel(defaults: defaults)
        XCTAssertTrue(model.hasClosed(among: [.held, .checks]))
        model.showAllHidden()
        for section in PerriQueueSection.order { XCTAssertTrue(model.isOpen(section), "\(section)") }
        XCTAssertFalse(model.hasClosed(among: PerriQueueSection.order))
        XCTAssertTrue(PerriGroupOpenModel(defaults: defaults).isOpen(.parked), "and it is remembered")
    }

    // MARK: What a row offers

    func testNeedsYouAndBumpsRowsOfferDeferIgnoreHoldAndHistory() {
        for section in [PerriQueueSection.needsYou, .bumpsReady] {
            XCTAssertEqual(PerriQueueActionPolicy.actions(in: section, store: .home), [.deferPR, .ignore, .hold, .history])
            XCTAssertEqual(PerriQueueActionPolicy.writes(in: section, store: .home), [.deferPR, .ignore, .hold])
        }
    }

    func testHiddenRowsOfferShowInNeedsYouButACheckRowOffersOnlyHistory() {
        for section in [PerriQueueSection.awaitingAuthor, .held, .parked] {
            XCTAssertEqual(PerriQueueActionPolicy.actions(in: section, store: .home), [.showInNeedsYou, .history])
        }
        XCTAssertEqual(PerriQueueActionPolicy.actions(in: .checks, store: .home), [.history])
        XCTAssertTrue(PerriQueueActionPolicy.writes(in: .checks, store: .home).isEmpty)
    }

    func testAnApprovedRepliesRowOffersDeferIgnoreHoldAndHistoryAndNeverShowInNeedsYou() {
        XCTAssertEqual(PerriQueueActionPolicy.actions(in: .approvedReplies, store: .home), [.deferPR, .ignore, .hold, .history])
        XCTAssertEqual(PerriQueueActionPolicy.writes(in: .approvedReplies, store: .home), [.deferPR, .ignore, .hold])
        XCTAssertFalse(PerriQueueActionPolicy.actions(in: .approvedReplies, store: .replica).contains(.showInNeedsYou))
    }

    func testTheApprovedRepliesBlockIsCollapsedByDefaultAndRememberedUnderItsOwnKey() {
        let defaults = PerriQueueFixtures.ephemeralDefaults()
        let model = PerriGroupOpenModel(defaults: defaults)
        XCTAssertTrue(PerriQueueSection.approvedReplies.isCollapsible)
        XCTAssertFalse(model.isOpen(.approvedReplies))
        model.set(.approvedReplies, open: true)
        XCTAssertTrue(defaults.bool(forKey: "perriQueue.group.open.approvedReplies"))
        XCTAssertTrue(PerriGroupOpenModel(defaults: defaults).isOpen(.approvedReplies))
    }

    func testAnApprovedRepliesRowSaysItWasApprovedAtThisCommitAndKeepsTheAuthorRepliedChip() throws {
        let items = try PerriQueueFixtures.curated().items
        let item = try XCTUnwrap(items.first { $0.number == 141 })
        let text = PerriQueueRowText(item, now: PerriQueueFixtures.now, zone: PerriQueueFixtures.zone)
        XCTAssertEqual(text.chip, "Author replied")
        XCTAssertEqual(text.hiddenLine,
                       "Approved at this commit · comes back on a new commit, a mention or a new review request")
    }

    func testTheStoreOffOffersNoWriteAnywhere() {
        for section in PerriQueueSection.order {
            XCTAssertEqual(PerriQueueActionPolicy.actions(in: section, store: .off), [.history], "\(section)")
            XCTAssertTrue(PerriQueueActionPolicy.writes(in: section, store: .off).isEmpty)
        }
        XCTAssertEqual(PerriQueueActionPolicy.workMacFooter, "This is a work Mac: hidden states live on your main Mac.")
    }

    // MARK: Import notice

    func testTheImportNoticeShowsOnceOnThisMac() throws {
        let defaults = PerriQueueFixtures.ephemeralDefaults()
        let notice = PerriImportNotice(imported: 3, at: Date(timeIntervalSince1970: 1_797_300_000))
        XCTAssertEqual(PerriImportNoticePolicy.pending(notice, defaults: defaults), "Imported 3 holds from Perri's notes.")
        PerriImportNoticePolicy.markShown(notice, defaults: defaults)
        XCTAssertNil(PerriImportNoticePolicy.pending(notice, defaults: defaults))
        XCTAssertNil(PerriImportNoticePolicy.pending(nil, defaults: defaults))
        XCTAssertEqual(PerriImportNoticePolicy.text(PerriImportNotice(imported: 1, at: nil)), "Imported 1 hold from Perri's notes.")
        let again = PerriImportNotice(imported: 2, at: Date(timeIntervalSince1970: 1_797_400_000))
        XCTAssertNotNil(PerriImportNoticePolicy.pending(again, defaults: defaults), "a later import shows too")
    }

    // MARK: Q4-4: two clients

    func testALaterFrameFromAnotherClientMovesTheRowAndTheHistoryListsBoth() throws {
        let before = try PerriQueueFixtures.curated(rows: [PerriQueueFixtures.row(102, group: "needs_you", chip: "review_requested")])
        XCTAssertEqual(PerriQueueLayout(items: before.items).rows(in: .needsYou).map(\.number), [102])

        let later = try PerriQueueFixtures.curated(rows: [PerriQueueFixtures.row(
            102, group: "deferred", chip: "manual_defer",
            extra: ["reason": "waiting on the schema review", "reason_code": "deferred",
                    "set_by": ["kind": "operator", "label": "Other Mac"], "set_at": "2026-12-15T08:00:00Z",
                    "deferred_to": "dave", "resurface_on": ["new_head"]])])
        let layout = PerriQueueLayout(items: later.items)
        XCTAssertEqual(layout.rows(in: .parked).map(\.number), [102])
        let text = PerriQueueRowText(layout.rows(in: .parked)[0], now: PerriQueueFixtures.now, zone: PerriQueueFixtures.zone)
        XCTAssertEqual(text.chip, "Deferred")
        XCTAssertTrue(try XCTUnwrap(text.hiddenLine).hasPrefix("you on Other Mac"), text.hiddenLine ?? "")

        let response = try JSONDecoder().decode(
            PerriQueueHistoryResponse.self, from: PerriQueueFixtures.golden("frame-perri-queue-history-resp.json"))
        let lines = response.entries.map {
            PerriQueueHistoryWording.line($0, now: PerriQueueFixtures.now, zone: PerriQueueFixtures.zone)
        }
        XCTAssertEqual(lines, [
            "Came back: review requested again · Wed 3:00 am",
            "Deferred to dave by you on test-mac · Tue 2:00 am · waiting on the schema review",
        ], "newest first")
    }
}

// MARK: - The data path

@MainActor
final class PerriQueueDataTests: XCTestCase {

    private func goldenFrame() throws -> [String: Any] {
        try XCTUnwrap(JSONSerialization.jsonObject(with: PerriQueueFixtures.golden("frame-perri-state-curated.json")) as? [String: Any])
    }

    func testThePerriStateGoldenCarriesTheCurationToTheStore() throws {
        let object = try goldenFrame()
        let raw = try JSONSerialization.data(withJSONObject: object)
        guard case .perriState(_, let queue, _, _, let curation) = NostromodClient().decode(type_: "perri_state", json: object, raw: raw)
        else { return XCTFail("not a perri_state") }
        XCTAssertEqual(queue.count, 2)
        XCTAssertEqual(curation?.curation.counts.needsYou, 2)
        XCTAssertEqual(curation?.curation.revision, 7)
        XCTAssertEqual(curation?.curation.importNotice?.imported, 3)
        XCTAssertEqual(curation?.store, .home)
    }

    func testTheStoreKeepsTheCurationAndTheNeedsYouCountIsNilWhileUnfetched() throws {
        let store = AppStore.shared
        store.applyForTesting(.perriState(tag: "perri", queue: [], current: nil))
        XCTAssertNil(store.perriNeedsYouCount, "no curation yet: unfetched")
        let info = PerriCurationInfo(curation: PerriQueueCuration(revision: 3, counts: QueueCounts(needsYou: 2, bumpsReady: 4, held: 6)))
        store.applyForTesting(.perriState(tag: "perri", queue: [], current: nil, curation: info))
        XCTAssertEqual(store.perriNeedsYouCount, 2, "Needs you only: never bumps, never hidden rows")
        store.applyForTesting(.perriState(tag: "perri", queue: [], current: nil))
        XCTAssertNil(store.perriNeedsYouCount)
    }

    func testAnActIsSentOnceAndItsOkAnswerIsRoutedByRequestId() throws {
        let store = AppStore.shared
        var sent: [ClientPerriQueueAct] = []
        store.perriQueueActSender = { sent.append($0); return true }
        defer { store.perriQueueActSender = nil }

        var outcomes: [PerriQueueActOutcome] = []
        let msg = ClientPerriQueueAct(requestId: "req-1", op: .deferPR, repo: "example-org/app", number: 102,
                                      reason: "waiting on the schema review", deferredTo: "dave", until: "2026-12-22")
        store.perriQueueAct(msg) { outcomes.append($0) }
        XCTAssertEqual(sent.count, 1)

        // Someone else's answer changes nothing.
        let other = try JSONDecoder().decode(PerriQueueActResult.self, from: Data(
            #"{"request_id":"req-other","outcome":"ok"}"#.utf8))
        store.applyForTesting(.perriQueueActResult(other))
        XCTAssertTrue(outcomes.isEmpty)

        let golden = try JSONDecoder().decode(PerriQueueActResult.self, from: PerriQueueFixtures.golden("frame-perri-queue-act-result.json"))
        store.applyForTesting(.perriQueueActResult(golden))
        XCTAssertEqual(outcomes, [.ok])
        store.applyForTesting(.perriQueueActResult(golden))
        XCTAssertEqual(outcomes, [.ok], "an answer is delivered once")
    }

    func testARefusalIsRoutedAsTheCodeAndAFrameThatNeverLeftIsRefused() throws {
        let store = AppStore.shared
        defer { store.perriQueueActSender = nil }
        var outcomes: [PerriQueueActOutcome] = []

        store.perriQueueActSender = { _ in true }
        store.perriQueueAct(ClientPerriQueueAct(requestId: "r1", op: .hold, repo: "o/r", number: 1, reason: "x")) { outcomes.append($0) }
        let refused = try JSONDecoder().decode(PerriQueueActResult.self, from: Data(
            #"{"request_id":"r1","outcome":"primary_unreachable"}"#.utf8))
        store.applyForTesting(.perriQueueActResult(refused))
        XCTAssertEqual(outcomes, [.refused("primary_unreachable")])

        store.perriQueueActSender = { _ in false }
        store.perriQueueAct(ClientPerriQueueAct(requestId: "r2", op: .hold, repo: "o/r", number: 1, reason: "x")) { outcomes.append($0) }
        XCTAssertEqual(outcomes.last, .notSent)
        XCTAssertEqual(store.perriQueueRequests.pendingCount, 0)
    }

    func testTheHistoryAnswerIsRoutedByRequestId() throws {
        let store = AppStore.shared
        var asked: [ClientPerriQueueHistory] = []
        store.perriQueueHistorySender = { asked.append($0); return true }
        defer { store.perriQueueHistorySender = nil }
        var got: [PerriQueueHistoryOutcome] = []
        store.perriQueueHistory(repo: "example-org/app", number: 102) { got.append($0) }
        let id = try XCTUnwrap(asked.first?.requestId)

        var object = try XCTUnwrap(JSONSerialization.jsonObject(
            with: PerriQueueFixtures.golden("frame-perri-queue-history-resp.json")) as? [String: Any])
        object["request_id"] = id
        let response = try JSONDecoder().decode(PerriQueueHistoryResponse.self, from: JSONSerialization.data(withJSONObject: object))
        store.applyForTesting(.perriQueueHistoryResp(response))
        guard case .entries(let entries)? = got.first else { return XCTFail("\(got)") }
        XCTAssertEqual(entries.count, 2)
    }

    func testTheVerbsAreEncodedAsTheDaemonReadsThem() throws {
        let act = ClientPerriQueueAct(requestId: "req-1", op: .deferPR, repo: "example-org/app", number: 102,
                                      reason: "waiting on the schema review", deferredTo: "dave", until: "2026-12-22",
                                      resurfaceOnNewHead: true)
        let encoded = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(act)) as? [String: Any])
        let golden = try XCTUnwrap(JSONSerialization.jsonObject(with: PerriQueueFixtures.golden("frame-perri-queue-act.json")) as? [String: Any])
        XCTAssertEqual(NSDictionary(dictionary: encoded), NSDictionary(dictionary: golden))

        let history = try XCTUnwrap(JSONSerialization.jsonObject(
            with: JSONEncoder().encode(ClientPerriQueueHistory(requestId: "req-2", repo: "example-org/app", number: 102))) as? [String: Any])
        let goldenHistory = try XCTUnwrap(JSONSerialization.jsonObject(
            with: PerriQueueFixtures.golden("frame-perri-queue-history.json")) as? [String: Any])
        XCTAssertEqual(NSDictionary(dictionary: history), NSDictionary(dictionary: goldenHistory))

        let unhide = try XCTUnwrap(JSONSerialization.jsonObject(with: JSONEncoder().encode(
            ClientPerriQueueAct(requestId: "u", op: .unhide, repo: "o/r", number: 5))) as? [String: Any])
        XCTAssertEqual(Set(unhide.keys), ["type", "request_id", "op", "repo", "number"], "no argument the verb does not take")
        XCTAssertEqual(unhide["op"] as? String, "unhide")
    }

    func testNothingInThePaneApprovesOrBatches() throws {
        // Nothing the queue pane added is an approve or a merge: search the new files.
        let root = PerriQueueFixtures.repoRoot()
        let files = [
            "macOS/Nostromo/UI/ReviewPane/PerriQueueModel.swift",
            "macOS/Nostromo/UI/ReviewPane/PerriQueueActionSheet.swift",
            "macOS/Nostromo/UI/ReviewPane/PerriQueueHistorySheet.swift",
            "macOS/Nostromo/UI/ReviewPane/PerriCuratedQueueView.swift",
            "macOS/Nostromo/Data/PerriQueueData.swift",
        ]
        for file in files {
            let text = try String(contentsOf: root.appendingPathComponent(file), encoding: .utf8).lowercased()
            for word in ["approve", "authoredprmerge", "batch"] {
                XCTAssertFalse(text.contains(word), "\(file) mentions \(word)")
            }
        }
    }
}
