import XCTest

final class PublicDefaultConfigTests: XCTestCase {
    private var dir: URL!

    override func setUpWithError() throws {
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("pubcfg-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    }

    override func tearDownWithError() throws { try? FileManager.default.removeItem(at: dir) }

    /// The template as it sits in the source tree (the test bundle does not carry app resources).
    private func template() throws -> String {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .appendingPathComponent("Nostromo/Setup/PublicDefaultConfig.toml")
        return try String(contentsOf: url, encoding: .utf8)
    }

    func testTheConfigLivesWhereTheDaemonReadsIt() {
        XCTAssertEqual(PublicDefaultConfig.configURL(applicationSupport: URL(fileURLWithPath: "/Users/pat/Library/Application Support")).path,
                       "/Users/pat/Library/Application Support/nostromo/config.toml")
    }

    func testItWritesWhenThereIsNoConfig() throws {
        let url = dir.appendingPathComponent("a/b/config.toml")
        let text = try template()
        XCTAssertTrue(try PublicDefaultConfig.writeIfAbsent(text, to: url))
        XCTAssertEqual(try String(contentsOf: url), text)
        let mode = try FileManager.default.attributesOfItem(atPath: url.path)[.posixPermissions] as? Int
        XCTAssertEqual(mode, 0o600)
    }

    func testItNeverOverwritesAnExistingConfig() throws {
        let url = dir.appendingPathComponent("config.toml")
        try "[agents.fred]\nenabled = true\n".write(to: url, atomically: true, encoding: .utf8)
        XCTAssertFalse(try PublicDefaultConfig.writeIfAbsent(try template(), to: url))
        XCTAssertEqual(try String(contentsOf: url), "[agents.fred]\nenabled = true\n")
    }

    func testAnEmptyExistingConfigIsStillNotOverwritten() throws {
        let url = dir.appendingPathComponent("config.toml")
        try "".write(to: url, atomically: true, encoding: .utf8)
        XCTAssertFalse(try PublicDefaultConfig.writeIfAbsent("x = 1\n", to: url))
        XCTAssertEqual(try String(contentsOf: url), "")
    }

    func testADanglingSymlinkIsNotReplaced() throws {
        let url = dir.appendingPathComponent("config.toml")
        try FileManager.default.createSymbolicLink(atPath: url.path, withDestinationPath: dir.appendingPathComponent("gone").path)
        XCTAssertFalse(try PublicDefaultConfig.writeIfAbsent("x = 1\n", to: url))
    }

    func testTheTemplateDisablesTheFourOptionalAgentsAndRequiresTLS() throws {
        let text = try template()
        for agent in ["fred", "perri", "teri", "huey"] {
            XCTAssertTrue(text.contains("[agents.\(agent)]\nenabled = false"), agent)
        }
        XCTAssertTrue(text.contains("require_tls = true"))
    }
}
