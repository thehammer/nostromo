// NostromoKit — ApprovalBidi.swift
//
// What the person reads is what the phone signs, so request text is never allowed to reorder on
// screen: Hebrew and Arabic letters are not hidden characters (the daemon lets them through), and
// drawn plainly `mv א 1 2 ב` shows as `mv ב 2 1 א`. Every piece of request text the iPhone draws
// (the card's lines, the paged reader's lines, the working directory, an extra's name and value)
// goes through THIS function, which wraps the DISPLAYED string in a left-to-right override
// (U+202D … U+202C).
//
// The override exists only in what is drawn. The digest is built from the runs and never from a
// drawn string; the override characters are never hashed, copied or spoken.

import Foundation

public enum ApprovalBidi {

    /// LEFT-TO-RIGHT OVERRIDE.
    public static let lro = "\u{202D}"
    /// POP DIRECTIONAL FORMATTING.
    public static let pdf = "\u{202C}"

    /// `text` as it must be handed to a view: forced left to right.
    public static func forced(_ text: String) -> String { lro + text + pdf }

    /// The runs of `line` as they must be handed to a view: the same runs, the first preceded and
    /// the last followed by one plain run holding the override. Joined, they are `forced(line.text)`.
    public static func forcedRuns(of line: ApprovalRenderLine) -> [ApprovalRenderRun] { forcedRuns(line.runs) }

    /// The same for the runs of one line that is not a card's.
    public static func forcedRuns(_ runs: [ApprovalRenderRun]) -> [ApprovalRenderRun] {
        [ApprovalRenderRun(text: lro, kind: .plain, codePoint: nil)] + runs
            + [ApprovalRenderRun(text: pdf, kind: .plain, codePoint: nil)]
    }
}
