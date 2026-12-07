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

    // MARK: - Values as the pane produces them (Swift-native, through AnyDecodable)

    func testSwiftNativeValuesInsideAny() {
        let cases: [(Any, String)] = [
            (Int.max, "9223372036854775807"),
            (Int.min, "-9223372036854775808"),
            (123456789012345678, "123456789012345678"),
            (1_000_000_000_000_000, "1000000000000000"),
            (999_999_999_999_999, "999999999999999"),
            (true, "true"),
            (false, "false"),
            (1, "1"),
            (0, "0"),
            (NSNull(), "null"),
            (1.5, "1.5"),
            (1e21, "1e+21"),
        ]
        for (value, expected) in cases {
            XCTAssertEqual(PaneJSONText.string(for: value), expected, "value \(value)")
        }
    }

    func testNestedNativeValuesSortKeysAndKeepBigIntegers() {
        let value: [String: Any] = [
            "z": [123456789012345678, true, NSNull(), 1.5] as [Any],
            "a": ["n": Int.max, "m": 1e21] as [String: Any],
        ]
        XCTAssertEqual(PaneJSONText.string(for: value),
                       "{a: {m: 1e+21, n: 9223372036854775807}, z: [123456789012345678, true, null, 1.5]}")
    }

    // MARK: - Row by row against the daemon's fixtures

    private struct Frame: Decodable { let content: PaneContentWire }

    private func fixtureURLs() throws -> [URL] {
        var dir = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<5 { dir.deleteLastPathComponent() }
        dir.appendPathComponent("tests/fixtures/a2ui", isDirectory: true)
        let all = try FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)
        return all.filter { $0.lastPathComponent.hasPrefix("json_snapshot_") && $0.pathExtension == "json" }
            .sorted { $0.lastPathComponent < $1.lastPathComponent }
    }

    /// The differences from the daemon that remain, as "fixture/row": (daemon text, iOS text).
    /// A JSON `1.0` decodes as an integer (the decoder cannot tell `1` from `1.0`), so iOS prints `1`.
    private let knownDifferences: [String: (daemon: String, ios: String)] = [
        "json_snapshot_numbers.json/one_point_zero": ("1.0", "1"),
    ]

    func testHelperTextMatchesTheDaemonsRowsForEveryFixtureExceptNamedDifferences() throws {
        let urls = try fixtureURLs()
        XCTAssertFalse(urls.isEmpty, "no json_snapshot fixtures found")
        var seenDifferences: Set<String> = []
        for url in urls {
            let data = try Data(contentsOf: url)
            let frame = try JSONDecoder().decode(Frame.self, from: data)
            let value: Any
            switch frame.content {
            case .jsonSnapshot(let v): value = v
            case .describedInterface(_, let v): value = v
            default: XCTFail("\(url.lastPathComponent): not a json_snapshot"); continue
            }
            let root = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
            let messages = try XCTUnwrap((root["content"] as? [String: Any])?["interface"] as? [String: Any])["messages"] as? [[String: Any]]
            let model = try XCTUnwrap(messages?[2]["updateDataModel"] as? [String: Any])["value"] as? [String: Any]
            let rows = try XCTUnwrap(model?["rows"] as? [[String: String]])

            var mine: [(String, String)] = []
            if let dict = value as? [String: Any] {
                // The daemon sorts keys by their UTF-8 bytes.
                mine = dict.keys.sorted { Array($0.utf8).lexicographicallyPrecedes(Array($1.utf8)) }
                    .map { ($0, PaneJSONText.string(for: dict[$0] as Any)) }
            } else if let arr = value as? [Any] {
                mine = arr.enumerated().map { (String($0.offset), PaneJSONText.string(for: $0.element)) }
            } else {
                mine = [("value", PaneJSONText.string(for: value))]
            }
            XCTAssertEqual(mine.count, rows.count, url.lastPathComponent)
            for (row, theirs) in zip(rows, mine) {
                XCTAssertEqual(row["key"], theirs.0, url.lastPathComponent)
                let name = "\(url.lastPathComponent)/\(theirs.0)"
                let daemon = row["value"] ?? ""
                if let known = knownDifferences[name] {
                    XCTAssertEqual(daemon, known.daemon, name)
                    XCTAssertEqual(theirs.1, known.ios, name)
                    seenDifferences.insert(name)
                } else {
                    XCTAssertEqual(theirs.1, daemon, "new difference from the daemon at \(name)")
                }
            }
        }
        XCTAssertEqual(seenDifferences, Set(knownDifferences.keys), "a named difference no longer occurs: remove it")
    }
}
