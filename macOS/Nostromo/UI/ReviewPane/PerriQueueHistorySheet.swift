import SwiftUI
import NostromoKit

/// One PR's manual-state history, newest first, in words and in the Mac's time zone.
struct PerriQueueHistorySheet: View {
    let repo: String
    let number: Int
    let title: String
    let queue: PerriQueueActions
    let onClose: () -> Void

    private enum Load: Equatable {
        case loading
        case lines([String])
        case failed(String)
    }

    @State private var load = Load.loading

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("History of #\(number)").font(.headline)
            Text(title).font(.caption).foregroundStyle(.secondary).lineLimit(2)
            content
            HStack {
                Spacer()
                Button("Close", action: onClose).keyboardShortcut(.cancelAction)
            }
        }
        .padding(16)
        .frame(width: 420, height: 320)
        .onAppear(perform: fetch)
    }

    @ViewBuilder
    private var content: some View {
        switch load {
        case .loading:
            ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
        case .failed(let message):
            Text(message).font(.callout).foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        case .lines(let lines):
            if lines.isEmpty {
                Text("Nothing has been set on this pull request.").font(.callout).foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(Array(lines.enumerated()), id: \.offset) { _, line in
                            Text(line).font(.callout).frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                }
            }
        }
    }

    private func fetch() {
        queue.history(repo, number) { outcome in
            switch outcome {
            case .entries(let entries):
                let now = queue.now(), zone = queue.zone()
                load = .lines(entries.map { PerriQueueHistoryWording.line($0, now: now, zone: zone) })
            case .refused(let code):
                load = .failed(PerriQueueErrorWording.message(code, primary: queue.primaryName))
            }
        }
    }
}
