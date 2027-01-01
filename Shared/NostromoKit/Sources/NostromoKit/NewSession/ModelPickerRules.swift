// NostromoKit — ModelPickerRules.swift
//
// The rules of the Model and Effort pickers of a new session, shared by the Mac's create-focus sheet
// and the phone's New session form. Pure: no views, no store.
//
// Both pickers start on what a new session of the selected agent would get and follow the agent until
// the user touches one; from then on the user's choice stays. An effort needs a model to attach to.

import Foundation

/// Names and levels both pickers use.
public enum ModelNaming {
    /// The effort levels the CLI is known to offer, cheapest first.
    public static let effortLevels = ["low", "medium", "high", "xhigh", "max"]
    /// What sets a newer version's row apart from its family's.
    public static let newerHint = "newer than the default"

    /// The family name of a model: an alias, a pinned full name (`claude-sonnet-5-5`) or `default`.
    /// A name with no recognisable family word is capitalised as it stands.
    public static func familyName(forModel model: String) -> String {
        let words = model.split(separator: "-").map(String.init)
        let word: String
        if model.hasPrefix("claude-") {
            // The first word that starts with a letter ("claude-3-5-sonnet" has digits first).
            word = words.dropFirst().first { $0.first?.isLetter == true } ?? model
        } else {
            word = model
        }
        return word.prefix(1).uppercased() + word.dropFirst()
    }

    /// The newer versions of `family` (a lower-case alias), in the order sent.
    public static func newerVersions(of family: String, in newer: [ModelFamilyWire]) -> [ModelFamilyWire] {
        newer.filter { familyName(forModel: $0.alias).lowercased() == family }
    }
}

public struct ModelPickerRules: Equatable {

    public struct Catalog: Equatable {
        /// Cheapest first.
        public let families: [ModelFamilyWire]
        /// Versions newer than their family's default; each `alias` is a full name.
        public let newer: [ModelFamilyWire]

        public init(families: [ModelFamilyWire], newer: [ModelFamilyWire] = []) {
            self.families = families.sorted { $0.rank < $1.rank }
            self.newer = newer
        }

        /// One list, as `new_session_options` sends it: a full "claude-" name is a newer version.
        public init(flat: [ModelFamilyWire]) {
            self.init(families: flat.filter { !$0.alias.hasPrefix("claude-") },
                      newer: flat.filter { $0.alias.hasPrefix("claude-") })
        }

        public static let empty = Catalog(families: [])

        /// The row, family or newer version, that asking for `alias` selects.
        public func row(for alias: String) -> ModelFamilyWire? {
            (families + newer).first { $0.alias == alias }
        }
    }

    public struct ModelRow: Equatable {
        /// nil: the "Default" row.
        public let value: String?
        public let title: String
    }

    public struct EffortRow: Equatable {
        /// nil: the "Default" row.
        public let value: String?
        public let title: String
        public let isEnabled: Bool
    }

    /// A model alias and an effort level, either may be nil.
    public struct Choice: Equatable {
        public var model: String?
        public var effort: String?

        public init(model: String?, effort: String?) {
            self.model = model
            self.effort = effort
        }
    }

    public static let cliDefaultTitle = "CLI default"
    public static let chooseModelFirst = "Choose a model first"

    public private(set) var userTouchedModel = false
    public private(set) var userTouchedEffort = false
    /// The alias (or newer version's full name) shown; nil for "Default".
    public private(set) var selectedModel: String?
    /// The level shown; nil for "Default".
    public private(set) var selectedEffort: String?

    private var catalog = Catalog.empty
    private var startModel: String?
    private var startEffort: String?

    public init() {}

    /// The catalogue or the selected agent changed. `start` is what a new session of that agent gets.
    public mutating func update(catalog: Catalog, startModel: String?, startEffort: String?) {
        self.catalog = catalog
        self.startModel = startModel
        self.startEffort = startEffort
        let model = userTouchedModel ? selectedModel : startModel
        selectedModel = model.flatMap(rowAlias(for:))
        keepEffort(userTouchedEffort ? selectedEffort : (userTouchedModel ? nil : startEffort))
    }

    /// The user picked a row of the Model picker.
    public mutating func pickModel(_ value: String?) {
        guard modelRows.contains(where: { $0.value == value }) else { return }
        userTouchedModel = true
        selectedModel = value
        keepEffort(selectedEffort)
    }

    /// The user picked a row of the Effort picker. A disabled picker or row cannot be picked.
    public mutating func pickEffort(_ level: String?) {
        guard isEffortEnabled, effortRows.contains(where: { $0.value == level && $0.isEnabled }) else { return }
        userTouchedEffort = true
        selectedEffort = level
    }

    /// Back to following the agent.
    public mutating func resetModel() {
        userTouchedModel = false
        update(catalog: catalog, startModel: startModel, startEffort: startEffort)
    }

    public mutating func resetEffort() {
        userTouchedEffort = false
        update(catalog: catalog, startModel: startModel, startEffort: startEffort)
    }

    public var modelRows: [ModelRow] {
        var rows = [ModelRow(value: nil, title: defaultModelTitle)]
        for family in catalog.families {
            rows.append(ModelRow(value: family.alias, title: family.displayName))
            for version in ModelNaming.newerVersions(of: family.alias, in: catalog.newer) {
                rows.append(ModelRow(value: version.alias,
                                     title: "\(version.displayName) \u{2014} \(ModelNaming.newerHint)"))
            }
        }
        return rows
    }

    public var effortRows: [EffortRow] {
        // A known model offers only the levels it lists (none at all: no effort support); "Default",
        // or a model the catalogue lacks, offers every level.
        let row = effortModel.flatMap(catalogRow(for:))
        return [EffortRow(value: nil, title: "Default", isEnabled: true)] + ModelNaming.effortLevels.map { level in
            EffortRow(value: level, title: level, isEnabled: row?.efforts.contains(level) ?? true)
        }
    }

    public var isEffortEnabled: Bool { effortModel != nil }

    /// What the Mac's sheet creates with: nil when the user touched neither picker.
    public var choice: Choice? {
        guard userTouchedModel || userTouchedEffort else { return nil }
        // Effort needs a model to attach to; "Default" falls back to the agent's own.
        return Choice(model: selectedModel ?? startModel, effort: selectedEffort)
    }

    /// What a device sends: an untouched pick is absent, for the Mac to resolve itself.
    public var deviceChoice: Choice {
        let effort = userTouchedModel || userTouchedEffort ? selectedEffort : nil
        var model = userTouchedModel ? selectedModel : nil
        // A Mac checks an effort sent alone against the row of the agent's own model. Where no row names
        // that model (an older pinned version), send the row shown, or the effort could never be taken.
        if model == nil, effort != nil, let startModel,
           !(catalog.families + catalog.newer).contains(where: { $0.alias == startModel || $0.resolved == startModel }) {
            model = selectedModel
        }
        return Choice(model: model, effort: effort)
    }

    // MARK: - Private

    /// The model an effort attaches to.
    private var effortModel: String? { selectedModel ?? startModel }

    /// "Agent default (Sonnet)" when the agent starts on a model of its own, else "CLI default".
    private var defaultModelTitle: String {
        guard let startModel else { return Self.cliDefaultTitle }
        let name = catalogRow(for: startModel)?.displayName ?? ModelNaming.familyName(forModel: startModel)
        return "Agent default (\(name))"
    }

    /// The row `model` (an alias or a full name) selects: its own, if it has one, else its family's.
    private func rowAlias(for model: String) -> String? {
        if catalog.row(for: model) != nil { return model }
        let family = ModelNaming.familyName(forModel: model).lowercased()
        return catalog.families.first { $0.alias == family }?.alias
    }

    private func catalogRow(for model: String) -> ModelFamilyWire? {
        rowAlias(for: model).flatMap { catalog.row(for: $0) }
    }

    /// `level` when the model takes it, else "Default". With no model at all, an effort picked earlier goes.
    private mutating func keepEffort(_ level: String?) {
        let takes = isEffortEnabled && effortRows.contains { $0.value == level && $0.isEnabled }
        selectedEffort = takes ? level : nil
    }
}
