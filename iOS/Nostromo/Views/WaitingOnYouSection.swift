// Nostromo iOS — WaitingOnYouSection.swift
//
// "Waiting on you": the first thing in the Queue tab (Mother and generic items), and a banner on the other tabs while
// anything waits. Its rows are exactly what the app icon's badge counts (`WaitingList`). "You can answer here" rows
// open the decision card or the session's approval card (on the Sessions tab); "Needs your Mac" rows say where to answer. An
// item leaves the moment it is answered anywhere; "Just answered" says how, for 10 minutes.

import SwiftUI
import NostromoKit

/// The sections that head the Queue tab's list. Put inside a `List`, which the caller wraps in a
/// `TimelineView` and passes `now` from: a `TimelineView` placed inside a `List` is a row of its own and draws
/// an empty card when it has nothing to show. Here nothing is emitted while the list is empty.
/// The Queue tab takes the `.queue` home (Mother and generic items); a session's decision or approval is the Sessions tab's, a review the Perri tab's.
struct WaitingOnYouSection: View {
    @ObservedObject var push: PushModel
    var home: TabBadges.Home = .queue
    /// The clock, from the caller's `TimelineView`: moves "5 min ago" and "3 min left" and expires "Just answered".
    let now: Date
    @EnvironmentObject var store: DaemonStore
    @EnvironmentObject var session: AppSession

    var body: some View {
        let _ = DiagProbe.render(.waitingList)
        let list = WaitingList.make(
            waiting: push.waiting, departed: push.departed,
            display: store.waitingDisplay(primaryName: HostNames.primary, primaryAddress: ConnectionSettings.lastAddress),
            home: home, now: now)
        if !list.isEmpty {
            if !list.answerHere.isEmpty {
                Section {
                    ForEach(list.answerHere) { row in answerRow(row, now: now).listRowBackground(mark(row.itemRef)) }
                } header: { header("You can answer here", list.answerHere.count, isFirst: true) }
            }
            if !list.needsMac.isEmpty {
                Section {
                    ForEach(list.needsMac) { row in rowLabel(row, now: now).listRowBackground(mark(row.itemRef)) }
                } header: { header("Needs your Mac", list.needsMac.count, isFirst: list.answerHere.isEmpty) }
            }
            if !list.ended.isEmpty {
                Section {
                    ForEach(list.ended) { item in endedRow(item) }
                } header: { Text("Just answered") }
            }
        }
    }

    /// The tint of the row a tapped notification named, live or ended.
    private func mark(_ itemRef: String) -> Color? {
        push.highlighted == itemRef ? Color.accentColor.opacity(0.15) : nil
    }

    private func header(_ title: String, _ count: Int, isFirst: Bool) -> some View {
        Text(isFirst ? "Waiting on you · \(title) \(count)" : "\(title) \(count)")
            .accessibilityLabel("\(title), \(count)")
            .accessibilityAddTraits(.isHeader)
    }

    @ViewBuilder
    private func answerRow(_ row: WaitingList.Row, now: Date) -> some View {
        Button {
            switch row.target {
            case .decision(let host, let requestId):
                session.openDecision(host: host, requestId: requestId)
            case .approval:
                let payload = PushPayload(item: row.itemRef, kind: .approval, host: row.host)
                Task { await session.routeApproval(payload) }
            case .nothing:
                break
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
        .listRowBackground(mark(item.itemRef))
        .accessibilityElement(children: .combine)
    }
}

/// "2 waiting on you", on every tab but the one a tap opens: the first home with something waiting
/// (Sessions, then Queue, then Perri).
struct WaitingBanner: View {
    let count: Int
    let destinationName: String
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
            .accessibilityHint("Shows the \(destinationName) tab")
        }
    }
}
