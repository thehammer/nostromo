#if !os(tvOS)
// NostromoKit — DiagClock.swift
//
// The diagnostics' only source of time: monotonic milliseconds. Nothing in `Diagnostics/` reads the
// wall-clock date or hour, so a snapshot says how long, never when. Tests inject a manual clock.

import Foundation

public protocol DiagClock: Sendable {
    /// Monotonic milliseconds since an arbitrary origin.
    var nowMs: UInt64 { get }
}

public struct SystemDiagClock: DiagClock {
    public init() {}

    public var nowMs: UInt64 { DispatchTime.now().uptimeNanoseconds / 1_000_000 }
}
#endif
