import XCTest
import AppKit
import NostromoKit

// Mark as handled on a Needs-you row (`authored_prs_ack_v1`).
//
//  * The hand-off verb: a gesture the app refuses sends nothing; a permitted press sends exactly one request
//    carrying the counts the row showed; the daemon's answers become the row's words (or nothing on success);
//    a daemon that cannot take it is sent nothing.
//  * The row view: the button sits left of Tell on the same centre line, clear of the review line at the narrowest
//    overview width, is absent on a Ready row, and takes the row's edge when Tell is not shown.
//  * The wire: the answer frame routes through the client, and the feature name is the daemon's.

final class AuthoredPrMarkHandledHandoffTests: XCTestCase {

    private var window: NSWindow!
    private var control: NSButton!
    private var rig: HandoffRig!
    private var outcomes: [String?] = []

    override func setUp() {
        super.setUp()
        window = GestureFixtures.offscreenWindow()
        control = NSButton(frame: NSRect(x: 10, y: 10, width: 80, height: 20))
        window.contentView?.addSubview(control)
        rig = HandoffRig(window: window)
        outcomes = []
    }

    override func tearDown() {
        window.contentView = nil
        window.close()
        super.tearDown()
    }

    private func needsYouRow(comments: Int = 3, threads: Int = 2) -> AuthoredPrRowModel {
        let pr = APT.pr(458, repo: HF.repo, group: .needsYou, newComments: comments, unresolvedThreads: threads,
                        owner: HF.motherOwner())
        let model = AuthoredPrsPresentation.row(pr, now: APT.t0, handoff: true, markHandled: true)
        precondition(model.markHandledButton != nil, "fixture: the row offers Mark as handled")
        return model
    }

    private func press(_ model: AuthoredPrRowModel) {
        rig.handoff.markHandled(model, event: HF.human(in: window), control: control) { [unowned self] in outcomes.append($0) }
    }

    func testAGestureTheAppRefusesSendsNothing() {
        rig.handoff.permit = { _, _, _ in false }
        press(needsYouRow())
        XCTAssertTrue(rig.transport.handedOff.isEmpty)
        XCTAssertTrue(outcomes.isEmpty)
    }

    func testAPermittedPressSendsExactlyOneRequestWithTheCountsTheRowShowed() {
        rig.handoff.permit = { _, _, _ in true }
        press(needsYouRow(comments: 3, threads: 2))
        XCTAssertEqual(rig.transport.handedOff.count, 1)
        XCTAssertEqual(rig.transport.markHandleds.count, 1)
        XCTAssertEqual(rig.transport.markHandleds.first,
                       .markHandled(repo: HF.repo, number: 458, seenNewComments: 3, seenUnresolvedThreads: 2))
    }

    func testOkFinishesWithNoFailure() {
        rig.handoff.permit = { _, _, _ in true }
        press(needsYouRow())
        rig.transport.answerMarkHandled(.ok(AuthoredPrDone()))
        XCTAssertEqual(outcomes.count, 1, "done was called once")
        if let outcome = outcomes.first { XCTAssertNil(outcome, "no failure words on success") }
    }

    func testChangedFinishesWithTheWordsToLookAgain() {
        rig.handoff.permit = { _, _, _ in true }
        press(needsYouRow())
        rig.transport.answerMarkHandled(.failed(code: "changed"))
        XCTAssertEqual(outcomes, ["This PR changed; look again"])
    }

    func testAnUnreachableDaemonFinishesWithWords() {
        rig.handoff.permit = { _, _, _ in true }
        press(needsYouRow())
        rig.transport.answerMarkHandled(.unreachable)
        XCTAssertEqual(outcomes.count, 1, "done was called once")
        if let outcome = outcomes.first { XCTAssertNotNil(outcome, "failure words are given") }
    }

    func testATransportThatCannotTakeItIsSentNothing() {
        rig.handoff.permit = { _, _, _ in true }
        rig.transport.isMarkHandledAvailable = false
        press(needsYouRow())
        XCTAssertTrue(rig.transport.handedOff.isEmpty)
        XCTAssertTrue(outcomes.isEmpty)
    }

    // MARK: - The wire

    func testTheAnswerFrameRoutesThroughTheClientAsAnAuthoredPrAnswer() throws {
        let raw = Data(#"{"type":"authored_pr_mark_handled_result","request_id":"r9","result":{"status":"err","value":{"code":"changed"}}}"#.utf8)
        let object = try XCTUnwrap(try JSONSerialization.jsonObject(with: raw) as? [String: Any])
        let message = NostromodClient(socketPath: "/dev/null").decode(type_: "authored_pr_mark_handled_result", json: object, raw: raw)
        guard case .authoredPrAnswer(let frame) = message else { return XCTFail("routed as \(message)") }
        XCTAssertEqual(frame, .markHandled(requestId: "r9", .failed(code: "changed")))
    }

    func testTheFeatureNameIsTheDaemonsAndTheClientReadsIt() {
        XCTAssertTrue(NostromodClient.supportsAuthoredPrsAck(features: ["authored_prs_ack_v1"]))
        XCTAssertFalse(NostromodClient.supportsAuthoredPrsAck(features: ["authored_prs_notify_v1"]))
        XCTAssertFalse(NostromodClient.supportsAuthoredPrsAck(features: nil))
    }
}

final class AuthoredPrMarkHandledAppearanceTests: XCTestCase {

    private var windows: [NSWindow] = []

    override func tearDown() {
        for window in windows { window.contentView = nil; window.close() }
        windows = []
        super.tearDown()
    }

    /// The narrowest overview width the other appearance tests render at.
    private static let widths: [CGFloat] = [320, 480, 900]

    private func model(group: AuthoredPrGroup = .needsYou, owner: AuthoredPrOwner = APT.motherOwner(),
                        tellable: Set<String>? = nil) -> AuthoredPrRowModel {
        let names = (1...5).map { "check-\($0)-" + String(repeating: "n", count: 50) }
        let pr = APT.pr(123, repo: "owner/name", title: String(repeating: "l", count: 200), group: group,
                        checks: AuthoredPrChecks(state: .failing, passed: 9, failed: 5, failingNames: names),
                        review: AuthoredPrReview(state: .changesRequested, logins: (1...10).map { "reviewer-login-\($0)" }),
                        newComments: 1234, unresolvedThreads: 12, owner: owner)
        return AuthoredPrsPresentation.row(pr, chip: "owner/name", now: APT.t0, handoff: true, tellable: tellable,
                                         markHandled: true)
    }

    private func laid(_ model: AuthoredPrRowModel, width: CGFloat) -> (host: AuthoredPrsInkHost, row: AuthoredPrRowView) {
        let (host, window) = APT.inkHost(size: NSSize(width: width, height: 120), appearance: .aqua)
        windows.append(window)
        let row = AuthoredPrRowView()
        row.translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(row)
        NSLayoutConstraint.activate([
            row.topAnchor.constraint(equalTo: host.topAnchor),
            row.leadingAnchor.constraint(equalTo: host.leadingAnchor),
            row.widthAnchor.constraint(equalToConstant: width),
        ])
        row.configure(model)
        host.layoutSubtreeIfNeeded()
        return (host, row)
    }

    func testTheButtonIsLeftOfTellOnTheSameCentreLineAndClearOfTheReviewLine() throws {
        for width in Self.widths {
            let (host, row) = laid(model(), width: width)
            XCTAssertFalse(row.markHandledButton.isHidden, "\(width): precondition")
            XCTAssertFalse(row.tellButton.isHidden, "\(width): precondition")
            let mark = APT.rect(of: row.markHandledButton, in: host)
            let tell = APT.rect(of: row.tellButton, in: host)
            let review = APT.rect(of: row.reviewLabel, in: host)
            XCTAssertLessThanOrEqual(mark.maxX, tell.minX - 4, "\(width): Mark as handled is left of Tell with a gap")
            XCTAssertEqual(mark.midY, tell.midY, accuracy: 0.5, "\(width): same centre line as Tell")
            XCTAssertLessThanOrEqual(review.maxX, mark.minX + 0.5, "\(width): the review line does not run under the button")
            XCTAssertGreaterThanOrEqual(mark.minX, 0, "\(width): inside the row")
            XCTAssertEqual(row.markHandledButton.title, "Mark as handled")
        }
    }

    func testTheButtonIsHiddenOnAReadyRow() {
        for width in Self.widths {
            let (_, row) = laid(model(group: .ready), width: width)
            XCTAssertTrue(row.markHandledButton.isHidden, "\(width)")
        }
    }

    func testWithTellAbsentTheButtonSitsAtTheRowsEdge() {
        for width in Self.widths {
            // The owner's focus is not among the open, tellable ones: the daemon would refuse a Tell, so none is drawn.
            let m = model(tellable: [])
            XCTAssertNil(m.tellButton, "precondition: no Tell for an owner that cannot be told")
            let (host, row) = laid(m, width: width)
            XCTAssertFalse(row.markHandledButton.isHidden, "\(width): precondition")
            let mark = APT.rect(of: row.markHandledButton, in: host)
            XCTAssertEqual(mark.maxX, width - AuthoredPrRowView.sidePadding, accuracy: 0.5, "\(width)")
        }
    }
}
