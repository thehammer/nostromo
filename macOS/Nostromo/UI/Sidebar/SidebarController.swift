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
        /// Whose changes can bring a card under the panel.
        var approvals: ApprovalStore = .shared
        /// Animates a constraint of the container (its width, or the floating card's leading offset) to
        /// `constant`, then calls `completion`. Tests replace it.
        var slide: (_ constraint: NSLayoutConstraint, _ constant: CGFloat, _ completion: @escaping () -> Void) -> Void = { constraint, constant, completion in
            NSAnimationContext.runAnimationGroup({ context in
                context.duration = SidebarController.slideDuration
                context.timingFunction = CAMediaTimingFunction(name: .easeOut)
                context.allowsImplicitAnimation = true
                constraint.animator().constant = constant
            }, completionHandler: completion)
        }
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
    private let tabBar: TabBarView
    private let listKeyView = SidebarListKeyView()
    /// Where the keyboard was when the list took it; Esc puts it back there.
    private weak var responderBeforeList: NSResponder?
    /// The highlighted focus, by id: a rebuild that adds rows above it must not move the highlight onto
    /// another focus. `highlightIndex` is only where it was last seen, for when that focus goes away.
    private var highlightId: String?
    private var highlightIndex = 0
    private var clickMonitor: Any?
    private var accessibilityObserver: NSObjectProtocol?
    private var approvalCancellable: AnyCancellable?
    /// Ids of the approval cards (or bars) that were showing when the unpinned panel opened. Empty otherwise.
    private var cardsSeenAtOpen: Set<String> = []
    /// Whether `cardsSeenAtOpen` has been taken for the current open-unpinned stretch (reset when the mode leaves it).
    private var cardsSeenSeeded = false
    /// Which layout change is the latest: only its slide's completion settles the layout.
    private var layoutGeneration = 0
    /// A row or repo group is being dragged: the panel does not close under it for an approval card.
    private(set) var dragInProgress = false

    /// Switch to the focus with this id, the keyboard having been in the given responder (`MainLayout`).
    var switchToFocus: ((_ focusId: String, _ outgoingResponder: NSResponder?) -> Void)?
    /// Put the keyboard in the shown focus: its last pane, else its input (`MainLayout`).
    var placeKeyboard: (() -> Void)?
    /// Whether a responder is inside the shown focus's content (`MainLayout`).
    var contentContains: (NSResponder?) -> Bool = { _ in false }

    /// Whether the list holds the keyboard.
    var listHasKeyboard: Bool { listKeyView.isEngaged }

    init(displayUUID: String, tabBar: TabBarView, contentLeading: NSLayoutConstraint,
         environment: Environment = Environment(), contentRoot: @escaping () -> NSView?) {
        self.displayUUID = displayUUID
        self.tabBar = tabBar
        self.environment = environment
        self.contentLeading = contentLeading
        self.contentRoot = contentRoot
        self.state = SidebarPersistence.load(displayUUID: displayUUID, defaults: environment.defaults)
        self.container = SidebarContainerView(tabBar: tabBar)

        container.addSubview(listKeyView)
        listKeyView.onMove = { [weak self] delta in self?.moveHighlight(by: delta) }
        listKeyView.onReorder = { [weak self] delta in self?.reorderHighlight(by: delta) }
        tabBar.onDragStateChanged = { [weak self] dragging in
            guard let self else { return }
            self.dragInProgress = dragging
            // A card that arrived during the drag is looked at once, now.
            if !dragging { DispatchQueue.main.async { [weak self] in self?.yieldToApprovalCardIfNeeded() } }
        }
        tabBar.onRebuild = { [weak self] in
            guard let self, self.listKeyView.isEngaged else { return }
            self.showHighlight()
        }
        listKeyView.onCommit = { [weak self] keyCode in self?.commitHighlight(keyCode: keyCode) }
        listKeyView.onEscape = { [weak self] in self?.escapeFromList() }
        listKeyView.onLostKeyboard = { [weak self] in self?.keyboardWasTaken() }
        container.onDidMoveToWindow = { [weak self] in
            // A window restored with the unpinned panel open: the cards already showing are the operator's.
            // Once per open: a re-parent while open must not relabel a card that arrived since as seen.
            guard let self, self.state.mode == .openUnpinned, self.container.window != nil, !self.cardsSeenSeeded else { return }
            self.cardsSeenSeeded = true
            self.cardsSeenAtOpen = Set(self.visibleCards().map(\.id))
        }
        container.onToggle = { [weak self] in self?.toggle() }
        container.onPin = { [weak self] in self?.togglePin() }
        container.widthConstraint.constant = SidebarMetrics.containerWidth(state)
        contentLeading.constant = SidebarMetrics.contentLeading(state)
        refreshVisuals()
        updateClickMonitor()

        accessibilityObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil, queue: .main
        ) { [weak self] _ in self?.refreshVisuals() }

        approvalCancellable = environment.approvals.changes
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

    /// View ▸ Show Sidebar (⌘;): opens the panel and gives the list the keyboard; with the list holding it, Esc.
    func showSidebarMenuAction() {
        switch SidebarKeyboard.onShortcut(state: state, listHasKeyboard: listHasKeyboard) {
        case .openAndEngage:
            apply(.toggleClicked)
            engageList()
        case .engage: engageList()
        case .escape: escapeFromList()
        }
    }

    /// A row click is about to switch focus: hands back where the keyboard was before the list took it
    /// (nil when the list does not hold it) and lets the list go without restoring anything.
    func takeOutgoingResponderForSwitch() -> NSResponder? {
        guard listKeyView.isEngaged else { return nil }
        let outgoing = responderBeforeList
        responderBeforeList = nil
        disengageList()
        return outgoing
    }

    func apply(_ event: SidebarEvent) {
        let old = state
        let new = SidebarState.reduce(old, event)
        guard new != old else { return }
        // Closing while the list holds the keyboard: give it back first, before whatever closed the panel
        // goes on, so the keyboard is never left in a hidden list.
        if old.isOpen && !new.isOpen { releaseList() }
        state = new
        SidebarPersistence.save(new, displayUUID: displayUUID, defaults: environment.defaults)
        if new.mode == .openUnpinned {
            if old.mode != .openUnpinned {
                cardsSeenAtOpen = Set(visibleCards().map(\.id))
                cardsSeenSeeded = container.window != nil
            }
        } else {
            cardsSeenAtOpen = []
            cardsSeenSeeded = false
        }
        let change = transition(from: old, to: new)
        // A closing slide keeps the open visuals until it ends, so the panel slides away drawn.
        if !change.isClosing(to: new) { refreshVisuals() }
        updateLayout(to: new, by: change)
        updateClickMonitor()
    }

    // MARK: - The list's keyboard

    private func engageList() {
        guard let window = container.window, !listKeyView.isEngaged else { return }
        let before = window.firstResponder
        listKeyView.isEngaged = true
        guard window.makeFirstResponder(listKeyView) else {
            listKeyView.isEngaged = false
            return
        }
        responderBeforeList = before === listKeyView ? nil : before
        let navigator = SidebarListNavigator(ids: tabBar.focusRowIds)
        highlightId = navigator.start(activeId: tabBar.activeFocus?.id).map { navigator.ids[$0] }
        showHighlight()
    }

    /// Draws the highlight on the focus it tracks, wherever that row is now. If the focus is gone, the
    /// highlight goes to the row now nearest to where it was (the same position, clamped to the list).
    private func showHighlight() {
        let navigator = SidebarListNavigator(ids: tabBar.focusRowIds)
        if let id = highlightId {
            if let index = navigator.index(of: id) {
                highlightIndex = index
            } else if !navigator.ids.isEmpty {
                highlightIndex = navigator.move(highlightIndex, by: 0)
                highlightId = navigator.ids[highlightIndex]
            }
        }
        tabBar.setKeyboardHighlight(focusId: highlightId)
    }

    private func moveHighlight(by delta: Int) {
        let navigator = SidebarListNavigator(ids: tabBar.focusRowIds)
        guard let id = highlightId, let index = navigator.index(of: id) else { return }
        highlightId = navigator.ids[navigator.move(index, by: delta)]
        showHighlight()
    }

    /// The row moves, and the highlight (which tracks the focus) goes with it. At the end of its section
    /// nothing happens.
    private func reorderHighlight(by delta: Int) {
        guard let id = highlightId else { return }
        tabBar.moveFocusRow(id: id, by: delta)
    }

    private func commitHighlight(keyCode: UInt16) {
        // The keyboard is about to be handed to a pane: a held Return must not auto-repeat into it.
        (container.window as? NostromoWindow)?.swallowKeyRepeats(of: keyCode)
        guard let id = highlightId, tabBar.focusRowIds.contains(id) else { return }
        if id == tabBar.activeFocus?.id { escapeFromList(); return }
        let outgoing = takeOutgoingResponderForSwitch()
        switchToFocus?(id, outgoing)
        apply(.rowClicked)   // closes the unpinned panel; the pinned one stays
    }

    private func escapeFromList() {
        releaseList()
        apply(.clickOutside)   // closes the unpinned panel; the pinned one stays
    }

    /// The list stops holding the keyboard and it goes back to where it was.
    private func releaseList() {
        guard listKeyView.isEngaged else { return }
        let saved = responderBeforeList
        responderBeforeList = nil
        disengageList()
        if let window = container.window, let saved, let view = saved as? NSView, view.window === window, view.canTakeRestoredKeyboard,
           contentContains(saved), window.makeFirstResponder(saved) {
            return
        }
        placeKeyboard?()
    }

    private func disengageList() {
        listKeyView.isEngaged = false
        highlightId = nil
        tabBar.setKeyboardHighlight(focusId: nil)
        if let window = container.window, window.firstResponder === listKeyView { window.makeFirstResponder(nil) }
    }

    /// The operator clicked a pane (or something else took the keyboard): nothing to restore.
    private func keyboardWasTaken() {
        listKeyView.isEngaged = false
        responderBeforeList = nil
        highlightId = nil
        tabBar.setKeyboardHighlight(focusId: nil)
    }

    // MARK: - Layout

    private enum Transition {
        /// Everything lands at once (Reduce Motion, no window yet, or a change that is not a slide).
        case snap
        /// The container's width wipes between the column and the pinned panel.
        case widthWipe
        /// The floating card slides in from, or out to, the window's leading edge.
        case floatIn, floatOut

        func isClosing(to new: SidebarState) -> Bool {
            self == .floatOut || (self == .widthWipe && !new.isOpen)
        }
    }

    private func transition(from old: SidebarState, to new: SidebarState) -> Transition {
        guard !environment.reduceMotion(), container.window != nil else { return .snap }
        switch (old.mode, new.mode) {
        case (.collapsed, .openPinned), (.openPinned, .collapsed): return .widthWipe
        case (.collapsed, .openUnpinned): return .floatIn
        case (.openUnpinned, .collapsed): return .floatOut
        default: return .snap   // pinning or unpinning an open panel: the card becomes the panel, or the reverse
        }
    }

    /// Panes are never resized frame by frame: the container wipes (or the card slides), and the content
    /// leading snaps at the end of an opening slide or the start of a closing one.
    private func updateLayout(to new: SidebarState, by transition: Transition) {
        layoutGeneration += 1
        let generation = layoutGeneration
        let leading = SidebarMetrics.contentLeading(new)
        let width = SidebarMetrics.containerWidth(new)
        let offscreen = -(SidebarMetrics.panelWidth + SidebarMetrics.floatingMargin)
        let panelLeading = container.panelLeadingConstraint!

        let slideTarget: (constraint: NSLayoutConstraint, constant: CGFloat)
        switch transition {
        case .snap:
            container.widthConstraint.constant = width
            contentLeading.constant = leading
            return
        case .widthWipe:
            if leading <= contentLeading.constant { contentLeading.constant = leading }
            slideTarget = (container.widthConstraint, width)
        case .floatIn:
            // The container is as wide as the card needs at once; the card starts off the window's edge
            // (unless it is still sliding out: it turns around from where it is).
            if container.widthConstraint.constant < width {
                container.widthConstraint.constant = width
                panelLeading.constant = offscreen
                (container.superview ?? container).layoutSubtreeIfNeeded()
            }
            slideTarget = (panelLeading, SidebarMetrics.floatingMargin)
        case .floatOut:
            slideTarget = (panelLeading, offscreen)
        }
        environment.slide(slideTarget.constraint, slideTarget.constant) { [weak self] in
            // Whatever state the slide ended in decides where the panes start, how wide the container is
            // and what the panel shows. A slide that has been superseded leaves that to the newer one.
            guard let self, generation == self.layoutGeneration else { return }
            self.contentLeading.constant = SidebarMetrics.contentLeading(self.state)
            self.container.widthConstraint.constant = SidebarMetrics.containerWidth(self.state)
            self.refreshVisuals()
        }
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
            exemptRects: [container.panelRectInWindow, container.toggleRectInWindow],
            sheetAttached: window?.attachedSheet != nil)
        if close { apply(.clickOutside) }
    }

    // MARK: - Approval cards

    /// The cards and collapsed bars showing in this window, as `(request id, rect in the panel's space)`.
    /// Frames are set by the host's layout pass, which a new card may not have had yet: force it first.
    private func visibleCards() -> [(id: String, rect: CGRect)] {
        guard let root = contentRoot(), let space = container.superview else { return [] }
        root.layoutSubtreeIfNeeded()
        var cards: [(id: String, rect: CGRect)] = []
        for host in ApprovalOverlayHost.visibleHosts(in: root) {
            let views: [(view: NSView?, id: String?)] = [(host.card, host.card?.request.id),
                                                         (host.collapsedBar, host.collapsedBar?.requestID)]
            for case (let view?, let id?) in views where !view.isHiddenOrHasHiddenAncestor && view.alphaValue > 0 {
                if let parent = view.superview { cards.append((id, parent.convert(view.frame, to: space))) }
            }
        }
        return cards
    }

    private func yieldToApprovalCardIfNeeded() {
        guard !dragInProgress, state.mode == .openUnpinned else { return }
        let cards = visibleCards()
        // A card that has gone is forgotten: a new request for the same pane is new.
        cardsSeenAtOpen.formIntersection(cards.map(\.id))
        if SidebarOverlayPolicy.shouldYield(panelRect: container.panelFrameInSuperview, cards: cards, seenAtOpen: cardsSeenAtOpen) {
            apply(.approvalCardUnderPanel)
        }
    }
}
