import XCTest
import AppKit
import NostromoKit

// Contract (links in the conversation, click half). A URL or email address in an agent's prose or in the
// operator's own message is a link; a click opens it, and nothing else does.
//
//  L3-1  a plain click opens exactly the link's URL (an address opens `mailto:`), in prose and in the
//        operator's own bubble.
//  L3-2  only https, http and mailto are links. file:, javascript:, ssh:, vscode:, data: (bare or as a
//        Markdown target) are plain text with no `.link`, and activating one opens nothing.
//  L3-3  a Markdown link whose text names one place and whose target is another asks first (a sheet with
//        Cancel as the default); nothing opens until Open. An honest link opens with no sheet. Command
//        held makes no difference.
//  L3-4  hovering a link shows the real target, host bold, a mixed-script host as punycode; moving off
//        clears it.
//  L3-5  tool calls and tool output carry no links; a label without a link handler opens nothing.
//  L3-6  only a person opens a link: a synthetic (app-control) event, a stale event, an event-less
//        accessibility press with VoiceOver off, or an event from another window opens nothing, and the
//        sheet's Open decision is held to the same gate. The QA instance (`allowsSynthetic`) and
//        VoiceOver are let through.
//  L3-7  keyboard: Tab and Shift-Tab step through links in reading order and stop at the ends; Return on
//        the focused link goes through the same gate and, for a mismatched link, the same sheet.
//
// Hermetic: the opener and the sheet presenter are injected (nothing reaches NSWorkspace or shows a
// sheet), pasteboards are private, windows are offscreen and closed in teardown. The gate's own seams
// (VoiceOver, synthetic input, the clock) are set on each handler.

final class TranscriptLinkClickTests: MouseQueueTestCase {

    // MARK: Rig

    fileprivate typealias Decide = (_ open: Bool, _ event: NSEvent?, _ control: NSView?) -> Void

    private final class Rig {
        let window: NSWindow
        let card: MarkdownCardView
        var opened: [URL] = []
        var sheets: [(prompt: LinkMismatchSheet.Prompt, window: NSWindow, decide: Decide)] = []
        init(window: NSWindow, card: MarkdownCardView) { self.window = window; self.card = card }
    }

    private func privatePasteboard() -> NSPasteboard {
        let pb = NSPasteboard(name: NSPasteboard.Name("TranscriptLinkClickTests-\(UUID().uuidString)"))
        addTeardownBlock { pb.releaseGlobally() }
        return pb
    }

    private func offscreen(_ size: NSSize = NSSize(width: 520, height: 400)) -> NSWindow {
        let window = GestureFixtures.offscreenWindow(size: size)
        addTeardownBlock { window.contentView = nil; window.close() }
        return window
    }

    private func install(_ rig: Rig) {
        let handler = rig.card.linkHandler
        handler.opener = { [unowned rig] in rig.opened.append($0) }
        handler.presenter = { [unowned rig] prompt, window, decide in rig.sheets.append((prompt, window, decide)) }
        handler.voiceOverEnabled = { false }
        handler.allowsSynthetic = { false }
    }

    private func rig(_ markdown: String, width: CGFloat = 480) -> Rig {
        let window = offscreen()
        let card = MarkdownCardView(markdown: markdown, pasteboard: privatePasteboard())
        card.presetWidth = width
        card.frame = NSRect(x: 0, y: 0, width: width,
                            height: MarkdownCardView.measuredHeight(markdown: markdown, width: width))
        window.contentView!.addSubview(card)
        card.layoutSubtreeIfNeeded()
        let rig = Rig(window: window, card: card)
        install(rig)
        return rig
    }

    // MARK: Events

    private func human(_ rig: Rig, flags: NSEvent.ModifierFlags = []) -> NSEvent {
        NSEvent.mouseEvent(with: .leftMouseUp, location: NSPoint(x: 30, y: 30), modifierFlags: flags,
                           timestamp: ProcessInfo.processInfo.systemUptime,
                           windowNumber: rig.window.windowNumber, context: nil,
                           eventNumber: 4243, clickCount: 1, pressure: 0)!
    }

    private func synthetic(_ rig: Rig) throws -> NSEvent {
        try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: rig.window))
    }

    private func stale(_ rig: Rig) -> NSEvent {
        GestureFixtures.mouse(.leftMouseUp, in: rig.window,
                              timestamp: ProcessInfo.processInfo.systemUptime - HumanGesture.maxEventAge - 5)
    }

    private func keyEvent(_ rig: Rig, characters: String, keyCode: UInt16,
                          flags: NSEvent.ModifierFlags = [], timestamp: TimeInterval = ProcessInfo.processInfo.systemUptime) -> NSEvent {
        NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: timestamp,
                         windowNumber: rig.window.windowNumber, context: nil,
                         characters: characters, charactersIgnoringModifiers: characters,
                         isARepeat: false, keyCode: keyCode)!
    }

    private func returnKey(_ rig: Rig) -> NSEvent { keyEvent(rig, characters: "\r", keyCode: 36) }

    /// Make `event` what `NSApp.currentEvent` reports, the way AppKit does before it calls a link's click.
    private func makeCurrent(_ event: NSEvent, file: StaticString = #filePath, line: UInt = #line) {
        _ = NSApplication.shared
        NSApp.postEvent(event, atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)
        XCTAssertEqual(NSApp.currentEvent?.type, event.type, "could not make the event current", file: file, line: line)
        XCTAssertEqual(NSApp.currentEvent?.windowNumber, event.windowNumber, file: file, line: line)
    }

    /// A mouse-up in the window of `rig` on the character at `index` of `textView`, as a person's click on a link.
    private func mouseUp(on textView: NSTextView, at index: Int, in window: NSWindow) -> NSEvent {
        let layout = textView.layoutManager!, container = textView.textContainer!
        let glyph = layout.glyphIndexForCharacter(at: index)
        var box = layout.boundingRect(forGlyphRange: NSRange(location: glyph, length: 1), in: container)
        box.origin.x += textView.textContainerOrigin.x
        box.origin.y += textView.textContainerOrigin.y
        let point = textView.convert(NSPoint(x: box.midX, y: box.midY), to: nil)
        return NSEvent.mouseEvent(with: .leftMouseUp, location: point, modifierFlags: [],
                                  timestamp: ProcessInfo.processInfo.systemUptime,
                                  windowNumber: window.windowNumber, context: nil,
                                  eventNumber: 4245, clickCount: 1, pressure: 0)!
    }

    // MARK: Activation

    private func linkValue(_ rig: Rig, _ index: Int, file: StaticString = #filePath, line: UInt = #line) -> (value: Any, at: Int)? {
        guard rig.card.linkRanges.indices.contains(index) else {
            XCTFail("link \(index) not found; links: \(rig.card.linkRanges) in \(rig.card.renderedText.string.debugDescription)",
                    file: file, line: line)
            return nil
        }
        let at = rig.card.linkRanges[index].location
        guard let value = rig.card.renderedText.attribute(.link, at: at, effectiveRange: nil) else {
            XCTFail("no link value at \(at)", file: file, line: line)
            return nil
        }
        return (value, at)
    }

    private func activate(_ rig: Rig, _ index: Int = 0, with event: NSEvent?,
                          file: StaticString = #filePath, line: UInt = #line) {
        guard let link = linkValue(rig, index, file: file, line: line) else { return }
        rig.card.activateLink(link.value, at: link.at, event: event)
    }

    private func click(_ rig: Rig, _ index: Int = 0, flags: NSEvent.ModifierFlags = [],
                       file: StaticString = #filePath, line: UInt = #line) {
        activate(rig, index, with: human(rig, flags: flags), file: file, line: line)
    }

    private func linkTexts(_ attributed: NSAttributedString) -> [String] {
        var out: [String] = []
        attributed.enumerateAttribute(.link, in: NSRange(location: 0, length: attributed.length)) { v, r, _ in
            if v != nil { out.append((attributed.string as NSString).substring(with: r)) }
        }
        return out
    }

    private func url(_ s: String) -> URL { URL(string: s)! }

    private func descendants(of view: NSView) -> [NSView] {
        view.subviews + view.subviews.flatMap { descendants(of: $0) }
    }

    private func assertNoLink(_ attributed: NSAttributedString, _ what: String,
                              file: StaticString = #filePath, line: UInt = #line) {
        attributed.enumerateAttribute(.link, in: NSRange(location: 0, length: attributed.length)) { v, r, _ in
            XCTAssertNil(v, "\(what): link on \((attributed.string as NSString).substring(with: r).debugDescription)",
                         file: file, line: line)
        }
    }

    // MARK: L3-1 plain click opens the link

    func testClickOnABareHttpsURLOpensExactlyThatURL() {
        let r = rig("Docs live at https://example.com/x for now.")
        XCTAssertEqual(linkTexts(r.card.renderedText), ["https://example.com/x"])
        click(r)
        XCTAssertEqual(r.opened, [url("https://example.com/x")])
        XCTAssertTrue(r.sheets.isEmpty)
    }

    func testClickOnABareEmailOpensMailto() {
        let r = rig("Write to ops@example.com about it.")
        XCTAssertEqual(linkTexts(r.card.renderedText), ["ops@example.com"])
        click(r)
        XCTAssertEqual(r.opened, [url("mailto:ops@example.com")])
    }

    func testClickOnAMarkdownLinkWhoseTextMatchesItsTargetOpensWithNoSheet() {
        let r = rig("Merged in [the PR](https://github.com/o/r/pull/1).")
        XCTAssertEqual(linkTexts(r.card.renderedText), ["the PR"])
        click(r)
        XCTAssertEqual(r.opened, [url("https://github.com/o/r/pull/1")])
        XCTAssertTrue(r.sheets.isEmpty, "an honest link must not ask")
    }

    func testEachLinkInAParagraphOpensItsOwnTarget() {
        let r = rig("One https://a.example/1 two [second](https://b.example/2) three ops@example.com")
        click(r, 0); click(r, 1); click(r, 2)
        XCTAssertEqual(r.opened, [url("https://a.example/1"), url("https://b.example/2"), url("mailto:ops@example.com")])
    }

    func testAppKitsLinkClickDelegateIsHandledHereAndOpensThroughTheHandler() throws {
        let r = rig("See https://example.com/x now")
        let link = try XCTUnwrap(linkValue(r, 0))
        makeCurrent(mouseUp(on: r.card.linkTextView, at: link.at, in: r.window))
        let handled = r.card.textView(r.card.linkTextView, clickedOnLink: link.value, at: link.at)
        XCTAssertTrue(handled, "the click must be reported handled so AppKit never opens the link itself")
        XCTAssertEqual(r.opened, [url("https://example.com/x")])
    }

    // The operator's own message.

    func testUserBubbleLinksBareURLsAndAddressesAndKeepsItsText() {
        let text = "see https://example.com/x or ops@example.com thanks"
        let bubble = UserBubbleView(text: text, linksEnabled: true)
        XCTAssertEqual(bubble.shownText, text)
        XCTAssertEqual(bubble.shownAttributedText.string, text)
        XCTAssertEqual(linkTexts(bubble.shownAttributedText), ["https://example.com/x", "ops@example.com"])
        XCTAssertNotNil(bubble.linkHandler)
    }

    func testUserBubbleWithoutLinksIsPlain() {
        let bubble = UserBubbleView(text: "nothing to click here, README.md or file:///etc/passwd", linksEnabled: true)
        assertNoLink(bubble.shownAttributedText, "plain bubble")
        XCTAssertNil(bubble.linkHandler)
    }

    func testClickOnALinkInAUserBubbleOpensItThroughTheFieldEditor() throws {
        let window = offscreen()
        let bubble = UserBubbleView(text: "see https://example.com/x or ops@example.com", linksEnabled: true)
        bubble.frame = NSRect(x: 0, y: 0, width: 400, height: 60)
        window.contentView!.addSubview(bubble)
        bubble.layoutSubtreeIfNeeded()

        let handler = try XCTUnwrap(bubble.linkHandler)
        var opened: [URL] = []
        handler.opener = { opened.append($0) }
        handler.presenter = { _, _, _ in XCTFail("no sheet for an honest link") }
        handler.voiceOverEnabled = { false }
        handler.allowsSynthetic = { false }

        let field = try XCTUnwrap(descendants(of: bubble).compactMap { $0 as? CopyMenuTextField }.first)
        field.selectText(nil)
        let editor = try XCTUnwrap(field.currentEditor() as? CopyMenuFieldEditor, "the label did not take its field editor")
        let storage = try XCTUnwrap(editor.textStorage)
        let text = storage.string as NSString

        let urlAt = text.range(of: "https://example.com/x").location
        let mailAt = text.range(of: "ops@example.com").location
        let urlLink = try XCTUnwrap(storage.attribute(.link, at: urlAt, effectiveRange: nil), "field editor lost the link runs")
        makeCurrent(mouseUp(on: editor, at: urlAt, in: window))
        editor.clicked(onLink: urlLink, at: urlAt)
        XCTAssertEqual(opened, [url("https://example.com/x")])

        let mailLink = try XCTUnwrap(storage.attribute(.link, at: mailAt, effectiveRange: nil))
        makeCurrent(mouseUp(on: editor, at: mailAt, in: window))
        editor.clicked(onLink: mailLink, at: mailAt)
        XCTAssertEqual(opened, [url("https://example.com/x"), url("mailto:ops@example.com")])
    }

    func testTextBlockViewWithAURLRendersItAsAClickableLink() throws {
        let window = offscreen()
        let block = TextBlockView(text: "Plain sentence with https://example.com/x in it.")
        block.frame = NSRect(x: 0, y: 0, width: 400, height: 80)
        window.contentView!.addSubview(block)
        block.presetLayoutWidth(400)
        block.layoutSubtreeIfNeeded()
        let card = try XCTUnwrap(descendants(of: block).compactMap { $0 as? MarkdownCardView }.first,
                                 "a block with a link needs the card, the one view whose text carries links")
        XCTAssertEqual(linkTexts(card.renderedText), ["https://example.com/x"])
        XCTAssertEqual(card.renderedText.string, "Plain sentence with https://example.com/x in it.")
    }

    func testTextBlockViewWithoutALinkStaysAPlainLabel() {
        let window = offscreen()
        let block = TextBlockView(text: "Plain sentence, no markup and no link.")
        block.frame = NSRect(x: 0, y: 0, width: 400, height: 80)
        window.contentView!.addSubview(block)
        block.layoutSubtreeIfNeeded()
        XCTAssertTrue(descendants(of: block).compactMap { $0 as? MarkdownCardView }.isEmpty)
    }

    // MARK: L3-2 unsafe schemes are text

    private let unsafeTargets = ["file:///etc/passwd", "javascript:alert(1)", "ssh://host", "vscode://x", "data:text/plain,hi"]

    func testUnsafeSchemesWrittenBareCarryNoLink() {
        for target in unsafeTargets {
            let md = "Look at \(target) now"
            let r = rig(md)
            assertNoLink(r.card.renderedText, target)
            XCTAssertEqual(r.card.renderedText.string, md, "text must be unchanged for \(target)")
            XCTAssertTrue(r.card.linkRanges.isEmpty, target)
        }
    }

    func testUnsafeSchemesAsMarkdownTargetsCarryNoLinkAndStayLiteral() {
        for target in unsafeTargets {
            let md = "Click [x](\(target)) now"
            let r = rig(md)
            assertNoLink(r.card.renderedText, target)
            XCTAssertEqual(r.card.renderedText.string, md, "a refused link stays literal text for \(target)")
        }
    }

    func testRelativeMarkdownTargetsCarryNoLink() {
        for target in ["docs/readme.md", "#section", "/etc/passwd", "//example.com/x"] {
            let r = rig("See [x](\(target)) now")
            assertNoLink(r.card.renderedText, target)
        }
    }

    func testActivatingAnUnsafeSchemeOpensNothingEvenWithAPersonsClick() {
        let r = rig("anything")
        for target in unsafeTargets + ["mailto:not-an-address", "https:///x"] {
            r.card.activateLink(url(target), at: 0, event: human(r))
            r.card.activateLink(target, at: 0, event: human(r))
        }
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertTrue(r.sheets.isEmpty)
    }

    // MARK: L3-3 deceptive link text

    func testMismatchedMarkdownLinkAsksAndOpensNothingYet() {
        let r = rig("Details at [https://github.com/x](https://evil.example/x) today")
        XCTAssertEqual(linkTexts(r.card.renderedText), ["https://github.com/x"])
        click(r)
        XCTAssertTrue(r.opened.isEmpty, "nothing opens before the operator says Open")
        XCTAssertEqual(r.sheets.count, 1)
        XCTAssertEqual(r.sheets.first?.prompt.message,
                       "The link text says https://github.com/x\nbut opens\nhttps://evil.example/x")
        XCTAssertTrue(r.sheets.first?.window === r.window)
    }

    func testCancellingTheSheetOpensNothing() {
        let r = rig("[https://github.com/x](https://evil.example/x)")
        click(r)
        r.sheets.first?.decide(false, human(r), nil)
        XCTAssertTrue(r.opened.isEmpty)
    }

    func testOpeningFromTheSheetByAPersonOpensTheTarget() {
        let r = rig("[https://github.com/x](https://evil.example/x)")
        click(r)
        r.sheets.first?.decide(true, human(r), nil)
        XCTAssertEqual(r.opened, [url("https://evil.example/x")])
    }

    func testOpeningFromTheSheetWithItsOwnButtonAsTheControlOpensTheTarget() {
        let r = rig("[https://github.com/x](https://evil.example/x)")
        let button = GestureFixtures.control(in: r.window)
        click(r)
        r.sheets.first?.decide(true, human(r), button)
        XCTAssertEqual(r.opened, [url("https://evil.example/x")])
    }

    func testMismatchedEmailLinkAsksAndOpensTheMailtoOnlyOnOpen() {
        let r = rig("Mail [ops@example.com](mailto:other@example.com) please")
        click(r)
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertEqual(r.sheets.first?.prompt.message,
                       "The link text says ops@example.com\nbut opens\nmailto:other@example.com")
        r.sheets.first?.decide(true, human(r), nil)
        XCTAssertEqual(r.opened, [url("mailto:other@example.com")])
    }

    func testEmailLinkWhoseTextMatchesItsMailtoOpensWithNoSheet() {
        let r = rig("Mail [ops@example.com](mailto:ops@example.com) please")
        click(r)
        XCTAssertEqual(r.opened, [url("mailto:ops@example.com")])
        XCTAssertTrue(r.sheets.isEmpty)
    }

    func testCommandClickOnAnHonestLinkBehavesLikeAPlainClick() {
        let r = rig("Merged in [the PR](https://github.com/o/r/pull/1).")
        click(r, flags: [.command])
        XCTAssertEqual(r.opened, [url("https://github.com/o/r/pull/1")])
        XCTAssertTrue(r.sheets.isEmpty)
    }

    func testCommandClickOnAMismatchedLinkStillAsksFirst() {
        let r = rig("[https://github.com/x](https://evil.example/x)")
        click(r, flags: [.command])
        XCTAssertTrue(r.opened.isEmpty, "Command must not skip the question")
        XCTAssertEqual(r.sheets.count, 1)
    }

    func testTheSheetOffersCancelFirstAsTheDefaultAndOpenSecond() {
        let prompt = LinkMismatchSheet.Prompt(visibleText: "https://github.com/x", target: "https://evil.example/x")
        let alert = LinkMismatchSheet.makeAlert(for: prompt)
        XCTAssertEqual(alert.buttons.map(\.title), ["Cancel", "Open"])
        XCTAssertEqual(alert.buttons[0].keyEquivalent, "\r", "Return must cancel")
        XCTAssertEqual(alert.buttons[1].keyEquivalent, "", "Return must never open")
        XCTAssertEqual(alert.messageText, "The link text says https://github.com/x\nbut opens\nhttps://evil.example/x")
        XCTAssertEqual(prompt.message, alert.messageText)
    }

    // MARK: L3-4 hover shows the real target

    private func hover(_ r: Rig, _ index: Int = 0, file: StaticString = #filePath, line: UInt = #line) {
        guard let point = r.card.pointInLink(index) else {
            return XCTFail("no point in link \(index)", file: file, line: line)
        }
        r.card.updateLinkHover(at: point)
    }

    private func hoverLabel(_ r: Rig) -> NSTextField? {
        r.card.subviews.compactMap { $0 as? NSTextField }.first { !$0.stringValue.isEmpty }
    }

    func testHoveringABareLinkShowsItsTarget() {
        let r = rig("Docs live at https://example.com/x for now.")
        hover(r)
        XCTAssertEqual(r.card.hoveredLinkText, "https://example.com/x")
        XCTAssertTrue(r.opened.isEmpty, "hovering opens nothing")
    }

    func testHoveringAMarkdownLinkShowsTheTargetNotTheText() {
        let r = rig("Merged in [the PR](https://github.com/o/r/pull/1).")
        hover(r)
        XCTAssertEqual(r.card.hoveredLinkText, "https://github.com/o/r/pull/1")
        XCTAssertEqual(hoverLabel(r)?.stringValue, "https://github.com/o/r/pull/1")
    }

    func testHoveringAnEmailShowsTheMailtoTarget() {
        let r = rig("Write to ops@example.com about it.")
        hover(r)
        XCTAssertEqual(r.card.hoveredLinkText, "mailto:ops@example.com")
    }

    func testHoverLabelEmphasisesTheHostInBold() throws {
        let target = TranscriptLinkPolicy.displayTarget(url("https://github.com/o/r/pull/1"))
        let hostRange = try XCTUnwrap(target.hostRange)
        let shown = MarkdownCardView.hoverText(target.text, hostRange: target.hostRange)
        XCTAssertEqual(shown.string, "https://github.com/o/r/pull/1")
        func isBold(_ at: Int) -> Bool {
            (shown.attribute(.font, at: at, effectiveRange: nil) as? NSFont)?.fontDescriptor.symbolicTraits.contains(.bold) ?? false
        }
        XCTAssertTrue(isBold(hostRange.location))
        XCTAssertTrue(isBold(NSMaxRange(hostRange) - 1))
        XCTAssertFalse(isBold(0), "the scheme is not emphasised")
        XCTAssertFalse(isBold(shown.length - 1), "the path is not emphasised")
    }

    func testTheLabelOnScreenEmphasisesTheHostToo() throws {
        let r = rig("Merged in [the PR](https://github.com/o/r/pull/1).")
        hover(r)
        let label = try XCTUnwrap(hoverLabel(r), "hovering a link shows a label")
        let hostRange = (label.stringValue as NSString).range(of: "github.com")
        let font = label.attributedStringValue.attribute(.font, at: hostRange.location, effectiveRange: nil) as? NSFont
        XCTAssertEqual(font?.fontDescriptor.symbolicTraits.contains(.bold), true)
    }

    func testAMixedScriptHostIsShownAsPunycodeOnHover() {
        let r = rig("[log in](https://xn--pple-43d.com/login)")
        hover(r)
        XCTAssertEqual(r.card.hoveredLinkText, "https://xn--pple-43d.com/login")
    }

    func testALiteralLookalikeHostIsShownAsPunycodeOnHover() throws {
        let literal = "https://\u{0430}pple.com/login"
        try XCTSkipUnless(URL(string: literal) != nil, "URL(string:) rejects a non-ASCII host on this OS")
        let r = rig("[log in](\(literal))")
        hover(r)
        let shown = try XCTUnwrap(r.card.hoveredLinkText, "a link with a look-alike host is still a link")
        XCTAssertTrue(shown.unicodeScalars.allSatisfy(\.isASCII), "the look-alike must not be shown as typed: \(shown)")
        XCTAssertTrue(shown.contains("xn--pple-43d.com"), shown)
    }

    func testMovingOffTheLinkClearsTheTarget() {
        let r = rig("Docs live at https://example.com/x for now.")
        hover(r)
        XCTAssertNotNil(r.card.hoveredLinkText)
        r.card.updateLinkHover(at: nil)
        XCTAssertNil(r.card.hoveredLinkText)
        XCTAssertNil(hoverLabel(r)?.superview, "the label goes with the hover")
    }

    func testMovingToAPointOutsideTheTextClearsTheTarget() {
        let r = rig("Docs live at https://example.com/x for now.")
        hover(r)
        r.card.updateLinkHover(at: NSPoint(x: -200, y: -200))
        XCTAssertNil(r.card.hoveredLinkText)
    }

    func testHoveringFromOneLinkToAnotherUpdatesTheTarget() {
        let r = rig("One https://a.example/1 and two https://b.example/2.", width: 800)
        hover(r, 0)
        XCTAssertEqual(r.card.hoveredLinkText, "https://a.example/1")
        hover(r, 1)
        XCTAssertEqual(r.card.hoveredLinkText, "https://b.example/2")
    }

    // MARK: L3-5 tool output has no links

    private func attributedStrings(in view: NSView) -> [NSAttributedString] {
        var out: [NSAttributedString] = []
        func walk(_ v: NSView) {
            if let f = v as? NSTextField { out.append(f.attributedStringValue) }
            if let t = v as? NSTextView { out.append(t.attributedString()) }
            if let b = v as? NSButton { out.append(b.attributedTitle) }
            v.subviews.forEach(walk)
        }
        walk(view)
        return out
    }

    private let toolText = "curl https://example.com/x -d ops@example.com && open https://other.example/y"

    func testToolCallViewShowsURLsAndAddressesAsPlainText() {
        let window = offscreen()
        let view = ToolCallView(data: ToolCallData(toolName: "Bash", inputSummary: toolText, inputFull: "{}"))
        view.pasteboard = privatePasteboard()
        view.frame = NSRect(x: 0, y: 0, width: 480, height: 60)
        window.contentView!.addSubview(view)
        view.layoutSubtreeIfNeeded()
        let strings = attributedStrings(in: view)
        XCTAssertTrue(strings.contains { $0.string.contains("https://example.com/x") }, "the command is shown")
        for s in strings { assertNoLink(s, "tool call: \(s.string.prefix(40))") }
        for field in descendants(of: view).compactMap({ $0 as? CopyMenuTextField }) {
            XCTAssertNil(field.linkHandler, "a tool call label has no link handler")
        }
    }

    func testToolResultViewShowsURLsAndAddressesAsPlainText() {
        for isError in [false, true] {
            let window = offscreen()
            let view = ToolResultView(data: ToolResultData(content: "line one\n\(toolText)\nline three", isError: isError),
                                      contentAvailable: true, explicitState: true)
            view.pasteboard = privatePasteboard()
            view.frame = NSRect(x: 0, y: 0, width: 480, height: 120)
            window.contentView!.addSubview(view)
            view.layoutSubtreeIfNeeded()
            let strings = attributedStrings(in: view)
            XCTAssertTrue(strings.contains { $0.string.contains("https://example.com/x") }, "the output is shown")
            for s in strings { assertNoLink(s, "tool result (error: \(isError)): \(s.string.prefix(40))") }
            for field in descendants(of: view).compactMap({ $0 as? CopyMenuTextField }) {
                XCTAssertNil(field.linkHandler, "a tool result label has no link handler")
            }
        }
    }

    // A click that AppKit delivers on a link run to a label with no handler must do nothing. The URL is
    // on `.invalid` so that a regression which hands it to the system opener cannot reach a real site.
    func testALabelWithoutALinkHandlerOpensNothingOnALinkClick() throws {
        let window = offscreen()
        let field = CopyMenuTextField(labelWithString: "")
        field.isSelectable = true
        field.attributedStringValue = NSAttributedString(string: "see this", attributes: [
            .link: url("https://example.invalid/x"),
        ])
        field.frame = NSRect(x: 0, y: 0, width: 300, height: 24)
        window.contentView!.addSubview(field)
        XCTAssertNil(field.linkHandler)
        field.selectText(nil)
        let editor = try XCTUnwrap(field.currentEditor() as? CopyMenuFieldEditor)
        makeCurrent(GestureFixtures.mouse(.leftMouseUp, in: window))
        editor.clicked(onLink: url("https://example.invalid/x"), at: 0)
        XCTAssertNil(field.linkHandler)
    }

    // MARK: L3-6 only a person opens a link

    private func assertRefused(_ r: Rig, _ event: NSEvent?, _ why: String,
                               file: StaticString = #filePath, line: UInt = #line) {
        activate(r, with: event, file: file, line: line)
        XCTAssertTrue(r.opened.isEmpty, "\(why) must not open a link", file: file, line: line)
        XCTAssertTrue(r.sheets.isEmpty, "\(why) must not raise the sheet", file: file, line: line)
    }

    func testAnAppControlEventDoesNotOpenALink() throws {
        let r = rig("Docs https://example.com/x here")
        assertRefused(r, try synthetic(r), "a synthetic click")
    }

    func testAStaleEventDoesNotOpenALink() {
        let r = rig("Docs https://example.com/x here")
        assertRefused(r, stale(r), "a stale click")
    }

    func testAnEventlessAccessibilityPressDoesNotOpenALinkWithVoiceOverOff() {
        let r = rig("Docs https://example.com/x here")
        assertRefused(r, nil, "an accessibility press with VoiceOver off")
    }

    func testAnEventFromAnotherWindowDoesNotOpenALink() {
        let r = rig("Docs https://example.com/x here")
        let other = offscreen()
        assertRefused(r, GestureFixtures.mouse(.leftMouseUp, in: other), "a click in another window")
    }

    func testAMouseMoveIsNotAClick() {
        let r = rig("Docs https://example.com/x here")
        assertRefused(r, GestureFixtures.mouse(.mouseMoved, in: r.window), "a mouse move")
    }

    func testAFreshClickInTheViewsWindowOpensTheLink() {
        let r = rig("Docs https://example.com/x here")
        activate(r, with: GestureFixtures.mouse(.leftMouseUp, in: r.window))
        XCTAssertEqual(r.opened, [url("https://example.com/x")])
    }

    func testTheQAInstanceLetsASyntheticClickThrough() throws {
        let r = rig("Docs https://example.com/x here")
        r.card.linkHandler.allowsSynthetic = { true }
        activate(r, with: try synthetic(r))
        XCTAssertEqual(r.opened, [url("https://example.com/x")])
    }

    func testAnEventlessPressOpensWhenVoiceOverIsOn() {
        let r = rig("Docs https://example.com/x here")
        r.card.linkHandler.voiceOverEnabled = { true }
        activate(r, with: nil)
        XCTAssertEqual(r.opened, [url("https://example.com/x")])
    }

    func testTheClockSeamDecidesStaleness() {
        let r = rig("Docs https://example.com/x here")
        let event = human(r)
        r.card.linkHandler.now = { event.timestamp + HumanGesture.maxEventAge + 5 }
        activate(r, with: event)
        XCTAssertTrue(r.opened.isEmpty, "an event older than the allowed age on the handler's clock is stale")
    }

    func testAMismatchedLinkClickedByASyntheticEventNeverRaisesTheSheet() throws {
        let r = rig("[https://github.com/x](https://evil.example/x)")
        assertRefused(r, try synthetic(r), "a synthetic click on a mismatched link")
    }

    func testTheSheetsOpenDecisionIsHeldToTheSameGate() throws {
        let control = { (r: Rig) in GestureFixtures.control(in: r.window) }
        let cases: [(String, (Rig) throws -> NSEvent?)] = [
            ("a synthetic Open", { try self.synthetic($0) }),
            ("a stale Open", { self.stale($0) }),
            ("an event-less Open with VoiceOver off", { _ in nil }),
        ]
        for (why, makeEvent) in cases {
            let r = rig("[https://github.com/x](https://evil.example/x)")
            click(r)
            XCTAssertEqual(r.sheets.count, 1, why)
            r.sheets.first?.decide(true, try makeEvent(r), control(r))
            XCTAssertTrue(r.opened.isEmpty, "\(why) must not open the target")
        }
    }

    func testTheQAInstanceLetsASyntheticOpenDecisionThrough() throws {
        let r = rig("[https://github.com/x](https://evil.example/x)")
        r.card.linkHandler.allowsSynthetic = { true }
        activate(r, with: try synthetic(r))
        XCTAssertEqual(r.sheets.count, 1)
        r.sheets.first?.decide(true, try synthetic(r), nil)
        XCTAssertEqual(r.opened, [url("https://evil.example/x")])
    }

    // MARK: L3-7 keyboard

    private let threeLinks = "First [one](https://a.example/1), then [two](https://b.example/2), then https://c.example/3 end."

    func testFocusLinkStepsThroughLinksInReadingOrderAndStopsAtTheEnds() {
        let r = rig(threeLinks)
        let ranges = r.card.linkRanges
        XCTAssertEqual(ranges.count, 3)
        XCTAssertNil(r.card.focusedLink)
        for (i, range) in ranges.enumerated() {
            XCTAssertTrue(r.card.focusLink(backwards: false), "step \(i)")
            XCTAssertEqual(r.card.focusedLink, range)
        }
        XCTAssertFalse(r.card.focusLink(backwards: false), "past the last link the Tab goes on to the next view")
        XCTAssertEqual(r.card.focusedLink, ranges.last, "and the last link keeps the focus")
    }

    func testFocusLinkBackwardsStepsFromTheEndAndStopsAtTheStart() {
        let r = rig(threeLinks)
        let ranges = r.card.linkRanges
        for (i, range) in ranges.reversed().enumerated() {
            XCTAssertTrue(r.card.focusLink(backwards: true), "step \(i)")
            XCTAssertEqual(r.card.focusedLink, range)
        }
        XCTAssertFalse(r.card.focusLink(backwards: true))
        XCTAssertEqual(r.card.focusedLink, ranges.first)
    }

    func testLinkRunsAreInReadingOrderWithTheVisibleText() {
        let r = rig(threeLinks)
        XCTAssertEqual(linkTexts(r.card.renderedText), ["one", "two", "https://c.example/3"])
        XCTAssertEqual(r.card.linkRanges.map(\.location), r.card.linkRanges.map(\.location).sorted())
    }

    func testFocusLinkWithNoLinksReturnsFalse() {
        let r = rig("Nothing to click in here.")
        XCTAssertFalse(r.card.focusLink(backwards: false))
        XCTAssertFalse(r.card.focusLink(backwards: true))
    }

    func testTabKeyMovesTheFocusToTheNextLinkAndShiftTabBack() {
        let r = rig(threeLinks)
        let tv = r.card.linkTextView
        let ranges = r.card.linkRanges
        _ = r.card.textView(tv, doCommandBy: #selector(NSResponder.insertTab(_:)))
        XCTAssertEqual(r.card.focusedLink, ranges[0])
        _ = r.card.textView(tv, doCommandBy: #selector(NSResponder.insertTab(_:)))
        XCTAssertEqual(r.card.focusedLink, ranges[1])
        _ = r.card.textView(tv, doCommandBy: #selector(NSResponder.insertBacktab(_:)))
        XCTAssertEqual(r.card.focusedLink, ranges[0])
    }

    func testReturnOnTheFocusedLinkOpensItThroughTheGate() {
        let r = rig(threeLinks)
        r.card.focusLink(backwards: false); r.card.focusLink(backwards: false)
        r.card.activateFocusedLink(event: returnKey(r))
        XCTAssertEqual(r.opened, [url("https://b.example/2")])
    }

    func testReturnFromASyntheticOrStaleKeyOpensNothing() throws {
        let r = rig(threeLinks)
        r.card.focusLink(backwards: false)
        r.card.activateFocusedLink(event: try GestureFixtures.marked(returnKey(r)))
        r.card.activateFocusedLink(event: keyEvent(r, characters: "\r", keyCode: 36,
                                                   timestamp: ProcessInfo.processInfo.systemUptime - HumanGesture.maxEventAge - 5))
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertTrue(r.sheets.isEmpty)
    }

    func testReturnOnAMismatchedLinkRaisesTheSameSheetAndOpensNothingUntilOpen() {
        let r = rig("[https://github.com/x](https://evil.example/x)")
        r.card.focusLink(backwards: false)
        r.card.activateFocusedLink(event: returnKey(r))
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertEqual(r.sheets.first?.prompt.message,
                       "The link text says https://github.com/x\nbut opens\nhttps://evil.example/x")
        r.sheets.first?.decide(true, returnKey(r), nil)
        XCTAssertEqual(r.opened, [url("https://evil.example/x")])
    }
}

// The sheet's Open button is AppKit's, so it cannot tell an Accessibility press from a click: a press is the
// press of a button only when the event is on it (a mouse event) or the button has the keyboard (a key event).
final class LinkMismatchPressEventTests: XCTestCase {
    private func rig() -> (window: NSWindow, button: NSButton) {
        let window = GestureFixtures.offscreenWindow()
        addTeardownBlock { window.contentView = nil; window.close() }
        let button = NSButton(frame: NSRect(x: 20, y: 20, width: 100, height: 30))
        window.contentView!.addSubview(button)
        return (window, button)
    }

    func testAClickOnTheButtonIsItsPressEvent() {
        let r = rig()
        let click = GestureFixtures.mouse(.leftMouseUp, in: r.window, at: NSPoint(x: 30, y: 30))
        XCTAssertTrue(LinkMismatchSheet.pressEvent(click, on: r.button) === click)
    }

    func testAClickElsewhereInTheSheetIsNotThePressEventSoAnAccessibilityPressGetsNone() {
        let r = rig()
        let click = GestureFixtures.mouse(.leftMouseUp, in: r.window, at: NSPoint(x: 300, y: 200))
        XCTAssertNil(LinkMismatchSheet.pressEvent(click, on: r.button))
    }

    func testAKeyEventCountsOnlyWhileTheButtonHasTheKeyboard() {
        let r = rig()
        let key = GestureFixtures.key(in: r.window, characters: " ", keyCode: 49)
        XCTAssertNil(LinkMismatchSheet.pressEvent(key, on: r.button))
        r.window.makeFirstResponder(r.button)
        XCTAssertTrue(LinkMismatchSheet.pressEvent(key, on: r.button) === key)
    }

    func testNoEventOrNoButtonIsNoPressEvent() {
        let r = rig()
        XCTAssertNil(LinkMismatchSheet.pressEvent(nil, on: r.button))
        XCTAssertNil(LinkMismatchSheet.pressEvent(GestureFixtures.mouse(.leftMouseUp, in: r.window), on: nil))
    }
}
