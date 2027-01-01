import AppIntents
import SwiftUI
import UIKit

struct MainView: View {
    @ObservedObject private var state = ProbeState.shared
    @ObservedObject private var log = ResultsLog.shared
    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        NavigationStack {
            List {
                Section("Keys") {
                    Text(state.status)
                    Button("Arm") { Task { await state.arm() } }
                    Button("Delete test keys", role: .destructive) { state.deleteKeys() }
                }
                Section {
                    NavigationLink("Names") { NamesView() }
                }
                Section("Results") {
                    Button("Copy") { UIPasteboard.general.string = log.lines.joined(separator: "\n") }
                    Button("Clear", role: .destructive) { log.clear() }
                    ForEach(Array(log.lines.enumerated().reversed()), id: \.offset) { line in
                        Text(line.element).font(.caption.monospaced())
                    }
                }
            }
            .navigationTitle("Voice Probe")
        }
        .onChange(of: scenePhase) { log.reload() }
    }
}

struct NamesView: View {
    @State private var text = SessionNames.load().joined(separator: "\n")
    @State private var saved = ""

    var body: some View {
        VStack {
            HStack {
                ForEach([10, 50, 200], id: \.self) { count in
                    Button("Fill \(count)") {
                        text = SessionNames.invented(count).joined(separator: "\n")
                    }
                }
                Button("Save") {
                    SessionNames.save(text)
                    VoiceProbeShortcuts.updateAppShortcutParameters()
                    let count = SessionNames.load().count
                    ProbeRun.begin("names", "saving \(count) names").end("parameters updated")
                    saved = "Saved \(count) names."
                }
            }
            .buttonStyle(.bordered)
            Text(saved).font(.footnote)
            TextEditor(text: $text)
                .autocorrectionDisabled()
                .border(.secondary)
        }
        .padding()
        .navigationTitle("Names")
    }
}
