import XCTest
import Foundation
import Darwin

// A write to a closed socket must come back as EPIPE, never as a process-ending SIGPIPE.
// SocketSafety.disableSigPipe is the per-socket guard; main.swift's signal(SIGPIPE, SIG_IGN) is the backstop.

final class SigPipeGuardTests: XCTestCase {

    func testSocketWithSigPipeDisabledReportsEPIPEInsteadOfKillingTheProcess() {
        var fds: [Int32] = [-1, -1]
        XCTAssertEqual(socketpair(AF_UNIX, SOCK_STREAM, 0, &fds), 0, "socketpair failed")
        guard fds[0] >= 0, fds[1] >= 0 else { return }
        var peerOpen = true
        defer {
            close(fds[0])
            if peerOpen { close(fds[1]) }
        }

        XCTAssertTrue(SocketSafety.disableSigPipe(fds[0]), "the helper must report success on a valid socket")

        var value: Int32 = 0
        var length = socklen_t(MemoryLayout<Int32>.size)
        let rc = getsockopt(fds[0], SOL_SOCKET, SO_NOSIGPIPE, &value, &length)
        // Without the option set, the write below would raise SIGPIPE and kill the test host: bail out first.
        XCTAssertEqual(rc, 0, "getsockopt(SO_NOSIGPIPE) failed")
        XCTAssertNotEqual(value, 0, "SO_NOSIGPIPE must be set before any write")
        guard rc == 0, value != 0 else { return }

        close(fds[1])
        peerOpen = false
        let byte: [UInt8] = [0x2A]
        let written = write(fds[0], byte, 1)
        let err = errno
        XCTAssertEqual(written, -1, "writing to a socket whose peer closed must fail")
        XCTAssertEqual(err, EPIPE)
    }

    func testDisablingSigPipeOnAClosedDescriptorReturnsFalse() {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        XCTAssertGreaterThanOrEqual(fd, 0, "socket failed")
        guard fd >= 0 else { return }
        close(fd)
        XCTAssertFalse(SocketSafety.disableSigPipe(fd))
    }
}

// Fitness function: every raw socket the app opens or accepts is guarded, and main.swift ignores SIGPIPE first.
final class SigPipePolicyTests: XCTestCase {

    struct ScanResult {
        var sites = 0
        var violations: [String] = []
    }

    /// …/macOS/NostromoTests/SigPipeGuardTests.swift -> …/macOS/Nostromo
    private static var sourceRoot: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Nostromo")
    }

    // MARK: Scanner

    /// Blanks comments and string literals (keeping newlines, so line numbers survive).
    static func stripCommentsAndStrings(_ source: String) -> String {
        let c = Array(source)
        var out: [Character] = []
        var i = 0
        func blank(_ ch: Character) -> Character { ch == "\n" ? "\n" : " " }
        func at(_ k: Int, _ s: String) -> Bool { k + s.count <= c.count && String(c[k..<(k + s.count)]) == s }
        while i < c.count {
            if at(i, "//") {
                while i < c.count, c[i] != "\n" { out.append(" "); i += 1 }
            } else if at(i, "/*") {
                while i < c.count, !at(i, "*/") { out.append(blank(c[i])); i += 1 }
                if i < c.count { out += [" ", " "]; i += 2 }
            } else if at(i, "\"\"\"") {
                out += [" ", " ", " "]; i += 3
                while i < c.count, !at(i, "\"\"\"") { out.append(blank(c[i])); i += 1 }
                if i < c.count { out += [" ", " ", " "]; i += 3 }
            } else if c[i] == "\"" {
                out.append(" "); i += 1
                while i < c.count, c[i] != "\"", c[i] != "\n" {
                    if c[i] == "\\", i + 1 < c.count, c[i + 1] != "\n" { out.append(" "); i += 1 }
                    out.append(" "); i += 1
                }
                if i < c.count, c[i] == "\"" { out.append(" "); i += 1 }
            } else {
                out.append(c[i]); i += 1
            }
        }
        return String(out)
    }

    // Preceded by neither a word char nor `.` (so `model.accept(` is out), optional `Darwin.`, first argument not a `label:`.
    private static let callPattern = try! NSRegularExpression(
        pattern: #"(?<![\w.])(?:Darwin\.)?(?:socket|accept)\((?!\s*\w+\s*:)"#)
    private static let assignmentPrefix = try! NSRegularExpression(
        pattern: #"^\s*(?:let|var)\s+(\w+)\s*=\s*$"#)
    private static let funcDeclaration = try! NSRegularExpression(pattern: #"\bfunc\s"#)

    static func scanSocketGuards(source: String, path: String) -> ScanResult {
        let lines = stripCommentsAndStrings(source).components(separatedBy: "\n")
        var result = ScanResult()
        for (index, line) in lines.enumerated() {
            let whole = NSRange(line.startIndex..., in: line)
            guard let call = callPattern.firstMatch(in: line, range: whole),
                  let callRange = Range(call.range, in: line) else { continue }
            result.sites += 1
            let location = "\(path):\(index + 1)"
            let prefix = String(line[..<callRange.lowerBound])
            guard let assign = assignmentPrefix.firstMatch(in: prefix, range: NSRange(prefix.startIndex..., in: prefix)),
                  let nameRange = Range(assign.range(at: 1), in: prefix) else {
                result.violations.append(location)
                continue
            }
            let guardCall = "SocketSafety.disableSigPipe(\(prefix[nameRange]))"
            var guarded = false
            for next in lines[(index + 1)...] {
                if funcDeclaration.firstMatch(in: next, range: NSRange(next.startIndex..., in: next)) != nil { break }
                if next.filter({ !$0.isWhitespace }).contains(guardCall) { guarded = true; break }
            }
            if !guarded { result.violations.append(location) }
        }
        return result
    }

    /// True when the first statement (ignoring comments, imports, blank lines) is `signal(SIGPIPE, SIG_IGN)`.
    static func mainIgnoresSigPipeFirst(_ source: String) -> Bool {
        let first = stripCommentsAndStrings(source)
            .components(separatedBy: "\n")
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .first { !$0.isEmpty && !$0.hasPrefix("import ") }
        return first == "signal(SIGPIPE, SIG_IGN)"
    }

    // MARK: Real tree

    private static func scanRealTree() throws -> ScanResult {
        let root = sourceRoot
        let enumerator = try XCTUnwrap(FileManager.default.enumerator(at: root, includingPropertiesForKeys: nil))
        var total = ScanResult()
        let files = enumerator.compactMap { ($0 as? URL).flatMap { $0.pathExtension == "swift" ? $0 : nil } }
        for url in files.sorted(by: { $0.path < $1.path }) {
            let relative = String(url.path.dropFirst(root.path.count + 1))
            let text = try String(contentsOf: url, encoding: .utf8)
            let r = scanSocketGuards(source: text, path: relative)
            total.sites += r.sites
            total.violations += r.violations
        }
        return total
    }

    func testEveryRawSocketAndAcceptInTheAppIsGuardedAgainstSigPipe() throws {
        let result = try Self.scanRealTree()
        // AppControlServer (socket + accept), DaemonDiagnostics, MotherBrokerClient, NostromodClient.
        XCTAssertGreaterThanOrEqual(result.sites, 5, "scanner found too few socket()/accept() sites; it may be broken")
        XCTAssertTrue(result.violations.isEmpty,
                      "socket()/accept() without SocketSafety.disableSigPipe(<fd>) in the same function:\n"
                      + result.violations.joined(separator: "\n"))
    }

    func testMainIgnoresSigPipeBeforeAnythingElseRuns() throws {
        let url = Self.sourceRoot.appendingPathComponent("main.swift")
        let text = try String(contentsOf: url, encoding: .utf8)
        XCTAssertTrue(Self.mainIgnoresSigPipeFirst(text), "main.swift must begin with signal(SIGPIPE, SIG_IGN)")
    }

    // MARK: Plant tests (the scanner itself)

    func testScannerReportsAnUnguardedAcceptWithItsLineNumber() {
        let src = """
        func serve() {
            let c = accept(fd, nil, nil)
            handle(c)
        }
        """
        let r = Self.scanSocketGuards(source: src, path: "A.swift")
        XCTAssertEqual(r.sites, 1)
        XCTAssertEqual(r.violations, ["A.swift:2"])
    }

    func testScannerAcceptsAGuardedAccept() {
        let src = """
        func serve() {
            let c = accept(fd, nil, nil)
            SocketSafety.disableSigPipe(c)
            handle(c)
        }
        """
        let r = Self.scanSocketGuards(source: src, path: "A.swift")
        XCTAssertEqual(r.sites, 1)
        XCTAssertEqual(r.violations, [])
    }

    func testScannerDoesNotCreditAGuardForADifferentVariable() {
        let src = """
        func serve() {
            let c = accept(fd, nil, nil)
            SocketSafety.disableSigPipe(fd)
        }
        """
        XCTAssertEqual(Self.scanSocketGuards(source: src, path: "A.swift").violations, ["A.swift:2"])
    }

    func testScannerDoesNotCreditAGuardThatOnlyAppearsInTheNextFunction() {
        let src = """
        func first() {
            let c = accept(fd, nil, nil)
            handle(c)
        }
        func second(c: Int32) {
            SocketSafety.disableSigPipe(c)
        }
        """
        XCTAssertEqual(Self.scanSocketGuards(source: src, path: "A.swift").violations, ["A.swift:2"])
    }

    func testScannerReportsAnUnguardedDarwinSocketAndACallThatIsNotAssigned() {
        let src = """
        func open() {
            let s = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
            use(s)
            use(socket(AF_UNIX, SOCK_STREAM, 0))
        }
        """
        let r = Self.scanSocketGuards(source: src, path: "A.swift")
        XCTAssertEqual(r.sites, 2)
        XCTAssertEqual(r.violations, ["A.swift:2", "A.swift:4"])
    }

    func testScannerAcceptsAGuardedDarwinSocket() {
        let src = """
        func open() {
            let s = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
            guard s >= 0 else { return }
            SocketSafety.disableSigPipe(s)
        }
        """
        let r = Self.scanSocketGuards(source: src, path: "A.swift")
        XCTAssertEqual(r.sites, 1)
        XCTAssertEqual(r.violations, [])
    }

    func testScannerIgnoresCommentsStringsAndUnrelatedMethodsNamedAccept() {
        let src = """
        // let c = accept(fd, nil, nil)
        /// socket(AF_UNIX, SOCK_STREAM, 0)
        /* let s = socket(AF_UNIX, SOCK_STREAM, 0) */
        func note() {
            log.error("socket() failed errno=\\(errno)")
            let x = "let s = socket(1, 2, 3)"
            model.accept(deviceId: id, keyId: k)
            accept(deviceId: id, keyId: k)
            row(accept: { model.accept(deviceId: id) })
        }
        func accept(deviceId: String) {}
        """
        let r = Self.scanSocketGuards(source: src, path: "A.swift")
        XCTAssertEqual(r.sites, 0)
        XCTAssertEqual(r.violations, [])
    }

    func testMainCheckFailsWhenAnotherStatementComesFirst() {
        XCTAssertFalse(Self.mainIgnoresSigPipeFirst("import AppKit\nlet app = NSApplication.shared\nsignal(SIGPIPE, SIG_IGN)\n"))
    }

    func testMainCheckPassesWhenSignalFollowsOnlyCommentsAndImports() {
        let src = """
        import AppKit

        // Backstop: signal(SIGPIPE, SIG_IGN) is described here, not called.
        signal(SIGPIPE, SIG_IGN)

        let app = NSApplication.shared
        """
        XCTAssertTrue(Self.mainIgnoresSigPipeFirst(src))
    }

    func testMainCheckFailsWhenTheSignalLineIsMissing() {
        XCTAssertFalse(Self.mainIgnoresSigPipeFirst("import AppKit\n// signal(SIGPIPE, SIG_IGN)\nlet app = NSApplication.shared\n"))
    }
}
