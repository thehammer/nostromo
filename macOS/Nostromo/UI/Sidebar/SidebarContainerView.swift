import AppKit

/// The sidebar's one view: a column (toggle only) that grows into the panel (header + the focus list).
/// Lives at the window's leading edge, full height; its width is driven by `SidebarController`.
/// The 160 pt list is clipped while the container is narrower, never laid out narrower.
final class SidebarContainerView: NSView {

    let toggleButton = NSButton()
    let pinButton = NSButton()
    let titleLabel = NSTextField(labelWithString: "Focuses")

    /// The width constraint `SidebarController` animates.
    private(set) var widthConstraint: NSLayoutConstraint!

    var onToggle: (() -> Void)?
    var onPin: (() -> Void)?
    var onDidMoveToWindow: (() -> Void)?

    private let tabBar: TabBarView
    private let columnBackground = SidebarContainerView.solidView()
    private let opaqueBackground = SidebarContainerView.solidView()
    /// The material behind the unpinned panel, and the dark scrim that sits in it.
    let glassBackground: NSView
    let scrim = SidebarContainerView.solidView(Theme.bgBar.withAlphaComponent(SidebarGlass.scrimAlpha))
    private let trailingBorder = SidebarContainerView.solidView(Theme.borderInactive)

    init(tabBar: TabBarView) {
        self.tabBar = tabBar
        if #available(macOS 26.0, *) {
            let glass = NSGlassEffectView()
            glass.style = .regular
            glassBackground = glass
        } else {
            let effect = NSVisualEffectView()
            effect.blendingMode = .withinWindow
            effect.material = .hudWindow
            effect.state = .active
            glassBackground = effect
        }
        super.init(frame: .zero)
        setup()
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        onDidMoveToWindow?()
    }

    private static func solidView(_ color: NSColor = Theme.bgBar) -> NSView {
        let v = NSView()
        v.wantsLayer = true
        v.layer?.backgroundColor = color.cgColor
        return v
    }

    // MARK: - State

    func apply(state: SidebarState, background: SidebarBackground) {
        opaqueBackground.isHidden = !(state.isOpen && background == .opaque)
        glassBackground.isHidden = background != .glass
        tabBar.isHidden = !state.isOpen
        pinButton.isHidden = !state.isOpen
        titleLabel.isHidden = !state.isOpen

        toggleButton.setAccessibilityLabel(state.isOpen ? "Hide Sidebar" : "Show Sidebar")
        toggleButton.toolTip = state.isOpen ? "Hide Sidebar" : "Show Sidebar"
        pinButton.state = state.isPinned ? .on : .off
        pinButton.image = Self.symbol(state.isPinned ? "pin.fill" : "pin", description: "Pin Sidebar")
        pinButton.contentTintColor = state.isPinned ? Theme.cornflower : Theme.fgMuted
        pinButton.setAccessibilityValue(state.isPinned ? 1 : 0)
    }

    /// Whether the glass (not the opaque fill) is what shows behind the panel.
    var showsGlass: Bool { !glassBackground.isHidden }
    var showsOpaquePanelBackground: Bool { !opaqueBackground.isHidden }

    // MARK: - Setup

    private func setup() {
        translatesAutoresizingMaskIntoConstraints = false
        wantsLayer = true
        layer?.masksToBounds = true
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel("Sidebar")

        // The unpinned panel is dark glass whatever macOS is set to.
        glassBackground.appearance = NSAppearance(named: .darkAqua)
        glassBackground.translatesAutoresizingMaskIntoConstraints = false
        if #available(macOS 26.0, *), let glass = glassBackground as? NSGlassEffectView {
            // The glass lays out its own content view; a plain subview may draw beneath the glass.
            glass.contentView = scrim
        } else {
            scrim.translatesAutoresizingMaskIntoConstraints = false
            glassBackground.addSubview(scrim)
            NSLayoutConstraint.activate([
                scrim.topAnchor.constraint(equalTo: glassBackground.topAnchor),
                scrim.bottomAnchor.constraint(equalTo: glassBackground.bottomAnchor),
                scrim.leadingAnchor.constraint(equalTo: glassBackground.leadingAnchor),
                scrim.trailingAnchor.constraint(equalTo: glassBackground.trailingAnchor),
            ])
        }

        for v in [opaqueBackground, glassBackground, columnBackground, trailingBorder] {
            v.translatesAutoresizingMaskIntoConstraints = false
            v.setAccessibilityElement(false)
        }
        // Back to front. The column is opaque always, so it goes over the glass.
        addSubview(opaqueBackground)
        addSubview(glassBackground)
        addSubview(columnBackground)
        addSubview(trailingBorder)
        pinToFullContainer(opaqueBackground)
        pinToFullContainer(glassBackground)
        NSLayoutConstraint.activate([
            columnBackground.leadingAnchor.constraint(equalTo: leadingAnchor),
            columnBackground.topAnchor.constraint(equalTo: topAnchor),
            columnBackground.bottomAnchor.constraint(equalTo: bottomAnchor),
            columnBackground.widthAnchor.constraint(equalToConstant: SidebarMetrics.columnWidth),
            trailingBorder.trailingAnchor.constraint(equalTo: trailingAnchor),
            trailingBorder.topAnchor.constraint(equalTo: topAnchor),
            trailingBorder.bottomAnchor.constraint(equalTo: bottomAnchor),
            trailingBorder.widthAnchor.constraint(equalToConstant: 1),
        ])

        // The list: fixed 160 wide, no trailing tie to the container, so a 36 pt container never
        // forces anything wider. The container draws the background and border, and the header the top gap.
        tabBar.drawsChrome = false
        tabBar.listTopInset = 0
        tabBar.translatesAutoresizingMaskIntoConstraints = false
        addSubview(tabBar)
        NSLayoutConstraint.activate([
            tabBar.topAnchor.constraint(equalTo: topAnchor, constant: SidebarMetrics.headerHeight),
            tabBar.leadingAnchor.constraint(equalTo: leadingAnchor),
            tabBar.widthAnchor.constraint(equalToConstant: SidebarMetrics.panelWidth),
            tabBar.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        configure(toggleButton, symbol: "sidebar.left", description: "Sidebar", action: #selector(toggleClicked))
        configure(pinButton, symbol: "pin", description: "Pin Sidebar", action: #selector(pinClicked))
        pinButton.setButtonType(.pushOnPushOff)
        pinButton.setAccessibilityRole(.checkBox)
        pinButton.setAccessibilityLabel("Pin Sidebar")
        pinButton.toolTip = "Pin Sidebar"
        toggleButton.setAccessibilityRole(.button)

        titleLabel.font = Theme.navRepoFont
        titleLabel.textColor = Theme.navRepoColor
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.translatesAutoresizingMaskIntoConstraints = false
        titleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        addSubview(titleLabel)

        let size = SidebarMetrics.controlSize
        let inset = SidebarMetrics.toggleInset
        NSLayoutConstraint.activate([
            toggleButton.leadingAnchor.constraint(equalTo: leadingAnchor, constant: inset),
            toggleButton.topAnchor.constraint(equalTo: topAnchor, constant: inset),
            toggleButton.widthAnchor.constraint(equalToConstant: size),
            toggleButton.heightAnchor.constraint(equalToConstant: size),
            pinButton.leadingAnchor.constraint(equalTo: leadingAnchor, constant: SidebarMetrics.columnWidth),
            pinButton.topAnchor.constraint(equalTo: topAnchor, constant: inset),
            pinButton.widthAnchor.constraint(equalToConstant: size),
            pinButton.heightAnchor.constraint(equalToConstant: size),
            titleLabel.leadingAnchor.constraint(equalTo: pinButton.trailingAnchor, constant: 8),
            titleLabel.trailingAnchor.constraint(lessThanOrEqualTo: leadingAnchor, constant: SidebarMetrics.panelWidth - 1),
            titleLabel.centerYAnchor.constraint(equalTo: pinButton.centerYAnchor),
        ])

        widthConstraint = widthAnchor.constraint(equalToConstant: SidebarMetrics.columnWidth)
        widthConstraint.isActive = true
    }

    private func pinToFullContainer(_ v: NSView) {
        NSLayoutConstraint.activate([
            v.topAnchor.constraint(equalTo: topAnchor),
            v.bottomAnchor.constraint(equalTo: bottomAnchor),
            v.leadingAnchor.constraint(equalTo: leadingAnchor),
            v.trailingAnchor.constraint(equalTo: trailingAnchor),
        ])
    }

    private func configure(_ button: NSButton, symbol: String, description: String, action: Selector) {
        button.isBordered = false
        button.bezelStyle = .regularSquare
        button.imagePosition = .imageOnly
        button.image = Self.symbol(symbol, description: description)
        button.contentTintColor = Theme.fgMuted
        button.refusesFirstResponder = true
        button.focusRingType = .none
        button.target = self
        button.action = action
        button.translatesAutoresizingMaskIntoConstraints = false
        addSubview(button)
    }

    private static func symbol(_ name: String, description: String) -> NSImage? {
        NSImage(systemSymbolName: name, accessibilityDescription: description)?
            .withSymbolConfiguration(.init(pointSize: 14, weight: .regular))
    }

    @objc private func toggleClicked() { onToggle?() }
    @objc private func pinClicked() { onPin?() }
}
