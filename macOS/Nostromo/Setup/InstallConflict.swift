import Foundation

/// A from-source Nostromo daemon (`make install-daemon`, launchd label `dev.nostromo.nostromd`) is already
/// installed on this Mac. A distributed build must not register its own daemon beside it (B10): two daemons
/// would fight over the socket. It stops and says so, and never touches the from-source install.
struct InstallConflict {
    static let sourceLabel = "dev.nostromo.nostromd"

    static let message = "A from-source Nostromo daemon is installed. Run `make uninstall-daemon` in your checkout, or keep using the from-source build."

    /// Whether `~/Library/LaunchAgents/dev.nostromo.nostromd.plist` exists.
    let plistExists: () -> Bool
    /// Whether launchd has the from-source label loaded for this user.
    let labelLoaded: () -> Bool

    var detected: Bool { plistExists() || labelLoaded() }

    /// The conflict message when the from-source agent is installed or loaded, else nil.
    var blockingMessage: String? { detected ? Self.message : nil }

    static func live(home: URL = FileManager.default.homeDirectoryForCurrentUser) -> InstallConflict {
        let plist = home.appendingPathComponent("Library/LaunchAgents/\(sourceLabel).plist")
        return InstallConflict(
            plistExists: { FileManager.default.fileExists(atPath: plist.path) },
            labelLoaded: { launchdHasLoaded(label: sourceLabel) })
    }

    /// `launchctl print gui/<uid>/<label>` succeeds only for a loaded service. Read only.
    private static func launchdHasLoaded(label: String) -> Bool {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/launchctl")
        process.arguments = ["print", "gui/\(getuid())/\(label)"]
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
            process.waitUntilExit()
            return process.terminationStatus == 0
        } catch {
            return false
        }
    }
}
