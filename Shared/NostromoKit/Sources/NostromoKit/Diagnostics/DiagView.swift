#if !os(tvOS)
// NostromoKit — DiagView.swift
//
// The closed set of views whose body runs are counted. A view is named by one of these, never by a tag,
// a title or any text from the screen. An unknown value (a newer app, an older reader) decodes as `other`.

import Foundation

public enum DiagView: String, Codable, CaseIterable, Sendable {
    case chatContent = "chat_content"
    case transcriptRows = "transcript_rows"
    case composer
    case waitingList = "waiting_list"
    case queueList = "queue_list"
    case focusList = "focus_list"
    case rootTabs = "root_tabs"
    /// One `TurnCard` body run (the hosted chat's and the paired machine's transcript rows).
    case turnCard = "turn_card"
    /// Not a view: one publish of `HostedChatStore.turns`, the change that redraws the transcript.
    case chatTurnsChanged = "chat_turns_changed"
    /// Not a view: one turn delta `HostedChatStore` applied. Deltas arrive faster than the turns are
    /// published (`chatTurnsChanged`), so the two side by side show the coalescing.
    case chatDeltas = "chat_deltas"
    case other

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = DiagView(rawValue: raw) ?? .other
    }
}

public enum DiagThermal: String, Codable, CaseIterable, Sendable {
    case nominal, fair, serious, critical, unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = DiagThermal(rawValue: raw) ?? .unknown
    }
}

public enum DiagReason: String, Codable, CaseIterable, Sendable {
    case periodic, manual
}

public enum DiagOSFamily: String, Codable, CaseIterable, Sendable {
    case ios, ipados, unknown

    public init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = DiagOSFamily(rawValue: raw) ?? .unknown
    }
}
#endif
