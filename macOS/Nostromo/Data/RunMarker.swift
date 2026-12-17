import Foundation

/// What `RunMarker.begin` found left over from the previous launch, which therefore did not exit cleanly.
/// Every field is nil when the marker was corrupt or unreadable ("did not exit cleanly, details unknown").
struct PreviousRun: Equatable {
    var startedAt: Date?
    var pid: Int32?
    var version: String?
    /// The last SIGTERM, SIGHUP, SIGINT or SIGQUIT the previous run received; nil when none was recorded
    /// (SIGKILL, a crash, a power loss and a corrupt marker all look like this).
    var signal: Int32?
}

/// Records whether the previous run of the app ended cleanly.
///
/// `begin` writes a marker file at launch; `end` removes it on every clean, intended exit. A marker still there at
/// the next launch means the previous run died without reaching `applicationWillTerminate`: a signal, a crash, a
/// kill. A second file, the "signal slot", holds the number of the last catchable termination signal the previous
/// run received, so the log line can say which one.
///
/// Both files live in `<Application Support>/Nostromo/` and carry the bundle id in their name, so the QA clone and
/// the real app never read each other's. Nothing here is shown to the user; `logLine(for:)` is the one line that
/// goes to the unified log, and it carries only closed values (no path, no user name).
///
/// ## The signal handler
///
/// `installSignalHandlers()` installs one handler for SIGTERM, SIGHUP, SIGINT and SIGQUIT, and nothing else:
/// crash signals (SEGV, BUS, ILL, TRAP, ABRT) belong to Crash Reporter, and SIGPIPE is not touched. A signal that
/// is already ignored or already has a handler is left alone, so the process dies, or survives, exactly as before.
/// The handler runs in signal context, so it follows the async-signal-safe rules:
///
/// - It does exactly three things: `pwrite` of the signal number (one `Int32` at offset 0 of the slot), then
///   `signal(sig, SIG_DFL)`, then `raise(sig)`. The process dies of the same signal it would have anyway.
/// - It allocates nothing and calls no Swift runtime, Foundation, logging or locking code.
/// - It reads one global, `runMarkerSlotFD`, which is a plain `Int32` set by `begin` before any handler is
///   installed (touching it first makes Swift's lazy global initialisation run on the main thread, not in a
///   handler), and which is `-1` when there is no slot.
final class RunMarker {
    /// The signals the handler records, and their names in the log line.
    static let recordedSignals: [(number: Int32, name: String)] = [
        (SIGTERM, "SIGTERM"), (SIGHUP, "SIGHUP"), (SIGINT, "SIGINT"), (SIGQUIT, "SIGQUIT"),
    ]

    static let noSignalText = "none recorded"

    /// The marker for this process: the app's own support directory, keyed by the running bundle id.
    static func live() -> RunMarker {
        RunMarker(directory: NostromoHome.applicationSupportDirectory.appendingPathComponent("Nostromo", isDirectory: true),
                  bundleID: Bundle.main.bundleIdentifier ?? "unknown")
    }

    /// `CFBundleShortVersionString` + `CFBundleVersion`, as `PaneRenderWatch` reports them.
    static func currentVersion() -> String {
        let info = Bundle.main.infoDictionary
        let version = info?["CFBundleShortVersionString"] as? String ?? "unknown"
        let build = info?["CFBundleVersion"] as? String ?? "unknown"
        return "\(version) (\(build))"
    }

    private let markerURL: URL
    private let slotURL: URL

    init(directory: URL, bundleID: String) {
        let safeID = String(bundleID.map { $0.isLetter || $0.isNumber || $0 == "." || $0 == "-" ? $0 : "_" })
        markerURL = directory.appendingPathComponent("run-marker.\(safeID).json")
        slotURL = directory.appendingPathComponent("run-marker.\(safeID).signal")
    }

    /// Report the previous run if it left a marker, then write this run's marker and open its empty signal slot.
    func begin(now: Date, pid: Int32, version: String) -> PreviousRun? {
        let previous = readPrevious()
        try? FileManager.default.createDirectory(at: markerURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        let record = Marker(pid: pid, startedAt: Self.isoFormatter.string(from: now), version: version)
        if let data = try? JSONEncoder().encode(record) {
            try? data.write(to: markerURL, options: .atomic)
        }
        openSlot()
        return previous
    }

    /// Remove the marker and the signal slot. Safe to call more than once.
    func end() {
        closeSlot()
        try? FileManager.default.removeItem(at: markerURL)
        try? FileManager.default.removeItem(at: slotURL)
    }

    /// Record `signal` in the open slot. This is the code the signal handler runs (see the type comment):
    /// no allocation, no Foundation. A no-op when no slot is open.
    static func record(signal sig: Int32) {
        var value = sig
        _ = pwrite(runMarkerSlotFD, &value, MemoryLayout<Int32>.size, 0)
    }

    /// Install the handler for SIGTERM, SIGHUP, SIGINT and SIGQUIT. Call after `begin`. A signal that is ignored
    /// or already handled is left as it is.
    static func installSignalHandlers() {
        for (number, _) in recordedSignals {
            var existing = sigaction()
            guard sigaction(number, nil, &existing) == 0,
                  unsafeBitCast(existing.__sigaction_u.__sa_handler, to: Int.self) == 0,   // SIG_DFL
                  existing.sa_flags & SA_SIGINFO == 0
            else { continue }
            var action = sigaction()
            action.__sigaction_u.__sa_handler = runMarkerSignalHandler
            sigemptyset(&action.sa_mask)
            action.sa_flags = 0
            sigaction(number, &action, nil)
        }
    }

    /// The one unified-log line for a previous run that did not exit cleanly. Built only from closed values: an
    /// ISO time, a sanitised version, a pid and a signal name.
    static func logLine(for previous: PreviousRun) -> String {
        let started = previous.startedAt.map { isoFormatter.string(from: $0) } ?? "unknown"
        let version = previous.version.flatMap(sanitisedVersion) ?? "unknown"
        let pid = previous.pid.map { String($0) } ?? "unknown"
        let signal = previous.signal.flatMap { number in recordedSignals.first { $0.number == number }?.name } ?? noSignalText
        return "previous run did not exit cleanly (started \(started), version \(version), pid \(pid), signal \(signal))"
    }

    // MARK: - Private

    private struct Marker: Codable {
        var pid: Int32
        var startedAt: String
        var version: String
    }

    private static let isoFormatter: ISO8601DateFormatter = {
        let formatter = ISO8601DateFormatter()
        formatter.formatOptions = [.withInternetDateTime]
        formatter.timeZone = TimeZone(identifier: "UTC")
        return formatter
    }()

    /// A version from disk may be anything; keep it only if it is a short run of version-like characters.
    private static func sanitisedVersion(_ raw: String) -> String? {
        let allowed = CharacterSet(charactersIn: "0123456789.()-+ abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ")
        guard !raw.isEmpty, raw.count <= 40, raw.unicodeScalars.allSatisfy(allowed.contains) else { return nil }
        return raw
    }

    private func readPrevious() -> PreviousRun? {
        guard FileManager.default.fileExists(atPath: markerURL.path) else { return nil }
        guard let data = try? Data(contentsOf: markerURL),
              let marker = try? JSONDecoder().decode(Marker.self, from: data)
        else { return PreviousRun(startedAt: nil, pid: nil, version: nil, signal: readSignal()) }
        return PreviousRun(startedAt: Self.isoFormatter.date(from: marker.startedAt), pid: marker.pid,
                           version: marker.version, signal: readSignal())
    }

    private func readSignal() -> Int32? {
        guard let data = try? Data(contentsOf: slotURL), data.count == MemoryLayout<Int32>.size else { return nil }
        let value = data.withUnsafeBytes { $0.loadUnaligned(as: Int32.self) }
        return Self.recordedSignals.contains { $0.number == value } ? value : nil
    }

    /// Create the slot empty (truncating the previous run's) and keep its descriptor in the global the handler reads.
    private func openSlot() {
        closeSlot()
        let fd = open(slotURL.path, O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC, 0o600)
        runMarkerSlotFD = fd
    }

    private func closeSlot() {
        let fd = runMarkerSlotFD
        runMarkerSlotFD = -1
        if fd >= 0 { close(fd) }
    }
}

/// The descriptor of the open signal slot, `-1` when there is none. Read from the signal handler, so it is a plain
/// global `Int32` and nothing more. `RunMarker.begin` assigns it before any handler is installed.
private var runMarkerSlotFD: Int32 = -1

/// The handler `RunMarker.installSignalHandlers` installs. Async-signal-safe: see the rules on `RunMarker`.
private func runMarkerSignalHandler(_ sig: Int32) {
    RunMarker.record(signal: sig)
    signal(sig, SIG_DFL)
    raise(sig)
}
