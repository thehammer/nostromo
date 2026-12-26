// NostromoKit — TvWallModelTests.swift
//
// The Apple TV summary wall's wire and brain (docs/device-tv.md T5/T6, plan TA3). The wire goldens are
// `tests/fixtures/tv/wall-*.json`, read by path. What these pin, from the outside:
//
//   TvWallDecodingTests   every golden decodes to the values the primary wrote; decoding is lenient (unknown
//                         fields ignored, unknown words never throw and never turn red)
//   TvWallModelTests      the pill and sentence follow the answer; 30 s / 2 min staleness; a lost wall is grey
//                         everywhere; offline satellites never colour or count; stable tile order; "+N more";
//                         counts lines; connecting; recovery without a remote press; clear
//   TvWallDimTests        30 minutes of green dims the wall; anything else (or a change) brings it back
//   TvWallDriftTests      the burn-in drift moves at least every 5 minutes and stays within 8 pt

import XCTest
@testable import NostromoKit

// MARK: - Decoding

final class TvWallDecodingTests: XCTestCase {

    private func answer(_ name: String) throws -> TvWallAnswer { try Wall.answer(Wall.golden(name)) }

    func testTheCountsGoldenDecodesToWhatThePrimaryWrote() throws {
        let a = try answer("wall-counts.json")
        XCTAssertEqual(a.rev, "28d44819066e794d")
        XCTAssertEqual(a.asOfMs, 1_797_249_600_000)
        XCTAssertFalse(a.privacy)
        XCTAssertEqual(a.summary.state, .red)
        XCTAssertEqual(a.summary.now, 3)
        XCTAssertEqual(a.summary.waiting, 4)
        XCTAssertEqual(a.hosts.map(\.host), ["host-a", "host-b", "host-c", "host-d"])
        XCTAssertEqual(a.hosts.map(\.level), [.counts, .counts, .counts, .counts])
        XCTAssertEqual(a.hosts.map(\.primary), [true, false, false, false])
        XCTAssertEqual(a.hosts.map(\.online), [true, true, true, false])
        XCTAssertEqual(a.hosts.map(\.dot), [.red, .red, .red, .grey])
        let hostA = a.hosts[0]
        XCTAssertEqual(hostA.counts.blocked, 1)
        XCTAssertEqual(hostA.counts.problem, 0)
        XCTAssertEqual(hostA.counts.waiting, 0)
        XCTAssertEqual(hostA.counts.working, 1)
        XCTAssertEqual(hostA.counts.idle, 0)
        XCTAssertEqual(a.hosts[1].counts.problem, 1)
        XCTAssertEqual(a.hosts[1].counts.waiting, 1)
        XCTAssertTrue(hostA.tiles.isEmpty, "no tiles key decodes to []")
        XCTAssertEqual(hostA.more, 0, "no more key decodes to 0")
        XCTAssertEqual(a.hosts[3].offlineSinceMs, 1_797_243_300_000)
        XCTAssertNil(a.hosts[0].offlineSinceMs)
        XCTAssertEqual(a.mother.running, 2)
        XCTAssertEqual(a.mother.awaiting, 1)
        XCTAssertEqual(a.mother.failed, 1)
        XCTAssertTrue(a.mother.jobs.isEmpty)
    }

    func testTheDetailsGoldenCarriesTilesAndMotherJobs() throws {
        let a = try answer("wall-details.json")
        XCTAssertEqual(a.rev, "bfe016f0c7c36d8f")
        XCTAssertEqual(a.hosts.map(\.level), [.names, .details, .counts, .counts])

        let hostA = a.hosts[0]
        XCTAssertEqual(hostA.tiles.map(\.id), ["j1ppgVl1HYyl0E6l", "zyUgWnYzWoHYaPCq"])
        XCTAssertEqual(hostA.tiles.map(\.section), [.now, .working])
        XCTAssertEqual(hostA.tiles.map(\.state), [.blocked, .working])
        XCTAssertEqual(hostA.tiles.map(\.name), ["A session in Project One", "A session in Project Two"])
        XCTAssertNil(hostA.tiles[0].sinceMs, "a focus carries no time")
        XCTAssertNil(hostA.tiles[0].problem)

        let hostB = a.hosts[1]
        XCTAssertEqual(hostB.tiles.map(\.state), [.problem, .waiting])
        XCTAssertEqual(hostB.tiles.map(\.section), [.now, .waiting])
        XCTAssertEqual(hostB.tiles[0].problem, "crashed")

        XCTAssertEqual(a.mother.jobs.map(\.id), ["NdqItmo4xJVTJF9I", "YOoRSlDq10-SEW9N", "4wNDpyYKRT1cJtC6"])
        XCTAssertEqual(a.mother.jobs.map(\.state), [.awaiting, .failed, .running])
        XCTAssertEqual(a.mother.jobs.map(\.host), ["host-a", "host-b", "host-a"])
        XCTAssertEqual(a.mother.jobs.map(\.name), ["Review the migration", "Build the exporter", "Import the fixtures"])
        XCTAssertEqual(a.mother.jobs.map(\.statusLine), [nil, "failed: a gate did not pass", nil])
    }

    func testTheNamesGoldenHasACountsHostWithOneLabelledTile() throws {
        let a = try answer("wall-names.json")
        XCTAssertEqual(a.rev, "15eed7dfa62a1164")
        XCTAssertEqual(a.hosts.map(\.level), [.names, .names, .counts, .counts])
        let hostC = a.hosts[2]
        XCTAssertEqual(hostC.host, "host-c")
        XCTAssertEqual(hostC.tiles.count, 1)
        XCTAssertEqual(hostC.tiles[0].label, "PORT-12")
        XCTAssertEqual(hostC.tiles[0].summary, "Port the importer to the new queue")
        XCTAssertEqual(hostC.tiles[0].section, .waiting)
        XCTAssertEqual(hostC.tiles[0].state, .waiting)
        XCTAssertNil(a.hosts[0].tiles[0].label)
        XCTAssertEqual(a.hosts[3].offlineSinceMs, 1_797_243_300_000)
        XCTAssertEqual(a.mother.jobs.compactMap(\.statusLine), [], "Names level sends no status lines")
    }

    func testThePrivacyGoldenIsMarkedPrivateAndCarriesNoTiles() throws {
        let a = try answer("wall-privacy.json")
        XCTAssertEqual(a.rev, "16414b3ba408e1f9")
        XCTAssertTrue(a.privacy)
        XCTAssertTrue(a.hosts.allSatisfy { $0.tiles.isEmpty })
        XCTAssertTrue(a.hosts.allSatisfy { $0.level == .counts })
    }

    func testTheUnchangedGoldenDecodesToUnchanged() throws {
        let reply = try Wall.golden("wall-unchanged.json")
        XCTAssertEqual(reply, .unchanged(rev: "15eed7dfa62a1164", asOfMs: 1_797_249_600_000))
    }

    func testUnknownFieldsAtEveryLevelAreIgnored() throws {
        var object = Wall.object(hosts: [
            Wall.host("host-a", primary: true, dot: "red", blocked: 1, tiles: [Wall.tile("t1", "now")]),
        ])
        object["v"] = 9
        object["future_top"] = ["anything": [1, 2, 3]]
        var summary = object["summary"] as! [String: Any]
        summary["future_summary"] = true
        object["summary"] = summary
        var hosts = object["hosts"] as! [[String: Any]]
        hosts[0]["future_host"] = "x"
        var tiles = hosts[0]["tiles"] as! [[String: Any]]
        tiles[0]["future_tile"] = 42
        hosts[0]["tiles"] = tiles
        object["hosts"] = hosts

        let a = try Wall.answer(Wall.decode(object))
        XCTAssertEqual(a.hosts[0].tiles.map(\.id), ["t1"])
        XCTAssertEqual(a.hosts[0].counts.blocked, 1)
    }

    func testAnUnchangedReplyWithExtraFieldsIsStillUnchanged() throws {
        let data = Data(#"{"v":1,"rev":"abc","as_of_ms":5,"unchanged":true,"future":{"x":1}}"#.utf8)
        XCTAssertEqual(try JSONDecoder().decode(TvWallReply.self, from: data), .unchanged(rev: "abc", asOfMs: 5))
    }

    func testAnUnknownSummaryWordIsDerivedFromTheCounts() throws {
        func state(now: Int, waiting: Int) throws -> TvSummaryState {
            try Wall.answer(Wall.decode(Wall.object(state: "purple", now: now, waiting: waiting))).summary.state
        }
        XCTAssertEqual(try state(now: 2, waiting: 5), .red, "anything needing you now is red")
        XCTAssertEqual(try state(now: 0, waiting: 1), .amber)
        XCTAssertEqual(try state(now: 0, waiting: 0), .green)
    }

    func testUnknownHostWordsFallBackToCountsAndGrey() throws {
        let a = try Wall.answer(Wall.decode(Wall.object(hosts: [
            Wall.host("host-a", level: "sparkly", dot: "pink"),
        ])))
        XCTAssertEqual(a.hosts[0].level, .counts)
        XCTAssertEqual(a.hosts[0].dot, .grey)
    }

    func testAnUnknownTileStateIsWorkingNeverRedAndAnUnknownSectionIsWorking() throws {
        let a = try Wall.answer(Wall.decode(Wall.object(hosts: [
            Wall.host("host-a", primary: true, tiles: [Wall.tile("t1", "later", state: "exploded")]),
        ])))
        XCTAssertEqual(a.hosts[0].tiles[0].state, .working)
        XCTAssertEqual(a.hosts[0].tiles[0].section, .working)
    }

    func testAnUnknownMotherJobStateIsRunning() throws {
        let a = try Wall.answer(Wall.decode(Wall.object(mother: Wall.mother(running: 1, jobs: [
            Wall.job("j1", state: "paused", name: "Something"),
        ]))))
        XCTAssertEqual(a.mother.jobs[0].state, .running)
    }

    func testMissingCountKeysAreZero() throws {
        var host = Wall.host("host-a", primary: true)
        host["counts"] = ["blocked": 2]
        let a = try Wall.answer(Wall.decode(Wall.object(hosts: [host])))
        XCTAssertEqual(a.hosts[0].counts.blocked, 2)
        XCTAssertEqual(a.hosts[0].counts.problem, 0)
        XCTAssertEqual(a.hosts[0].counts.waiting, 0)
        XCTAssertEqual(a.hosts[0].counts.working, 0)
        XCTAssertEqual(a.hosts[0].counts.idle, 0)
    }

    func testAMissingMotherBlockDecodesToZeros() throws {
        var object = Wall.object()
        object["mother"] = [String: Any]()
        let a = try Wall.answer(Wall.decode(object))
        XCTAssertEqual(a.mother.running, 0)
        XCTAssertEqual(a.mother.awaiting, 0)
        XCTAssertEqual(a.mother.failed, 0)
        XCTAssertTrue(a.mother.jobs.isEmpty)
    }
}

// MARK: - The model

final class TvWallModelTests: XCTestCase {
    private let t0 = Wall.t0

    private func applied(_ reply: TvWallReply, at date: Date? = nil) -> TvWallModel {
        var model = Wall.model()
        model.apply(reply, receivedAt: date ?? t0)
        return model
    }

    private func golden(_ name: String) throws -> TvWallModel { applied(try Wall.golden(name)) }

    // MARK: Summary

    func testARedAnswerShowsAPluralSentenceAndTheWaitingCountBeneathIt() throws {
        let screen = try golden("wall-counts.json").screen(at: t0)
        XCTAssertEqual(screen.summary.tone, .red)
        XCTAssertEqual(screen.summary.sentence, "3 need you now")
        XCTAssertEqual(screen.summary.secondary, "4 waiting on you")
    }

    func testOneThingNeedingYouUsesTheSingular() throws {
        let screen = applied(try Wall.red(now: 1)).screen(at: t0)
        XCTAssertEqual(screen.summary.sentence, "1 needs you now")
        let two = applied(try Wall.red(now: 2)).screen(at: t0)
        XCTAssertEqual(two.summary.sentence, "2 need you now")
    }

    func testARedAnswerWithNothingWaitingHasNoSecondaryLine() throws {
        let reply = try Wall.decode(Wall.object(state: "red", now: 1, waiting: 0))
        XCTAssertNil(applied(reply).screen(at: t0).summary.secondary)
    }

    func testAnAmberAnswerSaysHowManyAreWaiting() throws {
        let screen = applied(try Wall.amber(waiting: 4)).screen(at: t0)
        XCTAssertEqual(screen.summary.tone, .amber)
        XCTAssertEqual(screen.summary.sentence, "4 waiting on you")
        XCTAssertEqual(applied(try Wall.amber(waiting: 1)).screen(at: t0).summary.sentence, "1 waiting on you")
    }

    func testAGreenAnswerSaysAllClear() throws {
        let screen = applied(try Wall.green()).screen(at: t0)
        XCTAssertEqual(screen.summary.tone, .green)
        XCTAssertEqual(screen.summary.sentence, "All clear")
    }

    // MARK: Connecting

    func testBeforeTheFirstAnswerTheWallSaysConnectingToThePrimaryAndShowsNothingElse() {
        let screen = Wall.model().screen(at: t0)
        XCTAssertEqual(screen.staleness, .connecting)
        XCTAssertEqual(screen.summary.tone, .grey)
        XCTAssertEqual(screen.summary.sentence, "Connecting to Example Mac\u{2026}")
        XCTAssertTrue(screen.hosts.isEmpty, "no tiles, no columns")
        XCTAssertNil(screen.mother)
        XCTAssertNil(screen.updated)
        XCTAssertTrue(screen.offlineChips.isEmpty)
        XCTAssertFalse(screen.isDimmed)
        XCTAssertNil(Wall.model().lastAnswerAt)
    }

    func testStalenessBeforeTheFirstAnswerIsConnectingAtAnyTime() {
        let model = Wall.model()
        for offset in [0.0, 29, 30, 120, 100_000] {
            XCTAssertEqual(model.staleness(at: t0 + offset), .connecting, "\(offset)s")
        }
    }

    func testAnUnchangedReplyBeforeAnyWallIsIgnored() {
        var model = Wall.model()
        model.apply(.unchanged(rev: "x", asOfMs: Wall.ms(t0)), receivedAt: t0)
        XCTAssertEqual(model.staleness(at: t0), .connecting)
        XCTAssertNil(model.lastAnswerAt)
        XCTAssertTrue(model.screen(at: t0).hosts.isEmpty)
    }

    func testClearForgetsEverythingAndReturnsToConnecting() throws {
        var model = try golden("wall-details.json")
        XCTAssertFalse(model.screen(at: t0).hosts.isEmpty)
        model.clear()
        XCTAssertNil(model.lastAnswerAt)
        let screen = model.screen(at: t0)
        XCTAssertEqual(screen.staleness, .connecting)
        XCTAssertTrue(screen.hosts.isEmpty)
        XCTAssertNil(screen.mother)
        XCTAssertTrue(screen.offlineChips.isEmpty)
        XCTAssertEqual(screen.summary.sentence, "Connecting to Example Mac\u{2026}")
    }

    // MARK: Staleness boundaries

    func testStalenessIsFreshUnderThirtySecondsAgingUntilTwoMinutesThenLost() throws {
        let model = applied(try Wall.green())
        XCTAssertEqual(model.staleness(at: t0), .fresh)
        XCTAssertEqual(model.staleness(at: t0 + 29), .fresh)
        XCTAssertEqual(model.staleness(at: t0 + 29.9), .fresh)
        XCTAssertEqual(model.staleness(at: t0 + 30), .aging, "exactly 30 s is aging")
        XCTAssertEqual(model.staleness(at: t0 + 119), .aging)
        XCTAssertEqual(model.staleness(at: t0 + 119.9), .aging)
        XCTAssertEqual(model.staleness(at: t0 + 120), .lost, "exactly 2 min is lost")
        XCTAssertEqual(model.staleness(at: t0 + 121), .lost)
        XCTAssertEqual(model.staleness(at: t0 + 86_400), .lost)
    }

    func testAClockBeforeTheReceiptCountsAsZeroSecondsElapsed() throws {
        let model = applied(try Wall.green())
        XCTAssertEqual(model.staleness(at: t0 - 500), .fresh)
        XCTAssertEqual(model.screen(at: t0 - 500).summary.tone, .green)
    }

    func testStalenessIsMeasuredFromTheTVsReceiptNotTheAnswersOwnTimestamp() throws {
        // The answer says it is an hour old; it only just arrived here.
        let reply = try Wall.green(asOf: t0 - 3600)
        XCTAssertEqual(applied(reply).staleness(at: t0 + 5), .fresh)
    }

    func testAnUnchangedReplyRefreshesTheReceipt() throws {
        var model = applied(try Wall.green(rev: "g1"))
        model.apply(.unchanged(rev: "g1", asOfMs: Wall.ms(t0 + 100)), receivedAt: t0 + 100)
        XCTAssertEqual(model.lastAnswerAt, t0 + 100)
        XCTAssertEqual(model.staleness(at: t0 + 110), .fresh)
        XCTAssertEqual(model.staleness(at: t0 + 130), .aging)
        XCTAssertEqual(model.screen(at: t0 + 110).summary.sentence, "All clear", "the wall itself is untouched")
    }

    func testAnUnchangedReplyDoesNotRewriteWhatTheWallSays() throws {
        var model = try golden("wall-names.json")
        let before = model.screen(at: t0)
        model.apply(.unchanged(rev: "15eed7dfa62a1164", asOfMs: Wall.ms(t0)), receivedAt: t0)
        XCTAssertEqual(model.screen(at: t0).hosts, before.hosts)
        XCTAssertEqual(model.screen(at: t0).summary, before.summary)
    }

    func testTheUpdatedLineShowsTheReceiptTimeAndTurnsStaleAtThirtySeconds() throws {
        let model = applied(try Wall.green(rev: "g1"), at: t0)
        let fresh = try XCTUnwrap(model.screen(at: t0 + 29).updated)
        XCTAssertEqual(fresh.text, "Updated \(Wall.time(t0))")
        XCTAssertFalse(fresh.isStale)
        XCTAssertTrue(try XCTUnwrap(model.screen(at: t0 + 30).updated).isStale, "30 s: amber-grey")
        XCTAssertTrue(try XCTUnwrap(model.screen(at: t0 + 119).updated).isStale)
        XCTAssertTrue(try XCTUnwrap(model.screen(at: t0 + 120).updated).isStale)
    }

    func testTheUpdatedTimeMovesForwardWithAnUnchangedReply() throws {
        var model = applied(try Wall.green(rev: "g1"))
        let later = t0 + 600
        model.apply(.unchanged(rev: "g1", asOfMs: Wall.ms(later)), receivedAt: later)
        XCTAssertEqual(try XCTUnwrap(model.screen(at: later).updated).text, "Updated \(Wall.time(later))")
    }

    func testAgingOnlyTouchesTheUpdatedLine() throws {
        let model = try golden("wall-details.json")
        let fresh = model.screen(at: t0 + 5)
        for offset in [30.0, 75, 119] {
            let aging = model.screen(at: t0 + offset)
            XCTAssertEqual(aging.staleness, .aging)
            XCTAssertEqual(aging.summary, fresh.summary, "the summary still follows the answer at \(offset)s")
            XCTAssertEqual(aging.hosts, fresh.hosts)
            XCTAssertEqual(aging.mother, fresh.mother)
            XCTAssertEqual(aging.offlineChips, fresh.offlineChips)
            XCTAssertEqual(Wall.tones(aging), Wall.tones(fresh))
        }
        XCTAssertEqual(fresh.summary.tone, .red)
    }

    // MARK: Lost

    func testAWallNotAnsweredFor120SecondsIsGreyEverywhere() throws {
        let model = try golden("wall-details.json")
        let fresh = model.screen(at: t0)
        // The fresh screen really does use the colours the lost one must drop.
        XCTAssertTrue(Set(Wall.tones(fresh)).isSuperset(of: [.red, .amber, .blue]))

        for offset in [120.0, 121, 3600] {
            let lost = model.screen(at: t0 + offset)
            XCTAssertEqual(lost.staleness, .lost)
            let tones = Wall.tones(lost)
            XCTAssertGreaterThan(tones.count, 8, "the columns and tiles are still drawn, greyed")
            XCTAssertTrue(tones.allSatisfy { $0 == .grey }, "\(offset)s: \(tones)")
            XCTAssertEqual(lost.hosts.count, fresh.hosts.count)
            XCTAssertNotNil(lost.mother)
        }
    }

    func testALostGreenWallIsNeverShownGreen() throws {
        let lost = applied(try Wall.green()).screen(at: t0 + 120)
        XCTAssertEqual(lost.summary.tone, .grey)
        XCTAssertFalse(Wall.tones(lost).contains(.green))
    }

    func testALostWallSaysWhenItWasLastConnected() throws {
        let lost = applied(try Wall.red()).screen(at: t0 + 300)
        XCTAssertEqual(lost.summary.sentence, "Not connected since \(Wall.time(t0))")
        XCTAssertTrue(try XCTUnwrap(lost.updated).isStale)
    }

    func testALostWallKeepsTheOfflineChipsAndTheTileWords() throws {
        let model = try golden("wall-details.json")
        let fresh = model.screen(at: t0)
        let lost = model.screen(at: t0 + 500)
        XCTAssertFalse(fresh.offlineChips.isEmpty)
        XCTAssertEqual(lost.offlineChips, fresh.offlineChips)
        XCTAssertEqual(try Wall.host("host-b", in: lost).sections.flatMap(\.tiles).map(\.name),
                       try Wall.host("host-b", in: fresh).sections.flatMap(\.tiles).map(\.name))
    }

    func testTileDurationsStayFrozenAtTheLastAnswerAsItAgesAndIsLost() throws {
        let since = Wall.ms(t0) - 12 * 60 * 1000
        let reply = try Wall.decode(Wall.object(hosts: [
            Wall.host("host-a", primary: true, working: 1, tiles: [Wall.tile("t1", "working", sinceMs: since)]),
        ]))
        let model = applied(reply)
        for offset in [0.0, 29, 30, 119, 120, 7200] {
            let tile = try Wall.host("host-a", in: model.screen(at: t0 + offset)).sections[0].tiles[0]
            XCTAssertEqual(tile.duration, "12 min", "\(offset)s after the answer")
        }
    }

    func testANewAnswerAfterBeingLostRestoresTheColoursWithoutAnyPress() throws {
        var model = try golden("wall-details.json")
        XCTAssertEqual(model.screen(at: t0 + 300).summary.tone, .grey)

        model.apply(try Wall.golden("wall-details.json"), receivedAt: t0 + 300)
        let back = model.screen(at: t0 + 300)
        XCTAssertEqual(back.staleness, .fresh)
        XCTAssertEqual(back.summary.tone, .red)
        XCTAssertTrue(Set(Wall.tones(back)).isSuperset(of: [.red, .amber, .blue]))
        XCTAssertFalse(try XCTUnwrap(back.updated).isStale)
    }

    func testAnUnchangedReplyAfterBeingLostAlsoRestoresTheWall() throws {
        var model = try golden("wall-names.json")
        model.apply(.unchanged(rev: "15eed7dfa62a1164", asOfMs: Wall.ms(t0 + 400)), receivedAt: t0 + 400)
        let back = model.screen(at: t0 + 400)
        XCTAssertEqual(back.staleness, .fresh)
        XCTAssertEqual(back.summary.tone, .red)
    }

    // MARK: Offline satellites

    func testAnOfflineSatelliteKeepsAGreyColumnWithAnOfflineSinceChip() throws {
        let screen = try golden("wall-counts.json").screen(at: t0)
        let since = Date(timeIntervalSince1970: 1_797_243_300)
        XCTAssertEqual(screen.offlineChips, ["host-d offline since \(Wall.time(since))"])
        let hostD = try Wall.host("host-d", in: screen)
        XCTAssertTrue(hostD.isOffline)
        XCTAssertEqual(hostD.dot, .grey)
        XCTAssertEqual(hostD.connection, "offline since \(Wall.time(since))")
        XCTAssertNil(hostD.countsLine)
        XCTAssertNil(hostD.idleLine)
        XCTAssertTrue(hostD.sections.isEmpty)
        XCTAssertEqual(screen.hosts.map(\.id), ["host-a", "host-b", "host-c", "host-d"], "its column stays, in order")
    }

    func testAnOnlineHostSaysConnectedAndIsNotOffline() throws {
        let hostA = try Wall.host("host-a", in: try golden("wall-counts.json").screen(at: t0))
        XCTAssertEqual(hostA.connection, "Connected")
        XCTAssertFalse(hostA.isOffline)
    }

    func testAnOfflineHostWithoutALastSeenTimeSaysJustOffline() throws {
        let reply = try Wall.decode(Wall.object(hosts: [
            Wall.host("host-a", primary: true),
            Wall.host("host-x", online: false, dot: "grey"),
        ]))
        XCTAssertEqual(applied(reply).screen(at: t0).offlineChips, ["host-x offline"])
    }

    func testAnOfflineSatelliteNeverColoursOrCountsEvenIfTheWireSaysItDoes() throws {
        let hostile = Wall.host("host-x", level: "details", online: false, offlineSinceMs: Wall.ms(t0) - 600_000,
                                dot: "red", blocked: 5, problem: 2, waiting: 1, working: 3, idle: 4,
                                tiles: [Wall.tile("x1", "now"), Wall.tile("x2", "waiting"), Wall.tile("x3", "working")])
        let reply = try Wall.decode(Wall.object(state: "green", hosts: [Wall.host("host-a", primary: true), hostile]))
        let screen = applied(reply).screen(at: t0)

        let host = try Wall.host("host-x", in: screen)
        XCTAssertTrue(host.isOffline)
        XCTAssertEqual(host.dot, .grey, "offline is always grey")
        XCTAssertTrue(host.sections.isEmpty, "no tiles")
        XCTAssertNil(host.countsLine)
        XCTAssertNil(host.idleLine)
        XCTAssertNil(host.unnamedLine)
        XCTAssertTrue(host.fitted(capacity: 20).sections.isEmpty)
        let tones = Wall.tones(screen)
        for colour in [TvTone.red, .amber, .blue] {
            XCTAssertFalse(tones.contains(colour), "\(colour) leaked from an offline host")
        }
        XCTAssertEqual(screen.summary.tone, .green, "and it does not stop the wall going green")
        XCTAssertEqual(screen.offlineChips.count, 1)
    }

    func testOfflineChipsAreKeptWhileAgingAndLostButNotWhileConnecting() throws {
        let model = try golden("wall-counts.json")
        for offset in [0.0, 45, 500] {
            XCTAssertEqual(model.screen(at: t0 + offset).offlineChips.count, 1, "\(offset)s")
        }
        XCTAssertTrue(Wall.model().screen(at: t0).offlineChips.isEmpty)
    }

    func testAnOnlineHostWhoseWireDotIsGreyStaysGrey() throws {
        let reply = try Wall.decode(Wall.object(hosts: [Wall.host("host-a", primary: true, dot: "grey")]))
        XCTAssertEqual(try Wall.host("host-a", in: applied(reply).screen(at: t0)).dot, .grey)
    }

    func testHostDotsFollowTheWire() throws {
        let reply = try Wall.decode(Wall.object(hosts: [
            Wall.host("h-red", primary: true, dot: "red"), Wall.host("h-amber", dot: "amber"), Wall.host("h-green", dot: "green"),
        ]))
        let screen = applied(reply).screen(at: t0)
        XCTAssertEqual(screen.hosts.map(\.dot), [.red, .amber, .green])
    }

    // MARK: Sections and tiles

    func testTilesAreGroupedUnderNeedsYouNowWaitingAndWorkingWithTheirStateWordsAndTones() throws {
        let screen = try golden("wall-details.json").screen(at: t0)
        let hostA = try Wall.host("host-a", in: screen)
        XCTAssertEqual(hostA.sections.map(\.title), ["Needs you now", "Working"])
        XCTAssertEqual(hostA.sections[0].tiles.map(\.id), ["j1ppgVl1HYyl0E6l"])
        XCTAssertEqual(hostA.sections[0].tiles.map(\.name), ["A session in Project One"])
        XCTAssertEqual(hostA.sections[0].tiles.map(\.stateWord), ["Blocked"])
        XCTAssertEqual(hostA.sections[0].tiles.map(\.tone), [.red])
        XCTAssertEqual(hostA.sections[1].tiles.map(\.stateWord), ["Working"])
        XCTAssertEqual(hostA.sections[1].tiles.map(\.tone), [.blue])

        let hostB = try Wall.host("host-b", in: screen)
        XCTAssertEqual(hostB.sections.map(\.title), ["Needs you now", "Waiting on you"])
        XCTAssertEqual(hostB.sections[0].tiles.map(\.stateWord), ["Problem"])
        XCTAssertEqual(hostB.sections[0].tiles.map(\.tone), [.red])
        XCTAssertEqual(hostB.sections[1].tiles.map(\.stateWord), ["Waiting"])
        XCTAssertEqual(hostB.sections[1].tiles.map(\.tone), [.amber])
    }

    func testSectionsHaveAFixedOrderWhateverOrderTheWireSendsTheTilesIn() throws {
        let reply = try Wall.decode(Wall.object(hosts: [
            Wall.host("host-a", primary: true, blocked: 1, waiting: 1, working: 1, tiles: [
                Wall.tile("w", "working"), Wall.tile("q", "waiting"), Wall.tile("n", "now"),
            ]),
        ]))
        let hostA = try Wall.host("host-a", in: applied(reply).screen(at: t0))
        XCTAssertEqual(hostA.sections.map(\.title), ["Needs you now", "Waiting on you", "Working"])
    }

    func testATileWithoutATimeHasNoDuration() throws {
        let screen = try golden("wall-details.json").screen(at: t0)
        let tiles = try Wall.host("host-a", in: screen).sections.flatMap(\.tiles)
        XCTAssertTrue(tiles.allSatisfy { $0.duration == nil })
    }

    func testDurationsReadAsMinutesHoursAndDaysFromTheAnswersOwnTime() throws {
        func duration(seconds: Int64) throws -> String? {
            let reply = try Wall.decode(Wall.object(hosts: [
                Wall.host("host-a", primary: true, working: 1,
                          tiles: [Wall.tile("t1", "working", sinceMs: Wall.ms(t0) - seconds * 1000)]),
            ]))
            return try Wall.host("host-a", in: applied(reply).screen(at: t0)).sections[0].tiles[0].duration
        }
        XCTAssertEqual(try duration(seconds: 0), "<1 min")
        XCTAssertEqual(try duration(seconds: 59), "<1 min")
        XCTAssertEqual(try duration(seconds: 60), "1 min")
        XCTAssertEqual(try duration(seconds: 12 * 60), "12 min")
        XCTAssertEqual(try duration(seconds: 65 * 60), "1 h 5 min")
        XCTAssertEqual(try duration(seconds: 23 * 3600 + 59 * 60), "23 h 59 min")
        XCTAssertEqual(try duration(seconds: 24 * 3600), "1 d")
        XCTAssertEqual(try duration(seconds: 48 * 3600), "2 d")
    }

    // MARK: Stable order

    private func hostWithWorking(_ ids: [String], more: Int? = nil) -> [String: Any] {
        Wall.host("host-a", primary: true, working: ids.count, tiles: ids.map { Wall.tile($0, "working") }, more: more)
    }

    private func reply(rev: String, _ hosts: [[String: Any]]) throws -> TvWallReply {
        try Wall.decode(Wall.object(rev: rev, hosts: hosts))
    }

    private func order(_ model: TvWallModel, section: String = "Working") throws -> [String] {
        Wall.ids(try Wall.host("host-a", in: model.screen(at: t0)), section)
    }

    func testTheFirstAnswerShowsTilesInWireOrder() throws {
        let model = applied(try reply(rev: "1", [hostWithWorking(["c", "a", "b"])]))
        XCTAssertEqual(try order(model), ["c", "a", "b"])
    }

    func testATileKeepsItsPositionWhenTheWireOrderChanges() throws {
        var model = applied(try reply(rev: "1", [hostWithWorking(["a", "b", "c"])]))
        model.apply(try reply(rev: "2", [hostWithWorking(["c", "b", "a"])]), receivedAt: t0 + 1)
        XCTAssertEqual(try order(model), ["a", "b", "c"])
    }

    func testANewTileIsAppendedAfterTheSurvivorsAndARemovedOneLeaves() throws {
        var model = applied(try reply(rev: "1", [hostWithWorking(["a", "b", "c"])]))
        model.apply(try reply(rev: "2", [hostWithWorking(["d", "c", "b", "a"])]), receivedAt: t0 + 1)
        XCTAssertEqual(try order(model), ["a", "b", "c", "d"])
        model.apply(try reply(rev: "3", [hostWithWorking(["d", "c", "a"])]), receivedAt: t0 + 2)
        XCTAssertEqual(try order(model), ["a", "c", "d"])
    }

    func testChangingOneTilesTextDoesNotReorderTheOthers() throws {
        func host(_ names: [String: String]) -> [String: Any] {
            Wall.host("host-a", primary: true, working: 3, tiles: ["a", "b", "c"].map { Wall.tile($0, "working", name: names[$0]) })
        }
        var model = applied(try reply(rev: "1", [host([:])]))
        model.apply(try reply(rev: "2", [host(["b": "Renamed"])]), receivedAt: t0 + 1)
        let tiles = try Wall.host("host-a", in: model.screen(at: t0)).sections[0].tiles
        XCTAssertEqual(tiles.map(\.id), ["a", "b", "c"])
        XCTAssertEqual(tiles[1].name, "Renamed")
    }

    func testATileThatChangesSectionLeavesTheOldOneAndIsAppendedToTheNew() throws {
        func host(waiting: [String], working: [String]) -> [String: Any] {
            Wall.host("host-a", primary: true, waiting: waiting.count, working: working.count,
                      tiles: waiting.map { Wall.tile($0, "waiting") } + working.map { Wall.tile($0, "working") })
        }
        var model = applied(try reply(rev: "1", [host(waiting: ["w1", "w2"], working: ["a", "b", "c"])]))
        // b starts waiting; w2 starts working.
        model.apply(try reply(rev: "2", [host(waiting: ["b", "w1"], working: ["w2", "a", "c"])]), receivedAt: t0 + 1)
        XCTAssertEqual(try order(model, section: "Waiting on you"), ["w1", "b"])
        XCTAssertEqual(try order(model, section: "Working"), ["a", "c", "w2"])
        // and back again: b is new in Working, after the survivors.
        model.apply(try reply(rev: "3", [host(waiting: ["w1"], working: ["b", "w2", "a", "c"])]), receivedAt: t0 + 2)
        XCTAssertEqual(try order(model, section: "Waiting on you"), ["w1"])
        XCTAssertEqual(try order(model, section: "Working"), ["a", "c", "w2", "b"])
    }

    func testClearingTheModelAlsoForgetsTheTileOrder() throws {
        var model = applied(try reply(rev: "1", [hostWithWorking(["a", "b", "c"])]))
        model.clear()
        model.apply(try reply(rev: "2", [hostWithWorking(["c", "b", "a"])]), receivedAt: t0)
        XCTAssertEqual(try order(model), ["c", "b", "a"])
    }

    func testEachHostKeepsItsOwnTileOrder() throws {
        func hosts(_ a: [String], _ b: [String]) -> [[String: Any]] {
            [Wall.host("host-a", primary: true, working: a.count, tiles: a.map { Wall.tile($0, "working") }),
             Wall.host("host-b", working: b.count, tiles: b.map { Wall.tile($0, "working") })]
        }
        var model = applied(try reply(rev: "1", hosts(["a1", "a2"], ["b1", "b2"])))
        model.apply(try reply(rev: "2", hosts(["a2", "a1"], ["b2", "b1"])), receivedAt: t0 + 1)
        let screen = model.screen(at: t0)
        XCTAssertEqual(Wall.ids(try Wall.host("host-a", in: screen), "Working"), ["a1", "a2"])
        XCTAssertEqual(Wall.ids(try Wall.host("host-b", in: screen), "Working"), ["b1", "b2"])
    }

    // MARK: "+N more"

    private func hostView(tiles: [(String, String)], more: Int? = nil) throws -> TvHostView {
        let wire = Wall.host("host-a", primary: true, tiles: tiles.map { Wall.tile($0.0, $0.1) }, more: more)
        return try Wall.host("host-a", in: applied(try reply(rev: "1", [wire])).screen(at: t0))
    }

    private func shownIds(_ layout: TvHostLayout) -> [String] { layout.sections.flatMap(\.tiles).map(\.id) }

    func testEverythingShowsWhenItFits() throws {
        let host = try hostView(tiles: [("a", "now"), ("b", "waiting"), ("c", "working")])
        for capacity in [3, 4, 50] {
            let layout = host.fitted(capacity: capacity)
            XCTAssertEqual(shownIds(layout), ["a", "b", "c"], "capacity \(capacity)")
            XCTAssertNil(layout.moreLabel, "capacity \(capacity)")
        }
    }

    func testOneTooManyTilesCutsOneRowForThePlusMoreLabel() throws {
        let host = try hostView(tiles: [("a", "now"), ("b", "waiting"), ("c", "working")])
        let layout = host.fitted(capacity: 2)
        XCTAssertEqual(shownIds(layout), ["a"], "the label takes one row of the capacity")
        XCTAssertEqual(layout.moreLabel, "+2 more")
    }

    func testTilesAreCutInSectionOrderAndEmptySectionsAreDropped() throws {
        let host = try hostView(tiles: [("n1", "now"), ("n2", "now"), ("w1", "waiting"), ("k1", "working"), ("k2", "working")])
        let layout = host.fitted(capacity: 4)
        XCTAssertEqual(shownIds(layout), ["n1", "n2", "w1"])
        XCTAssertEqual(layout.sections.map(\.title), ["Needs you now", "Waiting on you"], "Working has nothing left to show")
        XCTAssertEqual(layout.moreLabel, "+2 more")
        let tight = host.fitted(capacity: 3)
        XCTAssertEqual(shownIds(tight), ["n1", "n2"])
        XCTAssertEqual(tight.sections.map(\.title), ["Needs you now"])
        XCTAssertEqual(tight.moreLabel, "+3 more")
    }

    func testACapacityOfOneOrZeroShowsOnlyTheLabel() throws {
        let host = try hostView(tiles: [("a", "now"), ("b", "waiting"), ("c", "working")])
        for capacity in [1, 0] {
            let layout = host.fitted(capacity: capacity)
            XCTAssertTrue(layout.sections.isEmpty, "capacity \(capacity)")
            XCTAssertEqual(layout.moreLabel, "+3 more", "capacity \(capacity)")
        }
    }

    func testTheWiresMoreCountsTowardThePlusMoreLabel() throws {
        let host = try hostView(tiles: [("a", "now"), ("b", "waiting"), ("c", "working")], more: 5)
        XCTAssertEqual(host.more, 5)
        let layout = host.fitted(capacity: 4)
        XCTAssertEqual(shownIds(layout), ["a", "b", "c"])
        XCTAssertEqual(layout.moreLabel, "+5 more")
        let tighter = host.fitted(capacity: 3)
        XCTAssertEqual(shownIds(tighter), ["a", "b"])
        XCTAssertEqual(tighter.moreLabel, "+6 more")
    }

    func testAHostWithoutMoreReportsZero() throws {
        XCTAssertEqual(try hostView(tiles: [("a", "now")]).more, 0)
    }

    // MARK: Counts lines

    private func hostLine(_ host: [String: Any]) throws -> TvHostView {
        try Wall.host("host-a", in: applied(try reply(rev: "1", [host])).screen(at: t0))
    }

    func testACountsHostSaysItsCountsInWordsInAFixedOrder() throws {
        let screen = try golden("wall-counts.json").screen(at: t0)
        XCTAssertEqual(try Wall.host("host-a", in: screen).countsLine, "1 blocked, 1 working")
        XCTAssertEqual(try Wall.host("host-b", in: screen).countsLine, "1 problem, 1 waiting")
    }

    func testTheCountsLineOrdersBlockedProblemWaitingWorkingAndOmitsZeros() throws {
        let all = try hostLine(Wall.host("host-a", primary: true, level: "counts", blocked: 1, problem: 2, waiting: 3, working: 4))
        XCTAssertEqual(all.countsLine, "1 blocked, 2 problem, 3 waiting, 4 working")
        let some = try hostLine(Wall.host("host-a", primary: true, level: "counts", blocked: 1, working: 2))
        XCTAssertEqual(some.countsLine, "1 blocked, 2 working")
    }

    func testAHostWithNothingRunningSaysSo() throws {
        let quiet = try hostLine(Wall.host("host-a", primary: true, level: "counts"))
        XCTAssertEqual(quiet.countsLine, "Nothing running")
        let onlyIdle = try hostLine(Wall.host("host-a", primary: true, level: "counts", idle: 4))
        XCTAssertEqual(onlyIdle.countsLine, "Nothing running", "idle is not running")
    }

    func testAHostThatShowsTilesHasNoCountsLine() throws {
        let screen = try golden("wall-details.json").screen(at: t0)
        XCTAssertNil(try Wall.host("host-a", in: screen).countsLine)
        XCTAssertNil(try Wall.host("host-b", in: screen).countsLine)
    }

    func testIdleIsASeparateLineOnlyWhenThereAreIdleSessions() throws {
        let idle = try hostLine(Wall.host("host-a", primary: true, level: "counts", working: 1, idle: 7))
        XCTAssertEqual(idle.idleLine, "7 idle")
        XCTAssertEqual(idle.countsLine, "1 working", "idle is not in the counts line")
        let none = try hostLine(Wall.host("host-a", primary: true, level: "counts", working: 1))
        XCTAssertNil(none.idleLine)
        let withTiles = try hostLine(Wall.host("host-a", primary: true, working: 1, idle: 2, tiles: [Wall.tile("t", "working")]))
        XCTAssertEqual(withTiles.idleLine, "2 idle")
    }

    func testSessionsTheTilesDoNotNameAreCounted() throws {
        // Counts say 5 sessions need attention or run; two tiles are named.
        let two = Wall.host("host-a", primary: true, blocked: 1, waiting: 3, working: 1,
                            tiles: [Wall.tile("a", "now"), Wall.tile("b", "working")])
        XCTAssertEqual(try hostLine(two).unnamedLine, "3 not named")
        // The wire's `more` are named elsewhere: 2 tiles + 2 more of 5.
        let withMore = Wall.host("host-a", primary: true, blocked: 1, waiting: 3, working: 1,
                                 tiles: [Wall.tile("a", "now"), Wall.tile("b", "working")], more: 2)
        XCTAssertEqual(try hostLine(withMore).unnamedLine, "1 not named")
    }

    func testNothingIsUnnamedWhenTheTilesAccountForEveryCount() throws {
        let exact = Wall.host("host-a", primary: true, blocked: 1, working: 1,
                              tiles: [Wall.tile("a", "now"), Wall.tile("b", "working")])
        XCTAssertNil(try hostLine(exact).unnamedLine)
        let counts = Wall.host("host-a", primary: true, level: "counts", blocked: 3)
        XCTAssertNil(try hostLine(counts).unnamedLine, "no tiles: the counts line says it all")
    }

    func testTheNamesGoldensCountsHostWithOneTileSaysOneIsNotNamed() throws {
        let screen = try golden("wall-names.json").screen(at: t0)
        let hostC = try Wall.host("host-c", in: screen)
        XCTAssertEqual(hostC.unnamedLine, "1 not named")
        XCTAssertNil(hostC.countsLine)
        XCTAssertNil(try Wall.host("host-b", in: screen).unnamedLine)
    }

    // MARK: Mother

    func testMotherSummarisesItsJobsAndOmitsZeroParts() throws {
        let full = try golden("wall-details.json").screen(at: t0)
        let mother = try XCTUnwrap(full.mother)
        XCTAssertEqual(mother.summary, "2 running \u{00B7} 1 awaiting \u{00B7} 1 failed")
        XCTAssertEqual(mother.tone, .amber)

        func summary(_ running: Int, _ awaiting: Int, _ failed: Int) throws -> TvMotherView? {
            applied(try Wall.decode(Wall.object(mother: Wall.mother(running: running, awaiting: awaiting, failed: failed))))
                .screen(at: t0).mother
        }
        XCTAssertEqual(try summary(3, 0, 0)?.summary, "3 running")
        XCTAssertEqual(try summary(0, 1, 2)?.summary, "1 awaiting \u{00B7} 2 failed")
        XCTAssertEqual(try summary(0, 0, 4)?.summary, "4 failed")
    }

    func testMotherIsBlueWhileEverythingIsJustRunningAndAmberWhenAnythingNeedsYou() throws {
        func tone(_ running: Int, _ awaiting: Int, _ failed: Int) throws -> TvTone? {
            applied(try Wall.decode(Wall.object(mother: Wall.mother(running: running, awaiting: awaiting, failed: failed))))
                .screen(at: t0).mother?.tone
        }
        XCTAssertEqual(try tone(2, 0, 0), .blue)
        XCTAssertEqual(try tone(2, 1, 0), .amber)
        XCTAssertEqual(try tone(0, 0, 1), .amber)
    }

    func testMotherIsAbsentWhenAllThreeCountsAreZero() throws {
        XCTAssertNil(applied(try Wall.green()).screen(at: t0).mother)
    }

    func testMotherJobsShowOnlyThoseWithANameOrStatusLineInAnswerOrder() throws {
        let screen = try golden("wall-details.json").screen(at: t0)
        let jobs = try XCTUnwrap(screen.mother).jobs
        XCTAssertEqual(jobs.map(\.id), ["NdqItmo4xJVTJF9I", "YOoRSlDq10-SEW9N", "4wNDpyYKRT1cJtC6"])
        XCTAssertEqual(jobs.map(\.name), ["Review the migration", "Build the exporter", "Import the fixtures"])
        XCTAssertEqual(jobs.map(\.statusLine), [nil, "failed: a gate did not pass", nil])
        XCTAssertEqual(jobs.map(\.host), ["host-a", "host-b", "host-a"])

        let counted = try XCTUnwrap(try golden("wall-counts.json").screen(at: t0).mother)
        XCTAssertTrue(counted.jobs.isEmpty, "a Counts host sends no jobs")

        let mixed = try Wall.decode(Wall.object(mother: Wall.mother(running: 3, jobs: [
            Wall.job("bare"), Wall.job("named", name: "Named"), Wall.job("status", statusLine: "line"),
        ])))
        XCTAssertEqual(try XCTUnwrap(applied(mixed).screen(at: t0).mother).jobs.map(\.id), ["named", "status"])
    }
}

// MARK: - Dimming

final class TvWallDimTests: XCTestCase {
    private let t0 = Wall.t0

    /// Keeps the wall answering (an unchanged reply every 20 s) from `from` through `through`.
    private func pump(_ model: inout TvWallModel, rev: String, from: TimeInterval, through: TimeInterval) {
        var t = from + 20
        while t <= through {
            model.apply(.unchanged(rev: rev, asOfMs: Wall.ms(t0 + t)), receivedAt: t0 + t)
            t += 20
        }
    }

    private func dimmed(_ model: TvWallModel, _ seconds: TimeInterval) -> Bool {
        model.screen(at: t0 + seconds).isDimmed
    }

    func testAGreenWallDimsAfterThirtyMinutesNotBefore() throws {
        var model = Wall.model()
        model.apply(try Wall.green(rev: "g1"), receivedAt: t0)
        pump(&model, rev: "g1", from: 0, through: 1780)
        XCTAssertFalse(dimmed(model, 0))
        XCTAssertFalse(dimmed(model, 1799), "29:59 is not dimmed")
        XCTAssertNil(model.screen(at: t0 + 1799).dimmedText)
        XCTAssertTrue(dimmed(model, 1800), "30:00 is dimmed")
        let screen = model.screen(at: t0 + 1800)
        XCTAssertEqual(screen.dimmedText, "All clear \u{00B7} \(Wall.time(try XCTUnwrap(model.lastAnswerAt)))")
    }

    func testAnAgingGreenWallCanBeDimmedButALostOneCannot() throws {
        var model = Wall.model()
        model.apply(try Wall.green(rev: "g1"), receivedAt: t0)
        pump(&model, rev: "g1", from: 0, through: 1780)
        XCTAssertEqual(model.staleness(at: t0 + 1815), .aging)
        XCTAssertTrue(dimmed(model, 1815), "aging still dims")
        XCTAssertEqual(model.staleness(at: t0 + 1900), .lost)
        XCTAssertFalse(dimmed(model, 1900), "a lost wall is never dimmed")
        XCTAssertNil(model.screen(at: t0 + 1900).dimmedText)
    }

    func testARedOrAmberWallIsNeverDimmed() throws {
        let replies: [(String, TvWallReply)] = [("red", try Wall.red(rev: "x1")), ("amber", try Wall.amber(rev: "x1"))]
        for (name, reply) in replies {
            var model = Wall.model()
            model.apply(reply, receivedAt: t0)
            pump(&model, rev: "x1", from: 0, through: 2400)
            XCTAssertFalse(dimmed(model, 2400), name)
            XCTAssertFalse(dimmed(model, 2410), name)
        }
    }

    func testConnectingIsNeverDimmed() {
        XCTAssertFalse(Wall.model().screen(at: t0 + 100_000).isDimmed)
    }

    func testARedOrAmberAnswerRestartsTheThirtyMinuteGreenClock() throws {
        let interruptions: [(String, TvWallReply)] = [("red", try Wall.red(rev: "i1")), ("amber", try Wall.amber(rev: "i1"))]
        for (name, interruption) in interruptions {
            var model = Wall.model()
            model.apply(try Wall.green(rev: "g1"), receivedAt: t0)
            pump(&model, rev: "g1", from: 0, through: 1200)
            model.apply(interruption, receivedAt: t0 + 1260)
            model.apply(try Wall.green(rev: "g2"), receivedAt: t0 + 1320)
            pump(&model, rev: "g2", from: 1320, through: 3100)
            // 3119 s after the very first answer, but only 1799 s into the second green run.
            XCTAssertFalse(dimmed(model, 3119), "\(name): the run restarted at 1320")
            XCTAssertTrue(dimmed(model, 3120), name)
        }
    }

    func testAChangedAnswerWhileNotDimmedDoesNotRestartTheClock() throws {
        var model = Wall.model()
        model.apply(try Wall.green(rev: "g1"), receivedAt: t0)
        pump(&model, rev: "g1", from: 0, through: 600)
        model.apply(try Wall.green(rev: "g2"), receivedAt: t0 + 620)
        pump(&model, rev: "g2", from: 620, through: 1780)
        XCTAssertFalse(dimmed(model, 1799))
        XCTAssertTrue(dimmed(model, 1800), "still 30 min after the run began")
    }

    func testUnchangedRepliesAndTheSameRevisionDoNotWakeADimmedWall() throws {
        var model = Wall.model()
        model.apply(try Wall.green(rev: "g1"), receivedAt: t0)
        pump(&model, rev: "g1", from: 0, through: 1900)
        XCTAssertTrue(dimmed(model, 1900))
        model.apply(.unchanged(rev: "g1", asOfMs: Wall.ms(t0 + 1910)), receivedAt: t0 + 1910)
        XCTAssertTrue(dimmed(model, 1910), "an unchanged reply does not wake it")
        model.apply(try Wall.green(rev: "g1"), receivedAt: t0 + 1920)
        XCTAssertTrue(dimmed(model, 1920), "the same revision again does not wake it")
    }

    func testAChangedAnswerWakesADimmedWallAndItDimsAgainThirtyMinutesLater() throws {
        var model = Wall.model()
        model.apply(try Wall.green(rev: "g1"), receivedAt: t0)
        pump(&model, rev: "g1", from: 0, through: 1900)
        XCTAssertTrue(dimmed(model, 1900))

        model.apply(try Wall.green(rev: "g2"), receivedAt: t0 + 1910)
        XCTAssertFalse(dimmed(model, 1910), "it brightens on the next change")
        pump(&model, rev: "g2", from: 1910, through: 1910 + 1780)
        XCTAssertFalse(dimmed(model, 1910 + 1799))
        XCTAssertTrue(dimmed(model, 1910 + 1800))
    }

    func testAChangedAnswerAfterBeingLostAlsoWakesTheWall() throws {
        var model = Wall.model()
        model.apply(try Wall.green(rev: "g1"), receivedAt: t0)
        XCTAssertEqual(model.staleness(at: t0 + 3600), .lost)

        model.apply(try Wall.green(rev: "g2"), receivedAt: t0 + 3600)
        XCTAssertFalse(dimmed(model, 3600), "the old calm does not count after a lost wall")
        pump(&model, rev: "g2", from: 3600, through: 3600 + 1780)
        XCTAssertFalse(dimmed(model, 3600 + 1799))
        XCTAssertTrue(dimmed(model, 3600 + 1800))
    }
}

// MARK: - Drift

final class TvWallDriftTests: XCTestCase {
    /// Several months of instants, at odd spacing so no sample sits on a round boundary.
    private let samples: [Date] = (0..<3000).map { Date(timeIntervalSince1970: 1_797_000_000.37 + Double($0) * 7_919.37) }

    func testTheDriftStaysWithinEightPointsOnBothAxes() {
        XCTAssertEqual(TvWallDrift.maxOffset, 8)
        let extremes = [Date(timeIntervalSince1970: 0), Date(timeIntervalSince1970: -86_400.5),
                        Date(timeIntervalSince1970: 4_000_000_000.7)]
        for date in samples + extremes {
            let offset = TvWallDrift.offset(at: date)
            XCTAssertLessThanOrEqual(abs(offset.x), 8, "x at \(date.timeIntervalSince1970)")
            XCTAssertLessThanOrEqual(abs(offset.y), 8, "y at \(date.timeIntervalSince1970)")
        }
    }

    func testTheDriftMovesAtLeastEveryFiveMinutes() {
        for date in samples {
            XCTAssertNotEqual(TvWallDrift.offset(at: date), TvWallDrift.offset(at: date + 300),
                              "no movement between \(date.timeIntervalSince1970) and five minutes later")
        }
    }

    func testTheDriftIsAPureFunctionOfTime() {
        for date in samples.prefix(50) {
            XCTAssertEqual(TvWallDrift.offset(at: date), TvWallDrift.offset(at: date))
        }
    }
}
