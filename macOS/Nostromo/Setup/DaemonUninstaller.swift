import Foundation

/// Nostromo ▸ Uninstall Nostromo…: unregister the bundled agent and report done only once the bundled
/// daemon is gone. Settings and pairings are kept (a plain uninstall).
struct DaemonUninstaller {
    enum Outcome: Equatable {
        case done
        case stillRunning
        case failed(String)
    }

    let loginItem: DaemonLoginItem
    /// No daemon from this bundle runs and ports 47100 and 47101 are closed.
    let daemonIsGone: () -> Bool
    let sleep: (TimeInterval) async -> Void
    var attempts = 20
    var interval: TimeInterval = 0.5

    func run() async -> Outcome {
        if loginItem.status != .notRegistered {
            do { try loginItem.unregister() } catch {
                return .failed("Could not stop Nostromo's daemon: \(error.localizedDescription)")
            }
        }
        for attempt in 0..<attempts {
            if daemonIsGone() { return .done }
            if attempt < attempts - 1 { await sleep(interval) }
        }
        return .stillRunning
    }

    static func live(bundle: Bundle = .main) -> DaemonUninstaller {
        DaemonUninstaller(
            loginItem: SMAppServiceLoginItem(),
            daemonIsGone: {
                !DaemonStatusProbe.bundledDaemonRunning(bundle: bundle)
                    && DaemonStatusProbe.ports.allSatisfy { !DaemonStatusProbe.isListening(port: $0) }
            },
            sleep: { try? await Task.sleep(nanoseconds: UInt64($0 * 1_000_000_000)) })
    }
}
