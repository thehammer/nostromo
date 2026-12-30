// The goldens of Perri's decisions (`tests/fixtures/act/`), for the digest and card tests.
//
// In its own file because it derives the repo's root: the CI path policy reads every literal of such a file
// as a path of this repo, and a decision's tests name files of made-up PRs.

import XCTest
@testable import NostromoKit

enum PerriDecisionFixtures {
    static var directory: URL {
        var url = URL(fileURLWithPath: #filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        return url.appendingPathComponent("tests/fixtures/act", isDirectory: true)
    }

    static func data(_ file: String) throws -> Data {
        let url = directory.appendingPathComponent(file)
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try Data(contentsOf: url)
    }

    static func object(_ file: String) throws -> [String: Any] { try actJSONObject(try data(file)) }

    static func files(prefix: String) throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: directory.path)
            .filter { $0.hasPrefix(prefix) && $0.hasSuffix(".json") }
            .sorted()
    }

    static func decodeCard(_ object: [String: Any]) throws -> PerriDeviceDecisionCard {
        try JSONDecoder().decode(PerriDeviceDecisionCard.self,
                                 from: try JSONSerialization.data(withJSONObject: object))
    }

    /// A golden card (`single`, `batch-3`, ...) with fields changed. With `rehash` the card's
    /// `card_digest` is made to match what it now says; without, it keeps the golden's.
    static func card(_ golden: String = "single", rehash: Bool = true,
                     _ edit: (inout [String: Any]) -> Void = { _ in }) throws -> PerriDeviceDecisionCard {
        var object = try XCTUnwrap(try Self.object("perri-card-digest-\(golden).json")["card"] as? [String: Any])
        edit(&object)
        if rehash {
            let unhashed = try decodeCard(object)
            object["card_digest"] = PerriDecisionDigest.digest(of: PerriDecisionDigest.cardBytes(unhashed))
        }
        return try decodeCard(object)
    }

    static func setReview(_ object: inout [String: Any], _ fields: [String: Any]) {
        var review = object["review"] as? [String: Any] ?? [:]
        review.merge(fields) { _, new in new }
        object["review"] = review
    }

    static func setPR(_ object: inout [String: Any], _ fields: [String: Any]) { setPR(&object, 0, fields) }

    static func setPR(_ object: inout [String: Any], _ index: Int, _ fields: [String: Any]) {
        var prs = object["prs"] as? [[String: Any]] ?? []
        prs[index].merge(fields) { _, new in new }
        object["prs"] = prs
    }

    /// The review text the Mac sends for the golden single card.
    static func goldenReview() throws -> PerriDeviceReviewText {
        let hosted = ServerMsg.decodeHosted(from: try data("server-perri-review-text.json"))
        guard case .perriReviewText(let frame) = hosted.msg, let review = frame.review else {
            XCTFail("the review text golden decoded as \(hosted.msg)")
            throw ActFixtureError.missing
        }
        return review
    }
}
