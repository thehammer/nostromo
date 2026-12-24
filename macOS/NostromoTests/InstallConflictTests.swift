import XCTest

@MainActor
final class InstallConflictTests: XCTestCase {
    private var dir: URL!

    override func setUpWithError() throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("conflict-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws { try? FileManager.default.removeItem(at: dir) }

    private func model(_ item: FakeLoginItem, plist: Bool = false, loaded: Bool = false) -> FirstRunModel {
        FirstRunModel(loginItem: item, configURL: dir.appendingPathComponent("nostromo/config.toml"),
                      configTemplate: { "# template\n" }, daemonProbe: { nil }, claudeProbe: { .ready },
                      installConflict: InstallConflict(plistExists: { plist }, labelLoaded: { loaded }))
    }

    func testNoFromSourceInstallIsNoConflict() {
        XCTAssertNil(InstallConflict(plistExists: { false }, labelLoaded: { false }).blockingMessage)
    }

    func testEitherThePlistOrTheLoadedLabelIsAConflict() {
        XCTAssertEqual(InstallConflict(plistExists: { true }, labelLoaded: { false }).blockingMessage, InstallConflict.message)
        XCTAssertEqual(InstallConflict(plistExists: { false }, labelLoaded: { true }).blockingMessage, InstallConflict.message)
    }

    func testTheMessageNamesTheFixAndTheFromSourceLabelIsNotTheBundledOne() {
        XCTAssertTrue(InstallConflict.message.contains("make uninstall-daemon"))
        XCTAssertEqual(InstallConflict.sourceLabel, "dev.nostromo.nostromd")
        XCTAssertNotEqual(InstallConflict.sourceLabel, DaemonLoginItemConstants.label)
    }

    func testTheLivePlistProbeLooksAtTheFromSourceAgentFile() throws {
        let agents = dir.appendingPathComponent("Library/LaunchAgents")
        try FileManager.default.createDirectory(at: agents, withIntermediateDirectories: true)
        XCTAssertFalse(InstallConflict.live(home: dir).plistExists())
        FileManager.default.createFile(atPath: agents.appendingPathComponent("dev.nostromo.nostromd.plist").path, contents: Data())
        XCTAssertTrue(InstallConflict.live(home: dir).plistExists())
        // The bundled agent's label is a different file and is not a conflict.
        try FileManager.default.removeItem(at: agents.appendingPathComponent("dev.nostromo.nostromd.plist"))
        FileManager.default.createFile(atPath: agents.appendingPathComponent("dev.nostromo.nostromd.app.plist").path, contents: Data())
        XCTAssertFalse(InstallConflict.live(home: dir).plistExists())
    }

    func testAFromSourceAgentStopsStartBeforeRegisteringAnything() {
        for (plist, loaded) in [(true, false), (false, true)] {
            let item = FakeLoginItem()
            let m = model(item, plist: plist, loaded: loaded)
            m.start()
            XCTAssertEqual(m.state, .conflict(InstallConflict.message))
            XCTAssertEqual(item.registerCalls, 0)
            XCTAssertFalse(FileManager.default.fileExists(atPath: dir.appendingPathComponent("nostromo/config.toml").path))
        }
    }

    func testTryAgainAndRefreshNeverRegisterWhileTheConflictStands() {
        let item = FakeLoginItem()
        let m = model(item, plist: true)
        m.refresh()
        XCTAssertEqual(m.state, .conflict(InstallConflict.message))
        m.tryAgain()
        m.start()
        m.refresh()
        XCTAssertEqual(item.registerCalls, 0)
        XCTAssertEqual(item.unregisterCalls, 0)
    }

    func testWithoutAConflictStartRegistersAsBefore() {
        let item = FakeLoginItem()
        let m = model(item)
        m.start()
        XCTAssertEqual(item.registerCalls, 1)
    }

    // An already-registered (enabled) bundled agent: the check still runs at every launch.
    func testAnEnabledAgentWithAFromSourceAgentInstalledLaterNeedsTheWindowAndShowsTheMessage() {
        let item = FakeLoginItem()
        item.status = .enabled
        let m = model(item, plist: true)
        XCTAssertTrue(m.needsFirstRun)
        m.refresh()
        XCTAssertEqual(m.state, .conflict(InstallConflict.message))
        XCTAssertEqual(item.registerCalls, 0)
    }

    func testAnEnabledAgentWithoutAConflictNeedsNoWindow() {
        let item = FakeLoginItem()
        item.status = .enabled
        XCTAssertFalse(model(item).needsFirstRun)
    }
}
