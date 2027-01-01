import XCTest
// Focus, FocusStore and NostromodClient are compiled into this target directly (logic test, no host app).

// A session a paired iPhone or iPad started on this Mac, as the daemon announces it to the app
// (`focus_created`, `docs/new-session-from-devices.md`): the app must know it has no codebase, which folder it
// runs in and who started it, and hearing of it again must add nothing.
final class FocusDeviceStartedTests: XCTestCase {

    private static let folder = "/Users/ada/.nostromo/spaces/0f3c"

    private var tempDirs: [URL] = []

    override func tearDown() {
        for d in tempDirs { try? FileManager.default.removeItem(at: d) }
        tempDirs = []
        super.tearDown()
    }

    private func storageURL() throws -> URL {
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("focus-device-started-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        tempDirs.append(dir)
        return dir.appendingPathComponent("focuses.json")
    }

    /// The focus in a `focus_created` frame with `extra` on top of the fields every daemon sends.
    private func announced(_ extra: [String: Any]) throws -> Focus {
        var meta: [String: Any] = ["tag": "cody-1a2b3c4d", "display_name": "Cody (no codebase)",
                                   "agent_name": "cody", "is_built_in": false]
        meta.merge(extra) { _, new in new }
        let object: [String: Any] = ["type": "focus_created", "meta": meta]
        let client = NostromodClient(socketPath: "/dev/null")
        let msg = client.decode(type_: "focus_created", json: object,
                                raw: try JSONSerialization.data(withJSONObject: object))
        guard case .focusCreated(let decoded) = msg else {
            XCTFail("not a focus_created")
            throw NSError(domain: "decode", code: 1)
        }
        return decoded.toFocus()
    }

    private var noCodebase: [String: Any] {
        ["no_codebase": true, "cwd": Self.folder, "started_from": "Ada's iPhone"]
    }

    func testANoCodebaseSessionStartedByADeviceKeepsItsFolderAndWhoStartedIt() throws {
        let focus = try announced(noCodebase)

        XCTAssertTrue(focus.noCodebase)
        XCTAssertEqual(focus.workingDirectory, Self.folder)
        XCTAssertEqual(focus.sessionWorkingDirectory, Self.folder)
        XCTAssertNil(focus.projectPath)
        XCTAssertEqual(focus.startedFrom, "Ada's iPhone")
        XCTAssertEqual(focus.sessionTag, "cody-1a2b3c4d")
        XCTAssertEqual(focus.displayName, "Cody (no codebase)")
    }

    func testAProjectSessionStartedByADeviceRunsInItsProject() throws {
        let path = "/Users/ada/Code/blog"

        let focus = try announced(["project_path": path, "cwd": path, "started_from": "Ada's iPad"])

        XCTAssertFalse(focus.noCodebase)
        XCTAssertEqual(focus.projectPath, path)
        XCTAssertEqual(focus.sessionWorkingDirectory, path)
        XCTAssertEqual(focus.startedFrom, "Ada's iPad")
    }

    func testAnAnnouncementWithoutTheNewFieldsReadsAsBefore() throws {
        let focus = try announced([:])

        XCTAssertFalse(focus.noCodebase)
        XCTAssertNil(focus.workingDirectory)
        XCTAssertNil(focus.startedFrom)
    }

    private func rowSecondary(_ focus: Focus) -> String? {
        for row in buildNavRows([focus]) {
            if case let .focus(_, _, secondary, _) = row { return secondary }
        }
        return nil
    }

    func testTheSidebarRowSaysWhichDeviceStartedTheSession() throws {
        let bare = try announced(noCodebase)
        let project = try announced(["project_path": "/Users/ada/Code/blog", "started_from": "Ada's iPad"])

        XCTAssertEqual(rowSecondary(bare), "Started from Ada's iPhone · No codebase")
        XCTAssertEqual(rowSecondary(project), "Started from Ada's iPad")
    }

    func testTheSidebarRowOfASessionNoDeviceStartedSaysNothingOfOne() throws {
        let focus = try announced(["project_path": "/Users/ada/Code/blog"])

        XCTAssertFalse((rowSecondary(focus) ?? "").contains("Started from"))
    }

    func testHearingOfTheSameSessionAgainAddsNothing() throws {
        let url = try storageURL()
        let store = FocusStore(storageURL: url)

        store.add(try announced(noCodebase))
        store.add(try announced(noCodebase))
        // After a relaunch the daemon may announce it once more.
        let relaunched = FocusStore(storageURL: url)
        relaunched.add(try announced(noCodebase))

        XCTAssertEqual(store.focuses.filter { !$0.isBuiltIn }.count, 1)
        XCTAssertEqual(relaunched.focuses.filter { !$0.isBuiltIn }.count, 1)
    }

    func testTheFolderOfANoCodebaseSessionSurvivesARelaunch() throws {
        let url = try storageURL()
        FocusStore(storageURL: url).add(try announced(noCodebase))

        let reloaded = FocusStore(storageURL: url).focuses.first { !$0.isBuiltIn }

        XCTAssertEqual(reloaded?.noCodebase, true)
        XCTAssertEqual(reloaded?.workingDirectory, Self.folder)
    }
}
