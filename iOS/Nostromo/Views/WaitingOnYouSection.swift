// Nostromo iOS — WaitingOnYouSection.swift
//
// "Waiting on you": the first thing in the Queue tab, and a banner on the other tabs while it is not
// empty. Its rows are exactly what the app icon's badge counts (`WaitingList`). "You can answer here" rows
// open the decision card or the session's approval card; "Needs your Mac" rows say where to answer. An
// item leaves the moment it is answered anywhere; "Just answered" says how, for 10 minutes.

import SwiftUI
import NostromoKit

/// The sections that head the Queue tab's list. Put inside a `List`.
struct WaitingOnYouSection: View {
    @ObservedObject var push: PushModel
    @EnvironmentObject var store: DaemonStore
    @EnvironmentObject var session: AppSession

    var body: some View {
        // The clock moves "5 min ago" and "3 min left" without a frame from the primary.
        TimelineView(.periodic(from: .now, by: 30)) { context in
            let list = WaitingList.make(
                waiting: push.waiting, departed: push.departed,
                display: store.waitingDisplay(primaryName: HostNames.primary, primaryAddress: ConnectionSettings.lastAddress),
                now: context.date)
            if list.count > 0 || !list.ended.isEmpty {
                if !list.answerHere.isEmpty {
                    Section {
                        ForEach(list.answerHere) { row in answerRow(row, now: context.date) }
                    } header: { header("You can answer here", list.answerHere.count, isFirst: true) }
                }
                if !list.needsMac.isEmpty {
                    Section {
                        ForEach(list.needsMac) { row in rowLabel(row, now: context.date) }
                    } header: { header("Needs your Mac", list.needsMac.count, isFirst: list.answerHere.isEmpty) }
                }
                if !list.ended.isEmpty {
                    Section {
                        ForEach(list.ended) { item in endedRow(item) }
                    } header: { Text("Just answered") }
                }
            }
        }
    }

    private func header(_ title: String, _ count: Int, isFirst: Bool) -> some View {
        Text(isFirst ? "Waiting on you · \(title) \(count)" : "\(title) \(count)")
            .accessibilityLabel("\(title), \(count)")
            .accessibilityAddTraits(.isHeader)
    }

    @ViewBuilder
    private func answerRow(_ row: WaitingList.Row, now: Date) -> some View {
        Button {
            if row.kind == .decision, let requestId = row.requestId {
                session.openDecision(host: row.host, requestId: requestId)
            } else {
                let payload = PushPayload(item: row.itemRef, kind: .approval, host: row.host)
                Task { await session.routeApproval(payload) }
            }
        } label: { rowLabel(row, now: now) }
        .buttonStyle(.plain)
    }

    private func rowLabel(_ row: WaitingList.Row, now: Date) -> some View {
        let detail = [row.agent, row.age(now: now), row.timeLeft(now: now)].compactMap { $0 }.joined(separator: " · ")
        return VStack(alignment: .leading, spacing: 2) {
            Text(row.host).font(.caption2.weight(.semibold)).foregroundStyle(.secondary)
            Text(row.title).font(.body).lineLimit(2)
            if !detail.isEmpty { Text(detail).font(.caption).foregroundStyle(.secondary) }
            if let note = row.footnote { Text(note).font(.caption).foregroundStyle(.secondary) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    private func endedRow(_ item: WaitingList.Ended) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(item.host).font(.caption2.weight(.semibold)).foregroundStyle(.secondary)
            Text(item.title).font(.body).lineLimit(2)
            Text(item.how).font(.caption).foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .listRowBackground(push.highlighted == item.itemRef ? Color.accentColor.opacity(0.15) : nil)
        .accessibilityElement(children: .combine)
    }
}

/// "2 waiting on you", on the tabs that are not the Queue's. A tap shows the Queue tab.
struct WaitingBanner: View {
    let count: Int
    let show: () -> Void

    var body: some View {
        if let text = WaitingList.bannerText(count: count) {
            Button(action: show) {
                Label(text, systemImage: "tray.full")
                    .font(.footnote.weight(.semibold))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 6)
                    .background(Color.orange.opacity(0.18))
            }
            .buttonStyle(.plain)
            .accessibilityHint("Shows the Queue tab")
        }
    }
}
