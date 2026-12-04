import AppKit

/// The sidebar's one view: a column (toggle only) that grows into the panel (header + the focus list).
/// Lives at the window's leading edge, full height; its width is driven by `SidebarController`.
///
/// The panel is a `panelSurface` inside it. Pinned, the surface is attached (full height, square, opaque).
/// Open and unpinned, it is the floating card: a rounded glass surface inset `SidebarMetrics.floatingMargin`
/// from the window's top, bottom and leading edges, with a shadow. The toggle, the pin, the title and the
/// list's top sit at the same window positions either way. The 160 pt list is clipped while the container
/// is narrower, never laid out narrower.
final class SidebarContainerView: NSView {

    let toggleButton = SidebarIconButton()
    let pinButton = SidebarIconButton()
    let titleLabel = NSTextField(labelWithString: "Focuses")

    /// The width constraint `SidebarController` animates.
    private(set) var widthConstraint: NSLayoutConstraint!
    /// The panel surface's leading offset in the container, which `SidebarController` animates for the
    /// floating card's slide. Resting: the margin while floating, else 0.
    private(set) var panelLeadingConstraint: NSLayoutConstraint!

    var onToggle: (() -> Void)?
    var onPin: (() -> Void)?
    var onDidMoveToWindow: (() -> Void)?

    private let tabBar: TabBarView
    private let columnBackground = SidebarContainerView.solidView()
    private let shadowHost = ShadowView()
    private let panelSurface = NSView()
    private let opaqueBackground = SidebarContainerView.solidView()
    /// The material behind the unpinned panel, and the dark scrim that sits in it.
    let glassBackground: NSView
    let scrim = SidebarContainerView.solidView(Theme.bgBar.withAlphaComponent(SidebarGlass.scrimAlpha))
    private let trailingBorder = SidebarContainerView.solidView(Theme.borderInactive)

    // Constants that differ between the attached panel and the floating card.
    private var panelTopConstraint: NSLayoutConstraint!
    private var panelBottomConstraint: NSLayoutConstraint!
    private var listTopConstraint: NSLayoutConstraint!
    private var pinLeadingConstraint: NSLayoutConstraint!
    private var pinTopConstraint: NSLayoutConstraint!

    /// The state last applied: where clicks land depends on it.
    private var state = SidebarState.firstLaunch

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

    /// Only the column, the panel surface and the toggle take clicks: the floating card's margins and
    /// shadow pass them to what is beneath. (`point` is in the superview's coordinates.)
    override func hitTest(_ point: NSPoint) -> NSView? {
        let p = convert(point, from: superview)
        guard SidebarMetrics.hitRegions(state, containerHeight: bounds.height).contains(where: { $0.contains(p) }) else { return nil }
        return super.hitTest(point)
    }

    private static func solidView(_ color: NSColor = Theme.bgBar) -> NSView {
        let v = NSView()
        v.wantsLayer = true
        v.layer?.backgroundColor = color.cgColor
        return v
    }

    // MARK: - State

    func apply(state: SidebarState, background: SidebarBackground) {
        self.state = state
        let floating = SidebarMetrics.floats(state)
        let inset = floating ? SidebarMetrics.floatingMargin : 0
        let radius = floating ? SidebarMetrics.floatingCornerRadius : 0

        opaqueBackground.isHidden = !(state.isOpen && background == .opaque)
        glassBackground.isHidden = background != .glass
        panelSurface.isHidden = !state.isOpen
        shadowHost.isHidden = !floating
        trailingBorder.isHidden = floating

        // The card's shadow draws past its trailing edge; the attached panel's wipe is clipped to the container.
        layer?.masksToBounds = !floating
        panelSurface.layer?.cornerRadius = radius
        shadowHost.cornerRadius = radius
        if #available(macOS 26.0, *), let glass = glassBackground as? NSGlassEffectView {
            glass.cornerRadius = radius
        } else {
            glassBackground.layer?.cornerRadius = radius
            glassBackground.layer?.masksToBounds = radius > 0
        }

        // Everything inside the surface stays put in window coordinates: only the list's leading edge moves.
        panelLeadingConstraint.constant = inset
        panelTopConstraint.constant = inset
        panelBottomConstraint.constant = -inset
        listTopConstraint.constant = SidebarMetrics.panelHeaderHeight(state)
        pinLeadingConstraint.constant = SidebarMetrics.columnWidth - inset
        pinTopConstraint.constant = SidebarMetrics.toggleInset - inset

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

    /// Whether the panel is drawn as the floating card.
    var isFloating: Bool { SidebarMetrics.floats(state) }
    var panelCornerRadius: CGFloat { panelSurface.layer?.cornerRadius ?? 0 }
    var showsPanelShadow: Bool { !shadowHost.isHidden }
    var showsTrailingBorder: Bool { !trailingBorder.isHidden }

    /// The panel surface (the card, or the attached panel) where it is drawn now; `.zero` while collapsed.
    var panelRectInWindow: CGRect {
        state.isOpen ? panelSurface.convert(panelSurface.bounds, to: nil) : .zero
    }

    /// The panel surface in the container's superview's coordinates; `.zero` while collapsed.
    var panelFrameInSuperview: CGRect {
        guard state.isOpen else { return .zero }
        return superview.map { convert(panelSurface.frame, to: $0) } ?? panelSurface.frame
    }

    var toggleRectInWindow: CGRect { toggleButton.convert(toggleButton.bounds, to: nil) }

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
            glassBackground.wantsLayer = true
            scrim.translatesAutoresizingMaskIntoConstraints = false
            glassBackground.addSubview(scrim)
            NSLayoutConstraint.activate([
                scrim.topAnchor.constraint(equalTo: glassBackground.topAnchor),
                scrim.bottomAnchor.constraint(equalTo: glassBackground.bottomAnchor),
                scrim.leadingAnchor.constraint(equalTo: glassBackground.leadingAnchor),
                scrim.trailingAnchor.constraint(equalTo: glassBackground.trailingAnchor),
            ])
        }

        for v in [opaqueBackground, glassBackground, columnBackground, trailingBorder, panelSurface, shadowHost] {
            v.translatesAutoresizingMaskIntoConstraints = false
            v.setAccessibilityElement(false)
        }
        // Back to front. The card draws over the column, the toggle over the card.
        addSubview(columnBackground)
        addSubview(shadowHost)
        addSubview(panelSurface)
        addSubview(trailingBorder)
        // The surface clips its content to the card's rounded corners (a view that masks its bounds cannot
        // also cast the shadow, so the shadow has a view of its own behind it).
        panelSurface.wantsLayer = true
        panelSurface.layer?.masksToBounds = true
        panelSurface.addSubview(opaqueBackground)
        panelSurface.addSubview(glassBackground)
        pin(opaqueBackground, to: panelSurface)
        pin(glassBackground, to: panelSurface)

        panelLeadingConstraint = panelSurface.leadingAnchor.constraint(equalTo: leadingAnchor)
        panelTopConstraint = panelSurface.topAnchor.constraint(equalTo: topAnchor)
        panelBottomConstraint = panelSurface.bottomAnchor.constraint(equalTo: bottomAnchor)
        NSLayoutConstraint.activate([
            columnBackground.leadingAnchor.constraint(equalTo: leadingAnchor),
            columnBackground.topAnchor.constraint(equalTo: topAnchor),
            columnBackground.bottomAnchor.constraint(equalTo: bottomAnchor),
            columnBackground.widthAnchor.constraint(equalToConstant: SidebarMetrics.columnWidth),
            panelLeadingConstraint, panelTopConstraint, panelBottomConstraint,
            panelSurface.widthAnchor.constraint(equalToConstant: SidebarMetrics.panelWidth),
            trailingBorder.trailingAnchor.constraint(equalTo: trailingAnchor),
            trailingBorder.topAnchor.constraint(equalTo: topAnchor),
            trailingBorder.bottomAnchor.constraint(equalTo: bottomAnchor),
            trailingBorder.widthAnchor.constraint(equalToConstant: 1),
        ])
        pin(shadowHost, to: panelSurface)

        // The list: fixed 160 wide from the surface's leading edge, no trailing tie to the container, so a
        // 36 pt container never forces anything wider. The surface draws the background, and the header the top gap.
        tabBar.drawsChrome = false
        tabBar.listTopInset = 0
        tabBar.translatesAutoresizingMaskIntoConstraints = false
        panelSurface.addSubview(tabBar)
        listTopConstraint = tabBar.topAnchor.constraint(equalTo: panelSurface.topAnchor, constant: SidebarMetrics.headerHeight)
        NSLayoutConstraint.activate([
            listTopConstraint,
            tabBar.leadingAnchor.constraint(equalTo: panelSurface.leadingAnchor),
            tabBar.widthAnchor.constraint(equalToConstant: SidebarMetrics.panelWidth),
            tabBar.bottomAnchor.constraint(equalTo: panelSurface.bottomAnchor),
        ])

        configure(toggleButton, symbol: "sidebar.left", description: "Sidebar", action: #selector(toggleClicked))
        configure(pinButton, symbol: "pin", description: "Pin Sidebar", action: #selector(pinClicked))
        pinButton.setButtonType(.pushOnPushOff)
        pinButton.setAccessibilityRole(.checkBox)
        pinButton.setAccessibilityLabel("Pin Sidebar")
        pinButton.toolTip = "Pin Sidebar"
        toggleButton.setAccessibilityRole(.button)
        addSubview(toggleButton)
        panelSurface.addSubview(pinButton)

        titleLabel.font = Theme.navRepoFont
        titleLabel.textColor = Theme.navRepoColor
        titleLabel.lineBreakMode = .byTruncatingTail
        titleLabel.translatesAutoresizingMaskIntoConstraints = false
        titleLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        panelSurface.addSubview(titleLabel)

        let size = SidebarMetrics.controlSize
        let inset = SidebarMetrics.toggleInset
        pinLeadingConstraint = pinButton.leadingAnchor.constraint(equalTo: panelSurface.leadingAnchor, constant: SidebarMetrics.columnWidth)
        pinTopConstraint = pinButton.topAnchor.constraint(equalTo: panelSurface.topAnchor, constant: inset)
        NSLayoutConstraint.activate([
            toggleButton.leadingAnchor.constraint(equalTo: leadingAnchor, constant: inset),
            toggleButton.topAnchor.constraint(equalTo: topAnchor, constant: inset),
            toggleButton.widthAnchor.constraint(equalToConstant: size),
            toggleButton.heightAnchor.constraint(equalToConstant: size),
            pinLeadingConstraint, pinTopConstraint,
            pinButton.widthAnchor.constraint(equalToConstant: size),
            pinButton.heightAnchor.constraint(equalToConstant: size),
            titleLabel.leadingAnchor.constraint(equalTo: pinButton.trailingAnchor, constant: 8),
            titleLabel.trailingAnchor.constraint(lessThanOrEqualTo: panelSurface.trailingAnchor, constant: -1),
            titleLabel.centerYAnchor.constraint(equalTo: pinButton.centerYAnchor),
        ])

        widthConstraint = widthAnchor.constraint(equalToConstant: SidebarMetrics.columnWidth)
        widthConstraint.isActive = true
    }

    private func pin(_ v: NSView, to host: NSView) {
        NSLayoutConstraint.activate([
            v.topAnchor.constraint(equalTo: host.topAnchor),
            v.bottomAnchor.constraint(equalTo: host.bottomAnchor),
            v.leadingAnchor.constraint(equalTo: host.leadingAnchor),
            v.trailingAnchor.constraint(equalTo: host.trailingAnchor),
        ])
    }

    /// Styles a button; the caller adds it where it belongs.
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
    }

    private static func symbol(_ name: String, description: String) -> NSImage? {
        NSImage(systemSymbolName: name, accessibilityDescription: description)?
            .withSymbolConfiguration(.init(pointSize: 14, weight: .regular))
    }

    @objc private func toggleClicked() { onToggle?() }
    @objc private func pinClicked() { onPin?() }
}

/// Casts the floating card's shadow, and only outside the card: a shadow under a translucent card would
/// darken the glass, so the card's own shape is cut out of it.
private final class ShadowView: NSView {

    var cornerRadius: CGFloat = 0 {
        didSet { if cornerRadius != oldValue { needsLayout = true } }
    }

    private let cutout = CAShapeLayer()

    init() {
        super.init(frame: .zero)
        wantsLayer = true
        layer?.shadowColor = NSColor.black.cgColor
        layer?.shadowOpacity = SidebarMetrics.floatingShadowOpacity
        layer?.shadowRadius = SidebarMetrics.floatingShadowRadius
        layer?.shadowOffset = CGSize(width: SidebarMetrics.floatingShadowOffsetX, height: 0)
        cutout.fillRule = .evenOdd
        cutout.fillColor = NSColor.black.cgColor
        layer?.mask = cutout
    }

    required init?(coder: NSCoder) { fatalError() }

    override func layout() {
        super.layout()
        // (A rounded rect's corners can be at most half its size; the view has no size before its first layout.)
        let radius = min(cornerRadius, bounds.width / 2, bounds.height / 2)
        let card = CGPath(roundedRect: bounds, cornerWidth: radius, cornerHeight: radius, transform: nil)
        // Everything around the card (far enough for the blur and offset) minus the card itself.
        let outside = CGMutablePath()
        outside.addRect(bounds.insetBy(dx: -64, dy: -64))
        outside.addPath(card)
        layer?.shadowPath = card
        cutout.frame = bounds
        cutout.path = outside
    }
}

/// An icon button whose frame is exactly what Auto Layout says. A stock `NSButton` reports alignment-rect
/// insets that depend on the macOS version, so the 24 x 24 size constraints were applied to an inner rect and
/// the drawn frame came out larger (29 pt tall on the macOS 26 runner). Zero insets make frame == constraint.
final class SidebarIconButton: NSButton {
    override var alignmentRectInsets: NSEdgeInsets { NSEdgeInsetsZero }
}
