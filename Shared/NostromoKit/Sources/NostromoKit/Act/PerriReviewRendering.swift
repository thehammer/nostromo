// NostromoKit — PerriReviewRendering.swift
//
// A drafted review as the phone draws it before the operator posts it: plain text in full, never markdown,
// never cut. A hidden or direction-changing character is drawn as its visible token (`ApprovalDisplayModel`'s,
// as on the approval card), so nothing in the text can pass unseen.
//
// The digest an answer signs is taken HERE, from the runs that are drawn put back together, so what is
// signed is what was on screen.

import Foundation

public struct PerriReviewRendering: Equatable {

    public struct Line: Equatable {
        public let runs: [ApprovalRenderRun]
        /// A code fence, or a line inside one: drawn monospaced.
        public let isCode: Bool

        /// The line as drawn.
        public var text: String { runs.map(\.text).joined() }
        /// The line as it was sent.
        public var original: String { runs.map(\.original).joined() }
        /// The line as VoiceOver reads it: hidden characters by name.
        public var spokenText: String {
            runs.map { $0.kind == .invisible ? " \($0.spoken) " : $0.text }.joined()
        }
    }

    public struct Comment: Equatable {
        /// `src/retry.rs:42 (new side)`.
        public let header: String
        public let lines: [Line]
    }

    public let event: PerriDeviceReviewEvent
    /// Empty when the review has no body.
    public let body: [Line]
    public let comments: [Comment]
    /// The review digest of what is drawn.
    public let digest: String

    /// nil when the review holds a word this build does not know: what it would post cannot be shown.
    public init?(_ review: PerriDeviceReviewText) {
        guard review.event != .unknown, !review.comments.contains(where: { $0.side == .unknown }) else { return nil }
        event = review.event
        body = review.body.isEmpty ? [] : Self.lines(of: review.body)
        var comments: [Comment] = []
        var drawn: [PerriDeviceReviewComment] = []
        for comment in review.comments {
            let path = ApprovalDisplayModel.contextRuns(for: comment.path, keepingLineFeeds: false)
            let lines = Self.lines(of: comment.body)
            let side = comment.side == .left ? "old side" : "new side"
            comments.append(Comment(header: "\(path.map(\.text).joined()):\(comment.line) (\(side))", lines: lines))
            drawn.append(PerriDeviceReviewComment(path: path.map(\.original).joined(), line: comment.line,
                                                  side: comment.side, body: Self.original(lines)))
        }
        self.comments = comments
        digest = PerriDecisionDigest.digest(of: PerriDecisionDigest.reviewBytes(
            PerriDeviceReviewText(event: review.event, body: Self.original(body), comments: drawn)))
    }

    /// Every line of it in order, for the paged reader.
    public var shownLines: [String] {
        body.map(\.text) + comments.flatMap { [$0.header] + $0.lines.map(\.text) }
    }

    // MARK: - Private

    private static func lines(of text: String) -> [Line] {
        var inFence = false
        // By scalar: "\r\n" is one Character, and its "\r" has to stay on the line (as a token).
        return text.unicodeScalars.split(separator: "\n", omittingEmptySubsequences: false).map { scalars in
            let line = String(String.UnicodeScalarView(scalars))
            let isFence = line.drop { $0 == " " }.hasPrefix("```")
            defer { if isFence { inFence.toggle() } }
            return Line(runs: ApprovalDisplayModel.contextRuns(for: line, keepingLineFeeds: false),
                        isCode: isFence || inFence)
        }
    }

    private static func original(_ lines: [Line]) -> String { lines.map(\.original).joined(separator: "\n") }
}
