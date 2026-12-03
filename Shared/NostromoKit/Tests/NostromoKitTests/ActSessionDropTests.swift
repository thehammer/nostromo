// NostromoKit — ActSessionDropTests.swift
//
// `ActSession.perform(_:onDrop:)`: `onDrop` is called exactly once when the action is dropped without
// ever running, and never when it ran. An action is dropped when the prompt fails or is cancelled, no
// key can be loaded, or the session ends (Lock, the background, the screen locking) while the action
// waits for the prompt or between the call and the run, including an action queued behind one whose
// run ended the session. A caller that holds "in flight" state clears it from `onDrop`.

import XCTest
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class ActSessionDropTests: XCTestCase {

    private final class Counter {
        var ran = 0
        var dropped = 0
    }

    private struct Rig {
        let session: ActSession
        let authenticator: FakeAuthenticator
    }

    private func makeRig(hasKey: Bool = true) -> Rig {
        let keyStore = SoftwareActKeyStore(key: hasKey ? P256.Signing.PrivateKey() : nil)
        let authenticator = FakeAuthenticator()
        return Rig(session: ActSession(authenticator: authenticator, keyStore: keyStore), authenticator: authenticator)
    }

    private func perform(_ rig: Rig, _ counter: Counter, onRun: @escaping @MainActor () -> Void = {}) {
        rig.session.perform({ _ in
            counter.ran += 1
            onRun()
        }, onDrop: { counter.dropped += 1 })
    }

    // MARK: - Dropped

    func testACancelledOrFailedPromptCallsOnDropOnceAndNeverRunsTheAction() async {
        let rig = makeRig()
        rig.authenticator.mode = .fail
        let counter = Counter()

        perform(rig, counter)

        await actEventually("the action is dropped") { counter.dropped == 1 }
        await actSettle()
        XCTAssertEqual(counter.dropped, 1, "exactly once")
        XCTAssertEqual(counter.ran, 0)
        XCTAssertEqual(rig.session.state, .locked)
    }

    func testEveryActionQueuedBehindAFailedPromptIsDroppedOnce() async {
        let rig = makeRig()
        rig.authenticator.mode = .fail
        let first = Counter()
        let second = Counter()

        perform(rig, first)
        perform(rig, second)   // same turn: waits for the same prompt

        await actEventually("both are dropped") { first.dropped == 1 && second.dropped == 1 }
        await actSettle()
        XCTAssertEqual([first.dropped, second.dropped], [1, 1])
        XCTAssertEqual([first.ran, second.ran], [0, 0])
        XCTAssertEqual(rig.authenticator.callCount, 1, "one prompt for both")
    }

    func testAnUnlockWithNoKeyToLoadCallsOnDropOnce() async {
        let rig = makeRig(hasKey: false)
        let counter = Counter()

        perform(rig, counter)

        await actEventually("the action is dropped") { counter.dropped == 1 }
        await actSettle()
        XCTAssertEqual(counter.dropped, 1)
        XCTAssertEqual(counter.ran, 0)
    }

    func testLockWhileThePromptIsHeldCallsOnDropOnceAndTheLatePromptRunsNothing() async {
        let rig = makeRig()
        rig.authenticator.mode = .suspend
        let counter = Counter()
        perform(rig, counter)
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }
        XCTAssertEqual(counter.dropped, 0, "still waiting: not dropped yet")

        rig.session.lock()

        await actEventually("the action is dropped") { counter.dropped == 1 }
        rig.authenticator.resumePending(with: SpyContext())   // the operator passes, too late
        await actSettle()
        XCTAssertEqual(counter.dropped, 1, "exactly once")
        XCTAssertEqual(counter.ran, 0)
        XCTAssertFalse(rig.session.isUnlocked)
    }

    func testTheAppGoingToTheBackgroundWhileThePromptIsHeldCallsOnDropOnce() async {
        let rig = makeRig()
        rig.authenticator.mode = .suspend
        let counter = Counter()
        perform(rig, counter)
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }

        rig.session.scenePhaseChanged(to: .background)

        await actEventually("the action is dropped") { counter.dropped == 1 }
        rig.authenticator.resumePending(with: SpyContext())
        await actSettle()
        XCTAssertEqual(counter.dropped, 1)
        XCTAssertEqual(counter.ran, 0)
    }

    func testTheScreenLockingWhileThePromptIsHeldCallsOnDropOnce() async {
        let rig = makeRig()
        rig.authenticator.mode = .suspend
        let counter = Counter()
        perform(rig, counter)
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }

        rig.session.protectedDataWillBecomeUnavailable()

        await actEventually("the action is dropped") { counter.dropped == 1 }
        rig.authenticator.resumePending(with: nil)
        await actSettle()
        XCTAssertEqual(counter.dropped, 1)
        XCTAssertEqual(counter.ran, 0)
    }

    func testAnActionQueuedBehindOneWhoseRunEndsTheSessionIsDroppedOnce() async {
        let rig = makeRig()
        rig.authenticator.mode = .suspend
        let first = Counter()
        let second = Counter()
        perform(rig, first, onRun: { rig.session.lock() })   // the first action's run ends the session
        perform(rig, second)
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }

        rig.authenticator.resumePending(with: SpyContext())

        await actEventually("the first runs") { first.ran == 1 }
        await actEventually("the second is dropped") { second.dropped == 1 }
        await actSettle()
        XCTAssertEqual(first.dropped, 0, "the first ran: not dropped")
        XCTAssertEqual(second.ran, 0, "the second never ran")
        XCTAssertEqual(second.dropped, 1, "exactly once")
        XCTAssertFalse(rig.session.isUnlocked)
    }

    func testAnActionWhenUnlockedWhoseSessionEndsBeforeItRunsIsDroppedOnce() async {
        let rig = makeRig()
        rig.session.perform { _ in }
        await actEventually("the session unlocks") { rig.session.isUnlocked }
        let counter = Counter()

        perform(rig, counter)
        rig.session.lock()   // the same turn: before the action's task gets to run

        await actEventually("the action is dropped") { counter.dropped == 1 }
        await actSettle()
        XCTAssertEqual(counter.dropped, 1)
        XCTAssertEqual(counter.ran, 0, "nothing may sign after the session ended")
    }

    // MARK: - Not dropped

    func testOnDropIsNotCalledWhenTheActionRunsAfterThePrompt() async {
        let rig = makeRig()
        let counter = Counter()

        perform(rig, counter)

        await actEventually("the action runs") { counter.ran == 1 }
        await actSettle()
        XCTAssertEqual(counter.dropped, 0)
        XCTAssertEqual(counter.ran, 1)
    }

    func testOnDropIsNotCalledForAnyOfSeveralActionsThatShareOnePromptAndRun() async {
        let rig = makeRig()
        rig.authenticator.mode = .suspend
        let first = Counter()
        let second = Counter()
        perform(rig, first)
        perform(rig, second)
        await actEventually("the prompt is up") { rig.authenticator.pendingCount == 1 }

        rig.authenticator.resumePending(with: SpyContext())

        await actEventually("both run") { first.ran == 1 && second.ran == 1 }
        await actSettle()
        XCTAssertEqual([first.dropped, second.dropped], [0, 0])
    }

    func testOnDropIsNotCalledForAnActionThatRunsWhileUnlocked() async {
        let rig = makeRig()
        rig.session.perform { _ in }
        await actEventually("the session unlocks") { rig.session.isUnlocked }
        let counter = Counter()

        perform(rig, counter)

        await actEventually("the action runs") { counter.ran == 1 }
        await actSettle()
        XCTAssertEqual(counter.dropped, 0)
    }

    func testOnDropIsNotCalledForAnActionThatRanBeforeTheSessionEnded() async {
        let rig = makeRig()
        let counter = Counter()
        perform(rig, counter)
        await actEventually("the action runs") { counter.ran == 1 }

        rig.session.lock()
        await actSettle()

        XCTAssertEqual(counter.dropped, 0, "it ran; ending the session later drops nothing")
    }

    func testAnActionWithNoOnDropStillBehavesAsBefore() async {
        let rig = makeRig()
        rig.authenticator.mode = .fail
        var ran = false

        rig.session.perform { _ in ran = true }

        await actEventually("the prompt failed") { rig.session.state == .locked && rig.authenticator.callCount == 1 }
        await actSettle()
        XCTAssertFalse(ran)
    }
}
