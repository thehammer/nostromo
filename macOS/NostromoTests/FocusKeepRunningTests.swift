import XCTest
import Combine
import NostromoKit

// "Keep Session Running": a per-focus opt-out the Mac keeps on disk and tells the daemon about in the
// schema-2 focus registry push (each non-built-in focus's folder, and `keep_running:false` when opted out).
//
// Every FocusStore here is a throwaway file. The wire is read off a real socket against `FakeDaemon`.

final class FocusKeepRunningTests: XCTestCase {

    private var dir: URL!
    private var daemon: FakeDaemon?
    private var client: NostromodClient?

    override func setUpWithError() throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("keeprunning-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    override func tearDown() {
        client = nil
        daemon?.stop()
        daemon = nil
        try? FileManager.default.removeItem(at: dir)
        super.tearDown()
    }

    // MARK: Fixtures

    private var storageURL: URL { dir.appendingPathComponent("focuses.json") }

    private func makeStore() -> FocusStore { FocusStore(storageURL: storageURL) }

    private func projectFocus(id: String = "11111111-0000-0000-0000-000000000001",
                              path: String = "/Users/x/Code/nostromo") -> Focus {
        Focus(id: id, agentTag: "cody", projectPath: path, isBuiltIn: false)
    }

    private func noCodebaseFocus(id: String = "22222222-0000-0000-0000-000000000002",
                                 folder: String? = "/Users/x/.nostromo/focus-folders/AAAA") -> Focus {
        var f = Focus(id: id, agentTag: "claudia", projectPath: nil, isBuiltIn: false)
        f.noCodebase = true
        f.workingDirectory = folder
        return f
    }

    private func wire(_ store: FocusStore, tag: String) throws -> NostromodClient.FocusMetaWire {
        try XCTUnwrap(store.wireProjection().first { $0.tag == tag }, "no \(tag) in the registry projection")
    }

    // MARK: Persistence

    func testANewFocusIsKeptRunning() {
        XCTAssertTrue(projectFocus().keepRunning)
    }

    func testKeepRunningSurvivesSaveAndReload() {
        let store = makeStore()
        let f = projectFocus()
        store.add(f)
        store.setKeepRunning(false, for: f.id)

        let reloaded = makeStore()
        XCTAssertEqual(reloaded.focuses.first { $0.id == f.id }?.keepRunning, false)

        reloaded.setKeepRunning(true, for: f.id)
        XCTAssertEqual(makeStore().focuses.first { $0.id == f.id }?.keepRunning, true)
    }

    func testAFocusesFileWrittenBeforeTheOptOutExistedLoadsAsKeptRunning() throws {
        let old = """
        [{"id":"33333333-0000-0000-0000-000000000003","agentTag":"cody","projectPath":"/Users/x/Code/old",
          "isBuiltIn":false,"quickActions":[]}]
        """
        try Data(old.utf8).write(to: storageURL)

        let loaded = try XCTUnwrap(makeStore().focuses.first { $0.id == "33333333-0000-0000-0000-000000000003" },
                                   "the old focus still loads")
        XCTAssertTrue(loaded.keepRunning)
    }

    func testOptingOutOneFocusLeavesTheOthersKept() {
        let store = makeStore()
        let a = projectFocus(id: "11111111-0000-0000-0000-00000000000A")
        let b = projectFocus(id: "11111111-0000-0000-0000-00000000000B", path: "/Users/x/Code/other")
        store.add(a); store.add(b)
        store.setKeepRunning(false, for: a.id)
        XCTAssertEqual(store.focuses.first { $0.id == a.id }?.keepRunning, false)
        XCTAssertEqual(store.focuses.first { $0.id == b.id }?.keepRunning, true)
    }

    func testBuiltInFocusesCannotBeOptedOut() throws {
        let store = makeStore()
        let builtIn = try XCTUnwrap(store.focuses.first { $0.isBuiltIn })
        store.setKeepRunning(false, for: builtIn.id)
        XCTAssertTrue(try XCTUnwrap(store.focuses.first { $0.id == builtIn.id }).keepRunning)
        XCTAssertNil(try wire(store, tag: builtIn.sessionTag).keep_running)
    }

    func testOptingOutAnUnknownFocusChangesNothing() {
        let store = makeStore()
        let before = store.focuses
        store.setKeepRunning(false, for: "no-such-focus")
        XCTAssertEqual(store.focuses, before)
    }

    // MARK: Registry projection

    func testAProjectFocusSendsItsRepoFolderAndNoOptOutWhileKept() throws {
        let store = makeStore()
        let f = projectFocus()
        store.add(f)
        let w = try wire(store, tag: f.sessionTag)
        XCTAssertEqual(w.cwd, "/Users/x/Code/nostromo")
        XCTAssertNil(w.keep_running, "kept running is the default and is not sent")
    }

    func testAnOptedOutFocusSendsKeepRunningFalse() throws {
        let store = makeStore()
        let f = projectFocus()
        store.add(f)
        store.setKeepRunning(false, for: f.id)
        let w = try wire(store, tag: f.sessionTag)
        XCTAssertEqual(w.keep_running, false)
        XCTAssertEqual(w.cwd, "/Users/x/Code/nostromo", "the folder is still sent")
    }

    func testAnOptedOutFocusThatIsKeptAgainStopsSendingTheFlag() throws {
        let store = makeStore()
        let f = projectFocus()
        store.add(f)
        store.setKeepRunning(false, for: f.id)
        store.setKeepRunning(true, for: f.id)
        XCTAssertNil(try wire(store, tag: f.sessionTag).keep_running)
    }

    func testANoCodebaseFocusSendsItsPrivateFolder() throws {
        let store = makeStore()
        let f = noCodebaseFocus()
        store.add(f)
        XCTAssertEqual(try wire(store, tag: f.sessionTag).cwd, "/Users/x/.nostromo/focus-folders/AAAA")
    }

    func testAFocusWithNoFolderOmitsTheFolder() throws {
        let store = makeStore()
        let f = noCodebaseFocus(folder: nil)
        store.add(f)
        XCTAssertNil(try wire(store, tag: f.sessionTag).cwd)
    }

    func testBuiltInsNeverCarryAFolderOrTheOptOut() {
        let store = makeStore()
        let builtIns = store.wireProjection().filter(\.is_built_in)
        XCTAssertFalse(builtIns.isEmpty)
        for b in builtIns {
            XCTAssertNil(b.cwd, b.tag)
            XCTAssertNil(b.keep_running, b.tag)
        }
    }

    // MARK: On the wire

    /// A focus as the shared golden registry push names it.
    private func goldenFocuses() -> [Focus] {
        var project = Focus(id: "sample-1", agentTag: "cody", projectPath: "/Users/example/Code/sample-app", isBuiltIn: false)
        project.daemonTag = "sample-1"
        project.label = "Sample App"

        var scratch = Focus(id: "sample-2", agentTag: "cody", projectPath: nil, isBuiltIn: false)
        scratch.daemonTag = "sample-2"
        scratch.label = "Scratch Notes"
        scratch.noCodebase = true
        scratch.workingDirectory = "/Users/example/.nostromo/focus-folders/sample-2"

        var optedOut = Focus(id: "sample-3", agentTag: "cody", projectPath: "/Users/example/Code/docs-site", isBuiltIn: false)
        optedOut.daemonTag = "sample-3"
        optedOut.label = "Docs Site"
        optedOut.keepRunning = false
        return [project, scratch, optedOut]
    }

    private func pumpUntil(_ seconds: TimeInterval, _ condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            if condition() { return true }
            RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.02))
        }
        return condition()
    }

    private func connectClient() throws -> NostromodClient {
        let d = FakeDaemon(scripts: [FakeDaemon.Script(features: [sessionAutostartFeature])])
        try d.start()
        daemon = d
        let c = NostromodClient(socketPath: d.path)
        client = c
        c.start()
        XCTAssertTrue(pumpUntil(5) { c.connected.value }, "the client connects to the fake daemon")
        return c
    }

    private func pushes() -> [[String: Any]] {
        (daemon?.frames(connection: 0, ofType: "focus_registry_push") ?? []).map(\.json)
    }

    private func sentPush(store: FocusStore, via c: NostromodClient, count: Int = 1) throws -> [String: Any] {
        c.focusRegistryPush(store.wireProjection())
        XCTAssertTrue(pumpUntil(5) { pushes().count >= count }, "the daemon receives the registry push")
        return try XCTUnwrap(pushes().last)
    }

    func testTheRegistryPushIsSchemaTwoAndCarriesFoldersAndTheOptOut() throws {
        let store = makeStore()
        goldenFocuses().forEach(store.add)
        let c = try connectClient()

        let push = try sentPush(store: store, via: c)

        XCTAssertEqual(push["schema"] as? Int, 2)
        XCTAssertEqual(push["type"] as? String, "focus_registry_push")
        let focuses = try XCTUnwrap(push["focuses"] as? [[String: Any]])
        func focus(_ tag: String) throws -> [String: Any] {
            try XCTUnwrap(focuses.first { $0["tag"] as? String == tag }, tag)
        }
        XCTAssertEqual(try focus("sample-1")["cwd"] as? String, "/Users/example/Code/sample-app")
        XCTAssertNil(try focus("sample-1")["keep_running"], "kept running is omitted, not sent as true")
        XCTAssertEqual(try focus("sample-2")["cwd"] as? String, "/Users/example/.nostromo/focus-folders/sample-2")
        XCTAssertEqual(try focus("sample-3")["cwd"] as? String, "/Users/example/Code/docs-site")
        XCTAssertEqual(try focus("sample-3")["keep_running"] as? Bool, false)
        for builtIn in focuses where builtIn["is_built_in"] as? Bool == true {
            XCTAssertNil(builtIn["cwd"], "built-in \(builtIn["tag"] ?? "")")
            XCTAssertNil(builtIn["keep_running"], "built-in \(builtIn["tag"] ?? "")")
        }
    }

    func testTheRegistryPushAgreesWithTheGoldenFixtureOnEveryKeyTheFixtureNames() throws {
        let store = makeStore()
        goldenFocuses().forEach(store.add)
        let c = try connectClient()
        let push = try sentPush(store: store, via: c)

        let golden = try goldenRegistryPush()
        XCTAssertEqual(golden["type"] as? String, push["type"] as? String)
        XCTAssertEqual(golden["schema"] as? Int, push["schema"] as? Int)

        let sent = try XCTUnwrap(push["focuses"] as? [[String: Any]])
        for expected in try XCTUnwrap(golden["focuses"] as? [[String: Any]]) {
            let tag = try XCTUnwrap(expected["tag"] as? String)
            let actual = try XCTUnwrap(sent.first { $0["tag"] as? String == tag }, "\(tag) is in the push")
            // `project_path` is the daemon's own field: the Mac sends the folder as `cwd` instead.
            for (key, value) in expected where key != "project_path" {
                XCTAssertEqual(actual[key] as? NSObject, value as? NSObject, "\(tag).\(key)")
            }
            // Mac-side keys the daemon's golden does not spell out.
            let extra = Set(actual.keys).subtracting(expected.keys)
            XCTAssertTrue(extra.isSubset(of: ["org", "project_name", "label"]), "\(tag) sends unexpected keys \(extra)")
        }
    }

    /// `tests/fixtures/session_autostart/registry-push-v2.json`, found from this file's path
    /// (macOS/NostromoTests/<file>: three levels up is the repository root).
    private func goldenRegistryPush(from filePath: String = #filePath) throws -> [String: Any] {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<3 { url.deleteLastPathComponent() }
        url.appendPathComponent("tests/fixtures/session_autostart/registry-push-v2.json")
        let data = try Data(contentsOf: url)
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    func testARegistryPushAfterOptingOutCarriesKeepRunningFalse() throws {
        let store = makeStore()
        let f = projectFocus()
        store.add(f)
        let c = try connectClient()
        _ = try sentPush(store: store, via: c)

        store.setKeepRunning(false, for: f.id)
        let second = try sentPush(store: store, via: c, count: 2)

        let focuses = try XCTUnwrap(second["focuses"] as? [[String: Any]])
        let sent = try XCTUnwrap(focuses.first { $0["tag"] as? String == f.sessionTag })
        XCTAssertEqual(sent["keep_running"] as? Bool, false)
    }
}
