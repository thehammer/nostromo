// Nostromo iOS — NewSessionView.swift
//
// The New session form, the same on iPhone and iPad: which Mac (only when there is something to choose
// or to explain), agent, model, effort, project, label and Create. It draws `NewSessionStore`, which
// holds every rule; nothing here sends or signs, and nothing is logged.

import SwiftUI
import NostromoKit

/// The Sessions tab's button. Absent on a device that may only view.
struct NewSessionButton: View {
    @ObservedObject var model: NewSessionStore
    @ObservedObject var act: DeviceActStore
    let open: () -> Void

    var body: some View {
        if model.isAvailable {
            Button(action: open) {
                Image(systemName: "plus")
            }
            .accessibilityLabel(ActCopy.newSession)
        }
    }
}

struct NewSessionView: View {
    @ObservedObject var model: NewSessionStore
    /// A session was started: the caller closes the form and opens its chat.
    let started: (FocusScreenSelection) -> Void
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Form {
                if case .waitingForFocus(let session) = model.create {
                    waiting(for: session)
                } else if model.create == .startedNotListed {
                    startedNotListed
                } else {
                    hostSection
                    optionsStatus
                    if model.form.isLoaded {
                        choices
                        createSection
                    }
                }
            }
            .navigationTitle(ActCopy.newSession)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(model.isStarted ? "Done" : "Cancel") { dismiss() }
                }
            }
        }
        .interactiveDismissDisabled(model.isInFlight)
        .onAppear { model.open() }
        .onDisappear { model.close() }
        .onChange(of: model.create) { _, phase in
            if case .started(let session) = phase {
                started(FocusScreenSelection(host: session.host, tag: session.tag, label: session.name))
            }
        }
    }

    // MARK: - Started

    private func waiting(for session: NewSessionStore.Started) -> some View {
        Section {
            HStack(spacing: 8) {
                ProgressView()
                Text(session.name)
            }
            .accessibilityElement(children: .combine)
        }
    }

    @ViewBuilder private var startedNotListed: some View {
        if let sentence = model.createMessage {
            Section { Text(sentence) }
                .onAppear { AccessibilityNotification.Announcement(sentence).post() }
        }
    }

    // MARK: - Mac

    @ViewBuilder private var hostSection: some View {
        if model.hosts.isEmpty {
            Section { Text(ActCopy.newSessionNoMac).foregroundStyle(.secondary) }
        } else if NewSessionHosts.showsHostRow(model.hosts) {
            Section("Mac") {
                ForEach(model.hosts) { host in hostRow(host) }
            }
        }
    }

    private func hostRow(_ host: NewSessionHost) -> some View {
        let picked = host.name == model.host
        return Button {
            model.selectHost(host.name)
        } label: {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(host.name)
                        .foregroundStyle(host.isEligible ? .primary : .secondary)
                    if let reason = host.reason(device: model.deviceName) {
                        Text(reason).font(.footnote).foregroundStyle(.secondary)
                    }
                }
                Spacer()
                if picked {
                    Image(systemName: "checkmark").accessibilityHidden(true)
                }
            }
        }
        .disabled(!host.isEligible || model.isInFlight)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(picked ? .isSelected : [])
    }

    // MARK: - Reading the choices

    @ViewBuilder private var optionsStatus: some View {
        switch model.options {
        case .idle, .loaded:
            EmptyView()
        case .loading:
            Section {
                HStack(spacing: 8) {
                    ProgressView()
                    Text(ActCopy.newSessionLoading)
                }
                .accessibilityElement(children: .combine)
            }
        case .timedOut:
            failedRead(ActCopy.newSessionTimedOut(host: model.host ?? "the Mac"))
        case .noConnection:
            failedRead(ActCopy.noConnection)
        case .refused(let sentence):
            failedRead(sentence)
        }
    }

    private func failedRead(_ sentence: String) -> some View {
        Section {
            Text(sentence)
            Button(ActCopy.newSessionTryAgain) { model.retry() }
        }
    }

    // MARK: - Choices

    @ViewBuilder private var choices: some View {
        let form = model.form
        Section {
            Picker("Agent", selection: Binding(get: { form.agent ?? "" }, set: { model.pickAgent($0) })) {
                ForEach(form.agents, id: \.name) { Text($0.name).tag($0.name) }
            }
            .pickerStyle(.navigationLink)
            wentAway(.agent)

            Picker("Model", selection: Binding(get: { form.pickers.selectedModel }, set: { model.pickModel($0) })) {
                ForEach(form.pickers.modelRows, id: \.value) { Text($0.title).tag($0.value) }
            }
            .pickerStyle(.navigationLink)
            wentAway(.model)

            Picker("Effort", selection: Binding(get: { form.pickers.selectedEffort }, set: { model.pickEffort($0) })) {
                ForEach(form.pickers.effortRows.filter(\.isEnabled), id: \.value) { Text($0.title).tag($0.value) }
            }
            .pickerStyle(.navigationLink)
            .disabled(!form.pickers.isEffortEnabled)
            .accessibilityHint(form.pickers.isEffortEnabled ? "" : ModelPickerRules.chooseModelFirst)
            if !form.pickers.isEffortEnabled {
                note(ModelPickerRules.chooseModelFirst)
            }
            wentAway(.effort)

            Picker("Project", selection: Binding(get: { form.project }, set: { model.pickProject($0) })) {
                ForEach(form.projectChoices, id: \.self) { project in
                    Text(project ?? NewSessionForm.noCodebaseTitle).tag(project)
                }
            }
            .pickerStyle(.navigationLink)
            wentAway(.project)
            if form.truncated {
                note(ActCopy.newSessionTruncated)
            }
        }
        .disabled(model.isInFlight)

        Section("Label") {
            TextField(form.placeholder, text: Binding(get: { model.form.label }, set: { model.setLabel($0) }))
                .accessibilityLabel("Label")
                .disabled(model.isInFlight)
        }
    }

    @ViewBuilder private func wentAway(_ field: NewSessionForm.Field) -> some View {
        if model.form.wentAway.contains(field) {
            note(ActCopy.newSessionWentAway(field))
        }
    }

    private func note(_ sentence: String) -> some View {
        Text(sentence).font(.footnote).foregroundStyle(.secondary)
    }

    // MARK: - Create

    private var createSection: some View {
        Section {
            Button {
                model.createTapped()
            } label: {
                HStack(spacing: 8) {
                    if model.isInFlight { ProgressView() }
                    Text(model.create == .sending ? ActCopy.sending : ActCopy.newSessionCreate)
                }
                .frame(maxWidth: .infinity)
            }
            .disabled(!model.canCreate)
        } footer: {
            if let sentence = model.createMessage {
                Text(sentence).foregroundStyle(.red)
            }
        }
        // The footer is read when it appears, not only when VoiceOver reaches it.
        .onChange(of: model.createMessage) { _, sentence in
            if let sentence { AccessibilityNotification.Announcement(sentence).post() }
        }
    }
}
