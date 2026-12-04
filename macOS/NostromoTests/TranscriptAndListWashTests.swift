import XCTest
import AppKit
import NostromoKit

// The transcript and the list panes take the frosted wash (docs/prds/sidebar-appearance.md, "B. Appearance":
// the Transcript and Queue-and-other-lists rows of "What every pane owes under translucency", slice 2 checks
// 1, 4, 7, 10, 13).
//
// Each pane is built the way the app builds it, inside an off-screen `MainLayout` whose `AppearanceStore` is
// injected over a throwaway defaults suite (pane opacity 0.5, Reduce Transparency off by a test flag). The
// pane carries exactly one `PaneWashView`; nothing inside it paints an opaque full-pane fill
// (`PaneWashAudit`); the inner fills (inputs, log panels, cards) are still there; at pane opacity 100% the
// wash is `Theme.bg` exactly; with Reduce Transparency on it is opaque. Windows are off-screen (alpha 0, never
// made key) and nothing here reads a display.

final class TranscriptAndListWashTests: XCTestCase {

    private typealias S = AppearanceTestSupport

    private final class FixedWindow: NSWindow {
        override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
    }

    private final class Flags {
        var reduceTransparency = false
        var increaseContrast = false
    }

    private let flags = Flags()
    private var store: AppearanceStore!
    private var focusStore: FocusStore!
    private var layout: MainLayout!
    private var windows: [NSWindow] = []
    private var savedCoalescing: TimeInterval = 0

    override func setUpWithError() throws {
        try super.setUpWithError()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("TranscriptAndListWashTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        focusStore = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
        focusStore.add(Focus(id: UUID().uuidString, agentTag: "cody", projectPath: "/Users/hammer/Code/nostromo-wash-test",
                             isBuiltIn: false, label: "Wash test focus"))

        savedCoalescing = MotherView.selectionCoalescing
        MotherView.selectionCoalescing = 0
        MotherView.requestedJobId = nil
        let suite = UserDefaults(suiteName: "TranscriptAndListWashTests.\(UUID().uuidString)")!
        let previous = MotherView.widthDefaults
        MotherView.widthDefaults = suite
        addTeardownBlock { MotherView.widthDefaults = previous }

        store = AppearanceStore(defaults: appearanceThrowawayDefaults(),
                                environment: .init(reduceTransparency: { [flags] in flags.reduceTransparency },
                                                   increaseContrast: { [flags] in flags.increaseContrast }))
        store.setPaneOpacity(0.5)
        layout = makeLayout()
    }

    override func tearDown() {
        MotherView.selectionCoalescing = savedCoalescing
        MotherView.requestedJobId = nil
        AppStore.shared.applyBrokerEventForTesting(.snapshot([]))
        for w in windows { w.orderOut(nil); w.contentView = nil }
        windows = []
        layout = nil
        super.tearDown()
    }

    // MARK: Harness

    private func makeLayout(size: NSSize = NSSize(width: 1440, height: 900)) -> MainLayout {
        var environment = SidebarController.Environment(defaults: appearanceThrowawayDefaults(),
                                                        reduceMotion: { true },
                                                        reduceTransparency: { false },
                                                        increaseContrast: { false })
        environment.approvals = ApprovalRecorder().makeStore()
        let layout = MainLayout(windowIndex: 0, displayUUID: "wash-\(UUID().uuidString)", focusStore: focusStore,
                                sidebarEnvironment: environment, appearance: store)
        let window = FixedWindow(contentRect: NSRect(origin: NSPoint(x: 40, y: 40), size: size),
                                 styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .darkAqua)
        window.contentView = layout
        window.setContentSize(size)
        window.alphaValue = 0
        window.orderFront(nil)
        windows.append(window)
        layout.needsLayout = true
        layout.layoutSubtreeIfNeeded()
        return layout
    }

    private func contentContainer() -> NSView {
        let candidates = layout.subviews.filter { type(of: $0) == NSView.self && $0 !== layout.sidebar.container }
        XCTAssertFalse(candidates.isEmpty, "found no plain NSView content container")
        return candidates.max { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }!
    }

    private func focusView() -> DynamicFocusView {
        DynamicFocusView(focus: focusStore.focuses.last!, windowId: "wash-\(UUID().uuidString.prefix(6))")
    }

    /// Puts `pane` in the window's content container at a pane-like size and lays it out.
    @discardableResult
    private func place<V: NSView>(_ pane: V) -> V {
        pane.frame = NSRect(x: 0, y: 0, width: 1000, height: 700)
        contentContainer().addSubview(pane)
        pane.layoutSubtreeIfNeeded()
        return pane
    }

    /// A pane as `DynamicFocusView.makeLeafView` builds it (its wash included), placed in the window.
    private func leaf(_ paneId: String) -> NSView {
        place(focusView().makeLeafView(paneId: paneId, reusing: nil))
    }

    /// A pane built directly (for the ones that take a store or defaults), given the wash `makeLeafView` gives.
    private func washed<V: NSView>(_ pane: V, paneId: String) -> V {
        if PaneWashView.kind(in: pane) == nil {
            PaneWashView.install(in: pane, kind: DynamicFocusView.washKind(forPaneId: paneId))
        }
        return place(pane)
    }

    private func descendants(of view: NSView) -> [NSView] { view.subviews + view.subviews.flatMap { descendants(of: $0) } }

    private func first<T: NSView>(_ type: T.Type, in view: NSView) -> T? {
        descendants(of: view).compactMap { $0 as? T }.first
    }

    /// Tells the store the accessibility display options changed and spins the main run loop until `condition`
    /// holds (the store hears the notification on the main queue). Posts again each pass, so a notification
    /// that raced the observer's registration cannot leave the test waiting.
    private func announceAccessibilityChange(until condition: () -> Bool, timeout: TimeInterval = 10) {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition(), Date() < deadline {
            NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
            RunLoop.main.run(until: Date().addingTimeInterval(0.05))
        }
    }

    private func alpha(_ c: CGColor?) -> Double { c.map { S.rgb($0).3 } ?? 0 }

    /// The checks every converted pane owes: one wash of `kind` (and none nested), no opaque fill over it, and
    /// the wash is the base at 100% and opaque under Reduce Transparency.
    private func assertWashed(_ pane: NSView, kind: PaneKind, ignoring inner: [AnyClass] = [],
                              _ name: String, file: StaticString = #filePath, line: UInt = #line) {
        let washes = [pane].compactMap { $0 as? PaneWashView } + descendants(of: pane).compactMap { $0 as? PaneWashView }
        XCTAssertEqual(washes.count, 1, "\(name): exactly one wash in the pane, none nested", file: file, line: line)
        XCTAssertTrue(pane.subviews.first === washes.first, "\(name): the wash is at the back of the pane", file: file, line: line)
        guard let wash = washes.first else { return }
        XCTAssertEqual(wash.kind, kind, name, file: file, line: line)

        let fills = PaneWashAudit.opaqueFills(in: pane, ignoring: inner)
        XCTAssertTrue(fills.isEmpty, "\(name): opaque fills over the wash: \(fills.map { String(describing: type(of: $0)) })",
                      file: file, line: line)

        XCTAssertTrue(S.sameComponents(wash.layer?.backgroundColor, store.resolved.washColor(for: kind).cgColor, accuracy: 1e-3),
                      "\(name): the wash is the resolved wash colour", file: file, line: line)
        XCTAssertEqual(alpha(wash.layer?.backgroundColor), 0.5, accuracy: 1e-3, "\(name): at pane opacity 0.5", file: file, line: line)

        store.setPaneOpacity(1)
        XCTAssertTrue(S.sameComponents(wash.layer?.backgroundColor, Theme.bg.cgColor, accuracy: 1e-6),
                      "\(name): at 100% the wash is Theme.bg exactly", file: file, line: line)
        store.setPaneOpacity(0.5)

        flags.reduceTransparency = true
        announceAccessibilityChange { self.alpha(wash.layer?.backgroundColor) >= 1 - 1e-6 }
        XCTAssertEqual(alpha(wash.layer?.backgroundColor), 1, accuracy: 1e-6, "\(name): opaque under Reduce Transparency",
                       file: file, line: line)
        flags.reduceTransparency = false
        announceAccessibilityChange { self.alpha(wash.layer?.backgroundColor) <= 0.5 + 1e-3 }
    }

    // MARK: Transcript

    func testTheTranscriptCarriesOneTranscriptWashAndNoOpaqueFill() {
        let repl = leaf("repl")
        XCTAssertTrue(repl is ReplView)
        assertWashed(repl, kind: .transcript, ignoring: [ChatTextView.self], "transcript")
    }

    func testTheTranscriptBodyToolbarInputBarAndQuickActionStripPaintNothing() throws {
        let repl = leaf("repl")
        XCTAssertTrue(S.isClear(repl.layer?.backgroundColor), "the transcript's own layer")
        let bar = try XCTUnwrap(first(ReplInputBar.self, in: repl))
        XCTAssertTrue(S.isClear(bar.layer?.backgroundColor), "the input bar is a strip of the pane")
        let strip = try XCTUnwrap(first(QuickActionStripView.self, in: repl), "the default quick actions are shown")
        XCTAssertTrue(S.isClear(strip.layer?.backgroundColor), "the quick action strip is a strip of the pane")
        let toolbar = try XCTUnwrap(descendants(of: repl).first { v in v.subviews.contains { ($0 as? NSButton)?.title == "⌧ New session" } },
                                    "the toolbar strip")
        XCTAssertTrue(S.isClear(toolbar.layer?.backgroundColor), "the toolbar is a full-width header of the pane")
    }

    func testTheMessageInputKeepsItsFill() throws {
        let repl = leaf("repl")
        let bar = try XCTUnwrap(first(ReplInputBar.self, in: repl))
        XCTAssertTrue(bar.textView.drawsBackground)
        XCTAssertTrue(S.sameComponents(bar.textView.backgroundColor, NSColor(white: 0.14, alpha: 1), accuracy: 1e-6),
                      "the input is white 0.14, as before")
    }

    // MARK: Mother

    private func job(_ id: String) -> MotherJob {
        MotherJob(id: id, state: "running", repo: "nostromo", isolation: "none", title: "Job \(id)",
                  createdAt: Date(), startedAt: Date(), finishedAt: nil, planPath: nil,
                  question: nil, pausedReason: nil, adherenceStatus: nil, currentTier: nil)
    }

    private func selectAJob(in mother: MotherView) {
        let jobs = [job("wash-1")]
        AppStore.shared.applyBrokerEventForTesting(.snapshot(jobs))
        let deadline = Date().addingTimeInterval(10)
        while mother.listedJobIds != Set(jobs.map(\.id)), Date() < deadline {
            RunLoop.main.run(until: Date().addingTimeInterval(0.01))
        }
        mother.listDidSelect(jobs[0])
        mother.layoutSubtreeIfNeeded()
    }

    func testMotherCarriesOneListWashWithAJobSelected() throws {
        let mother = try XCTUnwrap(leaf("mother_queue") as? MotherView)
        selectAJob(in: mother)
        XCTAssertNotNil(mother.shownDetail, "precondition: a job detail is built")
        assertWashed(mother, kind: .list, ignoring: [GuidanceTextView.self], "mother")
    }

    func testMotherStripsAndJobDetailPaintNothingButKeepTheirInnerFills() throws {
        let mother = try XCTUnwrap(leaf("mother_queue") as? MotherView)
        selectAJob(in: mother)
        XCTAssertTrue(S.isClear(mother.layer?.backgroundColor), "the pane's own layer")
        for type in [MotherCountsStrip.self, MotherQuotaStrip.self, MotherLimiterStrip.self] as [NSView.Type] {
            let strip = try XCTUnwrap(descendants(of: mother).first { $0.isKind(of: type) }, "\(type)")
            XCTAssertTrue(S.isClear(strip.layer?.backgroundColor), "\(type) is a full-width header of the pane")
        }
        let detail = try XCTUnwrap(mother.shownDetail)
        XCTAssertTrue(S.isClear(detail.layer?.backgroundColor), "the job detail has no fill of its own")
        XCTAssertTrue(S.sameComponents(detail.logScrollView.layer?.backgroundColor, NSColor(white: 0.09, alpha: 1).cgColor, accuracy: 1e-6),
                      "the log panel keeps its fill")
    }

    func testTheAuthoredPrOverviewInsideMotherPaintsNothing() throws {
        let mother = try XCTUnwrap(leaf("mother_queue") as? MotherView)
        let overview = mother.overviewView
        XCTAssertTrue(S.isClear(overview.layer?.backgroundColor))
        XCTAssertTrue(PaneWashAudit.opaqueFills(in: overview, ignoring: []).isEmpty)
        XCTAssertEqual(descendants(of: overview).filter { $0 is PaneWashView }.count, 0, "no wash of its own")
    }

    // MARK: Tracker

    func testTheTrackerCarriesOneListWashAndNoOpaqueFill() throws {
        let tag = TrackerPaneFx.uniqueTag()
        let trackerStore = TrackerPaneFx.makeImmediateStore()
        let pane = TrackerPaneView(tag: tag, store: trackerStore, now: { TrackerPaneFx.now }, reduceMotion: { true },
                                   pasteboard: rigPrivatePasteboard(self), schedule: { _, _ in },
                                   timeZone: TrackerPaneFx.utc, tickInterval: nil)
        trackerStore.ingest(try TrackerBoardScript(tag: tag).message())
        let tracker = washed(pane, paneId: "tracker")
        XCTAssertTrue(S.isClear(tracker.layer?.backgroundColor))
        assertWashed(tracker, kind: .list, "tracker")
        XCTAssertTrue(S.sameComponents(TrackerTheme.background, Theme.bg), "the base colour the tests composite over is unchanged")
    }

    // MARK: Teri

    private func makeTeri(tab: TeriTab) -> TeriSurfaceView {
        let surface = TeriSurfaceView(store: WorkStore(), defaults: appearanceThrowawayDefaults(), center: NotificationCenter())
        let placed = washed(surface, paneId: "teri_surface")
        placed.select(tab)
        placed.layoutSubtreeIfNeeded()
        return placed
    }

    func testTeriPicksCarriesOneListWashAndNoOpaqueFill() {
        let teri = makeTeri(tab: .picks)
        XCTAssertTrue(S.isClear(teri.layer?.backgroundColor))
        assertWashed(teri, kind: .list, "teri picks")
    }

    func testTeriWorkListAndDetailCarryNoFillOfTheirOwn() throws {
        let teri = makeTeri(tab: .todos)
        let list = try XCTUnwrap(first(WorkListView.self, in: teri), "the todos tab hosts a work list")
        XCTAssertTrue(S.isClear(list.layer?.backgroundColor))
        let outline = try XCTUnwrap(first(NSOutlineView.self, in: list))
        XCTAssertEqual(outline.backgroundColor.alphaComponent, 0, "an outline with a colour would paint opaque")
        assertWashed(teri, kind: .list, "teri todos")
    }

    // MARK: Fred

    private func decodeMailbox() throws -> MailboxSnapshot {
        let iso = ISO8601DateFormatter()
        let now = Date()
        let object: [String: Any] = [
            "generated_at": iso.string(from: now), "state": "fresh", "unread_count": 1, "stale": false,
            "items": [["id": "m-0", "from": "Alice", "subject": "Quarterly numbers",
                       "received_at": iso.string(from: now.addingTimeInterval(-600)), "vip": false, "is_invite": false,
                       "is_read": false, "web_link": "https://outlook.office.com/m/0"]],
        ]
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        return try decoder.decode(MailboxSnapshot.self, from: JSONSerialization.data(withJSONObject: object))
    }

    private func decodeDetail() throws -> WorkItemDetail {
        let object: [String: Any] = [
            "item_id": "mail:m-0", "title": "Quarterly numbers", "fields": [["From", "Alice <alice@example.com>"]],
            "markdown": "Hello", "files": [String](), "links": [[String: String]](),
        ]
        return try JSONDecoder().decode(WorkItemDetail.self, from: JSONSerialization.data(withJSONObject: object))
    }

    func testFredCarriesOneListWashAndItsDetailAddsNoSecondOne() throws {
        let detail = try decodeDetail()
        let actions = FredDetailActions(requestDetail: { _, done in done(.success(detail)) },
                                        seedFred: { _, done in done(nil) },
                                        open: { _ in })
        let surface = FredSurfaceView(model: FredSurfaceModel(mailbox: try decodeMailbox(), calendar: nil, isConnected: true),
                                      detail: actions)
        let fred = washed(surface, paneId: "fred_hud")
        fred.selectInboxRow(0)
        fred.layoutSubtreeIfNeeded()
        let shown = try XCTUnwrap(fred.detailView, "precondition: the detail is shown")
        XCTAssertTrue(S.isClear(fred.layer?.backgroundColor))
        XCTAssertTrue(S.isClear(shown.layer?.backgroundColor), "the detail is a body of the pane")
        assertWashed(fred, kind: .list, ignoring: [NSTextView.self], "fred")
    }

    // MARK: The floor still holds

    func testTextOnTheTranscriptAndListWashMeetsTheFloorAtHalfOpacity() {
        XCTAssertEqual(S.floorFailures(store.resolved, kinds: [.transcript, .list], dim: store.resolved.drawnDim), [],
                       "defaults at pane opacity 0.5")
        store.setBackdrop(.customColor)
        store.setCustomColor(S.white)
        store.setBackdropDim(0)
        XCTAssertEqual(S.floorFailures(store.resolved, kinds: [.transcript, .list], dim: store.resolved.drawnDim), [],
                       "the pale custom colour, no dim, 50% panes")
    }
}
