import XCTest
import AppKit
import Combine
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

    // MARK: - In flight

    func testTwoQuickPressesSendOneFrame() {
        rig.handoff.permit = { _, _, _ in true }
        let model = needsYouRow()
        press(model)
        press(model)
        XCTAssertEqual(rig.transport.markHandleds.count, 1, "the second press, while the first is pending, sends nothing")
        XCTAssertTrue(rig.handoff.isMarkHandledPending(repo: HF.repo, number: 458))
    }

    func testThePendingStateClearsOnTheAnswerAndAPressAfterItSends() {
        rig.handoff.permit = { _, _, _ in true }
        let model = needsYouRow()
        press(model)
        rig.transport.answerMarkHandled(.ok(AuthoredPrDone()))
        XCTAssertFalse(rig.handoff.isMarkHandledPending(repo: HF.repo, number: 458))
        press(model)
        XCTAssertEqual(rig.transport.markHandleds.count, 2)
    }

    func testAResetClearsThePendingStateWithTheWordsAndResendsNothing() {
        rig.handoff.permit = { _, _, _ in true }
        press(needsYouRow())
        rig.transport.answerMarkHandled(.unreachable)
        XCTAssertEqual(outcomes, ["Not sent: connection lost"])
        XCTAssertFalse(rig.handoff.isMarkHandledPending(repo: HF.repo, number: 458))
        XCTAssertEqual(rig.transport.markHandleds.count, 1, "nothing was resent")
    }

    func testASecondPrCanBeMarkedWhileTheFirstIsPending() {
        rig.handoff.permit = { _, _, _ in true }
        press(needsYouRow())
        let other = APT.pr(459, repo: HF.repo, group: .needsYou, newComments: 1, unresolvedThreads: 0, owner: HF.motherOwner())
        press(AuthoredPrsPresentation.row(other, now: APT.t0, handoff: true, markHandled: true))
        XCTAssertEqual(rig.transport.markHandleds.count, 2)
        XCTAssertTrue(rig.handoff.isMarkHandledPending(repo: HF.repo, number: 458))
        XCTAssertTrue(rig.handoff.isMarkHandledPending(repo: HF.repo, number: 459))
    }

    func testTheCountsSentAreThoseOfTheModelPressedNotAnythingNewer() {
        rig.handoff.permit = { _, _, _ in true }
        let drawn = needsYouRow(comments: 3, threads: 2)
        _ = needsYouRow(comments: 9, threads: 9)   // a newer row for the same PR exists; it was never drawn
        press(drawn)
        XCTAssertEqual(rig.transport.markHandleds.first,
                       .markHandled(repo: HF.repo, number: 458, seenNewComments: 3, seenUnresolvedThreads: 2))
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


// MARK: - The Overview: in-flight button, refresh on `changed`, counts as drawn

final class AuthoredPrMarkHandledOverviewTests: MouseQueueTestCase {

    private var rig: OverviewRig!

    override func tearDown() {
        rig?.close()
        rig = nil
        super.tearDown()
    }

    private func pr(_ number: Int, comments: Int = 3, threads: Int = 2) -> AuthoredPr {
        APT.pr(number, repo: HF.repo, group: .needsYou, newComments: comments, unresolvedThreads: threads,
               owner: HF.motherOwner())
    }

    private func start(_ prs: [AuthoredPr]) -> (refreshes: () -> Int, rig: OverviewRig) {
        let rig = OverviewRig(prs, allowEverything: true)
        self.rig = rig
        rig.overview.setAckAvailable(true)
        rig.overview.layoutSubtreeIfNeeded()
        var count = 0
        rig.overview.refreshAction = { count += 1 }
        return ({ count }, rig)
    }

    private func mark(_ pr: AuthoredPr) throws {
        try rig.rowView(pr).markHandledButton.performClick(nil)
    }

    func testTheButtonIsDisabledAndWorkingBetweenTheClickAndTheAnswer() throws {
        let a = pr(458), b = pr(459)
        _ = start([a, b])
        let button = try rig.rowView(a).markHandledButton
        XCTAssertTrue(button.isEnabled)
        try mark(a)
        XCTAssertEqual(rig.transport.markHandleds.count, 1)
        XCTAssertFalse(button.isEnabled)
        XCTAssertEqual(button.title, "Working…")
        XCTAssertEqual(button.accessibilityValue() as? String, "Working")
        XCTAssertFalse(try rig.rowView(a).accessibilityCustomActions()?.contains { $0.name == "Mark as handled" } ?? false)
        XCTAssertTrue(try rig.rowView(b).markHandledButton.isEnabled, "another row's button stays usable")
        XCTAssertEqual(try rig.rowView(b).markHandledButton.title, "Mark as handled")

        rig.transport.answerMarkHandled(.ok(AuthoredPrDone()))
        XCTAssertTrue(try rig.rowView(a).markHandledButton.isEnabled)
        XCTAssertEqual(try rig.rowView(a).markHandledButton.title, "Mark as handled")
    }

    func testAStaleVoiceOverActionSendsNothingWhilePending() throws {
        let a = pr(458)
        _ = start([a])
        let action = try XCTUnwrap(try rig.rowView(a).accessibilityCustomActions()?.first { $0.name == "Mark as handled" })
        try mark(a)
        _ = action.handler?()
        _ = action.handler?()
        XCTAssertEqual(rig.transport.markHandleds.count, 1)
    }

    func testASecondRowCanBeMarkedWhileTheFirstIsPending() throws {
        let a = pr(458), b = pr(459)
        _ = start([a, b])
        try mark(a)
        try mark(b)
        XCTAssertEqual(rig.transport.markHandleds.count, 2)
    }

    func testAResetClearsTheWorkingStateAndShowsNotSent() throws {
        let a = pr(458)
        let (refreshes, _) = start([a])
        try mark(a)
        rig.transport.answerMarkHandled(.unreachable)
        let row = try rig.rowView(a)
        XCTAssertTrue(row.markHandledButton.isEnabled)
        XCTAssertEqual(row.noticeLabel.stringValue, "Not sent: connection lost")
        XCTAssertEqual(rig.transport.markHandleds.count, 1, "not resent")
        XCTAssertEqual(refreshes(), 0)
    }

    func testChangedRefreshesOnceAndShowsTheWordsEvenWhenTheCountsThenMove() throws {
        let a = pr(458)
        let (refreshes, _) = start([a])
        try mark(a)
        rig.transport.answerMarkHandled(.failed(code: "changed"))
        XCTAssertEqual(refreshes(), 1, "exactly one refresh request")
        XCTAssertEqual(try rig.rowView(a).noticeLabel.stringValue, "This PR changed; look again")
        // The refreshed list arrives with new counts: the words stay.
        rig.overview.apply(snapshot: APT.snapshot([pr(458, comments: 5, threads: 2)]), connection: .connected)
        rig.overview.layoutSubtreeIfNeeded()
        XCTAssertEqual(try rig.rowView(a).noticeLabel.stringValue, "This PR changed; look again")
        XCTAssertEqual(refreshes(), 1)
    }

    func testTheNoticeGoesWhenTheOperatorActsOnTheRowAgain() throws {
        let a = pr(458)
        _ = start([a])
        try mark(a)
        rig.transport.answerMarkHandled(.failed(code: "changed"))
        XCTAssertFalse(try rig.rowView(a).noticeLabel.isHidden)
        try mark(a)
        XCTAssertTrue(try rig.rowView(a).noticeLabel.isHidden)
    }

    func testOtherCodesDoNotRefresh() throws {
        for answer: AuthoredPrAnswer<AuthoredPrDone> in [.ok(AuthoredPrDone()), .unreachable, .failed(code: "not_saved"),
                                                         .failed(code: "unknown_pr"), .failed(code: "something_new")] {
            let a = pr(458)
            let (refreshes, rig) = start([a])
            try mark(a)
            rig.transport.answerMarkHandled(answer)
            XCTAssertEqual(refreshes(), 0, "\(answer)")
            rig.close()
            self.rig = nil
        }
    }

    func testTheCountsSentAreThoseOnTheRowAsDrawnNotTheStoresNewerOnes() throws {
        let a = pr(458, comments: 3, threads: 2)
        _ = start([a])
        let stale = try XCTUnwrap(try rig.rowView(a).model)
        // A newer frame arrives; the stale button's model is the one that was drawn.
        rig.overview.apply(snapshot: APT.snapshot([pr(458, comments: 7, threads: 4)]), connection: .connected)
        rig.overview.layoutSubtreeIfNeeded()
        try rig.rowView(a).onMarkHandled?(stale)
        XCTAssertEqual(rig.transport.markHandleds.first,
                       .markHandled(repo: HF.repo, number: 458, seenNewComments: 3, seenUnresolvedThreads: 2))
    }
}

// MARK: - The feature gate, through the store

final class AuthoredPrMarkHandledFeatureGateTests: MouseQueueTestCase {

    private var windows: [NSWindow] = []

    override func setUp() {
        super.setUp()
        AppStore.shared.resetAuthoredPrsForTesting()
    }

    override func tearDown() {
        for window in windows { window.contentView = nil; window.close() }
        windows = []
        AppStore.shared.resetAuthoredPrsForTesting()
        super.tearDown()
    }

    private func acknowledgedPr() -> AuthoredPr {
        var p = APT.pr(458, repo: HF.repo, group: .needsYou, newComments: 2, unresolvedThreads: 1, owner: HF.motherOwner())
        p.acknowledged = AuthoredPrAcknowledgement(by: .focus, name: "Cody in Nostromo", at: APT.t0, hidesComments: 1, hidesThreads: 1)
        return p
    }

    private func overview(ack: Bool, recording: RecordingTransport) throws -> (AuthoredPrsOverviewView, AuthoredPrRowView) {
        let store = AppStore.shared
        store.daemonConnectedForTesting(authoredPrs: true, notify: true, ack: ack)
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 700, height: 600))
        windows.append(window)
        let overview = AuthoredPrsOverviewView(clock: APT.FakeClock().read, timeZone: APT.utc, store: store)
        window.contentView = overview
        overview.layoutSubtreeIfNeeded()
        let handoff = AuthoredPrHandoff(transport: recording, presenter: makeFakePresenter(hosts: { [] }, counters: PresenterCounters()),
                                        openFocuses: { [] }, openFocusTags: Just<Set<String>>([]).eraseToAnyPublisher())
        handoff.permit = { _, _, _ in true }
        overview.handoff = handoff
        let pr = acknowledgedPr()
        store.applyAuthoredPrsForTesting(APT.snapshot([pr]))
        overview.layoutSubtreeIfNeeded()
        return (overview, try XCTUnwrap(overview.rowView(forRowId: pr.id)))
    }

    func testAnOlderDaemonShowsNoButtonNoSeenTextAndSendsNothing() throws {
        let recording = RecordingTransport()
        let (overview, row) = try overview(ack: false, recording: recording)
        XCTAssertFalse(overview.ackAvailable)
        XCTAssertTrue(row.markHandledButton.isHidden)
        XCTAssertNil(row.model?.markHandledButton)
        XCTAssertFalse(row.reviewLabel.stringValue.contains("seen"), row.reviewLabel.stringValue)
        XCTAssertFalse(row.reviewLabel.stringValue.contains("handled"), row.reviewLabel.stringValue)
        XCTAssertNil(row.reviewLabel.toolTip.flatMap { $0.contains("handled") || $0.contains("seen") ? $0 : nil })
        row.markHandledButton.performClick(nil)
        XCTAssertTrue(recording.markHandleds.isEmpty)
    }

    func testADaemonWithTheFeatureShowsTheButtonAndTheText() throws {
        let (overview, row) = try overview(ack: true, recording: RecordingTransport())
        XCTAssertTrue(overview.ackAvailable)
        XCTAssertFalse(row.markHandledButton.isHidden)
        XCTAssertTrue(row.reviewLabel.stringValue.contains("(handled by Cody)"), row.reviewLabel.stringValue)
    }
}


// MARK: - Layout with a Conflicts badge and a Perri verdict

final class AuthoredPrMarkHandledBadgeLayoutTests: XCTestCase {

    private var windows: [NSWindow] = []

    override func tearDown() {
        for window in windows { window.contentView = nil; window.close() }
        windows = []
        super.tearDown()
    }

    private func model() -> AuthoredPrRowModel {
        var pr = APT.pr(623, repo: "owner/name", title: String(repeating: "l", count: 200), group: .needsYou,
                        checks: AuthoredPrChecks(state: .failing, passed: 9, failed: 5, failingNames: ["lint", "unit"]),
                        review: AuthoredPrReview(state: .changesRequested, logins: (1...3).map { "reviewer-login-\($0)" }),
                        newComments: 12, unresolvedThreads: 3, owner: APT.motherOwner())
        pr.conflicts = true
        pr.perri = MF.verdict(.changesRequested)
        return AuthoredPrsPresentation.row(pr, chip: "owner/name", now: APT.t0, handoff: true, perri: true, markHandled: true)
    }

    /// stderr while `body` ran: AppKit reports an unsatisfiable constraint there under xcodebuild.
    private func standardError(during body: () -> Void) -> String {
        fflush(stderr)
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("stderr-\(UUID().uuidString)")
        let file = open(url.path, O_CREAT | O_RDWR, 0o600)
        let saved = dup(STDERR_FILENO)
        dup2(file, STDERR_FILENO)
        defer { try? FileManager.default.removeItem(at: url) }
        body()
        fflush(stderr)
        dup2(saved, STDERR_FILENO)
        close(saved)
        close(file)
        return (try? String(contentsOf: url, encoding: .utf8)) ?? ""
    }

    private func check(width: CGFloat, appearance: NSAppearance.Name, file: StaticString = #filePath, line: UInt = #line) {
        let label = "\(Int(width)) pt \(appearance == .darkAqua ? "dark" : "light")"
        let (host, window) = APT.inkHost(size: NSSize(width: width, height: 120), appearance: appearance)
        windows.append(window)
        let row = AuthoredPrRowView()
        row.translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(row)
        NSLayoutConstraint.activate([
            row.topAnchor.constraint(equalTo: host.topAnchor),
            row.leadingAnchor.constraint(equalTo: host.leadingAnchor),
            row.widthAnchor.constraint(equalToConstant: width),
        ])
        let report = standardError {
            row.configure(model())
            host.layoutSubtreeIfNeeded()   // settle before measuring
            host.layoutSubtreeIfNeeded()
        }
        if ProcessInfo.processInfo.environment["OS_ACTIVITY_DT_MODE"] != nil {
            XCTAssertFalse(report.contains("Unable to simultaneously satisfy constraints"), "\(label): \(report)", file: file, line: line)
        }

        let shown: [(String, NSView)] = [("review", row.reviewLabel), ("conflicts", row.conflictsLabel),
                                         ("perri", row.perriLabel), ("mark", row.markHandledButton), ("tell", row.tellButton)]
        for (name, view) in shown { XCTAssertFalse(view.isHidden, "\(label): \(name) is shown", file: file, line: line) }
        let rects = shown.map { ($0.0, APT.rect(of: $0.1, in: host)) }
        for (i, a) in rects.enumerated() {
            for b in rects[(i + 1)...] {
                XCTAssertTrue(a.1.intersection(b.1).width < 0.5 || a.1.intersection(b.1).height < 0.5,
                              "\(label): \(a.0) \(a.1) overlaps \(b.0) \(b.1)", file: file, line: line)
            }
            XCTAssertGreaterThanOrEqual(a.1.minX, -0.5, "\(label): \(a.0) inside the row", file: file, line: line)
            XCTAssertLessThanOrEqual(a.1.maxX, width + 0.5, "\(label): \(a.0) inside the row", file: file, line: line)
        }
        let mark = APT.rect(of: row.markHandledButton, in: host), tell = APT.rect(of: row.tellButton, in: host)
        XCTAssertLessThanOrEqual(mark.maxX, tell.minX - 4, "\(label): Mark then Tell", file: file, line: line)
        XCTAssertTrue(row.mergeButton.isHidden, "\(label): no Merge beside Mark as handled", file: file, line: line)
        XCTAssertGreaterThanOrEqual(APT.rect(of: row.titleLabel, in: host).width, 40,
                                    "\(label): the title is not squeezed to nothing", file: file, line: line)
        XCTAssertFalse(row.markHandledButton.hasAmbiguousLayout, "\(label)", file: file, line: line)
    }

    func testBadgesVerdictAndMarkKeepClearAtEveryWidth() {
        for width: CGFloat in [320, 480, 900] { check(width: width, appearance: .aqua) }
    }

    func testTheSameInDarkAppearance() {
        check(width: 320, appearance: .darkAqua)
    }
}
