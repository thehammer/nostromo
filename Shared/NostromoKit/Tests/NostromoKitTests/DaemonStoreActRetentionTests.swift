// NostromoKit — DaemonStoreActRetentionTests.swift
//
// Switching chats must not throw away the outcome of messages still in flight: `DaemonStore` keeps the
// outgoing state of a chat the operator left (when it holds anything) so a late refusal returns the
// text to that chat's draft and a late delivery shows when the operator comes back. Bounded: at most
// `DaemonStore.maxRetainedChats` chats are kept (each at most `HostedChatActions.maxMessages` messages),
// the oldest is let go beyond that, and a chat that holds nothing is not kept at all.

import XCTest
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class DaemonStoreActRetentionTests: XCTestCase {

    private struct Rig {
        let store: DaemonStore
        let transport: ActFakeTransport
        let drafts: ActDraftStore
        let keyId: String
    }

    private func makeRig() async throws -> Rig {
        let directory = try actTemporaryDirectory(for: self)
        let suite = "DaemonStoreActRetentionTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let transport = ActFakeTransport()
        let key = P256.Signing.PrivateKey()
        let keyStore = SoftwareActKeyStore(key: key)
        let drafts = ActDraftStore(url: directory.appendingPathComponent("act-drafts.json"))
        let credential = DeviceCredential(token: "tok_test", deviceId: "dev_0000000000000000000000",
                                          serverId: "srv-1", name: "Ada's iPhone")
        let store = DaemonStore(client: transport, cache: nil, chatCache: nil, scopeDefaults: defaults,
                                actKeyStore: keyStore, actAuthenticator: FakeAuthenticator(),
                                actCredential: { credential }, actDrafts: drafts)
        let keyId = ActFingerprint.keyId(key.publicKey.x963Representation)
        store.scenePhaseChanged(to: .active)
        transport.frames.send(HostedServerMsg(host: nil, msg: .deviceActState(
            DeviceActStateWire(tier: .act, keyId: keyId, hostsAccepted: ["studio"],
                               serverTimeMs: ActRig.serverTimeMs, alert: nil))))
        await actPump()
        return Rig(store: store, transport: transport, drafts: drafts, keyId: keyId)
    }

    /// Opens `tag`, marks its chat current (the chat store is not live in a test) and sends one message.
    private func open(_ rig: Rig, tag: String, text: String) async throws -> (HostedChatActions, String) {
        let actions = rig.store.hostedChatActions(host: "studio", tag: tag)
        actions.update(chatCurrent: true, gateOpen: true)
        XCTAssertEqual(actions.send(text: text), .started)
        await actEventually("the message appears in \(tag)") { !actions.messages.isEmpty }
        return (actions, try XCTUnwrap(actions.messages.first?.id))
    }

    private func result(_ rig: Rig, _ id: String, _ state: ActResultState, reason: ActRefusalReason? = nil) async {
        rig.transport.frames.send(actResultFrame(id, state, reason: reason))
        await actPump()
    }

    func testALateRefusalAfterSwitchingAwayReturnsTheTextToThatChatsDraft() async throws {
        let rig = try await makeRig()
        let (first, id) = try await open(rig, tag: "cody-1", text: "first words")
        _ = rig.store.hostedChatActions(host: "studio", tag: "cody-2")

        await result(rig, id, .refused, reason: .rateLimited)

        XCTAssertEqual(first.messages.first?.state, .notSent(.rateLimited))
        XCTAssertEqual(first.draft, "first words")
        rig.drafts.flush()
        XCTAssertEqual(rig.drafts.load(host: "studio", tag: "cody-1"), "first words")
        let back = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        XCTAssertTrue(back === first, "coming back finds the same outgoing state")
        XCTAssertEqual(back.draft, "first words")
    }

    func testALateDeliveryAfterSwitchingAwayIsShownWhenTheOperatorComesBack() async throws {
        let rig = try await makeRig()
        let (first, id) = try await open(rig, tag: "cody-1", text: "first words")
        _ = rig.store.hostedChatActions(host: "studio", tag: "cody-2")

        await result(rig, id, .delivered)
        let back = rig.store.hostedChatActions(host: "studio", tag: "cody-1")

        XCTAssertTrue(back === first)
        XCTAssertEqual(back.messages.first?.state, .delivered)
        XCTAssertEqual(back.draft, "")
    }

    func testAChatThatHoldsNothingIsNotKept() async throws {
        let rig = try await makeRig()
        let empty = rig.store.hostedChatActions(host: "studio", tag: "cody-1")

        _ = rig.store.hostedChatActions(host: "studio", tag: "cody-2")

        XCTAssertEqual(rig.store.retainedChatCount, 0)
        let again = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        XCTAssertFalse(again === empty)
    }

    func testOnlyTheMostRecentChatsAreKeptAndTheOldestIsLetGoOfBeyondTheBound() async throws {
        let rig = try await makeRig()
        var opened: [HostedChatActions] = []
        for index in 1...(DaemonStore.maxRetainedChats + 2) {
            let (actions, _) = try await open(rig, tag: "cody-\(index)", text: "words \(index)")
            opened.append(actions)
        }
        _ = rig.store.hostedChatActions(host: "studio", tag: "cody-last")

        XCTAssertEqual(rig.store.retainedChatCount, DaemonStore.maxRetainedChats)
        let oldest = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        XCTAssertFalse(oldest === opened[0], "the oldest chat's state was let go")
        let recent = rig.store.hostedChatActions(host: "studio", tag: "cody-\(DaemonStore.maxRetainedChats + 2)")
        XCTAssertTrue(recent === opened.last)
    }

    // Guard: eviction prefers a chat with nothing in flight (`DaemonStore.retain` looks at
    // `hasUnfinished`): the oldest chat still waiting for its message's outcome is kept, and a chat
    // whose messages were all answered is let go instead.
    func testTheChatWithAMessageStillInFlightOutlivesOlderAnsweredOnesBeyondTheBound() async throws {
        let rig = try await makeRig()
        var opened: [HostedChatActions] = []
        var ids: [String] = []
        for index in 1...(DaemonStore.maxRetainedChats + 1) {
            let (actions, id) = try await open(rig, tag: "cody-\(index)", text: "words \(index)")
            opened.append(actions)
            ids.append(id)
            if index > 1 { await result(rig, id, .delivered) }   // only the oldest is left in flight
        }
        _ = rig.store.hostedChatActions(host: "studio", tag: "cody-last")

        XCTAssertEqual(rig.store.retainedChatCount, DaemonStore.maxRetainedChats)
        let inFlight = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        XCTAssertTrue(inFlight === opened[0], "the chat with a message in flight was kept")
        XCTAssertEqual(inFlight.messages.first?.state, .sending)
        await result(rig, ids[0], .delivered)
        XCTAssertEqual(inFlight.messages.first?.state, .delivered, "its late outcome still lands")
        let answered = rig.store.hostedChatActions(host: "studio", tag: "cody-2")
        XCTAssertFalse(answered === opened[1], "the oldest chat with nothing in flight was let go")
    }

    // Guard: the bound holds when every kept chat has a message in flight: the oldest is let go.
    func testWhenEveryChatHasAMessageInFlightTheOldestIsLetGoBeyondTheBound() async throws {
        let rig = try await makeRig()
        var opened: [HostedChatActions] = []
        for index in 1...(DaemonStore.maxRetainedChats + 1) {
            let (actions, _) = try await open(rig, tag: "cody-\(index)", text: "words \(index)")
            opened.append(actions)
        }
        _ = rig.store.hostedChatActions(host: "studio", tag: "cody-last")

        XCTAssertEqual(rig.store.retainedChatCount, DaemonStore.maxRetainedChats)
        let next = rig.store.hostedChatActions(host: "studio", tag: "cody-2")
        XCTAssertTrue(next === opened[1], "the second oldest is kept")
        let oldest = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        XCTAssertFalse(oldest === opened[0], "the oldest is let go")
    }

    func testWipingEverythingLetsGoOfTheRetainedChatsToo() async throws {
        let rig = try await makeRig()
        let (first, _) = try await open(rig, tag: "cody-1", text: "first words")
        _ = rig.store.hostedChatActions(host: "studio", tag: "cody-2")
        XCTAssertEqual(rig.store.retainedChatCount, 1)

        rig.store.wipeAll()

        XCTAssertEqual(rig.store.retainedChatCount, 0)
        XCTAssertTrue(first.messages.isEmpty)
        XCTAssertEqual(first.draft, "")
    }

    // MARK: - Memory pressure drops picture bytes of chats that are not on screen

    func testMemoryPressureDropsThePictureBytesOfAChatThatIsNotOnScreenAndNeverOfTheCurrentOne() async throws {
        let rig = try await makeRig()
        rig.transport.features = ["act", "device_act_images_v1"]
        let gate = ImageLimitsWire(maxImages: 3, maxImageBytes: 1_048_576, maxTotalBytes: 1_572_864, maxEdgePx: 2048)
        func picture(_ fill: UInt8) -> PreparedImage { ImageFixtures.prepared(bytes: 2_000, fill: fill) }

        // Chat 1 sends a picture message and is left; it is kept because the message is in flight.
        let left = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        left.update(chatCurrent: true, gateOpen: true)
        left.update(imageLimits: gate)
        XCTAssertEqual(left.attach(picture(1)), .attached)
        XCTAssertEqual(left.send(text: "look"), .started)
        await actEventually("the message appears in cody-1") { !left.messages.isEmpty }
        XCTAssertTrue(try XCTUnwrap(left.messages.first).envelope.carriesImageData, "the premise")

        // Chat 2 is the one on screen: a picture message in flight and another picture waiting.
        let current = rig.store.hostedChatActions(host: "studio", tag: "cody-2")
        current.update(chatCurrent: true, gateOpen: true)
        current.update(imageLimits: gate)
        XCTAssertEqual(current.attach(picture(2)), .attached)
        XCTAssertEqual(current.send(text: "look"), .started)
        await actEventually("the message appears in cody-2") { !current.messages.isEmpty }
        XCTAssertEqual(current.attach(picture(3)), .attached)
        XCTAssertEqual(rig.store.retainedChatCount, 1, "the premise: cody-1 is kept, cody-2 is on screen")

        rig.store.memoryPressure()

        XCTAssertFalse(try XCTUnwrap(left.messages.first).envelope.carriesImageData, "the chat left behind let go")
        XCTAssertEqual(try XCTUnwrap(left.messages.first).images.count, 1, "its thumbnails stay")
        XCTAssertTrue(try XCTUnwrap(current.messages.first).envelope.carriesImageData, "the current chat is untouched")
        XCTAssertEqual(current.imageTray.images.count, 1, "and so is its tray")
    }
}
