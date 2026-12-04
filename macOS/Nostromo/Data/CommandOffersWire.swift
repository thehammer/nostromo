import Foundation

/// The offered-command wire (`command_offers_v1`, `docs/terminal.md` "Offered commands"): the daemon pushes
/// `command_offers {tag, offers}` (the focus's FULL list, replacing what the app held) to a connection that
/// declared `command_offers_ui`, and the app sends `command_offers_set_enabled {enabled}`. Running an offer
/// is a `run_command_start` with an offer source (`RunCommandClientMessage.startOffer`).
/// Pinned by the golden files in `tests/fixtures/command_offers/`.
///
/// An offer's `command` is text an agent wrote: it is never logged or written to disk here, and never
/// altered. The card shows it through `RunVisibleText.visible`; the run sends the SHA-256 of these exact bytes.

/// Where an offer stands (`state`). `pending` is never sent. A state this app does not know is
/// `unknown`: it is not runnable, copy only.
enum CommandOfferState: Equatable {
    case live
    case expiredSession
    case expired
    case replaced
    case notRunnableHere
    /// The operator switch is off.
    case disabled
    case unknown(String)

    init(wire: String) {
        switch wire {
        case "live": self = .live
        case "expired_session": self = .expiredSession
        case "expired": self = .expired
        case "replaced": self = .replaced
        case "not_runnable_here": self = .notRunnableHere
        case "disabled": self = .disabled
        default: self = .unknown(wire)
        }
    }

    var isLive: Bool { self == .live }
}

/// One offer as the daemon describes it.
struct CommandOffer: Equatable {
    let offerId: String
    /// The `tool_use.id` of the offering call: how a card in the transcript finds its offer.
    let toolUseId: String
    /// The stored text, byte for byte.
    let command: String
    let note: String?
    let agent: String
    let cwd: String
    let offeredAt: Date?
    let runnableAfter: Date?
    let expiresAt: Date?
    let state: CommandOfferState
}

/// `command_offers`: every offer of one focus, whole.
struct CommandOffersFrame: Equatable {
    static let wireType = "command_offers"

    let tag: String
    let offers: [CommandOffer]

    /// Decoded leniently: an unknown field is ignored, a missing optional one is nil, an offer without an id,
    /// a `tool_use_id` or a command is dropped (a card could not be matched to it, or there is nothing to
    /// show). A frame that is not an object with a `tag` is nil.
    static func decode(raw: Data) -> CommandOffersFrame? {
        guard let json = try? JSONSerialization.jsonObject(with: raw) as? [String: Any],
              let tag = json["tag"] as? String else { return nil }
        let items = json["offers"] as? [[String: Any]] ?? []
        return CommandOffersFrame(tag: tag, offers: items.compactMap(offer))
    }

    private static func offer(_ json: [String: Any]) -> CommandOffer? {
        guard let offerId = json["offer_id"] as? String, let toolUseId = json["tool_use_id"] as? String,
              let command = json["command"] as? String else { return nil }
        return CommandOffer(offerId: offerId, toolUseId: toolUseId, command: command,
                            note: json["note"] as? String,
                            agent: json["agent"] as? String ?? "",
                            cwd: json["cwd"] as? String ?? "",
                            offeredAt: (json["offered_at"] as? String).flatMap(StagingTimestamp.parse),
                            runnableAfter: (json["runnable_after"] as? String).flatMap(StagingTimestamp.parse),
                            expiresAt: (json["expires_at"] as? String).flatMap(StagingTimestamp.parse),
                            state: CommandOfferState(wire: json["state"] as? String ?? ""))
    }
}

/// Every offered-command frame this app sends other than a run.
enum CommandOffersClientMessage: Equatable {
    /// The operator switch ("Let Agents Offer Commands to Run"), per connection.
    case setEnabled(Bool)

    var wireType: String { "command_offers_set_enabled" }

    var jsonObject: [String: Any] {
        switch self {
        case .setEnabled(let enabled): return ["type": wireType, "enabled": enabled]
        }
    }

    func encoded() -> Data? {
        try? JSONSerialization.data(withJSONObject: jsonObject, options: [.sortedKeys])
    }
}
