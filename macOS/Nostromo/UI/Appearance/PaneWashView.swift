import AppKit
import Combine

/// The wash behind a pane body or a tab strip: the kind's base colour at pane opacity, over the backdrop.
///
/// One rule: between any pixel of a pane and the backdrop there is exactly one wash. Nested translucent fills
/// compound (two 70% layers read as 91%), so every ancestor of a pane is clear and each pane body and each
/// tab strip carries one `PaneWashView` at its back.
///
/// It draws nothing: its layer's background colour is the wash, so a change of setting is a layer property
/// change, never a redraw of the pane's content. In a main window it follows that window's
/// `AppearanceStore`; anywhere else (task windows, Settings, the Approvals log) it is the kind's opaque base,
/// as those windows always were.
final class PaneWashView: NSView {

    var kind: PaneKind {
        didSet { if kind != oldValue { applyCurrent() } }
    }

    /// Called with each new resolved appearance (and once on joining a main window), so a host can react to
    /// the same publication (the terminal host sets its terminal's own opacity from it).
    var onWashChange: ((ResolvedAppearance) -> Void)?

    private var subscription: AnyCancellable?
    private var latest: ResolvedAppearance?

    init(kind: PaneKind) {
        self.kind = kind
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = kind.base.cgColor
        setAccessibilityElement(false)
    }

    required init?(coder: NSCoder) { fatalError("PaneWashView is created in code") }

    // MARK: - Install

    /// Puts a wash of `kind` at the back of `host` (`subviews[0]`), filling it whatever lays `host` out
    /// (constraints or frames set by hand). Idempotent: an existing wash in `host` is reused and its kind updated.
    @discardableResult
    static func install(in host: NSView, kind: PaneKind) -> PaneWashView {
        if let existing = host.subviews.compactMap({ $0 as? PaneWashView }).first {
            existing.kind = kind
            return existing
        }
        let wash = PaneWashView(kind: kind)
        wash.translatesAutoresizingMaskIntoConstraints = true
        wash.autoresizingMask = [.width, .height]
        wash.frame = host.bounds
        host.addSubview(wash, positioned: .below, relativeTo: host.subviews.first)
        return wash
    }

    /// The kind of the wash installed directly in `view`.
    static func kind(in view: NSView) -> PaneKind? {
        view.subviews.compactMap { $0 as? PaneWashView }.first?.kind
    }

    // MARK: - NSView

    override var wantsUpdateLayer: Bool { true }

    override func updateLayer() {}

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        subscription = nil
        guard let store = (window?.contentView as? MainLayout)?.appearanceStore else {
            latest = nil
            setColor(kind.base)
            return
        }
        subscription = store.$resolved.sink { [weak self] resolved in
            self?.latest = resolved
            self?.applyCurrent()
            self?.onWashChange?(resolved)
        }
    }

    // MARK: - Private

    private func applyCurrent() {
        setColor(latest?.washColor(for: kind) ?? kind.base)
    }

    private func setColor(_ color: NSColor) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        layer?.backgroundColor = color.cgColor
        CATransaction.commit()
    }
}

// MARK: - Audit

/// Finds what would hide a wash: used by tests, and by the jobs that convert the other pane types.
enum PaneWashAudit {
    /// Views below `root` that paint an opaque fill over the wash. A scroll view, clip view or text view with
    /// `drawsBackground` (AppKit paints those opaque whatever their colour's alpha), a table whose
    /// `backgroundColor` has any alpha, and any other view whose layer fill is opaque and covers at least
    /// `minimumAreaFraction` of `root`. `PaneWashView`, the `allowed` classes (cards, inputs) and their
    /// subtrees, and hidden views are skipped.
    static func opaqueFills(in root: NSView, ignoring allowed: [AnyClass],
                            minimumAreaFraction: CGFloat = 0.5) -> [NSView] {
        let rootArea = root.bounds.width * root.bounds.height
        var found: [NSView] = []
        func walk(_ view: NSView) {
            for sub in view.subviews where !sub.isHidden {
                if sub is PaneWashView || allowed.contains(where: { sub.isKind(of: $0) }) { continue }
                if hides(sub, rootArea: rootArea, minimumAreaFraction: minimumAreaFraction) { found.append(sub) }
                walk(sub)
            }
        }
        walk(root)
        return found
    }

    private static func hides(_ view: NSView, rootArea: CGFloat, minimumAreaFraction: CGFloat) -> Bool {
        if let scroll = view as? NSScrollView, scroll.drawsBackground { return true }
        if let clip = view as? NSClipView, clip.drawsBackground { return true }
        if let text = view as? NSTextView, text.drawsBackground { return true }
        if let table = view as? NSTableView, table.backgroundColor.alphaComponent > 0 { return true }
        if let fill = view.layer?.backgroundColor, fill.alpha >= 0.99, rootArea > 0,
           view.frame.width * view.frame.height >= minimumAreaFraction * rootArea { return true }
        return false
    }
}
