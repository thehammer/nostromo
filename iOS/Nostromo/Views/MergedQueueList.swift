// Nostromo iOS — MergedQueueList.swift
//
// The Queue tab over the WebSocket transport: one merged list across Macs (Q8, PRD AC52, AC53).
// Grouped by state like the Mac's Mother pane (Needs you first); see QueueStateGroups.
// Every row carries its Mac's name only when the list holds rows from more than one Mac, or while
// the scope is a group of Macs (All, Work, Personal). It is
// read-only: no cancel, retry, answer or approve control (B10). A work host's row is a fixed phrase;
// tapping it opens a card that says where the details are. The list holds Mother jobs and Perri's open
// decisions (tapping one opens its card in the Perri tab, where it is answered): no Mac's sessions, and no
// session's decision or approval (the Sessions tab shows who needs the operator). A Mac
// that is not connected shows its last-known rows dimmed, with when it was last seen.

import SwiftUI
import NostromoKit

struct MergedQueueList: View {
    @EnvironmentObject var store: DaemonStore
    @EnvironmentObject var session: AppSession

    var body: some View {
        let _ = DiagProbe.render(.queueList)
        // Sessions of every Mac, and their decisions and approvals, are the Sessions tab's; this list is jobs
        // and Perri's decisions.
        let rows = TabBadges.queueTabRows(store.mergedQueue(primaryName: HostNames.primary, includeSessions: false))
        content(rows)
            .toolbar { ToolbarItem(placement: .topBarLeading) { HostScopePicker() } }
            // A row with no host is the primary's own.
            .reportsScreen(.list(hosts: Set(rows.compactMap(\.host)), includesPrimary: rows.contains { $0.host == nil }))
    }

    @ViewBuilder
    private func content(_ rows: [MergedQueueRow]) -> some View {
        let queueWaiting = session.push.map {
            WaitingList.hasContent(home: .queue, waiting: $0.waiting, departed: $0.departed, now: Date())
        } ?? false
        if rows.isEmpty && !queueWaiting {
            VStack(spacing: 12) {
                Image(systemName: "tray").font(.system(size: 48)).foregroundStyle(.secondary)
                Text("No jobs").font(.title3.weight(.semibold))
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            // The clock lives outside the List: a TimelineView inside one is a row, blank when empty.
            TimelineView(.periodic(from: .now, by: 30)) { context in
                List {
                    if let push = session.push { WaitingOnYouSection(push: push, now: context.date) }
                    // The Mac's Mother pane order, condensed: Needs you, then one section per state.
                    ForEach(QueueStateGroups.groups(from: rows)) { group in
                        Section {
                            ForEach(group.rows) { row in rowLink(row) }
                        } header: {
                            Text("\(group.title) \(group.count)")
                                .accessibilityLabel("\(group.title), \(group.count)")
                                .accessibilityAddTraits(.isHeader)
                        }
                    }
                }
                .listStyle(.insetGrouped)
                .frame(maxWidth: 720)
                .frame(maxWidth: .infinity)
            }
        }
    }

    @ViewBuilder
    private func rowLink(_ row: MergedQueueRow) -> some View {
        if row.isMetadataOnly, let host = row.host {
            NavigationLink { WorkHostCardView(row: row, host: host) } label: { label(row) }
        } else if let decision = row.perriDecisionId, let host = row.host {
            Button { session.perriDecisionRequested = DecisionRef(host: host, requestId: decision) } label: {
                label(row).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
        } else if let job = row.job {
            NavigationLink { MotherJobDetailView(job: job, host: row.host) } label: { label(row) }
        } else {
            label(row)
        }
    }

    private func label(_ row: MergedQueueRow) -> some View {
        let look = QueueStateGroups.presentation(for: row)
        return HStack(alignment: .top, spacing: 10) {
            Image(systemName: look.symbol)
                .foregroundStyle(Self.color(look.colorRole))
                .frame(width: 22)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                if let badge = row.hostBadge {
                    Text(badge).font(.caption2.weight(.semibold)).foregroundStyle(.secondary)
                }
                Text(row.text).font(.body).lineLimit(2)
                if let line = look.statusLine {
                    Text(line).font(.caption).foregroundStyle(.secondary).lineLimit(2)
                }
                LastKnownCaption(text: row.lastKnownLabel)
            }
            if look.showsActivity {
                Spacer(minLength: 4)
                ProgressView().controlSize(.small).accessibilityHidden(true)
            }
        }
        .opacity(row.isLastKnown ? 0.55 : 1)
        .accessibilityElement(children: .combine)
        .accessibilityLabel(Self.spoken(row, look))
    }

    private static func color(_ role: QueueColorRole) -> Color {
        switch role {
        case .attention: return .orange
        case .active:    return .blue
        case .waiting:   return .gray
        case .success:   return .green
        case .failure:   return .red
        case .neutral:   return .secondary
        }
    }

    /// State first, so VoiceOver says it for every row whatever its colour.
    private static func spoken(_ row: MergedQueueRow, _ look: QueueRowPresentation) -> String {
        [look.stateLabel, row.hostBadge, row.text, look.statusLine, row.lastKnownLabel]
            .compactMap { $0 }.joined(separator: ". ")
    }
}

/// What a work host's row opens: the metadata it has, and where the rest stays (never a blank screen
/// or a spinner, and no request for content).
struct WorkHostCardView: View {
    let row: MergedQueueRow
    let host: String

    var body: some View {
        VStack(spacing: 16) {
            Text(row.text).font(.title3.weight(.semibold)).multilineTextAlignment(.center)
            Text(ReasonPhrases.detailsStayOn(host)).foregroundStyle(.secondary)
        }
        .padding()
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .navigationTitle(host)
        .navigationBarTitleDisplayMode(.inline)
    }
}
