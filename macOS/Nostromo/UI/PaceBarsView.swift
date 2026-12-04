import AppKit
import Combine

/// Pace-bars / health-status strip — the fixed-height row just above the status bar.
///
/// **Normal mode**: draws 2–3 horizontal gradient bars (5h, 7d, Sonnet 7d, plus any per-model scoped quota such as Fable).
/// **Health mode**: when the active focus session is unhealthy, replaces the bars
/// with a plain-text status line and Restart / New session / Dismiss buttons.
/// Switching the active focus re-evaluates which mode to show.
///
/// Health mode is exception-only: when all sessions are healthy, the view renders
/// exactly as before.
class PaceBarsView: NSView {

    // MARK: - Value texts

    /// What is printed to the right of one bar: used percentage, time to reset, pace.
    struct ValueTexts: Equatable {
        let used:  String
        let reset: String
        let pace:  String
    }

    /// The real used percentage (floored, so 99.6% never reads as 100%), the time left in the
    /// window ("2d 4h", "3h 12m", "45m"; "–" while the window has not started), and the pace.
    static func valueTexts(for window: WindowPace, now: TimeInterval) -> ValueTexts {
        let used = Int(max(0, window.usedPct).rounded(.down))
        let reset = window.resetsAt > now ? Theme.formatResetPrecise(window.resetsAt - now) : "–"
        return ValueTexts(used: "\(used)%", reset: reset, pace: String(format: "%.1fx", window.pace))
    }

    /// The rail never gets narrower than this: below it the reset time, then the percentage, are dropped.
    static let minRailWidth: CGFloat = 56

    // MARK: - Layout

    private let labelWidth:      CGFloat = 28
    private let valueWidth:      CGFloat = 36
    private let barHPad:         CGFloat = 4
    private let barVPad:         CGFloat = 3
    private let barCorner:       CGFloat = 2
    /// Height reserved at the bottom of the view for agent attribution text.
    /// When no agent data is present the area is simply empty.
    private let agentLineHeight: CGFloat = 16

    // MARK: - State

    private var cancellables     = Set<AnyCancellable>()
    private var healthView:      SessionHealthStatusView?

    /// What the bar is filled with: the chrome wash (`MainLayout` sets it from the appearance store). The
    /// health overlay carries the fill while it shows, so the two never stack.
    var fill: NSColor = Theme.bg {
        didSet {
            needsDisplay = true
            healthView?.setFill(fill)
        }
    }
    /// "Tools offline" for the active focus; sits in the bottom-right corner, above the bars.
    let toolsOfflineBadge = ToolsOfflineBadgeView()

    // MARK: - Init

    override init(frame: NSRect) {
        super.init(frame: frame)
        setup()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        setup()
    }

    private func setup() {
        wantsLayer = true

        AppStore.shared.$posture
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateHealthOrBars() }
            .store(in: &cancellables)

        AppStore.shared.$sessionHealth
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateHealthOrBars() }
            .store(in: &cancellables)

        AppStore.shared.$activeFocusAgentTag
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateHealthOrBars() }
            .store(in: &cancellables)

        toolsOfflineBadge.translatesAutoresizingMaskIntoConstraints = false
        addSubview(toolsOfflineBadge)
        NSLayoutConstraint.activate([
            toolsOfflineBadge.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -4),
            toolsOfflineBadge.bottomAnchor.constraint(equalTo: bottomAnchor, constant: -2),
            // It wraps and shrinks before it can poke out of either edge.
            toolsOfflineBadge.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: 4),
            toolsOfflineBadge.topAnchor.constraint(greaterThanOrEqualTo: topAnchor, constant: 2),
        ])
        Publishers.CombineLatest(AppStore.shared.$toolsOffline, AppStore.shared.$activeFocusSessionTag)
            .receive(on: DispatchQueue.main)
            .sink { [weak self] offline, active in
                self?.toolsOfflineBadge.apply(offline: active.map(offline.contains) ?? false)
            }
            .store(in: &cancellables)
    }

    // MARK: - Health vs. bars switching

    /// Derive the active focus's health and update the view accordingly.
    private func updateHealthOrBars() {
        let activeTag    = AppStore.shared.activeFocusAgentTag
        let chatSession  = activeTag.flatMap { AppStore.shared.sessionForHealthView(tag: $0) }
        // `displayedHealth` folds the dismissed flag: returns .healthy when dismissed.
        let activeHealth = chatSession?.displayedHealth
                        ?? activeTag.flatMap { AppStore.shared.sessionHealth[$0] }
                        ?? .healthy

        if activeHealth == .healthy {
            // Remove health overlay (if present) and restore normal bars drawing.
            if let hv = healthView {
                hv.removeFromSuperview()
                healthView = nil
            }
            // Always mark dirty — posture data may have arrived after the first
            // draw (startup race) or changed since. Without this, bars stay blank
            // if posture was nil during the initial layout pass.
            needsDisplay = true
        } else {
            // Show or update health status view.
            if healthView == nil {
                let hv = SessionHealthStatusView()
                hv.translatesAutoresizingMaskIntoConstraints = false
                addSubview(hv)
                NSLayoutConstraint.activate([
                    hv.topAnchor.constraint(equalTo: topAnchor),
                    hv.leadingAnchor.constraint(equalTo: leadingAnchor),
                    hv.trailingAnchor.constraint(equalTo: trailingAnchor),
                    hv.bottomAnchor.constraint(equalTo: bottomAnchor),
                ])
                hv.setFill(fill)
                healthView = hv
                // Erase the pace-bars drawing underneath.
                needsDisplay = true
            }
            healthView?.configure(health: activeHealth, chatSession: chatSession)
        }
    }

    // MARK: - Drawing (normal mode)

    override func draw(_ dirtyRect: NSRect) {
        // `.copy` replaces what was there, so a translucent fill is the wash itself and never darkens
        // the previous frame.
        //
        // When the health overlay is active, it carries the fill: clear the bar drawing so it doesn't
        // bleed through the overlay and the two fills don't stack.
        if healthView != nil {
            NSColor.clear.setFill()
            bounds.fill(using: .copy)
            return
        }

        fill.setFill()
        bounds.fill(using: .copy)

        // No data — just the fill, so the row doesn't flash white.
        guard let posture = AppStore.shared.posture else { return }

        var bars: [(label: String, window: WindowPace)] = []
        if let w = posture.fiveHour       { bars.append(("5h",  w)) }
        if let w = posture.sevenDay       { bars.append(("7d",  w)) }
        if let w = posture.sonnetSevenDay { bars.append(("S",   w)) }
        for (label, w) in posture.scoped  { bars.append((label, w)) }

        guard !bars.isEmpty else { return }

        // Reserve the bottom agentLineHeight pixels for attribution text.
        let barsRegion = bounds.height - agentLineHeight
        let totalVPad  = barVPad * CGFloat(bars.count + 1)
        let barHeight  = max(4, (barsRegion - totalVPad) / CGFloat(bars.count))
        let now        = Date().timeIntervalSince1970
        let texts      = bars.map { Self.valueTexts(for: $0.window, now: now) }
        let columns    = valueColumns(texts)
        let railX      = labelWidth
        let railW      = bounds.width - labelWidth - columns.total - barHPad * 2

        for (i, (label, window)) in bars.enumerated() {
            let y = agentLineHeight + barsRegion
                  - barVPad   * CGFloat(i + 1)
                  - barHeight * CGFloat(i + 1)
            drawBar(label: label, window: window, texts: texts[i], columns: columns,
                    railX: railX, railY: y, railW: railW, barH: barHeight)
        }

        // Agent attribution row (bottom strip).
        drawAgentLine(posture)
    }

    // MARK: - Agent attribution row

    /// Draws a compact agent attribution line in the bottom agentLineHeight pixels.
    ///
    /// Shows each agent's share of the Mother-attributed token total for the
    /// preferred window — "cody 58%  archie 31%  perri 11%  (attr)" — so the
    /// operator can see where the budget is going.
    ///
    /// ⚠️  These are shares of **attributed** usage only, not shares of the full
    /// window budget.  Non-Mother usage is not included.
    private func drawAgentLine(_ posture: PostureSnapshot) {
        guard !posture.agents.isEmpty else { return }

        // Prefer 7d window; fall back to 5h.
        let windowKey = posture.sevenDay != nil ? "7d" : "5h"
        let shares    = posture.attributedShares(for: windowKey)
        guard !shares.isEmpty else { return }

        // Show at most 5 agents to avoid overflow.
        let parts = shares.prefix(5).map { "\($0.name) \(Int(($0.fraction * 100).rounded()))%" }
        let text  = parts.joined(separator: "  ") + "  (attr \(windowKey))"

        let attrs: [NSAttributedString.Key: Any] = [
            .font:            Theme.firaCode(size: 9),
            .foregroundColor: Theme.fgMuted,
        ]
        text.draw(at: NSPoint(x: labelWidth, y: 3), withAttributes: attrs)
    }

    /// Widths of the three value columns (right-aligned, shared by every bar so they line up).
    /// A zero width means the column is not drawn: the reset time goes first, then the percentage,
    /// so the rail keeps at least `minRailWidth`.
    private struct ValueColumns {
        var used:  CGFloat
        var reset: CGFloat
        var pace:  CGFloat
        let gap:   CGFloat
        var total: CGFloat {
            var t = pace
            if used  > 0 { t += used  + gap }
            if reset > 0 { t += reset + gap }
            return t
        }
    }

    private func valueColumns(_ texts: [ValueTexts]) -> ValueColumns {
        let attrs: [NSAttributedString.Key: Any] = [.font: Theme.paceBarFont]
        func widest(_ pick: (ValueTexts) -> String) -> CGFloat {
            ceil(texts.map { pick($0).size(withAttributes: attrs).width }.max() ?? 0)
        }
        var cols = ValueColumns(used: widest(\.used), reset: widest(\.reset),
                                pace: max(valueWidth, widest(\.pace)), gap: 6)
        let room = bounds.width - labelWidth - barHPad * 2
        if room - cols.total < Self.minRailWidth { cols.reset = 0 }
        if room - cols.total < Self.minRailWidth { cols.used = 0 }
        return cols
    }

    private func drawBar(label: String, window: WindowPace, texts: ValueTexts, columns: ValueColumns,
                         railX: CGFloat, railY: CGFloat, railW: CGFloat, barH: CGFloat) {
        // ── Label ──────────────────────────────────────────────────────────
        let labelAttrs: [NSAttributedString.Key: Any] = [
            .font:            Theme.paceBarFont,
            .foregroundColor: Theme.fgMuted,
        ]
        label.draw(at: NSPoint(x: 4, y: railY + (barH - 10) / 2), withAttributes: labelAttrs)

        // ── Rail background ────────────────────────────────────────────────
        let railRect = NSRect(x: railX, y: railY, width: railW, height: barH)
        let railPath = NSBezierPath(roundedRect: railRect, xRadius: barCorner, yRadius: barCorner)
        Theme.borderInactive.withAlphaComponent(0.4).setFill()
        railPath.fill()

        // ── Filled portion (elapsed_pct) ───────────────────────────────────
        let fillFraction = CGFloat(max(0, min(100, window.elapsedPct))) / 100
        let fillW = railW * fillFraction

        if fillW > 0 {
            let fillRect = NSRect(x: railX, y: railY, width: fillW, height: barH)
            let fillPath = NSBezierPath(roundedRect: fillRect, xRadius: barCorner, yRadius: barCorner)

            // Aqua → red spectrum; position of red on the bar is determined by pace.
            if let gradient = Theme.paceBarGradient(pace: window.pace,
                                                    elapsedFrac: window.elapsedPct / 100.0,
                                                    paceSmoothed: window.paceSmoothed,
                                                    usedPct: window.usedPct) {
                gradient.draw(in: fillPath, angle: 0)
            }
        }

        // ── Values: used %, time to reset, pace (right-aligned columns) ─────
        let textY = railY + (barH - 10) / 2
        func draw(_ text: String, rightEdge: CGFloat, color: NSColor) {
            let attrs: [NSAttributedString.Key: Any] = [.font: Theme.paceBarFont, .foregroundColor: color]
            let w = text.size(withAttributes: attrs).width
            text.draw(at: NSPoint(x: rightEdge - w, y: textY), withAttributes: attrs)
        }
        var edge = bounds.width - barHPad
        draw(texts.pace, rightEdge: edge, color: Theme.paceColor(window.pace))
        edge -= columns.pace + columns.gap
        if columns.reset > 0 {
            draw(texts.reset, rightEdge: edge, color: Theme.fgMuted)
            edge -= columns.reset + columns.gap
        }
        if columns.used > 0 {
            draw(texts.used, rightEdge: edge, color: Theme.fg)
        }
    }
}
