// NostromoKit — ApprovalRouteContextTests.swift
//
// A notification tap or an `nostromo://approval` link only NAVIGATES, and only to a chat the person
// could open by hand: a personal, non-primary satellite's non-built-in session (a Queue approval row
// or a session the Sessions list shows). Anything else reveals nothing: a work host, a built-in
// (Perri), the primary's own rows under a satellite's name, another host's tag, an opaque id, or a
// host the phone has never heard of.

import XCTest
@testable import NostromoKit

final class ApprovalRouteContextTests: XCTestCase {

    private let item = "0123456789abcdef"
    private let mine = "cody-1a2b3c"

    // MARK: - Builders

    private func entry(_ name: String, _ egress: HostEgress, primary: Bool = false) -> HostEntry {
        HostEntry(name: name, egress: egress, isPrimary: primary, connected: true)
    }

    /// The primary "Sendai", a work satellite "kobe", personal satellites "studio" and "attic".
    private var hosts: [HostEntry] {
        [entry("Sendai", .personal, primary: true), entry("kobe", .work),
         entry("studio", .personal), entry("attic", .personal)]
    }

    private func focus(_ tag: String, agent: String = "cody", builtIn: Bool = false) -> FocusMeta {
        FocusMeta(tag: tag, displayName: agent.capitalized, agentName: agent, projectName: nil, org: nil,
                  isBuiltIn: builtIn, sessionSummary: nil)
    }

    private func approvalRow(host: String?, tag: String?, metadataOnly: Bool = false) -> MergedQueueRow {
        MergedQueueRow(id: "\(host ?? "")|approval|\(tag ?? "hash")", kind: .approval, host: host, hostBadge: host,
                       isMetadataOnly: metadataOnly, needsYou: true, text: "Waiting", recency: nil, job: nil,
                       session: nil, footnote: nil, isLastKnown: false, lastKnownLabel: nil, tag: tag)
    }

    private func make(hosts: [HostEntry]? = nil, rows: [MergedQueueRow] = [],
                      focuses: [String: [FocusMeta]] = [:], connected: Bool = true) -> ApprovalRoute.Context {
        // As the app does: the Queue's approval rows that carry a tag.
        let tagged = rows.compactMap { row in row.kind == .approval ? row.tag.map { (host: row.host, tag: $0) } : nil }
        return ApprovalRoute.Context.make(hosts: hosts ?? self.hosts, approvalRows: tagged, hostedFocuses: focuses,
                                          connected: connected)
    }

    private func link(_ host: String, _ tag: String? = nil, _ ctx: ApprovalRoute.Context) -> ApprovalRoute {
        ApprovalRoute.resolve(link: ApprovalLink(host: host, tag: tag), context: ctx)
    }

    private func tap(host: String, detailTag: String?, _ ctx: ApprovalRoute.Context) -> ApprovalRoute {
        let payload = PushPayload(item: item, kind: .approval, host: host, ref: nil, resolved: false)
        let detail = PushDetailWire(itemRef: item, waiting: true, text: nil, host: host, tag: detailTag)
        return ApprovalRoute.resolve(payload: payload, detail: detail, context: ctx)
    }

    private func assertNotChat(_ route: ApprovalRoute, _ note: String, line: UInt = #line) {
        if case .chat = route { XCTFail("must not open a chat: \(note) -> \(route)", line: line) }
    }

    // MARK: - A session the person could open by hand

    func testAPersonalSatelliteSessionTheHostListsOpensItsChat() {
        let ctx = make(focuses: ["studio": [focus(mine)]])
        XCTAssertEqual(link("studio", mine, ctx), .chat(host: "studio", tag: mine))
        XCTAssertEqual(tap(host: "studio", detailTag: mine, ctx), .chat(host: "studio", tag: mine))
    }

    func testAPersonalSatelliteApprovalRowOpensItsChat() {
        let ctx = make(rows: [approvalRow(host: "studio", tag: mine)])
        XCTAssertEqual(link("studio", mine, ctx), .chat(host: "studio", tag: mine))
        XCTAssertEqual(tap(host: "studio", detailTag: mine, ctx), .chat(host: "studio", tag: mine))
    }

    // MARK: - A work host reveals nothing

    func testAWorkHostsTagNeverOpensAChat() {
        let ctx = make(focuses: ["kobe": [focus(mine)]])
        assertNotChat(link("kobe", mine, ctx), "link to a work host's session")
        assertNotChat(tap(host: "kobe", detailTag: mine, ctx), "tap naming a work host's session")
    }

    func testAWorkHostsApprovalRowsFileNothing() {
        let ctx = make(rows: [approvalRow(host: "kobe", tag: mine), approvalRow(host: "kobe", tag: nil, metadataOnly: true)])
        assertNotChat(link("kobe", mine, ctx), "work row with a tag")
        assertNotChat(link("kobe", nil, ctx), "work host, no tag: one row must not become a guess")
        assertNotChat(tap(host: "kobe", detailTag: nil, ctx), "work host tap, no tag")
    }

    // MARK: - Built-ins are not chats

    func testABuiltInTagOnAPersonalSatelliteNeverOpensAChat() {
        let ctx = make(focuses: ["studio": [focus("perri", agent: "perri", builtIn: true)]])
        assertNotChat(link("studio", "perri", ctx), "built-in by flag")
        assertNotChat(tap(host: "studio", detailTag: "perri", ctx), "built-in by flag, tap")
    }

    func testAPerriSessionIsNotAChatEvenWhenOnlyItsAgentNameSaysSo() {
        let ctx = make(focuses: ["studio": [focus("review-9z", agent: "perri", builtIn: false)]])
        assertNotChat(link("studio", "review-9z", ctx), "agentName perri")
        assertNotChat(tap(host: "studio", detailTag: "review-9z", ctx), "agentName perri, tap")
    }

    func testABuiltInApprovalRowOnASatelliteNeverOpensAChat() {
        let ctx = make(rows: [approvalRow(host: "studio", tag: "perri")],
                       focuses: ["studio": [focus("perri", agent: "perri", builtIn: true)]])
        assertNotChat(link("studio", "perri", ctx), "built-in approval row")
        assertNotChat(link("studio", nil, ctx), "built-in row is not the one waiting session")
    }

    func testAHostNamedLikeThePrimaryNeverOpensAChat() {
        let ctx = make(focuses: ["Sendai": [focus("perri", agent: "perri", builtIn: true), focus(mine)]])
        assertNotChat(link("Sendai", "perri", ctx), "primary-named host, built-in")
        assertNotChat(link("Sendai", mine, ctx), "primary-named host is not a satellite")
        assertNotChat(tap(host: "Sendai", detailTag: "perri", ctx), "primary-named host tap")
    }

    // MARK: - Unknown host

    func testAnUnknownHostIsUnavailableForALinkAndRevealsNothingAboutThePrimary() {
        let ctx = make(focuses: ["studio": [focus(mine)]])
        XCTAssertEqual(link("zzz", "perri", ctx), .unavailable)
        XCTAssertEqual(ApprovalLink.parse(URL(string: "nostromo://approval?host=zzz&tag=perri")!)
                           .map { ApprovalRoute.resolve(link: $0, context: ctx) }, .unavailable)
        XCTAssertEqual(link("zzz", nil, ctx), .unavailable)
        XCTAssertEqual(link("zzz", mine, ctx), .unavailable)
    }

    func testAnUnknownHostIsUnavailableForATapEvenWithAValidTag() {
        let ctx = make(focuses: ["studio": [focus(mine)]])
        XCTAssertEqual(tap(host: "zzz", detailTag: mine, ctx), .unavailable)
        XCTAssertEqual(tap(host: "zzz", detailTag: "perri", ctx), .unavailable)
        XCTAssertEqual(tap(host: "zzz", detailTag: nil, ctx), .unavailable)
    }

    // MARK: - Another host's tag, an opaque id

    func testASatelliteHostWithAnotherSatellitesTagNeverOpensAChat() {
        let ctx = make(focuses: ["attic": [focus(mine)]])
        assertNotChat(link("studio", mine, ctx), "attic's session named under studio")
        assertNotChat(tap(host: "studio", detailTag: mine, ctx), "attic's session on a studio tap")
        XCTAssertEqual(link("attic", mine, ctx), .chat(host: "attic", tag: mine), "its own host still opens it")
    }

    func testAnOpaqueIdIsNeverAChatTag() {
        let ctx = make(focuses: ["studio": [focus(mine)]])
        for opaque in ["0123456789abcdef", "a1b2c3d4"] {
            assertNotChat(link("studio", opaque, ctx), "opaque id \(opaque)")
            assertNotChat(tap(host: "studio", detailTag: opaque, ctx), "opaque id \(opaque), tap")
        }
    }

    // MARK: - The primary's rows

    func testThePrimarysApprovalRowsNeverProduceAWaitingSessionOnAnyHost() {
        let ctx = make(rows: [approvalRow(host: nil, tag: mine)])
        // One waiting session would otherwise be "the" session for a tag-less link or tap.
        assertNotChat(link("studio", nil, ctx), "primary row filed under a satellite")
        assertNotChat(link("attic", nil, ctx), "primary row filed under another satellite")
        assertNotChat(link("studio", mine, ctx), "primary tag named on a satellite")
        assertNotChat(tap(host: "studio", detailTag: nil, ctx), "primary row filed under a satellite, tap")
        XCTAssertEqual(link("zzz", nil, ctx), .unavailable, "nor under an unknown host's name")
        XCTAssertEqual(link("studio", nil, ctx), .queue, "a known host with nothing waiting: the Queue")
    }

    // MARK: - Connection

    func testNotConnectedWithNothingWaitingIsUnavailableOnAKnownHost() {
        XCTAssertEqual(link("studio", nil, make(connected: false)), .unavailable)
    }

    // MARK: - Delivery

    /// A critical prompt (Face ID, an Act grant) is never dismissed: the route is held. Another sheet of
    /// the app's own is closed first. Nothing in the way: open now.
    func testDeliveryTruthTable() {
        typealias D = ApprovalRoute.Delivery
        XCTAssertEqual(D.delivery(criticalPromptActive: false, otherSheetUp: false), .now)
        XCTAssertEqual(D.delivery(criticalPromptActive: false, otherSheetUp: true), .dismissSheetsFirst)
        XCTAssertEqual(D.delivery(criticalPromptActive: true, otherSheetUp: false), .hold)
        XCTAssertEqual(D.delivery(criticalPromptActive: true, otherSheetUp: true), .hold)
    }

    func testCriticalPromptActiveIsTrueWhenAnyOfTheFourIsUp() {
        typealias D = ApprovalRoute.Delivery
        for bits in 0..<16 {
            let u = bits & 1 != 0, g = bits & 2 != 0, p = bits & 4 != 0, f = bits & 8 != 0
            let active = D.criticalPromptActive(unlocking: u, grantOffered: g, pairingConfirmation: p, allowFaceIDUp: f)
            XCTAssertEqual(active, bits != 0, "unlocking \(u) grant \(g) pairing \(p) allowFaceID \(f)")
            XCTAssertEqual(D.delivery(criticalPromptActive: active, otherSheetUp: false), active ? .hold : .now)
            XCTAssertEqual(D.delivery(criticalPromptActive: active, otherSheetUp: true), active ? .hold : .dismissSheetsFirst)
        }
    }

    // MARK: - A held route

    private let t0 = Date(timeIntervalSinceReferenceDate: 1_000_000)

    private var notification: ApprovalRoute.Request {
        .notification(PushPayload(item: item, kind: .approval, host: "studio", ref: nil, resolved: false),
                      PushDetailWire(itemRef: item, waiting: true, text: nil, host: "studio", tag: mine))
    }

    func testAHeldRouteIsResolvedAgainAgainstWhatTheStoreKnowsWhenItFires() {
        let held = ApprovalRoute.Held(request: notification, since: t0)
        let listed = make(focuses: ["studio": [focus(mine)]])
        let gone = make(rows: [approvalRow(host: "studio", tag: "other-1")], focuses: ["studio": [focus("other-1")]])
        XCTAssertEqual(held.fire(now: t0.addingTimeInterval(1), context: listed), .chat(host: "studio", tag: mine))
        XCTAssertEqual(held.fire(now: t0.addingTimeInterval(2), context: gone), .queue,
                       "the named session is no longer listed: the Queue, never the one other waiting session")
    }

    func testAHeldLinkIsResolvedAgainToo() {
        let held = ApprovalRoute.Held(request: .link(ApprovalLink(host: "studio", tag: mine)), since: t0)
        let listed = make(focuses: ["studio": [focus(mine)]])
        let gone = make(rows: [approvalRow(host: "studio", tag: "other-1")])
        XCTAssertEqual(held.fire(now: t0.addingTimeInterval(5), context: listed), .chat(host: "studio", tag: mine))
        // A link's unknown tag follows the no-tag rule: exactly one waiting session is that one.
        XCTAssertEqual(held.fire(now: t0.addingTimeInterval(6), context: gone), .chat(host: "studio", tag: "other-1"))
        let several = make(rows: [approvalRow(host: "studio", tag: "a-1"), approvalRow(host: "studio", tag: "b-2")])
        XCTAssertEqual(held.fire(now: t0.addingTimeInterval(7), context: several), .queue)
    }

    func testAHeldRouteStillFiresAtExactlyThirtySecondsAndNotAfter() {
        let held = ApprovalRoute.Held(request: notification, since: t0)
        let ctx = make(focuses: ["studio": [focus(mine)]])
        XCTAssertEqual(ApprovalRoute.Held.lifetime, 30)
        XCTAssertEqual(held.fire(now: t0, context: ctx), .chat(host: "studio", tag: mine))
        XCTAssertEqual(held.fire(now: t0.addingTimeInterval(30), context: ctx), .chat(host: "studio", tag: mine))
        XCTAssertNil(held.fire(now: t0.addingTimeInterval(31), context: ctx))
        let link = ApprovalRoute.Held(request: .link(ApprovalLink(host: "studio", tag: mine)), since: t0)
        XCTAssertNotNil(link.fire(now: t0.addingTimeInterval(30), context: ctx))
        XCTAssertNil(link.fire(now: t0.addingTimeInterval(31), context: ctx))
    }
}
