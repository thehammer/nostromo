// "This Apple TV is no longer paired": the server revoked it, or no longer knows it.

import NostromoKit
import SwiftUI

struct NotPairedView: View {
    let onPairAgain: () -> Void

    var body: some View {
        VStack(spacing: 40) {
            Text(TvPairingCopy.noLongerPaired)
                .font(.system(size: 64, weight: .bold)).multilineTextAlignment(.center)
            Button(TvPairingCopy.pairAgain, action: onPairAgain).font(.system(size: 44))
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color.black.ignoresSafeArea())
    }
}
