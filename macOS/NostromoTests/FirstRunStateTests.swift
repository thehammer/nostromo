import XCTest

final class FakeLoginItem: DaemonLoginItem {
    var status: LoginItemStatus
    var statusAfterRegister: LoginItemStatus
    var registerError: Error?
    private(set) var registerCalls = 0
    private(set) var unregisterCalls = 0
    private(set) var settingsOpened = 0

    init(status: LoginItemStatus = .notRegistered, statusAfterRegister: LoginItemStatus = .enabled) {
        self.status = status
        self.statusAfterRegister = statusAfterRegister
    }

    func register() throws {
        registerCalls += 1
        if let registerError { throw registerError }
        status = statusAfterRegister
    }

    func unregister() throws {
        unregisterCalls += 1
        status = .notRegistered
    }

    func openLoginItemsSettings() { settingsOpened += 1 }
}

struct FakeError: LocalizedError { var errorDescription: String? { "boom" } }

@MainActor
final class FirstRunStateTests: XCTestCase {
    private var dir: URL!

    override func setUpWithError() throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("firstrun-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws { try? FileManager.default.removeItem(at: dir) }

    private func model(_ item: FakeLoginItem, report: DaemonReport? = DaemonReport(version: "0.1.0 (abc)", flavor: "distributed"),
                       claude: ClaudeCodeStatus = .ready) -> FirstRunModel {
        FirstRunModel(loginItem: item, configURL: dir.appendingPathComponent("nostromo/config.toml"),
                      configTemplate: { "# template\n" }, daemonProbe: { report }, claudeProbe: { claude })
    }

    func testNotRegisteredShowsTheStartScreenAndDoesNotRegister() {
        let item = FakeLoginItem()
        let m = model(item)
        XCTAssertEqual(m.state, .ready)
        XCTAssertTrue(m.needsFirstRun)
        XCTAssertEqual(item.registerCalls, 0)
    }

    func testStartRegistersOnceAndShowsTheRunningDaemonWithVersionAndFlavor() {
        let item = FakeLoginItem()
        let m = model(item)
        m.start()
        XCTAssertEqual(item.registerCalls, 1)
        XCTAssertEqual(m.state, .running(DaemonReport(version: "0.1.0 (abc)", flavor: "distributed")))
    }

    func testRequiresApprovalNeverRegistersAgainWithoutAClick() {
        let item = FakeLoginItem(statusAfterRegister: .requiresApproval)
        let m = model(item)
        m.start()
        XCTAssertEqual(m.state, .requiresApproval)
        for _ in 0..<10 { m.refresh() }   // the window's timer
        XCTAssertEqual(m.state, .requiresApproval)
        XCTAssertEqual(item.registerCalls, 1, "B4: only a click registers")
    }

    func testTryAgainRegistersOncePerClickAndOpenSettingsDoesNotRegister() {
        let item = FakeLoginItem(statusAfterRegister: .requiresApproval)
        let m = model(item)
        m.start()
        m.openLoginItemsSettings()
        XCTAssertEqual(item.settingsOpened, 1)
        XCTAssertEqual(item.registerCalls, 1)
        item.statusAfterRegister = .enabled
        m.tryAgain()
        XCTAssertEqual(item.registerCalls, 2)
        XCTAssertEqual(m.state, .running(DaemonReport(version: "0.1.0 (abc)", flavor: "distributed")))
    }

    func testApprovalGivenInSettingsIsPickedUpByRefreshWithoutRegistering() {
        let item = FakeLoginItem(statusAfterRegister: .requiresApproval)
        let m = model(item)
        m.start()
        item.status = .enabled
        m.refresh()
        XCTAssertEqual(item.registerCalls, 1)
        XCTAssertEqual(m.state, .running(DaemonReport(version: "0.1.0 (abc)", flavor: "distributed")))
    }

    func testEnabledButNotAnsweringYetIsRunningWithoutAReport() {
        let item = FakeLoginItem(status: .enabled)
        let m = model(item, report: nil)
        m.refresh()
        XCTAssertEqual(m.state, .running(nil))
        XCTAssertFalse(m.needsFirstRun)
    }

    func testARegisterErrorThatLeavesTheAgentUnregisteredFails() {
        let item = FakeLoginItem()
        item.registerError = FakeError()
        let m = model(item)
        m.start()
        guard case .failed(let message) = m.state else { return XCTFail("\(m.state)") }
        XCTAssertTrue(message.contains("boom"))
        m.refresh()
        if case .failed = m.state {} else { XCTFail("a refresh must not hide the failure") }
        XCTAssertEqual(item.registerCalls, 1)
    }

    func testARegisterErrorWhileApprovalIsPendingIsRequiresApproval() {
        let item = FakeLoginItem()
        item.registerError = FakeError()
        item.statusAfterRegister = .requiresApproval
        let m = model(item)
        // The real API throws while moving to requires-approval; the fake mirrors that by changing status first.
        item.status = .requiresApproval
        m.start()
        XCTAssertEqual(m.state, .requiresApproval)
    }

    func testClaudeCodeMissingOrSignedOutIsReportedAndTheDaemonStillRuns() async {
        for claude in [ClaudeCodeStatus.missing, .signedOut] {
            let m = model(FakeLoginItem(status: .enabled), claude: claude)
            m.refresh()
            await m.claudeTask?.value
            XCTAssertEqual(m.claude, claude)
            XCTAssertEqual(m.state, .running(DaemonReport(version: "0.1.0 (abc)", flavor: "distributed")))
        }
    }

    func testStartWritesThePublicConfigOnlyWhenThereIsNone() throws {
        let configURL = dir.appendingPathComponent("nostromo/config.toml")
        let m = model(FakeLoginItem())
        m.start()
        XCTAssertEqual(try String(contentsOf: configURL), "# template\n")

        try "mine = true\n".write(to: configURL, atomically: true, encoding: .utf8)
        let again = model(FakeLoginItem())
        again.start()
        XCTAssertEqual(try String(contentsOf: configURL), "mine = true\n")
    }

    func testAFailedConfigWriteDoesNotRegister() throws {
        // The parent of the config's directory is a file, so the directory cannot be made.
        let blocker = dir.appendingPathComponent("blocked")
        try "x".write(to: blocker, atomically: true, encoding: .utf8)
        let item = FakeLoginItem()
        let m = FirstRunModel(loginItem: item, configURL: blocker.appendingPathComponent("d/config.toml"),
                              configTemplate: { "# t\n" }, daemonProbe: { nil }, claudeProbe: { .ready })
        m.start()
        XCTAssertEqual(item.registerCalls, 0)
        if case .failed = m.state {} else { XCTFail("\(m.state)") }
    }

    func testConstructingTheModelProbesNothing() {
        let probes = ProbeCounter()
        _ = FirstRunModel(loginItem: FakeLoginItem(status: .enabled), configURL: dir.appendingPathComponent("c.toml"),
                          configTemplate: { nil },
                          daemonProbe: { probes.daemon += 1; return nil },
                          claudeProbe: { probes.claude += 1; return .ready })
        XCTAssertEqual(probes.daemon, 0)
        XCTAssertEqual(probes.claude, 0)
    }

    func testTheClaudeCheckRunsOnceNoMatterHowOftenTheTimerRefreshes() async {
        let probes = ProbeCounter()
        let m = FirstRunModel(loginItem: FakeLoginItem(status: .enabled), configURL: dir.appendingPathComponent("c.toml"),
                              configTemplate: { nil }, daemonProbe: { nil },
                              claudeProbe: { probes.claude += 1; return .ready })
        for _ in 0..<5 { m.refresh() }
        await m.claudeTask?.value
        XCTAssertEqual(probes.claude, 1)
    }

    func testClosingTheWindowStopsTheRefreshTimer() {
        let controller = FirstRunWindowController(model: model(FakeLoginItem(status: .enabled)), pairAPhone: {})
        controller.startRefreshing()
        XCTAssertTrue(controller.isRefreshing)
        controller.window?.close()   // the red close button's path: windowWillClose, not close()
        XCTAssertFalse(controller.isRefreshing)
    }
}

private final class ProbeCounter: @unchecked Sendable {
    var daemon = 0
    var claude = 0
}
