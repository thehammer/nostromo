// Nostromo watchOS — NeedsYouSectionView.swift
//
// One host's part of the list: its one line when it has nothing waiting, has not been heard from or holds
// an approval the list can't show, then its rows. Red is a filled red mark, amber an outlined orange one,
// so colour is never the only signal.

import SwiftUI
import NostromoKit

struct NeedsYouSectionView: View {
    let section: WatchNeedsYou.Section

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                if section.level != .quiet { NeedsYouMark(level: section.level) }
                Text(section.line ?? section.host)
                    .font(section.line == nil ? .headline : .footnote)
            }
            if let lastKnown = section.lastKnownLabel {
                Text(lastKnown)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
            }
            ForEach(section.rows) { row in
                NeedsYouRowView(row: row)
            }
        }
    }
}

private struct NeedsYouRowView: View {
    let row: WatchNeedsYou.Row

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            NeedsYouMark(level: row.level, filled: row.shape == .filled)
            VStack(alignment: .leading, spacing: 2) {
                Text(row.label ?? "Hidden")
                    .font(.headline)
                    .privacySensitive()
                Text(row.host)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                if let why = row.why {
                    Text(why)
                        .font(.footnote)
                        .privacySensitive()
                }
                if let detail = row.detail {
                    Text(detail)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .privacySensitive()
                }
            }
        }
        .accessibilityElement(children: .combine)
    }
}

/// Filled for red, outlined for amber.
struct NeedsYouMark: View {
    private let level: NeedsYouState
    private let filled: Bool

    init(level: NeedsYouState, filled: Bool? = nil) {
        self.level = level
        self.filled = filled ?? (level == .red)
    }

    var body: some View {
        Image(systemName: filled ? "circle.fill" : "circle")
            .font(.caption2)
            .foregroundStyle(level == .red ? Color.red : Color.orange)
            .accessibilityLabel(level == .red ? "Urgent" : "Waiting")
    }
}
