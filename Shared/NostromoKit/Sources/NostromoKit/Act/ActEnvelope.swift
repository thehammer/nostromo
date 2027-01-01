// A signed Act action as it goes onto the wire: a value holder. It builds nothing and sends nothing (the one
// sender is `DeviceActClient`); `ActSendState` keeps it so a Retry re-sends the same bytes. Not guarded for
// tvOS: it is data only, and the send-state types that hold it are needed by the read-only queue models.

import Foundation

/// A signed action, as it goes onto the wire. Re-sending it re-sends the same bytes: the same
/// action id, the same `created_at_ms`, the same signature.
public struct ActEnvelope: Equatable {
    public let kind: ActKind
    public let host: String
    public let tag: String
    public let actionId: String
    public let createdAtMs: UInt64
    let message: Message

    /// Whether the envelope still holds picture bytes (only while the message may be retried).
    public var carriesImageData: Bool {
        if case .send(let send) = message { return send.images?.isEmpty == false }
        return false
    }

    /// The same envelope without picture bytes: what stays once nothing can be re-sent.
    public func withoutImageData() -> ActEnvelope {
        guard case .send(var send) = message, send.images != nil else { return self }
        send.images = nil
        return ActEnvelope(kind: kind, host: host, tag: tag, actionId: actionId, createdAtMs: createdAtMs,
                           message: .send(send))
    }

    enum Message: Equatable {
        case send(ClientDeviceActSend)
        case stop(ClientDeviceActStop)
        case answer(ClientDeviceActAnswer)
        case approve(ClientDeviceActApprove)
        case decide(ClientDeviceActDecide)
        case perriQueue(ClientDeviceActPerriQueue)
        case perriStart(ClientDeviceActPerriStart)
        case perriDecide(ClientDeviceActPerriDecide)
        case perriAuto(ClientDeviceActPerriAuto)
        case sessionCreate(ClientDeviceActCreateSession)
    }
}
