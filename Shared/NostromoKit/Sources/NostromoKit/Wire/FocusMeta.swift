// NostromoKit — FocusMeta.swift
//
// Daemon-served projection of a focus. Mirrors `FocusMeta` in
// `src/ipc/protocol.rs`.

import Foundation

/// Daemon-served projection of a focus.
/// Mirrors `FocusMeta` in `src/ipc/protocol.rs`.
public struct FocusMeta: Decodable, Identifiable, Equatable {
    public var id: String { tag }
    public let tag:            String
    public let displayName:    String
    public let agentName:      String
    public let projectName:    String?
    public let org:            String?
    public let isBuiltIn:      Bool
    public let sessionSummary: String?
    /// The model and effort chosen when the focus was created. The daemon reads them only to
    /// create the focus's model record and omits them everywhere else.
    /// User-facing label (a Jira key or doc title). The daemon withholds it from every network
    /// peer today (`redact_meta` in `src/ipc/peer.rs`), so it is nil on the phone until that
    /// policy changes; the row builder honours it whenever it is present.
    public var label:          String? = nil
    public var initialModel:   String? = nil
    public var initialEffort:  String? = nil

    enum CodingKeys: String, CodingKey {
        case tag
        case displayName    = "display_name"
        case agentName      = "agent_name"
        case projectName    = "project_name"
        case org
        case isBuiltIn      = "is_built_in"
        case sessionSummary = "session_summary"
        case label
        case initialModel   = "initial_model"
        case initialEffort  = "initial_effort"
    }

    /// Org bucket for grouping; defaults like the Mac's `effectiveOrg`.
    public var effectiveOrg: String {
        if let org, !org.isEmpty { return org }
        return projectName == nil ? "Personal" : "Carefeed"
    }
}
