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
    /// Whether the input behind Load's action was a person's own, in this window.
    let gesture: () -> Bool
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
            // Everything that can grow scrolls; the buttons below never leave the window.
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if let preview = model.preview {
                        previewList(preview)
                        Divider()
                    }
                    recentSection
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxHeight: .infinity)
            if let preview = model.preview {
                loadButtons(preview)
            }
            HStack {
                Spacer()
                Button("Done", action: done).keyboardShortcut(.cancelAction)
            }
        }
        .padding(20)
        .frame(width: 520, height: 560, alignment: .topLeading)
    }

    private func previewList(_ preview: EnvPolicyPreview) -> some View {
        let sections = EnvAccessWording.previewSections(preview)
        return VStack(alignment: .leading, spacing: 8) {
            Text(EnvAccessWording.previewHeader(preview)).font(.subheadline.weight(.semibold))
            if let notice = sections.notice {
                Text(notice).font(.callout).foregroundColor(Color(Theme.amber))
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let watcher = sections.watcherLine {
                Text(watcher).font(.callout).fixedSize(horizontal: false, vertical: true)
            }
            if !sections.changed.isEmpty {
                Text(preview.showsChanges ? "Added and changed" : "In the file").font(.caption).foregroundColor(.secondary)
                items(sections.changed)
            }
            if !sections.removed.isEmpty {
                Text("Removed").font(.caption).foregroundColor(.secondary)
                items(sections.removed)
            }
            if !sections.unchanged.isEmpty {
                DisclosureGroup(EnvAccessWording.unchangedSummary(sections.unchanged.count)) {
                    items(sections.unchanged)
                }
                .font(.caption)
            }
            if let warning = EnvAccessWording.previewLoadWarning(preview) {
                Text(warning).font(.callout).foregroundColor(Color(Theme.amber))
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func items(_ list: [EnvPolicyPreviewItem]) -> some View {
        ForEach(Array(list.enumerated()), id: \.offset) { _, item in
            VStack(alignment: .leading, spacing: 2) {
                Text(item.line).font(.callout)
                    .foregroundColor(item.isProduction ? Color(Theme.amber) : .primary)
                    .fixedSize(horizontal: false, vertical: true)
                if let change = item.changeLine {
                    Text(change).font(.caption.weight(.semibold))
                        .foregroundColor(item.warnings.isEmpty ? .secondary : Color(Theme.amber))
                        .fixedSize(horizontal: false, vertical: true)
                }
                ForEach(Array(item.warnings.enumerated()), id: \.offset) { _, warning in
                    Label(warning, systemImage: "exclamationmark.triangle.fill")
                        .font(.caption.weight(.semibold))
                        .foregroundColor(Color(Theme.amber))
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }

    /// Outside the scroll view: always visible.
    private func loadButtons(_ preview: EnvPolicyPreview) -> some View {
        HStack {
            // Keep Current is the default (Return); Load has no key equivalent.
            Button("Load") {
                guard gesture() else { return }
                model.load(previewId: preview.previewId)
            }
            .disabled(model.isLoading)
            Button("Keep Current") { model.keepCurrent() }.keyboardShortcut(.defaultAction)
        }
    }

    private var recentSection: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Recent").font(.subheadline.weight(.semibold))
            if model.recent.isEmpty {
                Text("Nothing recent.").font(.callout).foregroundColor(.secondary)
            } else {
                ForEach(Array(model.recent.enumerated()), id: \.offset) { _, entry in
                    VStack(alignment: .leading, spacing: 0) {
                        Text(entry.message).font(.callout).fixedSize(horizontal: false, vertical: true)
                        Text(entry.at, style: .relative).font(.caption).foregroundColor(.secondary)
                    }
                }
            }
        }
    }
}
