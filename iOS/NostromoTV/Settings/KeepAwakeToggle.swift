// "Keep the TV awake": on by default (D8). A preference, not content: the one thing the wall stores.

import NostromoKit
import SwiftUI

struct KeepAwakeToggle: View {
    @AppStorage(TvKeepAwakeSetting.key) private var isOn = true

    var body: some View {
        Toggle("Keep the TV awake", isOn: $isOn)
            .font(.system(size: TvWallMetrics.tileNameSize))
    }
}
