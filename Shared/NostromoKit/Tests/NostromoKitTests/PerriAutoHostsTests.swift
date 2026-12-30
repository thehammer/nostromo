// NostromoKit — PerriAutoHostsTests.swift
//
// Which Macs `DaemonStore` shows an auto-mode line for, and when that line is only last known. What these
// guard: every Mac with a card is listed, work Macs and card-only Macs too, the primary's own first and only
// once; and a Mac that cannot be reached is never shown as on now.

import XCTest
import CryptoKit
@testable import NostromoKit

@MainActor
final class PerriAutoHostsTests: XCTestCase {

    /// The primary's name in its `Welcome`.
    private let primary = "studio"

    private struct Rig {
        let store: DaemonStore
        let transport: ActFakeTransport
    }

    private func makeRig(hosts: [(String, String)] = [("mac-b", "personal")],
                         hostsAccepted: [String] = ["mac-b"]) async throws -> Rig {
        let suite = "PerriAutoHostsTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let cache = ContentCache(url: try actTemporaryDirectory(for: self)
            .appendingPathComponent("content-cache.json"), debounce: 60)
        let transport = ActFakeTransport()
        transport.primaryHostName = primary
        let key = P256.Signing.PrivateKey()
        let credential = DeviceCredential(token: "tok_test", deviceId: "dev_0000000000000000000000",
                                          serverId: "srv-1", name: "Ada's iPhone")
        let store = DaemonStore(client: transport, cache: cache, chatCache: nil, scopeDefaults: defaults,
                                actKeyStore: SoftwareActKeyStore(key: key), actAuthenticator: FakeAuthenticator(),
                                actCredential: { credential })
        store.scenePhaseChanged(to: .active)
        await actPump()
        let rig = Rig(store: store, transport: transport)
        try await feedHosts(rig, hosts)
        transport.frames.send(HostedServerMsg(host: nil, msg: .deviceActState(
            DeviceActStateWire(tier: .act, keyId: ActFingerprint.keyId(key.publicKey.x963Representation),
                               hostsAccepted: hostsAccepted, serverTimeMs: ActRig.serverTimeMs, alert: nil))))
        await actPump()
        return rig
    }

    private func send(_ rig: Rig, _ object: [String: Any]) async throws {
        rig.transport.frames.send(try PerriAutoFixtures.hosted(object))
        await actPump()
    }

    private func feedHosts(_ rig: Rig, _ hosts: [(String, String)]) async throws {
        let list: [[String: Any]] = hosts.map { ["name": $0.0, "egress": $0.1] }
        try await send(rig, ["type": "hosts", "hosts": list])
    }

    private func feedCard(_ rig: Rig, _ host: String, _ entry: String = "personal_on") async throws {
        try await send(rig, try PerriAutoFixtures.frame(entry, host: host))
    }

    private func lines(_ rig: Rig, _ host: String) throws -> [String] {
        try XCTUnwrap(rig.store.perriAutoLine(host: host), "no line for \(host)").lines
            .map { "\($0.kind): \($0.text)" }
    }

    private func controls(_ rig: Rig, _ host: String) throws -> [PerriAutoLineModel.Control] {
        try XCTUnwrap(rig.store.perriAutoLine(host: host), "no line for \(host)").controls
    }

    // MARK: - Which Macs

    func testWithNoCardThereIsNoLine() async throws {
        let rig = try await makeRig()

        XCTAssertEqual(rig.store.perriAutoHosts(primaryName: primary), [])
        XCTAssertNil(rig.store.perriAutoLine(host: "mac-b"))
    }

    func testAWorkMacWhoseOnlyContentIsACardIsListed() async throws {
        let rig = try await makeRig(hosts: [("kobe", "work"), ("lab", "work")])
        try await feedCard(rig, "kobe", "work_on")

        XCTAssertEqual(rig.store.perriAutoHosts(primaryName: primary), ["kobe"])
        XCTAssertEqual(try controls(rig, "kobe"), [.turnOff(isEnabled: true)])
    }

    func testASatelliteKnownOnlyByItsCardIsAmongTheMacs() async throws {
        let rig = try await makeRig(hosts: [])
        try await feedCard(rig, "kobe", "work_on")

        XCTAssertEqual(rig.store.hostEntries(primaryName: primary).map(\.name), [primary, "kobe"])
        XCTAssertEqual(rig.store.perriAutoHosts(primaryName: primary), ["kobe"])
    }

    func testThePrimarysOwnComesFirst() async throws {
        let rig = try await makeRig(hosts: [("air", "personal"), ("mac-b", "personal")])
        try await feedCard(rig, "air")
        try await feedCard(rig, "mac-b")
        try await feedCard(rig, primary)

        let hosts = rig.store.perriAutoHosts(primaryName: primary)

        XCTAssertEqual(hosts.first, primary)
        XCTAssertEqual(hosts.count, 3)
        XCTAssertEqual(Set(hosts), [primary, "air", "mac-b"])
    }

    func testThePrimarysOwnCardNeverAddsASatellite() async throws {
        let rig = try await makeRig(hosts: [])
        try await feedCard(rig, primary)
        let shownName = "Desk"      // what the app calls the primary, not its `Welcome.host`

        XCTAssertEqual(rig.store.hostEntries(primaryName: shownName).map(\.name), [shownName])
        XCTAssertEqual(rig.store.perriAutoHosts(primaryName: shownName), [primary])
        XCTAssertTrue(rig.store.perriAutoIsPrimary(host: primary))
        XCTAssertFalse(rig.store.perriAutoIsPrimary(host: "mac-b"))
    }

    func testTheMacsFollowTheScope() async throws {
        let rig = try await makeRig(hosts: [("mac-b", "personal"), ("kobe", "work")])
        try await feedCard(rig, primary)
        try await feedCard(rig, "mac-b")
        try await feedCard(rig, "kobe", "work_on")
        func shown() -> [String] { rig.store.perriAutoHosts(primaryName: primary) }

        rig.store.selectScope(.work)
        XCTAssertEqual(shown(), ["kobe"])
        rig.store.selectScope(.personal)
        XCTAssertEqual(shown(), [primary, "mac-b"])
        rig.store.selectScope(.host("mac-b"))
        XCTAssertEqual(shown(), ["mac-b"])
        rig.store.selectScope(.all)
        XCTAssertEqual(shown().count, 3)
    }

    // MARK: - Reach and acceptance

    func testThePrimaryAndAConnectedSatelliteAreCurrent() async throws {
        let rig = try await makeRig()
        try await feedCard(rig, primary)
        try await feedCard(rig, "mac-b")

        for host in [primary, "mac-b"] {
            XCTAssertEqual(try XCTUnwrap(rig.store.perriAutoLine(host: host)).lines.first?.kind, .on, host)
            XCTAssertEqual(try controls(rig, host), [.turnOff(isEnabled: true)], host)
        }
    }

    func testASatelliteThePrimaryNoLongerListsIsAway() async throws {
        let rig = try await makeRig()
        try await feedCard(rig, "mac-b")

        try await feedHosts(rig, [])

        XCTAssertEqual(try lines(rig, "mac-b"), ["lastKnown: Auto mode was on when mac-b was last seen",
                                                 "blocked: Turn it off at mac-b"])
        XCTAssertEqual(try controls(rig, "mac-b"), [])
    }

    func testWithThePhonesLinkDownEveryMacIsAway() async throws {
        let rig = try await makeRig()
        try await feedCard(rig, primary)
        try await feedCard(rig, "mac-b")

        rig.transport.connectedSubject.send(false)
        await actPump()

        for host in [primary, "mac-b"] {
            XCTAssertEqual(try lines(rig, host), ["lastKnown: Auto mode was on when \(host) was last seen",
                                                  "blocked: Turn it off at \(host)"], host)
            XCTAssertEqual(try controls(rig, host), [], host)
        }
    }

    func testKeepOnIsOfferedOnlyByAMacThatAcceptedThisPhone() async throws {
        let accepted = try await makeRig()
        try await feedCard(accepted, "mac-b", "personal_reconfirm_due")
        XCTAssertEqual(try controls(accepted, "mac-b"), [.keepOn(isEnabled: true), .turnOff(isEnabled: true)])

        let refused = try await makeRig(hostsAccepted: [])
        try await feedCard(refused, "mac-b", "personal_reconfirm_due")
        XCTAssertEqual(try controls(refused, "mac-b"), [.turnOff(isEnabled: true)])
    }

    func testAWipeForgetsEveryCard() async throws {
        let rig = try await makeRig()
        try await feedCard(rig, "mac-b")

        rig.store.wipeAll()

        XCTAssertTrue(rig.store.perriAutoStore.cards.isEmpty)
        XCTAssertEqual(rig.store.perriAutoHosts(primaryName: primary), [])
        XCTAssertNil(rig.store.perriAutoLine(host: "mac-b"))
    }
}
