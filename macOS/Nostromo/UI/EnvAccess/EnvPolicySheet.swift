import AppKit
import Combine
import SwiftUI

/// App menu ▸ Environment Policy…: what the daemon holds, a preview of the policy file on disk, and the
/// one control that loads it.
///
/// The daemon reads the policy at start and afterwards only when a person confirms a reload here, so
/// **Load** is a person's click (`DeviceWindowGesture`: a synthetic click, a marked key or an
/// Accessibility press does nothing). The preview shows closed facts only (ids, classes, access,
/// labels, TTLs, launcher names, "script changed"); every string comes from `EnvAccessWording`.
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
            gesture: { [weak self] in DeviceWindowGesture.verdict(in: self?.window, event: currentEvent()) },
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

/// The store's state for SwiftUI: refreshed whenever the store says something changed.
final class EnvPolicyViewModel: ObservableObject {
    private let store: EnvAccessStore
    private var cancellable: AnyCancellable?

    init(store: EnvAccessStore) {
        self.store = store
        cancellable = store.changes
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.objectWillChange.send() }
    }

    var statusLine: String { store.policyStatusLine }
    var resultLine: String? { store.policyResult }
    var preview: EnvPolicyPreview? { store.preview }
    var recent: [EnvAccessRecentEntry] { store.recent }

    func checkForChanges() { store.checkForChanges() }
    func keepCurrent() { store.keepCurrent() }
    var isLoading: Bool { store.isLoading }
    /// Load the preview the person is looking at (by id), never whatever the store holds by then.
    @discardableResult func load(previewId: String) -> Bool { store.load(previewId: previewId) }
}

struct EnvPolicyView: View {
    @ObservedObject var model: EnvPolicyViewModel
    let gesture: () -> HumanGestureVerdict
    let done: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(model.statusLine)
                .font(.headline)
                .fixedSize(horizontal: false, vertical: true)
            if let result = model.resultLine {
                Text(result)
                    .font(.callout)
                    .foregroundColor(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            Button("Check for Changes\u{2026}") { model.checkForChanges() }
            if let preview = model.preview {
                previewSection(preview)
            }
            Divider()
            recentSection
            Spacer(minLength: 0)
            HStack {
                Spacer()
                Button("Done", action: done).keyboardShortcut(.cancelAction)
            }
        }
        .padding(20)
        .frame(width: 520, height: 560, alignment: .topLeading)
    }

    private func previewSection(_ preview: EnvPolicyPreview) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(EnvAccessWording.previewHeader(preview)).font(.subheadline.weight(.semibold))
            if !preview.tunnels.isEmpty {
                Text("Tunnels").font(.caption).foregroundColor(.secondary)
                ForEach(Array(preview.tunnels.enumerated()), id: \.offset) { _, tunnel in
                    Text(EnvAccessWording.previewTunnelLine(tunnel)).font(.callout)
                        .foregroundColor(tunnel.envClass == "production" ? Color(Theme.amber) : .primary)
                }
            }
            if !preview.launchers.isEmpty {
                Text("Launchers").font(.caption).foregroundColor(.secondary)
                ForEach(Array(preview.launchers.enumerated()), id: \.offset) { _, launcher in
                    Text(EnvAccessWording.previewLauncherLine(launcher)).font(.callout)
                        .foregroundColor(launcher.hashChanged ? Color(Theme.amber) : .primary)
                }
            }
            if let warning = EnvAccessWording.previewLoadWarning(preview) {
                Text(warning).font(.callout).foregroundColor(Color(Theme.amber))
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                // Keep Current is the default (Return); Load has no key equivalent.
                Button("Load") {
                    guard case .human = gesture() else { return }
                    model.load(previewId: preview.previewId)
                }
                .disabled(model.isLoading)
                Button("Keep Current") { model.keepCurrent() }.keyboardShortcut(.defaultAction)
            }
        }
    }

    private var recentSection: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Recent").font(.subheadline.weight(.semibold))
            if model.recent.isEmpty {
                Text("Nothing recent.").font(.callout).foregroundColor(.secondary)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 6) {
                        ForEach(Array(model.recent.enumerated()), id: \.offset) { _, entry in
                            VStack(alignment: .leading, spacing: 0) {
                                Text(entry.message).font(.callout).fixedSize(horizontal: false, vertical: true)
                                Text(entry.at, style: .relative).font(.caption).foregroundColor(.secondary)
                            }
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
    }
}
