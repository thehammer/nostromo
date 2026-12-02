// NostromoKit — DeviceActStoreBrokenKeyTests.swift
//
// A read of this device's own key has three outcomes besides a key: ABSENT, LOCKED (the phone is
// locked: `errSecInteractionNotAllowed`, or any failure while the app is not active or protected data
// is not available) and BROKEN (any other failure, with the app active and protected data available,
// on two reads in a row, the second on the next run-loop turn).
//
//   * Locked is neutral: no alarm, no Withdraw, nothing deleted, read again on active / protected data.
//   * Broken: acting is off with its own reason, Withdraw is offered (and only then deletes the blob),
//     nothing deletes it by itself, a mismatch alarm for a key id other than the last one read still
//     shows, and a later read that works leaves it.
//
// Each test names the guard it exists for, so that removing the guard fails it.

import XCTest
import CryptoKit
import Security
@testable import NostromoKit

@MainActor
final class DeviceActStoreBrokenKeyTests: XCTestCase {

    private let device = "Ada's iPhone"
    private let foreignKeyId = "someoneElsesKey01"
    /// A failure that is neither "locked" nor "nothing there".
    private let authFailed: Error = ActKeyError.keychain(errSecAuthFailed)

    /// Every read fails with `error` from now on; the read happens and its retry gets its turn.
    private func failReads(_ rig: ActRig, with error: Error? = nil) async {
        rig.keyStore.loadError = error ?? authFailed
        rig.store.refreshOwnKey()
        await actPump()
    }

    private func confirmAnOffer(_ rig: ActRig) async throws -> DeviceActStore.ConfirmOutcome {
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)
        return await rig.store.confirm(offer: offer)
    }

    // MARK: - Locked is neutral

    // Guard: `errSecInteractionNotAllowed` is classified as locked, so it never counts toward broken.
    func testReadsRefusedBecauseThePhoneIsLockedStayNeutralAndReadAgainOnceUnlocked() async {
        let rig = ActRig()
        rig.putAtAct()
        XCTAssertTrue(rig.store.canAct)

        rig.keyStore.failLoad = true
        rig.store.refreshOwnKey()
        await actPump()
        rig.store.refreshOwnKey()
        await actPump()

        XCTAssertTrue(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertNil(rig.store.alert)
        XCTAssertFalse(rig.store.offersWithdraw)
        XCTAssertFalse(rig.store.canAct)
        XCTAssertEqual(rig.store.actDisabledReason, ActCopy.unlockToSend(device: device))
        XCTAssertEqual(rig.keyStore.deleteCount, 0)

        rig.keyStore.failLoad = false
        rig.protectedData.send(())
        await actPump()

        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertTrue(rig.store.canAct)
        XCTAssertNil(rig.store.actDisabledReason)
    }

    // Guard: the `NSOSStatusErrorDomain` branch of the lock classification (an error that reaches the
    // store as an `NSError` rather than as the Kit's own `ActKeyError`).
    func testALockedPhoneReportedAsAnNSErrorIsStillLockedNotBroken() async {
        let rig = ActRig()
        rig.putAtAct()

        await failReads(rig, with: NSError(domain: NSOSStatusErrorDomain, code: Int(errSecInteractionNotAllowed)))

        XCTAssertTrue(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertFalse(rig.store.offersWithdraw)
    }

    // Guard: broken needs a second failed read; one failure is only a doubt, and the second read is
    // not made in the same breath as the first.
    func testASingleFailedReadIsOnlyADoubtUntilTheNextRunLoopTurn() async {
        let rig = ActRig()
        rig.putAtAct()

        rig.keyStore.loadError = authFailed
        rig.store.refreshOwnKey()

        XCTAssertFalse(rig.store.keyBroken, "one failure is not a verdict")
        XCTAssertTrue(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.offersWithdraw)
        XCTAssertNil(rig.store.alert)
        XCTAssertEqual(rig.store.actDisabledReason, ActCopy.unlockToSend(device: device))

        await actPump()

        XCTAssertTrue(rig.store.keyBroken)
        XCTAssertFalse(rig.store.keyUnreadable)
    }

    // Guard: only the read made on the next run-loop turn is the second look. A second trigger in the
    // same turn (the app becomes active and protected data becomes available together, at the unlock)
    // is not a second failure, so a race with the unlock cannot show broken through two triggers.
    func testASecondTriggerInTheSameTurnIsNotTheConfirmingRead() async {
        let rig = ActRig()
        rig.putAtAct()

        rig.keyStore.loadError = authFailed
        rig.store.refreshOwnKey()
        rig.store.refreshOwnKey()

        XCTAssertFalse(rig.store.keyBroken, "two triggers in one turn are one doubt")
        XCTAssertTrue(rig.store.keyUnreadable)

        await actPump()

        XCTAssertTrue(rig.store.keyBroken, "the read on the next turn is the verdict")
    }

    // MARK: - Broken

    // Guard: a non-lock failure on an unlocked phone with the app active is BROKEN: acting off with its
    // own reason, Withdraw offered, and nothing is deleted until the operator withdraws; Withdraw
    // deletes the blob and a later grant works.
    func testAKeyThatKeepsFailingOnAnUnlockedPhoneIsBrokenAndOnlyWithdrawDeletesIt() async throws {
        let rig = ActRig()
        rig.putAtAct()
        XCTAssertTrue(rig.store.canAct)

        await failReads(rig)

        XCTAssertTrue(rig.store.keyBroken)
        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.canAct)
        XCTAssertEqual(rig.store.actDisabledReason, ActCopy.keyUnusable(device: device))
        XCTAssertNil(rig.store.alert, "the key is unusable, not another device's")
        XCTAssertTrue(rig.store.offersWithdraw)
        XCTAssertEqual(rig.keyStore.deleteCount, 0, "nothing deletes a broken key by itself")
        XCTAssertTrue(rig.keyStore.hasKey)

        rig.store.withdraw()

        XCTAssertEqual(rig.keyStore.deleteCount, 1)
        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertNil(rig.store.alert, "this device's own withdrawal is not another device's key")
        XCTAssertFalse(rig.store.offersWithdraw, "offered once, not again")

        // The blob that failed is gone; a new grant makes a new key that reads.
        rig.keyStore.loadError = nil
        let outcome = try await confirmAnOffer(rig)
        guard case .sent(let keyId) = outcome else { return XCTFail("expected .sent, got \(outcome)") }
        rig.feedState(tier: .act, keyId: keyId)

        XCTAssertEqual(rig.keyStore.createCount, 1)
        XCTAssertTrue(rig.store.canAct, "a grant made after the withdrawal works")
        XCTAssertNil(rig.store.alert)
        XCTAssertNil(rig.store.actDisabledReason)
    }

    // Guard: `withdraw()` ends the session (`session.tierChanged(to: .watch)`), also from a broken
    // key. The only session there can be while the key is broken is one still being unlocked.
    func testWithdrawingABrokenKeyEndsTheSessionWithTheWithdrawnReason() async {
        let rig = ActRig()
        rig.putAtAct()
        await failReads(rig)
        XCTAssertTrue(rig.store.keyBroken)
        rig.authenticator.mode = .suspend
        rig.session.perform { _ in }
        XCTAssertEqual(rig.session.state, .unlocking)

        rig.store.withdraw()

        XCTAssertEqual(rig.session.state, .locked)
        XCTAssertEqual(rig.session.lastEndReason, .tierWithdrawn)
        await actPump()
        rig.authenticator.resumePending(with: nil)
    }

    // Guard: reading a broken key with Act held locks the session with the broken reason
    // (`readOwnKey`'s `keyBroken` branch).
    func testAKeyFoundBrokenEndsAnUnlockUnderWayWithTheBrokenReason() async {
        let rig = ActRig()
        rig.putAtAct()
        rig.keyStore.loadError = authFailed
        rig.store.refreshOwnKey()   // the first failure; the second read is queued
        rig.authenticator.mode = .suspend
        rig.session.perform { _ in }
        XCTAssertEqual(rig.session.state, .unlocking)

        await actPump()

        XCTAssertTrue(rig.store.keyBroken)
        XCTAssertEqual(rig.session.state, .locked)
        XCTAssertEqual(rig.session.lastEndReason, .keyBroken)
        rig.authenticator.resumePending(with: nil)
    }

    // Guard: a state frame that says Act while the key is broken locks the session with the broken
    // reason (`apply(_ state:)`'s `keyBroken` branch), rather than treating the matching key as usable.
    func testActHeldWhileTheKeyIsBrokenEndsAnUnlockUnderWayWithTheBrokenReason() async {
        let rig = ActRig()
        await failReads(rig)   // Act is not held yet
        XCTAssertTrue(rig.store.keyBroken)
        rig.authenticator.mode = .suspend
        rig.session.perform { _ in }
        XCTAssertEqual(rig.session.state, .unlocking)

        rig.putAtAct()

        XCTAssertEqual(rig.session.state, .locked)
        XCTAssertEqual(rig.session.lastEndReason, .keyBroken)
        rig.authenticator.resumePending(with: nil)
    }

    // Guard: classification covers every non-lock failure, not only Keychain statuses: a blob CryptoKit
    // will not load is broken.
    func testABlobCryptoKitWillNotLoadIsABrokenKey() async {
        let rig = ActRig(loadError: CryptoKitError.incorrectParameterSize)
        rig.putAtAct()

        await actPump()

        XCTAssertTrue(rig.store.keyBroken)
        XCTAssertFalse(rig.store.canAct)
        XCTAssertTrue(rig.store.offersWithdraw)
        XCTAssertEqual(rig.store.actDisabledReason, ActCopy.keyUnusable(device: device))
        XCTAssertEqual(rig.keyStore.deleteCount, 0)
    }

    // Guard: a key that reads again leaves broken (`markKeyReadable` on a successful read), and the
    // count of failed reads starts over, so a new failure takes two reads again.
    func testABrokenKeyThatReadsAgainIsUsableAgainAndAFreshFailureIsJudgedAnew() async {
        let rig = ActRig()
        rig.putAtAct()
        await failReads(rig)
        XCTAssertTrue(rig.store.keyBroken)

        rig.keyStore.loadError = nil
        rig.store.refreshOwnKey()

        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertEqual(rig.store.ownKeyId, rig.keyId)
        XCTAssertTrue(rig.store.canAct)
        XCTAssertFalse(rig.store.offersWithdraw)
        XCTAssertNil(rig.store.actDisabledReason)

        await failReads(rig)

        XCTAssertTrue(rig.store.keyBroken, "the second failure of a new run decides again")
    }

    // Guard: a broken key stays broken while reads keep failing (the active scene and protected data
    // re-reads do not flip it to merely unreadable) and nothing deletes it by itself, however it is fed.
    func testABrokenKeyIsNeverDeletedByReadsOrFrames() async {
        let rig = ActRig()
        rig.putAtAct()
        await failReads(rig)
        XCTAssertTrue(rig.store.keyBroken)

        rig.store.refreshOwnKey()
        await actPump()
        rig.protectedData.send(())
        await actPump()
        rig.session.scenePhaseChanged(to: .inactive)
        rig.session.scenePhaseChanged(to: .active)
        await actPump()
        rig.feedState(tier: .act, keyId: rig.keyId)
        rig.feedState(tier: .act, keyId: foreignKeyId)
        rig.feedState(tier: .pending)
        rig.feedOffer()
        rig.feedState(tier: .unknown)

        XCTAssertTrue(rig.store.keyBroken)
        XCTAssertEqual(rig.keyStore.deleteCount, 0)
        XCTAssertTrue(rig.keyStore.hasKey)
    }

    // MARK: - Broken does not hide a mismatch

    // Guard: the mismatch alarm is not suppressed by a broken key when the host names a key id other
    // than the last one read.
    func testABrokenKeyDoesNotHideAnotherDevicesKey() async {
        let rig = ActRig()   // the key was read at launch
        await failReads(rig)
        XCTAssertTrue(rig.store.keyBroken)

        rig.feedState(tier: .act, keyId: foreignKeyId)

        XCTAssertEqual(rig.store.alert, .keyMismatch)
        XCTAssertTrue(rig.store.offersWithdraw)
        XCTAssertFalse(rig.store.canAct)
        XCTAssertNotEqual(rig.store.actDisabledReason, ActCopy.keyUnusable(device: device),
                          "the alarm says it instead")
        XCTAssertEqual(rig.keyStore.deleteCount, 0)
    }

    // Guard: with no key id ever read (the store failed from the start) the host's id cannot be called
    // another device's: broken, not mismatch.
    func testABrokenKeyNeverReadIsBrokenNotAMismatch() async {
        let rig = ActRig(loadError: authFailed)
        rig.putAtAct()
        await actPump()

        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertTrue(rig.store.keyBroken)
        XCTAssertNil(rig.store.alert)
        XCTAssertTrue(rig.store.offersWithdraw)
        XCTAssertEqual(rig.store.actDisabledReason, ActCopy.keyUnusable(device: device))
        XCTAssertFalse(rig.store.canAct)
    }

    // Guard: withdrawing a key whose id was never read remembers the host's id as this device's own
    // (`withdraw()`'s `deletedOwnKeyId` for a never-read key), so the host naming it afterwards is not
    // a false "Another device confirmed this grant".
    func testWithdrawingABrokenKeyNeverReadDoesNotRaiseAMismatchAfterwards() async {
        let rig = ActRig(loadError: authFailed)
        rig.putAtAct()
        await actPump()
        XCTAssertTrue(rig.store.keyBroken)

        rig.store.withdraw()

        XCTAssertEqual(rig.keyStore.deleteCount, 1)
        XCTAssertNil(rig.store.alert)
        XCTAssertFalse(rig.store.offersWithdraw)
    }

    // MARK: - Locked versus broken: when it is not a verdict

    // Guard: the unlock race. The read at the moment of the unlock fails once (a queued error), the
    // read that follows works: the key is never shown as broken and acting resumes.
    func testAReadThatLosesARaceWithTheUnlockIsNotBroken() async {
        let rig = ActRig(keyReadable: false)   // locked at launch
        rig.putAtAct()
        XCTAssertTrue(rig.store.keyUnreadable)

        rig.keyStore.failLoad = false
        rig.keyStore.queuedLoadErrors = [authFailed]
        rig.protectedData.send(())
        await actPump()

        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertNil(rig.store.alert)
        XCTAssertFalse(rig.store.offersWithdraw)
        XCTAssertTrue(rig.store.canAct)
        XCTAssertNil(rig.store.actDisabledReason)
        XCTAssertEqual(rig.keyStore.deleteCount, 0)
    }

    // Guard: `isProtectedDataAvailable()` is consulted: a non-lock failure while protected data is not
    // available is locked, however many reads; once it is available and the failure persists, broken.
    func testAFailureWhileProtectedDataIsUnavailableIsLockedNotBroken() async {
        let rig = ActRig()
        rig.putAtAct()
        rig.protectedDataAvailableNow = false

        await failReads(rig)
        await failReads(rig)

        XCTAssertTrue(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertFalse(rig.store.offersWithdraw)
        XCTAssertEqual(rig.store.actDisabledReason, ActCopy.unlockToSend(device: device))

        rig.protectedDataAvailableNow = true
        rig.protectedData.send(())
        await actPump()

        XCTAssertTrue(rig.store.keyBroken, "the same failure with the phone unlocked is a verdict")
    }

    // Guard: `appActive` is consulted: a non-lock failure while the app is not active is locked; once
    // the app is active and the failure persists, broken.
    func testAFailureWhileTheAppIsNotActiveIsLockedNotBroken() async {
        let rig = ActRig(active: false)
        rig.putAtAct()

        await failReads(rig)
        await failReads(rig)

        XCTAssertTrue(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertFalse(rig.store.offersWithdraw)

        rig.session.scenePhaseChanged(to: .active)
        await actPump()

        XCTAssertTrue(rig.store.keyBroken, "the same failure with the app in the foreground is a verdict")
    }

    // Guard: a lock error while the key was judged broken makes it locked again (`keyBroken` cleared in
    // the locked branch): no Withdraw is offered and Withdraw would delete nothing.
    func testABrokenKeyThatThenReadsAsLockedIsLockedAgainWithNoWithdraw() async {
        let rig = ActRig()
        rig.putAtAct()
        await failReads(rig)
        XCTAssertTrue(rig.store.keyBroken)

        rig.keyStore.failLoad = true
        rig.store.refreshOwnKey()

        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertTrue(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.offersWithdraw)

        rig.store.withdraw()

        XCTAssertEqual(rig.keyStore.deleteCount, 0)
        XCTAssertTrue(rig.keyStore.hasKey)
    }

    // MARK: - canAct

    // Guard: the `!keyUnreadable` term of `canAct`. The key was read (so its id matches) and later is
    // not readable: acting is off although the ids match.
    func testActingIsOffWhenAKeyThatWasReadEarlierLaterBecomesUnreadable() {
        let rig = ActRig()
        rig.putAtAct()
        XCTAssertTrue(rig.store.canAct)

        rig.keyStore.failLoad = true
        rig.store.refreshOwnKey()

        XCTAssertTrue(rig.store.keyMatches, "the id last read still matches: only the read state says no")
        XCTAssertFalse(rig.store.canAct)
    }

    // Guard: the `!keyBroken` term of `canAct`, same shape.
    func testActingIsOffWhenAKeyThatWasReadEarlierLaterIsBroken() async {
        let rig = ActRig()
        rig.putAtAct()
        XCTAssertTrue(rig.store.canAct)

        await failReads(rig)

        XCTAssertTrue(rig.store.keyBroken)
        XCTAssertTrue(rig.store.keyMatches, "the id last read still matches: only the read state says no")
        XCTAssertFalse(rig.store.canAct)
    }

    // MARK: - Confirming

    // Guard: `confirm` clears the unreadable flag at once (the key it just made is in hand), without
    // the app becoming active again.
    func testConfirmingAGrantLeavesTheLockedStateAtOnce() async throws {
        let rig = ActRig()
        rig.keyStore.failLoad = true
        rig.store.refreshOwnKey()
        XCTAssertTrue(rig.store.keyUnreadable)

        let outcome = try await confirmAnOffer(rig)

        guard case .sent = outcome else { return XCTFail("expected .sent, got \(outcome)") }
        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.keyBroken)
    }

    // Guard: `confirm` clears the broken flag at once, same as above (a new grant replaces the blob).
    func testConfirmingAGrantLeavesTheBrokenStateAtOnce() async throws {
        let rig = ActRig()
        await failReads(rig)
        XCTAssertTrue(rig.store.keyBroken)

        let outcome = try await confirmAnOffer(rig)

        guard case .sent = outcome else { return XCTFail("expected .sent, got \(outcome)") }
        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.offersWithdraw)
    }
}
