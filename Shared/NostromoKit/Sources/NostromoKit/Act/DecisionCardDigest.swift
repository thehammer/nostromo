// NostromoKit — DecisionCardDigest.swift
//
// The digest of a decision card, computed on the phone from what the card DREW (the prompt, the detail
// and every choice as the model holds them), never read from the frame. Byte for byte the daemon's
// `decision_card_digest` (`src/ipc/act/decide.rs`, `docs/device-decisions.md`); the vectors in
// `tests/fixtures/act/decision-card-digest-*.json` hold both sides to it.
//
//   nostromo-decision-card/1\n
//   {request_id}\n
//   {deadline_ms or empty}\n
//   {byte_len(prompt)}:{prompt}\n
//   {byte_len(detail)}:{detail}\n            (detail "" and 0 when absent)
//   {choice_count}\n
//   per choice: {byte_len(id)}:{id}\t{byte_len(label)}:{label}\t{byte_len(detail)}:{detail}\n
//
// `deadline_ms` is the host's own whole millisecond. The wire string carries it as `.mmmZ`: it is read
// from its digits (`deadlineMs(fromWire:)`), never through a Double, whose `* 1000` truncation is 1 ms
// off for a few percent of values and would answer every such decision `request_changed`.

import Foundation
import CryptoKit

public enum DecisionCardDigest {

    public static let prefix = "nostromo-decision-card/1"

    /// The bytes that are hashed.
    public static func bytes(requestId: String, deadlineMs: UInt64?, prompt: String, detail: String?,
                             choices: [DecisionChoice]) -> Data {
        var out = "\(prefix)\n\(requestId)\n"
        out += deadlineMs.map(String.init) ?? ""
        out += "\n"
        out += lengthPrefixed(prompt) + "\n"
        out += lengthPrefixed(detail ?? "") + "\n"
        out += "\(choices.count)\n"
        for choice in choices {
            out += lengthPrefixed(choice.id) + "\t" + lengthPrefixed(choice.label) + "\t"
                + lengthPrefixed(choice.detail ?? "") + "\n"
        }
        return Data(out.utf8)
    }

    /// `base64url_nopad(SHA-256(bytes))`.
    public static func digest(of bytes: Data) -> String {
        ActProof.base64url(Data(SHA256.hash(data: bytes)))
    }

    /// The digest of a card as drawn.
    public static func digest(requestId: String, deadlineMs: UInt64?, prompt: String, detail: String?,
                              choices: [DecisionChoice]) -> String {
        digest(of: bytes(requestId: requestId, deadlineMs: deadlineMs, prompt: prompt, detail: detail,
                         choices: choices))
    }

    /// Milliseconds since the epoch of a wire deadline `YYYY-MM-DDTHH:MM:SS[.fraction]Z`, by integer
    /// arithmetic: the whole seconds, then the first three fractional digits (the host cut it to
    /// milliseconds, so there are three). nil for anything else.
    public static func deadlineMs(fromWire text: String) -> UInt64? {
        let bytes = Array(text.utf8)
        guard bytes.count >= 20, bytes.last == UInt8(ascii: "Z") else { return nil }
        func number(_ range: Range<Int>) -> Int? {
            var value = 0
            for i in range {
                let digit = Int(bytes[i]) - 48
                guard (0...9).contains(digit) else { return nil }
                value = value * 10 + digit
            }
            return value
        }
        let separators: [(Int, Character)] = [(4, "-"), (7, "-"), (10, "T"), (13, ":"), (16, ":")]
        for (index, char) in separators where bytes[index] != char.asciiValue! { return nil }
        guard let year = number(0..<4), let month = number(5..<7), let day = number(8..<10),
              let hour = number(11..<13), let minute = number(14..<16), let second = number(17..<19),
              (1...12).contains(month), (1...31).contains(day), hour < 24, minute < 60, second < 61
        else { return nil }
        var millis = 0
        let tail = 19..<(bytes.count - 1)
        if !tail.isEmpty {
            guard bytes[19] == UInt8(ascii: "."), tail.count >= 2 else { return nil }
            let digits = Array(bytes[20..<(bytes.count - 1)])
            guard digits.allSatisfy({ (48...57).contains($0) }) else { return nil }
            for i in 0..<3 { millis = millis * 10 + (i < digits.count ? Int(digits[i]) - 48 : 0) }
        }
        // Days from 1970-01-01 (proleptic Gregorian, Hinnant's algorithm).
        let y = month <= 2 ? year - 1 : year
        let era = (y >= 0 ? y : y - 399) / 400
        let yoe = y - era * 400
        let doy = (153 * (month + (month > 2 ? -3 : 9)) + 2) / 5 + day - 1
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy
        let days = era * 146_097 + doe - 719_468
        let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second
        guard seconds >= 0 else { return nil }
        return UInt64(seconds) * 1_000 + UInt64(millis)
    }

    private static func lengthPrefixed(_ text: String) -> String { "\(text.utf8.count):\(text)" }
}
