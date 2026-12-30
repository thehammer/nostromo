import Combine
import Foundation

/// The first-run window's state machine. It holds every rule; the view only draws `state`.
///
/// `register()` is called once per click on Start Nostromo or Try again and never otherwise (B4): the
/// periodic `refresh()` only reads the login item's status.
@MainActor
final class FirstRunModel: ObservableObject {
    enum State: Equatable {
        /// The agent is not registered: show the explanation and Start Nostromo.
        case ready
        /// Registered, but the user has not approved it in System Settings: the daemon is not running.
        case requiresApproval
        /// Registered. `report` is nil until the daemon answers.
        case running(DaemonReport?)
        /// Registering failed and the agent is still not registered.
        case failed(String)
        /// A from-source daemon is installed: nothing is registered, and the only way on is Quit.
        case conflict(String)
    }

    @Published private(set) var state: State
    @Published private(set) var claude: ClaudeCodeStatus = .ready

    private let loginItem: DaemonLoginItem
    private let installConflict: InstallConflict?
    private let configURL: URL
    private let configTemplate: () -> String?
    private let daemonProbe: () -> DaemonReport?
    private let claudeProbe: @Sendable () -> ClaudeCodeStatus
    /// The one Claude Code check, run off the main actor the first time the agent is enabled.
    private(set) var claudeTask: Task<Void, Never>?

    init(loginItem: DaemonLoginItem,
         configURL: URL,
         configTemplate: @escaping () -> String?,
         daemonProbe: @escaping () -> DaemonReport?,
         claudeProbe: @escaping @Sendable () -> ClaudeCodeStatus,
         installConflict: InstallConflict? = nil) {
        self.installConflict = installConflict
        self.loginItem = loginItem
        self.configURL = configURL
        self.configTemplate = configTemplate
        self.daemonProbe = daemonProbe
        self.claudeProbe = claudeProbe
        self.state = .ready
    }

    /// Whether the window should be shown at launch: the bundled agent is not registered and enabled, or a
    /// from-source agent is installed beside it (checked at every launch, a cheap read-only look).
    var needsFirstRun: Bool { loginItem.status != .enabled || installConflict?.blockingMessage != nil }

    /// Start Nostromo: seed the config if there is none, then register the agent. One `register()` call.
    func start() {
        if stopForConflict() { return }
        do {
            if let template = configTemplate() {
                try PublicDefaultConfig.writeIfAbsent(template, to: configURL)
            }
        } catch {
            state = .failed("Could not write the starting settings: \(error.localizedDescription)")
            return
        }
        register()
    }

    /// Try again, after approving in System Settings. One `register()` call.
    func tryAgain() {
        if stopForConflict() { return }
        register()
    }

    func openLoginItemsSettings() { loginItem.openLoginItemsSettings() }

    /// Re-read the login item's status and the daemon. Never registers. Construction does not probe, so call
    /// this once the window is going to be shown.
    func refresh() {
        if stopForConflict() { return }
        switch loginItem.status {
        case .enabled:
            state = .running(daemonProbe())
            if claudeTask == nil {
                let probe = claudeProbe
                claudeTask = Task.detached { [weak self] in
                    let status = probe()
                    await self?.setClaude(status)
                }
            }
        case .requiresApproval:
            state = .requiresApproval
        case .notRegistered:
            if case .failed = state { return }
            state = .ready
        }
    }

    private func setClaude(_ status: ClaudeCodeStatus) { claude = status }

    /// Sets `.conflict` and returns true when the from-source agent is installed. Called before every path
    /// that could register, so a conflicting install is never registered over.
    private func stopForConflict() -> Bool {
        guard let message = installConflict?.blockingMessage else { return false }
        state = .conflict(message)
        return true
    }

    private func register() {
        do {
            try loginItem.register()
        } catch {
            // Registering can throw while the status has still moved to requires-approval or enabled.
            if loginItem.status == .notRegistered {
                state = .failed("Nostromo could not start its daemon: \(error.localizedDescription)")
                return
            }
        }
        refresh()
    }
}
