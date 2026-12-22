// L5: the app target's own diagnostics types (UIKit pasteboard, display-link and scene-phase wiring).
// The "Measure performance" switch and what runs because of it, driven through injected fakes: nothing
// exists while it is off; the watchdog, sampler and MetricKit run when it is on; backgrounding stops the
// foreground work; the watchdog never builds a backlog; the keystroke probe leaves the text alone; the
// copied snapshot is exactly what "Show what is copied" shows and holds no text from the app.

import XCTest
import SwiftUI
import NostromoKit
@testable import Nostromo

private final class ManualDiagClock: DiagClock, @unchecked Sendable {
    private let lock = NSLock()
    private var ms: UInt64
    init(startMs: UInt64 = 1_000_000) { ms = startMs }
    var nowMs: UInt64 { lock.lock(); defer { lock.unlock() }; return ms }
    func advance(ms delta: UInt64) { lock.lock(); ms += delta; lock.unlock() }
}

private final class FakeRunnable: DiagRunnable {
    private(set) var starts = 0
    private(set) var stops = 0
    func start() { starts += 1 }
    func stop() { stops += 1 }
}

@MainActor
private final class FakeFrames: FrameSource {
    private(set) var requests = 0
    private(set) var cancels = 0
    private var waiting: [() -> Void] = []
    func onNextFrame(_ callback: @escaping () -> Void) { requests += 1; waiting.append(callback) }
    func cancel() { cancels += 1; waiting = [] }
    func fireFrame() { let w = waiting; waiting = []; w.forEach { $0() } }
}

private final class FakePasteboard: DiagPasteboard {
    private(set) var copies: [(text: String, expiresAfter: TimeInterval)] = []
    func copy(_ text: String, expiresAfter: TimeInterval) { copies.append((text, expiresAfter)) }
}

private final class Queue {
    var blocks: [() -> Void] = []
    func run() { let b = blocks; blocks = []; b.forEach { $0() } }
}

private final class HandlerBox {
    var handler: (() -> Void)?
    var cancelled = false
}

@MainActor
private final class Rig {
    let clock = ManualDiagClock()
    let recorder: DiagRecorder
    let frames = FakeFrames()
    let pasteboard = FakePasteboard()
    let suite = "diag-controller-tests-\(UUID().uuidString)"
    let defaults: UserDefaults
    var watchdogs: [FakeRunnable] = []
    var samplers: [FakeRunnable] = []
    var metricKits: [FakeRunnable] = []
    var identity = DiagIdentity.unknown

    init() {
        recorder = DiagRecorder(clock: clock)
        defaults = UserDefaults(suiteName: suite)!
    }

    func cleanUp() { defaults.removePersistentDomain(forName: suite) }

    func makeController() -> DiagController {
        DiagController(
            recorder: recorder, defaults: defaults, identity: { [unowned self] in self.identity },
            makeWatchdog: { [unowned self] in let r = FakeRunnable(); self.watchdogs.append(r); return r },
            makeSampler: { [unowned self] in let r = FakeRunnable(); self.samplers.append(r); return r },
            makeMetricKit: { [unowned self] in let r = FakeRunnable(); self.metricKits.append(r); return r },
            frames: frames, pasteboard: pasteboard)
    }
}

@MainActor
final class DiagControllerTests: XCTestCase {

    // 1
    func testSwitchOffCreatesNothingAndProbesAreNoOps() {
        let rig = Rig(); defer { rig.cleanUp() }
        let c = rig.makeController()
        c.scenePhaseChanged(.active)
        XCTAssertEqual(rig.watchdogs.count + rig.samplers.count + rig.metricKits.count, 0)
        XCTAssertFalse(rig.recorder.isEnabled)
        rig.recorder.recordRender(.composer)
        rig.recorder.recordMainProbe(delayMs: 500)
        let s = c.snapshot()
        XCTAssertTrue(s.renders.isEmpty)
        XCTAssertEqual(s.mainThread.probes, 0)
    }

    // 2
    func testSwitchingOnStartsEverythingAndRemembersTheChoice() {
        let rig = Rig(); defer { rig.cleanUp() }
        let c = rig.makeController()
        c.setOn(true)
        c.scenePhaseChanged(.active)
        XCTAssertEqual(rig.watchdogs.map(\.starts), [1])
        XCTAssertEqual(rig.samplers.map(\.starts), [1])
        XCTAssertEqual(rig.metricKits.map(\.starts), [1])
        XCTAssertTrue(rig.recorder.isEnabled)
        XCTAssertTrue(rig.defaults.bool(forKey: DiagController.defaultsKey))
        XCTAssertTrue(rig.makeController().isOn, "a new controller on the same defaults reads the choice")
    }

    // 3
    func testBackgroundStopsForegroundWorkButKeepsMetricKitAndSwitchOffStopsMetricKit() {
        let rig = Rig(); defer { rig.cleanUp() }
        let c = rig.makeController()
        c.setOn(true)
        c.scenePhaseChanged(.active)
        rig.clock.advance(ms: 10_000)
        XCTAssertEqual(c.snapshot().state.foregroundS, 10, "foreground time grows while active")

        let cancelsBefore = rig.frames.cancels
        c.scenePhaseChanged(.background)
        XCTAssertEqual(rig.watchdogs.map(\.stops), [1])
        XCTAssertEqual(rig.samplers.map(\.stops), [1])
        XCTAssertGreaterThan(rig.frames.cancels, cancelsBefore)
        XCTAssertEqual(rig.metricKits.map(\.stops), [0], "MetricKit stays subscribed in the background")
        rig.clock.advance(ms: 10_000)
        XCTAssertEqual(c.snapshot().state.foregroundS, 10, "foreground time stops while backgrounded")

        c.scenePhaseChanged(.active)
        XCTAssertEqual(rig.watchdogs.map(\.starts).reduce(0, +), 2, "returning starts measuring again")
        XCTAssertEqual(rig.samplers.map(\.starts).reduce(0, +), 2)
        rig.clock.advance(ms: 5_000)
        XCTAssertEqual(c.snapshot().state.foregroundS, 15)

        c.setOn(false)
        XCTAssertEqual(rig.metricKits.map(\.stops), [1])
        XCTAssertFalse(rig.recorder.isEnabled)
        XCTAssertEqual(rig.watchdogs.map(\.stops).reduce(0, +), 2)
    }

    // 4
    func testWatchdogRecordsAHangAndNeverBuildsABacklog() {
        let clock = ManualDiagClock()
        let recorder = DiagRecorder(clock: clock, isEnabled: true)
        let queue = Queue()
        let box = HandlerBox()
        let timers = DiagTimers { _, handler in
            box.handler = handler
            return { box.cancelled = true }
        }
        let dog = MainThreadWatchdog(recorder: recorder, clock: clock, timers: timers,
                                     runOnMain: { queue.blocks.append($0) })
        dog.start()
        XCTAssertNotNil(box.handler, "start installs the repeating timer")

        dog.tick()
        clock.advance(ms: 300)
        queue.run()
        let s = recorder.snapshot(reason: .manual, identity: .unknown)
        XCTAssertEqual(s.mainThread.probes, 1)
        XCTAssertEqual(s.mainThread.hangs100ms, 1)
        XCTAssertEqual(s.mainThread.hangs250ms, 1)

        dog.tick(); dog.tick()
        XCTAssertEqual(queue.blocks.count, 1, "a second tick before the first probe returns schedules nothing")
        queue.run()
        dog.tick()
        XCTAssertEqual(queue.blocks.count, 1, "after the probe returns, the next tick schedules again")
        queue.run()

        dog.stop()
        dog.tick()
        XCTAssertTrue(queue.blocks.isEmpty, "a stopped watchdog schedules nothing")
        XCTAssertTrue(box.cancelled)
    }

    // 5
    func testKeystrokeProbeLeavesTextAloneAndRecordsAfterTheFrame() {
        let clock = ManualDiagClock()
        let recorder = DiagRecorder(clock: clock, isEnabled: true)
        let frames = FakeFrames()
        let probe = KeystrokeProbe(recorder: recorder, clock: clock, frames: frames)
        var text = ""
        let base = Binding(get: { text }, set: { clock.advance(ms: 3); text = $0 })
        let wrapped = probe.wrapping(base)

        wrapped.wrappedValue = "h"
        XCTAssertEqual(text, "h")
        XCTAssertEqual(wrapped.wrappedValue, "h")
        XCTAssertEqual(recorder.snapshot(reason: .manual, identity: .unknown).composer.keystrokes, 0,
                       "nothing is recorded until the frame")
        clock.advance(ms: 13)
        frames.fireFrame()
        let one = recorder.snapshot(reason: .manual, identity: .unknown).composer
        XCTAssertEqual(one.keystrokes, 1)
        XCTAssertEqual(one.updateMaxMs, 3)
        XCTAssertEqual(one.frameMaxMs, 16)

        wrapped.wrappedValue = "hi"
        wrapped.wrappedValue = "hi!"
        XCTAssertEqual(text, "hi!")
        frames.fireFrame()
        XCTAssertEqual(recorder.snapshot(reason: .manual, identity: .unknown).composer.keystrokes, 3,
                       "two changes before one frame are both recorded")
    }

    func testKeystrokeProbeDisabledStillUpdatesTextAndNeverAsksForAFrame() {
        let clock = ManualDiagClock()
        let recorder = DiagRecorder(clock: clock, isEnabled: false)
        let frames = FakeFrames()
        let probe = KeystrokeProbe(recorder: recorder, clock: clock, frames: frames)
        var text = ""
        let wrapped = probe.wrapping(Binding(get: { text }, set: { text = $0 }))
        wrapped.wrappedValue = "abc"
        XCTAssertEqual(text, "abc")
        XCTAssertEqual(frames.requests, 0)
    }

    // 6
    func testCopySnapshotPutsTheShownBytesOnThePasteboardForTenMinutes() throws {
        let rig = Rig(); defer { rig.cleanUp() }
        let c = rig.makeController()
        c.setOn(true)
        rig.recorder.recordRender(.composer)
        rig.clock.advance(ms: 30_000)

        let text = c.copySnapshot()
        let copy = try XCTUnwrap(rig.pasteboard.copies.last)
        XCTAssertEqual(copy.text, text)
        XCTAssertEqual(c.lastCopied, text)
        XCTAssertEqual(copy.expiresAfter, 600)
        XCTAssertTrue(text.contains("\n"), "pretty printed")
        let decoded = try JSONDecoder().decode(ClientDiagSnapshot.self, from: Data(text.utf8))
        XCTAssertEqual(decoded.reason, .manual)
        XCTAssertEqual(decoded.windowS, 30)

        c.reset()
        XCTAssertNil(c.lastCopied)
        XCTAssertEqual(c.snapshot().windowS, 0)
        XCTAssertTrue(c.snapshot().renders.isEmpty)
    }

    // 7
    func testCopiedSnapshotContainsNoTextFromTheApp() throws {
        let rig = Rig(); defer { rig.cleanUp() }
        rig.identity = DiagIdentity(
            appVersion: "CLIENTDIAG-MARKER", build: "CLIENTDIAG-MARKER", buildIdentity: .unknown,
            osFamily: "CLIENTDIAG-MARKER", osVersion: "CLIENTDIAG-MARKER", deviceModel: "CLIENTDIAG-MARKER")
        let c = rig.makeController()
        c.setOn(true)
        c.scenePhaseChanged(.active)

        let probe = KeystrokeProbe(recorder: rig.recorder, clock: rig.clock, frames: rig.frames)
        var text = ""
        probe.wrapping(Binding(get: { text }, set: { text = $0 })).wrappedValue = "CLIENTDIAG-MARKER secret text"
        rig.frames.fireFrame()
        XCTAssertEqual(text, "CLIENTDIAG-MARKER secret text")
        for view in DiagView.allCases { rig.recorder.recordRender(view) }
        rig.recorder.recordMainProbe(delayMs: 120)
        rig.recorder.recordMainProbe(delayMs: 5)

        let copied = c.copySnapshot()
        XCTAssertFalse(copied.contains("CLIENTDIAG-MARKER"))
        let s = try JSONDecoder().decode(ClientDiagSnapshot.self, from: Data(copied.utf8))
        XCTAssertEqual(s.app.version, "unknown")
        XCTAssertEqual(s.os.family, .unknown)
        XCTAssertEqual(s.device.model, "unknown")
    }

    // 8
    func testSettingsSummaryPicksTheTwoBusiestViewsBusiestFirst() {
        let clock = ManualDiagClock()
        let recorder = DiagRecorder(clock: clock, isEnabled: true)
        for _ in 0..<5 { recorder.recordRender(.composer) }
        for _ in 0..<2 { recorder.recordRender(.chatContent) }
        for _ in 0..<9 { recorder.recordRender(.queueList) }
        recorder.recordRender(.focusList)
        let summary = PerformanceSummary(recorder.snapshot(reason: .manual, identity: .unknown))
        XCTAssertEqual(summary.busiest.map(\.view), [.queueList, .composer])
        XCTAssertEqual(summary.busiest.map(\.peakPerS), [9, 5])
    }
}
