// The names Siri matches in "Talk to <session>". All invented, or typed on this phone and kept on it.

import Foundation

enum SessionNames {
    private static var file: URL { ProbeFiles.url("names.txt") }

    static func load() -> [String] {
        guard let text = try? String(contentsOf: file, encoding: .utf8) else { return [] }
        return clean(text)
    }

    static func save(_ text: String) {
        ProbeFiles.write(clean(text).joined(separator: "\n"), to: file)
    }

    private static func clean(_ text: String) -> [String] {
        text.split(whereSeparator: \.isNewline)
            .map { $0.trimmingCharacters(in: .whitespaces) }
            .filter { !$0.isEmpty }
    }

    /// `count` invented names. The first ten hold sound-alike pairs and one exact repeat.
    static func invented(_ count: Int) -> [String] {
        let alike = ["Amber Falcon", "Ember Falcon", "Cedar Mill", "Seeder Mill", "Copper Kettle",
                     "Copper Kettle", "Night Harbor", "Knight Harbor", "Lantern", "Lintern"]
        let first = ["Quiet", "Silver", "Purple", "Rapid", "Gentle", "Hollow", "Crimson",
                     "Frozen", "Golden", "Velvet", "Marble", "Rusty", "Sunny", "Wandering"]
        let second = ["Otter", "Meadow", "Compass", "Anchor", "Thistle", "Beacon", "Walnut",
                      "Glacier", "Pebble", "Orchard", "Sparrow", "Bridge", "Canyon", "Teapot"]
        let combined = first.indices.flatMap { shift in
            second.indices.map { "\(first[($0 + shift) % first.count]) \(second[$0])" }
        }
        return Array((alike + combined).prefix(count))
    }
}
