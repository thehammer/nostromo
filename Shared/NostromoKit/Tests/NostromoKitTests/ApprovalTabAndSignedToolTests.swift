// NostromoKit — ApprovalTabAndSignedToolTests.swift
//
// Two small contracts of the phone's approval card.
//
// A tab is ordinary in a command (a Makefile recipe, a TSV): the daemon's `is_hidden_char` does not
// count it, so a card holding one is allowable, and the card still DRAWS it as its visible token
// `⟨tab⟩` while the digest holds the tab character itself. A carriage return, a non-breaking space or
// a direction override still make the card Deny-only here. The set of characters the phone does not
// count is PINNED against the Rust source, so the two cannot drift.
//
// The header and the Face ID sentence name the SIGNED tool (`tool_name`, which is in the digest),
// never `display_name`, which is not: on a plain connection `display_name` could say "Read" above
// a Bash command.

import XCTest
import CryptoKit
@testable import NostromoKit

private func scalar(_ value: UInt32) -> Unicode.Scalar { Unicode.Scalar(value)! }

/// The daemon's digest, assembled by hand from the card's JSON (not from the Kit's lines), so a
/// wrong choice in the Kit cannot hide in both sides.
func approvalHandDigest(_ card: [String: Any]) throws -> String {
    func string(_ key: String) throws -> String { try XCTUnwrap(card[key] as? String, key) }
    let created = try XCTUnwrap((card["created_at_ms"] as? NSNumber)?.uint64Value)
    let cwd = (card["cwd"] as? String) ?? ""
    let display = try XCTUnwrap(card["display"] as? [String: Any])
    let lines = try XCTUnwrap(display["lines"] as? [[String: Any]])
    var out = "nostromo-approval-card/1\n\(try string("card_id"))\n\(try string("nonce"))\n\(created)\n\(try string("tool_name"))\n"
    let omitted = (card["text_omitted"] as? Bool) == true ? 1 : 0
    out += "\(cwd.utf8.count):\(cwd)\n\(omitted)\n\(lines.count)\n"
    for line in lines {
        let segments = try XCTUnwrap(line["segments"] as? [[String: Any]])
        var orig = ""
        for segment in segments {
            if segment["kind"] as? String == "invisible", let cp = segment["cp"] as? Int,
               let scalar = Unicode.Scalar(UInt32(cp)) {
                orig.unicodeScalars.append(scalar)          // the character itself, never its token
            } else {
                orig += try XCTUnwrap(segment["text"] as? String)
            }
        }
        let cont = (line["cont"] as? Bool) == true ? 1 : 0
        out += "\(try XCTUnwrap(line["kind"] as? String))\t\(cont)\t\(orig.utf8.count):\(orig)\n"
    }
    let extras = (card["extras"] as? [[String: Any]]) ?? []
    out += "\(extras.count)\n"
    for extra in extras {
        let name = try XCTUnwrap(extra["name"] as? String), value = try XCTUnwrap(extra["value"] as? String)
        out += "\(name.utf8.count):\(name)\t\(value.utf8.count):\(value)\n"
    }
    let hash = Data(SHA256.hash(data: Data(out.utf8)))
    return hash.base64EncodedString().replacingOccurrences(of: "+", with: "-")
        .replacingOccurrences(of: "/", with: "_").replacingOccurrences(of: "=", with: "")
}

// MARK: - Tab

final class ApprovalTabTests: XCTestCase {

    private let insideLifetimeMs: UInt64 = 1_733_400_001_000
    private let tab = "\u{27E8}tab\u{27E9}"

    /// The golden Bash card with its text replaced by `command`, its `card_digest` made right.
    private func bashCard(_ command: String) throws -> [String: Any] {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["display"] = ApprovalFixtures.display(lines: ApprovalFixtures.plainBashLines(command))
        return try ApprovalCardFixtures.consistent(card)
    }

    private func handDigest(_ card: [String: Any]) throws -> String { try approvalHandDigest(card) }

    private func assertAllowable(_ model: ApprovalCardModel, _ what: String,
                                 file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(model.invisibleRunCount, 0, "\(what): a tab is not counted", file: file, line: line)
        XCTAssertTrue(model.allowAvailable(atMs: insideLifetimeMs), what, file: file, line: line)
        XCTAssertFalse(model.isDenyOnly, what, file: file, line: line)
        XCTAssertNil(model.denyOnlyText, what, file: file, line: line)
        XCTAssertTrue(model.roundTripOK, what, file: file, line: line)
        XCTAssertTrue(model.digestMatches, what, file: file, line: line)
    }

    func testAMakefileStyleBashLineWithALiteralTabIsAllowable() throws {
        var card = try bashCard("all:\n\tgcc -o main main.c")
        card["card_digest"] = try handDigest(card)         // the daemon's digest, assembled independently

        let model = try ApprovalCardFixtures.model(card)

        assertAllowable(model, "a Makefile recipe")
        XCTAssertEqual(model.localDigest, card["card_digest"] as? String, "the phone hashes the tab character")
        XCTAssertEqual(model.lines.map(\.text), ["all:", "\(tab)gcc -o main main.c"], "the card still draws the token")
        let run = try XCTUnwrap(model.lines.last?.runs.first)
        XCTAssertEqual(run.kind, .invisible)
        XCTAssertEqual(run.codePoint, 9)
        XCTAssertEqual(run.text, ApprovalDisplayModel.canonicalToken(forCodePoint: 9))
    }

    func testATabIsHashedAsTheTabAndNotAsItsToken() throws {
        let model = try ApprovalCardFixtures.model(try bashCard("a\tb"))
        let withToken = try ApprovalCardFixtures.model(try bashCard("a\(tab)b"))

        XCTAssertNotEqual(model.localDigest, withToken.localDigest,
                          "a card that SAYS ⟨tab⟩ is not a card that HAS a tab")
    }

    func testAWriteContainingATabIsAllowable() throws {
        var card = try ApprovalCardFixtures.card("edit")
        card["tool_name"] = "Write"
        card["display_name"] = "Write"
        card["tool_kind"] = "write"
        var b = ApprovalFixtures.DisplayBuilder()
        b.text("file_header", "/Users/rivera/Code/blog/Makefile")
        b.text("diff_add", "all:")
        b.text("diff_add", "\tcc -o x x.c")
        card["display"] = ApprovalFixtures.display(lines: b.lines)
        card = try ApprovalCardFixtures.consistent(card)
        card["card_digest"] = try handDigest(card)

        let model = try ApprovalCardFixtures.model(card)

        assertAllowable(model, "a Write with a tab")
        XCTAssertEqual(model.lines.last?.text, "\(tab)cc -o x x.c")
    }

    func testAnEditContainingATabIsAllowable() throws {
        var card = try ApprovalCardFixtures.card("edit")
        var b = ApprovalFixtures.DisplayBuilder()
        b.text("file_header", "/Users/rivera/Code/blog/a.tsv")
        b.text("diff_ctx", "name\tvalue")
        b.text("diff_del", "one\ttwo")
        b.text("diff_add", "one\tthree")
        card["display"] = ApprovalFixtures.display(lines: b.lines)
        card = try ApprovalCardFixtures.consistent(card)
        card["card_digest"] = try handDigest(card)

        let model = try ApprovalCardFixtures.model(card)

        assertAllowable(model, "an Edit with tabs")
        XCTAssertEqual(model.lines.map(\.text).dropFirst(), ["name\(tab)value", "one\(tab)two", "one\(tab)three"])
    }

    func testALineFeedRunIsNotCountedEither() throws {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["display"] = ApprovalFixtures.display(lines: [
            ApprovalFixtures.line(1, "command", [ApprovalFixtures.plain("a"),
                                                 ApprovalFixtures.invisible(scalar(0x0A)),
                                                 ApprovalFixtures.plain("b")])])
        let model = try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(card))

        XCTAssertEqual(model.invisibleRunCount, 0)
        XCTAssertEqual(ApprovalCardModel.uncountedCodePoints, [0x09, 0x0A])
    }

    func testACarriageReturnStillMakesTheCardDenyOnlyWithTheCantCheckWords() throws {
        let model = try ApprovalCardFixtures.model(try bashCard("echo a\rb"))

        XCTAssertEqual(model.invisibleRunCount, 1)
        XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs))
        XCTAssertTrue(model.isDenyOnly)
        XCTAssertEqual(model.denyOnlyText, ActCopy.cantCheckHere(host: "kobe"))
        XCTAssertEqual(model.lines.first?.text, "echo a\u{27E8}CR\u{27E9}b")
    }

    func testANonBreakingSpaceAndADirectionOverrideStillMakeTheCardDenyOnly() throws {
        for (what, scalar) in [("NBSP", scalar(0xA0)), ("RLO", scalar(0x202E)),
                               ("zero width space", scalar(0x200B))] {
            var card = try ApprovalCardFixtures.card("plain-bash")
            card["display"] = ApprovalFixtures.display(lines: [
                ApprovalFixtures.line(1, "command", [ApprovalFixtures.plain("echo a"),
                                                     ApprovalFixtures.invisible(scalar),
                                                     ApprovalFixtures.plain("b")])])
            let model = try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(card))

            XCTAssertTrue(model.digestMatches, "\(what): only the count can keep Allow off")
            XCTAssertEqual(model.invisibleRunCount, 1, what)
            XCTAssertFalse(model.allowAvailable(atMs: insideLifetimeMs), what)
            XCTAssertTrue(model.isDenyOnly, what)
            XCTAssertEqual(model.denyOnlyText, ActCopy.cantCheckHere(host: "kobe"), what)
        }
    }

    func testATabBesideARealHiddenCharacterCountsOnlyTheHiddenCharacter() throws {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["display"] = ApprovalFixtures.display(lines: [
            ApprovalFixtures.line(1, "command", [ApprovalFixtures.plain("a"), ApprovalFixtures.invisible(scalar(0x09)),
                                                 ApprovalFixtures.plain("b"), ApprovalFixtures.invisible(scalar(0x202E))])])

        let model = try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(card))

        XCTAssertEqual(model.invisibleRunCount, 1)
        XCTAssertTrue(model.isDenyOnly)
    }
}

// MARK: - Pinned against the daemon

final class ApprovalHiddenCharacterPinTests: XCTestCase {

    private let deviceRs = "src/approvals/device.rs"
    private let displayRs = "src/approvals/display.rs"

    private func rust(_ relative: String, from filePath: String = #filePath) throws -> String {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent(relative)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("the daemon source \(relative) was not found at \(url.path); the pin against it cannot run")
            throw ActFixtureError.missing
        }
        return try String(contentsOf: url, encoding: .utf8)
    }

    private func firstMatch(_ pattern: String, in text: String) -> [String]? {
        guard let regex = try? NSRegularExpression(pattern: pattern, options: [.dotMatchesLineSeparators]),
              let m = regex.firstMatch(in: text, range: NSRange(text.startIndex..., in: text)) else { return nil }
        return (0..<m.numberOfRanges).map { i in
            Range(m.range(at: i), in: text).map { String(text[$0]) } ?? ""
        }
    }

    /// `\u{27E8}tab\u{27E9}` as written in Rust source, as the string it denotes.
    private func unescapeRust(_ text: String) -> String {
        var out = ""
        var rest = Substring(text)
        while let slash = rest.range(of: "\\u{") {
            out += rest[..<slash.lowerBound]
            let afterOpen = rest[slash.upperBound...]
            guard let close = afterOpen.firstIndex(of: "}"), let value = UInt32(afterOpen[..<close], radix: 16),
                  let scalar = Unicode.Scalar(value) else { return out + rest[slash.lowerBound...] }
            out.unicodeScalars.append(scalar)
            rest = afterOpen[afterOpen.index(after: close)...]
        }
        return out + rest
    }

    func testTheDaemonsHiddenCharRuleIsExactlyWhatThePhoneDoesNotCount() throws {
        let source = try rust(deviceRs)
        let drift = "The daemon's `is_hidden_char` (device.rs) and the phone's `uncountedCodePoints` (ApprovalCardModel) have drifted: change both together"

        let body = try XCTUnwrap(firstMatch(#"pub fn is_hidden_char\(c: char\) -> bool \{\s*(.*?)\s*\}"#, in: source)?[1], drift)

        XCTAssertEqual(body, "(is_invisible(c) && c != '\\n' && c != '\\t') || is_unusual_space(c)", drift)

        let excluded = try NSRegularExpression(pattern: #"c != '\\([nt])'"#)
            .matches(in: body, range: NSRange(body.startIndex..., in: body))
            .compactMap { Range($0.range(at: 1), in: body).map { String(body[$0]) } }
        let codePoints = Set(excluded.map { $0 == "n" ? UInt32(0x0A) : UInt32(0x09) })
        XCTAssertEqual(codePoints, [0x09, 0x0A], drift)
        XCTAssertEqual(ApprovalCardModel.uncountedCodePoints, codePoints, drift)
    }

    func testTheDaemonsUnusualSpacesAreTheOnesThePhoneKeepsCounting() throws {
        let source = try rust(displayRs)
        let drift = "The daemon's `is_unusual_space` (display.rs) changed: the phone's Deny-only rule for spaces (ApprovalCardModel.swift) must change with it"

        let list = try XCTUnwrap(firstMatch(#"pub fn is_unusual_space\(c: char\) -> bool \{\s*matches!\(\s*c,\s*(.*?)\s*\)\s*\}"#,
                                            in: source)?[1], drift)
        var found = Set<UInt32>()
        let regex = try NSRegularExpression(pattern: #"'\\u\{([0-9A-Fa-f]+)\}'(?:\.\.='\\u\{([0-9A-Fa-f]+)\}')?"#)
        for m in regex.matches(in: list, range: NSRange(list.startIndex..., in: list)) {
            let low = UInt32(String(list[Range(m.range(at: 1), in: list)!]), radix: 16)!
            let high = Range(m.range(at: 2), in: list).flatMap { UInt32(String(list[$0]), radix: 16) } ?? low
            found.formUnion(low...high)
        }

        var expected: Set<UInt32> = [0x00A0, 0x1680, 0x202F, 0x205F, 0x3000]
        expected.formUnion(0x2000...0x200A)
        XCTAssertEqual(found, expected, drift)
        XCTAssertTrue(found.isDisjoint(with: ApprovalCardModel.uncountedCodePoints),
                      "an unusual space is never one of the uncounted characters: \(drift)")

        // On the phone each of them, arriving as the daemon sends it (an invisible run), is counted and
        // makes the card Deny-only.
        for cp in found.sorted() {
            var card = try ApprovalCardFixtures.card("plain-bash")
            card["display"] = ApprovalFixtures.display(lines: [
                ApprovalFixtures.line(1, "command", [ApprovalFixtures.plain("a"),
                                                     ApprovalFixtures.invisible(scalar(cp)),
                                                     ApprovalFixtures.plain("b")])])
            let model = try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(card))
            XCTAssertEqual(model.invisibleRunCount, 1, "U+\(String(cp, radix: 16, uppercase: true))")
            XCTAssertTrue(model.isDenyOnly, "U+\(String(cp, radix: 16, uppercase: true))")
        }
    }

    /// Beyond the tab: every character the daemon NAMES in its token is named the same way on the phone,
    /// because a run whose token is not the phone's canonical one fails the text check (fail closed:
    /// the card is Deny-only, which for these characters the daemon says anyway).
    func testEveryCharacterTheDaemonNamesInItsTokenIsNamedTheSameOnThePhone() throws {
        let source = try rust(displayRs)
        let drift = "The daemon's `invisible_name` (display.rs) and ApprovalDisplayModel.swift `canonicalToken(forCodePoint:)` have drifted"
        let table = try XCTUnwrap(firstMatch(#"fn invisible_name\(c: char\) -> Option<&'static str> \{\s*Some\(match c \{(.*?)_ => return None"#,
                                             in: source)?[1], drift)
        let regex = try NSRegularExpression(pattern: #"'\\u\{([0-9A-Fa-f]+)\}' => "([^"]+)""#)
        let entries = regex.matches(in: table, range: NSRange(table.startIndex..., in: table)).map {
            (UInt32(String(table[Range($0.range(at: 1), in: table)!]), radix: 16)!,
             String(table[Range($0.range(at: 2), in: table)!]))
        }
        XCTAssertGreaterThan(entries.count, 15, "the table was read: \(drift)")

        for (cp, name) in entries {
            let hex = String(format: "U+%04X", cp)
            XCTAssertEqual(ApprovalDisplayModel.canonicalToken(forCodePoint: cp), "\u{27E8}\(hex) \(name)\u{27E9}",
                           "\(hex) is named \(name) by the daemon: \(drift)")
        }
    }

    func testTheDaemonsTokensForATabAndACarriageReturnAreThePhonesTokens() throws {
        let source = try rust(displayRs)
        let drift = "The daemon's `invisible_token` (display.rs) and ApprovalDisplayModel.swift `canonicalToken(forCodePoint:)` have drifted"

        let tabToken = try XCTUnwrap(firstMatch(#"'\\t' => "([^"]*)"\.to_owned\(\)"#, in: source)?[1], drift)
        let crToken = try XCTUnwrap(firstMatch(#"'\\r' => "([^"]*)"\.to_owned\(\)"#, in: source)?[1], drift)

        XCTAssertEqual(unescapeRust(tabToken), "\u{27E8}tab\u{27E9}", drift)
        XCTAssertEqual(unescapeRust(tabToken), ApprovalDisplayModel.canonicalToken(forCodePoint: 9), drift)
        XCTAssertEqual(unescapeRust(crToken), ApprovalDisplayModel.canonicalToken(forCodePoint: 13), drift)
        XCTAssertEqual(ApprovalDisplayModel.canonicalToken(forCodePoint: 9), "\u{27E8}tab\u{27E9}")
    }
}

// MARK: - The header names the signed tool

@MainActor
final class ApprovalSignedToolTests: XCTestCase {

    /// A Bash card that says `display_name` "Read": the label that is not signed disagrees with the one that is.
    private func disagreeingCard() throws -> ApprovalCardModel {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["card_id"] = "card-1"
        card["created_at_ms"] = ActRig.serverTimeMs - 1_000
        card["deadline_at_ms"] = ActRig.serverTimeMs + 900_000
        card["display_name"] = "Read"
        return try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(card))
    }

    func testTheHeaderNamesTheSignedToolNotTheDisplayName() throws {
        let model = try disagreeingCard()

        XCTAssertEqual(model.card.toolName, "Bash")
        XCTAssertEqual(model.card.displayName, "Read")
        XCTAssertTrue(model.header.contains("Bash"), model.header)
        XCTAssertFalse(model.header.contains("Read"), model.header)
        XCTAssertTrue(model.shownHeader.contains("Bash"), model.shownHeader)
        XCTAssertFalse(model.shownHeader.contains("Read"), model.shownHeader)
        XCTAssertEqual(model.header, "Cody on kobe wants to run Bash")
    }

    func testTheFaceIDSentenceNamesTheSignedToolNotTheDisplayName() async throws {
        let rig = ActRig()
        rig.putAtAct(hostsAccepted: ["kobe"])
        let actions = await rig.makeActions(host: "kobe", tag: "cody-1")
        actions.update(chatCurrent: true, gateOpen: true)
        let model = try disagreeingCard()
        let source = ApprovalSourceBox()
        source.show(model)
        source.install(on: actions)

        XCTAssertEqual(actions.answerApproval(card: model, answer: .allowOnce), .started)
        await actEventually("Allow asked for Face ID") { rig.authenticator.callCount == 1 }

        let reason = try XCTUnwrap(rig.authenticator.reasons.last)
        XCTAssertTrue(reason.contains("Bash"), reason)
        XCTAssertFalse(reason.contains("Read"), reason)
        XCTAssertEqual(reason, "Allow Cody to run Bash on kobe")
    }
}
