import AppKit

/// Nostromo ▸ Uninstall Nostromo…: confirm, stop the bundled daemon, then say how to remove the app.
enum UninstallCommand {
    @MainActor
    static func run(uninstaller: DaemonUninstaller = .live()) {
        let confirm = NSAlert()
        confirm.messageText = "Uninstall Nostromo?"
        confirm.informativeText = "This stops Nostromo's daemon and stops it starting at login. Your settings and paired devices are kept."
        confirm.addButton(withTitle: "Uninstall")
        confirm.addButton(withTitle: "Cancel")
        guard confirm.runModal() == .alertFirstButtonReturn else { return }
        Task { @MainActor in
            let outcome = await uninstaller.run()
            let done = NSAlert()
            switch outcome {
            case .done:
                done.messageText = "Nostromo's daemon is stopped"
                done.informativeText = "Drag Nostromo to the Bin to finish, or run `brew uninstall --cask nostromo`."
            case .stillRunning:
                done.messageText = "Nostromo's daemon is still stopping"
                done.informativeText = "It did not exit in time. Quit Nostromo and choose Uninstall Nostromo\u{2026} again."
            case .failed(let message):
                done.messageText = "Could not uninstall Nostromo"
                done.informativeText = message
            }
            done.runModal()
        }
    }
}
