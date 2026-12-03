import XCTest
import AppKit
import ObjectiveC
import NostromoKit

// Contract (links in the conversation, fixup of PR #624). Companion to TranscriptLinkClickTests.swift;
// it pins what the review found.
//
//  F-5   The hover label never truncates the host. The scheme and the whole host are always shown (a
//        non-ASCII host is followed by its `xn--` form); only what comes after the host (port, path, query,
//        fragment) is cut, to `TranscriptLinkPolicy.maxHoverTail` characters plus an ellipsis. The label wraps
//        inside the card (no truncating line break mode, never wider than the card), the host is bold, and
//        no bidi or format character survives into a displayed string.
//  F-6   The mismatch sheet's message is bidi-safe and keeps the target on its own, last line. The sheet's
//        info text names the host in full. The sheet also asks for: a target with a user name in front of
//        its host (even when the text equals the target), link text with ANY word naming another host, and
//        a target that is localhost or an IP literal (even a bare link). Cancel stays the default; nothing
//        opens until a person presses Open.
//  F-7   Only an `origin == nil` turn is the operator's own words. How CLI-injected turns are told apart:
//        the daemon (src/ipc/stream_json.rs: `other_injected_origin`, `has_injected_signal`) gives every
//        user message the CLI wrote an `origin`, so any turn with an origin (terminal delivery or follow
//        notice, injected context, peer message, ...) shows no live link in its bubble, and an injected
//        context or peer message draws no bubble at all. The operator-typed bubble has links; the
//        default for a bubble is links off.
//  F-9   The context menu's Open Link is not AppKit's own (which the person-only gate would refuse
//        silently): there is exactly one, it opens through the same gate (a menu pick is a person's: a
//        right-mouse-up or a key event with no window counts; synthetic, stale and event-less presses
//        still do not), and a mismatched link still asks first.
//  F-10  A link can never be previewed or data-detected: the card's text view overrides `quickLook(with:)`,
//        has automatic link and data detection off, and a date, phone number or address in prose is not a
//        link. The operator's bubble editor ignores a force click on its links too.
//  F-1   Hostile Markdown (tens of thousands of brackets, parentheses) renders in well under two seconds
//        and produces a bounded number of links.
//
// Hermetic: the opener and the sheet presenter are injected, pasteboards are private, windows are
// offscreen and closed in teardown.

// MARK: - Shared rig

class TranscriptLinkFixupTestCase: MouseQueueTestCase {

    typealias Decide = (_ open: Bool, _ event: NSEvent?, _ control: NSView?) -> Void

    final class LinkRig {
        let window: NSWindow
        let card: MarkdownCardView
        var opened: [URL] = []
        var sheets: [(prompt: LinkMismatchSheet.Prompt, window: NSWindow, decide: Decide)] = []
        init(window: NSWindow, card: MarkdownCardView) { self.window = window; self.card = card }
    }

    func privatePasteboard() -> NSPasteboard {
        let pb = NSPasteboard(name: NSPasteboard.Name("TranscriptLinkFixupTests-\(UUID().uuidString)"))
        addTeardownBlock { pb.releaseGlobally() }
        return pb
    }

    func offscreen(_ size: NSSize = NSSize(width: 520, height: 400)) -> NSWindow {
        let window = GestureFixtures.offscreenWindow(size: size)
        addTeardownBlock { window.contentView = nil; window.close() }
        return window
    }

    func rig(_ markdown: String, width: CGFloat = 480) -> LinkRig {
        let window = offscreen()
        let card = MarkdownCardView(markdown: markdown, pasteboard: privatePasteboard())
        card.presetWidth = width
        card.frame = NSRect(x: 0, y: 0, width: width,
                            height: MarkdownCardView.measuredHeight(markdown: markdown, width: width))
        window.contentView!.addSubview(card)
        card.layoutSubtreeIfNeeded()
        let rig = LinkRig(window: window, card: card)
        let handler = card.linkHandler
        handler.opener = { [unowned rig] in rig.opened.append($0) }
        handler.presenter = { [unowned rig] prompt, window, decide in rig.sheets.append((prompt, window, decide)) }
        handler.voiceOverEnabled = { false }
        handler.allowsSynthetic = { false }
        return rig
    }

    func url(_ s: String) -> URL { URL(string: s)! }

    func descendants(of view: NSView) -> [NSView] {
        view.subviews + view.subviews.flatMap { descendants(of: $0) }
    }

    // Events

    func fresh(_ type: NSEvent.EventType, in window: NSWindow, at point: NSPoint = NSPoint(x: 30, y: 30)) -> NSEvent {
        GestureFixtures.mouse(type, in: window, at: point)
    }

    func human(_ r: LinkRig) -> NSEvent { fresh(.leftMouseUp, in: r.window) }

    func stale(_ type: NSEvent.EventType, in window: NSWindow) -> NSEvent {
        GestureFixtures.mouse(type, in: window,
                              timestamp: ProcessInfo.processInfo.systemUptime - HumanGesture.maxEventAge - 5)
    }

    /// Make `event` what `NSApp.currentEvent` reports, the way AppKit does before it calls an action.
    func makeCurrent(_ event: NSEvent, file: StaticString = #filePath, line: UInt = #line) {
        _ = NSApplication.shared
        NSApp.postEvent(event, atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)
        XCTAssertEqual(NSApp.currentEvent?.type, event.type, "could not make the event current", file: file, line: line)
    }

    // Links

    func linkValue(_ r: LinkRig, _ index: Int = 0, file: StaticString = #filePath, line: UInt = #line) -> (value: Any, at: Int)? {
        guard r.card.linkRanges.indices.contains(index) else {
            XCTFail("link \(index) not found; links: \(r.card.linkRanges) in \(r.card.renderedText.string.debugDescription)",
                    file: file, line: line)
            return nil
        }
        let at = r.card.linkRanges[index].location
        guard let value = r.card.renderedText.attribute(.link, at: at, effectiveRange: nil) else {
            XCTFail("no link value at \(at)", file: file, line: line)
            return nil
        }
        return (value, at)
    }

    func activate(_ r: LinkRig, _ index: Int = 0, event: NSEvent?, fromContextMenu: Bool = false,
                  file: StaticString = #filePath, line: UInt = #line) {
        guard let link = linkValue(r, index, file: file, line: line) else { return }
        r.card.activateLink(link.value, at: link.at, event: event, fromContextMenu: fromContextMenu)
    }

    func click(_ r: LinkRig, _ index: Int = 0, file: StaticString = #filePath, line: UInt = #line) {
        activate(r, index, event: human(r), file: file, line: line)
    }

    func linkRunCount(_ text: NSAttributedString) -> Int {
        var n = 0
        text.enumerateAttribute(.link, in: NSRange(location: 0, length: text.length)) { v, _, _ in if v != nil { n += 1 } }
        return n
    }

    func linkTexts(_ text: NSAttributedString) -> [String] {
        var out: [String] = []
        text.enumerateAttribute(.link, in: NSRange(location: 0, length: text.length)) { v, r, _ in
            if v != nil { out.append((text.string as NSString).substring(with: r)) }
        }
        return out
    }

    // Hover

    func hover(_ r: LinkRig, _ index: Int = 0, file: StaticString = #filePath, line: UInt = #line) {
        guard let point = r.card.pointInLink(index) else { return XCTFail("no point in link \(index)", file: file, line: line) }
        r.card.updateLinkHover(at: point)
    }

    func isBold(_ text: NSAttributedString, at index: Int) -> Bool {
        (text.attribute(.font, at: index, effectiveRange: nil) as? NSFont)?.fontDescriptor.symbolicTraits.contains(.bold) ?? false
    }
}

// MARK: - Hover label (F-5)

final class TranscriptLinkHoverTests: TranscriptLinkFixupTestCase {

    private let longHost = "github.com.login.verify.account.security-check.evil.example"
    private var longLink: String {
        "https://\(longHost)/a/very/long/path/that/goes/on/and/on/and/on/and/on/and/on/and/on/and/on/forever?token=abcdef"
    }

    private func hoveredLabel(_ markdown: String, width: CGFloat) throws -> (rig: LinkRig, label: NSTextField) {
        let r = rig(markdown, width: width)
        hover(r)
        let label = try XCTUnwrap(r.card.linkHoverLabelView, "hovering a link shows a label")
        return (r, label)
    }

    func testALongAddressKeepsItsSchemeAndWholeHostOnHover() throws {
        let (_, label) = try hoveredLabel("[click here](\(longLink))", width: 220)
        XCTAssertTrue(label.stringValue.hasPrefix("https://"), label.stringValue)
        XCTAssertTrue(label.stringValue.contains("https://\(longHost)"), "the host must be shown whole: \(label.stringValue)")
    }

    func testTheHoverLabelWrapsInsteadOfTruncatingAndStaysInsideTheCard() throws {
        let (r, label) = try hoveredLabel("[click here](\(longLink))", width: 220)
        let truncating: [NSLineBreakMode] = [.byTruncatingHead, .byTruncatingMiddle, .byTruncatingTail]
        XCTAssertFalse(truncating.contains(label.lineBreakMode), "a truncating label can hide the end of the host")
        XCTAssertLessThanOrEqual(label.frame.width, r.card.bounds.width)
    }

    func testALongAddressWrapsOntoSeveralLines() throws {
        let (_, longLabel) = try hoveredLabel("[click here](\(longLink))", width: 220)
        let (_, shortLabel) = try hoveredLabel("[docs](https://example.com/x)", width: 220)
        XCTAssertGreaterThan(longLabel.frame.height, shortLabel.frame.height * 1.5, "the long address wraps")
    }

    func testOnlyThePartAfterTheHostIsCutAndEndsWithAnEllipsis() throws {
        let (_, label) = try hoveredLabel("[click here](\(longLink))", width: 220)
        let text = label.stringValue as NSString
        let host = text.range(of: longHost)
        XCTAssertNotEqual(host.location, NSNotFound)
        let afterHost = text.substring(from: NSMaxRange(host))
        XCTAssertTrue(label.stringValue.hasSuffix("\u{2026}"), "the cut is marked: \(label.stringValue)")
        XCTAssertLessThanOrEqual(afterHost.count, TranscriptLinkPolicy.maxHoverTail + 1)
        XCTAssertFalse(label.stringValue.contains("token=abcdef"), "the end of a long path is cut")
    }

    func testAShortAddressIsShownWholeAndUnchangedOnOneLine() throws {
        let (r, label) = try hoveredLabel("[docs](https://example.com/x)", width: 220)
        XCTAssertEqual(label.stringValue, "https://example.com/x")
        XCTAssertEqual(r.card.hoveredLinkText, "https://example.com/x")
        XCTAssertFalse(label.stringValue.contains("\u{2026}"))
        let oneLine = NSTextField(labelWithString: "Xg")
        oneLine.font = .systemFont(ofSize: 11)
        XCTAssertLessThan(label.frame.height, oneLine.intrinsicContentSize.height * 2 + 6, "one line, plus the label's padding")
    }

    func testTheHostIsBoldOnHoverEvenWhenTheAddressWraps() throws {
        let (_, label) = try hoveredLabel("[click here](\(longLink))", width: 220)
        let host = (label.stringValue as NSString).range(of: longHost)
        let shown = label.attributedStringValue
        XCTAssertTrue(isBold(shown, at: host.location))
        XCTAssertTrue(isBold(shown, at: NSMaxRange(host) - 1))
        XCTAssertFalse(isBold(shown, at: 0), "the scheme is not emphasised")
    }

    // MARK: Non-ASCII and mixed-script hosts

    func testANonASCIIHostIsShownWithItsPunycodeFormBesideIt() throws {
        let shown = TranscriptLinkPolicy.displayTarget(try XCTUnwrap(URL(string: "https://xn--bcher-kva.example/x"))).text
        XCTAssertTrue(shown.contains("b\u{00FC}cher.example"), shown)
        XCTAssertTrue(shown.contains("xn--bcher-kva.example"), shown)
    }

    func testANonASCIIHostTypedAsUnicodeShowsBothFormsToo() throws {
        let typed = try XCTUnwrap(URL(string: "https://b\u{00FC}cher.example/x"), "URL(string:) rejects a non-ASCII host on this OS")
        let shown = TranscriptLinkPolicy.displayTarget(typed).text
        XCTAssertTrue(shown.contains("b\u{00FC}cher.example"), shown)
        XCTAssertTrue(shown.contains("xn--bcher-kva.example"), shown)
    }

    func testANonASCIIHostOnTheHoverLabelShowsBothForms() throws {
        let (_, label) = try hoveredLabel("[shop](https://xn--bcher-kva.example/x)", width: 480)
        XCTAssertTrue(label.stringValue.contains("b\u{00FC}cher.example"), label.stringValue)
        XCTAssertTrue(label.stringValue.contains("xn--bcher-kva.example"), label.stringValue)
    }

    func testAMixedScriptHostIsShownAsItsPunycodeForm() throws {
        let shown = TranscriptLinkPolicy.displayTarget(try XCTUnwrap(URL(string: "https://xn--pple-43d.com/"))).text
        XCTAssertTrue(shown.contains("xn--pple-43d.com"), shown)
        XCTAssertTrue(shown.unicodeScalars.allSatisfy(\.isASCII), "a look-alike must not be shown as typed: \(shown)")
    }

    func testAMixedScriptHostTypedAsUnicodeIsShownAsItsPunycodeForm() throws {
        let typed = try XCTUnwrap(URL(string: "https://\u{0430}pple.com/"), "URL(string:) rejects a non-ASCII host on this OS")
        let shown = TranscriptLinkPolicy.displayTarget(typed).text
        XCTAssertTrue(shown.contains("xn--pple-43d.com"), shown)
        XCTAssertFalse(shown.unicodeScalars.contains { $0.value == 0x0430 }, shown)
    }

    // MARK: Bidi

    func testABidiOverrideNeverSurvivesIntoADisplayedString() {
        let shown = TranscriptLinkPolicy.displayText("a\u{202E}b\u{2066}c\u{061C}d\u{200B}e")
        for scalar in shown.unicodeScalars {
            XCTAssertFalse((0x202A...0x202E).contains(scalar.value) || (0x2066...0x2069).contains(scalar.value)
                           || scalar.value == 0x061C || scalar.value == 0x200B, "U+\(String(scalar.value, radix: 16)) survived")
        }
        XCTAssertTrue(shown.contains("\u{FFFD}"))
        XCTAssertTrue(shown.hasPrefix("a") && shown.hasSuffix("e"))
    }

    /// Foundation percent-escapes a bidi override in a URL (`%E2%80%AE`), so the hover shows it escaped and
    /// never as the character itself.
    func testABidiOverrideInAMailtoTargetIsEscapedByFoundationAndShownEscaped() throws {
        let mail = try XCTUnwrap(URL(string: "mailto:ops@example.com?subject=\u{202E}x"), "URL(string:) rejects the control character")
        XCTAssertFalse(mail.absoluteString.unicodeScalars.contains { $0.value == 0x202E }, mail.absoluteString)
        XCTAssertTrue(mail.absoluteString.contains("%E2%80%AE"), mail.absoluteString)
        let shown = TranscriptLinkPolicy.displayTarget(mail).text
        XCTAssertFalse(shown.unicodeScalars.contains { $0.value == 0x202E }, shown)
        XCTAssertTrue(shown.contains("%E2%80%AE"), shown)
    }
}

// MARK: - Sheet (F-6)

final class TranscriptLinkSheetTests: TranscriptLinkFixupTestCase {

    // MARK: Message and alert

    func testAnUnterminatedBidiOverrideInTheTextCannotReorderTheMessage() {
        let prompt = LinkMismatchSheet.Prompt(visibleText: "Sign in \u{202E}github.com", target: "https://evil.example/x")
        let lines = prompt.message.components(separatedBy: "\n")
        XCTAssertEqual(lines.count, 3, prompt.message)
        XCTAssertTrue(lines[0].hasPrefix("The link text says "), lines[0])
        XCTAssertEqual(lines[1], "but opens")
        XCTAssertEqual(lines[2], "https://evil.example/x", "the target has its own line, and is last")
        for scalar in prompt.message.unicodeScalars {
            XCTAssertFalse((0x202A...0x202E).contains(scalar.value) || (0x2066...0x2069).contains(scalar.value)
                           || scalar.value == 0x061C, "U+\(String(scalar.value, radix: 16)) in the message")
        }
    }

    func testTheHostLineSpellsOutTheHostInFull() {
        XCTAssertEqual(LinkMismatchSheet.Prompt(visibleText: "x", target: "https://example.com/a").hostLine, "Host: example.com")
        XCTAssertEqual(LinkMismatchSheet.Prompt(visibleText: "x", target: "https://xn--bcher-kva.example/x").hostLine,
                       "Host: b\u{00FC}cher.example (xn--bcher-kva.example)")
    }

    func testTheAlertKeepsCancelAsTheDefaultAndInformsOfTheHost() {
        let prompt = LinkMismatchSheet.Prompt(visibleText: "https://github.com/x", target: "https://evil.example/x")
        let alert = LinkMismatchSheet.makeAlert(for: prompt)
        XCTAssertEqual(alert.buttons.map(\.title), ["Cancel", "Open"])
        XCTAssertEqual(alert.buttons[0].keyEquivalent, "\r", "Return cancels")
        XCTAssertEqual(alert.buttons[1].keyEquivalent, "", "Return never opens")
        XCTAssertTrue(alert.informativeText.contains("Host: evil.example"), alert.informativeText)
        XCTAssertEqual(alert.messageText, prompt.message)
    }

    func testTheAlertForAUserinfoLinkStillEndsItsMessageWithTheTarget() {
        let prompt = LinkMismatchSheet.Prompt(visibleText: "https://github.com@evil.example/",
                                              target: "https://github.com@evil.example/", reason: .userinfo(realHost: "evil.example"))
        XCTAssertEqual(prompt.message.components(separatedBy: "\n").last, "https://github.com@evil.example/")
        XCTAssertTrue(prompt.message.contains("evil.example"))
    }

    // MARK: Userinfo

    func testALinkWhoseTextIsItsOwnUserinfoAddressStillAsks() {
        let r = rig("[https://github.com@evil.example/](https://github.com@evil.example/)")
        click(r)
        XCTAssertTrue(r.opened.isEmpty, "nothing opens before Open")
        XCTAssertEqual(r.sheets.count, 1)
        XCTAssertEqual(r.sheets.first?.prompt.reason, .userinfo(realHost: "evil.example"))
        XCTAssertEqual(r.sheets.first?.prompt.target, "https://github.com@evil.example/")
    }

    func testAUserinfoLinkWithUnrelatedTextAsksToo() {
        let r = rig("[click](https://github.com@evil.example/)")
        click(r)
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertEqual(r.sheets.first?.prompt.reason, .userinfo(realHost: "evil.example"))
    }

    func testOpeningAUserinfoLinkTakesAPersonsOpenAndCancelOpensNothing() {
        let cancelled = rig("[click](https://github.com@evil.example/)")
        click(cancelled)
        cancelled.sheets.first?.decide(false, human(cancelled), nil)
        XCTAssertTrue(cancelled.opened.isEmpty)

        let opened = rig("[click](https://github.com@evil.example/)")
        click(opened)
        opened.sheets.first?.decide(true, human(opened), nil)
        XCTAssertEqual(opened.opened, [url("https://github.com@evil.example/")])
    }

    // MARK: Any word of the text

    func testTextWithAHostAmongItsWordsAsksWhenTheTargetIsAnotherHost() {
        for markdown in ["[Sign in at github.com](https://evil.example/)", "[github.com login](https://evil.example/)"] {
            let r = rig(markdown)
            click(r)
            XCTAssertTrue(r.opened.isEmpty, "\(markdown): nothing opens before Open")
            XCTAssertEqual(r.sheets.count, 1, markdown)
            XCTAssertEqual(r.sheets.first?.prompt.reason, .textDiffers, markdown)
        }
    }

    func testTextWithAHostAmongItsWordsOpensWithNoSheetWhenTheTargetIsThatHost() {
        let r = rig("[Sign in at github.com](https://github.com/login)")
        click(r)
        XCTAssertEqual(r.opened, [url("https://github.com/login")])
        XCTAssertTrue(r.sheets.isEmpty)
    }

    func testALookAlikeDotInTheTextDoesNotHideAMismatch() {
        let r = rig("[github\u{FF0E}com](https://evil.example/)")
        click(r)
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertEqual(r.sheets.count, 1)
    }

    // MARK: Local and numeric addresses

    func testALoopbackAddressInAnHonestlyLabelledLinkAsksFirst() {
        let r = rig("[docs](http://127.0.0.1:8080/x)")
        click(r)
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertEqual(r.sheets.count, 1)
        XCTAssertEqual(r.sheets.first?.prompt.reason, .localAddress)
        r.sheets.first?.decide(true, human(r), nil)
        XCTAssertEqual(r.opened, [url("http://127.0.0.1:8080/x")])
    }

    func testABareLocalhostAddressAsksFirstToo() {
        let r = rig("Open http://localhost:3000/ now")
        click(r)
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertEqual(r.sheets.first?.prompt.reason, .localAddress)
        r.sheets.first?.decide(true, human(r), nil)
        XCTAssertEqual(r.opened, [url("http://localhost:3000/")])
    }

    func testCancellingALocalAddressSheetOpensNothing() {
        let r = rig("[docs](http://127.0.0.1:8080/x)")
        click(r)
        r.sheets.first?.decide(false, human(r), nil)
        XCTAssertTrue(r.opened.isEmpty)
    }

    func testAnOrdinaryHonestLinkNeverAsks() {
        let r = rig("[docs](https://example.com/x)")
        click(r)
        XCTAssertEqual(r.opened, [url("https://example.com/x")])
        XCTAssertTrue(r.sheets.isEmpty)
    }
}

// MARK: - Terminal-origin bubble (F-7)

final class TranscriptLinkOriginTests: TranscriptLinkFixupTestCase {

    private let text = "see https://example.com/x please"

    private func assertNoLink(_ attributed: NSAttributedString, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(linkRunCount(attributed), 0, "\(what): \(attributed.string)", file: file, line: line)
    }

    // The bubble view

    func testABubbleHasNoLinksByDefault() {
        let bubble = UserBubbleView(text: text)
        assertNoLink(bubble.shownAttributedText, "default bubble")
        XCTAssertNil(bubble.linkHandler)
        XCTAssertEqual(bubble.shownText, text, "the text itself is unchanged")
    }

    func testABubbleWithLinksDisabledHasNoLinks() {
        let bubble = UserBubbleView(text: text, linksEnabled: false)
        assertNoLink(bubble.shownAttributedText, "links off")
        XCTAssertNil(bubble.linkHandler)
    }

    func testABubbleWithLinksEnabledLinksTheURL() {
        let bubble = UserBubbleView(text: text, linksEnabled: true)
        XCTAssertEqual(linkTexts(bubble.shownAttributedText), ["https://example.com/x"])
        XCTAssertNotNil(bubble.linkHandler)
    }

    func testMergedBubblesFollowTheSameSwitch() {
        let parts = ["one https://example.com/1", "two https://example.org/2"]
        for merged in [MergedUserBubblesView(parts: parts), MergedUserBubblesView(parts: parts, linksEnabled: false)] {
            XCTAssertEqual(merged.bubbles.count, 2)
            for bubble in merged.bubbles { assertNoLink(bubble.shownAttributedText, "merged, links off"); XCTAssertNil(bubble.linkHandler) }
        }
        let live = MergedUserBubblesView(parts: parts, linksEnabled: true)
        XCTAssertEqual(live.bubbles.map { linkTexts($0.shownAttributedText) }, [["https://example.com/1"], ["https://example.org/2"]])
    }

    // Through the turn view

    private func view(_ turn: ChatTurn) -> ChatTurnView {
        ChatTurnView(turn: turn, contentAvailable: true, interaction: TurnInteractionState())
    }

    private func bubbles(in view: NSView) -> [UserBubbleView] {
        descendants(of: view).compactMap { $0 as? UserBubbleView }
    }

    private func deliveryTurn(extra: String) -> ChatTurn {
        OriginFixtures.turn(userInput: OriginFixtures.output() + "\n\n" + extra,
                            origin: .terminalDelivery(items: [OriginFixtures.outputItem()]))
    }

    private func noticeTurn(extra: String) -> ChatTurn {
        OriginFixtures.turn(userInput: OriginFixtures.notice("stopped", pane: "x", reason: "pane_closed") + " " + extra,
                            origin: .terminalFollowNotice(items: [OriginFixtures.noticeItem("stopped", pane: "x", reason: "pane_closed")]))
    }

    func testTheExtraTextOfATerminalDeliveryHasNoLiveLink() throws {
        let v = view(deliveryTurn(extra: text))
        XCTAssertTrue(v.hasUserBubble, "the extra text is shown")
        let bubble = try XCTUnwrap(bubbles(in: v).first)
        XCTAssertTrue(bubble.shownText.contains("https://example.com/x"))
        assertNoLink(bubble.shownAttributedText, "terminal delivery extra text")
        XCTAssertNil(bubble.linkHandler)
    }

    func testTheExtraTextOfAFollowNoticeHasNoLiveLink() throws {
        let v = view(noticeTurn(extra: text))
        XCTAssertTrue(v.hasUserBubble)
        let bubble = try XCTUnwrap(bubbles(in: v).first)
        XCTAssertTrue(bubble.shownText.contains("https://example.com/x"))
        assertNoLink(bubble.shownAttributedText, "follow notice extra text")
        XCTAssertNil(bubble.linkHandler)
    }

    func testTheSameTextInAnOrdinaryTurnIsALiveLink() throws {
        let v = view(OriginFixtures.turn(userInput: text, origin: nil))
        let bubble = try XCTUnwrap(bubbles(in: v).first, "an ordinary turn shows the operator's bubble")
        XCTAssertEqual(linkTexts(bubble.shownAttributedText), ["https://example.com/x"])
        XCTAssertNotNil(bubble.linkHandler)
    }

    func testAnInjectedContextTurnDrawsNoUserBubble() {
        let v = view(PeerFixtures.injectedTurn(userInput: "context https://example.com/x"))
        XCTAssertFalse(v.hasUserBubble)
        XCTAssertTrue(bubbles(in: v).isEmpty)
        XCTAssertTrue(descendants(of: v).compactMap { $0 as? MergedUserBubblesView }.isEmpty)
    }

    func testAPeerMessageTurnDrawsNoUserBubble() {
        let v = view(PeerFixtures.turn(userInput: PeerFixtures.rawTag + " https://example.com/x"))
        XCTAssertFalse(v.hasUserBubble)
        XCTAssertTrue(bubbles(in: v).isEmpty)
        XCTAssertTrue(descendants(of: v).compactMap { $0 as? MergedUserBubblesView }.isEmpty)
    }
}

// MARK: - The four kinds of user bubble: typed here, from a device, terminal-origin, injected

/// Whether a bubble's words are links depends on `origin == nil` alone. Who sent them (`sentFrom`) changes
/// the caption, never the links, and the "from <device>" caption is plain text even when the device is named
/// like a host.
final class TranscriptLinkDeviceBubbleTests: TranscriptLinkFixupTestCase {

    private let text = "see https://example.com/x please"
    private let iphone = DeviceSentFrom(deviceName: "iPhone", deviceKind: "iphone")

    private func chatTurn(_ text: String, sentFrom: DeviceSentFrom? = nil) -> ChatTurn {
        ChatTurn(userInput: text, timestamp: Date(timeIntervalSince1970: 1_800_000_000),
                 timestampRaw: "2026-12-02T12:00:00.0000Z", blocks: [], isComplete: true, daemonId: "t0", epoch: 0,
                 sentFrom: sentFrom)
    }

    private func view(_ turn: ChatTurn) -> ChatTurnView {
        let v = ChatTurnView(turn: turn, contentAvailable: true, interaction: TurnInteractionState())
        v.setIslandWidth(900)
        return v
    }

    private func bubbles(in view: NSView) -> [UserBubbleView] {
        descendants(of: view).compactMap { $0 as? UserBubbleView }
    }

    private func bubble(of turn: ChatTurn, file: StaticString = #filePath, line: UInt = #line) throws -> (view: ChatTurnView, bubble: UserBubbleView) {
        let v = view(turn)
        let b = try XCTUnwrap(bubbles(in: v).first, "the turn draws a user bubble", file: file, line: line)
        return (v, b)
    }

    /// The caption's own text field in a bubble's subview tree: the field whose text ends with "from <device>".
    private func captionField(in bubble: UserBubbleView, for device: DeviceSentFrom) -> NSTextField? {
        descendants(of: bubble).compactMap { $0 as? NSTextField }.first { $0.stringValue.hasSuffix(device.caption) }
    }

    private func assertNoLink(_ attributed: NSAttributedString, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(linkRunCount(attributed), 0, "\(what): \(attributed.string)", file: file, line: line)
    }

    // MARK: 1. Typed at this Mac

    func testAMessageTypedAtTheMacHasALiveLinkAndNoCaption() throws {
        let (v, b) = try bubble(of: chatTurn(text))
        XCTAssertEqual(linkTexts(b.shownAttributedText), ["https://example.com/x"])
        XCTAssertNotNil(b.linkHandler)
        XCTAssertNil(v.userBubbleCaption)
        XCTAssertNil(b.captionText)
    }

    // MARK: 2. Sent from a device

    func testAMessageFromADeviceHasTheSameLiveLinkAsOneTypedAtTheMac() throws {
        let typed = try bubble(of: chatTurn(text)).bubble
        let (_, device) = try bubble(of: chatTurn(text, sentFrom: iphone))

        XCTAssertEqual(linkTexts(device.shownAttributedText), ["https://example.com/x"])
        XCTAssertEqual(linkTexts(device.shownAttributedText), linkTexts(typed.shownAttributedText),
                       "who sent the message does not change which words are links")
        XCTAssertNotNil(device.linkHandler, "a click on a device message's link goes through the same handler")
    }

    func testAMessageFromADeviceStillShowsItsCaptionAndItsPlainText() throws {
        let (v, b) = try bubble(of: chatTurn(text, sentFrom: iphone))
        XCTAssertEqual(v.userBubbleCaption, "from iPhone")
        XCTAssertEqual(b.captionText, "from iPhone")
        XCTAssertEqual(b.shownText, text, "the message text is shown as it was sent, without the caption in it")
    }

    func testTheCaptionOfADeviceNamedLikeAHostIsPlainTextNeverALink() throws {
        for name in ["evil.example.com", "https://example.com/x", "www.example.com", "ada@example.com"] {
            let device = DeviceSentFrom(deviceName: name, deviceKind: "iphone")
            let (v, b) = try bubble(of: chatTurn(text, sentFrom: device))

            XCTAssertEqual(v.userBubbleCaption, "from \(name)", "device \(name)")
            let field = try XCTUnwrap(captionField(in: b, for: device), "the caption's text field for \(name)")
            let words = field.attributedStringValue.string
                .replacingOccurrences(of: "\u{FFFC}", with: "")
                .trimmingCharacters(in: .whitespaces)
            XCTAssertEqual(words, "from \(name)", "device \(name): the caption's text is exactly the caption")
            assertNoLink(field.attributedStringValue, "the caption of a device named \(name)")
            XCTAssertFalse(field is CopyMenuTextField, "the caption is a plain label with no link handler")

            // The message's own link is still the only link in the bubble.
            XCTAssertEqual(linkTexts(b.shownAttributedText), ["https://example.com/x"], "device \(name)")
            XCTAssertEqual(b.shownText, text, "device \(name)")
        }
    }

    func testADeviceNamedLikeAHostDoesNotMakeALinkOfAMessageWithNoLink() throws {
        let device = DeviceSentFrom(deviceName: "https://example.com/x", deviceKind: "iphone")
        let (v, b) = try bubble(of: chatTurn("hello", sentFrom: device))

        XCTAssertEqual(v.userBubbleCaption, "from https://example.com/x")
        assertNoLink(b.shownAttributedText, "a plain message")
        XCTAssertNil(b.linkHandler, "nothing in the message is a link, so there is no handler")
        let field = try XCTUnwrap(captionField(in: b, for: device))
        assertNoLink(field.attributedStringValue, "the caption")
    }

    func testTheCaptionOfADirectBubbleIsNeverALinkEitherWithOrWithoutLinksEnabled() throws {
        let device = DeviceSentFrom(deviceName: "evil.example.com", deviceKind: "satellite")
        for enabled in [true, false] {
            let b = UserBubbleView(text: text, linksEnabled: enabled, sentFrom: device)
            XCTAssertEqual(b.captionText, "from evil.example.com", "linksEnabled=\(enabled)")
            let field = try XCTUnwrap(captionField(in: b, for: device), "linksEnabled=\(enabled)")
            assertNoLink(field.attributedStringValue, "the caption, linksEnabled=\(enabled)")
            XCTAssertEqual(linkTexts(b.shownAttributedText), enabled ? ["https://example.com/x"] : [],
                           "linksEnabled=\(enabled): the switch alone decides the message's links")
        }
    }

    // MARK: 3. Terminal-origin

    private func deliveryTurn(extra: String, sentFrom: DeviceSentFrom? = nil) -> ChatTurn {
        var turn = OriginFixtures.turn(userInput: OriginFixtures.output() + "\n\n" + extra,
                                       origin: .terminalDelivery(items: [OriginFixtures.outputItem()]))
        turn.sentFrom = sentFrom
        return turn
    }

    func testTheExtraTextOfATerminalDeliveryHasNoLinkAndNoHandler() throws {
        let (v, b) = try bubble(of: deliveryTurn(extra: text))
        XCTAssertTrue(v.hasUserBubble)
        XCTAssertTrue(b.shownText.contains("https://example.com/x"), "the text is shown")
        assertNoLink(b.shownAttributedText, "terminal delivery extra text")
        XCTAssertNil(b.linkHandler)
    }

    func testTheExtraTextOfATerminalDeliveryStaysUnlinkedEvenWithADeviceNamed() throws {
        let (_, b) = try bubble(of: deliveryTurn(extra: text, sentFrom: iphone))
        XCTAssertTrue(b.shownText.contains("https://example.com/x"), "the text is shown")
        assertNoLink(b.shownAttributedText, "terminal delivery extra text with a sentFrom")
        XCTAssertNil(b.linkHandler, "a device name does not turn terminal text into a link")
    }

    // MARK: 4. Injected context and peer messages

    func testAnInjectedContextTurnDrawsNoBubbleWhateverDeviceItNames() {
        for sentFrom in [nil, iphone] {
            var turn = PeerFixtures.injectedTurn(userInput: "context https://example.com/x")
            turn.sentFrom = sentFrom
            let v = view(turn)
            let label = sentFrom == nil ? "no device" : "with a device"
            XCTAssertFalse(v.hasUserBubble, label)
            XCTAssertTrue(bubbles(in: v).isEmpty, label)
            XCTAssertTrue(descendants(of: v).compactMap { $0 as? MergedUserBubblesView }.isEmpty, label)
            XCTAssertNil(v.userBubbleCaption, label)
        }
    }

    func testAPeerMessageTurnDrawsNoBubbleWhateverDeviceItNames() {
        for sentFrom in [nil, iphone] {
            var turn = PeerFixtures.turn(userInput: PeerFixtures.rawTag + " https://example.com/x")
            turn.sentFrom = sentFrom
            let v = view(turn)
            let label = sentFrom == nil ? "no device" : "with a device"
            XCTAssertFalse(v.hasUserBubble, label)
            XCTAssertTrue(bubbles(in: v).isEmpty, label)
            XCTAssertTrue(descendants(of: v).compactMap { $0 as? MergedUserBubblesView }.isEmpty, label)
        }
    }

    // MARK: The scroll estimate with a wrapping link

    func testADeviceTurnWithALongWrappingLinkIsEstimatedExactlyOneCaptionTallerThanTheSameTurnWithout() {
        let long = "see https://example.com/" + String(repeating: "a", count: 400) + " please"
        let short = TurnHeightEstimator.estimate(chatTurn("see https://example.com/x please"), width: 800)
        let plain = TurnHeightEstimator.estimate(chatTurn(long), width: 800)
        let device = TurnHeightEstimator.estimate(chatTurn(long, sentFrom: iphone), width: 800)

        XCTAssertGreaterThan(plain, short, "the long link wraps onto more lines than the short one")
        XCTAssertEqual(device - plain, UserBubbleView.captionHeight)
    }
}

// MARK: - Context menu Open Link (F-9)

final class TranscriptLinkMenuAndPreviewTests: TranscriptLinkFixupTestCase {

    private let honest = "Docs https://example.com/x here"

    // MARK: The menu

    private func rightClick(_ r: LinkRig, atCardPoint point: NSPoint) -> NSEvent {
        fresh(.rightMouseDown, in: r.window, at: r.card.convert(point, to: nil))
    }

    private func menuOverLink(_ r: LinkRig, file: StaticString = #filePath, line: UInt = #line) -> NSMenu? {
        guard let point = r.card.pointInLink(0) else { XCTFail("no point in link", file: file, line: line); return nil }
        return r.card.linkTextView.menu(for: rightClick(r, atCardPoint: point))
    }

    private func ownOpenLinkItem(_ r: LinkRig, file: StaticString = #filePath, line: UInt = #line) -> NSMenuItem? {
        guard let menu = menuOverLink(r, file: file, line: line) else { XCTFail("no menu over the link", file: file, line: line); return nil }
        let titled = menu.items.filter { $0.title == "Open Link" }
        XCTAssertEqual(titled.count, 1, "exactly one Open Link: \(menu.items.map(\.title))", file: file, line: line)
        return titled.first
    }

    func testTheContextMenuOverALinkHasOneOpenLinkAndItIsNotAppKits() throws {
        let r = rig(honest)
        let menu = try XCTUnwrap(menuOverLink(r))
        for item in menu.items where item.isOpenLinkItem {
            let action = try XCTUnwrap(item.action)
            XCTAssertEqual(NSStringFromSelector(action), "openLinkFromMenu:", "AppKit's own Open Link is still in the menu")
            XCTAssertTrue(item.target === r.card.linkTextView)
        }
        let item = try XCTUnwrap(ownOpenLinkItem(r))
        XCTAssertEqual(NSStringFromSelector(try XCTUnwrap(item.action)), "openLinkFromMenu:")
        XCTAssertTrue(item.target === r.card.linkTextView)
    }

    func testTheContextMenuNotOverALinkHasNoOpenLink() throws {
        let r = rig(honest)
        let link = try XCTUnwrap(r.card.pointInLink(0))
        let away = NSPoint(x: r.card.bounds.maxX - 5, y: link.y)
        let menu = r.card.linkTextView.menu(for: rightClick(r, atCardPoint: away))
        XCTAssertFalse(menu?.items.contains { $0.isOpenLinkItem } ?? false)
    }

    private func choose(_ item: NSMenuItem) {
        _ = NSApp.sendAction(item.action!, to: item.target, from: item)
    }

    func testChoosingOpenLinkFromTheMenuByAPersonOpensTheLinkOnce() throws {
        let r = rig(honest)
        let item = try XCTUnwrap(ownOpenLinkItem(r))
        makeCurrent(fresh(.rightMouseUp, in: r.window))
        choose(item)
        XCTAssertEqual(r.opened, [url("https://example.com/x")])
        XCTAssertTrue(r.sheets.isEmpty)
    }

    func testChoosingOpenLinkWithAStaleEventOpensNothing() throws {
        let r = rig(honest)
        let item = try XCTUnwrap(ownOpenLinkItem(r))
        makeCurrent(stale(.rightMouseUp, in: r.window))
        choose(item)
        XCTAssertTrue(r.opened.isEmpty)
    }

    func testChoosingOpenLinkOnAMismatchedLinkAsksAndOpensOnlyAfterOpen() throws {
        let r = rig("[https://github.com/x](https://evil.example/x)")
        let item = try XCTUnwrap(ownOpenLinkItem(r))
        makeCurrent(fresh(.rightMouseUp, in: r.window))
        choose(item)
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertEqual(r.sheets.count, 1)
        r.sheets.first?.decide(true, human(r), nil)
        XCTAssertEqual(r.opened, [url("https://evil.example/x")])
    }

    // MARK: The gate with a menu pick

    func testAMenuPickWithNoEventOpensOnlyWithVoiceOver() {
        let on = rig(honest)
        on.card.linkHandler.voiceOverEnabled = { true }
        activate(on, event: nil, fromContextMenu: true)
        XCTAssertEqual(on.opened, [url("https://example.com/x")])

        let off = rig(honest)
        activate(off, event: nil, fromContextMenu: true)
        XCTAssertTrue(off.opened.isEmpty)
    }

    func testARightMouseUpInAnotherWindowOpensOnlyAsAMenuPick() {
        let r = rig(honest)
        let other = offscreen()
        activate(r, event: fresh(.rightMouseUp, in: other), fromContextMenu: false)
        XCTAssertTrue(r.opened.isEmpty, "the ordinary gate refuses a foreign window")
        activate(r, event: fresh(.rightMouseUp, in: other), fromContextMenu: true)
        XCTAssertEqual(r.opened, [url("https://example.com/x")])
    }

    func testAKeyEventWithNoWindowOpensAsAMenuPickOnly() {
        let r = rig(honest)
        let key = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
                                   timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: 0, context: nil,
                                   characters: "\r", charactersIgnoringModifiers: "\r", isARepeat: false, keyCode: 36)!
        activate(r, event: key, fromContextMenu: false)
        XCTAssertTrue(r.opened.isEmpty)
        activate(r, event: key, fromContextMenu: true)
        XCTAssertEqual(r.opened, [url("https://example.com/x")])
    }

    func testASyntheticMenuPickOpensNothing() throws {
        let r = rig(honest)
        let synthetic = try GestureFixtures.marked(fresh(.rightMouseUp, in: r.window))
        activate(r, event: synthetic, fromContextMenu: true)
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertTrue(r.sheets.isEmpty)
    }

    func testAStaleMenuPickOpensNothing() {
        let r = rig(honest)
        activate(r, event: stale(.rightMouseUp, in: r.window), fromContextMenu: true)
        XCTAssertTrue(r.opened.isEmpty)
    }

    func testAMismatchedLinkPickedFromTheMenuAsksAndOpensOnlyAfterAPersonsOpen() {
        let r = rig("[https://github.com/x](https://evil.example/x)")
        activate(r, event: fresh(.rightMouseUp, in: offscreen()), fromContextMenu: true)
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertEqual(r.sheets.count, 1)
        r.sheets.first?.decide(false, human(r), nil)
        XCTAssertTrue(r.opened.isEmpty)
        r.sheets.first?.decide(true, human(r), nil)
        XCTAssertEqual(r.opened, [url("https://evil.example/x")])
    }

    // MARK: Preview and detectors (F-10)

    private func imp(_ cls: AnyClass, _ selector: Selector) -> Int {
        unsafeBitCast(class_getMethodImplementation(cls, selector), to: Int.self)
    }

    func testTheCardsTextViewIsOurSubclassThatOverridesQuickLook() {
        let r = rig(honest)
        XCTAssertTrue(type(of: r.card.linkTextView) == MarkdownCardTextView.self)
        let selector = #selector(NSResponder.quickLook(with:))
        XCTAssertNotEqual(imp(MarkdownCardTextView.self, selector), imp(NSTextView.self, selector),
                          "a force click on a link would preview the page with no gate")
    }

    /// App-control reports the card's text view by its own class name, not by borrowing AppKit's:
    /// it is still an `NSTextView` to everything that asks (`as? NSTextView`).
    func testTheCardsTextViewReportsItsOwnClassNameToAppControl() {
        let r = rig(honest)
        XCTAssertEqual(String(describing: type(of: r.card.linkTextView)), "MarkdownCardTextView")
        XCTAssertTrue(r.card.linkTextView is NSTextView)
    }

    func testAForceClickOverALinkOpensNothingAndDoesNotCrash() throws {
        let r = rig(honest)
        let point = try XCTUnwrap(r.card.pointInLink(0))
        r.card.linkTextView.quickLook(with: fresh(.leftMouseDown, in: r.window, at: r.card.convert(point, to: nil)))
        XCTAssertTrue(r.opened.isEmpty)
        XCTAssertTrue(r.sheets.isEmpty)
    }

    func testTheCardsTextViewDetectsNothingOnItsOwn() {
        let tv = rig(honest).card.linkTextView
        XCTAssertFalse(tv.isAutomaticLinkDetectionEnabled)
        XCTAssertFalse(tv.isAutomaticDataDetectionEnabled)
        XCTAssertEqual(tv.enabledTextCheckingTypes, 0)
        XCTAssertFalse(tv.isEditable)
    }

    func testADateAPhoneNumberAndAnAddressInProseAreNotLinks() {
        let r = rig("Call 555-123-4567 on Friday at 5pm or visit https://example.com/")
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        XCTAssertEqual(linkTexts(r.card.renderedText), ["https://example.com/"], "only our policy makes links")
        XCTAssertEqual(r.card.linkRanges.count, 1)
    }

    func testTheOperatorsBubbleEditorHasItsOwnQuickLook() {
        let selector = #selector(NSResponder.quickLook(with:))
        XCTAssertNotEqual(imp(CopyMenuFieldEditor.self, selector), imp(NSTextView.self, selector))
    }

    func testAForceClickOnALinkInTheOperatorsBubbleOpensNothing() throws {
        let window = offscreen()
        let bubble = UserBubbleView(text: "see https://example.com/x", linksEnabled: true)
        bubble.frame = NSRect(x: 0, y: 0, width: 400, height: 60)
        window.contentView!.addSubview(bubble)
        bubble.layoutSubtreeIfNeeded()
        let handler = try XCTUnwrap(bubble.linkHandler)
        var opened: [URL] = []
        handler.opener = { opened.append($0) }
        handler.presenter = { _, _, _ in XCTFail("no sheet for a force click") }
        let field = try XCTUnwrap(descendants(of: bubble).compactMap { $0 as? CopyMenuTextField }.first)
        field.selectText(nil)
        let editor = try XCTUnwrap(field.currentEditor() as? CopyMenuFieldEditor)
        editor.quickLook(with: fresh(.leftMouseDown, in: window))
        XCTAssertTrue(opened.isEmpty)
    }
}

// MARK: - Hostile Markdown (F-1)

final class TranscriptLinkHostileMarkdownTests: TranscriptLinkFixupTestCase {

    private let n = 50_000

    private var hostile: [(name: String, markdown: String)] {
        [("a wall of open brackets", String(repeating: "[", count: n)),
         ("an unclosed target with a wall of open parentheses", "[a](" + String(repeating: "(", count: n)),
         ("a target followed by a wall of closing parentheses", "[x](https://x.com/" + String(repeating: ")", count: n) + ")"),
         ("empty labels with unclosed targets", String(repeating: "[](x", count: n / 4)),
         ("labels with unclosed targets", String(repeating: "[a](https://x.com/", count: n / 18)),
         ("empty labels with one closing parenthesis far away", String(repeating: "[](x", count: n / 4) + ")"),
         ("a wall of label ends and target starts", String(repeating: "](", count: n / 2)),
         ("a wall of balanced parentheses in one target", "[a](" + String(repeating: "(x)", count: n / 3) + ")")]
    }

    private func seconds(_ body: () -> Void) -> TimeInterval {
        let start = ProcessInfo.processInfo.systemUptime
        body()
        return ProcessInfo.processInfo.systemUptime - start
    }

    func testRenderingHostileMarkdownIsFastAndMakesAFewLinksAtMost() {
        for (name, markdown) in hostile {
            var rendered = NSAttributedString()
            let took = seconds { rendered = MarkdownRenderer.render(markdown, baseFont: .systemFont(ofSize: 13)) }
            XCTAssertLessThan(took, 2.0, "\(name): rendering took \(took)s")
            XCTAssertLessThanOrEqual(linkRunCount(rendered), 200, name)
        }
    }

    func testBuildingACardFromHostileMarkdownIsFast() {
        for (name, markdown) in hostile {
            var card: MarkdownCardView?
            let took = seconds { card = MarkdownCardView(markdown: markdown, pasteboard: privatePasteboard()) }
            XCTAssertLessThan(took, 2.0, "\(name): building the card took \(took)s")
            XCTAssertLessThanOrEqual(card?.linkRanges.count ?? 0, 200, name)
        }
    }

    func testAskingWhetherHostileMarkdownHasALinkIsFast() {
        for (name, markdown) in hostile {
            let took = seconds { _ = MarkdownRenderer.containsLink(markdown) }
            XCTAssertLessThan(took, 2.0, "\(name): containsLink took \(took)s")
        }
    }
}
