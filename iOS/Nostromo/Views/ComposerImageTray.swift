// Nostromo iOS — ComposerImageTray.swift
//
// The pictures waiting to go with the next message, above the text field: each a 56 pt thumbnail
// with a visible Remove button (no gesture, no context menu), "Too narrow to read after shrinking"
// under one shrunk past reading, the line a screen capture adds ("Will add: The screenshot shows content
// from kobe."), the total size under them only once it is past 80 % of the cap,
// and one plain sentence when they can no longer go (the host stopped taking pictures, or lowered
// its limits): the tray stays so he can remove them. Pure drawing of `HostedChatActions.imageTray`;
// the words are the Kit's (`ImageTrayWords`, `ActCopy`). Memory only: nothing here writes a picture
// anywhere.

import SwiftUI
import NostromoKit

struct ComposerImageTray: View {
    @ObservedObject var actions: HostedChatActions

    var body: some View {
        let images = actions.imageTray.images
        if !images.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .top, spacing: 14) {
                    ForEach(Array(images.enumerated()), id: \.offset) { index, image in
                        item(image, index: index, count: images.count)
                    }
                    Spacer(minLength: 0)
                }
                .padding(.top, 8)
                if let total = ImageTrayWords.total(bytes: actions.imageTray.totalBytes,
                                                    limits: actions.imageTray.limits) {
                    Text(total).font(.caption).foregroundStyle(.secondary)
                }
                // The line these pictures add to his message, so he sees exactly what goes.
                if let line = actions.sourceHostLine {
                    Text(SourceHostLine.trayText(line))
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if let problem = actions.trayProblem {
                    Text(ActCopy.text(for: problem))
                        .font(.caption)
                        .foregroundStyle(.red)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }

    private func item(_ image: PreparedImage, index: Int, count: Int) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            thumbnail(image, index: index, count: count)
            if image.isTooNarrowToRead {
                Text(ImageTrayWords.tooNarrow)
                    .font(.caption2)
                    .foregroundStyle(.orange)
                    .frame(maxWidth: 120, alignment: .leading)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityHidden(true)
            }
        }
    }

    private func thumbnail(_ image: PreparedImage, index: Int, count: Int) -> some View {
        Image(decorative: image.thumbnail, scale: 1)
            .resizable()
            .scaledToFit()
            .frame(height: 56)
            .clipShape(RoundedRectangle(cornerRadius: 6))
            .accessibilityElement()
            .accessibilityLabel(ImageTrayWords.itemLabel(index: index, count: count, source: image.source,
                                                         tooNarrow: image.isTooNarrowToRead))
            .overlay(alignment: .topTrailing) {
                Button {
                    actions.removeImage(at: index)
                } label: {
                    Image(systemName: "xmark.circle.fill")
                        .symbolRenderingMode(.palette)
                        .foregroundStyle(.white, .gray)
                        .font(.title3)
                        .frame(width: 44, height: 44)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .offset(x: 22, y: -22)
                .accessibilityLabel(ImageTrayWords.removeLabel(index: index))
            }
    }
}
