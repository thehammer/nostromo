import AppKit
import Combine
import os

private let envLog = Logger(subsystem: "com.hammer.nostromo", category: "env-access")

/// The single app-wide owner of the database-tunnel confirm sheet.
///
/// - An `env_tunnel_confirm_request` becomes an `EnvTunnelConfirmSheet` on the key window (the main
///   window, then any window, when none is key). `EnvAccessStore.present` decides what it is: a sheet
///   to show, or a request to refuse (an unknown class or access, a missing field, a second request
///   while one is on screen), which is answered Deny without showing anything. With no window to
///   host the sheet the request is denied too: nothing opens that nobody could see.
/// - An `env_tunnel_resolved` closes the sheet (sending nothing) and shows a one-line banner.
/// - The watcher's notices (`recordNotice`) become banners and join the policy sheet's "Recent".
///
/// Like `RemoteShellPresenter` it is the only subscriber to the app's tunnel events and the only
/// place a tunnel confirm sheet is built. Started once from `AppDelegate.applicationDidFinishLaunching`.
final class TunnelConfirmPresenter {

    static let shared = TunnelConfirmPresenter()

    private var cancellables = Set<AnyCancellable>()
    /// The confirm sheet on screen, if any.
    private var sheet: EnvTunnelConfirmSheet?
    private let store: EnvAccessStore

    private init(store: EnvAccessStore = .shared) {
        self.store = store
    }

    func start() {
        AppStore.shared.envTunnelConfirmFrames
            .receive(on: DispatchQueue.main)
            .sink { [weak self] frame in self?.present(frame) }
            .store(in: &cancellables)

        AppStore.shared.envTunnelResolutions
            .receive(on: DispatchQueue.main)
            .sink { [weak self] resolved in self?.handleResolved(resolved) }
            .store(in: &cancellables)

        AppStore.shared.envTunnelNotices
            .receive(on: DispatchQueue.main)
            .sink { [weak self] notice in self?.handleNotice(notice) }
            .store(in: &cancellables)

        AppStore.shared.envTunnelConnectionLost
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.handleConnectionLost() }
            .store(in: &cancellables)
    }

    // MARK: - Presenting

    private func present(_ frame: EnvTunnelConfirmFrame) {
        switch store.present(frame, focusName: Self.focusName(forTag:)) {
        case .refused:
            return
        case .sheet(let model):
            guard case .request(let request) = frame, let requestId = store.pendingRequestId else { return }
            guard let host = RemoteShellPresenter.hostWindow() else {
                envLog.notice("tunnel request denied: no window to show it in")
                store.deny(requestId: requestId)
                return
            }
            let confirm = EnvTunnelConfirmSheet(requestId: request.requestId, model: model, store: store)
            guard let sheetWindow = confirm.window else {
                store.deny(requestId: requestId)
                return
            }
            sheet = confirm
            host.beginSheet(sheetWindow) { [weak self] _ in
                if self?.sheet === confirm { self?.sheet = nil }
            }
            confirm.sheetDidBegin()
        }
    }

    /// The daemon says a request is over.
    private func handleResolved(_ resolved: EnvTunnelResolved) {
        let banner = store.resolve(resolved)
        if sheet?.requestId == resolved.requestId { closeSheetWithoutAnswering() }
        if let banner { AppStore.shared.envAccessBanners.send(banner) }
    }

    /// The daemon forgot the request with its connection: the sheet has nothing left to answer.
    private func handleConnectionLost() {
        store.connectionLost()
        closeSheetWithoutAnswering()
    }

    private func closeSheetWithoutAnswering() {
        guard let onScreen = sheet else { return }
        sheet = nil
        onScreen.closeWithoutAnswering()
    }

    private func handleNotice(_ notice: EnvTunnelNotice) {
        let banner = store.record(notice, focusName: Self.focusName(forTag:))
        AppStore.shared.envAccessBanners.send(banner)
    }

    /// The app's own name for the focus a tag belongs to (the sidebar's), never anything the daemon sent.
    private static func focusName(forTag tag: String) -> String? {
        FocusStore.shared.focuses.first { $0.sessionTag == tag }?.displayName
    }
}
