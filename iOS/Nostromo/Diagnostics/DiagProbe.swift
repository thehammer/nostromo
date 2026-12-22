// Nostromo iOS — DiagProbe.swift
//
// The app's one door to the performance recorder (see docs/client-diagnostics.md, "On the iPhone").
// `DiagProbe.render(_:)` is the one-line probe at the top of a view body; `keystrokeBinding(_:)` wraps the
// composer's text binding. Every probe passes numbers and `DiagView` cases only, never text. Turned off,
// a probe costs one locked boolean read.

import SwiftUI
import QuartzCore
import os
import NostromoKit

enum DiagProbe {
    /// One recorder per app process (the Kit's shared one, which `HostedChatStore` also counts into);
    /// off until `DiagController` turns it on.
    static let recorder = DiagRecorder.shared
    /// Always on, and free unless Instruments is recording. Subsystem `dev.nostromo.ios`, category `perf`.
    static let signposter = OSSignposter(subsystem: "dev.nostromo.ios", category: "perf")
    @MainActor static let keystrokes = KeystrokeProbe(recorder: recorder, frames: DisplayLinkFrameSource.shared)

    /// Counts one body run of `view`. Returns `Void` so a body can say `let _ = DiagProbe.render(.composer)`.
    static func render(_ view: DiagView) {
        recorder.recordRender(view)
    }

    /// The same binding, with each change timed. The text itself goes only where the binding sent it before.
    @MainActor static func keystrokeBinding(_ base: Binding<String>) -> Binding<String> {
        keystrokes.wrapping(base)
    }
}

/// Where "the next frame" comes from. A display link in the app; a fake in tests.
@MainActor
protocol FrameSource: AnyObject {
    /// Runs `callback` once, on the next frame. Several callbacks asked for before it share that frame.
    func onNextFrame(_ callback: @escaping () -> Void)
    /// Drops what is waiting and releases the display link.
    func cancel()
}

/// Times a keystroke: the update (the assignment) and the frame after it (time to the next display-link
/// callback, an approximation of "the glyph is on screen").
@MainActor
final class KeystrokeProbe {
    private let recorder: DiagRecorder
    private let clock: DiagClock
    private let frames: FrameSource
    private let signposter: OSSignposter

    init(recorder: DiagRecorder, clock: DiagClock = SystemDiagClock(), frames: FrameSource,
         signposter: OSSignposter = DiagProbe.signposter) {
        self.recorder = recorder
        self.clock = clock
        self.frames = frames
        self.signposter = signposter
    }

    func wrapping(_ base: Binding<String>) -> Binding<String> {
        Binding(get: { base.wrappedValue },
                set: { new in MainActor.assumeIsolated { self.measure { base.wrappedValue = new } } })
    }

    /// Runs `update`; if measuring, records how long it took and how long until the next frame.
    func measure(_ update: () -> Void) {
        guard recorder.isEnabled else { return update() }
        let started = clock.nowMs
        let interval = signposter.beginInterval("keystroke")
        update()
        let updateMs = Int(clock.nowMs &- started)
        frames.onNextFrame { [recorder, clock, signposter] in
            recorder.recordKeystroke(updateMs: updateMs, frameMs: Int(clock.nowMs &- started))
            signposter.endInterval("keystroke", interval)
        }
    }
}

/// One `CADisplayLink`, created when the first keystroke waits for a frame and dropped at the first callback.
@MainActor
final class DisplayLinkFrameSource: NSObject, FrameSource {
    static let shared = DisplayLinkFrameSource()

    private var link: CADisplayLink?
    private var waiting: [() -> Void] = []

    func onNextFrame(_ callback: @escaping () -> Void) {
        waiting.append(callback)
        guard link == nil else { return }
        let link = CADisplayLink(target: self, selector: #selector(frame))
        link.add(to: .main, forMode: .common)
        self.link = link
    }

    func cancel() {
        link?.invalidate()
        link = nil
        waiting = []
    }

    @objc private func frame() {
        let callbacks = waiting
        cancel()
        callbacks.forEach { $0() }
    }
}
