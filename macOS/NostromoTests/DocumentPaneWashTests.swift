import XCTest
import AppKit
import SwiftUI
import WebKit
import NostromoKit

// Appearance job D (docs/prds/sidebar-appearance.md, "B. Appearance", rows Diff and code, Document panes,
// Review side pane; slice 2 checks 4, 7, 10, 13): the code, diff, document, ticket and PR-conversation
// panes, the generic pane's other content and the review side pane take the frosted wash.
//
// Panes are built inside an off-screen MainLayout with an injected `AppearanceStore` over throwaway
// defaults (pane opacity 0.5 unless a test says otherwise). Colour checks use raw components only.

@MainActor
final class DocumentPaneWashTests: XCTestCase {

    private typealias S = AppearanceTestSupport

    private final class FixedWindow: NSWindow {
        override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
    }

    private final class Flags { var reduceTransparency = false }

    private var focusStore: FocusStore!
    private var windows: [NSWindow] = []
    private let flags = Flags()

    override func setUpWithError() throws {
        try super.setUpWithError()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("DocumentPaneWashTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        focusStore = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
    }

    override func tearDown() {
        for w in windows { w.orderOut(nil); w.contentView = nil }
        windows = []
        super.tearDown()
    }

    // MARK: Harness

    private func makeStore(opacity: Double = 0.5) -> AppearanceStore {
        let store = AppearanceStore(defaults: appearanceThrowawayDefaults(),
                                    environment: .init(reduceTransparency: { [flags] in flags.reduceTransparency },
                                                       increaseContrast: { false }))
        store.setPaneOpacity(opacity)
        return store
    }

    private func makeLayout(store: AppearanceStore) -> MainLayout {
        var environment = SidebarController.Environment(defaults: appearanceThrowawayDefaults(),
                                                        reduceMotion: { true },
                                                        reduceTransparency: { false },
                                                        increaseContrast: { false })
        environment.approvals = ApprovalRecorder().makeStore()
        let layout = MainLayout(windowIndex: 0, displayUUID: "docwash-\(UUID().uuidString)", focusStore: focusStore,
                                sidebarEnvironment: environment, appearance: store)
        let size = NSSize(width: 1200, height: 800)
        let window = FixedWindow(contentRect: NSRect(origin: NSPoint(x: 40, y: 40), size: size),
                                 styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .darkAqua)
        window.contentView = layout
        window.setContentSize(size)
        window.alphaValue = 0
        window.orderFront(nil)
        windows.append(window)
        layout.layoutSubtreeIfNeeded()
        return layout
    }

    /// A generic pane built the way the daemon's pane tree builds it, placed in a main layout.
    private func makePane(in layout: MainLayout) throws -> PaneContentNSView {
        let focus = Focus(id: "1a2b3c4d-bbbb", agentTag: "cody", projectPath: "/tmp/document-pane-wash", isBuiltIn: false)
        let view = DynamicFocusView(focus: focus, windowId: "docwash-\(UUID().uuidString.prefix(6))")
        let pane = try XCTUnwrap(view.makeLeafView(paneId: "doc", reusing: nil) as? PaneContentNSView)
        pane.frame = NSRect(x: 100, y: 100, width: 800, height: 600)
        layout.addSubview(pane)
        pane.layoutSubtreeIfNeeded()
        return pane
    }

    private func allViews(in root: NSView) -> [NSView] { [root] + root.subviews.flatMap { allViews(in: $0) } }

    // MARK: Content

    private func lines(_ kinds: [(DiffLineModel.Kind, String)]) -> [DiffLineModel] {
        kinds.enumerated().map { i, k in
            DiffLineModel(kind: k.0, oldN: k.0 == .added ? nil : i + 1, newN: k.0 == .removed ? nil : i + 1, text: k.1)
        }
    }

    private var contents: [(name: String, content: PaneContentWire)] {
        let diff = DiffPayload(repo: "acme/web", number: 7, files: [DiffFileModel(
            path: "a.rs", status: .modified, additions: 1, deletions: 1,
            hunks: [DiffHunkModel(header: "@@ -1,3 +1,3 @@", oldStart: 1, newStart: 1,
                                  lines: lines([(.context, "unchanged"), (.added, "new"), (.removed, "old")]))])])
        let conversation = PrConversationPayload(
            repo: "acme/web", number: 7, title: "feat: auth", author: "alice", url: "https://github.com/acme/web/pull/7",
            body: [.paragraph([.text("Adds auth.")])], threads: [], conversationError: nil)
        let ticket = TicketPayload(
            provider: "jira", key: "PROJ-42", summary: "Fix the login bug", status: "In Progress", assignee: "alice",
            url: "https://example.atlassian.net/browse/PROJ-42",
            sections: [TicketSectionModel(name: "description", heading: [.text("Description")], blocks: [.paragraph([.text("Body")])])],
            comments: [])
        let item = PrListItemModel(repo: "acme/web", number: 42, title: "feat: auth", author: "alice", bucket: "requested",
                                   ciState: NostromoKit.CiState.success, newActivity: true,
                                   url: "https://github.com/acme/web/pull/42", headSha: "abc123")
        return [
            ("text", .text("hello")),
            ("json", .jsonSnapshot(.object(["a": .string("b")]))),
            ("code", .code(CodePayload(path: "Sample.swift", revision: "deadbeef", firstLine: 1, text: "fn main() {}\n"))),
            ("diff", .diff(diff)),
            ("pr conversation", .prConversation(conversation)),
            ("ticket", .ticket(ticket)),
            ("document", .document(DocumentPayload(title: "Report", blocks: [.paragraph([.text("Nothing to flag.")])]))),
            ("pr_list", .prList([item])),
            ("loading", .loading),
            ("error", .error("boom")),
        ]
    }

    // MARK: One wash, no opaque body

    func testEveryContentKindHasExactlyOneDocumentWashAndNoOpaqueFill() throws {
        for (name, content) in contents {
            let layout = makeLayout(store: makeStore())
            let pane = try makePane(in: layout)
            pane.update(content: content, freshness: nil)
            pane.layoutSubtreeIfNeeded()
            let washes = allViews(in: pane).compactMap { $0 as? PaneWashView }
            XCTAssertEqual(washes.count, 1, "\(name): exactly one wash between a pixel and the backdrop")
            XCTAssertEqual(washes.first?.kind, .document, name)
            XCTAssertNil(pane.layer?.backgroundColor, "\(name): the pane's own layer paints nothing")
            let opaque = PaneWashAudit.opaqueFills(in: pane, ignoring: [NSButton.self])
            XCTAssertTrue(opaque.isEmpty, "\(name): opaque fills hide the wash: \(opaque.map { String(describing: type(of: $0)) })")
        }
    }

    func testTextAndScrollViewsOfTheFourRenderersDoNotDrawTheirBackground() throws {
        let layout = makeLayout(store: makeStore())
        let pane = try makePane(in: layout)
        let scrolls = allViews(in: pane).compactMap { $0 as? NSScrollView }
        let texts = allViews(in: pane).compactMap { $0 as? NSTextView }
        XCTAssertGreaterThanOrEqual(scrolls.count, 4, "code, conversation, ticket and document each have a scroll view")
        XCTAssertGreaterThanOrEqual(texts.count, 4)
        for scroll in scrolls {
            XCTAssertFalse(scroll.drawsBackground, "scroll view")
            XCTAssertFalse(scroll.contentView.drawsBackground, "its clip view")
        }
        for text in texts { XCTAssertFalse(text.drawsBackground, "text view") }
    }

    func testTheRenderersKeepAVisibleSelectionOverTheWash() throws {
        let layout = makeLayout(store: makeStore())
        let pane = try makePane(in: layout)
        for text in allViews(in: pane).compactMap({ $0 as? NSTextView }) {
            XCTAssertEqual(text.selectedTextAttributes[.backgroundColor] as? NSColor, Theme.selectionBackground)
        }
    }

    func testCodeBlocksAndTablesKeepTheirFills() {
        // PRD: tables and code blocks keep their fills; they are inner fills of the document, untouched here.
        XCTAssertGreaterThan(S.rgb(Theme.codeBlockBackground).3, 0.99, "code blocks stay opaque")
    }

    // MARK: The gutter

    func testTheGutterErasesItsOwnClippedBoundsInsteadOfPaintingBlack() throws {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Nostromo/UI/Views/CodeContentView.swift")
        let source = try String(contentsOf: url, encoding: .utf8)
        let start = try XCTUnwrap(source.range(of: "override func drawHashMarksAndLabels(in rect: NSRect) {"))
        let body = String(source[start.upperBound...].prefix(2500))
        XCTAssertTrue(body.contains("let fill = rect.intersection(bounds)"), "the clip stays")
        XCTAssertFalse(body.contains("rect.fill()"))
        XCTAssertTrue(body.contains("NSColor.clear.setFill()"))
        XCTAssertTrue(body.contains("fill.fill(using: .copy)"), "clear with .copy erases the bounds, so the wash shows")
        XCTAssertFalse(body.contains("NSColor.black"))
    }

    // MARK: Pane opacity 1 and Reduce Transparency

    func testAtFullOpacityTheWashesAreTodaysColoursExactly() throws {
        let store = makeStore(opacity: 1)
        XCTAssertTrue(S.sameComponents(store.resolved.washColor(for: .document), NSColor.black))
        XCTAssertTrue(S.sameComponents(store.resolved.washColor(for: .reviewSide), NSColor(white: 0.11, alpha: 1)))
    }

    func testReduceTransparencyMakesBothWashesOpaque() throws {
        flags.reduceTransparency = true
        let store = makeStore(opacity: 0.5)
        XCTAssertEqual(S.rgb(store.resolved.washColor(for: .document)).3, 1, accuracy: 1e-9)
        XCTAssertEqual(S.rgb(store.resolved.washColor(for: .reviewSide)).3, 1, accuracy: 1e-9)
    }

    // MARK: Review side pane

    func testTheReviewSidePaneHasOneReviewSideWashAndPaintsNothingItself() throws {
        let layout = makeLayout(store: makeStore())
        let model = ReviewPaneModel(tag: "perri-docwash-\(UUID().uuidString)", store: nil)
        let pane = ReviewSidePaneView(model: model)
        pane.frame = NSRect(x: 600, y: 100, width: 400, height: 600)
        layout.addSubview(pane)
        pane.layoutSubtreeIfNeeded()
        XCTAssertNil(pane.layer?.backgroundColor)
        let washes = allViews(in: pane).compactMap { $0 as? PaneWashView }
        XCTAssertEqual(washes.count, 1)
        XCTAssertEqual(washes.first?.kind, .reviewSide)
        XCTAssertTrue(pane.subviews.first === washes.first, "back-most")
        XCTAssertTrue(PaneWashAudit.opaqueFills(in: pane, ignoring: [ReviewTabItemView.self, ReviewMessageView.self]).isEmpty)
    }

    func testTabChipsKeepTheirFills() {
        let tab = ReviewPaneModel(tag: "perri-chips-\(UUID().uuidString)", store: nil)
            .open(pr: ReviewPR(repo: "acme/web", number: 4520), target: .conversation)
        let selected = ReviewTabItemView(tab: tab, position: 0, count: 2, selected: true)
        let other = ReviewTabItemView(tab: tab, position: 1, count: 2, selected: false)
        XCTAssertTrue(S.sameComponents(selected.layer?.backgroundColor, NSColor(white: 0.26, alpha: 1).cgColor))
        XCTAssertTrue(S.sameComponents(other.layer?.backgroundColor, NSColor(white: 0.15, alpha: 1).cgColor))
    }

    func testTheLoadingCoverIsClearAndHidesTheWebViewWhileItShows() {
        let web = ReviewWebViewFactory.makeWebView(configuration: WKWebViewConfiguration())
        let content = ReviewTabContentView(webView: web)
        XCTAssertTrue(S.isClear(content.cover.layer?.backgroundColor), "the cover paints nothing: the wash shows")
        XCTAssertEqual(web.alphaValue, 1, accuracy: 0.001)
        content.cover.show("Loading…", spinning: true)
        XCTAssertEqual(web.alphaValue, 0, accuracy: 0.001, "a page's white never shows through a translucent cover")
        content.cover.show("This page stopped.", button: "Reload")
        XCTAssertEqual(web.alphaValue, 0, accuracy: 0.001)
        content.cover.dismiss()
        XCTAssertEqual(web.alphaValue, 1, accuracy: 0.001, "the page itself stays as it was")
    }

    func testTheWebViewIsNeverHiddenByTheCoverSoItCanKeepTheKeyboard() {
        // A hidden view cannot stay first responder; under the old opaque cover the page kept the keyboard
        // while it loaded. The clear cover makes the page transparent instead of hiding it.
        let web = ReviewWebViewFactory.makeWebView(configuration: WKWebViewConfiguration())
        let content = ReviewTabContentView(webView: web)
        content.cover.show("Loading…", spinning: true)
        XCTAssertFalse(web.isHidden)
        content.cover.dismiss()
        XCTAssertFalse(web.isHidden)
    }

    func testTheTopNoticeBarKeepsItsOpaqueFill() {
        let notice = ReviewMessageView(opaque: false)
        XCTAssertFalse(S.isClear(notice.layer?.backgroundColor))
    }

    // MARK: PerriRowControls

    func testTheRowControlsPaintNoOpaqueBacking() throws {
        let controls = PerriRowControls(repo: "acme/web", number: 1,
                                        actions: PerriRowActions(openConversation: { _, _ in }, openDiff: { _, _ in }))
        XCTAssertEqual(controls.backing, Color.clear)
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Nostromo/UI/ReviewPane/PerriRowControls.swift")
        let source = try String(contentsOf: url, encoding: .utf8)
        XCTAssertFalse(source.contains("backing: Color = .black"))
        XCTAssertFalse(source.contains("backing: model.marked"))
    }

    func testTheRowTextBehindTheControlsIsCutOut() throws {
        // The hole is the backing of real `PerriRowControls` (the buttons and the 3 pt around them), not the
        // frame of whatever view is passed: the controls punch it themselves, so the real controls are used.
        // They sit 4 pt in from the trailing edge and 3 pt up from the bottom; the row is wide enough for the
        // labelled layout.
        let size = CGSize(width: 400, height: 60)
        let controls = PerriRowControls(repo: "acme/web", number: 1,
                                        actions: PerriRowActions(openConversation: { _, _ in }, openDiff: { _, _ in }))
        let host = NSHostingView(rootView: Rectangle().fill(Color.red).frame(width: size.width, height: size.height)
            .hidingBehindControls { controls })
        host.frame = NSRect(origin: .zero, size: size)
        host.layoutSubtreeIfNeeded()
        let rep = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: rep)
        let scale = CGFloat(rep.pixelsWide) / size.width
        // Top-left origin. 8 pt in and 7 pt up from the bottom-trailing corner: inside the backing (the
        // buttons and the 3 pt around them), which ends 4 pt from the trailing edge and 3 pt from the bottom.
        let covered = try XCTUnwrap(rep.colorAt(x: Int((size.width - 8) * scale), y: Int((size.height - 7) * scale)))
        let kept = try XCTUnwrap(rep.colorAt(x: Int(10 * scale), y: Int(10 * scale)))
        // Same height, but left of the buttons and still inside the controls' 290 pt minimum-width frame:
        // that frame must not cut the row (it once clipped the title's descenders).
        let besideTheButtons = try XCTUnwrap(rep.colorAt(x: Int(130 * scale), y: Int((size.height - 7) * scale)))
        XCTAssertEqual(besideTheButtons.alphaComponent, 1, accuracy: 0.01, "only the buttons' backing is cut, not their frame")
        XCTAssertEqual(covered.alphaComponent, 0, accuracy: 0.01, "nothing of the row is visible under the controls")
        XCTAssertEqual(kept.alphaComponent, 1, accuracy: 0.01, "the rest of the row is unchanged")
    }
}
