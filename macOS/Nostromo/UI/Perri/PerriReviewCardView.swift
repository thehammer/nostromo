import AppKit
import Combine

/// The top of the Perri pane: "Perri on kobe · 27 PRs waiting" and **Start review**, then the run's progress and
/// **Stop review**. Every sentence comes from `PerriRunCardModel`; this only draws it and wires two buttons.
///
/// Start asks the daemon to review the queue with nobody at the Mac. It posts nothing, but it spends Claude
/// time on this Mac's behalf, so it is a person-only control: a `PersonPressButton` through `PersonGate`
/// (a synthetic or app-control event, a stale event and an Accessibility press with VoiceOver off send nothing).
/// Stop is a tightening and needs no gesture and no confirmation.
final class PerriReviewCardView: NSStackView {
    let startButton = PersonPressButton(title: PerriRunCardModel.startTitle, target: nil, action: nil)
    let stopButton = NSButton(title: PerriRunCardModel.stopTitle, target: nil, action: nil)
    let headlineLabel = NSTextField(labelWithString: "")
    let detailLabel = NSTextField(wrappingLabelWithString: "")
    let noticeLabel = NSTextField(labelWithString: "")
    let progressBar = NSProgressIndicator()

    /// The count in the headline; the pane sets it from the queue and calls `render()`.
    var queueWaiting: Int

    /// Called when the card's height may have changed, so a host can resize it.
    var onSizeChange: (() -> Void)?

    private let store: PerriDecisionsStore
    private let gate: PersonGate
    private let host: String
    private let timeZone: TimeZone
    private var subscription: AnyCancellable?

    init(store: PerriDecisionsStore, gate: PersonGate, host: String, queueWaiting: Int,
         timeZone: TimeZone = .current) {
        self.store = store
        self.gate = gate
        self.host = host
        self.queueWaiting = queueWaiting
        self.timeZone = timeZone
        super.init(frame: .zero)
        build()
        subscription = store.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.render() }
        render()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    /// Wrapping text wraps at the card's width.
    override func layout() {
        super.layout()
        let width = max(0, bounds.width - 20)
        if detailLabel.preferredMaxLayoutWidth != width { detailLabel.preferredMaxLayoutWidth = width }
    }

    func render() {
        let model = PerriRunCardModel(run: store.run, host: host, queueWaiting: queueWaiting,
                                      startNotice: store.startNotice, connected: !store.offline,
                                      operatorVerified: store.operatorVerified, timeZone: timeZone)
        let before = (headlineLabel.stringValue, detailLabel.stringValue, noticeLabel.stringValue,
                      startButton.isHidden, stopButton.isHidden, progressBar.isHidden)
        startButton.isEnabled = model.startEnabled
        headlineLabel.stringValue = model.headline
        detailLabel.stringValue = model.detail ?? ""
        detailLabel.isHidden = model.detail == nil
        noticeLabel.stringValue = model.notice ?? ""
        noticeLabel.isHidden = model.notice == nil
        startButton.isHidden = !model.showsStart
        stopButton.isHidden = !model.showsStop
        progressBar.isHidden = model.progress == nil
        if let progress = model.progress { progressBar.doubleValue = progress }
        let after = (headlineLabel.stringValue, detailLabel.stringValue, noticeLabel.stringValue,
                     startButton.isHidden, stopButton.isHidden, progressBar.isHidden)
        if before != after { onSizeChange?() }
    }

    @objc private func startPressed(_ sender: PersonPressButton) {
        // The gesture (or none) behind this press: the store sends nothing without one.
        store.startReview(gesture: gate.permit(button: sender))
    }

    @objc private func stopPressed(_ sender: NSButton) {
        store.stopReview()
    }

    private func build() {
        headlineLabel.font = .systemFont(ofSize: 13, weight: .semibold)
        headlineLabel.lineBreakMode = .byTruncatingTail
        for label in [detailLabel, noticeLabel] {
            label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
            label.textColor = .secondaryLabelColor
        }
        detailLabel.isSelectable = false
        noticeLabel.lineBreakMode = .byTruncatingTail
        progressBar.isIndeterminate = false
        progressBar.minValue = 0
        progressBar.maxValue = 1
        progressBar.style = .bar
        progressBar.controlSize = .small
        progressBar.isHidden = true

        startButton.bezelStyle = .rounded
        startButton.target = self
        startButton.action = #selector(startPressed(_:))
        startButton.setAccessibilityLabel(PerriRunCardModel.startTitle)
        stopButton.bezelStyle = .rounded
        stopButton.target = self
        stopButton.action = #selector(stopPressed(_:))
        stopButton.setAccessibilityLabel(PerriRunCardModel.stopTitle)
        stopButton.isHidden = true

        let top = NSStackView(views: [headlineLabel, NSView(), startButton, stopButton])
        top.orientation = .horizontal
        top.alignment = .centerY
        top.spacing = 8
        headlineLabel.setContentHuggingPriority(.defaultLow, for: .horizontal)
        headlineLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        for v in [top, progressBar, detailLabel, noticeLabel] { addArrangedSubview(v) }
        orientation = .vertical
        alignment = .leading
        spacing = 4
        edgeInsets = NSEdgeInsets(top: 8, left: 10, bottom: 8, right: 10)
        top.translatesAutoresizingMaskIntoConstraints = false
        progressBar.translatesAutoresizingMaskIntoConstraints = false
        // Full width inside the insets.
        top.widthAnchor.constraint(equalTo: widthAnchor, constant: -20).isActive = true
        progressBar.widthAnchor.constraint(equalTo: widthAnchor, constant: -20).isActive = true
        detailLabel.translatesAutoresizingMaskIntoConstraints = false
        detailLabel.widthAnchor.constraint(equalTo: widthAnchor, constant: -20).isActive = true
    }
}
