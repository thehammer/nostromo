// Settings: who this TV is paired with, "Keep the TV awake", and "Unpair this Apple TV".

import NostromoKit
import SwiftUI

struct TvSettingsView: View {
    @ObservedObject var session: TvPairedSession
    let primaryName: String

    var body: some View {
        VStack(spacing: 40) {
            Text("Paired with \(primaryName)").font(.system(size: 56, weight: .semibold))
            KeepAwakeToggle()
            Button(TvPairingCopy.unpair) { Task { await session.unpair() } }.font(.system(size: 44))
            if session.unpairFailed {
                Text(TvPairingCopy.unreachable).font(.system(size: 36)).foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color.black.ignoresSafeArea())
    }
}
