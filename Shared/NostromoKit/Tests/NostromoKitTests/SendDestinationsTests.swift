// NostromoKit — SendDestinationsTests.swift
//
// Where a screenshot may be sent, and what is remembered of a send (phone-send-screen, part 3).
//   * the list: only alive sessions on connected personal satellites, never the primary's, none
//     without Act or the primary's picture feature; the last-messaged session first, then the
//     Sessions list's own order;
//   * the default: last messaged, else the open chat, else none, and only a session that is in the list;
//   * what is remembered: host and tag only, never text; a message reaching Queued or Delivered sets
//     it; one still sending or Not sent does not; re-opening a chat whose old message was delivered
//     does not overwrite a more recent target; a wipe clears it.

import XCTest
import CryptoKit
import LocalAuthentication
@testable import NostromoKit

@MainActor
final class SendDestinationsTests: XCTestCase {

    private let now = Date(timeIntervalSince1970: 1_800_000_000)

    private func entry(_ name: String, _ egress: HostEgress, primary: Bool = false, connected: Bool = true) -> HostEntry {
        HostEntry(name: name, egress: egress, isPrimary: primary, connected: connected, lastSeen: nil)
    }

    private var hosts: [HostEntry] {
        [entry("Sendai", .personal, primary: true), entry("studio", .personal), entry("tokyo", .personal),
         entry("kobe", .work), entry("away", .personal, connected: false)]
    }

    private func focus(_ tag: String) -> FocusMeta {
        FocusMeta(tag: tag, displayName: "Cody", agentName: "cody", projectName: nil, org: nil,
                  isBuiltIn: false, sessionSummary: nil)
    }

    private func session(_ tag: String, alive: Bool = true) -> SessionInfo {
        SessionInfo(tag: tag, agentName: "cody", viewName: "view", sessionId: nil, alive: alive,
                    remoteControl: false, state: .idle, stopReason: nil, mcpBridgeConnected: nil)
    }

    private func sections(_ focuses: [String: [FocusMeta]], sessions: [String: [String: SessionInfo]],
                          primary: [FocusMeta] = [], primarySessions: [String: SessionInfo] = [:]) -> [FocusHostSection] {
        HostedFocuses.sections(
            primaryFocuses: primary, primarySessions: primarySessions, primaryPR: { _ in (nil, nil) },
            hostedFocuses: focuses, hostedSessions: sessions.mapValues { Array($0.values) }, hostedPerri: [:],
            hosts: hosts, scope: .all, now: now)
    }

    private func list(_ sections: [FocusHostSection], canAct: Bool = true, images: Bool = true,
                      lastSent: SendTarget? = nil) -> [SendDestination] {
        SendDestinations.list(sections: sections, canAct: canAct, primaryServesImages: images, lastSent: lastSent)
    }

    private func standard() -> [FocusHostSection] {
        sections(
            ["studio": [focus("cody-1"), focus("cody-2"), focus("cody-dead"), focus("cody-nosession")],
             "tokyo": [focus("cody-3")],
             "kobe": [focus("cody-work")],
             "away": [focus("cody-away")]],
            sessions: ["studio": ["cody-1": session("cody-1"), "cody-2": session("cody-2"),
                                  "cody-dead": session("cody-dead", alive: false)],
                       "tokyo": ["cody-3": session("cody-3")],
                       "kobe": ["cody-work": session("cody-work")],
                       "away": ["cody-away": session("cody-away")]],
            primary: [focus("p1")], primarySessions: ["p1": session("p1")])
    }

    private func targets(_ destinations: [SendDestination]) -> [SendTarget] { destinations.map(\.target) }

    // MARK: - The list

    func testOnlyAliveSessionsOnConnectedPersonalSatellitesAreOffered() {
        let all = targets(list(standard()))
        XCTAssertEqual(Set(all), [SendTarget(host: "studio", tag: "cody-1"), SendTarget(host: "studio", tag: "cody-2"),
                                  SendTarget(host: "tokyo", tag: "cody-3")])
    }

    func testThePrimarysSessionsAWorkMacsAndADisconnectedMacsAreNeverOffered() {
        let hostsOffered = Set(list(standard()).map(\.host))
        XCTAssertFalse(hostsOffered.contains("Sendai"))
        XCTAssertFalse(hostsOffered.contains("kobe"))
        XCTAssertFalse(hostsOffered.contains("away"))
    }

    func testNothingIsOfferedWithoutActOrWithoutThePrimarysPictureFeature() {
        XCTAssertTrue(list(standard(), canAct: false).isEmpty)
        XCTAssertTrue(list(standard(), images: false).isEmpty)
    }

    func testTheListFollowsTheSessionsListsOrderWhenNothingWasSentTo() {
        let sections = standard()
        var expected: [SendTarget] = []
        for section in sections where ["studio", "tokyo"].contains(section.host.name) {
            for case .focus(let meta, _, _, _) in section.rows
            where section.sessions[meta.tag]?.alive == true {
                expected.append(SendTarget(host: section.host.name, tag: meta.tag))
            }
        }
        XCTAssertEqual(expected.count, 3)
        XCTAssertEqual(targets(list(sections)), expected)
    }

    func testTheLastMessagedSessionComesFirstAndTheRestKeepTheirOrder() {
        let sections = standard()
        let plain = targets(list(sections))
        let last = try! XCTUnwrap(plain.last)

        let ordered = targets(list(sections, lastSent: last))

        XCTAssertEqual(ordered.first, last)
        XCTAssertEqual(Array(ordered.dropFirst()), Array(plain.dropLast()))
    }

    func testALastSentSessionThatIsNotInTheListChangesNothing() {
        let plain = list(standard())
        XCTAssertEqual(list(standard(), lastSent: SendTarget(host: "studio", tag: "cody-dead")), plain)
        XCTAssertEqual(list(standard(), lastSent: SendTarget(host: "kobe", tag: "cody-work")), plain)
    }

    func testEachDestinationIsLabelledAsTheSessionsListShowsIt() {
        let sections = standard()
        for destination in list(sections) {
            let section = sections.first { $0.host.name == destination.host }
            let label = section?.rows.compactMap { row -> String? in
                if case let .focus(meta, label, _, _) = row, meta.tag == destination.tag { return label }
                return nil
            }.first
            XCTAssertEqual(destination.label, label)
        }
    }

    // MARK: - The default

    func testTheDefaultIsTheLastMessagedSessionElseTheOpenChatElseNone() {
        let all = list(standard())
        let a = all[0].target, b = all[1].target

        XCTAssertEqual(SendDestinations.defaultDestination(in: all, lastSent: b, openChat: a)?.target, b)
        XCTAssertEqual(SendDestinations.defaultDestination(in: all, lastSent: nil, openChat: a)?.target, a)
        XCTAssertNil(SendDestinations.defaultDestination(in: all, lastSent: nil, openChat: nil))
    }

    func testALastSentTargetOutsideTheListIsNotUsedAsTheDefault() {
        let all = list(standard())
        let open = all[1].target
        let stale = SendTarget(host: "studio", tag: "cody-dead")

        XCTAssertEqual(SendDestinations.defaultDestination(in: all, lastSent: stale, openChat: open)?.target, open)
        XCTAssertNil(SendDestinations.defaultDestination(in: all, lastSent: stale, openChat: stale))
    }

    func testTheOpenChatIsNotTheDefaultWhenItIsNotInTheList() {
        let all = list(standard())
        XCTAssertNil(SendDestinations.defaultDestination(
            in: all, lastSent: nil, openChat: SendTarget(host: "Sendai", tag: "p1")))
    }

    // MARK: - What is remembered: host and tag only

    func testTheLastSendIsStoredAsHostAndTagAndNothingElse() throws {
        let suite = "SendDestinationsTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }

        LastSendStore.save(SendTarget(host: "studio", tag: "cody-1"), to: defaults)

        let written = try XCTUnwrap(defaults.persistentDomain(forName: suite))
        XCTAssertEqual(written.count, 2)
        XCTAssertEqual(Set(written.values.compactMap { $0 as? String }), ["studio", "cody-1"])
        XCTAssertEqual(LastSendStore.load(from: defaults), SendTarget(host: "studio", tag: "cody-1"))

        LastSendStore.clear(from: defaults)
        XCTAssertNil(LastSendStore.load(from: defaults))
        XCTAssertTrue((defaults.persistentDomain(forName: suite) ?? [:]).isEmpty)
    }

    // MARK: - SendReach

    private func message(_ id: String, _ state: SendState) -> OutgoingMessage {
        let rig = ActRigHolder.rig
        let envelope = try! rig.client.signSend(host: "studio", tag: "cody-1", text: "words", signer: rig.ownSigner)
        return OutgoingMessage(id: id, text: "words", tappedAt: ContinuousClock.now, envelope: envelope,
                               state: state, transmitted: true, inDoubt: false)
    }

    func testAMessageReachingQueuedOrDeliveredIsNoticedOnceAndASendingOrNotSentOneIsNot() {
        var reach = SendReach()
        XCTAssertFalse(reach.reached([message("m1", .sending)]))
        XCTAssertFalse(reach.reached([message("m1", .notSent(.rateLimited))]))
        XCTAssertTrue(reach.reached([message("m1", .queued)]))
        XCTAssertFalse(reach.reached([message("m1", .delivered)]), "the same message is not news twice")
        XCTAssertTrue(reach.reached([message("m1", .delivered), message("m2", .delivered)]))
    }

    func testMessagesAlreadyDeliveredWhenTheChatIsFirstWatchedAreNotNews() {
        var reach = SendReach(existing: [message("old", .delivered)])
        XCTAssertFalse(reach.reached([message("old", .delivered)]))
        XCTAssertTrue(reach.reached([message("old", .delivered), message("new", .queued)]))
    }
}

/// One signing rig shared by the message builders above.
@MainActor
private enum ActRigHolder { static let rig = ActRig() }

// MARK: - The store

@MainActor
final class SendDestinationsStoreTests: XCTestCase {

    private struct Rig {
        let store: DaemonStore
        let transport: ActFakeTransport
        let defaults: UserDefaults
        let suite: String
    }

    private func makeRig(suite existing: String? = nil) async throws -> Rig {
        let directory = try actTemporaryDirectory(for: self)
        let suite = existing ?? "SendDestinationsStoreTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        if existing == nil {
            addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        }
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
        return Rig(store: store, transport: transport, defaults: defaults, suite: suite)
    }

    /// Opens `tag` on studio, marks its chat current and sends one message; returns its id.
    private func send(_ rig: Rig, tag: String, text: String = "hello") async throws -> (HostedChatActions, String) {
        let actions = rig.store.hostedChatActions(host: "studio", tag: tag)
        actions.update(chatCurrent: true, gateOpen: true)
        XCTAssertEqual(actions.send(text: text), .started)
        await actEventually("the message appears in \(tag)") { !actions.messages.isEmpty }
        return (actions, try XCTUnwrap(actions.messages.last?.id))
    }

    private func result(_ rig: Rig, _ id: String, _ state: ActResultState, reason: ActRefusalReason? = nil) async {
        rig.transport.frames.send(actResultFrame(id, state, reason: reason))
        await actPump()
    }

    func testAMessageStillSendingDoesNotMakeItTheLastSession() async throws {
        let rig = try await makeRig()
        _ = try await send(rig, tag: "cody-1")
        XCTAssertNil(rig.store.lastSentTarget)
        XCTAssertNil(LastSendStore.load(from: rig.defaults))
    }

    func testAMessageThatIsNotSentDoesNotMakeItTheLastSession() async throws {
        let rig = try await makeRig()
        let (_, id) = try await send(rig, tag: "cody-1")
        await result(rig, id, .refused, reason: .rateLimited)
        XCTAssertNil(rig.store.lastSentTarget)
        XCTAssertNil(LastSendStore.load(from: rig.defaults))
    }

    func testAQueuedMessageMakesItTheLastSessionAndWritesHostAndTagOnly() async throws {
        let rig = try await makeRig()
        let (_, id) = try await send(rig, tag: "cody-1", text: "secret words")
        await result(rig, id, .queued)

        XCTAssertEqual(rig.store.lastSentTarget, SendTarget(host: "studio", tag: "cody-1"))
        XCTAssertEqual(LastSendStore.load(from: rig.defaults), SendTarget(host: "studio", tag: "cody-1"))
        let written = try XCTUnwrap(rig.defaults.persistentDomain(forName: rig.suite))
        XCTAssertEqual(Set(written.values.compactMap { $0 as? String }), ["studio", "cody-1"])
        XCTAssertFalse(written.values.contains { "\($0)".contains("secret") }, "the text is never stored")
    }

    func testADeliveredMessageMakesItTheLastSession() async throws {
        let rig = try await makeRig()
        let (_, id) = try await send(rig, tag: "cody-2")
        await result(rig, id, .delivered)
        XCTAssertEqual(rig.store.lastSentTarget, SendTarget(host: "studio", tag: "cody-2"))
    }

    func testReopeningAChatWhoseOldMessageWasDeliveredDoesNotOverwriteAMoreRecentTarget() async throws {
        let rig = try await makeRig()
        let (_, first) = try await send(rig, tag: "cody-1")
        await result(rig, first, .delivered)
        let (_, second) = try await send(rig, tag: "cody-2")
        await result(rig, second, .delivered)
        XCTAssertEqual(rig.store.lastSentTarget, SendTarget(host: "studio", tag: "cody-2"))

        let back = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        await actSettle()

        XCTAssertEqual(back.messages.first?.state, .delivered)
        XCTAssertEqual(rig.store.lastSentTarget, SendTarget(host: "studio", tag: "cody-2"))
        XCTAssertEqual(LastSendStore.load(from: rig.defaults), SendTarget(host: "studio", tag: "cody-2"))
    }

    func testTheLastSessionSurvivesARestartOfTheStore() async throws {
        let rig = try await makeRig()
        let (_, id) = try await send(rig, tag: "cody-1")
        await result(rig, id, .delivered)

        let again = try await makeRig(suite: rig.suite)
        XCTAssertEqual(again.store.lastSentTarget, SendTarget(host: "studio", tag: "cody-1"))
    }

    func testWipingForgetsTheLastSession() async throws {
        let rig = try await makeRig()
        let (_, id) = try await send(rig, tag: "cody-1")
        await result(rig, id, .delivered)
        XCTAssertNotNil(rig.store.lastSentTarget)

        rig.store.wipeAll()

        XCTAssertNil(rig.store.lastSentTarget)
        XCTAssertNil(LastSendStore.load(from: rig.defaults))
    }

    func testTheOpenChatIsReportedAsATargetOnlyOnceOneIsOpen() async throws {
        let rig = try await makeRig()
        XCTAssertNil(rig.store.openChatTarget)
        _ = rig.store.hostedChatActions(host: "studio", tag: "cody-1")
        XCTAssertEqual(rig.store.openChatTarget, SendTarget(host: "studio", tag: "cody-1"))
    }

    func testWithoutThePrimarysPictureFeatureNothingIsAvailableOrOffered() async throws {
        let rig = try await makeRig()
        XCTAssertFalse(rig.store.screenshotActAvailable(primaryName: "Sendai"))
        XCTAssertTrue(rig.store.sendDestinations(primaryName: "Sendai").isEmpty)
    }
}
