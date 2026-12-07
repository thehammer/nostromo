import AppKit

/// The who-can-connect chip in the input bar: `🔒 Mac only`, `📱 Devices: read`, `📱 Devices: send`. A sibling
/// of `ModelChip` and `BackgroundChip`: an `NSButton` that draws itself with explicit colours (a
/// system-drawn title follows the Mac's light/dark setting and goes dark-on-dark on this always-dark UI,
/// #234), same height, font, padding and fill, and its own focus ring.
///
/// It lives in a slot the input bar reserves, `fullWidth` wide (the widest of the three texts), so a state
/// change never changes the composer's width. In a narrow pane the bar lets the slot give way (after the
/// mode chip, before the model chip): first the text goes (`Fit.glyphOnly`, at `accessTextPriority`), then
/// the chip (`Fit.hidden`, at `accessGlyphPriority`). Pressing it (click, Space or Return with keyboard
/// focus, or the VoiceOver press) asks its owner to open the popover. Opening is not a loosening and needs no
/// gate.
///
/// Colours: `Mac only` is the secondary colour (neutral, never red), `read` the label colour, `send` the
/// accent tint. Each is at least 4.5:1 on the chip's fill over the bar (pinned by `AccessChipTests`).
final class AccessChip: NSButton {
    enum Fit: Equatable {
        case full, glyphOnly, hidden
    }

    static let height: CGFloat = ModelChip.height
    static let horizontalPadding: CGFloat = 9
    static let glyphGap: CGFloat = 4
    static let glyphSize: CGFloat = 13
    static let font = NSFont.systemFont(ofSize: 11, weight: .medium)

    static let secondaryColor = BackgroundChip.textColor
    static let labelColor = NSColor.white.withAlphaComponent(ModelChip.normalAlpha)
    static let accentColor = NSColor(red: 0.47, green: 0.72, blue: 1.0, alpha: 1)
    static let fillColor = ModelChip.fillColor
    private static let pressedFillColor = NSColor.white.withAlphaComponent(0.18)

    static func color(for access: SharingAccess) -> NSColor {
        switch access {
        case .macOnly: return secondaryColor
        case .read:    return labelColor
        case .send:    return accentColor
        }
    }

    /// The width the bar reserves: padding, glyph, gap and the widest text.
    static let fullWidth: CGFloat = {
        let widest = AccessCopy.allChipTexts
            .map { NSAttributedString(string: $0, attributes: [.font: font]).size().width }
            .max() ?? 0
        return ceil(widest) + glyphSize + glyphGap + 2 * horizontalPadding
    }()

    /// The narrowest slot the glyph alone fits.
    static let glyphWidth: CGFloat = glyphSize + 2 * horizontalPadding

    private(set) var access: SharingAccess = .macOnly
    private(set) var offer: SharingOffer = .none
    private(set) var fit: Fit = .full
    private(set) var hasKeyboardFocus = false

    override init(frame: NSRect) {
        super.init(frame: frame)
        isBordered = false
        bezelStyle = .inline
        setButtonType(.momentaryChange)
        focusRingType = .none
        appearance = NSAppearance(named: .darkAqua)
        translatesAutoresizingMaskIntoConstraints = false
        refusesFirstResponder = false   // Tab, and then Space or Return, reach it
        // Its slot gives way in a narrow bar; a button's own 750 resistance would outrank that.
        setContentCompressionResistancePriority(NSLayoutConstraint.Priority(500), for: .horizontal)
        setAccessibilityRole(.button)
        setAccessibilityLabel(AccessCopy.accessibilityLabel)
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Show a session's state. `nil`: nothing to show (no feature, connection or entry), so the chip hides.
    func apply(_ session: SessionSharingWire?) {
        guard let session else {
            hasEntry = false
            refresh()
            return
        }
        hasEntry = true
        access = session.access
        offer = session.action
        title = AccessCopy.chipText(access)
        toolTip = AccessCopy.headline(access)
        setAccessibilityValue(AccessCopy.accessibilityValue(access))
        setAccessibilityHelp(AccessCopy.accessibilityHint(action: offer))
        refresh()
    }

    private(set) var hasEntry = false

    /// Show `fit` of the chip: changes only what it draws and whether it is hidden.
    func setFit(_ fit: Fit) {
        guard fit != self.fit else { return }
        self.fit = fit
        refresh()
    }

    /// Whether the chip is on screen (an entry, and room for at least the glyph).
    var isShown: Bool { hasEntry && fit != .hidden }

    private func refresh() {
        isHidden = !isShown
        invalidateIntrinsicContentSize()
        needsDisplay = true
    }

    var tint: NSColor { Self.color(for: access) }

    override var intrinsicContentSize: NSSize {
        NSSize(width: NSView.noIntrinsicMetric, height: Self.height)
    }

    /// The VoiceOver press: opens the popover like a click (opening is not a loosening, so it needs no gate).
    override func accessibilityPerformPress() -> Bool {
        guard isEnabled else { return false }
        performClick(nil)
        return true
    }

    /// Space presses it (the button's own behaviour); Return does too.
    override func keyDown(with event: NSEvent) {
        if event.keyCode == 36 || event.keyCode == 76 {
            if !event.isARepeat { performClick(nil) }
        } else {
            super.keyDown(with: event)
        }
    }

    override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()
        if accepted { hasKeyboardFocus = true; needsDisplay = true }
        return accepted
    }

    override func resignFirstResponder() -> Bool {
        let resigned = super.resignFirstResponder()
        if resigned { hasKeyboardFocus = false; needsDisplay = true }
        return resigned
    }

    override func draw(_ dirtyRect: NSRect) {
        // Deliberately no `super.draw`: the cell would draw the title in a system colour.
        let pill = NSBezierPath(roundedRect: bounds, xRadius: 5, yRadius: 5)
        (isHighlighted ? Self.pressedFillColor : Self.fillColor).setFill()
        pill.fill()
        if hasKeyboardFocus {
            let ring = NSBezierPath(roundedRect: bounds.insetBy(dx: 1, dy: 1), xRadius: 4, yRadius: 4)
            ring.lineWidth = 2
            NSColor.white.withAlphaComponent(ModelChip.normalAlpha).setStroke()
            ring.stroke()
        }
        let color = tint
        let config = NSImage.SymbolConfiguration(pointSize: 11, weight: .medium)
            .applying(NSImage.SymbolConfiguration(paletteColors: [color]))
        let glyph = NSImage(systemSymbolName: AccessCopy.glyph(access), accessibilityDescription: nil)?
            .withSymbolConfiguration(config)
        let glyphWidth = glyph.map { min($0.size.width, Self.glyphSize) } ?? 0
        let startX = fit == .glyphOnly ? bounds.midX - glyphWidth / 2 : Self.horizontalPadding
        if let glyph {
            let h = glyph.size.height
            glyph.draw(in: NSRect(x: startX, y: bounds.midY - h / 2, width: glyphWidth, height: h))
        }
        guard fit == .full else { return }
        let text = NSAttributedString(string: title, attributes: [.font: Self.font, .foregroundColor: color])
        let lineHeight = ceil(text.size().height)
        let textX = Self.horizontalPadding + Self.glyphSize + Self.glyphGap
        text.draw(in: NSRect(x: textX, y: bounds.midY - lineHeight / 2,
                             width: max(0, bounds.width - textX - Self.horizontalPadding), height: lineHeight))
    }
}
