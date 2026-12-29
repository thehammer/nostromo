// Nostromo watchOS complication and Smart Stack widget.
//
// One question: does anything need me, and how badly? It reads the watch app's `summary.json` (a count, a
// state and a time) and nothing else, so no name can appear on a face. Kit's `ComplicationState` decides what
// is shown; the timeline carries the instants at which it goes stale and then unknown, so both happen without
// the app running. Tapping opens the app. It changes nothing.

import SwiftUI
import WidgetKit
import NostromoKit

@main
struct NostromoWatchWidgetBundle: WidgetBundle {
    var body: some Widget {
        NeedsYouWidget()
    }
}

struct NeedsYouWidget: Widget {
    var body: some WidgetConfiguration {
        StaticConfiguration(kind: ComplicationState.widgetKind, provider: NeedsYouProvider()) { entry in
            NeedsYouEntryView(state: entry.state)
                .containerBackground(.clear, for: .widget)
                .widgetURL(URL(string: "nostromo-watch://needs-you"))
        }
        .configurationDisplayName("Needs you")
        .description("How many things need you.")
        .supportedFamilies([.accessoryCircular, .accessoryCorner, .accessoryInline, .accessoryRectangular])
    }
}

struct NeedsYouEntry: TimelineEntry {
    let date: Date
    let state: ComplicationState

    var relevance: TimelineEntryRelevance? { TimelineEntryRelevance(score: state.relevance) }
}

struct NeedsYouProvider: TimelineProvider {
    func placeholder(in context: Context) -> NeedsYouEntry {
        NeedsYouEntry(date: Date(), state: .unknown)
    }

    func getSnapshot(in context: Context, completion: @escaping (NeedsYouEntry) -> Void) {
        let now = Date()
        completion(NeedsYouEntry(date: now, state: ComplicationState.make(summary(), now: now)))
    }

    func getTimeline(in context: Context, completion: @escaping (Timeline<NeedsYouEntry>) -> Void) {
        let entries = ComplicationState.timeline(summary(), now: Date())
            .map { NeedsYouEntry(date: $0.date, state: $0.state) }
        // Ask again at the next instant, which also picks up anything written since without a reload.
        let policy: TimelineReloadPolicy = entries.count > 1 ? .after(entries[1].date) : .never
        completion(Timeline(entries: entries, policy: policy))
    }

    private func summary() -> WidgetSummary? {
        FileManager.default
            .containerURL(forSecurityApplicationGroupIdentifier: WidgetSummary.watchAppGroup)
            .flatMap { WidgetSummary.read(from: $0) }
    }
}
