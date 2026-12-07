// NostromoKit — PaneJSONTextTests.swift
//
// "The pane JSON fallback shows what the JSON said." What these guard (`PaneJSONText.string(for:)`):
//   * null shows `null`; true and false show `true` and `false`; the NUMBERS 1 and 0 show `1` and `0`
//     (main's old logic printed 1 and 0 as true and false, because `JSONSerialization` hands every
//     number back as an NSNumber and a Swift `as? Bool` cast succeeds for 0 and 1);
//   * an integral number shows without a fraction, a fractional one as a Double;
//   * a string shows as it is; an array as `[a, b]`; an object as `{k: v, ...}` with its keys sorted,
//     nested values in the same form.
//
// Every value is decoded from real JSON text, the way the app gets it, never built by hand.

import XCTest
@testable import NostromoKit

final class PaneJSONTextTests: XCTestCase {

    private func text(_ json: String) throws -> String {
        let value = try JSONSerialization.jsonObject(with: Data(json.utf8), options: [.fragmentsAllowed])
        return PaneJSONText.string(for: value)
    }

    func testNullShowsAsNull() throws {
        XCTAssertEqual(try text("null"), "null")
    }

    func testTrueAndFalseShowAsWords() throws {
        XCTAssertEqual(try text("true"), "true")
        XCTAssertEqual(try text("false"), "false")
    }

    func testTheNumbersOneAndZeroShowAsNumbersNotBooleans() throws {
        XCTAssertEqual(try text("1"), "1")
        XCTAssertEqual(try text("0"), "0")
    }

    func testOneAndZeroInsideAnObjectStayNumbersAndTrueFalseStayBooleans() throws {
        XCTAssertEqual(try text(#"{"n":1,"z":0,"t":true,"f":false}"#), "{f: false, n: 1, t: true, z: 0}")
    }

    func testAnIntegralNumberShowsWithoutAFractionAndAFractionalOneAsADouble() throws {
        XCTAssertEqual(try text("42"), "42")
        XCTAssertEqual(try text("-7"), "-7")
        XCTAssertEqual(try text("1.5"), "1.5")
        XCTAssertEqual(try text("2.0"), "2")
    }

    func testAStringShowsAsItIs() throws {
        XCTAssertEqual(try text(#""hello, \"world\"""#), #"hello, "world""#)
        XCTAssertEqual(try text(#""""#), "")
    }

    func testAnArrayShowsItsValuesInOrderInBrackets() throws {
        XCTAssertEqual(try text(#"[1,"a",null,true,1.5]"#), "[1, a, null, true, 1.5]")
        XCTAssertEqual(try text("[]"), "[]")
    }

    func testAnObjectShowsItsKeysSorted() throws {
        XCTAssertEqual(try text(#"{"b":1,"a":2,"c":3}"#), "{a: 2, b: 1, c: 3}")
        XCTAssertEqual(try text("{}"), "{}")
    }

    func testNestedArraysAndObjectsShowInTheSameForm() throws {
        XCTAssertEqual(try text(#"{"a":[1,null,true],"b":{"z":0,"y":"s"}}"#), "{a: [1, null, true], b: {y: s, z: 0}}")
    }
}
