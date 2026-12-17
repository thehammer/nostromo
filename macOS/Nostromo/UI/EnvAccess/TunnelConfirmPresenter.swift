import AppKit
import Combine
import os

private let envLog = Logger(subsystem: "com.hammer.nostromo", category: "env-access")

extension EnvAccessBannerSeverity {
    var toastSeverity: ToastSeverity {
        switch self {
        case .info:    return .info
        case .warning: return .warning
        }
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
/// - **Open** has no key equivalent. It is off for the first second on screen (and a second after each time
///   the window becomes key) and while the window is not key (`EnvAccessStore.canOpen`, which `open` checks
///   again). Deny, not Open, has the keyboard focus when the sheet appears. Open is a key view whatever the Keyboard
///   navigation setting is, so Tab reaches it and Space presses it. Its action asks
///   `TerminalInputGuard.allowsControl` first: a synthesized click, a marked key or an Accessibility press
///   does nothing and leaves the sheet up.
/// - `closeWithoutAnswering` (the daemon resolved the request) sends nothing.
final class EnvTunnelConfirmSheet: NSWindowController, NSWindowDelegate {

    /// Open is reachable with Tab whatever "Keyboard navigation" says. It is still never the default button.
    private final class OpenButton: NSButton {
        override var canBecomeKeyView: Bool { true }
        override var acceptsFirstResponder: Bool { true }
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
            let text = NSMutableAttributedString(string: row.label + ": ", attributes: [
                .font: NSFont.systemFont(ofSize: 13), .foregroundColor: NSColor.secondaryLabelColor])
            text.append(NSAttributedString(string: row.value, attributes: [
                .font: NSFont.systemFont(ofSize: 13, weight: .semibold), .foregroundColor: tint]))
            let label = NSTextField(wrappingLabelWithAttributedString: text)
            label.preferredMaxLayoutWidth = textWidth
            label.maximumNumberOfLines = 0
            label.isSelectable = false
            label.setAccessibilityIdentifier("env-tunnel-row-\(row.label)")
            label.setAccessibilityLabel(row.text)
            rows.append(label)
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

    private func configureButtons(model: EnvTunnelSheetModel) {
        denyButton.title = model.denyTitle
        denyButton.bezelStyle = .rounded
        denyButton.keyEquivalent = "\r"
        denyButton.target = self
        denyButton.action = #selector(denyTapped(_:))
        denyButton.setAccessibilityIdentifier("env-tunnel-deny")

        openButton.title = model.openTitle
        openButton.bezelStyle = .rounded
        openButton.target = self
        openButton.action = #selector(openTapped(_:))
        openButton.setAccessibilityIdentifier("env-tunnel-open")
    }

    // MARK: - Actions

    /// Deny, Return and Escape. Harmless: it can only stop a connection, so it needs no gesture.
    @objc private func denyTapped(_ sender: Any?) {
        finish(approve: false)
    }

    /// The only thing that can open a database tunnel from this sheet: a person's click, or Tab then Space.
    @objc private func openTapped(_ sender: NSButton) {
        guard TerminalInputGuard.allowsControl(event: NSApp.currentEvent, control: sender) else {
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
