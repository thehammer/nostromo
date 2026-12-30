// Nostromo iOS — ApprovalRunText.swift
//
// How a run of a text the operator answers for is drawn, with its hidden and non-ASCII characters marked:
// the approval card's lines and Perri's review.

import SwiftUI
import NostromoKit

enum ApprovalRunText {
    static func marked(_ run: ApprovalRenderRun) -> AttributedString {
        var piece = AttributedString(run.text)
        switch run.kind {
        case .invisible:
            piece.foregroundColor = .white
            piece.backgroundColor = .orange
        case .nonAscii:
            piece.foregroundColor = .blue
        case .separator:
            piece.foregroundColor = .secondary
        case .plain:
            break
        }
        return piece
    }

    /// `runs`, which the caller has already forced left to right.
    static func text(_ runs: [ApprovalRenderRun]) -> Text {
        var out = AttributedString()
        for run in runs { out += marked(run) }
        return Text(out)
    }
}
