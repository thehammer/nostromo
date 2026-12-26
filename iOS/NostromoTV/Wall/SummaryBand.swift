// The top of the wall: one large pill with one sentence, and beside it, small, when the wall last heard
// and which satellites are offline.

import NostromoKit
import SwiftUI

struct SummaryBand: View {
    let screen: TvWallScreen

    var body: some View {
        HStack(alignment: .top, spacing: 48) {
            VStack(alignment: .leading, spacing: 16) {
                Text(screen.summary.sentence)
                    .font(TvTheme.font(TvWallMetrics.summarySentenceSize, .bold))
                    .foregroundStyle(TvTheme.onTone(screen.summary.tone))
                    .lineLimit(2)
                    .padding(.horizontal, 48)
                    .padding(.vertical, 20)
                    .background(Capsule().fill(TvTheme.tone(screen.summary.tone)))
                if let secondary = screen.summary.secondary {
                    Text(secondary)
                        .font(TvTheme.font(TvWallMetrics.summarySecondarySize, .semibold))
                        .foregroundStyle(TvTheme.textPrimary)
                        .padding(.leading, 48)
                }
            }
            Spacer(minLength: 0)
            VStack(alignment: .trailing, spacing: 10) {
                if let updated = screen.updated {
                    Text(updated.text)
                        .font(TvTheme.font(TvWallMetrics.fineSize, .medium))
                        .foregroundStyle(updated.isStale ? TvTheme.textStale : TvTheme.textSecondary)
                }
                ForEach(screen.offlineChips, id: \.self) { chip in
                    Text(chip)
                        .font(TvTheme.font(TvWallMetrics.fineSize))
                        .foregroundStyle(TvTheme.textSecondary)
                        .padding(.horizontal, 16)
                        .padding(.vertical, 6)
                        .background(Capsule().fill(TvTheme.card))
                }
            }
        }
    }
}
