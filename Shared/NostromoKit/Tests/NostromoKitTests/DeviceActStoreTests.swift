// NostromoKit — DeviceActStoreTests.swift
//
// Where this device's own Act grant stands, and the grant's confirmation (step 2 of three). The store
// is driven with state and offer frames as the primary sends them, a software key store, a fake
// authenticator and a fake transport that logs what is sent. What these guard:
//   * an offer is held as the pending offer; the same offer twice is one; one that arrives while this
//     device holds Act with its own key is ignored, but one that arrives under a foreign key (or with
//     no key at all) stays actionable; an expired offer cannot be confirmed and asks for nothing;
//   * confirming asks once (that prompt opens NO Act session), makes the key with the build's policy,
//     and sends exactly one confirmation carrying the new public key and a signature over the grant
//     bytes that verifies; a cancelled prompt makes no key and sends nothing; no connection or no Act
//     feature sends nothing and takes the key out again;
//   * the primary's answer decides the key: Act under this key keeps it; Watch, Act under another key
//     or an unknown tier deletes it; a pending raise says nothing about the confirmation just sent;
//   * the alarms: contested and lapsed come from the state frame and clear with the next; Act under a
//     key that is not this device's own (or with no key here) is the key-mismatch alarm and never "Act
//     is on";
//   * a return to Watch, an unauthorized or un-paired answer, and withdrawing delete the key and end
//     the Act session; the primary's time in a frame syncs the action clock;
//   * the copy of the grant's sentences.

import XCTest
import Combine
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class DeviceActStoreTests: XCTestCase {

    private let foreignKeyId = "someoneElsesKey01"

    // MARK: - Offers

    func testAnOfferIsHeldAsThePendingOfferWithItsGrantChallengeAndExpiry() {
        let rig = ActRig()
        let expires = rig.time.date.addingTimeInterval(600)

        rig.store.handle(HostedServerMsg(host: nil, msg: .deviceActOffer(
            DeviceActOfferWire(grantId: "grant-9", challenge: "challenge-9", expiresAt: expires))))

        XCTAssertEqual(rig.store.pendingOffer?.grantId, "grant-9")
        XCTAssertEqual(rig.store.pendingOffer?.challenge, "challenge-9")
        XCTAssertEqual(rig.store.pendingOffer?.expiresAt, expires)
        XCTAssertNotNil(rig.store.actionableOffer)
    }

    func testTheSameOfferTwiceIsOnePendingOfferAndDisturbsNothing() {
        let rig = ActRig()
        var changes = 0
        let watch = rig.store.objectWillChange.sink { _ in changes += 1 }

        rig.feedOffer(grantId: "grant-1", challenge: "challenge-1")
        let after = changes
        rig.feedOffer(grantId: "grant-1", challenge: "challenge-1")

        XCTAssertEqual(rig.store.pendingOffer?.grantId, "grant-1")
        XCTAssertEqual(changes, after, "an offer the primary repeats on reconnect changes nothing")
        withExtendedLifetime(watch) {}
    }

    func testANewOfferReplacesTheOldOne() {
        let rig = ActRig()
        rig.feedOffer(grantId: "grant-1", challenge: "challenge-1")

        rig.feedOffer(grantId: "grant-2", challenge: "challenge-2")

        XCTAssertEqual(rig.store.pendingOffer?.grantId, "grant-2")
        XCTAssertEqual(rig.store.pendingOffer?.challenge, "challenge-2")
    }

    func testAnOfferThatArrivesWhileThisDeviceHoldsActWithItsOwnKeyIsIgnored() {
        let rig = ActRig()
        rig.putAtAct()
        XCTAssertTrue(rig.store.canAct)

        rig.feedOffer()

        XCTAssertNil(rig.store.pendingOffer)
        XCTAssertNil(rig.store.actionableOffer)
        XCTAssertTrue(rig.store.canAct, "the offer did not disturb Act")
    }

    func testAnOfferThatArrivesUnderAForeignKeyStaysActionable() {
        let rig = ActRig()
        rig.feedState(tier: .act, keyId: foreignKeyId, hostsAccepted: ["studio"])
        XCTAssertEqual(rig.store.alert, .keyMismatch)

        rig.feedOffer()

        XCTAssertNotNil(rig.store.pendingOffer)
        XCTAssertNotNil(rig.store.actionableOffer, "confirming it would void the other key's grant")
    }

    func testAnOfferThatArrivesWithNoKeyHereStaysActionableEvenUnderTierAct() {
        let rig = ActRig(hasKey: false)
        rig.feedState(tier: .act, keyId: foreignKeyId, hostsAccepted: ["studio"])

        rig.feedOffer()

        XCTAssertNotNil(rig.store.pendingOffer)
        XCTAssertNotNil(rig.store.actionableOffer)
    }

    func testAnExpiredOfferIsNotActionableAndCannotBeConfirmed() async throws {
        let rig = ActRig(hasKey: false)
        rig.feedOffer(expiresIn: -1)
        let offer = try XCTUnwrap(rig.store.pendingOffer, "it is held, so a screen can say it ran out")

        XCTAssertNil(rig.store.actionableOffer)
        let outcome = await rig.store.confirm(offer: offer)

        XCTAssertEqual(outcome, .expired)
        XCTAssertEqual(rig.authenticator.callCount, 0, "an expired offer asks for nothing")
        XCTAssertTrue(rig.transport.sent.isEmpty)
        XCTAssertFalse(rig.keyStore.hasKey)
    }

    func testAnOfferStopsBeingActionableWhenItsExpiryPasses() throws {
        let rig = ActRig()
        rig.feedOffer(expiresIn: 600)
        XCTAssertNotNil(rig.store.actionableOffer)

        rig.time.date = rig.time.date.addingTimeInterval(601)

        XCTAssertNil(rig.store.actionableOffer)
        XCTAssertNotNil(rig.store.pendingOffer)
    }

    func testAnOfferFromASatelliteIsNotTheGrantOffer() {
        let rig = ActRig()

        rig.store.handle(HostedServerMsg(host: "studio", msg: .deviceActOffer(
            DeviceActOfferWire(grantId: "g", challenge: "c", expiresAt: nil))))

        XCTAssertNil(rig.store.pendingOffer, "the grant is the primary's own")
    }

    // MARK: - Confirming

    func testConfirmingAsksOnceMakesTheKeyAndSendsOneConfirmationSignedOverTheGrantBytes() async throws {
        let rig = ActRig(hasKey: false)
        rig.feedOffer(grantId: "grant-77", challenge: "challenge-77")
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        let outcome = await rig.store.confirm(offer: offer)

        XCTAssertEqual(rig.authenticator.callCount, 1, "one prompt")
        XCTAssertEqual(rig.authenticator.reasons, [ActCopy.grantReason])
        XCTAssertEqual(rig.keyStore.createdPolicy, ActKeyPolicy.current)
        XCTAssertEqual(rig.keyStore.createCount, 1)
        XCTAssertEqual(rig.transport.sentTypes, ["device_act_confirm"], "exactly one confirmation, nothing else")

        let frame = try XCTUnwrap(rig.transport.sends("device_act_confirm").first)
        XCTAssertEqual(frame["grant_id"] as? String, "grant-77")
        let publicKey = try XCTUnwrap(actBase64urlDecode(try XCTUnwrap(frame["public_key"] as? String)))
        XCTAssertEqual(publicKey.count, 65, "the X9.63 point")
        XCTAssertEqual(publicKey.first, 0x04)
        let keyId = ActFingerprint.keyId(publicKey)
        XCTAssertEqual(outcome, .sent(keyId: keyId))
        XCTAssertEqual(rig.store.ownKeyId, keyId)

        let bytes = try ActProof.grantBytes(deviceId: rig.credential.deviceId, grantId: "grant-77",
                                            challenge: "challenge-77", keyId: keyId)
        let signature = try XCTUnwrap(frame["signature"] as? String)
        XCTAssertTrue(actVerifies(signature: signature, over: bytes, publicKeyX963: publicKey),
                      "the signature over the grant bytes verifies under the key being confirmed")
    }

    func testTheGrantsPromptDoesNotOpenAnActSession() async throws {
        let rig = ActRig(hasKey: false)
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        _ = await rig.store.confirm(offer: offer)

        XCTAssertFalse(rig.session.isUnlocked)
        XCTAssertEqual(rig.session.state, .locked)
    }

    func testTheContextOfTheGrantsPromptIsInvalidatedOnceTheConfirmationIsOut() async throws {
        let rig = ActRig(hasKey: false)
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        _ = await rig.store.confirm(offer: offer)

        XCTAssertEqual(rig.authenticator.contexts.count, 1)
        XCTAssertEqual(rig.authenticator.contexts[0].invalidateCount, 1)
    }

    func testACancelledGrantPromptMakesNoKeyAndSendsNothing() async throws {
        let rig = ActRig(hasKey: false)
        rig.authenticator.mode = .fail
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        let outcome = await rig.store.confirm(offer: offer)

        XCTAssertEqual(outcome, .cancelled)
        XCTAssertEqual(rig.keyStore.createCount, 0)
        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertTrue(rig.transport.sent.isEmpty)
    }

    func testConfirmingWithNoConnectionSendsNothingAndTakesTheKeyOutAgain() async throws {
        let rig = ActRig(hasKey: false, connected: false)
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        let outcome = await rig.store.confirm(offer: offer)

        XCTAssertEqual(outcome, .failed)
        XCTAssertTrue(rig.transport.sent.isEmpty)
        XCTAssertFalse(rig.keyStore.hasKey, "a key the primary never heard of is no use to anyone")
        XCTAssertNil(rig.store.ownKeyId)
    }

    func testConfirmingWhenThePrimaryDoesNotServeActSendsNothingAndTakesTheKeyOutAgain() async throws {
        let rig = ActRig(hasKey: false, features: [])
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        let outcome = await rig.store.confirm(offer: offer)

        XCTAssertEqual(outcome, .failed)
        XCTAssertTrue(rig.transport.sent.isEmpty)
        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.ownKeyId)
    }

    func testConfirmingWhenTheKeyCannotBeMadeFailsAndSendsNothing() async throws {
        let rig = ActRig(hasKey: false)
        rig.keyStore.failNextCreate = true
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        let outcome = await rig.store.confirm(offer: offer)

        XCTAssertEqual(outcome, .failed)
        XCTAssertTrue(rig.transport.sent.isEmpty)
        XCTAssertNil(rig.store.ownKeyId)
    }

    // MARK: - The primary's answer decides the key

    private func confirmed(_ rig: ActRig) async throws -> String {
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)
        _ = await rig.store.confirm(offer: offer)
        return try XCTUnwrap(rig.store.ownKeyId)
    }

    func testActUnderTheKeyJustConfirmedKeepsTheKeyClearsTheOfferAndAllowsActing() async throws {
        let rig = ActRig(hasKey: false)
        let keyId = try await confirmed(rig)
        XCTAssertNotNil(rig.store.pendingOffer)

        rig.feedState(tier: .act, keyId: keyId, hostsAccepted: ["studio"])

        XCTAssertTrue(rig.keyStore.hasKey)
        XCTAssertEqual(rig.store.ownKeyId, keyId)
        XCTAssertNil(rig.store.pendingOffer)
        XCTAssertNil(rig.store.actionableOffer)
        XCTAssertEqual(rig.store.tier, .act)
        XCTAssertTrue(rig.store.keyMatches)
        XCTAssertTrue(rig.store.canAct)
        XCTAssertNil(rig.store.alert)
        XCTAssertEqual(rig.store.hostsAccepted, ["studio"])
    }

    func testAnyOtherAnswerToAConfirmationDeletesTheKey() async throws {
        let answers: [(name: String, tier: ActTier, keyId: String?)] = [
            ("watch", .watch, nil),
            ("act under another key", .act, foreignKeyId),
            ("an unknown tier", .unknown, nil),
        ]
        for answer in answers {
            let rig = ActRig(hasKey: false)
            _ = try await confirmed(rig)
            XCTAssertTrue(rig.keyStore.hasKey, answer.name)

            rig.feedState(tier: answer.tier, keyId: answer.keyId)

            XCTAssertFalse(rig.keyStore.hasKey, "\(answer.name) deletes the key")
            XCTAssertNil(rig.store.ownKeyId, answer.name)
            XCTAssertFalse(rig.store.canAct, answer.name)
        }
    }

    func testAPendingRaiseRightAfterAConfirmationDoesNotDeleteTheKey() async throws {
        let rig = ActRig(hasKey: false)
        let keyId = try await confirmed(rig)

        rig.feedState(tier: .pending)

        XCTAssertTrue(rig.keyStore.hasKey, "a raise that is still open says nothing of the confirmation just sent")
        XCTAssertEqual(rig.store.ownKeyId, keyId)
        XCTAssertEqual(rig.store.tier, .pending)

        rig.feedState(tier: .act, keyId: keyId, hostsAccepted: ["studio"])
        XCTAssertTrue(rig.keyStore.hasKey)
        XCTAssertTrue(rig.store.canAct, "and the answer that follows is still judged against the key sent")
    }

    func testActUnderAnotherKeyAfterAPendingRaiseStillDeletesTheKeyJustConfirmed() async throws {
        let rig = ActRig(hasKey: false)
        _ = try await confirmed(rig)

        rig.feedState(tier: .pending)
        rig.feedState(tier: .act, keyId: foreignKeyId)

        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.ownKeyId)
    }

    // MARK: - Alerts

    func testContestedAndLapsedComeFromTheStateFrameAndClearWithTheNextOneThatHasNone() {
        let rig = ActRig()
        XCTAssertNil(rig.store.alert)

        rig.feedState(tier: .watch, alert: .contested)
        XCTAssertEqual(rig.store.alert, .contested)
        rig.feedState(tier: .watch)
        XCTAssertNil(rig.store.alert)

        rig.feedState(tier: .watch, alert: .lapsed)
        XCTAssertEqual(rig.store.alert, .lapsed)
        rig.feedState(tier: .watch)
        XCTAssertNil(rig.store.alert)
    }

    func testAnAlertThisClientDoesNotKnowIsNoAlert() {
        let rig = ActRig()

        rig.feedState(tier: .watch, alert: .unknown)

        XCTAssertNil(rig.store.alert)
    }

    // MARK: - Key mismatch

    func testActUnderAnotherDevicesKeyIsTheKeyMismatchAlarmAndNeverActIsOn() {
        let rig = ActRig()
        XCTAssertTrue(rig.keyStore.hasKey)

        rig.feedState(tier: .act, keyId: foreignKeyId, hostsAccepted: ["studio"])

        XCTAssertEqual(rig.store.tier, .act)
        XCTAssertEqual(rig.store.alert, .keyMismatch)
        XCTAssertFalse(rig.store.keyMatches)
        XCTAssertFalse(rig.store.canAct)
        XCTAssertEqual(ActCopy.confirmedByAnotherDevice(device: rig.store.deviceName),
                       "Act on this Ada's iPhone was confirmed by another device. Revoke it on your Mac.")
    }

    func testActHeldWithNoKeyOnThisDeviceIsTheKeyMismatchAlarm() {
        let rig = ActRig(hasKey: false)
        XCTAssertNil(rig.store.ownKeyId)

        rig.feedState(tier: .act, keyId: "bL6rldU6G9e770ES", hostsAccepted: ["studio"])

        XCTAssertEqual(rig.store.alert, .keyMismatch)
        XCTAssertFalse(rig.store.canAct)
    }

    func testActUnderThisDevicesOwnKeyIsNoAlarmAndActIsOn() {
        let rig = ActRig()

        rig.putAtAct()

        XCTAssertNil(rig.store.alert)
        XCTAssertTrue(rig.store.keyMatches)
        XCTAssertTrue(rig.store.canAct)
    }

    func testTheKeyMismatchAlarmClearsWhenTheKeysMatchAgain() {
        let rig = ActRig()
        rig.feedState(tier: .act, keyId: foreignKeyId)
        XCTAssertEqual(rig.store.alert, .keyMismatch)

        rig.putAtAct()

        XCTAssertNil(rig.store.alert)
        XCTAssertTrue(rig.store.canAct)
    }

    // MARK: - Withdrawal, revocation, un-pairing

    func testAReturnToWatchDeletesTheKeyAndEndsTheActSession() async {
        let rig = ActRig()
        rig.putAtAct()
        await rig.unlock()
        XCTAssertTrue(rig.session.isUnlocked)

        rig.feedState(tier: .watch)

        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertFalse(rig.session.isUnlocked)
        XCTAssertEqual(rig.session.lastEndReason, .tierWithdrawn)
        XCTAssertFalse(rig.store.canAct)
    }

    func testAnUnknownTierEndsTheActSession() async {
        let rig = ActRig()
        rig.putAtAct()
        await rig.unlock()

        rig.feedState(tier: .unknown)

        XCTAssertFalse(rig.session.isUnlocked)
        XCTAssertFalse(rig.store.canAct, "an unknown tier is never Act")
    }

    func testAnUnauthorizedAnswerDeletesTheKeyAndEndsTheActSession() async {
        let rig = ActRig()
        rig.putAtAct()
        await rig.unlock()

        rig.store.handle(HostedServerMsg(host: nil, msg: .unauthorized(reason: "revoked")))

        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertFalse(rig.session.isUnlocked)
        XCTAssertEqual(rig.session.lastEndReason, .unpaired)
        XCTAssertEqual(rig.store.tier, .watch)
        XCTAssertFalse(rig.store.canAct)
    }

    func testAnUnpairedFrameDeletesTheKeyAndEndsTheActSession() async {
        let rig = ActRig()
        rig.putAtAct()
        rig.feedOffer(grantId: "g")
        await rig.unlock()

        rig.store.handle(HostedServerMsg(host: nil, msg: .deviceUnpaired))

        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertFalse(rig.session.isUnlocked)
        XCTAssertEqual(rig.session.lastEndReason, .unpaired)
        XCTAssertEqual(rig.store.tier, .watch)
        XCTAssertTrue(rig.store.hostsAccepted.isEmpty)
        XCTAssertNil(rig.store.pendingOffer)
        XCTAssertNil(rig.store.alert)
    }

    func testWithdrawingDeletesTheKeyAndEndsTheActSession() async {
        let rig = ActRig()
        rig.putAtAct()
        rig.feedOffer(grantId: "g")
        await rig.unlock()

        rig.store.withdraw()

        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertFalse(rig.session.isUnlocked)
        XCTAssertEqual(rig.session.lastEndReason, .tierWithdrawn)
        XCTAssertNil(rig.store.pendingOffer)
    }

    // MARK: - Frames through the transport

    func testFramesFromTheTransportReachTheStore() async {
        let rig = ActRig()

        rig.transport.frames.send(HostedServerMsg(host: nil, msg: .deviceActState(
            DeviceActStateWire(tier: .act, keyId: rig.keyId, hostsAccepted: ["studio"],
                               serverTimeMs: ActRig.serverTimeMs, alert: nil))))
        await actPump()

        XCTAssertEqual(rig.store.tier, .act)
        XCTAssertTrue(rig.store.canAct)

        rig.transport.frames.send(HostedServerMsg(host: nil, msg: .deviceUnpaired))
        await actPump()

        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertEqual(rig.store.tier, .watch)
    }

    func testAStateFrameFromASatelliteIsNotThisDevicesGrant() {
        let rig = ActRig()

        rig.store.handle(HostedServerMsg(host: "studio", msg: .deviceActState(
            DeviceActStateWire(tier: .act, keyId: rig.keyId, hostsAccepted: ["studio"],
                               serverTimeMs: ActRig.serverTimeMs, alert: nil))))

        XCTAssertEqual(rig.store.tier, .watch)
    }

    // MARK: - The clock

    func testTheServerTimeInAStateFrameSyncsTheActionClock() {
        let rig = ActRig()
        XCTAssertEqual(rig.clock.createdAtMs(), rig.time.wallMs, "before any frame: the device's own clock")

        rig.feedState(tier: .watch, serverTimeMs: 1_795_000_000_000)

        XCTAssertEqual(rig.clock.createdAtMs(), 1_795_000_000_000)
        rig.time.advance(seconds: 3)
        XCTAssertEqual(rig.clock.createdAtMs(), 1_795_000_003_000)
        rig.time.wallMs = 5
        XCTAssertEqual(rig.clock.createdAtMs(), 1_795_000_003_000, "a wall clock jump changes nothing")
    }

    func testTheServerTimeInAResultFrameSyncsTheActionClock() {
        let rig = ActRig()

        rig.store.handle(actResultFrame("6f1b0f6e-6f0c-4a39-8d55-0c4b1f0a9a11", .delivered,
                                        serverTimeMs: 1_795_000_100_000))

        XCTAssertEqual(rig.clock.createdAtMs(), 1_795_000_100_000)
    }

    // MARK: - Copy

    func testTheGrantsSentencesAreExactlyThePRDs() {
        XCTAssertEqual(ActCopy.confirmedByAnotherDevice(device: "Ada's iPhone"),
                       "Act on this Ada's iPhone was confirmed by another device. Revoke it on your Mac.")
        XCTAssertEqual(ActCopy.sendingUnlocked, "Sending unlocked")
        XCTAssertEqual(ActCopy.lock, "Lock")
        XCTAssertEqual(ActCopy.anotherDeviceConfirmed, "Another device confirmed this grant")
    }

    func testTheDeviceNameComesFromTheCredential() {
        XCTAssertEqual(ActRig(deviceName: "Ada's iPad").store.deviceName, "Ada's iPad")
    }

    // MARK: - Key mismatch locks the session

    func testActUnderAnotherKeyLocksAnOpenSessionAndInvalidatesItsContext() async {
        let rig = ActRig()
        rig.putAtAct()
        await rig.unlock()
        let context = rig.authenticator.contexts[0]
        XCTAssertTrue(rig.session.isUnlocked)

        rig.feedState(tier: .act, keyId: foreignKeyId, hostsAccepted: ["studio"])

        XCTAssertFalse(rig.session.isUnlocked, "nothing may sign under a key that is not this device's own")
        XCTAssertEqual(rig.session.lastEndReason, .keyMismatch)
        XCTAssertEqual(context.invalidateCount, 1)
        XCTAssertEqual(rig.store.alert, .keyMismatch)
    }

    func testActUnderThisDevicesOwnKeyLeavesAnOpenSessionAlone() async {
        let rig = ActRig()
        rig.putAtAct()
        await rig.unlock()

        rig.putAtAct()

        XCTAssertTrue(rig.session.isUnlocked)
        XCTAssertNil(rig.session.lastEndReason)
    }

    // MARK: - Withdrawing

    func testWithdrawingOnADeviceThatHoldsActDeletesTheKeyWithoutRaisingAKeyMismatch() {
        let rig = ActRig()
        rig.putAtAct()
        XCTAssertTrue(rig.store.canAct)

        rig.store.withdraw()

        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertEqual(rig.store.registeredKeyId, rig.keyId, "the primary still names the key that was just deleted")
        XCTAssertNil(rig.store.alert, "that is this device's own withdrawal, not another device's key")
        XCTAssertFalse(rig.store.canAct)
    }

    func testAfterAWithdrawalAStateNamingADifferentKeyIsTheKeyMismatchAlarm() {
        let rig = ActRig()
        rig.putAtAct()
        rig.store.withdraw()

        rig.putAtAct()   // the primary still names the deleted key
        XCTAssertNil(rig.store.alert)

        rig.feedState(tier: .act, keyId: foreignKeyId, hostsAccepted: ["studio"])

        XCTAssertEqual(rig.store.alert, .keyMismatch)
        XCTAssertFalse(rig.store.canAct)
    }

    // MARK: - Confirming waits for the sheet to be gone

    private final class OutcomeBox {
        var value: DeviceActStore.ConfirmOutcome?
    }

    private func startConfirming(_ rig: ActRig, _ offer: DeviceActStore.PendingOffer) -> OutcomeBox {
        let box = OutcomeBox()
        _ = Task { @MainActor in box.value = await rig.store.confirm(offer: offer) }
        return box
    }

    func testConfirmingWhileTheAppIsInactiveCreatesNoKeyAndSendsNothingUntilItIsActive() async throws {
        let rig = ActRig(hasKey: false)
        rig.session.scenePhaseChanged(to: .inactive)   // the sheet of the prompt leaves the app inactive
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        let box = startConfirming(rig, offer)
        await actEventually("the prompt passed") { rig.authenticator.callCount == 1 }
        await actSettle()

        XCTAssertNil(box.value, "still waiting for the app to be active")
        XCTAssertEqual(rig.keyStore.createCount, 0, "no key yet")
        XCTAssertTrue(rig.transport.sent.isEmpty, "nothing sent yet")

        rig.session.scenePhaseChanged(to: .active)

        await actEventually("the confirmation goes") { box.value != nil }
        let keyId = try XCTUnwrap(rig.store.ownKeyId)
        XCTAssertEqual(box.value, .sent(keyId: keyId))
        XCTAssertEqual(rig.keyStore.createCount, 1)
        XCTAssertEqual(rig.transport.sentTypes, ["device_act_confirm"], "exactly one confirmation")
        XCTAssertEqual(rig.authenticator.callCount, 1)
    }

    func testConfirmingFailsWithNoKeyWhenTheAppGoesToTheBackgroundMeanwhile() async throws {
        let rig = ActRig(hasKey: false)
        rig.session.scenePhaseChanged(to: .inactive)
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        let box = startConfirming(rig, offer)
        await actEventually("the prompt passed") { rig.authenticator.callCount == 1 }
        await actSettle()
        XCTAssertNil(box.value)

        rig.session.scenePhaseChanged(to: .background)

        await actEventually("the confirmation ends") { box.value != nil }
        XCTAssertEqual(box.value, .failed)
        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertEqual(rig.keyStore.createCount, 0)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertTrue(rig.transport.sent.isEmpty)
        XCTAssertEqual(rig.authenticator.contexts.first?.invalidateCount, 1, "the sheet's context is released")
    }

    func testTwoOverlappingConfirmationsPromptOnceAndTheSecondFailsAtOnce() async throws {
        let rig = ActRig(hasKey: false)
        rig.authenticator.mode = .suspend
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        let first = startConfirming(rig, offer)
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }

        let second = await rig.store.confirm(offer: offer)

        XCTAssertEqual(second, .failed, "the second returns at once")
        XCTAssertEqual(rig.authenticator.callCount, 1, "one prompt only")
        XCTAssertNil(first.value)

        rig.authenticator.resumePending(with: SpyContext())

        await actEventually("the first confirmation finishes") { first.value != nil }
        let keyId = try XCTUnwrap(rig.store.ownKeyId)
        XCTAssertEqual(first.value, .sent(keyId: keyId))
        XCTAssertEqual(rig.transport.sends("device_act_confirm").count, 1)
        XCTAssertEqual(rig.keyStore.createCount, 1)
    }

    func testAConfirmationCanBeStartedAgainOnceTheLastOneHasEnded() async throws {
        let rig = ActRig(hasKey: false)
        rig.authenticator.mode = .fail
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.actionableOffer)
        let cancelled = await rig.store.confirm(offer: offer)
        XCTAssertEqual(cancelled, .cancelled)

        rig.authenticator.mode = .succeed
        let again = await rig.store.confirm(offer: offer)

        guard case .sent = again else { return XCTFail("the second try must go: \(again)") }
        XCTAssertEqual(rig.authenticator.callCount, 2)
    }

    func testAnOfferThatExpiresDuringThePromptIsExpiredAndNothingIsCreatedOrSent() async throws {
        let rig = ActRig(hasKey: false)
        rig.authenticator.mode = .suspend
        rig.feedOffer(expiresIn: 600)
        let offer = try XCTUnwrap(rig.store.actionableOffer)

        let box = startConfirming(rig, offer)
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }
        rig.time.date = rig.time.date.addingTimeInterval(601)
        let context = SpyContext()
        rig.authenticator.resumePending(with: context)

        await actEventually("the confirmation ends") { box.value != nil }
        XCTAssertEqual(box.value, .expired)
        XCTAssertEqual(rig.keyStore.createCount, 0)
        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertNil(rig.store.ownKeyId)
        XCTAssertTrue(rig.transport.sent.isEmpty)
        XCTAssertEqual(context.invalidateCount, 1, "the sheet's context is released")
    }

    func testAFailedKeyCreationLeavesNoOwnKeyId() async throws {
        let rig = ActRig(hasKey: true)
        XCTAssertNotNil(rig.store.ownKeyId, "the device held a key before")
        rig.keyStore.failNextCreate = true
        rig.feedOffer()
        let offer = try XCTUnwrap(rig.store.pendingOffer)

        let outcome = await rig.store.confirm(offer: offer)

        XCTAssertEqual(outcome, .failed)
        XCTAssertNil(rig.store.ownKeyId, "no key id for a key that does not exist")
        XCTAssertFalse(rig.keyStore.hasKey)
        XCTAssertTrue(rig.transport.sent.isEmpty)
    }
}
