// ReplyMarkdownView.swift
//
// An agent's reply in the hosted chat, drawn from `ReplyMarkdown` (the Kit parses; this file only draws
// a model). It loads and opens nothing: a run has no URL, nothing is tappable, there is no menu.
// The rendering is a synchronous function of the text (cached by the Kit), so a row never changes
// height after its first layout.

import SwiftUI
import NostromoKit

/// Equatable on its text and `selectable` (all it draws from), so an unchanged reply is not drawn again.
struct ReplyMarkdownView: View, Equatable {
    let text: String
    /// False while the paired machine's reads are not safe (decision 24): the reply cannot be copied.
    var selectable: Bool = true

    var body: some View {
        if selectable {
            content(ReplyRenderingCache.shared.rendering(for: text))
                .textSelection(.enabled)
        } else {
            content(ReplyRenderingCache.shared.rendering(for: text))
        }
    }

    // MARK: Rendering

    @ViewBuilder
    private func content(_ rendering: ReplyRendering) -> some View {
        switch rendering {
        case .literal(let s, let reason):
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: s)
                    .font(.body)
                    .fixedSize(horizontal: false, vertical: true)
                if reason != .blank {
                    Text(verbatim: ReplyMarkdownCopy.longReplyNotice)
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        case .rich(let blocks):
            VStack(alignment: .leading, spacing: 6) {
                ForEach(blocks) { block in
                    blockView(block)
                }
            }
        }
    }

    @ViewBuilder
    private func blockView(_ block: ReplyBlock) -> some View {
        if block.quoteDepth > 0 {
            HStack(alignment: .top, spacing: 6) {
                ForEach(0..<block.quoteDepth, id: \.self) { _ in
                    Rectangle()
                        .fill(.secondary.opacity(0.4))
                        .frame(width: 3)
                }
                row(block)
                    .foregroundStyle(.secondary)
            }
        } else {
            row(block)
        }
    }

    @ViewBuilder
    private func row(_ block: ReplyBlock) -> some View {
        Group {
            switch block.kind {
            case .heading(let level, let runs):
                heading(level: level, runs: runs)

            case .paragraph(let runs):
                Text(Self.attributed(runs, base: .body))
                    .fixedSize(horizontal: false, vertical: true)

            case .listItem(let marker, let spoken, let runs):
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(verbatim: marker)
                        .font(.body)
                        .monospacedDigit()
                    Text(Self.attributed(runs, base: .body))
                        .fixedSize(horizontal: false, vertical: true)
                }
                .accessibilityElement(children: .combine)
                .accessibilityLabel(spoken + ", " + Self.plain(runs))

            case .code(let lang, let code):
                codeBlock(lang: lang, text: code)

            case .tableRow(let cells, let position, let count):
                tableRow(cells: cells, position: position, count: count)

            case .rule:
                Divider()
                    .accessibilityHidden(true)
            }
        }
        .padding(.leading, CGFloat(block.indent) * 16)
    }

    private func heading(level: Int, runs: [ReplyRun]) -> some View {
        let look = Self.headingLook(level)
        return Text(Self.attributed(runs, base: look.style, bold: look.bold))
            .fixedSize(horizontal: false, vertical: true)
            .accessibilityAddTraits(.isHeader)
            .accessibilityHeading(look.accessibility)
    }

    private static func headingLook(_ level: Int) -> (style: Font.TextStyle, bold: Bool, accessibility: AccessibilityHeadingLevel) {
        switch level {
        case 1: return (.title2, true, .h1)
        case 2: return (.title3, true, .h2)
        case 3: return (.headline, false, .h3)
        case 4: return (.subheadline, true, .h4)
        case 5: return (.subheadline, true, .h5)
        default: return (.subheadline, true, .h6)
        }
    }

    /// Wraps long lines rather than scrolling sideways: a horizontal scroll view inside the chat fights
    /// the keyboard-dismiss drag and text selection, and hides the end of a long line.
    private func codeBlock(lang: String?, text: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            if let lang {
                Text(verbatim: lang)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .accessibilityLabel(ReplyMarkdownCopy.codeLabel(lang))
            }
            Text(verbatim: text)
                .font(.system(.footnote, design: .monospaced))
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(8)
                .background(Color.secondary.opacity(0.1))
                .clipShape(RoundedRectangle(cornerRadius: 6))
        }
    }

    /// A table has no grid on a phone: one box per data row, one "Header: value" line per cell.
    private func tableRow(cells: [ReplyTableCell], position: Int, count: Int) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            ForEach(Array(cells.enumerated()), id: \.offset) { _, cell in
                Text(Self.cellText(cell))
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.secondary.opacity(0.1))
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(ReplyMarkdownCopy.tableRowLabel(position: position, count: count) + " "
                            + cells.map { Self.cellSpoken($0) }.joined(separator: ", "))
    }

    // MARK: Text

    private static func attributed(_ runs: [ReplyRun], base: Font.TextStyle, bold: Bool = false) -> AttributedString {
        var result = AttributedString()
        for run in runs {
            var piece = AttributedString(run.text)
            var font: Font = run.style.contains(.code) ? .system(base, design: .monospaced) : .system(base)
            if bold || run.style.contains(.bold) { font = font.bold() }
            if run.style.contains(.italic) { font = font.italic() }
            piece.font = font
            if run.style.contains(.code) { piece.backgroundColor = Color.secondary.opacity(0.15) }
            if run.style.contains(.strike) { piece.strikethroughStyle = .single }
            if run.style.isMuted { piece.foregroundColor = Color.secondary }
            result.append(piece)
        }
        return result
    }

    private static func plain(_ runs: [ReplyRun]) -> String {
        runs.map(\.text).joined()
    }

    private static func cellText(_ cell: ReplyTableCell) -> AttributedString {
        var result = AttributedString()
        if !cell.header.isEmpty {
            var label = AttributedString(cell.header + ": ")
            label.font = Font.body.bold()
            result.append(label)
        }
        result.append(attributed(cell.runs, base: .body))
        return result
    }

    private static func cellSpoken(_ cell: ReplyTableCell) -> String {
        cell.header.isEmpty ? plain(cell.runs) : cell.header + ": " + plain(cell.runs)
    }
}
