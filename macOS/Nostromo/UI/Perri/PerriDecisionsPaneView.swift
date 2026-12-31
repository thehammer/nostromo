import AppKit
import Combine
import NostromoKit
import SwiftUI

/// This Mac's name as the cards say it ("Perri on kobe"): the first label of its host name, lowercased.
enum PerriHostName {
    static var current: String {
        let name = ProcessInfo.processInfo.hostName
        let first = name.split(separator: ".").first.map(String.init) ?? name
        return first.isEmpty ? "this Mac" : first.lowercased()
    }
}

/// Whether "Done (N)" is open: kept while the app runs, so a pane made again opens as it was left.
final class PerriDoneExpanded {
    static let shared = PerriDoneExpanded()
    var isExpanded = false
}

/// Auto mode's row, the review card, then a "Decisions" section with one card per decision. It follows the store:
/// cards whose decision, last result and sending state did not change are kept (an open confirmation stays open
/// while another decision changes); a card whose decision changed is rebuilt and its confirmation closes. Finished
/// decisions (`PerriDecisionFold`) sit below the others, behind "Done (N)".
final class PerriDecisionsPaneView: NSStackView {
    /// Auto mode on this Mac: hidden while the daemon does not have it.
    let autoRow: PerriAutoModeRow?
    let reviewCard: PerriReviewCardView
    private let decisionsHeader = NSTextField(labelWithString: "Decisions")
    private let cardsStack = NSStackView()
    /// Shows and hides the finished cards. A view control only: it sends nothing.
    let doneButton = NSButton(title: "", target: nil, action: nil)
    private let doneExpanded: PerriDoneExpanded

    /// The pane's queue count ("<n> PRs waiting"): set it and the card re-reads it.
    var queueWaiting: Int {
        get { reviewCard.queueWaiting }
        set {
            guard newValue != reviewCard.queueWaiting else { return }
            reviewCard.queueWaiting = newValue
            reviewCard.render()
        }
    }

    /// The decision cards on screen, in order.
    var decisionCards: [PerriDecisionCardView] { cardsStack.arrangedSubviews.compactMap { $0 as? PerriDecisionCardView } }

    /// Called with the pane's content height after each measurement, always on a later main-queue turn.
    var onHeightChange: ((CGFloat) -> Void)?

    /// The width SwiftUI last offered; the next measurement lays the pane out at it.
    var offeredWidth: CGFloat = 480 {
        didSet { if offeredWidth != measuredWidth { scheduleMeasure() } }
    }

    private var fixedWidth: NSLayoutConstraint?
    private var measuredWidth: CGFloat = 0
    private var measurePending = false

    private let store: PerriDecisionsStore
    private let gate: PersonGate
    private let host: String
    private let timeZone: TimeZone
    private var cards: [String: PerriDecisionCardView] = [:]
    private var subscription: AnyCancellable?

    init(store: PerriDecisionsStore, autoStore: PerriAutoStore? = nil, gate: PersonGate = PersonGate(),
         host: String = PerriHostName.current, queueWaiting: Int, timeZone: TimeZone = .current,
         doneExpanded: PerriDoneExpanded = .shared) {
        self.doneExpanded = doneExpanded
        self.store = store
        self.gate = gate
        self.host = host
        self.timeZone = timeZone
        autoRow = autoStore.map { PerriAutoModeRow(store: $0, gate: gate, host: host, timeZone: timeZone) }
        reviewCard = PerriReviewCardView(store: store, gate: gate, host: host, queueWaiting: queueWaiting,
                                         timeZone: timeZone)
        super.init(frame: .zero)
        build()
        reviewCard.onSizeChange = { [weak self] in self?.sizeChanged() }
        autoRow?.onSizeChange = { [weak self] in self?.sizeChanged() }
        subscription = store.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.rebuildCards() }
        rebuildCards()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    private func build() {
        orientation = .vertical
        alignment = .leading
        spacing = 6
        translatesAutoresizingMaskIntoConstraints = false
        let fixed = widthAnchor.constraint(equalToConstant: 480)
        fixed.priority = .required
        fixed.isActive = true
        fixedWidth = fixed
        decisionsHeader.font = .systemFont(ofSize: 11, weight: .semibold)
        decisionsHeader.textColor = .secondaryLabelColor
        decisionsHeader.setAccessibilityLabel("Decisions")
        cardsStack.orientation = .vertical
        cardsStack.alignment = .leading
        cardsStack.spacing = 8
        doneButton.isBordered = false
        doneButton.imagePosition = .imageLeading
        doneButton.font = .systemFont(ofSize: 11, weight: .semibold)
        doneButton.contentTintColor = .secondaryLabelColor
        doneButton.target = self
        doneButton.action = #selector(toggleDone)
        if let autoRow { addArrangedSubview(autoRow) }
        for v in [reviewCard, decisionsHeader, cardsStack] { addArrangedSubview(v) }
        for v in [autoRow, reviewCard, cardsStack].compactMap({ $0 }) {
            v.translatesAutoresizingMaskIntoConstraints = false
            v.widthAnchor.constraint(equalTo: widthAnchor).isActive = true
        }
    }

    @objc private func toggleDone() {
        doneExpanded.isExpanded.toggle()
        rebuildCards()
    }

    private func rebuildCards() {
        var kept: [String: PerriDecisionCardView] = [:]
        var order: [PerriDecisionCardView] = []
        for decision in store.decisions {
            let result = store.lastResults[decision.id]
            if let old = cards[decision.id], old.decision == decision, old.lastResult == result,
               old.isSending == store.isSending(decision.id) {
                kept[decision.id] = old
                order.append(old)
                continue
            }
            let card = PerriDecisionCardView(decision: decision, host: host, lastResult: result, store: store,
                                             gate: gate, timeZone: timeZone)
            card.onSizeChange = { [weak self] in self?.sizeChanged() }
            kept[decision.id] = card
            order.append(card)
        }
        for (id, old) in cards where kept[id] !== old { old.closeConfirmation() }
        cards = kept
        decisionsHeader.isHidden = order.isEmpty
        let isDone = { (card: PerriDecisionCardView) in
            PerriDecisionFold.isDone(stateWord: card.decision.state.rawValue)
        }
        let done = order.filter(isDone)
        var shown: [NSView] = order.filter { !isDone($0) }
        let expanded = doneExpanded.isExpanded
        doneButton.isHidden = done.isEmpty
        doneButton.title = "Done (\(done.count))"
        doneButton.image = NSImage(systemSymbolName: expanded ? "chevron.down" : "chevron.right",
                                   accessibilityDescription: nil)
        doneButton.setAccessibilityLabel("Done, \(done.count), \(expanded ? "expanded" : "collapsed")")
        if !done.isEmpty {
            shown.append(doneButton)
            if expanded { shown += done as [NSView] }
        }
        let same = shown.count == cardsStack.arrangedSubviews.count
            && zip(shown, cardsStack.arrangedSubviews).allSatisfy { $0 === $1 }
        guard !same else { return }
        for v in cardsStack.arrangedSubviews {
            cardsStack.removeArrangedSubview(v)
            v.removeFromSuperview()
        }
        for view in shown {
            cardsStack.addArrangedSubview(view)
            guard view !== doneButton else { continue }
            view.translatesAutoresizingMaskIntoConstraints = false
            view.widthAnchor.constraint(equalTo: cardsStack.widthAnchor).isActive = true
        }
        sizeChanged()
    }

    private func sizeChanged() { scheduleMeasure() }

    /// Measures on a later main-queue turn. The pane must never be laid out from inside SwiftUI's update
    /// (`sizeThatFits`, `updateNSView`): laying out the cards there makes AppKit controls render their own SwiftUI
    /// content mid-update, and AttributeGraph aborts.
    private func scheduleMeasure() {
        guard !measurePending else { return }
        measurePending = true
        DispatchQueue.main.async { [weak self] in self?.measure() }
    }

    /// Lays the pane out at the offered width (twice, so wrapping labels pick up their width) and reports the
    /// height it needs.
    private func measure() {
        measurePending = false
        measuredWidth = offeredWidth
        fixedWidth?.constant = offeredWidth
        layoutSubtreeIfNeeded()
        layoutSubtreeIfNeeded()
        onHeightChange?(fittingSize.height)
    }
}

/// The pane inside the SwiftUI queue: sized to its content at the width SwiftUI offers.
///
/// `sizeThatFits` lays nothing out. It notes the offered width and answers with `height`, which the pane measured
/// on an earlier main-queue turn and reported into SwiftUI state; a new width or new content is measured on the
/// next turn and the new height re-sizes the pane.
struct PerriDecisionsPaneHost: NSViewRepresentable {
    let store: PerriDecisionsStore
    var autoStore: PerriAutoStore?
    let queueWaiting: Int
    @Binding var height: CGFloat

    func makeNSView(context: Context) -> PerriDecisionsPaneView {
        let view = PerriDecisionsPaneView(store: store, autoStore: autoStore, queueWaiting: queueWaiting)
        view.onHeightChange = reportHeight
        return view
    }

    func updateNSView(_ view: PerriDecisionsPaneView, context: Context) {
        view.onHeightChange = reportHeight
        view.queueWaiting = queueWaiting
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: PerriDecisionsPaneView, context: Context) -> CGSize? {
        // A probe with no width (or an infinite one) keeps the width the pane is measured at.
        guard let offered = proposal.width, offered.isFinite else {
            return CGSize(width: nsView.offeredWidth, height: max(height, 1))
        }
        let width = max(offered, 240)
        nsView.offeredWidth = width
        return CGSize(width: width, height: max(height, 1))
    }

    private func reportHeight(_ measured: CGFloat) {
        if height != measured { height = measured }
    }
}

/// What the Perri pane adds when the daemon advertised the features: nothing otherwise.
struct PerriDecisionsSection: View {
    @ObservedObject var store: PerriDecisionsStore
    var autoStore: PerriAutoStore?
    let queueWaiting: Int
    @State private var paneHeight: CGFloat = 1

    var body: some View {
        if store.available {
            PerriDecisionsPaneHost(store: store, autoStore: autoStore, queueWaiting: queueWaiting,
                                   height: $paneHeight)
        }
    }
}
