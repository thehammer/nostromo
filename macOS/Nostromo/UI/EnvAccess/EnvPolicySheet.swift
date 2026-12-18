import AppKit
import Combine
import SwiftUI

/// App menu ▸ Environment Policy…: what the daemon holds, a preview of the policy file on disk, and the
/// one control that loads it.
///
/// The daemon reads the policy at start and afterwards only when a person confirms a reload here, so
/// **Load** is a person's click (`EnvAccessGesture.permitsLoad`: a synthetic click, even in a QA build,
/// a marked key or an Accessibility press with VoiceOver off does nothing). The preview shows what
/// loading the file CHANGES against the policy the daemon holds, in closed words (added and changed
/// entries first, then removals, then the unchanged ones collapsed), never a host, account or role;
/// every string comes from `EnvAccessWording`. The lists scroll; Load and Keep Current stay below them,
/// always on screen, however long the policy.
///
/// Also lists the watcher's last notices ("Recent"), kept in memory by `EnvAccessStore`.
final class EnvPolicySheet: NSWindowController {

    private static let contentSize = NSSize(width: 520, height: 560)

    init(store: EnvAccessStore = .shared, currentEvent: @escaping () -> NSEvent? = { NSApp.currentEvent }) {
        let window = NSWindow(contentRect: NSRect(origin: .zero, size: Self.contentSize),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.title = "Environment Policy"
        window.isReleasedWhenClosed = false
        super.init(window: window)
        let model = EnvPolicyViewModel(store: store)
        window.contentView = NSHostingView(rootView: EnvPolicyView(
            model: model,
            gesture: { [weak self] in EnvAccessGesture.permitsLoad(event: currentEvent(), window: self?.window) },
            done: { [weak self] in self?.dismiss() }))
        window.setContentSize(Self.contentSize)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    /// Shown as a sheet on the key window (else the main window); a beep when there is none. `onDismiss`
    /// runs when the sheet is gone either way.
    func present(onDismiss: @escaping () -> Void) {
        guard let window, window.sheetParent == nil, let host = RemoteShellPresenter.hostWindow() else {
            NSSound.beep()
            onDismiss()
            return
        }
        host.beginSheet(window) { _ in onDismiss() }
    }

    private func dismiss() {
        guard let window, let parent = window.sheetParent else { return }
        parent.endSheet(window)
    }
}
