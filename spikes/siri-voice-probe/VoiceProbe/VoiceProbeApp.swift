// Voice Probe: a throwaway app that tests what Siri and the Keychain allow on a locked phone.
// It has no network code and shares nothing with any other app.

import SwiftUI

@main
struct VoiceProbeApp: App {
    init() {
        VoiceProbeShortcuts.updateAppShortcutParameters()
    }

    var body: some Scene {
        WindowGroup { MainView() }
    }
}
