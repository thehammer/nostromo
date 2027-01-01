// NostromoKit — ActProof.swift
//
// The canonical bytes a device signs for the Act tier, byte for byte the daemon's
// (`src/ipc/act/proof.rs`), and the clock they are stamped with. The golden test recomputes the
// daemon's own fixtures from these.
//
//   grant:  "nostromo-act-grant/1\n{device_id}\n{grant_id}\n{challenge}\n{key_id}"
//   rotate: "nostromo-rotate/1\n{device_id}\n{request_id}\n{server_pin}" (T3: securing the token)
//   action: "nostromo-act/1\n{kind}\n{device_id}\n{host}\n{tag}\n{action_id}\n{created_at_ms}\n{base64url(sha256(body))}"
//
// Every field that goes into the bytes is refused when it holds a control character, so two
// different field lists cannot encode to the same bytes.

import Foundation
import CryptoKit

public enum ActProofError: Error, Equatable {
    /// A field holds a control character.
    case controlCharacter
}

/// Which signed action a frame is: the `kind` in its canonical bytes.
public enum ActKind: String, Equatable {
    case send
    case stop
    case answer
    /// Allow once or Deny of a waiting tool-permission prompt.
    case approve
    /// One of the choices of a decision, or Dismiss.
    case decide
    /// A send that carries pictures (the text-only send stays `send`).
    case sendImages = "send_images"
    /// A defer, ignore, hold or unhide of a PR in the Perri queue (`tag` is `"perri"`).
    case perriQueue = "perri_queue"
    /// Start Perri's review on a personal Mac (`tag` is `"perri"`).
    case perriStart = "perri_start"
    /// The operator's answer to one of Perri's decisions (`tag` is `"perri"`).
    case perriDecide = "perri_decide"
    /// Turn Perri's auto mode on on a personal Mac, or keep it on (`tag` is `"perri"`).
    case perriAuto = "perri_auto"
    /// A phone asks the primary for a code to pair its Apple Watch (`host` and `tag` empty, body = the
    /// nonce). Not a session action: the primary answers it itself.
    case pairWatch = "pair_watch"
    /// Start a session on a personal Mac (`tag` is `"new_session"`: there is no session yet).
    case sessionCreate = "session_create"
}

public enum ActProof {

    public static func grantBytes(deviceId: String, grantId: String, challenge: String,
                                  keyId: String) throws -> Data {
        let text = try "nostromo-act-grant/1\n\(clean(deviceId))\n\(clean(grantId))\n\(clean(challenge))\n\(clean(keyId))"
        return Data(text.utf8)
    }

    /// What the Act key signs to secure this device's token: `server_pin` is the pin of the listener
    /// actually connected to (`sha256/…`). Vector: `tests/fixtures/tls/rotate-proof-vector.json`.
    public static func rotateBytes(deviceId: String, requestId: String, serverPin: ServerPin) throws -> Data {
        let text = try "nostromo-rotate/1\n\(clean(deviceId))\n\(clean(requestId))\n\(clean(serverPin.value))"
        return Data(text.utf8)
    }

    public static func actionBytes(kind: ActKind, deviceId: String, host: String, tag: String,
                                   actionId: String, createdAtMs: UInt64, body: Data) throws -> Data {
        let text = try "nostromo-act/1\n\(kind.rawValue)\n\(clean(deviceId))\n\(clean(host))\n\(clean(tag))\n\(clean(actionId))\n\(createdAtMs)\n\(bodyHash(body))"
        return Data(text.utf8)
    }

    /// `base64url(sha256(body))`, no padding.
    public static func bodyHash(_ body: Data) -> String {
        base64url(Data(SHA256.hash(data: body)))
    }

    /// `send`: the text, UTF-8.
    public static func sendBody(text: String) -> Data { Data(text.utf8) }

    /// `send_images`: `"nostromo-act-send-images/1\n{count}\n"`, one `"{media_type}\t{source}\t{byte_len}\t{sha256_b64url}\n"`
    /// per picture in order (of the decoded bytes), then the text.
    public static func sendImagesBody(text: String, images: [PreparedImage]) -> Data {
        var body = "nostromo-act-send-images/1\n\(images.count)\n"
        for image in images {
            body += "\(image.mediaType)\t\(image.source.rawValue)\t\(image.byteCount)\t\(image.sha256)\n"
        }
        body += text
        return Data(body.utf8)
    }

    /// `pair_watch`: the nonce as sent (its base64url text), UTF-8: `src/ipc/device_hub.rs` hashes `nonce.as_bytes()`.
    public static func pairWatchBody(nonce: String) -> Data { Data(nonce.utf8) }

    /// `stop`: the turn id, or nothing.
    public static func stopBody(turnId: String?) -> Data { Data((turnId ?? "").utf8) }

    /// `answer`: `"{tool_use_id or ''}\n{turn_id}\n{block_index}\n{option_index}\n{option_label}"`.
    public static func answerBody(toolUseId: String?, turnId: String, blockIndex: Int, optionIndex: Int,
                                  optionLabel: String) -> Data {
        Data("\(toolUseId ?? "")\n\(turnId)\n\(blockIndex)\n\(optionIndex)\n\(optionLabel)".utf8)
    }

    /// `approve`: `"{card_id}\n{card_digest}\n{answer}\n{nonce}"`. `cardDigest` is the one the phone
    /// computed from what it drew, never the frame's.
    public static func approveBody(cardId: String, cardDigest: String, answer: ApprovalChoice,
                                   nonce: String) -> Data {
        Data("\(cardId)\n\(cardDigest)\n\(answer.rawValue)\n\(nonce)".utf8)
    }

    /// `decide`: `"{request_id}\n{card_digest}\n{answer}"`, `answer` being `choice:{id}` or `dismiss`.
    /// `cardDigest` is the one the phone computed from what it drew, never the frame's.
    public static func decideBody(requestId: String, cardDigest: String, answer: DeviceDecideAnswer) -> Data {
        Data("\(requestId)\n\(cardDigest)\n\(answer.bodyText)".utf8)
    }

    /// `perri_start`: the fixed word, for the verb names nothing but its host.
    /// Vector: `tests/fixtures/act/perri-start-signed-bytes.json`.
    public static func perriStartBody() -> Data { Data("perri_start".utf8) }

    /// `perri_decide`: `"{decision_id}\n{card_digest}\n{review_digest}\n{answer}\n{nonce}"`. Both digests are
    /// the ones the phone computed from what it drew, never the frame's.
    /// Vector: `tests/fixtures/act/perri-decide-signed-bytes.json`.
    public static func perriDecideBody(decisionId: String, cardDigest: String, reviewDigest: String,
                                       answer: PerriDecideAnswer, nonce: String) -> Data {
        Data("\(decisionId)\n\(cardDigest)\n\(reviewDigest)\n\(answer.rawValue)\n\(nonce)".utf8)
    }

    /// `perri_auto`: `"{op}\n{scope_digest}"`, the digest being that of the rules this phone showed.
    /// Vector: `tests/fixtures/act/perri-auto-signed-bytes.json`.
    public static func perriAutoBody(op: PerriAutoOp, scopeDigest: String) -> Data {
        Data("\(op.rawValue)\n\(scopeDigest)".utf8)
    }

    /// The `tag` a `session_create` is signed for.
    public static let newSessionTag = "new_session"

    /// `session_create`: agent, project, model, effort and label in that order, byte for byte
    /// `src/ipc/act/session.rs`. An absent field is `"-\n"`, a present one `"{utf8 byte length}:{value}\n"`.
    /// Vectors: `tests/fixtures/act/session-create-signed-bytes.json`.
    public static func sessionCreateBody(agent: String, project: String?, model: String?, effort: String?,
                                         label: String?) -> Data {
        let fields: [String?] = [agent, project, model, effort, label]
        let text = fields.map { field in field.map { "\($0.utf8.count):\($0)\n" } ?? "-\n" }.joined()
        return Data(text.utf8)
    }

    /// The `tag` every Perri verb is signed for: they are about no session.
    public static let perriQueueTag = "perri"

    /// `perri_queue`: `"{op}\n{repo}\n{number}\n{until or -}\n{flags}\n{b64url sha256(reason)}\n{b64url sha256(deferred_to)}"`,
    /// byte for byte `src/ipc/act/perri_queue.rs`. `flags` is `resurface_on_new_head` then `until_head_changes`,
    /// each `0` or `1`; an absent flag is its default, `1`. A reason or person that is absent digests as the
    /// empty text. Vectors: `tests/fixtures/act/perri-queue-signed-bytes.json`.
    public static func perriQueueBody(op: PerriQueueVerb, repo: String, number: Int, until: String?,
                                      flags: PerriQueueFlags, reason: String?, deferredTo: String?) -> Data {
        let fields = [
            op.rawValue, repo, String(number), until ?? "-", flags.bits,
            digest(reason), digest(deferredTo),
        ]
        return Data(fields.joined(separator: "\n").utf8)
    }

    private static func digest(_ text: String?) -> String { bodyHash(Data((text ?? "").utf8)) }

    static func base64url(_ data: Data) -> String {
        data.base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
    }

    private static func clean(_ field: String) throws -> String {
        if field.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) {
            throw ActProofError.controlCharacter
        }
        return field
    }
}

/// A lowercase UUID v4, the form the daemon accepts as an action id.
public enum ActionID {
    public static func new() -> String { UUID().uuidString.lowercased() }
}

/// The key's names on the wire and on screen, from its X9.63 public point (65 bytes).
public enum ActFingerprint {
    /// The first 16 characters of base64url(SHA-256(x963)): names a key on the wire.
    public static func keyId(_ x963: Data) -> String {
        String(ActProof.bodyHash(x963).prefix(16))
    }

    /// What a human compares: the first 64 bits of SHA-256(x963) as 16 upper-case hex digits in four
    /// groups (`4F2A 91C3 7B10 E5D2`). The same string the Mac, the CLI and every frame show.
    public static func display(_ x963: Data) -> String {
        let hex = SHA256.hash(data: x963).prefix(8).map { String(format: "%02X", $0) }.joined()
        return stride(from: 0, to: hex.count, by: 4).map { i in
            let start = hex.index(hex.startIndex, offsetBy: i)
            return String(hex[start..<hex.index(start, offsetBy: 4)])
        }.joined(separator: " ")
    }
}

/// The time an action is stamped with and the time it is held to.
///
/// `createdAtMs()` is the primary's time: the offset from the last `server_time_ms` the primary
/// sent, carried forward by the monotonic clock (so a wall-clock jump after the sync changes
/// nothing). Before any sync it is the device's own wall clock. The 110 s rule uses monotonic
/// instants only (`now()`), never the wall clock.
public final class ActClock {
    /// The longest an action may wait, from the tap, before the phone refuses to transmit it. The
    /// daemon's own expiry is two minutes on its clock.
    public static let transmitWindow: Duration = .seconds(110)
    /// The longest an Allow or Deny may wait, from the signature, before the phone stops sending it
    /// (the daemon's expiry for this kind is 60 s).
    public static let approveWindow: Duration = .seconds(60)

    private let wallMs: () -> UInt64
    private let monotonic: () -> ContinuousClock.Instant
    private var anchor: (serverMs: UInt64, at: ContinuousClock.Instant)?

    public init(wallMs: @escaping () -> UInt64 = { UInt64(max(0, Date().timeIntervalSince1970 * 1000)) },
                monotonic: @escaping () -> ContinuousClock.Instant = { ContinuousClock.now }) {
        self.wallMs = wallMs
        self.monotonic = monotonic
    }

    /// The monotonic now.
    public func now() -> ContinuousClock.Instant { monotonic() }

    /// Time of the primary, from `server_time_ms` in a frame just received.
    public func sync(serverTimeMs: UInt64) {
        guard serverTimeMs > 0 else { return }
        anchor = (serverTimeMs, monotonic())
    }

    /// Milliseconds since the epoch on the primary's clock.
    public func createdAtMs() -> UInt64 {
        guard let anchor else { return wallMs() }
        let elapsed = monotonic() - anchor.at
        let (seconds, attoseconds) = elapsed.components
        let ms = max(0, seconds * 1000 + attoseconds / 1_000_000_000_000_000)
        return anchor.serverMs + UInt64(ms)
    }

    /// Whether `tappedAt` is still within the transmit window.
    public func isWithinWindow(since tappedAt: ContinuousClock.Instant) -> Bool {
        monotonic() - tappedAt < Self.transmitWindow
    }

    /// Whether `signedAt` is still within the 60 s an approval may be sent.
    public func isWithinApproveWindow(since signedAt: ContinuousClock.Instant) -> Bool {
        monotonic() - signedAt < Self.approveWindow
    }
}
