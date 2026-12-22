import Foundation

/// What the first-run window shows about the running daemon.
struct DaemonReport: Equatable {
    var version: String   // "0.1.0 (abc1234567)"
    var flavor: String    // "distributed" or "source"
}

enum ClaudeCodeStatus: Equatable {
    case ready
    case missing
    case signedOut
}

/// Real probes for the daemon and Claude Code. Each is a closure in the model so tests never touch them.
enum DaemonStatusProbe {
    static let ports: [UInt16] = [47100, 47101]

    /// The bundled daemon's `--version` line (`nostromd 0.1.0 (abc1234567) distributed`), once its TCP
    /// listener answers. launchd runs that same binary, so its version is the running daemon's.
    static func report(bundle: Bundle = .main) -> DaemonReport? {
        guard isListening(port: 47100),
              let helper = bundle.bundleURL.appendingPathComponent("Contents/Helpers/nostromd") as URL?,
              let line = run(helper.path, ["--version"])?.trimmingCharacters(in: .whitespacesAndNewlines)
        else { return nil }
        let parts = line.split(separator: " ").map(String.init)   // nostromd <version> (<commit>) <flavor>
        guard parts.count >= 4 else { return DaemonReport(version: line, flavor: "unknown") }
        return DaemonReport(version: "\(parts[1]) \(parts[2])", flavor: parts[3])
    }

    static func isListening(port: UInt16) -> Bool {
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { return false }
        defer { close(fd) }
        SocketSafety.disableSigPipe(fd)
        var addr = sockaddr_in()
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = port.bigEndian
        addr.sin_addr.s_addr = inet_addr("127.0.0.1")
        let result = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                connect(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }
        return result == 0
    }

    /// True when a `nostromd` from this bundle is running.
    static func bundledDaemonRunning(bundle: Bundle = .main) -> Bool {
        let path = bundle.bundleURL.appendingPathComponent("Contents/Helpers/nostromd").path
        return run("/usr/bin/pgrep", ["-f", path]) != nil
    }

    static func claudeCode(home: String = NostromoHome.userHome.path) -> ClaudeCodeStatus {
        let dirs = ["\(home)/bin", "\(home)/.local/bin", "\(home)/.cargo/bin", "\(home)/.claude/bin",
                    "/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"]
        guard let claude = dirs.map({ "\($0)/claude" }).first(where: { FileManager.default.isExecutableFile(atPath: $0) })
        else { return .missing }
        // `claude auth status` prints JSON with `loggedIn`. Anything else (older CLI, failure) is not nagged about.
        if let out = run(claude, ["auth", "status"]), out.contains("\"loggedIn\": false") || out.contains("\"loggedIn\":false") {
            return .signedOut
        }
        return .ready
    }

    private static func run(_ path: String, _ args: [String]) -> String? {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: path)
        p.arguments = args
        let out = Pipe()
        p.standardOutput = out
        p.standardError = FileHandle.nullDevice
        do { try p.run() } catch { return nil }
        let data = out.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return p.terminationStatus == 0 ? String(data: data, encoding: .utf8) : nil
    }
}
