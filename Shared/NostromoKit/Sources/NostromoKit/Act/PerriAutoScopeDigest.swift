// NostromoKit — PerriAutoScopeDigest.swift
//
// What a person agrees to when they turn Perri's auto mode on: the version of the rules they were shown. The
// Mac and the phone compute it from the rules they DREW and never take it from a frame.
// Byte for byte `src/perri_auto/store.rs`; vectors: `tests/fixtures/act/perri-auto-scope-digest-v*.json`.

import Foundation

public enum PerriAutoScopeDigest {
    /// `base64url(sha256("nostromo-perri-auto-scope/2\n{rules_version}\n"))`, no padding.
    public static func digest(rulesVersion: Int) -> String { ActProof.bodyHash(bytes(rulesVersion: rulesVersion)) }

    static func bytes(rulesVersion: Int) -> Data { Data("nostromo-perri-auto-scope/2\n\(rulesVersion)\n".utf8) }
}
