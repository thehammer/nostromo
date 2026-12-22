import AppKit
import SwiftUI

/// Shown in a distributed build while the bundled daemon is not registered, or whenever a from-source daemon is installed beside it. All rules are in
/// `FirstRunModel`; this only draws its state.
final class FirstRunWindowController: NSWindowController, NSWindowDelegate {
    private let model: FirstRunModel
    private var timer: Timer?

    /// Whether the status-refresh timer is running (it stops when the window closes, by any path).
    var isRefreshing: Bool { timer?.isValid == true }

    init(model: FirstRunModel, pairAPhone: @escaping () -> Void) {
        self.model = model
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 460, height: 360),
                              styleMask: [.titled, .closable], backing: .buffered, defer: false)
        window.title = "Welcome to Nostromo"
        window.isReleasedWhenClosed = false
        super.init(window: window)
        window.delegate = self
        window.contentView = NSHostingView(rootView: FirstRunView(model: model, pairAPhone: pairAPhone))
        window.center()
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    /// The window for a distributed build whose agent is not registered and enabled, or that finds a from-source
    /// agent installed beside it (checked at every launch); nil for a source build or when neither applies.
    @MainActor
    static func makeIfNeeded(pairAPhone: @escaping () -> Void) -> FirstRunWindowController? {
        guard DaemonLoginItemConstants.isDistributedBuild() else { return nil }
        let model = FirstRunModel(
            loginItem: SMAppServiceLoginItem(),
            configURL: PublicDefaultConfig.configURL(applicationSupport: NostromoHome.applicationSupportDirectory),
            configTemplate: { PublicDefaultConfig.bundledTemplate() },
            daemonProbe: { DaemonStatusProbe.report() },
            claudeProbe: { DaemonStatusProbe.claudeCode() },
            installConflict: .live())
        guard model.needsFirstRun else { return nil }
        model.refresh()
        return FirstRunWindowController(model: model, pairAPhone: pairAPhone)
    }

    @MainActor
    func present() {
        ActivationAudit.note("firstrun:makeKeyAndOrderFront")
        window?.makeKeyAndOrderFront(nil)
        ActivationAudit.note("firstrun:activate")
        NSApp.activate(ignoringOtherApps: true)
        startRefreshing()
    }

    func startRefreshing() {
        // Reads status only (never registers): picks up the approval and the daemon coming up.
        timer?.invalidate()
        timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.model.refresh() }
        }
    }

    func windowWillClose(_ notification: Notification) {
        timer?.invalidate()
        timer = nil
    }
}

struct FirstRunView: View {
    @ObservedObject var model: FirstRunModel
    let pairAPhone: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Welcome to Nostromo").font(.title2.bold())
            content
            Spacer(minLength: 0)
            claudeNote
        }
        .padding(24)
        .frame(width: 460, height: 360, alignment: .topLeading)
    }

    @ViewBuilder private var content: some View {
        switch model.state {
        case .ready:
            explanation
            Button("Start Nostromo") { model.start() }.keyboardShortcut(.defaultAction)
        case .requiresApproval:
            Text("Nostromo's daemon is not running.").font(.headline)
            Text("macOS needs you to allow it first. Switch Nostromo on in System Settings \u{25B8} General \u{25B8} Login Items, then come back and press Try again.")
            HStack {
                Button("Open Login Items Settings") { model.openLoginItemsSettings() }
                Button("Try again") { model.tryAgain() }.keyboardShortcut(.defaultAction)
            }
        case .running(let report):
            if let report {
                Text("The daemon is running.").font(.headline)
                Text("Version \(report.version), \(report.flavor) build.").foregroundStyle(.secondary)
                Button("Pair a Phone\u{2026}") { pairAPhone() }.keyboardShortcut(.defaultAction)
            } else {
                Text("Starting the daemon\u{2026}").font(.headline)
            }
        case .conflict(let message):
            Text("Nostromo can't start here.").font(.headline)
            Text(message)
            Button("Quit") { NSApp.terminate(nil) }.keyboardShortcut(.defaultAction)
        case .failed(let message):
            Text("Nostromo could not start.").font(.headline)
            Text(message)
            Button("Try again") { model.tryAgain() }.keyboardShortcut(.defaultAction)
        }
    }

    private var explanation: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Nostromo has a small background program, the daemon, that keeps your agent sessions and approvals running. It runs while you are logged in to this Mac.")
            Text("It listens on this Mac, and for phones and iPads you pair with it on your local network. You can stop it any time with Nostromo \u{25B8} Uninstall Nostromo\u{2026}.")
                .foregroundStyle(.secondary)
        }
    }

    @ViewBuilder private var claudeNote: some View {
        switch model.claude {
        case .ready: EmptyView()
        case .missing:
            Text("Claude Code isn't installed. Install it from claude.com/claude-code; everything else works without it.")
                .font(.callout).foregroundStyle(.secondary)
        case .signedOut:
            Text("Claude Code is signed out. Run `claude` in Terminal and sign in; everything else works without it.")
                .font(.callout).foregroundStyle(.secondary)
        }
    }
}
