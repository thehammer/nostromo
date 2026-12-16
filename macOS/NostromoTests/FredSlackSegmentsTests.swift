import XCTest
import AppKit
import NostromoKit

// Behavioural spec for how a Slack message's segments are drawn (job S1f).
//
// A message is written by someone else, so it is drawn as PLAIN text: every segment kind has its words, a
// link is inert text unless its scheme is http, https or mailto (and even then it carries only Nostromo's own
// attribute, never AppKit's `.link`, so nothing opens by itself), and hostile text (bidi overrides, control
// and zero-width characters, enormous messages) cannot hide or reorder what a person reads.
// Pure: no window, no network.

final class FredSlackSegmentsTests: XCTestCase {

    // MARK: - Helpers

    private func attributed(_ segments: [SlackSegment], me: String? = nil) -> NSAttributedString {
        var style = FredSlackSegments.Style()
        style.meName = me
        return FredSlackSegments.attributed(segments, style: style)
    }

    private func text(_ segments: [SlackSegment]) -> String { FredSlackSegments.plainText(segments) }

    /// The attributes of the first occurrence of `needle`.
    private func attrs(_ s: NSAttributedString, of needle: String, file: StaticString = #filePath,
                       line: UInt = #line) throws -> [NSAttributedString.Key: Any] {
        let range = (s.string as NSString).range(of: needle)
        guard range.location != NSNotFound else {
            XCTFail("'\(needle)' is not in '\(s.string)'", file: file, line: line)
            throw XCTSkip("missing text")
        }
        return s.attributes(at: range.location, effectiveRange: nil)
    }

    private func traits(_ a: [NSAttributedString.Key: Any]) -> NSFontTraitMask {
        guard let font = a[.font] as? NSFont else { return [] }
        return NSFontManager.shared.traits(of: font)
    }

    private func isStruck(_ a: [NSAttributedString.Key: Any]) -> Bool {
        ((a[.strikethroughStyle] as? Int) ?? 0) != 0
    }


    /// Nothing AppKit would open: the `.link` key appears nowhere.
    private func assertNoNativeLink(_ s: NSAttributedString, file: StaticString = #filePath, line: UInt = #line) {
        s.enumerateAttributes(in: NSRange(location: 0, length: s.length), options: []) { a, _, _ in
            XCTAssertNil(a[.link], "NSAttributedString.Key.link is set: AppKit could open it", file: file, line: line)
        }
    }

    /// No invisible, bidi or control character other than the newline.
    private func assertClean(_ s: String, file: StaticString = #filePath, line: UInt = #line) {
        for scalar in s.unicodeScalars where scalar != "\n" {
            XCTAssertFalse(AgentDisplayText.isInvisible(scalar) || CharacterSet.controlCharacters.contains(scalar),
                           "U+\(String(scalar.value, radix: 16)) in \(s.debugDescription)", file: file, line: line)
        }
    }

    // MARK: - Each segment kind

    func testTextIsShownAsItIs() {
        XCTAssertEqual(text([.text("Release notes ready")]), "Release notes ready")
    }

    func testAMentionIsAtNameAndAGroupIsAtGroupAndAChannelIsHashChannel() {
        XCTAssertEqual(text([.mention("Olive Other")]), "@Olive Other")
        XCTAssertEqual(text([.group("oncall")]), "@oncall")
        XCTAssertEqual(text([.channel("general")]), "#general")
    }

    func testAMentionOfTheOperatorIsHighlightedAndOthersAreNot() throws {
        let s = attributed([.mention("Sam Sample"), .text(" "), .mention("Olive Other")], me: "Sam Sample")

        let mine = try attrs(s, of: "@Sam Sample")
        XCTAssertNotNil(mine[FredSlackSegments.selfMentionAttribute], "the operator's own mention is marked")
        XCTAssertNotNil(mine[.backgroundColor], "and drawn highlighted")

        let other = try attrs(s, of: "@Olive Other")
        XCTAssertNil(other[FredSlackSegments.selfMentionAttribute])
        XCTAssertNil(other[.backgroundColor])
    }

    func testNothingIsHighlightedWhenTheOperatorsNameIsUnknown() throws {
        let s = attributed([.mention("Sam Sample")], me: nil)
        XCTAssertNil(try attrs(s, of: "@Sam Sample")[FredSlackSegments.selfMentionAttribute])
    }

    func testAnEmojiShowsItsUnicodeWhenItHasOneAndItsColonNameWhenItDoesNot() {
        XCTAssertEqual(text([.emoji(unicode: "🎉", name: "tada")]), "🎉")
        XCTAssertEqual(text([.emoji(unicode: nil, name: "sample_parrot")]), ":sample_parrot:")
    }

    func testCodeIsMonospacedOnABackgroundAndPreIsOnItsOwnLines() throws {
        let code = attributed([.text("run "), .code("cargo build")])
        XCTAssertEqual(code.string, "run cargo build")
        let a = try attrs(code, of: "cargo build")
        XCTAssertEqual((a[.font] as? NSFont)?.isFixedPitch, true)
        XCTAssertNotNil(a[.backgroundColor])
        let runFont = try attrs(code, of: "run ")[.font] as? NSFont
        XCTAssertNotEqual(runFont?.isFixedPitch, true)

        let pre = attributed([.pre("fn main() {}")])
        XCTAssertEqual(pre.string, "\nfn main() {}\n")
        let preFont = try attrs(pre, of: "fn main")[.font] as? NSFont
        XCTAssertEqual(preFont?.isFixedPitch, true)
    }

    func testBoldItalicAndStrikeNestAndOnlyTheirOwnTextCarriesThem() throws {
        let s = attributed([
            .bold([.text("b "), .italic([.text("bi")]), .strike([.text(" bs")])]),
            .text(" plain"),
        ])
        XCTAssertEqual(s.string, "b bi bs plain")

        let b = try attrs(s, of: "b ")
        XCTAssertTrue(traits(b).contains(.boldFontMask))
        XCTAssertFalse(traits(b).contains(.italicFontMask))
        XCTAssertFalse(isStruck(b))

        let bi = try attrs(s, of: "bi")
        XCTAssertTrue(traits(bi).contains(.boldFontMask), "italic inside bold stays bold")
        XCTAssertTrue(traits(bi).contains(.italicFontMask))

        let bs = try attrs(s, of: " bs")
        XCTAssertTrue(traits(bs).contains(.boldFontMask))
        XCTAssertTrue(isStruck(bs))

        let plain = try attrs(s, of: " plain")
        XCTAssertFalse(traits(plain).contains(.boldFontMask))
        XCTAssertFalse(traits(plain).contains(.italicFontMask))
        XCTAssertFalse(isStruck(plain))
    }

    func testStrikeAloneStrikesOnlyItsText() throws {
        let s = attributed([.text("keep "), .strike([.text("dropped")]), .text(" keep")])
        XCTAssertTrue(isStruck(try attrs(s, of: "dropped")))
        XCTAssertFalse(isStruck(try attrs(s, of: "keep ")))
    }

    func testAnUnknownSegmentDrawsNothingAndTheRestStillShows() {
        XCTAssertEqual(text([.text("a"), .unknown, .text("b")]), "ab")
        XCTAssertEqual(text([.unknown]), "")
        XCTAssertEqual(text([.bold([.unknown])]), "")
    }

    func testAMentionWithNothingVisibleInItsNameDrawsNothing() {
        XCTAssertEqual(text([.mention("\u{200B}\u{202E}"), .channel("\u{7}")]), "")
    }

    // MARK: - Links

    func testASafeLinkShowsItsLabelWithTheHostAsInertText() throws {
        for url in ["https://example.test/notes", "http://example.test/notes"] {
            let s = attributed([.link(url: url, label: "the notes")])
            XCTAssertEqual(s.string, "the notes (example.test)", url)
            let a = try attrs(s, of: "the notes")
            XCTAssertNil(a[.underlineStyle], "styled like something to click")
            assertNoNativeLink(s)
        }
    }

    func testAMailtoLinkIsInertTextToo() throws {
        let s = attributed([.link(url: "mailto:pat@example.test", label: "Pat")])
        XCTAssertTrue(s.string.hasPrefix("Pat"), s.string)
        assertNoNativeLink(s)
    }

    func testALinkWhoseLabelIsItsAddressShowsTheAddressOnceWithNoHostNote() throws {
        let s = attributed([.link(url: "https://example.test/x", label: "https://example.test/x")])
        XCTAssertEqual(s.string, "https://example.test/x")
        assertNoNativeLink(s)
    }

    func testALabelThatSaysOneThingWhilePointingElsewhereShowsTheRealHost() {
        let s = attributed([.link(url: "https://evil.test/login", label: "https://bank.example")])
        XCTAssertEqual(s.string, "https://bank.example (evil.test)")
    }

    func testEveryUnsafeLinkIsInertTextWithNoLinkAttributeOfAnyKind() {
        let unsafe = [
            "javascript:alert(1)", "JavaScript:alert(1)", "file:///etc/passwd", "data:text/html,<b>x</b>",
            "slack://channel?team=T0SAMPLE&id=C0GENERAL", "ftp://example.test/x", "ssh://example.test",
            "https://example.test/a b", " https://example.test", "https://example.test/a\u{7}b",
            "https://example.test/a\nb", "https://example.test/a\tb", "//example.test/x", "example.test/x",
            "https://user:pw@example.test/x", "https:///nohost", "mailto:",
        ]
        for url in unsafe {
            let s = attributed([.text("see "), .link(url: url, label: "click me"), .text(" now")])
            XCTAssertEqual(s.string, "see click me now", url)
            assertNoNativeLink(s)
        }
    }

    func testAnUnsafeLinkWithNoLabelStillShowsItsAddressAsPlainText() {
        // The wire decoder fills a missing label with the address.
        let s = attributed([.link(url: "javascript:alert(1)", label: "javascript:alert(1)")])
        XCTAssertEqual(s.string, "javascript:alert(1)")
        assertNoNativeLink(s)
    }

    func testNoSegmentKindEverSetsNativeLinks() {
        let all: [SlackSegment] = [
            .text("a"), .mention("m"), .group("g"), .channel("c"),
            .link(url: "https://example.test", label: "l"), .link(url: "javascript:x", label: "l"),
            .emoji(unicode: nil, name: "e"), .code("c"), .pre("p"),
            .bold([.text("b")]), .italic([.text("i")]), .strike([.text("s")]), .unknown,
        ]
        assertNoNativeLink(attributed(all, me: "m"))
    }

    // MARK: - Hostile text

    func testABidiOverrideInATextOrANameIsDropped() {
        let s = text([.text("abc\u{202E}def\u{2066}ghi"), .mention("Pat\u{202E}evil")])
        XCTAssertEqual(s, "abcdefghi@Patevil")
        assertClean(s)
    }

    func testZeroWidthAndByteOrderCharactersAreStripped() {
        XCTAssertEqual(text([.text("a\u{200B}b\u{FEFF}c\u{2060}d")]), "abcd")
    }

    func testControlCharactersBecomeSpacesOrVanishAndNeverReachTheScreen() {
        let s = text([.text("a\u{7}b\u{1B}[31mc\u{0}d")])
        assertClean(s)
        XCTAssertTrue(s.hasPrefix("a b"), s)
        XCTAssertTrue(s.contains("c"), s)
    }

    func testNewlinesAreKeptInATextAndCarriageReturnsAndTabsAreHandled() {
        XCTAssertEqual(text([.text("line one\nline two")]), "line one\nline two")
        XCTAssertEqual(text([.text("a\r\nb")]), "a\nb", "a CRLF is one line break")
        XCTAssertFalse(text([.text("a\rb")]).contains("\r"))
        XCTAssertEqual(text([.text("a\tb")]), "a b")
        XCTAssertEqual(text([.text("a\u{2028}b")]), "a\nb", "a line separator is a line break, not an invisible character")
    }

    func testAVeryLongMessageIsCutAtTheLimitWithAnEllipsis() {
        let one = text([.text(String(repeating: "x", count: 50_000))])
        XCTAssertLessThanOrEqual(one.count, FredSlackSegments.messageLimit)
        XCTAssertTrue(one.hasSuffix("\u{2026}"))

        let many = attributed((0..<5).map { _ in SlackSegment.text(String(repeating: "y", count: 3_000)) })
        XCTAssertLessThanOrEqual(many.length, FredSlackSegments.messageLimit)
        XCTAssertTrue(many.string.hasSuffix("\u{2026}"))
    }

    func testAMessageUnderTheLimitIsNotCut() {
        let s = String(repeating: "z", count: 500)
        XCTAssertEqual(text([.text(s)]), s)
    }

    func testAVeryLongNameIsCutAtItsLimit() {
        let s = text([.mention(String(repeating: "N", count: 500))])
        XCTAssertLessThanOrEqual(s.count, FredSlackSegments.nameLimit + 1)
        XCTAssertTrue(s.hasPrefix("@N"))
        XCTAssertTrue(s.hasSuffix("\u{2026}"))
    }

    func testCodeAndPreAreCleanedAndCapped() {
        let s = text([.code("a\u{202E}b"), .pre(String(repeating: "q", count: 20_000))])
        assertClean(s)
        XCTAssertTrue(s.hasPrefix("ab"))
        XCTAssertLessThanOrEqual(s.count, FredSlackSegments.messageLimit)
    }

    func testAnEmojiNameAndUnicodeAreCleanedToo() {
        XCTAssertEqual(text([.emoji(unicode: nil, name: "pa\u{202E}rrot")]), ":parrot:")
        assertClean(text([.emoji(unicode: "\u{202E}🎉\u{7}", name: "tada")]))
    }

    // MARK: - Nothing is styled as clickable

    func testNoSegmentKindIsLinkedOrUnderlinedNotEvenASafeWebOrMailLink() {
        let kinds: [(String, [SlackSegment])] = [
            ("text", [.text("a")]),
            ("mention", [.mention("Pat Peer")]),
            ("group", [.group("oncall")]),
            ("channel", [.channel("general")]),
            ("safe https link", [.link(url: "https://example.test/notes", label: "the notes")]),
            ("safe http link", [.link(url: "http://example.test/notes", label: "the notes")]),
            ("mailto link", [.link(url: "mailto:pat@example.test", label: "Pat")]),
            ("link inside bold", [.bold([.link(url: "https://example.test", label: "bold link")])]),
            ("link whose label is its address", [.link(url: "https://example.test/x", label: "https://example.test/x")]),
            ("unsafe link", [.link(url: "javascript:alert(1)", label: "click me")]),
            ("emoji", [.emoji(unicode: nil, name: "tada")]),
            ("code", [.code("c")]),
            ("pre", [.pre("p")]),
            ("bold", [.bold([.text("b")])]),
            ("italic", [.italic([.text("i")])]),
            ("strike", [.strike([.text("s")])]),
            ("unknown", [.unknown]),
        ]
        for (name, segments) in kinds {
            let s = attributed(segments, me: "Pat Peer")
            s.enumerateAttributes(in: NSRange(location: 0, length: s.length), options: []) { a, _, _ in
                XCTAssertNil(a[.link], "\(name): AppKit could open it")
                XCTAssertTrue(((a[.underlineStyle] as? Int) ?? 0) == 0, "\(name): styled like something to click")
            }
        }
    }

    func testASegmentKindTheAppDoesNotKnowShowsNothingEvenWhenTheWireCarriedWordsForIt() throws {
        let frame = try SlackTestFixtures.frame(messages: [SlackTestFixtures.message(
            ts: "1796914200.000100",
            segments: [["t": "text", "text": "before "],
                       ["t": "quantum_widget", "text": "HIDDEN-UNKNOWN-WORDS"],
                       ["t": "text", "text": "after"]])])

        let shown = FredSlackSegments.plainText(try XCTUnwrap(frame.messages.first).segments)

        XCTAssertEqual(shown, "before after")
    }

    func testPlainTextIsTheAttributedStringsText() {
        let segments: [SlackSegment] = [.text("a "), .mention("Pat Peer"), .link(url: "https://example.test", label: "x")]
        XCTAssertEqual(FredSlackSegments.plainText(segments), attributed(segments).string)
    }

    func testCleanNameIsOnePlainLine() {
        XCTAssertEqual(FredSlackSegments.cleanName("Pat\u{202E}  \n Peer\u{200B}"), "Pat Peer")
        XCTAssertEqual(FredSlackSegments.cleanName("\u{200B}"), "")
    }
}
