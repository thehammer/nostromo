import AppKit
import NostromoKit

// MARK: - NavRowHighlight

/// How a focus row is marked: the fill behind it and the 3 pt bars down its leading edge (left to right).
/// Two independent inputs: the focus is the active one (cornflower), an agent is blocked on the operator
/// (red). Active-and-blocked is its own look: the active cornflower bar stays first with the red bar
/// beside it, and the red fill wins, so neither fact hides the other. Bars overlay the row's leading
/// inset; they never move text or change the row's height.
struct NavRowHighlight: Equatable {
    var fill: NSColor?
    var bars: [NSColor]

    static func style(isActive: Bool, isBlocking: Bool) -> NavRowHighlight {
        switch (isActive, isBlocking) {
        case (false, false): return NavRowHighlight(fill: nil, bars: [])
        case (true, false): return NavRowHighlight(fill: Theme.cornflower.withAlphaComponent(0.12), bars: [Theme.cornflower])
        case (false, true): return NavRowHighlight(fill: Theme.blockingRowFill, bars: [Theme.needsYouNow])
        case (true, true): return NavRowHighlight(fill: Theme.blockingRowFill, bars: [Theme.cornflower, Theme.needsYouNow])
        }
    }
}

// MARK: - NeedsYouMarkView

/// One of the two "needs you" markers in a row's marker cluster (slots 2 and 3): an 8 pt shape, the same
/// size as the activity mark's dot, centred in a padded click target that is `slotWidth` wide and as tall as
/// the row. BLOCKING (slot 2) is a red filled square (stopped: the agent waits for your yes); WAITING (slot 3)
/// is a yellow filled triangle (nothing is stalled). The shape, not the colour, tells them apart from each
/// other and from the circles of slot 1. The count lives in the tooltip and the VoiceOver label. Hidden when
/// the count is 0, which also removes its click target; its slot is never reused.
private final class NeedsYouMarkView: NSView {
    enum Kind { case blocking, waiting }

    /// Width of the click target, and the pitch of the three slots.
    static let slotWidth: CGFloat = 14
    static let size: CGFloat = FocusActivityMarkView.size

    let kind: Kind
    /// The 8 pt shape's host, centred in the target by the row's constraints.
    let mark = NSView()
    var onPress: (() -> Void)?
    private let shape = CAShapeLayer()
    /// The drawn outline; differs between the two kinds. Exposed for tests.
    var shapePath: CGPath? { shape.path }

    init(kind: Kind) {
        self.kind = kind
        super.init(frame: .zero)
        wantsLayer = true
        mark.wantsLayer = true
        mark.translatesAutoresizingMaskIntoConstraints = false
        mark.layer?.addSublayer(shape)
        shape.frame = CGRect(x: 0, y: 0, width: Self.size, height: Self.size)
        let path = CGMutablePath()
        switch kind {
        case .blocking:
            path.addRoundedRect(in: CGRect(x: 0, y: 0, width: Self.size, height: Self.size), cornerWidth: 1.5, cornerHeight: 1.5)
            shape.fillColor = Theme.needsYouNow.cgColor
        case .waiting:
            path.move(to: CGPoint(x: 0, y: 0.5))
            path.addLine(to: CGPoint(x: Self.size, y: 0.5))
            path.addLine(to: CGPoint(x: Self.size / 2, y: Self.size - 0.5))
            path.closeSubpath()
            shape.fillColor = Theme.waitingPillText.cgColor
        }
        shape.path = path
        addSubview(mark)
        isHidden = true
        setAccessibilityElement(true)
        setAccessibilityRole(.button)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func accessibilityPerformPress() -> Bool {
        onPress?()
        return onPress != nil
    }

    /// Show the marker for `count` (hidden at 0). `phrase` is what VoiceOver reads; the tooltip adds why.
    func apply(count: Int) {
        isHidden = count <= 0
        guard count > 0 else {
            toolTip = nil
            setAccessibilityLabel(nil)
            return
        }
        switch kind {
        case .blocking:
            let phrase = FocusBadge.needsYouPhrase(blocking: count, waiting: 0) ?? ""
            setAccessibilityLabel(phrase)
            toolTip = phrase + ": the agent is stopped until you decide"
        case .waiting:
            let phrase = FocusBadge.needsYouPhrase(blocking: 0, waiting: count) ?? ""
            setAccessibilityLabel(phrase)
            toolTip = phrase + " for you: nothing is stalled"
        }
    }
}

// MARK: - FocusActivityMarkView

/// The quiet mark at the leading edge of a focus row: a hollow ring (activity since the operator looked), a
/// filled dot (unread responses), or a filled amber dot with a "!" cut out (a problem). Always the same 8 pt
/// square in the same place, shown or hidden, so a mark appearing moves nothing. No animation. The shapes
/// differ, so the state never rests on colour alone. Not an accessibility element: the row says it.
private final class FocusActivityMarkView: NSView {
    static let size: CGFloat = 8
    private static let ringWidth: CGFloat = 1.5

    /// The "!" of the problem dot, cut out in `Theme.focusMarkGlyph`.
    let glyph = CAShapeLayer()

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.cornerRadius = Self.size / 2
        layer?.addSublayer(glyph)
        glyph.frame = CGRect(x: 0, y: 0, width: Self.size, height: Self.size)
        let path = CGMutablePath()
        path.addRoundedRect(in: CGRect(x: 3.25, y: 3.8, width: 1.5, height: 2.7), cornerWidth: 0.6, cornerHeight: 0.6)
        path.addEllipse(in: CGRect(x: 3.25, y: 1.5, width: 1.5, height: 1.5))
        glyph.path = path
        glyph.fillColor = Theme.focusMarkGlyph.cgColor
        glyph.isHidden = true
        isHidden = true
        setAccessibilityElement(false)
    }

    required init?(coder: NSCoder) { fatalError() }

    func apply(_ state: FocusActivityState) {
        isHidden = state == .none
        toolTip = state.toolTip
        guard let layer else { return }
        switch state {
        case .none:
            break
        case .activity:
            layer.backgroundColor = NSColor.clear.cgColor
            layer.borderColor = Theme.focusMark.cgColor
            layer.borderWidth = Self.ringWidth
            glyph.isHidden = true
        case .unread:
            layer.backgroundColor = Theme.focusMark.cgColor
            layer.borderWidth = 0
            glyph.isHidden = true
        case .problem:
            layer.backgroundColor = Theme.focusMarkProblem.cgColor
            layer.borderWidth = 0
            glyph.fillColor = Theme.focusMarkGlyph.cgColor
            glyph.isHidden = false
        }
    }
}

// MARK: - NoCodebaseGlyphView

/// The speech bubble that marks a focus with no codebase, drawn in the activity mark's slot at the same 8 pt.
/// Not an accessibility element: the row's name and second line say "No codebase".
private final class NoCodebaseGlyphView: NSView {
    private let image = NSImageView()

    override init(frame: NSRect) {
        super.init(frame: frame)
        image.image = NSImage(systemSymbolName: "bubble.left", accessibilityDescription: nil)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 8, weight: .semibold))
        image.imageScaling = .scaleProportionallyDown
        image.contentTintColor = Theme.focusMark
        image.translatesAutoresizingMaskIntoConstraints = false
        addSubview(image)
        NSLayoutConstraint.activate([
            image.leadingAnchor.constraint(equalTo: leadingAnchor),
            image.trailingAnchor.constraint(equalTo: trailingAnchor),
            image.topAnchor.constraint(equalTo: topAnchor),
            image.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
        setAccessibilityElement(false)
    }

    required init?(coder: NSCoder) { fatalError() }
}

// MARK: - NavTabItem

/// One focus row in the sidebar. Internal (not private) only so a logic test can lay it out.
class NavTabItem: NSView, NSGestureRecognizerDelegate {

    let focus: Focus
    var onTap: (() -> Void)?
    /// Click on a built-in's count pill, and (by default) on the yellow marker. Falls back to `onTap` when unset.
    var onBadgeTap: (() -> Void)?

    /// Pill text currently shown (nil when hidden). Exposed for tests.
    var pillText: String? { pillBox.isHidden ? nil : pillLabel.stringValue }
    /// The "needs you" counts, drawn as the red (blocking) and yellow (waiting) markers in slots 2 and 3.
    /// Exposed for tests and `approvals badges`.
    private(set) var blocking = 0
    private(set) var waiting = 0
    var blockingPillText: String? { blocking > 0 ? Self.countText(blocking) : nil }
    var waitingPillText: String? { waiting > 0 ? Self.countText(waiting) : nil }
    /// An agent is blocked on the operator: the row carries the red highlight.
    var showsBlockingHighlight: Bool { blocking > 0 }
    var highlight: NavRowHighlight { .style(isActive: isActive, isBlocking: blocking > 0) }
    var secondaryFrame: NSRect? { secondaryLabel?.frame }
    /// What `updateAppearance` actually drew: the row's layer fill and each leading bar (hidden, colour).
    /// Exposed for tests.
    var drawnFill: CGColor? { layer?.backgroundColor }
    var drawnBars: [(isHidden: Bool, color: CGColor?)] { bars.map { ($0.isHidden, $0.layer?.backgroundColor) } }
    var secondaryVisible: Bool { secondaryLabel.map { !$0.isHidden } ?? false }
    /// Clicks on the red and yellow markers; each falls back to `onTap` when unset.
    var onBlockingMarkerTap: (() -> Void)?
    var onWaitingMarkerTap: (() -> Void)?
    /// Second-line text currently shown (built-in rows only: a regular focus row has no second line).
    var secondaryText: String? { secondaryLabel?.stringValue }

    // MARK: Marker cluster (exposed for tests)

    /// The three marker slots, left to right: 1 blue (activity), 2 red (blocking), 3 yellow (waiting). Each is
    /// `markerPitch` wide from `markerClusterLeading`, at a fixed x whether or not its neighbours show.
    static let markerPitch: CGFloat = NeedsYouMarkView.slotWidth
    static let markerClusterLeading: CGFloat = 6
    static let markerSize: CGFloat = FocusActivityMarkView.size
    /// Where the name starts, from the row's leading edge: after the cluster and a gap (an indented row adds
    /// `Theme.navChildIndent`). Constant for every row.
    static let nameLeading: CGFloat = markerClusterLeading + 3 * markerPitch + 2
    /// The fixed 8 pt frame of each slot's mark, in this row's coordinates, shown or not.
    var markerSlotFrames: [NSRect] {
        (0..<3).map { index in
            NSRect(x: Self.markerClusterLeading + CGFloat(index) * Self.markerPitch + (Self.markerPitch - Self.markerSize) / 2,
                   y: label.frame.midY - Self.markerSize / 2, width: Self.markerSize, height: Self.markerSize)
        }
    }
    /// The red and yellow shapes' real frames while shown (nil otherwise).
    var blockingMarkerFrame: NSRect? { blockingMark.isHidden ? nil : blockingMark.convert(blockingMark.mark.frame, to: self) }
    var waitingMarkerFrame: NSRect? { waitingMark.isHidden ? nil : waitingMark.convert(waitingMark.mark.frame, to: self) }
    /// The padded click targets while shown (nil otherwise).
    var blockingMarkerHitFrame: NSRect? { blockingMark.isHidden ? nil : blockingMark.frame }
    var waitingMarkerHitFrame: NSRect? { waitingMark.isHidden ? nil : waitingMark.frame }
    var blockingMarkerToolTip: String? { blockingMark.toolTip }
    var waitingMarkerToolTip: String? { waitingMark.toolTip }
    var blockingMarkerAccessibilityLabel: String? { blockingMark.isHidden ? nil : blockingMark.accessibilityLabel() }
    var waitingMarkerAccessibilityLabel: String? { waitingMark.isHidden ? nil : waitingMark.accessibilityLabel() }
    /// Red is a square, yellow a triangle: never colour alone.
    var markerShapesDiffer: Bool { blockingMark.shapePath != waitingMark.shapePath }

    // MARK: Focus activity mark (exposed for tests)

    /// What the mark says now.
    private(set) var activityState: FocusActivityState = .none
    /// The mark's fixed frame in this row's coordinates, whether or not a mark shows.
    var activitySlotFrame: NSRect { activityMark.frame }
    /// The mark's frame while one shows; `nil` when there is none.
    var activityMarkFrame: NSRect? { activityMark.isHidden ? nil : activityMark.frame }
    var activityToolTip: String? { activityMark.isHidden ? nil : activityMark.toolTip }
    /// The no-codebase speech bubble's frame while it shows (the activity mark's slot); `nil` otherwise.
    var noCodebaseGlyphFrame: NSRect? { noCodebaseMark.isHidden ? nil : noCodebaseMark.frame }
    var activityMarkIsAccessibilityElement: Bool { activityMark.isAccessibilityElement() }
    /// Where the name is laid out by its constraints (its alignment rect: the frame less the text field's own
    /// 2 pt side padding).
    var nameAlignmentFrame: NSRect { label.alignmentRect(forFrame: label.frame) }

    /// What the mark's layers actually draw; `nil` when no mark shows.
    struct DrawnActivityMark: Equatable {
        enum Shape: Equatable { case ring, dot, warningDot }
        var shape: Shape
        var fill: CGColor?
        var stroke: CGColor?
        var strokeWidth: CGFloat
        var glyph: CGColor?
        var size: CGSize
    }

    var drawnActivityMark: DrawnActivityMark? {
        guard !activityMark.isHidden, let layer = activityMark.layer else { return nil }
        let hasGlyph = !activityMark.glyph.isHidden
        let shape: DrawnActivityMark.Shape = hasGlyph ? .warningDot : (layer.borderWidth > 0 ? .ring : .dot)
        return DrawnActivityMark(shape: shape, fill: layer.backgroundColor, stroke: layer.borderColor,
                                 strokeWidth: layer.borderWidth, glyph: hasGlyph ? activityMark.glyph.fillColor : nil,
                                 size: activityMark.bounds.size)
    }

    // Test hooks (read-only geometry in this view's coordinates, and click simulation
    // that runs the same actions the gesture recognizers do). Used by logic tests only.
    var pillFrame: NSRect? { pillBox.isHidden ? nil : pillBox.frame }
    func simulateBlockingMarkerClick() { blockingMarkerTapped() }
    func simulateWaitingMarkerClick() { waitingMarkerTapped() }
    var attentionDotFrame: NSRect? { attentionDot.isHidden ? nil : attentionDot.frame }
    var labelFrame: NSRect { label.frame }
    func simulateRowClick() { tapped() }
    func simulatePillClick() { pillTapped() }

    var isActive: Bool = false {
        didSet { updateAppearance() }
    }

    /// An outstanding request (e.g. a pending decision) is waiting on this focus.
    var needsAttention: Bool = false {
        didSet {
            attentionDot.isHidden = !needsAttention
            labelClearsAttentionDot?.isActive = needsAttention
            pillClearsAttentionDot?.isActive = needsAttention
            pillAtEdge?.isActive = !needsAttention
            updateBadgeReserve()
        }
    }

    /// Environments of the remote shells open in this focus (uppercased, production first): one red
    /// badge each, next to the label.
    var environments: [String] = [] {
        didSet {
            guard environments != oldValue else { return }
            badgeBoxes.forEach { $0.removeFromSuperview() }
            badgeBoxes = environments.map(Self.makeEnvironmentBadge)
            var x: CGFloat = 0
            for box in badgeBoxes {
                box.frame.origin = NSPoint(x: x, y: 0)
                badgeClip.addSubview(box)
                x += box.frame.width + Self.badgeSpacing
            }
            badgesWidth = max(0, x - Self.badgeSpacing)
            badgeClip.isHidden = environments.isEmpty
            updateBadgeReserve()
            needsLayout = true
        }
    }
    /// The badge texts shown. Exposed for tests.
    var environmentBadgeTexts: [String] { environments }

    var sweaterColor: NSColor? = nil {
        didSet { updateAppearance() }
    }

    /// The badges sit in a box that clips them, placed by hand in `layout()` from where the label, the
    /// count pill and the dots actually are: no constraint ties them to anything, so no layout can have a
    /// conflict to break. Only the label yields (a soft constraint at priority 800, above the label's own
    /// resistance to being squeezed), down to 40 pt of its text (900); then the last badge is cut off.
    private let badgeClip = NSView()
    private var badgeBoxes: [NSView] = []
    private var badgesWidth: CGFloat = 0
    private var labelYieldsToBadges: NSLayoutConstraint?
    private var labelKeepsItsName: NSLayoutConstraint?
    private static let badgeSpacing: CGFloat = 3
    private static let badgeHeight: CGFloat = 14
    /// The leading highlight bars (3 pt each, at x = 0 and 3): see `NavRowHighlight`.
    private let bars           = [NSView(), NSView()]
    /// Slots 2 and 3 of the marker cluster (slot 1 is `activityMark`).
    private let blockingMark   = NeedsYouMarkView(kind: .blocking)
    private let waitingMark    = NeedsYouMarkView(kind: .waiting)
    private let label          = NSTextField(labelWithString: "")
    private let dot            = NSView()
    private let attentionDot   = NSView()
    private let activityMark   = FocusActivityMarkView(frame: .zero)
    private let noCodebaseMark = NoCodebaseGlyphView(frame: .zero)
    /// The badge's spoken label (with its attention suffix), kept so the activity phrase can be composed on.
    private var badgeAccessibilityText: String?
    /// Keeps the primary label's text out from under the attention dot. Active only
    /// while the dot is shown; it only narrows the label's trailing edge, so it never
    /// changes the row's height or the label's single-line truncation.
    private var labelClearsAttentionDot: NSLayoutConstraint?
    private let pillBox        = NSView()
    private let pillLabel      = NSTextField(labelWithString: "")
    /// The pill sits at the trailing edge, or left of the attention dot while it shows.
    private var pillAtEdge: NSLayoutConstraint?
    private var pillClearsAttentionDot: NSLayoutConstraint?
    /// Keeps the title out from under the pill; active only while the pill shows.
    private var labelClearsPill: NSLayoutConstraint?
    /// The row's text. Renaming it in place re-measures the width the label keeps (`labelKeepsItsName`).
    var displayOverride: String {
        didSet {
            guard displayOverride != oldValue else { return }
            updateKeptNameWidth()
            updateAppearance()
            updateAccessibility()
        }
    }
    /// Top-level rows (not nested under a repo header) use the repo-header look.
    private let isTopLevel: Bool
    private let baseSecondary: String?
    private let secondaryLabel: NSTextField?

    init(focus: Focus, label displayLabel: String, secondary: String?, indented: Bool) {
        self.focus           = focus
        self.displayOverride = displayLabel
        self.baseSecondary   = secondary
        self.isTopLevel      = !indented
        // A regular focus row is one line: its branch / summary / PR text is in the tooltip and accessibility
        // help, so its height never depends on that text. Only a built-in keeps a second line (its own status).
        self.secondaryLabel  = focus.isBuiltIn ? secondary.map { text in
            let tf = NSTextField(labelWithString: text)
            tf.font           = Theme.navSubFont
            tf.textColor      = Theme.fgMuted
            tf.alignment      = .left
            tf.lineBreakMode  = .byTruncatingTail
            tf.maximumNumberOfLines = 1
            tf.translatesAutoresizingMaskIntoConstraints = false
            return tf
        } : nil
        super.init(frame: .zero)
        wantsLayer = true
        if !focus.isBuiltIn, let secondary, !secondary.isEmpty {
            toolTip = secondary
            setAccessibilityHelp(secondary)
        }
        if !focus.isBuiltIn {
            // A regular row is always one VoiceOver element (name, plus any badge phrase), so the
            // branch / last-message help is reachable with or without a notification.
            setAccessibilityElement(true)
            setAccessibilityRole(.button)
            setAccessibilityLabel(spokenName(displayLabel))
        }

        // The name and a built-in's second line start after the marker cluster (and the child indent).
        let leadingInset: CGFloat = Self.nameLeading + (indented ? Theme.navChildIndent : 0)

        // Leading highlight bars — 3px, full height; the first is at the edge, the second beside it.
        for (index, bar) in bars.enumerated() {
            bar.wantsLayer = true
            bar.isHidden = true
            bar.translatesAutoresizingMaskIntoConstraints = false
            addSubview(bar)
            NSLayoutConstraint.activate([
                bar.leadingAnchor.constraint(equalTo: leadingAnchor, constant: CGFloat(index) * 3),
                bar.topAnchor.constraint(equalTo: topAnchor),
                bar.bottomAnchor.constraint(equalTo: bottomAnchor),
                bar.widthAnchor.constraint(equalToConstant: 3),
            ])
        }
        let accentBar = bars[0]

        // Primary label — left-aligned
        label.stringValue    = displayLabel
        label.font           = indented ? Theme.tabFont : Theme.navRepoFont
        label.textColor      = indented ? Theme.fgMuted : Theme.navRepoColor
        label.alignment      = .left
        label.lineBreakMode  = .byTruncatingTail
        label.isEditable     = false
        label.isBordered     = false
        label.drawsBackground = false
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)

        // Sweater dot — 6px circle, right-aligned, hidden by default
        dot.wantsLayer = true
        dot.layer?.cornerRadius = 3
        dot.translatesAutoresizingMaskIntoConstraints = false
        addSubview(dot)
        NSLayoutConstraint.activate([
            dot.widthAnchor.constraint(equalToConstant: 6),
            dot.heightAnchor.constraint(equalToConstant: 6),
            dot.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
            dot.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])

        // Attention dot — 8px, in the same trailing column as the sweater dot but
        // on the label's line, so it never shares a position with it. It only reserves
        // horizontal room (`labelClearsAttentionDot`, while shown), never vertical, so
        // showing or hiding it can never change the row's height.
        attentionDot.wantsLayer = true
        attentionDot.layer?.cornerRadius = 4
        attentionDot.layer?.backgroundColor = Theme.attention.cgColor
        attentionDot.isHidden = true
        attentionDot.translatesAutoresizingMaskIntoConstraints = false
        attentionDot.setAccessibilityElement(true)
        attentionDot.setAccessibilityRole(.image)
        attentionDot.setAccessibilityLabel("needs your attention")
        addSubview(attentionDot)
        NSLayoutConstraint.activate([
            attentionDot.widthAnchor.constraint(equalToConstant: 8),
            attentionDot.heightAnchor.constraint(equalToConstant: 8),
            attentionDot.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -7),
            attentionDot.centerYAnchor.constraint(equalTo: label.centerYAnchor),
        ])

        // Label constraints — different depending on whether secondary is shown
        if let sl = secondaryLabel {
            addSubview(sl)
            NSLayoutConstraint.activate([
                label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: leadingInset),
                label.trailingAnchor.constraint(lessThanOrEqualTo: dot.leadingAnchor, constant: -4),
                label.bottomAnchor.constraint(equalTo: centerYAnchor, constant: -1),

                sl.leadingAnchor.constraint(equalTo: leadingAnchor, constant: leadingInset),
                sl.trailingAnchor.constraint(lessThanOrEqualTo: dot.leadingAnchor, constant: -4),
                sl.topAnchor.constraint(equalTo: centerYAnchor, constant: 3),
                sl.widthAnchor.constraint(greaterThanOrEqualToConstant: 0),
            ])
        } else {
            NSLayoutConstraint.activate([
                label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: leadingInset),
                label.trailingAnchor.constraint(lessThanOrEqualTo: dot.leadingAnchor, constant: -4),
                label.centerYAnchor.constraint(equalTo: centerYAnchor),
            ])
        }

        labelClearsAttentionDot = label.trailingAnchor.constraint(lessThanOrEqualTo: attentionDot.leadingAnchor, constant: -4)
        labelClearsAttentionDot?.isActive = needsAttention

        // The marker cluster: three fixed `markerPitch` slots from `markerClusterLeading`, each mark an 8 pt
        // shape centred in its slot on the name's line. Slot 1 (blue) is the activity mark; 2 (red) and 3
        // (yellow) are the needs-you markers, whose padded click targets are the slot's full width and the
        // row's full height. A mark only ever shows or hides; no slot's place or size depends on the
        // others' state, so no marker moves and the name never shifts.
        func slotCenterX(_ index: Int) -> CGFloat {
            Self.markerClusterLeading + (CGFloat(index) + 0.5) * Self.markerPitch
        }
        activityMark.translatesAutoresizingMaskIntoConstraints = false
        addSubview(activityMark)
        NSLayoutConstraint.activate([
            activityMark.widthAnchor.constraint(equalToConstant: FocusActivityMarkView.size),
            activityMark.heightAnchor.constraint(equalToConstant: FocusActivityMarkView.size),
            activityMark.centerXAnchor.constraint(equalTo: leadingAnchor, constant: slotCenterX(0)),
            activityMark.centerYAnchor.constraint(equalTo: label.centerYAnchor),
        ])
        for (offset, marker) in [blockingMark, waitingMark].enumerated() {
            marker.translatesAutoresizingMaskIntoConstraints = false
            addSubview(marker)
            NSLayoutConstraint.activate([
                marker.leadingAnchor.constraint(equalTo: leadingAnchor, constant: Self.markerClusterLeading + CGFloat(offset + 1) * Self.markerPitch),
                marker.widthAnchor.constraint(equalToConstant: Self.markerPitch),
                marker.topAnchor.constraint(equalTo: topAnchor),
                marker.bottomAnchor.constraint(equalTo: bottomAnchor),
                marker.mark.widthAnchor.constraint(equalToConstant: Self.markerSize),
                marker.mark.heightAnchor.constraint(equalToConstant: Self.markerSize),
                marker.mark.centerXAnchor.constraint(equalTo: marker.centerXAnchor),
                marker.mark.centerYAnchor.constraint(equalTo: label.centerYAnchor),
            ])
        }
        blockingMark.addGestureRecognizer(NSClickGestureRecognizer(target: self, action: #selector(blockingMarkerTapped)))
        waitingMark.addGestureRecognizer(NSClickGestureRecognizer(target: self, action: #selector(waitingMarkerTapped)))
        blockingMark.onPress = { [weak self] in self?.blockingMarkerTapped() }
        waitingMark.onPress = { [weak self] in self?.waitingMarkerTapped() }
        // A no-codebase row's speech bubble: the same slot, the same size. It shows while no activity mark does.
        noCodebaseMark.translatesAutoresizingMaskIntoConstraints = false
        noCodebaseMark.isHidden = !focus.noCodebase || !activityMark.isHidden
        addSubview(noCodebaseMark)
        NSLayoutConstraint.activate([
            noCodebaseMark.widthAnchor.constraint(equalToConstant: FocusActivityMarkView.size),
            noCodebaseMark.heightAnchor.constraint(equalToConstant: FocusActivityMarkView.size),
            noCodebaseMark.centerXAnchor.constraint(equalTo: activityMark.centerXAnchor),
            noCodebaseMark.centerYAnchor.constraint(equalTo: activityMark.centerYAnchor),
        ])

        // Count pill — text only, on the title line (same line as the attention dot, to its
        // left while that shows). Horizontal room only: it never changes the row's height.
        pillBox.wantsLayer = true
        pillBox.layer?.cornerRadius = 7
        pillBox.layer?.backgroundColor = Theme.cornflower.withAlphaComponent(0.25).cgColor
        pillBox.isHidden = true
        pillBox.translatesAutoresizingMaskIntoConstraints = false
        pillLabel.font = NSFont.systemFont(ofSize: 10, weight: .semibold)
        pillLabel.textColor = NSColor.white
        pillLabel.alignment = .center
        pillLabel.translatesAutoresizingMaskIntoConstraints = false
        pillBox.addSubview(pillLabel)
        addSubview(pillBox)
        pillAtEdge = pillBox.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8)
        pillClearsAttentionDot = pillBox.trailingAnchor.constraint(equalTo: attentionDot.leadingAnchor, constant: -4)
        pillAtEdge?.isActive = true
        NSLayoutConstraint.activate([
            pillBox.heightAnchor.constraint(equalToConstant: 14),
            pillBox.widthAnchor.constraint(greaterThanOrEqualToConstant: 14),
            pillBox.centerYAnchor.constraint(equalTo: label.centerYAnchor),
            pillLabel.leadingAnchor.constraint(equalTo: pillBox.leadingAnchor, constant: 5),
            pillLabel.trailingAnchor.constraint(equalTo: pillBox.trailingAnchor, constant: -5),
            pillLabel.centerYAnchor.constraint(equalTo: pillBox.centerYAnchor),
        ])
        pillBox.setContentCompressionResistancePriority(.required, for: .horizontal)
        pillLabel.setContentCompressionResistancePriority(.required, for: .horizontal)
        label.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        labelClearsPill = label.trailingAnchor.constraint(lessThanOrEqualTo: pillBox.leadingAnchor, constant: -4)

        // Environment badges (hazard red) just after the label: see `badgeClip`. These two constraints are
        // soft (800 and 900) and active only while badges show; the required ones above are untouched.
        badgeClip.wantsLayer = true
        badgeClip.layer?.masksToBounds = true
        badgeClip.isHidden = true
        addSubview(badgeClip)
        let yields = label.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -60)
        yields.priority = NSLayoutConstraint.Priority(800)
        labelYieldsToBadges = yields
        let keeps = label.widthAnchor.constraint(greaterThanOrEqualToConstant: Self.keptNameWidth(displayLabel, font: label.font))
        keeps.priority = NSLayoutConstraint.Priority(900)
        labelKeepsItsName = keeps

        let rowClick = NSClickGestureRecognizer(target: self, action: #selector(tapped))
        rowClick.delegate = self
        addGestureRecognizer(rowClick)
        pillBox.addGestureRecognizer(NSClickGestureRecognizer(target: self, action: #selector(pillTapped)))

        updateAppearance()
    }

    required init?(coder: NSCoder) { fatalError() }

    private static func keptNameWidth(_ text: String, font: NSFont?) -> CGFloat {
        min(40, ceil((text as NSString).size(withAttributes: [.font: font as Any]).width))
    }

    private func updateKeptNameWidth() {
        labelKeepsItsName?.constant = Self.keptNameWidth(displayOverride, font: label.font)
    }

    /// How far from the trailing edge the label should stop to leave room for the badges: the sweater
    /// dot, the pill and the attention dot (each while it shows), a gap, the badges, a gap. Only the
    /// label's soft constraint reads it; where the badges really go is decided in `layout()`.
    private func updateBadgeReserve() {
        let showing = !environments.isEmpty
        labelYieldsToBadges?.isActive = showing
        labelKeepsItsName?.isActive = showing
        guard showing else { return }
        var column: CGFloat = 14
        if needsAttention { column = max(column, 15) }
        if !pillBox.isHidden {
            let pillWidth = max(14, pillLabel.intrinsicContentSize.width + 10)
            column = max(column, (needsAttention ? 19 : 8) + pillWidth)
        }
        labelYieldsToBadges?.constant = -(column + 4 + badgesWidth + 6)
    }

    override func layout() {
        super.layout()
        // The badges start after the label and end before the sweater dot, the pill and the attention
        // dot; what does not fit is cut off (the last badge first).
        guard !environments.isEmpty else { return }
        var limit = dot.frame.minX - 4
        if !pillBox.isHidden { limit = min(limit, pillBox.frame.minX - 4) }
        if !attentionDot.isHidden { limit = min(limit, attentionDot.frame.minX - 4) }
        let x = label.frame.maxX + 6
        let width = min(badgesWidth, limit - x)
        badgeClip.isHidden = width < 4
        badgeClip.frame = NSRect(x: x, y: label.frame.midY - Self.badgeHeight / 2, width: max(0, width), height: Self.badgeHeight)
    }

    private static func makeEnvironmentBadge(_ name: String) -> NSView {
        let text = NSTextField(labelWithString: name.uppercased())
        text.font = NSFont.systemFont(ofSize: 9, weight: .bold)
        text.textColor = Theme.hazardText
        let size = text.intrinsicContentSize
        let box = NSView(frame: NSRect(x: 0, y: 0, width: ceil(size.width) + 8, height: badgeHeight))
        box.wantsLayer = true
        box.layer?.backgroundColor = Theme.hazardRed.cgColor
        box.layer?.cornerRadius = 3
        text.frame = NSRect(x: 4, y: (badgeHeight - size.height) / 2, width: ceil(size.width), height: size.height)
        box.addSubview(text)
        box.setAccessibilityElement(true)
        box.setAccessibilityRole(.staticText)
        box.setAccessibilityLabel("remote shell open: \(name)")
        return box
    }

    @objc private func tapped() { onTap?() }

    @objc private func pillTapped() { (onBadgeTap ?? onTap)?() }

    @objc private func blockingMarkerTapped() { (onBlockingMarkerTap ?? onTap)?() }

    @objc private func waitingMarkerTapped() { (onWaitingMarkerTap ?? onTap)?() }

    private static func countText(_ count: Int) -> String { count > 99 ? "99+" : "\(count)" }

    /// A click on the pill or a shown marker belongs to its own recognizer, not the row's.
    func gestureRecognizer(_ gestureRecognizer: NSGestureRecognizer,
                           shouldAttemptToRecognizeWith event: NSEvent) -> Bool {
        let point = convert(event.locationInWindow, from: nil)
        let pills = [pillBox.isHidden ? nil : pillBox.frame, blockingMarkerHitFrame, waitingMarkerHitFrame].compactMap { $0 }
        return !pills.contains { $0.contains(point) }
    }

    /// Apply a badge in place: pill text, the blocking and waiting markers, second line (Fred/Mother/Teri
    /// built-ins only) and accessibility label. `nil` clears them. Never changes the row's height.
    func setBadge(_ badge: FocusBadge?) {
        if let pill = badge?.pill {
            pillLabel.stringValue = pill
            pillBox.isHidden = false
            pillBox.layer?.backgroundColor = Theme.cornflower.withAlphaComponent(0.25).cgColor
        } else {
            pillBox.isHidden = true
        }
        labelClearsPill?.isActive = !pillBox.isHidden
        updateBadgeReserve()
        applyNeedsYou(blocking: badge?.blocking ?? 0, waiting: badge?.waiting ?? 0)

        if focus.isBuiltIn, ["fred", "mother", "teri"].contains(focus.agentTag.lowercased()) {
            secondaryLabel?.stringValue = badge?.detail ?? baseSecondary ?? ""
        }

        if let badge {
            // `needsYouNow` adds nothing here: the blocking phrase is already in the label.
            let suffix = badge.level == .attention ? ", needs your attention" : ""
            badgeAccessibilityText = badge.accessibilityLabel + suffix
        } else {
            badgeAccessibilityText = nil
        }
        updateAccessibility()
    }

    /// Show `state` as the row's activity mark, in place. Never changes the row's size or what is where.
    func setActivity(_ state: FocusActivityState) {
        guard state != activityState else { return }
        activityState = state
        activityMark.apply(state)
        noCodebaseMark.isHidden = !focus.noCodebase || !activityMark.isHidden
        updateAccessibility()
    }

    /// The row's spoken label: the badge's phrases, then the activity phrase. A row with neither is not an
    /// accessibility element (its name is read from its label). The mark itself is never one.
    /// What VoiceOver reads for the name: a no-codebase row says "no codebase" even when the user's own
    /// label replaced the default name.
    private func spokenName(_ name: String) -> String {
        guard focus.noCodebase, !name.lowercased().contains("no codebase") else { return name }
        return name + ", no codebase"
    }

    private func updateAccessibility() {
        let phrase = activityState.accessibilityPhrase
        let text: String?
        switch (badgeAccessibilityText, phrase) {
        case (nil, nil): text = nil
        case (let badge?, nil): text = badge
        case (let badge?, let phrase?) where !badge.isEmpty: text = badge + ", " + phrase
        case (_, let phrase?): text = spokenName(displayOverride) + ", " + phrase
        }
        if let text {
            setAccessibilityElement(true)
            setAccessibilityRole(.button)
            setAccessibilityLabel(text)
        } else {
            if focus.isBuiltIn {
                setAccessibilityElement(false)
                setAccessibilityLabel(nil)
            } else {
                setAccessibilityLabel(spokenName(displayOverride))
            }
        }
    }

    private func applyNeedsYou(blocking: Int, waiting: Int) {
        let wasBlocking = self.blocking > 0
        self.blocking = max(0, blocking)
        self.waiting = max(0, waiting)
        blockingMark.apply(count: self.blocking)
        waitingMark.apply(count: self.waiting)
        if wasBlocking != (self.blocking > 0) { updateAppearance() }
        needsLayout = true
    }

    private func updateAppearance() {
        let style = highlight
        for (index, bar) in bars.enumerated() {
            bar.isHidden = index >= style.bars.count
            if index < style.bars.count { bar.layer?.backgroundColor = style.bars[index].cgColor }
        }
        layer?.backgroundColor = (style.fill ?? .clear).cgColor

        // An attributed string overrides the label's lineBreakMode, so carry truncation here.
        let para = NSMutableParagraphStyle()
        para.lineBreakMode = .byTruncatingTail
        if isActive {
            let attrs: [NSAttributedString.Key: Any] = [
                .font: isTopLevel ? Theme.navRepoFont : Theme.tabFontBold, .foregroundColor: NSColor.white, .paragraphStyle: para,
            ]
            label.attributedStringValue = NSAttributedString(string: displayOverride, attributes: attrs)
        } else {
            let color = sweaterColor ?? (isTopLevel ? Theme.navRepoColor : Theme.fgMuted)
            let attrs: [NSAttributedString.Key: Any] = [
                .font: isTopLevel ? Theme.navRepoFont : Theme.tabFont, .foregroundColor: color, .paragraphStyle: para,
            ]
            label.attributedStringValue = NSAttributedString(string: displayOverride, attributes: attrs)
        }

        if let sc = sweaterColor {
            dot.isHidden = false
            dot.layer?.backgroundColor = sc.cgColor
        } else {
            dot.isHidden = true
        }
    }
}
