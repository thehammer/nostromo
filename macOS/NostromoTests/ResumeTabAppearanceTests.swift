import XCTest
import AppKit

/// What the Resume row and the sidebar's "resumed" line actually draw, measured in a bitmap (the #457
/// technique): every line has ink, the ink stays inside the row, and short texts are not cut.
final class ResumeTabAppearanceTests: XCTestCase {
    private typealias F = HistoryFixtures
    private let scale: CGFloat = 2

    private func model() -> ConversationHistoryModel {
        var m = ConversationHistoryModel()
        m.now = { F.now }; m.calendar = F.utcCalendar()
        return m
    }

    private func render(_ view: NSView) throws -> NSBitmapImageRep {
        view.layoutSubtreeIfNeeded()
        view.layout()
        let rep = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: view.bounds))
        view.cacheDisplay(in: view.bounds, to: rep)
        return rep
    }

    /// Ink columns (in points, left to right inclusive) with alpha, within `region` (view coordinates).
    private func inkColumns(_ rep: NSBitmapImageRep, region: NSRect, bounds: NSRect, flipped: Bool = false) -> ClosedRange<CGFloat>? {
        var first: Int?, last: Int?
        let scale = CGFloat(rep.pixelsWide) / bounds.width   // 1x or 2x, whatever the machine gave
        let x0 = max(0, Int(region.minX * scale)), x1 = min(rep.pixelsWide - 1, Int(region.maxX * scale))
        let fromTop = flipped ? region.minY : bounds.height - region.maxY
        let y0 = max(0, Int(fromTop * scale)), y1 = min(rep.pixelsHigh - 1, Int((fromTop + region.height) * scale))
        guard x0 <= x1, y0 <= y1 else { return nil }
        for x in x0...x1 {
            for y in y0...y1 {
                if (rep.colorAt(x: x, y: y)?.alphaComponent ?? 0) > 0.2 { first = first ?? x; last = x; break }
            }
        }
        guard let f = first, let l = last else { return nil }
        return (CGFloat(f) / scale)...(CGFloat(l + 1) / scale)
    }

    /// The ink width of `text` drawn alone and unclipped in `font`.
    private func wholeInkWidth(_ text: String, font: NSFont) -> CGFloat {
        let size = (text as NSString).size(withAttributes: [.font: font])
        let w = Int(ceil(size.width) + 8), h = Int(ceil(size.height) + 4)
        let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w * Int(scale), pixelsHigh: h * Int(scale),
                                   bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                   colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        rep.size = NSSize(width: w, height: h)
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        (text as NSString).draw(at: NSPoint(x: 2, y: 2), withAttributes: [.font: font, .foregroundColor: NSColor.white])
        NSGraphicsContext.restoreGraphicsState()
        var first = w * Int(scale), last = 0
        for x in 0..<rep.pixelsWide { for y in 0..<rep.pixelsHigh where (rep.colorAt(x: x, y: y)?.alphaComponent ?? 0) > 0.2 {
            first = min(first, x); last = max(last, x); break } }
        return CGFloat(last - first + 1) / scale
    }

    private func row(_ e: ConversationEntryWire, width: CGFloat = 560) -> ResumeRowView {
        let v = ResumeRowView(frame: NSRect(x: 0, y: 0, width: width, height: ResumeRowView.height))
        v.appearance = NSAppearance(named: .darkAqua)
        v.configure(model().text(for: e))
        return v
    }

    func testALongRowDrawsEveryLineInsideTheRowAndNothingIsClippedAtTheRightEdge() throws {
        let e = F.entry("a", title: String(repeating: "A very long conversation title ", count: 6), agent: "cody",
                        project: "admin-portal", branch: "feature/a-very-long-branch-name-for-the-resume-tab-work",
                        prs: [456, 457], prompt: String(repeating: "x", count: 80),
                        status: .running(tag: "t", open: true))
        let v = row(e)
        let rep = try render(v)
        for (name, field) in [("title", v.titleField), ("detail", v.detailField), ("prompt", v.promptField), ("status", v.statusField)] {
            XCTAssertTrue(v.bounds.contains(field.frame), "\(name) frame is inside the row: \(field.frame)")
            let ink = try XCTUnwrap(inkColumns(rep, region: field.frame, bounds: v.bounds), "\(name) drew nothing")
            XCTAssertLessThanOrEqual(ink.upperBound, field.frame.maxX + 0.5, "\(name) ink runs past its field")
            XCTAssertLessThanOrEqual(ink.upperBound, v.bounds.width - ResumeRowView.margin + 0.5, "\(name) reaches the row's edge")
        }
        XCTAssertLessThanOrEqual(v.titleField.frame.maxX, v.menuButton.frame.minX, "the title stops before the ⋯ button")
    }

    func testShortStatusAndSensitiveLabelAreDrawnWhole() throws {
        let running = row(F.entry("a", status: .running(tag: "t", open: true)))
        var rep = try render(running)
        var ink = try XCTUnwrap(inkColumns(rep, region: running.statusField.frame, bounds: running.bounds))
        let font = running.statusField.font!
        XCTAssertGreaterThanOrEqual(ink.upperBound - ink.lowerBound, wholeInkWidth("running · switch to", font: font) - 0.5,
                                    "the status text is cut")
        let sensitive = row(F.entry("s", agent: "teri", sensitive: true))
        rep = try render(sensitive)
        ink = try XCTUnwrap(inkColumns(rep, region: sensitive.statusField.frame, bounds: sensitive.bounds), "Sensitive not drawn")
        XCTAssertGreaterThanOrEqual(ink.upperBound - ink.lowerBound, wholeInkWidth("Sensitive", font: sensitive.statusField.font!) - 0.5)
        XCTAssertNil(inkColumns(rep, region: sensitive.promptField.frame, bounds: sensitive.bounds), "a sensitive row shows no prompt")
    }

    /// A resumed focus's "resumed · <date>" text is part of the row's secondary text. A regular sidebar row is one
    /// line, so that text is its tooltip and spoken help (nothing is drawn under the name, so nothing can clip).
    func testTheResumedTextOfARealSidebarRowIsItsTooltipAndHelpOnASingleLineRow() throws {
        var f = Focus(id: "ABCDEF12-0000", agentTag: "cody", projectPath: "/tmp/nostromo", isBuiltIn: false)
        f.resumedAt = F.now
        guard case .focus(_, let label, let secondary?, _)? = buildNavRows([f]).first(where: {
            if case .focus = $0 { return true } else { return false } }) else { return XCTFail("no focus row") }
        let item = NavTabItem(focus: f, label: label, secondary: secondary, indented: false)
        item.appearance = NSAppearance(named: .darkAqua)
        item.frame = NSRect(x: 0, y: 0, width: 240, height: Theme.navItemHeight)
        item.layoutSubtreeIfNeeded()
        XCTAssertTrue(item.toolTip?.hasPrefix("resumed \u{00B7} ") == true, item.toolTip ?? "nil")
        XCTAssertTrue(item.accessibilityHelp()?.hasPrefix("resumed \u{00B7} ") == true, item.accessibilityHelp() ?? "nil")
        XCTAssertNil(item.secondaryFrame, "no second line to draw it on")
        XCTAssertNil(item.secondaryText)
        XCTAssertTrue(item.bounds.contains(item.labelFrame), "the name is inside the row")
    }

    func testWorktreeGoneAndActiveElsewhereStatusesAreDrawnWholeInsideTheRow() throws {
        let cases: [(ConversationStatusWire, String)] = [(.folderGone(worktree: true), "worktree gone"),
                                                         (.activeElsewhere, "active elsewhere?")]
        for (status, words) in cases {
            let v = row(F.entry("a", status: status))
            XCTAssertTrue(v.bounds.contains(v.statusField.frame), "\(words): field inside the row")
            let rep = try render(v)
            let ink = try XCTUnwrap(inkColumns(rep, region: v.statusField.frame, bounds: v.bounds), "\(words) drew nothing")
            XCTAssertGreaterThanOrEqual(ink.upperBound - ink.lowerBound,
                                        wholeInkWidth(words, font: v.statusField.font!) - 0.5, "\(words) is cut")
            XCTAssertLessThanOrEqual(ink.upperBound, v.bounds.width - ResumeRowView.margin + 0.5)
        }
    }

    func testTheMovedHereNoticeDrawsInATranscriptNoteAndIsNotClipped() throws {
        let text = "This conversation ran in /Users/x/Code/nostromo-feature-session-history, which no longer exists. "
            + "Now in /Users/x/Code/nostromo. It was on feature/old; main is checked out here."
        let note = NoteBlockView(text: text)
        note.appearance = NSAppearance(named: .darkAqua)
        let width: CGFloat = 480
        note.frame = NSRect(x: 0, y: 0, width: width, height: 10)
        note.layoutSubtreeIfNeeded()
        let height = max(note.fittingSize.height, 30)
        note.frame = NSRect(x: 0, y: 0, width: width, height: height)
        note.layoutSubtreeIfNeeded()
        let rep = try render(note)
        let full = NSRect(x: 0, y: 0, width: width, height: height)
        let ink = try XCTUnwrap(inkColumns(rep, region: full, bounds: full), "the note drew nothing")
        XCTAssertGreaterThanOrEqual(ink.lowerBound, NoteBlockView.horizontalInset - 1, "clipped on the left")
        XCTAssertLessThanOrEqual(ink.upperBound, width - NoteBlockView.horizontalInset + 1, "clipped on the right")
        // The last line (bottom of the note) has ink too: the text wrapped, it was not cut off.
        let bottom = NSRect(x: 0, y: 0, width: width, height: height * 0.4)
        XCTAssertNotNil(inkColumns(rep, region: bottom, bounds: full), "the last line of the note is missing")
    }
}
