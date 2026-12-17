import AppKit
import Combine
import os

private let envLog = Logger(subsystem: "com.hammer.nostromo", category: "env-access")

/// The gesture checks of the two controls that loosen environment access: Open on the tunnel confirm
/// sheet and Load on the policy sheet. Both are `HumanGesture.permit` with synthetic input never allowed,
/// so a QA build started with `NOSTROMO_QA_ALLOW_SYNTHETIC_INPUT=1` cannot approve a tunnel or load a
/// policy by app-control automation either.
///
/// An Accessibility press with no event still counts while VoiceOver is on (`HumanGesture`'s rule): a
/// VoiceOver user presses a button with the VoiceOver cursor (VO-Space), which reaches the app as an
/// Accessibility press with no event of its own, so requiring an event would lock VoiceOver users out.
enum EnvAccessGesture {

    /// Open: a real click in its own window. A key press never counts (Open is mouse-only: an agent that
    /// brings the app forward while the person types elsewhere must not turn their typing into an Open).
    static func permitsOpen(event: NSEvent?, control: NSView,
                            voiceOverEnabled: () -> Bool = { NSWorkspace.shared.isVoiceOverEnabled },
                            now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) -> Bool {
        if event?.type == .keyDown { return false }
        let verdict = HumanGesture.permit(event, control: control, voiceOverEnabled: voiceOverEnabled,
                                          allowsSynthetic: { false }, now: now)
        if case .human = verdict { return true }
        return false
    }

    /// Load: a person's click or key in the policy sheet's own window (a SwiftUI button has no view of its
    /// own, so the window's content view stands for it, as in `DeviceWindowGesture`).
    static func permitsLoad(event: NSEvent?, window: NSWindow?,
                            voiceOverEnabled: () -> Bool = { NSWorkspace.shared.isVoiceOverEnabled },
                            now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }) -> Bool {
        guard let view = window?.contentView else { return false }
        let verdict = HumanGesture.permit(event, control: view, voiceOverEnabled: voiceOverEnabled,
                                          allowsSynthetic: { false }, now: now)
        if case .human = verdict { return true }
        return false
    }
}

/// The single app-wide owner of the database-tunnel confirm sheet.
///
/// - An `env_tunnel_confirm_request` becomes an `EnvTunnelConfirmSheet` on the key window (the main
///   window, then any window, when none is key). `EnvAccessStore.present` decides what it is: a sheet
///   to show, or a request to refuse (an unknown class or access, a missing field, a second request
///   while one is on screen), which is answered Deny without showing anything. With no window to
///   host the sheet the request is denied too: nothing opens that nobody could see.
/// - An `env_tunnel_resolved` closes the sheet (sending nothing) and shows a one-line banner.
/// - The watcher's notices (`recordNotice`) become banners and join the policy sheet's "Recent".
///
/// Like `RemoteShellPresenter` it is the only subscriber to the app's tunnel events and the only
/// place a tunnel confirm sheet is built. Started once from `AppDelegate.applicationDidFinishLaunching`.
final class TunnelConfirmPresenter {

    static let shared = TunnelConfirmPresenter()

    private var cancellables = Set<AnyCancellable>()
    /// The confirm sheet on screen, if any.
    private var sheet: EnvTunnelConfirmSheet?
    private let store: EnvAccessStore

    private init(store: EnvAccessStore = .shared) {
        self.store = store
    }

    func start() {
        AppStore.shared.envTunnelConfirmFrames
            .receive(on: DispatchQueue.main)
            .sink { [weak self] frame in self?.present(frame) }
            .store(in: &cancellables)

        AppStore.shared.envTunnelResolutions
            .receive(on: DispatchQueue.main)
            .sink { [weak self] resolved in self?.handleResolved(resolved) }
            .store(in: &cancellables)

        AppStore.shared.envTunnelNotices
            .receive(on: DispatchQueue.main)
            .sink { [weak self] notice in self?.handleNotice(notice) }
            .store(in: &cancellables)

        AppStore.shared.envTunnelConnectionLost
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.handleConnectionLost() }
            .store(in: &cancellables)
    }

    // MARK: - Presenting

    private func present(_ frame: EnvTunnelConfirmFrame) {
        switch store.present(frame, focusName: Self.focusName(forTag:)) {
        case .refused:
            return
        case .sheet(let model):
            guard case .request(let request) = frame, let requestId = store.pendingRequestId else { return }
            guard let host = RemoteShellPresenter.hostWindow() else {
                envLog.notice("tunnel request denied: no window to show it in")
                store.deny(requestId: requestId)
                return
            }
            let confirm = EnvTunnelConfirmSheet(requestId: request.requestId, model: model, store: store)
            guard let sheetWindow = confirm.window else {
                store.deny(requestId: requestId)
                return
            }
            sheet = confirm
            host.beginSheet(sheetWindow) { [weak self] _ in
                if self?.sheet === confirm { self?.sheet = nil }
            }
            confirm.sheetDidBegin()
        }
    }

    /// The daemon says a request is over.
    private func handleResolved(_ resolved: EnvTunnelResolved) {
        let banner = store.resolve(resolved)
        if sheet?.requestId == resolved.requestId { closeSheetWithoutAnswering() }
        if let banner { AppStore.shared.envAccessBanners.send(banner) }
    }

    /// The daemon forgot the request with its connection: the sheet has nothing left to answer.
    private func handleConnectionLost() {
        store.connectionLost()
        closeSheetWithoutAnswering()
    }

    private func closeSheetWithoutAnswering() {
        guard let onScreen = sheet else { return }
        sheet = nil
        onScreen.closeWithoutAnswering()
    }

    private func handleNotice(_ notice: EnvTunnelNotice) {
        let banner = store.record(notice, focusName: Self.focusName(forTag:))
        AppStore.shared.envAccessBanners.send(banner)
    }

    /// The app's own name for the focus a tag belongs to (the sidebar's), never anything the daemon sent.
    private static func focusName(forTag tag: String) -> String? {
        FocusStore.shared.focuses.first { $0.sessionTag == tag }?.displayName
    }
}

/// "Open a production database connection?": the one place a production database tunnel opens.
///
/// It shows only what the daemon pinned for this request (`EnvTunnelSheetModel`): the class, the access,
/// the database label, the launcher, who asked and how long it stays open. Never a command or a query.
///
/// - **Deny** is the default button (`keyEquivalent = "\r"`), so Return denies, and Escape denies too
///   (`cancelOperation`). Closing the window without an answer is a Deny.
/// - **Open** has no key equivalent and is mouse-only: it never takes the keyboard focus (Tab skips it,
///   so Space cannot press it) and its action refuses a key event. Every prompt here is production, a
///   staging write, or a staging read through a user that may write, so this holds for all of them. The
///   stricter of the two choices on purpose: restarting the delay when Open gains focus would still let
///   an agent that brought the app forward turn the person's Tab-then-Space into an Open a second later.
///   Open is off for the first second on screen (and a second after each time the window becomes key) and
///   while the window is not key (`EnvAccessStore.canOpen`, which `open` checks again). Its action asks
///   `EnvAccessGesture.permitsOpen` first: a synthesized click (even in a QA build), a key press or an
///   Accessibility press with VoiceOver off does nothing and leaves the sheet up.
/// - `closeWithoutAnswering` (the daemon resolved the request) sends nothing.
final class EnvTunnelConfirmSheet: NSWindowController, NSWindowDelegate {

    /// Mouse-only: never a key view or first responder, whatever "Keyboard navigation" says, so no typing
    /// can reach it. Never the default button either.
    final class OpenButton: NSButton {
        override var canBecomeKeyView: Bool { false }
        override var acceptsFirstResponder: Bool { false }
    }

    /// Deny takes the keyboard focus when the sheet appears, whatever the Keyboard navigation setting is,
    /// so a stray Space or Return goes to Deny and never to Open.
    private final class DenyButton: NSButton {
        override var canBecomeKeyView: Bool { true }
        override var acceptsFirstResponder: Bool { true }
    }

    /// Escape lands in `cancelOperation`, which denies like the Deny button.
    private final class SheetWindow: NSWindow {
        var onCancel: (() -> Void)?
        override func cancelOperation(_ sender: Any?) { onCancel?() }
    }

    private static let contentWidth: CGFloat = 460

    let requestId: String
    private let store: EnvAccessStore

    private let denyButton = DenyButton(frame: .zero)
    private let openButton = OpenButton(frame: .zero)
    /// Invisible, so Escape has a key equivalent without a second visible button.
    private let escapeButton = NSButton(frame: .zero)

    /// Set before anything that can close the sheet, so no later path can answer for it.
    private var resolved = false
    private var observers: [NSObjectProtocol] = []
    private var openTimer: Timer?

    init(requestId: String, model: EnvTunnelSheetModel, store: EnvAccessStore = .shared) {
        self.requestId = requestId
        self.store = store

        let win = SheetWindow(contentRect: NSRect(x: 0, y: 0, width: Self.contentWidth, height: 220),
                              styleMask: [.titled], backing: .buffered, defer: false)
        win.title = "Database connection"
        win.isReleasedWhenClosed = false
        win.appearance = NSAppearance(named: .darkAqua)

        super.init(window: win)
        win.delegate = self
        win.onCancel = { [weak self] in self?.denyTapped(nil) }
        buildContent(model: model)
        win.initialFirstResponder = denyButton
        openButton.isEnabled = false

        // Open's delay starts over each time the window becomes key, and Open is off while it is not.
        let center = NotificationCenter.default
        observers.append(center.addObserver(forName: NSWindow.didBecomeKeyNotification, object: win, queue: .main) {
            [weak self] _ in self?.windowBecameKey()
        })
        observers.append(center.addObserver(forName: NSWindow.didResignKeyNotification, object: win, queue: .main) {
            [weak self] _ in self?.refreshOpenEnabled()
        })
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        observers.forEach(NotificationCenter.default.removeObserver)
        openTimer?.invalidate()
    }

    /// Called once the sheet is on its window: Open comes on after the delay, if the window is key then.
    func sheetDidBegin() {
        windowBecameKey()
    }

    /// The window is key (again): Open is off and the delay starts over.
    private func windowBecameKey() {
        guard !resolved else { return }
        store.windowBecameKey()
        refreshOpenEnabled()
        openTimer?.invalidate()
        let timer = Timer(timeInterval: EnvAccessStore.openDelay, repeats: false) { [weak self] _ in
            self?.refreshOpenEnabled()
        }
        RunLoop.main.add(timer, forMode: .common)
        openTimer = timer
    }

    // MARK: - Closing without an answer

    /// The daemon resolved the request: close without sending anything.
    func closeWithoutAnswering() {
        guard !resolved else { return }
        resolved = true
        disableButtons()
        endSheetIfPresented()
    }

    /// The window closed some way that is not Deny or Open: that is a Deny, never an Open.
    func windowWillClose(_ notification: Notification) {
        finish(approve: false)
    }

    // MARK: - Build

    private func buildContent(model: EnvTunnelSheetModel) {
        guard let contentView = window?.contentView else { return }
        let textWidth = Self.contentWidth - 40
        // Production wears the app's warning tint, on the title and on every row.
        let tint: NSColor = model.isProduction ? Theme.amber : .white

        let titleLabel = NSTextField(wrappingLabelWithString: model.title)
        titleLabel.preferredMaxLayoutWidth = textWidth
        titleLabel.font = .systemFont(ofSize: 22, weight: .bold)
        titleLabel.textColor = tint
        titleLabel.maximumNumberOfLines = 0
        titleLabel.isSelectable = false
        titleLabel.setAccessibilityIdentifier("env-tunnel-title")

        var rows: [NSView] = [titleLabel]
        for row in model.rows {
            rows.append(rowView(row, tint: tint, width: textWidth))
        }

        let footer = NSTextField(wrappingLabelWithString: model.footer)
        footer.preferredMaxLayoutWidth = textWidth
        footer.font = .systemFont(ofSize: 11)
        footer.textColor = .tertiaryLabelColor
        footer.maximumNumberOfLines = 0
        footer.isSelectable = false
        footer.setAccessibilityIdentifier("env-tunnel-footer")
        rows.append(footer)

        let stack = NSStackView(views: rows)
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 8
        stack.setCustomSpacing(16, after: titleLabel)
        stack.translatesAutoresizingMaskIntoConstraints = false
        contentView.addSubview(stack)

        configureButtons(model: model)
        let buttons = NSStackView(views: [denyButton, openButton])
        buttons.orientation = .horizontal
        buttons.spacing = 12
        buttons.translatesAutoresizingMaskIntoConstraints = false
        contentView.addSubview(buttons)

        // Zero-size and see-through, but in the hierarchy: a key equivalent only fires for a visible view.
        escapeButton.title = ""
        escapeButton.isBordered = false
        escapeButton.keyEquivalent = "\u{1b}"
        escapeButton.target = self
        escapeButton.action = #selector(denyTapped(_:))
        escapeButton.alphaValue = 0
        escapeButton.setAccessibilityElement(false)
        escapeButton.translatesAutoresizingMaskIntoConstraints = false
        contentView.addSubview(escapeButton)

        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: contentView.topAnchor, constant: 22),
            stack.leadingAnchor.constraint(equalTo: contentView.leadingAnchor, constant: 20),
            stack.trailingAnchor.constraint(lessThanOrEqualTo: contentView.trailingAnchor, constant: -20),
            stack.widthAnchor.constraint(lessThanOrEqualToConstant: textWidth),

            buttons.topAnchor.constraint(equalTo: stack.bottomAnchor, constant: 22),
            buttons.trailingAnchor.constraint(equalTo: contentView.trailingAnchor, constant: -20),
            buttons.bottomAnchor.constraint(equalTo: contentView.bottomAnchor, constant: -20),

            escapeButton.widthAnchor.constraint(equalToConstant: 1),
            escapeButton.heightAnchor.constraint(equalToConstant: 1),
            escapeButton.leadingAnchor.constraint(equalTo: contentView.leadingAnchor),
            escapeButton.bottomAnchor.constraint(equalTo: contentView.bottomAnchor),
        ])
        window?.fitContent(toWidth: Self.contentWidth)
    }

    /// "Label: value" on one line. The value is a single-line field that truncates with an ellipsis and
    /// never wraps, so no label the daemon or an agent chose can spill into the rows below and pass for
    /// one of them. "Asked by" (a name an agent can set) also sits in a bordered box of its own.
    private func rowView(_ row: EnvTunnelSheetRow, tint: NSColor, width: CGFloat) -> NSView {
        let label = NSTextField(labelWithString: row.label + ":")
        label.font = .systemFont(ofSize: 13)
        label.textColor = .secondaryLabelColor
        label.isSelectable = false
        label.setContentCompressionResistancePriority(.required, for: .horizontal)
        label.setContentHuggingPriority(.required, for: .horizontal)

        let value = NSTextField(labelWithString: row.value)
        value.font = .systemFont(ofSize: 13, weight: .semibold)
        value.textColor = tint
        value.isSelectable = false
        value.usesSingleLineMode = true
        value.maximumNumberOfLines = 1
        value.lineBreakMode = .byTruncatingTail
        value.cell?.wraps = false
        value.cell?.truncatesLastVisibleLine = true
        value.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        value.setAccessibilityIdentifier("env-tunnel-row-\(row.label)")
        if row.label == "Asked by" {
            value.isBordered = true
            value.drawsBackground = true
            value.backgroundColor = NSColor.white.withAlphaComponent(0.08)
            value.setAccessibilityIdentifier("env-tunnel-asked-by")
        }

        let line = NSStackView(views: [label, value])
        line.orientation = .horizontal
        line.alignment = .firstBaseline
        line.spacing = 4
        line.translatesAutoresizingMaskIntoConstraints = false
        line.widthAnchor.constraint(lessThanOrEqualToConstant: width).isActive = true
        line.setAccessibilityElement(true)
        line.setAccessibilityRole(.staticText)
        line.setAccessibilityLabel(row.text)
        return line
    }

    private func configureButtons(model: EnvTunnelSheetModel) {
        denyButton.title = model.denyTitle
        denyButton.bezelStyle = .rounded
        denyButton.keyEquivalent = "\r"
        denyButton.target = self
        denyButton.action = #selector(denyTapped(_:))
        denyButton.setAccessibilityIdentifier("env-tunnel-deny")

        openButton.title = model.openTitle
        openButton.bezelStyle = .rounded
        openButton.refusesFirstResponder = true
        openButton.target = self
        openButton.action = #selector(openTapped(_:))
        openButton.setAccessibilityIdentifier("env-tunnel-open")
    }

    // MARK: - Actions

    /// Deny, Return and Escape. Harmless: it can only stop a connection, so it needs no gesture.
    @objc private func denyTapped(_ sender: Any?) {
        finish(approve: false)
    }

    /// The only thing that can open a database tunnel from this sheet: a person's click.
    @objc private func openTapped(_ sender: NSButton) {
        guard EnvAccessGesture.permitsOpen(event: NSApp.currentEvent, control: sender) else {
            envLog.notice("open refused: not a human gesture (request \(self.requestId, privacy: .public))")
            return
        }
        finish(approve: true)
    }

    // MARK: - Private

    /// Open is on only after the first second, and only while this window is key.
    private func refreshOpenEnabled() {
        guard !resolved else { return }
        openButton.isEnabled = store.canOpen(windowIsKey: window?.isKeyWindow ?? false)
    }

    /// The one path every answer takes: claim it, close the sheet, then send. The store sends at most
    /// one answer per request, and sends an Open only when its own delay and key-window check hold.
    private func finish(approve: Bool) {
        guard !resolved else { return }
        if approve {
            guard store.open(requestId: requestId, windowIsKey: window?.isKeyWindow ?? false) else { return }
        }
        resolved = true
        disableButtons()
        endSheetIfPresented()
        if !approve { store.deny(requestId: requestId) }
    }

    private func disableButtons() {
        openTimer?.invalidate()
        denyButton.isEnabled = false
        openButton.isEnabled = false
        escapeButton.isEnabled = false
    }

    private func endSheetIfPresented() {
        guard let window, let parent = window.sheetParent else { return }
        parent.endSheet(window)
    }
}
