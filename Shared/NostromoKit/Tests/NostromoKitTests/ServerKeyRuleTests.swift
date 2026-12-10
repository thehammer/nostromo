// NostromoKit — ServerKeyRuleTests.swift
//
// When may this device trust a server key it has not pinned? One pure rule for every way a key reaches
// the pairing flow (`ServerKeyRule`):
//
//   no key offered                                  -> .noKey (nothing is sent)
//   no pin saved for this host                      -> .proceed
//   the saved pin for this host is the offered key  -> .proceed
//   another key than the one saved for this host    -> Settings' explicit replace: .replace(old:)
//                                                      anything else: .serverKeyChanged(seen:)
//
// "Any pin" means any: a pinned pairing whose token is not secured yet counts like a secured one.
// The port is not part of the rule.

import XCTest
@testable import NostromoKit

final class ServerKeyRuleTests: XCTestCase {

    private let host = "10.0.0.5"
    /// The key the device saved (T1's vector).
    private let saved = ServerPin("sha256/rhiRHf52-8ly7bTSm8h2Ybx-R5K3wjN8fy8IVWSSWAM")!
    /// Another key.
    private let other = ServerPin("sha256/_FO9-tvHZze9UcF5b9sTQzBTNFOA6SewH84suzQQhgQ")!

    private enum Saved: CaseIterable {
        case unpaired, pinless, pinnedNotSecured, secured
    }

    private enum Offered: CaseIterable {
        case same, different, noKey
    }

    private func credential(_ state: Saved) -> DeviceCredential? {
        switch state {
        case .unpaired:
            return nil
        case .pinless:
            return DeviceCredential(token: "tok", deviceId: "dev_1", serverId: "srv-1", name: "iPhone")
        case .pinnedNotSecured:
            return DeviceCredential(token: "tok", deviceId: "dev_1", serverId: "srv-1", name: "iPhone",
                                    serverPin: saved, tokenSecured: false)
        case .secured:
            return DeviceCredential(token: "tok", deviceId: "dev_1", serverId: "srv-1", name: "iPhone",
                                    serverPin: saved, tokenSecured: true)
        }
    }

    private func pin(_ offered: Offered) -> ServerPin? {
        switch offered {
        case .same: return saved
        case .different: return other
        case .noKey: return nil
        }
    }

    /// What the rule must answer for a key that is NOT arriving through Settings' replace.
    private func expected(_ state: Saved, _ offered: Offered) -> ServerKeyVerdict {
        if offered == .noKey { return .noKey }
        let pinSaved = state == .pinnedNotSecured || state == .secured
        if pinSaved && offered == .different { return .serverKeyChanged(seen: other.fingerprint) }
        return .proceed
    }

    // MARK: The table

    func testAKeyThatIsScannedLinkedOrTypedIsTrustedOnlyWhenNoOtherKeyIsSavedForTheHost() {
        for entry in [KeyEntry.scan, .link, .typed] {
            for state in Saved.allCases {
                for offered in Offered.allCases {
                    let verdict = ServerKeyRule.verdict(credential: credential(state), savedHost: host, host: host,
                                                        offered: pin(offered), entry: entry)
                    XCTAssertEqual(verdict, expected(state, offered), "\(entry), \(state), \(offered)")
                }
            }
        }
    }

    func testAPinnedButNotSecuredPairingCountsExactlyLikeASecuredOne() {
        for entry in [KeyEntry.scan, .link, .typed, .settingsReplace] {
            for offered in Offered.allCases {
                let notSecured = ServerKeyRule.verdict(credential: credential(.pinnedNotSecured), savedHost: host,
                                                       host: host, offered: pin(offered), entry: entry)
                let secured = ServerKeyRule.verdict(credential: credential(.secured), savedHost: host,
                                                    host: host, offered: pin(offered), entry: entry)
                XCTAssertEqual(notSecured, secured, "\(entry), \(offered)")
            }
        }
    }

    func testTheChangedKeyNamesTheFingerprintOfTheKeyThatWasOffered() {
        let verdict = ServerKeyRule.verdict(credential: credential(.secured), savedHost: host, host: host,
                                            offered: other, entry: .link)
        XCTAssertEqual(verdict, .serverKeyChanged(seen: other.fingerprint))
        XCTAssertNotEqual(other.fingerprint, saved.fingerprint)
    }

    // MARK: Settings' explicit replace

    func testOnlySettingsReplaceMayReplaceASavedKeyAndItNamesTheOldOne() {
        for state in [Saved.pinnedNotSecured, .secured] {
            let different = ServerKeyRule.verdict(credential: credential(state), savedHost: host, host: host,
                                                  offered: other, entry: .settingsReplace)
            XCTAssertEqual(different, .replace(old: saved), "\(state)")

            let same = ServerKeyRule.verdict(credential: credential(state), savedHost: host, host: host,
                                             offered: saved, entry: .settingsReplace)
            XCTAssertEqual(same, .proceed, "\(state): the same key replaces nothing")
        }
    }

    func testSettingsReplaceWithNoSavedKeyReplacesNothing() {
        for state in [Saved.unpaired, .pinless] {
            for offered in [Offered.same, .different] {
                let verdict = ServerKeyRule.verdict(credential: credential(state), savedHost: host, host: host,
                                                    offered: pin(offered), entry: .settingsReplace)
                XCTAssertEqual(verdict, .proceed, "\(state), \(offered)")
            }
        }
    }

    func testNoKeyIsNoKeyForEveryEntryEvenFromSettings() {
        for entry in [KeyEntry.scan, .link, .typed, .settingsReplace] {
            for state in Saved.allCases {
                let verdict = ServerKeyRule.verdict(credential: credential(state), savedHost: host, host: host,
                                                    offered: nil, entry: entry)
                XCTAssertEqual(verdict, .noKey, "\(entry), \(state)")
            }
        }
    }

    // MARK: Which host the saved key applies to

    func testAKeyMetAtAnotherHostThanTheSavedOneIsNotAChangedKey() {
        for entry in [KeyEntry.scan, .link, .typed, .settingsReplace] {
            for state in [Saved.pinnedNotSecured, .secured] {
                let verdict = ServerKeyRule.verdict(credential: credential(state), savedHost: "10.0.0.9", host: host,
                                                    offered: other, entry: entry)
                XCTAssertEqual(verdict, .proceed, "\(entry), \(state): the saved key belongs to another server")
            }
        }
    }

    func testWithNoSavedHostNoSavedKeyAppliesToAnyHost() {
        for entry in [KeyEntry.scan, .link, .typed, .settingsReplace] {
            let verdict = ServerKeyRule.verdict(credential: credential(.secured), savedHost: nil, host: host,
                                                offered: other, entry: entry)
            XCTAssertEqual(verdict, .proceed, "\(entry)")
        }
    }

    func testTheHostIsComparedIgnoringCaseAndIPv6Brackets() {
        let rows: [(saved: String, met: String)] = [
            ("Server.Local", "server.local"),
            ("server.local", "SERVER.LOCAL"),
            ("[fd00::1]", "fd00::1"),
            ("fd00::1", "[fd00::1]"),
            ("[FD00::A]", "fd00::a"),
        ]
        for row in rows {
            let changed = ServerKeyRule.verdict(credential: credential(.secured), savedHost: row.saved, host: row.met,
                                                offered: other, entry: .link)
            XCTAssertEqual(changed, .serverKeyChanged(seen: other.fingerprint),
                           "\(row.saved) and \(row.met) are the same host, so another key is a changed key")

            let replaced = ServerKeyRule.verdict(credential: credential(.secured), savedHost: row.saved, host: row.met,
                                                 offered: other, entry: .settingsReplace)
            XCTAssertEqual(replaced, .replace(old: saved), "\(row.saved) and \(row.met)")

            let same = ServerKeyRule.verdict(credential: credential(.secured), savedHost: row.saved, host: row.met,
                                             offered: saved, entry: .link)
            XCTAssertEqual(same, .proceed, "\(row.saved) and \(row.met)")
        }
    }
}
