import XCTest
import AppKit
import NostromoKit

// Contract (links in the conversation, accessibility half). A link in the transcript is exposed as a
// link: its `.link` value is a URL (what NSTextView publishes as AXLink / AXURL), its run is the words
// the reader sees (a Markdown link's text, never the `[text](target)` syntax), the hover label only
// repeats what the link already says so it is hidden from VoiceOver, and Tab visits links in reading
// order.
//
// Hermetic: private pasteboards, offscreen windows closed in teardown, no opener ever set to the system.

final class TranscriptLinkAccessibilityTests: MouseQueueTestCase {

    private let sample = "Docs https://example.com/x, see [the PR](https://github.com/o/r/pull/1) or ops@example.com now."
    private let sampleTexts = ["https://example.com/x", "the PR", "ops@example.com"]
    private let sampleTargets = ["https://example.com/x", "https://github.com/o/r/pull/1", "mailto:ops@example.com"]

    private func attachedCard(_ markdown: String, width: CGFloat = 520) -> MarkdownCardView {
        let window = GestureFixtures.offscreenWindow(size: NSSize(width: width, height: 400))
        let pb = NSPasteboard(name: NSPasteboard.Name("TranscriptLinkAccessibilityTests-\(UUID().uuidString)"))
        addTeardownBlock { pb.releaseGlobally(); window.contentView = nil; window.close() }
        let card = MarkdownCardView(markdown: markdown, pasteboard: pb)
        card.presetWidth = width
        card.frame = NSRect(x: 0, y: 0, width: width,
                            height: MarkdownCardView.measuredHeight(markdown: markdown, width: width))
        window.contentView!.addSubview(card)
        card.layoutSubtreeIfNeeded()
        card.linkHandler.opener = { _ in XCTFail("an accessibility test opened a link") }
        card.linkHandler.presenter = { _, _, _ in XCTFail("an accessibility test raised the sheet") }
        return card
    }

    private func runs(_ s: NSAttributedString) -> [(text: String, value: Any)] {
        var out: [(String, Any)] = []
        s.enumerateAttribute(.link, in: NSRange(location: 0, length: s.length)) { v, r, _ in
            if let v { out.append(((s.string as NSString).substring(with: r), v)) }
        }
        return out
    }

    func testEveryLinkValueIsAURL() {
        let card = attachedCard(sample)
        let found = runs(card.renderedText)
        XCTAssertEqual(found.count, 3)
        for run in found { XCTAssertTrue(run.value is URL, "\(run.text) carries \(type(of: run.value)), not a URL") }
        XCTAssertEqual(found.compactMap { ($0.value as? URL)?.absoluteString }, sampleTargets)
    }

    func testLinkRunsAreTheVisibleWordsNotMarkdownSyntax() {
        let card = attachedCard(sample)
        XCTAssertEqual(runs(card.renderedText).map(\.text), sampleTexts)
        let shown = card.renderedText.string
        XCTAssertFalse(shown.contains("]("), shown)
        XCTAssertFalse(shown.contains("[the PR]"), shown)
        XCTAssertTrue(shown.contains("see the PR or"), shown)
    }

    func testVoiceOverReadsEachLinkAsItsVisibleText() throws {
        let card = attachedCard(sample)
        let tv = card.linkTextView
        for (range, text) in zip(card.linkRanges, sampleTexts) {
            let spoken = try XCTUnwrap(tv.accessibilityAttributedString(for: range))
            XCTAssertEqual(spoken.string, text)
        }
    }

    func testTheHoverLabelIsNotAnAccessibilityElement() throws {
        let card = attachedCard(sample)
        let point = try XCTUnwrap(card.pointInLink(1))
        card.updateLinkHover(at: point)
        XCTAssertNotNil(card.hoveredLinkText)
        let label = try XCTUnwrap(card.subviews.compactMap { $0 as? NSTextField }.first { !$0.stringValue.isEmpty },
                                  "hovering a link shows a label")
        XCTAssertFalse(label.isAccessibilityElement(), "the link itself is what VoiceOver reads; the label only repeats it")
    }

    func testTabOrderMatchesReadingOrder() {
        let card = attachedCard(sample)
        let tv = card.linkTextView
        var visited: [String] = []
        let text = card.renderedText.string as NSString
        while tv.focusLink(backwards: false), let focused = tv.focusedLink {
            visited.append(text.substring(with: focused))
        }
        XCTAssertEqual(visited, sampleTexts)
        var back: [String] = []
        while tv.focusLink(backwards: true), let focused = tv.focusedLink {
            back.append(text.substring(with: focused))
        }
        XCTAssertEqual(back, Array(sampleTexts.reversed().dropFirst()), "Shift-Tab walks back from the last link")
    }

    func testTheFocusedLinkIsTheSelection() {
        let card = attachedCard(sample)
        let tv = card.linkTextView
        XCTAssertTrue(tv.focusLink(backwards: false))
        XCTAssertEqual(tv.selectedRange(), card.linkRanges[0], "the selection is what marks the link in focus")
    }

    func testAUserBubbleExposesItsLinksAsURLsWithTheirVisibleText() {
        let bubble = UserBubbleView(text: "see https://example.com/x or ops@example.com")
        let found = runs(bubble.shownAttributedText)
        XCTAssertEqual(found.map(\.text), ["https://example.com/x", "ops@example.com"])
        XCTAssertEqual(found.compactMap { ($0.value as? URL)?.absoluteString },
                       ["https://example.com/x", "mailto:ops@example.com"])
    }
}
