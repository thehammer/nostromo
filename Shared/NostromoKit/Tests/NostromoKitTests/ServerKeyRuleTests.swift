// NostromoKit — ServerKeyRuleTests.swift
//
// When may this device trust a server key it has not pinned? One pure rule for every way a key reaches
// the pairing flow (`ServerKeyRule`):
//
//   no key offered                                  -> .noKey (nothing is sent)
//   no pin saved at all                             -> .proceed
//   the saved pin is the offered key (any host)     -> .proceed
//   another key, at the saved host (canonical)     -> Settings' explicit replace: .replace(old:)
//                                                      anything else: .serverKeyChanged(seen:)
//   another key, at any other host                 -> .differentServer(saved:), every entry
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

    /// Key-first: another key at another host is not "a changed key" (nothing says it is the same
    /// server) and not a free pass either: it is a different server, whatever the entry.
    func testAnotherKeyAtAnotherHostIsADifferentServerForEveryEntryEvenSettings() {
        for entry in [KeyEntry.scan, .link, .typed, .settingsReplace] {
            for state in [Saved.pinnedNotSecured, .secured] {
                let verdict = ServerKeyRule.verdict(credential: credential(state), savedHost: "10.0.0.9", host: host,
                                                    offered: other, entry: entry)
                XCTAssertEqual(verdict, .differentServer(saved: saved), "\(entry), \(state)")
            }
        }
    }

    func testTheSavedKeyAtAnotherHostProceedsForEveryEntry() {
        for entry in [KeyEntry.scan, .link, .typed, .settingsReplace] {
            for state in [Saved.pinnedNotSecured, .secured] {
                let verdict = ServerKeyRule.verdict(credential: credential(state), savedHost: "10.0.0.9", host: host,
                                                    offered: saved, entry: entry)
                XCTAssertEqual(verdict, .proceed, "\(entry), \(state): the same key is the same server at any address")
            }
        }
    }

    func testAnotherKeyWithNoSavedHostIsADifferentServer() {
        for entry in [KeyEntry.scan, .link, .typed, .settingsReplace] {
            let verdict = ServerKeyRule.verdict(credential: credential(.secured), savedHost: nil, host: host,
                                                offered: other, entry: entry)
            XCTAssertEqual(verdict, .differentServer(saved: saved), "\(entry)")
        }
    }

    func testWithNoSavedKeyAnotherHostProceeds() {
        for entry in [KeyEntry.scan, .link, .typed, .settingsReplace] {
            for state in [Saved.unpaired, .pinless] {
                let verdict = ServerKeyRule.verdict(credential: credential(state), savedHost: "10.0.0.9", host: host,
                                                    offered: other, entry: entry)
                XCTAssertEqual(verdict, .proceed, "\(entry), \(state)")
            }
        }
    }

    // MARK: sameHost

    func testSameHostTreatsTheseSpellingsAsOneHost() {
        let rows: [(String, String)] = [
            ("10.0.0.5", "10.0.0.5"),
            ("Mac.Local.", "mac.local"),
            ("10.0.0.5.", "10.0.0.5"),
            ("[fd00::1]", "fd00::1"),
            ("fe80::1", "[FE80:0:0:0:0:0:0:1]"),
            ("::ffff:10.0.0.5", "10.0.0.5"),
            ("::ffff:a00:5", "10.0.0.5"),
            ("[::FFFF:A00:5]", "10.0.0.5"),
            ("[::ffff:a00:5]", "::ffff:10.0.0.5"),
            ("010.000.000.005", "010.000.000.005"),
        ]
        for (a, b) in rows {
            XCTAssertTrue(ServerKeyRule.sameHost(a, b), "\(a) == \(b)")
            XCTAssertTrue(ServerKeyRule.sameHost(b, a), "\(b) == \(a)")
        }
    }

    func testSameHostNeverEquatesAnIPv4SpelledOddlyOrAHostNameWithAnAddress() {
        let rows: [(String, String)] = [
            ("010.000.000.005", "10.0.0.5"),
            ("10.5", "10.0.0.5"),
            ("0xa.0.0.5", "10.0.0.5"),
            ("::ffff:010.000.000.005", "10.0.0.5"),
            ("mac.local", "10.0.0.5"),
            ("mac.local", "::ffff:a00:5"),
            ("10.0.0.5", "10.0.0.6"),
            ("10.0.0.5..", "10.0.0.5"),
            ("fe80::1", "fe80::2"),
            ("mac.local", "other.local"),
        ]
        for (a, b) in rows {
            XCTAssertFalse(ServerKeyRule.sameHost(a, b), "\(a) != \(b)")
            XCTAssertFalse(ServerKeyRule.sameHost(b, a), "\(b) != \(a)")
        }
    }

    // MARK: Aliases of the saved host are the saved host

    func testAnAliasOfTheSavedHostWithAnotherKeyIsAChangedKeyNotADifferentServer() {
        let rows: [(saved: String, met: String)] = [
            ("10.0.0.5", "10.0.0.5."),
            ("10.0.0.5", "::ffff:10.0.0.5"),
            ("10.0.0.5", "::ffff:a00:5"),
            ("10.0.0.5", "[::FFFF:A00:5]"),
            ("mac.local", "Mac.Local."),
            ("fe80::1", "[FE80:0:0:0:0:0:0:1]"),
        ]
        for row in rows {
            for entry in [KeyEntry.scan, .link, .typed] {
                let verdict = ServerKeyRule.verdict(credential: credential(.secured), savedHost: row.saved,
                                                    host: row.met, offered: other, entry: entry)
                XCTAssertEqual(verdict, .serverKeyChanged(seen: other.fingerprint), "\(row.saved) ~ \(row.met), \(entry)")
            }
            let replace = ServerKeyRule.verdict(credential: credential(.secured), savedHost: row.saved,
                                                host: row.met, offered: other, entry: .settingsReplace)
            XCTAssertEqual(replace, .replace(old: saved), "\(row.saved) ~ \(row.met)")
        }
    }

    func testAnOddSpellingOfTheSavedAddressIsADifferentServerNotTheSavedHost() {
        for met in ["010.000.000.005", "10.5", "0xa.0.0.5", "mac.local"] {
            for entry in [KeyEntry.scan, .link, .typed, .settingsReplace] {
                let verdict = ServerKeyRule.verdict(credential: credential(.secured), savedHost: host, host: met,
                                                    offered: other, entry: entry)
                XCTAssertEqual(verdict, .differentServer(saved: saved), "\(met), \(entry)")
            }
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
