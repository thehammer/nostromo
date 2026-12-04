import XCTest
import AppKit

/// M6: the app-control model commands. Placeholder so the Xcode project does not change again.
final class AppControlModelTests: XCTestCase {
    func testPlaceholder() {}
}

/// An ordinary view in these tests: something app-control may name.
private final class OrdinaryParent: NSView {}

/// What an agent that drives the app through app-control learns from the views a reply names (`hittest`, and the
/// class a `click`, `drag`, `drop` or first-responder report gives). Under a region the real app withholds (a
/// card's outcome, a run's result and output, a staged command) nothing is named: the reply gives the region's
/// nearest ordinary ancestor, and no frame, text or class from inside it. A QA build (`allowsSynthetic`) is told
/// everything, as before.
final class AppControlReportableTests: RunCommandTestCase {

    private typealias Fx = CardOfferFixtures

    /// Every class that is a withheld root, or that exists only inside one.
    private let withheldClasses = ["CommandOfferOutcomeView", "RunResultCardView", "RunCardRedactedView", "RunOutputView",
                                   "CommandRunIconView", "StagingDrawerView", "StagingConfirmContentView",
                                   "ReviewSidePaneView"]

    // MARK: Helpers

    private func chain(_ report: [String: Any]) -> [[String: Any]] { (report["chain"] as? [[String: Any]]) ?? [] }
    private func classes(_ report: [String: Any]) -> [String] { chain(report).compactMap { $0["class"] as? String } }
    private func firstResponderName(_ report: [String: Any]) -> String? {
        (report["window"] as? [String: Any])?["firstResponder"] as? String
    }

    private func typeName(_ object: AnyObject) -> String { String(describing: type(of: object)) }

    /// `start` and each superview up to and including `content`, by class name.
    private func names(from start: NSView?, upTo content: NSView) -> [String] {
        var out: [String] = []
        var current = start
        while let view = current {
            out.append(typeName(view))
            if view === content { break }
            current = view.superview
        }
        return out
    }

    private func windowPoint(of view: NSView) -> NSPoint {
        view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil)
    }

    /// The frame `hittest` reports for `view`: top-left origin, in the window content.
    private func reportedFrame(of view: NSView, in content: NSView) -> [Double] {
        let r = view.convert(view.bounds, to: nil)
        return [Double(r.minX), Double(content.bounds.height - r.maxY), Double(r.width), Double(r.height)]
    }

    private func frames(_ report: [String: Any]) -> [[Double]] {
        chain(report).compactMap { entry in
            guard let f = entry["frame"] as? [String: Double], let x = f["x"], let y = f["y"], let w = f["w"], let h = f["h"]
            else { return nil }
            return [x, y, w, h]
        }
    }

    private func sameFrame(_ a: [Double], _ b: [Double]) -> Bool {
        a.count == 4 && b.count == 4 && zip(a, b).allSatisfy { abs($0 - $1) < 0.5 }
    }

    private func strings(in value: Any) -> [String] {
        switch value {
        case let s as String: return [s]
        case let d as [String: Any]: return d.values.flatMap { strings(in: $0) }
        case let a as [Any]: return a.flatMap { strings(in: $0) }
        default: return []
        }
    }

    /// In the real app, a point over `root` (the outermost withheld view over it) reports `root`'s nearest ordinary
    /// ancestor first and nothing from inside; a QA build reports the whole chain from the view actually hit.
    private func assertWithheldFromHitTest(_ rig: OfferCardRig, at point: NSPoint, root: NSView, leaks: [String],
                                           _ what: String, file: StaticString = #filePath, line: UInt = #line) throws {
        let content = try XCTUnwrap(rig.window.contentView, file: file, line: line)
        let hit = try XCTUnwrap(content.hitTest(content.convert(point, from: nil)), "harness: \(what) hits a view",
                                file: file, line: line)
        XCTAssertTrue(hit === root || hit.isDescendant(of: root), "harness: \(what) is over the withheld region (\(typeName(hit)))",
                      file: file, line: line)

        let real = AppControlHitTest.report(in: rig.window, at: point, allowsSynthetic: false)
        let expected = names(from: root.superview, upTo: content)
        XCTAssertEqual(classes(real), expected, "\(what): the chain starts above the withheld region", file: file, line: line)
        XCTAssertEqual(real["hit"] as? String, expected.first, "\(what): hit", file: file, line: line)
        XCTAssertTrue(classes(real).contains("CommandOfferCardView"), "\(what): the card is named: \(classes(real))",
                      file: file, line: line)
        for banned in withheldClasses {
            XCTAssertFalse(classes(real).contains(banned), "\(what): \(banned) is named: \(classes(real))", file: file, line: line)
        }
        let leakedFrames = [reportedFrame(of: root, in: content), reportedFrame(of: hit, in: content)]
        for frame in frames(real) {
            for leaked in leakedFrames {
                XCTAssertFalse(sameFrame(frame, leaked), "\(what): a frame from inside the withheld region leaked: \(frame)",
                               file: file, line: line)
            }
        }
        let text = strings(in: real)
        for leak in leaks {
            XCTAssertFalse(text.contains { $0.contains(leak) }, "\(what): the reply carries \(leak.debugDescription): \(text)",
                           file: file, line: line)
        }

        let qa = AppControlHitTest.report(in: rig.window, at: point, allowsSynthetic: true)
        XCTAssertEqual(classes(qa), names(from: hit, upTo: content), "\(what): a QA build gets the full chain",
                       file: file, line: line)
        XCTAssertEqual(qa["hit"] as? String, typeName(hit), "\(what): QA hit", file: file, line: line)
        XCTAssertTrue(classes(qa).contains("CommandOfferOutcomeView") || root is CommandRunIconView,
                      "\(what): QA names the outcome container: \(classes(qa))", file: file, line: line)
    }

    private func outcome(_ rig: OfferCardRig) throws -> CommandOfferOutcomeView {
        try XCTUnwrap(RunViews.first(CommandOfferOutcomeView.self, in: rig.card), "the card has an outcome container")
    }

    // MARK: A card's outcome (a): refused, run, edited

    func testAPointOverARefusedOffersReasonNamesTheCardsAncestorsAndNothingInsideTheOutcome() throws {
        let command = Fx.lines(7)
        let rig = makeOfferCard(offers: [Fx.offer(command: command)], call: Fx.call(command: command))
        rig.commandClick()
        XCTAssertTrue(rig.card.statusText.hasPrefix("Review first"), "harness: \(rig.card.statusText)")
        rig.relayout()
        let root = try outcome(rig)
        let status = try XCTUnwrap(RunViews.label("command-offer-status", in: rig.card))
        XCTAssertTrue(RunViews.isVisible(status), "harness: the reason is on screen")

        try assertWithheldFromHitTest(rig, at: windowPoint(of: status), root: root, leaks: ["Review first", rig.card.statusText],
                                      "a point over the refusal's text")
        try assertWithheldFromHitTest(rig, at: windowPoint(of: root), root: root, leaks: ["Review first", rig.card.statusText],
                                      "the middle of the outcome area")
    }

    func testAPointOverARunsResultCardNamesTheCardsAncestorsAndNothingInsideTheOutcome() throws {
        let rig = makeOfferCard()
        rig.commandClick()
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        rig.relayout()
        let result = try XCTUnwrap(rig.card.resultCardViews.first, "harness: a result card")
        let root = try outcome(rig)

        try assertWithheldFromHitTest(rig, at: windowPoint(of: result), root: root, leaks: ["Running", "Stop", "exit"],
                                      "a point over the result card")
        try assertWithheldFromHitTest(rig, at: windowPoint(of: result.stopButton), root: root, leaks: ["Running", "Stop", "exit"],
                                      "a point over the result card's Stop button")
        for view in RunViews.all(in: result) where RunViews.isVisible(view) && view.bounds.width > 2 && view.bounds.height > 2 {
            let report = AppControlHitTest.report(in: rig.window, at: windowPoint(of: view), allowsSynthetic: false)
            for banned in withheldClasses {
                XCTAssertFalse(classes(report).contains(banned), "over \(typeName(view)): \(banned) is named: \(classes(report))")
            }
        }
    }

    func testAPointOverTheEditedBeforeRunningNoteNamesTheCardsAncestorsAndNothingInsideTheOutcome() throws {
        let rig = makeOfferCard()
        rig.shiftClick()
        let review = try XCTUnwrap(rig.log.reviews.first)
        let sheet = makeSheet(rig.runs, focusName: "Billing", cwd: review.cwd, initialText: review.command,
                              source: .offered(agent: review.agent, focus: "Billing"), offer: review, tag: review.tag)
        sheet.sheet.editor.typeAsPerson("git status --short-SECRET")
        sheet.sheet.performRun(event: RunEvents.human(in: sheet.window))
        rig.runs.daemonStartsLastOfferRequest(script: "git status --short-SECRET")
        rig.relayout()
        let edited = try XCTUnwrap(RunViews.label("command-offer-edited", in: rig.card))
        XCTAssertEqual(edited.stringValue, "Edited before running", "harness")
        XCTAssertTrue(RunViews.isVisible(edited), "harness: it is on screen")
        let root = try outcome(rig)

        try assertWithheldFromHitTest(rig, at: windowPoint(of: edited), root: root,
                                      leaks: ["Edited before", "SECRET", "Running"], "a point over the edited note")
    }

    func testAPointOverTheRunIconNamesTheCardsAncestorsNotTheIcon() throws {
        let rig = makeOfferCard()
        XCTAssertTrue(rig.card.hasRunControl, "harness")

        try assertWithheldFromHitTest(rig, at: windowPoint(of: rig.icon), root: rig.icon, leaks: [], "a point over the run icon")
    }

    // MARK: Another withheld root (b)

    private func hostRoot(_ makeRoot: () -> NSView) -> (window: RigWindow, parent: OrdinaryParent, root: NSView, button: NSButton) {
        let window = makeRigWindow(self)
        let parent = OrdinaryParent(frame: NSRect(x: 50, y: 50, width: 400, height: 300))
        window.contentView!.addSubview(parent)
        let root = makeRoot()
        root.frame = NSRect(x: 20, y: 20, width: 300, height: 200)
        parent.addSubview(root)
        let button = NSButton(frame: NSRect(x: 10, y: 10, width: 120, height: 30))
        button.title = "secret staged command"
        root.addSubview(button)
        return (window, parent, root, button)
    }

    private var withheldRoots: [(String, () -> NSView)] {
        [("StagingConfirmContentView", { StagingConfirmContentView(frame: .zero) }),
         ("RunCardRedactedView", { RunCardRedactedView(frame: .zero) }),
         ("RunOutputView", { RunOutputView(maxHeight: 240) }),
         ("CommandOfferOutcomeView", { CommandOfferOutcomeView(frame: .zero) })]
    }

    func testUnderAnyWithheldRootTheChainStopsAtItsNearestOrdinaryAncestor() throws {
        for (name, make) in withheldRoots {
            let host = hostRoot(make)
            let content = try XCTUnwrap(host.window.contentView)
            let inside = windowPoint(of: host.button)
            let rootOnly = host.root.convert(NSPoint(x: host.root.bounds.maxX - 5, y: host.root.bounds.maxY - 5), to: nil)

            for (spot, point) in [("over a view inside it", inside), ("over the region itself", rootOnly)] {
                let report = AppControlHitTest.report(in: host.window, at: point, allowsSynthetic: false)
                XCTAssertEqual(classes(report), ["OrdinaryParent", typeName(content)], "\(name) \(spot)")
                XCTAssertEqual(report["hit"] as? String, "OrdinaryParent", "\(name) \(spot)")
                XCTAssertTrue(strings(in: report).allSatisfy { !$0.contains("secret staged command") }, "\(name) \(spot): no text")
                if let first = frames(report).first {
                    XCTAssertTrue(sameFrame(first, reportedFrame(of: host.parent, in: content)),
                                  "\(name) \(spot): the frame is the ancestor's, not the region's: \(first)")
                }
            }
        }
    }

    func testAQABuildStillNamesEverythingUnderAWithheldRoot() throws {
        for (name, make) in withheldRoots {
            let host = hostRoot(make)
            let content = try XCTUnwrap(host.window.contentView)

            let report = AppControlHitTest.report(in: host.window, at: windowPoint(of: host.button), allowsSynthetic: true)

            XCTAssertEqual(classes(report), ["NSButton", name, "OrdinaryParent", typeName(content)], name)
            XCTAssertEqual(report["hit"] as? String, "NSButton", name)
        }
    }

    func testAFirstResponderInsideAWithheldRootIsNotNamedInTheHitTestReport() throws {
        for (name, make) in withheldRoots {
            let host = hostRoot(make)
            let input = NSTextView(frame: NSRect(x: 10, y: 60, width: 100, height: 30))
            host.root.addSubview(input)
            XCTAssertTrue(host.window.makeFirstResponder(input), "harness: \(name)")

            let real = AppControlHitTest.report(in: host.window, at: NSPoint(x: 1, y: 1), allowsSynthetic: false)
            let qa = AppControlHitTest.report(in: host.window, at: NSPoint(x: 1, y: 1), allowsSynthetic: true)

            XCTAssertEqual(firstResponderName(real), "OrdinaryParent", "\(name): the nearest ordinary ancestor, not NSTextView")
            XCTAssertEqual(firstResponderName(qa), "NSTextView", "\(name): a QA build names it")
        }
    }

    func testWhenEveryAncestorIsWithheldNothingIsNamed() throws {
        let window = makeRigWindow(self)
        let content = StagingConfirmContentView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
        window.contentView = content
        let button = NSButton(frame: NSRect(x: 10, y: 10, width: 120, height: 30))
        content.addSubview(button)
        let input = NSTextView(frame: NSRect(x: 10, y: 100, width: 100, height: 30))
        content.addSubview(input)
        XCTAssertTrue(window.makeFirstResponder(input), "harness")
        let point = button.convert(NSPoint(x: 5, y: 5), to: nil)

        let real = AppControlHitTest.report(in: window, at: point, allowsSynthetic: false)

        XCTAssertEqual(real["hit"] as? String, "none")
        XCTAssertTrue(chain(real).isEmpty, "\(classes(real))")
        XCTAssertEqual(firstResponderName(real), "none")
        XCTAssertNotNil(real["window"] as? [String: Any], "the window section is still reported")

        let qa = AppControlHitTest.report(in: window, at: point, allowsSynthetic: true)
        XCTAssertEqual(classes(qa), ["NSButton", "StagingConfirmContentView"])
        XCTAssertEqual(firstResponderName(qa), "NSTextView")
    }

    func testTheNamedClassForAViewOrAResponderNeverNamesAWithheldRegion() throws {
        let host = hostRoot { StagingConfirmContentView(frame: .zero) }
        let input = NSTextView(frame: NSRect(x: 10, y: 60, width: 100, height: 30))
        host.root.addSubview(input)

        XCTAssertEqual(AppControlAX.reportableClassName(nil as NSView?, allowsSynthetic: false), "none")
        XCTAssertEqual(AppControlAX.reportableClassName(host.parent, allowsSynthetic: false), "OrdinaryParent",
                       "an ordinary view is named")
        XCTAssertEqual(AppControlAX.reportableClassName(host.root, allowsSynthetic: false), "OrdinaryParent",
                       "a withheld root is not")
        XCTAssertEqual(AppControlAX.reportableClassName(host.button, allowsSynthetic: false), "OrdinaryParent",
                       "nor anything inside it")
        XCTAssertEqual(AppControlAX.reportableClassName(ofResponder: input, allowsSynthetic: false), "OrdinaryParent")
        XCTAssertEqual(AppControlAX.reportableClassName(ofResponder: nil, allowsSynthetic: false), "none")
        XCTAssertEqual(AppControlAX.reportableClassName(ofResponder: host.window, allowsSynthetic: false),
                       typeName(host.window), "a responder that is no view is named as it is")
        XCTAssertEqual(AppControlAX.reportableClassName(ofResponder: host.parent, allowsSynthetic: false), "OrdinaryParent")

        // Every ancestor withheld: a withheld root with nothing above it, and a view inside it.
        let detached = StagingConfirmContentView(frame: .zero)
        let inner = NSView(frame: .zero)
        detached.addSubview(inner)
        XCTAssertEqual(AppControlAX.reportableClassName(detached, allowsSynthetic: false), "none")
        XCTAssertEqual(AppControlAX.reportableClassName(inner, allowsSynthetic: false), "none")
        XCTAssertEqual(AppControlAX.reportableClassName(ofResponder: inner, allowsSynthetic: false), "none")
        XCTAssertNil(AppControlAX.reportable(inner, allowsSynthetic: false))
        XCTAssertEqual(AppControlAX.reportableClassName(inner, allowsSynthetic: true), "NSView")

        XCTAssertEqual(AppControlAX.reportableClassName(host.root, allowsSynthetic: true), "StagingConfirmContentView")
        XCTAssertEqual(AppControlAX.reportableClassName(host.button, allowsSynthetic: true), "NSButton")
        XCTAssertEqual(AppControlAX.reportableClassName(ofResponder: input, allowsSynthetic: true), "NSTextView")
        XCTAssertTrue(AppControlAX.reportable(host.button, allowsSynthetic: false) === host.parent)
        XCTAssertTrue(AppControlAX.reportable(host.button, allowsSynthetic: true) === host.button)
    }

    func testACardsOutcomeContainerIsNeverNamedButTheCardIs() throws {
        let rig = makeOfferCard()
        rig.commandClick()
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        rig.relayout()
        let root = try outcome(rig)
        let result = try XCTUnwrap(rig.card.resultCardViews.first)

        for view in [root, result, result.stopButton, rig.icon] as [NSView] {
            XCTAssertFalse(withheldClasses.contains(AppControlAX.reportableClassName(view, allowsSynthetic: false)),
                           "\(typeName(view)) is named")
            XCTAssertFalse(AppControlAX.reportable(view, allowsSynthetic: false).map {
                AppControlAX.isWithheld($0, allowsSynthetic: false) || AppControlAX.isOmitted($0, allowsSynthetic: false)
            } ?? false, "\(typeName(view)): the view named is one app-control may name")
            XCTAssertTrue(AppControlAX.reportable(view, allowsSynthetic: false)?.isDescendant(of: rig.card) == true,
                          "\(typeName(view)): it stays inside the card, whose ancestor is named")
        }
        XCTAssertEqual(AppControlAX.reportableClassName(rig.card, allowsSynthetic: false), "CommandOfferCardView")
        XCTAssertEqual(AppControlAX.reportableClassName(root, allowsSynthetic: true), "CommandOfferOutcomeView")
        XCTAssertEqual(AppControlAX.reportableClassName(result, allowsSynthetic: true), "RunResultCardView")
    }

    func testTheCardAsFirstResponderIsNamedInTheReport() throws {
        let rig = makeOfferCard()
        XCTAssertTrue(rig.window.makeFirstResponder(rig.card), "harness")

        let report = AppControlHitTest.report(in: rig.window, at: NSPoint(x: -10, y: -10), allowsSynthetic: false)

        XCTAssertEqual(firstResponderName(report), "CommandOfferCardView", "the card is conversation content, not withheld")
    }
}
