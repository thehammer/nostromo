import AppKit
import NostromoKit

// MARK: - NavRowHighlight

/// How a focus row is marked: the fill behind it and the four fixed 3 pt bar slots down its leading edge.
/// Slot 0 (x = 0) is cornflower: the active focus. Slot 1 (x = 3) is red: an agent is blocked on the operator
/// (a pending approval) OR the focus's session has a problem. Slot 2 (x = 6) is amber: something is waiting on
/// the operator. Slot 3 (x = 9) is the quiet activity bar (`Theme.focusActivityBar`, near white so it is not
/// the cornflower of slot 0): FULL height = unread responses, HALF height (centred) = activity since the
/// operator looked, empty = nothing new. A bar's place depends only on its slot, never on which other bars
/// show; an absent bar leaves its slot empty. The fill is red when BLOCKED (a problem alone gets the red bar
/// and no fill), else cornflower when active, else none; waiting never shades the row. Bars overlay the row's
/// leading inset; they never move text or change the row's height.
struct NavRowHighlight: Equatable {
    /// How tall slot 3's bar is: the row's full height, or half of it, centred. The non-colour cue for
    /// unread (full) against activity (half).
    enum ActivityExtent: Equatable { case half, full }

    var fill: NSColor?
    /// One colour per slot (blue, red, amber, activity); `nil` leaves the slot empty.
    var slots: [NSColor?]
    /// The height of slot 3's bar; `nil` exactly when slot 3 is empty.
    var activityExtent: ActivityExtent?

    static let slotCount = 4

    /// `isBlocking` is a pending approval (it shades the row); a problem in `activity` lights the red bar only.
    /// A problem shows in the red slot, so it leaves slot 3 empty (precedence: problem > unread > activity).
    static func style(isActive: Bool, isBlocking: Bool, isWaiting: Bool = false,
                      activity: FocusActivityState = .none) -> NavRowHighlight {
        let fill: NSColor?
        if isBlocking {
            fill = Theme.blockingRowFill
        } else if isActive {
            fill = Theme.cornflower.withAlphaComponent(0.12)
        } else {
            fill = nil
        }
        let hasProblem: Bool
        let extent: ActivityExtent?
        switch activity {
        case .none: hasProblem = false; extent = nil
        case .activity: hasProblem = false; extent = .half
        case .unread: hasProblem = false; extent = .full
        case .problem: hasProblem = true; extent = nil
        }
        return NavRowHighlight(fill: fill, slots: [
            isActive ? Theme.cornflower : nil,
            isBlocking || hasProblem ? Theme.needsYouNow : nil,
            isWaiting ? Theme.waitingPillText : nil,
            extent == nil ? nil : Theme.focusActivityBar,
        ], activityExtent: extent)
    }
}

// MARK: - NoCodebaseGlyphView

/// The speech bubble that marks a focus with no codebase, drawn between the bar slots and the name (8 pt).
/// It exists on no-codebase rows only, and the name sits after it on those rows. Not an accessibility element: the row's name and second line say "No codebase".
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
    /// Click on a built-in's count pill; also a click on a built-in row while something is waiting (its deep link).
    /// Falls back to `onTap` when unset.
    var onBadgeTap: (() -> Void)?

    /// Pill text currently shown (nil when hidden). Exposed for tests.
    var pillText: String? { pillBox.isHidden ? nil : pillLabel.stringValue }
    /// The "needs you" counts, drawn as the red (slot 1, with a problem) and amber (slot 2) leading bars and
    /// spelled out in the row's tooltip and VoiceOver label. Exposed for tests and `approvals badges`.
    private(set) var blocking = 0
    /// "iPhone can send here", in the tooltip only (the row draws nothing for it).
    private var devicePresenceText: String?
    /// The one-line start-problem text drawn beside a regular row's name (opted out, deferred, failing, held).
    /// Nil, and nothing drawn, in the normal case. The same words as the head of `autostartNote`.
    var autostartLine: String? {
        didSet {
            guard autostartLine != oldValue else { return }
            autostartLabel.stringValue = autostartLine ?? ""
            autostartLabel.setAccessibilityValue(autostartLine)
            autostartLabel.isHidden = autostartLine == nil
            needsLayout = true
        }
    }
    /// What the status label shows. Exposed for tests.
    var autostartVisibleText: String? { autostartLabel.isHidden ? nil : autostartLabel.stringValue }
    var autostartLabelForTesting: NSTextField { autostartLabel }
    private let autostartLabel: NSTextField = {
        let l = NSTextField(labelWithString: "")
        l.isHidden = true   // built-in rows never show it
        return l
    }()
    private var autostartClearsPill: NSLayoutConstraint?
    private var autostartClearsAttentionDot: NSLayoutConstraint?
    /// The quiet start-problem line (opted out, deferred, failing, held), in the tooltip and help. Nil in the normal case.
    var autostartNote: String? {
        didSet {
            guard autostartNote != oldValue else { return }
            updateToolTip()
            if !focus.isBuiltIn {
                setAccessibilityHelp([baseSecondary.flatMap { $0.isEmpty ? nil : $0 }, autostartNote]
                    .compactMap { $0 }.joined(separator: "\n"))
            }
        }
    }
    private(set) var waiting = 0
    var blockingPillText: String? { blocking > 0 ? Self.countText(blocking) : nil }
    var waitingPillText: String? { waiting > 0 ? Self.countText(waiting) : nil }
    /// An agent is blocked on the operator: the row carries the red highlight.
    var showsBlockingHighlight: Bool { blocking > 0 }
    var highlight: NavRowHighlight {
        .style(isActive: isActive, isBlocking: blocking > 0, isWaiting: waiting > 0, activity: activityState)
    }
    var secondaryFrame: NSRect? { secondaryLabel?.frame }
    /// What `updateAppearance` actually drew: the row's layer fill and each leading bar (hidden, colour).
    /// Exposed for tests.
    var drawnFill: CGColor? { layer?.backgroundColor }
    var drawnBars: [(isHidden: Bool, color: CGColor?)] { bars.map { ($0.isHidden, $0.layer?.backgroundColor) } }
    /// The row style being drawn, and the last spec handed to the renderer (`nil` under Flat). Exposed for tests.
    var drawnRowStyle: SidebarRowStyle { rowStyle }
    private(set) var drawnSpec: SidebarRowStyleSpec.Row?
    /// How many style layer containers are attached to the row and its bars (0 under Flat). Exposed for tests.
    var attachedStyleContainerCount: Int { drawnSpec == nil ? 0 : renderer.attachedContainerCount }
    var secondaryVisible: Bool { secondaryLabel.map { !$0.isHidden } ?? false }
    /// Second-line text currently shown (built-in rows only: a regular focus row has no second line).
    var secondaryText: String? { secondaryLabel?.stringValue }

    // MARK: Leading bars (exposed for tests)

    static let barWidth: CGFloat = 3
    /// The four bar slots' total width: where the name's inset starts.
    static let barsWidth: CGFloat = CGFloat(NavRowHighlight.slotCount) * barWidth
    /// Gap between the bar slots and the name (or, on a no-codebase row, the speech bubble).
    static let nameGap: CGFloat = 6
    /// Where the name starts on a regular row, from the row's leading edge (an indented row adds
    /// `Theme.navChildIndent`): after the four bar slots and the gap. Constant, whatever bars show.
    static let nameLeading: CGFloat = barsWidth + nameGap
    /// The speech bubble of a no-codebase row, and the gap after it. The name is shifted right by exactly their
    /// sum on those rows (a static property of the focus, never a runtime state).
    static let noCodebaseGlyphWidth: CGFloat = 8
    static let noCodebaseGlyphGap: CGFloat = 4
    /// Where the name starts on a no-codebase row (before the child indent).
    static let noCodebaseNameLeading: CGFloat = nameLeading + noCodebaseGlyphWidth + noCodebaseGlyphGap
    /// The fixed frame of each bar slot in this row's coordinates, shown or not.
    var barSlotFrames: [NSRect] {
        (0..<NavRowHighlight.slotCount).map { NSRect(x: CGFloat($0) * Self.barWidth, y: 0, width: Self.barWidth, height: bounds.height) }
    }
    /// The real frame of each bar view (nil while hidden). Slot 3 is the full slot frame (unread) or half its
    /// height, centred (activity).
    var barFrames: [NSRect?] { bars.map { $0.isHidden ? nil : $0.frame } }
    /// The row's tooltip and its VoiceOver label, exposed for tests.
    var rowToolTip: String? { toolTip }
    var rowAccessibilityLabel: String? { accessibilityLabel() }
    var rowAccessibilityHelp: String? { accessibilityHelp() }

    /// What the quiet activity bar says now (slot 3, or the red bar for a problem). Exposed for tests.
    private(set) var activityState: FocusActivityState = .none
    /// The no-codebase speech bubble's frame (no-codebase rows only); `nil` on every other row.
    var noCodebaseGlyphFrame: NSRect? { noCodebaseMark.isHidden ? nil : noCodebaseMark.frame }
    /// Where the name is laid out by its constraints (its alignment rect: the frame less the text field's own
    /// 2 pt side padding).
    var nameAlignmentFrame: NSRect { label.alignmentRect(forFrame: label.frame) }

    // Test hooks (read-only geometry in this view's coordinates, and click simulation
    // that runs the same actions the gesture recognizers do). Used by logic tests only.
    var pillFrame: NSRect? { pillBox.isHidden ? nil : pillBox.frame }
    var attentionDotFrame: NSRect? { attentionDot.isHidden ? nil : attentionDot.frame }
    var labelFrame: NSRect { label.frame }
    func simulateRowClick() { tapped() }
    func simulatePillClick() { pillTapped() }

    var isActive: Bool = false {
        didSet { updateAppearance() }
    }

    /// How the fill and the bars are drawn. Set in place (never through a rebuild): the row redraws itself.
    var rowStyle: SidebarRowStyle = .flat {
        didSet {
            guard rowStyle != oldValue else { return }
            updateAppearance()
        }
    }
    private lazy var renderer = SidebarRowStyleRenderer()

    /// An outstanding request (e.g. a pending decision) is waiting on this focus.
    var needsAttention: Bool = false {
        didSet {
            attentionDot.isHidden = !needsAttention
            labelClearsAttentionDot?.isActive = needsAttention
            autostartClearsAttentionDot?.isActive = needsAttention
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
            rebuildBadges()
        }
    }

    /// The session is kept on this Mac (its devices cannot reach it): a small lock before the environment
    /// badges. It is spoken as "Kept on this Mac".
    var keptOnThisMac: Bool = false {
        didSet {
            guard keptOnThisMac != oldValue else { return }
            rebuildBadges()
        }
    }
    /// Whether the lock is among the row's badges. Exposed for tests.
    var showsKeptLock: Bool { keptOnThisMac }

    private func rebuildBadges() {
        badgeBoxes.forEach { $0.removeFromSuperview() }
        badgeBoxes = (keptOnThisMac ? [Self.makeKeptLockBadge()] : []) + environments.map(Self.makeEnvironmentBadge)
        var x: CGFloat = 0
        for box in badgeBoxes {
            box.frame.origin = NSPoint(x: x, y: 0)
            badgeClip.addSubview(box)
            x += box.frame.width + Self.badgeSpacing
        }
        badgesWidth = max(0, x - Self.badgeSpacing)
        badgeClip.isHidden = badgeBoxes.isEmpty
        updateBadgeReserve()
        needsLayout = true
    }

    private static func makeKeptLockBadge() -> NSView {
        let width: CGFloat = 14
        let box = NSImageView(frame: NSRect(x: 0, y: 0, width: width, height: badgeHeight))
        let config = NSImage.SymbolConfiguration(pointSize: 10, weight: .medium)
        box.image = NSImage(systemSymbolName: AccessCopy.macOnlyGlyph, accessibilityDescription: AccessCopy.sidebarLockDescription)?
            .withSymbolConfiguration(config)
        box.contentTintColor = Theme.fgMuted
        box.imageScaling = .scaleProportionallyDown
        box.setAccessibilityElement(true)
        box.setAccessibilityRole(.image)
        box.setAccessibilityLabel(AccessCopy.sidebarLockDescription)
        return box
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
    /// The leading highlight bars (3 pt each, at x = 0, 3, 6 and 9): see `NavRowHighlight`.
    private let bars           = [NSView(), NSView(), NSView(), NSView()]
    /// Slot 3's two heights: top to bottom (unread), or half the row's height centred (activity). One is active.
    private var activityBarFull: [NSLayoutConstraint] = []
    private var activityBarHalf: [NSLayoutConstraint] = []
    private let label          = NSTextField(labelWithString: "")
    private let dot            = NSView()
    private let attentionDot   = NSView()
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

        // The name and a built-in's second line start after the reserved bar slots (and the child indent); on a
        // no-codebase row, after the speech bubble as well. Fixed by the focus, never by a runtime state.
        let indent: CGFloat = indented ? Theme.navChildIndent : 0
        let bubbleLeading: CGFloat = Self.nameLeading + indent
        let leadingInset: CGFloat = (focus.noCodebase ? Self.noCodebaseNameLeading : Self.nameLeading) + indent

        // Leading highlight bars — four 3 pt slots at x = 0, 3, 6, 9 (blue, red, amber, activity). Slots 0-2 are
        // always full height; slot 3 is full height (unread) or half height, centred (activity).
        for (index, bar) in bars.enumerated() {
            bar.wantsLayer = true
            bar.isHidden = true
            bar.translatesAutoresizingMaskIntoConstraints = false
            addSubview(bar)
            NSLayoutConstraint.activate([
                bar.leadingAnchor.constraint(equalTo: leadingAnchor, constant: CGFloat(index) * Self.barWidth),
                bar.widthAnchor.constraint(equalToConstant: Self.barWidth),
            ])
            if index == NavRowHighlight.slotCount - 1 {
                activityBarFull = [bar.topAnchor.constraint(equalTo: topAnchor), bar.bottomAnchor.constraint(equalTo: bottomAnchor)]
                activityBarHalf = [bar.centerYAnchor.constraint(equalTo: centerYAnchor),
                                   bar.heightAnchor.constraint(equalTo: heightAnchor, multiplier: 0.5)]
                NSLayoutConstraint.activate(activityBarFull)
            } else {
                NSLayoutConstraint.activate([bar.topAnchor.constraint(equalTo: topAnchor), bar.bottomAnchor.constraint(equalTo: bottomAnchor)])
            }
        }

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

        // A regular row's start-problem text: one muted line after the name, same line, so the row's height
        // never changes. It gives way first (low compression resistance) and truncates with an ellipsis.
        if !focus.isBuiltIn {
            autostartLabel.font = Theme.navSubFont
            autostartLabel.textColor = Theme.fgMuted
            autostartLabel.lineBreakMode = .byTruncatingTail
            autostartLabel.maximumNumberOfLines = 1
            autostartLabel.translatesAutoresizingMaskIntoConstraints = false
            // Lower than the name's (250), so the line shrinks and truncates before the name does.
            autostartLabel.setContentCompressionResistancePriority(NSLayoutConstraint.Priority(200), for: .horizontal)
            autostartLabel.setContentHuggingPriority(.defaultLow, for: .horizontal)
            addSubview(autostartLabel)
            // Pinned 6 pt after the name's trailing edge (the name's own line, not the secondary-text slot). The
            // pin is soft so a name that fills the row squeezes the line to nothing instead of breaking layout.
            let pin = autostartLabel.leadingAnchor.constraint(equalTo: label.trailingAnchor, constant: 6)
            pin.priority = NSLayoutConstraint.Priority(750)
            autostartClearsAttentionDot = autostartLabel.trailingAnchor.constraint(lessThanOrEqualTo: attentionDot.leadingAnchor, constant: -4)
            autostartClearsAttentionDot?.isActive = needsAttention
            NSLayoutConstraint.activate([
                pin,
                autostartLabel.trailingAnchor.constraint(lessThanOrEqualTo: dot.leadingAnchor, constant: -4),
                autostartLabel.centerYAnchor.constraint(equalTo: label.centerYAnchor),
                autostartLabel.widthAnchor.constraint(greaterThanOrEqualToConstant: 0),
            ])
        }

        labelClearsAttentionDot = label.trailingAnchor.constraint(lessThanOrEqualTo: attentionDot.leadingAnchor, constant: -4)
        labelClearsAttentionDot?.isActive = needsAttention

        // A no-codebase row's speech bubble sits where the name would otherwise start; the name follows it.
        noCodebaseMark.translatesAutoresizingMaskIntoConstraints = false
        noCodebaseMark.isHidden = !focus.noCodebase
        addSubview(noCodebaseMark)
        NSLayoutConstraint.activate([
            noCodebaseMark.widthAnchor.constraint(equalToConstant: Self.noCodebaseGlyphWidth),
            noCodebaseMark.heightAnchor.constraint(equalToConstant: Self.noCodebaseGlyphWidth),
            noCodebaseMark.leadingAnchor.constraint(equalTo: leadingAnchor, constant: bubbleLeading),
            noCodebaseMark.centerYAnchor.constraint(equalTo: label.centerYAnchor),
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
        if !focus.isBuiltIn {
            autostartClearsPill = autostartLabel.trailingAnchor.constraint(lessThanOrEqualTo: pillBox.leadingAnchor, constant: -4)
        }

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
        let showing = !badgeBoxes.isEmpty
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
        if rowStyle != .flat { drawRowStyle() }   // the layers follow the row's bounds
        // The badges start after the label and end before the sweater dot, the pill and the attention
        // dot; what does not fit is cut off (the last badge first).
        guard !badgeBoxes.isEmpty else { return }
        var limit = dot.frame.minX - 4
        if !pillBox.isHidden { limit = min(limit, pillBox.frame.minX - 4) }
        if !attentionDot.isHidden { limit = min(limit, attentionDot.frame.minX - 4) }
        let x = label.frame.maxX + 6
        let width = min(badgesWidth, limit - x)
        badgeClip.isHidden = width < 4
        badgeClip.frame = NSRect(x: x, y: label.frame.midY - Self.badgeHeight / 2, width: max(0, width), height: Self.badgeHeight)
    }

    /// `CGColor`s do not track the appearance by themselves: redraw when it changes.
    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        if rowStyle != .flat { drawRowStyle() }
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

    /// A built-in with something waiting also opens its deep link (what the waiting pill used to do).
    @objc private func tapped() {
        if focus.isBuiltIn, waiting > 0 { (onBadgeTap ?? onTap)?() } else { onTap?() }
    }

    @objc private func pillTapped() { (onBadgeTap ?? onTap)?() }

    private static func countText(_ count: Int) -> String { count > 99 ? "99+" : "\(count)" }

    /// A click on the pill belongs to its own recognizer, not the row's.
    func gestureRecognizer(_ gestureRecognizer: NSGestureRecognizer,
                           shouldAttemptToRecognizeWith event: NSEvent) -> Bool {
        let point = convert(event.locationInWindow, from: nil)
        return pillBox.isHidden || !pillBox.frame.contains(point)
    }

    /// Apply a badge in place: pill text, the blocking and waiting bars, second line (Fred/Mother/Teri
    /// built-ins only) and accessibility label. `nil` clears them. Never changes the row's height.
    func setBadge(_ badge: FocusBadge?) {
        devicePresenceText = badge?.devicePresence
        if let pill = badge?.pill {
            pillLabel.stringValue = pill
            pillBox.isHidden = false
            pillBox.layer?.backgroundColor = Theme.cornflower.withAlphaComponent(0.25).cgColor
        } else {
            pillBox.isHidden = true
        }
        labelClearsPill?.isActive = !pillBox.isHidden
        autostartClearsPill?.isActive = !pillBox.isHidden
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

    /// Show `state` on the row's bars, in place: slot 3 (full = unread, half = activity) or the red bar (a
    /// problem). Never changes the row's size or what is where.
    func setActivity(_ state: FocusActivityState) {
        guard state != activityState else { return }
        activityState = state
        updateAppearance()
        updateToolTip()
        updateAccessibility()
        needsLayout = true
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

    /// The row's tooltip: the counts the bars stand for, what the activity bar or a problem says, then the
    /// secondary text a regular row does not draw.
    private func updateToolTip() {
        let counts = FocusBadge.needsYouPhrase(blocking: blocking, waiting: waiting)
        let secondary = focus.isBuiltIn ? nil : baseSecondary.flatMap { $0.isEmpty ? nil : $0 }
        let text = [counts, activityState.toolTip, devicePresenceText, autostartNote, secondary].compactMap { $0 }.joined(separator: "\n")
        toolTip = text.isEmpty ? nil : text
    }

    private func applyNeedsYou(blocking: Int, waiting: Int) {
        self.blocking = max(0, blocking)
        self.waiting = max(0, waiting)
        updateAppearance()
        updateToolTip()
        needsLayout = true
    }

    /// Hands the renderer what the style draws for the row's state and size, if that changed.
    private func drawRowStyle() {
        guard let layer else { return }
        let isDark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) != .aqua
        let spec = SidebarRowStyleSpec.row(style: rowStyle, highlight: highlight, bounds: bounds, isDark: isDark)
        guard spec != drawnSpec else { return }
        drawnSpec = spec
        renderer.apply(spec, rowLayer: layer, barHosts: bars.compactMap(\.layer))
    }

    private func updateAppearance() {
        let style = highlight
        let flat = rowStyle == .flat
        for (index, bar) in bars.enumerated() {
            let color = style.slots[index]
            bar.isHidden = color == nil
            bar.layer?.backgroundColor = flat ? color?.cgColor : nil
        }
        let half = style.activityExtent == .half
        if half {
            NSLayoutConstraint.deactivate(activityBarFull)
            NSLayoutConstraint.activate(activityBarHalf)
        } else {
            NSLayoutConstraint.deactivate(activityBarHalf)
            NSLayoutConstraint.activate(activityBarFull)
        }
        if flat {
            layer?.backgroundColor = (style.fill ?? .clear).cgColor
            if drawnSpec != nil {
                drawnSpec = nil
                renderer.apply(nil, rowLayer: layer!, barHosts: bars.compactMap(\.layer))
            }
        } else {
            layer?.backgroundColor = NSColor.clear.cgColor
            drawRowStyle()
        }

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
