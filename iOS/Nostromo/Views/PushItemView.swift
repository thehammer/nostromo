// Nostromo iOS — PushItemView.swift
//
// What a tapped Mother or review notification opens (W13), and any item's while the primary is out of
// reach. A decision, an approval and a Summary open the Waiting on you list instead (`PushModel.tap`);
// a stale one lands there under "Just answered", never on a bare "no longer needs you" screen. Read-only: a decision says "Answer it on your
// Mac" (the phone answers nothing, B10, Q4, Q7). When the primary cannot be reached it still shows
// the kind, host and reference from the notification and says the machines are unreachable. It is
// never empty.

import SwiftUI
import NostromoKit

struct PushItemView: View {
    @EnvironmentObject var push: PushModel
    @EnvironmentObject var store: DaemonStore
    @Environment(\.dismiss) private var dismiss

    let payload: PushPayload

    var body: some View {
        NavigationStack {
            List {
                Section {
                    row("Kind", kindName)
                    row("Host", payload.host)
                    if let ref = payload.ref { row("Reference", ref) }
                }
                if payload.resolved {
                    Section { Text("This no longer needs you.") }
                } else if store.connectionState != .connected {
                    Section {
                        Label("Your machines are unreachable", systemImage: "wifi.slash")
                        Text("Details load over your VPN when it is up.").font(.footnote).foregroundStyle(.secondary)
                    }
                } else if !stillWaiting {
                    Section { Text("This no longer needs you.") }
                } else {
                    detail
                }
            }
            .navigationTitle(kindName)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button("Done") { dismiss() } } }
            .onAppear { push.requestWaiting() }
        }
    }

    private var kindName: String {
        switch payload.kind {
        case .mother: return "Mother"
        case .decision: return "Decision"
        case .review: return "Review"
        case .summary: return "Waiting on you"
        case .approval: return "Approval"
        }
    }

    private var stillWaiting: Bool {
        payload.kind == .summary || push.waiting.contains { $0.itemRef == payload.item }
    }

    @ViewBuilder private var detail: some View {
        switch payload.kind {
        case .mother:
            Section("Mother") {
                Text("A job is waiting on an answer.")
                Text(ReasonPhrases.answerOn(host: payload.host, primaryAddress: ConnectionSettings.lastAddress)).foregroundStyle(.secondary)
            }
        case .decision:
            Section("Decision") {
                Text("An agent is waiting on a decision.")
                Text(ReasonPhrases.answerOn(host: payload.host, primaryAddress: ConnectionSettings.lastAddress)).font(.headline)
            }
        case .review:
            Section("Review") {
                Text("A pull request is waiting for your review.")
            }
        case .approval:
            // An approval opens its session's chat, never this sheet. If it is reached anyway there
            // is no request text here: it is shown only on the card, where it must be read to the end.
            Section("Approval") {
                Text("Open this session's chat from the Queue tab.")
            }
        case .summary:
            // A Summary opens the Waiting on you list, not this sheet; this is only a fallback.
            Section("Waiting on you") {
                Text("Open the Queue tab to see what is waiting.")
            }
        }
    }

    private func row(_ title: String, _ value: String) -> some View {
        HStack {
            Text(title)
            Spacer()
            Text(value).foregroundStyle(.secondary)
        }
    }
}
