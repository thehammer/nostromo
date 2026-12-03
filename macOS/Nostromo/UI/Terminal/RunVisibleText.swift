import Foundation

/// Characters a reader cannot see, or cannot tell from an ordinary one, in a command the operator is about to
/// run or has run. The one place that decides which they are: the sheet's field, its warning line, the
/// directory label and the result cards all use it.
///
/// Every such character is shown as `‹U+XXXX›` (so `‹U+202E›` for a right-to-left override and `‹U+000D›`
/// for a carriage return): visible, distinct and searchable. The text a marker stands for is never changed:
/// `visible(_:)` is for display, the bytes that run are the ones typed.
///
/// A character "needs a look" (`needsAcknowledgement`) when it can make the shell run something other than
/// what the line appears to say: bidirectional controls, zero-width and format characters, tag characters,
/// variation selectors, non-breaking and other unusual spaces, line and paragraph separators, and every
/// control character except newline and tab. A tab is ordinary (it hides nothing a run of spaces would not):
/// it is shown as typed and asks for nothing.
enum RunVisibleText {

    /// What kind of character a scalar is, for the warning line ("2 zero-width spaces").
    struct Finding: Equatable {
        let name: String
        var count: Int
    }

    /// A scalar of the command, and where it sits (UTF-16 offsets, for a text view).
    struct Occurrence: Equatable {
        let range: NSRange
        let scalar: Unicode.Scalar
        let name: String
    }

    /// `text` as a reader sees it: every character that needs a look as `‹U+XXXX›`.
    static func visible(_ text: String) -> String {
        var out = ""
        for scalar in text.unicodeScalars {
            if name(for: scalar) != nil {
                out += marker(for: scalar)
            } else {
                out.unicodeScalars.append(scalar)
            }
        }
        return out
    }

    static func marker(for scalar: Unicode.Scalar) -> String {
        String(format: "‹U+%04X›", scalar.value)
    }

    /// The name of the kind of character `scalar` is when it needs a look; nil for an ordinary character
    /// (newline and tab are ordinary).
    static func name(for scalar: Unicode.Scalar) -> String? {
        let value = scalar.value
        if value == 0x0A || value == 0x09 { return nil }
        if let named = named[value] { return named }
        for (range, name) in namedRanges where range.contains(value) { return name }
        if value == 0x20 { return nil }
        switch scalar.properties.generalCategory {
        case .control: return "control character"
        case .format: return "invisible format character"
        case .spaceSeparator: return "unusual space"
        case .lineSeparator: return "line separator"
        case .paragraphSeparator: return "paragraph separator"
        case .unassigned: return "unassigned character"
        default:
            // Anything Unicode says a renderer may leave undrawn (U+180B-180F, musical format controls, ...).
            return scalar.properties.isDefaultIgnorableCodePoint ? "invisible character" : nil
        }
    }

    /// Every character of `text` that needs a look, in order, with where it is.
    static func occurrences(in text: String) -> [Occurrence] {
        var out: [Occurrence] = []
        var offset = 0
        for scalar in text.unicodeScalars {
            let length = scalar.value > 0xFFFF ? 2 : 1
            if let name = name(for: scalar) {
                out.append(Occurrence(range: NSRange(location: offset, length: length), scalar: scalar, name: name))
            }
            offset += length
        }
        return out
    }

    /// The kinds found in `text` and how many of each, in the order they first appear.
    static func findings(in text: String) -> [Finding] {
        var out: [Finding] = []
        for scalar in text.unicodeScalars {
            guard let name = name(for: scalar) else { continue }
            if let i = out.firstIndex(where: { $0.name == name }) { out[i].count += 1 } else { out.append(Finding(name: name, count: 1)) }
        }
        return out
    }

    /// How many lines the field shows for `text`: every line break it draws (newline, carriage return, CR LF
    /// as one, vertical tab, form feed, next line, line and paragraph separator) starts a line; a trailing
    /// break starts an empty one; no text is no lines. The shell reads fewer of them as breaks, which is what
    /// the warning is for.
    static func displayedLineCount(_ text: String) -> Int {
        guard !text.isEmpty else { return 0 }
        var lines = 1
        var previousWasCarriageReturn = false
        for scalar in text.unicodeScalars {
            switch scalar.value {
            case 0x0A:
                if !previousWasCarriageReturn { lines += 1 }
                previousWasCarriageReturn = false
            case 0x0D:
                lines += 1
                previousWasCarriageReturn = true
            case 0x0B, 0x0C, 0x85, 0x2028, 0x2029:
                lines += 1
                previousWasCarriageReturn = false
            default:
                previousWasCarriageReturn = false
            }
        }
        return lines
    }

    /// "Contains 1 right-to-left override, 2 zero-width spaces"; nil when there is nothing to name.
    static func warning(for text: String) -> String? {
        let found = findings(in: text)
        guard !found.isEmpty else { return nil }
        return "Contains " + found.map { "\($0.count) \($0.name)\($0.count == 1 ? "" : "s")" }.joined(separator: ", ")
    }

    // MARK: - The table

    private static let named: [UInt32: String] = [
        // Bidirectional controls.
        0x202A: "left-to-right embedding", 0x202B: "right-to-left embedding",
        0x202C: "pop directional formatting character", 0x202D: "left-to-right override",
        0x202E: "right-to-left override", 0x2066: "left-to-right isolate", 0x2067: "right-to-left isolate",
        0x2068: "first strong isolate", 0x2069: "pop directional isolate character",
        0x200E: "left-to-right mark", 0x200F: "right-to-left mark", 0x061C: "Arabic letter mark",
        // Zero-width and other invisible format characters.
        0x200B: "zero-width space", 0x200C: "zero-width non-joiner", 0x200D: "zero-width joiner",
        0x2060: "word joiner", 0xFEFF: "zero-width no-break space", 0x00AD: "soft hyphen",
        0x2061: "invisible function application", 0x2062: "invisible times", 0x2063: "invisible separator",
        0x2064: "invisible plus", 0x180E: "Mongolian vowel separator", 0x034F: "combining grapheme joiner",
        0x17B4: "Khmer inherent vowel", 0x17B5: "Khmer inherent vowel", 0x115F: "Hangul filler",
        0x1160: "Hangul filler", 0x3164: "Hangul filler", 0xFFA0: "Hangul filler", 0x2800: "braille blank",
        0xFFFC: "object replacement character",
        // Spaces that are not a plain space.
        0x00A0: "no-break space", 0x1680: "Ogham space mark", 0x202F: "narrow no-break space",
        0x205F: "medium mathematical space", 0x3000: "ideographic space",
        // Line breaks the shell does not read as one.
        0x2028: "line separator", 0x2029: "paragraph separator", 0x0085: "next line",
        // Control characters with a name worth saying.
        0x00: "null", 0x07: "bell", 0x08: "backspace", 0x0B: "vertical tab", 0x0C: "form feed",
        0x0D: "carriage return", 0x1B: "escape", 0x7F: "delete",
    ]

    private static let namedRanges: [(ClosedRange<UInt32>, String)] = [
        (0x2000...0x200A, "unusual space"),
        (0x2065...0x206F, "deprecated format character"),
        (0xFE00...0xFE0F, "variation selector"),
        (0xE0100...0xE01EF, "variation selector"),
        (0xE0000...0xE007F, "tag character"),
        (0xFFF9...0xFFFB, "interlinear annotation character"),
    ]
}
