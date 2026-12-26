// NostromoKit — TvKeepAwake.swift
//
// "Keep the TV awake" (D8): on by default, and the idle timer is disabled only while the wall is in front.
// The setting is the one thing the wall stores (a preference, never content). The app's `KeepAwake` applies it
// to the system; the rule is here so macOS tests can pin it.

import Foundation

public enum TvKeepAwake {
    /// True only when the person left the setting on AND the wall is in front.
    public static func idleTimerDisabled(settingOn: Bool, inFront: Bool) -> Bool { settingOn && inFront }
}

public struct TvKeepAwakeSetting {
    public static let key = "tv.keep-awake"

    private let defaults: UserDefaults

    public init(defaults: UserDefaults = .standard) { self.defaults = defaults }

    /// On until the person turns it off.
    public var isOn: Bool {
        get { defaults.object(forKey: Self.key) as? Bool ?? true }
        nonmutating set { defaults.set(newValue, forKey: Self.key) }
    }
}
