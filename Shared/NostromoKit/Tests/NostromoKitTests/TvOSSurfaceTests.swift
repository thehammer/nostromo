import XCTest

/// The Apple TV is read-only. Kit files that touch the Secure Enclave, LocalAuthentication,
/// push/notification APIs or state-changing verbs must not compile on tvOS. These tests run on
/// macOS and read the Kit sources as text to pin that surface.
final class TvOSSurfaceTests: XCTestCase {

    // MARK: - Expectations

    private let guardLine = "#if !os(tvOS)"

    private let wholeFileGuarded = [
        "Act/ActKeyStore.swift", "Act/ActSession.swift", "Act/DeviceActStore.swift",
        "Act/DeviceActClient.swift", "Act/DecisionActions.swift", "Act/PerriQueueActions.swift",
        "Act/PerriStartStore.swift", "Act/PerriAnswerStore.swift", "Act/PerriAutoStore.swift",
        "Act/HostedChatActions.swift", "Push/NotificationActions.swift", "NewSession/NewSessionStore.swift",
        "Changes/ChangesDemand.swift",
        "Push/NotificationEnricher.swift", "Push/NotificationContentComposer.swift",
        "Push/DenyTarget.swift", "NeedsYou/NeedsYouNotifier.swift",
        "NeedsYou/ApprovalsNeedsYou.swift", "Store/DaemonStore.swift",
        "Images/ScreenshotOffer.swift", "Images/SendChooser.swift", "Act/ActViewModels.swift",
        "Act/DenyAllModel.swift", "Push/PushModel.swift",
        "Store/TranscriptStore.swift", "Store/HostedChatStore.swift", "Store/HostedChatInputs.swift",
        // The Apple TV never measures or reports client diagnostics.
        "Diagnostics/ClientDiagSnapshot.swift", "Diagnostics/DiagClock.swift",
        "Diagnostics/DiagIdentity.swift", "Diagnostics/DiagRecorder.swift",
        "Diagnostics/DiagSender.swift", "Diagnostics/DiagView.swift", "Diagnostics/LatencyHistogram.swift",
        "Diagnostics/RollingBuckets.swift", "Wire/ClientDiagnosticsReport.swift",
    ]

    /// Files where only the trailing `extension DaemonStore { ... }` is guarded.
    private let partiallyGuarded = ["Store/WaitingList.swift", "Store/SessionNeedsYou.swift"]

    private let forbiddenOnTvOS = [
        "SecureEnclave", "LocalAuthentication", "LAContext", "kSecAttrTokenIDSecureEnclave",
        "UNUserNotificationCenter", "UserNotifications", "registerForRemoteNotifications",
        "UIApplication", "DeviceActClient", "ActSession", "ActKeyStore", "DecisionActions",
        "PerriQueueActions", "PerriStartStore", "PerriAnswerStore", "PerriAutoStore", "HostedChatActions", "DeviceActStore", "NotificationActions",
        "NewSessionStore",
    ]

    /// A written exception to `forbiddenOnTvOS`: the wall's keep-awake switch must reach the one system setting
    /// that keeps the TV from sleeping. `UIApplication` is allowed in this one file, and only for that
    /// (`test_keep_awake_uses_UIApplication_only_for_the_idle_timer`); every other token stays forbidden there.
    private let tokenExceptions: [String: Set<String>] = [
        "iOS/NostromoTV/Wall/KeepAwake.swift": ["UIApplication"],
    ]

    /// The only `Client…(` constructions tvOS code may contain: the daemon's Apple TV list
    /// (`kind_allows` in src/ipc/peer.rs) plus the pairing messages. Everything else fails.
    private let allowedSenders: Set<String> = [
        "ClientHello", "ClientSubscribe", "ClientPing", "ClientSessionList", "ClientFocusList",
        "ClientDeviceUnpairSelf", "ClientPairCheck", "ClientPair",
    ]

    /// Wire/ClientMsg.swift declares the sender types. Act/ActEnvelope.swift holds the data-only
    /// ActEnvelope, which only names the types in Message enum case patterns and never constructs
    /// them; if its text matches a sender pattern, that is allowed.
    private let senderScanSkipped: Set<String> = ["Wire/ClientMsg.swift", "Act/ActEnvelope.swift"]

    /// Known, written exceptions. TA2 must resolve both before the TV target calls them.
    private let senderExceptions: [String: (names: Set<String>, reason: String)] = [
        "Transport/DeviceSecurer.swift": (["ClientDeviceRotateToken"],
            "compiles on tvOS but the TV never runs it; the daemon's Apple TV list refuses it"),
        "Transport/WebSocketPushDetailTransport.swift": (["ClientPushDetail"],
            "notification-extension transport; a read, but not on the Apple TV list, and the TV has no extension"),
    ]

    // MARK: - Tests

    func test_excluded_files_exist_and_carry_the_whole_file_tvOS_guard() throws {
        for path in wholeFileGuarded {
            let text = try load(path)
            if let problem = wholeFileGuardProblem(text) { XCTFail("\(path): \(problem)") }
        }
    }

    func test_partially_guarded_files_guard_the_DaemonStore_extension() throws {
        for path in partiallyGuarded {
            let lines = try load(path).components(separatedBy: "\n")
            guard let guardIdx = lines.firstIndex(where: { $0.trimmingCharacters(in: .whitespaces) == guardLine }) else {
                XCTFail("\(path) has no `#if !os(tvOS)` line")
                continue
            }
            guard let extIdx = lines.firstIndex(where: { $0.hasPrefix("extension DaemonStore {") }) else {
                XCTFail("\(path) has no `extension DaemonStore {` line")
                continue
            }
            XCTAssertLessThan(guardIdx, extIdx, "\(path): `#if !os(tvOS)` must precede `extension DaemonStore {`")
            let tail = lines[guardIdx...].joined(separator: "\n")
            if let problem = wholeFileGuardProblem(tail) { XCTFail("\(path): \(problem) (from the guard to the end of file)") }
        }
    }

    func test_no_tvOS_visible_source_touches_forbidden_apis() throws {
        for (path, visible) in try tvOSVisibleSources() {
            let code = stripComments(visible)
            for token in forbiddenOnTvOS where code.contains(token) && tokenExceptions[path]?.contains(token) != true {
                XCTFail("\(path) is visible to tvOS but contains `\(token)`; guard the file with #if !os(tvOS)")
            }
        }
    }

    func test_keep_awake_uses_UIApplication_only_for_the_idle_timer() throws {
        let sources = try tvOSVisibleSources()
        let keepAwake = try XCTUnwrap(sources.first { $0.0 == "iOS/NostromoTV/Wall/KeepAwake.swift" }, "KeepAwake.swift is missing")
        let code = stripComments(keepAwake.1)
        XCTAssertEqual(code.components(separatedBy: "UIApplication").count - 1,
                       code.components(separatedBy: "UIApplication.shared.isIdleTimerDisabled").count - 1,
                       "every UIApplication use in KeepAwake.swift must be the idle timer")
        XCTAssertTrue(code.contains("UIApplication.shared.isIdleTimerDisabled"))
    }

    func test_tvOS_visible_source_constructs_only_allowlisted_senders() throws {
        for (path, visible) in try tvOSVisibleSources() {
            for message in senderViolations(path: path, text: visible) { XCTFail(message) }
        }
    }

    // MARK: - The scan catches the bypass shapes

    func test_whole_file_guard_rejects_an_else_branch() {
        let text = "#if !os(tvOS)\nlet a = 1\n#else\nlet b = ClientSessionSend(tag: t)\n#endif\n"
        XCTAssertNotNil(wholeFileGuardProblem(text))
    }

    func test_whole_file_guard_rejects_an_early_endif() {
        let text = "#if !os(tvOS)\nlet a = 1\n#endif\nlet b = ClientSessionSend(tag: t)\n#endif\n"
        XCTAssertNotNil(wholeFileGuardProblem(text))
        XCTAssertNotNil(wholeFileGuardProblem("#if !os(tvOS)\nlet a = 1\n#endif\nlet b = 2\n"))
    }

    func test_whole_file_guard_accepts_a_clean_file_and_a_nested_conditional() {
        XCTAssertNil(wholeFileGuardProblem("#if !os(tvOS)\n// c\nlet a = 1\n#endif\n"))
        XCTAssertNil(wholeFileGuardProblem("#if !os(tvOS)\n#if DEBUG\nlet a = 1\n#else\nlet a = 2\n#endif\n#endif\n"))
    }

    func test_sender_scan_flags_a_non_allowlisted_sender_with_file_and_name() {
        let messages = senderViolations(path: "Store/New.swift", text: "client.send(ClientSessionSend(tag: t))")
        XCTAssertEqual(messages.count, 1)
        XCTAssertTrue(messages[0].contains("Store/New.swift") && messages[0].contains("ClientSessionSend"), messages[0])
    }

    /// A label only (a TV-target file name); no repo-path literal, so the CI path scan reads nothing extra.
    private var tvFixturePath: String { "TVTarget/Wall.swift" }

    func test_sender_scan_flags_init_and_spaced_call_forms() {
        XCTAssertEqual(senderViolations(path: "Store/New.swift", text: "let m = ClientMotherAction.init(x: 1)").count, 1)
        XCTAssertEqual(senderViolations(path: "Store/New.swift", text: "let m = ClientMotherAction (x: 1)").count, 1)
    }

    func test_sender_scan_flags_the_public_kit_senders_from_the_TV_target() {
        for name in ["ClientMotherAction", "ClientPerriAction", "ClientDecisionAnswer", "ClientSessionInterrupt",
                     "ClientSessionControl", "ClientClosePane", "ClientSessionTaskStop"] {
            XCTAssertEqual(senderViolations(path: tvFixturePath, text: "let m = \(name)(x: 1)").count, 1, name)
        }
    }

    func test_sender_scan_allows_the_read_only_and_pairing_messages() {
        for name in allowedSenders {
            XCTAssertTrue(senderViolations(path: tvFixturePath, text: "let m = \(name)(x: 1)").isEmpty, name)
        }
    }

    func test_sender_scan_ignores_comments_and_declarations() {
        XCTAssertTrue(senderViolations(path: "Store/New.swift", text: "// ClientSessionSend(tag: t)\nstruct ClientFoo {}").isEmpty)
    }

    // MARK: - Helpers

    private var sourcesRoot: URL {
        // Tests/NostromoKitTests/<this file> -> package root -> Sources/NostromoKit
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .appendingPathComponent("Sources/NostromoKit")
    }

    /// Loads a source file by path relative to Sources/NostromoKit. A missing file fails loudly.
    private func load(_ relativePath: String) throws -> String {
        let url = sourcesRoot.appendingPathComponent(relativePath)
        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path), "\(relativePath) is missing (renamed or moved?)")
        return try String(contentsOf: url, encoding: .utf8)
    }

    /// The TV app target's sources, relative to the repository root.
    private var tvAppRoot: URL {
        sourcesRoot.deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("iOS/NostromoTV")
    }

    /// Every .swift file the Apple TV compiles, as (path, text visible to tvOS): Kit files under
    /// Sources/NostromoKit (relative paths) and everything under iOS/NostromoTV (prefixed `iOS/NostromoTV/`).
    /// Whole-file guarded files are omitted; partial files contribute only the text before the guard.
    private func tvOSVisibleSources() throws -> [(String, String)] {
        var result: [(String, String)] = []
        var seen = 0
        for url in try enumerate(sourcesRoot) {
            seen += 1
            let relative = String(url.path.dropFirst(sourcesRoot.path.count + 1))
            let text = try String(contentsOf: url, encoding: .utf8)
            if wholeFileGuardProblem(text) == nil { continue }  // a broken guard is scanned as visible
            if partiallyGuarded.contains(relative) {
                let lines = text.components(separatedBy: "\n")
                let end = lines.firstIndex(where: { $0.trimmingCharacters(in: .whitespaces) == guardLine }) ?? lines.count
                result.append((relative, lines[..<end].joined(separator: "\n")))
            } else {
                result.append((relative, text))
            }
        }
        XCTAssertGreaterThan(seen, 0, "no Swift sources found under \(sourcesRoot.path)")
        var tvSeen = 0
        for url in try enumerate(tvAppRoot) {
            tvSeen += 1
            let relative = tvAppRoot.pathComponents.suffix(2).joined(separator: "/") + "/" + String(url.path.dropFirst(tvAppRoot.path.count + 1))
            result.append((relative, try String(contentsOf: url, encoding: .utf8)))
        }
        XCTAssertGreaterThan(tvSeen, 0, "no Swift sources found under \(tvAppRoot.path)")
        return result
    }

    private func enumerate(_ base: URL) throws -> [URL] {
        let enumerator = try XCTUnwrap(FileManager.default.enumerator(at: base, includingPropertiesForKeys: nil))
        return enumerator.compactMap { $0 as? URL }.filter { $0.pathExtension == "swift" }
    }

    /// Messages for every `Client…(` construction in `text` that is not allowlisted for `path`.
    private func senderViolations(path: String, text: String) -> [String] {
        if senderScanSkipped.contains(path) { return [] }
        let code = stripComments(text)
        let excepted = senderExceptions[path]?.names ?? []
        var messages: [String] = []
        var reported: Set<String> = []
        var range = code.startIndex..<code.endIndex
        while let match = code.range(of: #"\bClient[A-Z]\w*(\.init)?\s*\("#, options: .regularExpression, range: range) {
            let name = String(code[match].prefix { $0.isLetter || $0.isNumber || $0 == "_" })
            range = match.upperBound..<code.endIndex
            guard !allowedSenders.contains(name), !excepted.contains(name), reported.insert(name).inserted else { continue }
            messages.append("\(path) is visible to tvOS but constructs `\(name)(`, which is not on the Apple TV allowlist; "
                            + "guard the file with #if !os(tvOS) or remove it")
        }
        return messages
    }

    private func nonBlankLines(_ text: String) -> [String] {
        text.components(separatedBy: "\n")
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
    }

    /// Nil when `text` is one `#if !os(tvOS)` whose matching `#endif` is the last non-blank line and
    /// which has no `#else`/`#elseif` of its own; otherwise what is wrong.
    private func wholeFileGuardProblem(_ text: String) -> String? {
        let lines = nonBlankLines(text)
        guard lines.first == guardLine else { return "must start with `#if !os(tvOS)`" }
        var depth = 0
        for (index, line) in lines.enumerated() {
            if line.hasPrefix("#if") { depth += 1 }
            else if depth == 1, line.hasPrefix("#else") || line.hasPrefix("#elseif") {
                return "has `\(line)` at the top level of the tvOS guard"
            } else if line.hasPrefix("#endif") {
                depth -= 1
                if depth == 0 && index != lines.count - 1 { return "the guard's `#endif` is not the last line" }
            }
        }
        return depth == 0 ? nil : "the guard is never closed"
    }

    /// Removes /* */ block comments and // comments (whole-line or trailing after whitespace).
    private func stripComments(_ text: String) -> String {
        var out = text.replacingOccurrences(of: #"/\*[\s\S]*?\*/"#, with: "", options: .regularExpression)
        out = out.replacingOccurrences(of: #"(^|\s)//[^\n]*"#, with: "$1", options: .regularExpression)
        return out
    }
}
