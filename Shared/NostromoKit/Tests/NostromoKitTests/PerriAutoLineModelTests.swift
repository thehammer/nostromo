// NostromoKit — PerriAutoLineModelTests.swift
//
// What the phone says about one Mac's auto mode and what it offers there. What these guard:
//   * turning it on or keeping it on is offered only where the Mac, the tier and the acceptance all allow it,
//     and never on a Mac that says `at_mac_only`;
//   * turning it off is offered wherever it is on, whatever the tier or the kind of Mac;
//   * a Mac that is away is never shown as on now, and offers nothing;
//   * the words for who turned it off, why it stopped, and where this phone's own tap stands;
//   * the sheet cannot be confirmed for rules this build does not hold.

import XCTest
@testable import NostromoKit

final class PerriAutoLineModelTests: XCTestCase {

    private typealias Model = PerriAutoLineModel
    private typealias Attempt = PerriAutoAttempt
    private typealias Phase = PerriAutoAttempt.Phase

    private let utc = TimeZone(identifier: "UTC")!
    /// 18 Nov 2026, 12:13 pm UTC: the day of the goldens' last post (12:06 pm).
    private let now = Date(timeIntervalSince1970: 1_795_004_000)
    /// 19 Nov 2026, 12:06 pm UTC: the day it ended (11:06 am).
    private let nextDay = Date(timeIntervalSince1970: 1_795_090_000)
    private let endedMs: Int64 = 1_795_086_360_000

    private let onLine = "on: Auto mode on · 3 posted · last 12:06 pm"

    private func card(_ entry: String, _ edit: (inout [String: Any]) -> Void = { _ in }) throws
        -> PerriDeviceAutoCard {
        try PerriAutoFixtures.card(entry, edit)
    }

    private func model(_ card: PerriDeviceAutoCard, holdsAct: Bool = true, accepted: Bool = true, away: Bool = false,
                       turnedOffHereAtMs: Int64? = nil, attempt: Attempt? = nil, at date: Date? = nil) -> Model {
        Model(PerriAutoLineInput(host: "mac-b", card: card, holdsAct: holdsAct, isAccepted: accepted, isAway: away,
                                 device: "iPhone", turnedOffHereAtMs: turnedOffHereAtMs, attempt: attempt,
                                 now: date ?? now, timeZone: utc))
    }

    private func say(_ model: Model) -> [String] { model.lines.map { "\($0.kind): \($0.text)" } }

    private func texts(_ model: Model, _ kind: Model.Line.Kind) -> [String] {
        model.lines.filter { $0.kind == kind }.map(\.text)
    }

    private func attempt(_ kind: Attempt.Kind, _ phase: Phase) -> Attempt {
        Attempt(id: "tap-1", kind: kind, phase: phase)
    }

    // MARK: - On

    func testOnSaysHowManyItPostedAndOffersOnlyOff() throws {
        for entry in ["personal_on", "work_on"] {
            let m = model(try card(entry))

            XCTAssertEqual(say(m), [onLine], entry)
            XCTAssertEqual(m.controls, [.turnOff(isEnabled: true)], entry)
            XCTAssertEqual(m.accessibilityLabel, "Auto mode on, 3 posted, last 12:06 pm", entry)
        }
    }

    func testWithNothingPostedYetItSaysSo() throws {
        let m = model(try card("personal_on") {
            $0["posts_since_armed"] = 0
            $0["last_post_min"] = nil
        })

        XCTAssertEqual(say(m), ["on: Auto mode on · 0 posted · last none yet"])
    }

    func testAPostOfAnotherDayNamesTheDay() throws {
        XCTAssertEqual(say(model(try card("personal_on"), at: nextDay)),
                       ["on: Auto mode on · 3 posted · last Nov 18, 12:06 pm"])
    }

    // MARK: - Reconfirm due

    private let turnsOff = "Turns off Nov 28, 11:06 am unless you keep it on"

    func testReconfirmDueSaysWhenItTurnsOffAndOffersKeepOnAndOff() throws {
        let m = model(try card("personal_reconfirm_due"))

        XCTAssertEqual(say(m), [onLine, "detail: \(turnsOff)"])
        XCTAssertEqual(m.controls, [.keepOn(isEnabled: true), .turnOff(isEnabled: true)])
        XCTAssertEqual(m.accessibilityLabel, "Auto mode on, 3 posted, last 12:06 pm. \(turnsOff)")
    }

    func testAWorkMacsReconfirmIsForTheMacAndItCanStillBeTurnedOff() throws {
        let m = model(try card("work_reconfirm_due"))

        XCTAssertEqual(say(m), [onLine, "detail: \(turnsOff)", "blocked: Keep it on at mac-b"])
        XCTAssertEqual(m.controls, [.turnOff(isEnabled: true)])
    }

    // MARK: - Every state, tier, acceptance, device_arm and reach

    private enum Shape { case on, reconfirm, armable, unavailable, unreadable }

    private func armBlock(_ arm: String) -> String? {
        switch arm {
        case "at_mac_only":           return "Turn it on at mac-b"
        case "switched_off":          return "Perri from devices is off on mac-b"
        case "perri_off":             return "Perri is not set up on mac-b"
        case "not_configured_at_mac": return "Turn it on at mac-b first"
        case "unavailable":           return "Not available on mac-b"
        case "allowed":               return nil
        default:                      return "Turn it on at mac-b"
        }
    }

    /// Why this phone cannot turn it on (or keep it on) there, nil when it can.
    private func blocked(_ shape: Shape, arm: String, holdsAct: Bool, accepted: Bool) -> String? {
        let why = armBlock(arm) ?? (accepted ? nil : "mac-b has not accepted this iPhone")
        switch shape {
        case .armable:
            return holdsAct ? why : "Turn it on at mac-b"
        case .reconfirm:
            if !holdsAct || arm == "at_mac_only" || arm == "something_new" { return "Keep it on at mac-b" }
            return why
        case .on, .unavailable, .unreadable:
            return nil
        }
    }

    func testWhatIsOfferedForEveryStateTierAcceptanceArmAndReach() throws {
        let states: [(Shape, String, String)] = [
            (.on, "personal_on", "on"),
            (.reconfirm, "personal_reconfirm_due", "reconfirm due"),
            (.armable, "personal_off", "off"),
            (.armable, "personal_tripped_github_refused", "tripped"),
            (.armable, "personal_lapsed_not_reconfirmed", "lapsed"),
            (.unavailable, "personal_unavailable_no_login", "unavailable"),
            (.unreadable, "personal_on", "unknown"),
        ]
        let arms = ["allowed", "at_mac_only", "switched_off", "perri_off", "not_configured_at_mac", "unavailable",
                    "something_new"]
        for (shape, entry, name) in states {
            for arm in arms {
                let decoded = try card(entry) {
                    $0["device_arm"] = arm
                    if shape == .unreadable { $0["state"] = "warping" }
                }
                for holdsAct in [true, false] {
                    for accepted in [true, false] {
                        for away in [true, false] {
                            let what = "\(name) \(arm) act=\(holdsAct) accepted=\(accepted) away=\(away)"
                            let m = model(decoded, holdsAct: holdsAct, accepted: accepted, away: away)
                            let why = blocked(shape, arm: arm, holdsAct: holdsAct, accepted: accepted)
                            var controls: [Model.Control] = []
                            var blockedLines: [String] = []
                            let isOn = shape == .on || shape == .reconfirm
                            if away {
                                if isOn { blockedLines = ["Turn it off at mac-b"] }
                            } else {
                                switch shape {
                                case .on, .unreadable:
                                    controls = [.turnOff(isEnabled: true)]
                                case .reconfirm:
                                    controls = why == nil ? [.keepOn(isEnabled: true), .turnOff(isEnabled: true)]
                                                          : [.turnOff(isEnabled: true)]
                                    blockedLines = why.map { [$0] } ?? []
                                case .armable:
                                    controls = why == nil ? [.turnOn(isEnabled: true)] : []
                                    blockedLines = why.map { [$0] } ?? []
                                case .unavailable:
                                    break
                                }
                            }

                            XCTAssertEqual(m.controls, controls, what)
                            XCTAssertEqual(texts(m, .blocked), blockedLines, what)
                            if away { XCTAssertTrue(texts(m, .on).isEmpty, what) }
                        }
                    }
                }
            }
        }
    }

    // MARK: - Away

    func testAnAwayMacThatWasOnIsOnlyLastKnown() throws {
        for entry in ["personal_on", "work_on", "personal_reconfirm_due"] {
            let m = model(try card(entry), away: true)

            XCTAssertEqual(say(m), ["lastKnown: Auto mode was on when mac-b was last seen",
                                    "blocked: Turn it off at mac-b"], entry)
            XCTAssertEqual(m.controls, [], entry)
        }
    }

    func testAnAwayMacInAnyOtherStateWasOff() throws {
        for entry in ["personal_off", "personal_off_by_device", "work_tripped_github_refused",
                      "personal_lapsed_rules_changed", "personal_unavailable_no_login"] {
            let m = model(try card(entry), away: true)

            XCTAssertEqual(say(m), ["lastKnown: Auto mode was off when mac-b was last seen"], entry)
            XCTAssertEqual(m.controls, [], entry)
        }
    }

    func testAnAwayMacIgnoresThisPhonesTap() throws {
        for tap in [attempt(.turnOff, .sending), attempt(.turnOn, .accepted(atMs: endedMs))] {
            let m = model(try card("personal_on"), away: true, attempt: tap)

            XCTAssertEqual(say(m), ["lastKnown: Auto mode was on when mac-b was last seen",
                                    "blocked: Turn it off at mac-b"], "\(tap.kind)")
            XCTAssertEqual(m.controls, [])
        }
    }

    // MARK: - Off, and who turned it off

    func testOffWithNobodyNamedSaysOnlyOff() throws {
        let m = model(try card("personal_off"))

        XCTAssertEqual(say(m), ["state: Auto mode off", "blocked: Turn it on at mac-b first"])
    }

    func testOffSaysWhoTurnedItOffAndWhen() throws {
        let cases: [(String, String, String, String)] = [
            ("another device", "device", "Sample iPhone", "Turned off from Sample iPhone · 11:06 am"),
            ("an unnamed device", "device", "", "Turned off from a device · 11:06 am"),
            ("the Mac", "mac", "mac-b", "Turned off at mac-b · 11:06 am"),
            ("the command line", "local", "", "Turned off from the command line · 11:06 am"),
        ]
        for (name, kind, who, line) in cases {
            let m = model(try card("personal_off_by_device") { $0["ended_by"] = ["kind": kind, "name": who] },
                          at: nextDay)

            XCTAssertEqual(say(m), ["state: Auto mode off", "detail: \(line)"], name)
            XCTAssertEqual(m.controls, [.turnOn(isEnabled: true)], name)
        }
    }

    func testOffByNobodyAPersonWouldKnowHasNoDetail() throws {
        for kind in ["trip", "lapse", "cat"] {
            let m = model(try card("personal_off_by_device") { $0["ended_by"] = ["kind": kind, "name": ""] },
                          at: nextDay)

            XCTAssertEqual(say(m), ["state: Auto mode off"], kind)
        }
    }

    func testAnOffOfThisPhoneWithinTwoMinutesSaysSo() throws {
        let off = try card("personal_off_by_device")
        for delta: Int64 in [-90_000, 0, 90_000] {
            XCTAssertEqual(texts(model(off, turnedOffHereAtMs: endedMs + delta, at: nextDay), .detail),
                           ["Turned off from this iPhone · 11:06 am"], "\(delta)")
        }
        for delta: Int64 in [-180_000, 180_000] {
            XCTAssertEqual(texts(model(off, turnedOffHereAtMs: endedMs + delta, at: nextDay), .detail),
                           ["Turned off from Sample iPhone · 11:06 am"], "\(delta)")
        }
        let atMac = try card("personal_off_by_device") { $0["ended_by"] = ["kind": "mac", "name": "mac-b"] }
        XCTAssertEqual(texts(model(atMac, turnedOffHereAtMs: endedMs, at: nextDay), .detail),
                       ["Turned off at mac-b · 11:06 am"], "somebody else's off at the same time")
    }

    // MARK: - Why it stopped

    func testATripSaysWhy() throws {
        let cases: [(String, String)] = [
            ("github_refused", "Auto mode turned itself off: GitHub refused a review"),
            ("github_rate_limited", "Auto mode turned itself off: GitHub is limiting reviews"),
            ("outcome_unknown", "Auto mode turned itself off: a review's result is unknown: check it on GitHub"),
            ("repeated_failures", "Auto mode turned itself off: three reviews in a row were not posted"),
        ]
        for (word, line) in cases {
            let m = model(try card("personal_tripped_\(word)"))

            XCTAssertEqual(say(m), ["state: \(line)"], word)
            XCTAssertEqual(m.controls, [.turnOn(isEnabled: true)], word)
        }
        for reason in ["solar_flare", nil] as [String?] {
            let m = model(try card("personal_tripped_github_refused") {
                if let reason { $0["trip"] = reason } else { $0["trip"] = nil }
            })

            XCTAssertEqual(say(m), ["state: Auto mode turned itself off"], reason ?? "none")
        }
    }

    func testALapseSaysWhy() throws {
        let cases: [(String, String)] = [
            ("not_reconfirmed", "Auto mode lapsed: it was not kept on after 7 days"),
            ("identity_changed", "Auto mode lapsed: the GitHub account changed"),
            ("rules_changed", "Auto mode lapsed: Nostromo's auto-mode rules changed: look at them again"),
        ]
        for (word, line) in cases {
            let m = model(try card("personal_lapsed_\(word)"))

            XCTAssertEqual(say(m), ["state: \(line)"], word)
            XCTAssertEqual(m.controls, [.turnOn(isEnabled: true)], word)
        }
        for reason in ["old_age", nil] as [String?] {
            let m = model(try card("personal_lapsed_not_reconfirmed") {
                if let reason { $0["lapse"] = reason } else { $0["lapse"] = nil }
            })

            XCTAssertEqual(say(m), ["state: Auto mode lapsed"], reason ?? "none")
        }
    }

    func testAMacWithoutAutoModeAndAStateThisBuildCannotRead() throws {
        let unavailable = model(try card("personal_unavailable_perri_disabled"))
        XCTAssertEqual(say(unavailable), ["state: Auto mode is not available on mac-b"])
        XCTAssertEqual(unavailable.controls, [])

        let unknown = model(try card("personal_on") { $0["state"] = "warping" }, holdsAct: false)
        XCTAssertEqual(say(unknown), ["state: Auto mode can't be read here: look at mac-b"])
        XCTAssertEqual(unknown.controls, [.turnOff(isEnabled: true)])
    }

    func testNoLineSpeaksOfAnHourlyCountOrARepositoryList() throws {
        for entry in try PerriAutoFixtures.statuses().keys.sorted() {
            for away in [true, false] {
                for line in model(try card(entry), away: away).lines {
                    XCTAssertFalse(line.text.lowercased().contains("hour"), "\(entry): \(line.text)")
                    XCTAssertFalse(line.text.lowercased().contains("repositor"), "\(entry): \(line.text)")
                }
            }
        }
    }

    // MARK: - This phone's off

    func testWhileTheOffIsOnItsWayItCannotBeTappedAgain() throws {
        for entry in ["personal_on", "personal_reconfirm_due"] {
            let m = model(try card(entry), attempt: attempt(.turnOff, .sending))

            XCTAssertEqual(say(m), [onLine, "detail: Turning off…"], entry)
            XCTAssertEqual(m.controls, [.turnOff(isEnabled: false)], entry)
        }
    }

    func testAnAcceptedOffShowsOffBeforeTheCardCatchesUp() throws {
        let m = model(try card("personal_on"), attempt: attempt(.turnOff, .accepted(atMs: endedMs)))

        XCTAssertEqual(say(m), ["state: Auto mode off"])
        XCTAssertEqual(m.controls, [])
    }

    func testAnOffThatDidNotHappenSaysSoAndCanBeTappedAgain() throws {
        let cases: [(Phase, String)] = [
            (.refused(.hostUnreachable), "mac-b is not reachable: turn it off at the Mac"),
            (.refused(.kindNotAllowed), "Not from this device"),
            (.refused(.rateLimited), "Not turned off: turn it off at mac-b"),
            (.refused(nil), "Not turned off: turn it off at mac-b"),
            (.noAnswer, "Not turned off: turn it off at mac-b"),
        ]
        for (phase, line) in cases {
            let m = model(try card("personal_on"), attempt: attempt(.turnOff, phase))

            XCTAssertEqual(texts(m, .notDone), [line], "\(phase)")
            XCTAssertEqual(texts(m, .on), ["Auto mode on · 3 posted · last 12:06 pm"], "it is still on: \(phase)")
            XCTAssertEqual(m.controls, [.turnOff(isEnabled: true)], "\(phase)")
        }
    }

    // MARK: - This phone's turn on and keep on

    func testDuringFaceIDTheArmControlIsDisabled() throws {
        let on = model(try card("personal_off_by_device"), attempt: attempt(.turnOn, .authenticating))
        XCTAssertEqual(on.controls, [.turnOn(isEnabled: false)])

        let keep = model(try card("personal_reconfirm_due"), attempt: attempt(.keepOn, .authenticating))
        XCTAssertEqual(keep.controls, [.keepOn(isEnabled: false), .turnOff(isEnabled: true)])
    }

    func testWhileTurningOnOrKeepingOnItSaysSo() throws {
        let on = model(try card("personal_tripped_github_refused"), attempt: attempt(.turnOn, .sending))
        XCTAssertEqual(texts(on, .detail), ["Turning on…"])

        let armed = model(try card("personal_off_by_device"), attempt: attempt(.turnOn, .sending))
        XCTAssertEqual(armed.controls, [.turnOn(isEnabled: false)])

        let keep = model(try card("personal_reconfirm_due"), attempt: attempt(.keepOn, .sending))
        XCTAssertTrue(texts(keep, .detail).contains("Keeping it on…"), "\(say(keep))")
        XCTAssertEqual(keep.controls, [.keepOn(isEnabled: false), .turnOff(isEnabled: true)])
    }

    func testAnAcceptedTurnOnShowsOnBeforeTheCardCatchesUp() throws {
        for entry in ["personal_off_by_device", "personal_tripped_github_refused", "personal_lapsed_rules_changed"] {
            let m = model(try card(entry), attempt: attempt(.turnOn, .accepted(atMs: endedMs)))

            XCTAssertEqual(say(m), ["on: Auto mode on"], entry)
            XCTAssertEqual(m.controls, [.turnOff(isEnabled: true)], entry)
        }
    }

    func testAnAcceptedKeepOnDropsTheWarningBeforeTheCardCatchesUp() throws {
        let m = model(try card("personal_reconfirm_due"), attempt: attempt(.keepOn, .accepted(atMs: endedMs)))

        XCTAssertEqual(say(m), [onLine])
        XCTAssertEqual(m.controls, [.turnOff(isEnabled: true)])
    }

    func testEveryRefusalOfATurnOnIsInWordsAndItCanBeTappedAgain() throws {
        let cases: [(Phase, String)] = [
            (.refused(.scopeChanged), "The rules changed: look again"),
            (.refused(.notConfiguredAtMac), "Turn it on at mac-b first"),
            (.refused(.autoUnavailable), "Not available on mac-b"),
            (.refused(.egressMetadata), "Turn it on at mac-b"),
            (.refused(.kindNotAllowed), "Not from this device"),
            (.refused(.perriOff), "Perri from devices is off on mac-b"),
            (.refused(.perriUnavailable), "Perri is not set up on mac-b"),
            (.refused(.notAccepted), "mac-b has not accepted this iPhone"),
            (.refused(.clockSkew), "Check this iPhone's date and time"),
            (.refused(.rateLimited), "Too many actions, wait a moment"),
            (.refused(.expired), "Expired: not sent within 1 minute"),
            (.expired, "Expired: not sent within 1 minute"),
            (.refused(.mayHaveReached), "No answer from mac-b: look at it there"),
        ]
        for (phase, line) in cases {
            let on = model(try card("personal_off_by_device"), attempt: attempt(.turnOn, phase))
            XCTAssertEqual(texts(on, .notDone), [line], "\(phase)")
            XCTAssertEqual(on.controls, [.turnOn(isEnabled: true)], "\(phase)")

            let keep = model(try card("personal_reconfirm_due"), attempt: attempt(.keepOn, phase))
            XCTAssertEqual(texts(keep, .notDone), [line], "\(phase)")
            XCTAssertEqual(keep.controls, [.keepOn(isEnabled: true), .turnOff(isEnabled: true)], "\(phase)")
        }
    }

    // MARK: - The sheet

    private func sheet(_ card: PerriDeviceAutoCard, _ op: PerriAutoOp = .arm) -> PerriAutoSheetModel {
        PerriAutoSheetModel(host: "mac-b", card: card, op: op)
    }

    func testTheSheetSaysTheRulesAndWhatItWillDo() throws {
        let rules = try XCTUnwrap(PerriAutoRules.rules(for: 1))
        let cases: [(PerriAutoOp, String, String, String)] = [
            (.arm, "Let Perri post her reviews without asking?", "Turn on", "Turn on Perri's auto mode on mac-b"),
            (.reconfirm, "Keep Perri's auto mode on?", "Keep it on", "Keep Perri's auto mode on on mac-b"),
        ]
        for (op, title, confirm, reason) in cases {
            let model = sheet(try card("personal_off_by_device"), op)

            XCTAssertEqual(model.title, title)
            XCTAssertEqual(model.confirmTitle, confirm)
            XCTAssertEqual(model.promptReason, reason)
            XCTAssertEqual(model.lines, rules.lines(postsAs: "your GitHub account on mac-b"))
            XCTAssertEqual(model.footnote, "You can turn it off here at any time")
            XCTAssertTrue(model.canConfirm)
            XCTAssertNil(model.blockedLine)
        }
    }

    func testASheetForRulesThisBuildDoesNotHoldCannotBeConfirmed() throws {
        for op in [PerriAutoOp.arm, .reconfirm] {
            let newer = sheet(try card("personal_off_by_device") {
                $0["rules_version"] = 2
                $0["scope_digest"] = PerriAutoFixtures.digestV2
            }, op)
            XCTAssertFalse(newer.canConfirm)
            XCTAssertEqual(newer.lines, [])
            XCTAssertEqual(newer.blockedLine, "Update Nostromo to turn auto mode on here")

            let other = sheet(try card("personal_off_by_device") {
                $0["scope_digest"] = PerriAutoFixtures.digestV2
            }, op)
            XCTAssertFalse(other.canConfirm)
            XCTAssertEqual(other.blockedLine, "This can't be checked here: turn it on at mac-b")
        }
    }
}
