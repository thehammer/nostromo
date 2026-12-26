// Mother at the foot of the wall: "2 running · 1 awaiting · 1 failed" and, for hosts shown by name, the jobs.

import NostromoKit
import SwiftUI

struct MotherBand: View {
    let mother: TvMotherView

    /// Jobs shown on the wall; the rest are in the count.
    private static let jobLimit = 3

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(mother.summary)
                .font(TvTheme.font(TvWallMetrics.bodySize, .semibold))
                .foregroundStyle(TvTheme.tone(mother.tone))
            ForEach(mother.jobs.prefix(Self.jobLimit)) { job in
                Text([job.name, job.statusLine].compactMap { $0 }.joined(separator: " \u{00B7} "))
                    .font(TvTheme.font(TvWallMetrics.fineSize))
                    .foregroundStyle(TvTheme.textSecondary)
                    .lineLimit(1)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
