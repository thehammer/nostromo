import Foundation

/// Deadlock-safe `Process` + stdout capture.
///
/// `Pipe` has a fixed ~64KB OS buffer. If a child process writes more than
/// that before its parent reads any of it, the child blocks in `write()`
/// waiting for the buffer to drain — and if the parent is meanwhile blocked
/// in `waitUntilExit()` (which only returns once the child has exited), the
/// two processes deadlock forever. This is exactly what happened with
/// `mother list --format json`: an unfiltered job list eventually exceeded
/// 64KB and wedged the Nostromo GUI at ~98% CPU with dozens of zombie
/// children.
///
/// `runCapturingStdout` avoids this by draining the pipe *before* waiting for
/// exit: `readDataToEndOfFile()` blocks until the child closes its write end
/// (which happens at exit), so it both collects the full output and acts as
/// the wait — a child that outproduces the pipe buffer simply blocks on
/// `write()` until this read drains it, rather than deadlocking against a
/// parent that hasn't read anything yet.
///
/// Foundation-only (no Combine/SwiftUI) so this file can compile directly
/// into both the app target and the `NostromoTests` logic-test target.
enum ProcessRunner {

    /// Runs `url` with `arguments`, capturing stdout fully.
    ///
    /// - Returns: `nil` if the process fails to launch. Otherwise the full
    ///   captured stdout `data` and the child's `status` (exit code).
    static func runCapturingStdout(
        _ url: URL,
        arguments: [String],
        environment: [String: String]? = nil
    ) -> (data: Data, status: Int32)? {
        let proc = Process()
        proc.executableURL = url
        proc.arguments = arguments
        if let environment {
            proc.environment = environment
        }

        let pipe = Pipe()
        proc.standardOutput = pipe

        do {
            try proc.run()
        } catch {
            return nil
        }

        // Drain FIRST. readDataToEndOfFile() blocks until the child closes
        // its write end (i.e. at exit), so this both collects all output and
        // waits for the child — without ever risking a full-buffer deadlock.
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        proc.waitUntilExit()

        return (data, proc.terminationStatus)
    }

    /// As `runCapturingStdout`, but a child still running after `timeout` seconds is terminated.
    /// `timedOut` says whether that happened; `data` is whatever it had written by then.
    static func runCapturingStdout(
        _ url: URL,
        arguments: [String],
        environment: [String: String]? = nil,
        timeout: TimeInterval
    ) -> (data: Data, status: Int32, timedOut: Bool)? {
        let proc = Process()
        proc.executableURL = url
        proc.arguments = arguments
        if let environment {
            proc.environment = environment
        }

        let pipe = Pipe()
        proc.standardOutput = pipe

        do {
            try proc.run()
        } catch {
            return nil
        }

        // The drain below blocks until the child closes its end; terminating it is what unblocks it.
        let lock = NSLock()
        var timedOut = false
        let watchdog = DispatchWorkItem {
            lock.lock(); defer { lock.unlock() }
            if proc.isRunning {
                timedOut = true
                proc.terminate()
            }
        }
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + timeout, execute: watchdog)

        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        proc.waitUntilExit()
        watchdog.cancel()

        lock.lock(); defer { lock.unlock() }
        return (data, proc.terminationStatus, timedOut)
    }

    /// Runs `url` with SIGPIPE back at its default action in the child, capturing stdout fully.
    ///
    /// The app ignores SIGPIPE process-wide (`main.swift`) and an ignored disposition survives `exec`,
    /// so a plain `Process` child, and everything it spawns, inherits it. Use this for a child that
    /// starts a long-lived process tree (`mother daemon start`), whose shell pipelines expect the default.
    static func runCapturingStdoutRestoringSIGPIPE(
        _ url: URL,
        arguments: [String],
        environment: [String: String] = ProcessInfo.processInfo.environment
    ) -> (data: Data, status: Int32)? {
        var fds: [Int32] = [-1, -1]
        guard pipe(&fds) == 0 else { return nil }
        let (readEnd, writeEnd) = (fds[0], fds[1])

        var attr: posix_spawnattr_t?
        var actions: posix_spawn_file_actions_t?
        posix_spawnattr_init(&attr)
        posix_spawn_file_actions_init(&actions)
        defer {
            posix_spawnattr_destroy(&attr)
            posix_spawn_file_actions_destroy(&actions)
        }
        var defaults = sigset_t()
        sigemptyset(&defaults)
        sigaddset(&defaults, SIGPIPE)
        posix_spawnattr_setsigdefault(&attr, &defaults)
        posix_spawnattr_setflags(&attr, Int16(POSIX_SPAWN_SETSIGDEF))
        posix_spawn_file_actions_adddup2(&actions, writeEnd, STDOUT_FILENO)
        posix_spawn_file_actions_addopen(&actions, STDIN_FILENO, "/dev/null", O_RDONLY, 0)
        posix_spawn_file_actions_addclose(&actions, readEnd)
        posix_spawn_file_actions_addclose(&actions, writeEnd)

        let argv = ([url.path] + arguments).map { strdup($0) } + [nil]
        let envp = environment.map { strdup("\($0.key)=\($0.value)") } + [nil]
        defer { (argv + envp).forEach { free($0) } }

        var pid: pid_t = 0
        let rc = posix_spawn(&pid, url.path, &actions, &attr, argv, envp)
        Darwin.close(writeEnd)
        guard rc == 0 else { Darwin.close(readEnd); return nil }

        var data = Data()
        var chunk = [UInt8](repeating: 0, count: 4096)
        while true {
            let n = read(readEnd, &chunk, chunk.count)
            if n > 0 { data.append(chunk, count: n) } else if n < 0 && errno == EINTR { continue } else { break }
        }
        Darwin.close(readEnd)
        var raw: Int32 = 0
        while waitpid(pid, &raw, 0) < 0 && errno == EINTR {}
        let status: Int32 = (raw & 0x7f) == 0 ? (raw >> 8) & 0xff : 128 + (raw & 0x7f)
        return (data, status)
    }
}
