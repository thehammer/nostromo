// Nostromo iOS — MainThreadWatchdog.swift
//
// Every 100 ms a timer on a utility queue stamps the time and asks the main queue to run a block; the delay
// before it runs is how long the main thread was busy. At most one probe is outstanding, so a hang never
// builds a backlog. A delay of 100 ms or more emits the `main-probe` signpost event.

import Foundation
import os
import NostromoKit

/// Starts and stops one piece of measuring.
protocol DiagRunnable: AnyObject {
    func start()
    func stop()
}

/// A repeating timer: `every(interval, handler)` starts one and returns the closure that cancels it.
struct DiagTimers {
    var every: (_ interval: TimeInterval, _ handler: @escaping () -> Void) -> () -> Void

    static let system = DiagTimers { interval, handler in
        let timer = DispatchSource.makeTimerSource(queue: DispatchQueue.global(qos: .utility))
        timer.schedule(deadline: .now() + interval, repeating: interval, leeway: .milliseconds(10))
        timer.setEventHandler(handler: handler)
        timer.resume()
        return { timer.cancel() }
    }
}

final class MainThreadWatchdog: DiagRunnable, @unchecked Sendable {
    static let interval: TimeInterval = 0.1

    private let recorder: DiagRecorder
    private let clock: DiagClock
    private let timers: DiagTimers
    private let runOnMain: (@escaping () -> Void) -> Void
    private let signposter: OSSignposter
    private let lock = NSLock()
    private var cancelTimer: (() -> Void)?
    private var outstanding = false

    init(recorder: DiagRecorder, clock: DiagClock = SystemDiagClock(), timers: DiagTimers = .system,
         runOnMain: @escaping (@escaping () -> Void) -> Void = { DispatchQueue.main.async(execute: $0) },
         signposter: OSSignposter = DiagProbe.signposter) {
        self.recorder = recorder
        self.clock = clock
        self.timers = timers
        self.runOnMain = runOnMain
        self.signposter = signposter
    }

    func start() {
        lock.lock(); defer { lock.unlock() }
        guard cancelTimer == nil else { return }
        cancelTimer = timers.every(Self.interval) { [weak self] in self?.tick() }
    }

    func stop() {
        lock.lock(); defer { lock.unlock() }
        cancelTimer?()
        cancelTimer = nil
        outstanding = false
    }

    /// One timer tick: stamp and ask the main queue, unless the last stamp has not come back yet.
    func tick() {
        lock.lock()
        let skip = outstanding || cancelTimer == nil
        if !skip { outstanding = true }
        lock.unlock()
        guard !skip else { return }
        let stamped = clock.nowMs
        runOnMain { [weak self] in self?.arrived(stamped: stamped) }
    }

    private func arrived(stamped: UInt64) {
        let delay = Int(clock.nowMs &- stamped)
        lock.lock()
        let running = cancelTimer != nil
        outstanding = false
        lock.unlock()
        guard running else { return }
        recorder.recordMainProbe(delayMs: delay)
        if delay >= 100 { signposter.emitEvent("main-probe") }
    }
}
