import AppKit
import Combine
import SwiftUI

/// This Mac's name as the cards say it ("Perri on kobe"): the first label of its host name, lowercased.
enum PerriHostName {
    static var current: String {
        let name = ProcessInfo.processInfo.hostName
        let first = name.split(separator: ".").first.map(String.init) ?? name
        return first.isEmpty ? "this Mac" : first.lowercased()
    }
}

/// The review card, then a "Decisions" section with one card per decision. It follows the store: cards whose
/// decision, last result and sending state did not change are kept (an open confirmation stays open while another
/// decision changes); a card whose decision changed is rebuilt and its confirmation closes.
final class PerriDecisionsPaneView: NSStackView {
    let reviewCard: PerriReviewCardView
    private let decisionsHeader = NSTextField(labelWithString: "Decisions")
    private let cardsStack = NSStackView()

    /// The pane's queue count ("<n> PRs waiting"): set it and the card re-reads it.
    var queueWaiting: Int {
        get { reviewCard.queueWaiting }
        set {
            guard newValue != reviewCard.queueWaiting else { return }
            reviewCard.queueWaiting = newValue
            reviewCard.render()
        }
    }

    /// The decision cards, in on-screen order.
    var decisionCards: [PerriDecisionCardView] { cardsStack.arrangedSubviews.compactMap { $0 as? PerriDecisionCardView } }

    /// Called when the pane's height may have changed.
    var onSizeChange: (() -> Void)?

    private var fixedWidth: NSLayoutConstraint?

    private let store: PerriDecisionsStore
    private let gate: PersonGate
    private let host: String
    private let timeZone: TimeZone
    private var cards: [String: PerriDecisionCardView] = [:]
    private var subscription: AnyCancellable?

    init(store: PerriDecisionsStore, gate: PersonGate = PersonGate(), host: String = PerriHostName.current,
         queueWaiting: Int, timeZone: TimeZone = .current) {
        self.store = store
        self.gate = gate
        self.host = host
        self.timeZone = timeZone
        reviewCard = PerriReviewCardView(store: store, gate: gate, host: host, queueWaiting: queueWaiting,
                                         timeZone: timeZone)
        super.init(frame: .zero)
        build()
        reviewCard.onSizeChange = { [weak self] in self?.sizeChanged() }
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
        for v in [reviewCard, decisionsHeader, cardsStack] { addArrangedSubview(v) }
        for v in [reviewCard, cardsStack] {
            v.translatesAutoresizingMaskIntoConstraints = false
            v.widthAnchor.constraint(equalTo: widthAnchor).isActive = true
        }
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
        let same = order.count == cardsStack.arrangedSubviews.count
            && zip(order, cardsStack.arrangedSubviews).allSatisfy { $0 === $1 }
        cards = kept
        decisionsHeader.isHidden = order.isEmpty
        guard !same else { return }
        for v in cardsStack.arrangedSubviews {
            cardsStack.removeArrangedSubview(v)
            v.removeFromSuperview()
        }
        for card in order {
            cardsStack.addArrangedSubview(card)
            card.translatesAutoresizingMaskIntoConstraints = false
            card.widthAnchor.constraint(equalTo: cardsStack.widthAnchor).isActive = true
        }
        sizeChanged()
    }

    /// The height the pane needs at `width`.
    func height(forWidth width: CGFloat) -> CGFloat {
        fixedWidth?.constant = width
        layoutSubtreeIfNeeded()
        layoutSubtreeIfNeeded()
        return fittingSize.height
    }

    private func sizeChanged() {
        invalidateIntrinsicContentSize()
        onSizeChange?()
    }

    override var intrinsicContentSize: NSSize {
        NSSize(width: NSView.noIntrinsicMetric, height: fittingSize.height)
    }
}

/// The pane inside the SwiftUI queue: sized to its content at the width SwiftUI offers.
struct PerriDecisionsPaneHost: NSViewRepresentable {
    let store: PerriDecisionsStore
    let queueWaiting: Int

    func makeNSView(context: Context) -> PerriDecisionsPaneView {
        PerriDecisionsPaneView(store: store, queueWaiting: queueWaiting)
    }

    func updateNSView(_ view: PerriDecisionsPaneView, context: Context) {
        view.queueWaiting = queueWaiting
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: PerriDecisionsPaneView, context: Context) -> CGSize? {
        let width = max(proposal.width ?? 480, 240)
        return CGSize(width: width, height: max(nsView.height(forWidth: width), 1))
    }
}

/// What the Perri pane adds when the daemon advertised the features: nothing otherwise.
struct PerriDecisionsSection: View {
    @ObservedObject var store: PerriDecisionsStore
    let queueWaiting: Int

    var body: some View {
        if store.available {
            PerriDecisionsPaneHost(store: store, queueWaiting: queueWaiting)
        }
    }
}
