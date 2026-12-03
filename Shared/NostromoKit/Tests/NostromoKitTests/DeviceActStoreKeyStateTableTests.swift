// NostromoKit — DeviceActStoreKeyStateTableTests.swift
//
// One test per key state, each asserting everything a screen reads at once, so that two derived
// answers cannot drift apart unnoticed:
//
//   canAct, canWithdraw, offersWithdraw, actDisabledReason, keyBrokenNotice, alert, keyFingerprint,
//   ownKeyId.
//
// The rules the table pins:
//   * `canWithdraw` is the one rule for "Withdraw may be offered at all": Act is held and the key is
//     not merely locked (withdrawing a locked key would delete the real one, and `withdraw()` refuses).
//   * `offersWithdraw` is "Withdraw as the remedy for a problem" (a mismatch, or a broken key) and is
//     never true where `canWithdraw` is false.
//   * `keyBrokenNotice` is the broken-key sentence, only at Act, only while broken, and not while the
//     mismatch alarm says its own thing. `actDisabledReason` is the unlock prompt when locked, else it.
//   * `keyFingerprint` is set by every successful read and by `confirm`, kept while the key is only
//     locked, CLEARED when the key is found broken, and cleared by every deletion.
//
// Each test names the guard it exists for, so that removing the guard fails it.

import XCTest
import Security
@testable import NostromoKit

@MainActor
final class DeviceActStoreKeyStateTableTests: XCTestCase {

    private let device = "Ada's iPhone"
    private let foreignKeyId = "someoneElsesKey01"
    private let authFailed: Error = ActKeyError.keychain(errSecAuthFailed)

    private var unusable: String { ActCopy.keyUnusable(device: device) }

    // MARK: - The states

    private func healthy() -> ActRig {
        let rig = ActRig()
        rig.putAtAct()
        return rig
    }

    private func locked() async -> ActRig {
        let rig = healthy()
        rig.keyStore.failLoad = true
        rig.store.refreshOwnKey()
        await actPump()
        return rig
    }

    private func brokenAfterAGoodRead() async -> ActRig {
        let rig = healthy()
        rig.keyStore.loadError = authFailed
        rig.store.refreshOwnKey()
        await actPump()
        return rig
    }

    private func brokenNeverRead() async -> ActRig {
        let rig = ActRig(loadError: authFailed)
        rig.putAtAct()
        await actPump()
        return rig
    }

    private func brokenWithAForeignKeyNamed() async -> ActRig {
        let rig = await brokenAfterAGoodRead()
        rig.feedState(tier: .act, keyId: foreignKeyId)
        return rig
    }

    private func lockedWithAForeignKeyNamed() async -> ActRig {
        let rig = mismatchOnAHealthyKey()
        rig.keyStore.failLoad = true
        rig.store.refreshOwnKey()
        await actPump()
        return rig
    }

    private func mismatchOnAHealthyKey() -> ActRig {
        let rig = ActRig()
        rig.feedState(tier: .act, keyId: foreignKeyId)
        return rig
    }

    /// Everything a screen reads, asserted together. Every expectation is spelled out per state.
    private func assertState(_ rig: ActRig, canAct: Bool, canWithdraw: Bool, offersWithdraw: Bool,
                             reason: String?, notice: String?, alert: DeviceActStore.Alert?,
                             fingerprint: String?, ownKeyId: String?, _ label: String,
                             file: StaticString = #filePath, line: UInt = #line) {
        let store = rig.store
        XCTAssertEqual(store.canAct, canAct, "\(label): canAct", file: file, line: line)
        XCTAssertEqual(store.canWithdraw, canWithdraw, "\(label): canWithdraw", file: file, line: line)
        XCTAssertEqual(store.offersWithdraw, offersWithdraw, "\(label): offersWithdraw", file: file, line: line)
        XCTAssertEqual(store.actDisabledReason, reason, "\(label): actDisabledReason", file: file, line: line)
        XCTAssertEqual(store.keyBrokenNotice, notice, "\(label): keyBrokenNotice", file: file, line: line)
        XCTAssertEqual(store.alert, alert, "\(label): alert", file: file, line: line)
        XCTAssertEqual(store.keyFingerprint, fingerprint, "\(label): keyFingerprint", file: file, line: line)
        XCTAssertEqual(store.ownKeyId, ownKeyId, "\(label): ownKeyId", file: file, line: line)
    }

    private func confirmAnOffer(_ rig: ActRig) async throws -> DeviceActStore.ConfirmOutcome {
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)
        return await rig.store.confirm(offer: offer)
    }

    // MARK: - The table

    // Guard: a healthy key at Act acts, offers Withdraw only as a plain control (not as a remedy), and
    // says nothing.
    func testStateHealthyAct() {
        let rig = healthy()

        assertState(rig, canAct: true, canWithdraw: true, offersWithdraw: false, reason: nil, notice: nil,
                    alert: nil, fingerprint: ActFingerprint.display(rig.publicKeyX963), ownKeyId: rig.keyId,
                    "healthy")
    }

    // Guard: locked is neutral. Withdraw is not offered in either sense (`!keyUnreadable` in
    // `canWithdraw`), the unlock prompt is the reason, no broken sentence, and the last fingerprint
    // stays because a locked key is not "no key".
    func testStateLocked() async {
        let rig = await locked()

        assertState(rig, canAct: false, canWithdraw: false, offersWithdraw: false,
                    reason: ActCopy.unlockToSend(device: device), notice: nil, alert: nil,
                    fingerprint: ActFingerprint.display(rig.publicKeyX963), ownKeyId: rig.keyId, "locked")
    }

    // Guard: a key that keeps failing on an unlocked phone is broken: Withdraw is allowed AND offered
    // (it is the way out), the broken sentence is both the disabled reason and the notice, and the
    // fingerprint is cleared because a blob that cannot be used vouches for nothing. The id last read
    // is still remembered.
    func testStateBrokenAfterAGoodRead() async {
        let rig = await brokenAfterAGoodRead()

        assertState(rig, canAct: false, canWithdraw: true, offersWithdraw: true, reason: unusable,
                    notice: unusable, alert: nil, fingerprint: nil, ownKeyId: rig.keyId, "broken after a read")
        XCTAssertEqual(unusable, "This Ada's iPhone's signing key can't be used. Withdraw and grant again.")
    }

    // Guard: a key never read that is found broken still allows and offers Withdraw, and the host
    // naming a key id is not called a mismatch (there is no id of ours to compare it with).
    func testStateBrokenWithAKeyNeverRead() async {
        let rig = await brokenNeverRead()

        assertState(rig, canAct: false, canWithdraw: true, offersWithdraw: true, reason: unusable,
                    notice: unusable, alert: nil, fingerprint: nil, ownKeyId: nil, "broken, never read")
    }

    // Guard: a broken key does not hide another device's key: the alarm shows and says it instead
    // (`keyBrokenNotice` is nil while the alarm is up, so is the disabled reason), and Withdraw is
    // still offered.
    func testStateBrokenAndAnotherDevicesKeyNamed() async {
        let rig = await brokenWithAForeignKeyNamed()

        assertState(rig, canAct: false, canWithdraw: true, offersWithdraw: true, reason: nil, notice: nil,
                    alert: .keyMismatch, fingerprint: nil, ownKeyId: rig.keyId, "broken + mismatch")
    }

    // Guard: a mismatch on a key that reads fine offers Withdraw as the remedy, never acts, and keeps
    // showing the device's own fingerprint (the alarm is about the other key, not this one).
    func testStateMismatchOnAHealthyKey() {
        let rig = mismatchOnAHealthyKey()

        assertState(rig, canAct: false, canWithdraw: true, offersWithdraw: true, reason: nil, notice: nil,
                    alert: .keyMismatch, fingerprint: ActFingerprint.display(rig.publicKeyX963),
                    ownKeyId: rig.keyId, "mismatch")
    }

    // Guard: at Watch nothing about Withdraw or a broken key is offered (the `tier == .act` terms of
    // `canWithdraw` and `keyBrokenNotice`), and the key the tier change deleted takes its fingerprint.
    func testStateWatch() {
        let rig = healthy()
        rig.feedState(tier: .watch)

        assertState(rig, canAct: false, canWithdraw: false, offersWithdraw: false, reason: nil, notice: nil,
                    alert: nil, fingerprint: nil, ownKeyId: nil, "watch")
    }

    // Guard: with a raise still open the device does not hold Act: no Withdraw, no broken sentence,
    // not even for a key that is broken. The pending tier deletes nothing, so a healthy key keeps its
    // fingerprint.
    func testStatePending() async {
        let rig = healthy()
        rig.feedState(tier: .pending)

        assertState(rig, canAct: false, canWithdraw: false, offersWithdraw: false, reason: nil, notice: nil,
                    alert: nil, fingerprint: ActFingerprint.display(rig.publicKeyX963), ownKeyId: rig.keyId,
                    "pending")
    }

    // Guard: the `tier == .act` terms hold for a key that is broken too: a broken key at a pending
    // raise offers nothing and says nothing.
    func testStatePendingWithABrokenKey() async {
        let rig = await brokenAfterAGoodRead()
        rig.feedState(tier: .pending)

        XCTAssertTrue(rig.store.keyBroken)
        assertState(rig, canAct: false, canWithdraw: false, offersWithdraw: false, reason: nil, notice: nil,
                    alert: nil, fingerprint: nil, ownKeyId: rig.keyId, "pending, broken")
    }

    // MARK: - The two Withdraw answers cannot disagree

    // Guard: `offersWithdraw` is derived from `canWithdraw`: wherever Withdraw is offered as a remedy
    // it is allowed, and wherever the key is locked neither is true, in every state of the table.
    func testOffersWithdrawNeverWithoutCanWithdrawAndNeitherForALockedKey() async {
        let states: [(String, ActRig)] = [
            ("healthy", healthy()),
            ("locked", await locked()),
            ("broken after a read", await brokenAfterAGoodRead()),
            ("broken, never read", await brokenNeverRead()),
            ("broken + mismatch", await brokenWithAForeignKeyNamed()),
            ("mismatch", mismatchOnAHealthyKey()),
            ("locked + mismatch", await lockedWithAForeignKeyNamed()),
        ]
        for (label, rig) in states {
            if rig.store.offersWithdraw {
                XCTAssertTrue(rig.store.canWithdraw, "\(label): offered but not allowed")
            }
            if rig.store.keyUnreadable {
                XCTAssertFalse(rig.store.canWithdraw, "\(label): locked, yet Withdraw is allowed")
                XCTAssertFalse(rig.store.offersWithdraw, "\(label): locked, yet Withdraw is offered")
            }
        }
        // The locked-with-a-mismatch row is the one that tells the two rules apart: the alarm is
        // suppressed while locked, and Withdraw (which would delete the real key) is off with it.
        let lockedMismatch = states[6].1
        XCTAssertTrue(lockedMismatch.store.keyUnreadable)
        XCTAssertNil(lockedMismatch.store.alert)
        XCTAssertFalse(lockedMismatch.store.canWithdraw)
        XCTAssertFalse(lockedMismatch.store.offersWithdraw)
    }

    // MARK: - The fingerprint across the broken state

    // Guard: the fingerprint is kept through the first, unconfirmed failed read (the key is only
    // locked as far as anyone knows) and cleared only by the verdict.
    func testTheFingerprintIsKeptThroughTheDoubtAndClearedByTheVerdict() async {
        let rig = healthy()
        let shown = ActFingerprint.display(rig.publicKeyX963)
        XCTAssertEqual(rig.store.keyFingerprint, shown)

        rig.keyStore.loadError = authFailed
        rig.store.refreshOwnKey()

        XCTAssertTrue(rig.store.keyUnreadable, "one failure is a doubt, shown as locked")
        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertEqual(rig.store.keyFingerprint, shown, "a doubt is not a verdict")

        await actPump()

        XCTAssertTrue(rig.store.keyBroken)
        XCTAssertNil(rig.store.keyFingerprint, "the verdict clears it")
    }

    // Guard: a broken key that reads again shows its fingerprint again (the successful read sets it),
    // and the screens' broken answers go with it.
    func testABrokenKeyThatReadsAgainShowsItsFingerprintAgain() async {
        let rig = await brokenAfterAGoodRead()
        XCTAssertNil(rig.store.keyFingerprint)

        rig.keyStore.loadError = nil
        rig.store.refreshOwnKey()

        assertState(rig, canAct: true, canWithdraw: true, offersWithdraw: false, reason: nil, notice: nil,
                    alert: nil, fingerprint: ActFingerprint.display(rig.publicKeyX963), ownKeyId: rig.keyId,
                    "broken, then read again")
    }

    // Guard: same for a key that was never read until now: the first successful read gives it both its
    // id and its fingerprint.
    func testABrokenKeyNeverReadThatReadsForTheFirstTimeShowsItsFingerprint() async {
        let rig = await brokenNeverRead()
        XCTAssertNil(rig.store.keyFingerprint)

        rig.keyStore.loadError = nil
        rig.store.refreshOwnKey()

        XCTAssertEqual(rig.store.keyFingerprint, ActFingerprint.display(rig.publicKeyX963))
        XCTAssertEqual(rig.store.ownKeyId, rig.keyId)
        XCTAssertFalse(rig.store.keyBroken)
    }

    // MARK: - Withdrawing a broken key

    // Guard: `withdraw()` from a broken key goes through `deleteKey`: the blob is deleted and both the
    // id and the fingerprint go, with nothing left to show or offer.
    func testWithdrawingABrokenKeyClearsTheFingerprintAndTheIdAndDeletesTheBlob() async {
        let rig = await brokenAfterAGoodRead()
        XCTAssertTrue(rig.keyStore.hasKey)

        rig.store.withdraw()

        XCTAssertEqual(rig.keyStore.deleteCount, 1)
        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.keyFingerprint)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertFalse(rig.store.keyBroken)
        XCTAssertFalse(rig.store.offersWithdraw)
        XCTAssertNil(rig.store.keyBrokenNotice)
    }

    // Guard: same for a broken key that was never read (no id or fingerprint to clear, the blob goes).
    func testWithdrawingABrokenKeyNeverReadDeletesTheBlobAndLeavesNothingToShow() async {
        let rig = await brokenNeverRead()

        rig.store.withdraw()

        XCTAssertEqual(rig.keyStore.deleteCount, 1)
        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.keyFingerprint)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertFalse(rig.store.keyBroken)
    }

    // Guard: after a broken key was withdrawn, a later grant shows the NEW key's fingerprint (the one
    // `confirm` just made), not the broken one's and not nil.
    func testAGrantAfterWithdrawingABrokenKeyShowsTheNewKeysFingerprint() async throws {
        let rig = await brokenAfterAGoodRead()
        let broken = ActFingerprint.display(rig.publicKeyX963)
        rig.store.withdraw()
        XCTAssertNil(rig.store.keyFingerprint)

        rig.keyStore.loadError = nil
        let outcome = try await confirmAnOffer(rig)

        guard case .sent(let keyId) = outcome else { return XCTFail("expected .sent, got \(outcome)") }
        let frame = try XCTUnwrap(rig.transport.sends("device_act_confirm").first)
        let newKey = try XCTUnwrap(actBase64urlDecode(try XCTUnwrap(frame["public_key"] as? String)))
        XCTAssertEqual(rig.store.keyFingerprint, ActFingerprint.display(newKey))
        XCTAssertNotEqual(rig.store.keyFingerprint, broken)
        XCTAssertEqual(rig.store.ownKeyId, keyId)

        rig.feedState(tier: .act, keyId: keyId)

        assertState(rig, canAct: true, canWithdraw: true, offersWithdraw: false, reason: nil, notice: nil,
                    alert: nil, fingerprint: ActFingerprint.display(newKey), ownKeyId: keyId, "granted again")
    }

    // Guard: a grant confirmed while the key is broken (without withdrawing first) replaces the blob and
    // shows the new key's fingerprint at once: `confirm` sets it and clears the broken state.
    func testConfirmingOverABrokenKeyShowsTheNewKeysFingerprintAtOnce() async throws {
        let rig = await brokenAfterAGoodRead()
        XCTAssertNil(rig.store.keyFingerprint)
        rig.keyStore.loadError = nil

        let outcome = try await confirmAnOffer(rig)

        guard case .sent = outcome else { return XCTFail("expected .sent, got \(outcome)") }
        let frame = try XCTUnwrap(rig.transport.sends("device_act_confirm").first)
        let newKey = try XCTUnwrap(actBase64urlDecode(try XCTUnwrap(frame["public_key"] as? String)))
        XCTAssertEqual(rig.store.keyFingerprint, ActFingerprint.display(newKey))
        XCTAssertFalse(rig.store.keyBroken)
    }
}
