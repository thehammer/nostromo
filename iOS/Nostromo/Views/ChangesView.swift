// Nostromo iOS — ChangesView.swift
//
// The Changes tab: the operator's open PRs from every Mac, read only. Words, groups and order are the
// Kit's (`ChangesPresentation`). The only things to press are a PR, which opens on GitHub, and its
// owner, which opens that session's chat. Titles are never logged.

import SwiftUI
import NostromoKit

struct ChangesView: View {
    @EnvironmentObject var store: DaemonStore
    @Environment(\.openURL) private var openURL
    let openOwner: (ChangesOwnerTarget) -> Void
    @State private var goneMessage: String?

    var body: some View {
        // The clock wraps the List: inside it, a TimelineView is a row of its own.
        TimelineView(.periodic(from: .now, by: 5)) { _ in
            list(store.changesScreen(primaryName: HostNames.primary, now: Date(), timeZone: .current))
        }
        .refreshable { store.refreshChanges() }
        .alert(goneMessage ?? "", isPresented: Binding(
            get: { goneMessage != nil },
            set: { if !$0 { goneMessage = nil } }
        )) {
            Button("OK", role: .cancel) {}
        }
        .appCover(goneMessage != nil)
    }

    private func list(_ screen: ChangesScreenModel) -> some View {
        List {
            if screen.checkedLine != nil || !screen.notes.isEmpty {
                Section {
                    if let line = screen.checkedLine { Text(line) }
                    ForEach(screen.notes, id: \.self) { Text($0) }
                }
                .font(.footnote)
                .foregroundStyle(.secondary)
            }
            if let empty = screen.empty {
                Section { Text(empty.message).foregroundStyle(.secondary) }
            }
            ForEach(screen.groups) { group in
                Section {
                    ForEach(group.rows) { model in
                        ChangesRowView(model: model, openPR: { open(model) }, openOwner: { tapOwner($0) })
                    }
                } header: {
                    Text("\(group.title) · \(group.countText)")
                        .accessibilityLabel(group.accessibilityLabel)
                        .accessibilityAddTraits(.isHeader)
                }
            }
        }
    }

    private func open(_ model: ChangesRowModel) {
        if let url = model.url { openURL(url) }
    }

    private func tapOwner(_ target: ChangesOwnerTarget) {
        switch store.changesOwnerTap(target) {
        case .open: openOwner(target)
        case .gone(let message): goneMessage = message
        }
    }
}

// MARK: - Row

private struct ChangesRowView: View {
    let model: ChangesRowModel
    let openPR: () -> Void
    let openOwner: (ChangesOwnerTarget) -> Void

    private var row: AuthoredPrRowModel { model.row }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button(action: openPR) {
                summary
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            owner
        }
        // One sentence for VoiceOver; opening the chat is its own action.
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(model.accessibilityLabel)
        .accessibilityAddTraits(model.url == nil ? [] : .isLink)
        .accessibilityAction { openPR() }
        .accessibilityActions {
            if let target = model.ownerTarget {
                Button("Open chat with \(target.name)") { openOwner(target) }
            }
        }
    }

    private var summary: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("\(row.repoChip) \(row.numberText)")
                .font(.caption.monospacedDigit())
                .foregroundStyle(.secondary)
            Text(row.title)
                .font(.body)
            Text("\(row.statusGlyph) \(row.statusWord)")
                .font(.subheadline.weight(.semibold))
                .foregroundStyle(statusColor)
            Group {
                Text(row.checksLine)
                Text(row.reviewLine)
                if row.isDraft { Text("Draft") }
                if let badge = row.perriBadge {
                    Text(badge.text).opacity(badge.isMuted ? 0.6 : 1)
                }
                if let badge = row.conflictsBadge {
                    Text(badge.text).foregroundStyle(.red)
                }
                if let queue = model.queueText { Text(queue) }
                if let lastKnown = model.lastKnownText { Text(lastKnown) }
            }
            .font(.footnote)
            .foregroundStyle(.secondary)
        }
    }

    @ViewBuilder private var owner: some View {
        if let target = model.ownerTarget {
            Button {
                openOwner(target)
            } label: {
                Label(model.ownerText, systemImage: "bubble.left")
                    .font(.footnote)
                    .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.borderless)
        } else {
            Text(model.ownerText)
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
    }

    private var statusColor: Color {
        switch row.statusKind {
        case .passing: return .green
        case .failing: return .red
        case .pending: return .orange
        case .merged: return .purple
        case .none, .closed: return .secondary
        }
    }
}
