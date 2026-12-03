// NostromoKit — DeviceActStoreFingerprintTests.swift
//
// What the grant sheet and the Act settings read from the store about this device's OWN key:
//   * `keyFingerprint`: the display fingerprint (16 hex digits in four groups) of the device's own
//     key, nil when it holds none. It is set when the key is read (launch, `refreshOwnKey()`), by a
//     successful `confirm` (the NEW key, never the old one), and is nil after a withdrawal, an
//     un-pairing and a return to Watch. A key that is merely unreadable (the phone is locked) keeps
//     the last value: it is not "no key";
//   * `canWithdraw`: Withdraw is offered while Act is held and the key can be read, or on a key
//     mismatch; never while the key cannot be read (`withdraw()` does nothing then), never at Watch.

import XCTest
import Combine
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class DeviceActStoreFingerprintTests: XCTestCase {

    private let foreignKeyId = "someoneElsesKey01"

    private func shape(_ fingerprint: String?, file: StaticString = #filePath, line: UInt = #line) {
        guard let fingerprint else { return XCTFail("no fingerprint", file: file, line: line) }
        XCTAssertNotNil(fingerprint.range(of: "^[0-9A-F]{4}( [0-9A-F]{4}){3}$", options: .regularExpression),
                        "16 upper-case hex digits in four groups: \(fingerprint)", file: file, line: line)
    }

    // MARK: - keyFingerprint

    func testADeviceHoldingAKeyShowsTheFingerprintOfThatKeyFromLaunch() {
        let rig = ActRig()

        XCTAssertEqual(rig.store.keyFingerprint, ActFingerprint.display(rig.publicKeyX963))
        shape(rig.store.keyFingerprint)
    }

    func testADeviceWithNoKeyHasNoFingerprint() {
        let rig = ActRig(hasKey: false)

        XCTAssertNil(rig.store.keyFingerprint)
    }

    func testTheFingerprintIsReadAgainByRefreshOwnKey() throws {
        let rig = ActRig(hasKey: false)
        XCTAssertNil(rig.store.keyFingerprint)

        // A key appears in the key store (made elsewhere), then the store looks again.
        let created = try rig.keyStore.create(policy: .current, context: LAContext())
        let made = ActFingerprint.display(created.publicKeyX963)
        rig.store.refreshOwnKey()

        XCTAssertEqual(rig.store.keyFingerprint, made)
    }

    func testAnUnreadableKeyAtLaunchHasNoFingerprintYetAndShowsItOnceItReads() async {
        let rig = ActRig(keyReadable: false)
        XCTAssertNil(rig.store.keyFingerprint, "nothing was ever read")

        rig.keyStore.failLoad = false
        rig.store.refreshOwnKey()

        XCTAssertEqual(rig.store.keyFingerprint, ActFingerprint.display(rig.publicKeyX963))
    }

    func testAKeyThatBecomesUnreadableKeepsTheLastFingerprint() {
        let rig = ActRig()
        let shown = rig.store.keyFingerprint
        XCTAssertNotNil(shown)

        rig.keyStore.failLoad = true      // the phone locked: the key is there but cannot be read
        rig.store.refreshOwnKey()

        XCTAssertTrue(rig.store.keyUnreadable)
        XCTAssertEqual(rig.store.keyFingerprint, shown, "unreadable is not 'no key'")
    }

    func testConfirmingSetsTheFingerprintOfTheNewKeyNotTheOldOne() async throws {
        let rig = ActRig()                       // this device already holds a key
        let old = try XCTUnwrap(rig.store.keyFingerprint)
        rig.feedOffer(grantId: "grant-77", challenge: "challenge-77")
        let offer = try XCTUnwrap(rig.store.pendingOffer)

        let outcome = await rig.store.confirm(offer: offer)

        guard case .sent = outcome else { return XCTFail("expected the confirmation to be sent, got \(outcome)") }
        let frame = try XCTUnwrap(rig.transport.sends("device_act_confirm").first)
        let newKey = try XCTUnwrap(actBase64urlDecode(try XCTUnwrap(frame["public_key"] as? String)))
        XCTAssertEqual(rig.store.keyFingerprint, ActFingerprint.display(newKey), "the key that was just made")
        XCTAssertNotEqual(rig.store.keyFingerprint, old, "not the key it replaced")
    }

    func testConfirmingOnADeviceWithNoKeyShowsTheNewKeysFingerprint() async throws {
        let rig = ActRig(hasKey: false)
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.pendingOffer)

        _ = await rig.store.confirm(offer: offer)

        let frame = try XCTUnwrap(rig.transport.sends("device_act_confirm").first)
        let newKey = try XCTUnwrap(actBase64urlDecode(try XCTUnwrap(frame["public_key"] as? String)))
        XCTAssertEqual(rig.store.keyFingerprint, ActFingerprint.display(newKey))
    }

    func testACancelledConfirmationLeavesTheExistingKeysFingerprint() async throws {
        let rig = ActRig()
        let before = rig.store.keyFingerprint
        rig.authenticator.mode = .fail
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.pendingOffer)

        let outcome = await rig.store.confirm(offer: offer)

        XCTAssertEqual(outcome, .cancelled)
        XCTAssertEqual(rig.store.keyFingerprint, before)
    }

    func testAConfirmationThatCouldNotGoDeletesTheKeyAndTheFingerprintWithIt() async throws {
        let rig = ActRig(hasKey: false, connected: false)
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.pendingOffer)

        let outcome = await rig.store.confirm(offer: offer)

        XCTAssertEqual(outcome, .failed)
        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.keyFingerprint, "the device holds no key, so there is nothing to show")
    }

    func testWithdrawingClearsTheFingerprint() {
        let rig = ActRig()
        rig.putAtAct()
        XCTAssertNotNil(rig.store.keyFingerprint)

        rig.store.withdraw()

        XCTAssertNil(rig.store.keyFingerprint)
    }

    func testWithdrawingWhileTheKeyIsUnreadableChangesNothing() {
        let rig = ActRig()
        rig.putAtAct()
        let shown = rig.store.keyFingerprint
        rig.keyStore.failLoad = true
        rig.store.refreshOwnKey()

        rig.store.withdraw()

        XCTAssertEqual(rig.store.keyFingerprint, shown)
        XCTAssertTrue(rig.keyStore.hasKey)
    }

    func testUnpairingClearsTheFingerprint() {
        let rig = ActRig()
        rig.putAtAct()
        XCTAssertNotNil(rig.store.keyFingerprint)

        rig.store.unpaired()

        XCTAssertNil(rig.store.keyFingerprint)
    }

    func testTheWatchTierDeletingTheKeyClearsTheFingerprint() {
        let rig = ActRig()
        rig.putAtAct()
        XCTAssertNotNil(rig.store.keyFingerprint)

        rig.feedState(tier: .watch)

        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.keyFingerprint)
    }

    // MARK: - canWithdraw

    func testWithdrawIsOfferedWhileActIsHeldAndTheKeyReads() {
        let rig = ActRig()
        rig.putAtAct()

        XCTAssertTrue(rig.store.canAct)
        XCTAssertFalse(rig.store.offersWithdraw, "no mismatch")
        XCTAssertTrue(rig.store.canWithdraw)
    }

    func testWithdrawIsNotOfferedWhileTheKeyCannotBeRead() {
        let rig = ActRig(keyReadable: false)
        rig.putAtAct()

        XCTAssertEqual(rig.store.tier, .act)
        XCTAssertTrue(rig.store.keyUnreadable)
        XCTAssertFalse(rig.store.canWithdraw, "withdraw() does nothing while the key is unreadable")
    }

    func testWithdrawIsOfferedAgainOnceTheKeyReadsAgain() {
        let rig = ActRig(keyReadable: false)
        rig.putAtAct()
        XCTAssertFalse(rig.store.canWithdraw)

        rig.keyStore.failLoad = false
        rig.store.refreshOwnKey()

        XCTAssertTrue(rig.store.canWithdraw)
    }

    func testWithdrawIsOfferedOnAKeyMismatch() {
        let rig = ActRig()
        rig.feedState(tier: .act, keyId: foreignKeyId, hostsAccepted: ["studio"])

        XCTAssertEqual(rig.store.alert, .keyMismatch)
        XCTAssertTrue(rig.store.offersWithdraw)
        XCTAssertTrue(rig.store.canWithdraw)
    }

    func testWithdrawIsNotOfferedAtWatchOrWithARaisePending() {
        let rig = ActRig()
        rig.feedState(tier: .watch)
        XCTAssertFalse(rig.store.canWithdraw, "Watch")

        rig.feedState(tier: .pending)
        XCTAssertFalse(rig.store.canWithdraw, "a raise that is still open")
    }
}
