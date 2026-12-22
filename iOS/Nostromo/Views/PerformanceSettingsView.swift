// Nostromo iOS — PerformanceSettingsView.swift
//
// Settings ▸ Performance: the "Measure performance" switch, a live summary of the numbers, Copy snapshot
// (the snapshot's JSON on the pasteboard, for pasting into a Claude session on the Mac), "Show what is
// copied" (the same bytes) and Reset. A second section shares the numbers with the paired Mac: the switch,
// Send snapshot now, a status line and "Show what is sent" (the frame's bytes). Counts and timings only; see docs/client-diagnostics.md.

import SwiftUI
import NostromoKit

/// The few numbers the live summary shows, read from a snapshot.
struct PerformanceSummary {
    var composerFrameP95Ms: UInt32
    var hangs100ms: UInt32
    var hangs250ms: UInt32
    /// The two views that redrew most in one second, busiest first.
    var busiest: [(view: DiagView, peakPerS: UInt32)]
    var thermal: DiagThermal
    var lowPower: Bool

    init(_ s: ClientDiagSnapshot) {
        composerFrameP95Ms = s.composer.frameP95Ms
        hangs100ms = s.mainThread.hangs100ms
        hangs250ms = s.mainThread.hangs250ms
        busiest = s.renders.sorted { $0.peakPerS > $1.peakPerS }.prefix(2).map { ($0.view, $0.peakPerS) }
        thermal = s.state.thermal
        lowPower = s.state.lowPower
    }
}

/// The one line under the sharing switch.
enum PerformanceShareStatus {
    static func line(tooOld: Bool, status: DiagSender.Status, deliveredAt: Date?,
                     locale: Locale = .current, timeZone: TimeZone = .current) -> String? {
        if tooOld { return "This Mac's Nostromo is too old to receive diagnostics" }
        switch status {
        case .idle, .sending: return nil
        case .sentNoAnswerYet: return "Sent, no answer yet"
        case .busy: return "The Mac is busy; trying again shortly"
        case .rejected: return "The Mac did not accept the last snapshot"
        case .delivered:
            guard let at = deliveredAt else { return "Delivered" }
            let f = DateFormatter()
            f.locale = locale
            f.timeZone = timeZone
            f.dateStyle = .none
            f.timeStyle = .short
            return "Delivered \(f.string(from: at))"
        }
    }
}

struct PerformanceSettingsView: View {
    @EnvironmentObject var session: AppSession
    @ObservedObject var diag: DiagController = .shared
    @State private var showCopied = false
    @State private var showSent = false

    var body: some View {
        Form {
            Section {
                Toggle("Measure performance on this \(session.kindName)",
                       isOn: Binding(get: { diag.isOn }, set: { diag.setOn($0) }))
            } footer: {
                Text("Counts and timings only: how long the screen takes to respond, how often views redraw, "
                     + "temperature and battery mode. Never your messages, or names of hosts, projects, sessions or people.")
            }
            Section {
                Toggle("Share performance diagnostics with this Mac",
                       isOn: Binding(get: { diag.shareOn }, set: { diag.setShare($0) }))
                    .disabled(diag.shareToggleDisabled)
                Button("Send snapshot now") { diag.sendNow() }
                    .disabled(!diag.shareOn || !diag.featurePresent || !diag.connected)
                if let line = PerformanceShareStatus.line(
                    tooOld: diag.primaryTooOld, status: diag.status, deliveredAt: diag.deliveredAt) {
                    Text(line).foregroundStyle(.secondary)
                }
                DisclosureGroup("Show what is sent", isExpanded: $showSent) {
                    ScrollView {
                        Text(diag.lastSent ?? "Nothing sent yet.")
                            .font(.system(.caption, design: .monospaced))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 300)
                }
            } footer: {
                Text("Every 5 minutes while Nostromo is open, this \(session.kindName) sends the numbers shown below "
                     + "to the Mac it is paired with. Numbers only: never your messages, or names of hosts, projects, "
                     + "sessions or people. The Mac keeps them in memory for about an hour.")
            }
            if diag.isOn {
                Section("Right now") {
                    TimelineView(.periodic(from: .now, by: 1)) { _ in
                        summary(PerformanceSummary(diag.snapshot()))
                    }
                }
                Section {
                    Button("Copy snapshot") { diag.copySnapshot() }
                    DisclosureGroup("Show what is copied", isExpanded: $showCopied) {
                        ScrollView {
                            Text(diag.lastCopied ?? "Nothing copied yet. Tap Copy snapshot.")
                                .font(.system(.caption, design: .monospaced))
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                        .frame(maxHeight: 300)
                    }
                    Button("Reset", role: .destructive) { diag.reset() }
                }
            }
        }
        .onAppear { diag.refreshLink() }
        .navigationTitle("Performance")
        .navigationBarTitleDisplayMode(.inline)
    }

    @ViewBuilder
    private func summary(_ s: PerformanceSummary) -> some View {
        LabeledContent("Composer p95 (frame)", value: "\(s.composerFrameP95Ms) ms")
        LabeledContent("Main-thread hangs over 100 ms", value: "\(s.hangs100ms)")
        LabeledContent("Main-thread hangs over 250 ms", value: "\(s.hangs250ms)")
        ForEach(Array(s.busiest.enumerated()), id: \.offset) { _, row in
            LabeledContent("Redraws: \(row.view.rawValue)", value: "\(row.peakPerS) per s at peak")
        }
        LabeledContent("Thermal state", value: s.thermal.rawValue)
        LabeledContent("Low Power Mode", value: s.lowPower ? "On" : "Off")
    }
}
