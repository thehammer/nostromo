// Nostromo iOS — PerriQueueActionSheet.swift
//
// The sheet behind Defer…, Ignore… and Hold… on the Perri tab: a one-line note (required, 140 characters,
// no line breaks), and per verb a person and a date (Defer), "Come back when the code changes" (Ignore) or a
// date (Hold). Submit asks for Face ID, signs and sends one change to the primary, and says in words how it
// ended, in place. A raw code never reaches the screen. The note follows the daemon's own rules
// (`PerriQueueActionDraft`, Kit), so what is typed is what is accepted.
//
// Presented by `PerriView` from a named `@State` (`actionTarget`), which is registered with `.appCover`.

import SwiftUI
import NostromoKit

/// What the sheet is about: one PR and the verb it asks a note for.
struct PerriQueueActionTarget: Identifiable, Equatable {
    let repo: String
    let number: Int
    let title: String
    let kind: PerriQueueActionDraft.Kind

    var id: String { "\(repo)#\(number)#\(kind)" }

    var heading: String {
        switch kind {
        case .deferPR: return "Defer #\(number)"
        case .ignore:  return "Ignore #\(number)"
        case .hold:    return "Hold #\(number)"
        }
    }
}

struct PerriQueueActionSheet: View {
    let target: PerriQueueActionTarget
    let onClose: () -> Void

    @EnvironmentObject private var store: DaemonStore
    @State private var draft: PerriQueueActionDraft
    @State private var error: String?
    @State private var sending = false

    private let calendar = Calendar.current

    init(target: PerriQueueActionTarget, onClose: @escaping () -> Void) {
        self.target = target
        self.onClose = onClose
        _draft = State(initialValue: PerriQueueActionDraft(kind: target.kind, now: Date(), calendar: .current))
    }

    private var reasonBinding: Binding<String> {
        Binding(get: { draft.reason }, set: { draft.setReason($0) })
    }

    private var personBinding: Binding<String> {
        Binding(get: { draft.person }, set: { draft.setPerson($0) })
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Text(target.title).font(.subheadline).lineLimit(3)
                }
                Section {
                    TextField(PerriQueueActionDraft.placeholder, text: reasonBinding)
                        .submitLabel(.done)
                        .accessibilityLabel("Note")
                    HStack {
                        if draft.reasonWasCleaned {
                            Text(PerriQueueActionDraft.cleanedNotice).font(.caption).foregroundStyle(.secondary)
                        }
                        Spacer()
                        Text(draft.counter)
                            .font(.caption.monospacedDigit())
                            .foregroundStyle(.secondary)
                            .accessibilityLabel(
                                "\(draft.reason.unicodeScalars.count) of \(PerriQueueActionDraft.reasonLimit) characters")
                    }
                }
                Section {
                    switch target.kind {
                    case .deferPR:
                        TextField("Deferred to (optional)", text: personBinding)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                        untilControls
                    case .ignore:
                        Toggle("Come back when the code changes", isOn: $draft.comesBackOnNewCode)
                    case .hold:
                        untilControls
                    }
                }
                if let error {
                    Section {
                        Text(error).font(.callout).foregroundStyle(.red).accessibilityLabel(error)
                    }
                }
            }
            .navigationTitle(target.heading)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel", action: onClose) }
                ToolbarItem(placement: .confirmationAction) {
                    Button("Send") { send() }.disabled(!draft.canSubmit || sending)
                }
            }
        }
        .presentationDetents([.medium, .large])
    }

    @ViewBuilder
    private var untilControls: some View {
        Toggle("Until a date", isOn: $draft.hasUntil)
        if draft.hasUntil {
            DatePicker("Date", selection: $draft.until,
                       in: PerriQueueActionDraft.untilRange(now: Date(), calendar: calendar),
                       displayedComponents: .date)
        }
    }

    /// One Face ID, one signed change. The sheet closes when the primary applied it; a refusal stays here, in words.
    private func send() {
        guard draft.canSubmit, !sending else { return }
        sending = true
        error = nil
        let request = draft.request(repo: target.repo, number: target.number, calendar: calendar, now: Date())
        Task { @MainActor in
            let outcome = await store.perriQueueAct(request)
            sending = false
            switch outcome {
            case .applied:         onClose()
            case .cancelled:       break
            case .failed(let words): error = words
            }
        }
    }
}
