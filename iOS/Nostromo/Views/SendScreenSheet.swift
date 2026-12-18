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
    let shownChat: SendTarget?
    let onContinue: (SendDestination) -> Void
    let onCancel: () -> Void

    @EnvironmentObject private var store: DaemonStore
    @State private var selection: SendDestination.ID?
    /// True from opening until `SendChooser.loadingBound` passes: an empty list is "still coming".
    @State private var refreshing = true
    @State private var preselectionDone = false
    /// The prepared picture itself, decoded once (no second encode: what he reads is what is signed).
    @State private var shown: UIImage?

    init(picture: PreparedImage, shownChat: SendTarget?,
         onContinue: @escaping (SendDestination) -> Void, onCancel: @escaping () -> Void) {
        self.picture = picture
        self.shownChat = shownChat
        self.onContinue = onContinue
        self.onCancel = onCancel
        _shown = State(initialValue: UIImage(data: picture.data))
    }

    private var chooser: SendChooserState {
        store.sendChooserState(primaryName: HostNames.primary, shown: shownChat, refreshing: refreshing)
    }

    private var destinations: [SendDestination] {
        if case .destinations(let all, _) = chooser { return all }
        return []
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
                switch chooser {
                case .loading:
                    Text(ScreenshotOfferCopy.lookingForSessions)
                        .foregroundStyle(.secondary)
                        .frame(maxHeight: .infinity)
                        .padding()
                case .empty(let reason):
                    Text(reason.words)
                        .foregroundStyle(.secondary)
                        .frame(maxHeight: .infinity)
                        .padding()
                case .destinations:
                    List(destinations, selection: $selection) { destination in
                        row(destination)
                    }
                    .listStyle(.insetGrouped)
                }
                Button(ScreenshotOfferCopy.continueInChat) {
                    if let chosen = destinations.first(where: { $0.id == selection }) { onContinue(chosen) }
                }
                .buttonStyle(.borderedProminent)
                .disabled(!destinations.contains { $0.id == selection })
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
            .onAppear { applyPreselection() }
            .onChange(of: chooser) { _, _ in
                applyPreselection()
                // A destination that left the list (its Mac disconnected) is no longer the choice.
                selection = SendChooser.reconciledSelection(selection, in: chooser)
            }
            .task {
                try? await Task.sleep(for: .seconds(SendChooser.loadingBound))
                refreshing = false
            }
        }
        .interactiveDismissDisabled()
    }

    /// The first time rows exist, select the chooser's default; after that the choice is his.
    private func applyPreselection() {
        guard !preselectionDone, case .destinations(_, let preselected) = chooser else { return }
        preselectionDone = true
        selection = preselected?.id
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
