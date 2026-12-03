import AppKit
import os

/// `panes` — shared with `DynamicFocusView`/`AppStore` (`docs/diagnostics.md`).
/// `TabRegionView` had zero logging until the 2026-09-08 zero-height-buttons
/// bug: neither "did a click ever reach `didClick`" nor "what height did a
/// tab button actually get" was observable, which is why both the dead click
/// and the clipped caption shipped unnoticed. Keep these lines even though
/// the bug is fixed — they're the only way the next regression here is
/// diagnosable from the timeline instead of a screenshot.
private let log = Logger(subsystem: "com.hammer.nostromo", category: "panes")

/// Pins a child into a container so that the child can never make its window taller.
///
/// A window's content size is held only at `NSLayoutConstraint.Priority.windowSizeStayPut` (500).
/// A child whose own demand is stronger than that (a required chain of heights, an intrinsic
/// height at the default compression resistance of 750) wins against the window, and a window
/// that cannot grow (full screen) ends up with a content view taller than itself, its top cut
/// off (2026-10-25: a Mother job detail 28 pt too tall, then any amount of content).
///
/// The child's top and sides are pinned to the container, its bottom is pinned at one point under
/// the window's own priority and may not end above the container's bottom. So the child is exactly
/// as tall as the container whenever its content allows, and taller (clipped, not demanded) when it
/// does not. The container clips what overflows.
enum VerticalDemandGuard {
    static func pin(_ child: NSView, in container: NSView) {
        container.wantsLayer = true
        container.layer?.masksToBounds = true
        let fill = child.bottomAnchor.constraint(equalTo: container.bottomAnchor)
        fill.priority = NSLayoutConstraint.Priority(NSLayoutConstraint.Priority.windowSizeStayPut.rawValue - 1)
        NSLayoutConstraint.activate([
            child.topAnchor.constraint(equalTo: container.topAnchor),
            child.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            child.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            child.bottomAnchor.constraint(greaterThanOrEqualTo: container.bottomAnchor),
            fill,
        ])
    }
}

/// Renders a `PaneTree.tabs` node: a tab strip over a stack of **resident**
/// child views (W1 — curated-agent-views).
///
/// Every child view is added once, up front, and kept alive for the whole
/// life of this `TabRegionView` — a tab switch is purely a visibility
/// toggle. That is deliberate (D6): no view is ever torn down or recreated,
/// so scroll position, `NSHostingView` identity, and `PaneContentModel` state
/// all survive a tab switch structurally, with no scroll-offset bookkeeping
/// of any kind needed.
///
/// Clicking a tab makes it frontmost immediately, with **no daemon round
/// trip** — this is operator input local to the client. The daemon's own
/// `active` index (and `focused_pane`, when it names one of this node's
/// children) are honoured only when a fresh tree arrives; after that,
/// frontmost-ness is this view's own state until the next structural update.
final class TabRegionView: NSView {

    // MARK: - Types

    /// One tab: a stable pane id, its display label, and the (already built,
    /// already resident) child view.
    struct Tab {
        let paneId: String
        let label: String
        let view: NSView
    }

    // MARK: - Init

    private var tabs: [Tab]
    private(set) var activePaneId: String

    /// Unread pane ids — a content push for a pane that isn't currently
    /// frontmost sets this; it clears the moment that tab becomes frontmost.
    /// Derived entirely client-side (D6) — the daemon has no business
    /// knowing which tab the operator is looking at.
    private var unreadPaneIds: Set<String> = []

    /// The frontmost content's `reason` (from its `PaneAddress`), shown as a
    /// dimmed, truncated caption under the tab's label.
    private var captions: [String: String] = [:]

    /// Whether the operator can close the tab for `paneId` with its × button.
    /// The review queue and the REPL never can: the queue belongs to no PR and
    /// must always be reachable. The daemon's `close_tab` refuses the REPL, the queue and the
    /// protected native panes, not every id listed here (no pane is named `mother_overview` today, so
    /// that clause is a defensive guard only). This decides whether to draw the button, so an
    /// un-closable tab doesn't offer a control that would be refused.
    static func isClosable(paneId: String) -> Bool {
        paneId != "queue" && paneId != "repl" && paneId != "mother_overview"
    }

    /// Called when the operator clicks a tab's ×. The owner asks the daemon to
    /// close the pane; the tab disappears when the new layout arrives (the
    /// daemon, not this view, owns which tabs exist).
    var onCloseTab: ((String) -> Void)?

    /// Called when a tab becomes frontmost by a local click or `selectTab`
    /// (not for programmatic add/remove). Lets an owner mirror the selection.
    var onSelectTab: ((String) -> Void)?

    /// Compact tabs: each button is `compactTabWidth` wide (shrinking only
    /// when the strip runs out of room) and left-aligned, instead of every tab
    /// stretching to share the whole strip. For regions whose tab count is
    /// open-ended (Mother job tabs). Fixed at init.
    let compactTabs: Bool
    static let compactTabWidth: CGFloat = 200

    private let stripStack = NSStackView()
    /// The strip's one wash: always exactly its pane body's treatment (no seam, no different grey), so its kind
    /// follows the active tab's. The content area has none of its own: each pane body carries its own.
    private let stripWash = PaneWashView(kind: .document)
    private let contentContainer = NSView()
    private var tabButtons: [String: TabButtonView] = [:]

    init(tabs: [Tab], activePaneId: String, compactTabs: Bool = false) {
        self.compactTabs = compactTabs
        self.tabs = tabs
        self.activePaneId = tabs.contains(where: { $0.paneId == activePaneId })
            ? activePaneId
            : (tabs.first?.paneId ?? activePaneId)
        super.init(frame: .zero)
        setup()
    }

    required init?(coder: NSCoder) { fatalError() }

    // MARK: - Setup

    private func setup() {
        wantsLayer = true
        layer?.backgroundColor = nil   // never a second translucent fill: see `PaneWashView`

        stripWash.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stripWash)

        stripStack.orientation = .horizontal
        stripStack.spacing = 0
        stripStack.distribution = compactTabs ? .gravityAreas : .fillEqually
        if compactTabs {
            stripStack.alignment = .top
        }
        stripStack.translatesAutoresizingMaskIntoConstraints = false

        contentContainer.translatesAutoresizingMaskIntoConstraints = false

        addSubview(stripStack)
        addSubview(contentContainer)

        NSLayoutConstraint.activate([
            // The wash covers the strip's whole width and height, including where compact tabs leave it empty.
            stripWash.topAnchor.constraint(equalTo: topAnchor),
            stripWash.leadingAnchor.constraint(equalTo: leadingAnchor),
            stripWash.trailingAnchor.constraint(equalTo: trailingAnchor),
            stripWash.heightAnchor.constraint(equalToConstant: Self.stripHeight),

            stripStack.topAnchor.constraint(equalTo: topAnchor),
            stripStack.leadingAnchor.constraint(equalTo: leadingAnchor),
            stripStack.trailingAnchor.constraint(equalTo: trailingAnchor),
            stripStack.heightAnchor.constraint(equalToConstant: Self.stripHeight),

            contentContainer.topAnchor.constraint(equalTo: stripStack.bottomAnchor),
            contentContainer.leadingAnchor.constraint(equalTo: leadingAnchor),
            contentContainer.trailingAnchor.constraint(equalTo: trailingAnchor),
            contentContainer.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        for tab in tabs { install(tab) }

        refreshVisibilityAndSelection()
    }

    /// Build the button for `tab`, add its view to the content container, and
    /// pin both. Shared by initial setup and `addTab`.
    private func install(_ tab: Tab) {
        let button = TabButtonView(label: tab.label) { [weak self] in
            self?.selectTab(tab.paneId)
        }
        button.closable = Self.isClosable(paneId: tab.paneId)
        button.onClose = { [weak self] in self?.onCloseTab?(tab.paneId) }
        tabButtons[tab.paneId] = button
        stripStack.addArrangedSubview(button)
        // `stripStack`'s cross-axis alignment defaults to `.centerY` — an
        // NSStackView never stretches arranged subviews on the cross
        // axis (`.fillEqually` above governs only the horizontal axis),
        // so without this pin every button sizes to its own fitting
        // height, which `TabButtonView` has none of. Pinned explicitly
        // top+bottom, the button (and its full-bleed `clickButton`) gets
        // the strip's real height, so `hitTest` has something to hit.
        NSLayoutConstraint.activate([
            button.topAnchor.constraint(equalTo: stripStack.topAnchor),
            button.bottomAnchor.constraint(equalTo: stripStack.bottomAnchor),
        ])
        if compactTabs {
            let preferred = button.widthAnchor.constraint(equalToConstant: Self.compactTabWidth)
            // Must stay BELOW NSLayoutPriorityWindowSizeStayPut (500), or Auto Layout RESIZES THE
            // WINDOW to fit the tabs (6 job tabs made a 1920-pt display's window 3697 pt wide), and
            // below the stack's own clipping resistance (default 750) and the label's compression
            // resistance (200, below), so many tabs SHRINK toward 70 pt instead of being clipped.
            preferred.priority = .init(240)
            preferred.isActive = true
            button.widthAnchor.constraint(greaterThanOrEqualToConstant: 70).isActive = true
        }

        tab.view.translatesAutoresizingMaskIntoConstraints = false
        contentContainer.addSubview(tab.view)
        VerticalDemandGuard.pin(tab.view, in: contentContainer)
    }

    /// 3pt top pad + 15pt label line + 13pt caption line + 3pt bottom pad =
    /// 34. Predates the caption feature (was 26, tall enough only for the
    /// label); kept as an explicit constant rather than computed via Auto
    /// Layout fitting, so the strip has one stable height regardless of
    /// whether any tab currently has a caption set — `TabButtonView`'s own
    /// `>=` bottom constraints (D2) assert this is tall enough for its
    /// content rather than silently clipping again if a font or padding
    /// value here changes without this constant being updated to match.
    private static let stripHeight: CGFloat = 34

    // MARK: - Public API

    /// Every pane id this region currently hosts, in tab order.
    var paneIds: [String] { tabs.map(\.paneId) }

    /// Bring `paneId` to front — called both for a local click and for a
    /// daemon-driven `focused_pane` hint that names one of this node's tabs.
    func selectTab(_ paneId: String) {
        guard tabs.contains(where: { $0.paneId == paneId }) else { return }
        log.debug("TabRegionView.selectTab paneId=\(paneId, privacy: .public) previouslyActive=\(self.activePaneId, privacy: .public)")
        activePaneId = paneId
        unreadPaneIds.remove(paneId)
        refreshVisibilityAndSelection()
        onSelectTab?(paneId)
    }

    /// Add a tab at the end (local tab sets such as the Mother job tabs; the
    /// daemon-driven regions never call this). No-op if the id already exists.
    func addTab(_ tab: Tab, activate: Bool = true) {
        guard !tabs.contains(where: { $0.paneId == tab.paneId }) else { return }
        tabs.append(tab)
        install(tab)
        if activate { activePaneId = tab.paneId; unreadPaneIds.remove(tab.paneId) }
        refreshVisibilityAndSelection()
    }

    /// Remove a tab; if it was frontmost the previous neighbour (or first tab)
    /// takes over. Removing the last tab is allowed and leaves an empty region.
    func removeTab(_ paneId: String) {
        guard let i = tabs.firstIndex(where: { $0.paneId == paneId }) else { return }
        let tab = tabs.remove(at: i)
        tabButtons.removeValue(forKey: paneId)?.removeFromSuperview()
        tab.view.removeFromSuperview()
        unreadPaneIds.remove(paneId)
        captions.removeValue(forKey: paneId)
        if activePaneId == paneId {
            activePaneId = tabs.indices.contains(i - 1) ? tabs[i - 1].paneId : (tabs.first?.paneId ?? "")
        }
        refreshVisibilityAndSelection()
    }

    func hasTab(_ paneId: String) -> Bool { tabs.contains { $0.paneId == paneId } }

    /// Record a content push for `paneId`. Marks it unread (with no
    /// front-stealing) unless it's already the frontmost tab — a push for
    /// the visible tab is just... visible, not "unread."
    func noteContentPushed(for paneId: String) {
        guard paneId != activePaneId, tabs.contains(where: { $0.paneId == paneId }) else { return }
        unreadPaneIds.insert(paneId)
        refreshBadge(for: paneId)
    }

    /// Update the caption shown under `paneId`'s label — the frontmost
    /// content's `PaneAddress.reason`, dimmed and truncated. `nil` hides it.
    func setCaption(_ reason: String?, for paneId: String) {
        captions[paneId] = reason
        tabButtons[paneId]?.setCaption(reason)
    }

    // MARK: - Private

    private func refreshVisibilityAndSelection() {
        stripWash.kind = tabs.first(where: { $0.paneId == activePaneId }).flatMap { PaneWashView.kind(in: $0.view) } ?? .document
        for tab in tabs {
            tab.view.isHidden = tab.paneId != activePaneId
            tabButtons[tab.paneId]?.setSelected(tab.paneId == activePaneId)
            refreshBadge(for: tab.paneId)
        }
    }

    private func refreshBadge(for paneId: String) {
        tabButtons[paneId]?.setUnread(unreadPaneIds.contains(paneId))
    }
}

// MARK: - TabButtonView

/// A single tab button: label, optional dimmed caption, and an unread dot.
private final class TabButtonView: NSView {
    private let label: String
    private let onClick: () -> Void

    private let labelField = NSTextField(labelWithString: "")
    private let captionField = NSTextField(labelWithString: "")
    private let unreadDot = NSView()
    private let clickButton = NSButton()
    private let closeButton = NSButton()

    /// Set (before the view is laid out) by the owning region.
    var closable = false {
        didSet { closeButton.isHidden = !closable; unreadTrailing.constant = closable ? -26 : -6 }
    }
    var onClose: (() -> Void)?
    private var unreadTrailing: NSLayoutConstraint!

    /// One-shot: logged after the first layout pass only, so opening a
    /// detail region with several tabs doesn't spam one line per button per
    /// relayout — this is a "did the button get real geometry" check, not a
    /// per-frame trace.
    private var didLogFirstLayoutGeometry = false

    init(label: String, onClick: @escaping () -> Void) {
        self.label = label
        self.onClick = onClick
        super.init(frame: .zero)
        setup()
    }

    required init?(coder: NSCoder) { fatalError() }

    private func setup() {
        wantsLayer = true
        layer?.backgroundColor = nil   // unselected: the strip's wash shows, with no seam

        labelField.stringValue = label
        labelField.font = Theme.tabFont
        labelField.textColor = Theme.fg
        labelField.lineBreakMode = .byTruncatingTail
        // A long title must TRUNCATE, never widen the tab: a text field's intrinsic width
        // otherwise outranks the compact tab's preferred width (priority 740), so Mother's job
        // titles (long sentences) made each tab hundreds of points wide and a handful of open
        // jobs pushed the whole window layout off the right edge of the display.
        labelField.setContentCompressionResistancePriority(.init(200), for: .horizontal)
        labelField.translatesAutoresizingMaskIntoConstraints = false

        captionField.font = NSFont.systemFont(ofSize: 10, weight: .regular)
        captionField.textColor = Theme.fgMuted
        captionField.lineBreakMode = .byTruncatingTail
        captionField.setContentCompressionResistancePriority(.init(200), for: .horizontal)
        captionField.isHidden = true
        captionField.translatesAutoresizingMaskIntoConstraints = false

        unreadDot.wantsLayer = true
        unreadDot.layer?.backgroundColor = Theme.cornflower.cgColor
        unreadDot.layer?.cornerRadius = 3
        unreadDot.isHidden = true
        unreadDot.translatesAutoresizingMaskIntoConstraints = false

        clickButton.isBordered = false
        clickButton.title = ""
        clickButton.refusesFirstResponder = true   // chrome never takes the keyboard or draws a ring
        clickButton.focusRingType = .none
        clickButton.target = self
        clickButton.action = #selector(didClick)
        clickButton.translatesAutoresizingMaskIntoConstraints = false

        // The × — above the full-bleed click button so it gets its own clicks.
        closeButton.isBordered = false
        closeButton.attributedTitle = NSAttributedString(string: "✕", attributes: [
            .font: NSFont.systemFont(ofSize: 11, weight: .medium),
            .foregroundColor: Theme.fg.withAlphaComponent(0.75),
        ])
        closeButton.refusesFirstResponder = true
        closeButton.focusRingType = .none
        closeButton.target = self
        closeButton.action = #selector(didClose)
        closeButton.toolTip = "Close tab"
        closeButton.setAccessibilityLabel("Close tab")
        closeButton.isHidden = true
        closeButton.translatesAutoresizingMaskIntoConstraints = false

        addSubview(labelField)
        addSubview(captionField)
        addSubview(unreadDot)
        addSubview(clickButton)
        addSubview(closeButton)
        unreadTrailing = unreadDot.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -6)

        NSLayoutConstraint.activate([
            labelField.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
            labelField.topAnchor.constraint(equalTo: topAnchor, constant: 3),

            captionField.leadingAnchor.constraint(equalTo: labelField.leadingAnchor),
            captionField.topAnchor.constraint(equalTo: labelField.bottomAnchor),
            captionField.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -8),

            unreadTrailing,
            unreadDot.centerYAnchor.constraint(equalTo: topAnchor, constant: 8),
            unreadDot.widthAnchor.constraint(equalToConstant: 6),
            unreadDot.heightAnchor.constraint(equalToConstant: 6),

            closeButton.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
            closeButton.centerYAnchor.constraint(equalTo: topAnchor, constant: 11),
            closeButton.widthAnchor.constraint(equalToConstant: 18),
            closeButton.heightAnchor.constraint(equalToConstant: 18),
            // The label never runs under the × (or the unread dot beside it).
            labelField.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -28),

            clickButton.topAnchor.constraint(equalTo: topAnchor),
            clickButton.leadingAnchor.constraint(equalTo: leadingAnchor),
            clickButton.trailingAnchor.constraint(equalTo: trailingAnchor),
            clickButton.bottomAnchor.constraint(equalTo: bottomAnchor),

            // Give this view a real fitting height of its own, independent
            // of the strip's externally-pinned height (D1 above) — without
            // this, `TabButtonView`'s fitting height stays 0 and its size
            // is entirely at the mercy of whatever constant `stripHeight`
            // happens to be, with nothing to catch it drifting too short.
            // `>=` rather than `==` so a hidden caption doesn't shrink the
            // required minimum: these stay active regardless of
            // `captionField.isHidden`, so the strip's height never jolts
            // when a caption is set or cleared (D3's stability rule).
            bottomAnchor.constraint(greaterThanOrEqualTo: labelField.bottomAnchor, constant: Self.bottomPadding),
            bottomAnchor.constraint(greaterThanOrEqualTo: captionField.bottomAnchor, constant: Self.bottomPadding),
            bottomAnchor.constraint(greaterThanOrEqualTo: unreadDot.bottomAnchor, constant: Self.bottomPadding),
        ])
    }

    private static let bottomPadding: CGFloat = 3

    override func layout() {
        super.layout()
        guard !didLogFirstLayoutGeometry else { return }
        didLogFirstLayoutGeometry = true
        log.debug("""
            TabButtonView first layout label=\(self.label, privacy: .public) \
            bounds=\(String(describing: self.bounds), privacy: .public) \
            clickButton.frame=\(String(describing: self.clickButton.frame), privacy: .public) \
            captionField.frame=\(String(describing: self.captionField.frame), privacy: .public)
            """)
    }

    @objc private func didClose() {
        log.debug("TabButtonView.didClose label=\(self.label, privacy: .public)")
        onClose?()
    }

    @objc private func didClick() {
        log.debug("TabButtonView.didClick label=\(self.label, privacy: .public)")
        onClick()
    }

    func setSelected(_ selected: Bool) {
        layer?.backgroundColor = selected ? Theme.bgBarActive.cgColor : nil
        captionField.textColor = selected ? Theme.tabCaptionOnActive : Theme.fgMuted
        labelField.font = selected ? Theme.tabFontBold : Theme.tabFont
    }

    func setUnread(_ unread: Bool) {
        unreadDot.isHidden = !unread
    }

    func setCaption(_ text: String?) {
        if let text, !text.isEmpty {
            captionField.stringValue = text
            captionField.isHidden = false
        } else {
            captionField.stringValue = ""
            captionField.isHidden = true
        }
    }
}
