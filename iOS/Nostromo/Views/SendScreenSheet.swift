// Nostromo iOS — SendScreenSheet.swift
//
// "Choose…" on the screenshot banner: the picture large, the sessions this device may send to (the
// last one it sent to is selected), Continue in chat and Cancel. Continue opens that session's chat
// with the picture in the tray; nothing is sent until he taps Send there. This view sends nothing and
// names no wire verb: it hands the choice to `onContinue`.

import SwiftUI
import NostromoKit

struct SendScreenSheet: View {
    let picture: PreparedImage
    let destinations: [SendDestination]
    let preselected: SendDestination?
    let onContinue: (SendDestination) -> Void
    let onCancel: () -> Void

    @State private var selection: SendDestination.ID?
    /// The prepared picture itself, decoded once (no second encode: what he reads is what is signed).
    @State private var shown: UIImage?

    init(picture: PreparedImage, destinations: [SendDestination], preselected: SendDestination?,
         onContinue: @escaping (SendDestination) -> Void, onCancel: @escaping () -> Void) {
        self.picture = picture
        self.destinations = destinations
        self.preselected = preselected
        self.onContinue = onContinue
        self.onCancel = onCancel
        _shown = State(initialValue: UIImage(data: picture.data))
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 12) {
                picturePreview
                    .resizable()
                    .scaledToFit()
                    .frame(maxHeight: 280)
                    .clipShape(RoundedRectangle(cornerRadius: 8))
                    .overlay(RoundedRectangle(cornerRadius: 8).stroke(.separator))
                    .accessibilityLabel(ScreenshotOfferCopy.pictureLabel)
                    .padding(.horizontal)
                if destinations.isEmpty {
                    Text(ScreenshotOfferCopy.noSessions)
                        .foregroundStyle(.secondary)
                        .frame(maxHeight: .infinity)
                        .padding()
                } else {
                    List(destinations, selection: $selection) { destination in
                        row(destination)
                    }
                    .listStyle(.insetGrouped)
                }
                Button(ScreenshotOfferCopy.continueInChat) {
                    if let chosen = destinations.first(where: { $0.id == selection }) { onContinue(chosen) }
                }
                .buttonStyle(.borderedProminent)
                .disabled(selection == nil)
                .frame(minHeight: 44)
                Text(ScreenshotOfferCopy.nothingSentYet)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .padding(.bottom, 8)
            }
            .navigationTitle(ScreenshotOfferCopy.sheetTitle)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(ScreenshotOfferCopy.cancel, action: onCancel) }
            }
            .onAppear { selection = preselected?.id }
        }
        .interactiveDismissDisabled()
    }

    /// The prepared picture scaled down to fit (the 168 px thumbnail only if it cannot be decoded).
    private var picturePreview: Image {
        if let shown { return Image(uiImage: shown) }
        return Image(decorative: picture.thumbnail, scale: 1)
    }

    private func row(_ destination: SendDestination) -> some View {
        Button {
            selection = destination.id
        } label: {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(destination.label).font(.body)
                    Text(destination.host).font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                if selection == destination.id {
                    Image(systemName: "checkmark").foregroundStyle(Color.accentColor).accessibilityHidden(true)
                }
            }
            .frame(minHeight: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selection == destination.id ? .isSelected : [])
    }
}
