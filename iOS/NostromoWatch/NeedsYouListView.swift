// Nostromo watchOS — NeedsYouListView.swift
//
// Paired: the number on the phone's app-icon badge, how current it is ("as of <time>", "iPhone not
// reachable", "Can't reach Nostromo"), then what needs you, grouped by host. Read-only: nothing here
// sends anything. With private content hidden by the system, names and reasons are redacted; counts stay.
// Removed: the primary no longer knows this watch; its token is gone.

import SwiftUI
import NostromoKit

struct NeedsYouListView: View {
    @EnvironmentObject var model: WatchAppModel
    @ObservedObject var pairing: WatchPairingModel

    var body: some View {
        Group {
            switch pairing.state {
            case .paired:
                if let list = model.list, let transport = model.transport {
                    PairedListView(list: list, transport: transport)
                }
            case .removed:
                ScrollView {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(WatchPairingCopy.removed)
                            .font(.headline)
                        Button(WatchPairingCopy.pairWithPhone) { pairing.acknowledgeRemoved() }
                    }
                }
            default:
                EmptyView()
            }
        }
        .navigationTitle("Nostromo")
    }
}

private struct PairedListView: View {
    @EnvironmentObject var model: WatchAppModel
    @ObservedObject var list: WatchListModel
    @ObservedObject var transport: WatchRelayTransport
    @Environment(\.redactionReasons) private var redactionReasons

    var body: some View {
        // Redrawn on a timer: a list goes stale without anything changing.
        TimelineView(.periodic(from: .now, by: 15)) { context in
            let needs = list.needsYou(redacted: redactionReasons.contains(.privacy), now: context.date)
            let freshness = WatchFreshness.make(lastSuccess: transport.lastSuccess,
                                                phoneReachable: model.phoneReachable,
                                                status: transport.status, now: context.date)
            ScrollViewReader { proxy in
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        if let needs { CountView(needs: needs) }
                        FreshnessView(freshness: freshness)
                        if let needs {
                            ForEach(needs.sections) { section in
                                NeedsYouSectionView(section: section)
                                    .id(section.id)
                            }
                            if let more = needs.more {
                                Label(more, systemImage: "iphone")
                                    .font(.footnote)
                            }
                        } else if freshness.problem == nil {
                            ProgressView()
                                .frame(maxWidth: .infinity)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .onAppear { scroll(to: needs, with: proxy) }
                .onChange(of: model.scrollHost) { scroll(to: needs, with: proxy) }
                .onChange(of: needs?.sections.map(\.id)) { scroll(to: needs, with: proxy) }
            }
        }
    }

    /// Brings a tapped notification's host into view. A host not listed yet is waited for until a
    /// current snapshot says it isn't there.
    private func scroll(to needs: WatchNeedsYou?, with proxy: ScrollViewProxy) {
        guard let host = model.scrollHost, let needs else { return }
        if let id = needs.sectionID(forHost: host) {
            proxy.scrollTo(id, anchor: .top)
        } else if transport.status != .fresh {
            return
        }
        model.scrollHost = nil
    }
}

/// The badge's number with the colour and shape of the whole list; a mark with no number when there is
/// nothing to count.
private struct CountView: View {
    let needs: WatchNeedsYou

    var body: some View {
        if needs.state == .red || needs.state == .amber || needs.countText != nil {
            HStack(spacing: 6) {
                NeedsYouMark(level: needs.state)
                if let count = needs.countText {
                    Text(count)
                        .font(.title2)
                }
            }
        }
    }
}

private struct FreshnessView: View {
    let freshness: WatchFreshness

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let asOf = freshness.asOf {
                // A time alone would pass an old day's list off as today's.
                let day: Date.FormatStyle.DateStyle = Calendar.current.isDateInToday(asOf) ? .omitted : .abbreviated
                Text("as of \(asOf.formatted(date: day, time: .shortened))")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            if let problem = freshness.problem {
                Label(problem, systemImage: "exclamationmark.triangle")
                    .font(.footnote)
                    .foregroundStyle(.orange)
            }
        }
    }
}
