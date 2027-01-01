import AppKit
import Combine
import NostromoKit

/// The Model and Effort pickers of the create-focus sheet, as a controller the sheet owns. The rules are
/// `ModelPickerRules`, shared with the phone's New session form; this draws them in two popups.
///
/// Both start on what a new focus of the selected agent would get (its per-agent default, else
/// its declared model, else "Default": the CLI's). They follow the agent popup until the user
/// touches either one; from then on the user's choice stays whatever the agent popup does.
///
/// An untouched pair sends nothing (`choice` is nil): the daemon resolves the defaults itself
/// when it starts the session, so a declared or CLI-default focus is recorded as such.
///
/// An effort needs a model to attach to: with no model chosen and none resolved (no default, no
/// declared model), the Effort picker is disabled and shows "Default".
final class CreateFocusModelPickers {
    /// What the sheet hands to the new focus: model alias and effort level, either may be nil.
    typealias Choice = ModelPickerRules.Choice

    let modelPopup = NSPopUpButton()
    let effortPopup = NSPopUpButton()

    private let store: ModelStore
    private var agent: String?
    private var rules = ModelPickerRules()
    private var cancellables = Set<AnyCancellable>()

    init(store: ModelStore = .shared) {
        self.store = store
        for popup in [modelPopup, effortPopup] {
            popup.translatesAutoresizingMaskIntoConstraints = false
            popup.autoenablesItems = false
        }
        modelPopup.target = self
        modelPopup.action = #selector(modelPicked)
        effortPopup.target = self
        effortPopup.action = #selector(effortPicked)
        modelPopup.setAccessibilityLabel("Model")
        effortPopup.setAccessibilityLabel("Effort")
        reload()
        // A catalogue or defaults frame that arrives while the sheet is open.
        store.$catalog.dropFirst().sink { [weak self] _ in DispatchQueue.main.async { self?.reload() } }
            .store(in: &cancellables)
        store.$defaults.dropFirst().sink { [weak self] _ in DispatchQueue.main.async { self?.reload() } }
            .store(in: &cancellables)
    }

    /// The agent popup moved. Untouched pickers go to the new agent's start; touched ones stay.
    func agentChanged(to agent: String?) {
        self.agent = agent
        reload()
    }

    /// The choice to create the focus with, or nil when the user touched neither picker.
    var choice: Choice? { rules.choice }

    var userTouchedModel: Bool { rules.userTouchedModel }
    var userTouchedEffort: Bool { rules.userTouchedEffort }
    /// The alias (or newer version's full name) shown in the Model picker; nil for "Default".
    var selectedModel: String? { modelPopup.selectedItem?.representedObject as? String }
    /// The level shown in the Effort picker; nil for "Default".
    var selectedEffort: String? { effortPopup.selectedItem?.representedObject as? String }

    /// "Choose a model first": the Effort picker's tooltip while no model resolves.
    static let chooseModelFirstTooltip = ModelPickerRules.chooseModelFirst
    /// The Model picker's "Default" title when the agent has no model of its own.
    static let cliDefaultTitle = ModelPickerRules.cliDefaultTitle

    var modelTitles: [String] { modelPopup.itemTitles }
    var effortTitles: [String] { effortPopup.itemTitles }

    /// Pick a model as a click does (nil: "Default").
    func userPickModel(_ alias: String?) {
        guard let index = modelPopup.menu?.items.firstIndex(where: { ($0.representedObject as? String) == alias })
        else { return }
        modelPopup.selectItem(at: index)
        modelPicked()
    }

    /// Pick an effort level as a click does (nil: "Default").
    func userPickEffort(_ level: String?) {
        guard effortPopup.isEnabled, let index = effortPopup.menu?.items.firstIndex(where: { ($0.representedObject as? String) == level })
        else { return }
        effortPopup.selectItem(at: index)
        effortPicked()
    }

    // MARK: - Actions

    @objc private func modelPicked() {
        rules.pickModel(selectedModel)
        render()
    }

    @objc private func effortPicked() {
        rules.pickEffort(selectedEffort)
        render()
    }

    // MARK: - Content

    private func reload() {
        let start = agent.map { store.resolvedStart(agent: $0) } ?? (model: nil, effort: nil)
        let catalog = store.catalog.map { ModelPickerRules.Catalog(families: $0.families, newer: $0.newer) }
        rules.update(catalog: catalog ?? .empty, startModel: start.model, startEffort: start.effort)
        render()
    }

    private func render() {
        modelPopup.removeAllItems()
        for row in rules.modelRows { add(row.title, value: row.value, to: modelPopup) }
        select(rules.selectedModel, in: modelPopup)
        effortPopup.removeAllItems()
        for row in rules.effortRows { add(row.title, value: row.value, to: effortPopup).isEnabled = row.isEnabled }
        // No model to attach an effort to: the picker is off.
        effortPopup.isEnabled = rules.isEffortEnabled
        effortPopup.toolTip = rules.isEffortEnabled ? nil : Self.chooseModelFirstTooltip
        select(rules.selectedEffort, in: effortPopup)
    }

    @discardableResult
    private func add(_ title: String, value: String?, to popup: NSPopUpButton) -> NSMenuItem {
        popup.addItem(withTitle: title)
        let item = popup.lastItem!
        item.representedObject = value
        return item
    }

    private func select(_ value: String?, in popup: NSPopUpButton) {
        let index = popup.menu?.items.firstIndex { ($0.representedObject as? String) == value } ?? 0
        popup.selectItem(at: index)
    }
}
