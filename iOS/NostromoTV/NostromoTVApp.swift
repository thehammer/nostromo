// The Apple TV app: a read-only wall. This first build is an empty shell (TA1): one screen that says it is not
// paired yet. Pairing, the wall and any network code come in later jobs. The TV never holds an Act key, never
// registers for push and never sends a state-changing verb: NostromoKit does not compile those for tvOS
// (`TvOSSurfaceTests`).

import SwiftUI

@main
struct NostromoTVApp: App {
    var body: some Scene {
        WindowGroup {
            NotPairedView()
                .preferredColorScheme(.dark)
        }
    }
}

struct NotPairedView: View {
    var body: some View {
        VStack(spacing: 24) {
            Text("Nostromo")
                .font(.system(size: 76, weight: .bold))
            Text("Not paired yet")
                .font(.system(size: 76))
                .foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color.black.ignoresSafeArea())
    }
}
