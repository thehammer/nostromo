// NostromoKit — NewSessionForm.swift
//
// What the New session form holds and offers for one Mac. Pure: the choices are exactly the ones that
// Mac sent. Agent, project and label text are never logged.

import Foundation

/// What Create asks for. nil: not chosen, for the Mac to resolve.
public struct NewSessionRequest: Equatable {
    public let agent: String
    /// A folder name; nil is no codebase.
    public let project: String?
    public let model: String?
    public let effort: String?
    public let label: String?

    public init(agent: String, project: String?, model: String?, effort: String?, label: String?) {
        self.agent = agent
        self.project = project
        self.model = model
        self.effort = effort
        self.label = label
    }
}

public struct NewSessionForm: Equatable {

    public enum Field: Hashable {
        case agent, project, model, effort
    }

    public static let noCodebaseTitle = "No codebase"

    /// As typed.
    public var label = ""
    public private(set) var agents: [NewSessionAgentWire] = []
    public private(set) var projects: [String] = []
    public private(set) var agent: String?
    /// nil: no codebase.
    public private(set) var project: String?
    public private(set) var pickers = ModelPickerRules()
    /// What was chosen and is no longer offered, until it is picked again.
    public private(set) var wentAway: Set<Field> = []
    public private(set) var truncated = false

    private var catalog = ModelPickerRules.Catalog.empty

    public init() {}

    public var isLoaded: Bool { agent != nil }

    /// A Mac's choices on a fresh form: the default agent, the first project, untouched pickers.
    public mutating func load(_ options: NewSessionOptionsWire) {
        take(options)
        agent = defaultAgent(in: options)
        project = projects.first
        pickers = ModelPickerRules()
        followAgent()
        wentAway = []
    }

    /// The same Mac's choices again: what is still offered stays, the rest goes back to its default.
    public mutating func reload(_ options: NewSessionOptionsWire) {
        guard isLoaded else { return load(options) }
        var gone: Set<Field> = []
        let modelBefore = pickers.userTouchedModel ? pickers.selectedModel : nil
        let effortBefore = pickers.userTouchedEffort ? pickers.selectedEffort : nil
        take(options)
        if !agents.contains(where: { $0.name == agent }) {
            agent = defaultAgent(in: options)
            gone.insert(.agent)
        }
        if let chosen = project, !projects.contains(chosen) {
            project = projects.first
            gone.insert(.project)
        }
        followAgent()
        if let modelBefore, catalog.row(for: modelBefore) == nil {
            pickers.resetModel()
            gone.insert(.model)
        }
        if let effortBefore, pickers.selectedEffort != effortBefore {
            pickers.resetEffort()
            gone.insert(.effort)
        }
        wentAway = gone
    }

    /// The Mac changed: everything but the label goes.
    public mutating func clearChoices() {
        let kept = label
        self = NewSessionForm()
        label = kept
    }

    public mutating func pickAgent(_ name: String) {
        guard agents.contains(where: { $0.name == name }) else { return }
        agent = name
        wentAway.remove(.agent)
        followAgent()
    }

    public mutating func pickProject(_ name: String?) {
        guard name.map(projects.contains) ?? true else { return }
        project = name
        wentAway.remove(.project)
    }

    public mutating func pickModel(_ value: String?) {
        pickers.pickModel(value)
        wentAway.remove(.model)
    }

    public mutating func pickEffort(_ level: String?) {
        pickers.pickEffort(level)
        wentAway.remove(.effort)
    }

    /// No codebase first, always.
    public var projectChoices: [String?] { [nil] + projects.map(Optional.some) }

    /// The name the session gets without a label; "" before the choices are in.
    public var placeholder: String {
        agent.map { FocusNaming.defaultName(agent: $0, project: project) } ?? ""
    }

    public var displayName: String { FocusNaming.normalizedLabel(label) ?? placeholder }

    public var request: NewSessionRequest? {
        guard let agent else { return nil }
        let choice = pickers.deviceChoice
        return NewSessionRequest(agent: agent, project: project, model: choice.model, effort: choice.effort,
                                 label: FocusNaming.normalizedLabel(label))
    }

    // MARK: - Private

    private mutating func take(_ options: NewSessionOptionsWire) {
        agents = options.agents
        projects = options.projects
        truncated = options.truncated
        catalog = ModelPickerRules.Catalog(flat: options.models)
    }

    private func defaultAgent(in options: NewSessionOptionsWire) -> String? {
        let names = agents.map(\.name)
        if let wanted = options.defaultAgent, names.contains(wanted) { return wanted }
        return names.contains("claudia") ? "claudia" : names.first
    }

    private mutating func followAgent() {
        let start = agents.first { $0.name == agent }
        pickers.update(catalog: catalog, startModel: start?.model, startEffort: start?.effort)
    }
}
