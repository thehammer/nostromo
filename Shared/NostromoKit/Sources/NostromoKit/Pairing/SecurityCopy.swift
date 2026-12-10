// NostromoKit — SecurityCopy.swift
//
// Every sentence about the secure connection (T3): pairing over TLS, the server-key check, "Secure this
// iPhone", the Settings ▸ Connection row, the banners and one line per rotation refusal reason
// (`tests/fixtures/tls/rotate-refusal-reasons.json`). One file so `SecurityCopyTests` can pin them and
// no view hand-types a sentence. `kind` is "iPhone" or "iPad"; a fingerprint is `4F2A 91C3 7B10 E5D2`.

import Foundation

public enum SecurityCopy {

    // MARK: Pairing over TLS

    /// A scanned link without `fp`. Nothing was sent.
    public static let linkNotSecure =
        "This code can't set up a secure connection. Use the code from a Mac whose link is secure, "
        + "or from `nostromo device pair` on your server."

    /// The server offers no TLS (typed pairing). There is no plaintext pairing from this app.
    public static let noTLSPairing =
        "This Nostromo server doesn't offer a secure connection yet. Update it, then pair again."
    /// The same, when securing an existing pairing.
    public static let noTLSSecuring =
        "This Nostromo server doesn't offer a secure connection yet. Update it, then try again."

    /// The key check before a typed code (pairing).
    public static let keyCheckPrompt = "Check that your Mac's pairing screen shows this server key:"
    public static func keyCheck(fingerprint: String) -> String { "\(keyCheckPrompt) \(fingerprint)" }

    /// The key check before a typed code (securing, from Settings ▸ Compare server key).
    public static let compareKeyPrompt =
        "Check that your Mac's Devices screen, or `nostromo tls show` on your server, shows:"
    public static func compareKey(fingerprint: String) -> String { "\(compareKeyPrompt) \(fingerprint)" }

    public static let itMatches = "It matches"
    public static let itDoesNotMatch = "It doesn't match"
    public static let checkKeyTitle = "Check the server key"

    /// "It doesn't match".
    public static func keyRejected(kind: String) -> String {
        "Don't pair. Someone may be between this \(kind) and your server."
    }

    /// Under a typed code (the primary counts a wrong code against every open one).
    public static let codeTriesHint =
        "A wrong code counts against every open code. After 5 wrong tries they all stop working; "
        + "make a new one on your Mac."

    /// The code field after "It matches" when securing.
    public static let enterSecureCode = "Enter the code from Pair a Device… on your Mac"

    // MARK: Securing an existing pairing

    public static func secureAction(kind: String) -> String { "Secure this \(kind)" }
    public static func secureOfferTitle(kind: String) -> String { "Secure this \(kind)'s connection" }
    public static func keepsPairing(kind: String) -> String {
        "This \(kind) keeps its name and permissions; the Mac will say Secured."
    }
    /// The scanned code names another address than the one this device uses.
    public static func addressChanged(kind: String, old: String, new: String) -> String {
        "This code is for Nostromo at \(new), but this \(kind) uses \(old). Secure it only if they are the same server."
    }
    public static func pairInstead(address: String) -> String { "Pair with \(address) Instead" }
    /// Re-securing with a different key than the one this device pinned.
    public static func replacesKey(kind: String, old: String) -> String {
        "This isn't the server key this \(kind) saved (\(old)). Continue only if your server's key was changed on purpose."
    }
    public static let securing = "Securing…"
    /// The Face ID prompt's reason when an Act device signs the rotation.
    public static func faceIDReason(kind: String) -> String { "Secure this \(kind)'s connection to Nostromo" }
    public static func secured(kind: String) -> String { "This \(kind)'s connection is secure." }
    /// The rotation's new token was refused before it worked; the old one was restored.
    public static let securingDidNotFinish = "Securing didn't finish. Scan a new code to try again."
    /// Face ID was cancelled before anything was sent.
    public static func signingCancelled(kind: String) -> String { refusal(.proofRequired, kind: kind) }

    /// One sentence per refusal reason. None of them changes the pairing.
    public static func refusal(_ reason: DeviceAdminRefusal, kind: String) -> String {
        switch reason {
        case .codeInvalid, .codeExpired:
            return "That code didn't work. Choose Pair a Device… on your Mac again and scan the new code."
        case .issuerNotSecure:
            return "That Mac's link to your server isn't secure yet. Use a Mac whose Devices screen shows a "
                + "server key, or `nostromo device pair` on your server."
        case .proofRequired, .badProof:
            return "Face ID is needed to secure this \(kind). Try again."
        case .rateLimited:
            return "Too many tries. Wait an hour, then try again. If it keeps happening, remove this \(kind) "
                + "on your Mac and pair it again."
        case .tokenNotCurrent:
            return "Try again."
        case .tlsRequired, .notPermitted:
            return "Couldn't secure this \(kind). Try again."
        }
    }

    /// The server at the address showed another key than the one this device pinned.
    public static func serverKeyChanged(seen: String) -> String {
        let now = seen.isEmpty ? "" : " (now \(seen))"
        return "Nostromo's server key changed\(now). If you didn't change it, don't continue."
    }

    // MARK: Settings ▸ Connection

    public static let connectionSection = "Connection"
    public static func secureRow(fingerprint: String) -> String { "Secure · \(fingerprint)" }
    public static let notSecureRow = "Not secure"
    public static let scanOption = "Scan the code on your Mac"
    public static func scanCaption(kind: String) -> String {
        "On a Mac whose Devices screen shows a server key, choose Pair a Device… and point at the code. "
            + "This \(kind) keeps its name and permissions; the Mac will say Secured."
    }
    public static let compareOption = "Compare server key"
    /// Only a hint from `Welcome.features` (`tls_v1`): it never pins anything.
    public static let serverOffersTLS = "Your server offers a secure connection"

    // MARK: Banners

    public static func secureConnectionNeededBanner(kind: String) -> String {
        "Nostromo now needs a secure connection. Secure this \(kind) in Settings ▸ Connection."
    }
    public static func serverKeyChangedBanner(seen: String, kind: String) -> String {
        "\(serverKeyChanged(seen: seen)) Secure this \(kind) again in Settings."
    }
    /// The banner button that opens Settings ▸ Connection.
    public static let openConnectionSettings = "Settings"
}
