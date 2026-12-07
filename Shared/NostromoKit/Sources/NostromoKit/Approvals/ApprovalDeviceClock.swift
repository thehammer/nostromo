// NostromoKit — ApprovalDeviceClock.swift
//
// The one time format for an answer a device gave: the Mac's approval card, the tool row and the log line all
// say "Allowed from <device> · <time>" with this time. Pure: no UI.

import Foundation

public enum ApprovalDeviceClock {
    /// `at_ms` in the short time style of `locale` and `timeZone` ("2:47 pm" in en_US, "14:47" in a 24-hour
    /// locale), with a lowercase am/pm marker where the locale has one.
    public static func string(atMs: UInt64, timeZone: TimeZone = .current, locale: Locale = .current) -> String {
        let formatter = DateFormatter()
        formatter.locale = locale
        formatter.timeZone = timeZone
        formatter.timeStyle = .short
        formatter.dateStyle = .none
        formatter.amSymbol = "am"
        formatter.pmSymbol = "pm"
        // A narrow no-break space before the marker (newer macOS) reads as a plain space.
        return formatter.string(from: Date(timeIntervalSince1970: TimeInterval(atMs) / 1000))
            .replacingOccurrences(of: "\u{202F}", with: " ")
    }
}
