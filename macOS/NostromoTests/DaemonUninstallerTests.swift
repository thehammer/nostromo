import XCTest

final class DaemonUninstallerTests: XCTestCase {
    private func uninstaller(_ item: FakeLoginItem, gone: @escaping () -> Bool, attempts: Int = 5) -> DaemonUninstaller {
        DaemonUninstaller(loginItem: item, daemonIsGone: gone, sleep: { _ in }, attempts: attempts)
    }

    func testItUnregistersAndIsDoneOnlyOnceTheDaemonIsGone() async {
        let item = FakeLoginItem(status: .enabled)
        var checks = 0
        let outcome = await uninstaller(item, gone: { checks += 1; return checks >= 3 }).run()
        XCTAssertEqual(item.unregisterCalls, 1)
        XCTAssertEqual(checks, 3)
        XCTAssertEqual(outcome, .done)
    }

    func testItDoesNotReportDoneWhileTheDaemonStillRuns() async {
        let item = FakeLoginItem(status: .enabled)
        let outcome = await uninstaller(item, gone: { false }).run()
        XCTAssertEqual(outcome, .stillRunning)
    }

    func testAnUnregisterErrorFailsWithoutWaiting() async {
        final class Failing: DaemonLoginItem {
            var status: LoginItemStatus = .enabled
            func register() throws {}
            func unregister() throws { throw FakeError() }
            func openLoginItemsSettings() {}
        }
        var checked = false
        let outcome = await DaemonUninstaller(loginItem: Failing(), daemonIsGone: { checked = true; return true },
                                              sleep: { _ in }).run()
        guard case .failed(let m) = outcome else { return XCTFail("\(outcome)") }
        XCTAssertTrue(m.contains("boom"))
        XCTAssertFalse(checked)
    }

    func testAnAgentThatWasNeverRegisteredIsNotUnregistered() async {
        let item = FakeLoginItem(status: .notRegistered)
        let outcome = await uninstaller(item, gone: { true }).run()
        XCTAssertEqual(item.unregisterCalls, 0)
        XCTAssertEqual(outcome, .done)
    }

    func testAnAgentAwaitingApprovalIsUnregisteredToo() async {
        let item = FakeLoginItem(status: .requiresApproval)
        _ = await uninstaller(item, gone: { true }).run()
        XCTAssertEqual(item.unregisterCalls, 1)
    }
}
