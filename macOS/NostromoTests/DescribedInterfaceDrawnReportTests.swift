import XCTest
import Combine
import NostromoKit

// The client's "I drew version N" report: the frame's shape, when a pane sends it, and that a
// reconnect sends the latest one again (the daemon drops its record with the connection).

@MainActor
final class DescribedInterfaceDrawnReportTests: XCTestCase {

    struct Report: Equatable {
        let tag: String, paneId: String, windowId: String, version: UInt64, errors: Int
    }

    private func makePane() -> (PaneContentNSView, () -> [Report]) {
        let pane = PaneContentNSView()
        pane.focusTag = "notes-1"
        pane.paneId = "notes"
        pane.windowId = "0"
        var reports: [Report] = []
        pane.reportDrawn = { reports.append(Report(tag: $0, paneId: $1, windowId: $2, version: $3, errors: $4)) }
        return (pane, { reports })
    }

    /// Waits for work already queued on the main queue (the connection sink hops there).
    private func drainMain() {
        let done = expectation(description: "main queue drained")
        DispatchQueue.main.async { done.fulfill() }
        wait(for: [done], timeout: 5)
    }

    private func push(_ pane: PaneContentNSView, _ name: String) throws {
        pane.update(content: try A2UIFixture.wire(name), freshness: nil)
    }

    // MARK: frame shape

    func testDrawnReportEncodesAsTheGoldenClientFrame() throws {
        let url = A2UIFixture.directory.appendingPathComponent("client-described-interface-drawn.json")
        let golden = try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? NSDictionary
        let body = try XCTUnwrap(NostromodClient.describedInterfaceDrawnBody(
            tag: "notes-1", paneId: "notes", windowId: "0", version: 12, errors: 0))
        let sent = try JSONSerialization.jsonObject(with: body) as? NSDictionary
        XCTAssertEqual(sent, golden)
    }

    // MARK: when a report is sent

    func testEachDrawnVersionSendsOneReportCarryingTagPaneWindowVersionAndErrors() {
        let (pane, reports) = makePane()
        pane.noteDrawn(version: 3, errors: 0)
        XCTAssertEqual(reports(), [Report(tag: "notes-1", paneId: "notes", windowId: "0", version: 3, errors: 0)])
        pane.noteDrawn(version: 4, errors: 2)
        XCTAssertEqual(reports().last, Report(tag: "notes-1", paneId: "notes", windowId: "0", version: 4, errors: 2))
        XCTAssertEqual(reports().count, 2)
    }

    // MARK: reconnect

    func testReconnectSendsTheLatestReportAgain() {
        let (pane, reports) = makePane()
        let connection = PassthroughSubject<Bool, Never>()
        pane.connectionPublisher = connection.eraseToAnyPublisher()
        pane.noteDrawn(version: 1, errors: 0)
        pane.noteDrawn(version: 2, errors: 1)
        XCTAssertEqual(reports().count, 2)

        connection.send(true)
        drainMain()
        XCTAssertEqual(reports().count, 3)
        XCTAssertEqual(reports().last, Report(tag: "notes-1", paneId: "notes", windowId: "0", version: 2, errors: 1))
    }

    func testLosingTheConnectionSendsNothing() {
        let (pane, reports) = makePane()
        let connection = PassthroughSubject<Bool, Never>()
        pane.connectionPublisher = connection.eraseToAnyPublisher()
        pane.noteDrawn(version: 1, errors: 0)
        connection.send(false)
        drainMain()
        XCTAssertEqual(reports().count, 1)
    }

    func testReconnectWithNothingDrawnSendsNothing() {
        let (pane, reports) = makePane()
        let connection = PassthroughSubject<Bool, Never>()
        pane.connectionPublisher = connection.eraseToAnyPublisher()
        connection.send(true)
        drainMain()
        XCTAssertEqual(reports(), [])
    }

    func testReconnectAfterTheContentSwitchedAwaySendsNothing() throws {
        let (pane, reports) = makePane()
        let connection = PassthroughSubject<Bool, Never>()
        pane.connectionPublisher = connection.eraseToAnyPublisher()
        try push(pane, "json_snapshot_object.json")
        pane.noteDrawn(version: 1, errors: 0)
        XCTAssertEqual(reports().count, 1)

        pane.update(content: .text("plain"), freshness: nil)
        connection.send(true)
        drainMain()
        XCTAssertEqual(reports().count, 1, "no report for an interface that is no longer on screen")
    }
}
