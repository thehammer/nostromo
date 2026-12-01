// NostromoKit — MotherJobRowModel.swift
//
// Platform-neutral display model for a Mother job list row.
// Both iOS (NostromoKit.MotherJob) and macOS (local MotherJob) map
// their native types into this struct before passing it to MotherJobRow.

import Foundation

/// Display-only value type for a single Mother job list row.
///
/// Callers map their platform's `MotherJob` type into this model —
/// the shared view never touches the underlying wire or AppKit types.
public struct MotherJobRowModel: Identifiable, Equatable {
    public let id: String
    public let state: String
    public let title: String
    public let repo: String?
    public let branch: String?
    public let question: String?
    /// Pre-formatted relative timestamp string (e.g. "5m ago", "2h30m").
    /// Formatted by the caller from whatever date representation it has.
    public let relativeTimestamp: String?
    /// Mother's progress indicator, e.g. "≈55% · gates 1/3 · ETA ~5-15 min"
    /// (see `MotherProgressLine`). Nil when the job has none.
    public let progressLine: String?
    /// The spoken form of `progressLine` (VoiceOver); falls back to the line itself.
    public let progressAccessibility: String?
    /// The surface draws the progress line (the Mac does; iOS does not yet). Only then do running
    /// and awaiting rows reserve it.
    public let showsProgressLine: Bool
    /// Short attention labels, e.g. "Needs decision" (see `MotherAttentionBadges`).
    public let attentionBadges: [String]
    /// Who queued the job (Mother focus v2). Nil on iOS and wherever the surface does not show it.
    public let origin: MotherOriginDisplay?
    /// Condensed row (line two): the job's PR number, whether it merged, why it failed, and its cost
    /// (pre-formatted, e.g. `$2.14`). All nil/false where the surface has no such data.
    public let prNumber: Int?
    public let prMerged: Bool
    public let failureReason: String?
    public let cost: String?
    /// `Waiting: <reason>` for a ready or queued job Mother's limiter lists (see `MotherLimiterPresentation.waitText`).
    public let waitText: String?
    /// Mother's one-line account of why the job is held or what it is running (`status_line`), when the
    /// surface has it. Replaces line two's state fact for a job that is not finished (`MotherRowLineTwo.stateFact`).
    public let statusLine: String?
    /// The notified mark (`✓ told Claudia`, `⏸ held`); nil when the job's focus is not notified.
    public let noticeMark: MotherNoticeMark?

    public init(
        id: String,
        state: String,
        title: String,
        repo: String? = nil,
        branch: String? = nil,
        question: String? = nil,
        relativeTimestamp: String? = nil,
        progressLine: String? = nil,
        attentionBadges: [String] = [],
        progressAccessibility: String? = nil,
        showsProgressLine: Bool = false,
        origin: MotherOriginDisplay? = nil,
        prNumber: Int? = nil,
        prMerged: Bool = false,
        failureReason: String? = nil,
        cost: String? = nil,
        noticeMark: MotherNoticeMark? = nil,
        waitText: String? = nil,
        statusLine: String? = nil
    ) {
        self.id               = id
        self.state            = state
        self.title            = title
        self.repo             = repo
        self.branch           = branch
        self.question         = question
        self.relativeTimestamp = relativeTimestamp
        self.progressLine     = progressLine
        self.attentionBadges  = attentionBadges
        self.progressAccessibility = progressAccessibility
        self.showsProgressLine = showsProgressLine
        self.origin = origin
        self.prNumber = prNumber
        self.prMerged = prMerged
        self.failureReason = failureReason
        self.cost = cost
        self.noticeMark = noticeMark
        self.waitText = waitText
        self.statusLine = statusLine
    }

    /// The row's spoken form. Without an origin (iOS) just the title. With one: the title, `From <origin>.`,
    /// the repo and branch, then what the row's progress line shows (its spoken progress and attention
    /// badges), so a single combined element loses nothing the row displays.
    public var accessibilitySummary: String {
        let name = title.isEmpty ? id : title
        guard let origin else { return name }
        var parts = ["\(name). \(origin.accessibilityText)."]
        switch (repo, branch) {
        case (let r?, let b?): parts.append("\(r), branch \(b).")
        case (let r?, nil):    parts.append("\(r).")
        case (nil, let b?):    parts.append("Branch \(b).")
        case (nil, nil):       break
        }
        if reservesProgressLine {
            if let progress = progressAccessibility ?? progressLine, !progress.isEmpty {
                parts.append("\(progress).")
            }
            for badge in attentionBadges { parts.append("\(badge).") }
        }
        return parts.joined(separator: " ")
    }

    /// Running and awaiting rows reserve a second line for progress and attention, so a
    /// job gaining progress does not change its row's height.
    public var reservesProgressLine: Bool {
        showsProgressLine && (state == "running" || state == "awaiting")
    }

    /// Terminal states → the row's swipe action is "Archive".
    /// Active states → the row's swipe action is "Cancel".
    public var isDone: Bool {
        state == "succeeded" || state == "failed" || state == "cancelled"
    }
}
