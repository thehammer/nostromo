#if !os(tvOS)
// NostromoKit — ClientDiagSnapshot.swift
//
// The performance snapshot, schema v1 (S1-S9 in `docs/client-diagnostics.md`). Snake_case keys, integers
// only (no floats, so the golden fixtures are byte-stable across Swift and Rust), no free text anywhere:
// every string is a closed enum value or a validated identifier. Golden fixtures: `tests/fixtures/client_diag/`.
//
// Series values are `UInt16` (saturating): halving the size of five 60-value series (headroom
// under the 16 KiB bound; 300 one-second values would not fit at `UInt32`), and a 5-second bucket never gets near 65535 of anything this measures.

import Foundation

public struct ClientDiagSnapshot: Codable, Equatable, Sendable {
    public static let schemaVersion = 1
    public static let bucketSeconds: UInt32 = 5
    public static let maxEncodedBytes = 16 * 1024

    public var schema: Int
    public var reason: DiagReason
    public var windowS: UInt32
    public var bucketS: UInt32
    public var app: App
    public var os: OS
    public var device: Device
    public var state: State
    public var mainThread: MainThread
    public var composer: Composer
    public var renders: [RenderRow]
    public var series: Series
    public var metrickit: DiagMetricKitSummary?

    enum CodingKeys: String, CodingKey {
        case schema, reason, app, os, device, state, composer, renders, series, metrickit
        case windowS = "window_s"
        case bucketS = "bucket_s"
        case mainThread = "main_thread"
    }

    /// Compact with sorted keys (byte-stable); `pretty` adds indentation for display.
    public func encodedJSON(pretty: Bool = false) -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = pretty ? [.sortedKeys, .prettyPrinted] : [.sortedKeys]
        // The types hold only integers, booleans, enums and validated strings; encoding cannot fail.
        return (try? encoder.encode(self)) ?? Data()
    }

    /// Decoding re-validates the text fields (`DiagIdentity`'s validators): anything else reads as `unknown`.
    public struct App: Codable, Equatable, Sendable {
        public private(set) var version: String
        public private(set) var build: String
        public private(set) var commit: String
        public private(set) var dirty: Bool

        init(version: String, build: String, commit: String, dirty: Bool) {
            self.version = version
            self.build = build
            self.commit = commit
            self.dirty = dirty
        }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            let build = BuildIdentity(
                commit: (try? c.decode(String.self, forKey: .commit)) ?? DiagIdentity.unknownValue,
                date: DiagIdentity.unknownValue,
                dirty: (try? c.decode(Bool.self, forKey: .dirty)) ?? false)
            self.init(
                version: Self.validated(c, .version, DiagIdentity.isValidVersion),
                build: Self.validated(c, .build, DiagIdentity.isValidBuild),
                commit: build.commit, dirty: build.dirty)
        }

        enum CodingKeys: String, CodingKey { case version, build, commit, dirty }

        fileprivate static func validated<K: CodingKey>(
            _ c: KeyedDecodingContainer<K>, _ key: K, _ isValid: (String) -> Bool
        ) -> String {
            guard let s = try? c.decode(String.self, forKey: key), isValid(s) else { return DiagIdentity.unknownValue }
            return s
        }
    }

    public struct OS: Codable, Equatable, Sendable {
        public private(set) var family: DiagOSFamily
        public private(set) var version: String

        init(family: DiagOSFamily, version: String) {
            self.family = family
            self.version = version
        }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            self.init(
                family: (try? c.decode(DiagOSFamily.self, forKey: .family)) ?? .unknown,
                version: App.validated(c, .version, DiagIdentity.isValidVersion))
        }

        enum CodingKeys: String, CodingKey { case family, version }
    }

    public struct Device: Codable, Equatable, Sendable {
        public private(set) var model: String

        init(model: String) { self.model = model }

        public init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            self.init(model: App.validated(c, .model, DiagIdentity.isValidModel))
        }

        enum CodingKeys: String, CodingKey { case model }
    }

    public struct State: Codable, Equatable, Sendable {
        public var thermal: DiagThermal
        public var lowPower: Bool
        public var memoryFootprintMb: UInt32
        public var memoryAvailableMb: UInt32
        public var foregroundS: UInt32

        enum CodingKeys: String, CodingKey {
            case thermal
            case lowPower = "low_power"
            case memoryFootprintMb = "memory_footprint_mb"
            case memoryAvailableMb = "memory_available_mb"
            case foregroundS = "foreground_s"
        }
    }

    public struct MainThread: Codable, Equatable, Sendable {
        public var probes: UInt32
        public var hangs100ms: UInt32
        public var hangs250ms: UInt32
        public var maxMs: UInt32
        public var p50Ms: UInt32
        public var p95Ms: UInt32

        enum CodingKeys: String, CodingKey {
            case probes
            case hangs100ms = "hangs_100ms"
            case hangs250ms = "hangs_250ms"
            case maxMs = "max_ms"
            case p50Ms = "p50_ms"
            case p95Ms = "p95_ms"
        }
    }

    public struct Composer: Codable, Equatable, Sendable {
        public var keystrokes: UInt32
        public var frameP50Ms: UInt32
        public var frameP95Ms: UInt32
        public var frameMaxMs: UInt32
        public var updateP95Ms: UInt32
        public var updateMaxMs: UInt32

        enum CodingKeys: String, CodingKey {
            case keystrokes
            case frameP50Ms = "frame_p50_ms"
            case frameP95Ms = "frame_p95_ms"
            case frameMaxMs = "frame_max_ms"
            case updateP95Ms = "update_p95_ms"
            case updateMaxMs = "update_max_ms"
        }
    }

    public struct RenderRow: Codable, Equatable, Sendable {
        public var view: DiagView
        public var count: UInt32
        public var peakPerS: UInt32
        /// Renders per foreground second, times ten.
        public var meanPerSX10: UInt32

        enum CodingKeys: String, CodingKey {
            case view, count
            case peakPerS = "peak_per_s"
            case meanPerSX10 = "mean_per_s_x10"
        }
    }

    /// Equal-length arrays, one value per `bucketS` seconds, oldest first.
    public struct Series: Codable, Equatable, Sendable {
        public var hangs100ms: [UInt16]
        public var mainMaxMs: [UInt16]
        public var keystrokes: [UInt16]
        public var keyFrameMaxMs: [UInt16]
        public var renders: [UInt16]

        enum CodingKeys: String, CodingKey {
            case hangs100ms = "hangs_100ms"
            case mainMaxMs = "main_max_ms"
            case keystrokes
            case keyFrameMaxMs = "key_frame_max_ms"
            case renders
        }
    }
}

/// MetricKit's numbers (delivered about daily), or nil when none has arrived. Any field may be nil.
public struct DiagMetricKitSummary: Codable, Equatable, Sendable {
    public var periodH: UInt32?
    public var hangCount: UInt32?
    public var hangMaxMs: UInt32?
    public var hangTotalMs: UInt32?
    public var cpuTimeS: UInt32?
    public var launchP50Ms: UInt32?
    public var resumeP50Ms: UInt32?
    public var scrollHitchMsPerS: UInt32?

    public init(
        periodH: UInt32? = nil, hangCount: UInt32? = nil, hangMaxMs: UInt32? = nil, hangTotalMs: UInt32? = nil,
        cpuTimeS: UInt32? = nil, launchP50Ms: UInt32? = nil, resumeP50Ms: UInt32? = nil,
        scrollHitchMsPerS: UInt32? = nil
    ) {
        self.periodH = periodH
        self.hangCount = hangCount
        self.hangMaxMs = hangMaxMs
        self.hangTotalMs = hangTotalMs
        self.cpuTimeS = cpuTimeS
        self.launchP50Ms = launchP50Ms
        self.resumeP50Ms = resumeP50Ms
        self.scrollHitchMsPerS = scrollHitchMsPerS
    }

    enum CodingKeys: String, CodingKey {
        case periodH = "period_h"
        case hangCount = "hang_count"
        case hangMaxMs = "hang_max_ms"
        case hangTotalMs = "hang_total_ms"
        case cpuTimeS = "cpu_time_s"
        case launchP50Ms = "launch_p50_ms"
        case resumeP50Ms = "resume_p50_ms"
        case scrollHitchMsPerS = "scroll_hitch_ms_per_s"
    }

    /// Every key is written, `null` when absent, so the shape never varies.
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(periodH, forKey: .periodH)
        try c.encode(hangCount, forKey: .hangCount)
        try c.encode(hangMaxMs, forKey: .hangMaxMs)
        try c.encode(hangTotalMs, forKey: .hangTotalMs)
        try c.encode(cpuTimeS, forKey: .cpuTimeS)
        try c.encode(launchP50Ms, forKey: .launchP50Ms)
        try c.encode(resumeP50Ms, forKey: .resumeP50Ms)
        try c.encode(scrollHitchMsPerS, forKey: .scrollHitchMsPerS)
    }
}

extension ClientDiagSnapshot {
    /// `metrickit` is written as `null` when absent.
    public func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(schema, forKey: .schema)
        try c.encode(reason, forKey: .reason)
        try c.encode(windowS, forKey: .windowS)
        try c.encode(bucketS, forKey: .bucketS)
        try c.encode(app, forKey: .app)
        try c.encode(os, forKey: .os)
        try c.encode(device, forKey: .device)
        try c.encode(state, forKey: .state)
        try c.encode(mainThread, forKey: .mainThread)
        try c.encode(composer, forKey: .composer)
        try c.encode(renders, forKey: .renders)
        try c.encode(series, forKey: .series)
        try c.encode(metrickit, forKey: .metrickit)
    }
}
#endif
