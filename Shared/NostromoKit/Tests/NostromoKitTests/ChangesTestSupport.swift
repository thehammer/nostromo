// NostromoKit — ChangesTestSupport.swift
//
// Builders the Changes tab tests share: rows, and "one Mac as the phone sees it". Every time is an
// offset from a fixed `now`; every repo, Mac and session name is invented. Nothing asserts here.

import Foundation
@testable import NostromoKit

enum ChangesFixtures {
    static let chicago = TimeZone(identifier: "America/Chicago")!
    static let utc = TimeZone(identifier: "UTC")!
    /// 4:00 pm in Chicago.
    static let now = at("2026-11-14T22:00:00Z")

    static func at(_ iso: String) -> Date { ISO8601DateFormatter().date(from: iso)! }
    static func ago(_ seconds: TimeInterval) -> Date { now.addingTimeInterval(-seconds) }

    static func pr(_ number: Int, repo: String = "example-org/app", title: String? = nil, url: String? = nil,
                   group: AuthoredPrGroup = .waiting, updatedAt: Date? = nil, lifecycle: AuthoredPrLifecycle = .open,
                   endedAt: Date? = nil, checks: AuthoredPrChecksState = .passing,
                   review: AuthoredPrReviewState = .none, owner: AuthoredPrOwner = .unknown, head: String? = nil,
                   perri: AuthoredPrPerri? = nil, queue: AuthoredPrQueue? = nil) -> AuthoredPr {
        AuthoredPr(repo: repo, number: number, url: url ?? "https://github.com/\(repo)/pull/\(number)",
                   title: title ?? "Change number \(number)", updatedAt: updatedAt ?? ChangesFixtures.ago(3600),
                   group: group, lifecycle: lifecycle, endedAt: endedAt,
                   checks: AuthoredPrChecks(state: checks), review: AuthoredPrReview(state: review),
                   owner: owner, headShaShort: head, perri: perri, mergeVia: queue == nil ? nil : .queue,
                   queue: queue)
    }

    static func row(_ number: Int, repo: String = "example-org/app", title: String? = nil, url: String? = nil,
                    group: AuthoredPrGroup = .waiting, updatedAt: Date? = nil, lifecycle: AuthoredPrLifecycle = .open,
                    endedAt: Date? = nil, checks: AuthoredPrChecksState = .passing,
                    review: AuthoredPrReviewState = .none, owner: AuthoredPrOwner = .unknown, ownedHidden: Bool = false,
                    head: String? = nil, perri: AuthoredPrPerri? = nil, queue: AuthoredPrQueue? = nil) -> ChangesRow {
        ChangesRow(pr: pr(number, repo: repo, title: title, url: url, group: group, updatedAt: updatedAt,
                          lifecycle: lifecycle, endedAt: endedAt, checks: checks, review: review, owner: owner,
                          head: head, perri: perri, queue: queue),
                   ownedHidden: ownedHidden)
    }

    static func owner(_ tag: String, name: String = "Blog focus",
                      kind: AuthoredPrOwnerKind = .linked) -> AuthoredPrOwner {
        AuthoredPrOwner(kind: kind, tag: tag, name: name, via: .linked)
    }

    /// A Mac that sent a frame. "This Mac" is the paired one; any other name is a satellite.
    static func mac(_ name: String = "This Mac", rows: [ChangesRow] = [], connected: Bool = true,
                    isWork: Bool = false, gate: ChangesGate = .open, checkedAt: Date? = ChangesFixtures.ago(40),
                    withheld: Int = 0, truncated: Bool = false, poll: ChangesPoll? = nil,
                    token: ChangesTokenState? = .ok) -> ChangesSource {
        ChangesSource(name: name, routeHost: name == "This Mac" ? nil : name, isWork: isWork, connected: connected,
                      state: ChangesDeviceState(gate: gate, rows: rows, withheldCount: withheld, truncated: truncated,
                                                checkedAt: checkedAt, poll: poll, token: token))
    }

    /// A Mac that has sent no frame.
    static func silent(_ name: String, connected: Bool = true, isWork: Bool = false) -> ChangesSource {
        ChangesSource(name: name, routeHost: name == "This Mac" ? nil : name, isWork: isWork, connected: connected,
                      state: nil)
    }
}
