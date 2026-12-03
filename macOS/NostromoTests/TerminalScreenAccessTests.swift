import XCTest
import AppKit

// A terminal's screen is private to the person at the keyboard. An agent may read it only through
// `nostromo_read_terminal_screen`, which follows the terminal and redacts. App-control's `tree`,
// `find` and `ax` commands read accessibility labels, titles and VALUES (`AppControlAX`), so a
// terminal view whose `accessibilityValue` returned its screen would hand that screen to any agent
// with the app-control socket, bypassing follow and redaction.
//
// `TerminalScreenAccess.accessibilityValue` is the gate: the real app returns nil; a QA build that
// relaxes the synthetic-input gate (`allowsSynthetic`) returns the text so `terminal-local.sh` can
// read it. The real view is SwiftTerm-backed and cannot be built here, so these tests use a stand-in
// view with the same accessibility shape (class name, role, label) that answers `accessibilityValue`
// through the gate exactly as `NostromoTerminalView` does, and read it with the same code app-control
// uses (`AppControlAX.dump`, `AppControlAX.hits`). A source-policy test in TerminalFitnessTests pins
// that the real view goes through the gate.
//
// Every "hidden" check has a "shown" mirror with the gate relaxed, so a hidden screen proves the gate
// is what hides it and not a broken probe.

/// Stands in for `NostromoTerminalView`: a terminal-shaped accessibility element whose value is the
/// screen text, but only as the gate allows.
final class ScreenAccessStandInTerminalView: NSView {
    let canary: String
    var gateAllowsSynthetic: Bool
    /// How many times the screen text was actually produced.
    private(set) var screenTextReads = 0
    /// Where the element is, in screen coordinates (what `accessibilityFrame` reports).
    var screenFrame = NSRect(x: 0, y: 0, width: 100, height: 50)

    init(canary: String, gateAllowsSynthetic: Bool) {
        self.canary = canary
        self.gateAllowsSynthetic = gateAllowsSynthetic
        super.init(frame: NSRect(x: 10, y: 10, width: 100, height: 50))
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .textArea }
    override func accessibilityLabel() -> String? { "Terminal" }
    override func accessibilityFrame() -> NSRect { screenFrame }

    override func accessibilityValue() -> Any? {
        TerminalScreenAccess.accessibilityValue(screenText: {
            self.screenTextReads += 1
            return self.canary
        }, allowsSynthetic: { self.gateAllowsSynthetic })
    }
}

/// A plain view that reports `kids` as its accessibility children, like a hosting view reporting what
/// it draws.
final class ScreenAccessContainerView: NSView {
    var kids: [Any] = []
    override func accessibilityChildren() -> [Any]? { kids }
}

final class TerminalScreenAccessTests: XCTestCase {

    private let canary = "CANARY-SCREEN-7c2e91d4-secret-token"

    private struct Fixture {
        let window: NSWindow
        let container: ScreenAccessContainerView
        let terminal: ScreenAccessStandInTerminalView
    }

    /// A terminal stand-in inside a container inside an offscreen window, with a nonzero screen frame.
    private func fixture(gateAllowsSynthetic: Bool) -> Fixture {
        let window = GestureFixtures.offscreenWindow()
        addTeardownBlock { window.close() }
        let container = ScreenAccessContainerView(frame: NSRect(x: 0, y: 0, width: 300, height: 200))
        window.contentView!.addSubview(container)
        let terminal = ScreenAccessStandInTerminalView(canary: canary, gateAllowsSynthetic: gateAllowsSynthetic)
        container.addSubview(terminal)
        terminal.screenFrame = NSRect(x: window.frame.minX + 10, y: window.frame.minY + 10, width: 100, height: 50)
        container.kids = [terminal]
        return Fixture(window: window, container: container, terminal: terminal)
    }

    private func json(_ object: Any) throws -> String {
        let data = try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
        return String(decoding: data, as: UTF8.self)
    }

    // MARK: - The gate

    func testWithTheGateOffTheScreenIsNeitherReturnedNorReadAtAll() {
        var read = false

        let value = TerminalScreenAccess.accessibilityValue(screenText: { read = true; return canary },
                                                            allowsSynthetic: { false })

        XCTAssertNil(value)
        XCTAssertFalse(read, "the screen text must not even be produced when it will not be shown")
    }

    func testWithTheGateRelaxedTheScreenIsReturned() {
        XCTAssertEqual(TerminalScreenAccess.accessibilityValue(screenText: { canary }, allowsSynthetic: { true }), canary)
    }

    func testTheGateIsAskedEveryTimeNotRememberedFromTheFirstAnswer() {
        var allowed = false
        XCTAssertNil(TerminalScreenAccess.accessibilityValue(screenText: { canary }, allowsSynthetic: { allowed }))
        allowed = true
        XCTAssertEqual(TerminalScreenAccess.accessibilityValue(screenText: { canary }, allowsSynthetic: { allowed }), canary)
        allowed = false
        XCTAssertNil(TerminalScreenAccess.accessibilityValue(screenText: { canary }, allowsSynthetic: { allowed }))
    }

    func testAnEmptyScreenIsAnEmptyStringNotNilWhenTheGateIsRelaxed() {
        XCTAssertEqual(TerminalScreenAccess.accessibilityValue(screenText: { "" }, allowsSynthetic: { true }), "")
    }

    // MARK: - What `ax` prints

    func testTheAxDumpOfATerminalShowsItsShapeButNoValueAndNoScreenWhenTheGateIsOff() throws {
        let f = fixture(gateAllowsSynthetic: false)

        let dump = AppControlAX.dump(f.terminal, 0)
        let text = try json(dump)

        XCTAssertEqual(dump["label"] as? String, "Terminal", "the dump must see the element: \(text)")
        XCTAssertEqual(dump["role"] as? String, NSAccessibility.Role.textArea.rawValue)
        XCTAssertTrue((dump["type"] as? String)?.contains("TerminalView") == true, text)
        XCTAssertNil(dump["value"], "a terminal has no accessibility value in the real app: \(text)")
        XCTAssertFalse(text.contains(canary), "the screen leaked into the ax dump: \(text)")
        XCTAssertFalse(text.contains("\"value\""), text)
        XCTAssertEqual(f.terminal.screenTextReads, 0, "the screen was read for nothing")
    }

    func testTheAxDumpOfAParentAlsoHidesTheScreenOfItsTerminalChild() throws {
        let f = fixture(gateAllowsSynthetic: false)

        let text = try json(AppControlAX.dump(f.container, 0))

        XCTAssertTrue(text.contains("\"label\":\"Terminal\""), "the child terminal should be in the dump: \(text)")
        XCTAssertFalse(text.contains(canary), "the screen leaked through a parent's dump: \(text)")
        XCTAssertFalse(text.contains("\"value\""), text)
    }

    func testTheAxDumpShowsTheScreenWhenTheBuildRelaxesTheGate() throws {
        let f = fixture(gateAllowsSynthetic: true)

        let dump = AppControlAX.dump(f.terminal, 0)

        XCTAssertEqual(dump["value"] as? String, canary, "the probe must be able to see the screen when the gate allows it")
        XCTAssertTrue(try json(dump).contains(canary))
    }

    // MARK: - What `tree` and `find` see

    func testTheAccessibilityHitsFindTheTerminalButNeverItsScreenWhenTheGateIsOff() {
        let f = fixture(gateAllowsSynthetic: false)

        let hits = AppControlAX.hits(under: f.container, in: f.window)

        let terminalHit = hits.first { $0.text?.contains("Terminal") == true }
        XCTAssertNotNil(terminalHit, "the terminal's label should be findable: \(hits)")
        XCTAssertEqual(terminalHit?.cls, "ax:" + NSAccessibility.Role.textArea.rawValue)
        XCTAssertGreaterThan(terminalHit?.rectInWindow.width ?? 0, 0)
        for hit in hits {
            XCTAssertFalse(hit.text?.contains(canary) ?? false, "the screen leaked into a find/tree hit: \(hit)")
        }
        XCTAssertEqual(f.terminal.screenTextReads, 0)
    }

    func testFindingTheCanaryTextFindsNothingWhenTheGateIsOff() {
        let f = fixture(gateAllowsSynthetic: false)
        let needle = canary.lowercased()

        let found = AppControlAX.hits(under: f.container, in: f.window)
            .filter { $0.text?.lowercased().contains(needle) == true }

        XCTAssertTrue(found.isEmpty, "app-control `find` located terminal screen text: \(found)")
    }

    func testTheAccessibilityHitsShowTheScreenWhenTheBuildRelaxesTheGate() {
        let f = fixture(gateAllowsSynthetic: true)

        let hits = AppControlAX.hits(under: f.container, in: f.window)

        XCTAssertTrue(hits.contains { $0.text?.contains(canary) == true },
                      "the probe must be able to see the screen when the gate allows it: \(hits)")
    }

    // MARK: - AppControlAX.value

    func testValueReadsAPropertyByItsGetterNameAndIsNilForAnUnknownOne() {
        let f = fixture(gateAllowsSynthetic: false)
        XCTAssertEqual(AppControlAX.value(f.terminal, "accessibilityLabel") as? String, "Terminal")
        XCTAssertNil(AppControlAX.value(f.terminal, "accessibilityValue"), "the gate answers nil")
        XCTAssertNil(AppControlAX.value(f.terminal, "noSuchAccessibilityProperty"))
    }
    // MARK: - The staged-commands drawer (what an agent staged for a person is read on screen only)

    // The drawer's rows speak their command and note to VoiceOver, so app-control's accessibility walk
    // (`tree`, `find`, `ax`) would read them as well. In the real app (`allowsSynthetic` false) it reads one
    // fixed entry for the whole drawer and nothing below it, whether it starts above the drawer or inside it.

    private let stagedCanary = "CANARY-STAGED-5a8c13"

    private struct StagedFixture {
        let rig: StagingRig
        let host: StagingDrawerHost
        let container: ScreenAccessContainerView
    }

    private func stagedFixture(reportingRowsAsKids: Bool) -> StagedFixture {
        let rig = StagingRig()
        let host = StagingDrawerHost(rig: rig, width: 400, bodyHeight: 400)
        addTeardownBlock {
            host.tearDown()
            rig.tearDown()
        }
        rig.ingest([StagingFixtures.entry("s-1", 1, "echo \(stagedCanary)", note: "note \(stagedCanary)"),
                    StagingFixtures.entry("s-2", 2, "pwd")])
        rig.settle()
        host.drawer.refresh()
        let container = ScreenAccessContainerView(frame: NSRect(x: 0, y: 0, width: 300, height: 200))
        host.window.contentView!.addSubview(container)
        if reportingRowsAsKids {
            container.kids = host.rows
        } else {
            container.kids = [host.drawer]
        }
        return StagedFixture(rig: rig, host: host, container: container)
    }

    func testTheStagedDrawerIsOneFixedEntryInTheRealAppsAccessibilityHits() {
        let f = stagedFixture(reportingRowsAsKids: false)

        let hits = AppControlAX.hits(under: f.container, in: f.host.window, allowsSynthetic: false)

        XCTAssertEqual(hits.count, 1, "\(hits)")
        XCTAssertEqual(hits.first?.text, AppControlAX.stagedHiddenText)
        XCTAssertEqual(hits.first?.cls, "ax:" + NSAccessibility.Role.group.rawValue)
        XCTAssertGreaterThan(hits.first?.rectInWindow.width ?? 0, 0)
        for hit in hits { XCTAssertFalse(hit.text?.contains(stagedCanary) ?? false, "\(hit)") }
        XCTAssertEqual(AppControlAX.stagedHiddenText, "staged commands hidden from app-control")
    }

    func testTheStagedDrawerStaysOneFixedEntryWhenTheWalkStartsInsideIt() throws {
        let f = stagedFixture(reportingRowsAsKids: false)
        let row = try XCTUnwrap(f.host.rows.first)
        let label = try XCTUnwrap(f.host.textFields.first { $0.stringValue.contains(stagedCanary) })

        for start in [row, label, f.host.drawer] as [NSView] {
            let hits = AppControlAX.hits(under: start, in: f.host.window, allowsSynthetic: false)
            XCTAssertEqual(hits.map { $0.text }, [AppControlAX.stagedHiddenText], "from \(type(of: start))")
        }
    }

    func testTheStagedRowsAreNotFoundByTheirTextInTheRealApp() {
        let f = stagedFixture(reportingRowsAsKids: true)
        let needle = stagedCanary.lowercased()

        let hits = AppControlAX.hits(under: f.container, in: f.host.window, allowsSynthetic: false)

        XCTAssertTrue(hits.filter { $0.text?.lowercased().contains(needle) == true }.isEmpty, "app-control `find` located staged text: \(hits)")
        XCTAssertFalse(hits.contains { $0.text?.contains("Staged command") == true }, "\(hits)")
    }

    func testTheAxDumpOfTheStagedDrawerIsOneFixedNodeWithNoChildren() throws {
        let f = stagedFixture(reportingRowsAsKids: false)

        let dump = AppControlAX.dump(f.host.drawer, 0, allowsSynthetic: false)

        XCTAssertEqual(dump["label"] as? String, AppControlAX.stagedHiddenText)
        XCTAssertEqual(dump["type"] as? String, "StagingDrawerView")
        XCTAssertEqual(dump["role"] as? String, NSAccessibility.Role.group.rawValue)
        XCTAssertNil(dump["children"], "nothing below the drawer is read")
        XCTAssertNil(dump["value"])
        XCTAssertFalse(try json(dump).contains(stagedCanary))

        let parent = try json(AppControlAX.dump(f.container, 0, allowsSynthetic: false))
        XCTAssertFalse(parent.contains(stagedCanary), "a parent's dump does not read it either: \(parent)")
        XCTAssertTrue(parent.contains(AppControlAX.stagedHiddenText), parent)
        XCTAssertFalse(try json(AppControlAX.dump(try XCTUnwrap(f.host.rows.first), 0, allowsSynthetic: false)).contains(stagedCanary),
                       "a dump that starts at a row")
    }

    func testTheStagedRowsAreReadableWhenTheBuildRelaxesTheGate() throws {
        let f = stagedFixture(reportingRowsAsKids: true)

        let hits = AppControlAX.hits(under: f.container, in: f.host.window, allowsSynthetic: true)
        XCTAssertTrue(hits.contains { $0.text?.contains(stagedCanary) == true }, "the probe must see the rows when the gate allows it: \(hits)")
        XCTAssertFalse(hits.contains { $0.text == AppControlAX.stagedHiddenText })

        let dump = try json(AppControlAX.dump(f.container, 0, allowsSynthetic: true))
        XCTAssertTrue(dump.contains(stagedCanary), dump)

        let g = stagedFixture(reportingRowsAsKids: false)
        let drawerHits = AppControlAX.hits(under: g.container, in: g.host.window, allowsSynthetic: true)
        XCTAssertFalse(drawerHits.contains { $0.text == AppControlAX.stagedHiddenText }, "\(drawerHits)")
    }

    func testIsWithheldIsTrueForTheDrawerAndEverythingInsideItOnlyInTheRealApp() throws {
        let f = stagedFixture(reportingRowsAsKids: false)
        let inside: [NSView] = [f.host.drawer] + f.host.allViews
        XCTAssertGreaterThan(inside.count, 10)

        for view in inside {
            XCTAssertTrue(AppControlAX.isWithheld(view, allowsSynthetic: false), "\(type(of: view))")
            XCTAssertFalse(AppControlAX.isWithheld(view, allowsSynthetic: true), "\(type(of: view)) in the QA build")
        }
        XCTAssertFalse(AppControlAX.isWithheld(f.container, allowsSynthetic: false), "a view beside the drawer")
        XCTAssertFalse(AppControlAX.isWithheld(f.host.container, allowsSynthetic: false), "the pane around the drawer")
        XCTAssertFalse(AppControlAX.isWithheld(NSView(), allowsSynthetic: false))
    }

    func testTheConfirmSheetIsWithheldLikeTheDrawerAndPaintedOverInAScreenshot() throws {
        let sheet = StagingConfirmSheet(title: "Insert into PRODUCTION?", targetLine: "target \(stagedCanary)",
                                        command: "echo \(stagedCanary)", matches: ["queue:flush"], hazardLabels: [],
                                        onInsert: { _ in }, onCancel: {}, onRefused: {})
        let window = try XCTUnwrap(sheet.window)
        let content = try XCTUnwrap(window.contentView)
        XCTAssertTrue(content is StagingConfirmContentView)
        var everything: [NSView] = [content]
        var index = 0
        while index < everything.count { everything.append(contentsOf: everything[index].subviews); index += 1 }
        XCTAssertGreaterThan(everything.count, 8)
        for view in everything {
            XCTAssertTrue(AppControlAX.isWithheld(view, allowsSynthetic: false), "\(type(of: view))")
            XCTAssertFalse(AppControlAX.isWithheld(view, allowsSynthetic: true), "\(type(of: view)) in the QA build")
            XCTAssertNil(AppControlAX.text(of: view, allowsSynthetic: false), "\(type(of: view))")
        }
        let hits = AppControlAX.hits(under: content, in: window, allowsSynthetic: false)
        XCTAssertFalse(hits.contains { $0.text?.contains(stagedCanary) == true }, "\(hits)")
        let dump = try json(AppControlAX.dump(content, 0, allowsSynthetic: false))
        XCTAssertFalse(dump.contains(stagedCanary), dump)
        XCTAssertTrue(dump.contains(AppControlAX.stagedHiddenText), dump)
        XCTAssertTrue(content is TerminalPixelSource, "a screenshot paints the sheet's content over")
        XCTAssertEqual(try ScreenshotRedaction.terminalAreas(in: window).count, 1)
    }

    // MARK: - `AppControlAX.text(of:)`: what `layout-issues`, `tree` and `find` read out of a view

    private let secretCommand = "echo SECRET-STAGED"

    private func secretFixture() -> (host: StagingDrawerHost, rig: StagingRig) {
        let rig = StagingRig()
        let host = StagingDrawerHost(rig: rig, width: 400, bodyHeight: 600)
        addTeardownBlock {
            host.tearDown()
            rig.tearDown()
        }
        rig.ingest([StagingFixtures.entry("s-1", 1, secretCommand),
                    StagingFixtures.entry("s-2", 2, String(repeating: "word ", count: 190))])
        rig.settle()
        host.drawer.refresh()
        host.relayout()
        return (host, rig)
    }

    func testTheTextReaderGivesNothingForTheDrawerItsRowsCommandOrItsShowAllInTheRealApp() throws {
        let (host, _) = secretFixture()
        let command = try XCTUnwrap(host.textFields.first { $0.stringValue == secretCommand }, "harness: the command's label")
        let longRow = try XCTUnwrap(host.rows.first { $0.model.command.hasPrefix("word ") })
        let showAll = try XCTUnwrap(host.showAll(of: longRow), "harness: the long row offers Show all")
        XCTAssertEqual(showAll.title, "Show all")

        XCTAssertNil(AppControlAX.text(of: host.drawer, allowsSynthetic: false))
        XCTAssertNil(AppControlAX.text(of: command, allowsSynthetic: false), "a row's command")
        XCTAssertNil(AppControlAX.text(of: showAll.label, allowsSynthetic: false), "Show all's own text field")
        for field in host.textFields {
            XCTAssertNil(AppControlAX.text(of: field, allowsSynthetic: false), "\"\(field.stringValue.prefix(30))\" was read")
        }
        for view in [host.drawer as NSView] + host.allViews {
            XCTAssertNil(AppControlAX.text(of: view, allowsSynthetic: false), "\(type(of: view))")
        }
    }

    func testTheTextReaderGivesTheTextOfTheSameViewsWhenTheBuildRelaxesTheGate() throws {
        let (host, _) = secretFixture()
        let command = try XCTUnwrap(host.textFields.first { $0.stringValue == secretCommand })
        let longRow = try XCTUnwrap(host.rows.first { $0.model.command.hasPrefix("word ") })
        let showAll = try XCTUnwrap(host.showAll(of: longRow))

        XCTAssertEqual(AppControlAX.text(of: command, allowsSynthetic: true), secretCommand)
        XCTAssertEqual(AppControlAX.text(of: showAll.label, allowsSynthetic: true), "Show all")
        XCTAssertNil(AppControlAX.text(of: host.drawer, allowsSynthetic: true), "the drawer itself holds no text of its own")
    }

    func testTheTextReaderReadsAnOrdinaryViewBesideTheDrawerInBothModes() throws {
        let (host, _) = secretFixture()
        let field = NSTextField(labelWithString: "Terminal 1")
        let button = NSButton(title: "Close", target: nil, action: nil)
        let textView = NSTextView(frame: NSRect(x: 0, y: 0, width: 100, height: 20))
        textView.string = "prose"
        for view in [field, button, textView] as [NSView] { host.container.addSubview(view) }

        for allowsSynthetic in [false, true] {
            XCTAssertEqual(AppControlAX.text(of: field, allowsSynthetic: allowsSynthetic), "Terminal 1", "synthetic \(allowsSynthetic)")
            XCTAssertEqual(AppControlAX.text(of: button, allowsSynthetic: allowsSynthetic), "Close", "synthetic \(allowsSynthetic)")
            XCTAssertEqual(AppControlAX.text(of: textView, allowsSynthetic: allowsSynthetic), "prose", "synthetic \(allowsSynthetic)")
            XCTAssertNil(AppControlAX.text(of: NSView(), allowsSynthetic: allowsSynthetic), "a view with no text")
            XCTAssertNil(AppControlAX.text(of: NSTextField(labelWithString: ""), allowsSynthetic: allowsSynthetic), "an empty field")
        }
    }

    func testTheTextReaderCutsLongTextAtOneHundredSixtyCharactersAndMarksTheCut() {
        let exactly = NSTextField(labelWithString: String(repeating: "x", count: 160))
        let over = NSTextField(labelWithString: String(repeating: "y", count: 161))
        let long = NSTextField(labelWithString: String(repeating: "z", count: 1_000))

        for allowsSynthetic in [false, true] {
            XCTAssertEqual(AppControlAX.text(of: exactly, allowsSynthetic: allowsSynthetic), String(repeating: "x", count: 160))
            XCTAssertEqual(AppControlAX.text(of: over, allowsSynthetic: allowsSynthetic), String(repeating: "y", count: 160) + "\u{2026}")
            XCTAssertEqual(AppControlAX.text(of: long, allowsSynthetic: allowsSynthetic), String(repeating: "z", count: 160) + "\u{2026}")
        }
    }

    // MARK: - Run Command: a command's output, and a result card's command, directory and output

    // What a command printed is read on screen only. The sheet's output view and the blocks of a result card
    // that show the command, the directory and the output are withheld roots like the staged-commands drawer:
    // in the real app app-control reads one fixed entry for each and nothing below it; the QA build reads them.

    private let runHiddenText = "command output hidden from app-control"
    private let runSecretCommand = "echo RUN-SECRET-COMMAND-4c1e"
    private let runSecretDirectory = "/run/secret-dir-4c1e"
    private let runSecretOutput = "RUN-SECRET-OUTPUT-4c1e\n"
    private var runSecrets: [String] { ["RUN-SECRET-COMMAND-4c1e", "secret-dir-4c1e", "RUN-SECRET-OUTPUT-4c1e"] }

    private func everyView(under root: NSView) -> [NSView] {
        [root] + root.subviews.flatMap { everyView(under: $0) }
    }

    func testTheRunOutputViewAndTheCardsRedactedBlockAreTerminalPixelSourcesWithTheCommandOutputLabel() {
        let output = RunOutputView()
        let block = RunCardRedactedView(frame: .zero)

        for source in [output, block] as [TerminalPixelSource] {
            XCTAssertEqual(source.pixelAreaLabel, runHiddenText)
        }
        XCTAssertEqual(RunOutputView.hiddenText, runHiddenText)
        XCTAssertEqual(AppControlAX.runOutputHiddenText, runHiddenText)
    }

    func testTheRunOutputViewAndTheCardsRedactedBlockAreWithheldRootsReadingTheFixedText() {
        let output = RunOutputView()
        let block = RunCardRedactedView(frame: .zero)

        for root in [output, block] as [NSView] {
            XCTAssertTrue(AppControlAX.isWithheldRoot(root), "\(type(of: root))")
            XCTAssertTrue(AppControlAX.isWithheld(root, allowsSynthetic: false), "\(type(of: root))")
            XCTAssertFalse(AppControlAX.isWithheld(root, allowsSynthetic: true), "\(type(of: root)) in the QA build")
            XCTAssertEqual(AppControlAX.withheldText(for: root), runHiddenText)
        }
    }

    func testEverythingInsideTheRunOutputViewIsWithheldAndReadsTheSameFixedText() {
        let output = RunOutputView()
        output.setText(runSecretOutput)
        let inside = everyView(under: output)
        XCTAssertGreaterThan(inside.count, 2, "harness: the output view holds a scroll view and a text view")

        for view in inside {
            XCTAssertTrue(AppControlAX.isWithheld(view, allowsSynthetic: false), "\(type(of: view))")
            XCTAssertFalse(AppControlAX.isWithheld(view, allowsSynthetic: true), "\(type(of: view)) in the QA build")
            XCTAssertEqual(AppControlAX.withheldText(for: view), runHiddenText, "\(type(of: view))")
            XCTAssertNil(AppControlAX.text(of: view, allowsSynthetic: false), "\(type(of: view))")
        }
        XCTAssertEqual(AppControlAX.text(of: output.textView, allowsSynthetic: true), String(runSecretOutput),
                       "the QA build reads the output (the probe can see it)")
    }

    func testAViewBesideTheRunOutputIsNotWithheld() {
        let beside = NSTextField(labelWithString: "Directory")
        let parent = NSView()
        parent.addSubview(beside)
        parent.addSubview(RunOutputView())

        XCTAssertFalse(AppControlAX.isWithheld(beside, allowsSynthetic: false))
        XCTAssertFalse(AppControlAX.isWithheld(parent, allowsSynthetic: false))
        XCTAssertEqual(AppControlAX.text(of: beside, allowsSynthetic: false), "Directory")
    }

    func testTheRunSheetsOutputIsWithheldInTheRealAppAndReadableInTheQABuild() throws {
        let sheet = RunCommandSheet(tag: "focus-1", focusName: "Billing", cwd: "/tmp", store: RunStoreRig().store)
        defer { sheet.close() }
        sheet.output.setText(runSecretOutput)

        for view in everyView(under: sheet.output) {
            XCTAssertTrue(AppControlAX.isWithheld(view, allowsSynthetic: false), "\(type(of: view))")
            XCTAssertNil(AppControlAX.text(of: view, allowsSynthetic: false), "\(type(of: view))")
        }
        XCTAssertEqual(AppControlAX.withheldText(for: sheet.output.textView), runHiddenText)
        XCTAssertEqual(AppControlAX.text(of: sheet.output.textView, allowsSynthetic: true), String(runSecretOutput))
        let dump = try json(AppControlAX.dump(sheet.output, 0, allowsSynthetic: false))
        XCTAssertFalse(dump.contains("RUN-SECRET-OUTPUT-4c1e"), dump)
        XCTAssertTrue(dump.contains(runHiddenText), dump)
    }

    private func expandedCard() -> (card: RunResultCardView, window: NSWindow, container: ScreenAccessContainerView) {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: 600, height: 500))
        addTeardownBlock { window.contentView = nil; window.close() }
        let record = RunStoreRig.record(script: runSecretCommand, cwd: runSecretDirectory,
                                        output: RunOutput(head: runSecretOutput, tail: "", omittedLines: 0))
        let card = RunResultCardView(record: record, expanded: true, store: RunStoreRig().store)
        let container = ScreenAccessContainerView(frame: NSRect(x: 0, y: 0, width: 560, height: 460))
        window.contentView!.addSubview(container)
        card.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(card)
        NSLayoutConstraint.activate([
            card.leadingAnchor.constraint(equalTo: container.leadingAnchor, constant: 10),
            card.topAnchor.constraint(equalTo: container.topAnchor, constant: 10),
            card.widthAnchor.constraint(equalToConstant: 500),
        ])
        container.kids = [card]
        container.layoutSubtreeIfNeeded()
        return (card, window, container)
    }

    func testTheCommandTheDirectoryAndTheOutputOfAResultCardAreNeverReadInTheRealApp() throws {
        let (card, window, container) = expandedCard()
        let views = everyView(under: card)

        // Where the secrets are drawn, the views are withheld.
        let shownSecrets = views.compactMap { $0 as? NSTextField }.filter { field in runSecrets.contains { field.stringValue.contains($0) } }
        XCTAssertGreaterThanOrEqual(shownSecrets.count, 2, "harness: the command and the directory are on the card: \(shownSecrets.map(\.stringValue))")
        for field in shownSecrets {
            XCTAssertTrue(AppControlAX.isWithheld(field, allowsSynthetic: false), "\"\(field.stringValue.prefix(30))\" is readable")
            XCTAssertNil(AppControlAX.text(of: field, allowsSynthetic: false))
            XCTAssertEqual(AppControlAX.withheldText(for: field), runHiddenText)
            XCTAssertNotNil(AppControlAX.text(of: field, allowsSynthetic: true), "the QA build reads it")
        }

        // Everything else on the card says nothing of them.
        for view in views where !AppControlAX.isWithheld(view, allowsSynthetic: false) {
            let strings: [String?] = [AppControlAX.text(of: view, allowsSynthetic: false), view.accessibilityLabel(),
                                      view.accessibilityIdentifier(), "\(view.accessibilityValue() ?? "")",
                                      (view as? NSButton)?.title, (view as? NSTextField)?.stringValue]
            for secret in runSecrets {
                XCTAssertFalse(strings.contains { $0?.contains(secret) == true }, "\(type(of: view)) carries \(secret): \(strings)")
            }
        }

        // And the walks app-control makes.
        let hits = AppControlAX.hits(under: container, in: window, allowsSynthetic: false)
        for hit in hits { for secret in runSecrets { XCTAssertFalse(hit.text?.contains(secret) ?? false, "\(hit)") } }
        let dump = try json(AppControlAX.dump(card, 0, allowsSynthetic: false))
        for secret in runSecrets { XCTAssertFalse(dump.contains(secret), "the ax dump carries \(secret): \(dump)") }
    }

    func testTheResultCardsLabelsReadTheSameInTheQABuildAsTheirOwnText() {
        // The probe must be able to see what the real app hides: with the gate relaxed the card's own text is read.
        let (card, _, _) = expandedCard()
        let commandField = everyView(under: card).compactMap { $0 as? NSTextField }.first { $0.stringValue.contains("RUN-SECRET-COMMAND-4c1e") }

        XCTAssertNotNil(commandField)
        XCTAssertEqual(commandField.flatMap { AppControlAX.text(of: $0, allowsSynthetic: true) }, runSecretCommand)
    }
}
