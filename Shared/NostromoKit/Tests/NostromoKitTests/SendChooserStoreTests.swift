// NostromoKit — SendChooserStoreTests.swift
//
// What "Send this screen" shows when asked of the REAL store (`DaemonStore.sendChooserState`), with an
// Act-capable phone, a hosts frame, an opened chat and the chat's own gate frame:
//   * the chat he was in is offered and preselected only when its host AND tag are the open chat's, and
//     only while that chat is still the open one;
//   * a built-in's chat (Fred, Teri, Huey, Mother, Perri) is never offered, even before any focus
//     metadata has loaded; an ordinary tag with no metadata is;
//   * a disconnected host's, a work host's and the primary's chat is not offered;
//   * "no personal Mac" and "the primary takes no pictures" are not stated while the handshake or the
//     host list is still on its way, but are once both are in.

import XCTest
import CryptoKit
@testable import NostromoKit

@MainActor
final class SendChooserStoreTests: XCTestCase {

    private let primaryName = "Sendai"
    private let studio1 = SendTarget(host: "studio", tag: "cody-1")

    private struct Rig {
        let store: DaemonStore
        let transport: ActFakeTransport
        let keyId: String
    }

    private func makeRig(features: Set<String> = ["act", "device_act_images_v1"],
                         link: ConnectionState = .connected, act: Bool = true) throws -> Rig {
        let suite = "SendChooserStoreTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let transport = ActFakeTransport()
        transport.features = features
        transport.stateSubject.send(link)
        transport.connectedSubject.send(link == .connected)
        let key = P256.Signing.PrivateKey()
        let credential = DeviceCredential(token: "tok_test", deviceId: "dev_0000000000000000000000",
                                          serverId: "srv-1", name: "Ada's iPhone")
        let store = DaemonStore(client: transport, cache: nil, chatCache: nil, scopeDefaults: defaults,
                                actKeyStore: SoftwareActKeyStore(key: key), actAuthenticator: FakeAuthenticator(),
                                actCredential: { credential })
        let keyId = ActFingerprint.keyId(key.publicKey.x963Representation)
        let rig = Rig(store: store, transport: transport, keyId: keyId)
        if act { putAtAct(rig) }
        return rig
    }

    private func putAtAct(_ rig: Rig, accepted: [String] = ["studio"]) {
        rig.store.deviceActStore.handle(HostedServerMsg(host: nil, msg: .deviceActState(
            DeviceActStateWire(tier: .act, keyId: rig.keyId, hostsAccepted: accepted,
                               serverTimeMs: ActRig.serverTimeMs, alert: nil))))
    }

    private func feed(_ rig: Rig, _ json: String) async {
        rig.transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await actPump()
    }

    /// A `hosts` frame: each satellite as (name, egress).
    private func hostsFrame(_ hosts: [(String, String)]) -> String {
        let list = hosts.map { #"{"name":"\#($0.0)","egress":"\#($0.1)"}"# }.joined(separator: ",")
        return #"{"type":"hosts","hosts":[\#(list)]}"#
    }

    private func gateFrame(host: String, tag: String) -> String {
        #"{"type":"session_device_gate","tag":"\#(tag)","host":"\#(host)","open":true,"approvals":"open","images":{"max_images":3,"max_image_bytes":1048576,"max_total_bytes":1572864,"max_edge_px":2048}}"#
    }

    /// Opens the chat of `tag` on `host` and brings it live: its snapshot, then its gate (which says the
    /// host takes pictures).
    @discardableResult
    private func openLiveChat(_ rig: Rig, host: String = "studio", tag: String = "cody-1") async -> HostedChatStore {
        let chat = rig.store.hostedChatStore(host: host, tag: tag)
        chat.open()
        await feed(rig, ChatFrames.snapshot(host: host, tag: tag, turns: [ChatFrames.turn("t1")]))
        await feed(rig, gateFrame(host: host, tag: tag))
        return chat
    }

    private func chooser(_ rig: Rig, shown: SendTarget?, refreshing: Bool = false) -> SendChooserState {
        rig.store.sendChooserState(primaryName: primaryName, shown: shown, refreshing: refreshing)
    }

    private func offered(_ state: SendChooserState) -> SendDestination? {
        guard case .destinations(_, let pre) = state else { return nil }
        return pre
    }

    /// A personal satellite "studio" connected, with the chat of `tag` open and live on it.
    private func rigWithLiveChat(tag: String = "cody-1") async throws -> Rig {
        let rig = try makeRig()
        await actPump()
        await feed(rig, hostsFrame([("studio", "personal")]))
        await openLiveChat(rig, tag: tag)
        return rig
    }

    // MARK: - The open chat is offered, and only that one

    func testTheChatHeIsInIsOfferedAndPreselectedOnAConnectedPersonalMac() async throws {
        let rig = try await rigWithLiveChat()

        let state = chooser(rig, shown: studio1)

        XCTAssertEqual(offered(state), SendDestination(host: "studio", tag: "cody-1", label: "cody-1"))
        guard case .destinations(let all, _) = state else { return XCTFail("expected rows, got \(state)") }
        XCTAssertEqual(all.map(\.target), [studio1])
    }

    func testAShownChatOnAnotherHostThanTheOpenChatIsNotOffered() async throws {
        let rig = try makeRig()
        await actPump()
        await feed(rig, hostsFrame([("studio", "personal"), ("kobe", "personal")]))
        putAtAct(rig, accepted: ["studio", "kobe"])
        await openLiveChat(rig, host: "studio", tag: "cody-1")

        XCTAssertNil(offered(chooser(rig, shown: SendTarget(host: "kobe", tag: "cody-1"))))
        XCTAssertNotNil(offered(chooser(rig, shown: studio1)), "sanity: the matching one is offered")
    }

    func testAShownChatWithAnotherTagThanTheOpenChatIsNotOffered() async throws {
        let rig = try await rigWithLiveChat(tag: "cody-1")

        XCTAssertNil(offered(chooser(rig, shown: SendTarget(host: "studio", tag: "cody-2"))))
    }

    func testTheChatMustStillBeOpenWhenTheChooserIsAskedFor() async throws {
        let rig = try await rigWithLiveChat(tag: "cody-1")
        XCTAssertNotNil(offered(chooser(rig, shown: studio1)), "sanity: offered while it is open")

        // He moved to another chat before the chooser opened.
        await openLiveChat(rig, tag: "cody-2")

        XCTAssertNil(offered(chooser(rig, shown: studio1)))
        XCTAssertEqual(chooser(rig, shown: studio1), .empty(.noSessionRunning))
    }

    func testWithNoChatOpenNothingIsOffered() async throws {
        let rig = try makeRig()
        await actPump()
        await feed(rig, hostsFrame([("studio", "personal")]))

        XCTAssertEqual(chooser(rig, shown: studio1), .empty(.noSessionRunning))
    }

    // MARK: - Built-ins, with no focus metadata loaded

    func testABuiltInChatIsNotOfferedEvenBeforeAnyFocusMetadataHasLoaded() async throws {
        for tag in ["fred", "teri", "huey", "mother", "perri"] {
            let rig = try await rigWithLiveChat(tag: tag)

            XCTAssertEqual(chooser(rig, shown: SendTarget(host: "studio", tag: tag)), .empty(.noSessionRunning), tag)
        }
    }

    func testAnOrdinaryTagWithNoFocusMetadataIsOffered() async throws {
        let rig = try await rigWithLiveChat(tag: "my-fred-notes")

        XCTAssertEqual(offered(chooser(rig, shown: SendTarget(host: "studio", tag: "my-fred-notes")))?.tag, "my-fred-notes")
    }

    // MARK: - Hosts and gates that rule it out

    func testADisconnectedHostsChatIsNotOffered() async throws {
        let rig = try makeRig()
        await actPump()
        await feed(rig, hostsFrame([("studio", "personal"), ("kobe", "personal")]))
        await openLiveChat(rig)
        XCTAssertNotNil(offered(chooser(rig, shown: studio1)), "sanity: offered while studio is connected")

        await feed(rig, hostsFrame([("kobe", "personal")]))   // studio dropped off the primary

        XCTAssertNil(offered(chooser(rig, shown: studio1)))
    }

    func testAWorkHostsChatIsNotOffered() async throws {
        let rig = try makeRig()
        await actPump()
        await feed(rig, hostsFrame([("studio", "work")]))
        await openLiveChat(rig)

        XCTAssertNil(offered(chooser(rig, shown: studio1)))
        XCTAssertEqual(chooser(rig, shown: studio1), .empty(.noPersonalMac))
    }

    func testTheChatOfThePrimaryItselfIsNotOffered() async throws {
        let rig = try makeRig()
        await actPump()
        await feed(rig, hostsFrame([("studio", "personal")]))
        let onPrimary = SendTarget(host: primaryName, tag: "cody-1")
        await openLiveChat(rig, host: primaryName, tag: "cody-1")

        XCTAssertNil(offered(chooser(rig, shown: onPrimary)))
    }

    func testAChatWhoseHostTakesNoPicturesYetIsNotOffered() async throws {
        let rig = try makeRig()
        await actPump()
        await feed(rig, hostsFrame([("studio", "personal")]))
        let chat = rig.store.hostedChatStore(host: "studio", tag: "cody-1")
        chat.open()
        await feed(rig, ChatFrames.snapshot(turns: [ChatFrames.turn("t1")]))   // live, but no gate with images

        XCTAssertNil(offered(chooser(rig, shown: studio1)))
    }

    // MARK: - Not stated before the facts are in

    func testBeforeTheHandshakeAndHostListNoPersonalMacIsNotStated() throws {
        let rig = try makeRig(link: .connecting)

        XCTAssertEqual(chooser(rig, shown: nil, refreshing: true), .loading)
        XCTAssertEqual(chooser(rig, shown: nil, refreshing: false), .empty(.noPersonalMac), "stated once the wait is over")
    }

    func testOnceTheHandshakeAndHostListAreInNoPersonalMacIsStatedEvenWhileRefreshing() async throws {
        let rig = try makeRig()
        await actPump()
        await feed(rig, hostsFrame([("k", "work")]))

        XCTAssertEqual(chooser(rig, shown: nil, refreshing: true), .empty(.noPersonalMac))
    }

    func testAHostListThatArrivedBeforeTheHandshakeCompletedStillWaits() async throws {
        let rig = try makeRig(link: .connecting)
        await actPump()
        await feed(rig, hostsFrame([("k", "work")]))

        XCTAssertEqual(chooser(rig, shown: nil, refreshing: true), .loading)
    }

    func testAConnectedPhoneWhoseHostListHasNotArrivedIsStillLoading() async throws {
        let rig = try makeRig()
        await actPump()

        XCTAssertEqual(chooser(rig, shown: nil, refreshing: true), .loading)
    }

    func testAPrimaryThatTakesNoPicturesIsNotStatedUntilTheHostListIsIn() async throws {
        let rig = try makeRig(features: ["act"])
        await actPump()
        XCTAssertEqual(chooser(rig, shown: nil, refreshing: true), .loading)

        await feed(rig, hostsFrame([("studio", "personal")]))

        XCTAssertEqual(chooser(rig, shown: nil, refreshing: true), .empty(.primaryTakesNoPictures))
    }

    func testSendingLockedIsNeverHiddenWhileTheLinkIsComingUp() throws {
        let rig = try makeRig(link: .connecting, act: false)

        XCTAssertEqual(chooser(rig, shown: nil, refreshing: true), .empty(.sendingLocked))
    }
}
