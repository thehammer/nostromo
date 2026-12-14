// NostromoKit — DecisionCardStoreTests.swift
//
// How `DaemonStore` hands the decision card what it draws, from the frames the primary sends: the
// primary's own decision and a personal satellite's, the facts that make a card read-only, how a
// decision ended (and that the card stays to say so), and the Act answer path wired through the
// store's `DecisionActions`. A fake transport and a software key stand in for the edges.

import XCTest
import CryptoKit
@testable import NostromoKit

@MainActor
final class DecisionCardStoreTests: XCTestCase {

    private struct Rig {
        let store: DaemonStore
        let transport: ActFakeTransport
        let authenticator: FakeAuthenticator
        let privateKey: P256.Signing.PrivateKey
    }

    private func makeRig(features: Set<String> = ["act", "act_decide_v1"], primaryHost: String? = "sample-mac") throws -> Rig {
        let suite = "DecisionCardStoreTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite) }
        let transport = ActFakeTransport()
        transport.features = features
        transport.primaryHostName = primaryHost
        let key = P256.Signing.PrivateKey()
        let authenticator = FakeAuthenticator()
        let credential = DeviceCredential(token: "tok_test", deviceId: "dev_0000000000000000000000",
                                          serverId: "srv-1", name: "Sample iPhone")
        let store = DaemonStore(client: transport, cache: nil, chatCache: nil, scopeDefaults: defaults,
                                actKeyStore: SoftwareActKeyStore(key: key), actAuthenticator: authenticator,
                                actCredential: { credential })
        return Rig(store: store, transport: transport, authenticator: authenticator, privateKey: key)
    }

    private func request(_ id: String = "req-1", youMayAnswer: Bool = true, stays: DecisionStaysOnHost? = nil,
                         deadlineMs: UInt64? = ActRig.serverTimeMs + 600_000) -> ServerMsg {
        .decisionRequest(tag: "cody-1", requestId: id, prompt: "Ship it?", detail: "Soon.",
                         choices: [DecisionChoice(id: "yes", label: "Yes", detail: nil),
                                   DecisionChoice(id: "no", label: "No", detail: nil)],
                         contextPaneId: nil, deadlineMs: deadlineMs, youMayAnswer: youMayAnswer, staysOnHost: stays)
    }

    private func feed(_ rig: Rig, _ msg: ServerMsg, host: String? = nil) async {
        rig.transport.frames.send(HostedServerMsg(host: host, msg: msg))
        await actPump()
    }

    private func putAtAct(_ rig: Rig) async {
        rig.store.actSession.scenePhaseChanged(to: .active)
        let keyId = ActFingerprint.keyId(rig.privateKey.publicKey.x963Representation)
        rig.store.deviceActStore.handle(HostedServerMsg(host: nil, msg: .deviceActState(
            DeviceActStateWire(tier: .act, keyId: keyId, hostsAccepted: ["studio"],
                               serverTimeMs: ActRig.serverTimeMs, alert: nil))))
        await actPump()
    }

    // MARK: - What the card draws

    func testThePrimarysOwnDecisionIsCardedWithItsFactsAndTheWelcomeHost() async throws {
        let rig = try makeRig()
        await feed(rig, request())

        let ref = DecisionRef(host: nil, requestId: "req-1")
        let model = try XCTUnwrap(rig.store.decisionCardModel(ref: ref, confirming: nil))
        XCTAssertEqual(model.card.host, "sample-mac")
        XCTAssertEqual(model.prompt, "Ship it?")
        XCTAssertEqual(model.detail, "Soon.")
        XCTAssertEqual(model.choices.count, 2)
        XCTAssertEqual(model.card.deadlineMs, ActRig.serverTimeMs + 600_000)
        XCTAssertTrue(model.card.youMayAnswer)
        // Not at Act yet: read-only, and nothing could be signed.
        XCTAssertEqual(model.readOnlyReason, .needsAct)
        XCTAssertNotNil(rig.store.decisionCard(host: "sample-mac", requestId: "req-1"), "its own host name finds it too")
    }

    func testASatellitesDecisionCarriesItsFullContentAndHost() async throws {
        let rig = try makeRig()
        await feed(rig, request(), host: "studio")

        let model = try XCTUnwrap(rig.store.decisionCardModel(ref: DecisionRef(host: "studio", requestId: "req-1"),
                                                              confirming: nil))
        XCTAssertEqual(model.card.host, "studio")
        XCTAssertEqual(model.detail, "Soon.")
        XCTAssertEqual(model.choices.map(\.id), ["yes", "no"])
        XCTAssertNil(rig.store.decisionCard(host: nil, requestId: "req-1"), "a satellite's is not the primary's own")
    }

    func testACardWithoutYouMayAnswerOrWithStaysOnHostIsReadOnlyWhateverTheGrant() async throws {
        let rig = try makeRig()
        await putAtAct(rig)
        await feed(rig, request("a", youMayAnswer: false))
        await feed(rig, request("b", stays: .tooManyChoices))
        await feed(rig, request("c"))

        func reason(_ id: String) -> DecisionCardModel.ReadOnlyReason? {
            rig.store.decisionCardModel(ref: DecisionRef(host: nil, requestId: id), confirming: nil)?.readOnlyReason
        }
        XCTAssertEqual(reason("a"), .notOffered)
        XCTAssertEqual(reason("b"), .staysOnHost(.tooManyChoices))
        XCTAssertNil(reason("c"), "at Act, offered and unrestricted: answerable")
    }

    func testAPrimaryWithoutTheDecideFeatureLeavesEveryCardReadOnly() async throws {
        let rig = try makeRig(features: ["act"])
        await putAtAct(rig)
        await feed(rig, request())

        XCTAssertEqual(rig.store.decisionCardModel(ref: DecisionRef(host: nil, requestId: "req-1"),
                                                   confirming: nil)?.readOnlyReason, .needsAct)
    }

    func testAPrimaryThatSentNoHostNameCannotHaveItsDecisionsSigned() async throws {
        let rig = try makeRig(primaryHost: nil)
        await putAtAct(rig)
        await feed(rig, request())

        let model = try XCTUnwrap(rig.store.decisionCardModel(ref: DecisionRef(host: nil, requestId: "req-1"),
                                                              confirming: nil))
        XCTAssertNil(model.card.host)
        XCTAssertEqual(model.readOnlyReason, .needsAct)
        XCTAssertEqual(model.answerOnLine, "Answer it on your Mac")
    }

    // MARK: - How it ended

    func testADecisionThatEndedStaysAsACardWithHowItEnded() async throws {
        let rig = try makeRig()
        await feed(rig, request())
        await feed(rig, .decisionResolved(tag: "cody-1", requestId: "req-1", resolution: "answered", choiceId: "yes",
                                          byDevice: "Sample iPad"))

        XCTAssertTrue(rig.store.pendingDecisions.isEmpty)
        let model = try XCTUnwrap(rig.store.decisionCardModel(ref: DecisionRef(host: nil, requestId: "req-1"),
                                                              confirming: nil))
        guard case .ended(let record) = model.state else { return XCTFail("\(model.state)") }
        XCTAssertEqual(record.kind, .answered(byDevice: "Sample iPad"))
        XCTAssertTrue(model.isResolved)
        XCTAssertEqual(model.prompt, "Ship it?", "the card keeps what it drew")
    }

    func testASatellitesEndingIsKeptTheSameWay() async throws {
        let rig = try makeRig()
        await feed(rig, request(), host: "studio")
        await feed(rig, .decisionResolved(tag: "cody-1", requestId: "req-1", resolution: "timeout", choiceId: nil),
                   host: "studio")

        XCTAssertNil(rig.store.hostedDecisions["studio"])
        let model = try XCTUnwrap(rig.store.decisionCardModel(ref: DecisionRef(host: "studio", requestId: "req-1"),
                                                              confirming: nil))
        guard case .ended(let record) = model.state else { return XCTFail("\(model.state)") }
        XCTAssertEqual(record.kind, .timedOut)
    }

    func testADecisionNeverSeenHasNoCard() async throws {
        let rig = try makeRig()
        XCTAssertNil(rig.store.decisionCardModel(ref: DecisionRef(host: nil, requestId: "nope"), confirming: nil))
    }

    func testTheEndedCardsAreBounded() async throws {
        let rig = try makeRig()
        for i in 0..<(DaemonStore.maxEndedDecisionCards + 5) {
            await feed(rig, request("r\(i)"))
            await feed(rig, .decisionResolved(tag: "cody-1", requestId: "r\(i)", resolution: "dismissed", choiceId: nil))
        }
        XCTAssertNil(rig.store.decisionCard(host: nil, requestId: "r0"))
        XCTAssertNotNil(rig.store.decisionCard(host: nil, requestId: "r\(DaemonStore.maxEndedDecisionCards + 4)"))
        XCTAssertLessThanOrEqual(rig.store.decisionEndings.count, DaemonStore.maxEndedDecisionCards)
    }

    // MARK: - The answer path through the store

    func testAnAnswerFromTheCardIsSignedForThePrimarysHostAndTheCardReadsAnsweredFromThisDevice() async throws {
        let rig = try makeRig()
        await putAtAct(rig)
        await feed(rig, request())
        let ref = DecisionRef(host: nil, requestId: "req-1")
        let drawn = try XCTUnwrap(rig.store.decisionCardModel(ref: ref, confirming: .choice("yes"), gateOpen: true))
        XCTAssertNil(drawn.readOnlyReason)

        rig.store.decisionActions.answer(card: drawn, choice: drawn.card.choices[0])
        await actEventually("it is sent") { rig.transport.sends("device_act_decide").count == 1 }

        let frame = try XCTUnwrap(rig.transport.sends("device_act_decide").first)
        XCTAssertEqual(frame["host"] as? String, "sample-mac")
        XCTAssertEqual(frame["request_id"] as? String, "req-1")
        let actionId = try XCTUnwrap((frame["proof"] as? [String: Any])?["action_id"] as? String)

        rig.transport.frames.send(actResultFrame(actionId, .answered, host: "sample-mac", by: "Sample iPhone",
                                                 choice: "yes", serverTimeMs: ActRig.serverTimeMs))
        await actEventually("answered") {
            guard let state = rig.store.decisionCardModel(ref: ref, confirming: nil)?.state else { return false }
            if case .answered = state { return true }
            return false
        }
    }

    func testWipingTheStoreForgetsTheCardsAndTheAnswers() async throws {
        let rig = try makeRig()
        await feed(rig, request())
        await feed(rig, .decisionResolved(tag: "cody-1", requestId: "req-1", resolution: "answered", choiceId: "yes"))
        XCTAssertNotNil(rig.store.decisionCard(host: nil, requestId: "req-1"))

        rig.store.wipeAll()

        XCTAssertNil(rig.store.decisionCard(host: nil, requestId: "req-1"))
        XCTAssertTrue(rig.store.decisionEndings.isEmpty)
    }
}
