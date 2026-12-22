// NostromoKit — ClientDiagnosticsResult.swift
//
// The daemon's answer to a `client_diagnostics_report`: `client_diagnostics_result {seq, outcome}`.
// Golden frame: `tests/fixtures/client_diag/client-diagnostics-result.json`.

import Foundation

public enum DiagReportOutcome: String, Equatable, Sendable {
    case stored
    case rateLimited = "rate_limited"
    case oversize
    case invalid
    case unsupportedSchema = "unsupported_schema"
    case notAllowed = "not_allowed"
    /// A word this build does not know.
    case unknown

    init(wire: String) { self = DiagReportOutcome(rawValue: wire) ?? .unknown }
}

struct ClientDiagnosticsResultWrapper: Decodable {
    let seq: UInt32
    let outcome: String
}
