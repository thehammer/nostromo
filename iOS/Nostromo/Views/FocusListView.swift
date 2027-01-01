// Nostromo iOS — FocusListView.swift
//
// Shows the focuses of every Mac in the selected scope: the primary's first, then each satellite's
// (W11 slice 2), each grouped by org with live state badges joined to session state by tag. Tapping
// a personal focus (the paired machine's or a personal Mac's) opens the one focus screen
// (`FocusScreen`, pushed onto the Sessions tab's own stack); a focus on a work Mac (or one of unknown egress) opens a small card that says to
// open it on that Mac; a built-in opens nothing. `FocusEntry` decides. Everything is keyed by (host, tag).
//
// The Sessions tab is the home of a session that needs the operator (`TabBadges.home`): its row says
// "Decision waiting" or the approval count, and carries an Answer button when this phone may answer
// (`SessionNeedsYou`); Answer opens the approval on this tab's own stack. A needing item that matches no row is listed under "Also needs you", never dropped.

import SwiftUI
import NostromoKit

struct FocusListView: View {
    @EnvironmentObject var store: DaemonStore
    @EnvironmentObject var session: AppSession
    /// A satellite's focus the operator tapped: read-only, so it opens a small card, not the focus.
    @State private var hostedSelection: HostedFocusSelection?
    @State private var showNewSession = false
    /// The session just started, opened once the form is gone.
    @State private var startedSession: FocusScreenSelection?
    /// Pushes the one focus screen onto the Sessions tab's stack (the closure is the tab's, so no path is
    /// touched in a view).
    let openFocus: (FocusScreenSelection) -> Void

    var body: some View {
        let _ = DiagProbe.render(.focusList)
        let sections = store.focusSections(primaryName: HostNames.primary)
        Group {
            if !store.connected && !store.hasLastKnownContent {
                disconnectedView
            } else if sections.isEmpty {
                emptyView
            } else {
                focusList(sections)
            }
        }
        .animation(.easeInOut(duration: 0.25), value: store.connected)
        .animation(.easeInOut(duration: 0.25), value: sections.map(\.rows.count))
        // By identity: the primary as the primary, never under its "This Mac" label.
        .reportsScreen(.list(hosts: Set(sections.filter { !$0.host.isPrimary }.map(\.host.name)),
                             includesPrimary: sections.contains { $0.host.isPrimary }))
        .toolbar {
            ToolbarItem(placement: .topBarLeading) { HostScopePicker() }
            ToolbarItem(placement: .topBarTrailing) {
                NewSessionButton(model: store.newSessionStore, act: store.deviceActStore) { showNewSession = true }
            }
        }
        .sheet(isPresented: $showNewSession, onDismiss: openStartedSession) {
            NewSessionView(model: store.newSessionStore) { started in
                startedSession = FocusScreenSelection(host: started.host, tag: started.tag, label: started.name)
                showNewSession = false
            }
        }
        .appCover(showNewSession)
        .onChange(of: session.dismissSheetsTick) { _, _ in showNewSession = false }
        .onAppear { store.sessionListShown(true) }
        .onDisappear { store.sessionListShown(false) }
        .sheet(item: $hostedSelection) { selection in
            HostedFocusSheet(selection: selection)
        }
        .appCover(hostedSelection != nil)
        .navigationDestination(for: FocusScreenSelection.self) { selection in
            FocusScreen(host: selection.host, tag: selection.tag, label: selection.label, arrival: .sessionsRow)
        }
    }

    private func openStartedSession() {
        guard let selection = startedSession else { return }
        startedSession = nil
        openFocus(selection)
    }

    // MARK: - Sub-views

    private func focusList(_ sections: [FocusHostSection]) -> some View {
        // The clock lets a "Just answered" line expire without a frame from the primary.
        // The push model is observed (`PushObserved`), so "Decision waiting" and Answer come and go at once.
        PushObserved(push: session.push) { waiting, departed in
            TimelineView(.periodic(from: .now, by: 30)) { context in
                focusList(sections, needsYou: needsYou(for: sections, waiting: waiting, departed: departed, now: context.date),
                          now: context.date)
            }
        }
    }

    private func needsYou(for sections: [FocusHostSection], waiting: [PushWaitingItemWire]?,
                          departed: [PushDepartedItem], now: Date) -> SessionNeedsYou {
        var keys = Set<SessionNeedsYou.Key>()
        for section in sections {
            for case .focus(let meta, _, _, _) in section.rows {
                keys.insert(SessionNeedsYou.Key(host: section.host.id, tag: meta.tag))
            }
        }
        return store.sessionNeedsYou(
            waiting: waiting, departed: departed, rows: keys,
            primaryAddress: ConnectionSettings.lastAddress, now: now)
    }

    private func focusList(_ sections: [FocusHostSection], needsYou: SessionNeedsYou, now: Date) -> some View {
        List {
            if !needsYou.other.isEmpty {
                Section {
                    ForEach(needsYou.other) { row in otherRow(row, now: now) }
                } header: {
                    Text("Also needs you \(needsYou.other.count)")
                        .accessibilityLabel("Also needs you, \(needsYou.other.count)")
                        .accessibilityAddTraits(.isHeader)
                }
            }
            ForEach(sections) { section in
                if let title = section.title {
                    hostHeader(title, lastKnown: section.lastKnownLabel)
                }
                ForEach(section.rows) { row in
                    rowView(row, in: section, needsYou: needsYou)
                        .opacity(section.isLastKnown ? 0.55 : 1)
                }
            }
        }
        .listStyle(.insetGrouped)
        .refreshable {
            store.refreshFocuses()
            store.refreshSessions()
        }
    }

    private func hostHeader(_ title: String, lastKnown: String?) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
                .font(.subheadline.weight(.bold))
            LastKnownCaption(text: lastKnown)
        }
        .listRowSeparator(.hidden)
        .listRowInsets(EdgeInsets(top: 14, leading: 16, bottom: 2, trailing: 16))
        .accessibilityAddTraits(.isHeader)
    }

    @ViewBuilder
    private func rowView(_ row: NostromoKit.FocusRow, in section: FocusHostSection,
                         needsYou: SessionNeedsYou) -> some View {
        switch row {
        case .orgHeader(let title):
            Text(title)
                .font(.caption.weight(.semibold))
                .foregroundStyle(.secondary)
                .listRowSeparator(.hidden)
                .listRowInsets(EdgeInsets(top: 12, leading: 16, bottom: 4, trailing: 16))

        case .repoHeader(let title):
            Text(title)
                .font(.footnote.weight(.semibold))
                .foregroundStyle(.tertiary)
                .listRowSeparator(.hidden)
                .listRowInsets(EdgeInsets(top: 6, leading: 16, bottom: 2, trailing: 16))

        case .focus(let meta, let label, let secondary, let indented):
            let session = section.sessions[meta.tag]
            let needs = needsYou.needs(host: section.host.id, tag: meta.tag)
            let approvals = max(store.approvalCount(host: section.host.isPrimary ? nil : section.host.name, tag: meta.tag),
                                needsYou.approvalCount(host: section.host.id, tag: meta.tag))
            // Keyed by the host's identity ("" for the primary), never by a display label.
            let marker = SessionRowMarker.make(
                state: store.sessionActivityState(host: section.host.id, tag: meta.tag),
                waitingForApproval: approvals,
                available: store.sessionMarkersAvailable && !section.isLastKnown)
            let content = FocusRow(
                label: label,
                secondary: secondary,
                state: session?.state,
                alive: session?.alive,
                waitingForApproval: approvals,
                marker: marker,
                needs: needs
            )
            // The row's own 8 pt marker slot makes up the difference, so the badge and text stay put.
            .listRowInsets(EdgeInsets(
                top: 6, leading: indented ? 24 : 8, bottom: 6, trailing: 16
            ))
            // Egress decides, never the host name; a built-in opens nothing from any entry.
            let entry = FocusEntry.destination(hostIsPairedMachine: section.host.isPrimary,
                                               egress: section.host.egress,
                                               tag: meta.tag, agentName: meta.agentName)
            VStack(alignment: .leading, spacing: 4) {
            switch entry {
            case .focusScreen:
                Button {
                    openFocus(FocusScreenSelection(host: section.host.isPrimary ? nil : section.host.name,
                                                   tag: meta.tag, label: label))
                } label: {
                    content
                }
                .buttonStyle(.plain)
                .accessibilityHint("Opens this focus")
            case .workSheet:
                Button {
                    hostedSelection = HostedFocusSelection(host: section.host.name, tag: meta.tag, label: label)
                } label: {
                    content
                }
                .buttonStyle(.plain)
                .accessibilityHint("Shows where to open this focus")
            case .none:
                content
            }
            ForEach(needs.filter(\.canAnswerHere)) { need in answerButton(need) }
            }
        }
    }

    /// The only control the Sessions tab adds: it opens the decision card or the approval, as the Queue's
    /// "Waiting on you" row used to. Shown only when this phone may answer.
    private func answerButton(_ need: SessionNeedsYou.Need) -> some View {
        Button("Answer") {
            switch need.kind {
            case .decision(let requestId?):
                session.openDecision(host: need.host, requestId: requestId)
            case .approval:
                let payload = PushPayload(item: need.itemRef, kind: .approval, host: need.host)
                Task { await session.routeApproval(payload) }
            default:
                break
            }
        }
        .buttonStyle(.borderedProminent)
        .controlSize(.small)
        .padding(.leading, 56)
        .accessibilityLabel("Answer \(need.line)")
    }

    /// A needing item that matches no row on this tab.
    private func otherRow(_ row: WaitingList.Row, now: Date) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(row.host).font(.caption2.weight(.semibold)).foregroundStyle(.secondary)
            Text(row.title).font(.body).lineLimit(2)
            Text(row.kind == .decision ? ReasonPhrases.decisionWaiting : "Waiting for approval")
                .font(.caption).foregroundStyle(.orange)
            if let note = row.footnote { Text(note).font(.caption).foregroundStyle(.secondary) }
            if row.footnote == nil, row.target != .nothing {
                Button("Answer") {
                    switch row.target {
                    case .decision(let host, let requestId):
                        session.openDecision(host: host, requestId: requestId)
                    case .approval:
                        let payload = PushPayload(item: row.itemRef, kind: .approval, host: row.host)
                        Task { await session.routeApproval(payload) }
                    case .nothing:
                        break
                    }
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.small)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var disconnectedView: some View {
        VStack(spacing: 16) {
            Image(systemName: "network.slash")
                .font(.system(size: 48))
                .foregroundStyle(.secondary)
            Text("Disconnected")
                .font(.title2.weight(.semibold))
            Text("Nostromo is trying to reconnect…")
                .font(.subheadline)
                .foregroundStyle(.secondary)
            ProgressView()
        }
        .padding()
    }

    private var emptyView: some View {
        VStack(spacing: 12) {
            Image(systemName: "tray")
                .font(.system(size: 48))
                .foregroundStyle(.secondary)
            Text("No Focuses")
                .font(.title2.weight(.semibold))
            Text("Start a session on your Mac to see it here.")
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
        }
        .padding()
    }
}

// MARK: - PushObserved

/// Draws `content` from the push model's lists and again whenever they change. With no push model (the
/// legacy transport) the lists are `nil` and `[]`, and the store's own lists stand in.
private struct PushObserved<Content: View>: View {
    let push: PushModel?
    @ViewBuilder let content: ([PushWaitingItemWire]?, [PushDepartedItem]) -> Content

    var body: some View {
        if let push {
            Observing(push: push, content: content)
        } else {
            content(nil, [])
        }
    }

    private struct Observing: View {
        @ObservedObject var push: PushModel
        let content: ([PushWaitingItemWire]?, [PushDepartedItem]) -> Content

        var body: some View { content(push.waiting, push.departed) }
    }
}

// MARK: - Focus screen selection

/// A personal focus the operator tapped. `host == nil` is the paired machine's. `(host, tag)` identifies it.
struct FocusScreenSelection: Identifiable, Hashable {
    let host: String?
    let tag: String
    let label: String
    var id: String { "\(host ?? "")|\(tag)" }
}

// MARK: - Hosted focus card

/// A focus on a satellite that the operator tapped. `(host, tag)` identifies it: a tag can equal the
/// primary's.
struct HostedFocusSelection: Identifiable, Hashable {
    let host: String
    let tag: String
    let label: String
    var id: String { "\(host)|\(tag)" }
}

/// What a satellite's focus opens in this version: nothing of its content, only where to find it.
private struct HostedFocusSheet: View {
    let selection: HostedFocusSelection
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        VStack(spacing: 14) {
            Text(selection.label).font(.headline).multilineTextAlignment(.center)
            Text("Open this focus on \(selection.host)")
                .font(.title3.weight(.semibold))
                .multilineTextAlignment(.center)
            Button("Done") { dismiss() }
                .buttonStyle(.borderedProminent)
        }
        .padding()
        .presentationDetents([.height(240)])
    }
}

// MARK: - FocusRow

private struct FocusRow: View {
    let label:     String
    let secondary: String?
    let state:     SessionState?
    let alive:     Bool?
    /// Held permission requests (the Mac's count, not the session state); 0 = none.
    var waitingForApproval: Int = 0
    /// The new-content bar and the problem line (`.none` when there is nothing to say).
    var marker: SessionRowMarker = .none
    /// What else needs the operator on this session: a decision, why it is answered elsewhere, how it ended.
    var needs: [SessionNeedsYou.Need] = []

    var body: some View {
        HStack(spacing: 0) {
            markerSlot
            rowContent
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .combine)
        .accessibilityLabel(accessibilityText)
    }

    private var accessibilityText: String {
        let head = [label,
                    waitingForApproval > 0 ? ReasonPhrases.waitingForApproval(count: waitingForApproval) : nil,
                    marker.accessibilityPhrase]
        let tail = needs.flatMap { [$0.isApproval ? nil : $0.line, $0.footnote] } + [secondary]
        return (head + tail).compactMap { $0 }.joined(separator: ". ")
    }

    /// A fixed 8 pt slot that follows the row's height: a full-height bar is a new reply, a half-height
    /// one is activity. The colour is the primary label colour (white in dark mode, black in light);
    /// the height carries the meaning.
    private var markerSlot: some View {
        Color.clear
            .frame(width: 8)
            .frame(maxHeight: .infinity)
            .background(alignment: .leading) {
                if case .bar(let extent, _) = marker {
                    Capsule()
                        .fill(Color.primary)
                        .frame(width: 4)
                        .frame(maxHeight: .infinity)
                        .scaleEffect(x: 1, y: extent == .full ? 1 : 0.5, anchor: .center)
                }
            }
            .accessibilityHidden(true)
    }

    private var rowContent: some View {
        HStack(spacing: 12) {
            stateBadge

            VStack(alignment: .leading, spacing: 2) {
                Text(label)
                    .font(.headline)
                if waitingForApproval > 0 {
                    Text(ReasonPhrases.waitingForApproval(count: waitingForApproval))
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .lineLimit(1)
                }
                ForEach(needs) { need in
                    // The approval's own line is the orange one above.
                    if !need.isApproval {
                        Text(need.line)
                            .font(.caption)
                            .foregroundStyle(need.isEnded ? Color.secondary : Color.orange)
                            .lineLimit(1)
                    }
                    if let note = need.footnote {
                        Text(note).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                    }
                }
                if let line = marker.problemLine {
                    Text(line)
                        .font(.caption)
                        .foregroundStyle(.red)
                        .lineLimit(1)
                }
                if let secondary {
                    Text(secondary)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                }
            }

            Spacer()

            if alive == false {
                Image(systemName: "exclamationmark.circle.fill")
                    .foregroundStyle(.orange)
                    .imageScale(.small)
            }
        }
    }

    @ViewBuilder
    private var stateBadge: some View {
        Image(systemName: badgeIcon)
            .font(.system(size: 18, weight: .medium))
            .foregroundStyle(badgeColor)
            .frame(width: 40, height: 40)
            .background(Circle().fill(badgeColor.opacity(0.18)))
    }

    private var badgeColor: Color {
        guard alive != false else { return .gray }
        switch state {
        case .idle:                return .green
        case .midTurn:             return .blue
        case .awaitingPermission:  return .orange
        case .crashed:             return .red
        case nil:                  return .gray
        }
    }

    private var badgeIcon: String {
        guard alive != false else { return "stop.circle" }
        switch state {
        case .idle:                return "checkmark.circle"
        case .midTurn:             return "bolt.circle"
        case .awaitingPermission:  return "questionmark.circle"
        case .crashed:             return "xmark.circle"
        case nil:                  return "circle.dashed"
        }
    }
}

// MARK: - Preview

#Preview {
    NavigationStack {
        FocusListView(openFocus: { _ in })
            .environmentObject({
                let client = NetworkClient(host: "127.0.0.1", port: 47100)
                return DaemonStore(client: client)
            }())
    }
}
