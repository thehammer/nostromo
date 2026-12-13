import Foundation
import NostromoKit

/// Every word the app says about the daemon keeping focus sessions running: the sidebar footer, a
/// focus's quiet status line, and the trigger of the last attempt. Pure, so one test pins every
/// string. Nothing here reads the clock or the time zone: callers pass them.
enum SessionAutostartCopy {

    static let keepRunningTitle = "Keep Session Running"
    static let needsNewerDaemon = "Needs a newer Nostromo daemon"

    // MARK: - Sidebar footer

    /// The footer line while starts wait: how many, and why.
    static func footer(_ waiting: AutostartWaiting, max: Int, staggerSecs: Int) -> String {
        let n = waiting.count
        let noun = n == 1 ? "focus" : "focuses"
        switch waiting.reason {
        case .lowMemory:  return "\(n) \(noun) waiting to start: low memory"
        case .limit:      return "\(n) \(noun) waiting to start: limit of \(max) reached"
        case .staggering: return "Starting \(n) \(noun) (one every \(staggerSecs) s)"
        case .notReady:   return "\(n) \(noun) waiting for the daemon to finish starting"
        case .unknown:    return "\(n) \(noun) waiting to start"
        }
    }

    // MARK: - A focus's status line

    /// The quiet line under a focus: only when it is opted out, waiting to start, failing or held. Nil in the normal case.
    static func line(keepRunning: Bool, entry: AutostartEntry?, max: Int, now: Date,
                     calendar: Calendar = .current) -> String? {
        if !keepRunning { return "Not kept running" }
        guard let entry else { return nil }
        if entry.held == .crashLoop { return crashLoop }
        if let waiting = entry.waiting { return waiting(waiting, max: max) }
        return line(outcome: entry.lastOutcome, failures: entry.failures, attemptedAt: entry.lastAttemptAt,
                    nextAttemptAfter: entry.nextAttemptAfter, max: max, now: now, calendar: calendar)
    }

    /// Why one queued focus has not started yet. Whatever its last attempt came to, it is waiting now.
    static func waiting(_ reason: AutostartWaitingReason, max: Int) -> String {
        switch reason {
        case .lowMemory:  return "Waiting for memory"
        case .limit:      return "Waiting to start: limit of \(max) reached"
        case .staggering: return "Waiting to start: next in line"
        case .notReady:   return "Waiting for the daemon to finish starting"
        case .unknown:    return "Waiting to start"
        }
    }

    /// The line for one outcome. Nil for `started`, `already_running`, `not_eligible`, `deferred_not_ready`,
    /// `opted_out` (the focus's own flag says that), unknown, and `floor` with no failure behind it.
    static func line(outcome: AutostartOutcome?, failures: Int, attemptedAt: Date?, nextAttemptAfter: Date?,
                     max: Int, now: Date, calendar: Calendar = .current) -> String? {
        switch outcome {
        case .deferredLowMemory:
            return "Waiting to start: low memory"
        case .limit:
            return "Not started: limit of \(max) reached"
        case .floor:
            guard failures > 0 else { return nil }
            guard let next = nextAttemptAfter else { return "Start failed" }
            return "Start failed \u{00B7} next try \(time(next, now: now, calendar: calendar))"
        case .failed:
            guard let at = attemptedAt else { return "Last start failed" }
            return "Last start failed \(time(at, now: now, calendar: calendar))"
        case .crashLoop:
            return crashLoop
        case .stoppedByUser:
            return "Stopped \u{00B7} starts again when the daemon restarts"
        case .started, .alreadyRunning, .notEligible, .deferredNotReady, .optedOut, .unknown, nil:
            return nil
        }
    }

    static let crashLoop = "Not restarted: keeps crashing \u{00B7} open the focus to try again"

    /// What caused the last attempt, for the row's tooltip.
    static func trigger(_ trigger: AutostartTrigger) -> String {
        switch trigger {
        case .boot:    return "when the daemon started"
        case .notice:  return "for a waiting notice"
        case .sweep:   return "by the daemon's periodic check"
        case .unknown: return "for a reason this app does not know"
        }
    }

    /// The tooltip detail: when the last attempt was and what caused it. Nil with no attempt.
    static func detail(_ entry: AutostartEntry, now: Date, calendar: Calendar = .current) -> String? {
        guard let at = entry.lastAttemptAt else { return nil }
        let when = "Last start attempt \(time(at, now: now, calendar: calendar))"
        guard let trigger = entry.lastTrigger else { return when }
        return "\(when) \(Self.trigger(trigger))"
    }

    // MARK: - Time

    /// "3:54 am" for today, else "Dec 10, 2:07 pm", in `calendar`'s time zone.
    static func time(_ date: Date, now: Date, calendar: Calendar) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.calendar = calendar
        f.timeZone = calendar.timeZone
        f.dateFormat = calendar.isDate(date, inSameDayAs: now) ? "h:mm a" : "MMM d, h:mm a"
        return f.string(from: date).replacingOccurrences(of: "AM", with: "am").replacingOccurrences(of: "PM", with: "pm")
    }
}
