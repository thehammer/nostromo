// NostromoKit — PushDetailWire.swift
//
// `push_detail` (W16): what the phone's Notification Service Extension asks the primary, and the
// answer. Mirrors `ClientMsg::PushDetail` and `ServerMsg::PushDetail` in `src/ipc/protocol.rs`.
//
// A paired phone's verb, scoped to its own connection. The reply says whether the item still waits
// and, only for a personal, non-PHI item in a non-work repository, its first line. The decoder is
// the extension's trust boundary for what the daemon sends back: it takes bounded input, ignores
// every field it does not know, and a reply that is not exactly ours is `nil`, never a crash.

import Foundation

/// Asks for one waiting item's detail line. Mirrors `ClientMsg::PushDetail`.
public struct ClientPushDetail: Encodable, Equatable {
    let type_ = "push_detail"
    public let itemRef: String

    public init(itemRef: String) { self.itemRef = itemRef }

    enum CodingKeys: String, CodingKey {
        case type_ = "type"
        case itemRef = "item_ref"
    }
}

/// How an item that left the waiting list ended, as `push_detail` reports it for 10 minutes.
public struct PushEndedWire: Equatable, Sendable {
    public enum How: String, Sendable { case answered, dismissed, timedOut = "timed_out", cancelled, ended }

    public let how: How
    public let byDevice: String?
    public let byHost: String?
    public let at: Date

    public init(how: How, byDevice: String? = nil, byHost: String? = nil, at: Date) {
        self.how = how
        self.byDevice = byDevice
        self.byHost = byHost
        self.at = at
    }

    /// `nil` unless `value` is an object with a known `how` and a readable `at`.
    static func parse(_ value: Any?) -> PushEndedWire? {
        guard let json = value as? [String: Any],
              let how = (json["how"] as? String).flatMap(How.init(rawValue:)),
              let at = (json["at"] as? String).flatMap(PushWireDates.parse)
        else { return nil }
        return PushEndedWire(how: how, byDevice: json["by_device"] as? String,
                             byHost: json["by_host"] as? String, at: at)
    }
}

/// The answer to `push_detail`.
public struct PushDetailWire: Equatable, Sendable {
    /// A reply larger than this is not ours: the real one is a few hundred bytes.
    public static let maxFrameBytes = 16 * 1024
    /// The daemon cuts the line at 140 characters; a longer one is cut here too.
    public static let maxTextCharacters = 140

    public let itemRef: String
    /// Whether the item still waits on the operator.
    public let waiting: Bool
    /// The first line of the item's question, PR title or decision prompt; `nil` when the daemon
    /// withholds it (a work host, PHI, a work owner, a sensitive tag), which is the common case.
    public let text: String?
    public let host: String?
    /// The focus tag of the session an approval waits in; `nil` for any other item or when withheld.
    public let tag: String?
    /// This device may answer the item here; absent on the wire means no.
    public let mayAnswer: Bool
    /// A decision's request id.
    public let requestId: String?
    /// How the item ended, for 10 minutes after; `nil` while it waits or when the primary no longer knows.
    public let ended: PushEndedWire?

    public init(itemRef: String, waiting: Bool, text: String?, host: String?, tag: String? = nil,
                mayAnswer: Bool = false, requestId: String? = nil, ended: PushEndedWire? = nil) {
        self.itemRef = itemRef
        self.waiting = waiting
        self.text = text
        self.host = host
        self.tag = tag
        self.mayAnswer = mayAnswer
        self.requestId = requestId
        self.ended = ended
    }

    /// The `push_detail` frame in `data`, or `nil` if it is oversized, not JSON, not a
    /// `push_detail`, or lacks a string `item_ref` and a boolean `waiting`.
    public static func parse(_ data: Data) -> PushDetailWire? {
        guard data.count <= maxFrameBytes,
              let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              json["type"] as? String == "push_detail",
              let itemRef = json["item_ref"] as? String,
              let waiting = json["waiting"] as? Bool
        else { return nil }
        let text = (json["text"] as? String).map { String($0.prefix(maxTextCharacters)) }
        return PushDetailWire(itemRef: itemRef, waiting: waiting, text: text, host: json["host"] as? String,
                              tag: (json["tag"] as? String).flatMap { ApprovalLink.isValidTag($0) ? $0 : nil },
                              mayAnswer: json["may_answer"] as? Bool ?? false,
                              requestId: json["request_id"] as? String,
                              ended: PushEndedWire.parse(json["ended"]))
    }
}
