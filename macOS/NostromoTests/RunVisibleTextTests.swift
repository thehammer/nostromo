import XCTest
import AppKit

// `RunVisibleText`: the one function that decides which characters of a command a reader cannot see (or cannot
// tell from an ordinary one), shown by the sheet's field, its warning line, the directory label and the cards.
//
// Contract in brief:
//   * Every character that can make a command run something other than what it appears to say is shown as
//     `‹U+XXXX›` (4 hex digits at least, upper case) and has a name for the warning line: bidirectional
//     controls, zero-width and format characters, variation selectors, tag characters, interlinear
//     annotation characters, spaces that are not the plain space, line and paragraph separators, and every
//     control character except tab and newline.
//   * Ordinary text is untouched: letters, digits, the plain space, tab, newline, quotes, accents, CJK, emoji.
//   * The warning line names each kind once, with its count, in the order the kinds first appear.
//   * `occurrences` gives UTF-16 ranges (what a text view uses); `displayedLineCount` counts every break the
//     field draws.
//
// Table driven over the whole set: one assertion per scalar, so a failure names the character.

final class RunVisibleTextTests: XCTestCase {

    // MARK: The set

    private struct ScalarClass {
        let label: String
        let values: [UInt32]
        init(_ label: String, _ ranges: ClosedRange<UInt32>...) {
            self.label = label
            self.values = ranges.flatMap { Array($0) }
        }
    }

    /// Every scalar the contract says needs a look, by class.
    private let hiddenClasses: [ScalarClass] = [
        ScalarClass("bidirectional control",
                    0x202A...0x202E, 0x2066...0x2069, 0x200E...0x200F, 0x061C...0x061C),
        ScalarClass("zero-width or format character",
                    0x200B...0x200D, 0x2060...0x2064, 0x2065...0x206F, 0xFEFF...0xFEFF, 0x00AD...0x00AD,
                    0x180E...0x180E, 0x034F...0x034F, 0x17B4...0x17B5, 0x115F...0x115F, 0x1160...0x1160,
                    0x3164...0x3164, 0xFFA0...0xFFA0, 0x2800...0x2800, 0xFFFC...0xFFFC),
        ScalarClass("variation selector", 0xFE00...0xFE0F, 0xE0100...0xE01EF),
        ScalarClass("tag character", 0xE0000...0xE007F),
        ScalarClass("interlinear annotation character", 0xFFF9...0xFFFB),
        ScalarClass("space that is not the plain space",
                    0x00A0...0x00A0, 0x1680...0x1680, 0x2000...0x200A, 0x202F...0x202F, 0x205F...0x205F,
                    0x3000...0x3000),
        ScalarClass("line break the shell does not read as one", 0x2028...0x2029, 0x0085...0x0085),
        // Tab (0x09) and newline (0x0A) are ordinary.
        ScalarClass("C0 control", 0x00...0x08, 0x0B...0x1F),
        ScalarClass("delete", 0x7F...0x7F),
        ScalarClass("C1 control", 0x80...0x9F),
    ]

    private func hex(_ value: UInt32) -> String {
        let digits = String(value, radix: 16, uppercase: true)
        return "U+" + String(repeating: "0", count: max(0, 4 - digits.count)) + digits
    }

    /// `‹U+XXXX›`, built here (U+2039 and U+203A) so the test does not share the source's literal.
    private func marker(_ value: UInt32) -> String { "\u{2039}" + hex(value) + "\u{203A}" }

    private func scalar(_ value: UInt32) -> Unicode.Scalar { Unicode.Scalar(value)! }

    // MARK: A. Every hidden scalar is marked and named

    func testEveryHiddenScalarIsShownAsAMarkerOfItsCodePoint() {
        var checked = 0
        for group in hiddenClasses {
            for value in group.values {
                let shown = RunVisibleText.visible(String(scalar(value)))
                XCTAssertEqual(shown, marker(value), "\(hex(value)) (\(group.label)) is not shown as its marker")
                checked += 1
            }
        }
        XCTAssertGreaterThan(checked, 400, "harness: the table covers the whole set")
    }

    func testEveryHiddenScalarHasAName() {
        for group in hiddenClasses {
            for value in group.values {
                let name = RunVisibleText.name(for: scalar(value))
                XCTAssertNotNil(name, "\(hex(value)) (\(group.label)) has no name, so no warning would name it")
                XCTAssertFalse(name?.isEmpty ?? false, "\(hex(value)) (\(group.label)) has an empty name")
            }
        }
    }

    func testEveryOtherDefaultIgnorableAndUnassignedScalarIsMarkedToo() {
        // Not in the named table: the Unicode properties catch them (Mongolian free variation selectors, musical
        // format controls, an unassigned code point), so a character no renderer draws is never silently run.
        for value: UInt32 in [0x180B, 0x180C, 0x180D, 0x180F, 0x1D173, 0x1D17A, 0x0378] {
            XCTAssertNotNil(RunVisibleText.name(for: scalar(value)), "\(hex(value)) must be marked")
            XCTAssertEqual(RunVisibleText.visible(String(scalar(value))), marker(value))
        }
    }

    func testAMarkerUsesAtLeastFourUpperCaseHexDigitsAndMoreForALargeCodePoint() {
        XCTAssertEqual(RunVisibleText.visible("\u{0000}"), "\u{2039}U+0000\u{203A}")
        XCTAssertEqual(RunVisibleText.visible("\u{202E}"), "\u{2039}U+202E\u{203A}", "upper case")
        XCTAssertEqual(RunVisibleText.visible("\u{FEFF}"), "\u{2039}U+FEFF\u{203A}")
        XCTAssertEqual(RunVisibleText.visible("\u{E0041}"), "\u{2039}U+E0041\u{203A}", "five digits for a tag character")
        XCTAssertEqual(RunVisibleText.visible("\u{E01EF}"), "\u{2039}U+E01EF\u{203A}")
    }

    func testEachHiddenCharacterInAStringIsMarkedAndTheRestIsKept() {
        XCTAssertEqual(RunVisibleText.visible("echo a\u{202E}b\u{200B}c"),
                       "echo a" + marker(0x202E) + "b" + marker(0x200B) + "c")
        XCTAssertEqual(RunVisibleText.visible("a\r\nb"), "a" + marker(0x0D) + "\nb", "the CR is marked, the LF is a newline")
    }

    // MARK: A. Ordinary text is untouched

    func testOrdinaryTextIsNotChanged() {
        let ordinary: [(String, String)] = [
            ("lower case", "abcdefghijklmnopqrstuvwxyz"),
            ("upper case", "ABCDEFGHIJKLMNOPQRSTUVWXYZ"),
            ("digits", "0123456789"),
            ("the plain space", "a b  c"),
            ("a tab", "a\tb"),
            ("a newline", "a\nb\n"),
            ("quotes and punctuation", "it's \"quoted\" `tick` {[(<>)]} $HOME ~/x ; | & \\ # !"),
            ("accents", "caf\u{E9} na\u{EF}ve \u{DC}ber"),
            ("a combining accent", "e\u{301}"),
            ("CJK", "\u{65E5}\u{672C}\u{8A9E} \u{4E2D}\u{6587}"),
            ("an emoji", "\u{1F600} \u{1F680}"),
            ("a smart quote and a dash typed on purpose", "\u{201C}x\u{201D} \u{2013}"),
        ]
        for (label, text) in ordinary {
            XCTAssertEqual(RunVisibleText.visible(text), text, "\(label) was changed")
            XCTAssertNil(RunVisibleText.warning(for: text), "\(label) draws a warning")
            XCTAssertTrue(RunVisibleText.occurrences(in: text).isEmpty, "\(label) has an occurrence")
        }
    }

    func testEveryPrintableAsciiScalarTabAndNewlineIsOrdinary() {
        for value in UInt32(0x20)...UInt32(0x7E) {
            XCTAssertNil(RunVisibleText.name(for: scalar(value)), "\(hex(value)) is named")
            XCTAssertEqual(RunVisibleText.visible(String(scalar(value))), String(scalar(value)), "\(hex(value)) is marked")
        }
        for (label, value) in [("tab", UInt32(0x09)), ("newline", UInt32(0x0A))] {
            XCTAssertNil(RunVisibleText.name(for: scalar(value)), "\(label) is named")
            XCTAssertEqual(RunVisibleText.visible(String(scalar(value))), String(scalar(value)), "\(label) is marked")
        }
    }

    func testATabAndANewlineAreShownAsTyped() {
        XCTAssertEqual(RunVisibleText.visible("a\tb\n"), "a\tb\n")
    }

    func testAVariationSelectorAfterAnEmojiIsMarkedBecauseItIsOneOfTheHiddenCharacters() {
        // U+FE0F (emoji presentation) is a variation selector, so it IS marked, even on a heart: it is
        // invisible and it changes how the text before it looks. The emoji itself is ordinary.
        XCTAssertEqual(RunVisibleText.visible("\u{2764}\u{FE0F}"), "\u{2764}" + marker(0xFE0F))
        XCTAssertEqual(RunVisibleText.visible("\u{1F600}"), "\u{1F600}")
        XCTAssertEqual(RunVisibleText.warning(for: "\u{2764}\u{FE0F}")?.contains("variation selector"), true)
    }

    // MARK: A. Names

    func testTheNamesOfTheCharactersThatMatterMost() {
        let names: [(UInt32, String)] = [
            (0x202E, "right-to-left override"),
            (0x200B, "zero-width space"),
            (0x000D, "carriage return"),
            (0x001B, "escape"),
            (0x00A0, "no-break space"),
            (0x2028, "line separator"),
            (0x0085, "next line"),
        ]
        for (value, expected) in names {
            XCTAssertEqual(RunVisibleText.name(for: scalar(value)), expected, hex(value))
        }
    }

    // MARK: A. Findings and the warning line

    func testFindingsCountEachKindInTheOrderItFirstAppears() {
        let found = RunVisibleText.findings(in: "\u{200B}x\u{202E}y\u{200B}z\u{202E}\u{202E}")

        XCTAssertEqual(found.map { "\($0.count) \($0.name)" }, ["2 zero-width space", "3 right-to-left override"])
    }

    func testFindingsOfOrdinaryTextAreEmpty() {
        XCTAssertTrue(RunVisibleText.findings(in: "echo \"hi\"\tthere\n").isEmpty)
    }

    func testTheWarningIsNilForOrdinaryText() {
        XCTAssertNil(RunVisibleText.warning(for: ""))
        XCTAssertNil(RunVisibleText.warning(for: "echo hi\n\tdone"))
    }

    func testTheWarningNamesEachKindWithItsCount() {
        XCTAssertEqual(RunVisibleText.warning(for: "a\u{202E}b\u{200B}c\u{200B}"),
                       "Contains 1 right-to-left override, 2 zero-width spaces")
    }

    func testTheWarningSaysOneInTheSingularAndMoreInThePlural() {
        XCTAssertEqual(RunVisibleText.warning(for: "a\rb"), "Contains 1 carriage return")
        XCTAssertEqual(RunVisibleText.warning(for: "a\rb\rc"), "Contains 2 carriage returns")
        XCTAssertEqual(RunVisibleText.warning(for: "a\u{200B}b\u{200B}c\u{200B}"), "Contains 3 zero-width spaces")
    }

    func testTheSameKindInDifferentScalarsCountsTogetherAndDifferentKindsDoNot() {
        // U+FE00 and U+FE0F are both variation selectors: one kind, two of it.
        let together = RunVisibleText.findings(in: "a\u{FE00}b\u{FE0F}")
        XCTAssertEqual(together.count, 1, "one kind: \(together)")
        XCTAssertEqual(together.first?.count, 2)

        // U+200B (zero-width space) and U+200C (zero-width non-joiner) are two kinds.
        let apart = RunVisibleText.findings(in: "a\u{200B}b\u{200C}")
        XCTAssertEqual(apart.count, 2, "two kinds: \(apart)")
        XCTAssertEqual(apart.map(\.count), [1, 1])
        XCTAssertEqual(RunVisibleText.findings(in: "\u{200B}\u{200B}").map(\.count), [2], "the very same scalar twice")
    }

    // MARK: A. Where they are

    func testOccurrencesGiveUTF16RangesAndATagCharacterIsTwoUnitsLong() {
        // a(0) U+E0041 (1-2) b(3) U+200B(4)
        let found = RunVisibleText.occurrences(in: "a\u{E0041}b\u{200B}")

        XCTAssertEqual(found.map(\.range), [NSRange(location: 1, length: 2), NSRange(location: 4, length: 1)])
        XCTAssertEqual(found.map(\.scalar.value), [0xE0041, 0x200B])
    }

    func testOccurrencesAfterAnAstralCharacterAreOffsetByItsTwoUnits() {
        // The emoji is two UTF-16 units and not hidden; the override sits right after it.
        let found = RunVisibleText.occurrences(in: "\u{1F600}\u{202E}x\u{1F600}\u{200B}")

        XCTAssertEqual(found.map(\.range), [NSRange(location: 2, length: 1), NSRange(location: 6, length: 1)])
    }

    func testOccurrencesCarryTheNameOfTheCharacter() {
        let found = RunVisibleText.occurrences(in: "\u{202E}\u{200B}")
        XCTAssertEqual(found.map(\.name), ["right-to-left override", "zero-width space"])
        XCTAssertEqual(found.map(\.range.location), [0, 1])
    }

    // MARK: A. Lines

    func testTheDisplayedLineCount() {
        let cases: [(String, Int)] = [
            ("", 0),
            ("a", 1),
            ("a\n", 2),
            ("a\r\nb", 2),
            ("a\rb", 2),
            ("a\u{2028}b", 2),
            ("a\u{0085}b\u{2029}c", 3),
            ("a\n\nb", 3),
            ("a\r\n\r\nb", 3),
        ]
        for (text, expected) in cases {
            XCTAssertEqual(RunVisibleText.displayedLineCount(text), expected, "for \(text.debugDescription)")
        }
    }

    // MARK: A. The cards use the same function

    func testTheCardsShowTextExactlyAsRunVisibleTextDoes() {
        let mixed = "echo a\u{202E}b\u{200B}c\u{00A0}d\r\ne\u{1B}f\u{E0041}g\u{2028}h \u{1F600} caf\u{E9}"

        XCTAssertEqual(RunResultCardView.visible(mixed), RunVisibleText.visible(mixed))
    }

    func testACardsCollapsedLineMarksACarriageReturnInTheFirstLine() {
        XCTAssertEqual(RunResultCardView.firstLine(of: "echo a\rb\nsecond line"), "echo a" + marker(0x0D) + "b")
    }
}
