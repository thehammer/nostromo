// NostromoKit — ChangesStoreTests.swift
//
// `DaemonStore` and the Changes tab: what it sends and when, which Mac's list a frame belongs to, and
// where tapping an owner goes. A fake transport, the real frames' shape, a fixed clock.

#if !os(tvOS) && !os(watchOS)
import XCTest
import SwiftUI
@testable import NostromoKit

private typealias F = ChangesFixtures

@MainActor
final class ChangesStoreTests: XCTestCase {

    // MARK: - Helpers

    private func makeStore(features: Set<String> = ["changes_device_v1"], primaryHost: String? = nil,
                           cache: ContentCache? = nil,
                           active: Bool = true) async throws -> (DaemonStore, ActFakeTransport) {
        let suite = "ChangesStoreTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let transport = ActFakeTransport()
        transport.features = features
        transport.primaryHostName = primaryHost
        let store = DaemonStore(client: transport, cache: cache, chatCache: nil, scopeDefaults: defaults,
                                now: { ChangesFixtures.now })
        await actPump()
        await deliver(#"{"type":"welcome","protocol_version":1,"daemon_pid":1}"#, transport)
        if active { store.scenePhaseChanged(to: .active) }
        await actPump()
        return (store, transport)
    }

    private func deliver(_ json: String, _ transport: ActFakeTransport) async {
        transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await actPump()
    }

    private func setLink(_ up: Bool, _ transport: ActFakeTransport) async {
        transport.connectedSubject.send(up)
        await actPump()
    }

    private func watches(_ transport: ActFakeTransport) -> [String] {
        transport.sends("changes_watch").map {
            "visible \($0["visible"] as? Bool ?? false), refresh \($0["refresh"] as? Bool ?? false)"
        }
    }

    private let look = "visible true, refresh false"
    private let stop = "visible false, refresh false"
    private let check = "visible true, refresh true"

    private func row(_ number: Int, owner tag: String? = nil) -> String {
        let owner = tag.map { #"{"kind":"linked","tag":"\#($0)","name":"Cody","via":"linked"}"# }
            ?? #"{"kind":"unknown"}"#
        return #"{"repo":"example-org/app","number":\#(number),"url":"https://github.com/example-org/app/pull/\#(number)","title":"Change \#(number)","updated_at":"2026-11-14T21:00:00Z","group":"waiting","lifecycle":"open","owner":\#(owner)}"#
    }

    private func changes(host: String? = nil, rows: [String] = [], gate: String = "open",
                         checkedAt: String = "2026-11-14T21:59:00Z") -> String {
        let hostKey = host.map { #","host":"\#($0)""# } ?? ""
        return #"{"type":"changes_device_state"\#(hostKey),"gate":"\#(gate)","token":"ok","checked_at":"\#(checkedAt)","rows":[\#(rows.joined(separator: ","))]}"#
    }

    private func hosts(_ entries: [(String, String)]) -> String {
        let list = entries.map { #"{"name":"\#($0.0)","egress":"\#($0.1)"}"# }.joined(separator: ",")
        return #"{"type":"hosts","hosts":[\#(list)]}"#
    }

    private func focuses(_ tags: [String], host: String? = nil) -> String {
        let hostKey = host.map { #","host":"\#($0)""# } ?? ""
        let list = tags.map { #"{"tag":"\#($0)","display_name":"\#($0)","agent_name":"cody","is_built_in":false}"# }
            .joined(separator: ",")
        let type = host == nil ? "focus_list_resp" : "focus_registry_updated"
        return #"{"type":"\#(type)"\#(hostKey),"focuses":[\#(list)]}"#
    }

    private func screen(_ store: DaemonStore, now: Date = ChangesFixtures.now) -> ChangesScreenModel {
        store.changesScreen(primaryName: "studio", now: now, timeZone: F.chicago)
    }

    private func rows(_ store: DaemonStore) -> [ChangesRowModel] { screen(store).groups.flatMap(\.rows) }

    // MARK: - What is sent

    func testNothingIsSentWhileAnotherTabIsShowing() async throws {
        let (store, transport) = try await makeStore()

        await deliver(changes(rows: [row(1)]), transport)
        store.refreshChanges()
        store.scenePhaseChanged(to: .background)
        store.scenePhaseChanged(to: .active)
        await setLink(false, transport)
        await setLink(true, transport)

        XCTAssertEqual(watches(transport), [])
    }

    func testShowingTheTabLooksAndLeavingItStops() async throws {
        let (store, transport) = try await makeStore()

        store.changesTabShown(true)
        await actPump()
        XCTAssertEqual(watches(transport), [look])

        store.changesTabShown(false)
        await actPump()
        XCTAssertEqual(watches(transport), [look, stop])
    }

    func testAnAppThatIsNotActiveDoesNotLook() async throws {
        let (store, transport) = try await makeStore(active: false)

        store.changesTabShown(true)
        await actPump()
        XCTAssertEqual(watches(transport), [])

        store.scenePhaseChanged(to: .active)
        await actPump()
        store.scenePhaseChanged(to: .background)
        await actPump()
        store.scenePhaseChanged(to: .active)
        await actPump()
        XCTAssertEqual(watches(transport), [look, stop, look])
    }

    func testAMacWithoutTheFeatureIsSentNothing() async throws {
        let (store, transport) = try await makeStore(features: ["act"])

        store.changesTabShown(true)
        store.refreshChanges()
        await actPump()

        XCTAssertEqual(watches(transport), [])
    }

    func testAReconnectLooksAgain() async throws {
        let (store, transport) = try await makeStore()
        store.changesTabShown(true)
        await actPump()

        await setLink(false, transport)
        XCTAssertEqual(watches(transport), [look])
        await setLink(true, transport)
        XCTAssertEqual(watches(transport), [look, look])
    }

    func testRefreshAsksForACheck() async throws {
        let (store, transport) = try await makeStore()
        store.changesTabShown(true)
        await actPump()

        store.refreshChanges()
        await actPump()

        XCTAssertEqual(watches(transport), [look, check])
    }

    func testALookIsShownAsCheckingUntilTheMacsNewCheckArrives() async throws {
        let (store, transport) = try await makeStore()
        await deliver(changes(checkedAt: "2026-11-14T21:59:00Z"), transport)
        let later = F.now.addingTimeInterval(5)
        XCTAssertEqual(screen(store, now: later).checkedLine, "Checked 1 min ago")

        store.changesTabShown(true)
        await actPump()
        XCTAssertEqual(screen(store, now: later).checkedLine, "Checking…")

        await deliver(changes(checkedAt: "2026-11-14T22:00:03Z"), transport)
        XCTAssertEqual(screen(store, now: later).checkedLine, "Checked 2 s ago")
    }

    // MARK: - Which Mac a frame belongs to

    func testFramesAreKeptPerMacAndThePairedMacsIsUnderTheEmptyName() async throws {
        let (store, transport) = try await makeStore(primaryHost: "studio")

        await deliver(changes(rows: [row(1)]), transport)
        XCTAssertEqual(store.changesStates[""]?.rows.map(\.pr.number), [1])
        await deliver(changes(host: "studio", rows: [row(2)]), transport)
        await deliver(changes(host: "attic", rows: [row(3)]), transport)

        XCTAssertEqual(store.changesStates.keys.sorted(), ["", "attic"])
        XCTAssertEqual(store.changesStates[""]?.rows.map(\.pr.number), [2])
        XCTAssertEqual(store.changesStates["attic"]?.rows.map(\.pr.number), [3])
    }

    func testUnpairingForgetsEveryMacsList() async throws {
        let (store, transport) = try await makeStore()
        await deliver(changes(rows: [row(1)]), transport)
        await deliver(changes(host: "attic", rows: [row(2)]), transport)

        store.wipeAll()
        await deliver(changes(rows: [row(3)]), transport)

        XCTAssertEqual(store.changesStates, [:])
        XCTAssertEqual(rows(store), [])
    }

    // MARK: - The screen

    func testThePairedMacAndTheSatellitesMakeOneList() async throws {
        let (store, transport) = try await makeStore()
        await deliver(hosts([("attic", "personal"), ("den", "personal")]), transport)
        await deliver(changes(rows: [row(1)]), transport)
        await deliver(changes(host: "attic", rows: [row(2)]), transport)

        XCTAssertEqual(rows(store).map(\.row.number).sorted(), [1, 2])
        XCTAssertTrue(rows(store).allSatisfy { $0.lastKnownText == nil })
        XCTAssertEqual(screen(store).notes, ["den needs updating to show PRs here"])
    }

    func testASatelliteTheRosterNoLongerNamesIsShownAsLastKnown() async throws {
        let (store, transport) = try await makeStore()
        await deliver(changes(host: "barn", rows: [row(4)]), transport)

        XCTAssertEqual(rows(store).map(\.row.number), [4])
        XCTAssertNotNil(rows(store).first?.lastKnownText)
    }

    func testAWorkSatellitesRowsAreNeverShownWhateverItSends() async throws {
        let (store, transport) = try await makeStore()
        await deliver(hosts([("office", "work")]), transport)
        await deliver(changes(rows: [row(1)]), transport)
        await deliver(changes(host: "office", rows: [row(2)]), transport)

        XCTAssertEqual(rows(store).map(\.row.number), [1])
        XCTAssertEqual(screen(store).notes, ["PRs on office stay there"])
    }

    func testAPairedMacWithoutTheFeatureNeedsUpdating() async throws {
        let (store, _) = try await makeStore(features: ["act"])

        XCTAssertEqual(screen(store).empty, .needsUpdate("This Mac"))
    }

    func testADroppedLinkSaysNotConnected() async throws {
        let (store, transport) = try await makeStore()

        await setLink(false, transport)

        XCTAssertEqual(screen(store).empty, .notConnected)
    }

    func testAQuietReconnectStillLooksConnected() async throws {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("ChangesStoreTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: directory) }
        let cache = ContentCache(url: directory.appendingPathComponent("content-cache.json"), debounce: 60,
                                 now: { ChangesFixtures.now })
        let (store, transport) = try await makeStore(cache: cache)
        await deliver(changes(rows: [row(1)]), transport)

        transport.quietSubject.send(true)
        await actPump()
        await setLink(false, transport)

        XCTAssertEqual(rows(store).map(\.row.number), [1])
        XCTAssertNil(rows(store).first?.lastKnownText)
    }

    // MARK: - Tapping an owner

    func testTheSameTagOnTwoMacsOpensOnTheMacTheRowCameFrom() async throws {
        let (store, transport) = try await makeStore()
        await deliver(hosts([("attic", "personal")]), transport)
        await deliver(focuses(["cody-1"]), transport)
        await deliver(focuses(["cody-1"], host: "attic"), transport)
        await deliver(changes(rows: [row(1, owner: "cody-1")]), transport)
        await deliver(changes(host: "attic", rows: [row(2, owner: "cody-1")]), transport)

        let targets = rows(store).sorted { $0.row.number < $1.row.number }.compactMap(\.ownerTarget)
        XCTAssertEqual(targets.map(\.host), [nil, "attic"])
        XCTAssertEqual(targets.map { store.changesOwnerTap($0) },
                       [.open(host: nil, tag: "cody-1"), .open(host: "attic", tag: "cody-1")])
    }

    func testASessionThatIsGoneSaysSoAndNamesItsMac() async throws {
        let (store, transport) = try await makeStore()
        await deliver(hosts([("attic", "personal")]), transport)
        await deliver(focuses(["blog-1"]), transport)
        await deliver(focuses(["cody-1"], host: "attic"), transport)

        func tap(_ host: String?, _ tag: String) -> ChangesOwnerTap {
            store.changesOwnerTap(ChangesOwnerTarget(host: host, tag: tag, name: "Cody"))
        }
        XCTAssertEqual(tap("attic", "blog-1"), .gone("That session is no longer on attic"))
        XCTAssertEqual(tap(nil, "cody-1"), .gone("That session is no longer on This Mac"))
    }
}
#endif
