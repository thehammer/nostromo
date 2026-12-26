// One host: its name, dot and connection, then either its counts in words or its tiles in the fixed sections.
// What does not fit becomes "+N more". An offline satellite keeps its column, greyed, and says since when.

import NostromoKit
import SwiftUI

struct HostColumn: View {
    let host: TvHostView
    /// How many rows of tiles (and the "+N more" label) the column's height allows.
    let capacity: Int

    static let tileRowHeight: CGFloat = 92
    private static let spacing: CGFloat = 12

    /// Rows that fit in `height` once the header and the section titles are taken off.
    static func capacity(forHeight height: CGFloat) -> Int {
        let chrome: CGFloat = 150 + 3 * 44 + 2 * 44
        return max(Int((height - chrome) / (tileRowHeight + spacing)), 1)
    }

    var body: some View {
        let layout = host.fitted(capacity: capacity)
        VStack(alignment: .leading, spacing: Self.spacing) {
            header
            if let counts = host.countsLine {
                Text(counts)
                    .font(TvTheme.font(TvWallMetrics.bodySize))
                    .foregroundStyle(TvTheme.textPrimary)
            }
            ForEach(layout.sections, id: \.title) { section in
                Text(section.title)
                    .font(TvTheme.font(TvWallMetrics.fineSize, .semibold))
                    .foregroundStyle(TvTheme.textSecondary)
                    .padding(.top, 8)
                ForEach(section.tiles) { TileView(tile: $0) }
            }
            if let more = layout.moreLabel {
                Text(more)
                    .font(TvTheme.font(TvWallMetrics.bodySize, .semibold))
                    .foregroundStyle(TvTheme.textSecondary)
            }
            if let unnamed = host.unnamedLine {
                Text(unnamed)
                    .font(TvTheme.font(TvWallMetrics.fineSize))
                    .foregroundStyle(TvTheme.textSecondary)
            }
            if let idle = host.idleLine {
                Text(idle)
                    .font(TvTheme.font(TvWallMetrics.bodySize))
                    .foregroundStyle(TvTheme.textSecondary)
            }
            Spacer(minLength: 0)
        }
        .frame(maxWidth: .infinity, alignment: .topLeading)
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 14) {
                Circle().fill(TvTheme.tone(host.dot)).frame(width: 30, height: 30)
                Text(host.name)
                    .font(TvTheme.font(TvWallMetrics.hostNameSize, .bold))
                    .foregroundStyle(host.isOffline ? TvTheme.textSecondary : TvTheme.textPrimary)
                    .lineLimit(1)
            }
            Text(host.connection)
                .font(TvTheme.font(TvWallMetrics.fineSize))
                .foregroundStyle(TvTheme.textSecondary)
        }
    }
}
