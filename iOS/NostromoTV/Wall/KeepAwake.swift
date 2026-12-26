// Applies "Keep the TV awake" to the system: the idle timer is off only while the wall is in front and the
// setting is on (the rule itself is `TvKeepAwake`, pinned by tests). This is the one place the app touches it.

import NostromoKit
import UIKit

enum KeepAwake {
    @MainActor
    static func apply(settingOn: Bool, inFront: Bool) {
        UIApplication.shared.isIdleTimerDisabled = TvKeepAwake.idleTimerDisabled(settingOn: settingOn, inFront: inFront)
    }
}
