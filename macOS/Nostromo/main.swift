import AppKit

// Backstop: a write to a closed pipe/socket must never end the app (SocketSafety guards each raw socket).
signal(SIGPIPE, SIG_IGN)

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let delegate = AppDelegate()
app.delegate = delegate
app.run()
