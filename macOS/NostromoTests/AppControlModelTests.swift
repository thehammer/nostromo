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

    // MARK: Searching views (`ax --class`, `find`) never reaches a withheld or omitted subtree

    /// The window rect of `view`, as `find` reports hits (AppKit window coordinates).
    private func windowRect(_ view: NSView) -> NSRect { view.convert(view.bounds, to: nil) }

    /// A label of the run's result card that no label elsewhere on the card repeats, lowercased: what `find`
    /// would match only inside the outcome.
    private func textOnlyTheResultShows(_ rig: OfferCardRig, result: NSView, outcome: NSView) throws -> String {
        let outside = RunViews.all(in: rig.card).compactMap { $0 as? NSTextField }
            .filter { !$0.isDescendant(of: outcome) }.map { $0.stringValue.lowercased() }
        let candidates = RunViews.visibleTexts(in: result).map { $0.lowercased().trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { candidate in (3...100).contains(candidate.count) && !outside.contains { text in text.contains(candidate) } }
        return try XCTUnwrap(candidates.first, "harness: the result card shows a text of its own: \(RunViews.visibleTexts(in: result))")
    }

    /// The reply for a class nobody has, with the needle replaced, so replies for different needles compare.
    private func notFoundShape(_ error: Error, needle: String) -> (error: AppControlError, message: String)? {
        guard let error = error as? AppControlError else { return nil }
        return (error, error.message.replacingOccurrences(of: needle, with: "<needle>"))
    }

    private func axError(_ needle: String, in window: NSWindow, allowsSynthetic: Bool = false) -> Error? {
        do { _ = try AppControlAX.axTarget(classContaining: needle, in: window, allowsSynthetic: allowsSynthetic); return nil }
        catch { return error }
    }

    func testAnAxOrFindSearchInTheRealAppNeverFindsAViewInsideACardsOutcomeButAQABuildDoes() throws {
        let rig = makeOfferCard()
        rig.commandClick()
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        rig.relayout()
        let result = try XCTUnwrap(rig.card.resultCardViews.first, "harness: a result card sits under the card")
        let root = try outcome(rig)
        let needle = try textOnlyTheResultShows(rig, result: result, outcome: root)

        // A view that is not withheld is found either way (the search itself works).
        XCTAssertNoThrow(try AppControlAX.axTarget(classContaining: "commandoffercardview", in: rig.window, allowsSynthetic: false))

        for name in ["runresultcardview", "commandofferoutcomeview"] {
            XCTAssertNotNil(axError(name, in: rig.window), "real app: ax --class \(name) throws")
            XCTAssertEqual(axError(name, in: rig.window) as? AppControlError,
                           AppControlError.notFound("no view with class containing \(name)"), "real app: \(name) is \"not found\"")
            XCTAssertTrue(AppControlAX.matches(name, in: rig.window, allowsSynthetic: false).isEmpty,
                          "real app: find \(name) names nothing")
            XCTAssertNil(axError(name, in: rig.window, allowsSynthetic: true), "QA: ax --class \(name) finds it")
            XCTAssertFalse(AppControlAX.matches(name, in: rig.window, allowsSynthetic: true).isEmpty, "QA: find \(name) finds it")
        }
        XCTAssertTrue(try AppControlAX.axTarget(classContaining: "runresultcardview", in: rig.window, allowsSynthetic: true) === result)
        XCTAssertTrue(try AppControlAX.axTarget(classContaining: "commandofferoutcomeview", in: rig.window, allowsSynthetic: true) === root)

        // Text only the outcome shows: no hit at or inside the outcome in the real app, one in a QA build.
        let area = windowRect(root).insetBy(dx: -0.5, dy: -0.5)
        let real = AppControlAX.matches(needle, in: rig.window, allowsSynthetic: false)
        XCTAssertFalse(real.contains { area.contains($0.rectInWindow) },
                       "real app: find \(needle.debugDescription) names something inside the outcome: \(real.map { $0.text ?? $0.cls })")
        for banned in withheldClasses {
            XCTAssertFalse(real.contains { $0.cls == banned }, "real app: find names \(banned)")
        }
        let qa = AppControlAX.matches(needle, in: rig.window, allowsSynthetic: true)
        XCTAssertTrue(qa.contains { area.contains($0.rectInWindow) }, "QA: find \(needle.debugDescription) finds the text: \(qa.map { $0.text ?? $0.cls })")
    }

    func testAnAxSearchForAViewUnderAnyWithheldRootIsTheSameNotFoundAsForAClassThatDoesNotExist() throws {
        for (name, make) in withheldRoots {
            let host = hostRoot(make)
            let rootNeedle = name.lowercased()

            let nothing = try XCTUnwrap(axError("zzznone", in: host.window), "\(name): a class nobody has throws")
            let nothingShape = try XCTUnwrap(notFoundShape(nothing, needle: "zzznone"))
            for needle in [rootNeedle, "nsbutton"] {
                let withheld = try XCTUnwrap(axError(needle, in: host.window), "\(name): real app, ax --class \(needle) throws")
                let shape = try XCTUnwrap(notFoundShape(withheld, needle: needle))
                XCTAssertEqual(shape.message, nothingShape.message, "\(name)/\(needle): the same words as for a class that does not exist")
                XCTAssertEqual(shape.error, AppControlError.notFound("no view with class containing \(needle)"), "\(name)/\(needle)")
                XCTAssertEqual(nothing as? AppControlError, AppControlError.notFound("no view with class containing zzznone"))
                XCTAssertNil(axError(needle, in: host.window, allowsSynthetic: true), "\(name)/\(needle): QA finds it")
            }
            // What is above the region is still found, and so is what is under it only in QA.
            let parent = try AppControlAX.axTarget(classContaining: "ordinaryparent", in: host.window, allowsSynthetic: false)
            XCTAssertTrue(parent === host.parent, "\(name): the ordinary ancestor is found")
            XCTAssertNoThrow(try AppControlAX.axTarget(classContaining: "nsbutton", in: host.window, allowsSynthetic: true), name)
            XCTAssertTrue(try AppControlAX.axTarget(classContaining: rootNeedle, in: host.window, allowsSynthetic: true) === host.root, name)
            XCTAssertTrue(AppControlAX.matches("secret staged command", in: host.window, allowsSynthetic: false).isEmpty,
                          "\(name): the button's title is not named")
            XCTAssertTrue(AppControlAX.matches("nsbutton", in: host.window, allowsSynthetic: false).isEmpty,
                          "\(name): find does not name the view inside the region")
            XCTAssertFalse(AppControlAX.matches("nsbutton", in: host.window, allowsSynthetic: true).isEmpty, "\(name): QA does")
        }
    }

    func testTheFirstReportableViewWalkNeverReturnsAWithheldRootOrAnythingInsideIt() throws {
        for (name, make) in withheldRoots {
            let root = make()
            let inner = NSButton(frame: .zero)
            root.addSubview(inner)

            XCTAssertNil(AppControlAX.firstReportableView(from: root, allowsSynthetic: false) { _ in true },
                         "\(name): a root that is itself withheld (or omitted) yields nothing")
            XCTAssertNil(AppControlAX.firstReportableView(from: root, allowsSynthetic: false) { $0 === inner },
                         "\(name): nor does a view inside it")
            XCTAssertTrue(AppControlAX.firstReportableView(from: root, allowsSynthetic: true) { _ in true } === root, name)
            XCTAssertTrue(AppControlAX.firstReportableView(from: root, allowsSynthetic: true) { $0 === inner } === inner, name)
        }
        let host = hostRoot { StagingConfirmContentView(frame: .zero) }
        XCTAssertTrue(AppControlAX.firstReportableView(from: host.parent, allowsSynthetic: false) { $0 === host.parent } === host.parent)
        XCTAssertNil(AppControlAX.firstReportableView(from: host.parent, allowsSynthetic: false) { $0 === host.button })
        XCTAssertNil(AppControlAX.firstReportableView(from: host.parent, allowsSynthetic: false) { $0 === host.root })
    }

    // MARK: A click's reply

    /// What `click` and `drag` answer for a click at `point` (the server returns `AppControlAX.hitReply`).
    private func clickReply(_ rig: OfferCardRig, at point: NSPoint, allowsSynthetic: Bool) -> String {
        AppControlAX.hitReply(in: rig.window, at: point, allowsSynthetic: allowsSynthetic)
    }

    func testTheReplyToAClickOverACardsOutcomeNamesTheCardsAncestorNotTheOutcomeOrTheResultCard() throws {
        let rig = makeOfferCard()
        rig.commandClick()
        rig.runs.daemonStartsLastOfferRequest(script: Fx.command)
        rig.relayout()
        let result = try XCTUnwrap(rig.card.resultCardViews.first, "harness")
        let root = try outcome(rig)
        let content = try XCTUnwrap(rig.window.contentView)
        let allowed = names(from: root.superview, upTo: content)

        for (what, view) in [("the outcome", root), ("the result card", result), ("its Stop button", result.stopButton)] as [(String, NSView)] {
            let point = windowPoint(of: view)
            let hit = try XCTUnwrap(content.hitTest(content.convert(point, from: nil)), "harness: \(what) is hit")
            XCTAssertTrue(hit === root || hit.isDescendant(of: root), "harness: \(what) is over the outcome (\(typeName(hit)))")

            let reply = clickReply(rig, at: point, allowsSynthetic: false)

            XCTAssertTrue(allowed.contains(reply), "\(what): the reply names a view above the outcome, not \(reply)")
            XCTAssertFalse(withheldClasses.contains(reply), "\(what): \(reply) is withheld")
            XCTAssertNotEqual(reply, "CommandOfferOutcomeView", what)
            XCTAssertNotEqual(reply, "RunResultCardView", what)
            XCTAssertEqual(clickReply(rig, at: point, allowsSynthetic: true), typeName(hit), "\(what): a QA build names the view hit")
        }
    }

    func testTheCardAsFirstResponderIsNamedInTheReport() throws {
        let rig = makeOfferCard()
        XCTAssertTrue(rig.window.makeFirstResponder(rig.card), "harness")

        let report = AppControlHitTest.report(in: rig.window, at: NSPoint(x: -10, y: -10), allowsSynthetic: false)

        XCTAssertEqual(firstResponderName(report), "CommandOfferCardView", "the card is conversation content, not withheld")
    }
}
