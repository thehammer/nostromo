// NostromoKit — PerriAutoRules.swift
//
// The rules of Perri's auto mode as a person reads them before turning it on, per version of the daemon's rules
// (`AUTO_RULES_VERSION`, `docs/perri-auto-mode.md`). The Mac app and the phone show the same text. A version with
// no text here can be turned on from neither: nobody can agree to rules they were not shown.

import Foundation

public struct PerriAutoRules: Equatable {
    public let version: Int

    /// The rules of `version`, nil when this build has no text for it.
    public static func rules(for version: Int) -> PerriAutoRules? {
        version == 1 ? PerriAutoRules(version: version) : nil
    }

    /// What turning it on under these rules agrees to.
    public var scopeDigest: String { PerriAutoScopeDigest.digest(rulesVersion: version) }

    /// One line per rule. `who` is the GitHub account it posts as.
    public func lines(postsAs who: String) -> [String] {
        [
            "Posts as \(who) on any repository it can review.",
            "Only when Perri is confident, her checks were complete and nothing she ran was refused.",
            "Never: your own PRs · approvals while checks are not green · PRs that changed since she read them"
                + " · text with a link, @mention, image or HTML"
                + " · PRs from people who are not members or collaborators (dependabot is allowed)"
                + " · a draft that may contain a secret · anything you left for this Mac.",
            "No limit of its own: GitHub's limits apply. If GitHub refuses or slows a review, or a result is"
                + " unknown, or three reviews in a row fail, auto mode turns itself off.",
            "An approval can count as a required review and let a teammate merge. GitHub reviews cannot be undone;"
                + " you can answer a wrong one with a new review.",
            "Turns off by itself after 7 days unless you keep it on.",
        ]
    }

    /// `who` on a phone, which is not told the account.
    public static func phoneAccount(host: String) -> String { "your GitHub account on \(host)" }

    /// Said in place of the rules when this build has none for the daemon's version.
    public static let updateNostromo = "Update Nostromo to turn auto mode on here"
}

/// Why auto mode is no longer on, in the words the Mac and the phone share.
public enum PerriAutoCopy {
    public static let on = "Auto mode on"
    public static let onRest = "posts Perri's recommendations without asking"
    public static let sheetTitle = "Let Perri post her reviews without asking?"

    public static func trippedLine(_ why: PerriDeviceAutoTrip?) -> String {
        sentence("Auto mode turned itself off", trip(why))
    }

    public static func lapsedLine(_ why: PerriDeviceAutoLapse?) -> String {
        sentence("Auto mode lapsed", lapse(why))
    }

    /// nil when this build does not know the reason.
    public static func trip(_ why: PerriDeviceAutoTrip?) -> String? {
        switch why {
        case .githubRefused:     return "GitHub refused a review"
        case .githubRateLimited: return "GitHub is limiting reviews"
        case .outcomeUnknown:    return "a review's result is unknown: check it on GitHub"
        case .repeatedFailures:  return "three reviews in a row were not posted"
        case .unknown, nil:      return nil
        }
    }

    public static func lapse(_ why: PerriDeviceAutoLapse?) -> String? {
        switch why {
        case .notReconfirmed:  return "it was not kept on after 7 days"
        case .identityChanged: return "the GitHub account changed"
        case .rulesChanged:    return "Nostromo's auto-mode rules changed: look at them again"
        case .unknown, nil:    return nil
        }
    }

    private static func sentence(_ lead: String, _ words: String?) -> String {
        words.map { "\(lead): \($0)" } ?? lead
    }
}
