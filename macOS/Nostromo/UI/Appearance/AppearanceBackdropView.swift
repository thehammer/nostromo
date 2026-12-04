import AppKit

/// What shows behind every pane of a main window: the system material or a custom colour, under a black dim.
/// It lives inside the window, which stays opaque, so nothing behind the window can ever show through (the
/// app is always native full screen; the system material draws a flat tint there). Its own class, so a test
/// can tell it from the content container (both are full-window views).
final class AppearanceBackdropView: NSView {
    let material = NSVisualEffectView()
    let customFill = AppearanceBackdropLayer()
    let dim = AppearanceBackdropLayer()

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        // Behind the window with a state that never follows window activity, so the look does not change when
        // another display's window is key.
        material.blendingMode = .behindWindow
        material.material = .underWindowBackground
        material.state = .active
        material.appearance = NSAppearance(named: .darkAqua)
        for view in [material, customFill, dim] as [NSView] {
            view.autoresizingMask = [.width, .height]
            view.frame = bounds
            addSubview(view)
        }
        customFill.isHidden = true
        setAccessibilityElement(false)
    }

    required init?(coder: NSCoder) { fatalError("AppearanceBackdropView is created in code") }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    func apply(_ resolved: ResolvedAppearance) {
        let custom = resolved.settings.backdrop == .customColor
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        // Opaque panes hide the backdrop entirely: no point making the window server blur behind them.
        material.isHidden = custom || resolved.isOpaque
        customFill.isHidden = !custom
        customFill.layer?.backgroundColor = resolved.settings.customColor.nsColor.cgColor
        dim.layer?.backgroundColor = NSColor.black.withAlphaComponent(CGFloat(resolved.drawnDim)).cgColor
        CATransaction.commit()
    }
}

/// A layer-backed solid fill that draws nothing itself and passes every click through.
final class AppearanceBackdropLayer: NSView {
    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        setAccessibilityElement(false)
    }

    required init?(coder: NSCoder) { fatalError("AppearanceBackdropLayer is created in code") }

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {}

    override func hitTest(_ point: NSPoint) -> NSView? { nil }
}
