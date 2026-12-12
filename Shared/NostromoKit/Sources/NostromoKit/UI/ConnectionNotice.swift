// NostromoKit — ConnectionNotice.swift
//
// What the connection line at the top of the phone says, decided from plain values so it can be
// tested with a fixed clock, calendar and locale. The view only draws the result.

import Foundation

public enum ConnectionNotice: Equatable {
    /// Nothing to say.
    case none
    /// A quiet line while connecting over content that is last-known: "Connecting… showing 2:41 PM".
    case connecting(String)
    /// The server cannot be reached: the banner text and, when content is stale, "Showing 2:41 PM".
    case unreachable(banner: String, age: String?)
    /// iOS's Local Network permission blocks the address.
    case localNetworkDenied
    /// The server refuses plaintext: secure this device (`SecurityCopy.secureConnectionNeededBanner`).
    case secureConnectionNeeded
    /// The pinned server showed another key (`SecurityCopy.serverKeyChangedBanner`). Never "can't
    /// reach", never unpaired.
    case serverKeyChanged(seen: String)

    public static let tryNow = "Try now"

    public static func line(state: ConnectionState, quiet: Bool, isStale: Bool, lastKnownAt: Date?,
                            now: Date, calendar: Calendar, locale: Locale,
                            unreachableBanner: String) -> ConnectionNotice {
        if quiet { return .none }
        let when = lastKnownAt.map { time($0, now: now, calendar: calendar, locale: locale) }
        switch state {
        case .connected, .notPaired:
            return .none
        case .connecting:
            guard isStale else { return .none }
            return .connecting(when.map { "Connecting… showing \($0)" } ?? "Connecting…")
        case .unreachable:
            return .unreachable(banner: unreachableBanner, age: isStale ? when.map { "Showing \($0)" } : nil)
        case .localNetworkDenied:
            return .localNetworkDenied
        case .secureConnectionNeeded:
            return .secureConnectionNeeded
        case .serverKeyChanged(let seen):
            return .serverKeyChanged(seen: seen)
        }
    }

    /// The time alone for today; the abbreviated date and time for an earlier day.
    static func time(_ date: Date, now: Date, calendar: Calendar, locale: Locale) -> String {
        var style = Date.FormatStyle(locale: locale, calendar: calendar, timeZone: calendar.timeZone)
        if calendar.isDate(date, inSameDayAs: now) {
            style = style.hour().minute()
        } else {
            style = style.month(.abbreviated).day().hour().minute()
        }
        return date.formatted(style)
    }
}
