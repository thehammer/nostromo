// NostromoKit — ApprovalFreshGateTests.swift
//
// "A tap aimed at the card that just went never lands on the card that just arrived." When one card is
// answered and the next takes its place, the buttons sit in the same spot. With the appearance guard on
// (`ApprovalCardControls(appearanceGuard: true)`, what the chat view always sets), a card's Allow AND
// Deny are both off until the card has been on screen for a full second, even when its end was already
// visible from the first moment. What these guard:
//   * half a second after a card became current both buttons are off; after a second Deny is on, and
//     Allow is on once the end has also been read (the end visible for a second);
//   * no time carries over from the card before: a new card (a new digest) starts its own second, and an
//     event for the old digest changes nothing for it;
//   * a card the gate was never told about is not armed, however late it is;
//   * the guard only ADDS a wait: it never turns on a button something else keeps off (an answer under
//     way, a Deny-only card, a closed gate), and with the guard off (the default) nothing changes:
//     Deny is on at once.
//
// Time is passed in as ContinuousClock instants offset by hand; nothing sleeps.

import XCTest
@testable import NostromoKit

final class ApprovalFreshGateTests: XCTestCase {

    private let nowMs: UInt64 = 1_733_400_001_000
    private let t0 = ContinuousClock.now

    private func after(_ seconds: Double) -> ContinuousClock.Instant { t0 + .milliseconds(Int(seconds * 1000)) }

    private func makeModel(_ name: String = "plain-bash", denyOnly: String? = nil,
                       gate: ApprovalsGate = .open) throws -> ApprovalCardModel {
        var card = try ApprovalCardFixtures.card(name)
        if let denyOnly { card["deny_only"] = denyOnly }
        return try ApprovalCardFixtures.model(card, gate: gate)
    }

    /// A card that became current at `t0`, its end already on screen from the same moment.
    private func gateWithEndAlreadyVisible(_ model: ApprovalCardModel) -> ReadToEndGate {
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: t0)
        gate.geometryReported(digest: model.localDigest)
        gate.endBecameVisible(digest: model.localDigest, at: t0)
        return gate
    }

    private func controls(_ model: ApprovalCardModel, _ gate: ReadToEndGate, at now: ContinuousClock.Instant,
                          guarded: Bool = true, state: ApprovalChoiceState? = nil,
                          canAnswer: Bool = true) -> ApprovalCardControls {
        ApprovalCardControls(model: model, readGate: gate, state: state, mode: .scroll, nowMs: nowMs, now: now,
                             canAnswer: canAnswer, readOnly: false, appearanceGuard: guarded)
    }

    // MARK: - The first second

    func testNeitherButtonWorksHalfASecondAfterTheCardBecameCurrent() throws {
        let model = try makeModel()
        let gate = gateWithEndAlreadyVisible(model)

        let early = controls(model, gate, at: after(0.5))

        XCTAssertFalse(early.allowEnabled)
        XCTAssertFalse(early.denyEnabled)
    }

    func testNeitherButtonWorksTheMomentTheCardBecameCurrent() throws {
        let model = try makeModel()
        let gate = gateWithEndAlreadyVisible(model)

        let first = controls(model, gate, at: t0)
        let almost = controls(model, gate, at: after(0.999))

        XCTAssertFalse(first.allowEnabled)
        XCTAssertFalse(first.denyEnabled)
        XCTAssertFalse(almost.allowEnabled)
        XCTAssertFalse(almost.denyEnabled)
    }

    func testBothButtonsWorkOnceTheCardHasBeenOnScreenForASecondAndItsEndWasRead() throws {
        let model = try makeModel()
        let gate = gateWithEndAlreadyVisible(model)

        let later = controls(model, gate, at: after(1.1))

        XCTAssertTrue(later.allowEnabled)
        XCTAssertTrue(later.denyEnabled)
    }

    func testTheSecondIsExactlyOneSecond() throws {
        let model = try makeModel()
        let gate = gateWithEndAlreadyVisible(model)

        XCTAssertTrue(controls(model, gate, at: after(1.0)).denyEnabled)
        XCTAssertTrue(controls(model, gate, at: after(1.0)).allowEnabled)
    }

    func testDenyComesOnAfterTheSecondEvenWhenTheEndWasNeverReached() throws {
        let model = try makeModel()
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: t0)

        let later = controls(model, gate, at: after(1.5))

        XCTAssertTrue(later.denyEnabled, "Deny never waits for the text to be read, only for the card to settle")
        XCTAssertFalse(later.allowEnabled, "Allow still waits for the end to be read")
    }

    func testAllowStillNeedsItsOwnSecondOfTheEndBeingVisible() throws {
        // The card has been up for two seconds, but its end only scrolled into view half a second ago.
        let model = try makeModel()
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: t0)
        gate.endBecameVisible(digest: model.localDigest, at: after(2))

        let justScrolled = controls(model, gate, at: after(2.5))
        let readNow = controls(model, gate, at: after(3.1))

        XCTAssertTrue(justScrolled.denyEnabled)
        XCTAssertFalse(justScrolled.allowEnabled)
        XCTAssertTrue(readNow.allowEnabled)
    }

    // MARK: - Nothing carries over from the card before

    func testANewCardStartsItsOwnSecondWhateverTheCardBeforeHadBeenShown() throws {
        let first = try makeModel("plain-bash")
        let second = try makeModel("edit")
        XCTAssertNotEqual(first.localDigest, second.localDigest, "two different cards")

        var gate = ReadToEndGate()
        gate.cardAppeared(digest: first.localDigest, at: t0)
        gate.endBecameVisible(digest: first.localDigest, at: t0)
        XCTAssertTrue(controls(first, gate, at: after(5)).denyEnabled, "the first card was armed long ago")

        // The first card is answered and the second takes its place at t0 + 5 s.
        gate.cardAppeared(digest: second.localDigest, at: after(5))

        XCTAssertFalse(controls(second, gate, at: after(5.2)).denyEnabled, "the second has been up for 0.2 s")
        XCTAssertFalse(controls(second, gate, at: after(5.9)).denyEnabled)
        XCTAssertTrue(controls(second, gate, at: after(6.0)).denyEnabled)
    }

    func testANewReadToEndGateForTheNextCardIsUnreadAndUnarmed() throws {
        let first = try makeModel("plain-bash")
        let second = try makeModel("edit")
        _ = gateWithEndAlreadyVisible(first)   // the first card's gate, discarded with the card

        var fresh = ReadToEndGate()
        fresh.cardAppeared(digest: second.localDigest, at: after(10))

        XCTAssertFalse(fresh.isRead(digest: second.localDigest, at: after(10.5)))
        XCTAssertFalse(fresh.hasBeenShownLongEnough(digest: second.localDigest, at: after(10.5)))
        XCTAssertFalse(fresh.isRead(digest: first.localDigest, at: after(60)), "the old card is nothing to it")
        XCTAssertFalse(controls(second, fresh, at: after(10.5)).denyEnabled)
    }

    func testEventsForTheOldCardAreIgnoredByTheNewOne() throws {
        let first = try makeModel("plain-bash")
        let second = try makeModel("edit")
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: first.localDigest, at: t0)
        gate.cardAppeared(digest: second.localDigest, at: after(5))

        // Late events from the first card's view must not read or arm the second.
        gate.endBecameVisible(digest: first.localDigest, at: after(5))
        gate.geometryReported(digest: first.localDigest)
        gate.endLeftScreen(digest: first.localDigest, at: after(5.1))

        XCTAssertFalse(gate.isRead(digest: second.localDigest, at: after(20)))
        XCTAssertTrue(gate.hasBeenShownLongEnough(digest: second.localDigest, at: after(6)),
                      "its own second runs from when it appeared")
        XCTAssertFalse(gate.hasBeenShownLongEnough(digest: second.localDigest, at: after(5.5)))
    }

    func testTheSameCardAppearingAgainDoesNotRestartItsSecond() throws {
        let model = try makeModel()
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: t0)

        gate.cardAppeared(digest: model.localDigest, at: after(0.9))   // a re-render

        XCTAssertTrue(gate.hasBeenShownLongEnough(digest: model.localDigest, at: after(1.0)))
    }

    // MARK: - hasBeenShownLongEnough

    func testAGateThatWasNeverToldOfACardHasShownNothing() {
        let gate = ReadToEndGate()

        XCTAssertFalse(gate.hasBeenShownLongEnough(digest: "d1", at: after(60)))
    }

    func testHasBeenShownLongEnoughIsFalseForAnyOtherDigestThanTheCurrentCard() {
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: "d1", at: t0)

        XCTAssertFalse(gate.hasBeenShownLongEnough(digest: "d1", at: after(0.5)))
        XCTAssertTrue(gate.hasBeenShownLongEnough(digest: "d1", at: after(1.2)))
        XCTAssertFalse(gate.hasBeenShownLongEnough(digest: "d2", at: after(60)), "a different card is not shown at all")
    }

    func testACardTheGateWasNeverToldAboutIsNotArmedHoweverLateItIs() throws {
        let model = try makeModel()

        let unknown = controls(model, ReadToEndGate(), at: after(600))

        XCTAssertFalse(unknown.denyEnabled)
        XCTAssertFalse(unknown.allowEnabled)
    }

    // MARK: - The guard only adds a wait

    func testWithoutTheGuardDenyIsOnImmediatelyAsBefore() throws {
        let model = try makeModel()
        var gate = ReadToEndGate()
        gate.cardAppeared(digest: model.localDigest, at: t0)

        let defaulted = ApprovalCardControls(model: model, readGate: gate, state: nil, mode: .scroll,
                                             nowMs: nowMs, now: t0)
        let explicitlyOff = controls(model, gate, at: t0, guarded: false)

        XCTAssertTrue(defaulted.denyEnabled)
        XCTAssertFalse(defaulted.allowEnabled, "Allow still waits for the end to be read")
        XCTAssertEqual(explicitlyOff, defaulted)
    }

    func testWithoutTheGuardAllowIsOnAsSoonAsTheEndWasRead() throws {
        let model = try makeModel()
        let gate = gateWithEndAlreadyVisible(model)

        XCTAssertFalse(controls(model, gate, at: after(0.5), guarded: false).allowEnabled)
        XCTAssertTrue(controls(model, gate, at: after(1.0), guarded: false).allowEnabled)
        XCTAssertTrue(controls(model, gate, at: after(0.5), guarded: false).denyEnabled)
    }

    func testAfterTheSecondTheGuardChangesNothingAtAll() throws {
        let model = try makeModel()
        let gate = gateWithEndAlreadyVisible(model)

        XCTAssertEqual(controls(model, gate, at: after(1.5), guarded: true),
                       controls(model, gate, at: after(1.5), guarded: false))
    }

    func testTheGuardNeverTurnsOnAButtonWhileAnAnswerIsUnderWay() throws {
        let model = try makeModel()
        let gate = gateWithEndAlreadyVisible(model)

        for state in [ApprovalChoiceState.authenticating, .sent(.allowOnce), .sent(.deny),
                      .answered(.allowOnce), .answeredElsewhere(by: "Mac")] {
            let result = controls(model, gate, at: after(5), state: state)

            XCTAssertFalse(result.allowEnabled, "\(state)")
            XCTAssertFalse(result.denyEnabled, "\(state)")
        }
    }

    func testTheGuardNeverTurnsOnAButtonOfAChatThatCannotBeAnswered() throws {
        let model = try makeModel()
        let gate = gateWithEndAlreadyVisible(model)

        let result = controls(model, gate, at: after(5), canAnswer: false)

        XCTAssertFalse(result.allowEnabled)
        XCTAssertFalse(result.denyEnabled)
    }

    func testTheGuardNeverTurnsOnADenyOnlyCardsAllowButDenyComesOnAfterTheSecond() throws {
        let model = try makeModel(denyOnly: "secret")
        let gate = gateWithEndAlreadyVisible(model)

        let early = controls(model, gate, at: after(0.5))
        let later = controls(model, gate, at: after(5))

        XCTAssertFalse(early.denyEnabled)
        XCTAssertFalse(later.showsAllow)
        XCTAssertFalse(later.allowEnabled)
        XCTAssertTrue(later.denyEnabled)
    }

    func testTheGuardNeverTurnsOnDenyWhenTheApprovalsGateIsNotOpen() throws {
        let model = try makeModel(gate: .switchedOff)
        let gate = gateWithEndAlreadyVisible(model)

        let result = controls(model, gate, at: after(5))

        XCTAssertFalse(result.denyEnabled)
        XCTAssertFalse(result.allowEnabled)
    }
}
