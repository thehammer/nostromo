import XCTest
import AppKit

// Contract (links in the conversation, policy half): what the app does with a link in an agent's prose
// or the operator's own message.
//
//  - Only `https:`, `http:` (with a host) and `mailto:` (valid addresses) ever open. A `mailto:` is
//    rebuilt with only the fields a mail program may be given (subject, cc, bcc, body); anything else
//    (`attach`, `to`, ...) is dropped. Every other scheme, a relative link, an empty host, and any
//    target with whitespace or control characters is text.
//  - Bare URLs and email addresses in text are found, with sentence punctuation around them left out,
//    and ranges are UTF-16 `NSRange`s into the original string.
//  - Link text that names one place while the target is another is a mismatch (the deceptive-link
//    sheet); file names and plain words are not claims.
//  - A host shown to the operator that mixes scripts is shown as punycode so it cannot pass for the
//    look-alike.
//
// The policy source (Foundation only) is compiled into this logic bundle directly (no `@testable import`).

final class TranscriptLinkPolicyTests: XCTestCase {

    // MARK: Helpers

    private func url(_ s: String, file: StaticString = #filePath, line: UInt = #line) -> URL {
        guard let u = URL(string: s) else { fatalError("bad fixture URL \(s)") }
        return u
    }

    private func assertOpens(_ target: String, as expected: String? = nil,
                             file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(TranscriptLinkPolicy.disposition(for: target), .open(url(expected ?? target)),
                       "\(target.debugDescription) should open", file: file, line: line)
    }

    private func assertIgnored(_ target: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(TranscriptLinkPolicy.disposition(for: target), .ignore,
                       "\(target.debugDescription) must not open", file: file, line: line)
    }

    /// Each detected link as (the text its range covers, its target).
    private func found(_ text: String) -> [(text: String, target: String)] {
        let ns = text as NSString
        return TranscriptLinkPolicy.detect(in: text).map { (ns.substring(with: $0.range), $0.target) }
    }

    private func mismatch(_ visible: String, _ target: String) -> Bool {
        TranscriptLinkPolicy.mismatch(visibleText: visible, target: target)
    }

    // MARK: disposition: web

    func testHttpsWithAHostOpens() {
        assertOpens("https://example.com/x")
        assertOpens("https://example.com")
        assertOpens("https://example.com:8443/a?b=c#d")
    }

    func testHttpWithAHostOpens() {
        assertOpens("http://example.com/x")
    }

    func testSchemeIsCaseInsensitive() {
        XCTAssertEqual(TranscriptLinkPolicy.disposition(for: "HTTPS://Example.com/x"), .open(url("HTTPS://Example.com/x")))
    }

    func testWebLinkWithoutAHostIsIgnored() {
        assertIgnored("https://")
        assertIgnored("https:///x")
        assertIgnored("http:///etc/passwd")
        assertIgnored("https:example.com")
    }

    func testLinkValueAsURLOrStringIsClassifiedTheSame() {
        XCTAssertEqual(TranscriptLinkPolicy.disposition(forLink: url("https://example.com/x")), .open(url("https://example.com/x")))
        XCTAssertEqual(TranscriptLinkPolicy.disposition(forLink: "https://example.com/x"), .open(url("https://example.com/x")))
        XCTAssertEqual(TranscriptLinkPolicy.disposition(forLink: url("javascript:alert(1)")), .ignore)
        XCTAssertEqual(TranscriptLinkPolicy.disposition(forLink: 42), .ignore)
    }

    // MARK: disposition: mailto

    func testPlainMailtoOpensAsExactlyThatURL() {
        guard case .open(let u) = TranscriptLinkPolicy.disposition(for: "mailto:ops@example.com") else {
            return XCTFail("a plain mailto should open")
        }
        XCTAssertEqual(u.absoluteString, "mailto:ops@example.com")
    }

    func testMailtoKeepsOnlySubjectCcBccAndBody() {
        let target = "mailto:ops@example.com?subject=Hi&attach=/etc/passwd&to=evil@example.com&body=hello%20world&cc=a@example.com&bcc=b@example.com&in-reply-to=x"
        guard case .open(let u) = TranscriptLinkPolicy.disposition(for: target) else { return XCTFail("should open") }
        let query = u.absoluteString.split(separator: "?", maxSplits: 1).dropFirst().first.map(String.init) ?? ""
        let fields = Set(query.split(separator: "&").map { String($0.split(separator: "=", maxSplits: 1)[0]) })
        XCTAssertEqual(fields, ["subject", "body", "cc", "bcc"])
        XCTAssertTrue(u.absoluteString.hasPrefix("mailto:ops@example.com?"))
        XCTAssertFalse(u.absoluteString.contains("attach"))
        XCTAssertFalse(u.absoluteString.contains("evil@example.com"))
        XCTAssertTrue(u.absoluteString.contains("body=hello%20world"))
    }

    func testMailtoWithOnlyDisallowedFieldsIsJustTheAddress() {
        guard case .open(let u) = TranscriptLinkPolicy.disposition(for: "mailto:ops@example.com?attach=/etc/passwd") else {
            return XCTFail("should open")
        }
        XCTAssertEqual(u.absoluteString, "mailto:ops@example.com")
    }

    func testMailtoWithSeveralAddressesOpens() {
        assertOpens("mailto:a@example.com,b@example.com")
    }

    func testMailtoWithAnInvalidAddressIsIgnored() {
        assertIgnored("mailto:")
        assertIgnored("mailto:not-an-address")
        assertIgnored("mailto:a@b")
        assertIgnored("mailto:ops@example.com,not-an-address")
        assertIgnored("mailto:?subject=hi")
    }

    // MARK: disposition: everything else is text

    func testOtherSchemesAreIgnored() {
        for target in ["file:///etc/passwd", "javascript:alert(1)", "JavaScript:alert(1)", "ssh://host",
                       "vscode://x", "data:text/plain,hi", "ftp://example.com/x", "tel:5551234", "nostromo://open"] {
            assertIgnored(target)
        }
    }

    func testRelativeAndEmptyTargetsAreIgnored() {
        for target in ["", "   ", "docs/readme.md", "/etc/passwd", "#section", "//example.com/x", "example.com"] {
            assertIgnored(target)
        }
    }

    func testTargetsWithWhitespaceOrControlCharactersAreIgnored() {
        for target in ["https://example.com/a b", "https://example.com/a\tb", "https://example.com/a\nb",
                       "https://example.com/\n", "https://example.com/\u{0007}", "https://example.com/\u{0000}",
                       "https://exam\u{200B}ple.com/", "https://example.com/\u{202E}txt.exe"] {
            assertIgnored(target)
        }
    }

    // MARK: detect

    func testBareHttpsAndHttpURLsAreDetectedWithTheirRanges() {
        let text = "Read https://example.com/x and http://example.org/y today"
        let hits = found(text)
        XCTAssertEqual(hits.map(\.text), ["https://example.com/x", "http://example.org/y"])
        XCTAssertEqual(hits.map(\.target), ["https://example.com/x", "http://example.org/y"])
    }

    func testBareEmailIsDetectedAsMailtoTarget() {
        let hits = found("Write ops@example.com soon")
        XCTAssertEqual(hits.map(\.text), ["ops@example.com"])
        XCTAssertEqual(hits.map(\.target), ["mailto:ops@example.com"])
    }

    func testTrailingSentencePunctuationIsNotPartOfTheURL() {
        XCTAssertEqual(found("See https://example.com/x.").map(\.text), ["https://example.com/x"])
        XCTAssertEqual(found("See https://example.com/x, then").map(\.text), ["https://example.com/x"])
        XCTAssertEqual(found("(see https://example.com/x)").map(\.text), ["https://example.com/x"])
        XCTAssertEqual(found("Is it https://example.com/x?").map(\.text), ["https://example.com/x"])
        XCTAssertEqual(found("Look: https://example.com/x!").map(\.text), ["https://example.com/x"])
    }

    func testTrailingPunctuationOnAnEmailIsNotPartOfTheAddress() {
        XCTAssertEqual(found("Mail ops@example.com.").map(\.text), ["ops@example.com"])
        XCTAssertEqual(found("(ops@example.com)").map(\.text), ["ops@example.com"])
    }

    func testBalancedParenthesesInAURLStayPartOfIt() {
        XCTAssertEqual(found("See https://en.wikipedia.org/wiki/Foo_(bar) for more").map(\.text),
                       ["https://en.wikipedia.org/wiki/Foo_(bar)"])
        XCTAssertEqual(found("(see https://en.wikipedia.org/wiki/Foo_(bar))").map(\.text),
                       ["https://en.wikipedia.org/wiki/Foo_(bar)"])
    }

    func testUnderscoresInsideAURLStayPartOfIt() {
        XCTAssertEqual(found("go https://x.com/a_b_c now").map(\.text), ["https://x.com/a_b_c"])
    }

    func testNoEmailIsFoundInsideAnSshURL() {
        XCTAssertTrue(TranscriptLinkPolicy.detect(in: "clone ssh://git@github.com/x/y.git").isEmpty)
    }

    func testNothingIsDetectedInFileOrJavascriptText() {
        XCTAssertTrue(TranscriptLinkPolicy.detect(in: "open file:///etc/passwd").isEmpty)
        XCTAssertTrue(TranscriptLinkPolicy.detect(in: "run javascript:alert(1)").isEmpty)
        XCTAssertTrue(TranscriptLinkPolicy.detect(in: "plain words, no links.").isEmpty)
    }

    func testAnEmailInsideADetectedURLIsNotALinkOfItsOwn() {
        let hits = found("https://example.com/?u=a@b.com")
        XCTAssertEqual(hits.count, 1)
        XCTAssertEqual(hits.first?.target, "https://example.com/?u=a@b.com")
    }

    func testDetectionsComeInTextOrder() {
        let hits = found("a@b.com then https://c.example/d")
        XCTAssertEqual(hits.map(\.target), ["mailto:a@b.com", "https://c.example/d"])
    }

    func testRangesAreUTF16WithEmojiAndCombiningMarksBeforeTheLink() {
        let text = "caf\u{65}\u{301} \u{1F600} https://example.com/x"
        let ns = text as NSString
        let hits = TranscriptLinkPolicy.detect(in: text)
        XCTAssertEqual(hits.count, 1)
        XCTAssertEqual(hits.first?.range, ns.range(of: "https://example.com/x"))
        XCTAssertGreaterThan(ns.length, text.count, "the fixture must have a character wider than one UTF-16 unit")
    }

    // MARK: mismatch

    func testURLTextNamingAnotherHostThanTheTargetIsAMismatch() {
        XCTAssertTrue(mismatch("https://github.com/x", "https://evil.example/x"))
    }

    func testSameHostWithADifferentPathIsNotAMismatch() {
        XCTAssertFalse(mismatch("https://github.com/x", "https://github.com/y"))
        XCTAssertFalse(mismatch("https://github.com/x", "https://github.com/x"))
    }

    func testHostComparisonIgnoresCaseAndALeadingWww() {
        XCTAssertFalse(mismatch("https://GitHub.com/x", "https://github.com/x"))
        XCTAssertFalse(mismatch("https://www.github.com/x", "https://github.com/x"))
        XCTAssertFalse(mismatch("https://github.com/x", "https://www.github.com/x"))
        XCTAssertFalse(mismatch("www.github.com", "https://github.com/"))
    }

    func testBareHostTextIsAClaimToo() {
        XCTAssertTrue(mismatch("github.com", "https://evil.example/"))
        XCTAssertFalse(mismatch("github.com", "https://github.com/"))
        XCTAssertTrue(mismatch("github.com/o/r", "https://evil.example/o/r"))
    }

    func testFileNamesAndPlainWordsAreNotClaims() {
        XCTAssertFalse(mismatch("README.md", "https://github.com/o/r/blob/main/README.md"))
        XCTAssertFalse(mismatch("main.rs", "https://evil.example/"))
        XCTAssertFalse(mismatch("the PR", "https://github.com/o/r/pull/1"))
        XCTAssertFalse(mismatch("click here", "https://evil.example/"))
        XCTAssertFalse(mismatch("", "https://evil.example/"))
    }

    func testEmailTextNamingAnotherAddressThanTheMailtoTargetIsAMismatch() {
        XCTAssertTrue(mismatch("ops@example.com", "mailto:other@example.com"))
        XCTAssertFalse(mismatch("ops@example.com", "mailto:ops@example.com"))
        XCTAssertFalse(mismatch("OPS@Example.com", "mailto:ops@example.com"))
    }

    func testEmailTextWithAWebTargetIsAMismatch() {
        XCTAssertTrue(mismatch("ops@example.com", "https://example.com/"))
    }

    func testURLTextWithAMailtoTargetIsAMismatch() {
        XCTAssertTrue(mismatch("https://github.com/x", "mailto:ops@example.com"))
    }

    func testInternationalHostTextMatchesItsPunycodeTarget() {
        XCTAssertFalse(mismatch("bücher.example", "https://xn--bcher-kva.example/"))
        XCTAssertFalse(mismatch("bücher.com", "https://xn--bcher-kva.com/"))
        XCTAssertTrue(mismatch("bücher.com", "https://evil.example/"))
    }

    // MARK: displayHost

    func testMixedScriptHostIsShownAsPunycode() {
        XCTAssertEqual(TranscriptLinkPolicy.displayHost("\u{0430}pple.com"), "xn--pple-43d.com")
    }

    func testGreekLookalikeInALatinHostIsShownAsPunycode() {
        let shown = TranscriptLinkPolicy.displayHost("g\u{03BF}ogle.com")
        XCTAssertTrue(shown.hasPrefix("xn--"), shown)
        XCTAssertTrue(shown.unicodeScalars.allSatisfy(\.isASCII), shown)
    }

    func testAllLatinHostIsUnchanged() {
        XCTAssertEqual(TranscriptLinkPolicy.displayHost("apple.com"), "apple.com")
        XCTAssertEqual(TranscriptLinkPolicy.displayHost("www.github.com"), "www.github.com")
    }

    func testSingleScriptUnicodeHostStaysUnicode() {
        XCTAssertEqual(TranscriptLinkPolicy.displayHost("bücher.example"), "bücher.example")
        XCTAssertEqual(TranscriptLinkPolicy.displayHost("пример.com"), "пример.com")
    }

    func testPunycodeInputThatDecodesToMixedScriptStaysPunycode() {
        XCTAssertEqual(TranscriptLinkPolicy.displayHost("xn--pple-43d.com"), "xn--pple-43d.com")
    }

    func testPunycodeInputThatDecodesToASingleScriptIsShownAsUnicode() {
        XCTAssertEqual(TranscriptLinkPolicy.displayHost("xn--bcher-kva.example"), "bücher.example")
    }

    // MARK: displayTarget

    func testDisplayTargetOfAWebURLMarksTheHost() throws {
        let target = TranscriptLinkPolicy.displayTarget(url("https://github.com/o/r/pull/1"))
        XCTAssertEqual(target.text, "https://github.com/o/r/pull/1")
        let range = try XCTUnwrap(target.hostRange)
        XCTAssertEqual((target.text as NSString).substring(with: range), "github.com")
    }

    func testDisplayTargetHostRangeExcludesThePort() throws {
        let target = TranscriptLinkPolicy.displayTarget(url("https://example.com:8443/x"))
        let range = try XCTUnwrap(target.hostRange)
        XCTAssertEqual((target.text as NSString).substring(with: range), "example.com")
    }

    func testDisplayTargetOfAMixedScriptHostShowsPunycodeAndMarksIt() throws {
        let target = TranscriptLinkPolicy.displayTarget(url("https://xn--pple-43d.com/login"))
        XCTAssertEqual(target.text, "https://xn--pple-43d.com/login")
        let range = try XCTUnwrap(target.hostRange)
        XCTAssertEqual((target.text as NSString).substring(with: range), "xn--pple-43d.com")
    }

    func testDisplayTargetOfMailtoMarksTheAddressDomain() throws {
        let target = TranscriptLinkPolicy.displayTarget(url("mailto:ops@example.com"))
        XCTAssertEqual(target.text, "mailto:ops@example.com")
        let range = try XCTUnwrap(target.hostRange)
        XCTAssertEqual((target.text as NSString).substring(with: range), "example.com")

        let withQuery = TranscriptLinkPolicy.displayTarget(url("mailto:ops@example.com?subject=Hi"))
        let r2 = try XCTUnwrap(withQuery.hostRange)
        XCTAssertEqual((withQuery.text as NSString).substring(with: r2), "example.com")
    }

    // MARK: Punycode

    func testPunycodeEncodesKnownVectors() {
        XCTAssertEqual(Punycode.encode("bücher"), "bcher-kva")
        XCTAssertEqual(Punycode.encode("münchen"), "mnchen-3ya")
        XCTAssertEqual(Punycode.encode("ü"), "tda")
        XCTAssertEqual(Punycode.encode("\u{0430}pple"), "pple-43d")
    }

    func testPunycodeDecodesKnownVectors() {
        XCTAssertEqual(Punycode.decode("bcher-kva"), "bücher")
        XCTAssertEqual(Punycode.decode("mnchen-3ya"), "münchen")
        XCTAssertEqual(Punycode.decode("tda"), "ü")
        XCTAssertEqual(Punycode.decode("pple-43d"), "\u{0430}pple")
    }

    func testPunycodeRoundTrips() throws {
        for word in ["bücher", "münchen", "правда", "日本語", "\u{0430}pple", "a-b-ü", "😀emoji"] {
            let encoded = try XCTUnwrap(Punycode.encode(word), word)
            XCTAssertTrue(encoded.unicodeScalars.allSatisfy(\.isASCII), "\(word) encoded to non-ASCII \(encoded)")
            XCTAssertEqual(Punycode.decode(encoded), word, "round trip of \(word)")
        }
    }

    func testPunycodeDecodeRejectsGarbage() {
        XCTAssertNil(Punycode.decode("!!!"))
        XCTAssertNil(Punycode.decode("ab cd"))
    }
}

// MARK: - Fixup contract: adversarial input, host claims, userinfo, display text
//
// Contract added by the PR #624 fixup (red phase; some of this references API that does not exist yet):
//
//  - `detect(in:)` is linear in the input and bounded: a bare URL candidate longer than
//    `maxURLLength` (characters after `scheme://`, measured before trailing punctuation is trimmed) is
//    not linked at all, no truncated link either; at most `maxLinksPerText` links come back; the same
//    text detected again is cheap. 50,000 characters of closing brackets or punctuation must not take
//    seconds.
//  - `mismatch(visibleText:target:)` reads every word of the link text, not only a text that is one
//    word, and is true if ANY word names a host (or address) other than the target's. Host comparison is
//    exact (modulo case, a trailing dot, one leading `www.`), never "contains". Link text is normalised
//    (NFKC, ideographic and half-width full stops read as `.`) before it is read.
//  - A web target with userinfo (`https://github.com@evil.example/`, or a backslash form) is never
//    auto-linked, and is always a mismatch when it reaches the sheet.
//  - Anything shown to the operator goes through `displayText`: bidi controls, format characters and
//    control characters become U+FFFD. A target containing one is not a link.
//  - A mailto target's full recipient set (address list, cc, bcc) must equal the visible address.
//  - `isLocalOrIPLiteral(target:)` identifies loopback names and IP-literal hosts (a separate sheet);
//    plain link text pointing at one is not a text mismatch.

// MARK: Linear time, bounded

final class TranscriptLinkAdversarialTests: XCTestCase {

    private let maxURL = TranscriptLinkPolicy.maxURLLength

    override func setUp() {
        super.setUp()
        TranscriptLinkPolicy.resetDetection()
    }

    /// Texts that made the email detector quadratic: a `://` followed by addresses with nothing between them
    /// (each rejected one used to walk back to the start of the run), and addresses whose local part is over
    /// 254 characters separated by `!` (rejected ones never counted toward the link cap).
    static let hostileEmailTexts: [(name: String, make: (Int) -> String)] = [
        ("https:// then addresses with no space", { "https://x.com/" + String(repeating: "a@b.co,", count: $0 / 7) }),
        ("x:// then addresses with no space", { "x://" + String(repeating: "a@b.co,", count: $0 / 7) }),
        ("over-long local parts separated by !", { String(repeating: String(repeating: "a", count: 300) + "@b.co!", count: $0 / 306) }),
    ]

    /// Wall-clock seconds for one `detect` call, plus what it found.
    private func timedDetect(_ text: String) -> (seconds: Double, links: [TranscriptLinkPolicy.Detected]) {
        let start = CFAbsoluteTimeGetCurrent()
        let links = TranscriptLinkPolicy.detect(in: text)
        return (CFAbsoluteTimeGetCurrent() - start, links)
    }

    /// Detection of `text` finishes in under a second and yields no link, or only short ones.
    private func assertFastAndBounded(_ name: String, _ text: String,
                                      file: StaticString = #filePath, line: UInt = #line) {
        let result = timedDetect(text)
        XCTAssertLessThan(result.seconds, 1.0, "\(name): detect took \(result.seconds)s", file: file, line: line)
        for link in result.links {
            XCTAssertLessThanOrEqual(link.range.length, maxURL + 10,
                                     "\(name): link of \(link.range.length) UTF-16 units", file: file, line: line)
        }
    }

    func testFiftyThousandClosingBracketsAfterAURLDoNotStallDetection() {
        for closer in [")", "]", "}"] {
            assertFastAndBounded("closer \(closer)", "https://x.com/" + String(repeating: closer, count: 50_000))
        }
    }

    func testFiftyThousandClosersAfterAnOpenerDoNotStallDetection() {
        assertFastAndBounded("( then )", "https://x.com/(" + String(repeating: ")", count: 50_000))
        assertFastAndBounded("[ then ]", "https://x.com/[" + String(repeating: "]", count: 50_000))
        assertFastAndBounded("{ then }", "https://x.com/{" + String(repeating: "}", count: 50_000))
    }

    func testFiftyThousandTrailingPunctuationCharactersDoNotStallDetection() {
        for p in [".", ",", "'", "*", "_", "!", "?", ";", ":"] {
            assertFastAndBounded("punctuation \(p)", "https://x.com/" + String(repeating: p, count: 50_000))
        }
    }

    func testAnOverLongURLIsNotLinkedAtAll() {
        let text = "https://" + String(repeating: "a", count: 50_000)
        let result = timedDetect(text)
        XCTAssertLessThan(result.seconds, 1.0)
        XCTAssertTrue(result.links.isEmpty, "an over-long URL must not be linked, not even truncated")
    }

    func testOverLongURLsOfPunctuationAreNotLinkedAtAll() {
        for filler in [")", "."] {
            let result = timedDetect("see https://x.com/" + String(repeating: filler, count: 50_000) + " ok")
            XCTAssertTrue(result.links.isEmpty, "a \(filler) run past the limit must not leave a truncated link")
        }
    }

    func testAnEmailShapedWallOfLettersDoesNotStallDetection() {
        assertFastAndBounded("a@bbbb", "a@" + String(repeating: "b", count: 50_000))
    }

    func testRepeatedDotLabelsDoNotStallDetection() {
        assertFastAndBounded("a.a.a.", String(repeating: "a.", count: 25_000))
        assertFastAndBounded("x@a.a.a.", "x@" + String(repeating: "a.", count: 25_000))
    }

    func testSevenThousandAdjacentSchemesDoNotStallDetection() {
        assertFastAndBounded("http://http://...", String(repeating: "http://", count: 7_000))
    }

    func testManyLinksAreCappedAtMaxLinksPerText() {
        let text = String(repeating: "https://a.b/ ", count: 5_000)
        let result = timedDetect(text)
        XCTAssertLessThan(result.seconds, 1.0)
        XCTAssertEqual(result.links.count, TranscriptLinkPolicy.maxLinksPerText)
    }

    func testAURLOfExactlyMaxURLLengthCharactersAfterTheSchemeIsLinked() {
        let rest = "x.com/" + String(repeating: "a", count: maxURL - "x.com/".count)
        XCTAssertEqual(rest.count, maxURL)
        let text = "go https://" + rest + " now"
        let hits = TranscriptLinkPolicy.detect(in: text)
        XCTAssertEqual(hits.count, 1)
        XCTAssertEqual(hits.first?.target, "https://" + rest)
    }

    func testAURLOneCharacterOverMaxURLLengthIsNotLinked() {
        let rest = "x.com/" + String(repeating: "a", count: maxURL + 1 - "x.com/".count)
        XCTAssertEqual(rest.count, maxURL + 1)
        XCTAssertTrue(TranscriptLinkPolicy.detect(in: "go https://" + rest + " now").isEmpty)
    }

    func testHostileEmailTextsAreDetectedInAFractionOfASecondAtEverySize() {
        for (name, make) in Self.hostileEmailTexts {
            for size in [8_000, 32_000, 128_000] {
                TranscriptLinkPolicy.resetDetection()
                let text = make(size)
                let result = timedDetect(text)
                XCTAssertLessThan(result.seconds, 0.25, "\(name) at \(size): detect took \(result.seconds)s")
                XCTAssertTrue(result.links.isEmpty, "\(name) at \(size): nothing here is a link")
                let work = TranscriptLinkPolicy.detectionWork
                XCTAssertEqual(work.scans, 1, "\(name) at \(size)")
                XCTAssertLessThanOrEqual(work.units, 8 * text.utf16.count, "\(name) at \(size): \(work.units) units examined")
            }
        }
    }

    func testDetectionTimeGrowsLinearlyNotQuadratically() {
        var growth: [(name: String, make: (Int) -> String)] = [("closing brackets", { "https://x.com/" + String(repeating: ")", count: $0) })]
        growth += Self.hostileEmailTexts
        for (name, make) in growth {
            func best(_ n: Int) -> Double {
                let text = make(n)
                // Cleared each time: a repeat would be a cache hit, not a scan.
                return (0..<3).map { _ -> Double in TranscriptLinkPolicy.resetDetection(); return timedDetect(text).seconds }.min() ?? .infinity
            }
            let small = best(20_000)
            let large = best(160_000)
            XCTAssertLessThan(large, 16 * small + 0.05, "\(name): 20k took \(small)s, 160k took \(large)s: not linear")
            XCTAssertLessThan(large, 2.0, "\(name): 160k took \(large)s")
        }
    }

    // MARK: Run length and candidate caps

    func testARunOfExactlyMaxRunLengthIsExaminedAndOneLongerIsNot() {
        let limit = TranscriptLinkPolicy.maxRunLength
        let inside = "a@b.co" + String(repeating: "!", count: limit - 6)
        XCTAssertEqual(inside.utf16.count, limit)
        XCTAssertEqual(TranscriptLinkPolicy.detect(in: inside).map(\.target), ["mailto:a@b.co"])
        XCTAssertTrue(TranscriptLinkPolicy.detect(in: inside + "!").isEmpty, "a run one over the limit is not examined at all")
        XCTAssertEqual(TranscriptLinkPolicy.detect(in: "ok a@b.co " + inside + "! then c@d.org").map(\.target),
                       ["mailto:a@b.co", "mailto:c@d.org"], "the text around a run too long to examine is still read")
    }

    func testALinkInsideARunOverTheLimitIsNotLinkedEvenWhereAQuoteEndsIt() {
        let filler = String(repeating: "x", count: TranscriptLinkPolicy.maxRunLength)
        XCTAssertTrue(TranscriptLinkPolicy.detect(in: "https://x.com/a\"" + filler).isEmpty)
        XCTAssertTrue(TranscriptLinkPolicy.detect(in: filler + "\"https://x.com/a ").isEmpty)
        XCTAssertEqual(TranscriptLinkPolicy.detect(in: filler + " https://x.com/a ").count, 1, "a space ends the run")
    }

    func testRejectedEmailCandidatesCountTowardTheCandidateCap() {
        let cap = TranscriptLinkPolicy.maxCandidatesPerText
        func text(rejected: Int) -> String { String(repeating: "x://q,a@b.co ", count: rejected) + "real@example.com" }
        XCTAssertEqual(TranscriptLinkPolicy.detect(in: text(rejected: cap - 1)).map(\.target), ["mailto:real@example.com"])
        XCTAssertTrue(TranscriptLinkPolicy.detect(in: text(rejected: cap)).isEmpty, "the \(cap + 1)th candidate is not examined")
    }

    func testRejectedURLCandidatesCountTowardTheCandidateCap() {
        let cap = TranscriptLinkPolicy.maxCandidatesPerText
        func text(rejected: Int) -> String { String(repeating: "https://a@b.co/ ", count: rejected) + "https://real.example/" }
        XCTAssertEqual(TranscriptLinkPolicy.detect(in: text(rejected: cap - 1)).map(\.target), ["https://real.example/"])
        XCTAssertTrue(TranscriptLinkPolicy.detect(in: text(rejected: cap)).isEmpty, "the \(cap + 1)th candidate is not examined")
    }

    func testTheLinkCapKeepsTheFirstLinksInOrderWhateverTheirKind() {
        var text = ""
        for i in 0..<300 { text += i % 2 == 0 ? "https://a.example/\(i) " : "m\(i)@example.com " }
        let links = TranscriptLinkPolicy.detect(in: text)
        XCTAssertEqual(links.count, TranscriptLinkPolicy.maxLinksPerText)
        XCTAssertEqual(links.map(\.range.location), links.map(\.range.location).sorted())
        XCTAssertEqual(links.last?.target, "mailto:m199@example.com", "the first 200 links of the text, URLs and addresses alike")
    }

    func testDetectingTheSameLargeTextRepeatedlyIsCheap() {
        let paragraph = "Some prose, see https://example.com/page_one and (https://en.wikipedia.org/wiki/Foo_(bar)), "
            + "mail ops@example.com. Also file README.md and version 1.2.3 here. "
        var text = ""
        while text.utf8.count < 200_000 { text += paragraph }
        let start = CFAbsoluteTimeGetCurrent()
        var total = 0
        for _ in 0..<50 { total += TranscriptLinkPolicy.detect(in: text).count }
        let elapsed = CFAbsoluteTimeGetCurrent() - start
        XCTAssertGreaterThan(total, 0)
        XCTAssertLessThan(elapsed, 1.0, "50 detections of one 200 KB text took \(elapsed)s")
    }

    func testRepeatedDetectionReturnsTheSameLinks() {
        let text = "a https://example.com/x b ops@example.com c"
        let first = TranscriptLinkPolicy.detect(in: text)
        let second = TranscriptLinkPolicy.detect(in: text)
        XCTAssertEqual(first.map(\.target), second.map(\.target))
        XCTAssertEqual(first.map(\.range), second.map(\.range))
    }

    func testOrdinaryPunctuationHandlingIsUnchanged() {
        func texts(_ s: String) -> [String] {
            let ns = s as NSString
            return TranscriptLinkPolicy.detect(in: s).map { ns.substring(with: $0.range) }
        }
        XCTAssertEqual(texts("See https://en.wikipedia.org/wiki/Foo_(bar) now"), ["https://en.wikipedia.org/wiki/Foo_(bar)"])
        XCTAssertEqual(texts("(see https://x.com/a)"), ["https://x.com/a"])
        XCTAssertEqual(texts("a https://x.com/a.,;:!? b"), ["https://x.com/a"])
    }
}

// MARK: Host claims, userinfo, look-alikes, display text

final class TranscriptLinkHostGuardTests: XCTestCase {

    private func mismatch(_ visible: String, _ target: String) -> Bool {
        TranscriptLinkPolicy.mismatch(visibleText: visible, target: target)
    }

    private func assertMismatch(_ visible: String, _ target: String,
                                file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(mismatch(visible, target), "\(visible.debugDescription) -> \(target) should be a mismatch",
                      file: file, line: line)
    }

    private func assertNoMismatch(_ visible: String, _ target: String,
                                  file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertFalse(mismatch(visible, target), "\(visible.debugDescription) -> \(target) should be fine",
                       file: file, line: line)
    }

    private func detectedTargets(_ text: String) -> [String] {
        TranscriptLinkPolicy.detect(in: text).map(\.target)
    }

    // MARK: Host inside multi-word link text

    func testAHostNamedInsideASentenceIsAClaim() {
        assertMismatch("Sign in at github.com", "https://evil.example/")
        assertMismatch("github.com login", "https://evil.example/")
        assertMismatch("Sign in at github.com", "https://evil.example/login")
    }

    func testAnyOfSeveralHostsDifferingFromTheTargetIsAMismatch() {
        assertMismatch("github.com and evil.example", "https://github.com/")
        assertMismatch("evil.example or github.com", "https://github.com/")
    }

    func testASentenceNamingOnlyTheRealHostIsFine() {
        assertNoMismatch("Sign in at github.com", "https://github.com/login")
        assertNoMismatch("Sign in at github.com, then go", "https://github.com/")
        assertNoMismatch("see (github.com)", "https://github.com/")
    }

    func testSentencesOfPlainWordsAndFileNamesAreNotClaims() {
        assertNoMismatch("click here", "https://evil.example/")
        assertNoMismatch("open README.md please", "https://evil.example/")
        assertNoMismatch("e.g. this", "https://evil.example/")
        assertNoMismatch("version 1.2.3", "https://evil.example/")
    }

    func testAnEmailAddressInsideASentenceIsStillAClaim() {
        assertMismatch("write to ops@example.com now", "mailto:evil@x.com")
        assertNoMismatch("write to ops@example.com now", "mailto:ops@example.com")
    }

    // MARK: Userinfo

    func testAURLWithUserinfoIsNotAutoLinked() {
        for text in ["go to https://github.com@evil.example/ now",
                     "https://user:pw@example.com/",
                     "go to https://github.com\\@evil.example/ now",
                     "http://a@b.com"] {
            XCTAssertTrue(TranscriptLinkPolicy.detect(in: text).isEmpty, "\(text.debugDescription) must not be linked")
        }
    }

    func testAnAtSignInThePathOrQueryDoesNotStopLinking() {
        XCTAssertEqual(detectedTargets("see https://example.com/@me ok"), ["https://example.com/@me"])
        XCTAssertEqual(detectedTargets("see https://example.com/?u=a@b.com ok"), ["https://example.com/?u=a@b.com"])
    }

    func testUserinfoHostIsTheRealHostAfterTheLastAt() {
        XCTAssertEqual(TranscriptLinkPolicy.userinfoHost(inTarget: "https://github.com@evil.example/"), "evil.example")
        XCTAssertEqual(TranscriptLinkPolicy.userinfoHost(inTarget: "https://user:pw@Example.com:8443/x"), "example.com")
        XCTAssertEqual(TranscriptLinkPolicy.userinfoHost(inTarget: "https://github.com\\@evil.example/"), "evil.example")
    }

    func testUserinfoHostIsNilWithoutUserinfoInTheAuthority() {
        XCTAssertNil(TranscriptLinkPolicy.userinfoHost(inTarget: "https://example.com/@me"))
        XCTAssertNil(TranscriptLinkPolicy.userinfoHost(inTarget: "https://example.com/?u=a@b.com"))
        XCTAssertNil(TranscriptLinkPolicy.userinfoHost(inTarget: "https://example.com/"))
        XCTAssertNil(TranscriptLinkPolicy.userinfoHost(inTarget: "mailto:a@b.com"))
    }

    func testATargetWithUserinfoIsAMismatchEvenWhenTheRealHostIsNamed() {
        assertMismatch("https://github.com@evil.example/", "https://evil.example/")
        assertMismatch("click here", "https://github.com@evil.example/")
        assertNoMismatch("github.com", "https://github.com/")
    }

    // MARK: Look-alike dots

    func testLookAlikeFullStopsInTextAreReadAsDots() {
        let target = "https://evil.example/"
        assertMismatch("github\u{FF0E}com", target)      // fullwidth full stop
        assertMismatch("github\u{3002}com", target)      // ideographic full stop
        assertMismatch("github\u{FF61}com", target)      // halfwidth ideographic full stop
        assertMismatch("github\u{2024}com", target)      // one dot leader
        assertMismatch("github.com\u{2026}", target)     // horizontal ellipsis
        assertMismatch("www\u{FF0E}github\u{FF0E}com", target)
    }

    func testLookAlikeDotsNamingTheRealHostAreNotAMismatch() {
        assertNoMismatch("github\u{FF0E}com", "https://github.com/")
        assertNoMismatch("github\u{3002}com", "https://github.com/")
    }

    // MARK: Host comparison is exact

    func testNearMissHostsAreMismatches() {
        assertMismatch("github.com", "https://github.com.evil.example/")
        assertMismatch("github.com", "https://evil.example/github.com")
        assertMismatch("github.com", "https://notgithub.com/")
        assertMismatch("github.com", "https://github.com.evil.example")
        assertMismatch("github.com", "https://evilgithub.com/")
        assertMismatch("docs.github.com", "https://github.com/")
        assertMismatch("github.com", "https://docs.github.com/")
        assertMismatch("github.com", "https://github.co/")
        assertMismatch("github.com:8443/x", "https://github.com.evil.example/")
    }

    func testSameHostSpelledDifferentlyIsNotAMismatch() {
        assertNoMismatch("GitHub.COM", "https://github.com/")
        assertNoMismatch("github.com.", "https://github.com/")
        assertNoMismatch("github.com", "https://github.com./")
        assertNoMismatch("www.github.com", "https://github.com/")
        assertNoMismatch("github.com", "https://www.github.com/")
        assertNoMismatch("https://GITHUB.com/x", "https://github.com/y")
    }

    func testOnlyOneLeadingWwwIsIgnored() {
        assertMismatch("github.com", "https://www.www.github.com/")
        assertMismatch("github.com", "https://awww.github.com/")
        assertMismatch("www.evil.example", "https://github.com/")
    }

    // MARK: displayText

    func testDisplayTextReplacesBidiControlsWithTheVisiblePlaceholder() {
        XCTAssertEqual(TranscriptLinkPolicy.displayText("a\u{202E}b"), "a\u{FFFD}b")
        let bidi: [UInt32] = Array(0x202A...0x202E) + Array(0x2066...0x2069) + [0x061C, 0x200E, 0x200F]
        for value in bidi {
            let shown = TranscriptLinkPolicy.displayText("a" + String(Unicode.Scalar(value)!) + "b")
            XCTAssertEqual(shown, "a\u{FFFD}b", "U+\(String(value, radix: 16, uppercase: true)) must be replaced")
        }
    }

    func testDisplayTextReplacesInvisibleFormatCharacters() {
        for value: UInt32 in [0x200B, 0x200C, 0x200D, 0x2060, 0xFEFF, 0x00AD, 0x061C] {
            let shown = TranscriptLinkPolicy.displayText("a" + String(Unicode.Scalar(value)!) + "b")
            XCTAssertEqual(shown, "a\u{FFFD}b", "U+\(String(value, radix: 16, uppercase: true)) must be replaced")
        }
    }

    func testDisplayTextReplacesControlCharacters() {
        XCTAssertEqual(TranscriptLinkPolicy.displayText("a\u{0007}b"), "a\u{FFFD}b")
        XCTAssertEqual(TranscriptLinkPolicy.displayText("a\u{0000}b"), "a\u{FFFD}b")
    }

    func testDisplayTextLeavesOrdinaryTextAlone() {
        for s in ["plain text 123", "https://example.com/a?b=c#d", "caf\u{00E9} cafe\u{0301}", "\u{1F600}", "日本語のテキスト", ""] {
            XCTAssertEqual(TranscriptLinkPolicy.displayText(s), s)
        }
    }

    func testDisplayTextNeverContainsABidiControl() {
        let nasty = "x\u{202A}\u{202B}\u{202C}\u{202D}\u{202E}\u{2066}\u{2067}\u{2068}\u{2069}\u{061C}\u{200E}\u{200F}y"
        let shown = TranscriptLinkPolicy.displayText(nasty)
        let bidi: Set<UInt32> = Set(0x202A...0x202E).union(0x2066...0x2069).union([0x061C, 0x200E, 0x200F])
        XCTAssertFalse(shown.unicodeScalars.contains { bidi.contains($0.value) })
        XCTAssertTrue(shown.hasPrefix("x") && shown.hasSuffix("y"))
    }

    func testATargetContainingAnInvisibleFormatCharacterIsText() {
        for value: UInt32 in [0x061C, 0x2060, 0xFEFF, 0x00AD] {
            let target = "https://example.com/" + String(Unicode.Scalar(value)!) + "x"
            XCTAssertEqual(TranscriptLinkPolicy.disposition(for: target), .ignore,
                           "U+\(String(value, radix: 16, uppercase: true)) in a target must make it text")
        }
    }

    // MARK: mailto recipient set

    func testMailtoWithExtraRecipientsDoesNotMatchTheVisibleAddress() {
        assertMismatch("ops@example.com", "mailto:ops@example.com,evil@x.com")
        assertMismatch("ops@example.com", "mailto:ops@example.com?bcc=evil@x.com")
        assertMismatch("ops@example.com", "mailto:ops@example.com?cc=evil@x.com")
    }

    func testMailtoWithOnlyHarmlessFieldsOrDifferentCaseMatchesTheVisibleAddress() {
        assertNoMismatch("ops@example.com", "mailto:ops@example.com?subject=Hi&body=yo")
        assertNoMismatch("ops@example.com", "mailto:OPS@example.com")
    }

    // MARK: Loopback and IP literals

    func testLoopbackNamesAndIPLiteralsAreLocalOrIPLiterals() {
        for target in ["http://127.0.0.1/", "https://localhost:3000/x", "http://[::1]/", "http://0x7f.1/",
                       "http://2130706433/", "https://192.168.1.1/", "https://app.localhost/"] {
            XCTAssertTrue(TranscriptLinkPolicy.isLocalOrIPLiteral(target: target), target)
        }
    }

    func testOrdinaryHostsAndMailtoAreNotLocalOrIPLiterals() {
        for target in ["https://example.com/", "https://127.0.0.1.example.com/", "https://localhost.example.com/",
                       "mailto:a@b.com"] {
            XCTAssertFalse(TranscriptLinkPolicy.isLocalOrIPLiteral(target: target), target)
        }
    }

    func testPlainLinkTextToALoopbackTargetIsNotATextMismatch() {
        assertNoMismatch("click", "http://127.0.0.1/")
    }
}

// MARK: Streaming: a text that extends one scanned before

/// A reply streams in: its text changes on every chunk and detection runs again each time. A text that extends
/// one scanned before is scanned from the start of that text's last whitespace-free run, and the result is the
/// same as a scan of the whole.
final class TranscriptLinkStreamingTests: XCTestCase {

    override func setUp() {
        super.setUp()
        TranscriptLinkPolicy.resetDetection()
    }

    /// The text cut into `count` growing prefixes (at scalar boundaries), the last being the whole text.
    private func prefixes(of text: String, count: Int) -> [String] {
        let scalars = Array(text.unicodeScalars)
        return (1...count).map { String(String.UnicodeScalarView(scalars[0..<(scalars.count * $0 / count)])) }
    }

    private func assertStreamingMatchesAWholeScan(_ name: String, _ text: String, chunks: Int,
                                                  file: StaticString = #filePath, line: UInt = #line) {
        TranscriptLinkPolicy.resetDetection()
        for (index, prefix) in prefixes(of: text, count: chunks).enumerated() {
            let streamed = TranscriptLinkPolicy.detect(in: prefix)
            let whole = TranscriptLinkPolicy.detectWholeText(prefix)
            XCTAssertEqual(streamed.map(\.range), whole.map(\.range), "\(name), chunk \(index + 1) of \(chunks): ranges", file: file, line: line)
            XCTAssertEqual(streamed.map(\.target), whole.map(\.target), "\(name), chunk \(index + 1) of \(chunks): targets", file: file, line: line)
            if streamed.map(\.range) != whole.map(\.range) { return }
        }
    }

    private var corpus: [(name: String, text: String)] {
        var prose = "", emails = "", rejectedEmails = "", rejectedURLs = ""
        for i in 0..<400 { prose += "Some prose, see https://example.com/page_\(i) and mail ops\(i)@example.com. " }
        for i in 0..<1500 { emails += "ops\(i)@example.com " }
        for _ in 0..<1200 { rejectedEmails += "x://q,a@b.co " }
        rejectedEmails += "real@example.com"
        for _ in 0..<1200 { rejectedURLs += "https://a@b.co/ " }
        rejectedURLs += "https://real.example/"
        return Self.hostile(24_000) + [
            ("prose past the link cap", prose),
            ("addresses past the link cap", emails),
            ("rejected addresses past the candidate cap", rejectedEmails),
            ("rejected URLs past the candidate cap", rejectedURLs),
            ("Unicode white space", String(repeating: "see\u{A0}https://x.com/a\u{3000}ops@x.org\u{2028}(https://y.com/b)\u{2029}z@w.io\u{2003}", count: 120)),
            ("a long run between short ones",
             "start https://a.example/1 " + String(repeating: "https://x.com/", count: 3_000) + " tail https://end.example/ ok@x.org"),
            ("a long run of addresses that ends", "go " + String(repeating: "a@b.co,", count: 5_000) + " then c@d.org https://e.example/"),
            ("addresses after a scheme in the same run", "see https://x.com/q?a=b@c.co and d@e.org then x://f@g.io h@i.net"),
        ]
    }

    private static func hostile(_ size: Int) -> [(name: String, text: String)] {
        TranscriptLinkAdversarialTests.hostileEmailTexts.map { ($0.name, $0.make(size)) }
    }

    func testStreamingGivesTheSameLinksAsScanningTheWholeTextAtEveryChunk() {
        for (name, text) in corpus {
            for chunks in [5, 40] { assertStreamingMatchesAWholeScan(name, text, chunks: chunks) }
        }
    }

    func testStreamingOneCharacterAtATimeGivesTheSameLinks() {
        let text = "see https://example.com/a_(b) and ops@example.com, x://y@z.io https://u@v.example/ then a long "
            + String(repeating: "q", count: 300) + " end https://end.example/x. ok@x.org"
        TranscriptLinkPolicy.resetDetection()
        var streamed = ""
        for scalar in text.unicodeScalars {
            streamed.unicodeScalars.append(scalar)
            let a = TranscriptLinkPolicy.detect(in: streamed)
            let b = TranscriptLinkPolicy.detectWholeText(streamed)
            XCTAssertEqual(a.map(\.range), b.map(\.range), "after \(streamed.unicodeScalars.count) characters")
            XCTAssertEqual(a.map(\.target), b.map(\.target), "after \(streamed.unicodeScalars.count) characters")
        }
    }

    func testStreamingRandomFragmentsGivesTheSameLinksAsAWholeScan() {
        struct Generator: RandomNumberGenerator {
            var state: UInt64
            mutating func next() -> UInt64 { state = state &* 6364136223846793005 &+ 1442695040888963407; return state }
        }
        let fragments = ["http://", "https://", "a@b.co", "x@y.org", " ", " ", "\n", "\u{3000}", ",", ")", "(", "<", "\"", "word", "://",
                         "@", ".", "a", "é", "😀", "\u{2028}", "\u{0B}", "\u{85}", "https://x.com/p", "mail@example.com", "!", "-",
                         "github.com", "\t", String(repeating: "a", count: 300), "foo@bar.", "(https://en.wikipedia.org/wiki/A_(b))"]
        for seed in 1...25 {
            var random = Generator(state: UInt64(seed) &* 0x9E37_79B9_7F4A_7C15 | 1)
            let noSpaces = seed % 3 == 0
            let pool = noSpaces ? fragments.filter { ![" ", "\n", "\u{3000}", "\u{2028}", "\t"].contains($0) } : fragments
            TranscriptLinkPolicy.resetDetection()
            var text = ""
            while text.utf16.count < 6_000 {
                for _ in 0..<Int.random(in: 1...80, using: &random) { text += pool.randomElement(using: &random) ?? "" }
                let a = TranscriptLinkPolicy.detect(in: text)
                let b = TranscriptLinkPolicy.detectWholeText(text)
                if a.map(\.range) != b.map(\.range) || a.map(\.target) != b.map(\.target) {
                    return XCTFail("seed \(seed), \(text.utf16.count) UTF-16 units: streamed \(a.count) links, a whole scan \(b.count)")
                }
            }
        }
    }

    func testAHostileTextAppendedIn200ChunksIsScannedInWorkLinearInItsFinalLength() {
        for (name, text) in Self.hostile(128_000) {
            TranscriptLinkPolicy.resetDetection()
            let started = CFAbsoluteTimeGetCurrent()
            for prefix in prefixes(of: text, count: 200) { _ = TranscriptLinkPolicy.detect(in: prefix) }
            let seconds = CFAbsoluteTimeGetCurrent() - started
            let work = TranscriptLinkPolicy.detectionWork
            XCTAssertEqual(work.scans, 200, name)
            // A scan of every prefix from its start would examine about 100 times the final text.
            XCTAssertLessThanOrEqual(work.units, 12 * text.utf16.count, "\(name): \(work.units) units examined for \(text.utf16.count)")
            // The work count above is the bound; this only catches a slow path it cannot see (a Debug build is slow).
            XCTAssertLessThan(seconds, 5.0, "\(name): 200 chunks took \(seconds)s")
        }
    }

    func testAnOrdinaryReplyStreamedIn200ChunksIsScannedInWorkLinearInItsFinalLength() {
        var text = ""
        for i in 0..<1_000 { text += "Some prose, see https://example.com/page_\(i) and (https://en.wikipedia.org/wiki/Foo_(bar)), mail ops@example.com. " }
        for chunks in [50, 200] {
            TranscriptLinkPolicy.resetDetection()
            for prefix in prefixes(of: text, count: chunks) { _ = TranscriptLinkPolicy.detect(in: prefix) }
            let work = TranscriptLinkPolicy.detectionWork
            XCTAssertLessThanOrEqual(work.units, 8 * text.utf16.count, "\(chunks) chunks: \(work.units) units for \(text.utf16.count)")
        }
    }

    func testTwoRepliesStreamingAtOnceEachExtendItsOwnText() {
        var first = "", second = ""
        for i in 0..<300 { first += "alpha https://a.example/\(i) one@a.example "; second += "beta https://b.example/\(i) two@b.example " }
        TranscriptLinkPolicy.resetDetection()
        let a = prefixes(of: first, count: 100), b = prefixes(of: second, count: 100)
        for index in 0..<100 { _ = TranscriptLinkPolicy.detect(in: a[index]); _ = TranscriptLinkPolicy.detect(in: b[index]) }
        let work = TranscriptLinkPolicy.detectionWork
        XCTAssertLessThanOrEqual(work.units, 8 * (first.utf16.count + second.utf16.count), "\(work.units) units")
    }

    func testTextThatIsNotAnExtensionIsScannedOnItsOwn() {
        let one = String(repeating: "see https://one.example/x ", count: 40)
        let other = String(repeating: "see https://two.example/y ", count: 40)
        _ = TranscriptLinkPolicy.detect(in: one)
        XCTAssertEqual(TranscriptLinkPolicy.detect(in: other).map(\.target), TranscriptLinkPolicy.detectWholeText(other).map(\.target))
        XCTAssertEqual(TranscriptLinkPolicy.detect(in: other).first?.target, "https://two.example/y")
    }

    func testAShortenedTextIsScannedOnItsOwn() {
        let long = String(repeating: "see https://one.example/x ", count: 40)
        _ = TranscriptLinkPolicy.detect(in: long)
        let shorter = String(long.prefix(long.count / 2))
        XCTAssertEqual(TranscriptLinkPolicy.detect(in: shorter).map(\.range), TranscriptLinkPolicy.detectWholeText(shorter).map(\.range))
    }
}

// MARK: Display text, claims and per-match work

final class TranscriptLinkDisplayAndSweepTests: XCTestCase {

    // Line separators

    func testEveryLineSeparatorBecomesTheVisiblePlaceholder() {
        for value: UInt32 in [0x2028, 0x2029, 0x85, 0x0B, 0x0C, 0x0A, 0x0D] {
            let scalar = Unicode.Scalar(value)!
            let shown = TranscriptLinkPolicy.displayText("a\(scalar)b")
            XCTAssertEqual(shown, "a\u{FFFD}b", "U+\(String(value, radix: 16)) survived")
        }
    }

    func testTheSheetTextCannotFakeALineOfItsOwn() {
        let said = "https://github.com/x\u{2028}but opens\u{2028}https://github.com/x\u{2029}Open it\u{85}now\u{0B}\u{0C}"
        let prompt = LinkMismatchSheet.Prompt(visibleText: said, target: "https://evil.example/x")
        for scalar in prompt.message.unicodeScalars { XCTAssertFalse([0x2028, 0x2029, 0x85, 0x0B, 0x0C].contains(scalar.value), "U+\(String(scalar.value, radix: 16))") }
        XCTAssertEqual(prompt.message.components(separatedBy: "\n").count, 3, "the text says / but opens / the address: three lines, none made by the text")
        XCTAssertEqual(prompt.message.components(separatedBy: "\n").last, "https://evil.example/x")
    }

    func testTheHoverTextHasNoLineSeparatorEither() throws {
        let url = try XCTUnwrap(URL(string: "https://x.com/a\u{2028}b\u{2029}c"))
        let shown = TranscriptLinkPolicy.displayTarget(url).text
        XCTAssertFalse(shown.unicodeScalars.contains { $0.value == 0x2028 || $0.value == 0x2029 }, shown)
        let mail = try XCTUnwrap(URL(string: "mailto:ops@example.com?subject=a\u{2028}b"))
        let shownMail = TranscriptLinkPolicy.displayTarget(mail).text
        XCTAssertFalse(shownMail.unicodeScalars.contains { $0.value == 0x2028 }, shownMail)
    }

    // Length of what is shown

    func testALongLinkTextIsCutWithAnEllipsisAndNothingElseOfTheSheetIs() {
        let long = String(repeating: "w", count: 5_000)
        let target = "https://evil.example/" + String(repeating: "p", count: 1_500)
        let prompt = LinkMismatchSheet.Prompt(visibleText: long, target: target)
        let lines = prompt.message.components(separatedBy: "\n")
        XCTAssertEqual(lines.count, 3)
        XCTAssertEqual(lines[0], "The link text says " + String(repeating: "w", count: TranscriptLinkPolicy.maxShownTextLength) + "\u{2026}")
        XCTAssertEqual(lines[2], target, "the target is never cut")
        XCTAssertEqual(prompt.hostLine, "Host: evil.example", "nor is the host line")
    }

    func testAShortLinkTextIsShownWholeWithNoEllipsis() {
        let exact = String(repeating: "w", count: TranscriptLinkPolicy.maxShownTextLength)
        XCTAssertEqual(TranscriptLinkPolicy.shownText(exact), exact)
        XCTAssertEqual(TranscriptLinkPolicy.shownText(exact + "w"), exact + "\u{2026}")
        XCTAssertEqual(TranscriptLinkPolicy.shownText("short"), "short")
    }

    func testTheCutNeverSplitsASurrogatePair() {
        let text = String(repeating: "😀", count: TranscriptLinkPolicy.maxShownTextLength + 5)
        let shown = TranscriptLinkPolicy.shownText(text)
        XCTAssertEqual(shown, String(repeating: "😀", count: TranscriptLinkPolicy.maxShownTextLength) + "\u{2026}")
    }

    func testTheTextReadAroundALinkIsReadAtMostALabelsLengthEachWay() {
        let wall = String(repeating: "x", count: 100_000)
        let storage = NSMutableAttributedString(string: wall + "link" + wall)
        let linkRange = NSRange(location: wall.utf16.count, length: 4)
        storage.addAttribute(.link, value: URL(string: "https://x.com/")!, range: linkRange)
        let found = TranscriptLinkHandler.link(in: storage, at: linkRange.location + 1)
        XCTAssertEqual(found?.text, "link")
        let readAs = found?.readAs ?? ""
        XCTAssertLessThanOrEqual(readAs.utf16.count, 4 + 2 * (TranscriptLinkPolicy.maxClaimTextLength + 1))
        XCTAssertGreaterThan(readAs.utf16.count, TranscriptLinkPolicy.maxClaimTextLength, "still longer than a label can be: it asks")
        XCTAssertTrue(TranscriptLinkPolicy.mismatch(visibleText: readAs, target: "https://x.com/"))
    }

    func testAnOrdinaryReadAroundIsUnchanged() {
        let storage = NSMutableAttributedString(string: "see (https://x.com/a), ok")
        storage.addAttribute(.link, value: URL(string: "https://x.com/a")!, range: NSRange(location: 5, length: 15))
        XCTAssertEqual(TranscriptLinkHandler.link(in: storage, at: 6)?.readAs, "(https://x.com/a),")
    }

    // Colon separators

    private func mismatch(_ visible: String, _ target: String) -> Bool {
        TranscriptLinkPolicy.mismatch(visibleText: visible, target: target)
    }

    func testAHostAfterAColonIsAClaim() {
        XCTAssertTrue(mismatch("see:github.com", "https://evil.example/"))
        XCTAssertTrue(mismatch("note:github.com/x", "https://evil.example/"))
        XCTAssertTrue(mismatch("See:ops@example.com", "https://evil.example/"))
        XCTAssertFalse(mismatch("see:github.com", "https://github.com/x"))
        XCTAssertFalse(mismatch("see:github.com", "https://www.github.com/x"))
    }

    func testAColonThatIsPartOfASchemeOrAPortChangesNothing() {
        XCTAssertFalse(mismatch("https://github.com/x", "https://github.com/x"))
        XCTAssertTrue(mismatch("https://github.com/x", "https://evil.example/"))
        XCTAssertFalse(mismatch("github.com:443/x", "https://github.com/x"))
        XCTAssertFalse(mismatch("mailto:ops@example.com", "mailto:ops@example.com"))
        XCTAssertTrue(mismatch("mailto:ops@example.com", "mailto:evil@example.com"))
        XCTAssertFalse(mismatch("Note: this one", "https://github.com/x"))
        XCTAssertFalse(mismatch("version:1.2.3 README.md", "https://github.com/x"))
    }

    func testAUserNameWithAColonStillAsks() {
        XCTAssertTrue(mismatch("https://user:pass@github.com/", "https://github.com/"))
        XCTAssertTrue(mismatch("see:https://github.com@evil.example/", "https://github.com/"))
    }

    // Per-match work in `mismatch`

    func testManyAddressesAgainstAHugeMailtoTargetAreReadOnceNotOncePerAddress() throws {
        let recipients = (0..<4_000).map { "u\($0)@example.com" }.joined(separator: ",")
        let target = "mailto:" + recipients
        let visible = String(repeating: "a@b.co ", count: 140)
        XCTAssertLessThanOrEqual(visible.utf16.count, TranscriptLinkPolicy.maxClaimTextLength)
        let started = CFAbsoluteTimeGetCurrent()
        _ = TranscriptLinkPolicy.mismatch(visibleText: visible, target: target)
        let seconds = CFAbsoluteTimeGetCurrent() - started
        XCTAssertLessThan(seconds, 0.5, "mismatch took \(seconds)s")
    }

    func testManyHostsInTheTextAreReadAgainstTheTargetOnce() {
        let visible = String(repeating: "github.com ", count: 90)
        let started = CFAbsoluteTimeGetCurrent()
        let asks = TranscriptLinkPolicy.mismatch(visibleText: visible, target: "https://github.com/" + String(repeating: "p", count: 2_000))
        let seconds = CFAbsoluteTimeGetCurrent() - started
        XCTAssertFalse(asks)
        XCTAssertLessThan(seconds, 0.5, "mismatch took \(seconds)s")
    }
}
