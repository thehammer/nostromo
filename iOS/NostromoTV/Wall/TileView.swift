// One session: its name, a state word and the time in that state. Greyed (never coloured) when the wall is stale.

import NostromoKit
import SwiftUI

struct TileView: View {
    let tile: TvTileView

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(tile.name)
                .font(TvTheme.font(TvWallMetrics.tileNameSize, .semibold))
                .foregroundStyle(tile.tone == .grey ? TvTheme.textSecondary : TvTheme.textPrimary)
                .lineLimit(1)
            HStack(spacing: 12) {
                Text(tile.stateWord)
                    .font(TvTheme.font(TvWallMetrics.fineSize, .semibold))
                    .foregroundStyle(TvTheme.tone(tile.tone))
                if let duration = tile.duration {
                    Text(duration)
                        .font(TvTheme.font(TvWallMetrics.fineSize))
                        .foregroundStyle(TvTheme.textSecondary)
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 20)
        .padding(.vertical, 12)
        .frame(height: HostColumn.tileRowHeight)
        .background(RoundedRectangle(cornerRadius: 16).fill(TvTheme.card))
    }
}
