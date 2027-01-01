// NostromoKit — NewSessionWire.swift
//
// What a paired iPhone or iPad is sent about starting a session on a Mac
// (`docs/new-session-from-devices.md`): each Mac's card, and the choices one Mac offers. Golden frames:
// `tests/fixtures/act/server-device-sessions-card.json` and `server-new-session-options.json`.

import Foundation

/// Where a Mac stands on sessions from devices. A word this build does not know is `unknown`, never open.
public enum NewSessionGate: String, Equatable {
    case open
    case switchedOff = "switched_off"
    case notPersonal = "not_personal"
    case notAccepted = "not_accepted"
    case unknown

    init(wire: String?) { self = wire.flatMap(NewSessionGate.init(rawValue:)) ?? .unknown }
}

/// One agent a Mac offers, with the model and effort it starts with.
public struct NewSessionAgentWire: Equatable, Decodable {
    public let name: String
    public let model: String?
    public let effort: String?

    public init(name: String, model: String? = nil, effort: String? = nil) {
        self.name = name
        self.model = model
        self.effort = effort
    }
}

/// `new_session_options`: the choices one Mac offers.
public struct NewSessionOptionsWire: Equatable {
    public let host: String?
    public let requestId: String
    public let gate: NewSessionGate
    public let agents: [NewSessionAgentWire]
    public let defaultAgent: String?
    /// Families first by rank, and newer versions among them under their full "claude-" names.
    public let models: [ModelFamilyWire]
    /// Folder names.
    public let projects: [String]
    /// The Mac had more than it sent.
    public let truncated: Bool

    public init(host: String?, requestId: String, gate: NewSessionGate, agents: [NewSessionAgentWire] = [],
                defaultAgent: String? = nil, models: [ModelFamilyWire] = [], projects: [String] = [],
                truncated: Bool = false) {
        self.host = host
        self.requestId = requestId
        self.gate = gate
        self.agents = agents
        self.defaultAgent = defaultAgent
        self.models = models
        self.projects = projects
        self.truncated = truncated
    }
}

/// `device_sessions_card`: whether one Mac takes sessions from devices. No card: its daemon is too old.
public struct DeviceSessionsCardWire: Equatable {
    public let host: String?
    public let supported: Bool
    public let gate: NewSessionGate

    public init(host: String?, supported: Bool, gate: NewSessionGate) {
        self.host = host
        self.supported = supported
        self.gate = gate
    }
}

extension ServerMsg {
    private struct NewSessionOptionsWrapper: Decodable {
        let host: String?
        let request_id: String
        let gate: String?
        let agents: [NewSessionAgentWire]?
        let default_agent: String?
        let models: [ModelFamilyWire]?
        let projects: [String]?
        let truncated: Bool?
    }
    private struct DeviceSessionsCardWrapper: Decodable {
        let host: String?
        let supported: Bool?
        let gate: String?
    }

    /// The two frames above; `nil` for any other type string. Malformed is `.unknown`, never a throw.
    static func decodeNewSessionFrame(type_: String, data: Data) -> ServerMsg? {
        let dec = JSONDecoder()
        switch type_ {
        case "new_session_options":
            guard let m = try? dec.decode(NewSessionOptionsWrapper.self, from: data) else { return .unknown }
            return .newSessionOptions(NewSessionOptionsWire(
                host: m.host, requestId: m.request_id, gate: NewSessionGate(wire: m.gate),
                agents: m.agents ?? [], defaultAgent: m.default_agent, models: m.models ?? [],
                projects: m.projects ?? [], truncated: m.truncated ?? false))
        case "device_sessions_card":
            guard let m = try? dec.decode(DeviceSessionsCardWrapper.self, from: data) else { return .unknown }
            return .deviceSessionsCard(DeviceSessionsCardWire(
                host: m.host, supported: m.supported ?? false, gate: NewSessionGate(wire: m.gate)))
        default:
            return nil
        }
    }
}
