#if !os(tvOS)
// NostromoKit — ClientDiagnosticsReport.swift
//
// The frame that carries a performance snapshot to the Mac daemon: `client_diagnostics_report`. Numbers and
// closed enum values only (see `ClientDiagSnapshot`). Nothing sends it yet; the golden frame is
// `tests/fixtures/client_diag/client-diagnostics-report.json`.

import Foundation

public struct ClientDiagnosticsReport: Encodable, Equatable, Sendable {
    public let type_ = "client_diagnostics_report"
    public let seq: UInt32
    public let snapshot: ClientDiagSnapshot

    public init(seq: UInt32, snapshot: ClientDiagSnapshot) {
        self.seq = seq
        self.snapshot = snapshot
    }

    enum CodingKeys: String, CodingKey {
        case type_ = "type"
        case seq
        case snapshot
    }

    /// Compact with sorted keys (byte-stable).
    public func encodedJSON() -> Data {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        return (try? encoder.encode(self)) ?? Data()
    }
}
#endif
