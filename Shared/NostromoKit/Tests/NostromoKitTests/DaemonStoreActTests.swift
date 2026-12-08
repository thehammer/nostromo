// NostromoKit — DaemonStoreActTests.swift
//
// How `DaemonStore` wires the Act tier (slice 4), with a software key store, a fake authenticator, a
// fake transport and a drafts file in a temporary directory. What these guard:
//   * `hostedChatActions(host:tag:)` is one object per (host, tag) and is replaced, together with the
//     chat store, when another focus is opened;
//   * `wipeAll()` (revoke, un-pair, pairing a different server) leaves nothing of Act: the key is
//     deleted, the Act session is locked, the unsent drafts are wiped (file gone) and the open
//     actions object's draft and messages are blank;
//   * the app's scene phase and the screen locking reach the Act session: only `.background` and the
//     screen locking end it, `.inactive` does not.

import XCTest
import CryptoKit
import SwiftUI
@testable import NostromoKit

@MainActor
final class DaemonStoreActTests: XCTestCase {

    private struct Rig {
        let store: DaemonStore
        let transport: ActFakeTransport
        let keyStore: SoftwareActKeyStore
        let authenticator: FakeAuthenticator
        let drafts: ActDraftStore
        let draftsURL: URL
    }

    private func makeRig() throws -> Rig {
        let directory = try actTemporaryDirectory(for: self)
        let suite = "DaemonStoreActTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let transport = ActFakeTransport()
        let keyStore = SoftwareActKeyStore(key: P256.Signing.PrivateKey())
        let authenticator = FakeAuthenticator()
        let draftsURL = directory.appendingPathComponent("act-drafts.json")
        let drafts = ActDraftStore(url: draftsURL)
        let credential = DeviceCredential(token: "tok_test", deviceId: "dev_0000000000000000000000",
                                          serverId: "srv-1", name: "Ada's iPhone")
        let store = DaemonStore(client: transport, cache: nil, chatCache: nil, scopeDefaults: defaults,
                                actKeyStore: keyStore, actAuthenticator: authenticator,
                                actCredential: { credential }, actDrafts: drafts)
        return Rig(store: store, transport: transport, keyStore: keyStore, authenticator: authenticator,
                   drafts: drafts, draftsURL: draftsURL)
    }

    private func unlock(_ rig: Rig) async {
        rig.store.actSession.perform { _ in }
        await actEventually("the Act session unlocks") { rig.store.actSession.isUnlocked }
    }

    // MARK: - One actions object per focus

    func testTheSameFocusGetsTheSameActionsObject() throws {
        let rig = try makeRig()

        let first = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        let again = rig.store.hostedChatActions(host: "studio", tag: "cody-1")

        XCTAssertTrue(first === again)
        XCTAssertEqual(first.host, "studio")
        XCTAssertEqual(first.tag, "cody-1")
    }

    func testAnotherTagOrHostGetsANewActionsObjectAndTheOldChatIsRetired() throws {
        let rig = try makeRig()
        let chat = rig.store.hostedChatStore(host: "studio", tag: "cody-1")
        let first = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        XCTAssertFalse(chat.isRetired)

        let otherTag = rig.store.hostedChatActions(host: "studio", tag: "cody-2")

        XCTAssertFalse(first === otherTag)
        XCTAssertEqual(otherTag.tag, "cody-2")
        XCTAssertTrue(chat.isRetired, "the old chat is replaced together with its actions")

        let otherHost = rig.store.hostedChatActions(host: "kobe", tag: "cody-2")
        XCTAssertFalse(otherHost === otherTag)
        XCTAssertEqual(otherHost.host, "kobe")
    }

    func testTheChatStoreAndTheActionsOfOneFocusBelongTogether() throws {
        let rig = try makeRig()

        let chat = rig.store.hostedChatStore(host: "studio", tag: "cody-1")
        let actions = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        let chatAgain = rig.store.hostedChatStore(host: "studio", tag: "cody-1")

        XCTAssertTrue(chat === chatAgain)
        XCTAssertEqual(actions.host, chat.host)
        XCTAssertEqual(actions.tag, chat.tag)
    }

    // MARK: - wipeAll

    func testWipingEverythingDeletesTheKeyLocksTheSessionWipesTheDraftsAndBlanksTheActions() async throws {
        let rig = try makeRig()
        let actions = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        await unlock(rig)
        actions.draft = "unsent words"
        rig.drafts.flush()
        XCTAssertTrue(rig.keyStore.hasKey)
        XCTAssertTrue(FileManager.default.fileExists(atPath: rig.draftsURL.path))

        rig.store.wipeAll()

        XCTAssertFalse(rig.keyStore.hasKey, "the key is deleted")
        XCTAssertFalse(rig.store.actSession.isUnlocked, "the session is locked")
        XCTAssertFalse(FileManager.default.fileExists(atPath: rig.draftsURL.path), "the drafts file is gone")
        XCTAssertNil(rig.drafts.load(host: "studio", tag: "cody-1"))
        XCTAssertEqual(actions.draft, "", "the open actions object's draft is blank")
        XCTAssertTrue(actions.messages.isEmpty)
    }

    func testWipingEverythingLeavesTheGrantStoreWithNothingToActOn() async throws {
        let rig = try makeRig()
        await unlock(rig)

        rig.store.wipeAll()

        XCTAssertNil(rig.store.deviceActStore.ownKeyId)
        XCTAssertEqual(rig.store.deviceActStore.tier, .watch)
        XCTAssertFalse(rig.store.deviceActStore.canAct)
        XCTAssertNil(rig.store.deviceActStore.pendingOffer)
    }

    func testAfterAWipeTheNextFocusStartsWithNoDraftAndAFreshActionsObject() async throws {
        let rig = try makeRig()
        let before = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        before.draft = "unsent words"

        rig.store.wipeAll()
        let after = rig.store.hostedChatActions(host: "studio", tag: "cody-1")

        XCTAssertFalse(before === after)
        XCTAssertEqual(after.draft, "")
    }

    // MARK: - Scene phase and the screen locking

    func testTheBackgroundEndsTheActSession() async throws {
        let rig = try makeRig()
        await unlock(rig)

        rig.store.scenePhaseChanged(to: .background)

        XCTAssertFalse(rig.store.actSession.isUnlocked)
        XCTAssertEqual(rig.store.actSession.lastEndReason, .background)
    }

    func testInactiveAndActiveDoNotEndTheActSessionAndTheSessionSeesThePhase() async throws {
        let rig = try makeRig()
        XCTAssertEqual(rig.store.actSession.scenePhase, .inactive)
        await unlock(rig)

        rig.store.scenePhaseChanged(to: .inactive)
        XCTAssertTrue(rig.store.actSession.isUnlocked)
        XCTAssertEqual(rig.store.actSession.scenePhase, .inactive)

        rig.store.scenePhaseChanged(to: .active)
        XCTAssertTrue(rig.store.actSession.isUnlocked)
        XCTAssertEqual(rig.store.actSession.scenePhase, .active)
    }

    func testTheScreenLockingEndsTheActSession() async throws {
        let rig = try makeRig()
        await unlock(rig)

        rig.store.protectedDataWillBecomeUnavailable()

        XCTAssertFalse(rig.store.actSession.isUnlocked)
        XCTAssertEqual(rig.store.actSession.lastEndReason, .protectedDataUnavailable)
    }

    func testAnActionAfterTheBackgroundAsksAgain() async throws {
        let rig = try makeRig()
        await unlock(rig)
        rig.store.scenePhaseChanged(to: .background)
        rig.store.scenePhaseChanged(to: .active)

        await unlock(rig)

        XCTAssertEqual(rig.authenticator.callCount, 2)
    }

    // Guard: `scenePhaseChanged(to: .background)` flushes the draft store. iOS may end the process
    // right after the app is backgrounded, inside the store's write delay, so what was typed must
    // already be on disk: a store built afresh on the file (the old one "killed") finds it.
    func testAnUnsentDraftIsOnDiskTheMomentTheAppGoesToTheBackground() throws {
        let rig = try makeRig()
        let actions = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        actions.draft = "half a thought"
        XCTAssertFalse(FileManager.default.fileExists(atPath: rig.draftsURL.path),
                       "typed inside the write delay: not on disk yet")

        rig.store.scenePhaseChanged(to: .background)

        let afterAKill = ActDraftStore(url: rig.draftsURL)
        XCTAssertEqual(afterAKill.load(host: "studio", tag: "cody-1"), "half a thought")
    }

    // MARK: - Nothing is sent by the wiring itself

    func testBuildingTheStoreAndWorkingWithTheActionsObjectSendsNoActVerb() async throws {
        let rig = try makeRig()
        let actions = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        rig.store.scenePhaseChanged(to: .active)
        rig.store.scenePhaseChanged(to: .background)
        rig.store.protectedDataWillBecomeUnavailable()
        actions.draft = "typing"
        await actPump()

        let actTypes = rig.transport.sentTypes.filter { $0.hasPrefix("device_act_") }
        XCTAssertTrue(actTypes.isEmpty, "only a tap sends an Act verb: \(actTypes)")
    }
}

// MARK: - Paired machine's reads are redacted and capped

@MainActor
final class DaemonStoreReadSafeTests: XCTestCase {
    private func store(features: Set<String>) throws -> DaemonStore {
        let suite = "DaemonStoreReadSafeTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let transport = ActFakeTransport()
        transport.features = features
        return DaemonStore(client: transport, cache: nil, chatCache: nil, scopeDefaults: defaults)
    }

    func testPresentIsTrue() throws {
        XCTAssertTrue(try store(features: ["ws", "device_read_safe_v1"]).pairedMachineReadsAreSafe)
    }

    func testAbsentIsFalse() throws {
        XCTAssertFalse(try store(features: ["ws", "act"]).pairedMachineReadsAreSafe)
        XCTAssertFalse(try store(features: []).pairedMachineReadsAreSafe)
    }

    func testUnknownExtraFeaturesAreIgnored() throws {
        XCTAssertTrue(try store(features: ["device_read_safe_v1", "something_new_v9"]).pairedMachineReadsAreSafe)
        XCTAssertFalse(try store(features: ["something_new_v9", "device_read_safe_v2"]).pairedMachineReadsAreSafe)
    }

    // MARK: Follows the connection

    private func turn() async {
        for _ in 0..<3 {
            await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
                RunLoop.main.perform { c.resume() }
            }
        }
    }

    private func liveStore(features: Set<String>) async throws -> (DaemonStore, ActFakeTransport) {
        let suite = "DaemonStoreReadSafeTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let transport = ActFakeTransport()
        transport.features = features
        let store = DaemonStore(client: transport, cache: nil, chatCache: nil, scopeDefaults: defaults)
        await turn()
        return (store, transport)
    }

    func testNoWelcomeYetIsFalse() async throws {
        let (store, transport) = try await liveStore(features: [])
        transport.connectedSubject.send(false)
        await turn()
        XCTAssertFalse(store.pairedMachineReadsAreSafe)
    }

    func testADisconnectIsFalseAtOnceAndReconnectFollowsTheNewWelcome() async throws {
        let (store, transport) = try await liveStore(features: ["device_read_safe_v1"])
        XCTAssertTrue(store.pairedMachineReadsAreSafe)

        var changes = 0
        let sub = store.objectWillChange.sink { changes += 1 }
        defer { sub.cancel() }
        transport.connectedSubject.send(false)
        XCTAssertFalse(store.pairedMachineReadsAreSafe, "false the moment the link drops")
        await turn()
        XCTAssertFalse(store.pairedMachineReadsAreSafe)
        XCTAssertGreaterThan(changes, 0, "views are told when it changes")

        // Reconnect to an older daemon: the transport still holds nothing newer than its Welcome.
        transport.features = ["ws"]
        transport.connectedSubject.send(true)
        await turn()
        XCTAssertFalse(store.pairedMachineReadsAreSafe)

        transport.connectedSubject.send(false)
        transport.features = ["ws", "device_read_safe_v1"]
        transport.connectedSubject.send(true)
        await turn()
        XCTAssertTrue(store.pairedMachineReadsAreSafe)
    }

    func testTheQuietReconnectWindowIsFalseToo() async throws {
        let (store, transport) = try await liveStore(features: ["device_read_safe_v1"])
        transport.quietSubject.send(true)
        transport.connectedSubject.send(false)
        await turn()
        XCTAssertTrue(store.isReconnectingQuietly)
        XCTAssertFalse(store.pairedMachineReadsAreSafe, "follows `connected`, like Send and Allow")

        transport.connectedSubject.send(true)
        transport.quietSubject.send(false)
        await turn()
        XCTAssertTrue(store.pairedMachineReadsAreSafe)
    }
}
