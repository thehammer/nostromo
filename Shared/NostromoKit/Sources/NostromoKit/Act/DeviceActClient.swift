#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — DeviceActClient.swift
//
// The only client that may send the Act verbs. It is the one file in NostromoKit and the iOS app
// that names `ClientDeviceAct*` or a `device_act_*` wire type (`tests/ios_policy` holds the rest
// of the tree to that), so every transmission of an Act verb passes the guards below and nothing
// else can write one onto the socket.
//
// It builds, signs and sends:
//   * the grant's confirmation (once, with the key just made);
//   * send, stop, answer and Start review (signed with the Act session's signer);
//   * an answer to one of Perri's decisions (signed; one that posts, with its own fresh Face ID);
//   * a new session on a Mac (signed with the Act session's signer), and the read of that Mac's choices;
//   * a status read for actions that may be in doubt, and the read of a drafted review (not signed,
//     not actions);
//   * Perri's auto mode on or kept on (signed, its own fresh Face ID), and off (not signed: the kill switch);
//   * a request for a code to pair this phone's Apple Watch (signed, `pair_watch`; its own fresh Face ID).
//
// And only when: the app is in the foreground (`scenePhase == .active`), the transport is
// connected, and the primary's Welcome lists `"act"`. Send, stop, answer and Start review also
// need the Act session unlocked. A refusal here sends nothing at all. The client never sends on its own: every
// call is the consequence of an operator's tap (or a Retry tap) in the caller.

import Foundation

/// Why nothing was transmitted.
public enum ActTransmitRefusal: Equatable {
    case notActive
    case locked
    case disconnected
    case noActFeature
}

public enum ActSignError: Error, Equatable {
    /// This device has no credential (so no device id to sign for).
    case noIdentity
    /// A question index that does not fit the wire (never from a decoded frame).
    case badQuestion
    /// The answer posts a review whose text this phone has not shown.
    case notReviewed
}

@MainActor
public final class DeviceActClient {
    private let transport: any DaemonTransport
    private let session: ActSession
    private let clock: ActClock
    private let deviceId: () -> String?

    public init(transport: any DaemonTransport, session: ActSession, clock: ActClock,
                deviceId: @escaping () -> String?) {
        self.transport = transport
        self.session = session
        self.clock = clock
        self.deviceId = deviceId
    }

    // MARK: - Guards

    /// What stops a state-changing verb right now, or nil when it may go.
    public var refusal: ActTransmitRefusal? {
        if let read = readRefusal { return read }
        if !session.isUnlocked { return .locked }
        return nil
    }

    /// What stops a read (the grant's confirmation, a status) right now.
    var readRefusal: ActTransmitRefusal? {
        if session.scenePhase != .active { return .notActive }
        if !transport.connected { return .disconnected }
        if !transport.features.contains(ActClient.feature) { return .noActFeature }
        return nil
    }

    /// Whether the primary takes pictures in a send (`Welcome.features` lists `device_act_images_v1`).
    public var primaryServesImages: Bool { transport.features.contains(ActClient.imagesFeature) }

    /// Whether the primary serves the Act verbs at all.
    public var primaryServesAct: Bool { transport.features.contains(ActClient.feature) }

    // MARK: - Signing

    /// A send. With pictures it is kind `send_images` (the signature covers each picture's digest);
    /// without, exactly the text-only send of before.
    func signSend(host: String, tag: String, text: String, images: [PreparedImage] = [],
                  signer: any ActSigner) throws -> ActEnvelope {
        let kind: ActKind = images.isEmpty ? .send : .sendImages
        let body = images.isEmpty ? ActProof.sendBody(text: text)
                                  : ActProof.sendImagesBody(text: text, images: images)
        let (id, at, sig) = try sign(kind, host: host, tag: tag, body: body, signer: signer)
        let proof = ActProofWire(actionId: id, createdAtMs: at, sig: sig)
        let wireImages: [ClientDeviceActImage]? = images.isEmpty ? nil : images.map {
            ClientDeviceActImage(mediaType: $0.mediaType, source: $0.source.rawValue,
                                 data: $0.data.base64EncodedString())
        }
        return ActEnvelope(kind: kind, host: host, tag: tag, actionId: id, createdAtMs: at,
                           message: .send(ClientDeviceActSend(host: host, tag: tag, text: text,
                                                              images: wireImages, proof: proof)))
    }

    func signStop(host: String, tag: String, turnId: String?, signer: any ActSigner) throws -> ActEnvelope {
        let (id, at, sig) = try sign(.stop, host: host, tag: tag, body: ActProof.stopBody(turnId: turnId), signer: signer)
        let proof = ActProofWire(actionId: id, createdAtMs: at, sig: sig)
        return ActEnvelope(kind: .stop, host: host, tag: tag, actionId: id, createdAtMs: at,
                           message: .stop(ClientDeviceActStop(host: host, tag: tag, turnId: turnId, proof: proof)))
    }

    func signAnswer(host: String, tag: String, question: QuestionKey, option: QuestionOption,
                    signer: any ActSigner) throws -> ActEnvelope {
        guard let wireBlock = UInt32(exactly: question.blockIndex),
              let wireOption = UInt32(exactly: option.index) else { throw ActSignError.badQuestion }
        let body = ActProof.answerBody(toolUseId: question.toolUseId, turnId: question.turnId,
                                       blockIndex: question.blockIndex, optionIndex: option.index,
                                       optionLabel: option.label)
        let (id, at, sig) = try sign(.answer, host: host, tag: tag, body: body, signer: signer)
        let proof = ActProofWire(actionId: id, createdAtMs: at, sig: sig)
        let message = ClientDeviceActAnswer(
            host: host, tag: tag, toolUseId: question.toolUseId, turnId: question.turnId,
            blockIndex: wireBlock, optionIndex: wireOption,
            optionLabel: option.label, proof: proof)
        return ActEnvelope(kind: .answer, host: host, tag: tag, actionId: id, createdAtMs: at,
                           message: .answer(message))
    }

    /// An Allow once or a Deny of `card`. The body carries the digest the PHONE computed from what
    /// it drew (`card.localDigest`), never the frame's `card_digest`. The only answers that exist
    /// are `ApprovalChoice`'s two. The caller refuses to ask for Allow on a card that does not allow it.
    func signApprove(host: String, tag: String, card: ApprovalCardModel, answer: ApprovalChoice,
                     signer: any ActSigner) throws -> ActEnvelope {
        let body = ActProof.approveBody(cardId: card.card.cardId, cardDigest: card.localDigest,
                                        answer: answer, nonce: card.card.nonce)
        let (id, at, sig) = try sign(.approve, host: host, tag: tag, body: body, signer: signer)
        let proof = ActProofWire(actionId: id, createdAtMs: at, sig: sig)
        let message = ClientDeviceActApprove(
            host: host, tag: tag, cardId: card.card.cardId, cardDigest: card.localDigest,
            nonce: card.card.nonce, answer: answer.rawValue, proof: proof)
        return ActEnvelope(kind: .approve, host: host, tag: tag, actionId: id, createdAtMs: at,
                           message: .approve(message))
    }

    /// An answer to a decision, or its Dismiss. The body carries the digest the PHONE computed from what
    /// it drew (`card.localDigest`), never the frame's. `host` is the host that owns the session (for
    /// the primary's own, its `Welcome.host`). The caller refuses to ask for a choice the card did not offer.
    func signDecide(card: DecisionCardModel, answer: DeviceDecideAnswer, host: String,
                    signer: any ActSigner) throws -> ActEnvelope {
        let digest = card.localDigest
        let body = ActProof.decideBody(requestId: card.card.requestId, cardDigest: digest, answer: answer)
        let (id, at, sig) = try sign(.decide, host: host, tag: card.card.tag, body: body, signer: signer)
        let proof = ActProofWire(actionId: id, createdAtMs: at, sig: sig)
        let message = ClientDeviceActDecide(host: host, tag: card.card.tag, requestId: card.card.requestId,
                                            cardDigest: digest, answer: answer, proof: proof)
        return ActEnvelope(kind: .decide, host: host, tag: card.card.tag, actionId: id, createdAtMs: at,
                           message: .decide(message))
    }

    /// A defer, ignore, hold or unhide of a PR in the primary's Perri queue. `host` is the primary's own
    /// name (`primaryHostName`); the verb is about no session, so it is signed for the tag `perri`.
    func signPerriQueue(host: String, op: PerriQueueVerb, repo: String, number: Int, reason: String?,
                        deferredTo: String?, until: String?, flags: PerriQueueFlags,
                        signer: any ActSigner) throws -> ActEnvelope {
        let body = ActProof.perriQueueBody(op: op, repo: repo, number: number, until: until, flags: flags,
                                           reason: reason, deferredTo: deferredTo)
        let (id, at, sig) = try sign(.perriQueue, host: host, tag: ActProof.perriQueueTag, body: body, signer: signer)
        let proof = ActProofWire(actionId: id, createdAtMs: at, sig: sig)
        let message = ClientDeviceActPerriQueue(
            host: host, op: op, repo: repo, number: number, reason: reason, deferredTo: deferredTo,
            until: until, resurfaceOnNewHead: flags.resurfaceOnNewHead, untilHeadChanges: flags.untilHeadChanges,
            proof: proof)
        return ActEnvelope(kind: .perriQueue, host: host, tag: ActProof.perriQueueTag, actionId: id,
                           createdAtMs: at, message: .perriQueue(message))
    }

    /// A start of Perri's review on `host`, a personal satellite. It names nothing but the Mac.
    func signPerriStart(host: String, signer: any ActSigner) throws -> ActEnvelope {
        let tag = ActProof.perriQueueTag
        let (id, at, sig) = try sign(.perriStart, host: host, tag: tag, body: ActProof.perriStartBody(), signer: signer)
        let proof = ActProofWire(actionId: id, createdAtMs: at, sig: sig)
        return ActEnvelope(kind: .perriStart, host: host, tag: tag, actionId: id, createdAtMs: at,
                           message: .perriStart(ClientDeviceActPerriStart(host: host, proof: proof)))
    }

    /// A new session on `host`, a personal Mac. The only builder of `device_act_session_create`.
    func signSessionCreate(host: String, request: NewSessionRequest, signer: any ActSigner) throws -> ActEnvelope {
        let tag = ActProof.newSessionTag
        let body = ActProof.sessionCreateBody(agent: request.agent, project: request.project, model: request.model,
                                              effort: request.effort, label: request.label)
        let (id, at, sig) = try sign(.sessionCreate, host: host, tag: tag, body: body, signer: signer)
        let message = ClientDeviceActSessionCreate(
            host: host, agent: request.agent, project: request.project, model: request.model,
            effort: request.effort, label: request.label, proof: ActProofWire(actionId: id, createdAtMs: at, sig: sig))
        return ActEnvelope(kind: .sessionCreate, host: host, tag: tag, actionId: id, createdAtMs: at,
                           message: .sessionCreate(message))
    }

    /// An answer to one of Perri's decisions on `host`. The body carries the digests the PHONE computed from
    /// what it drew (`card.localDigest`, `card.reviewDigest(for:)`), never the frame's `card_digest`. The only
    /// answers that exist are `PerriDecideAnswer`'s three. The caller refuses to ask for one the card does not allow.
    func signPerriDecide(card: PerriDecisionCardModel, answer: PerriDecideAnswer, host: String,
                         signer: any ActSigner) throws -> ActEnvelope {
        guard let reviewDigest = card.reviewDigest(for: answer) else { throw ActSignError.notReviewed }
        let tag = ActProof.perriQueueTag
        let body = ActProof.perriDecideBody(decisionId: card.card.id, cardDigest: card.localDigest,
                                            reviewDigest: reviewDigest, answer: answer, nonce: card.card.nonce)
        let (id, at, sig) = try sign(.perriDecide, host: host, tag: tag, body: body, signer: signer)
        let message = ClientDeviceActPerriDecide(
            host: host, decisionId: card.card.id, cardDigest: card.localDigest, reviewDigest: reviewDigest,
            nonce: card.card.nonce, answer: answer, proof: ActProofWire(actionId: id, createdAtMs: at, sig: sig))
        return ActEnvelope(kind: .perriDecide, host: host, tag: tag, actionId: id, createdAtMs: at,
                           message: .perriDecide(message))
    }

    /// Perri's auto mode on on `host`, or kept on. The body carries the digest of the rules this phone SHOWED:
    /// `rules` is what the sheet drew, never the frame's version or digest.
    func signPerriAuto(host: String, op: PerriAutoOp, rules: PerriAutoRules,
                       signer: any ActSigner) throws -> ActEnvelope {
        let tag = ActProof.perriQueueTag
        let digest = rules.scopeDigest
        let body = ActProof.perriAutoBody(op: op, scopeDigest: digest)
        let (id, at, sig) = try sign(.perriAuto, host: host, tag: tag, body: body, signer: signer)
        let message = ClientDeviceActPerriAuto(host: host, op: op, scopeDigest: digest,
                                               proof: ActProofWire(actionId: id, createdAtMs: at, sig: sig))
        return ActEnvelope(kind: .perriAuto, host: host, tag: tag, actionId: id, createdAtMs: at,
                           message: .perriAuto(message))
    }

    /// A request for a code to pair this phone's Apple Watch: kind `pair_watch`, empty host and tag, body =
    /// `nonce` (16 or more random bytes, base64url). The only builder of `device_act_pair_watch`.
    func signPairWatch(nonce: String, signer: any ActSigner) throws -> ClientDeviceActPairWatch {
        let (id, at, sig) = try sign(.pairWatch, host: "", tag: "", body: ActProof.pairWatchBody(nonce: nonce),
                                     signer: signer)
        return ClientDeviceActPairWatch(nonce: nonce, proof: ActProofWire(actionId: id, createdAtMs: at, sig: sig))
    }

    /// Whether the primary takes a change to its Perri queue (`Welcome.features` lists `act_perri_queue_v1`).
    public var primaryServesPerriQueue: Bool { transport.features.contains(ActClient.perriQueueFeature) }

    /// Whether the primary takes a decision answer (`Welcome.features` lists `act_decide_v1`).
    public var primaryServesDecisions: Bool { transport.features.contains(ActClient.decideFeature) }

    /// The name the primary answers to in a signed decision of its own sessions (`Welcome.host`).
    public var primaryHostName: String? { transport.primaryHostName }

    // MARK: - Sending

    /// Sends the signed action. Nothing goes, and the reason says why, unless every guard holds.
    @discardableResult
    func transmit(_ envelope: ActEnvelope) -> ActTransmitRefusal? {
        // An Allow, a decision answer, a queue change, an answer to Perri or her auto mode is proven by its own
        // fresh Face ID, not by the Act session, so it needs only the guards of a read; every other verb needs the session
        // unlocked. (Leaving one of Perri's decisions is signed with the session's signer; it posts nothing,
        // and once signed it may go on reconnect within its minute like the others.)
        let ownFaceID: Set<ActKind> = [.approve, .decide, .perriQueue, .perriDecide, .perriAuto]
        if let refusal = ownFaceID.contains(envelope.kind) ? readRefusal : refusal { return refusal }
        switch envelope.message {
        case .send(let message):     transport.send(message)
        case .stop(let message):     transport.send(message)
        case .answer(let message):   transport.send(message)
        case .approve(let message):  transport.send(message)
        case .decide(let message):   transport.send(message)
        case .perriQueue(let message): transport.send(message)
        case .perriStart(let message): transport.send(message)
        case .perriDecide(let message): transport.send(message)
        case .perriAuto(let message): transport.send(message)
        case .sessionCreate(let message): transport.send(message)
        }
        return nil
    }

    /// Turns Perri's auto mode off on `host`. The kill switch: no signature, no Face ID, no Act. The daemon
    /// tells the same `actionId` its first result again, so sending it twice turns nothing off twice.
    @discardableResult
    func sendPerriAutoOff(host: String, actionId: String) -> ActTransmitRefusal? {
        if session.scenePhase != .active { return .notActive }
        if !transport.connected { return .disconnected }
        transport.send(ClientDevicePerriAutoOff(host: host, actionId: actionId))
        return nil
    }

    /// Sends a signed watch-pairing request. Like an Allow it is proven by its own fresh Face ID, not by the
    /// Act session, so it needs only the guards of a read.
    @discardableResult
    func transmitPairWatch(_ message: ClientDeviceActPairWatch) -> ActTransmitRefusal? {
        if let refusal = readRefusal { return refusal }
        transport.send(message)
        return nil
    }

    /// Asks where the device's own actions stand on `host` (a read; at most 20 ids a frame).
    @discardableResult
    func requestStatus(host: String, actionIds: [String]) -> ActTransmitRefusal? {
        if let refusal = readRefusal { return refusal }
        for start in stride(from: 0, to: actionIds.count, by: ActClient.statusBatch) {
            let ids = Array(actionIds[start..<min(start + ActClient.statusBatch, actionIds.count)])
            transport.send(ClientDeviceActStatus(host: host, actionIds: ids))
        }
        return nil
    }

    /// Asks `host` for the drafted review of one decision (a read).
    @discardableResult
    func requestPerriReview(host: String, decisionId: String) -> ActTransmitRefusal? {
        if let refusal = readRefusal { return refusal }
        transport.send(ClientPerriReviewRead(host: host, decisionId: decisionId))
        return nil
    }

    /// Asks `host` for the choices it offers for a new session (a read).
    @discardableResult
    func requestNewSessionOptions(host: String, requestId: String) -> ActTransmitRefusal? {
        if let refusal = readRefusal { return refusal }
        transport.send(ClientNewSessionOptionsGet(host: host, requestId: requestId))
        return nil
    }

    /// The grant's confirmation. Not a state-changing action of the Act session: it needs no
    /// session, only the guards of a read.
    @discardableResult
    func confirmGrant(grantId: String, publicKey: Data, signature: Data) -> ActTransmitRefusal? {
        if let refusal = readRefusal { return refusal }
        transport.send(ClientDeviceActConfirm(grantId: grantId,
                                              publicKey: ActProof.base64url(publicKey),
                                              signature: ActProof.base64url(signature)))
        return nil
    }

    // MARK: - Private

    private func sign(_ kind: ActKind, host: String, tag: String, body: Data,
                      signer: any ActSigner) throws -> (id: String, at: UInt64, sig: String) {
        guard let deviceId = deviceId() else { throw ActSignError.noIdentity }
        let id = ActionID.new()
        let at = clock.createdAtMs()
        let bytes = try ActProof.actionBytes(kind: kind, deviceId: deviceId, host: host, tag: tag,
                                             actionId: id, createdAtMs: at, body: body)
        return (id, at, ActProof.base64url(try signer.sign(bytes)))
    }
}

enum ActClient {
    /// `Welcome.features` entry of a primary that serves the Act verbs.
    static let feature = "act"
    /// `Welcome.features` entry of a primary that takes pictures in a send.
    static let imagesFeature = "device_act_images_v1"
    /// `Welcome.features` entry of a primary that answers a decision for an accepted device.
    static let decideFeature = "act_decide_v1"
    /// `Welcome.features` entry of a primary that changes its Perri queue for an accepted device.
    static let perriQueueFeature = "act_perri_queue_v1"
    /// The daemon answers at most this many ids in one status read.
    static let statusBatch = 20
}

/// One option of a question: its index in the card and its label as shown.
public struct QuestionOption: Equatable {
    public let index: Int
    public let label: String

    public init(index: Int, label: String) {
        self.index = index
        self.label = label
    }
}
#endif
