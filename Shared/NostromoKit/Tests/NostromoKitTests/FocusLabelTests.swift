// NostromoKit — FocusLabelTests.swift
//
// `FocusLabel.normalized` is a copy of the Mac's `Focus.normalizedLabel`
// (macOS/Nostromo/Data/Models.swift). The cases below are copied from
// macOS/NostromoTests/FocusLabelTests.swift so the two cannot drift: if you change a
// rule on one side, change both tables.

import XCTest
@testable import NostromoKit

final class FocusLabelTests: XCTestCase {

    // MARK: - normalized (same table as the Mac)

    func testMaxLengthIsSixty() {
        XCTAssertEqual(FocusLabel.maxLength, 60)
    }

    func testNilIsNil() {
        XCTAssertNil(FocusLabel.normalized(nil))
    }

    /// Mutation: skip the empty check -> "" comes back as "".
    func testBlankInputsAreNil() {
        for raw in ["", " ", "     ", "\n", "\t", " \n\t \r\n "] {
            XCTAssertNil(FocusLabel.normalized(raw), "blank input \(raw.debugDescription) means 'no label'")
        }
    }

    func testTrimsSurroundingWhitespaceAndNewlines() {
        XCTAssertEqual(FocusLabel.normalized("  Hotfix  "), "Hotfix")
        XCTAssertEqual(FocusLabel.normalized("\n\tHotfix\n"), "Hotfix")
    }

    func testKeepsInteriorSpacesAndCase() {
        XCTAssertEqual(FocusLabel.normalized("  Login  Flow v2 "), "Login  Flow v2")
    }

    /// One class at a time, so a rule that misses a class fails by name.
    func testDropsControlBidiZeroWidthAndSeparatorCharacters() {
        let classes: [(String, String)] = [
            ("control", "A\u{01}B\u{7F}C"),
            ("bidi override", "A\u{202E}B\u{202A}C\u{202D}"),
            ("bidi isolate", "A\u{2066}B\u{2069}C"),
            ("direction mark", "A\u{200E}B\u{200F}C"),
            ("zero width", "A\u{200B}B\u{200C}C\u{200D}\u{FEFF}"),
        ]
        for (name, raw) in classes {
            XCTAssertEqual(FocusLabel.normalized(raw), "ABC", name)
        }
        XCTAssertEqual(FocusLabel.normalized("A\u{2028}B\u{2029}C"), "A B C", "separators become spaces")
        XCTAssertEqual(FocusLabel.normalized("A\nB\r\nC\tD"), "A B  C D", "line breaks and tabs become spaces")
        XCTAssertNil(FocusLabel.normalized("\u{200B}\u{202E}"), "nothing visible left means no label")
    }

    func testAtExactlyTheLimitIsKeptWhole() {
        let sixty = String(repeating: "a", count: 60)
        XCTAssertEqual(FocusLabel.normalized(sixty), sixty)
    }

    func testOverTheLimitIsCappedAtSixtyCharacters() {
        XCTAssertEqual(FocusLabel.normalized(String(repeating: "a", count: 61)), String(repeating: "a", count: 60))
        XCTAssertEqual(FocusLabel.normalized(String(repeating: "b", count: 500))?.count, 60)
    }

    func testCapCountsCharactersNotBytes() {
        let result = FocusLabel.normalized(String(repeating: "😀", count: 70))
        XCTAssertEqual(result?.count, 60)
        XCTAssertEqual(result, String(repeating: "😀", count: 60), "capping must not split a character")
    }

    func testTrimsBeforeCappingSoPaddingDoesNotEatTheBudget() {
        let padded = String(repeating: " ", count: 10) + String(repeating: "x", count: 70)
        XCTAssertEqual(FocusLabel.normalized(padded), String(repeating: "x", count: 60))
    }

    func testResultIsAlwaysSettled() {
        let awkward = String(repeating: "a", count: 59) + " " + String(repeating: "b", count: 10)
        for raw in [awkward, "  Hotfix  ", String(repeating: "z", count: 200), "x"] {
            guard let once = FocusLabel.normalized(raw) else {
                XCTFail("\(raw.debugDescription) should normalize to a label"); continue
            }
            XCTAssertLessThanOrEqual(once.count, FocusLabel.maxLength)
            XCTAssertEqual(once, once.trimmingCharacters(in: .whitespacesAndNewlines))
            XCTAssertEqual(FocusLabel.normalized(once), once, "normalization is idempotent")
        }
    }

    // MARK: - oneLine

    /// Mutation: return the empty string instead of nil -> the blank cases fail.
    func testOneLineOfNilOrBlankIsNil() {
        XCTAssertNil(FocusLabel.oneLine(nil))
        for raw in ["", "   ", "\n", " \n \r\n\t "] {
            XCTAssertNil(FocusLabel.oneLine(raw), raw.debugDescription)
        }
    }

    func testOneLineLeavesASingleLineAlone() {
        XCTAssertEqual(FocusLabel.oneLine("Fixing login"), "Fixing login")
        XCTAssertEqual(FocusLabel.oneLine("a  b"), "a  b", "interior spacing is kept")
    }

    /// Mutation: join with "" or "\n", or drop the trim -> fails.
    func testOneLineJoinsLinesWithSingleSpaces() {
        XCTAssertEqual(FocusLabel.oneLine("a\nb"), "a b")
        XCTAssertEqual(FocusLabel.oneLine("a\r\nb"), "a b")
        XCTAssertEqual(FocusLabel.oneLine("  a  \n  b  "), "a b")
        XCTAssertEqual(FocusLabel.oneLine("a\n\n\nb"), "a b", "blank lines vanish")
        XCTAssertEqual(FocusLabel.oneLine("\nfirst\nsecond\n"), "first second")
    }

    /// Unlike a label, a summary is not capped (the row truncates it visually).
    /// Mutation: cap at 60 -> fails.
    func testOneLineDoesNotCapLength() {
        let long = String(repeating: "w", count: 200)
        XCTAssertEqual(FocusLabel.oneLine(long), long)
    }
}
