// Nostromo iOS — ScreenshotOfferCenter.swift
//
// Hears the system's screenshot notification (`UIApplication.userDidTakeScreenshotNotification`, which
// fires after a side-button screenshot while the app is in front) and, when the Kit's ONE rule
// (`ScreenCaptureEligibility.allows`) says so, draws the app's OWN window into memory at once
// (`afterScreenUpdates: false`, so it matches what the screenshot caught), prepares it as `.appScreen`
// and hands it to the offer. It sends nothing; the banner and sheet only offer.
//
// Privacy: the window only (no other app, no system UI, no keyboard); nothing is written to Photos, the
// pasteboard, the disk or a log; the screenshot iOS saved is never read. A banner already on screen is
// taken down and the window drawn a moment later, so the banner is never in the picture.

import UIKit
import NostromoKit

@MainActor
final class ScreenshotOfferCenter: ObservableObject {
    /// What the app knows at the moment of a screenshot (read through `rules`, never kept).
    struct Rules {
        var hostEgress: [String: HostEgress]
        var actAvailable: Bool
        /// Face ID / unlock, an Act grant or a pairing confirmation, a decision sheet.
        var promptUp: Bool
    }

    let offers: ScreenshotOfferStore
    let screens = VisibleScreenRegistry()
    /// Set by the view that owns this: the app's current facts and its window.
    var rules: () -> Rules = { Rules(hostEgress: [:], actAvailable: false, promptUp: true) }
    var window: () -> UIWindow? = { nil }
    /// Whether the window's scene is the one in front (a screenshot is of that scene alone). Replaced in tests.
    var windowIsActive: (UIWindow) -> Bool = { $0.windowScene?.activationState == .foregroundActive }

    /// How long a banner already up is given to leave the screen before the new capture.
    static let bannerLeaveDelay: Duration = .milliseconds(150)

    private let defaults: UserDefaults
    private var observer: NSObjectProtocol?
    /// Bumped by each screenshot and by backgrounding: a picture still being prepared for an older one is dropped.
    private var generation = 0

    init(notifications: NotificationCenter = .default, defaults: UserDefaults = .standard,
         offers: ScreenshotOfferStore? = nil) {
        self.defaults = defaults
        self.offers = offers ?? ScreenshotOfferStore()
        observer = notifications.addObserver(forName: UIApplication.userDidTakeScreenshotNotification,
                                             object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.screenshotTaken() }
        }
    }

    deinit {
        if let observer { NotificationCenter.default.removeObserver(observer) }
    }

    /// The app left the foreground for good: nothing on offer survives it, and no capture in progress lands.
    func appBackgrounded() {
        generation += 1
        offers.appBackgrounded()
    }

    // MARK: - A screenshot

    private func screenshotTaken() {
        guard let window = window(), windowIsActive(window), eligible() else { return }
        generation += 1
        let mine = generation
        if offers.offer.isOffered {
            // The banner is in the screen as it is now: take it down, give the screen a moment to lose it,
            // then draw the window.
            offers.dismiss()
            Task { @MainActor in
                try? await Task.sleep(for: Self.bannerLeaveDelay)
                guard mine == generation, eligible() else { return }
                capture(window, generation: mine)
            }
        } else {
            capture(window, generation: mine)
        }
    }

    private func eligible() -> Bool {
        let now = rules()
        return ScreenCaptureEligibility.allows(
            screens: screens.current, hostEgress: now.hostEgress, actAvailable: now.actAvailable,
            setting: ScreenshotOfferSetting.isOn(defaults),
            promptUp: now.promptUp || screens.promptUp || offers.offer.isChoosing)
    }

    private func capture(_ window: UIWindow, generation mine: Int) {
        guard let image = ScreenCapture.capture(window: window, afterScreenUpdates: false) else { return }
        Task { @MainActor [weak self] in
            let prepared = try? await Task.detached(priority: .userInitiated) {
                try DeviceImagePipeline.prepare(image: image, source: .appScreen)
            }.value
            guard let self, let prepared, mine == self.generation else { return }
            self.offers.screenshotTaken(prepared)
        }
    }
}
