import AppKit
import Combine

/// One window's sidebar: owns its state, remembers it per display, lays the window out around it, and
/// closes the unpinned panel when something outside it is clicked or a card arrives beneath it.
final class SidebarController {

    /// What the controller reads from the system; tests replace it.
    struct Environment {
        var defaults: UserDefaults = .standard
        var reduceMotion: () -> Bool = { NSWorkspace.shared.accessibilityDisplayShouldReduceMotion }
        var reduceTransparency: () -> Bool = { NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency }
        var increaseContrast: () -> Bool = { NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast }
    }

    static let slideDuration: TimeInterval = 0.18

    let container: SidebarContainerView

    private(set) var state: SidebarState
    var isOpen: Bool { state.isOpen }
    var isPinned: Bool { state.isPinned }

    private let displayUUID: String
    private let environment: Environment
    /// Leading edge of panes, usage bars and the status bar (`MainLayout`'s `contentGuide`).
    private let contentLeading: NSLayoutConstraint
    /// The view whose subtree holds the approval cards.
    private let contentRoot: () -> NSView?
    private var clickMonitor: Any?
    private var accessibilityObserver: NSObjectProtocol?
    private var approvalCancellable: AnyCancellable?

    init(displayUUID: String, tabBar: TabBarView, contentLeading: NSLayoutConstraint,
         environment: Environment = Environment(), contentRoot: @escaping () -> NSView?) {
        self.displayUUID = displayUUID
        self.environment = environment
        self.contentLeading = contentLeading
        self.contentRoot = contentRoot
        self.state = SidebarPersistence.load(displayUUID: displayUUID, defaults: environment.defaults)
        self.container = SidebarContainerView(tabBar: tabBar)

        container.onToggle = { [weak self] in self?.toggle() }
        container.onPin = { [weak self] in self?.togglePin() }
        container.widthConstraint.constant = SidebarMetrics.containerWidth(state)
        contentLeading.constant = SidebarMetrics.contentLeading(state)
        refreshVisuals()
        updateClickMonitor()

        accessibilityObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil, queue: .main
        ) { [weak self] _ in self?.refreshVisuals() }

        approvalCancellable = ApprovalStore.shared.changes
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in
                DispatchQueue.main.async { self?.yieldToApprovalCardIfNeeded() }
            }
    }

    deinit {
        removeClickMonitor()
        if let accessibilityObserver { NSWorkspace.shared.notificationCenter.removeObserver(accessibilityObserver) }
    }

    // MARK: - Entry points

    func toggle() { apply(.toggleClicked) }
    func togglePin() { apply(.pinClicked) }
    func rowWasClicked() { apply(.rowClicked) }
    func sidebarSheetWillOpen() { apply(.sidebarSheetOpening) }

    /// View ▸ Show Sidebar. For now the same as a click on the toggle.
    func showSidebarMenuAction() { toggle() }

    func apply(_ event: SidebarEvent) {
        let old = state
        let new = SidebarState.reduce(old, event)
        guard new != old else { return }
        state = new
        SidebarPersistence.save(new, displayUUID: displayUUID, defaults: environment.defaults)
        refreshVisuals()
        updateLayout(from: old, to: new)
        updateClickMonitor()
    }

    // MARK: - Layout

    /// Panes are never resized frame by frame: the container slides, and the content leading snaps at the
    /// end of an opening slide or the start of a closing one. Reduce Motion (or no window yet) snaps everything.
    private func updateLayout(from old: SidebarState, to new: SidebarState) {
        let leading = SidebarMetrics.contentLeading(new)
        let width = SidebarMetrics.containerWidth(new)
        let widens = leading > contentLeading.constant
        let animates = width != container.widthConstraint.constant
            && !environment.reduceMotion() && container.window != nil

        guard animates else {
            container.widthConstraint.constant = width
            contentLeading.constant = leading
            return
        }
        if !widens { contentLeading.constant = leading }
        NSAnimationContext.runAnimationGroup({ context in
            context.duration = Self.slideDuration
            context.timingFunction = CAMediaTimingFunction(name: .easeOut)
            context.allowsImplicitAnimation = true
            container.widthConstraint.animator().constant = width
        }, completionHandler: { [weak self] in
            guard let self else { return }
            // Whatever state the slide ended in decides where the panes start.
            self.contentLeading.constant = SidebarMetrics.contentLeading(self.state)
        })
    }

    private func refreshVisuals() {
        let background = SidebarMetrics.background(state, reduceTransparency: environment.reduceTransparency(),
                                                   increaseContrast: environment.increaseContrast())
        container.apply(state: state, background: background)
    }

    // MARK: - Click outside

    private func updateClickMonitor() {
        if state.mode == .openUnpinned {
            guard clickMonitor == nil else { return }
            clickMonitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .otherMouseDown]) { [weak self] event in
                self?.handleMouseDown(event)
                return event   // always unchanged: the click lands on what was clicked
            }
        } else {
            removeClickMonitor()
        }
    }

    private func removeClickMonitor() {
        if let clickMonitor { NSEvent.removeMonitor(clickMonitor) }
        clickMonitor = nil
    }

    private func handleMouseDown(_ event: NSEvent) {
        let window = container.window
        let close = SidebarClickOutside.shouldClose(
            state: state,
            eventInThisWindow: window != nil && event.window === window,
            pointInWindow: event.locationInWindow,
            panelRectInWindow: container.convert(container.bounds, to: nil),
            sheetAttached: window?.attachedSheet != nil)
        if close { apply(.clickOutside) }
    }

    // MARK: - Approval cards

    private func yieldToApprovalCardIfNeeded() {
        guard state.mode == .openUnpinned, let root = contentRoot(), let space = container.superview else { return }
        var rects: [CGRect] = []
        for host in ApprovalOverlayHost.visibleHosts(in: root) {
            let views: [NSView?] = [host.card, host.collapsedBar]
            for case let view? in views where !view.isHiddenOrHasHiddenAncestor && view.alphaValue > 0 {
                if let parent = view.superview { rects.append(parent.convert(view.frame, to: space)) }
            }
        }
        if SidebarOverlayPolicy.shouldYield(panelRect: container.frame, cardRects: rects) {
            apply(.approvalCardUnderPanel)
        }
    }
}
