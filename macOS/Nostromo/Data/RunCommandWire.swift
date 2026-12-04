import Foundation

/// The Run Command wire (`run_command_v1`, `docs/terminal.md` "Run Command (no terminal)"): the frames the
/// app sends (`run_command_start`, `_stop`, `_refusal_report`) and the frames the daemon answers with.
/// Pinned by the golden files in `tests/fixtures/run_command/`.
///
/// Nothing here is logged or written to disk: a script and its output are text the operator ran.
/// Output arrives already sanitised by the daemon (no escape sequences, plain text): it is shown as plain
/// text and nothing more is done to it.

/// Why a run was started (`run_command_start.gesture`). Slice 1 sends only `modal`.
enum RunGesture: String, Equatable {
    case modal
    case shiftReview = "shift_review"
    case cmdRun = "cmd_run"
}

/// What a refused attempt was trying to do (`run_command_refusal_report.op`).
enum RunRefusedOp: String, Equatable {
    case run, menu, stop
}

/// Who a run's command came from, for the card and the sheet. `focus` is empty where the place is obvious
/// (a result card under the command card that offered it); `agent` is empty when this app never saw the offer
/// (a run known only from a snapshot).
enum RunSource: Equatable {
    case you
    case offered(agent: String, focus: String)

    var label: String {
        switch self {
        case .you: return "You"
        case .offered(let agent, let focus):
            let by = agent.isEmpty ? "Offered by an agent" : "Offered by \(agent)"
            return focus.isEmpty ? by : "\(by) in \(focus)"
        }
    }
}

/// How a finished run ended.
enum RunOutcome: Equatable {
    case exit(code: Int)
    case stopped
    case timedOut
    case couldNotStart
    /// An outcome this app does not know: shown as ended, never as running.
    case unknown(String)

    init(wire: String, exitCode: Int?) {
        switch wire {
        case "exit": self = .exit(code: exitCode ?? -1)
        case "stopped": self = .stopped
        case "timed_out": self = .timedOut
        case "could_not_start": self = .couldNotStart
        default: self = .unknown(wire)
        }
    }

    /// `exit 0`, `exit 2`, `stopped`, `timed out`, `could not start`.
    var statusText: String {
        switch self {
        case .exit(let code): return "exit \(code)"
        case .stopped: return "stopped"
        case .timedOut: return "timed out"
        case .couldNotStart: return "could not start"
        case .unknown: return "ended"
        }
    }
}

/// The kept output of a finished run: the head, the tail and how many lines lie between them.
struct RunOutput: Equatable {
    var head: String
    var tail: String
    var omittedLines: Int

    static let empty = RunOutput(head: "", tail: "", omittedLines: 0)

    /// What Copy output copies and the card shows when nothing is omitted: head then tail, as the daemon kept them.
    var shownText: String { head + tail }
}

// MARK: - Client -> daemon

/// Every Run Command frame this app sends.
enum RunCommandClientMessage: Equatable {
    /// `script` goes out byte for byte; `cwd` is nil for the daemon's home directory.
    case start(clientRequestId: String, tag: String, script: String, cwd: String?, gesture: RunGesture)
    /// Run an agent's offered command: the daemon runs the text it stored for `offerId`, and only when it
    /// hashes to `sha256` (lowercase hex of the exact bytes the card showed). No `script` goes out, so there
    /// is no second text for a daemon to mistake for the command.
    case startOffer(clientRequestId: String, tag: String, offerId: String, sha256: String, gesture: RunGesture)
    /// The operator edited an offered command in the review sheet: an ordinary typed run that names the
    /// offer it began as (audited as `edited_from_offer`).
    case startEdited(clientRequestId: String, tag: String, script: String, cwd: String?, gesture: RunGesture,
                     editedFromOffer: String)
    case stop(runId: String)
    case refusalReport(op: RunRefusedOp, channel: String)

    var wireType: String {
        switch self {
        case .start, .startOffer, .startEdited: return "run_command_start"
        case .stop: return "run_command_stop"
        case .refusalReport: return "run_command_refusal_report"
        }
    }

    var jsonObject: [String: Any] {
        var o: [String: Any] = ["type": wireType]
        switch self {
        case .start(let requestId, let tag, let script, let cwd, let gesture):
            o["client_request_id"] = requestId
            o["tag"] = tag
            o["script"] = script
            if let cwd { o["cwd"] = cwd }
            o["gesture"] = gesture.rawValue
        case .startOffer(let requestId, let tag, let offerId, let sha256, let gesture):
            o["client_request_id"] = requestId
            o["tag"] = tag
            o["gesture"] = gesture.rawValue
            o["source"] = ["kind": "offer", "offer_id": offerId, "sha256": sha256]
        case .startEdited(let requestId, let tag, let script, let cwd, let gesture, let offerId):
            o["client_request_id"] = requestId
            o["tag"] = tag
            o["script"] = script
            if let cwd { o["cwd"] = cwd }
            o["gesture"] = gesture.rawValue
            o["source"] = ["kind": "typed", "edited_from_offer": offerId]
        case .stop(let runId):
            o["run_id"] = runId
        case .refusalReport(let op, let channel):
            o["op"] = op.rawValue
            o["channel"] = channel
        }
        return o
    }

    func encoded() -> Data? {
        try? JSONSerialization.data(withJSONObject: jsonObject, options: [.sortedKeys])
    }
}

// MARK: - Daemon -> client

/// One run as the daemon describes it (`run_command_started`, and a snapshot's `run`).
struct RunCommandRunWire: Equatable {
    let runId: String
    let clientRequestId: String?
    let tag: String
    let script: String
    let cwd: String
    let startedAt: Date
    let source: String
    let gesture: String
    /// Nil while the run is still going.
    let outcome: RunOutcome?
    let durationMs: Int?
    let output: RunOutput
}

struct RunCommandOutputWire: Equatable {
    let runId: String
    let text: String
    let omittedLines: Int
}

struct RunCommandFinishedWire: Equatable {
    let runId: String
    let outcome: RunOutcome
    let durationMs: Int
    let output: RunOutput
}

struct RunCommandRefusedWire: Equatable {
    let clientRequestId: String
    let code: String
    let detail: String
}

/// A Run Command frame from the daemon. Decoded leniently: an unknown field is ignored, a missing optional
/// one takes its default, and a frame that cannot be read at all is `nil` (the caller logs the type only).
enum RunCommandFrame: Equatable {
    case started(RunCommandRunWire)
    case output(RunCommandOutputWire)
    case finished(RunCommandFinishedWire)
    case refused(RunCommandRefusedWire)
    case snapshotBegin(runs: Int)
    case snapshotRun(RunCommandRunWire)
    case snapshotEnd(delivered: Int, failed: Int)
    /// A run the daemon could not send whole (`frame_too_large`), in a snapshot or in place of a live frame.
    case runError(runId: String, code: String)

    static func isRunCommandType(_ type: String) -> Bool { type.hasPrefix("run_command_") }

    static func decode(type: String, raw: Data) -> RunCommandFrame? {
        guard let json = try? JSONSerialization.jsonObject(with: raw) as? [String: Any] else { return nil }
        switch type {
        case "run_command_started":
            return run(json).map(RunCommandFrame.started)
        case "run_command_snapshot_run":
            guard let inner = json["run"] as? [String: Any] else { return nil }
            return run(inner).map(RunCommandFrame.snapshotRun)
        case "run_command_output":
            guard let id = json["run_id"] as? String else { return nil }
            return .output(RunCommandOutputWire(runId: id, text: json["text"] as? String ?? "",
                                                omittedLines: int(json["omitted_lines"]) ?? 0))
        case "run_command_finished":
            guard let id = json["run_id"] as? String, let outcome = json["outcome"] as? String else { return nil }
            return .finished(RunCommandFinishedWire(runId: id,
                                                    outcome: RunOutcome(wire: outcome, exitCode: int(json["exit_code"])),
                                                    durationMs: int(json["duration_ms"]) ?? 0,
                                                    output: output(json["output"])))
        case "run_command_refused":
            guard let code = json["code"] as? String else { return nil }
            return .refused(RunCommandRefusedWire(clientRequestId: json["client_request_id"] as? String ?? "",
                                                  code: code, detail: json["detail"] as? String ?? ""))
        case "run_command_snapshot_begin":
            guard let runs = int(json["runs"]) else { return nil }
            return .snapshotBegin(runs: runs)
        case "run_command_snapshot_end":
            return .snapshotEnd(delivered: int(json["delivered"]) ?? 0, failed: int(json["failed"]) ?? 0)
        case "run_command_run_error":
            guard let id = json["run_id"] as? String else { return nil }
            return .runError(runId: id, code: json["code"] as? String ?? "")
        default:
            return nil
        }
    }

    private static func run(_ json: [String: Any]) -> RunCommandRunWire? {
        guard let id = json["run_id"] as? String, let tag = json["tag"] as? String,
              let script = json["script"] as? String else { return nil }
        let outcome = (json["outcome"] as? String).map { RunOutcome(wire: $0, exitCode: int(json["exit_code"])) }
        return RunCommandRunWire(runId: id,
                                 clientRequestId: json["client_request_id"] as? String,
                                 tag: tag, script: script,
                                 cwd: json["cwd"] as? String ?? "",
                                 startedAt: (json["started_at"] as? String).flatMap(StagingTimestamp.parse) ?? Date(),
                                 source: json["source"] as? String ?? "typed",
                                 gesture: json["gesture"] as? String ?? "modal",
                                 outcome: outcome,
                                 durationMs: int(json["duration_ms"]),
                                 output: output(json["output"]))
    }

    private static func output(_ value: Any?) -> RunOutput {
        guard let o = value as? [String: Any] else { return .empty }
        return RunOutput(head: o["head"] as? String ?? "", tail: o["tail"] as? String ?? "",
                         omittedLines: int(o["omitted_lines"]) ?? 0)
    }

    private static func int(_ value: Any?) -> Int? {
        (value as? NSNumber)?.intValue
    }
}
