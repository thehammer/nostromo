// NostromoKit — PerriQueueWireTests.swift
//
// The curated Perri queue's wire, against the frames the real Rust serialiser wrote
// (`tests/fixtures/perri_queue/`, from the daemon's own code). What these guard:
//   * every golden in the directory decodes, to the values the daemon wrote;
//   * an unknown word of any enum decodes to `.unknown` and the frame still decodes;
//   * a frame from an older daemon (no curation fields) still decodes;
//   * the existing `ServerMsg.perriState` still decodes the curated frame.

import XCTest
@testable import NostromoKit

final class PerriQueueWireTests: XCTestCase {

    // MARK: - Fixtures

    /// `tests/fixtures/perri_queue/`, found from this file's path (five levels up is the repository root).
    private func fixture(_ file: String, from filePath: String = #filePath) throws -> Data {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/perri_queue", isDirectory: true)
            .appendingPathComponent(file)
        return try Data(contentsOf: url)
    }

    private func goldenFiles(from filePath: String = #filePath) throws -> [String] {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/perri_queue", isDirectory: true)
        return try FileManager.default.contentsOfDirectory(atPath: url.path).filter { $0.hasSuffix(".json") }.sorted()
    }

    private func object(_ data: Data) throws -> [String: Any] {
        try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    private func date(_ text: String) -> Date {
        PerriWireDate.parse(text)!
    }

    // MARK: - Every golden is read

    /// A golden added to the directory must be read by one of the tests below, not skipped by accident.
    func test_everyGoldenInTheDirectoryIsCoveredByATest() throws {
        let covered: Set<String> = [
            "frame-perri-state-curated.json",
            "frame-perri-state-curated-replica.json",
            "frame-perri-state-curated-approved-replies.json",
            "frame-perri-pane-pr-list.json",
            "frame-perri-queue-act.json",
            "frame-perri-queue-act-result.json",
            "frame-perri-queue-history.json",
            "frame-perri-queue-history-resp.json",
            "frame-perri-queue-history-mention-resp.json",
        ]
        XCTAssertEqual(Set(try goldenFiles()), covered.union(Self.notForApps))
    }

    /// Daemon-to-daemon frames: a personal satellite and its primary exchange them. The daemon never sends
    /// them to an app (`uplink_redact` keeps them off every uplink) and an app never sends one, so the Kit
    /// has no type for them. Named, not a wildcard: a new golden must be read by a test or listed here.
    private static let notForApps: Set<String> = [
        "frame-perri-hidden-sync.json",          // primary -> satellite: the whole manual-state set
        "frame-perri-hidden-write.json",         // satellite -> primary: one defer/hold/ignore write
        "frame-perri-hidden-write-result.json",  // primary -> satellite: the outcome of that write
        "frame-perri-hidden-history.json",       // satellite -> primary: asks for one PR's history
        "frame-perri-hidden-history-resp.json",  // primary -> satellite: that history
    ]

    func test_theNotForAppsFramesAreTheDaemonsOwnAndNoAppFrameIsHiddenAmongThem() throws {
        for file in Self.notForApps {
            let type = try XCTUnwrap(try object(try fixture(file))["type"] as? String)
            XCTAssertTrue(type.hasPrefix("perri_hidden_"), "\(file) is not a satellite control frame")
        }
    }

    // MARK: - Satellite replica

    func test_aSatelliteReplicaFrameDecodesAsLiveAndSaysItsStoreIsAReplica() throws {
        let data = try fixture("frame-perri-state-curated-replica.json")
        let frame = try XCTUnwrap(PerriStateFrame.decode(from: data))
        XCTAssertEqual(frame.queue.map(\.number), [101, 102])
        XCTAssertEqual(frame.queueHidden.map(\.number), [111, 121, 131])
        let curation = try XCTUnwrap(frame.curation)
        XCTAssertEqual(curation.revision, 7)
        XCTAssertEqual(curation.counts.held, 1)
        XCTAssertEqual(curation.mirror, .live, "no mirror word on the wire means live")
        XCTAssertEqual(curation.store, .replica)
        if case .perriState = ServerMsg.decodeHosted(from: data).msg {} else {
            XCTFail("a replica frame must still be a .perriState")
        }
    }

    func test_aReplicaFrameWithAnUnknownFieldAndMirrorWordsStillShowsEveryRow() throws {
        var frame = try object(try fixture("frame-perri-state-curated-replica.json"))
        var curation = try XCTUnwrap(frame["curation"] as? [String: Any])
        curation["store"] = "quantum"
        curation["brand_new_field"] = ["x": 1]
        for (word, expected) in [("stale", PerriMirrorState.stale), ("live", .live), ("half_asleep", .unknown)] {
            curation["mirror"] = word
            frame["curation"] = curation
            let decoded = try XCTUnwrap(PerriStateFrame.decode(from: try JSONSerialization.data(withJSONObject: frame)))
            XCTAssertEqual(decoded.curation?.mirror, expected)
            XCTAssertEqual(decoded.curation?.store, .home, "a store word this build does not know is home")
            XCTAssertEqual(decoded.queue.count, 2, "a mirror word never hides a visible row")
            XCTAssertEqual(decoded.queueHidden.count, 3)
        }
    }

    // MARK: - perri_state

    func test_curatedPerriStateFrameDecodesWithItsHiddenRowsAndCuration() throws {
        let frame = try XCTUnwrap(PerriStateFrame.decode(from: try fixture("frame-perri-state-curated.json")))
        XCTAssertEqual(frame.tag, "f-00000000")
        XCTAssertEqual(frame.queue.map(\.number), [101, 102])
        XCTAssertEqual(frame.queueHidden.map(\.number), [111, 121, 131])
        XCTAssertFalse(frame.queueUnfetched)

        let curation = try XCTUnwrap(frame.curation)
        XCTAssertEqual(curation.revision, 7)
        XCTAssertEqual(
            curation.counts,
            QueueCounts(needsYou: 2, bumpsReady: 0, awaitingAuthor: 1, held: 1, deferred: 1, ignored: 0, ciNotReady: 0))
        XCTAssertEqual(curation.importNotice?.imported, 3)
        XCTAssertEqual(curation.importNotice?.at, date("2026-12-15T08:30:00Z"))
    }

    func test_theApprovedRepliesGoldenDecodesItsGroupChipVerdictAndCount() throws {
        let frame = try XCTUnwrap(PerriStateFrame.decode(from: try fixture("frame-perri-state-curated-approved-replies.json")))
        XCTAssertEqual(frame.queue.map(\.number), [101])
        XCTAssertEqual(frame.queue.map(\.group), [.needsYou])
        XCTAssertEqual(frame.queueHidden.map(\.number), [141])
        let hidden = try XCTUnwrap(frame.queueHidden.first)
        XCTAssertEqual(hidden.group, .approvedReplies)
        XCTAssertEqual(hidden.chip, .authorReplied)
        XCTAssertEqual(hidden.myLastVerdict, .approved)
        XCTAssertEqual(hidden.myLastReviewedHead, "sha-141")
        let counts = try XCTUnwrap(frame.curation).counts
        XCTAssertEqual(counts.needsYou, 1)
        XCTAssertEqual(counts.approvedReplies, 1)
        XCTAssertEqual(counts.awaitingAuthor, 0)
        XCTAssertEqual(counts.held, 0)
    }

    func test_aGroupWordNoBuildKnowsDecodesUnknownAndLandsInNeedsYou() throws {
        var frame = try XCTUnwrap(JSONSerialization.jsonObject(
            with: try fixture("frame-perri-state-curated-approved-replies.json")) as? [String: Any])
        var hidden = try XCTUnwrap(frame["queue_hidden"] as? [[String: Any]])
        hidden[0]["group"] = "some_future_group"
        frame["queue_hidden"] = hidden
        let decoded = try XCTUnwrap(PerriStateFrame.decode(from: try JSONSerialization.data(withJSONObject: frame)))
        XCTAssertEqual(decoded.queueHidden.map(\.group), [.unknown])
        XCTAssertEqual(PerriQueueSection.of(decoded.queueHidden[0].group), .needsYou)
    }

    func test_countsWithoutTheApprovedRepliesKeyDecodeItAsZero() throws {
        let counts = try JSONDecoder().decode(QueueCounts.self, from: Data(#"{"needs_you":2}"#.utf8))
        XCTAssertEqual(counts.approvedReplies, 0)
        XCTAssertEqual(counts.needsYou, 2)
    }

    func test_visibleRowsCarryTheirGroupChipAndNoHiddenFacts() throws {
        let frame = try XCTUnwrap(PerriStateFrame.decode(from: try fixture("frame-perri-state-curated.json")))
        XCTAssertEqual(frame.queue.map(\.group), [.needsYou, .needsYou])
        XCTAssertEqual(frame.queue.map(\.chip), [.reviewRequested, .newPr])
        XCTAssertEqual(frame.queue.map(\.alsoReviewed), [AlsoReviewed.none, AlsoReviewed.none])
        XCTAssertTrue(frame.queue.allSatisfy { $0.hidden == nil && $0.dependabot == nil })
    }

    func test_aWaitingRowCarriesMyVerdictAndWhoElseReviewed() throws {
        let frame = try XCTUnwrap(PerriStateFrame.decode(from: try fixture("frame-perri-state-curated.json")))
        let row = try XCTUnwrap(frame.queueHidden.first { $0.number == 111 })
        XCTAssertEqual(row.group, .awaitingAuthor)
        XCTAssertEqual(row.chip, .waitingChangesRequested)
        XCTAssertEqual(row.alsoReviewed, .reviewed)
        XCTAssertEqual(row.myLastVerdict, .changesRequested)
        XCTAssertEqual(row.myLastReviewedHead, "sha-111")
        XCTAssertNil(row.hidden, "an automatic hold has no note of its own")
    }

    func test_aRuleHeldBumpCarriesItsDependabotFactsAndTheRulesHold() throws {
        let frame = try XCTUnwrap(PerriStateFrame.decode(from: try fixture("frame-perri-state-curated.json")))
        let row = try XCTUnwrap(frame.queueHidden.first { $0.number == 121 })
        XCTAssertEqual(row.group, .held)
        XCTAssertEqual(row.chip, .heldRuleMajor)
        XCTAssertTrue(row.isBot)
        let bump = try XCTUnwrap(row.dependabot)
        XCTAssertEqual(bump.updateType, .major)
        XCTAssertEqual(bump.ecosystem, .npm)
        XCTAssertEqual(bump.packageName, "left-pad")
        XCTAssertEqual(bump.fromVersion, "1.4.2")
        XCTAssertEqual(bump.toVersion, "2.0.0")
        XCTAssertFalse(bump.batchReady)
        XCTAssertEqual(bump.hasForeignCommits, false)
        let hold = try XCTUnwrap(row.hidden)
        XCTAssertEqual(hold.state, .held)
        XCTAssertEqual(hold.setBy, PerriSetBy(kind: .rule))
        XCTAssertNil(hold.setAt, "a rule hold has no set time")
        XCTAssertEqual(hold.resurfaceOn, [.targetVersion])
    }

    func test_aDeferredRowCarriesWhoWhenAndWhatBringsItBack() throws {
        let frame = try XCTUnwrap(PerriStateFrame.decode(from: try fixture("frame-perri-state-curated.json")))
        let row = try XCTUnwrap(frame.queueHidden.first { $0.number == 131 })
        XCTAssertEqual(row.group, .deferred)
        XCTAssertEqual(row.chip, .manualDefer)
        let hold = try XCTUnwrap(row.hidden)
        XCTAssertEqual(hold.state, .deferred)
        XCTAssertEqual(hold.reason, "waiting on the schema review")
        XCTAssertEqual(hold.deferredTo, "dave")
        XCTAssertEqual(hold.setBy, PerriSetBy(kind: .operator, label: "test-mac"))
        XCTAssertEqual(hold.setAt, date("2026-12-15T08:00:00Z"))
        XCTAssertEqual(hold.until, date("2026-12-22T08:00:00Z"))
        XCTAssertEqual(hold.resurfaceOn, [.newHead, .until, .rerequested])
    }

    func test_theExistingPerriStateCaseStillDecodesTheCuratedFrame() throws {
        let data = try fixture("frame-perri-state-curated.json")
        guard case .perriState(let tag, let queue, let current, _, _) = ServerMsg.decodeHosted(from: data).msg else {
            return XCTFail("the curated frame must still be a .perriState")
        }
        XCTAssertEqual(tag, "f-00000000")
        XCTAssertEqual(queue.map(\.number), [101, 102])
        XCTAssertNil(current)
    }

    func test_aFrameFromAnOlderDaemonHasNoGroupsAndEveryRowNeedsTheOperator() throws {
        let json = #"""
        {"type":"perri_state","tag":"perri","queue":[{"repo":"acme/web","number":42,"title":"feat",
        "author":"alice","bucket":"requested","new_activity":true,"url":"https://example.com/42",
        "ci_state":"success","head_sha":"abc123"}],"current":null}
        """#
        let frame = try XCTUnwrap(PerriStateFrame.decode(from: Data(json.utf8)))
        XCTAssertNil(frame.curation)
        XCTAssertEqual(frame.queueHidden, [])
        let row = try XCTUnwrap(frame.queue.first)
        XCTAssertNil(row.group)
        XCTAssertEqual(row.queueFacts.group, .needsYou)
        XCTAssertEqual(row.queueFacts.chip, .unknown)
    }

    // MARK: - Unknown words

    func test_anUnknownWordOfEveryEnumDecodesToUnknownAndTheFrameStillDecodes() throws {
        var frame = try object(try fixture("frame-perri-state-curated.json"))
        var hidden = try XCTUnwrap(frame["queue_hidden"] as? [[String: Any]])
        // Row 111 (waiting) and 131 (deferred) get words from "the future".
        hidden[0]["group"] = "snoozed"
        hidden[0]["reason"] = "waiting_on_robots"
        hidden[0]["also_reviewed"] = "enthusiastically"
        hidden[0]["my_last_verdict"] = "shrugged"
        var bump = try XCTUnwrap(hidden[1]["dependabot"] as? [String: Any])
        bump["update_type"] = "colossal"
        bump["ecosystem"] = "cargo"
        hidden[1]["dependabot"] = bump
        var facts = try XCTUnwrap(hidden[2]["hidden"] as? [String: Any])
        facts["state"] = "frozen"
        facts["set_by"] = ["kind": "a_robot", "label": ""]
        facts["resurface_on"] = ["new_head", "full_moon"]
        hidden[2]["hidden"] = facts
        frame["queue_hidden"] = hidden

        let decoded = try XCTUnwrap(PerriStateFrame.decode(from: try JSONSerialization.data(withJSONObject: frame)))
        XCTAssertEqual(decoded.queueHidden.count, 3)
        let waiting = decoded.queueHidden[0]
        XCTAssertEqual(waiting.group, .unknown)
        XCTAssertEqual(waiting.chip, .unknown)
        XCTAssertEqual(waiting.alsoReviewed, .unknown)
        XCTAssertEqual(waiting.myLastVerdict, .unknown)
        XCTAssertEqual(decoded.queueHidden[1].dependabot?.updateType, .unknown)
        XCTAssertEqual(decoded.queueHidden[1].dependabot?.ecosystem, .unknown)
        let deferred = try XCTUnwrap(decoded.queueHidden[2].hidden)
        XCTAssertEqual(deferred.state, .unknown)
        XCTAssertEqual(deferred.setBy.kind, .unknown)
        XCTAssertEqual(deferred.resurfaceOn, [.newHead, .unknown])
    }

    func test_theMirrorWordIsLiveWhenAbsentAndTolerantOfAWordItDoesNotKnow() throws {
        var frame = try object(try fixture("frame-perri-state-curated.json"))
        func mirror(_ word: String?) throws -> PerriMirrorState? {
            var curation = try XCTUnwrap(frame["curation"] as? [String: Any])
            curation["mirror"] = word
            frame["curation"] = curation
            return PerriStateFrame.decode(from: try JSONSerialization.data(withJSONObject: frame))?.curation?.mirror
        }
        XCTAssertEqual(try mirror(nil), .live)
        XCTAssertEqual(try mirror("live"), .live)
        XCTAssertEqual(try mirror("stale"), .stale)
        XCTAssertEqual(try mirror("half_asleep"), .unknown)
    }

    func test_anUnplaceableRowStillWordsNeutrally() throws {
        var frame = try object(try fixture("frame-perri-state-curated.json"))
        var queue = try XCTUnwrap(frame["queue"] as? [[String: Any]])
        queue[0]["group"] = "snoozed"
        queue[0]["reason"] = "waiting_on_robots"
        frame["queue"] = queue
        let decoded = try XCTUnwrap(PerriStateFrame.decode(from: try JSONSerialization.data(withJSONObject: frame)))
        let facts = decoded.queue[0].queueFacts
        let now = date("2026-12-15T12:00:00Z")
        XCTAssertEqual(PerriQueueWording.chip(facts, now: now), "Other", "the wording table words the unknown chip")
        XCTAssertEqual(facts.group, .needsYou, "a group this build does not know needs the operator")
        XCTAssertTrue(facts.groupWasUnknown)
        let text = PerriQueueRowText(decoded.queue[0], now: now, zone: TimeZone(identifier: "America/Chicago")!)
        XCTAssertEqual(text.chip, "In another group", "and the row says so rather than a raw word")
        XCTAssertEqual(text.section, .needsYou)
    }

    // MARK: - Act and history

    func test_theActResultGoldenDecodes() throws {
        let result = try JSONDecoder().decode(
            PerriQueueActResult.self, from: try fixture("frame-perri-queue-act-result.json"))
        XCTAssertEqual(result.requestId, "req-1")
        XCTAssertTrue(result.isOk)
        XCTAssertEqual(result.revision, 8)
        XCTAssertEqual(result.group, .deferred)
    }

    func test_aRefusedActResultHasNoRevisionOrGroup() throws {
        let json = #"{"type":"perri_queue_act_result","request_id":"req-9","outcome":"not_permitted"}"#
        let result = try JSONDecoder().decode(PerriQueueActResult.self, from: Data(json.utf8))
        XCTAssertFalse(result.isOk)
        XCTAssertEqual(result.outcome, "not_permitted")
        XCTAssertNil(result.revision)
        XCTAssertNil(result.group)
    }

    func test_theActAndHistoryRequestGoldensNameClosedVerbsAndThePr() throws {
        let act = try object(try fixture("frame-perri-queue-act.json"))
        XCTAssertEqual(act["type"] as? String, "perri_queue_act")
        let verb = try JSONDecoder().decode(
            PerriQueueVerb.self, from: JSONSerialization.data(withJSONObject: act["op"] as Any, options: .fragmentsAllowed))
        XCTAssertEqual(verb, .deferPR)
        XCTAssertEqual(act["repo"] as? String, "example-org/app")
        XCTAssertEqual(act["number"] as? Int, 102)

        let history = try object(try fixture("frame-perri-queue-history.json"))
        XCTAssertEqual(history["type"] as? String, "perri_queue_history")
        XCTAssertEqual(history["request_id"] as? String, "req-2")
        XCTAssertEqual(history["number"] as? Int, 102)
    }

    func test_theHistoryGoldenDecodesNewestFirstWithItsCauses() throws {
        let response = try JSONDecoder().decode(
            PerriQueueHistoryResponse.self, from: try fixture("frame-perri-queue-history-resp.json"))
        XCTAssertEqual(response.requestId, "req-2")
        XCTAssertEqual(response.outcome, "ok")
        XCTAssertEqual(response.entries.map(\.event), [.resurfaced, .set])
        XCTAssertEqual(response.entries[0].cause, .rerequested)
        XCTAssertNil(response.entries[0].state)
        XCTAssertEqual(response.entries[0].ts, date("2026-12-16T09:00:00Z"))
        let set = response.entries[1]
        XCTAssertEqual(set.state, .deferred)
        XCTAssertEqual(set.reason, "waiting on the schema review")
        XCTAssertEqual(set.deferredTo, "dave")
        XCTAssertEqual(set.setBy, PerriSetBy(kind: .operator, label: "test-mac"))
        XCTAssertEqual(set.resurfaceOn, [.newHead, .until, .rerequested])
    }

    func test_theMentionHistoryGoldenDecodes() throws {
        let response = try JSONDecoder().decode(
            PerriQueueHistoryResponse.self, from: try fixture("frame-perri-queue-history-mention-resp.json"))
        XCTAssertEqual(response.entries.count, 1)
        XCTAssertEqual(response.entries[0].event, .resurfaced)
        XCTAssertEqual(response.entries[0].cause, .mentionedYou)
    }

    func test_anUnknownHistoryEventAndCauseDecodeToUnknown() throws {
        let json = #"""
        {"type":"perri_queue_history_resp","request_id":"r","outcome":"ok","entries":[
        {"ts":"2026-12-17T09:00:00Z","repo":"a/b","number":1,"event":"teleported","state":"frozen",
         "cause":"gravity","resurface_on":[],"count":null}]}
        """#
        let response = try JSONDecoder().decode(PerriQueueHistoryResponse.self, from: Data(json.utf8))
        XCTAssertEqual(response.entries[0].event, .unknown)
        XCTAssertEqual(response.entries[0].state, .unknown)
        XCTAssertEqual(response.entries[0].cause, .unknown)
    }

    // MARK: - The pane

    func test_aPrListPaneCarriesCurationAndTheRowFieldsOfAHiddenRow() throws {
        let json = #"""
        {"kind":"pr_list","items":[
         {"repo":"example-org/app","number":131,"title":"PR 131","author":"alice","bucket":"needs_review",
          "ci_state":"success","new_activity":false,"url":"https://example.com/131","head_sha":"sha-131",
          "group":"deferred","chip":"manual_defer","reason_code":"deferred","reason":"waiting on the schema review",
          "state":"deferred","set_by":{"kind":"perri","label":"perri"},"set_at":"2026-12-15T08:00:00Z",
          "deferred_to":"dave","until":"2026-12-22T08:00:00Z","resurface_on":["new_head","until"],
          "also_reviewed":"none","my_last_verdict":"approved","my_last_reviewed_head":"sha-130"},
         {"repo":"example-org/app","number":121,"title":"PR 121","author":"dependabot[bot]","bucket":"dependabot",
          "ci_state":"success","new_activity":false,"url":"https://example.com/121","head_sha":"sha-121",
          "group":"held","chip":"held_rule_major","reason_code":"held","reason":"major version bump, held by rule",
          "update_type":"major","ecosystem":"npm","batch_ready":false}],
         "curation":{"revision":9,"counts":{"needs_you":0,"bumps_ready":0,"awaiting_author":0,"held":1,"deferred":1,"ignored":0,"ci_not_ready":0}}}
        """#
        let payload = try XCTUnwrap(PrListPayload.decode(from: Data(json.utf8)))
        XCTAssertEqual(payload.curation?.revision, 9)
        XCTAssertEqual(payload.curation?.counts.held, 1)
        let deferred = payload.items[0]
        XCTAssertEqual(deferred.group, .deferred)
        XCTAssertEqual(deferred.chip, .manualDefer)
        XCTAssertEqual(deferred.reasonCode, .deferred)
        XCTAssertEqual(deferred.reason, "waiting on the schema review")
        XCTAssertEqual(deferred.setBy, PerriSetBy(kind: .perri, label: "perri"))
        XCTAssertEqual(deferred.setAt, date("2026-12-15T08:00:00Z"))
        XCTAssertEqual(deferred.deferredTo, "dave")
        XCTAssertEqual(deferred.until, date("2026-12-22T08:00:00Z"))
        XCTAssertEqual(deferred.resurfaceOn, [.newHead, .until])
        XCTAssertEqual(deferred.myLastVerdict, .approved)
        let bump = payload.items[1]
        XCTAssertEqual(bump.updateType, .major)
        XCTAssertEqual(bump.ecosystem, .npm)
        XCTAssertFalse(bump.batchReady)
        XCTAssertEqual(PerriQueueWording.bump(bump.queueFacts), "Major · npm")
    }

    func test_aPrListPaneFromAnOlderDaemonDecodesWithoutCuration() throws {
        let json = #"""
        {"kind":"pr_list","items":[{"repo":"a/b","number":1,"title":"t","author":"x","bucket":"requested"}]}
        """#
        let payload = try XCTUnwrap(PrListPayload.decode(from: Data(json.utf8)))
        XCTAssertNil(payload.curation)
        XCTAssertNil(payload.items[0].group)
        XCTAssertEqual(payload.items[0].queueFacts.group, .needsYou)
    }

    func test_thePaneContentEnumStillDecodesAPrListWithCuration() throws {
        let json = #"""
        {"kind":"pr_list","items":[{"repo":"a/b","number":1,"title":"t","author":"x","bucket":"requested"}],
         "curation":{"revision":1,"counts":{}}}
        """#
        let content = try JSONDecoder().decode(PaneContentWire.self, from: Data(json.utf8))
        guard case .prList(let items) = content else { return XCTFail("expected .prList") }
        XCTAssertEqual(items.count, 1)
    }

    // MARK: - The queue's store

    private func storeWord(_ word: String?, in file: String = "frame-perri-state-curated.json") throws -> PerriQueueStore? {
        var frame = try object(try fixture(file))
        var curation = try XCTUnwrap(frame["curation"] as? [String: Any])
        if let word { curation["store"] = word } else { curation.removeValue(forKey: "store") }
        frame["curation"] = curation
        return PerriStateFrame.decode(from: try JSONSerialization.data(withJSONObject: frame))?.curation?.store
    }

    func test_aFrameWithNoStoreWordIsHomeAndTheReplicaGoldenIsAReplica() throws {
        XCTAssertEqual(try storeWord(nil), .home, "a daemon that has no sharing keeps its own states")
        let curated = try XCTUnwrap(PerriStateFrame.decode(from: try fixture("frame-perri-state-curated.json")))
        XCTAssertEqual(curated.curation?.store, .home)
        let replica = try XCTUnwrap(PerriStateFrame.decode(from: try fixture("frame-perri-state-curated-replica.json")))
        XCTAssertEqual(replica.curation?.store, .replica)
    }

    func test_theStoreWordsHomeReplicaAndOffAreReadAndAnyOtherWordIsHome() throws {
        XCTAssertEqual(try storeWord("home"), .home)
        XCTAssertEqual(try storeWord("replica"), .replica)
        XCTAssertEqual(try storeWord("off"), .off)
        XCTAssertEqual(try storeWord("quantum"), .home)
        XCTAssertEqual(try storeWord(""), .home)
    }

    func test_aPrListsCurationCarriesTheStoreToo() throws {
        let json = #"""
        {"kind":"pr_list","items":[],"curation":{"revision":1,"counts":{},"store":"off"}}
        """#
        XCTAssertEqual(PrListPayload.decode(from: Data(json.utf8))?.curation?.store, .off)
        let plain = #"{"kind":"pr_list","items":[],"curation":{"revision":1,"counts":{}}}"#
        XCTAssertEqual(PrListPayload.decode(from: Data(plain.utf8))?.curation?.store, .home)
    }

    // MARK: - perri_state keeps the curated queue's parts

    func test_theCuratedPerriStateCaseCarriesTheHiddenRowsAndTheCuration() throws {
        let data = try fixture("frame-perri-state-curated.json")
        guard case .perriState(_, let queue, _, let queueHidden, let curation) = ServerMsg.decodeHosted(from: data).msg else {
            return XCTFail("the curated frame must be a .perriState")
        }
        XCTAssertEqual(queue.map(\.number), [101, 102])
        XCTAssertEqual(queueHidden.map(\.number), [111, 121, 131])
        XCTAssertEqual(queueHidden.map(\.group), [.awaitingAuthor, .held, .deferred])
        XCTAssertEqual(curation?.revision, 7)
        XCTAssertEqual(curation?.counts.needsYou, 2)
        XCTAssertEqual(curation?.counts.awaitingAuthor, 1)
        XCTAssertEqual(curation?.store, .home)
    }

    func test_theReplicaPerriStateCaseSaysItsStoreIsAReplica() throws {
        let data = try fixture("frame-perri-state-curated-replica.json")
        guard case .perriState(_, _, _, let queueHidden, let curation) = ServerMsg.decodeHosted(from: data).msg else {
            return XCTFail("the replica frame must be a .perriState")
        }
        XCTAssertEqual(queueHidden.count, 3)
        XCTAssertEqual(curation?.store, .replica)
    }

    func test_aPerriStateFromAnOlderDaemonHasNoHiddenRowsAndNoCuration() throws {
        let json = #"""
        {"type":"perri_state","tag":"perri","queue":[{"repo":"acme/web","number":42,"title":"feat",
        "author":"alice","bucket":"requested","url":"https://example.com/42"}],"current":null}
        """#
        guard case .perriState(_, let queue, _, let queueHidden, let curation) = ServerMsg.decode(from: Data(json.utf8)) else {
            return XCTFail("an older frame must still be a .perriState")
        }
        XCTAssertEqual(queue.map(\.number), [42])
        XCTAssertEqual(queueHidden, [])
        XCTAssertNil(curation)
    }

    func test_aMalformedHiddenListOrCurationNeverCostsTheVisibleRows() throws {
        var frame = try object(try fixture("frame-perri-state-curated.json"))
        frame["queue_hidden"] = "not a list"
        frame["curation"] = "not an object"
        guard case .perriState(_, let queue, _, let queueHidden, let curation) =
                ServerMsg.decode(from: try JSONSerialization.data(withJSONObject: frame)) else {
            return XCTFail("the frame must still be a .perriState")
        }
        XCTAssertEqual(queue.map(\.number), [101, 102])
        XCTAssertEqual(queueHidden, [])
        XCTAssertNil(curation)
    }

    // MARK: - The pane row's manual state

    private func paneItems(_ file: String = "frame-perri-pane-pr-list.json") throws -> [PrListItemModel] {
        let frame = try object(try fixture(file))
        let content = try XCTUnwrap(frame["content"] as? [String: Any])
        return try XCTUnwrap(PrListPayload.decode(from: try JSONSerialization.data(withJSONObject: content))).items
    }

    func test_thePaneGoldenRowsCarryTheirManualState() throws {
        let items = try paneItems()

        XCTAssertEqual(items.map(\.number), [101, 131, 125])
        XCTAssertEqual(items.map(\.state), [nil, .deferred, .held])
        XCTAssertEqual(items.map(\.group), [.needsYou, .deferred, .held])
        XCTAssertEqual(items.map { $0.queueFacts.hiddenState }, [nil, .deferred, .held])
    }

    func test_aPaneRowFromAnOlderDaemonHasNoState() throws {
        let json = #"""
        {"repo":"a/b","number":1,"title":"t","author":"x","bucket":"requested","group":"held","chip":"manual_hold"}
        """#
        let row = try JSONDecoder().decode(PrListItemModel.self, from: Data(json.utf8))
        XCTAssertNil(row.state)
        XCTAssertNil(row.queueFacts.hiddenState)
        XCTAssertEqual(row.group, .held)
    }

    func test_aStateWordThisBuildDoesNotKnowIsUnknownAndTheRowStillDecodes() throws {
        let json = #"""
        {"repo":"a/b","number":1,"title":"t","author":"x","bucket":"requested","group":"held","state":"frozen"}
        """#
        let row = try JSONDecoder().decode(PrListItemModel.self, from: Data(json.utf8))
        XCTAssertEqual(row.state, .unknown)
        XCTAssertEqual(row.queueFacts.hiddenState, .unknown)
    }

    func test_everyStateWordOfTheDaemonIsRead() throws {
        for (word, expected) in [("deferred", ManualState.deferred), ("ignored", .ignored), ("held", .held),
                                 ("shown_by_hand", .shownByHand)] {
            let json = #"{"repo":"a/b","number":1,"title":"t","author":"x","bucket":"requested","state":"\#(word)"}"#
            XCTAssertEqual(try JSONDecoder().decode(PrListItemModel.self, from: Data(json.utf8)).state, expected, word)
        }
    }
}
