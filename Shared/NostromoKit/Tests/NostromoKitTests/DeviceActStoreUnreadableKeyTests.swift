// NostromoKit — DeviceActStoreUnreadableKeyTests.swift
//
// A key the phone cannot read right now (locked: the Keychain item is `WhenPasscodeSetThisDeviceOnly`,
// and a push can start the process while the phone is locked) is not "no key". It must never show as
// "Another device confirmed this grant", never offer Withdraw, never delete anything, and only turn
// acting off with a neutral reason until the key reads again (app active, or protected data
// available). A real mismatch, with a readable key that differs, still raises the alarm.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class DeviceActStoreUnreadableKeyTests: XCTestCase {

    func testAnUnreadableKeyAtLaunchIsNotAMismatchWhenActIsHeldUnderTheRealKey() {
        let rig = ActRig(keyReadable: false)

        rig.putAtAct()

        XCTAssertTrue(rig.store.keyUnreadable)
        XCTAssertNil(rig.store.alert, "the phone's own key id must not look like another device's")
        XCTAssertFalse(rig.store.offersWithdraw)
        XCTAssertFalse(rig.store.canAct)
        XCTAssertEqual(rig.store.actDisabledReason, ActCopy.unlockToSend(device: "Ada's iPhone"))
    }

    func testAnUnreadableKeyIsNeverDeletedAndWithdrawDoesNothing() {
        let rig = ActRig(keyReadable: false)
        rig.putAtAct()

        rig.store.withdraw()

        XCTAssertEqual(rig.keyStore.deleteCount, 0)
        XCTAssertTrue(rig.keyStore.hasKey)
    }

    func testActingStaysOffWhileUnreadableAndTheSessionStaysLocked() async {
        let rig = ActRig(keyReadable: false)
        rig.putAtAct()
        var ran = false

        rig.session.perform { _ in ran = true }
        await actSettle()

        XCTAssertFalse(ran)
        XCTAssertFalse(rig.session.isUnlocked)
    }

    func testTheKeyIsReadAgainWhenTheAppBecomesActiveAndTheAlertGoesAway() async {
        let rig = ActRig(active: false, keyReadable: false)
        rig.putAtAct()
        XCTAssertTrue(rig.store.keyUnreadable)

        rig.keyStore.failLoad = false
        rig.session.scenePhaseChanged(to: .active)
        await actPump()

        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertEqual(rig.store.ownKeyId, rig.keyId)
        XCTAssertNil(rig.store.alert)
        XCTAssertTrue(rig.store.canAct)
        XCTAssertNil(rig.store.actDisabledReason)
    }

    func testTheKeyIsReadAgainWhenProtectedDataBecomesAvailable() async {
        let rig = ActRig(keyReadable: false)
        rig.putAtAct()

        rig.keyStore.failLoad = false
        rig.protectedData.send(())
        await actPump()

        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertTrue(rig.store.canAct)
        XCTAssertNil(rig.store.alert)
    }

    func testARealMismatchStillRaisesTheAlarmWhenTheKeyIsReadable() {
        let rig = ActRig()

        rig.feedState(tier: .act, keyId: "someoneElsesKey01")

        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertEqual(rig.store.alert, .keyMismatch)
        XCTAssertTrue(rig.store.offersWithdraw)
        XCTAssertFalse(rig.store.canAct)
    }

    func testAMismatchBecomesAnAlarmOnlyOnceTheKeyIsReadableAndStillDiffers() async {
        let rig = ActRig(keyReadable: false)
        rig.feedState(tier: .act, keyId: "someoneElsesKey01")
        XCTAssertNil(rig.store.alert)

        rig.keyStore.failLoad = false
        rig.protectedData.send(())
        await actPump()

        XCTAssertEqual(rig.store.alert, .keyMismatch)
    }

    func testNoKeyAtAllIsStillNoKeyNotUnreadable() {
        let rig = ActRig(hasKey: false)

        rig.putAtAct()   // Act under a key id this device does not hold

        XCTAssertFalse(rig.store.keyUnreadable)
        XCTAssertEqual(rig.store.alert, .keyMismatch)
    }
}
