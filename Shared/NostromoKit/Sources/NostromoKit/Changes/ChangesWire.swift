// NostromoKit — ChangesWire.swift
//
// `changes_device_state`: one Mac's open PRs as a paired iPhone or iPad is sent them, read only.
// Mirrors `src/ipc/changes_device.rs`; the contract is `docs/authored-prs.md`, "On a phone or iPad".
// The host is the frame's own (`HostedServerMsg.host`).
//
// A row has the same keys as the Mac's, so it decodes into `AuthoredPr` and the Mac's presentation code
// reads it unchanged. A word this build does not know decodes to `unknown`, and a row that cannot be
// read costs that row, never the frame.

import Foundation

/// Whether the Mac lists its PRs to devices at all. Unknown is never open.
public enum ChangesGate: Equatable, Sendable {
    case open
    /// A work Mac: the frame says this and nothing else.
    case staysOnHost
    /// The PR list is turned off on the Mac.
    case off
    case unknown

    init(wire: String?) {
        switch wire {
        case "open": self = .open
        case "stays_on_host": self = .staysOnHost
        case "off": self = .off
        default: self = .unknown
        }
    }
}

public enum ChangesPollState: Equatable, Sendable {
    case ok, rateLimited, failing, neverChecked, unknown

    init(wire: String?) {
        switch wire {
        case "ok": self = .ok
        case "rate_limited": self = .rateLimited
        case "failing": self = .failing
        case "never_checked": self = .neverChecked
        default: self = .unknown
        }
    }
}

/// Whether the Mac has a GitHub sign-in.
public enum ChangesTokenState: Equatable, Sendable {
    case ok, missing, unknown

    init(wire: String) {
        switch wire {
        case "ok": self = .ok
        case "missing": self = .missing
        default: self = .unknown
        }
    }
}

public struct ChangesPoll: Equatable, Sendable {
    public var state: ChangesPollState
    /// When the rate limit ends.
    public var until: Date?

    public init(state: ChangesPollState, until: Date? = nil) {
        self.state = state
        self.until = until
    }
}

public struct ChangesRow: Equatable, Sendable {
    public var pr: AuthoredPr
    /// A session owns the PR and this device may not be told which (wire `owner.kind` "owned").
    public var ownedHidden: Bool

    public init(pr: AuthoredPr, ownedHidden: Bool = false) {
        self.pr = pr
        self.ownedHidden = ownedHidden
    }
}

extension ChangesRow: Decodable {
    private enum K: String, CodingKey { case owner }
    private struct OwnerKind: Decodable { let kind: String? }

    public init(from decoder: Decoder) throws {
        pr = try AuthoredPr(from: decoder)
        let c = try decoder.container(keyedBy: K.self)
        let owner = (try? c.decodeIfPresent(OwnerKind.self, forKey: .owner)) ?? nil
        ownedHidden = owner?.kind == "owned"
    }
}

public struct ChangesDeviceState: Equatable, Sendable {
    public var gate: ChangesGate
    public var rows: [ChangesRow]
    /// PRs in protected repositories: counted, never listed.
    public var withheldCount: Int
    /// The Mac has more PRs than it sent.
    public var truncated: Bool
    public var checkedAt: Date?
    public var poll: ChangesPoll?
    public var token: ChangesTokenState?
    public var updatedAt: Date?

    public init(gate: ChangesGate, rows: [ChangesRow] = [], withheldCount: Int = 0, truncated: Bool = false,
                checkedAt: Date? = nil, poll: ChangesPoll? = nil, token: ChangesTokenState? = nil,
                updatedAt: Date? = nil) {
        self.gate = gate
        self.rows = rows
        self.withheldCount = withheldCount
        self.truncated = truncated
        self.checkedAt = checkedAt
        self.poll = poll
        self.token = token
        self.updatedAt = updatedAt
    }
}

extension ChangesDeviceState: Decodable {
    private enum K: String, CodingKey {
        case gate, rows, withheldCount = "withheld_count", truncated, checkedAt = "checked_at", poll, token
        case updatedAt = "updated_at"
    }
    private struct Poll: Decodable {
        let state: String?
        let until: String?
    }
    private struct Lossy: Decodable {
        let row: ChangesRow?
        init(from decoder: Decoder) throws { row = try? ChangesRow(from: decoder) }
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: K.self)
        func string(_ key: K) -> String? { (try? c.decodeIfPresent(String.self, forKey: key)) ?? nil }
        func date(_ key: K) -> Date? { string(key).flatMap(ISO8601Timestamp.parse) }
        gate = ChangesGate(wire: string(.gate))
        let lossy = (try? c.decodeIfPresent([Lossy].self, forKey: .rows)) ?? nil
        rows = (lossy ?? []).compactMap(\.row)
        withheldCount = ((try? c.decodeIfPresent(Int.self, forKey: .withheldCount)) ?? nil) ?? 0
        truncated = ((try? c.decodeIfPresent(Bool.self, forKey: .truncated)) ?? nil) ?? false
        checkedAt = date(.checkedAt)
        let wirePoll = (try? c.decodeIfPresent(Poll.self, forKey: .poll)) ?? nil
        poll = wirePoll.map {
            ChangesPoll(state: ChangesPollState(wire: $0.state), until: $0.until.flatMap(ISO8601Timestamp.parse))
        }
        token = string(.token).map(ChangesTokenState.init(wire:))
        updatedAt = date(.updatedAt)
    }
}
