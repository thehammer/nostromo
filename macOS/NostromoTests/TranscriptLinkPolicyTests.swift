import XCTest
import Foundation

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
// Pure Foundation; the policy source is compiled into this logic bundle directly (no `@testable import`).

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
