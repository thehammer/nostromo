// Nostromo iOS — ComposerImageTray.swift
//
// The pictures waiting to go with the next message, above the text field: each a 56 pt thumbnail
// with a visible Remove button (no gesture, no context menu), and the total size under them only
// once it is past 80 % of the cap. Pure drawing of `HostedChatActions.imageTray`; the words are
// the Kit's (`ImageTrayWords`). Memory only: nothing here writes a picture anywhere.

import SwiftUI
import NostromoKit

struct ComposerImageTray: View {
    @ObservedObject var actions: HostedChatActions

    var body: some View {
        let images = actions.imageTray.images
        if !images.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 14) {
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
            }
        }
    }

    private func item(_ image: PreparedImage, index: Int, count: Int) -> some View {
        Image(decorative: image.thumbnail, scale: 1)
            .resizable()
            .scaledToFit()
            .frame(height: 56)
            .clipShape(RoundedRectangle(cornerRadius: 6))
            .accessibilityElement()
            .accessibilityLabel(ImageTrayWords.itemLabel(index: index, count: count, source: image.source))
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
