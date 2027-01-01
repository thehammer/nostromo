import XCTest
import AppKit
import NostromoKit

// The order is this Mac's preference and nobody else's: it never reaches the daemon, the wire, the MCP tools or
// `focuses.json`.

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

    // FL1a-12
    func testNoDaemonWireOrMCPSourceKnowsAboutTheOrganisation() throws {
        // …/macOS/NostromoTests/FocusListPrivacyTests.swift -> the repo root
        let root = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let forbidden = ["FocusListOrganizationStore", "nostromo.sidebar.organization"]

        func files(under path: String, where include: (URL) -> Bool) throws -> [URL] {
            let directory = root.appendingPathComponent(path)
            let enumerator = try XCTUnwrap(FileManager.default.enumerator(at: directory, includingPropertiesForKeys: [.isRegularFileKey]))
            return enumerator.compactMap { $0 as? URL }.filter {
                (try? $0.resourceValues(forKeys: [.isRegularFileKey]).isRegularFile) == true && include($0)
            }
        }

        let daemon = try files(under: "src") { _ in true }   // the daemon, and the MCP tool definitions
        let kit = try files(under: "Shared/NostromoKit/Sources") { $0.pathExtension == "swift" }
        let macWire = try files(under: "macOS/Nostromo") {
            $0.lastPathComponent.hasPrefix("NostromodClient") || $0.lastPathComponent.hasPrefix("Daemon")
        }
        XCTAssertTrue(daemon.contains { $0.path.hasSuffix("src/mcp/tools/mod.rs") }, "the scan sees the MCP tools")
        XCTAssertTrue(macWire.contains { $0.lastPathComponent == "NostromodClient.swift" }, "and the daemon client")
        XCTAssertFalse(kit.isEmpty)

        let store = try String(contentsOf: root.appendingPathComponent("macOS/Nostromo/UI/FocusListOrganizationStore.swift"),
                               encoding: .utf8)
        for word in forbidden { XCTAssertTrue(store.contains(word), "control: the scan looks for the right words (\(word))") }

        for url in daemon + kit + macWire {
            guard let text = try? String(contentsOf: url, encoding: .utf8) else { continue }
            for word in forbidden {
                XCTAssertFalse(text.contains(word), "\(url.path.dropFirst(root.path.count + 1)) references \(word)")
            }
        }
    }
}
