import XCTest
import AppKit

// Hardening of the Stand-up tab: what a frame must look like to be believed, no request without the
// feature, no report text in UserDefaults, Space folds like Return, report text is cleaned only as drawn,
// and links/paths are opened only when they are plausibly the daemon's own.

private func waitUntil(_ timeout: TimeInterval = 5, _ condition: () -> Bool) -> Bool {
    let deadline = Date().addingTimeInterval(timeout)
    while !condition() {
        if Date() > deadline { return false }
        RunLoop.main.run(until: Date().addingTimeInterval(0.01))
    }
    return true
}

private func settle(_ seconds: TimeInterval = 0.05) {
    RunLoop.main.run(until: Date().addingTimeInterval(seconds))
}

private func spaceKey(flags: NSEvent.ModifierFlags = []) -> NSEvent {
    NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0,
                     windowNumber: 0, context: nil, characters: " ", charactersIgnoringModifiers: " ",
                     isARepeat: false, keyCode: 49)!
}

private func returnKey() -> NSEvent {
    NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0,
                     windowNumber: 0, context: nil, characters: "\r", charactersIgnoringModifiers: "\r",
                     isARepeat: false, keyCode: 36)!
}

// MARK: - Frames that are not recognisably a stand-up state or day

final class StandupFrameValidationTests: XCTestCase {
    private typealias F = StandupFixtures
    private var client: NostromodClient!

    override func setUp() {
        super.setUp()
        client = NostromodClient(socketPath: "/dev/null")
    }

    private func decode(_ frame: F.JSON) throws -> ServerMsg {
        let raw = try JSONSerialization.data(withJSONObject: frame)
        return client.decode(type_: try XCTUnwrap(frame["type"] as? String), json: frame, raw: raw)
    }

    private func isIgnored(_ message: ServerMsg) -> Bool {
        if case .unknown = message { return true }
        return false
    }

    private func malformedStateFrames() throws -> [(String, F.JSON)] {
        let golden = try F.json("state-f1-today")
        return [
            ("empty state", try F.editState(golden) { $0.removeAll() }),
            ("wrong types", try F.editState(golden) { $0 = ["folder": 5, "days": "junk", "latest": 5] }),
            ("no today", try F.editState(golden) { $0.removeValue(forKey: "today") }),
            ("today not a string", try F.editState(golden) { $0["today"] = 20261202 }),
            ("no folder", try F.editState(golden) { $0.removeValue(forKey: "folder") }),
            ("folder not a string", try F.editState(golden) { $0["folder"] = 5 }),
            ("days not an array", try F.editState(golden) { $0["days"] = "junk" }),
            ("days an object", try F.editState(golden) { $0["days"] = ["date": "2026-12-02"] }),
        ]
    }

    func testAFrameThatIsNotRecognisablyAStateIsIgnored() throws {
        for (what, frame) in try malformedStateFrames() {
            XCTAssertTrue(isIgnored(try decode(frame)), "\(what) must not become a standup_state message")
        }
    }

    func testAnIgnoredFrameLeavesTheStoreAndTheDrawnTreeUnchanged() throws {
        let store = StandupStore()
        let good = try F.state("state-f1-today")
        let window = makeRigWindow(self, size: NSSize(width: 500, height: 700))
        let view = StandupReportView()
        view.frame = window.contentView!.bounds
        window.contentView!.addSubview(view)
        store.apply(state: good)
        view.apply(state: store.state, featureAvailable: true)
        view.layoutSubtreeIfNeeded()
        settle()
        let rowsBefore = view.outline.numberOfRows
        XCTAssertGreaterThan(rowsBefore, 0)

        for (what, frame) in try malformedStateFrames() {
            if case .standupState(let state) = try decode(frame) { store.apply(state: state) }
            view.apply(state: store.state, featureAvailable: true)
            view.layoutSubtreeIfNeeded()
            settle()
            XCTAssertEqual(store.state, good, what)
            XCTAssertEqual(view.outline.numberOfRows, rowsBefore, "\(what): the drawn tree is unchanged")
            XCTAssertTrue(view.isTreeVisible, what)
        }
    }

    func testAnUnknownEnumValueIsStillAcceptedAndUpdatesTheState() throws {
        let store = StandupStore()
        store.apply(state: try F.state("state-f1-today"))
        let frame = try F.editState(try F.json("state-f1-today")) { $0["folder"] = "weird" }

        guard case .standupState(let state) = try decode(frame) else {
            return XCTFail("an unknown folder value is degraded, not rejected")
        }
        store.apply(state: state)

        XCTAssertEqual(store.state?.folder, .unknown)
        XCTAssertEqual(store.state?.latest?.digest, state.latest?.digest)
    }

    func testADayReplyWithAMissingOrGarbledResultStillEndsItsRequestAsAFailure() throws {
        let results: [(String, Any?)] = [("missing", nil), ("a number", 5), ("a string", "junk"), ("an array", [1, 2])]
        for (what, result) in results {
            let store = StandupStore()
            var sent: [StandupDayRequestFrame] = []
            store.sendFrame = { sent.append($0) }
            store.requestDay("2026-12-01")
            let id = try XCTUnwrap(sent.first?.requestId)
            var frame: F.JSON = ["type": "standup_day", "request_id": id]
            if let result { frame["result"] = result }

            guard case .standupDay(let requestId, let day) = try decode(frame) else {
                return XCTFail("\(what): a reply carrying a request id is still a standup_day message")
            }
            XCTAssertEqual(requestId, id, what)
            XCTAssertNil(day, what)
            XCTAssertFalse(store.requestFailed(date: "2026-12-01"), "\(what): still pending before the reply is applied")

            store.resolve(day: day, requestId: requestId)

            XCTAssertTrue(store.requestFailed(date: "2026-12-01"), "\(what): the pending request ends in failure")
            XCTAssertNil(store.day(for: "2026-12-01"), what)
        }
    }

    func testADayReplyWithNoRequestIdIsIgnored() throws {
        XCTAssertTrue(isIgnored(try decode(["type": "standup_day", "result": ["status": "err"]])))
    }
}

// MARK: - requestDay needs the feature

final class StandupRequestGuardTests: XCTestCase {
    private typealias F = StandupFixtures

    private final class Sent { var frames: [StandupDayRequestFrame] = [] }

    private var suites: [String] = []

    override func tearDown() {
        for name in suites { UserDefaults(suiteName: name)?.removePersistentDomain(forName: name) }
        suites.removeAll()
        super.tearDown()
    }

    private func makeRig(featureAvailable: Bool) throws -> (surface: TeriSurfaceView, store: StandupStore, sent: Sent) {
        let store = StandupStore()
        let sent = Sent()
        store.sendFrame = { sent.frames.append($0) }
        store.featureAvailable = featureAvailable
        store.apply(state: try F.decodeState(try F.editState(try F.json("state-today-skipped")) { $0["last_good"] = "2026-12-01" }))
        let name = "nostromo.tests.standupGuard.\(UUID().uuidString)"
        suites.append(name)
        let window = makeRigWindow(self, size: NSSize(width: 1000, height: 700))
        let surface = TeriSurfaceView(store: WorkStore(), standup: store, defaults: UserDefaults(suiteName: name)!,
                                      center: NotificationCenter(), scheduler: .main)
        surface.frame = window.contentView!.bounds
        window.contentView!.addSubview(surface)
        surface.layoutSubtreeIfNeeded()
        surface.select(.standup)
        settle(0.1)
        return (surface, store, sent)
    }

    func testWithoutTheFeatureNoRequestIsSentFromAnyEntryPoint() throws {
        let rig = try makeRig(featureAvailable: false)

        rig.store.requestDay("2026-12-01")
        rig.store.requestDay("2026-11-30")
        rig.surface.standupView.onOpenLastGood?()   // "Show the last good report"
        settle(0.1)

        XCTAssertTrue(rig.sent.frames.isEmpty, "\(rig.sent.frames.map(\.date))")
    }

    func testWithTheFeatureOneRequestIsSent() throws {
        let rig = try makeRig(featureAvailable: true)

        rig.store.requestDay("2026-11-30")
        XCTAssertEqual(rig.sent.frames.map(\.date), ["2026-11-30"])

        rig.surface.standupView.onOpenLastGood?()
        XCTAssertEqual(rig.sent.frames.map(\.date), ["2026-11-30", "2026-12-01"])
    }

    func testTheLastGoodButtonRequestsExactlyOneFrameWhenTheFeatureIsAvailable() throws {
        let rig = try makeRig(featureAvailable: true)
        rig.surface.standupView.onOpenLastGood?()
        XCTAssertEqual(rig.sent.frames.map(\.date), ["2026-12-01"])
    }
}

// MARK: - Display and persistence of report text

final class StandupDisplayAndPersistenceTests: XCTestCase {
    private typealias F = StandupFixtures

    private var suites: [String] = []

    override func tearDown() {
        for name in suites { UserDefaults(suiteName: name)?.removePersistentDomain(forName: name) }
        suites.removeAll()
        super.tearDown()
    }

    private func makeDefaults() -> UserDefaults {
        let name = "nostromo.tests.standupHardening.\(UUID().uuidString)"
        suites.append(name)
        return UserDefaults(suiteName: name)!
    }

    // MARK: storedKey

    func testAKeylessSegmentIsStoredAsAStableHashWithNoTitleText() {
        let key = "t:Quarterly secrets"
        let stored = StandupDisplay.storedKey(key)

        XCTAssertFalse(stored.contains("Quarterly"))
        XCTAssertFalse(stored.contains("secrets"))
        XCTAssertFalse(stored.isEmpty)
        XCTAssertEqual(stored, StandupDisplay.storedKey(key), "stable across calls")
        XCTAssertNotEqual(stored, StandupDisplay.storedKey("t:Another title"))
    }

    func testKeyedSegmentsAndItemIdsAreStoredAsTheyAre() {
        for key in ["personal", "carefeed/referrals/done", "item:rm-1221", "item:rm-1221/ticket", "item:rm-1244/d/0/1"] {
            XCTAssertEqual(StandupDisplay.storedKey(key), key)
        }
    }

    func testOnlyTheKeylessSegmentsOfAJoinedPathAreReplaced() {
        let stored = StandupDisplay.storedKey("carefeed/t:Hidden child/t:Deeper title/done")
        let parts = stored.split(separator: "/", omittingEmptySubsequences: false)

        XCTAssertEqual(parts.count, 4)
        XCTAssertEqual(parts.first, "carefeed")
        XCTAssertEqual(parts.last, "done")
        XCTAssertFalse(stored.contains("Hidden"))
        XCTAssertFalse(stored.contains("Deeper"))
        XCTAssertFalse(stored.contains("t:"))
        XCTAssertEqual(stored, StandupDisplay.storedKey("carefeed/t:Hidden child/t:Deeper title/done"))
    }

    // MARK: Keyless sections through the views

    private static let topTitle = "Secret plans"
    private static let childTitle = "Hidden child"

    /// The golden with its `personal` section (and its nostromo child) made keyless: a path of `t:<title>`.
    private func keylessState() throws -> StandupState {
        var frame = try F.editSection(try F.json("state-f1-today"), path: "personal") {
            $0["path"] = "t:\(Self.topTitle)"; $0["title"] = Self.topTitle
        }
        frame = try F.editSection(frame, path: "personal/nostromo") {
            $0["path"] = "t:\(Self.topTitle)/t:\(Self.childTitle)"; $0["title"] = Self.childTitle
        }
        return try F.decodeState(frame)
    }

    private func rows(_ view: StandupReportView) -> [StandupOutlineNode] {
        (0..<view.outline.numberOfRows).compactMap { view.nodeAt(row: $0) }
    }

    private func topSection(_ view: StandupReportView) throws -> StandupOutlineNode {
        try XCTUnwrap(rows(view).first { $0.isSection && $0.plainText.hasPrefix(Self.topTitle) })
    }

    private func makeView(window: NSWindow? = nil) -> (StandupReportView, NSWindow) {
        let window = window ?? makeRigWindow(self, size: NSSize(width: 500, height: 700))
        let view = StandupReportView()
        view.frame = window.contentView!.bounds
        view.autoresizingMask = [.width, .height]
        window.contentView!.addSubview(view)
        view.layoutSubtreeIfNeeded()
        return (view, window)
    }

    private func show(_ state: StandupState, in view: StandupReportView) {
        view.apply(state: state, featureAvailable: true)
        view.layoutSubtreeIfNeeded()
        settle()
        view.layoutSubtreeIfNeeded()
    }

    func testRowForKeyAndSelectKeyAcceptTheRawKeyOfAKeylessSection() throws {
        let (view, _) = makeView()
        show(try keylessState(), in: view)
        let section = try topSection(view)
        let row = try XCTUnwrap(view.row(forKey: section.key), "raw key resolves")
        XCTAssertTrue(view.nodeAt(row: row) === section)
        view.select(key: section.key)
        XCTAssertEqual(view.outline.selectedRow, row)
    }

    func testFoldingAKeylessSectionReportsNoTitleTextAndTheFoldIsRestoredFromWhatWasReported() throws {
        let state = try keylessState()
        let (view, _) = makeView()
        var reported: [([String], StandupExpansion)] = []
        view.onFoldChange = { reported.append(($0, $1)) }
        show(state, in: view)
        let section = try topSection(view)
        let childRows = section.children.count
        XCTAssertGreaterThan(childRows, 0)

        view.outline.collapseItem(section)

        let (collapsed, expansion) = try XCTUnwrap(reported.last)
        XCTAssertEqual(collapsed.count, 1)
        for text in [Self.topTitle, Self.childTitle] {
            XCTAssertFalse(collapsed.joined().contains(text), "collapsed paths: \(collapsed)")
            XCTAssertFalse(expansion.ids.joined().contains(text))
        }

        let (relaunched, _) = makeView()
        relaunched.restore(collapsedPaths: collapsed, expansion: expansion, selectedPath: nil)
        show(state, in: relaunched)
        let again = try topSection(relaunched)
        XCTAssertFalse(relaunched.outline.isItemExpanded(again), "the section is still folded")
        XCTAssertNil(rows(relaunched).first { $0.key == "item:p-1" }, "its items stay hidden")
    }

    func testTheSurfaceStoresNoReportTitleAndAFoldedAndSelectedKeylessSectionSurvivesARelaunch() throws {
        let state = try keylessState()
        let defaults = makeDefaults()

        func makeSurface() -> (TeriSurfaceView, NSWindow) {
            let store = StandupStore()
            store.apply(state: state)
            let window = makeRigWindow(self, size: NSSize(width: 1000, height: 700))
            let surface = TeriSurfaceView(store: WorkStore(), standup: store, defaults: defaults,
                                          center: NotificationCenter(), scheduler: .main)
            surface.frame = window.contentView!.bounds
            window.contentView!.addSubview(surface)
            surface.layoutSubtreeIfNeeded()
            surface.select(.standup)
            return (surface, window)
        }

        let (surface, _) = makeSurface()
        XCTAssertTrue(waitUntil { surface.standupView.isTreeVisible })
        let view = surface.standupView
        let section = try topSection(view)
        let sectionRow = view.outline.row(forItem: section)
        view.outline.selectRowIndexes(IndexSet(integer: sectionRow), byExtendingSelection: false)
        view.outline.collapseItem(section)
        XCTAssertTrue(waitUntil(3) {
            let saved = TeriViewState.load(from: defaults)[.standup]
            return !(saved.collapsedSectionPaths ?? []).isEmpty && saved.selectedPath != nil
        })

        let saved = TeriViewState.load(from: defaults)[.standup]
        let everything = ((saved.collapsedSectionPaths ?? []) + [saved.selectedPath ?? ""]).joined(separator: "|")
        XCTAssertFalse(everything.contains(Self.topTitle), everything)
        XCTAssertFalse(everything.contains(Self.childTitle), everything)
        let blob = String(decoding: defaults.data(forKey: TeriViewState.defaultsKey) ?? Data(), as: UTF8.self)
        XCTAssertFalse(blob.contains(Self.topTitle), "no title text in what is written to defaults")
        XCTAssertFalse(blob.contains(Self.childTitle))

        let (again, _) = makeSurface()
        XCTAssertTrue(waitUntil { again.standupView.isTreeVisible })
        let restored = try topSection(again.standupView)
        XCTAssertFalse(again.standupView.outline.isItemExpanded(restored), "the fold survives a relaunch")
        XCTAssertTrue(waitUntil { again.standupView.currentSelection?.key == "t:\(Self.topTitle)" },
                      "the selection survives a relaunch: \(String(describing: again.standupView.currentSelection?.key))")
    }

    // MARK: Space

    func testSpaceFoldsAndUnfoldsTheSelectedRowLikeReturnAndNeverFallsThroughToTypeSelect() throws {
        let (view, _) = makeView()
        show(try F.state("state-f1-today"), in: view)

        for event in [spaceKey(), returnKey()] {
            view.select(key: "item:rm-1244")
            let item = try XCTUnwrap(view.nodeAt(row: try XCTUnwrap(view.row(forKey: "item:rm-1244"))))
            XCTAssertFalse(view.outline.isItemExpanded(item))
            XCTAssertTrue(view.outline.handleKey(event))
            XCTAssertTrue(view.outline.isItemExpanded(item))
            XCTAssertTrue(view.outline.handleKey(event))
            XCTAssertFalse(view.outline.isItemExpanded(item))
        }

        view.select(key: "personal")
        let section = try XCTUnwrap(view.nodeAt(row: try XCTUnwrap(view.row(forKey: "personal"))))
        XCTAssertTrue(view.outline.isItemExpanded(section))
        XCTAssertTrue(view.outline.handleKey(spaceKey()))
        XCTAssertFalse(view.outline.isItemExpanded(section), "Space folds a section too")
        XCTAssertTrue(view.outline.handleKey(spaceKey()))
        XCTAssertTrue(view.outline.isItemExpanded(section))
    }

    func testSpaceOnALeafRowIsStillHandled() throws {
        let (view, _) = makeView()
        show(try F.state("state-f1-today"), in: view)
        let leaf = try XCTUnwrap((0..<view.outline.numberOfRows).first { !(view.nodeAt(row: $0)?.isExpandable ?? true) })
        view.outline.selectRowIndexes(IndexSet(integer: leaf), byExtendingSelection: false)
        XCTAssertTrue(view.outline.handleKey(spaceKey()), "Space never falls through to type-select")
    }

    // MARK: Display cleaning

    func testInvisibleAndBidiCharactersAreCleanedWhereDrawnButTheModelIsUntouched() throws {
        let dirty = "Ship\u{202E}it\u{200B}now"
        let frame = try F.editItem(try F.json("state-f1-today"), id: "rm-1221") { $0["headline"] = dirty }
        let state = try F.decodeState(frame)
        let item = try XCTUnwrap(F.items(in: state).first { $0.id == "rm-1221" })
        XCTAssertEqual(Array(item.headline.utf8), Array(dirty.utf8), "the model keeps the wire bytes")

        let (view, _) = makeView()
        show(state, in: view)
        let node = try XCTUnwrap(view.nodeAt(row: try XCTUnwrap(view.row(forKey: "item:rm-1221"))))
        let cell = try XCTUnwrap(view.rowCell(atRow: try XCTUnwrap(view.row(forKey: "item:rm-1221"))))

        func assertClean(_ text: String, _ what: String) {
            XCTAssertFalse(text.unicodeScalars.contains { $0.value == 0x202E || $0.value == 0x200B }, "\(what): \(text)")
            XCTAssertTrue(text.contains("Shipitnow"), "\(what): \(text)")
        }
        assertClean(node.plainText, "plainText")
        assertClean(node.attributedText(level: 0).string, "attributedText")
        assertClean(node.accessibilityText, "accessibilityText")
        assertClean(cell.field.attributedStringValue.string, "the drawn cell")

        let detail = StandupDetailView()
        detail.show(.item(item), day: state.latest, jiraHost: state.jiraHost)
        assertClean(detail.shownText, "detail text")

        XCTAssertEqual(Array(item.headline.utf8), Array(dirty.utf8), "drawing never rewrites the model")
    }

    func testDetailNodeTextIsCleanedWhereDrawn() throws {
        let dirty = "Check\u{202E}this\u{200B}out"
        let frame = try F.editItem(try F.json("state-f1-today"), id: "rm-1221") {
            $0["details"] = [["label": "note", "text": dirty, "children": [Any]()]]
        }
        let state = try F.decodeState(frame)
        let item = try XCTUnwrap(F.items(in: state).first { $0.id == "rm-1221" })
        let node = StandupOutlineNode.build([try XCTUnwrap(state.latest?.report?.sections.first)])
            .flatMap { [$0] + $0.descendants }.first { $0.key == "item:rm-1221/d/0" }
        let detail = try XCTUnwrap(node)

        XCTAssertTrue(detail.plainText.contains("Checkthisout"), detail.plainText)
        XCTAssertFalse(detail.accessibilityText.unicodeScalars.contains { $0.value == 0x202E || $0.value == 0x200B })
        XCTAssertEqual(item.details.first?.text, dirty)
    }

    // MARK: Layout

    func testTheTreeBuildsAtTheMinimumListWidthInTheLightAppearance() throws {
        let window = makeRigWindow(self, size: NSSize(width: 280, height: 700), appearance: NSAppearance(named: .aqua))
        let (view, _) = makeView(window: window)
        show(try F.state("state-f1-today"), in: view)

        XCTAssertGreaterThan(view.outline.numberOfRows, 0)
        for row in 0..<view.outline.numberOfRows {
            XCTAssertNotNil(view.rowCell(atRow: row), "row \(row) draws")
            XCTAssertGreaterThan(view.outline.rect(ofRow: row).height, 0, "row \(row) has a height")
        }
    }
}

// MARK: - Links and paths

final class StandupLinkAndPathPolicyTests: XCTestCase {
    private typealias F = StandupFixtures

    private func url(_ s: String) -> URL { URL(string: s)! }

    func testALinkWithAPortOrCredentialsIsNotAllowed() {
        for link in ["https://github.com:444/x", "https://github.com:443/x", "https://user@github.com/x",
                     "https://user:pw@github.com/x"] {
            XCTAssertFalse(StandupLinkPolicy.isAllowed(url(link), jiraHost: nil), link)
        }
        XCTAssertFalse(StandupLinkPolicy.isAllowed(url("https://example.atlassian.net:8443/browse/X-1"),
                                                   jiraHost: "example.atlassian.net"))
        XCTAssertTrue(StandupLinkPolicy.isAllowed(url("https://github.com/a/b/pull/1"), jiraHost: nil))
        XCTAssertTrue(StandupLinkPolicy.isAllowed(url("https://example.atlassian.net/browse/X-1"),
                                                  jiraHost: "example.atlassian.net"))
    }

    func testOnlyAnAbsolutePathStrictlyInsideTheFolderIsInside() {
        let folder = "/Users/someone/.claude/standup-reports"
        XCTAssertTrue(StandupLinkPolicy.isInsideReportsFolder("\(folder)/2026-12-01.md", folder: folder))
        XCTAssertTrue(StandupLinkPolicy.isInsideReportsFolder("\(folder)/sub/2026-12-01.md", folder: folder))

        for path in ["/tmp/2026-12-01.md",
                     "\(folder)/../secrets.md",
                     "\(folder)/a/../../b.md",
                     "standup-reports/2026-12-01.md",
                     "2026-12-01.md",
                     folder,
                     "\(folder)/",
                     "\(folder)-evil/x.md",
                     ""] {
            XCTAssertFalse(StandupLinkPolicy.isInsideReportsFolder(path, folder: folder), path)
        }
    }

    func testTheDefaultFolderIsTheDaemonsReportsFolderUnderHome() {
        XCTAssertTrue(StandupLinkPolicy.isInsideReportsFolder(NostromoHome.current.path + "/.claude/standup-reports/x.md"))
        XCTAssertFalse(StandupLinkPolicy.isInsideReportsFolder(NostromoHome.current.path + "/.claude/x.md"))
    }

    func testTheMarkdownTargetIsOfferedOnlyForAFileInsideTheReportsFolder() throws {
        let inside = NostromoHome.current.path + "/.claude/standup-reports/x.md"
        let outsides = ["/tmp/standup-2026-12-02.md", "/etc/hosts", "standup-reports/x.md",
                        NostromoHome.current.path + "/.claude/standup-reports/../x.md"]

        func targets(_ path: String) throws -> [WorkOpenTarget] {
            let frame = try F.editLatest(try F.json("state-f1-today")) { $0["md_path"] = path; $0["has_md"] = true }
            let state = try F.decodeState(frame)
            let section = try XCTUnwrap(state.latest?.report?.sections.first)
            return StandupDetailView.targets(for: .section(section), day: state.latest, jiraHost: state.jiraHost)
        }

        XCTAssertTrue(try targets(inside).contains(.path(label: "Open the Markdown file", path: inside)))
        for path in outsides {
            XCTAssertFalse(try targets(path).contains { if case .path = $0 { return true } else { return false } }, path)
        }
    }
}

// MARK: - A day that could not be fetched

final class StandupDayFailureTests: XCTestCase {
    private typealias F = StandupFixtures
    private final class Sent { var frames: [StandupDayRequestFrame] = [] }

    private let failureLine = "That day's report could not be loaded."

    private struct Rig {
        let surface: TeriSurfaceView
        let store: StandupStore
        let sent: Sent
        var view: StandupReportView { surface.standupView }
    }

    private var suites: [String] = []

    override func tearDown() {
        for name in suites { UserDefaults(suiteName: name)?.removePersistentDomain(forName: name) }
        suites.removeAll()
        super.tearDown()
    }

    private func makeRig(timeout: TimeInterval? = nil) throws -> Rig {
        let store = StandupStore()
        if let timeout { store.requestTimeout = timeout }
        let sent = Sent()
        store.sendFrame = { sent.frames.append($0) }
        let frame = try F.editState(try F.json("state-f1-today")) {
            $0["days"] = [["date": "2026-12-02", "outcome": "ok", "has_json": true, "has_md": false, "item_count": 14],
                          ["date": "2026-12-01", "outcome": "ok", "has_json": true, "has_md": false, "item_count": 9]]
        }
        store.apply(state: try F.decodeState(frame))
        let name = "nostromo.tests.standupFailure.\(UUID().uuidString)"
        suites.append(name)
        let window = makeRigWindow(self, size: NSSize(width: 1000, height: 700))
        let surface = TeriSurfaceView(store: WorkStore(), standup: store, defaults: UserDefaults(suiteName: name)!,
                                      center: NotificationCenter(), scheduler: .main)
        surface.frame = window.contentView!.bounds
        window.contentView!.addSubview(surface)
        surface.layoutSubtreeIfNeeded()
        surface.select(.standup)
        XCTAssertTrue(waitUntil { surface.standupView.isTreeVisible })
        surface.standupView.chooseDate("2026-12-01")
        XCTAssertTrue(waitUntil { surface.standupView.stateTexts == ["Loading 2026-12-01…"] })
        XCTAssertEqual(sent.frames.count, 1)
        return Rig(surface: surface, store: store, sent: sent)
    }

    private func assertFailureLine(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(waitUntil { rig.view.stateTexts == [self.failureLine] },
                      "shows \(rig.view.stateTexts)", file: file, line: line)
        XCTAssertEqual(rig.view.stateButtonTitles, ["Back to today", "Try again"], file: file, line: line)
        XCTAssertFalse(rig.view.stateTexts.contains { $0.hasPrefix("Loading") }, file: file, line: line)
    }

    func testAnErrorReplyEndsInTheFailureLine() throws {
        let rig = try makeRig()
        rig.store.resolve(day: nil, requestId: rig.sent.frames[0].requestId)   // unknown_item or an undecodable reply
        assertFailureLine(rig)
    }

    func testAConnectionLossWhileWaitingEndsInTheFailureLine() throws {
        let rig = try makeRig()
        rig.store.connectionLost()
        assertFailureLine(rig)
    }

    func testNoReplyInTimeEndsInTheFailureLine() throws {
        let rig = try makeRig(timeout: 0.3)
        assertFailureLine(rig)   // nothing ever answers
    }

    func testTryAgainSendsExactlyOneRequestAndNothingMoreWhileItIsPending() throws {
        let rig = try makeRig()
        rig.store.resolve(day: nil, requestId: rig.sent.frames[0].requestId)
        assertFailureLine(rig)

        XCTAssertTrue(rig.view.pressStateButton(titled: "Try again"))
        settle(0.2)

        XCTAssertEqual(rig.sent.frames.map(\.date), ["2026-12-01", "2026-12-01"])
        XCTAssertEqual(rig.view.stateTexts, ["Loading 2026-12-01…"])
    }

    func testBackToTodayReturnsToTheLatestReport() throws {
        let rig = try makeRig()
        rig.store.resolve(day: nil, requestId: rig.sent.frames[0].requestId)
        assertFailureLine(rig)

        XCTAssertTrue(rig.view.pressStateButton(titled: "Back to today"))

        XCTAssertTrue(waitUntil { rig.view.isTreeVisible })
        XCTAssertEqual(rig.view.shownDate, "2026-12-02")
        XCTAssertEqual(rig.sent.frames.count, 1)
    }

    func testPresentationShowsLoadingUnlessTheFetchFailed() throws {
        let state = try F.state("state-f1-today")
        let loading = StandupPresentation.make(state: state, featureAvailable: true, olderDay: nil,
                                               olderDate: "2026-12-01", latestDigestWhenOpened: nil)
        XCTAssertEqual(loading.messages, ["Loading 2026-12-01…"])
        let failed = StandupPresentation.make(state: state, featureAvailable: true, olderDay: nil,
                                              olderDate: "2026-12-01", latestDigestWhenOpened: nil, olderFailed: true)
        XCTAssertEqual(failed.messages, [failureLine])
        XCTAssertEqual(failed.actions, [.backToToday, .tryAgain])
    }
}

// MARK: - Send to agent: a person's press only

final class StandupSendPressTests: RunCommandTestCase {
    private typealias F = StandupFixtures

    private func makeDetail() throws -> (detail: StandupDetailView, window: NSWindow) {
        let state = try F.state("state-f1-today")
        func items(_ sections: [StandupSection]) -> [StandupItem] { sections.flatMap { $0.items + items($0.sections) } }
        let item = try XCTUnwrap(items(state.latest?.report?.sections ?? []).first)
        let window = makeHostWindow()
        let detail = StandupDetailView()
        detail.frame = NSRect(x: 0, y: 0, width: 400, height: 300)
        window.contentView!.addSubview(detail)
        detail.show(.item(item), day: state.latest, jiraHost: nil, canSend: true)
        detail.layoutSubtreeIfNeeded()
        return (detail, window)
    }

    private final class Log { var ids: [String] = [] }

    func testARealClickSends() throws {
        let rig = try makeDetail()
        let log = Log()
        rig.detail.onSendToAgent = { log.ids.append($0) }
        rig.detail.permit = { HumanGesture.permit($1, control: $0, voiceOverEnabled: { false }, allowsSynthetic: { false }) }

        personClicks(rig.detail.sendControl)

        XCTAssertEqual(log.ids.count, 1)
    }

    func testAnAccessibilityPressAfterAFreshRealKeyEventSendsNothing() throws {
        let rig = try makeDetail()
        let log = Log()
        rig.detail.onSendToAgent = { log.ids.append($0) }
        rig.detail.permit = { HumanGesture.permit($1, control: $0, voiceOverEnabled: { false }, allowsSynthetic: { false }) }

        pressThroughAccessibility(rig.detail.sendControl, recentEvent: RunEvents.humanKey(in: rig.window))

        XCTAssertTrue(log.ids.isEmpty)
    }
}
