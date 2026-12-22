// Nostromo iOS — DiagController.swift
//
// Owns the "Measure performance" switch and what runs because of it. Off: nothing exists (no timer, no
// MetricKit subscriber, a disabled recorder). On: the recorder takes numbers and MetricKit is subscribed.
// On and the scene active: the main-thread watchdog and the phone-state sampler run too. Leaving the
// foreground stops them and the foreground clock; coming back restarts them.

import SwiftUI
import UIKit
import UniformTypeIdentifiers
import NostromoKit

/// Where "Copy snapshot" puts the text. The system pasteboard in the app; a fake in tests.
protocol DiagPasteboard {
    func copy(_ text: String, expiresAfter: TimeInterval)
}

struct SystemDiagPasteboard: DiagPasteboard {
    /// Not local-only, so Universal Clipboard can paste it on the Mac.
    func copy(_ text: String, expiresAfter: TimeInterval) {
        UIPasteboard.general.setItems(
            [[UTType.utf8PlainText.identifier: text]],
            options: [.expirationDate: Date(timeIntervalSinceNow: expiresAfter), .localOnly: false])
    }
}

@MainActor
final class DiagController: ObservableObject {
    static let defaultsKey = "nostromo.diag.measure"
    static let pasteboardLifetime: TimeInterval = 600

    /// The app's controller, wired to the real recorder, timers, MetricKit and pasteboard.
    static let shared: DiagController = {
        let recorder = DiagProbe.recorder
        return DiagController(
            recorder: recorder, defaults: .standard, identity: DiagController.deviceIdentity,
            makeWatchdog: { MainThreadWatchdog(recorder: recorder) },
            makeSampler: { PhoneStateSampler(recorder: recorder) },
            makeMetricKit: { MetricKitReceiver(recorder: recorder) },
            frames: DisplayLinkFrameSource.shared,
            pasteboard: SystemDiagPasteboard())
    }()

    @Published private(set) var isOn: Bool
    /// The exact text `copySnapshot()` last put on the pasteboard; "Show what is copied" shows these bytes.
    @Published private(set) var lastCopied: String?

    let recorder: DiagRecorder
    private let defaults: UserDefaults
    private let identity: () -> DiagIdentity
    private let makeWatchdog: () -> DiagRunnable
    private let makeSampler: () -> DiagRunnable
    private let makeMetricKit: () -> DiagRunnable
    private let frames: FrameSource
    private let copier: DiagPasteboard

    private var sceneActive = false
    private var measuring: [DiagRunnable] = []
    private var metricKit: DiagRunnable?

    init(recorder: DiagRecorder, defaults: UserDefaults, identity: @escaping () -> DiagIdentity,
         makeWatchdog: @escaping () -> DiagRunnable, makeSampler: @escaping () -> DiagRunnable,
         makeMetricKit: @escaping () -> DiagRunnable, frames: FrameSource, pasteboard: DiagPasteboard) {
        self.recorder = recorder
        self.defaults = defaults
        self.identity = identity
        self.makeWatchdog = makeWatchdog
        self.makeSampler = makeSampler
        self.makeMetricKit = makeMetricKit
        self.frames = frames
        self.copier = pasteboard
        isOn = defaults.bool(forKey: Self.defaultsKey)
    }

    func setOn(_ on: Bool) {
        guard on != isOn else { return }
        defaults.set(on, forKey: Self.defaultsKey)
        isOn = on
        apply()
    }

    func scenePhaseChanged(_ phase: ScenePhase) {
        sceneActive = phase == .active
        apply()
    }

    /// The pretty, sorted-keys JSON of a manual snapshot, put on the pasteboard for ten minutes.
    @discardableResult
    func copySnapshot() -> String {
        let text = snapshotText()
        copier.copy(text, expiresAfter: Self.pasteboardLifetime)
        lastCopied = text
        return text
    }

    func snapshot() -> ClientDiagSnapshot {
        recorder.snapshot(reason: .manual, identity: identity())
    }

    func reset() {
        recorder.reset()
        lastCopied = nil
    }

    // MARK: - Private

    private func snapshotText() -> String {
        String(decoding: snapshot().encodedJSON(pretty: true), as: UTF8.self)
    }

    /// Brings what runs in line with the switch and the scene.
    private func apply() {
        recorder.isEnabled = isOn
        recorder.setForeground(isOn && sceneActive)
        if isOn, metricKit == nil {
            let receiver = makeMetricKit()
            receiver.start()
            metricKit = receiver
        } else if !isOn, let receiver = metricKit {
            receiver.stop()
            metricKit = nil
        }
        if isOn && sceneActive, measuring.isEmpty {
            measuring = [makeWatchdog(), makeSampler()]
            measuring.forEach { $0.start() }
        } else if !(isOn && sceneActive), !measuring.isEmpty {
            measuring.forEach { $0.stop() }
            measuring = []
        }
        if !(isOn && sceneActive) { frames.cancel() }
    }

    private static func deviceIdentity() -> DiagIdentity {
        let info = Bundle.main.infoDictionary
        var uts = utsname()
        uname(&uts)
        let machine = withUnsafeBytes(of: &uts.machine) { String(cString: $0.bindMemory(to: CChar.self).baseAddress!) }
        #if targetEnvironment(simulator)
        // The simulator's `machine` is the Mac's; the model it pretends to be is in the environment.
        let model = DiagIdentity.simulatorModel
        let hardware = ProcessInfo.processInfo.environment["SIMULATOR_MODEL_IDENTIFIER"] ?? machine
        #else
        let model = machine, hardware = machine
        #endif
        let os = ProcessInfo.processInfo.operatingSystemVersion
        return DiagIdentity(
            appVersion: info?["CFBundleShortVersionString"] as? String ?? DiagIdentity.unknownValue,
            build: info?["CFBundleVersion"] as? String ?? DiagIdentity.unknownValue,
            buildIdentity: BuildIdentity.reported,
            osFamily: hardware.hasPrefix("iPad") ? "ipados" : "ios",
            osVersion: "\(os.majorVersion).\(os.minorVersion).\(os.patchVersion)",
            deviceModel: model)
    }
}
