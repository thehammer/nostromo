import Foundation

/// The config.toml a first run writes when there is none (`PublicDefaultConfig.toml`, bundled as a resource).
enum PublicDefaultConfig {
    /// Where the daemon reads its config: `ProjectDirs::from("", "", "nostromo")` in `src/config.rs`, which on
    /// macOS is `~/Library/Application Support/nostromo/config.toml`.
    static func configURL(home: URL) -> URL {
        home.appendingPathComponent("Library/Application Support/nostromo/config.toml")
    }

    static func bundledTemplate(_ bundle: Bundle = .main) -> String? {
        bundle.url(forResource: "PublicDefaultConfig", withExtension: "toml")
            .flatMap { try? String(contentsOf: $0, encoding: .utf8) }
    }

    /// Write `template` to `url` unless something is already there (a file, a directory or a dangling link).
    /// Returns whether it wrote. Never replaces or edits an existing config.
    @discardableResult
    static func writeIfAbsent(_ template: String, to url: URL, fileManager fm: FileManager = .default) throws -> Bool {
        if (try? fm.attributesOfItem(atPath: url.path)) != nil
            || (try? fm.destinationOfSymbolicLink(atPath: url.path)) != nil { return false }
        try fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        let data = Data(template.utf8)
        // `.withoutOverwriting` is atomic: a config that appears between the check and the write wins.
        do {
            try data.write(to: url, options: [.withoutOverwriting])
            try fm.setAttributes([.posixPermissions: 0o600], ofItemAtPath: url.path)
            return true
        } catch CocoaError.fileWriteFileExists {
            return false
        }
    }
}
