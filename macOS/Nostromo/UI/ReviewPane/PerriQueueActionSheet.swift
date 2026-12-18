import SwiftUI
import NostromoKit

/// What a sheet is about: one PR and the verb it asks a note for.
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

/// The small sheet behind Defer…, Ignore… and Hold…: a one-line note (required, 140 characters), and
/// per verb a person and a date (Defer), "Come back when the code changes" (Ignore) or a date (Hold).
/// Submit sends one `perri_queue_act`; the sheet closes on `ok` and says in words what went wrong
/// otherwise. The row moves when the next frame arrives, not here.
struct PerriQueueActionSheet: View {
    let target: PerriQueueActionTarget
    let queue: PerriQueueActions
    let onClose: () -> Void

    @State private var draft: PerriQueueActionDraft
    @State private var error: String?
    @State private var sending = false

    init(target: PerriQueueActionTarget, queue: PerriQueueActions, onClose: @escaping () -> Void) {
        self.target = target
        self.queue = queue
        self.onClose = onClose
        _draft = State(initialValue: PerriQueueActionDraft(kind: target.kind, now: queue.now(), calendar: queue.calendar))
    }

    private var reasonBinding: Binding<String> {
        Binding(get: { draft.reason }, set: { draft.setReason($0) })
    }

    private var personBinding: Binding<String> {
        Binding(get: { draft.person }, set: { draft.setPerson($0) })
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(target.heading).font(.headline)
            Text(target.title).font(.caption).foregroundStyle(.secondary).lineLimit(2)

            VStack(alignment: .leading, spacing: 2) {
                TextField(PerriQueueActionDraft.placeholder, text: reasonBinding)
                    .textFieldStyle(.roundedBorder)
                    .accessibilityLabel("Note")
                HStack {
                    if draft.reasonWasCleaned {
                        Text(PerriQueueActionDraft.cleanedNotice)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    Spacer()
                    Text(draft.counter)
                        .font(.caption.monospacedDigit())
                        .foregroundStyle(.secondary)
                        .accessibilityLabel("\(draft.reason.unicodeScalars.count) of \(PerriQueueActionDraft.reasonLimit) characters")
                }
            }

            switch target.kind {
            case .deferPR:
                TextField("Deferred to (optional)", text: personBinding)
                    .textFieldStyle(.roundedBorder)
                untilControls(toggleLabel: "Until a date")
            case .ignore:
                Toggle("Come back when the code changes", isOn: $draft.comesBackOnNewCode)
            case .hold:
                untilControls(toggleLabel: "Until a date")
            }

            if let error {
                Text(error).font(.caption).foregroundColor(.red).accessibilityLabel(error)
            }

            HStack {
                Spacer()
                Button("Cancel", action: onClose)
                Button("Send") { send() }.disabled(!draft.canSubmit || sending)
            }
        }
        .padding(16)
        .frame(width: 360)
    }

    @ViewBuilder
    private func untilControls(toggleLabel: String) -> some View {
        Toggle(toggleLabel, isOn: $draft.hasUntil)
        if draft.hasUntil {
            DatePicker(
                "Date", selection: $draft.until,
                in: PerriQueueActionDraft.untilRange(now: queue.now(), calendar: queue.calendar),
                displayedComponents: .date)
        }
    }

    private func send() {
        guard draft.canSubmit, !sending else { return }
        sending = true
        error = nil
        let msg = draft.request(requestId: UUID().uuidString, repo: target.repo, number: target.number,
                                calendar: queue.calendar, now: queue.now())
        queue.act(msg) { outcome in
            sending = false
            switch outcome {
            case .ok:                  onClose()
            case .refused(let code):   error = PerriQueueErrorWording.message(code, primary: queue.primaryName)
            }
        }
    }
}
