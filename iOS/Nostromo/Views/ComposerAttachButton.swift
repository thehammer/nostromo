// Nostromo iOS — ComposerAttachButton.swift
//
// The "+" at the left of the message box and the three ways to attach a picture it opens:
//   * This screen: the app's own window, captured AFTER the popover has finished dismissing (from its
//     content's `onDisappear`, since SwiftUI's popover has no `onDismiss`, then the next main-actor
//     turn), so neither the popover nor the new picture is in it;
//   * Choose from Photos: `PhotosPicker` with no `photoLibrary:`, so no Photos permission is asked
//     or needed (screenshots are images; the picker is not narrowed to them);
//   * Paste: the system `PasteButton`, so no paste banner and no read of the pasteboard of our own.
// Each picture goes through the Kit's pipeline (JPEG, 1568 px, metadata stripped) into the tray;
// attaching never sends. Shown only when the Kit's `PictureRules.offersAttach` says so: the chat's
// host is personal (so "This screen" never captures a work host's content) and pictures can be
// attached now. There is no hidden gesture, context menu, drop target or shortcut. The popover and
// the Photos picker each report to the chat's cover source (`.chatCover`), so an approval card under
// them is not being read. Kept in its own small views so the focus-screen rework can move them. The
// only views that may name PasteButton / PhotosPicker / drawHierarchy (policy).

import SwiftUI
import PhotosUI
import UniformTypeIdentifiers
import NostromoKit

struct ComposerAttachButton: View {
    @ObservedObject var actions: HostedChatActions
    /// What the chat's host last said it may do with content.
    let hostEgress: HostEgress?
    /// What the phone says about a picture it could not take (the composer shows it).
    @Binding var notice: String?

    @State private var showingMenu = false
    @State private var showingPhotos = false
    @State private var picked: [PhotosPickerItem] = []
    @State private var pending: Pending?
    @State private var windowBox = WindowBox()
    @Environment(\.visibleScreens) private var visibleScreens

    private enum Pending { case screen, photos }

    var body: some View {
        if PictureRules.offersAttach(hostEgress: hostEgress, attach: actions.attachAvailability) {
            Button {
                showingMenu = true
            } label: {
                Image(systemName: "plus.circle")
                    .font(.title2)
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
            }
            .tint(.accentColor)
            .disabled(actions.sendInFlight)
            .accessibilityLabel(ActCopy.attachPicture)
            .background(WindowProbe(box: windowBox))
            .popover(isPresented: $showingMenu) {
                AttachMenu(
                    thisScreen: { pending = .screen; showingMenu = false },
                    photos: { pending = .photos; showingMenu = false },
                    pasted: { providers in showingMenu = false; paste(providers) })
                    .presentationCompactAdaptation(.popover)
                    // SwiftUI's popover has no `onDismiss`: its content disappearing is the popover
                    // having finished going away.
                    .onDisappear(perform: popoverDismissed)
            }
            .chatCover(showingMenu)
            .photosPicker(isPresented: $showingPhotos, selection: $picked, maxSelectionCount: room,
                          matching: .images)
            .chatCover(showingPhotos)
            .onChange(of: picked) { _, items in
                guard !items.isEmpty else { return }
                picked = []
                load(items)
            }
        }
    }

    /// How many more pictures the tray takes.
    private var room: Int { max(1, actions.imageLimits.maxImages - actions.imageTray.images.count) }

    // MARK: - After the popover

    private func popoverDismissed() {
        guard let action = pending else { return }
        pending = nil
        switch action {
        case .screen:
            // The popover is gone; let the next turn draw once more without it, then capture.
            Task { @MainActor in
                await Task.yield()
                captureScreen()
            }
        case .photos:
            if actions.imageTray.images.count >= actions.imageLimits.maxImages {
                notice = ActCopy.atMostThreePictures
            } else {
                showingPhotos = true
            }
        }
    }

    // MARK: - Bringing a picture in

    private func captureScreen() {
        guard let window = windowBox.window, let image = ScreenCapture.capture(window: window) else {
            notice = ActCopy.couldNotCaptureScreen
            return
        }
        let limits = actions.imageLimits
        // What the screens showed at this instant: the picture is said to show those hosts' content.
        let shown = ScreenCaptureEligibility.shownHosts(of: visibleScreens?.current ?? [])
        Task {
            await attach {
                try DeviceImagePipeline.prepare(image: image, source: .appScreen, limits: limits)
                    .withShownHosts(shown)
            }
        }
    }

    private func load(_ items: [PhotosPickerItem]) {
        let limits = actions.imageLimits
        Task {
            for item in items {
                guard let data = try? await item.loadTransferable(type: Data.self) else {
                    notice = ActCopy.couldNotReadPicture
                    continue
                }
                await attach { try DeviceImagePipeline.prepare(data: data, source: .photo, limits: limits) }
            }
        }
    }

    /// Every picture offered, up to the room left in the tray (and says so when it took only the first).
    private func paste(_ providers: [NSItemProvider]) {
        let offered = providers.filter { $0.hasItemConformingToTypeIdentifier(UTType.image.identifier) }
        guard !offered.isEmpty else { notice = ActCopy.couldNotReadPicture; return }
        let left = max(0, actions.imageLimits.maxImages - actions.imageTray.images.count)
        guard left > 0 else { notice = ActCopy.atMostThreePictures; return }
        let taken = Array(offered.prefix(left))
        let limits = actions.imageLimits
        Task { @MainActor in
            for provider in taken {
                guard let data = await Self.loadImageData(provider) else {
                    notice = ActCopy.couldNotReadPicture
                    continue
                }
                await attach { try DeviceImagePipeline.prepare(data: data, source: .pasted, limits: limits) }
            }
            if offered.count > taken.count, notice == nil { notice = ActCopy.tookFirstPictures(taken.count) }
        }
    }

    private static func loadImageData(_ provider: NSItemProvider) async -> Data? {
        await withCheckedContinuation { continuation in
            provider.loadDataRepresentation(forTypeIdentifier: UTType.image.identifier) { data, _ in
                continuation.resume(returning: data)
            }
        }
    }

    /// Prepares off the main actor, then puts the result in the tray (or says why not).
    @MainActor
    private func attach(_ prepare: @escaping @Sendable () throws -> PreparedImage) async {
        do {
            let prepared = try await Task.detached(priority: .userInitiated) { try prepare() }.value
            switch actions.attach(prepared) {
            case .attached:             notice = nil
            case .refused(let refusal): notice = ActCopy.text(for: refusal)
            // Attaching closed while it loaded (the host stopped taking pictures, sending went off):
            // the picture is dropped, and he is told.
            case .unavailable:          notice = ActCopy.pictureNotAdded
            }
        } catch let error as PrepareError {
            notice = ActCopy.text(for: error)
        } catch {
            notice = ActCopy.couldNotReadPicture
        }
    }
}

/// The popover's three rows.
private struct AttachMenu: View {
    let thisScreen: () -> Void
    let photos: () -> Void
    let pasted: ([NSItemProvider]) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            row(ActCopy.attachThisScreen, systemImage: "camera.viewfinder", action: thisScreen)
            Divider()
            row(ActCopy.attachFromPhotos, systemImage: "photo.on.rectangle", action: photos)
            Divider()
            PasteButton(supportedContentTypes: [.image], payloadAction: pasted)
                .labelStyle(.titleAndIcon)
                .buttonBorderShape(.roundedRectangle)
                .padding(10)
                .frame(minHeight: 44, alignment: .leading)
        }
        .padding(.vertical, 4)
        .frame(minWidth: 240)
    }

    private func row(_ title: String, systemImage: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Label(title, systemImage: systemImage)
                .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                .padding(.horizontal, 12)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}
