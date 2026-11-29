// L5: needs the iOS build of NostromoKit and iOS file attributes in the app process: the hosted chat
// cache holds conversation text, tool input and tool output, so it must be written with the
// `complete` data-protection class (the iOS-only branch of its write options), the file must be
// excluded from backup, and wiping it must remove the file and the text. The Simulator does not
// report a protection class back, so the class itself is asserted only where the platform reports
// one (a device); on the Simulator the write options are the evidence.

import XCTest
import NostromoKit

final class HostedChatCacheProtectionTests: XCTestCase {

    private var url: URL!
    private let toolOutput = "L5-CACHED-TOOL-OUTPUT"

    override func setUp() {
        super.setUp()
        url = FileManager.default.temporaryDirectory
            .appendingPathComponent("l5-chat-cache-\(UUID().uuidString)", isDirectory: true)
            .appendingPathComponent("chat-cache.json")
    }

    override func tearDown() {
        try? FileManager.default.removeItem(at: url.deletingLastPathComponent())
        super.tearDown()
    }

    private func turn() -> DaemonTurn {
        DaemonTurn(
            id: "t1", userInput: "Build it", timestamp: nil,
            blocks: [
                .toolCall(toolName: "Bash", inputSummary: "cargo build", inputFull: "{\"command\":\"cargo build\"}"),
                .toolResult(content: toolOutput, isError: false),
            ],
            isComplete: true)
    }

    private func writtenCache() -> HostedChatCache {
        let cache = HostedChatCache(url: url, debounce: 60)
        cache.store(host: "studio", tag: "cody-1", turns: [turn()])
        cache.flush()
        return cache
    }

    func testTheIOSBuildWritesTheChatCacheWithTheCompleteProtectionClass() throws {
        XCTAssertTrue(HostedChatCache.writeOptions.contains(.completeFileProtection))
        XCTAssertTrue(HostedChatCache.writeOptions.contains(.atomic))
        _ = writtenCache()
        let attributes = try FileManager.default.attributesOfItem(atPath: url.path)
        if let reported = attributes[.protectionKey] as? FileProtectionType {
            XCTAssertEqual(reported, .complete, "a platform that reports a class must report `complete`")
        }
    }

    func testAnEntryHoldingToolOutputTextIsWrittenToTheProtectedFile() throws {
        _ = writtenCache()
        let text = try String(contentsOf: url, encoding: .utf8)
        XCTAssertTrue(text.contains(toolOutput), "the entry is on disk, so the protection class is what guards it")
    }

    func testTheChatCacheFileIsExcludedFromBackup() throws {
        _ = writtenCache()
        let values = try url.resourceValues(forKeys: [.isExcludedFromBackupKey])
        XCTAssertEqual(values.isExcludedFromBackup, true)
    }

    func testWipeRemovesTheFileAndTheToolOutputWithIt() {
        let cache = writtenCache()
        XCTAssertTrue(FileManager.default.fileExists(atPath: url.path))
        cache.wipe()
        XCTAssertFalse(FileManager.default.fileExists(atPath: url.path))
    }
}
