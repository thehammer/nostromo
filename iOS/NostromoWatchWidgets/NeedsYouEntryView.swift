// The complication's four families. Red is a filled circle and amber an outlined one, so a tinted or
// monochrome face still tells them apart; quiet is dashed; a clock marks stale data. The only words are
// Kit's fixed phrases.

import SwiftUI
import WidgetKit
import NostromoKit

struct NeedsYouEntryView: View {
    @Environment(\.widgetFamily) private var family
    let state: ComplicationState

    var body: some View {
        content
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(state.accessibilityLabel)
    }

    @ViewBuilder private var content: some View {
        switch family {
        case .accessoryCorner:
            corner
        case .accessoryInline:
            inline
        case .accessoryRectangular:
            rectangular
        default:
            circular
        }
    }

    private var circular: some View {
        VStack(spacing: 1) {
            Marker(shape: state.shape)
            if let text = state.text {
                Text(text)
                    .font(.headline)
            }
            if state.isStale { StaleGlyph() }
        }
    }

    private var corner: some View {
        ZStack {
            if state.shape == nil {
                Text(state.text ?? "")
                    .font(.title3)
            } else {
                Marker(shape: state.shape)
                    .font(.title2)
            }
        }
        .widgetLabel {
            // The curved label takes text only: the stale mark is a character.
            if state.shape != nil { Text(numberAndStaleMark) }
        }
    }

    private var inline: some View {
        // One line of text and one image: the marker is the image.
        Label {
            Text(numberAndStaleMark)
        } icon: {
            Marker(shape: state.shape)
        }
    }

    private var rectangular: some View {
        HStack(spacing: 6) {
            Marker(shape: state.shape)
            VStack(alignment: .leading, spacing: 1) {
                HStack(spacing: 4) {
                    if let text = state.text {
                        Text(text)
                            .font(.headline)
                    }
                    if state.isStale { StaleGlyph() }
                }
                if let phrase = state.phrase {
                    Text(phrase)
                        .font(.caption)
                }
            }
        }
    }

    private var numberAndStaleMark: String {
        [state.text, state.isStale ? "◷" : nil].compactMap { $0 }.joined(separator: " ")
    }
}

/// Nothing when the state is unknown: "–" says it.
private struct Marker: View {
    let shape: ComplicationShape?

    var body: some View {
        if let shape {
            Image(systemName: symbol(shape))
                .foregroundStyle(colour(shape))
                .widgetAccentable()
        }
    }

    private func symbol(_ shape: ComplicationShape) -> String {
        switch shape {
        case .filled: return "circle.fill"
        case .outline: return "circle"
        case .dashed: return "circle.dashed"
        }
    }

    private func colour(_ shape: ComplicationShape) -> Color {
        switch shape {
        case .filled: return .red
        case .outline: return .orange
        case .dashed: return .secondary
        }
    }
}

private struct StaleGlyph: View {
    var body: some View {
        Image(systemName: "clock")
            .font(.caption2)
    }
}
