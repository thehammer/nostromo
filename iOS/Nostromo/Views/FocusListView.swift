// Nostromo iOS — FocusListView.swift
//
// Shows the focuses of every Mac in the selected scope: the primary's first, then each satellite's
// (W11 slice 2), each grouped by org with live state badges joined to session state by tag. Tapping
// a personal focus (the paired machine's or a personal Mac's) opens the one focus screen
// (`FocusScreen`); a focus on a work Mac (or one of unknown egress) opens a small card that says to
// open it on that Mac; a built-in opens nothing. `FocusEntry` decides. Everything is keyed by (host, tag).

import SwiftUI
import NostromoKit

struct FocusListView: View {
    @EnvironmentObject var store: DaemonStore

    /// A satellite's focus the operator tapped: read-only, so it opens a small card, not the focus.
    @State private var hostedSelection: HostedFocusSelection?
    /// A personal focus the operator tapped: opens the one focus screen.
    @State private var focusScreen: FocusScreenSelection?

    var body: some View {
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
        .toolbar { ToolbarItem(placement: .topBarLeading) { HostScopePicker() } }
        .onAppear { store.sessionListShown(true) }
        .onDisappear { store.sessionListShown(false) }
        .sheet(item: $hostedSelection) { selection in
            HostedFocusSheet(selection: selection)
        }
        .appCover(hostedSelection != nil)
        .navigationDestination(item: $focusScreen) { selection in
            FocusScreen(host: selection.host, tag: selection.tag, label: selection.label, arrival: .sessionsRow)
        }
    }

    // MARK: - Sub-views

    private func focusList(_ sections: [FocusHostSection]) -> some View {
        List {
            ForEach(sections) { section in
                if let title = section.title {
                    hostHeader(title, lastKnown: section.lastKnownLabel)
                }
                ForEach(section.rows) { row in
                    rowView(row, in: section)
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
    private func rowView(_ row: NostromoKit.FocusRow, in section: FocusHostSection) -> some View {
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
            let approvals = store.approvalCount(host: section.host.isPrimary ? nil : section.host.name, tag: meta.tag)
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
                marker: marker
            )
            // The row's own 8 pt marker slot makes up the difference, so the badge and text stay put.
            .listRowInsets(EdgeInsets(
                top: 6, leading: indented ? 24 : 8, bottom: 6, trailing: 16
            ))
            // Egress decides, never the host name; a built-in opens nothing from any entry.
            let entry = FocusEntry.destination(hostIsPairedMachine: section.host.isPrimary,
                                               egress: section.host.egress,
                                               tag: meta.tag, agentName: meta.agentName)
            switch entry {
            case .focusScreen:
                Button {
                    focusScreen = FocusScreenSelection(host: section.host.isPrimary ? nil : section.host.name,
                                                       tag: meta.tag, label: label)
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
        }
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

    var body: some View {
        HStack(spacing: 0) {
            markerSlot
            rowContent
        }
        .padding(.vertical, 4)
        .accessibilityElement(children: .combine)
        .accessibilityLabel([label,
                             waitingForApproval > 0 ? ReasonPhrases.waitingForApproval(count: waitingForApproval) : nil,
                             marker.accessibilityPhrase,
                             secondary].compactMap { $0 }.joined(separator: ". "))
    }

    /// A fixed 8 pt slot that follows the row's height: a full-height bar is a new reply, a half-height
    /// one is activity. The colour is the primary label colour (white in dark mode, black in light);
    /// the height carries the meaning.
    private var markerSlot: some View {
        ZStack(alignment: .leading) {
            if case .bar(let extent, _) = marker {
                Capsule()
                    .fill(Color.primary)
                    .frame(width: 4)
                    .frame(maxHeight: .infinity)
                    .scaleEffect(x: 1, y: extent == .full ? 1 : 0.5, anchor: .center)
            }
        }
        .frame(width: 8)
        .frame(maxHeight: .infinity)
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
        ZStack {
            Circle()
                .fill(badgeColor.opacity(0.18))
                .frame(width: 40, height: 40)
            Image(systemName: badgeIcon)
                .font(.system(size: 18, weight: .medium))
                .foregroundStyle(badgeColor)
        }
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
        FocusListView()
            .environmentObject({
                let client = NetworkClient(host: "127.0.0.1", port: 47100)
                return DaemonStore(client: client)
            }())
    }
}
