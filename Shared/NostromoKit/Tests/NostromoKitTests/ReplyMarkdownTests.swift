import XCTest
@testable import NostromoKit

/// An agent's reply on the phone: markdown turned into a flat list of display blocks, with a literal
/// fallback for text that is too long, too busy or blank. Everything drawn is sanitised, no image or link
/// is ever fetched or opened (a link's destination is only shown as text), and hostile nesting costs a
/// bounded amount of work.
final class ReplyMarkdownTests: XCTestCase {

    // MARK: Helpers (read the rendering from the outside)

    private func rich(_ text: String, file: StaticString = #filePath, line: UInt = #line) -> [ReplyBlock] {
        guard case .rich(let blocks) = ReplyMarkdown.render(text) else {
            XCTFail("expected a rich rendering of \(text.prefix(60).debugDescription)", file: file, line: line)
            return []
        }
        return blocks
    }

    private func runs(_ block: ReplyBlock) -> [ReplyRun] {
        switch block.kind {
        case .heading(_, let runs), .paragraph(let runs), .listItem(_, _, let runs): return runs
        case .tableRow(let cells, _, _): return cells.flatMap(\.runs)
        case .code, .rule: return []
        }
    }

    private func runText(_ runs: [ReplyRun]) -> String { runs.map(\.text).joined() }

    private func blockText(_ block: ReplyBlock) -> String {
        switch block.kind {
        case .code(_, let text): return text
        case .tableRow(let cells, _, _): return cells.map { runText($0.runs) }.joined(separator: " ")
        case .rule: return ""
        default: return runText(runs(block))
        }
    }

    /// What a person would read: every run's text, code text and table cell text.
    private func plainText(_ rendering: ReplyRendering) -> String {
        switch rendering {
        case .literal(let text, _): return text
        case .rich(let blocks): return blocks.map(blockText).joined(separator: "\n")
        }
    }

    /// Every string the rendering holds, the ones a view would draw or speak.
    private func allStrings(_ rendering: ReplyRendering) -> [String] {
        switch rendering {
        case .literal(let text, _):
            return [text]
        case .rich(let blocks):
            var out: [String] = []
            for block in blocks {
                switch block.kind {
                case .heading(_, let runs), .paragraph(let runs):
                    out += runs.map(\.text)
                case .listItem(let marker, let spoken, let runs):
                    out += [marker, spoken] + runs.map(\.text)
                case .code(let lang, let text):
                    out += [text]
                    if let lang { out.append(lang) }
                case .tableRow(let cells, _, _):
                    for cell in cells { out += [cell.header] + cell.runs.map(\.text) }
                case .rule:
                    break
                }
            }
            return out
        }
    }

    private func kindName(_ block: ReplyBlock) -> String {
        switch block.kind {
        case .heading: return "heading"
        case .paragraph: return "paragraph"
        case .listItem: return "listItem"
        case .code: return "code"
        case .tableRow: return "tableRow"
        case .rule: return "rule"
        }
    }

    private func occurrences(of needle: String, in text: String) -> Int {
        text.components(separatedBy: needle).count - 1
    }

    private func firstRuns(_ text: String, file: StaticString = #filePath, line: UInt = #line) -> [ReplyRun] {
        guard let block = rich(text, file: file, line: line).first else {
            XCTFail("no blocks", file: file, line: line)
            return []
        }
        return runs(block)
    }

    // MARK: Inline styles

    func testInlineStylesGiveRunsWithTheRightStyle() {
        let cases: [(String, ReplyRun.Style)] = [
            ("x **b** y", .bold),
            ("x *b* y", .italic),
            ("x _b_ y", .italic),
            ("x `b` y", .code),
            ("x ~~b~~ y", .strike),
            ("x ***b*** y", [.bold, .italic]),
        ]
        for (text, style) in cases {
            XCTAssertEqual(firstRuns(text),
                           [ReplyRun(text: "x ", style: []), ReplyRun(text: "b", style: style), ReplyRun(text: " y", style: [])],
                           text)
        }
    }

    func testPlainTextWithoutMarkdownIsOneParagraphWithTheSameText() {
        let text = "Just some words, with punctuation: nothing special (really)."

        let blocks = rich(text)

        XCTAssertEqual(blocks.map(kindName), ["paragraph"])
        XCTAssertEqual(blocks.first.map(blockText), text)
        XCTAssertEqual(blocks.first?.indent, 0)
        XCTAssertEqual(blocks.first?.quoteDepth, 0)
    }

    func testUnclosedBoldStaysLiteralWithItsAsterisksAndIsNotBold() {
        let blocks = rich("an **unclosed bold")

        XCTAssertEqual(blocks.map(kindName), ["paragraph"])
        XCTAssertEqual(blocks.first.map(blockText), "an **unclosed bold")
        XCTAssertFalse(blocks.flatMap(runs).contains { $0.style.contains(.bold) })
    }

    // MARK: Line breaks

    func testASoftLineBreakInAParagraphIsALineBreak() {
        let blocks = rich("one\ntwo")

        XCTAssertEqual(blocks.map(kindName), ["paragraph"])
        XCTAssertEqual(blocks.first.map(blockText), "one\ntwo")
    }

    func testAHardLineBreakIsALineBreakToo() {
        let blocks = rich("one  \ntwo")

        XCTAssertEqual(blocks.map(kindName), ["paragraph"])
        XCTAssertEqual(blocks.first.map(blockText), "one\ntwo")
    }

    // MARK: Headings, rules

    func testHeadingsOneToSixKeepTheirLevel() {
        for level in 1 ... 6 {
            let blocks = rich(String(repeating: "#", count: level) + " Title")

            XCTAssertEqual(blocks.count, 1, "level \(level)")
            guard case .heading(let got, let headingRuns)? = blocks.first?.kind else {
                XCTFail("level \(level) is not a heading: \(blocks)")
                continue
            }
            XCTAssertEqual(got, level)
            XCTAssertEqual(runText(headingRuns), "Title")
        }
    }

    func testSevenHashesIsAParagraphNotAHeading() {
        let blocks = rich("####### x")

        XCTAssertEqual(blocks.map(kindName), ["paragraph"])
        XCTAssertEqual(blocks.first.map(blockText), "####### x")
    }

    func testAThematicBreakIsARule() {
        XCTAssertEqual(rich("above\n\n---\n\nbelow").map(kindName), ["paragraph", "rule", "paragraph"])
    }

    // MARK: Lists

    func testAnOrderedListKeepsItsStartingNumberInMarkerAndSpeech() {
        let blocks = rich("3. three\n4. four")

        XCTAssertEqual(blocks.map(kindName), ["listItem", "listItem"])
        let items = blocks.compactMap { block -> (String, String, String)? in
            if case .listItem(let marker, let spoken, let runs) = block.kind { return (marker, spoken, runText(runs)) }
            return nil
        }
        XCTAssertEqual(items.map { $0.0 }, ["3.", "4."])
        XCTAssertEqual(items.map { $0.1 }, ["3.", "4."])
        XCTAssertEqual(items.map { $0.2 }, ["three", "four"])
    }

    func testBulletsAreDotsAndAreSpokenAsBullet() {
        let blocks = rich("- one\n- two")

        for block in blocks {
            guard case .listItem(let marker, let spoken, _) = block.kind else { XCTFail("not a list item: \(block)"); continue }
            XCTAssertEqual(marker, "•")
            XCTAssertEqual(spoken, ReplyMarkdownCopy.spokenBullet)
            XCTAssertEqual(block.indent, 0)
        }
        XCTAssertEqual(blocks.count, 2)
    }

    func testNestedBulletsAlternateMarkersAndGainIndent() {
        let blocks = rich("- one\n  - two\n    - three")

        XCTAssertEqual(blocks.map(kindName), ["listItem", "listItem", "listItem"])
        XCTAssertEqual(blocks.map(\.indent), [0, 1, 2])
        let markers = blocks.compactMap { block -> String? in
            if case .listItem(let marker, _, _) = block.kind { return marker }
            return nil
        }
        XCTAssertEqual(markers, ["•", "◦", "•"])
        XCTAssertEqual(blocks.map(blockText), ["one", "two", "three"])
    }

    func testListNestingDeeperThanMaxIndentIsDrawnAtMaxIndentWithNoTextLost() {
        let levels = ReplyMarkdown.maxIndent + 4
        let text = (0 ..< levels).map { String(repeating: "  ", count: $0) + "- level\($0)" }.joined(separator: "\n")

        let blocks = rich(text)

        XCTAssertEqual(blocks.count, levels)
        XCTAssertEqual(blocks.map(blockText), (0 ..< levels).map { "level\($0)" })
        XCTAssertEqual(blocks.map(\.indent), (0 ..< levels).map { min($0, ReplyMarkdown.maxIndent) })
        XCTAssertEqual(blocks.map(\.indent).max(), ReplyMarkdown.maxIndent)
    }

    func testAListItemWithTwoParagraphsIsAnItemThenAParagraphOneLevelIn() {
        let blocks = rich("- first\n\n  second")

        XCTAssertEqual(blocks.map(kindName), ["listItem", "paragraph"])
        XCTAssertEqual(blocks.map(\.indent), [0, 1])
        XCTAssertEqual(blocks.map(blockText), ["first", "second"])
    }

    func testTaskItemsAreBoxesSpokenAsCheckedOrUnchecked() {
        let blocks = rich("- [ ] open\n- [x] done")

        let items = blocks.compactMap { block -> (String, String, String)? in
            if case .listItem(let marker, let spoken, let runs) = block.kind { return (marker, spoken, runText(runs)) }
            return nil
        }
        XCTAssertEqual(items.count, 2)
        XCTAssertEqual(items.map { $0.0 }, ["☐", "☑"])
        XCTAssertEqual(items.map { $0.1 }, ["Unchecked", "Checked"])
        XCTAssertEqual(items.map { $0.2 }, ["open", "done"])
    }

    // MARK: Quotes

    func testAQuoteHasQuoteDepthOne() {
        let blocks = rich("> quoted words")

        XCTAssertEqual(blocks.map(kindName), ["paragraph"])
        XCTAssertEqual(blocks.map(\.quoteDepth), [1])
        XCTAssertEqual(blocks.first.map(blockText), "quoted words")
    }

    func testAQuoteInAQuoteHasQuoteDepthTwo() {
        let blocks = rich("> outer\n>\n> > inner")

        XCTAssertEqual(blocks.map(blockText), ["outer", "inner"])
        XCTAssertEqual(blocks.map(\.quoteDepth), [1, 2])
    }

    func testAListInsideAQuoteKeepsTheQuoteDepthAndItsOwnIndent() {
        let blocks = rich("> - one\n>   - two")

        XCTAssertEqual(blocks.map(kindName), ["listItem", "listItem"])
        XCTAssertEqual(blocks.map(\.quoteDepth), [1, 1])
        XCTAssertEqual(blocks.map(\.indent), [0, 1])
        XCTAssertEqual(blocks.map(blockText), ["one", "two"])
    }

    // MARK: Code

    func testAFencedCodeBlockKeepsItsLanguageAndItsExactText() {
        let blocks = rich("```swift\n  let x = 1\n\n    let y = 2\n```")

        XCTAssertEqual(blocks.count, 1)
        guard case .code(let lang, let text)? = blocks.first?.kind else { return XCTFail("not code: \(blocks)") }
        XCTAssertEqual(lang, "swift")
        XCTAssertEqual(text, "  let x = 1\n\n    let y = 2")
    }

    func testATildeFenceIsCodeWithoutALanguage() {
        let blocks = rich("~~~\nplain *code*\n~~~")

        guard case .code(let lang, let text)? = blocks.first?.kind else { return XCTFail("not code: \(blocks)") }
        XCTAssertNil(lang)
        XCTAssertEqual(text, "plain *code*")
        XCTAssertEqual(blocks.count, 1)
    }

    func testAnIndentedCodeBlockIsCode() {
        let blocks = rich("intro\n\n    let a = 1\n    let b = 2")

        XCTAssertEqual(blocks.map(kindName), ["paragraph", "code"])
        guard case .code(let lang, let text)? = blocks.last?.kind else { return XCTFail("not code: \(blocks)") }
        XCTAssertNil(lang)
        XCTAssertEqual(text, "let a = 1\nlet b = 2")
    }

    func testAnUnclosedFenceRunsToTheEndOfTheTextAsCode() {
        let blocks = rich("before\n\n```py\nline one\nline two")

        XCTAssertEqual(blocks.map(kindName), ["paragraph", "code"])
        guard case .code(let lang, let text)? = blocks.last?.kind else { return XCTFail("not code: \(blocks)") }
        XCTAssertEqual(lang, "py")
        XCTAssertEqual(text, "line one\nline two")
    }

    // MARK: Tables

    func testATableIsOneRowPerDataRowEachCellLabelledWithItsHeader() {
        let blocks = rich("| Name | Qty |\n|---|---|\n| apple | 3 |\n| pear | 5 |")

        XCTAssertEqual(blocks.map(kindName), ["tableRow", "tableRow"])
        let rows = blocks.compactMap { block -> (cells: [ReplyTableCell], position: Int, count: Int)? in
            if case .tableRow(let cells, let position, let count) = block.kind { return (cells, position, count) }
            return nil
        }
        XCTAssertEqual(rows.map { $0.position }, [1, 2])
        XCTAssertEqual(rows.map { $0.count }, [2, 2])
        XCTAssertEqual(rows.map { $0.cells.map(\.header) }, [["Name", "Qty"], ["Name", "Qty"]])
        XCTAssertEqual(rows.map { $0.cells.map { runText($0.runs) } }, [["apple", "3"], ["pear", "5"]])
    }

    /// Foundation's parser (cmark-gfm) drops a cell past the header's column count before `ReplyMarkdown`
    /// sees it (PR check run 48783873525), so the spec'd "extra cells get an empty header" cannot happen:
    /// what remains is still header-labelled and nothing crashes.
    func testACellPastTheHeaderIsDroppedByTheParserAndTheRestStaysLabelled() {
        let blocks = rich("| a | b |\n|---|---|\n| 1 | 2 | 3 |")

        guard case .tableRow(let cells, _, _)? = blocks.first?.kind else { return XCTFail("not a table row: \(blocks)") }
        XCTAssertEqual(cells.map { runText($0.runs) }, ["1", "2"])
        XCTAssertEqual(cells.map(\.header), ["a", "b"])
    }

    func testBoldInATableCellIsKept() {
        let blocks = rich("| h |\n|---|\n| **x** y |")

        guard case .tableRow(let cells, _, _)? = blocks.first?.kind else { return XCTFail("not a table row: \(blocks)") }
        XCTAssertEqual(cells.first?.runs, [ReplyRun(text: "x", style: .bold), ReplyRun(text: " y", style: [])])
    }

    func testAHeaderOnlyTableIsOneRowOfTheHeaderCellsInBold() {
        let blocks = rich("| One | Two |\n|---|---|")

        XCTAssertEqual(blocks.map(kindName), ["tableRow"])
        guard case .tableRow(let cells, let position, let count)? = blocks.first?.kind else { return XCTFail("not a table row: \(blocks)") }
        XCTAssertEqual(position, 1)
        XCTAssertEqual(count, 1)
        XCTAssertEqual(cells.map { $0.runs }, [[ReplyRun(text: "One", style: .bold)], [ReplyRun(text: "Two", style: .bold)]])
        XCTAssertEqual(cells.map(\.header), ["", ""])
    }

    // MARK: Caps and the literal fallback

    func testTextOfExactlyTheByteCapIsRich() {
        let text = String(repeating: "a", count: ReplyMarkdown.maxRichUTF8)
        XCTAssertEqual(text.utf8.count, ReplyMarkdown.maxRichUTF8)

        guard case .rich = ReplyMarkdown.render(text) else { return XCTFail("at the cap is still rich") }
    }

    func testTextOneByteOverTheCapIsLiteralAndSanitised() {
        let prefix = "\u{1B}[31m*not bold*\u{202E} "
        let text = prefix + String(repeating: "a", count: ReplyMarkdown.maxRichUTF8 + 1 - prefix.utf8.count)
        XCTAssertEqual(text.utf8.count, ReplyMarkdown.maxRichUTF8 + 1)

        XCTAssertEqual(ReplyMarkdown.render(text), .literal(FoldTextSanitizer.sanitizeMultiline(text), reason: .tooLong))
    }

    func testMoreThanMaxBlocksIsLiteral() {
        let text = (0 ... ReplyMarkdown.maxBlocks).map { "p\($0)" }.joined(separator: "\n\n")

        guard case .literal(let shown, let reason) = ReplyMarkdown.render(text) else { return XCTFail("expected a literal") }
        XCTAssertEqual(reason, .tooManyBlocks)
        XCTAssertEqual(shown, FoldTextSanitizer.sanitizeMultiline(text))
    }

    func testExactlyMaxBlocksIsStillRich() {
        let text = (0 ..< ReplyMarkdown.maxBlocks).map { "p\($0)" }.joined(separator: "\n\n")

        XCTAssertEqual(rich(text).count, ReplyMarkdown.maxBlocks)
    }

    func testBlankTextIsLiteralBlank() {
        for text in ["", "   ", "\n\n", " \t\n  "] {
            guard case .literal(_, let reason) = ReplyMarkdown.render(text) else {
                XCTFail("expected a literal for \(text.debugDescription)")
                continue
            }
            XCTAssertEqual(reason, .blank, text.debugDescription)
        }
    }

    // MARK: Hostile nesting

    func testThirtyTwoKiBOfQuoteMarkersRendersAndKeepsTheTextAtAClampedDepth() {
        let tail = "tail-word"
        let text = String(repeating: "> ", count: (ReplyMarkdown.maxRichUTF8 - tail.utf8.count) / 2) + tail
        XCTAssertLessThanOrEqual(text.utf8.count, ReplyMarkdown.maxRichUTF8)

        let blocks = rich(text)

        XCTAssertTrue(blocks.contains { blockText($0).contains(tail) }, "the text under the quotes is kept")
        XCTAssertEqual(blocks.map(\.quoteDepth).max(), ReplyMarkdown.maxIndent)
        XCTAssertTrue(blocks.allSatisfy { $0.quoteDepth <= ReplyMarkdown.maxIndent && $0.indent <= ReplyMarkdown.maxIndent })
    }

    func testThirtyTwoKiBOfNestedBulletsRendersAndKeepsTheTextAtAClampedIndent() {
        let tail = "tail-word"
        let text = String(repeating: "- ", count: (ReplyMarkdown.maxRichUTF8 - tail.utf8.count) / 2) + tail
        XCTAssertLessThanOrEqual(text.utf8.count, ReplyMarkdown.maxRichUTF8)

        let blocks = rich(text)

        XCTAssertTrue(blocks.contains { blockText($0).contains(tail) }, "the text under the bullets is kept")
        XCTAssertEqual(blocks.map(\.indent).max(), ReplyMarkdown.maxIndent)
        XCTAssertTrue(blocks.allSatisfy { $0.quoteDepth <= ReplyMarkdown.maxIndent && $0.indent <= ReplyMarkdown.maxIndent })
    }

    func testHostileNestingCostsTheParserABoundedAmountOfWork() {
        let tail = "tail-word"
        let pairs = (ReplyMarkdown.maxRichUTF8 - tail.utf8.count) / 2
        for marker in ["> ", "- "] {
            let text = String(repeating: marker, count: pairs) + tail

            let counted = PlanMarkdown.parseCounting(text, softBreaks: .lineBreak)

            XCTAssertLessThan(counted.pathComponents, PlanMarkdown.maxPathWork, marker)
            XCTAssertFalse(counted.document.blocks.isEmpty, marker)
        }
    }

    // MARK: Hostile characters

    private static let hostile = "\u{202E}\u{2066}\u{200B}\u{FEFF}\u{1B}[31m"
    private static let forbiddenScalars: Set<UInt32> = [0x202E, 0x2066, 0x200B, 0xFEFF, 0x1B]

    private func assertClean(_ rendering: ReplyRendering, _ label: String, file: StaticString = #filePath, line: UInt = #line) {
        for string in allStrings(rendering) {
            for scalar in string.unicodeScalars where Self.forbiddenScalars.contains(scalar.value) {
                XCTFail("\(label): U+\(String(scalar.value, radix: 16, uppercase: true)) in \(string.prefix(60).debugDescription)",
                        file: file, line: line)
            }
            XCTAssertFalse(string.contains("[31m"), "\(label): escape debris in \(string.prefix(60).debugDescription)",
                           file: file, line: line)
        }
    }

    func testControlAndBidiCharactersNeverReachAnyDrawnString() {
        let h = Self.hostile
        let cases: [(label: String, text: String, shows: String)] = [
            ("paragraph", "pa\(h)ra", "para"),
            ("heading", "# he\(h)ad", "head"),
            ("list item", "- it\(h)em", "item"),
            ("table cell", "| h |\n|---|\n| ce\(h)ll |", "cell"),
            ("code block", "```\nco\(h)de\n```", "code"),
            ("link url", "[t](https://ex.com/p\(h)q)", "https://ex.com/pq"),
            ("image alt", "![al\(h)t](u)", "[image: alt]"),
        ]
        for (label, text, shows) in cases {
            let rendering = ReplyMarkdown.render(text)

            assertClean(rendering, label)
            XCTAssertTrue(plainText(rendering).contains(shows), "\(label): \(plainText(rendering).debugDescription)")
        }
    }

    func testControlAndBidiCharactersAreGoneFromEveryPlaceAtOnce() {
        let h = Self.hostile
        let text = """
        # he\(h)ad

        pa\(h)ra [t](https://ex.com/p\(h)q) ![al\(h)t](u)

        - it\(h)em

        | h |
        |---|
        | ce\(h)ll |

        ```sw\(h)ift
        co\(h)de
        ```
        """

        assertClean(ReplyMarkdown.render(text), "everything")
    }

    func testControlAndBidiCharactersAreGoneFromLiteralTextToo() {
        let h = Self.hostile
        let tooLong = "ab\(h)" + String(repeating: "c", count: ReplyMarkdown.maxRichUTF8)
        let tooMany = (0 ... ReplyMarkdown.maxBlocks).map { "p\($0)\(h)" }.joined(separator: "\n\n")

        for (label, text) in [("too long", tooLong), ("too many blocks", tooMany)] {
            let rendering = ReplyMarkdown.render(text)

            guard case .literal = rendering else { XCTFail("\(label): expected a literal"); continue }
            assertClean(rendering, label)
        }
    }

    // MARK: Links and images

    func testALinkShowsItsTextThenItsDestinationAsMutedTargetText() {
        XCTAssertEqual(firstRuns("[Pair](nostromo://pair?code=ABC)"),
                       [ReplyRun(text: "Pair", style: []),
                        ReplyRun(text: " (nostromo://pair?code=ABC)", style: .linkTarget)])
    }

    func testAnAutolinkShowsItsURLOnce() {
        let rendering = ReplyMarkdown.render("<https://example.com>")

        XCTAssertEqual(occurrences(of: "example.com", in: plainText(rendering)), 1, plainText(rendering))
    }

    func testALinkWhoseTextIsItsURLShowsItOnce() {
        let rendering = ReplyMarkdown.render("[https://a.b](https://a.b)")

        XCTAssertEqual(occurrences(of: "a.b", in: plainText(rendering)), 1, plainText(rendering))
    }

    func testALinkDestinationWithALineBreakOrBidiCharacterIsShownOnOneCleanLine() {
        let rendering = ReplyMarkdown.render("see [x](https://a.b/p&#10;q&#8238;r) now")

        let blocks = rich("see [x](https://a.b/p&#10;q&#8238;r) now")
        XCTAssertEqual(blocks.map(kindName), ["paragraph"])
        for run in blocks.flatMap(runs) where run.style.contains(.linkTarget) {
            XCTAssertFalse(run.text.contains("\n"), run.text.debugDescription)
            XCTAssertFalse(run.text.unicodeScalars.contains { $0.value == 0x202E }, run.text.debugDescription)
        }
        assertClean(rendering, "link target")
    }

    func testAnImageIsAPlaceholderWithItsAltTextAndNoURL() {
        let rendering = ReplyMarkdown.render("![diagram](https://evil.invalid/x.png)")

        XCTAssertEqual(firstRuns("![diagram](https://evil.invalid/x.png)"),
                       [ReplyRun(text: "[image: diagram]", style: .image)])
        XCTAssertFalse(plainText(rendering).contains("evil.invalid"))
    }

    func testAnImageWithoutAltTextIsJustImage() {
        XCTAssertEqual(firstRuns("![](u)"), [ReplyRun(text: "[image]", style: .image)])
    }

    // MARK: Raw HTML

    func testInlineHTMLIsNotInterpretedAndItsTextIsKept() {
        let blocks = rich("a <b>x</b> c")

        XCTAssertFalse(blocks.flatMap(runs).contains { $0.style.contains(.bold) })
        XCTAssertTrue(plainText(.rich(blocks)).contains("x"), plainText(.rich(blocks)))
    }

    func testAnHTMLBlockIsNotInterpretedAndItsTextIsKept() {
        let blocks = rich("<div>\nhello\n</div>")

        XCTAssertFalse(blocks.flatMap(runs).contains { $0.style.contains(.bold) })
        XCTAssertFalse(blocks.contains { kindName($0) == "heading" })
        XCTAssertTrue(plainText(.rich(blocks)).contains("hello"), plainText(.rich(blocks)))
    }

    // MARK: Determinism and identity

    func testTheSameTextRendersToTheSameValueWithTheSameIdsInDocumentOrder() {
        let text = "# Title\n\nsome **bold** words\n\n- one\n  - two\n\n> quoted\n\n```swift\nlet x = 1\n```\n\n| a |\n|---|\n| 1 |\n\n---\n"

        let first = ReplyMarkdown.render(text)
        let second = ReplyMarkdown.render(text)

        XCTAssertEqual(first, second)
        guard case .rich(let blocks) = first else { return XCTFail("expected a rich rendering") }
        XCTAssertGreaterThan(blocks.count, 5)
        XCTAssertEqual(blocks.map(\.id), Array(0 ..< blocks.count))
    }

    // MARK: Cache

    @MainActor
    func testTheCacheRendersTheSameTextOnce() {
        var rendered: [String] = []
        let cache = ReplyRenderingCache(capacity: 8) { text in
            rendered.append(text)
            return ReplyMarkdown.render(text)
        }

        let first = cache.rendering(for: "some **bold** text")
        let second = cache.rendering(for: "some **bold** text")

        XCTAssertEqual(rendered, ["some **bold** text"])
        XCTAssertEqual(first, second)
        XCTAssertEqual(first, ReplyMarkdown.render("some **bold** text"))
    }

    @MainActor
    func testTheCacheEvictsTheOldestTextWhenItIsFullAndKeepsTheOthers() {
        var rendered: [String] = []
        let cache = ReplyRenderingCache(capacity: 2) { text in
            rendered.append(text)
            return ReplyMarkdown.render(text)
        }

        _ = cache.rendering(for: "first")
        _ = cache.rendering(for: "second")
        _ = cache.rendering(for: "third")
        XCTAssertEqual(rendered, ["first", "second", "third"])

        _ = cache.rendering(for: "second")
        _ = cache.rendering(for: "third")
        XCTAssertEqual(rendered, ["first", "second", "third"], "the two newest are still cached")

        _ = cache.rendering(for: "first")
        XCTAssertEqual(rendered, ["first", "second", "third", "first"], "the oldest was evicted and renders again")
    }
}
