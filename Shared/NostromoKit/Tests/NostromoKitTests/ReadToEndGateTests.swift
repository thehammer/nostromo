// NostromoKit — ReadToEndGateTests.swift
//
// "Allow stays disabled until the whole text has been on screen." What these guard:
//   * a card is unread when it appears; it is read once the end became visible (or the last page of
//     the paged reader was shown) FOR ITS CURRENT DIGEST; an event for any other digest is ignored;
//   * a changed card (a new digest) starts unread and restarts the fallback clock; the same digest
//     appearing again, or layout events, never un-read it;
//   * the paged reader is offered only after a full second with no geometry event, never once
//     geometry was seen or the card was read;
//   * `ApprovalCardControls`: Allow is off until read in scroll mode, reads "Review to allow" and is
//     on in paged mode before the read, is absent on a deny-only card, and both buttons are off while
//     an answer is under way or done;
//   * `ApprovalCardPages` never drops or cuts text and never makes a page taller than asked.
//
// Time is passed in as ContinuousClock instants offset by hand; nothing sleeps.

import XCTest
@testable import NostromoKit

final class ReadToEndGateTests: XCTestCase {

    private let t0 = ContinuousClock.now

    private func appeared(_ digest: String = "d1", at instant: ContinuousClock.Instant? = nil) -> ReadToEndGate {
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: digest, at: instant ?? t0)
        return gate
    }

    // MARK: - Read

    func testACardIsNotReadWhenItAppears() {
        let gate = appeared("d1")

        XCTAssertFalse(gate.isRead(digest: "d1"))
    }

    func testACardIsReadOnceItsEndBecameVisible() {
        var gate = appeared("d1")

        gate.endBecameVisible(digest: "d1")

        XCTAssertTrue(gate.isRead(digest: "d1"))
    }

    func testAnEndEventForAnOldDigestIsIgnored() {
        var gate = appeared("d1")
        gate.cardAppeared(digest: "d2", at: t0 + .seconds(1))

        gate.endBecameVisible(digest: "d1")

        XCTAssertFalse(gate.isRead(digest: "d2"))
        XCTAssertFalse(gate.isRead(digest: "d1"))
    }

    func testAnEndEventBeforeAnyCardAppearedIsIgnored() {
        var gate = ReadToEndGate()

        gate.endBecameVisible(digest: "d1")

        XCTAssertFalse(gate.isRead(digest: "d1"))
    }

    func testANewDigestStartsUnread() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1")
        XCTAssertTrue(gate.isRead(digest: "d1"))

        gate.cardAppeared(digest: "d2", at: t0 + .seconds(5))

        XCTAssertFalse(gate.isRead(digest: "d2"))
        XCTAssertFalse(gate.isRead(digest: "d1"))

        gate.cardAppeared(digest: "d1", at: t0 + .seconds(6))
        XCTAssertFalse(gate.isRead(digest: "d1"), "a card that comes back is read afresh")
    }

    func testTheSameDigestAppearingAgainNeverUnreadsIt() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1")

        gate.cardAppeared(digest: "d1", at: t0 + .seconds(30))
        gate.geometryReported(digest: "d1")

        XCTAssertTrue(gate.isRead(digest: "d1"), "a layout change does not un-read a card")
    }

    func testTheLastPageOfThePagedReaderCountsAsRead() {
        var gate = appeared("d1")
        XCTAssertEqual(gate.mode(digest: "d1", at: t0 + .seconds(2)), .paged)

        gate.lastPageShown(digest: "d1")

        XCTAssertTrue(gate.isRead(digest: "d1"))
        XCTAssertEqual(gate.mode(digest: "d1", at: t0 + .seconds(3)), .scroll)
    }

    func testTheLastPageOfAnotherCardDoesNotReadThisOne() {
        var gate = appeared("d1")

        gate.lastPageShown(digest: "other")

        XCTAssertFalse(gate.isRead(digest: "d1"))
    }

    // MARK: - Mode

    func testTheFallbackWaitsOneSecond() {
        XCTAssertEqual(ReadToEndGate.fallbackAfter, .seconds(1))
    }

    func testTheModeIsScrollingUntilASecondPassesWithNoGeometryEvent() {
        let gate = appeared("d1")

        XCTAssertEqual(gate.mode(digest: "d1", at: t0), .scroll)
        XCTAssertEqual(gate.mode(digest: "d1", at: t0 + .milliseconds(999)), .scroll)
        XCTAssertEqual(gate.mode(digest: "d1", at: t0 + .seconds(1)), .paged)
        XCTAssertEqual(gate.mode(digest: "d1", at: t0 + .seconds(60)), .paged)
    }

    func testAGeometryEventKeepsTheCardScrollingForever() {
        var gate = appeared("d1")

        gate.geometryReported(digest: "d1")

        XCTAssertEqual(gate.mode(digest: "d1", at: t0 + .seconds(1)), .scroll)
        XCTAssertEqual(gate.mode(digest: "d1", at: t0 + .seconds(600)), .scroll)
        XCTAssertFalse(gate.isRead(digest: "d1"), "seeing the geometry is not seeing the end")
    }

    func testAGeometryEventForAnOldCardDoesNotCancelTheNewCardsFallback() {
        var gate = appeared("d1")
        gate.cardAppeared(digest: "d2", at: t0)

        gate.geometryReported(digest: "d1")

        XCTAssertEqual(gate.mode(digest: "d2", at: t0 + .seconds(2)), .paged)
    }

    func testAReadCardNeverFallsBackToThePagedReader() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1")

        XCTAssertEqual(gate.mode(digest: "d1", at: t0 + .seconds(10)), .scroll)
    }

    func testANewCardRestartsTheFallbackClock() {
        var gate = appeared("d1")
        gate.cardAppeared(digest: "d2", at: t0 + .seconds(10))

        XCTAssertEqual(gate.mode(digest: "d2", at: t0 + .seconds(10) + .milliseconds(500)), .scroll)
        XCTAssertEqual(gate.mode(digest: "d2", at: t0 + .seconds(11)), .paged)
    }

    func testTheModeOfACardThatIsNotTheCurrentOneIsScroll() {
        let gate = appeared("d1")

        XCTAssertEqual(gate.mode(digest: "other", at: t0 + .seconds(5)), .scroll)
    }

    func testTheModelHonoursThePagedFallbackSwitch() throws {
        let model = try ApprovalCardFixtures.model(named: "plain-bash")
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: t0)

        XCTAssertEqual(model.readMode(gate: gate, at: t0), .scroll)
        let expected: ReadToEndGate.Mode = ApprovalCardModel.pagedFallbackEnabled ? .paged : .scroll
        XCTAssertEqual(model.readMode(gate: gate, at: t0 + .seconds(2)), expected)
    }
}

// MARK: - What the buttons do

final class ApprovalCardControlsTests: XCTestCase {

    private let nowMs: UInt64 = 1_733_400_001_000
    private let t0 = ContinuousClock.now

    private func makeModel(denyOnly: String? = nil, gate: ApprovalsGate = .open) throws -> ApprovalCardModel {
        var card = try ApprovalCardFixtures.card("plain-bash")
        if let denyOnly { card["deny_only"] = denyOnly }
        return try ApprovalCardFixtures.model(card, gate: gate)
    }

    private func readGate(for model: ApprovalCardModel, read: Bool) -> ReadToEndGate {
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: t0)
        if read { gate.endBecameVisible(digest: model.localDigest) }
        return gate
    }

    private func controls(_ model: ApprovalCardModel, read: Bool = false, state: ApprovalChoiceState? = nil,
                          mode: ReadToEndGate.Mode = .scroll, nowMs: UInt64? = nil) -> ApprovalCardControls {
        ApprovalCardControls(model: model, readGate: readGate(for: model, read: read), state: state,
                             mode: mode, nowMs: nowMs ?? self.nowMs)
    }

    func testInScrollModeAllowIsOffUntilTheEndWasSeen() throws {
        let model = try makeModel()

        let unread = controls(model, read: false, mode: .scroll)
        XCTAssertTrue(unread.showsAllow)
        XCTAssertEqual(unread.allowTitle, "Allow once")
        XCTAssertFalse(unread.allowEnabled)
        XCTAssertFalse(unread.allowOpensReader)
        XCTAssertTrue(unread.denyEnabled, "Deny never waits for the text to be read")

        let read = controls(model, read: true, mode: .scroll)
        XCTAssertTrue(read.allowEnabled)
        XCTAssertEqual(read.allowTitle, "Allow once")
        XCTAssertFalse(read.allowOpensReader)
        XCTAssertTrue(read.denyEnabled)
    }

    func testInPagedModeBeforeTheReadAllowSaysReviewToAllowAndOpensTheReader() throws {
        let model = try makeModel()

        let paged = controls(model, read: false, mode: .paged)

        XCTAssertTrue(paged.showsAllow)
        XCTAssertEqual(paged.allowTitle, "Review to allow")
        XCTAssertTrue(paged.allowEnabled)
        XCTAssertTrue(paged.allowOpensReader)
        XCTAssertTrue(paged.denyEnabled)
    }

    func testInPagedModeAfterTheReadAllowIsAllowOnceAgain() throws {
        let model = try makeModel()

        let afterRead = controls(model, read: true, mode: .paged)

        XCTAssertEqual(afterRead.allowTitle, "Allow once")
        XCTAssertTrue(afterRead.allowEnabled)
        XCTAssertFalse(afterRead.allowOpensReader)
    }

    func testADenyOnlyCardHasNoAllowButCanStillBeDenied() throws {
        let model = try makeModel(denyOnly: "secret")

        for mode: ReadToEndGate.Mode in [.scroll, .paged] {
            let shown = controls(model, read: true, mode: mode)
            XCTAssertFalse(shown.showsAllow, "\(mode)")
            XCTAssertFalse(shown.allowEnabled, "\(mode)")
            XCTAssertTrue(shown.denyEnabled, "\(mode)")
        }
    }

    func testAnExpiredCardCannotBeAllowedEvenWhenReadOrInPagedMode() throws {
        let model = try makeModel()
        let late = model.card.deadlineAtMs

        XCTAssertFalse(controls(model, read: true, mode: .scroll, nowMs: late).allowEnabled)
        XCTAssertFalse(controls(model, read: false, mode: .paged, nowMs: late).allowEnabled)
    }

    func testWhileAnAnswerIsUnderWayNeitherButtonIsEnabled() throws {
        let model = try makeModel()
        let underWay: [ApprovalChoiceState] = [.authenticating, .sent(.allowOnce), .sent(.deny)]

        for state in underWay {
            let shown = controls(model, read: true, state: state)
            XCTAssertFalse(shown.allowEnabled, "\(state)")
            XCTAssertFalse(shown.denyEnabled, "\(state)")
        }
    }

    func testOnceTheCardIsAnsweredNeitherButtonIsEnabled() throws {
        let model = try makeModel()
        let done: [ApprovalChoiceState] = [.answered(.allowOnce), .answered(.deny), .answeredElsewhere(by: "kobe")]

        for state in done {
            let shown = controls(model, read: true, state: state)
            XCTAssertFalse(shown.allowEnabled, "\(state)")
            XCTAssertFalse(shown.denyEnabled, "\(state)")
        }
    }

    func testNeitherButtonIsEnabledWhileTheFocusGateIsNotOpen() throws {
        for gate: ApprovalsGate in [.switchedOff, .notAccepted, .focusClosed, .unknown] {
            let model = try makeModel(gate: gate)
            let shown = controls(model, read: true)
            XCTAssertFalse(shown.allowEnabled, "\(gate)")
            XCTAssertFalse(shown.denyEnabled, "\(gate)")
        }
    }
}

// MARK: - The paged reader's pages

final class ApprovalCardPagesTests: XCTestCase {

    /// The rows a piece of text takes at `columns` per row.
    private func rows(_ text: String, columns: Int) -> Int { max(1, (text.count + columns - 1) / columns) }

    private func assertFits(_ pages: [[String]], rowsPerPage: Int, columns: Int,
                            file: StaticString = #filePath, line: UInt = #line) {
        for (i, page) in pages.enumerated() {
            let total = page.reduce(0) { $0 + rows($1, columns: columns) }
            XCTAssertLessThanOrEqual(total, rowsPerPage, "page \(i) is taller than a page", file: file, line: line)
        }
    }

    func testShortLinesAreKeptWholeInOrderAcrossPages() {
        let lines = (1...10).map { "line \($0)" }

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 4, columns: 36)

        XCTAssertEqual(pages.flatMap { $0 }, lines, "no line dropped, cut or reordered")
        XCTAssertEqual(pages.count, 3)
        assertFits(pages, rowsPerPage: 4, columns: 36)
    }

    func testNothingIsCutWhenALineIsLongerThanAPage() {
        let long = String(repeating: "abcdefghij", count: 30)          // 300 characters
        let lines = ["first", long, "last"]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 3, columns: 10)

        XCTAssertEqual(pages.flatMap { $0 }.joined(), lines.joined(), "every character is on some page, in order")
        XCTAssertGreaterThan(pages.count, 2)
        assertFits(pages, rowsPerPage: 3, columns: 10)
    }

    func testALineWiderThanTheScreenTakesMoreRowsAndStillFits() {
        let wide = String(repeating: "x", count: 100)
        let lines = [wide, wide, wide]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 14, columns: 36)

        XCTAssertEqual(pages.flatMap { $0 }.joined(), lines.joined())
        assertFits(pages, rowsPerPage: 14, columns: 36)
    }

    func testNoLinesIsOneEmptyPageNotNoPages() {
        let pages = ApprovalCardPages.pages(of: [])

        XCTAssertEqual(pages.count, 1)
        XCTAssertTrue(pages[0].isEmpty)
    }

    func testPagesOfARealCardJoinToItsLines() throws {
        let model = try ApprovalCardFixtures.model(named: "heredoc")

        let pages = ApprovalCardPages.pages(of: model.shownLines, rowsPerPage: 2, columns: 36)

        XCTAssertEqual(pages.flatMap { $0 }, model.shownLines)
        assertFits(pages, rowsPerPage: 2, columns: 36)
    }

    func testABlankLineIsNotDroppedWhenItFollowsAFullPage() {
        // The blank line falls exactly where one page is full and the next begins.
        let lines = ["a", "b", "", "c"]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 2, columns: 10)

        XCTAssertEqual(pages.flatMap { $0 }, lines, "a blank line is part of the text and must not vanish")
    }

    func testDegenerateSizesNeverLoseTextOrCrash() {
        let lines = ["one", "two", "three"]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 0, columns: 0)

        XCTAssertEqual(pages.flatMap { $0 }.joined(), lines.joined())
    }
}
