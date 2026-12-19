// NostromoKit — ReadToEndGateTests.swift
//
// "Allow stays disabled until the whole text has been on screen." What these guard:
//   * a card is unread when it appears; it is read once the end has been visible (or the last page of
//     the paged reader shown) for a full second, continuously, FOR ITS CURRENT DIGEST; an event for any
//     other digest is ignored; leaving before the second is up starts it again, leaving after it does not
//     un-read; repeating "visible" keeps the first moment;
//   * a changed card (a new digest) starts unread and restarts the fallback clock; the same digest
//     appearing again, or layout events, never un-read it;
//   * the paged reader is offered only after a full second with no geometry event, never once
//     geometry was seen or the card was read;
//   * `ApprovalCardControls`: Allow is off until read in scroll mode, reads "Review to allow" and is
//     on in paged mode before the read, is absent on a deny-only card, and both buttons are off while
//     an answer is under way or done, and both are off when the chat cannot be answered or the card is
//     read-only;
//   * `ApprovalEndVisibility` counts the end as visible only inside the card's box AND the visible area;
//   * `ApprovalCardPages` never drops text, breaks pages between lines, cuts only a line longer than a
//     page (at a character boundary, never inside a token) and never makes a page taller than asked.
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

    /// A moment `seconds` after `t0`.
    private func after(_ seconds: Double) -> ContinuousClock.Instant { t0 + .milliseconds(Int(seconds * 1000)) }

    // MARK: - Chat came back

    func testReturningToChatRestartsTheTapGuardEvenWhenTheEndWasVisible() {
        var gate = appeared()
        gate.endBecameVisible(digest: "d1", at: after(0))
        XCTAssertTrue(gate.hasBeenShownLongEnough(digest: "d1", at: after(2)))
        gate.cardReappeared(digest: "d1", at: after(5))
        XCTAssertFalse(gate.hasBeenShownLongEnough(digest: "d1", at: after(5.5)))
        XCTAssertTrue(gate.hasBeenShownLongEnough(digest: "d1", at: after(6)))
    }

    func testReturningToChatNeverUnreadsAReadCard() {
        var gate = appeared()
        gate.endBecameVisible(digest: "d1", at: after(0))
        gate.endLeftScreen(digest: "d1", at: after(2))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(3)))
        gate.cardReappeared(digest: "d1", at: after(4))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(4)))
    }

    func testReturningToChatKeepsAStartedSecond() {
        var gate = appeared()
        gate.endBecameVisible(digest: "d1", at: after(0))
        gate.cardReappeared(digest: "d1", at: after(0.5))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(1)))
    }

    func testReturningToChatForAnotherDigestChangesNothing() {
        var gate = appeared()
        gate.cardReappeared(digest: "other", at: after(5))
        XCTAssertTrue(gate.hasBeenShownLongEnough(digest: "d1", at: after(1)))
    }

    // MARK: - Read

    func testTheEndMustStayVisibleForASecondBeforeTheCardIsRead() {
        XCTAssertEqual(ReadToEndGate.readFor, .seconds(1))
    }

    func testACardIsNotReadWhenItAppears() {
        let gate = appeared("d1")

        XCTAssertFalse(gate.isRead(digest: "d1", at: t0))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(60)), "never seen the end, however long it has been up")
    }

    func testACardIsNotReadHalfASecondAfterItsEndBecameVisible() {
        var gate = appeared("d1")

        gate.endBecameVisible(digest: "d1", at: t0)

        XCTAssertFalse(gate.isRead(digest: "d1", at: t0))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(0.5)))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(0.999)))
    }

    func testACardIsReadOnceItsEndStayedVisibleForASecond() {
        var gate = appeared("d1")

        gate.endBecameVisible(digest: "d1", at: t0)

        XCTAssertTrue(gate.isRead(digest: "d1", at: after(1.0)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(1.1)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(600)))
    }

    func testTheEndLeavingBeforeTheSecondIsUpStartsTheSecondAgain() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1", at: t0)
        gate.endLeftScreen(digest: "d1", at: after(0.5))

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(5)), "no end on screen, nothing counts")

        gate.endBecameVisible(digest: "d1", at: after(2))

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(2.5)), "only half a second since it came back")
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(2.999)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(3.0)))
    }

    func testASecondAlreadyUpThenTheEndLeavingStillCounts() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1", at: t0)

        gate.endLeftScreen(digest: "d1", at: after(1.5))

        XCTAssertTrue(gate.isRead(digest: "d1", at: after(1.5)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(30)))
    }

    func testRepeatingEndBecameVisibleKeepsTheFirstMoment() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1", at: t0)

        gate.endBecameVisible(digest: "d1", at: after(0.8))
        gate.endBecameVisible(digest: "d1", at: after(0.95))

        XCTAssertTrue(gate.isRead(digest: "d1", at: after(1.1)), "counted from the first moment, not the latest")
    }

    func testAnEndEventForAnOldDigestIsIgnored() {
        var gate = appeared("d1")
        gate.cardAppeared(digest: "d2", at: after(1))

        gate.endBecameVisible(digest: "d1", at: after(1))

        XCTAssertFalse(gate.isRead(digest: "d2", at: after(100)))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(100)))
    }

    func testALeftScreenEventForAnOldDigestDoesNotRestartTheCurrentCardsSecond() {
        var gate = appeared("d1")
        gate.cardAppeared(digest: "d2", at: t0)
        gate.endBecameVisible(digest: "d2", at: t0)

        gate.endLeftScreen(digest: "d1", at: after(0.5))

        XCTAssertTrue(gate.isRead(digest: "d2", at: after(1.1)))
    }

    func testAnEndEventBeforeAnyCardAppearedIsIgnored() {
        var gate = ReadToEndGate()

        gate.endBecameVisible(digest: "d1", at: t0)

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(10)))
    }

    func testANewDigestStartsUnreadAndRestartsTheSecond() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1", at: t0)
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(2)))

        gate.cardAppeared(digest: "d2", at: after(5))

        XCTAssertFalse(gate.isRead(digest: "d2", at: after(5)))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(5)))

        // The new card's end shows up half a second after it appeared: a second must pass from THERE.
        gate.endBecameVisible(digest: "d2", at: after(5.5))
        XCTAssertFalse(gate.isRead(digest: "d2", at: after(6.0)), "the old card's second does not carry over")
        XCTAssertTrue(gate.isRead(digest: "d2", at: after(6.5)))

        gate.cardAppeared(digest: "d1", at: after(10))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(20)), "a card that comes back is read afresh")
    }

    // MARK: - Visibility interrupted (the app left the foreground, the card's view went away)

    func testAnInterruptionBeforeTheSecondIsUpMeansAFullFreshSecondAfterTheEndIsVisibleAgain() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1", at: t0)

        gate.visibilityInterrupted(at: after(0.6))

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(5)), "nothing is on screen, nothing counts")

        gate.endBecameVisible(digest: "d1", at: after(10))   // the person comes back
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(10.4)), "0.6 s before plus 0.4 s now is not a second")
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(10.999)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(11.0)), "a full second from the new visibility")
    }

    func testAnInterruptionAfterTheSecondIsUpLeavesTheCardRead() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1", at: t0)

        gate.visibilityInterrupted(at: after(1.0))

        XCTAssertTrue(gate.isRead(digest: "d1", at: after(1.0)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(60)), "the end was read; leaving does not un-read it")
    }

    func testAnInterruptionWithNoCardIsANoOp() {
        var gate = ReadToEndGate()

        gate.visibilityInterrupted(at: t0)

        XCTAssertEqual(gate, ReadToEndGate(), "nothing changed")
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(10)))
        gate.cardAppeared(digest: "d1", at: after(11))
        gate.endBecameVisible(digest: "d1", at: after(11))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(12)), "the gate still works for the card that came after")
    }

    func testAnInterruptionWithTheEndNotYetVisibleChangesNothing() {
        var gate = appeared("d1")

        gate.visibilityInterrupted(at: after(0.5))
        gate.endBecameVisible(digest: "d1", at: after(1))

        XCTAssertTrue(gate.isRead(digest: "d1", at: after(2)))
    }

    func testANewDigestStillResetsAfterAnInterruption() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1", at: t0)
        gate.visibilityInterrupted(at: after(2))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(2)))

        gate.cardAppeared(digest: "d2", at: after(3))

        XCTAssertFalse(gate.isRead(digest: "d2", at: after(10)))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(10)))
        gate.endBecameVisible(digest: "d2", at: after(11))
        gate.visibilityInterrupted(at: after(11.5))
        XCTAssertFalse(gate.isRead(digest: "d2", at: after(20)), "the interruption applies to the new card too")
    }

    func testTheSameDigestAppearingAgainNeverUnreadsIt() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1", at: t0)
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(2)))

        gate.cardAppeared(digest: "d1", at: after(30))
        gate.geometryReported(digest: "d1")

        XCTAssertTrue(gate.isRead(digest: "d1", at: after(31)), "a layout change does not un-read a card")
    }

    func testTheSameDigestAppearingAgainDoesNotRestartASecondUnderWay() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1", at: t0)

        gate.cardAppeared(digest: "d1", at: after(0.6))

        XCTAssertTrue(gate.isRead(digest: "d1", at: after(1.1)))
    }

    func testTheLastPageOfThePagedReaderCountsAsReadOnlyAfterASecondToo() {
        var gate = appeared("d1")
        XCTAssertEqual(gate.mode(digest: "d1", at: after(2)), .paged)

        gate.lastPageShown(digest: "d1", at: after(2))

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(2)))
        XCTAssertFalse(gate.isRead(digest: "d1", at: after(2.5)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(3.1)))
        XCTAssertEqual(gate.mode(digest: "d1", at: after(3)), .scroll)
    }

    func testLeavingTheLastPageBeforeTheSecondIsUpStartsItAgain() {
        var gate = appeared("d1")
        gate.lastPageShown(digest: "d1", at: after(2))
        gate.endLeftScreen(digest: "d1", at: after(2.4))

        gate.lastPageShown(digest: "d1", at: after(4))

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(4.5)))
        XCTAssertTrue(gate.isRead(digest: "d1", at: after(5)))
    }

    func testTheLastPageOfAnotherCardDoesNotReadThisOne() {
        var gate = appeared("d1")

        gate.lastPageShown(digest: "other", at: t0)

        XCTAssertFalse(gate.isRead(digest: "d1", at: after(10)))
        XCTAssertFalse(gate.isRead(digest: "other", at: after(10)))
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
        XCTAssertFalse(gate.isRead(digest: "d1", at: t0 + .seconds(600)), "seeing the geometry is not seeing the end")
    }

    func testAGeometryEventForAnOldCardDoesNotCancelTheNewCardsFallback() {
        var gate = appeared("d1")
        gate.cardAppeared(digest: "d2", at: t0)

        gate.geometryReported(digest: "d1")

        XCTAssertEqual(gate.mode(digest: "d2", at: t0 + .seconds(2)), .paged)
    }

    func testAReadCardNeverFallsBackToThePagedReader() {
        var gate = appeared("d1")
        gate.endBecameVisible(digest: "d1", at: t0)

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

    /// How long the end of the text has been on screen, continuously, when the controls are drawn.
    /// `nil`: it never was.
    private func controls(_ model: ApprovalCardModel, endVisibleFor seconds: Double? = nil,
                          state: ApprovalChoiceState? = nil, mode: ReadToEndGate.Mode = .scroll,
                          nowMs: UInt64? = nil, canAnswer: Bool = true,
                          readOnly: Bool = false) -> ApprovalCardControls {
        var gate = ReadToEndGate()
        // The card has been on screen for a while: the appearance guard (always on) is not what these test.
        gate.cardAppeared(digest: model.localDigest, at: t0 - .seconds(5))
        var now = t0
        if let seconds {
            gate.endBecameVisible(digest: model.localDigest, at: t0)
            now = t0 + .milliseconds(Int(seconds * 1000))
        }
        return ApprovalCardControls(model: model, readGate: gate, state: state, mode: mode,
                                    nowMs: nowMs ?? self.nowMs, now: now, canAnswer: canAnswer,
                                    readOnly: readOnly)
    }

    func testInScrollModeAllowIsOffUntilTheEndWasSeen() throws {
        let model = try makeModel()

        let unread = controls(model, endVisibleFor: nil, mode: .scroll)
        XCTAssertTrue(unread.showsAllow)
        XCTAssertEqual(unread.allowTitle, "Allow once")
        XCTAssertFalse(unread.allowEnabled)
        XCTAssertFalse(unread.allowOpensReader)
        XCTAssertTrue(unread.denyEnabled, "Deny never waits for the text to be read")

        let read = controls(model, endVisibleFor: 2, mode: .scroll)
        XCTAssertTrue(read.allowEnabled)
        XCTAssertEqual(read.allowTitle, "Allow once")
        XCTAssertFalse(read.allowOpensReader)
        XCTAssertTrue(read.denyEnabled)
    }

    func testHalfASecondAfterTheEndAppearedAllowIsStillOffAndNothingAlarmingIsSaid() throws {
        let model = try makeModel()

        let early = controls(model, endVisibleFor: 0.5)

        XCTAssertTrue(early.showsAllow, "the card is allowable, it is only too soon")
        XCTAssertFalse(early.allowEnabled)
        XCTAssertEqual(early.allowTitle, ActCopy.allowOnce)
        XCTAssertNil(model.denyOnlyText, "no alarming text: the only line is the plain \"\(ActCopy.readToAllow)\"")
        XCTAssertFalse(model.isDenyOnly)
        XCTAssertTrue(early.denyEnabled)
    }

    func testAllowIsEnabledOnceTheEndHasBeenOnScreenForOnePointOneSeconds() throws {
        let model = try makeModel()

        let ready = controls(model, endVisibleFor: 1.1)

        XCTAssertTrue(ready.allowEnabled)
        XCTAssertTrue(ready.denyEnabled)
    }

    func testTheModelsAllowEnabledFollowsTheSameSecond() throws {
        let model = try makeModel()
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: t0)
        gate.endBecameVisible(digest: model.localDigest, at: t0)

        XCTAssertFalse(model.allowEnabled(atMs: nowMs, gate: gate, at: t0 + .milliseconds(500)))
        XCTAssertTrue(model.allowEnabled(atMs: nowMs, gate: gate, at: t0 + .milliseconds(1100)))
        XCTAssertFalse(model.allowEnabled(atMs: model.card.deadlineAtMs, gate: gate, at: t0 + .milliseconds(1100)),
                       "read, but past its deadline")
    }

    func testInPagedModeBeforeTheReadAllowSaysReviewToAllowAndOpensTheReader() throws {
        let model = try makeModel()

        let paged = controls(model, endVisibleFor: nil, mode: .paged)

        XCTAssertTrue(paged.showsAllow)
        XCTAssertEqual(paged.allowTitle, "Review to allow")
        XCTAssertTrue(paged.allowEnabled)
        XCTAssertTrue(paged.allowOpensReader)
        XCTAssertTrue(paged.denyEnabled)
    }

    func testInPagedModeWhileTheLastPageHasNotBeenUpForASecondAllowStillOpensTheReader() throws {
        let model = try makeModel()

        let early = controls(model, endVisibleFor: 0.5, mode: .paged)

        XCTAssertEqual(early.allowTitle, "Review to allow")
        XCTAssertTrue(early.allowOpensReader)
    }

    func testInPagedModeAfterTheReadAllowIsAllowOnceAgain() throws {
        let model = try makeModel()

        let afterRead = controls(model, endVisibleFor: 2, mode: .paged)

        XCTAssertEqual(afterRead.allowTitle, "Allow once")
        XCTAssertTrue(afterRead.allowEnabled)
        XCTAssertFalse(afterRead.allowOpensReader)
    }

    func testADenyOnlyCardHasNoAllowButCanStillBeDenied() throws {
        let model = try makeModel(denyOnly: "secret")

        for mode: ReadToEndGate.Mode in [.scroll, .paged] {
            let shown = controls(model, endVisibleFor: 2, mode: mode)
            XCTAssertFalse(shown.showsAllow, "\(mode)")
            XCTAssertFalse(shown.allowEnabled, "\(mode)")
            XCTAssertTrue(shown.denyEnabled, "\(mode)")
        }
    }

    func testAnExpiredCardCannotBeAllowedEvenWhenReadOrInPagedMode() throws {
        let model = try makeModel()
        let late = model.card.deadlineAtMs

        XCTAssertFalse(controls(model, endVisibleFor: 2, mode: .scroll, nowMs: late).allowEnabled)
        XCTAssertFalse(controls(model, endVisibleFor: nil, mode: .paged, nowMs: late).allowEnabled)
    }

    func testWhileAnAnswerIsUnderWayNeitherButtonIsEnabled() throws {
        let model = try makeModel()
        let underWay: [ApprovalChoiceState] = [.authenticating, .sent(.allowOnce), .sent(.deny)]

        for state in underWay {
            let shown = controls(model, endVisibleFor: 2, state: state)
            XCTAssertFalse(shown.allowEnabled, "\(state)")
            XCTAssertFalse(shown.denyEnabled, "\(state)")
        }
    }

    func testOnceTheCardIsAnsweredNeitherButtonIsEnabled() throws {
        let model = try makeModel()
        let done: [ApprovalChoiceState] = [.answered(.allowOnce), .answered(.deny), .answeredElsewhere(by: "kobe")]

        for state in done {
            let shown = controls(model, endVisibleFor: 2, state: state)
            XCTAssertFalse(shown.allowEnabled, "\(state)")
            XCTAssertFalse(shown.denyEnabled, "\(state)")
        }
    }

    func testNeitherButtonIsEnabledWhileTheFocusGateIsNotOpen() throws {
        for gate: ApprovalsGate in [.switchedOff, .notAccepted, .focusClosed, .unknown] {
            let model = try makeModel(gate: gate)
            let shown = controls(model, endVisibleFor: 2)
            XCTAssertFalse(shown.allowEnabled, "\(gate)")
            XCTAssertFalse(shown.denyEnabled, "\(gate)")
        }
    }

    func testNeitherButtonIsEnabledWhenTheChatCannotBeAnswered() throws {
        let model = try makeModel()

        for mode: ReadToEndGate.Mode in [.scroll, .paged] {
            let shown = controls(model, endVisibleFor: 2, mode: mode, canAnswer: false)
            XCTAssertFalse(shown.allowEnabled, "\(mode)")
            XCTAssertFalse(shown.denyEnabled, "\(mode)")
            XCTAssertFalse(shown.readOnly, "\(mode): not read-only, only disabled")
        }
    }

    func testAReadOnlyCardSaysSoAndNeitherButtonIsEnabled() throws {
        let model = try makeModel()

        for mode: ReadToEndGate.Mode in [.scroll, .paged] {
            let shown = controls(model, endVisibleFor: 2, mode: mode, readOnly: true)
            XCTAssertTrue(shown.readOnly, "\(mode)")
            XCTAssertFalse(shown.allowEnabled, "\(mode)")
            XCTAssertFalse(shown.denyEnabled, "\(mode)")
        }
        XCTAssertFalse(controls(model, endVisibleFor: 2).readOnly)
    }
}

// MARK: - Is the end on screen?

final class ApprovalEndVisibilityTests: XCTestCase {

    /// The window's visible area (below the status bar, above the keyboard and the composer).
    private let visible = CGRect(x: 0, y: 50, width: 390, height: 600)

    private func marker(at y: CGFloat) -> CGRect { CGRect(x: 20, y: y, width: 300, height: 0) }

    func testTheEndInsideTheBoxAndInsideTheVisibleAreaIsVisible() {
        let box = CGRect(x: 10, y: 200, width: 330, height: 260)

        XCTAssertTrue(ApprovalEndVisibility.endIsVisible(marker: marker(at: 300), textBox: box, visibleArea: visible))
        XCTAssertTrue(ApprovalEndVisibility.endIsVisible(marker: marker(at: box.maxY), textBox: box, visibleArea: visible),
                      "the marker sits right under the last line, on the box's lower edge")
    }

    func testTheEndInsideTheBoxButBelowTheVisibleAreaIsNotVisible() {
        let box = CGRect(x: 10, y: 500, width: 330, height: 260)   // runs to 760; the visible area ends at 650

        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: marker(at: 700), textBox: box, visibleArea: visible),
                       "inside the card's own box, but under the composer")
    }

    func testTheKeyboardCoveringTheEndMakesItNotVisible() {
        let box = CGRect(x: 10, y: 200, width: 330, height: 260)
        let marker = marker(at: 440)
        XCTAssertTrue(ApprovalEndVisibility.endIsVisible(marker: marker, textBox: box, visibleArea: visible))

        let keyboardUp = CGRect(x: 0, y: 50, width: 390, height: 300)   // the visible area now ends at 350

        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: marker, textBox: box, visibleArea: keyboardUp))
    }

    func testAMarkerAboveTheBoxIsNotVisible() {
        let box = CGRect(x: 10, y: 200, width: 330, height: 260)

        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: marker(at: 150), textBox: box, visibleArea: visible),
                       "scrolled out of the top of the box")
    }

    func testAMarkerBelowTheBoxIsNotVisible() {
        let box = CGRect(x: 10, y: 200, width: 330, height: 260)

        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: marker(at: 560), textBox: box, visibleArea: visible),
                       "still scrolled out of the bottom of the box")
    }

    func testAnEmptyBoxOrAnEmptyVisibleAreaIsNeverVisible() {
        let box = CGRect(x: 10, y: 200, width: 330, height: 260)
        let at = marker(at: 300)

        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: at, textBox: .zero, visibleArea: visible))
        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: at, textBox: CGRect(x: 10, y: 300, width: 330, height: 0),
                                                          visibleArea: visible))
        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: at, textBox: box, visibleArea: .zero))
        XCTAssertFalse(ApprovalEndVisibility.endIsVisible(marker: at, textBox: box,
                                                          visibleArea: CGRect(x: 0, y: 300, width: 0, height: 500)))
    }
}

// MARK: - The paged reader's pages

final class ApprovalCardPagesTests: XCTestCase {

    private typealias Row = ApprovalCardPages.Row

    /// The rows a piece of text takes at `columns` per row.
    private func rows(_ text: String, columns: Int) -> Int { max(1, (text.count + columns - 1) / columns) }

    private func height(_ page: [Row], columns: Int) -> Int {
        page.reduce(0) { $0 + rows($1.text, columns: columns) }
    }

    /// Every line rebuilt from the rows that carry it, in page order.
    private func rebuilt(_ pages: [[Row]], lineCount: Int) -> [String] {
        var out = [String](repeating: "", count: lineCount)
        for row in pages.flatMap({ $0 }) { out[row.line] += row.text }
        return out
    }

    private func assertFits(_ pages: [[Row]], rowsPerPage: Int, columns: Int,
                            file: StaticString = #filePath, line: UInt = #line) {
        for (i, page) in pages.enumerated() {
            XCTAssertLessThanOrEqual(height(page, columns: columns), rowsPerPage,
                                     "page \(i) is taller than a page", file: file, line: line)
        }
    }

    func testShortLinesAreKeptWholeInOrderAcrossPagesWithTheBreakBetweenLines() {
        let lines = (1...10).map { "line \($0)" }

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 4, columns: 36)

        XCTAssertEqual(pages.flatMap { $0 }.map(\.text), lines, "no line dropped, cut or reordered")
        XCTAssertEqual(pages.flatMap { $0 }.map(\.line), Array(0..<10))
        XCTAssertTrue(pages.flatMap { $0 }.allSatisfy { $0.startsLine && !$0.continuesOnNextPage })
        XCTAssertEqual(pages.count, 3)
        assertFits(pages, rowsPerPage: 4, columns: 36)
    }

    func testALineThatFitsAPageIsNeverSplitEvenWhenTheCurrentPageIsNearlyFull() {
        // Three rows of a four-row page are used; the next line needs two rows and fits a page of its own.
        let lines = ["a", "b", "c", String(repeating: "x", count: 15), "tail"]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 4, columns: 10)

        let wide = pages.flatMap { $0 }.filter { $0.line == 3 }
        XCTAssertEqual(wide.count, 1, "one piece: it was moved to the next page, not cut")
        XCTAssertEqual(wide.first?.text, lines[3])
        XCTAssertEqual(wide.first?.startsLine, true)
        XCTAssertEqual(wide.first?.continuesOnNextPage, false)
        XCTAssertEqual(pages.first?.map(\.line), [0, 1, 2])
        assertFits(pages, rowsPerPage: 4, columns: 10)
    }

    func testALineLongerThanAPageIsCutAtACharacterBoundaryAndNothingIsLost() {
        let long = String(repeating: "abcdefghij", count: 30)          // 300 characters
        let lines = ["first", long, "last"]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 3, columns: 10)

        XCTAssertEqual(rebuilt(pages, lineCount: 3), lines, "every character is on some page, in order")
        XCTAssertGreaterThan(pages.count, 2)
        assertFits(pages, rowsPerPage: 3, columns: 10)

        let pieces = pages.flatMap { $0 }.filter { $0.line == 1 }
        XCTAssertGreaterThan(pieces.count, 1)
        XCTAssertEqual(pieces.map(\.startsLine), [true] + [Bool](repeating: false, count: pieces.count - 1))
        XCTAssertEqual(pieces.map(\.continuesOnNextPage),
                       [Bool](repeating: true, count: pieces.count - 1) + [false],
                       "every piece but the last says the line goes on")
        XCTAssertEqual(pages.flatMap { $0 }.filter { $0.line != 1 }.map(\.continuesOnNextPage), [false, false])
    }

    func testAPieceThatContinuesEndsItsPageAndTheNextPageResumesTheSameLine() {
        let long = String(repeating: "q", count: 100)

        let pages = ApprovalCardPages.pages(of: ["x", long, "y"], rowsPerPage: 3, columns: 10)

        for (i, page) in pages.enumerated() {
            for (j, row) in page.enumerated() where row.continuesOnNextPage {
                XCTAssertEqual(j, page.count - 1, "page \(i): the continuing piece is the last row")
                let next = pages[i + 1].first
                XCTAssertEqual(next?.line, row.line)
                XCTAssertEqual(next?.startsLine, false)
            }
        }
    }

    func testACutNeverFallsInsideAHiddenCharacterToken() {
        // Ten plain characters, then a token that would straddle the 12th column.
        let token = "\u{27E8}U+202E RLO\u{27E9}"
        let line = String(repeating: "a", count: 10) + token + String(repeating: "b", count: 60)

        let pages = ApprovalCardPages.pages(of: [line], rowsPerPage: 2, columns: 12)

        let rows = pages.flatMap { $0 }
        XCTAssertEqual(rows.map(\.text).joined(), line)
        for row in rows {
            let opens = row.text.filter { $0 == "\u{27E8}" }.count
            let closes = row.text.filter { $0 == "\u{27E9}" }.count
            XCTAssertEqual(opens, closes, "a piece holds whole tokens only: \(row.text.debugDescription)")
        }
    }

    func testALineWiderThanTheScreenTakesMoreRowsAndStillFits() {
        let wide = String(repeating: "x", count: 100)
        let lines = [wide, wide, wide]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 14, columns: 36)

        XCTAssertEqual(rebuilt(pages, lineCount: 3), lines)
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

        XCTAssertEqual(rebuilt(pages, lineCount: model.shownLines.count), model.shownLines)
        assertFits(pages, rowsPerPage: 2, columns: 36)
    }

    func testABlankLineIsNotDroppedWhenItFollowsAFullPage() {
        // The blank line falls exactly where one page is full and the next begins.
        let lines = ["a", "b", "", "c"]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 2, columns: 10)

        XCTAssertEqual(pages.flatMap { $0 }.map(\.line), [0, 1, 2, 3], "a blank line is a row of its own")
        XCTAssertEqual(rebuilt(pages, lineCount: 4), lines, "a blank line is part of the text and must not vanish")
    }

    func testDegenerateSizesNeverLoseTextOrCrash() {
        let lines = ["one", "two", "three"]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 0, columns: 0)

        XCTAssertEqual(rebuilt(pages, lineCount: 3), lines)
    }

    /// A small deterministic generator, so a failure names the shape that failed.
    private struct Lcg {
        var state: UInt64
        mutating func next(_ bound: Int) -> Int {
            state = state &* 6364136223846793005 &+ 1442695040888963407
            return Int((state >> 33) % UInt64(bound))
        }
    }

    private func shape(seed: UInt64, maxLen: Int, tokens: Bool) -> [String] {
        var rng = Lcg(state: seed)
        let tokenPool = ["\u{27E8}tab\u{27E9}", "\u{27E8}CR\u{27E9}", "\u{27E8}U+202E RLO\u{27E9}", "\u{27E8}U+E0041\u{27E9}"]
        return (0..<(1 + rng.next(14))).map { _ -> String in
            var line = ""
            var budget = rng.next(maxLen + 1)
            if rng.next(5) == 0 { budget = 0 }                  // blank lines are common in a command
            while line.count < budget {
                if tokens, rng.next(6) == 0 { line += tokenPool[rng.next(tokenPool.count)] }
                else { line += String(UnicodeScalar(UInt8(97 + rng.next(26)))) }
            }
            return line
        }
    }

    func testOverManyShapesNothingIsDroppedPagesAreNeverTallerAndOnlyLongLinesAreCut() {
        let longestToken = "\u{27E8}U+202E RLO\u{27E9}".count
        var checked = 0
        // One report per KIND of violation (with the first shape that showed it), not one per page.
        var violations: [String: String] = [:]
        func expect(_ ok: Bool, _ kind: String, _ example: @autoclosure () -> String) {
            if !ok, violations[kind] == nil { violations[kind] = example() }
        }

        for rowsPerPage in [1, 2, 3, 5, 14] {
            for columns in [1, 4, 10, 36] {
                for seed in UInt64(1)...40 {
                    let lines = shape(seed: seed &* 7919 &+ UInt64(rowsPerPage * 100 + columns), maxLen: 200, tokens: true)
                    let what = "rows=\(rowsPerPage) columns=\(columns) seed=\(seed) lines=\(lines.map(\.count))"
                    let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: rowsPerPage, columns: columns)
                    let all = pages.flatMap { $0 }
                    checked += 1

                    // Nothing dropped, nothing reordered, every line present (blank ones included).
                    expect(rebuilt(pages, lineCount: lines.count) == lines, "text was dropped or changed", what)
                    expect(all.map(\.line) == all.map(\.line).sorted(), "rows out of order", what)
                    expect(Set(all.map(\.line)) == Set(0..<lines.count), "a line has no row", what)

                    // Never a page taller than asked.
                    for (i, page) in pages.enumerated() {
                        expect(height(page, columns: columns) <= rowsPerPage, "a page is taller than rowsPerPage", "page \(i): \(what)")
                    }

                    for (index, text) in lines.enumerated() {
                        let mine = all.filter { $0.line == index }
                        // A line that fits a page is never split.
                        if rows(text, columns: columns) <= rowsPerPage {
                            expect(mine.count == 1, "a line that fits a page was cut", "line \(index): \(what)")
                        }
                        // Pieces: the first starts the line, only the last stops continuing.
                        expect(mine.map(\.startsLine) == [true] + [Bool](repeating: false, count: max(0, mine.count - 1)),
                               "startsLine is wrong", "line \(index): \(what)")
                        expect(mine.map(\.continuesOnNextPage) == [Bool](repeating: true, count: max(0, mine.count - 1)) + [false],
                               "continuesOnNextPage is wrong", "line \(index): \(what)")
                    }

                    // A piece that continues is the last row of its page, and the next page resumes it.
                    for (i, page) in pages.enumerated() {
                        for (j, row) in page.enumerated() where row.continuesOnNextPage {
                            expect(j == page.count - 1, "a continuing piece is not the last row of its page", "page \(i): \(what)")
                            expect(i + 1 < pages.count && pages[i + 1].first?.line == row.line
                                   && pages[i + 1].first?.startsLine == false,
                                   "the next page does not resume the line", "page \(i): \(what)")
                        }
                    }

                    // A cut never falls inside a token (a token longer than a whole page cannot help it).
                    if rowsPerPage * columns >= longestToken {
                        for row in all {
                            expect(row.text.filter { $0 == "\u{27E8}" }.count == row.text.filter { $0 == "\u{27E9}" }.count,
                                   "a cut fell inside a token", "\(row.text.debugDescription) — \(what)")
                        }
                    }
                }
            }
        }
        XCTAssertGreaterThan(checked, 500)
        for (kind, example) in violations.sorted(by: { $0.key < $1.key }) {
            XCTFail("\(kind): first seen at \(example)")
        }
    }

    // MARK: Minimal shapes of what the property test found

    func testALongLineAfterAFullPageStartsOnTheNextPageInsteadOfOverflowingTheFullOne() {
        // Two rows, both used by "a" and "b"; the next line is longer than a page.
        let lines = ["a", "b", String(repeating: "x", count: 40)]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 2, columns: 10)

        assertFits(pages, rowsPerPage: 2, columns: 10)
        XCTAssertEqual(rebuilt(pages, lineCount: 3), lines)
    }

    func testACutNeverSplitsATokenThatFitsAPageEvenWhenItDoesNotFitWhatIsLeftOfThisOne() {
        // Three rows of four columns; "abcdefgh" takes two, leaving one row (four columns) for a line that
        // starts with a twelve-character token, which fits a whole page exactly.
        let token = "\u{27E8}U+202E RLO\u{27E9}"
        XCTAssertEqual(token.count, 12)
        let lines = ["abcdefgh", token + String(repeating: "x", count: 20)]

        let pages = ApprovalCardPages.pages(of: lines, rowsPerPage: 3, columns: 4)

        XCTAssertEqual(rebuilt(pages, lineCount: 2), lines)
        for row in pages.flatMap({ $0 }) {
            XCTAssertEqual(row.text.filter { $0 == "\u{27E8}" }.count, row.text.filter { $0 == "\u{27E9}" }.count,
                           "a piece holds whole tokens only: \(row.text.debugDescription)")
        }
        assertFits(pages, rowsPerPage: 3, columns: 4)
    }
}
