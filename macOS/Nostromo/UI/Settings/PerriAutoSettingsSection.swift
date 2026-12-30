import AppKit
import Combine
import NostromoKit

/// Settings ▸ Devices: "Perri auto mode": the row the Perri pane shows, the rules it posts by (to read, not to
/// edit: there is nothing to configure) and what it did lately.
final class PerriAutoSettingsSection: NSStackView, DevicesSettingsSection {
    let row: PerriAutoModeRow
    /// The rules as drawn.
    private(set) var rulesTexts: [String] = []
    /// One view per line of Recent, newest first.
    var recentRows: [NSView] { recentStack.arrangedSubviews }
    /// The "Open on GitHub" of each posted review, newest first.
    private(set) var linkButtons: [NSButton] = []

    var onSizeChange: (() -> Void)?

    private static let textWidth: CGFloat = 460

    private let store: PerriAutoStore
    private let timeZone: TimeZone
    private let now: () -> Date
    private let openURL: (URL) -> Void
    private let rulesStack = NSStackView()
    private let recentHeader = NSTextField(labelWithString: "Recent")
    private let recentStack = NSStackView()
    private var links: [URL] = []
    private var lines: [PerriAutoLogLine] = []
    /// The state the log was last asked for: every post, turn on, stop and skip that changes it asks again.
    private var logAskedFor: PerriAutoStateWire?
    private var subscription: AnyCancellable?

    init(store: PerriAutoStore, gate: PersonGate, host: String = PerriHostName.current, timeZone: TimeZone = .current,
         now: @escaping () -> Date = Date.init,
         present: @escaping (PerriAutoModeSheet, NSWindow) -> Void = PerriAutoModeRow.presentAsSheet,
         openURL: @escaping (URL) -> Void = {
             ActivationAudit.note("perri-auto:open-on-github")
             NSWorkspace.shared.open($0)
         }) {
        self.store = store
        self.timeZone = timeZone
        self.now = now
        self.openURL = openURL
        row = PerriAutoModeRow(store: store, gate: gate, host: host, timeZone: timeZone, now: now, present: present)
        super.init(frame: .zero)
        build()
        render()
        subscription = store.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.render() }
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    /// Settings was opened: what it did since is asked for again.
    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if window != nil { store.loadLog() }
    }

    func render() {
        row.render()
        if let state = store.state, state != logAskedFor {
            logAskedFor = state
            store.loadLog()
        }
        renderRules()
        renderRecent()
    }

    // MARK: Building

    private func build() {
        orientation = .vertical
        alignment = .leading
        spacing = 8
        let title = NSTextField(labelWithString: "Perri auto mode")
        title.font = .systemFont(ofSize: NSFont.systemFontSize, weight: .semibold)
        recentHeader.font = .systemFont(ofSize: NSFont.smallSystemFontSize, weight: .semibold)
        recentHeader.isHidden = true
        for stack in [rulesStack, recentStack] {
            stack.orientation = .vertical
            stack.alignment = .leading
            stack.spacing = 4
        }
        for view in [title, row, rulesStack, recentHeader, recentStack] { addArrangedSubview(view) }
        row.alwaysShown = true
        row.translatesAutoresizingMaskIntoConstraints = false
        row.widthAnchor.constraint(equalToConstant: Self.textWidth + 20).isActive = true
        row.onSizeChange = { [weak self] in self?.onSizeChange?() }
    }

    private func renderRules() {
        let texts = store.state.map { state in
            PerriAutoRules.rules(for: state.rulesVersion)?
                .macLines(account: state.account, hostEgress: state.hostEgress) ?? [PerriAutoRules.updateNostromo]
        } ?? []
        guard texts != rulesTexts else { return }
        rulesTexts = texts
        replace(rulesStack, with: texts.map { label("\u{2022} " + $0) })
    }

    private func renderRecent() {
        let next = store.logRows.suffix(PerriAutoStore.logLimit).reversed()
            .map { PerriAutoLogLine($0, now: now(), timeZone: timeZone) }
        guard next != lines else { return }
        lines = next
        links = []
        linkButtons = []
        recentHeader.isHidden = next.isEmpty
        replace(recentStack, with: next.map(recentRow))
    }

    private func recentRow(_ line: PerriAutoLogLine) -> NSView {
        let text = label([line.time, line.words, line.head].compactMap { $0 }.joined(separator: " · "))
        guard let url = line.url else { return text }
        text.preferredMaxLayoutWidth = Self.textWidth - 110
        let button = NSButton(title: "Open on GitHub", target: self, action: #selector(openPressed(_:)))
        button.bezelStyle = .inline
        button.controlSize = .small
        button.tag = links.count
        button.setAccessibilityLabel("Open on GitHub: \(line.words)")
        links.append(url)
        linkButtons.append(button)
        let row = NSStackView(views: [text, button])
        row.orientation = .horizontal
        row.alignment = .firstBaseline
        row.spacing = 8
        return row
    }

    private func label(_ text: String) -> NSTextField {
        let label = NSTextField(wrappingLabelWithString: text)
        label.font = .systemFont(ofSize: NSFont.smallSystemFontSize)
        label.textColor = .secondaryLabelColor
        label.preferredMaxLayoutWidth = Self.textWidth
        label.maximumNumberOfLines = 0
        return label
    }

    private func replace(_ stack: NSStackView, with views: [NSView]) {
        for old in stack.arrangedSubviews {
            stack.removeArrangedSubview(old)
            old.removeFromSuperview()
        }
        views.forEach(stack.addArrangedSubview)
        onSizeChange?()
    }

    @objc private func openPressed(_ sender: NSButton) {
        guard links.indices.contains(sender.tag) else { return }
        openURL(links[sender.tag])
    }
}
