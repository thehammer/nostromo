import Darwin

/// Guards for the app's raw (`Darwin.socket`/`accept`) sockets.
///
/// A `write()` to a socket whose peer has closed raises SIGPIPE, and SIGPIPE's default action ends
/// the app at once with no crash report. `SO_NOSIGPIPE` makes that `write()` return -1 with EPIPE
/// instead, which every write loop already treats as an ordinary error. Every raw socket the app
/// creates or accepts must go through `disableSigPipe`; `main.swift` also ignores SIGPIPE
/// process-wide, but only as a backstop. `SigPipePolicyTests` enforces both.
enum SocketSafety {
    /// Sets `SO_NOSIGPIPE` on `fd`. Returns whether the option was applied.
    @discardableResult
    static func disableSigPipe(_ fd: Int32) -> Bool {
        var on: Int32 = 1
        return setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, socklen_t(MemoryLayout<Int32>.size)) == 0
    }
}
