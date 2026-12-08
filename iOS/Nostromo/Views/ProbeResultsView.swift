// THROWAWAY SPIKE — never merged.
import SwiftUI

struct ProbeResultsView: View {
    @ObservedObject private var probe = ProbeCompanion.shared
    @State private var scheduled = false

    var body: some View {
        VStack(spacing: 12) {
            Button(scheduled ? "Scheduled — lock the phone" : "Test notification in 15 s") {
                scheduled = true
                Task { await probe.scheduleTestNotification() }
            }
            if probe.latestResults.isEmpty {
                Text("No results received from the watch yet.").foregroundStyle(.secondary)
                Spacer()
            } else {
                ShareLink(item: probe.latestResults)
                ScrollView {
                    Text(probe.latestResults)
                        .font(.system(.caption, design: .monospaced))
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .textSelection(.enabled)
                }
            }
        }
        .padding()
        .navigationTitle("Watch probe")
    }
}
