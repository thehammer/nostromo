// Nostromo iOS — MergedQueueList.swift
//
// The Queue tab over the WebSocket transport: one merged list across Macs (Q8, PRD AC52, AC53).
// Grouped by state like the Mac's Mother pane (Needs you first); see QueueStateGroups.
// Every row carries its Mac's name only when the list holds rows from more than one Mac, or while
// the scope is a group of Macs (All, Work, Personal). It is
// read-only: no cancel, retry, answer or approve control (B10). A work host's row is a fixed phrase;
// tapping it opens a card that says where the details are. No Mac's sessions are listed here (the
// Sessions tab lists them). A satellite's held decision is a row that
// says to answer it on the Mac. An approval row (the primary's too) names its focus and opens that
// focus's chat (work host: the card); the phone still answers nothing. A Mac that is not connected shows its last-known rows
// dimmed, with when it was last seen.

import SwiftUI
import NostromoKit

struct MergedQueueList: View {
    @EnvironmentObject var session: AppSession

    var body: some View {
        // The "Waiting on you" section is observed through its own model, so the dedupe against it re-renders
        // when `push.waiting` changes (`AppSession` does not publish that).
        if let push = session.push {
            ObservingQueue(push: push)
        } else {
            MergedQueueContent(waiting: nil, departed: nil)
        }
    }

    private struct ObservingQueue: View {
        @ObservedObject var push: PushModel

        var body: some View { MergedQueueContent(waiting: push.waiting, departed: push.departed) }
    }
}

/// `waiting` and `departed` are what "Waiting on you" shows (`nil`: no push model), so the rows here leave
/// those items out.
private struct MergedQueueContent: View {
    @EnvironmentObject var store: DaemonStore
    @EnvironmentObject var session: AppSession
    let waiting: [PushWaitingItemWire]?
    let departed: [PushDepartedItem]?

    var body: some View {
        // Sessions of every Mac are the Sessions tab's; this list is jobs, approvals and decisions.
        let rows = store.queueTabRows(primaryName: HostNames.primary, waiting: waiting, departed: departed)
        content(rows)
            .toolbar { ToolbarItem(placement: .topBarLeading) { HostScopePicker() } }
            // A row with no host is the primary's own.
            .reportsScreen(.list(hosts: Set(rows.compactMap(\.host)), includesPrimary: rows.contains { $0.host == nil }))
    }

    @ViewBuilder
    private func content(_ rows: [MergedQueueRow]) -> some View {
        if rows.isEmpty && !(session.push?.waiting.isEmpty == false || session.push?.departed.isEmpty == false) {
            VStack(spacing: 12) {
                Image(systemName: "tray").font(.system(size: 48)).foregroundStyle(.secondary)
                Text("No jobs").font(.title3.weight(.semibold))
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            List {
                if let push = session.push { WaitingOnYouSection(push: push) }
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

    @ViewBuilder
    private func rowLink(_ row: MergedQueueRow) -> some View {
        if row.isMetadataOnly, let host = row.host {
            NavigationLink { WorkHostCardView(row: row, host: host) } label: { label(row) }
        } else if let job = row.job {
            NavigationLink { MotherJobDetailView(job: job, host: row.host) } label: { label(row) }
        } else if row.kind == .approval, let tag = row.tag {
            if isBuiltInFocus(tag: tag, agentName: row.host == nil ? store.focuses[tag]?.agentName ?? "" : "") {
                label(row)
            } else if row.host != nil || store.focuses[tag] != nil {
                NavigationLink { FocusScreen(host: row.host, tag: tag, label: row.text, arrival: .queueRow) } label: { label(row) }
            } else {
                label(row)
            }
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
