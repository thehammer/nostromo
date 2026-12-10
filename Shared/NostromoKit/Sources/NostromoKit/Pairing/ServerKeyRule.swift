// NostromoKit — ServerKeyRule.swift
//
// When may this device trust a server key it has not pinned? One rule for every way a key reaches
// the pairing flow (the in-app scanner, a `nostromo://` link opened by Camera or Safari, a typed
// address whose key `ServerKeyProbe` read, and Settings):
//
//   no key offered (a link without `fp`)                       -> nothing is sent
//   no pin saved for this host (no pairing, a pinless one, or one at another host) -> go on
//   the saved pin for this host is the offered key             -> go on
//   the saved pin for this host is NOT the offered key:
//     Settings ▸ Secure this iPhone / Compare server key, by hand -> replace it (the red warning)
//     anything else                                              -> "server key changed"; nothing is
//                                                                   sent (no PairCheck, no proof, no code)
//
// "Any pin" means any: a pinned pairing whose token is not secured yet counts exactly like a secured
// one. A link can never ask for the replace path; only Settings passes `.settingsReplace`
// (`tests/ios_policy/test_ios_tls_policy.py`).

import Foundation

/// How a server key reached the pairing flow.
public enum KeyEntry: Equatable, Sendable {
    /// The in-app QR scanner.
    case scan
    /// A `nostromo://` link (the system Camera, Safari, another app).
    case link
    /// A typed address; the key was read by `ServerKeyProbe`.
    case typed
    /// Settings ▸ Secure this iPhone (scan) or Compare server key, chosen by hand: the only entry that
    /// may replace a saved key.
    case settingsReplace
}

public enum ServerKeyVerdict: Equatable, Sendable {
    case proceed
    /// The saved key `old` is replaced (only `.settingsReplace`).
    case replace(old: ServerPin)
    /// Another key than the one saved for this host: nothing is sent. `seen` is its fingerprint.
    case serverKeyChanged(seen: String)
    /// No key was offered: nothing is sent.
    case noKey
}

public enum ServerKeyRule {
    /// `credential`: the saved pairing, if any; `savedHost`: the address it is used at (nil: none, so
    /// its pin applies to no host). `host`: where the offered key `offered` was met.
    public static func verdict(credential: DeviceCredential?, savedHost: String?, host: String,
                               offered: ServerPin?, entry: KeyEntry) -> ServerKeyVerdict {
        guard let offered else { return .noKey }
        guard let saved = credential?.serverPin, let savedHost,
              PinnedSessionDelegate.normalized(savedHost) == PinnedSessionDelegate.normalized(host) else {
            return .proceed
        }
        if saved.matches(offered) { return .proceed }
        return entry == .settingsReplace ? .replace(old: saved) : .serverKeyChanged(seen: offered.fingerprint)
    }
}
