// NostromoKit — PaneJSONText.swift
//
// The text the pane JSON fallback shows for a decoded JSON value (what `JSONSerialization` gives).
// Same output as the Mac's pane view: `null` for JSON null, `true`/`false` for booleans, and a
// number as its integer text when it is integral. `JSONSerialization` hands numbers back as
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
        let d = n.doubleValue
        if d == d.rounded(), abs(d) < 1e15 { return "\(n.int64Value)" }
        return "\(d)"
    }
}
