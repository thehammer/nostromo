// NostromoKit — PaneJSONText.swift
//
// The text the pane JSON fallback shows for a decoded JSON value (what `JSONSerialization` gives).
// Same output as the Mac's pane view: `null` for JSON null, `true`/`false` for booleans, and a
// number as its exact integer digits when it is an integer type, a floating-point one as a Double
// (integral ones below 1e15 without the fraction). `JSONSerialization` hands numbers back as
// `NSNumber`, which bridges to `Bool` for 0 and 1, so booleans are told apart by their CoreFoundation
// type, never by a Swift cast. Dictionary keys are sorted so the text is the same every time.

import Foundation

public enum PaneJSONText {

    public static func string(for value: Any) -> String {
        if value is NSNull { return "null" }
        if let s = value as? String { return s }
        if let n = value as? NSNumber { return string(for: n) }
        if let arr = value as? [Any] {
            return "[\(arr.map { string(for: $0) }.joined(separator: ", "))]"
        }
        if let dict = value as? [String: Any] {
            let pairs = dict.keys.sorted().map { "\($0): \(string(for: dict[$0] as Any))" }
            return "{\(pairs.joined(separator: ", "))}"
        }
        return "\(value)"
    }

    private static func string(for n: NSNumber) -> String {
        if CFGetTypeID(n) == CFBooleanGetTypeID() { return n.boolValue ? "true" : "false" }
        // An integer type prints its exact digits at any magnitude (the daemon does the same); only a
        // floating-point value goes through Double. `AnyDecodable` yields a native `Int` for a JSON
        // integer, and a value above `Int64.max` falls through its `Int` decode to a `Double`.
        if !CFNumberIsFloatType(n) { return n.stringValue }
        let d = n.doubleValue
        if d == d.rounded(), abs(d) < 1e15 { return "\(n.int64Value)" }
        return "\(d)"
    }
}
