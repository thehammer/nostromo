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
    static let shareDefaultsKey = "nostromo.diag.share"
    static let pasteboardLifetime: TimeInterval = 600

    /// The app's controller, wired to the real recorder, timers, MetricKit and pasteboard.
    static let shared: DiagController = {
        let recorder = DiagProbe.recorder
        return DiagController(
            recorder: recorder, defaults: .standard, identity: DiagController.deviceIdentity,
            makeWatchdog: { MainThreadWatchdog(recorder: recorder) },
            makeSampler: {
                // The sampler's once-a-second beat also drives the sender (foreground and measuring only).
                PhoneStateSampler(recorder: recorder, onSample: { Task { @MainActor in DiagController.shared.tick() } })
            },
            makeMetricKit: { MetricKitReceiver(recorder: recorder) },
            frames: DisplayLinkFrameSource.shared,
            pasteboard: SystemDiagPasteboard())
    }()

    @Published private(set) var isOn: Bool
    /// The exact text `copySnapshot()` last put on the pasteboard; "Show what is copied" shows these bytes.
    @Published private(set) var lastCopied: String?

    /// "Share performance diagnostics with this Mac": off by default; on implies measuring.
    @Published private(set) var shareOn: Bool
    /// The exact frame text last sent; "Show what is sent" shows these bytes.
    @Published private(set) var lastSent: String?
    /// The status line's source, refreshed after every send, answer and tick.
    @Published private(set) var status: DiagSender.Status = .idle
    /// When the last "stored" answer arrived, for "Delivered 2:31 pm".
    @Published private(set) var deliveredAt: Date?
    @Published private(set) var connected = false
    @Published private(set) var featurePresent = false

    /// Connected to a primary that does not announce `client_diagnostics_v1`.
    var primaryTooOld: Bool { connected && !featurePresent }

    let recorder: DiagRecorder
    private let sender: DiagSender
    private let sendHook: SendHook
    private let wallClock: () -> Date
    private var transmit: (ClientDiagnosticsReport) -> Bool
    private var linkProbe: (() -> (connected: Bool, featurePresent: Bool))?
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
         makeMetricKit: @escaping () -> DiagRunnable, frames: FrameSource, pasteboard: DiagPasteboard,
         clock: DiagClock = SystemDiagClock(), now: @escaping () -> Date = Date.init,
         transmit: @escaping (ClientDiagnosticsReport) -> Bool = { _ in false }) {
        self.transmit = transmit
        self.recorder = recorder
        self.wallClock = now
        let hook = SendHook()
        sendHook = hook
        sender = DiagSender(
            clock: clock, snapshot: { recorder.snapshot(reason: $0, identity: identity()) },
            send: { hook.send($0) })
        self.defaults = defaults
        self.identity = identity
        self.makeWatchdog = makeWatchdog
        self.makeSampler = makeSampler
        self.makeMetricKit = makeMetricKit
        self.frames = frames
        self.copier = pasteboard
        let on = defaults.bool(forKey: Self.defaultsKey)
        isOn = on
        // Sharing only ever runs with measuring on.
        shareOn = on && defaults.bool(forKey: Self.shareDefaultsKey)
        sender.shareEnabled = shareOn
        hook.send = { [weak self] report in self?.dispatch(report) ?? false }
    }

    /// Measuring off turns sharing off with it.
    func setOn(_ on: Bool) {
        guard on != isOn else { return }
        defaults.set(on, forKey: Self.defaultsKey)
        isOn = on
        if !on { setShare(false) }
        apply()
    }

    /// Sharing on turns measuring on with it.
    func setShare(_ on: Bool) {
        if on { setOn(true) }
        guard on != shareOn else { return }
        defaults.set(on, forKey: Self.shareDefaultsKey)
        shareOn = on
        sender.shareEnabled = on
        refreshStatus()
    }

    /// The phone unpaired, was revoked, or paired a different Mac: the consent was for the old Mac, so sharing
    /// goes off and the stored value is cleared. Measuring stays as the user left it.
    func pairingEnded() {
        setShare(false)
        defaults.removeObject(forKey: Self.shareDefaultsKey)
    }

    /// The sharing switch is locked only while a too-old Mac holds it off; switching sharing off always works.
    var shareToggleDisabled: Bool { primaryTooOld && !shareOn }

    func scenePhaseChanged(_ phase: ScenePhase) {
        sceneActive = phase == .active
        sender.foreground = sceneActive
        apply()
    }

    /// Connects the sender to the app's store: the frame goes out through it, its link state is read, and its
    /// `client_diagnostics_result` frames come back here.
    func link(to store: DaemonStore) {
        transmit = { [weak store] in store?.sendClientDiagnostics($0) ?? false }
        linkProbe = { [weak store] in
            (store?.connected ?? false, store?.clientDiagnosticsFeaturePresent ?? false)
        }
        store.onClientDiagnosticsResult = { [weak self] seq, outcome in
            Task { @MainActor in self?.handleResult(seq: seq, outcome: outcome) }
        }
        refreshLink()
    }

    func updateLink(connected: Bool, featurePresent: Bool) {
        self.connected = connected
        self.featurePresent = featurePresent
        sender.connected = connected
        sender.featurePresent = featurePresent
    }

    func refreshLink() {
        if let probe = linkProbe { updateLink(connected: probe().connected, featurePresent: probe().featurePresent) }
        refreshStatus()
    }

    /// The once-a-second beat (from the phone-state sampler): sends a periodic report when one is due.
    func tick() {
        refreshLink()
        sender.tick()
        refreshStatus()
    }

    /// "Send snapshot now".
    @discardableResult
    func sendNow() -> Bool {
        refreshLink()
        let sent = sender.sendNow()
        refreshStatus()
        return sent
    }

    func handleResult(seq: UInt32, outcome: DiagReportOutcome) {
        sender.handleResult(seq: seq, outcome: outcome)
        refreshStatus()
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
        lastSent = nil
    }

    // MARK: - Private

    /// A box so the sender's `send` can reach the controller, which does not exist yet when the sender is built.
    private final class SendHook {
        var send: (ClientDiagnosticsReport) -> Bool = { _ in false }
    }

    /// Puts a frame on the wire; what "Show what is sent" shows is the same bytes.
    private func dispatch(_ report: ClientDiagnosticsReport) -> Bool {
        guard transmit(report) else { return false }
        lastSent = String(decoding: report.encodedJSON(), as: UTF8.self)
        return true
    }

    private func refreshStatus() {
        let new = sender.status
        if case .delivered = new, status != new { deliveredAt = wallClock() }
        if status != new { status = new }
    }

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
