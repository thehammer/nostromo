import XCTest
import AppKit
import NostromoKit

// The order is this Mac's preference and nobody else's: it never reaches the daemon, the wire, the MCP tools or
// `focuses.json`. (That no daemon, wire or MCP source names the store or its key is a source scan:
// tests/state_path_policy/test_focus_order_privacy.py, which also runs on a Rust-only change.)

final class FocusListPrivacyTests: XCTestCase {

    private typealias V = FocusListViewFixtures

    // FL1a-12
    func testMovesChangeNothingTheDaemonSeesAndWriteOnlyTheOneDefaultsKey() throws {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("FocusListPrivacyTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        let file = dir.appendingPathComponent("focuses.json")
        let focusStore = FocusStore(storageURL: file)
        for focus in V.all where !focus.isBuiltIn { focusStore.add(focus) }

        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let wireBefore = try encoder.encode(focusStore.wireProjection())
        let fileBefore = try Data(contentsOf: file)
        let key = FocusListOrganizationStore.byRepoKey
        let standardBefore = UserDefaults.standard.data(forKey: key)

        let (defaults, suite) = focusListDefaults()
        let organization = FocusListOrganizationStore(defaults: defaults)
        let rig = makeFocusListRig(store: organization, focuses: focusStore.focuses)
        rig.tabBar.focusStore = focusStore

        XCTAssertTrue(rig.tabBar.moveFocusRow(id: "n-1", by: 1))
        XCTAssertTrue(rig.tabBar.moveFocusRow(id: "np-a", by: 1))
        XCTAssertTrue(rig.tabBar.moveFocusRow(id: "solo", by: -1))
        organization.moveRepoGroup(org: "Carefeed", repo: "Zed", toIndex: 0)
        let expected = ["np-b", "np-a", "z-1", "z-2", "solo", "n-2", "n-1", "n-3"]
        waitUntil("precondition: the moves happened, shows \(rig.order)") { rig.order == expected }
        flushMain()

        XCTAssertEqual(try encoder.encode(focusStore.wireProjection()), wireBefore, "the registry push is unchanged")
        XCTAssertEqual(try Data(contentsOf: file), fileBefore, "focuses.json is byte for byte the same")
        XCTAssertEqual(defaults.persistentDomain(forName: suite).map { Array($0.keys) }, [key])
        XCTAssertEqual(UserDefaults.standard.data(forKey: key), standardBefore,
                       "an injected store writes nowhere else")
    }
}
