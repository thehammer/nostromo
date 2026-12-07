// NostromoKit — ApprovalBidiTests.swift
//
// "What the person reads is exactly what the phone signs." Hebrew and Arabic letters are not hidden
// characters (the daemon lets them through), and drawn plainly `mv א 1 2 ב` shows as `mv ב 2 1 א`: the
// person would read one command and sign another. Every piece of request text the phone DRAWS goes
// through `ApprovalBidi`, which wraps the DISPLAYED string in a left-to-right override. What these guard:
//   * for each risky text, the string handed to a view (the line's forced runs, the forced working
//     directory, an extra's forced name and value, the header, the claim) begins with U+202D, ends with
//     U+202C and holds exactly the text between;
//   * the override characters exist ONLY in what is drawn: the digest the phone signs, every hashed
//     string, `ApprovalRenderLine.text` and the spoken text never contain them, and the digest is the
//     same as the one computed from the unwrapped runs (and the daemon's golden);
//   * (CoreText) the forced string lays out in logical order and the unforced one does not;
//   * (source scan) no `Text(` of the two approval views is fed request text except through
//     `ApprovalBidi` or a `shown…` member of the model, and both views are pinned left to right.

import XCTest
import CryptoKit
#if canImport(CoreText)
import CoreText
#endif
@testable import NostromoKit

private let lro = "\u{202D}"
private let pdf = "\u{202C}"

final class ApprovalBidiTests: XCTestCase {

    /// The texts that reorder when drawn plainly.
    private let risky: [(name: String, text: String)] = [
        ("hebrew around numbers", "mv \u{05D0} 1 2 \u{05D1}"),
        ("redirect between hebrew letters", "echo \u{05D0} > \u{05D1}"),
        ("arabic file name", "cat \u{0645}\u{0633}\u{062A}\u{0646}\u{062F}.txt"),
        ("both scripts on one line", "grep -r \u{05E9}\u{05DC}\u{05D5}\u{05DD} \u{0645}\u{0631}\u{062D}\u{0628}\u{0627} ./src"),
    ]

    private func bashCard(_ command: String) throws -> [String: Any] {
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["display"] = ApprovalFixtures.display(lines: ApprovalFixtures.plainBashLines(command))
        return try ApprovalCardFixtures.consistent(card)
    }

    private func hashedString(_ model: ApprovalCardModel) -> String {
        String(decoding: ApprovalCardDigest.bytes(
            cardId: model.card.cardId, nonce: model.card.nonce, createdAtMs: model.card.createdAtMs,
            toolName: model.card.toolName, cwd: model.card.cwd, textOmitted: model.card.textOmitted,
            lines: model.lines, extras: model.card.extras), as: UTF8.self)
    }

    private func assertForced(_ shown: String, inner: String, _ what: String,
                              file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(shown.hasPrefix(lro), "\(what): starts with U+202D", file: file, line: line)
        XCTAssertTrue(shown.hasSuffix(pdf), "\(what): ends with U+202C", file: file, line: line)
        XCTAssertEqual(String(shown.dropFirst().dropLast()), inner, "\(what): the text between is exactly the text", file: file, line: line)
        XCTAssertEqual(shown, "\u{202D}" + inner + "\u{202C}", what, file: file, line: line)
    }

    // MARK: - Names from the card cannot end the override

    /// A name that carries the three scalars that close a bidi run (POP DIRECTIONAL FORMATTING,
    /// RIGHT-TO-LEFT OVERRIDE, POP DIRECTIONAL ISOLATE), the way a hostile agent or tool could.
    private func hostileNamesModel() throws -> (ApprovalCardModel, agent: String, tool: String) {
        let agent = "co\u{202C}dy\u{202E}x\u{2069}"
        let tool = "Ba\u{202C}sh\u{202E}\u{2069}"
        var card = try ApprovalCardFixtures.card("plain-bash")
        card["agent"] = ["name": agent]
        card["tool_name"] = tool
        return (try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(card)), agent, tool)
    }

    private func count(of scalar: Unicode.Scalar, in text: String) -> Int {
        text.unicodeScalars.filter { $0 == scalar }.count
    }

    func testBidiControlsInTheAgentAndToolNameNeverReachTheHeaderOrTheFaceIDSentenceRaw() throws {
        let (model, agent, tool) = try hostileNamesModel()
        XCTAssertEqual(model.card.agentName, agent, "the fixture really carries the raw scalars")
        XCTAssertEqual(model.card.toolName, tool)

        for scalar in ["\u{202C}", "\u{202E}", "\u{2069}"].map({ $0.unicodeScalars.first! }) {
            XCTAssertEqual(count(of: scalar, in: model.header), 0, "header: no raw U+\(String(scalar.value, radix: 16))")
            XCTAssertEqual(count(of: scalar, in: model.faceIDReason), 0,
                           "Face ID sentence: no raw U+\(String(scalar.value, radix: 16))")
        }

        // The shown header: ONE override in, ONE pop out, both added by ApprovalBidi.
        let shown = model.shownHeader
        XCTAssertEqual(count(of: "\u{202C}", in: shown), 1, "only the closing pop ApprovalBidi adds")
        XCTAssertTrue(shown.hasSuffix(pdf), "and it is the last scalar")
        XCTAssertEqual(count(of: "\u{202D}", in: shown), 1, "only the opening override ApprovalBidi adds")
        XCTAssertTrue(shown.hasPrefix(lro), "and it is the first scalar")
        XCTAssertEqual(count(of: "\u{202E}", in: shown), 0)
        XCTAssertEqual(count(of: "\u{2069}", in: shown), 0)
        assertForced(shown, inner: model.header, "shown header")
    }

    func testTheHiddenCharactersOfANameAreShownAsTheirTokensInsteadInTheHeaderAndFaceIDSentence() throws {
        let (model, agent, tool) = try hostileNamesModel()
        let agentShown = ApprovalDisplayModel.contextText(agent, keepingLineFeeds: false)
        let toolShown = ApprovalDisplayModel.contextText(tool, keepingLineFeeds: false)

        XCTAssertEqual(model.header, "\(agentShown) on kobe wants to run \(toolShown)")
        XCTAssertEqual(model.faceIDReason, "Allow \(agentShown) to run \(toolShown) on kobe")
        for cp: UInt32 in [0x202C, 0x202E, 0x2069] {
            let token = ApprovalDisplayModel.canonicalToken(forCodePoint: cp)
            XCTAssertTrue(model.header.contains(token), "header shows \(token)")
            XCTAssertTrue(model.faceIDReason.contains(token), "Face ID sentence shows \(token)")
        }
        XCTAssertTrue(model.header.contains("co") && model.header.contains("dy") && model.header.contains("Ba"),
                      "the visible letters stay")
    }

    // MARK: - What a view is handed

    func testEveryRiskyLineIsHandedToTheViewForcedLeftToRight() throws {
        for (name, text) in risky {
            let model = try ApprovalCardFixtures.model(try bashCard(text))
            let line = try XCTUnwrap(model.lines.first, name)
            XCTAssertEqual(line.text, text, "\(name): the rendered line is the request text")

            let runs = ApprovalBidi.forcedRuns(of: line)
            let joined = runs.map(\.text).joined()

            assertForced(ApprovalBidi.forced(line.text), inner: text, name)
            assertForced(joined, inner: text, "\(name) (runs)")
            XCTAssertEqual(joined, ApprovalBidi.forced(line.text), "\(name): the runs join to the forced string")
            XCTAssertEqual(runs.first?.text, lro, name)
            XCTAssertEqual(runs.last?.text, pdf, name)
            XCTAssertEqual(Array(runs.dropFirst().dropLast()), line.runs, "\(name): the runs between are the line's own")
            XCTAssertEqual(runs.first?.kind, .plain)
            XCTAssertEqual(runs.last?.kind, .plain)
            XCTAssertNil(runs.first?.codePoint)
            XCTAssertNil(runs.last?.codePoint)
        }
    }

    func testAnEmptyAndAHiddenCharacterLineAreForcedToo() throws {
        let model = try ApprovalCardFixtures.model(try bashCard("a\tb\n\n\u{05D0}"))

        for line in model.lines {
            let joined = ApprovalBidi.forcedRuns(of: line).map(\.text).joined()
            assertForced(joined, inner: line.text, "line \(line.number)")
        }
        XCTAssertEqual(model.lines.map(\.text), ["a\u{27E8}tab\u{27E9}b", "", "\u{05D0}"])
    }

    func testTheWorkingDirectoryExtrasHeaderAndClaimAreForcedToo() throws {
        var card = try ApprovalCardFixtures.card("bash-extras")
        card["cwd"] = "/Users/rivera/\u{05E7}\u{05D5}\u{05D3}"
        card["description"] = "list \u{05D0} 1 2 \u{05D1}"
        card["agent"] = ["name": "\u{05E7}\u{05D5}\u{05D3}\u{05D9}"]
        card["extras"] = [["name": "\u{05E9}\u{05DD}", "value": "1 2 \u{05D1}"],
                          ["name": "timeout", "value": "120000"]]
        let model = try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(card))

        assertForced(try XCTUnwrap(model.shownWorkingDirectory), inner: "/Users/rivera/\u{05E7}\u{05D5}\u{05D3}", "cwd")
        assertForced(model.shownHeader, inner: model.header, "header")
        assertForced(try XCTUnwrap(model.shownAgentClaim), inner: try XCTUnwrap(model.agentClaim), "claim")
        XCTAssertEqual(model.shownExtraLines.count, 2)
        XCTAssertEqual(model.shownExtraLines[0],
                       "\u{202D}\u{05E9}\u{05DD}\u{202C}: \u{202D}1 2 \u{05D1}\u{202C}", "name and value each forced")
        XCTAssertEqual(model.shownExtraLines[1], "\u{202D}timeout\u{202C}: \u{202D}120000\u{202C}")

        // The plain members stay plain: nothing but the drawn strings carries an override.
        let plains: [String] = [model.header] + [model.workingDirectory, model.agentClaim].compactMap { $0 } + model.extraLines
        for plain in plains {
            XCTAssertFalse(plain.contains(lro) || plain.contains(pdf), plain)
        }

        var bare = try ApprovalCardFixtures.card("plain-bash")
        bare.removeValue(forKey: "cwd")
        bare["description"] = NSNull()
        let bareModel = try ApprovalCardFixtures.model(try ApprovalCardFixtures.consistent(bare))
        XCTAssertNil(bareModel.shownWorkingDirectory, "no directory, nothing to force")
        XCTAssertNil(bareModel.shownAgentClaim, "no claim, nothing to force")
    }

    // MARK: - The override is only in what is drawn

    func testTheDigestAndEveryHashedStringAreUnchangedByTheOverride() throws {
        for (name, text) in risky {
            let card = try bashCard(text)
            let model = try ApprovalCardFixtures.model(card)

            // Ask for everything that is drawn first: drawing must not change what is signed.
            _ = model.lines.map { ApprovalBidi.forcedRuns(of: $0) }
            _ = (model.shownHeader, model.shownWorkingDirectory, model.shownExtraLines, model.shownAgentClaim)

            let expected = try approvalHandDigest(card)
            XCTAssertEqual(model.localDigest, expected, "\(name): the digest is that of the unwrapped runs")
            XCTAssertEqual(model.card.cardDigest, expected, name)
            XCTAssertTrue(model.digestMatches, name)
            XCTAssertTrue(model.allowAvailable(atMs: 1_733_400_001_000),
                          "\(name): the text is allowable, only drawn safely")

            let hashed = hashedString(model)
            XCTAssertTrue(hashed.contains(text), "\(name): the digest holds the text itself")
            XCTAssertFalse(hashed.contains(lro) || hashed.contains(pdf), "\(name): no override in a hashed string")
            for line in model.lines {
                XCTAssertFalse(line.text.contains(lro) || line.text.contains(pdf), "\(name): ApprovalRenderLine.text")
                XCTAssertFalse(line.spokenText.contains(lro) || line.spokenText.contains(pdf), "\(name): spokenText")
                XCTAssertFalse(line.markedText.contains(lro) || line.markedText.contains(pdf), "\(name): markedText")
                XCTAssertFalse(line.runs.contains { $0.text.contains(lro) || $0.text.contains(pdf) }, "\(name): runs")
            }
            XCTAssertFalse(model.shownLines.joined().contains(lro) || model.shownLines.joined().contains(pdf),
                           "\(name): the text of the paged reader is forced by the view, not by the model")
        }
    }

    func testTheGoldensKeepTheirDigestsAfterEverythingIsDrawn() throws {
        for name in ApprovalCardFixtures.digestNames {
            let golden = try ApprovalCardFixtures.digestGolden(name)
            let model = try ApprovalCardFixtures.model(named: name)

            _ = model.lines.map { ApprovalBidi.forcedRuns(of: $0) }
            _ = (model.shownHeader, model.shownWorkingDirectory, model.shownExtraLines, model.shownAgentClaim)

            XCTAssertEqual(model.localDigest, golden["digest"] as? String, name)
            XCTAssertFalse(hashedString(model).contains(lro), name)
        }
    }

    func testAnOverrideThatArrivesInTheRequestIsStillShownAsATokenAndStillMakesTheCardDenyOnly() throws {
        // The person's own text cannot smuggle a second override past the one the phone adds.
        let model = try ApprovalCardFixtures.model(named: "rlo")

        XCTAssertEqual(model.invisibleRunCount, 1)
        XCTAssertTrue(model.isDenyOnly)
        XCTAssertEqual(model.lines.first?.text, "echo a\u{27E8}U+202E RLO\u{27E9}b")
        XCTAssertFalse(model.lines.first?.text.contains("\u{202E}") ?? true)
    }

    // MARK: - Visual order (CoreText)

    #if canImport(CoreText)
    /// The logical string indices (UTF-16) of the glyphs of `text` laid out as one line, left to
    /// right as drawn, with the indices of the override characters themselves removed.
    private func visualOrder(of text: String) -> [Int] {
        let font = CTFontCreateWithName("Menlo" as CFString, 14, nil)
        let attributed = NSAttributedString(string: text, attributes: [
            NSAttributedString.Key(kCTFontAttributeName as String): font])
        let line = CTLineCreateWithAttributedString(attributed)
        let ns = text as NSString
        var out: [Int] = []
        for run in (CTLineGetGlyphRuns(line) as? [CTRun]) ?? [] {
            let count = CTRunGetGlyphCount(run)
            guard count > 0 else { continue }
            var indices = [CFIndex](repeating: 0, count: count)
            CTRunGetStringIndices(run, CFRange(location: 0, length: 0), &indices)
            out += indices.map { Int($0) }.filter { index in
                let unit = ns.character(at: index)
                return unit != 0x202D && unit != 0x202C
            }
        }
        return out
    }

    private func isLogicalOrder(_ order: [Int]) -> Bool { order == order.sorted() }

    func testCoreTextLaysTheForcedStringOutInLogicalOrderAndTheUnforcedOneReordered() {
        for (name, text) in risky {
            let plain = visualOrder(of: text)
            let forced = visualOrder(of: ApprovalBidi.forced(text))

            XCTAssertFalse(plain.isEmpty, "\(name): CoreText laid the plain string out")
            XCTAssertFalse(isLogicalOrder(plain),
                           "\(name): the control — drawn plainly the text reorders, so this test can see the problem (\(plain))")
            XCTAssertFalse(forced.isEmpty, name)
            XCTAssertTrue(isLogicalOrder(forced), "\(name): forced, the glyphs run in the order they were written (\(forced))")
        }
    }

    func testCoreTextKeepsAllOfTheForcedTextsGlyphsForTheFirstTwoTexts() {
        // Hebrew letters do not shape or combine: one glyph per character, none lost.
        for (name, text) in risky.prefix(2) {
            let forced = visualOrder(of: ApprovalBidi.forced(text))
            let units = (text as NSString).length
            XCTAssertEqual(forced.count, units, "\(name): every character has its glyph")
            XCTAssertEqual(forced.map { $0 - 1 }, Array(0..<units), "\(name): in exactly the written order")
        }
    }
    #endif
}

// MARK: - The views never draw request text unforced

/// A scan of the two approval views' source. Every `Text(` argument must be a literal, an `ApprovalBidi`
/// call, a `shown…` member of the model, or one of a short exact list of words the phone itself wrote.
final class ApprovalViewsDrawRequestTextForcedTests: XCTestCase {

    private let cardViewPath = "iOS/Nostromo/Views/ApprovalCardView.swift"
    private let readerViewPath = "iOS/Nostromo/Views/ApprovalReaderView.swift"

    private func source(_ relative: String, from filePath: String = #filePath) throws -> String {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent(relative)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("the view \(relative) was not found at \(url.path); the scan cannot run")
            throw ActFixtureError.missing
        }
        return try String(contentsOf: url, encoding: .utf8)
    }

    // MARK: A small Swift-aware scanner

    /// The source without `//` comments (a `//` inside a string literal is kept).
    private func code(_ source: String) -> String {
        var out = ""
        for raw in source.split(separator: "\n", omittingEmptySubsequences: false) {
            let line = Array(raw)
            var inString = false
            var i = 0
            var kept = line.count
            while i < line.count {
                if inString, line[i] == "\\" { i += 2; continue }
                if line[i] == "\"" { inString.toggle() }
                else if !inString, line[i] == "/", i + 1 < line.count, line[i + 1] == "/" { kept = i; break }
                i += 1
            }
            out += String(line[0..<min(kept, line.count)]) + "\n"
        }
        return out
    }

    /// Each call of `name(`: the index of the call, and its argument text up to the matching `)`.
    private func calls(_ name: String, in code: String) -> [(index: String.Index, argument: String)] {
        var found: [(index: String.Index, argument: String)] = []
        var search = code.startIndex
        while let range = code.range(of: name + "(", range: search..<code.endIndex) {
            search = range.upperBound
            if range.lowerBound > code.startIndex {
                let before = code[code.index(before: range.lowerBound)]
                if before.isLetter || before.isNumber || before == "_" || before == "." { continue }
            }
            var depth = 1
            var i = range.upperBound
            var inString = false
            while i < code.endIndex, depth > 0 {
                let c = code[i]
                if inString {
                    if c == "\\" { i = code.index(after: i) }
                    else if c == "\"" { inString = false }
                } else if c == "\"" { inString = true }
                else if c == "(" { depth += 1 }
                else if c == ")" { depth -= 1 }
                i = code.index(after: i)
            }
            guard depth == 0 else { continue }
            found.append((index: range.lowerBound, argument: String(code[range.upperBound..<code.index(before: i)])
                .trimmingCharacters(in: .whitespacesAndNewlines)))
        }
        return found
    }

    /// Plain words (identifiers) a `Text(` may take, each with the source its nearest binding must read from.
    private let boundIdentifiers: [String: String] = [
        "cwd": "model.shownWorkingDirectory",
        "claim": "model.shownAgentClaim",
        "line": "model.shownExtraLines",
        "why": "model.denyOnlyText",
        "status": "actions.approvalStatusText(",
    ]

    /// Arguments that start with one of these are the phone's own words, a model member that is already
    /// forced, or an `ApprovalBidi` call.
    private let allowedPrefixes = [
        "ApprovalBidi.", "model.shown", "Self.attributed(", "ActCopy.", "ApprovalCardModel.gutter(",
        "row.startsLine ? ApprovalCardModel.gutter(",
        "ApprovalCardPages.continuationMark", "model.timeLeft(", "model.previewCaption",
    ]

    /// Arguments allowed whole.
    private let allowedExact = [
        "row.startsLine ? String(row.line + 1) : \"\"",
        "\"Page \\(page + 1) of \\(pages.count)\"",
    ]

    /// What is wrong with how `source` draws text. Empty is a pass.
    private func violations(in source: String, file: String) -> [String] {
        let code = self.code(source)
        var found: [String] = []

        for (index, argument) in calls("Text", in: code) {
            let preview = "Text(\(argument))"
            if allowedExact.contains(argument) { continue }
            if argument.hasPrefix("\"") {
                if argument.hasSuffix("\""), !argument.dropFirst().dropLast().contains("\""), !argument.contains("\\(") { continue }
                found.append("\(file): a string literal with an interpolation: \(preview)")
                continue
            }
            if allowedPrefixes.contains(where: { argument.hasPrefix($0) }) {
                // `ApprovalBidi.` must wrap the request text; `model.shown` must be a shown member.
                continue
            }
            if let required = boundIdentifiers[argument] {
                let before = String(code[..<index])
                let binding = before.split(separator: "\n").last { line in
                    line.contains("let \(argument) =") || line.contains(", \(argument) in") || line.contains("{ \(argument) in")
                }
                if let binding, binding.contains(required) { continue }
                found.append("\(file): \(preview) is not bound to \(required)")
                continue
            }
            found.append("\(file): \(preview) draws text that did not go through ApprovalBidi or a shown member")
        }

        for (_, argument) in calls(".navigationTitle", in: code)
        where !(argument.hasPrefix("model.shown") || argument.hasPrefix("\"")) {
            found.append("\(file): .navigationTitle(\(argument)) is not a shown member")
        }

        if !code.contains(".environment(\\.layoutDirection, .leftToRight)") {
            found.append("\(file): is not pinned left to right with .environment(\\.layoutDirection, .leftToRight)")
        }
        return found
    }

    // MARK: The real views

    func testNoTextOfTheApprovalViewsDrawsRequestTextUnforced() throws {
        XCTAssertEqual(violations(in: try source(cardViewPath), file: "ApprovalCardView.swift"), [])
        XCTAssertEqual(violations(in: try source(readerViewPath), file: "ApprovalReaderView.swift"), [])
    }

    func testTheScanReadsTheTextsOfBothViews() throws {
        let card = calls("Text", in: code(try source(cardViewPath)))
        let reader = calls("Text", in: code(try source(readerViewPath)))

        XCTAssertGreaterThanOrEqual(card.count, 12, "the card draws a dozen texts: the scan is not stale")
        XCTAssertGreaterThanOrEqual(reader.count, 4, "the reader draws four texts: the scan is not stale")
        XCTAssertTrue(card.contains { $0.argument == "model.shownHeader" })
        XCTAssertTrue(reader.contains { $0.argument == "ApprovalBidi.forced(row.text)" })
    }

    func testTheAttributedLinesAreBuiltFromTheForcedRuns() throws {
        let card = code(try source(cardViewPath))

        XCTAssertTrue(card.contains("for run in ApprovalBidi.forcedRuns(of: line)"),
                      "the card's own line view builds its text from the forced runs")
    }

    // MARK: The scan can see a violation

    private func mutated(_ path: String, replacing old: String, with new: String) throws -> String {
        let original = try source(path)
        XCTAssertTrue(original.contains(old), "the view no longer has `\(old)`: update this mutation")
        let changed = original.replacingOccurrences(of: old, with: new)
        XCTAssertNotEqual(changed, original)
        return changed
    }

    func testTheScanFailsWhenAViewDrawsRequestTextPlainly() throws {
        let mutations: [(String, String, String, String)] = [
            (cardViewPath, "Text(model.shownHeader)", "Text(model.header)", "the header unforced"),
            (cardViewPath, "Text(cwd)", "Text(model.workingDirectory ?? \"\")", "the working directory unforced"),
            (cardViewPath, "Text(claim)", "Text(model.agentClaim ?? \"\")", "the claim unforced"),
            (cardViewPath, "Text(ApprovalBidi.forced(line.text))", "Text(line.text)", "a preview line unforced"),
            (cardViewPath, "Text(model.shownHeader)", "Text(model.card.agentName)", "something from the card itself"),
            (cardViewPath, "Text(model.shownHeader)", "Text(\"\\(model.header)\")", "request text in a literal"),
            (cardViewPath, "model.shownExtraLines.enumerated()", "model.extraLines.enumerated()", "the extras unforced"),
            (readerViewPath, "Text(ApprovalBidi.forced(row.text))", "Text(row.text)", "a reader row unforced"),
        ]
        for (path, old, new, what) in mutations {
            let file = (path as NSString).lastPathComponent
            XCTAssertFalse(violations(in: try mutated(path, replacing: old, with: new), file: file).isEmpty,
                           "the scan did not notice: \(what)")
        }
    }

    func testTheScanFailsWhenAViewIsNoLongerPinnedLeftToRight() throws {
        for path in [cardViewPath, readerViewPath] {
            let file = (path as NSString).lastPathComponent
            let changed = try mutated(path, replacing: ".environment(\\.layoutDirection, .leftToRight)", with: "")
            XCTAssertFalse(violations(in: changed, file: file).isEmpty, "\(file) without its layout direction passed the scan")
        }
    }

    func testTheScanIsNotFooledByACommentOrAnExtraSafeText() throws {
        let card = try source(cardViewPath)

        XCTAssertEqual(violations(in: card + "\n// Text(model.header) is how it used to be\n", file: "ApprovalCardView.swift"), [])
        XCTAssertEqual(violations(in: card + "\nText(ApprovalBidi.forced(model.header))\n", file: "ApprovalCardView.swift"), [])
    }
}
