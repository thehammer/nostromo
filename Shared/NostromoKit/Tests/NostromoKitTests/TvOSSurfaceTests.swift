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
        "Act/HostedChatActions.swift", "Push/NotificationActions.swift",
        "Push/NotificationEnricher.swift", "Push/NotificationContentComposer.swift",
        "Push/DenyTarget.swift", "NeedsYou/NeedsYouNotifier.swift",
        "NeedsYou/ApprovalsNeedsYou.swift", "Store/DaemonStore.swift",
        "Images/ScreenshotOffer.swift", "Images/SendChooser.swift", "Act/ActViewModels.swift",
        "Act/DenyAllModel.swift", "Act/DecisionCardModel.swift", "Push/PushModel.swift",
    ]

    /// Files where only the trailing `extension DaemonStore { ... }` is guarded.
    private let partiallyGuarded = ["Store/WaitingList.swift", "Store/SessionNeedsYou.swift"]

    private let forbiddenOnTvOS = [
        "SecureEnclave", "LocalAuthentication", "LAContext", "kSecAttrTokenIDSecureEnclave",
        "UNUserNotificationCenter", "UserNotifications", "registerForRemoteNotifications",
        "UIApplication", "DeviceActClient", "ActSession", "ActKeyStore", "DecisionActions",
        "PerriQueueActions", "HostedChatActions", "DeviceActStore", "NotificationActions",
    ]

    private let forbiddenSenders = [
        "ClientDeviceActSend(", "ClientDeviceActStop(", "ClientDeviceActAnswer(",
        "ClientDeviceActApprove(", "ClientDeviceActDecide(", "ClientDeviceActPerriQueue(",
    ]

    /// Wire/ClientMsg.swift declares the sender types. Act/ActEnvelope.swift holds the data-only
    /// ActEnvelope, which only names the types in Message enum case patterns and never constructs
    /// them; if its text matches a sender pattern, that is allowed.
    private let senderAllowlist: Set<String> = ["Wire/ClientMsg.swift", "Act/ActEnvelope.swift"]

    // MARK: - Tests

    func test_excluded_files_exist_and_carry_the_whole_file_tvOS_guard() throws {
        for path in wholeFileGuarded {
            let text = try load(path)
            XCTAssertTrue(hasWholeFileGuard(text), "\(path) must start with `#if !os(tvOS)` and end with `#endif`")
        }
    }

    func test_partially_guarded_files_guard_the_DaemonStore_extension() throws {
        for path in partiallyGuarded {
            let text = try load(path)
            let lines = text.components(separatedBy: "\n")
            guard let guardIdx = lines.firstIndex(where: { $0.trimmingCharacters(in: .whitespaces) == guardLine }) else {
                XCTFail("\(path) has no `#if !os(tvOS)` line")
                continue
            }
            guard let extIdx = lines.firstIndex(where: { $0.hasPrefix("extension DaemonStore {") }) else {
                XCTFail("\(path) has no `extension DaemonStore {` line")
                continue
            }
            XCTAssertLessThan(guardIdx, extIdx, "\(path): `#if !os(tvOS)` must precede `extension DaemonStore {`")
            XCTAssertEqual(lastNonBlankLine(text), "#endif", "\(path): last non-blank line must be `#endif`")
        }
    }

    func test_no_tvOS_visible_source_touches_forbidden_apis() throws {
        for (path, visible) in try tvOSVisibleSources() {
            let code = stripComments(visible)
            for token in forbiddenOnTvOS where code.contains(token) {
                XCTFail("\(path) is visible to tvOS but contains `\(token)`; guard the file with #if !os(tvOS)")
            }
        }
    }

    func test_no_tvOS_visible_source_constructs_a_state_changing_sender() throws {
        for (path, visible) in try tvOSVisibleSources() where !senderAllowlist.contains(path) {
            let code = stripComments(visible)
            for token in forbiddenSenders where code.contains(token) {
                XCTFail("\(path) is visible to tvOS but contains `\(token)`; the Apple TV must not send state-changing verbs")
            }
        }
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

    /// Every .swift file under Sources/NostromoKit, as (relative path, text visible to tvOS).
    /// Whole-file guarded files are omitted; partial files contribute only the text before the guard.
    private func tvOSVisibleSources() throws -> [(String, String)] {
        let base = sourcesRoot
        let enumerator = try XCTUnwrap(FileManager.default.enumerator(at: base, includingPropertiesForKeys: nil))
        var result: [(String, String)] = []
        var seen = 0
        for case let url as URL in enumerator where url.pathExtension == "swift" {
            seen += 1
            let relative = String(url.path.dropFirst(base.path.count + 1))
            let text = try String(contentsOf: url, encoding: .utf8)
            if hasWholeFileGuard(text) { continue }
            if partiallyGuarded.contains(relative) {
                let lines = text.components(separatedBy: "\n")
                let end = lines.firstIndex(where: { $0.trimmingCharacters(in: .whitespaces) == guardLine }) ?? lines.count
                result.append((relative, lines[..<end].joined(separator: "\n")))
            } else {
                result.append((relative, text))
            }
        }
        XCTAssertGreaterThan(seen, 0, "no Swift sources found under \(base.path)")
        return result
    }

    private func nonBlankLines(_ text: String) -> [String] {
        text.components(separatedBy: "\n")
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
    }

    private func lastNonBlankLine(_ text: String) -> String? { nonBlankLines(text).last }

    private func hasWholeFileGuard(_ text: String) -> Bool {
        let lines = nonBlankLines(text)
        return lines.first == guardLine && lines.last == "#endif"
    }

    /// Removes /* */ block comments and // comments (whole-line or trailing after whitespace).
    private func stripComments(_ text: String) -> String {
        var out = text.replacingOccurrences(of: #"/\*[\s\S]*?\*/"#, with: "", options: .regularExpression)
        out = out.replacingOccurrences(of: #"(^|\s)//[^\n]*"#, with: "$1", options: .regularExpression)
        return out
    }
}
