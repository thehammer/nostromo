// NostromoKit — ActSessionTests.swift
//
// The Act session: the span in which the operator has passed Face ID or the passcode and the phone
// may sign and send (operator decision D3). The session is driven with a fake authenticator that
// records its prompts (and can be held mid-prompt) and a software key; a spy context counts how often
// the session invalidates what it evaluated. What these guard:
//   * the first action asks once and runs only when the operator passes; while unlocked, further
//     actions run with no new prompt; a failure or a cancel drops the action and leaves the session
//     locked ("Sending unlocked" is never shown);
//   * actions that arrive while the prompt is up wait for that same prompt and all run, or all drop;
//   * `.inactive` and `.active` keep the session; `.background`, the screen locking, the operator's
//     Lock, a tier other than Act and un-pairing end it, each invalidating the context, and the next
//     action asks again with a new one;
//   * ending the session while the prompt is up means the action never runs and a context that
//     arrives later is invalidated; an unlock with no key to load fails and invalidates;
//   * nothing is persisted: a new session is locked.

import XCTest
import CryptoKit
import LocalAuthentication
import SwiftUI
@testable import NostromoKit

@MainActor
final class ActSessionTests: XCTestCase {

    private final class Counter {
        var ran = 0
        var order: [String] = []
        var publicKeys: [Data] = []
    }

    private struct Rig {
        let session: ActSession
        let authenticator: FakeAuthenticator
        let keyStore: SoftwareActKeyStore
        let key: P256.Signing.PrivateKey
    }

    private func makeRig(hasKey: Bool = true) -> Rig {
        let key = P256.Signing.PrivateKey()
        let keyStore = SoftwareActKeyStore(key: hasKey ? key : nil)
        let authenticator = FakeAuthenticator()
        let session = ActSession(authenticator: authenticator, keyStore: keyStore)
        return Rig(session: session, authenticator: authenticator, keyStore: keyStore, key: key)
    }

    /// Opens a session with one action and waits until it is unlocked.
    private func unlock(_ rig: Rig, counter: Counter = Counter()) async {
        rig.session.perform { _ in counter.ran += 1 }
        await actEventually("the session unlocks and the action runs") {
            rig.session.isUnlocked && counter.ran >= 1
        }
    }

    // MARK: - Starting

    func testTheFirstActionAsksOnceAndRunsWhenTheOperatorPasses() async {
        let rig = makeRig()
        let counter = Counter()

        rig.session.perform { signer in
            counter.ran += 1
            counter.publicKeys.append(signer.publicKeyX963)
        }

        XCTAssertEqual(rig.session.state, .unlocking, "the prompt is up")
        XCTAssertFalse(rig.session.isUnlocked)
        await actEventually("the action runs") { counter.ran == 1 }
        XCTAssertEqual(rig.session.state, .unlocked)
        XCTAssertTrue(rig.session.isUnlocked)
        XCTAssertEqual(rig.authenticator.callCount, 1)
        XCTAssertEqual(rig.authenticator.reasons, [ActCopy.unlockReason])
        XCTAssertEqual(counter.publicKeys, [rig.key.publicKey.x963Representation],
                       "the action is handed the device's key")
    }

    func testASecondActionWhileUnlockedRunsWithoutANewPrompt() async {
        let rig = makeRig()
        let counter = Counter()
        await unlock(rig, counter: counter)

        rig.session.perform { _ in counter.ran += 1 }

        await actEventually("the second action runs") { counter.ran == 2 }
        XCTAssertEqual(rig.authenticator.callCount, 1, "no second prompt")
        XCTAssertTrue(rig.session.isUnlocked)
    }

    func testAFailedOrCancelledPromptDropsTheActionAndLeavesTheSessionLocked() async {
        let rig = makeRig()
        rig.authenticator.mode = .fail
        let counter = Counter()

        rig.session.perform { _ in counter.ran += 1 }
        XCTAssertEqual(rig.session.state, .unlocking)

        await actEventually("the session falls back to locked") { rig.session.state == .locked }
        await actSettle()
        XCTAssertEqual(counter.ran, 0, "a failed prompt runs nothing")
        XCTAssertFalse(rig.session.isUnlocked, "'Sending unlocked' is never shown")
        XCTAssertEqual(rig.authenticator.callCount, 1)
    }

    func testAnUnlockWithNoKeyToLoadDropsTheActionLocksAndInvalidatesTheContext() async {
        let rig = makeRig(hasKey: false)
        let counter = Counter()

        rig.session.perform { _ in counter.ran += 1 }

        await actEventually("the prompt was answered and the session fell back") {
            rig.authenticator.callCount == 1 && rig.session.state == .locked
        }
        await actSettle()
        XCTAssertEqual(counter.ran, 0)
        XCTAssertFalse(rig.session.isUnlocked)
        XCTAssertEqual(rig.authenticator.contexts.count, 1)
        XCTAssertEqual(rig.authenticator.contexts[0].invalidateCount, 1, "the evaluated context is not left alive")
    }

    func testAfterAFailedPromptTheNextActionAsksAgain() async {
        let rig = makeRig()
        rig.authenticator.mode = .fail
        rig.session.perform { _ in }
        await actEventually("the session falls back to locked") { rig.session.state == .locked }

        rig.authenticator.mode = .succeed
        let counter = Counter()
        rig.session.perform { _ in counter.ran += 1 }

        await actEventually("the action runs after a second prompt") { counter.ran == 1 }
        XCTAssertEqual(rig.authenticator.callCount, 2)
    }

    // MARK: - Concurrent actions share one prompt

    func testASecondActionWhileUnlockingWaitsForTheSamePromptAndBothRun() async {
        let rig = makeRig()
        rig.authenticator.mode = .suspend
        let counter = Counter()

        rig.session.perform { _ in counter.order.append("first"); counter.ran += 1 }
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }
        rig.session.perform { _ in counter.order.append("second"); counter.ran += 1 }
        XCTAssertEqual(rig.session.state, .unlocking)
        XCTAssertEqual(counter.ran, 0, "neither runs before the operator passes")

        let context = SpyContext()
        rig.authenticator.resumePending(with: context)

        await actEventually("both actions run") { counter.ran == 2 }
        XCTAssertEqual(rig.authenticator.callCount, 1, "exactly one prompt for both")
        XCTAssertEqual(counter.order, ["first", "second"], "in the order they were asked")
        XCTAssertTrue(rig.session.isUnlocked)
    }

    func testWhenThePromptFailsEveryActionWaitingForItIsDropped() async {
        let rig = makeRig()
        rig.authenticator.mode = .suspend
        let counter = Counter()
        rig.session.perform { _ in counter.ran += 1 }
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }
        rig.session.perform { _ in counter.ran += 1 }

        rig.authenticator.resumePending(with: nil)

        await actEventually("the session falls back to locked") { rig.session.state == .locked }
        await actSettle()
        XCTAssertEqual(counter.ran, 0, "both dropped")
        XCTAssertEqual(rig.authenticator.callCount, 1)
    }

    // MARK: - Foreground and background

    func testTheSceneStartsInactiveAndTracksWhatItIsTold() {
        let rig = makeRig()
        XCTAssertEqual(rig.session.scenePhase, .inactive, "nothing is sent until the app says it is active")

        rig.session.scenePhaseChanged(to: .active)
        XCTAssertEqual(rig.session.scenePhase, .active)
        rig.session.scenePhaseChanged(to: .inactive)
        XCTAssertEqual(rig.session.scenePhase, .inactive)
        rig.session.scenePhaseChanged(to: .background)
        XCTAssertEqual(rig.session.scenePhase, .background)
    }

    func testInactiveAndActiveKeepTheSession() async {
        let rig = makeRig()
        await unlock(rig)

        rig.session.scenePhaseChanged(to: .inactive)
        XCTAssertTrue(rig.session.isUnlocked, "Control Center, a banner, the Face ID sheet: inactive, not background")
        rig.session.scenePhaseChanged(to: .active)
        XCTAssertTrue(rig.session.isUnlocked)
        XCTAssertNil(rig.session.lastEndReason)
        XCTAssertEqual(rig.authenticator.contexts[0].invalidateCount, 0)
    }

    // MARK: - What ends it

    /// Opens a session, ends it with `end`, and checks the end: locked, why, the context invalidated,
    /// nothing run since, and the next action asks again with a NEW context.
    private func assertEnds(by reason: ActSession.EndReason, file: StaticString = #filePath, line: UInt = #line,
                            _ end: (ActSession) -> Void) async {
        let rig = makeRig()
        let counter = Counter()
        await unlock(rig, counter: counter)
        let first = rig.authenticator.contexts[0]

        end(rig.session)

        XCTAssertFalse(rig.session.isUnlocked, "\(reason) ends the session", file: file, line: line)
        XCTAssertEqual(rig.session.state, .locked, file: file, line: line)
        XCTAssertEqual(rig.session.lastEndReason, reason, file: file, line: line)
        XCTAssertEqual(first.invalidateCount, 1, "\(reason) invalidates the context", file: file, line: line)

        rig.session.perform { _ in counter.ran += 1 }
        await actEventually("the next action runs after a new prompt", file: file, line: line) { counter.ran == 2 }
        XCTAssertEqual(rig.authenticator.callCount, 2, "the next action asks again (\(reason))", file: file, line: line)
        XCTAssertEqual(rig.authenticator.contexts.count, 2, file: file, line: line)
        XCTAssertFalse(rig.authenticator.contexts[1] === first, "a NEW context, never the old one", file: file, line: line)
        XCTAssertEqual(first.invalidateCount, 1, "the old context is not touched again", file: file, line: line)
        XCTAssertTrue(rig.session.isUnlocked, file: file, line: line)
    }

    func testTheAppGoingToTheBackgroundEndsTheSession() async {
        await assertEnds(by: .background) { $0.scenePhaseChanged(to: .background) }
    }

    func testTheScreenLockingEndsTheSession() async {
        await assertEnds(by: .protectedDataUnavailable) { $0.protectedDataWillBecomeUnavailable() }
    }

    func testTheOperatorTappingLockEndsTheSession() async {
        await assertEnds(by: .operatorLock) { $0.lock() }
    }

    func testActBeingWithdrawnEndsTheSession() async {
        await assertEnds(by: .tierWithdrawn) { $0.tierChanged(to: .watch) }
    }

    func testAnUnknownTierEndsTheSession() async {
        await assertEnds(by: .tierWithdrawn) { $0.tierChanged(to: .unknown) }
    }

    func testAPendingRaiseEndsTheSession() async {
        await assertEnds(by: .tierWithdrawn) { $0.tierChanged(to: .pending) }
    }

    func testUnpairingEndsTheSession() async {
        await assertEnds(by: .unpaired) { $0.unpaired() }
    }

    func testTheTierBeingActDoesNotEndTheSession() async {
        let rig = makeRig()
        await unlock(rig)

        rig.session.tierChanged(to: .act)

        XCTAssertTrue(rig.session.isUnlocked)
        XCTAssertNil(rig.session.lastEndReason)
        XCTAssertEqual(rig.authenticator.contexts[0].invalidateCount, 0)
    }

    func testEndingALockedSessionRecordsNoEndAndInvalidatesNothing() {
        let rig = makeRig()

        rig.session.lock()
        rig.session.scenePhaseChanged(to: .background)

        XCTAssertEqual(rig.session.state, .locked)
        XCTAssertNil(rig.session.lastEndReason, "there was no session to end")
    }

    // MARK: - Ending while the prompt is up

    func testLockingWhileThePromptIsUpMeansTheActionNeverRunsAndALateContextIsInvalidated() async {
        let rig = makeRig()
        rig.authenticator.mode = .suspend
        let counter = Counter()
        rig.session.perform { _ in counter.ran += 1 }
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }

        rig.session.lock()
        XCTAssertEqual(rig.session.state, .locked)

        let late = SpyContext()
        rig.authenticator.resumePending(with: late)

        await actEventually("the late context is invalidated") { late.invalidateCount == 1 }
        await actSettle()
        XCTAssertEqual(counter.ran, 0, "the action never runs")
        XCTAssertEqual(rig.session.state, .locked, "a prompt that passes after the end opens nothing")
        XCTAssertFalse(rig.session.isUnlocked)
    }

    func testActionsQueuedBeforeALockDoNotRunWhenThePromptLaterPasses() async {
        let rig = makeRig()
        rig.authenticator.mode = .suspend
        let counter = Counter()
        rig.session.perform { _ in counter.ran += 1 }
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }
        rig.session.perform { _ in counter.ran += 1 }

        rig.session.scenePhaseChanged(to: .background)
        let late = SpyContext()
        rig.authenticator.resumePending(with: late)

        await actEventually("the late context is invalidated") { late.invalidateCount == 1 }
        await actSettle()
        XCTAssertEqual(counter.ran, 0)
        XCTAssertFalse(rig.session.isUnlocked)
    }

    func testAnActionAskedForWhileUnlockedButNotYetRunNeverRunsIfTheSessionEndsFirst() async {
        let rig = makeRig()
        let counter = Counter()
        await unlock(rig, counter: counter)

        rig.session.perform { _ in counter.ran += 1 }
        rig.session.lock()          // before the action had its turn

        await actSettle()
        XCTAssertEqual(counter.ran, 1, "only the action that opened the session ran: nothing signs after the end")
    }

    // MARK: - Nothing persisted

    func testANewSessionIsLockedWhateverTheLastOneWas() async {
        let rig = makeRig()
        await unlock(rig)

        let fresh = ActSession(authenticator: rig.authenticator, keyStore: rig.keyStore)

        XCTAssertEqual(fresh.state, .locked)
        XCTAssertFalse(fresh.isUnlocked)
        XCTAssertNil(fresh.lastEndReason)
        XCTAssertEqual(fresh.scenePhase, .inactive)
    }

    // MARK: - Waiting for the foreground (the sheet that unlocks leaves the app inactive)

    private final class Answer {
        var value: Bool?
    }

    /// Starts a `waitUntilActive()` and lets it reach its suspension.
    private func startWaiting(_ rig: Rig) async -> Answer {
        let answer = Answer()
        _ = Task { @MainActor in answer.value = await rig.session.waitUntilActive() }
        await actSettle()
        return answer
    }

    func testWaitUntilActiveReturnsTrueAtOnceWhenTheAppIsActive() async {
        let rig = makeRig()
        rig.session.scenePhaseChanged(to: .active)

        let active = await rig.session.waitUntilActive()

        XCTAssertTrue(active)
    }

    func testWaitUntilActiveWaitsWhileInactiveAndReturnsTrueWhenTheAppBecomesActive() async {
        let rig = makeRig()
        XCTAssertEqual(rig.session.scenePhase, .inactive)

        let answer = await startWaiting(rig)
        XCTAssertNil(answer.value, "still waiting: the app is inactive")
        rig.session.scenePhaseChanged(to: .inactive)
        await actSettle()
        XCTAssertNil(answer.value, "another inactive does not release it")

        rig.session.scenePhaseChanged(to: .active)

        await actEventually("the wait ends") { answer.value != nil }
        XCTAssertEqual(answer.value, true)
    }

    func testWaitUntilActiveReturnsFalseWhenTheAppGoesToTheBackground() async {
        let rig = makeRig()
        let answer = await startWaiting(rig)

        rig.session.scenePhaseChanged(to: .background)

        await actEventually("the wait ends") { answer.value != nil }
        XCTAssertEqual(answer.value, false)
    }

    func testWaitUntilActiveReturnsFalseWhenTheSessionWasEndedMeanwhile() async {
        let rig = makeRig()
        await unlock(rig)
        let answer = await startWaiting(rig)
        XCTAssertNil(answer.value)

        rig.session.lock()

        await actEventually("the wait ends") { answer.value != nil }
        XCTAssertEqual(answer.value, false)
    }

    func testWaitUntilActiveReturnsFalseWhenTheSessionEndedEvenIfTheAppIsActiveByThen() async {
        let rig = makeRig()
        await unlock(rig)
        let answer = await startWaiting(rig)

        // Active and ended in the same breath: the session the caller waited on is gone.
        rig.session.scenePhaseChanged(to: .active)
        rig.session.lock()

        await actEventually("the wait ends") { answer.value != nil }
        XCTAssertEqual(answer.value, false)
    }

    func testEveryWaiterIsReleasedByTheSameChange() async {
        let rig = makeRig()
        let first = await startWaiting(rig)
        let second = await startWaiting(rig)

        rig.session.scenePhaseChanged(to: .active)

        await actEventually("both waits end") { first.value != nil && second.value != nil }
        XCTAssertEqual(first.value, true)
        XCTAssertEqual(second.value, true)
    }

    func testAKeyMismatchEndsTheSessionLikeAnyOtherEnd() async {
        await assertEnds(by: .keyMismatch) { $0.lock(reason: .keyMismatch) }
    }

    // MARK: - The Face ID prompt for one Allow

    func testAllowPromptIsUpExactlyWhileTheAllowAuthenticationAwaitsTheOperator() async {
        let rig = makeRig()
        rig.authenticator.mode = .suspend
        XCTAssertFalse(rig.session.allowPromptUp)

        let answer = Task { @MainActor in await rig.session.authenticateForAllow(reason: "Allow") }
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }
        XCTAssertTrue(rig.session.allowPromptUp, "a route is held while the Allow prompt is up")

        rig.authenticator.resumePending(with: nil)
        _ = await answer.value
        XCTAssertFalse(rig.session.allowPromptUp, "a cancelled prompt is no longer up")

        rig.authenticator.mode = .succeed
        let context = await rig.session.authenticateForAllow(reason: "Allow")
        XCTAssertNotNil(context)
        XCTAssertFalse(rig.session.allowPromptUp, "and neither is one the operator passed")
    }
}
