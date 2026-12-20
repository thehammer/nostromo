import AppKit
import Combine

/// What the Appearance section needs of the app's one shared colour panel, so a test can stand in for it.
protocol ColourPanelControlling: AnyObject {
    var showsAlpha: Bool { get set }
    func orderOut()
}

/// `NSColorPanel.shared`. Ordering it out is not an activation: nothing here takes key or switches Spaces.
final class SharedColourPanel: ColourPanelControlling {
    var showsAlpha: Bool {
        get { NSColorPanel.shared.showsAlpha }
        set { NSColorPanel.shared.showsAlpha = newValue }
    }

    func orderOut() { NSColorPanel.shared.orderOut(nil) }
}

/// The well reports when it becomes the colour panel's target and when it lets go (a click on it, another
/// well, `deactivate()`), so the section can scope the panel's alpha and its own lifetime to that.
private final class BackdropColorWell: NSColorWell {
    var onActivate: (() -> Void)?
    var onDeactivate: (() -> Void)?

    override func activate(_ exclusive: Bool) {
        super.activate(exclusive)
        onActivate?()
    }

    override func deactivate() {
        super.deactivate()
        onDeactivate?()
    }
}

/// Settings ▸ Appearance: pane opacity, backdrop dim, backdrop source and colour, Restore Defaults, and the
/// notes that say when what is drawn differs from what was asked. Every control changes the store at once, so
/// every main window follows while a slider is dragged or a colour is picked; there is no Apply.
final class AppearanceSettingsViewController: NSViewController {
    let paneOpacitySlider = NSSlider(value: 70, minValue: 50, maxValue: 100, target: nil, action: nil)
    let backdropDimSlider = NSSlider(value: 70, minValue: 0, maxValue: 100, target: nil, action: nil)
    let paneOpacityLabel = NSTextField(labelWithString: "")
    let backdropDimLabel = NSTextField(labelWithString: "")
    let systemMaterialButton = NSButton(radioButtonWithTitle: "System material", target: nil, action: nil)
    let customColourButton = NSButton(radioButtonWithTitle: "Custom colour", target: nil, action: nil)
    let colorWell: NSColorWell = BackdropColorWell(style: .default)
    let sidebarRowStylePopUp = NSPopUpButton()
    let restoreButton = NSButton(title: "Restore Defaults", target: nil, action: nil)
    /// One line per note, hidden when there are none.
    let notesLabel = NSTextField(wrappingLabelWithString: "")

    /// Called when the notes change the section's natural size, so the panel can follow.
    var onContentSizeChange: (() -> Void)?

    private let store: AppearanceStore
    private let colourPanel: ColourPanelControlling
    private var cancellable: AnyCancellable?
    /// True from the well activating until it deactivates: the only time a colour from it is stored.
    private(set) var isEditingColour = false
    private var showsAlphaBeforeEditing = false

    private static let notesWidth: CGFloat = 460

    init(store: AppearanceStore = .shared, colourPanel: ColourPanelControlling = SharedColourPanel()) {
        self.store = store
        self.colourPanel = colourPanel
        super.init(nibName: nil, bundle: nil)
        title = "Appearance"
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    /// The notes for what is drawn, one per line, in the order shown.
    static func notes(for resolved: ResolvedAppearance) -> [String] {
        var lines: [String] = []
        if resolved.dimmedFurther { lines.append("Dimmed further to keep text readable.") }
        let flatRows = resolved.settings.sidebarRowStyle != .flat
        switch resolved.opaqueReason {
        case .none:               break
        case .reduceTransparency:
            lines.append("Reduce Transparency is on: panes are drawn opaque.")
            if flatRows { lines.append("Reduce Transparency is on: sidebar rows are drawn flat.") }
        case .increaseContrast:
            lines.append("Increase Contrast is on: panes are drawn opaque.")
            if flatRows { lines.append("Increase Contrast is on: sidebar rows are drawn flat.") }
        }
        if resolved.settings.paneOpacity < 1 {
            for kind in PaneKind.allCases where resolved.opaqueForSpeed.contains(kind) {
                lines.append("\(kind.pluralName) \(kind == .reviewSide ? "is" : "are") drawn opaque for speed.")
            }
        }
        return lines
    }

    override func loadView() {
        // The colour panel opens over the full-screen window.
        NSColorPanel.shared.collectionBehavior.formUnion([.fullScreenAuxiliary, .moveToActiveSpace])

        configureSlider(paneOpacitySlider, label: "Pane opacity", action: #selector(paneOpacityChanged(_:)))
        configureSlider(backdropDimSlider, label: "Backdrop dim", action: #selector(backdropDimChanged(_:)))
        for label in [paneOpacityLabel, backdropDimLabel] {
            label.alignment = .right
            label.font = .monospacedDigitSystemFont(ofSize: NSFont.systemFontSize, weight: .regular)
            label.widthAnchor.constraint(equalToConstant: 44).isActive = true
        }
        for button in [systemMaterialButton, customColourButton] {
            button.target = self
            button.action = #selector(backdropSourceChosen(_:))
        }
        if let well = colorWell as? BackdropColorWell {
            well.onActivate = { [weak self] in self?.colorWellActivated() }
            well.onDeactivate = { [weak self] in self?.colorWellDeactivated() }
        }
        colorWell.isContinuous = true
        colorWell.target = self
        colorWell.action = #selector(colorChosen(_:))
        colorWell.setAccessibilityLabel("Custom backdrop colour")
        for style in SidebarRowStyle.allCases {
            sidebarRowStylePopUp.addItem(withTitle: style.title)
            sidebarRowStylePopUp.lastItem?.representedObject = style.rawValue
        }
        sidebarRowStylePopUp.target = self
        sidebarRowStylePopUp.action = #selector(sidebarRowStyleChosen(_:))
        sidebarRowStylePopUp.setAccessibilityLabel("Sidebar rows")
        restoreButton.target = self
        restoreButton.action = #selector(restoreDefaults(_:))
        notesLabel.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        notesLabel.textColor = .secondaryLabelColor
        notesLabel.preferredMaxLayoutWidth = Self.notesWidth
        notesLabel.maximumNumberOfLines = 0

        let grid = NSGridView(views: [
            [Self.rowLabel("Pane opacity"), NSStackView(views: [paneOpacitySlider, paneOpacityLabel])],
            [Self.rowLabel("Backdrop dim"), NSStackView(views: [backdropDimSlider, backdropDimLabel])],
            [Self.rowLabel("Backdrop"), Self.column([systemMaterialButton, customColourButton])],
            [Self.rowLabel("Colour"), colorWell],
            [Self.rowLabel("Sidebar rows"), sidebarRowStylePopUp],
            [NSGridCell.emptyContentView, restoreButton],
        ])
        grid.column(at: 0).xPlacement = .trailing
        grid.column(at: 1).xPlacement = .leading
        grid.rowSpacing = 12
        grid.columnSpacing = 12

        let column = NSStackView(views: [grid, notesLabel])
        column.orientation = .vertical
        column.alignment = .leading
        column.spacing = 14
        column.translatesAutoresizingMaskIntoConstraints = false
        let container = NSView()
        container.addSubview(column)
        NSLayoutConstraint.activate([
            column.topAnchor.constraint(equalTo: container.topAnchor, constant: 24),
            column.leadingAnchor.constraint(equalTo: container.leadingAnchor, constant: 24),
            column.trailingAnchor.constraint(lessThanOrEqualTo: container.trailingAnchor, constant: -24),
            column.bottomAnchor.constraint(equalTo: container.bottomAnchor, constant: -24),
            container.widthAnchor.constraint(greaterThanOrEqualToConstant: 520),
        ])
        view = container

        cancellable = store.$resolved.sink { [weak self] resolved in self?.refresh(resolved) }
        container.layoutSubtreeIfNeeded()
        preferredContentSize = container.fittingSize
    }

    // MARK: - The colour panel's lifetime

    /// The well became the panel's target: the panel shows no alpha (the backdrop is always opaque) until
    /// the well lets go.
    func colorWellActivated() {
        guard !isEditingColour else { return }
        isEditingColour = true
        showsAlphaBeforeEditing = colourPanel.showsAlpha
        colourPanel.showsAlpha = false
    }

    /// The well let go: restore the panel's alpha and put it away, since this well was the one driving it.
    func colorWellDeactivated() {
        guard isEditingColour else { return }
        isEditingColour = false
        colourPanel.showsAlpha = showsAlphaBeforeEditing
        colourPanel.orderOut()
    }

    /// Settings closed, or lost key to something other than the colour panel.
    func settingsDidDismiss() {
        endColourEditing()
    }

    private func endColourEditing() {
        colorWell.deactivate()
        colorWellDeactivated()   // the well may not have been active to the system, but was to us
    }

    // MARK: - Actions

    @objc private func paneOpacityChanged(_ sender: NSSlider) {
        store.setPaneOpacity(sender.doubleValue / 100)
    }

    @objc private func backdropDimChanged(_ sender: NSSlider) {
        store.setBackdropDim(sender.doubleValue / 100)
    }

    @objc private func backdropSourceChosen(_ sender: NSButton) {
        let source: BackdropSource = sender === customColourButton ? .customColor : .systemMaterial
        if source != .customColor { endColourEditing() }
        store.setBackdrop(source)
    }

    @objc private func colorChosen(_ sender: NSColorWell) {
        guard isEditingColour, store.settings.backdrop == .customColor else { return }
        // The panel can hand over a colour in a display space: the store keeps sRGB components.
        store.setCustomColor(sender.color.usingColorSpace(.sRGB) ?? sender.color)
    }

    @objc private func sidebarRowStyleChosen(_ sender: NSPopUpButton) {
        guard let raw = sender.selectedItem?.representedObject as? String, let style = SidebarRowStyle(rawValue: raw) else { return }
        store.setSidebarRowStyle(style)
    }

    @objc private func restoreDefaults(_ sender: Any?) {
        endColourEditing()
        store.restoreDefaults()
    }

    // MARK: - Refresh

    /// Brings every control to `resolved` (the value the publisher passed: `store.resolved` still holds the
    /// previous one while a `@Published` sink runs).
    private func refresh(_ resolved: ResolvedAppearance) {
        let settings = resolved.settings
        set(paneOpacitySlider, to: settings.paneOpacity * 100, label: paneOpacityLabel)
        set(backdropDimSlider, to: settings.backdropDim * 100, label: backdropDimLabel)
        let custom = settings.backdrop == .customColor
        systemMaterialButton.state = custom ? .off : .on
        customColourButton.state = custom ? .on : .off
        colorWell.isEnabled = custom
        // The stored choice, not the drawn one: under an accessibility override the rows are flat and a note says so.
        if let index = sidebarRowStylePopUp.itemArray.firstIndex(where: { $0.representedObject as? String == settings.sidebarRowStyle.rawValue }) {
            sidebarRowStylePopUp.selectItem(at: index)
        }
        // Not while the colour is being picked: setting the well's colour back could nudge what the panel shows.
        let current = AppearanceRGB((colorWell.color.usingColorSpace(.sRGB) ?? colorWell.color))
        if !Self.close(current, settings.customColor) { colorWell.color = settings.customColor.nsColor }

        let lines = Self.notes(for: resolved)
        let text = lines.joined(separator: "\n")
        notesLabel.isHidden = lines.isEmpty
        if notesLabel.stringValue != text {
            notesLabel.stringValue = text
            if isViewLoaded {
                view.layoutSubtreeIfNeeded()
                preferredContentSize = view.fittingSize
                onContentSizeChange?()
            }
        }
    }

    private func set(_ slider: NSSlider, to value: Double, label: NSTextField) {
        if abs(slider.doubleValue - value) > 1e-6 { slider.doubleValue = value }
        let percent = Int(value.rounded())
        label.stringValue = "\(percent)%"
        slider.setAccessibilityValueDescription("\(percent) percent")
    }

    private static func close(_ a: AppearanceRGB, _ b: AppearanceRGB) -> Bool {
        abs(a.r - b.r) < 1e-4 && abs(a.g - b.g) < 1e-4 && abs(a.b - b.b) < 1e-4
    }

    // MARK: - Building

    private func configureSlider(_ slider: NSSlider, label: String, action: Selector) {
        slider.isContinuous = true
        slider.target = self
        slider.action = action
        slider.setAccessibilityLabel(label)
        slider.widthAnchor.constraint(equalToConstant: 240).isActive = true
    }

    private static func rowLabel(_ text: String) -> NSTextField {
        NSTextField(labelWithString: text)
    }

    private static func column(_ views: [NSView]) -> NSStackView {
        let stack = NSStackView(views: views)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 6
        return stack
    }
}
